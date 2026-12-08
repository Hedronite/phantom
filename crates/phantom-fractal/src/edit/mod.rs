//! `edit` and `checkpoint`: span-based symbol edits on a G18 checkpoint
//! engine (SPEC-w22 G2a).
//!
//! Every write here is preceded by the same guards — a fresh index, the
//! stored digest, UTF-8, a regular file under the root, outside `.git`,
//! not a secret, no shared span — and every write holds the index's writer
//! lock across validate, checkpoint, apply and the optional reindex. The
//! bytes a checkpoint keeps live in the data directory, never in the
//! repository, so uncommitted work is preserved rather than staged.
//!
//! Nothing in this module runs a process, reads a git mutator, or writes
//! outside the data directory and the edited files themselves.

mod apply;
pub(crate) mod checkpoint;
mod plan;
pub(crate) mod rename;
mod rollback;
mod write;

use std::path::{Path, PathBuf};

use phantom_fractal_extract::probe;
use phantom_fractal_git::Window;
use phantom_fractal_proto::ErrorKind;
use phantom_fractal_store::{Store, WriterLock};
use serde::{Deserialize, Serialize};

use crate::ops::{self, Failure, Reply};

pub(crate) use apply::EditOutcome;
pub(crate) use rollback::{Permissions, RollbackOutcome};

/// Which edit a request asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Operation {
    /// Replace the symbol's whole span with the body.
    Replace,
    /// Insert the body after the symbol's span.
    InsertAfter,
    /// Delete the symbol's span.
    Delete,
    /// Apply the edits a spec file lists, as one checkpoint.
    Batch,
}

impl Operation {
    /// The word the reply and the manifest print.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::InsertAfter => "insert-after",
            Self::Delete => "delete",
            Self::Batch => "batch",
        }
    }
}

/// What one `edit` asks for.
#[derive(Debug)]
pub(crate) struct EditRequest {
    /// Which edit.
    pub(crate) operation: Operation,
    /// The symbol a single edit names.
    pub(crate) symbol: Option<String>,
    /// The body given inline.
    pub(crate) body: Option<String>,
    /// The file the body is read from.
    pub(crate) body_file: Option<PathBuf>,
    /// The batch spec file, for the command line.
    pub(crate) spec: Option<PathBuf>,
    /// The batch entries themselves, for a caller that already parsed
    /// them.
    pub(crate) entries: Option<Vec<BatchEntry>>,
    /// Preview only.
    pub(crate) dry_run: bool,
    /// Reindex after the edit.
    pub(crate) reindex: bool,
    /// The tree that was indexed.
    pub(crate) repo: PathBuf,
}

/// What one `checkpoint` asks for.
#[derive(Debug)]
pub(crate) struct CheckpointRequest {
    /// The action.
    pub(crate) action: CheckpointAction,
    /// The tree that was indexed.
    pub(crate) repo: PathBuf,
}

/// The checkpoint actions.
#[derive(Debug)]
pub(crate) enum CheckpointAction {
    /// Every checkpoint, newest first.
    List,
    /// One checkpoint, with its files.
    Show {
        /// Its id.
        id: String,
    },
    /// Restore one checkpoint.
    Rollback {
        /// Its id.
        id: String,
        /// Overlook drift.
        force: bool,
        /// Reindex the tree after the restore.
        reindex: bool,
    },
    /// Drop checkpoints beyond the limits.
    Prune {
        /// Most to keep.
        max_count: Option<u64>,
        /// Days to keep.
        max_age_days: Option<u64>,
    },
}

/// One checkpoint in a `checkpoint` reply.
#[derive(Debug, Serialize)]
pub(crate) struct CheckpointEntry {
    /// Its id.
    pub(crate) id: String,
    /// Unix seconds it was written.
    pub(crate) created_at: u64,
    /// `HEAD` when it was written.
    pub(crate) created_head_sha: Option<String>,
    /// The index state it belongs to.
    pub(crate) graph_epoch: u64,
    /// Which edit it records.
    pub(crate) operation: String,
    /// Where it stands.
    pub(crate) status: &'static str,
    /// Its files, listed by `show` only.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) files: Vec<checkpoint::FileRecord>,
}

/// The `data` of `checkpoint`.
#[derive(Debug, Serialize)]
pub(crate) struct CheckpointReply {
    /// Which action ran.
    pub(crate) action: &'static str,
    /// The checkpoints, for `list` and `show`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(crate) checkpoints: Vec<CheckpointEntry>,
    /// How many `prune` dropped.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) removed: Option<usize>,
    /// How many `prune` kept.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) kept: Option<usize>,
    /// The rollback, for `rollback`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rollback: Option<RollbackOutcome>,
}

/// One edit a batch lists.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BatchEntry {
    /// `replace`, `insert-after`, or `delete`.
    pub(crate) op: String,
    /// The symbol to edit.
    pub(crate) symbol: String,
    /// The body for `replace` and `insert-after`.
    #[serde(default)]
    pub(crate) body: Option<String>,
}

/// The batch spec file.
#[derive(Debug, Deserialize)]
struct SpecFile {
    /// One entry per edit.
    edits: Vec<BatchEntry>,
}

/// Runs one edit.
///
/// # Errors
///
/// Returns a usage failure for a bad request, an ambiguous span, a stale
/// index, or a write that failed after its rollback; a not-found failure
/// for an unknown symbol; and a lock-held failure when another writer
/// holds the index.
pub(crate) fn dispatch_edit(request: &EditRequest) -> Result<Reply<EditOutcome>, Failure> {
    let root = ops::canonical_repo(&request.repo)?;
    require_index(&root)?;
    let dir = checkpoint_dir(&root)?;
    Ok(Reply::plain(locked_edit(&root, &dir, request)?))
}

/// The edit, with the writer lock held across validate, checkpoint and
/// apply.
fn locked_edit(root: &Path, dir: &Path, request: &EditRequest) -> Result<EditOutcome, Failure> {
    let database = apply::database_of(root);
    let lock = WriterLock::acquire(&database)?;
    let mut store = Store::open(&database)?;
    let outcome = run_edit(root, &store, dir, request)?;
    // The reindex runs under the same lock and store, so the critical
    // section has no gap another writer could use.
    after_edit(root, request, &mut store)?;
    drop(store);
    drop(lock);
    Ok(outcome)
}

/// Plans and applies one edit against an open store.
fn run_edit(
    root: &Path,
    store: &Store,
    dir: &Path,
    request: &EditRequest,
) -> Result<EditOutcome, Failure> {
    require_fresh(root, store)?;
    let plans = planned(root, store, request)?;
    let run = apply::Run {
        operation: request.operation.as_str(),
        preview: request.dry_run,
    };
    apply::apply(root, store, dir, &plans, run)
}

/// Reindexes when the request asked for it, which takes the lock itself.
fn after_edit(root: &Path, request: &EditRequest, store: &mut Store) -> Result<(), Failure> {
    if request.reindex && !request.dry_run {
        ops::index_locked(root, store, Window::default())?;
    }
    Ok(())
}

/// Runs one checkpoint action.
///
/// # Errors
///
/// Returns a not-found failure for an unknown checkpoint, a usage failure
/// for a refused rollback, and a lock-held failure when another writer
/// holds the index.
pub(crate) fn dispatch_checkpoint(
    request: &CheckpointRequest,
) -> Result<Reply<CheckpointReply>, Failure> {
    let root = ops::canonical_repo(&request.repo)?;
    require_index(&root)?;
    Ok(Reply::plain(answered(&root, &request.action)?))
}

/// The reply one checkpoint action asks for.
fn answered(root: &Path, action: &CheckpointAction) -> Result<CheckpointReply, Failure> {
    match action {
        CheckpointAction::List => Ok(listing(root)),
        CheckpointAction::Show { id } => show(root, id),
        CheckpointAction::Rollback { id, force, reindex } => rolling_back(
            root,
            id,
            Undo {
                force: *force,
                reindex: *reindex,
            },
        ),
        CheckpointAction::Prune {
            max_count,
            max_age_days,
        } => pruning(root, *max_count, *max_age_days),
    }
}

/// The checkpoints directory of the index of `root`.
fn checkpoint_dir(root: &Path) -> Result<PathBuf, Failure> {
    checkpoint::dir_of(root)
        .ok_or_else(|| Failure::new(ErrorKind::NoIndex, "no index for this path"))
}

/// Refuses a tree with no index.
fn require_index(root: &Path) -> Result<(), Failure> {
    if ops::has_index(root) {
        Ok(())
    } else {
        Err(Failure::new(
            ErrorKind::NoIndex,
            "no index for this path; run index first",
        ))
    }
}

/// Refuses an edit against a stale index, so a span always describes the
/// bytes it is about to replace.
fn require_fresh(root: &Path, store: &Store) -> Result<(), Failure> {
    let freshness = probe(root, store)?;
    if freshness.stale() {
        return Err(Failure::new(
            ErrorKind::Usage,
            "the index is stale; reindex before editing",
        ));
    }
    Ok(())
}

/// The per-file plan for a request.
fn planned(
    root: &Path,
    store: &Store,
    request: &EditRequest,
) -> Result<Vec<plan::Planned>, Failure> {
    let changes = changes_for(root, store, request)?;
    group(root, store, &changes)
}

/// The changes a request asks for, in the order it listed them.
fn changes_for(
    root: &Path,
    store: &Store,
    request: &EditRequest,
) -> Result<Vec<plan::Change>, Failure> {
    match request.operation {
        Operation::Batch => batch_changes(root, store, request),
        _ => single_changes(root, store, request),
    }
}

/// The change one symbol-based edit asks for.
fn single_changes(
    root: &Path,
    store: &Store,
    request: &EditRequest,
) -> Result<Vec<plan::Change>, Failure> {
    let symbol = request
        .symbol
        .as_deref()
        .ok_or_else(|| Failure::new(ErrorKind::Usage, "an edit needs a symbol"))?;
    let body = match request.operation {
        Operation::Delete => String::new(),
        _ => plan::body_of(request.body.as_deref(), request.body_file.as_deref())?,
    };
    one_change(root, store, request.operation, symbol, &body).map(|change| vec![change])
}

/// Resolves one symbol and builds its change in the file's line ending.
fn one_change(
    root: &Path,
    store: &Store,
    operation: Operation,
    symbol: &str,
    body: &str,
) -> Result<plan::Change, Failure> {
    let resolved = plan::resolve(store, symbol)?;
    if operation != Operation::InsertAfter
        && let Some(failure) = plan::first_clash(store, &resolved)?
    {
        return Err(failure);
    }
    let ending = write::read_source(root, &resolved.path)?.ending;
    Ok(layout(operation, resolved, body, ending))
}

/// Where one change starts and ends, and what it inserts.
fn layout(
    operation: Operation,
    resolved: plan::Resolved,
    body: &str,
    ending: write::LineEnding,
) -> plan::Change {
    if operation == Operation::InsertAfter {
        return plan::Change {
            path: resolved.path,
            start: resolved.end,
            end: resolved.end,
            insert: format!("{}{}", ending.insert_prefix(body), ending.normalize(body)),
        };
    }
    plan::Change {
        path: resolved.path,
        start: resolved.start,
        end: resolved.end,
        insert: ending.normalize(body),
    }
}

/// The changes a batch spec lists.
fn batch_changes(
    root: &Path,
    store: &Store,
    request: &EditRequest,
) -> Result<Vec<plan::Change>, Failure> {
    let entries = batch_entries(request)?;
    let mut changes = Vec::with_capacity(entries.len());
    for entry in entries {
        let operation = parse_op(&entry.op)?;
        let body = entry_body(operation, entry)?;
        changes.push(one_change(root, store, operation, &body.0, &body.1)?);
    }
    Ok(changes)
}

/// The entries a batch asks for, from the request or from its spec file.
pub(crate) fn batch_entries(request: &EditRequest) -> Result<Vec<BatchEntry>, Failure> {
    if let Some(entries) = &request.entries {
        return Ok(entries.clone());
    }
    let spec = request
        .spec
        .as_deref()
        .ok_or_else(|| Failure::new(ErrorKind::Usage, "batch needs --spec or entries"))?;
    let text = std::fs::read_to_string(spec)
        .map_err(|_| Failure::new(ErrorKind::Usage, "the spec file could not be read"))?;
    let parsed: SpecFile = serde_json::from_str(&text)
        .map_err(|_| Failure::new(ErrorKind::Usage, "the spec is not valid JSON"))?;
    Ok(parsed.edits)
}

/// An entry's body. `replace` and `insert-after` must name one; a missing
/// body is a refusal, never an edit that blanks the span.
fn entry_body(operation: Operation, entry: BatchEntry) -> Result<(String, String), Failure> {
    let symbol = entry.symbol;
    if operation == Operation::Delete {
        return Ok((symbol, String::new()));
    }
    match entry.body {
        Some(body) => Ok((symbol, body)),
        None => Err(Failure::new(
            ErrorKind::Usage,
            format!("{symbol} needs a body for {}", operation.as_str()),
        )),
    }
}

/// One `op` a spec entry may name.
fn parse_op(text: &str) -> Result<Operation, Failure> {
    match text {
        "replace" => Ok(Operation::Replace),
        "insert-after" => Ok(Operation::InsertAfter),
        "delete" => Ok(Operation::Delete),
        _ => Err(Failure::new(
            ErrorKind::Usage,
            format!("{text} is not replace, insert-after, or delete"),
        )),
    }
}

/// Groups changes by file and plans each file once.
fn group(
    root: &Path,
    store: &Store,
    changes: &[plan::Change],
) -> Result<Vec<plan::Planned>, Failure> {
    group_with(root, store, changes, plan::Freshness::Require)
}

/// The per-file plan for a preview, which does not refuse a file whose
/// bytes moved since the index, because it writes nothing.
pub(crate) fn group_preview(
    root: &Path,
    store: &Store,
    changes: &[plan::Change],
) -> Result<Vec<plan::Planned>, Failure> {
    group_with(root, store, changes, plan::Freshness::Tolerate)
}

/// The per-file plans, refusing a changed file when `freshness` requires
/// it.
fn group_with(
    root: &Path,
    store: &Store,
    changes: &[plan::Change],
    freshness: plan::Freshness,
) -> Result<Vec<plan::Planned>, Failure> {
    let mut paths: Vec<String> = Vec::new();
    for change in changes {
        if !paths.iter().any(|path| path == &change.path) {
            paths.push(change.path.clone());
        }
    }
    let mut plans = Vec::with_capacity(paths.len());
    for path in paths {
        let file_changes: Vec<plan::Change> = changes
            .iter()
            .filter(|change| change.path == path)
            .map(|change| plan::Change {
                path: change.path.clone(),
                start: change.start,
                end: change.end,
                insert: change.insert.clone(),
            })
            .collect();
        plans.push(if freshness == plan::Freshness::Require {
            plan::plan_file(root, store, &path, &file_changes)?
        } else {
            plan::plan_file_preview(root, store, &path, &file_changes)?
        });
    }
    Ok(plans)
}

/// The `checkpoint list` reply.
fn listing(root: &Path) -> CheckpointReply {
    let entries = checkpoint::dir_of(root)
        .map(|dir| checkpoint::list(&dir))
        .unwrap_or_default()
        .into_iter()
        .map(|manifest| entry(&manifest, Detail::Summary))
        .collect();
    CheckpointReply {
        action: "list",
        checkpoints: entries,
        removed: None,
        kept: None,
        rollback: None,
    }
}

/// The `checkpoint show` reply.
fn show(root: &Path, id: &str) -> Result<CheckpointReply, Failure> {
    let dir = checkpoint::dir_of(root)
        .ok_or_else(|| Failure::new(ErrorKind::NoIndex, "no index for this path"))?;
    let (_, manifest) = checkpoint::read(&dir, id)
        .ok_or_else(|| Failure::new(ErrorKind::NotFound, format!("no checkpoint {id}")))?;
    Ok(CheckpointReply {
        action: "show",
        checkpoints: vec![entry(&manifest, Detail::Full)],
        removed: None,
        kept: None,
        rollback: None,
    })
}

/// The `checkpoint rollback` reply.
fn rolling_back(root: &Path, id: &str, undo: Undo) -> Result<CheckpointReply, Failure> {
    let allowed = Permissions { force: undo.force };
    let database = apply::database_of(root);
    let lock = WriterLock::acquire(&database)?;
    let mut store = Store::open(&database)?;
    let outcome = rollback::rollback(root, &store, id, allowed)?;
    if undo.reindex {
        ops::index_locked(root, &mut store, Window::default())?;
    }
    drop(store);
    drop(lock);
    Ok(CheckpointReply {
        action: "rollback",
        checkpoints: Vec::new(),
        removed: None,
        kept: None,
        rollback: Some(outcome),
    })
}

/// The `checkpoint prune` reply.
fn pruning(
    root: &Path,
    max_count: Option<u64>,
    max_age_days: Option<u64>,
) -> Result<CheckpointReply, Failure> {
    let dir = checkpoint::dir_of(root)
        .ok_or_else(|| Failure::new(ErrorKind::NoIndex, "no index for this path"))?;
    let count = max_count
        .and_then(|count| usize::try_from(count).ok())
        .unwrap_or(checkpoint::MAX_CHECKPOINTS);
    let days = max_age_days.unwrap_or(checkpoint::MAX_AGE_DAYS);
    let pruned = checkpoint::prune(&dir, count, days, apply::now())
        .map_err(|error| Failure::new(ErrorKind::Usage, format!("prune: {error}")))?;
    Ok(CheckpointReply {
        action: "prune",
        checkpoints: Vec::new(),
        removed: Some(pruned.removed),
        kept: Some(pruned.kept),
        rollback: None,
    })
}

/// What a rollback may overlook, and whether it reindexes after.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Undo {
    /// Overlook a moved index, drifted bytes, or a no-op checkpoint.
    pub(crate) force: bool,
    /// Reindex the tree once the restore is done.
    pub(crate) reindex: bool,
}

/// How much of a manifest a reply carries.
#[derive(Debug, Clone, Copy)]
enum Detail {
    /// The header only, for `list`.
    Summary,
    /// The header and every file, for `show`.
    Full,
}

/// One manifest as the reply shows it.
fn entry(manifest: &checkpoint::Manifest, detail: Detail) -> CheckpointEntry {
    CheckpointEntry {
        id: manifest.id.clone(),
        created_at: manifest.created_at,
        created_head_sha: manifest.created_head_sha.clone(),
        graph_epoch: manifest.graph_epoch,
        operation: manifest.operation.clone(),
        status: manifest.status.as_str(),
        files: match detail {
            Detail::Full => manifest.files.clone(),
            Detail::Summary => Vec::new(),
        },
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};

    use phantom_fractal_lang_rust::RustLanguage;

    use super::apply::{self, Run};
    use super::checkpoint::{self, Status};
    use super::plan::{self, Change};
    use super::write;

    /// A fresh directory, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> std::io::Result<Self> {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let path = std::env::temp_dir().join(format!(
                "phantom-fractal-edit-unit-{label}-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::remove_dir_all(&path).ok();
            fs::create_dir_all(&path)?;
            Ok(Self(path.canonicalize()?))
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    const ONE: &str = "pub fn alpha() -> u8 {\n    1\n}\n";
    const TWO: &str = "pub fn beta() -> u8 {\n    2\n}\n";

    /// A store over a two-file tree, with both files on disk.
    fn indexed(root: &Path) -> phantom_fractal_store::Store {
        let language = RustLanguage::new().expect("grammar");
        let mut store =
            phantom_fractal_store::Store::open(&phantom_fractal_store::index_database_path(root))
                .expect("store");
        store
            .put_source("src/one.rs", ONE, 0, &language)
            .expect("put one");
        store
            .put_source("src/two.rs", TWO, 0, &language)
            .expect("put two");
        store
    }

    /// One change over a whole file.
    fn whole_file(path: &str, before: &str, after: &str) -> Change {
        Change {
            path: path.to_owned(),
            start: 0,
            end: before.len(),
            insert: after.to_owned(),
        }
    }

    /// A two-file tree, on disk and in the store.
    fn two_files(root: &Path) -> phantom_fractal_store::Store {
        fs::create_dir_all(root.join("src")).expect("src");
        fs::write(root.join("src/one.rs"), ONE).expect("one");
        fs::write(root.join("src/two.rs"), TWO).expect("two");
        indexed(root)
    }
    /// Both files planned, each replacing its whole content.
    fn two_plans(root: &Path, store: &phantom_fractal_store::Store) -> Vec<plan::Planned> {
        let one = plan::plan_file(
            root,
            store,
            "src/one.rs",
            &[whole_file(
                "src/one.rs",
                ONE,
                "pub fn alpha() -> u8 {\n    7\n}\n",
            )],
        )
        .ok()
        .expect("plan one");
        let two = plan::plan_file(
            root,
            store,
            "src/two.rs",
            &[whole_file(
                "src/two.rs",
                TWO,
                "pub fn beta() -> u8 {\n    8\n}\n",
            )],
        )
        .ok()
        .expect("plan two");
        vec![one, two]
    }
    /// G2-2: a write that fails mid-batch puts back every file already
    /// written, and the manifest records the failure.
    #[test]
    fn a_mid_batch_failure_restores_every_file() {
        let scratch = Scratch::new("fault").expect("scratch");
        let root = scratch.path();
        let store = two_files(root);
        let dir = scratch.path().join("checkpoints");
        let plans = two_plans(root, &store);
        write::arm_fault(2);
        let failed = apply::apply(
            root,
            &store,
            &dir,
            &plans,
            Run {
                operation: "batch",
                preview: false,
            },
        );
        assert!(failed.is_err(), "the second write must fail");
        assert_eq!(
            fs::read(root.join("src/one.rs")).expect("one"),
            ONE.as_bytes(),
            "the first file is restored"
        );
        assert_eq!(
            fs::read(root.join("src/two.rs")).expect("two"),
            TWO.as_bytes(),
            "the failed file is untouched"
        );
        let manifest = checkpoint::list(&dir);
        assert_eq!(manifest.len(), 1, "one checkpoint");
        let status = manifest.first().map(|manifest| manifest.status);
        assert_eq!(status, Some(Status::RolledBackOnError));
    }

    /// Each `op` a batch may name parses, and any other word is refused.
    #[test]
    fn a_batch_op_is_one_of_three_words() {
        assert_eq!(
            super::parse_op("replace").ok(),
            Some(super::Operation::Replace)
        );
        assert_eq!(
            super::parse_op("insert-after").ok(),
            Some(super::Operation::InsertAfter)
        );
        assert_eq!(
            super::parse_op("delete").ok(),
            Some(super::Operation::Delete)
        );
        assert!(super::parse_op("rename").is_err());
    }

    /// `HEAD` answers the reference's id, a detached id, and nothing when
    /// the tree is not a repository or the reference is missing.
    #[test]
    fn head_answers_a_reference_a_detached_id_or_nothing() {
        let scratch = Scratch::new("head").expect("scratch");
        assert_eq!(apply::head_sha(scratch.path()), None, "no .git");
        let git = scratch.path().join(".git");
        fs::create_dir_all(git.join("refs/heads")).expect("git");
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").expect("head");
        assert_eq!(apply::head_sha(scratch.path()), None, "the ref is missing");
        fs::write(git.join("refs/heads/main"), "0123456789abcdef\n").expect("ref");
        assert_eq!(
            apply::head_sha(scratch.path()).as_deref(),
            Some("0123456789abcdef")
        );
        fs::write(git.join("HEAD"), "fedcba9876543210\n").expect("detached");
        assert_eq!(
            apply::head_sha(scratch.path()).as_deref(),
            Some("fedcba9876543210")
        );
    }

    /// A dry run answers a preview and writes nothing at all.
    #[test]
    fn a_preview_writes_nothing() {
        let scratch = Scratch::new("preview").expect("scratch");
        let root = scratch.path();
        fs::create_dir_all(root.join("src")).expect("src");
        fs::write(root.join("src/one.rs"), ONE).expect("one");
        let store = indexed(root);
        let dir = scratch.path().join("checkpoints");
        let plans = vec![
            plan::plan_file(
                root,
                &store,
                "src/one.rs",
                &[whole_file(
                    "src/one.rs",
                    ONE,
                    "pub fn alpha() -> u8 {\n    9\n}\n",
                )],
            )
            .ok()
            .expect("plan"),
        ];
        let outcome = apply::apply(
            root,
            &store,
            &dir,
            &plans,
            Run {
                operation: "replace",
                preview: true,
            },
        )
        .ok()
        .expect("preview");
        assert!(outcome.dry_run, "a preview says so");
        assert_eq!(outcome.checkpoint, None, "a preview has no checkpoint");
        assert!(!dir.exists(), "a preview writes no checkpoint directory");
    }
}
