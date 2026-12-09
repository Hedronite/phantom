//! `edit rename`: a preview-first, AST-verified rename (SPEC-w22 G3a).
//!
//! Nothing here trusts a name match on its own. The definition is the one
//! identifier a declaring node names; an import site is the identifier on
//! the imported side of a `use`, `import` or re-`export` statement whose
//! `import` edge resolves to this symbol; and a reference site is the token
//! at the byte the call graph placed, line and byte column together, at or
//! above `--min-confidence`. Everything else that spells the old name — a
//! comment, a docstring, a string, a macro argument, a TypeScript shorthand
//! property — is a `text_match`, and it is never written unless
//! `--include-text` asks for it.
//!
//! Byte offsets come from the parse, which is why a multibyte line before a
//! site cannot shift the edit: tree-sitter reports bytes, the store's
//! columns count UTF-8 bytes, and every change is spliced by byte. The
//! reply says `exact: false` with a named reason whenever the answer could
//! be incomplete, rather than implying a precision it does not have.
//!
//! With `--apply` the changes go through G2's checkpoint engine under one
//! writer lock, so a rename is one checkpoint and one undo. A preview opens
//! the index read-only, takes no lock, and answers a stale index as a named
//! reason instead of refusing.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use phantom_fractal_proto::ErrorKind;
use phantom_fractal_store::{CallSite, Store, WriterLock};
use serde::Serialize;
use tree_sitter::{Node, Parser};

use super::{
    apply, checkpoint_dir, group, group_preview, plan, require_fresh, require_index, write,
};
use crate::ops::{self, Failure, Reply};

/// The default `--min-confidence`, as the command line spells it.
pub(crate) const MIN_CONFIDENCE_DEFAULT: f64 = 0.8;

/// Whether a rename writes the lexical sites too.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lexical {
    /// Write only the AST-verified sites; the lexical ones are reported
    /// and left alone.
    Skip,
    /// Write the lexical sites as well, which `--include-text` asks for.
    Write,
}

/// What one `edit rename` asks for.
#[derive(Debug)]
pub(crate) struct RenameRequest {
    /// The symbol to rename.
    pub(crate) symbol: String,
    /// The name it becomes.
    pub(crate) new_name: String,
    /// Write the changes, instead of previewing them.
    pub(crate) apply: bool,
    /// Whether the lexical sites are written too.
    pub(crate) lexical: Lexical,
    /// Lowest edge confidence a reference site may have.
    pub(crate) min_confidence: f64,
    /// Allow a Go leading-case change.
    pub(crate) allow_visibility_change: bool,
    /// Reindex the tree before planning when it is stale, and after
    /// applying.
    pub(crate) reindex: bool,
    /// The tree that was indexed.
    pub(crate) repo: PathBuf,
}

/// One site the rename would rewrite.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Site {
    /// The repo-relative path.
    pub(crate) path: String,
    /// The 1-based line it sits on.
    pub(crate) line: u64,
    /// The first byte of the identifier.
    pub(crate) byte: u64,
    /// What kind of site it is.
    pub(crate) kind: &'static str,
}

/// Whether the answer is complete, and why not.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct Completeness {
    /// True only when every site is AST-verified and every one is applied.
    pub(crate) exact: bool,
    /// One name per reason it is not.
    pub(crate) reasons: Vec<&'static str>,
}

/// The `data` of `edit rename` and of the MCP `rename_symbol` tool.
#[derive(Debug, Serialize)]
pub(crate) struct RenameOutcome {
    /// True when the tree was written.
    pub(crate) applied: bool,
    /// The name the symbol had.
    pub(crate) old_name: String,
    /// The name it has, or would have.
    pub(crate) new_name: String,
    /// The symbol's path.
    pub(crate) path: String,
    /// The symbol's stored kind.
    pub(crate) kind: String,
    /// Every AST-verified site.
    pub(crate) high: Vec<Site>,
    /// Every lexical site, applied only with `--include-text`.
    pub(crate) low: Vec<Site>,
    /// Whether the answer is complete.
    pub(crate) completeness: Completeness,
    /// How many files the rename touches.
    pub(crate) files: usize,
    /// Bytes before, over the touched files.
    pub(crate) bytes_before: usize,
    /// Bytes after, over the touched files.
    pub(crate) bytes_after: usize,
    /// The checkpoint, when one was written.
    pub(crate) checkpoint: Option<String>,
    /// True when the tree was reindexed.
    pub(crate) reindexed: bool,
}

/// A rename that has been planned but not written.
struct Planned {
    high: Vec<Site>,
    low: Vec<Site>,
    changes: Vec<plan::Change>,
    reasons: BTreeSet<&'static str>,
    /// Whether the lexical sites are applied.
    lexical: Lexical,
}

impl Planned {
    fn new(lexical: Lexical) -> Self {
        Self {
            high: Vec::new(),
            low: Vec::new(),
            changes: Vec::new(),
            reasons: BTreeSet::new(),
            lexical,
        }
    }

    /// The completeness of the answer this plan supports.
    fn completeness(&self) -> Completeness {
        let mut reasons = self.reasons.clone();
        if self.lexical == Lexical::Skip && !self.low.is_empty() {
            reasons.insert("unapplied_text_match_sites");
        }
        Completeness {
            exact: reasons.is_empty(),
            reasons: reasons.into_iter().collect(),
        }
    }

    /// The sites `--apply` will write: every high site, and the lexical ones
    /// only when `--include-text` asked for them.
    fn applied(&self) -> impl Iterator<Item = &Site> {
        let low: &[Site] = if self.lexical == Lexical::Write {
            &self.low
        } else {
            &[]
        };
        self.high.iter().chain(low.iter())
    }

    /// Records the changes for every applied site.
    fn record_changes(&mut self, old_name: &str, new_name: &str) {
        let changes: Vec<plan::Change> = self
            .applied()
            .map(|site| change_of(site, old_name, new_name))
            .collect();
        self.changes.extend(changes);
    }
}

/// Runs one rename: a preview by default, the write under `--apply`.
///
/// # Errors
///
/// Returns a usage failure for a name the target language cannot hold, a
/// no-op, a collision, a Go visibility flip without permission, a stale
/// index under `--apply`, or a write that failed after its rollback; a
/// not-found failure for an unknown symbol; and a lock-held failure when
/// another writer holds the index and the preview cannot read it.
pub(crate) fn dispatch_rename(request: &RenameRequest) -> Result<Reply<RenameOutcome>, Failure> {
    let root = ops::canonical_repo(&request.repo)?;
    require_index(&root)?;
    let database = apply::database_of(&root);
    let outcome = if request.apply || request.reindex {
        apply_rename(&root, &database, request)?
    } else {
        preview_rename(&root, &database, request)?
    };
    Ok(Reply::plain(outcome))
}

/// Plans and writes one rename, under the writer lock.
fn apply_rename(
    root: &Path,
    database: &Path,
    request: &RenameRequest,
) -> Result<RenameOutcome, Failure> {
    let lock = WriterLock::acquire(database)?;
    let mut store = Store::open(database)?;
    let rescued = rescue_stale(root, &mut store, request)?;
    let resolved = plan::resolve(&store, &request.symbol)?;
    let planned = planned(root, &store, &resolved, request)?;
    let detail = symbol_detail(&store, resolved.id)?;
    let dir = checkpoint_dir(root)?;
    let mut outcome = write_outcome(root, &store, &dir, &planned, request, &detail)?;
    outcome.reindexed = rescued;
    if request.reindex {
        ops::index_locked(root, &mut store, phantom_fractal_git::Window::default())?;
        outcome.reindexed = true;
    }
    drop(store);
    drop(lock);
    Ok(outcome)
}

/// Plans one rename without taking a lock or writing anything.
fn preview_rename(
    root: &Path,
    database: &Path,
    request: &RenameRequest,
) -> Result<RenameOutcome, Failure> {
    let store = Store::open_read_only(database)?;
    let resolved = plan::resolve(&store, &request.symbol)?;
    let mut planned = planned(root, &store, &resolved, request)?;
    if require_fresh(root, &store).is_err() {
        planned.reasons.insert("stale_index");
    }
    let detail = symbol_detail(&store, resolved.id)?;
    let dir = checkpoint_dir(root)?;
    write_outcome(root, &store, &dir, &planned, request, &detail)
}

/// Reindexes a stale tree when `--reindex` asked for it, or refuses.
fn rescue_stale(root: &Path, store: &mut Store, request: &RenameRequest) -> Result<bool, Failure> {
    if require_fresh(root, store).is_ok() {
        return Ok(false);
    }
    if !request.reindex {
        // The refusal names why; asking for `--reindex` is the way past it.
        return require_fresh(root, store).map(|()| false);
    }
    ops::index_locked(root, store, phantom_fractal_git::Window::default())?;
    Ok(true)
}

/// The stored row for the symbol being renamed.
fn symbol_detail(store: &Store, id: i64) -> Result<phantom_fractal_store::SymbolDetail, Failure> {
    store
        .symbol_detail(id)?
        .ok_or_else(|| Failure::new(ErrorKind::NotFound, "no such symbol"))
}

/// The places the store says the symbol is used.
struct Targets {
    /// Inbound call sites, by file.
    calls: BTreeMap<String, Vec<CallSite>>,
    /// The `use` lines, by file, whose statement may import this symbol.
    imports: BTreeMap<String, BTreeSet<u64>>,
    /// How many resolved call sites `--min-confidence` dropped.
    dropped: usize,
}

impl Targets {
    /// Reads the store's placements for `resolved`.
    fn read(
        store: &Store,
        resolved: &plan::Resolved,
        min_confidence: f64,
    ) -> Result<Self, Failure> {
        let (calls, dropped) = call_targets(store, resolved.id, min_confidence)?;
        Ok(Self {
            calls,
            imports: import_lines(store, resolved)?,
            dropped,
        })
    }
}

/// The call sites at or above `min_confidence`, and how many it dropped.
fn call_targets(
    store: &Store,
    id: i64,
    min_confidence: f64,
) -> Result<(BTreeMap<String, Vec<CallSite>>, usize), Failure> {
    Ok(split_by_confidence(store.call_sites(id)?, min_confidence))
}

/// The call sites at or above `min_confidence`, by file, and how many fell
/// below it.
fn split_by_confidence(
    sites: Vec<CallSite>,
    min_confidence: f64,
) -> (BTreeMap<String, Vec<CallSite>>, usize) {
    let mut calls: BTreeMap<String, Vec<CallSite>> = BTreeMap::new();
    let mut dropped = 0;
    for site in sites {
        if site.confidence < min_confidence {
            dropped += 1;
            continue;
        }
        calls.entry(site.file.clone()).or_default().push(site);
    }
    (calls, dropped)
}

/// The `use` lines, by file, whose statement may import `resolved`: the
/// lines an `import` edge to it carries, and the lines a `use` ref names its
/// module on.
fn import_lines(
    store: &Store,
    resolved: &plan::Resolved,
) -> Result<BTreeMap<String, BTreeSet<u64>>, Failure> {
    let mut imports: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    for site in store.import_sites(resolved.id)? {
        imports
            .entry(site.file)
            .or_default()
            .insert(u64::from(site.line));
    }
    let modules = module_names(&resolved.path);
    for site in store.use_refs()? {
        if site.file == resolved.path || !names_module(&site.text, &modules) {
            continue;
        }
        imports
            .entry(site.file)
            .or_default()
            .insert(u64::from(site.line));
    }
    Ok(imports)
}

/// The names a `use` ref may spell to import a symbol in `path`: the file
/// stem, and the directory name when the stem is a module root.
fn module_names(path: &str) -> BTreeSet<String> {
    let mut parts: Vec<&str> = path.split('/').collect();
    let mut names = BTreeSet::new();
    let Some(file) = parts.pop() else {
        return names;
    };
    let stem = file.split('.').next().unwrap_or(file);
    names.insert(stem.to_owned());
    if matches!(stem, "mod" | "lib" | "main" | "index")
        && let Some(dir) = parts.last()
    {
        names.insert((*dir).to_owned());
    }
    names
}

/// True when a `use` ref's path spells one of `modules`.
fn names_module(path: &str, modules: &BTreeSet<String>) -> bool {
    path.split([':', '/', '.'])
        .filter(|segment| !segment.is_empty())
        .any(|segment| modules.contains(segment))
}

/// The last segment of an imported path, without a source extension:
/// `crate::one::alpha` answers `alpha`, and `./foo.ts` answers `foo`.
fn leaf_of(path: &str) -> String {
    let last = path.rsplit("::").next().unwrap_or(path);
    let last = last.rsplit('/').next().unwrap_or(last);
    let mut parts = last.rsplitn(2, '.');
    let tail = parts.next().unwrap_or(last);
    match parts.next() {
        Some(stem) if !stem.is_empty() && is_source_ext(tail) => stem.to_owned(),
        _ => last.to_owned(),
    }
}

/// True for the extensions a source file, not a module name, wears.
fn is_source_ext(ext: &str) -> bool {
    matches!(
        ext,
        "rs" | "go" | "ts" | "tsx" | "js" | "jsx" | "mts" | "cts" | "mjs" | "cjs"
    )
}

/// Plans the sites and the changes, refusing anything the target language
/// or the name rules forbid.
fn planned(
    root: &Path,
    store: &Store,
    resolved: &plan::Resolved,
    request: &RenameRequest,
) -> Result<Planned, Failure> {
    validate_name(&request.new_name)?;
    validate_confidence(request.min_confidence)?;
    refuse_noop(resolved, request)?;
    refuse_collision(store, resolved, request)?;
    let targets = Targets::read(store, resolved, request.min_confidence)?;
    let mut planned = Planned::new(request.lexical);
    if targets.dropped > 0 {
        // A resolved call fell below `--min-confidence`, so its site is
        // left out on purpose.
        planned.reasons.insert("dynamic_call");
    }
    reasons_of(store, resolved, &mut planned)?;
    for path in store.file_paths()? {
        scan_file(root, &path, &targets, resolved, &mut planned)?;
    }
    refuse_visibility(resolved, request, &planned)?;
    refuse_missing_definition(&planned)?;
    refuse_language(&planned, request)?;
    planned.record_changes(&resolved.name, &request.new_name);
    Ok(planned)
}

/// Adds the reasons the store knows without a resolved edge.
fn reasons_of(
    store: &Store,
    resolved: &plan::Resolved,
    planned: &mut Planned,
) -> Result<(), Failure> {
    for kind in store.unplaced_ref_kinds(&resolved.name)? {
        if let Some(reason) = reason_for_kind(&kind) {
            planned.reasons.insert(reason);
        }
    }
    Ok(())
}

/// The completeness reason an unplaced reference kind names.
fn reason_for_kind(kind: &str) -> Option<&'static str> {
    match kind {
        "macro_arg" => Some("macro_arg"),
        "value_ref" => Some("value_reference"),
        _ => None,
    }
}

/// The identifier token the rename replaces, as one change.
fn change_of(site: &Site, old_name: &str, new_name: &str) -> plan::Change {
    let start = usize::try_from(site.byte).unwrap_or(usize::MAX);
    plan::Change {
        path: site.path.clone(),
        start,
        end: start.saturating_add(old_name.len()),
        insert: new_name.to_owned(),
    }
}

/// Refuses a no-op rename, which has nothing to plan.
fn refuse_noop(resolved: &plan::Resolved, request: &RenameRequest) -> Result<(), Failure> {
    if resolved.name == request.new_name {
        return Err(Failure::new(
            ErrorKind::Usage,
            "the new name is the old name",
        ));
    }
    Ok(())
}

/// Refuses a confidence outside `(0, 1]`, which no edge can satisfy.
fn validate_confidence(confidence: f64) -> Result<(), Failure> {
    if confidence > 0.0 && confidence <= 1.0 {
        return Ok(());
    }
    Err(Failure::new(
        ErrorKind::Usage,
        format!("--min-confidence must be above 0 and at most 1, not {confidence}"),
    ))
}

/// Refuses a name that cannot be an identifier in any of the three
/// languages.
fn validate_name(name: &str) -> Result<(), Failure> {
    if !is_identifier(name) {
        return Err(Failure::new(
            ErrorKind::Usage,
            format!("{name} is not an identifier"),
        ));
    }
    Ok(())
}

/// True for `[A-Za-z_][A-Za-z0-9_]*`.
fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Refuses a name another symbol in the same file already holds.
fn refuse_collision(
    store: &Store,
    resolved: &plan::Resolved,
    request: &RenameRequest,
) -> Result<(), Failure> {
    for row in store.symbol_spans()? {
        if row.path == resolved.path && row.name == request.new_name {
            return Err(Failure::new(
                ErrorKind::Ambiguous,
                format!(
                    "{} already names a symbol in {}",
                    request.new_name, row.path
                ),
            ));
        }
    }
    Ok(())
}

/// Refuses a new name a target file's language cannot hold: `type` is a Go
/// keyword, `async` a TypeScript one, `match` a Rust one.
fn refuse_language(planned: &Planned, request: &RenameRequest) -> Result<(), Failure> {
    for site in planned.applied() {
        let Some(lang) = language_of(&site.path) else {
            continue;
        };
        if is_keyword(lang, &request.new_name) {
            return Err(Failure::new(
                ErrorKind::Usage,
                format!("{} is a keyword in {}", request.new_name, site.path),
            ));
        }
    }
    Ok(())
}

/// True when `name` is reserved in `lang`.
fn is_keyword(lang: Lang, name: &str) -> bool {
    let words: &[&str] = match lang {
        Lang::Rust => RUST_KEYWORDS,
        Lang::Go => GO_KEYWORDS,
        Lang::TypeScript | Lang::Tsx => TS_KEYWORDS,
    };
    words.contains(&name)
}

/// Rust's reserved words.
const RUST_KEYWORDS: &[&str] = &[
    "as", "async", "await", "break", "const", "continue", "crate", "dyn", "else", "enum", "extern",
    "false", "fn", "for", "if", "impl", "in", "let", "loop", "match", "mod", "move", "mut", "pub",
    "ref", "return", "self", "Self", "static", "struct", "super", "trait", "true", "type",
    "unsafe", "use", "where", "while", "yield",
];

/// Go's reserved words.
const GO_KEYWORDS: &[&str] = &[
    "break",
    "case",
    "chan",
    "const",
    "continue",
    "default",
    "defer",
    "else",
    "fallthrough",
    "for",
    "func",
    "go",
    "goto",
    "if",
    "import",
    "interface",
    "map",
    "package",
    "range",
    "return",
    "select",
    "struct",
    "switch",
    "type",
    "var",
];

/// TypeScript's reserved words.
const TS_KEYWORDS: &[&str] = &[
    "as",
    "async",
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "declare",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "type",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
];

/// The byte offsets where each line starts, plus one past the end.
fn line_starts(src: &[u8]) -> Vec<usize> {
    let mut starts = vec![0];
    for (index, byte) in src.iter().enumerate() {
        if *byte == b'\n' {
            starts.push(index + 1);
        }
    }
    starts
}

/// The 1-based line the byte `offset` sits on.
fn line_at(starts: &[usize], offset: usize) -> u64 {
    let line = starts.partition_point(|start| *start <= offset);
    u64::try_from(line).unwrap_or(1).max(1)
}

/// The byte a call site's last segment starts at, when that segment is the
/// name being renamed.
///
/// `col` is the 1-based byte column of the callee's first token, and `text`
/// is the callee with whitespace removed, so the last segment's offset is
/// the text's length minus the segment's own.
fn expected_byte(starts: &[usize], site: &CallSite, name: &str) -> Option<usize> {
    if site.last_segment != name {
        return None;
    }
    let line = usize::try_from(site.line).ok()?.checked_sub(1)?;
    let start = *starts.get(line)?;
    let column = usize::try_from(site.col).ok()?.checked_sub(1)?;
    let tail = site.text.len().checked_sub(site.last_segment.len())?;
    Some(start.saturating_add(column).saturating_add(tail))
}

/// Scans one indexed file's tokens and lexical matches.
fn scan_file(
    root: &Path,
    path: &str,
    targets: &Targets,
    resolved: &plan::Resolved,
    planned: &mut Planned,
) -> Result<(), Failure> {
    let Some(lang) = language_of(path) else {
        return Ok(());
    };
    let Ok(source) = write::read_source(root, path) else {
        return Ok(());
    };
    let Some(tree) = parse(lang, &source.bytes) else {
        planned.reasons.insert("unparsed_file");
        return Ok(());
    };
    let starts = line_starts(&source.bytes);
    let expected = expected_bytes(&starts, targets.calls.get(path), &resolved.name);
    let imports = targets.imports.get(path);
    let mut verified: BTreeSet<usize> = BTreeSet::new();
    classify_tokens(
        &tree,
        &mut Scan {
            src: &source.bytes,
            path,
            resolved,
            expected: &expected,
            imports,
            planned,
            verified: &mut verified,
        },
    );
    if expected.iter().any(|byte| !verified.contains(byte)) {
        // The graph placed a call the parse could not confirm.
        planned.reasons.insert("unverified_ast_ref");
    }
    mark_lexical(path, &source.bytes, &starts, resolved, planned);
    Ok(())
}

/// The bytes a call site should land on, per file.
fn expected_bytes(starts: &[usize], sites: Option<&Vec<CallSite>>, name: &str) -> BTreeSet<usize> {
    sites
        .into_iter()
        .flatten()
        .filter_map(|site| expected_byte(starts, site, name))
        .collect()
}

/// What one file's scan needs beyond the token it is looking at.
struct Scan<'a> {
    /// The file's bytes.
    src: &'a [u8],
    /// Its repo-relative path.
    path: &'a str,
    /// The symbol being renamed.
    resolved: &'a plan::Resolved,
    /// The bytes the call graph placed for it in this file.
    expected: &'a BTreeSet<usize>,
    /// The lines whose statement may import this symbol.
    imports: Option<&'a BTreeSet<u64>>,
    /// The sites and reasons collected so far.
    planned: &'a mut Planned,
    /// The placed bytes a token was found at.
    verified: &'a mut BTreeSet<usize>,
}

/// Walks one parsed file, classifying every identifier token that spells the
/// old name.
fn classify_tokens(tree: &tree_sitter::Tree, scan: &mut Scan<'_>) {
    let mut cursor = tree.walk();
    let mut stack = vec![tree.root_node()];
    while let Some(node) = stack.pop() {
        if node.child_count() == 0 {
            consider(&node, scan);
            continue;
        }
        for child in node.children(&mut cursor) {
            stack.push(child);
        }
    }
}

/// Classifies one leaf token, when it spells the old name.
fn consider(node: &Node<'_>, scan: &mut Scan<'_>) {
    if node.kind() == "string_fragment" {
        dynamic_import(node, scan);
        return;
    }
    let Some(kind) = token_kind(node, scan) else {
        return;
    };
    record(node, scan, kind);
}

/// The kind of site an identifier token is, or none when the token does not
/// spell the old name.
fn token_kind(node: &Node<'_>, scan: &Scan<'_>) -> Option<&'static str> {
    if !node.kind().ends_with("identifier") {
        return None;
    }
    if token_text(node, scan.src) != Some(scan.resolved.name.as_str()) {
        return None;
    }
    Some(classify(node, scan))
}

/// What one token that spells the old name is.
fn classify(node: &Node<'_>, scan: &Scan<'_>) -> &'static str {
    if definition_token(node, scan.resolved) {
        return "definition";
    }
    if import_site(node, scan) {
        return "import";
    }
    if scan.expected.contains(&node.start_byte()) {
        return "reference";
    }
    "text_match"
}

/// Files one classified token, and the reason a lexical site is lexical.
fn record(node: &Node<'_>, scan: &mut Scan<'_>, kind: &'static str) {
    if kind == "reference" {
        scan.verified.insert(node.start_byte());
    }
    let site = site_of(node, scan.path);
    if kind != "text_match" {
        scan.planned.high.push(Site { kind, ..site });
        return;
    }
    if let Some(reason) = low_reason(node) {
        scan.planned.reasons.insert(reason);
    }
    scan.planned.low.push(site);
}

/// The reply row for one token.
fn site_of(node: &Node<'_>, path: &str) -> Site {
    Site {
        path: path.to_owned(),
        line: u64::try_from(node.start_position().row.saturating_add(1)).unwrap_or(0),
        byte: u64::try_from(node.start_byte()).unwrap_or(0),
        kind: "text_match",
    }
}

/// The outermost node inside the symbol's span that encloses `node`.
fn outer_in_span<'t>(node: Node<'t>, resolved: &plan::Resolved) -> Option<Node<'t>> {
    let mut outer = None;
    let mut current = node.parent();
    while let Some(ancestor) = current {
        if ancestor.start_byte() < resolved.start || ancestor.end_byte() > resolved.end {
            break;
        }
        outer = Some(ancestor);
        current = ancestor.parent();
    }
    outer
}

/// The identifiers a declaring node names.
fn name_nodes(node: Node<'_>) -> Vec<Node<'_>> {
    let mut cursor = node.walk();
    let mut names: Vec<Node<'_>> = node.children_by_field_name("name", &mut cursor).collect();
    if !names.is_empty() {
        return names;
    }
    // A Go declaration carries its names on a spec beneath it.
    let mut cursor = node.walk();
    for child in node.named_children(&mut cursor) {
        if matches!(child.kind(), "var_spec" | "const_spec" | "type_spec") {
            let mut spec_cursor = child.walk();
            names.extend(child.children_by_field_name("name", &mut spec_cursor));
        }
    }
    names
}

/// True when `node` is the one identifier the declaring node names — not a
/// parameter, a body identifier, or a shadowing local that merely shares the
/// name.
fn definition_token(node: &Node<'_>, resolved: &plan::Resolved) -> bool {
    let Some(outer) = outer_in_span(*node, resolved) else {
        return false;
    };
    name_nodes(outer)
        .iter()
        .any(|name| name.start_byte() == node.start_byte() && name.end_byte() == node.end_byte())
}

/// True when `node` is the imported side of a statement whose `import` edge
/// resolves to this symbol.
fn import_site(node: &Node<'_>, scan: &Scan<'_>) -> bool {
    let Some(statement) = enclosing_import(*node) else {
        return false;
    };
    let line = u64::try_from(statement.start_position().row.saturating_add(1)).unwrap_or(0);
    let scoped = scan.imports.is_some_and(|imports| imports.contains(&line));
    scoped && !in_alias(node, &statement)
}

/// The nearest `use`, `import` or re-`export` statement above `node`.
fn enclosing_import(node: Node<'_>) -> Option<Node<'_>> {
    let mut current = node.parent();
    while let Some(ancestor) = current {
        if is_import_node(ancestor.kind()) {
            return Some(ancestor);
        }
        current = ancestor.parent();
    }
    None
}

/// True when `node` sits in the `alias` field of any node between it and
/// `statement`, which would make it the local name rather than the imported
/// one.
fn in_alias(node: &Node<'_>, statement: &Node<'_>) -> bool {
    let mut current = node.parent();
    while let Some(ancestor) = current {
        if covers_alias(&ancestor, node) {
            return true;
        }
        if ancestor.id() == statement.id() {
            return false;
        }
        current = ancestor.parent();
    }
    false
}

/// True when `ancestor` aliases the span `node` sits in.
fn covers_alias(ancestor: &Node<'_>, node: &Node<'_>) -> bool {
    ancestor.child_by_field_name("alias").is_some_and(|alias| {
        alias.start_byte() <= node.start_byte() && node.end_byte() <= alias.end_byte()
    })
}

/// The node kinds an import statement is built from, per language.
fn is_import_node(kind: &str) -> bool {
    matches!(
        kind,
        "use_declaration"
            | "extern_crate_declaration"
            | "import_declaration"
            | "import_statement"
            | "export_statement"
    )
}

/// Why a lexical site is lexical, when the catalogue names a reason.
fn low_reason(node: &Node<'_>) -> Option<&'static str> {
    let mut current = Some(*node);
    while let Some(ancestor) = current {
        if let Some(reason) = ancestor_reason(&ancestor) {
            return Some(reason);
        }
        current = ancestor.parent();
    }
    None
}

/// The reason one ancestor gives a lexical site, when it gives one.
fn ancestor_reason(node: &Node<'_>) -> Option<&'static str> {
    let kind = node.kind();
    if is_macro_node(kind) {
        return Some("macro_arg");
    }
    if is_value_reference(kind) {
        return Some("value_reference");
    }
    None
}

/// True for the node kinds a macro's tokens sit in.
fn is_macro_node(kind: &str) -> bool {
    matches!(kind, "token_tree" | "macro_invocation" | "macro_definition")
}

/// True for the node kinds that read a name as a value.
fn is_value_reference(kind: &str) -> bool {
    kind.starts_with("shorthand_property") || kind.starts_with("jsx") || kind == "pair_pattern"
}

/// Records a dynamic `import()` of the old name as a lexical site, matching
/// a module path whose last segment is the name.
fn dynamic_import(node: &Node<'_>, scan: &mut Scan<'_>) {
    let Some(text) = token_text(node, scan.src) else {
        return;
    };
    if leaf_of(text) != scan.resolved.name || !is_import_argument(node, scan) {
        return;
    }
    scan.planned.reasons.insert("typescript_dynamic_import");
    let site = site_of(node, scan.path);
    scan.planned.low.push(site);
}

/// True when `node` is an argument of a `call_expression` whose callee is
/// `import`.
fn is_import_argument(node: &Node<'_>, scan: &Scan<'_>) -> bool {
    let mut current = node.parent();
    while let Some(ancestor) = current {
        let kind = ancestor.kind();
        if kind == "call_expression" {
            return ancestor
                .child_by_field_name("function")
                .and_then(|callee| token_text(&callee, scan.src))
                .is_some_and(|callee| callee == "import");
        }
        if matches!(kind, "expression_statement" | "program" | "statement_block") {
            return false;
        }
        current = ancestor.parent();
    }
    false
}

/// Adds every remaining whole-identifier occurrence of the old name as a
/// lexical site: comments, docstrings, strings and anything else the parse
/// did not already claim.
fn mark_lexical(
    path: &str,
    src: &[u8],
    starts: &[usize],
    resolved: &plan::Resolved,
    planned: &mut Planned,
) {
    let name = resolved.name.as_bytes();
    let mut claimed: BTreeSet<u64> = planned
        .high
        .iter()
        .chain(planned.low.iter())
        .filter(|site| site.path == path)
        .map(|site| site.byte)
        .collect();
    let mut from = 0;
    while let Some(found) = find(src, name, from) {
        from = found + name.len().max(1);
        if !is_whole_identifier(src, found, name.len()) {
            continue;
        }
        let byte = u64::try_from(found).unwrap_or(u64::MAX);
        if !claimed.insert(byte) {
            continue;
        }
        planned.low.push(Site {
            path: path.to_owned(),
            line: line_at(starts, found),
            byte,
            kind: "text_match",
        });
    }
}

/// The first occurrence of `needle` in `haystack` at or after `from`.
fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= haystack.len() {
        return None;
    }
    let last = haystack.len().checked_sub(needle.len())?;
    (from..=last).find(|start| haystack.get(*start..start + needle.len()) == Some(needle))
}

/// True when the occurrence at `at` is not part of a longer identifier.
fn is_whole_identifier(src: &[u8], at: usize, len: usize) -> bool {
    let before = at.checked_sub(1).and_then(|index| src.get(index));
    let after = src.get(at + len);
    let word = |byte: Option<&u8>| byte.is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_');
    !word(before) && !word(after)
}

/// The text of a leaf node, when it is UTF-8.
fn token_text<'a>(node: &Node<'_>, src: &'a [u8]) -> Option<&'a str> {
    src.get(node.start_byte()..node.end_byte())
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
}

/// Refuses a Go leading-case change, which changes what the package
/// exports, unless the caller allowed it.
fn refuse_visibility(
    resolved: &plan::Resolved,
    request: &RenameRequest,
    planned: &Planned,
) -> Result<(), Failure> {
    if request.allow_visibility_change {
        return Ok(());
    }
    let go = planned.applied().any(|site| site.path.ends_with(".go"));
    if go && exports_differ(&resolved.name, &request.new_name) {
        return Err(Failure::new(
            ErrorKind::Usage,
            "renaming across Go exportedness needs --allow-visibility-change",
        ));
    }
    Ok(())
}

/// True when the first character's case differs, which for Go is a
/// visibility flip.
fn exports_differ(old: &str, new: &str) -> bool {
    let upper = |name: &str| name.chars().next().is_some_and(char::is_uppercase);
    upper(old) != upper(new)
}

/// Refuses a rename that never found the definition token.
fn refuse_missing_definition(planned: &Planned) -> Result<(), Failure> {
    if planned.high.iter().any(|site| site.kind == "definition") {
        return Ok(());
    }
    Err(Failure::new(
        ErrorKind::Usage,
        "the definition token could not be verified; reindex first",
    ))
}

/// One language a rename may need to parse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Go,
    TypeScript,
    Tsx,
}

/// The language a path's extension names, or none for one the index keeps
/// but does not parse.
fn language_of(path: &str) -> Option<Lang> {
    let ext = path.rsplit('.').next()?;
    match ext {
        "rs" => Some(Lang::Rust),
        "go" => Some(Lang::Go),
        "tsx" | "jsx" => Some(Lang::Tsx),
        "ts" | "mts" | "cts" | "js" | "mjs" | "cjs" => Some(Lang::TypeScript),
        _ => None,
    }
}

/// Parses `src` as `lang`.
fn parse(lang: Lang, src: &[u8]) -> Option<tree_sitter::Tree> {
    let language = match lang {
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::Go => tree_sitter_go::LANGUAGE.into(),
        Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
        Lang::Tsx => tree_sitter_typescript::LANGUAGE_TSX.into(),
    };
    let mut parser = Parser::new();
    parser.set_language(&language).ok()?;
    parser.parse(src, None)
}

/// Builds the reply, writing the files when `--apply` asked for it.
fn write_outcome(
    root: &Path,
    store: &Store,
    dir: &Path,
    planned: &Planned,
    request: &RenameRequest,
    detail: &phantom_fractal_store::SymbolDetail,
) -> Result<RenameOutcome, Failure> {
    let plans = if planned.changes.is_empty() {
        Vec::new()
    } else if request.apply {
        group(root, store, &planned.changes)?
    } else {
        group_preview(root, store, &planned.changes)?
    };
    let run = apply::Run {
        operation: "rename",
        preview: !request.apply,
    };
    let written = apply::apply(root, store, dir, &plans, run)?;
    Ok(RenameOutcome {
        applied: request.apply,
        old_name: detail.name.clone(),
        new_name: request.new_name.clone(),
        path: detail.path.clone(),
        kind: detail.kind.clone(),
        completeness: planned.completeness(),
        files: written.files.len(),
        bytes_before: written.bytes_before,
        bytes_after: written.bytes_after,
        checkpoint: written.checkpoint,
        reindexed: false,
        high: planned.high.clone(),
        low: planned.low.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A test's expectation: `true` passes, `false` answers the message.
    /// A test's expectation: a false condition answers the message.
    macro_rules! ensure {
        ($condition:expr, $failure:expr $(,)?) => {
            if !$condition {
                return Err($failure().into());
            }
        };
    }

    /// The envelope line a failure answers, for a message.
    fn describe(failure: Failure) -> String {
        let (json, _) = ops::envelope::<()>(Err(failure));
        json.unwrap_or_default()
    }

    /// The kind a failure envelope carries.
    fn kind_of(failure: Failure) -> Result<String, Box<dyn std::error::Error>> {
        let envelope: serde_json::Value = serde_json::from_str(&describe(failure))?;
        Ok(envelope
            .get("error")
            .and_then(|error| error.get("kind"))
            .and_then(serde_json::Value::as_str)
            .ok_or("no kind in the envelope")?
            .to_owned())
    }

    /// A resolved span the token rules can read.
    fn span(name: &str, path: &str, start: usize, end: usize) -> plan::Resolved {
        plan::Resolved {
            id: 0,
            name: name.to_owned(),
            path: path.to_owned(),
            start,
            end,
        }
    }

    /// A request whose fields only the name rules read.
    fn request(new_name: &str) -> RenameRequest {
        RenameRequest {
            symbol: "alpha".to_owned(),
            new_name: new_name.to_owned(),
            apply: false,
            lexical: Lexical::Skip,
            min_confidence: MIN_CONFIDENCE_DEFAULT,
            allow_visibility_change: false,
            reindex: false,
            repo: PathBuf::from("."),
        }
    }

    /// The first node of `kind`, depth first.
    fn node_of_kind<'t>(tree: &'t tree_sitter::Tree, kind: &str) -> Option<Node<'t>> {
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            if node.kind() == kind {
                return Some(node);
            }
            let mut cursor = node.walk();
            stack.extend(node.children(&mut cursor));
        }
        None
    }

    /// Every leaf whose text is `wanted`, in source order.
    fn named_leaves<'t>(tree: &'t tree_sitter::Tree, src: &[u8], wanted: &str) -> Vec<Node<'t>> {
        let mut found = Vec::new();
        let mut stack = vec![tree.root_node()];
        while let Some(node) = stack.pop() {
            if node.child_count() == 0 {
                if token_text(&node, src) == Some(wanted) {
                    found.push(node);
                }
                continue;
            }
            let mut cursor = node.walk();
            stack.extend(node.children(&mut cursor));
        }
        found.sort_by_key(|node| node.start_byte());
        found
    }

    /// The first string fragment, which a dynamic import puts a path in.
    fn string_fragment<'t>(tree: &'t tree_sitter::Tree) -> Option<Node<'t>> {
        node_of_kind(tree, "string_fragment")
    }

    /// One lexical site, for a plan that holds nothing else.
    fn low_site() -> Site {
        Site {
            path: "a.rs".to_owned(),
            line: 1,
            byte: 0,
            kind: "text_match",
        }
    }

    /// A scan over `src`, with the expected bytes and the plan it fills.
    fn scan_of<'a>(
        src: &'a [u8],
        resolved: &'a plan::Resolved,
        expected: &'a BTreeSet<usize>,
        planned: &'a mut Planned,
        verified: &'a mut BTreeSet<usize>,
    ) -> Scan<'a> {
        Scan {
            src,
            path: "a.rs",
            resolved,
            expected,
            imports: None,
            planned,
            verified,
        }
    }

    #[test]
    fn an_identifier_is_the_only_name_shape_allowed() {
        assert!(is_identifier("alpha"));
        assert!(is_identifier("_x1"));
        assert!(!is_identifier(""));
        assert!(!is_identifier("1abc"));
        assert!(!is_identifier("a-b"));
        assert!(!is_identifier("a b"));
    }

    #[test]
    fn a_confidence_outside_the_range_is_refused() {
        assert!(validate_confidence(0.8).is_ok());
        assert!(validate_confidence(1.0).is_ok());
        assert!(validate_confidence(0.0).is_err());
        assert!(validate_confidence(-0.5).is_err());
        assert!(validate_confidence(1.5).is_err());
        assert!(validate_confidence(f64::NAN).is_err());
    }

    #[test]
    fn a_path_names_its_language() {
        assert_eq!(language_of("src/a.rs"), Some(Lang::Rust));
        assert_eq!(language_of("a.go"), Some(Lang::Go));
        assert_eq!(language_of("a.tsx"), Some(Lang::Tsx));
        assert_eq!(language_of("a.ts"), Some(Lang::TypeScript));
        assert_eq!(language_of("README.md"), None);
    }

    #[test]
    fn an_imported_path_names_its_leaf() {
        assert_eq!(leaf_of("crate::one::alpha"), "alpha");
        assert_eq!(leaf_of("./foo.ts"), "foo");
        assert_eq!(leaf_of("alpha"), "alpha");
        assert_eq!(leaf_of("a.b"), "a.b");
        assert_eq!(leaf_of("./a.b.ts"), "a.b");
    }

    #[test]
    fn a_line_index_places_an_offset() {
        let starts = line_starts(b"ab\ncd\n");
        assert_eq!(starts, vec![0, 3, 6]);
        assert_eq!(line_at(&starts, 0), 1);
        assert_eq!(line_at(&starts, 3), 2);
        assert_eq!(line_at(&starts, 6), 3);
    }

    #[test]
    fn a_placed_site_answers_its_last_segment_byte() {
        let starts = line_starts(b"    let foo = a::foo();\n");
        let site = CallSite {
            file: "a.rs".to_owned(),
            line: 1,
            col: 15,
            text: "a::foo".to_owned(),
            last_segment: "foo".to_owned(),
            confidence: 1.0,
        };
        assert_eq!(expected_byte(&starts, &site, "foo"), Some(17));
        assert_eq!(expected_byte(&starts, &site, "bar"), None);
    }

    #[test]
    fn a_whole_identifier_is_not_a_substring() {
        assert!(is_whole_identifier(b" alpha ", 1, 5));
        assert!(!is_whole_identifier(b"xalpha ", 1, 5));
        assert!(!is_whole_identifier(b" alpha_x", 1, 5));
        assert_eq!(find(b"alpha alpha", b"alpha", 1), Some(6));
    }

    #[test]
    fn a_plan_names_the_lexical_sites_it_left() {
        let mut plan = Planned::new(Lexical::Skip);
        plan.low.push(low_site());
        let left = plan.completeness();
        assert!(!left.exact, "{left:?}");
        assert!(
            left.reasons.contains(&"unapplied_text_match_sites"),
            "{left:?}"
        );
        let written = Planned::new(Lexical::Write).completeness();
        assert!(written.exact, "{written:?}");
        assert!(written.reasons.is_empty(), "{written:?}");
    }

    #[test]
    fn a_threshold_keeps_its_own_confidence_and_drops_less() {
        let site = |confidence: f64, file: &str| CallSite {
            file: file.to_owned(),
            line: 1,
            col: 1,
            text: "pick".to_owned(),
            last_segment: "pick".to_owned(),
            confidence,
        };
        let (kept, dropped) = split_by_confidence(vec![site(0.9, "a.rs"), site(0.5, "b.rs")], 0.8);
        assert_eq!(dropped, 1, "{kept:?}");
        assert_eq!(kept.len(), 1, "{kept:?}");
        assert!(kept.contains_key("a.rs"), "{kept:?}");
        let (kept, dropped) = split_by_confidence(vec![site(0.8, "a.rs")], 0.8);
        assert_eq!(dropped, 0, "{kept:?}");
        assert_eq!(kept.len(), 1, "a site at the threshold is kept");
    }

    #[test]
    fn an_unplaced_kind_names_its_reason() {
        assert_eq!(reason_for_kind("macro_arg"), Some("macro_arg"));
        assert_eq!(reason_for_kind("value_ref"), Some("value_reference"));
        assert_eq!(reason_for_kind("call"), None);
        assert_eq!(reason_for_kind(""), None);
    }

    #[test]
    fn a_noop_rename_is_refused() -> Result<(), Box<dyn std::error::Error>> {
        let resolved = span("alpha", "a.rs", 0, 5);
        let failure = refuse_noop(&resolved, &request("alpha"));
        ensure!(failure.is_err(), || "the old name was accepted".to_owned(),);
        ensure!(
            failure.err().map(kind_of).transpose()?.as_deref() == Some("usage"),
            || "the refusal is not a usage failure".to_owned(),
        );
        ensure!(refuse_noop(&resolved, &request("gamma")).is_ok(), || {
            "a real rename was refused".to_owned()
        },);
        Ok(())
    }

    #[test]
    fn a_reference_is_verified_and_a_plain_name_is_low() -> Result<(), Box<dyn std::error::Error>> {
        let src = b"fn alpha() -> u8 { alpha() }\n";
        let tree = parse(Lang::Rust, src).ok_or("the probe source parses")?;
        let resolved = span("alpha", "a.rs", 0, tree.root_node().end_byte());
        let token = named_leaves(&tree, src, "alpha")
            .into_iter()
            .next()
            .ok_or("the probe has an alpha")?;
        let expected: BTreeSet<usize> = [token.start_byte()].into_iter().collect();
        let mut verified = BTreeSet::new();
        {
            let mut planned = Planned::new(Lexical::Skip);
            let mut scan = scan_of(src, &resolved, &expected, &mut planned, &mut verified);
            record(&token, &mut scan, "reference");
            ensure!(scan.verified.contains(&token.start_byte()), || {
                "the reference was not verified".to_owned()
            },);
            ensure!(scan.planned.high.len() == 1, || format!(
                "{:?}",
                scan.planned.high
            ),);
        }
        verified.clear();
        let empty: BTreeSet<usize> = BTreeSet::new();
        let mut planned = Planned::new(Lexical::Skip);
        let mut scan = scan_of(src, &resolved, &empty, &mut planned, &mut verified);
        record(&token, &mut scan, "text_match");
        ensure!(scan.verified.is_empty(), || "a lexical site was verified"
            .to_owned(),);
        ensure!(scan.planned.low.len() == 1, || format!(
            "{:?}",
            scan.planned.low
        ),);
        ensure!(scan.planned.high.is_empty(), || {
            "a lexical site was recorded as high".to_owned()
        },);
        Ok(())
    }

    #[test]
    fn a_declaring_node_names_its_token() -> Result<(), Box<dyn std::error::Error>> {
        let rust = b"fn alpha() -> u8 {\n    let alpha = 1;\n    alpha\n}\n";
        let tree = parse(Lang::Rust, rust).ok_or("the probe source parses")?;
        let function = node_of_kind(&tree, "function_item").ok_or("a function item")?;
        let resolved = span("alpha", "a.rs", function.start_byte(), function.end_byte());
        let tokens = named_leaves(&tree, rust, "alpha");
        ensure!(tokens.len() == 3, || format!("{} tokens", tokens.len()));
        let declared = tokens.first().ok_or("a declared name")?;
        let shadow = tokens.get(1).ok_or("a shadowing local")?;
        let read = tokens.get(2).ok_or("a body read")?;
        ensure!(definition_token(declared, &resolved), || {
            "the declared name was not a definition".to_owned()
        },);
        ensure!(!definition_token(shadow, &resolved), || {
            "a shadowing local was a definition".to_owned()
        },);
        ensure!(!definition_token(read, &resolved), || {
            "a body read was a definition".to_owned()
        },);

        Ok(())
    }

    /// G3-2: a Go multi-name spec names every name, not just the first.
    #[test]
    fn a_go_multi_name_spec_names_every_name() -> Result<(), Box<dyn std::error::Error>> {
        let go = b"var a, b = 1, 2\n";
        let tree = parse(Lang::Go, go).ok_or("the probe source parses")?;
        let declaration = node_of_kind(&tree, "var_declaration").ok_or("a var declaration")?;
        let names: Vec<String> = name_nodes(declaration)
            .iter()
            .filter_map(|node| token_text(node, go))
            .map(str::to_owned)
            .collect();
        ensure!(names == vec!["a".to_owned(), "b".to_owned()], || format!(
            "{names:?}"
        ));
        let span_of = span(
            "b",
            "a.go",
            declaration.start_byte(),
            declaration.end_byte(),
        );
        let second = named_leaves(&tree, go, "b")
            .into_iter()
            .next()
            .ok_or("a token named b")?;
        ensure!(definition_token(&second, &span_of), || {
            "a multi-name spec did not name its second token".to_owned()
        },);
        Ok(())
    }

    #[test]
    fn an_alias_is_not_the_imported_name() -> Result<(), Box<dyn std::error::Error>> {
        let ts = b"import { Foo as Bar, Other as Foo } from \"./a\";\n";
        let tree = parse(Lang::TypeScript, ts).ok_or("the probe source parses")?;
        let foos = named_leaves(&tree, ts, "Foo");
        ensure!(foos.len() == 2, || format!("{} tokens", foos.len()));
        let imported = foos.first().ok_or("the imported name")?;
        let alias = foos.get(1).ok_or("the alias")?;
        let statement = enclosing_import(*imported).ok_or("an import statement")?;
        ensure!(!in_alias(imported, &statement), || {
            "the imported name was read as an alias".to_owned()
        },);
        ensure!(in_alias(alias, &statement), || {
            "the alias was not read as one".to_owned()
        },);
        let specifier = node_of_kind(&tree, "import_specifier").ok_or("an import specifier")?;
        ensure!(covers_alias(&specifier, alias), || {
            "the specifier did not cover its alias".to_owned()
        },);
        let other = named_leaves(&tree, ts, "Other")
            .into_iter()
            .next()
            .ok_or("a token named Other")?;
        ensure!(!covers_alias(&specifier, &other), || {
            "the specifier covered a name past its alias".to_owned()
        },);

        Ok(())
    }

    /// G3-1: the imported side of a named line is a site; an alias that
    /// spells the name is not, and a line the store never named is not
    /// either.
    #[test]
    fn an_import_site_is_the_imported_side_of_a_named_line()
    -> Result<(), Box<dyn std::error::Error>> {
        let ts = b"import { Foo as Bar, Other as Foo } from \"./a\";\n";
        let tree = parse(Lang::TypeScript, ts).ok_or("the probe source parses")?;
        let foos = named_leaves(&tree, ts, "Foo");
        let imported = foos.first().ok_or("the imported name")?;
        let alias = foos.get(1).ok_or("the alias")?;
        let resolved = span("Foo", "a.ts", 0, ts.len());
        let named: BTreeSet<u64> = [1].into_iter().collect();
        let unnamed: BTreeSet<u64> = BTreeSet::new();
        let no_bytes: BTreeSet<usize> = BTreeSet::new();
        let mut planned = Planned::new(Lexical::Skip);
        let mut verified = BTreeSet::new();
        let mut scan = scan_of(ts, &resolved, &no_bytes, &mut planned, &mut verified);
        scan.imports = Some(&named);
        ensure!(import_site(imported, &scan), || {
            "the imported side was not a site".to_owned()
        });
        ensure!(!import_site(alias, &scan), || {
            "an alias was a site".to_owned()
        });
        scan.imports = Some(&unnamed);
        ensure!(!import_site(imported, &scan), || {
            "an unnamed line was a site".to_owned()
        });
        Ok(())
    }

    /// G3-1: a Rust `use ... as` path is not its alias either.
    #[test]
    fn a_rust_use_path_is_not_an_alias() -> Result<(), Box<dyn std::error::Error>> {
        let rust = b"use a::Foo as Bar;\n";
        let tree = parse(Lang::Rust, rust).ok_or("the probe source parses")?;
        let statement = node_of_kind(&tree, "use_declaration").ok_or("a use declaration")?;
        let path_name = named_leaves(&tree, rust, "Foo")
            .into_iter()
            .next()
            .ok_or("a token named Foo")?;
        let alias_name = named_leaves(&tree, rust, "Bar")
            .into_iter()
            .next()
            .ok_or("a token named Bar")?;
        ensure!(!in_alias(&path_name, &statement), || {
            "a use path was read as an alias".to_owned()
        },);
        ensure!(in_alias(&alias_name, &statement), || {
            "a use alias was not read as one".to_owned()
        },);
        Ok(())
    }

    #[test]
    fn an_ancestor_names_a_lexical_reason() -> Result<(), Box<dyn std::error::Error>> {
        let rust = b"fn f() { probe!(xyz); }\n";
        let tree = parse(Lang::Rust, rust).ok_or("the probe source parses")?;
        let xyz = named_leaves(&tree, rust, "xyz")
            .into_iter()
            .next()
            .ok_or("a token named xyz")?;
        ensure!(low_reason(&xyz) == Some("macro_arg"), || {
            "a macro token named no reason".to_owned()
        });
        let plain = named_leaves(&tree, rust, "f")
            .into_iter()
            .next()
            .ok_or("a token named f")?;
        ensure!(low_reason(&plain).is_none(), || {
            "a plain name named a reason".to_owned()
        });

        let ts = b"const o = { xyz };\n";
        let tree = parse(Lang::TypeScript, ts).ok_or("the probe source parses")?;
        let shorthand = named_leaves(&tree, ts, "xyz")
            .into_iter()
            .next()
            .ok_or("a token named xyz")?;
        ensure!(
            ancestor_reason(&shorthand) == Some("value_reference"),
            || "a shorthand named no reason".to_owned()
        );
        Ok(())
    }

    #[test]
    fn a_value_reference_kind_is_named() {
        for kind in [
            "shorthand_property_identifier",
            "shorthand_property_identifier_pattern",
            "jsx_opening_element",
            "jsx_self_closing_element",
            "pair_pattern",
        ] {
            assert!(is_value_reference(kind), "{kind}");
        }
        for kind in ["identifier", "call_expression", "field_expression"] {
            assert!(!is_value_reference(kind), "{kind}");
        }
        assert!(is_macro_node("token_tree"), "a macro token tree");
        assert!(!is_macro_node("token"), "no macro node");
    }

    #[test]
    fn a_dynamic_import_is_a_lexical_site() -> Result<(), Box<dyn std::error::Error>> {
        let ts = b"const m = import(\"./foo\");\n";
        let tree = parse(Lang::TypeScript, ts).ok_or("the probe source parses")?;
        let resolved = span("foo", "a.ts", 0, ts.len());
        let fragment = string_fragment(&tree).ok_or("a string fragment")?;
        let empty: BTreeSet<usize> = BTreeSet::new();
        let mut verified = BTreeSet::new();
        let mut planned = Planned::new(Lexical::Skip);
        {
            let mut scan = scan_of(ts, &resolved, &empty, &mut planned, &mut verified);
            dynamic_import(&fragment, &mut scan);
        }
        ensure!(
            planned.reasons.contains("typescript_dynamic_import"),
            || format!("{:?}", planned.reasons),
        );
        ensure!(planned.low.len() == 1, || format!("{:?}", planned.low));

        let plain = b"const m = \"./foo\";\n";
        let tree = parse(Lang::TypeScript, plain).ok_or("the probe source parses")?;
        let fragment = string_fragment(&tree).ok_or("a string fragment")?;
        let mut verified = BTreeSet::new();
        let mut planned = Planned::new(Lexical::Skip);
        {
            let mut scan = scan_of(plain, &resolved, &empty, &mut planned, &mut verified);
            dynamic_import(&fragment, &mut scan);
        }
        ensure!(planned.reasons.is_empty(), || {
            format!(
                "a plain string was read as an import: {:?}",
                planned.reasons
            )
        },);
        Ok(())
    }

    #[test]
    fn a_search_of_nothing_finds_nothing() {
        assert_eq!(find(b"alpha", b"", 0), None, "an empty needle");
        assert_eq!(find(b"alpha", b"a", 5), None, "a start past the end");
        assert_eq!(find(b"alpha", b"a", 6), None, "a start past the end");
        assert_eq!(find(b"alpha", b"ph", 0), Some(2), "a real needle");
        assert_eq!(find(b"alpha", b"a", 4), Some(4), "the last byte");
    }

    #[test]
    fn an_exportedness_flip_is_a_leading_case_change() {
        assert!(exports_differ("foo", "Foo"), "lower to upper");
        assert!(exports_differ("Foo", "foo"), "upper to lower");
        assert!(!exports_differ("foo", "bar"), "lower to lower");
        assert!(!exports_differ("Foo", "Bar"), "upper to upper");
    }

    #[test]
    fn a_plan_without_a_definition_is_refused() -> Result<(), Box<dyn std::error::Error>> {
        let mut missing = Planned::new(Lexical::Skip);
        missing.high.push(Site {
            path: "a.rs".to_owned(),
            line: 1,
            byte: 0,
            kind: "reference",
        });
        let failure = refuse_missing_definition(&missing);
        ensure!(failure.is_err(), || "a plan without a definition passed"
            .to_owned(),);
        ensure!(
            failure.err().map(kind_of).transpose()?.as_deref() == Some("usage"),
            || "the refusal is not a usage failure".to_owned(),
        );
        let mut found = Planned::new(Lexical::Skip);
        found.high.push(Site {
            path: "a.rs".to_owned(),
            line: 1,
            byte: 0,
            kind: "definition",
        });
        ensure!(refuse_missing_definition(&found).is_ok(), || {
            "a plan with a definition was refused".to_owned()
        },);
        Ok(())
    }

    /// The id of the stored symbol named `name`.
    fn symbol_id(
        input: &phantom_fractal_lang::ResolveInput,
        name: &str,
    ) -> Result<i64, Box<dyn std::error::Error>> {
        input
            .symbols
            .iter()
            .find(|symbol| symbol.name == name)
            .map(|symbol| symbol.id)
            .ok_or_else(|| format!("no symbol {name}").into())
    }

    /// A store whose `pick` is called twice, at 0.9 and at 0.5.
    fn store_with_two_call_sites(
        dir: &std::path::Path,
    ) -> Result<(Store, i64), Box<dyn std::error::Error>> {
        let mut store = Store::open(&dir.join("graph.db"))?;
        let language = phantom_fractal_lang_rust::RustLanguage::new()?;
        store.put_source(
            "src/a.rs",
            "pub fn pick() -> u8 { 1 }\npub fn outer() { pick(); }\npub fn other() { pick(); }\n",
            0,
            &language,
        )?;
        let input = store.resolve_input()?;
        let pick = symbol_id(&input, "pick")?;
        let outer = symbol_id(&input, "outer")?;
        let other = symbol_id(&input, "other")?;
        let calls: Vec<i64> = input
            .refs
            .iter()
            .filter(|reference| reference.text == "pick" && reference.from.is_some())
            .map(|reference| reference.id)
            .collect();
        let first = *calls.first().ok_or("a call ref")?;
        let second = *calls.get(1).ok_or("a second call ref")?;
        store.replace_edges(&[
            phantom_fractal_lang::Edge {
                ref_id: first,
                source: outer,
                target: pick,
                confidence: 0.9,
                reason: phantom_fractal_lang::Reason::PathExact,
            },
            phantom_fractal_lang::Edge {
                ref_id: second,
                source: other,
                target: pick,
                confidence: 0.5,
                reason: phantom_fractal_lang::Reason::PathExact,
            },
        ])?;
        Ok((store, pick))
    }

    #[test]
    fn a_store_read_keeps_its_own_confidence_and_drops_less()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir =
            std::env::temp_dir().join(format!("phantom-rename-threshold-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let (store, pick) = store_with_two_call_sites(&dir)?;
        let (kept, dropped) = call_targets(&store, pick, 0.8).map_err(describe)?;
        ensure!(dropped == 1, || format!("{dropped} dropped"));
        ensure!(kept.len() == 1, || format!("{kept:?}"));
        ensure!(kept.contains_key("src/a.rs"), || format!("{kept:?}"));
        let (kept, dropped) = call_targets(&store, pick, 0.95).map_err(describe)?;
        ensure!(dropped == 2, || format!("{dropped} dropped"));
        ensure!(kept.is_empty(), || format!("{kept:?}"));
        drop(store);
        std::fs::remove_dir_all(&dir).ok();
        Ok(())
    }

    #[test]
    fn a_store_row_names_a_macro_argument() -> Result<(), Box<dyn std::error::Error>> {
        let dir =
            std::env::temp_dir().join(format!("phantom-rename-reasons-{}", std::process::id()));
        std::fs::create_dir_all(&dir)?;
        let mut store = Store::open(&dir.join("graph.db"))?;
        let language = phantom_fractal_lang_rust::RustLanguage::new()?;
        store.put_source(
            "src/a.rs",
            "pub fn pick() -> u8 { 1 }\npub fn outer() { probe!(pick()); }\n",
            0,
            &language,
        )?;
        let resolved = span("pick", "src/a.rs", 0, 0);
        let mut planned = Planned::new(Lexical::Skip);
        reasons_of(&store, &resolved, &mut planned).map_err(describe)?;
        ensure!(planned.reasons.contains("macro_arg"), || format!(
            "{:?}",
            planned.reasons
        ),);
        ensure!(!planned.reasons.contains("value_reference"), || {
            "a macro argument claimed a value reference".to_owned()
        },);
        drop(store);
        std::fs::remove_dir_all(&dir).ok();
        Ok(())
    }
}
