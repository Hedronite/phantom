//! `edit rename`: a preview-first, AST-verified rename (SPEC-w22 G3a).
//!
//! Nothing here trusts a name match on its own. The definition is the
//! identifier token inside the symbol's stored span, an import site is the
//! identifier token inside a `use` or `import` statement, and a reference
//! site is a token on a line the call graph already resolved to this
//! symbol at or above `--min-confidence`. Everything else that spells the
//! old name — a comment, a docstring, a macro argument, a TypeScript
//! shorthand property — is a `text_match`, and it is never written unless
//! `--include-text` asks for it.
//!
//! Byte offsets come from the parse, which is why a multibyte line before
//! a site cannot shift the edit: tree-sitter reports bytes, and every
//! change is spliced by byte. The reply says `exact: false` with a named
//! reason whenever the answer could be incomplete, rather than implying a
//! precision it does not have.
//!
//! With `--apply` the changes go through G2's checkpoint engine under one
//! writer lock, so a rename is one checkpoint and one undo.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use phantom_fractal_proto::ErrorKind;
use phantom_fractal_store::{Store, WriterLock};
use serde::Serialize;
use tree_sitter::{Node, Parser};

use crate::ops::{self, Failure, Reply};

use super::{apply, checkpoint_dir, group, plan, require_fresh, require_index, write};

/// The default `--min-confidence`, as the command line spells it.
pub(crate) const MIN_CONFIDENCE_DEFAULT: f64 = 0.8;

/// What one `edit rename` asks for.
#[derive(Debug)]
pub(crate) struct RenameRequest {
    /// The symbol to rename.
    pub(crate) symbol: String,
    /// The name it becomes.
    pub(crate) new_name: String,
    /// Write the changes, instead of previewing them.
    pub(crate) apply: bool,
    /// Also rewrite `text_match` sites.
    pub(crate) include_text: bool,
    /// Lowest edge confidence a reference site may have.
    pub(crate) min_confidence: f64,
    /// Allow a Go leading-case change.
    pub(crate) allow_visibility_change: bool,
    /// Reindex after applying.
    pub(crate) reindex: bool,
    /// The tree that was indexed.
    pub(crate) repo: std::path::PathBuf,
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
}

impl Planned {
    fn completeness(&self, include_text: bool) -> Completeness {
        let mut reasons = self.reasons.clone();
        if !include_text && !self.low.is_empty() {
            reasons.insert("unapplied_text_match_sites");
        }
        Completeness {
            exact: reasons.is_empty(),
            reasons: reasons.into_iter().collect(),
        }
    }
}

/// Runs one rename: a preview by default, the write under `--apply`.
///
/// # Errors
///
/// Returns a usage failure for a name the target language cannot hold, a
/// no-op, a collision, a Go visibility flip without permission, a stale
/// index, or a write that failed after its rollback; a not-found failure
/// for an unknown symbol; and a lock-held failure when another writer
/// holds the index.
pub(crate) fn dispatch_rename(request: &RenameRequest) -> Result<Reply<RenameOutcome>, Failure> {
    let root = ops::canonical_repo(&request.repo)?;
    require_index(&root)?;
    let dir = checkpoint_dir(&root)?;
    let database = apply::database_of(&root);
    let lock = WriterLock::acquire(&database)?;
    let mut store = Store::open(&database)?;
    let mut rescued = false;
    if let Err(stale) = require_fresh(&root, &store) {
        if !request.reindex {
            return Err(stale);
        }
        ops::index_locked(&root, &mut store, phantom_fractal_git::Window::default())?;
        rescued = true;
    }
    let resolved = plan::resolve(&store, &request.symbol)?;
    let detail = symbol_detail(&store, resolved.id)?;
    let planned = planned(&root, &store, &resolved, request)?;
    let mut outcome = write_outcome(&root, &store, &dir, &planned, request, &detail)?;
    outcome.reindexed = rescued;
    if request.apply && request.reindex {
        ops::index_locked(&root, &mut store, phantom_fractal_git::Window::default())?;
        outcome.reindexed = true;
    }
    drop(store);
    drop(lock);
    Ok(Reply::plain(outcome))
}

/// The stored row for the symbol being renamed.
fn symbol_detail(store: &Store, id: i64) -> Result<phantom_fractal_store::SymbolDetail, Failure> {
    store
        .symbol_detail(id)?
        .ok_or_else(|| Failure::new(ErrorKind::NotFound, "no such symbol"))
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
    let (edges, dropped) = edge_lines(store, resolved.id, request)?;
    let mut planned = Planned {
        high: Vec::new(),
        low: Vec::new(),
        changes: Vec::new(),
        reasons: BTreeSet::new(),
    };
    if !dropped.is_empty() {
        // A resolved call fell below `--min-confidence`, so its site is
        // left out on purpose.
        planned.reasons.insert("dynamic_call");
    }
    for path in store.file_paths()? {
        scan_file(root, &path, resolved, &edges, &mut planned)?;
    }
    refuse_visibility(resolved, request, &planned)?;
    refuse_missing_definition(&planned)?;
    refuse_language(&planned, &request.new_name)?;
    let applied = |site: &Site| request.include_text || site.kind != "text_match";
    for site in planned.high.iter().chain(planned.low.iter()) {
        if applied(site) {
            planned
                .changes
                .push(change_of(site, &resolved.name, &request.new_name));
        }
    }
    Ok(planned)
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

/// Refuses a new name the target file's language cannot hold, in every
/// language the rename touches.
fn validate_name(name: &str) -> Result<(), Failure> {
    if !is_identifier(name) {
        return Err(Failure::new(
            ErrorKind::Usage,
            format!("{name} is not an identifier"),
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

/// Refuses a new name a target file's language cannot hold: `type` is a
/// Go keyword, `async` a TypeScript one, `match` a Rust one.
fn refuse_language(planned: &Planned, new_name: &str) -> Result<(), Failure> {
    for site in planned.high.iter().chain(planned.low.iter()) {
        let Some(lang) = language_of(&site.path) else {
            continue;
        };
        if is_keyword(lang, new_name) {
            return Err(Failure::new(
                ErrorKind::Usage,
                format!("{new_name} is a keyword in {}", site.path),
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
        Lang::TypeScript => TS_KEYWORDS,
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

/// Resolved caller lines, per file.
type Edges = BTreeMap<String, BTreeSet<u64>>;

/// The lines the call graph resolved to this symbol at or above
/// `--min-confidence`, and the ones it resolved below it.
fn edge_lines(store: &Store, id: i64, request: &RenameRequest) -> Result<(Edges, Edges), Failure> {
    let mut kept: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    let mut dropped: BTreeMap<String, BTreeSet<u64>> = BTreeMap::new();
    for hit in store.callers(id)? {
        let Some(line) = hit.line else {
            continue;
        };
        let line = u64::try_from(line).unwrap_or(0);
        let into = if hit.confidence < request.min_confidence {
            &mut dropped
        } else {
            &mut kept
        };
        into.entry(hit.file).or_default().insert(line);
    }
    Ok((kept, dropped))
}

/// Scans one indexed file's identifier tokens and classifies each.
fn scan_file(
    root: &Path,
    path: &str,
    resolved: &plan::Resolved,
    edges: &BTreeMap<String, BTreeSet<u64>>,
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
    let lines = edges.get(path);
    let mut seen: BTreeSet<u64> = BTreeSet::new();
    classify_tokens(
        &tree,
        &mut Scan {
            src: &source.bytes,
            path,
            resolved,
            lines,
            planned,
            seen: &mut seen,
        },
    );
    if let Some(lines) = lines {
        for line in lines {
            if !seen.contains(line) {
                planned.reasons.insert("unverified_ast_ref");
            }
        }
    }
    Ok(())
}

/// One language a rename may need to judge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lang {
    Rust,
    Go,
    TypeScript,
}

/// The language a path's extension names, or none for one the index keeps
/// but does not parse.
fn language_of(path: &str) -> Option<Lang> {
    let ext = path.rsplit('.').next()?;
    match ext {
        "rs" => Some(Lang::Rust),
        "go" => Some(Lang::Go),
        "ts" | "tsx" | "mts" | "cts" => Some(Lang::TypeScript),
        _ => None,
    }
}

/// Parses `src` as `lang`.
fn parse(lang: Lang, src: &[u8]) -> Option<tree_sitter::Tree> {
    let language = match lang {
        Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
        Lang::Go => tree_sitter_go::LANGUAGE.into(),
        Lang::TypeScript => tree_sitter_typescript::LANGUAGE_TYPESCRIPT.into(),
    };
    let mut parser = Parser::new();
    parser.set_language(&language).ok()?;
    parser.parse(src, None)
}

/// What one file's scan needs beyond the token it is looking at.
struct Scan<'a> {
    /// The file's bytes.
    src: &'a [u8],
    /// Its repo-relative path.
    path: &'a str,
    /// The symbol being renamed.
    resolved: &'a plan::Resolved,
    /// The lines the graph resolved to it, when it is called from here.
    lines: Option<&'a BTreeSet<u64>>,
    /// The sites and reasons collected so far.
    planned: &'a mut Planned,
    /// The resolved lines a token was found on.
    seen: &'a mut BTreeSet<u64>,
}

/// Walks one parsed file, classifying every identifier token that spells
/// the old name.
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

/// Classifies one leaf token, when it is an identifier that spells the old
/// name.
fn consider(node: &Node<'_>, scan: &mut Scan<'_>) {
    if !node.kind().ends_with("identifier") {
        if let Some(reason) = dynamic_import(node, scan) {
            let site = Site {
                path: scan.path.to_owned(),
                line: u64::try_from(node.start_position().row.saturating_add(1)).unwrap_or(0),
                byte: u64::try_from(node.start_byte()).unwrap_or(0),
                kind: "text_match",
            };
            scan.planned.reasons.insert(reason);
            scan.planned.low.push(site);
        }
        return;
    }
    let Some(name) = token_text(node, scan.src) else {
        return;
    };
    if name != scan.resolved.name {
        return;
    }
    let byte = u64::try_from(node.start_byte()).unwrap_or(0);
    let line = u64::try_from(node.start_position().row.saturating_add(1)).unwrap_or(0);
    let kind = site_kind(node, scan, byte, line);
    if scan.lines.is_some_and(|lines| lines.contains(&line)) {
        scan.seen.insert(line);
    }
    let site = Site {
        path: scan.path.to_owned(),
        line,
        byte,
        kind,
    };
    if kind == "text_match" {
        if let Some(reason) = low_reason(node) {
            scan.planned.reasons.insert(reason);
        }
        scan.planned.low.push(site);
    } else {
        scan.planned.high.push(site);
    }
}

/// Why a lexical site is lexical, when the catalogue names a reason.
fn low_reason(node: &Node<'_>) -> Option<&'static str> {
    let mut current = Some(*node);
    while let Some(ancestor) = current {
        let kind = ancestor.kind();
        if kind == "token_tree" || kind == "macro_invocation" || kind == "macro_definition" {
            return Some("macro_arg");
        }
        if kind.starts_with("shorthand_property")
            || kind.starts_with("jsx")
            || kind == "pair_pattern"
        {
            return Some("value_reference");
        }
        current = ancestor.parent();
    }
    None
}

/// What one token is: the definition, an import, a resolved reference, or
/// a lexical match.
fn site_kind(node: &Node<'_>, scan: &Scan<'_>, byte: u64, line: u64) -> &'static str {
    let resolved = scan.resolved;
    let start = u64::try_from(resolved.start).unwrap_or(0);
    let end = u64::try_from(resolved.end).unwrap_or(0);
    if scan.path == resolved.path && byte >= start && byte < end {
        return "definition";
    }
    // The parse, not the graph, says what an import specifier is: `use`
    // refs carry no column, so the statement is re-read here and the
    // identifier equal to the old name is the one that changes.
    if in_import(node) {
        return "import";
    }
    if scan.lines.is_some_and(|lines| lines.contains(&line))
        && !node.kind().starts_with("shorthand")
    {
        return "reference";
    }
    "text_match"
}

/// The reason a dynamic `import()` of the old name cannot be verified,
/// when `node` is one.
fn dynamic_import(node: &Node<'_>, scan: &Scan<'_>) -> Option<&'static str> {
    if !matches!(node.kind(), "string_fragment" | "template_string") {
        return None;
    }
    let text = token_text(node, scan.src)?;
    if text != scan.resolved.name {
        return None;
    }
    let mut current = node.parent();
    while let Some(ancestor) = current {
        if ancestor.kind() == "call_expression" {
            let callee = ancestor.child_by_field_name("function")?;
            return (token_text(&callee, scan.src) == Some("import"))
                .then_some("typescript_dynamic_import");
        }
        if ancestor.kind() == "expression_statement" || ancestor.kind() == "program" {
            return None;
        }
        current = ancestor.parent();
    }
    None
}

/// True when `node` sits inside a `use` or `import` statement, at any
/// depth.
fn in_import(node: &Node<'_>) -> bool {
    let mut current = node.parent();
    while let Some(ancestor) = current {
        if is_import_node(ancestor.kind()) {
            return true;
        }
        current = ancestor.parent();
    }
    false
}

/// The node kinds an import statement is built from, per language.
fn is_import_node(kind: &str) -> bool {
    matches!(
        kind,
        "use_declaration"
            | "extern_crate_declaration"
            | "use_list"
            | "scoped_use_list"
            | "use_as_clause"
            | "import_declaration"
            | "import_spec"
            | "import_spec_list"
            | "import_statement"
            | "import_clause"
            | "named_imports"
            | "namespace_import"
            | "export_clause"
            | "export_specifier"
    )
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
    let flips = exports_differ(&resolved.name, &request.new_name);
    let go = planned
        .high
        .iter()
        .chain(planned.low.iter())
        .any(|site| site.path.ends_with(".go"));
    if flips && go {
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
    } else {
        group(root, store, &planned.changes)?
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
        completeness: planned.completeness(request.include_text),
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
        assert_eq!(language_of("a.tsx"), Some(Lang::TypeScript));
        assert_eq!(language_of("README.md"), None);
    }
}
