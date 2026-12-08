//! G18 checkpoints: one directory per edit, under the index's own
//! directory (SPEC-w22 G2a).
//!
//! `<data>/repos/<key>/checkpoints/<id>/` holds `manifest.json` and the
//! `before/<idx>.blob` bytes each edited file had. The directory inherits
//! the chain the store already prepares and checks, so `doctor` and the
//! owner rules cover it without a second path. Nothing here writes to the
//! repository: the bytes live in the data directory, so a checkpoint
//! preserves uncommitted work exactly as it was.
//!
//! A manifest is written once as `prepared`, rewritten to `applied` after
//! the last file, and rewritten to `rolling_back` **before** a rollback
//! touches a single byte. A crash therefore leaves a status that says what
//! was in flight, and a restart never reads `prepared` or `rolling_back`
//! as a completed edit.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// Most checkpoints one index keeps. `checkpoint prune` drops the oldest
/// beyond this.
pub(crate) const MAX_CHECKPOINTS: usize = 50;

/// Days a checkpoint is kept. `checkpoint prune` drops one older than
/// this.
pub(crate) const MAX_AGE_DAYS: u64 = 7;

/// The directory name every checkpoint of one index shares.
const DIR: &str = "checkpoints";

/// The manifest's file name inside a checkpoint directory.
const MANIFEST: &str = "manifest.json";

/// The backup directory inside a checkpoint directory.
const BEFORE: &str = "before";

/// The mode a checkpoint directory is given.
pub(crate) const DIR_MODE: u32 = 0o700;

/// The mode a manifest and a backup are given.
pub(crate) const FILE_MODE: u32 = 0o600;

/// Where an edit stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Status {
    /// Written, with every backup, before the first file changed.
    Prepared,
    /// Every file carries `blake3_after`.
    Applied,
    /// A rollback has started and may not have finished.
    RollingBack,
    /// Every file carries `blake3_before` again.
    RolledBack,
    /// A mid-batch failure restored every file already written.
    RolledBackOnError,
}

impl Status {
    /// The word the manifest and the reply print.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Prepared => "prepared",
            Self::Applied => "applied",
            Self::RollingBack => "rolling_back",
            Self::RolledBack => "rolled_back",
            Self::RolledBackOnError => "rolled_back_on_error",
        }
    }

    /// True while a write or a rollback may not have finished.
    pub(crate) fn in_flight(self) -> bool {
        matches!(self, Self::Prepared | Self::RollingBack)
    }
}

/// One edited file, as the checkpoint recorded it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct FileRecord {
    /// The repo-relative path.
    pub(crate) rel_path: String,
    /// The file's digest before the edit, hex.
    pub(crate) blake3_before: String,
    /// The file's digest after the edit, hex.
    pub(crate) blake3_after: String,
    /// The POSIX mode, kept on apply and on rollback.
    pub(crate) mode: u32,
    /// The device the file sat on when it was checked.
    pub(crate) dev: u64,
    /// The inode the file had when it was checked.
    pub(crate) ino: u64,
    /// `lf` or `crlf`, the file's line ending at the edit.
    pub(crate) line_ending: String,
    /// The backup, relative to the checkpoint directory.
    pub(crate) blob_path: String,
}

/// One edit's record.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Manifest {
    /// The checkpoint's id, also its directory name.
    pub(crate) id: String,
    /// Unix seconds when it was written.
    pub(crate) created_at: u64,
    /// `HEAD` when the edit started, read from `.git` without running git.
    pub(crate) created_head_sha: Option<String>,
    /// The index's `graph_epoch` when the edit started.
    pub(crate) graph_epoch: u64,
    /// `replace`, `insert-after`, `delete`, `batch`, or `rename`.
    pub(crate) operation: String,
    /// Where the edit stands.
    pub(crate) status: Status,
    /// One record per edited file.
    pub(crate) files: Vec<FileRecord>,
}

/// What one `checkpoint prune` removed.
#[derive(Debug, Serialize)]
pub(crate) struct Pruned {
    /// How many checkpoint directories were deleted.
    pub(crate) removed: usize,
    /// How many are kept.
    pub(crate) kept: usize,
}

/// The `checkpoints/` directory of the index of `root`, when it has one.
pub(crate) fn dir_of(root: &Path) -> Option<PathBuf> {
    let database = phantom_fractal_store::index_database_path(root);
    database.parent().map(|key| key.join(DIR))
}

/// The `manifest.json` path inside `checkpoint`.
fn manifest_path(checkpoint: &Path) -> PathBuf {
    checkpoint.join(MANIFEST)
}

/// The backup path for the file at `index`, relative to the checkpoint.
pub(crate) fn blob_name(index: usize) -> String {
    format!("{BEFORE}/{index}.blob")
}

/// True for an id this module could have minted: lowercase hex digits and
/// dashes, never empty, never a path.
pub(crate) fn is_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// A fresh id: the clock, the process, and a counter, so two edits in one
/// second do not collide.
pub(crate) fn mint_id(created_at: u64) -> String {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let step = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("cp-{created_at:x}-{:x}-{step:x}", std::process::id())
}

/// Creates `checkpoint` and its `before/` child, both `0700`. An id that
/// is already taken is a failure, never a silent reuse.
pub(crate) fn make_dirs(checkpoint: &Path) -> io::Result<()> {
    create_dir(checkpoint)?;
    create_dir(&checkpoint.join(BEFORE))
}

/// Creates one directory `0700`, failing when it already exists.
fn create_dir(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(DIR_MODE);
    }
    builder.create(path)
}

/// Creates the checkpoints root when it is not there yet.
fn make_root(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(DIR_MODE);
    }
    builder.create(dir)
}

/// Writes `bytes` to `path` with `mode`, truncating, and flushes them to
/// the disk.
pub(crate) fn write_file(path: &Path, bytes: &[u8], mode: u32) -> io::Result<()> {
    let mut file = open_new(path, mode)?;
    io::Write::write_all(&mut file, bytes)?;
    file.sync_all()
}

/// Opens `path` for writing with `mode`, creating or truncating it. A
/// platform with no POSIX mode has nothing to apply.
fn open_new(path: &Path, mode: u32) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(mode);
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
    }
    options.open(path)
}

/// Writes `manifest` over the checkpoint's manifest and flushes it.
pub(crate) fn write_manifest(checkpoint: &Path, manifest: &Manifest) -> io::Result<()> {
    let text = serde_json::to_vec_pretty(manifest)
        .map_err(|error| io::Error::other(format!("manifest: {error}")))?;
    write_file(&manifest_path(checkpoint), &text, FILE_MODE)
}

/// Creates the checkpoint `manifest` names under `dir`, writes every
/// backup, then writes the manifest. The manifest is written last, so a
/// directory without one is never read as a prepared edit.
pub(crate) fn create(dir: &Path, manifest: &Manifest, backups: &[Vec<u8>]) -> io::Result<PathBuf> {
    make_root(dir)?;
    let checkpoint = dir.join(&manifest.id);
    make_dirs(&checkpoint)?;
    for (index, bytes) in backups.iter().enumerate() {
        write_file(&checkpoint.join(blob_name(index)), bytes, FILE_MODE)?;
    }
    write_manifest(&checkpoint, manifest)?;
    Ok(checkpoint)
}

/// The checkpoint `id` under `dir`, or `None` when it is not there.
pub(crate) fn read(dir: &Path, id: &str) -> Option<(PathBuf, Manifest)> {
    if !is_id(id) {
        return None;
    }
    let checkpoint = dir.join(id);
    let text = fs::read(manifest_path(&checkpoint)).ok()?;
    let manifest: Manifest = serde_json::from_slice(&text).ok()?;
    Some((checkpoint, manifest))
}

/// The backup bytes of file `index`, or `None` when the blob is gone.
pub(crate) fn read_blob(checkpoint: &Path, index: usize) -> Option<Vec<u8>> {
    fs::read(checkpoint.join(blob_name(index))).ok()
}

/// Every checkpoint under `dir` that reads, newest first.
pub(crate) fn list(dir: &Path) -> Vec<Manifest> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.filter_map(Result::ok) {
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if let Some((_, manifest)) = read(dir, &name) {
            out.push(manifest);
        }
    }
    // Newest first, and by id within a second, so the order is stable.
    out.sort_by(|left, right| {
        right
            .created_at
            .cmp(&left.created_at)
            .then_with(|| right.id.cmp(&left.id))
    });
    out
}

/// True when any checkpoint under `dir` is mid-write or mid-rollback.
pub(crate) fn any_in_flight(dir: &Path) -> bool {
    list(dir)
        .into_iter()
        .any(|manifest| manifest.status.in_flight())
}

/// Drops the oldest checkpoints beyond `max_count`, and any older than
/// `max_age_days`. A checkpoint whose write or rollback is in flight is
/// never dropped, whatever the limits say.
pub(crate) fn prune(
    dir: &Path,
    max_count: usize,
    max_age_days: u64,
    now: u64,
) -> io::Result<Pruned> {
    let mut kept = 0;
    let mut removed = 0;
    for (rank, manifest) in list(dir).into_iter().enumerate() {
        let old = now.saturating_sub(manifest.created_at) > max_age_days.saturating_mul(86_400);
        let excess = rank >= max_count;
        if (old || excess) && !manifest.status.in_flight() {
            drop_checkpoint(dir, &manifest.id)?;
            removed += 1;
        } else {
            kept += 1;
        }
    }
    Ok(Pruned { removed, kept })
}

/// Deletes one checkpoint directory, or nothing when it is already gone.
fn drop_checkpoint(dir: &Path, id: &str) -> io::Result<()> {
    if !is_id(id) {
        return Ok(());
    }
    let path = dir.join(id);
    if !path.exists() {
        return Ok(());
    }
    fs::remove_dir_all(&path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every status prints its own word, and the two in-flight ones say so.
    #[test]
    fn every_status_has_its_word() {
        assert_eq!(Status::Prepared.as_str(), "prepared");
        assert_eq!(Status::Applied.as_str(), "applied");
        assert_eq!(Status::RollingBack.as_str(), "rolling_back");
        assert_eq!(Status::RolledBack.as_str(), "rolled_back");
        assert_eq!(Status::RolledBackOnError.as_str(), "rolled_back_on_error");
        assert!(Status::Prepared.in_flight());
        assert!(Status::RollingBack.in_flight());
        assert!(!Status::Applied.in_flight());
        assert!(!Status::RolledBack.in_flight());
    }

    /// Two ids minted in one second differ, and a taken id is a failure
    /// rather than a silent reuse.
    #[test]
    fn a_taken_id_is_never_reused() {
        let first = mint_id(7);
        let second = mint_id(7);
        assert_ne!(first, second, "two minted ids differ");
        assert!(is_id(&first), "{first}");
        assert!(!is_id("Cp-Upper"), "an id is lowercase");
        assert!(!is_id(""));
        let dir = std::env::temp_dir().join(format!("phantom-cp-{}", std::process::id()));
        make_root(&dir).expect("root");
        let manifest = Manifest {
            id: first,
            created_at: 7,
            created_head_sha: None,
            graph_epoch: 1,
            operation: "replace".to_owned(),
            status: Status::Prepared,
            files: Vec::new(),
        };
        create(&dir, &manifest, &[]).expect("first");
        assert!(create(&dir, &manifest, &[]).is_err(), "the id is taken");
        assert_eq!(list(&dir).len(), 1);
        fs::remove_dir_all(&dir).ok();
    }
}

#[cfg(test)]
mod bounds {
    use super::*;

    /// `write_file` creates the file and puts the bytes on the disk, and a
    /// second write replaces them.
    #[test]
    fn a_written_file_holds_what_was_written() {
        let root = std::env::temp_dir().join(format!("phantom-cp-write-{}", std::process::id()));
        make_root(&root).expect("root");
        let path = root.join("bytes.bin");
        write_file(&path, b"first", FILE_MODE).expect("write");
        assert_eq!(fs::read(&path).expect("read"), b"first".to_vec());
        write_file(&path, b"second", FILE_MODE).expect("rewrite");
        assert_eq!(fs::read(&path).expect("read"), b"second".to_vec());
        fs::remove_dir_all(&root).ok();
    }

    /// A checkpoint is dropped only when it is older than the limit, and a
    /// count of `n` keeps exactly `n`.
    #[test]
    fn prune_drops_only_past_the_limits() {
        let root = std::env::temp_dir().join(format!("phantom-cp-bounds-{}", std::process::id()));
        make_root(&root).expect("root");
        let manifest = |id: &str, created_at: u64, status: Status| Manifest {
            id: id.to_owned(),
            created_at,
            created_head_sha: None,
            graph_epoch: 1,
            operation: "replace".to_owned(),
            status,
            files: Vec::new(),
        };
        let now = 1_000_000;
        create(&root, &manifest("cp-1", now, Status::Applied), &[]).expect("one");
        create(&root, &manifest("cp-2", now - 86_400, Status::Applied), &[]).expect("two");
        create(&root, &manifest("cp-3", now, Status::RollingBack), &[]).expect("three");
        // Exactly one day old is kept by a one-day limit; two days is not.
        create(
            &root,
            &manifest("cp-4", now - 2 * 86_400, Status::Applied),
            &[],
        )
        .expect("four");
        let pruned = prune(&root, 10, 1, now).expect("prune");
        assert_eq!(pruned.removed, 1, "only the two-day-old checkpoint goes");
        assert_eq!(pruned.kept, 3);
        assert_eq!(list(&root).len(), 3, "the directory is gone, not counted");
        assert!(!root.join("cp-4").exists(), "the dropped id left nothing");
        // In flight is never dropped, whatever the count says.
        let pruned = prune(&root, 0, 7, now).expect("prune");
        assert_eq!(pruned.removed, 2, "the two applied ones go");
        assert_eq!(pruned.kept, 1, "the rolling-back one stays");
        assert_eq!(list(&root).len(), 1, "only the in-flight one is left");
        // A directory that is not there is not a failure.
        fs::remove_dir_all(&root).ok();
        assert_eq!(prune(&root, 1, 7, now).ok().map(|out| out.removed), Some(0));
        assert!(drop_checkpoint(&root, "cp-9").is_ok(), "absent is fine");
        assert!(
            drop_checkpoint(&root, "../escape").is_ok(),
            "an id is checked"
        );
    }
}
