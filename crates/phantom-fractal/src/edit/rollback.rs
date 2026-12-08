//! Rolling one checkpoint back (SPEC-w22 G2a, probes G2-3 and G2-5..G2-7).
//!
//! The manifest is marked `rolling_back` and flushed **before** the first
//! byte is restored, so a crash mid-rollback leaves a state that says so
//! and a restart never reads the edit as applied. Every target is checked
//! again just before it is replaced: a file that is gone, is a symlink, or
//! is no longer the file the edit wrote is refused whatever `--force`
//! says, because restoring over it would put bytes where they do not
//! belong.
//!
//! `--force` turns off the three drift refusals only: a moved
//! `graph_epoch`, a target whose bytes are no longer `blake3_after`, and a
//! checkpoint that changed nothing. It also lets an interrupted rollback
//! be finished.

use std::path::Path;

use phantom_fractal_proto::ErrorKind;
use phantom_fractal_store::Store;
use serde::Serialize;

use crate::ops::Failure;

use super::apply;
use super::checkpoint::{self, Manifest, Status};
use super::write;

/// The `data` of `checkpoint rollback`.
#[derive(Debug, Serialize)]
pub(crate) struct RollbackOutcome {
    /// The checkpoint's id.
    pub(crate) id: String,
    /// The status after the call.
    pub(crate) status: &'static str,
    /// One restored path per file.
    pub(crate) restored: Vec<String>,
    /// True when `--force` let a drifted checkpoint through.
    pub(crate) forced: bool,
}

/// What the caller allows a rollback to overlook.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Permissions {
    /// Ignore a moved epoch, drifted bytes, or a no-op checkpoint.
    pub(crate) force: bool,
}

impl Permissions {
    /// True when `--force` was given.
    fn forced(self) -> bool {
        self.force
    }
}

/// Rolls `id` back onto the tree at `root`.
pub(crate) fn rollback(
    root: &Path,
    store: &Store,
    id: &str,
    allowed: Permissions,
) -> Result<RollbackOutcome, Failure> {
    let dir = checkpoint::dir_of(root)
        .ok_or_else(|| Failure::new(ErrorKind::NoIndex, "no index for this path"))?;
    let (checkpoint, manifest) = checkpoint::read(&dir, id)
        .ok_or_else(|| Failure::new(ErrorKind::NotFound, format!("no checkpoint {id}")))?;
    precheck(store, root, &manifest, allowed)?;
    let restored = roll(&checkpoint, root, &manifest)?;
    Ok(RollbackOutcome {
        id: manifest.id,
        status: Status::RolledBack.as_str(),
        restored,
        forced: allowed.forced(),
    })
}

/// Every refusal a rollback makes before it writes anything.
fn precheck(
    store: &Store,
    root: &Path,
    manifest: &Manifest,
    allowed: Permissions,
) -> Result<(), Failure> {
    refuse_in_flight(manifest, allowed)?;
    check_epoch(store, manifest, allowed)?;
    check_noop(manifest, allowed)?;
    check_targets(root, manifest, allowed)
}

/// Marks the checkpoint rolling back, restores every file, then marks it
/// rolled back.
fn roll(checkpoint: &Path, root: &Path, manifest: &Manifest) -> Result<Vec<String>, Failure> {
    apply::mark(checkpoint, manifest, Status::RollingBack)?;
    let restored = restore_all(root, checkpoint, manifest)?;
    apply::mark(checkpoint, manifest, Status::RolledBack)?;
    Ok(restored)
}

/// Refuses a checkpoint an interrupted rollback left in flight, unless the
/// caller asked to finish it.
fn refuse_in_flight(manifest: &Manifest, allowed: Permissions) -> Result<(), Failure> {
    if manifest.status == Status::RollingBack && !allowed.forced() {
        return Err(Failure::new(
            ErrorKind::Usage,
            format!(
                "checkpoint {} was interrupted mid-rollback; finish it with --force",
                manifest.id
            ),
        ));
    }
    Ok(())
}

/// Refuses a checkpoint taken against another index state.
fn check_epoch(store: &Store, manifest: &Manifest, allowed: Permissions) -> Result<(), Failure> {
    if store.graph_epoch()? == manifest.graph_epoch || allowed.forced() {
        return Ok(());
    }
    Err(Failure::new(
        ErrorKind::Usage,
        format!(
            "checkpoint {} belongs to another index state; reindex or use --force",
            manifest.id
        ),
    ))
}

/// Refuses a checkpoint that changed nothing, which a rollback cannot
/// verify, unless it was forced.
fn check_noop(manifest: &Manifest, allowed: Permissions) -> Result<(), Failure> {
    let noop = manifest
        .files
        .iter()
        .any(|record| record.blake3_before == record.blake3_after);
    if !noop || allowed.forced() {
        return Ok(());
    }
    Err(Failure::new(
        ErrorKind::Usage,
        format!("checkpoint {} changed no bytes; use --force", manifest.id),
    ))
}

/// Refuses a target that is gone, is a symlink, or is another file now,
/// whatever `--force` says; and a target whose bytes drifted unless forced.
fn check_targets(root: &Path, manifest: &Manifest, allowed: Permissions) -> Result<(), Failure> {
    for record in &manifest.files {
        let source = write::read_source(root, &record.rel_path).map_err(|_| {
            Failure::new(
                ErrorKind::NotFound,
                format!("{} is missing; refusing a partial restore", record.rel_path),
            )
        })?;
        if (source.dev, source.ino) != (record.dev, record.ino) {
            return Err(Failure::new(
                ErrorKind::Usage,
                format!("{} is not the file the edit wrote", record.rel_path),
            ));
        }
        let drifted = write::hex(&source.bytes) != record.blake3_after;
        if drifted && !allowed.forced() {
            return Err(Failure::new(
                ErrorKind::Usage,
                format!("{} changed since the edit; use --force", record.rel_path),
            ));
        }
    }
    Ok(())
}

/// Restores every file from its backup, in order.
fn restore_all(
    root: &Path,
    checkpoint: &Path,
    manifest: &Manifest,
) -> Result<Vec<String>, Failure> {
    let mut restored = Vec::with_capacity(manifest.files.len());
    for (index, record) in manifest.files.iter().enumerate() {
        let bytes = checkpoint::read_blob(checkpoint, index).ok_or_else(|| {
            Failure::new(
                ErrorKind::Usage,
                format!("the backup of {} is gone", record.rel_path),
            )
        })?;
        let source = write::read_source(root, &record.rel_path)?;
        write::write_atomic(&source.path, &bytes, record.mode, record.dev, record.ino)?;
        restored.push(record.rel_path.clone());
    }
    Ok(restored)
}
