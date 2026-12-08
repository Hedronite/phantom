//! Applying a planned edit: one checkpoint, then atomic writes, with a
//! mid-batch failure restoring everything already written (SPEC-w22 G2a,
//! probes G2-1, G2-2, G2-9, G2-11 and G2-16).
//!
//! The caller holds the writer lock across this whole module. The
//! checkpoint is written first, with every backup, so any later failure has
//! something to restore from; the manifest then records that the edit is
//! applied, with the identity of the files it wrote, so a rollback can
//! prove the bytes it is about to replace are still the bytes it wrote.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use phantom_fractal_proto::ErrorKind;
use phantom_fractal_store::{Store, index_database_path};
use serde::Serialize;

use crate::ops::Failure;

use super::checkpoint::{self, FileRecord, Manifest, Status};
use super::plan::Planned;
use super::write;

/// One edited file in the reply.
#[derive(Debug, Serialize)]
pub(crate) struct FileOutcome {
    /// The repo-relative path.
    pub(crate) path: String,
    /// The first byte the edit replaced.
    pub(crate) start_byte: usize,
    /// How many bytes it replaced.
    pub(crate) removed_bytes: usize,
    /// How many bytes it inserted.
    pub(crate) inserted_bytes: usize,
    /// The digest before, hex.
    pub(crate) blake3_before: String,
    /// The digest after, hex.
    pub(crate) blake3_after: String,
    /// The line ending the file uses.
    pub(crate) line_ending: String,
}

/// The `data` of `edit` and of an MCP edit tool.
#[derive(Debug, Serialize)]
pub(crate) struct EditOutcome {
    /// The checkpoint the edit wrote, absent on `--dry-run`.
    pub(crate) checkpoint: Option<String>,
    /// True when nothing was written.
    pub(crate) dry_run: bool,
    /// `replace`, `insert-after`, `delete`, or `batch`.
    pub(crate) operation: String,
    /// The checkpoint's status after the call.
    pub(crate) status: &'static str,
    /// One entry per file.
    pub(crate) files: Vec<FileOutcome>,
    /// The bytes the files held before.
    pub(crate) bytes_before: usize,
    /// The bytes they hold now.
    pub(crate) bytes_after: usize,
}

/// How an edit runs: which operation it is, and whether it may write.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Run<'a> {
    /// `replace`, `insert-after`, `delete`, or `batch`.
    pub(crate) operation: &'a str,
    /// True for `--dry-run`: decide everything, write nothing.
    pub(crate) preview: bool,
}

/// Applies `plans`, or answers the preview when `--dry-run` asked for one.
pub(crate) fn apply(
    root: &Path,
    store: &Store,
    dir: &Path,
    plans: &[Planned],
    run: Run<'_>,
) -> Result<EditOutcome, Failure> {
    if run.preview {
        return Ok(preview(plans, run.operation));
    }
    let created_at = now();
    let manifest = Manifest {
        id: checkpoint::mint_id(created_at),
        created_at,
        created_head_sha: head_sha(root),
        graph_epoch: store.graph_epoch()?,
        operation: run.operation.to_owned(),
        status: Status::Prepared,
        files: records_of(plans),
    };
    let written = create_checkpoint(dir, &manifest, plans)?;
    if let Err(failure) = write_all(plans) {
        return Err(restore(&written, &manifest, plans, failure));
    }
    let applied = finish(&written, manifest, plans)?;
    Ok(EditOutcome {
        checkpoint: Some(applied.id),
        dry_run: false,
        operation: run.operation.to_owned(),
        status: applied.status.as_str(),
        files: outcomes(plans),
        bytes_before: bytes_before(plans),
        bytes_after: bytes_after(plans),
    })
}

/// The `--dry-run` reply: what would change, with nothing written.
fn preview(plans: &[Planned], operation: &str) -> EditOutcome {
    EditOutcome {
        checkpoint: None,
        dry_run: true,
        operation: operation.to_owned(),
        status: Status::Prepared.as_str(),
        files: outcomes(plans),
        bytes_before: bytes_before(plans),
        bytes_after: bytes_after(plans),
    }
}

/// Writes the checkpoint, with one backup per planned file.
fn create_checkpoint(
    dir: &Path,
    manifest: &Manifest,
    plans: &[Planned],
) -> Result<std::path::PathBuf, Failure> {
    let backups: Vec<Vec<u8>> = plans
        .iter()
        .map(|planned| planned.source.bytes.clone())
        .collect();
    checkpoint::create(dir, manifest, &backups).map_err(|error| {
        Failure::new(
            ErrorKind::Usage,
            format!("the checkpoint could not be written: {error}"),
        )
    })
}

/// Writes every planned file, in order.
fn write_all(plans: &[Planned]) -> Result<(), Failure> {
    for planned in plans {
        let source = &planned.source;
        write::write_atomic(
            &source.path,
            &planned.after,
            source.mode,
            source.dev,
            source.ino,
        )?;
    }
    Ok(())
}

/// Rewrites the manifest as applied, with each file's identity after the
/// write: a rename gives the file a new inode, so a rollback must check
/// the inode it is looking at now.
fn finish(
    checkpoint: &Path,
    mut manifest: Manifest,
    plans: &[Planned],
) -> Result<Manifest, Failure> {
    for (record, planned) in manifest.files.iter_mut().zip(plans) {
        let (dev, ino) = write::identity(&planned.source.path)?;
        record.dev = dev;
        record.ino = ino;
    }
    manifest.status = Status::Applied;
    checkpoint::write_manifest(checkpoint, &manifest).map_err(|error| {
        Failure::new(
            ErrorKind::Usage,
            format!("the manifest could not be written: {error}"),
        )
    })?;
    Ok(manifest)
}

/// Puts back every file already written, from its backup, records the
/// failure, and answers it.
fn restore(checkpoint: &Path, manifest: &Manifest, plans: &[Planned], failure: Failure) -> Failure {
    for (index, planned) in plans.iter().enumerate() {
        let Some(bytes) = checkpoint::read_blob(checkpoint, index) else {
            continue;
        };
        let source = &planned.source;
        // The file holds the new bytes if its write landed, so compare what
        // is on disk now, not what it held before. The read refuses a link,
        // like every other read on this path.
        let current = write::read_nofollow(&source.path).unwrap_or_default();
        let Ok((dev, ino)) = write::identity(&source.path) else {
            continue;
        };
        if current != bytes {
            write::write_atomic(&source.path, &bytes, source.mode, dev, ino).ok();
        }
    }
    mark(checkpoint, manifest, Status::RolledBackOnError).ok();
    failure
}

/// Rewrites a manifest's status, flushing it to the disk.
pub(crate) fn mark(checkpoint: &Path, manifest: &Manifest, status: Status) -> Result<(), Failure> {
    let mut next = manifest.clone();
    next.status = status;
    checkpoint::write_manifest(checkpoint, &next).map_err(|error| {
        Failure::new(
            ErrorKind::Usage,
            format!("the manifest could not be written: {error}"),
        )
    })
}

/// One checkpoint record per planned file.
fn records_of(plans: &[Planned]) -> Vec<FileRecord> {
    let mut records = Vec::with_capacity(plans.len());
    for (index, planned) in plans.iter().enumerate() {
        let source = &planned.source;
        records.push(FileRecord {
            rel_path: planned.rel_path.clone(),
            blake3_before: write::hex(&source.bytes),
            blake3_after: write::hex(&planned.after),
            mode: source.mode,
            dev: source.dev,
            ino: source.ino,
            line_ending: line_ending(source.ending),
            blob_path: checkpoint::blob_name(index),
        });
    }
    records
}

/// The word a checkpoint records for a line ending.
pub(crate) fn line_ending(ending: write::LineEnding) -> String {
    ending.as_str().to_owned()
}

/// One outcome per planned file.
fn outcomes(plans: &[Planned]) -> Vec<FileOutcome> {
    let mut out = Vec::with_capacity(plans.len());
    for planned in plans {
        let first = planned.changes.first();
        out.push(FileOutcome {
            path: planned.rel_path.clone(),
            start_byte: first.map_or(0, |change| change.start),
            removed_bytes: planned
                .changes
                .iter()
                .map(|change| change.end.saturating_sub(change.start))
                .sum(),
            inserted_bytes: planned
                .changes
                .iter()
                .map(|change| change.insert.len())
                .sum(),
            blake3_before: write::hex(&planned.source.bytes),
            blake3_after: write::hex(&planned.after),
            line_ending: line_ending(planned.source.ending),
        });
    }
    out
}

/// The total bytes the files held before.
fn bytes_before(plans: &[Planned]) -> usize {
    plans.iter().map(|planned| planned.source.bytes.len()).sum()
}

/// The total bytes the files hold after.
fn bytes_after(plans: &[Planned]) -> usize {
    plans.iter().map(|planned| planned.after.len()).sum()
}

/// Unix seconds now.
pub(crate) fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// `HEAD` of the tree at `root`, read from `.git` directly: the reference
/// it names, or the id it holds. Nothing runs git.
pub(crate) fn head_sha(root: &Path) -> Option<String> {
    let git = root.join(".git");
    if !git.is_dir() {
        return None;
    }
    let head = std::fs::read_to_string(git.join("HEAD")).ok()?;
    resolve_head(&git, &head)
}

/// The id `HEAD` names: the reference's id, or the detached id itself.
fn resolve_head(git: &Path, head: &str) -> Option<String> {
    let target = match head.trim().strip_prefix("ref: ") {
        Some(reference) => std::fs::read_to_string(git.join(reference)).ok()?,
        None => head.to_owned(),
    };
    let target = target.trim().to_owned();
    (target.len() >= 7).then_some(target)
}

/// The database path an edit holds its lock on.
pub(crate) fn database_of(root: &Path) -> std::path::PathBuf {
    index_database_path(root)
}

#[cfg(test)]
mod coverage {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::*;
    use crate::edit::checkpoint;
    use crate::edit::plan::Planned;
    use crate::edit::write;

    const BEFORE: &str = "pub fn a() -> u8 {\n    1\n}\n";
    const AFTER: &str = "pub fn a() -> u8 {\n    2\n}\n";

    /// A fresh directory, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(label: &str) -> std::io::Result<Self> {
            let path =
                std::env::temp_dir().join(format!("phantom-apply-{label}-{}", std::process::id()));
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

    /// One planned file over `src/a.rs`, which is on disk holding BEFORE.
    fn planned(root: &Path) -> std::io::Result<Planned> {
        fs::create_dir_all(root.join("src"))?;
        fs::write(root.join("src/a.rs"), BEFORE)?;
        Ok(Planned {
            rel_path: "src/a.rs".to_owned(),
            source: write::read_source(root, "src/a.rs").ok().expect("source"),
            after: AFTER.as_bytes().to_vec(),
            changes: Vec::new(),
        })
    }

    /// A manifest naming one file, prepared.
    fn manifest(id: &str) -> Manifest {
        Manifest {
            id: id.to_owned(),
            created_at: 1,
            created_head_sha: None,
            graph_epoch: 1,
            operation: "replace".to_owned(),
            status: Status::Prepared,
            files: vec![FileRecord {
                rel_path: "src/a.rs".to_owned(),
                blake3_before: write::hex(BEFORE.as_bytes()),
                blake3_after: write::hex(AFTER.as_bytes()),
                mode: 0o644,
                dev: 0,
                ino: 0,
                line_ending: "lf".to_owned(),
                blob_path: checkpoint::blob_name(0),
            }],
        }
    }

    /// A checkpoint directory that cannot be created is a named failure,
    /// not a panic.
    #[test]
    fn a_checkpoint_dir_that_cannot_be_made_is_a_failure() {
        let scratch = Scratch::new("nocheckpoint").expect("scratch");
        // A regular file where the checkpoints directory should be.
        let blocked = scratch.path().join("checkpoints");
        fs::write(&blocked, b"x").expect("file");
        let plans = vec![planned(scratch.path()).expect("plan")];
        assert!(
            create_checkpoint(&blocked, &manifest("cp-1"), &plans).is_err(),
            "a blocked directory is refused"
        );
    }

    /// A manifest that cannot be written is a named failure, from `finish`
    /// and from `mark` alike.
    #[test]
    fn a_manifest_that_cannot_be_written_is_a_failure() {
        let scratch = Scratch::new("nomanifest").expect("scratch");
        let plans = vec![planned(scratch.path()).expect("plan")];
        let missing = scratch.path().join("absent");
        assert!(
            finish(&missing, manifest("cp-2"), &plans).is_err(),
            "finish refuses a missing checkpoint"
        );
        assert!(
            mark(&missing, &manifest("cp-3"), Status::Applied).is_err(),
            "mark refuses a missing checkpoint"
        );
    }

    /// A restore skips a file whose backup is gone, and one whose target
    /// has gone too, so neither stops the rollback.
    #[test]
    fn a_restore_skips_a_missing_blob_and_a_missing_target() {
        let scratch = Scratch::new("restore").expect("scratch");
        let plans = vec![planned(scratch.path()).expect("plan")];
        let empty = scratch.path().join("empty");
        checkpoint::make_dirs(&empty).expect("dirs");
        let probe = || Failure::new(ErrorKind::Usage, "probe");
        // The failure the caller passed is the one answered, whichever
        // files the restore had to skip.
        let _ = restore(&empty, &manifest("cp-4"), &plans, probe());
        // Now with a blob present but the target removed.
        let dirs = scratch.path().join("blobs");
        checkpoint::make_dirs(&dirs).expect("dirs");
        fs::write(dirs.join(checkpoint::blob_name(0)), BEFORE.as_bytes()).expect("blob");
        let target = plans.first().map(|planned| planned.source.path.clone());
        let target = target.expect("one plan");
        fs::remove_file(&target).expect("remove");
        let _ = restore(&dirs, &manifest("cp-5"), &plans, probe());
        assert!(!target.exists(), "the target stays gone");
    }
}
