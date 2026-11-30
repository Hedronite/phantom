//! Read-only git co-change mining (SPEC-w8 G1c, canon §7.2).
//!
//! [`mine`] opens a root's repository isolated (no system, global or
//! environment config, no includes, no `git` binary), walks every commit
//! reachable from HEAD through all parents inside a [`Window`], diffs
//! each non-merge commit's tree against its parent's, follows renames to
//! current paths, and scores every pair of indexed files that changed
//! together. The result is the store's [`Scan`], ready for
//! `write_cochange`.
//!
//! It only reads objects and refs. It never writes to the tree or `.git`,
//! never searches upward from the root, spawns no process, and reads no
//! author, email or message text: of each commit it takes the committer
//! time, the tree and the parent ids.
//!
//! gix calls are limited to the G1a allowlist ([`history`] holds all of
//! them). Rename tracking is Phantom's own ([`rename`]), because gix's
//! needs features the D2 amendment bans.
#![forbid(unsafe_code)]

mod changes;
mod count;
mod history;
mod rename;
mod score;

use std::collections::BTreeSet;
use std::error::Error;
use std::fmt;
use std::path::Path;

pub use changes::{Base, Changed, Changes, ChangesError, FileChange, MIN_OID_HEX, changes};
pub use count::{CountPartner, CountScan};
pub use phantom_fractal_store::CochangeScan as Scan;
pub use rename::{MIN_SIMILARITY_PERCENT, similarity};
pub use score::{BULK_FILES, HALF_LIFE_DAYS, MIN_TOGETHER, TOP_PARTNERS, decay};

/// How much history [`mine`] reads (D4, as amended: "all commits, skip
/// merges"): every commit reachable from HEAD through all parents, each
/// once, newest first by committer time with ties by oid. The walk stops
/// once it has visited `max_commits` commits, merges included, or when the
/// newest unvisited commit is older than HEAD's committer time minus
/// `days`, whichever comes first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    /// 1 to [`Window::MAX_DAYS`]; the caller checks the range.
    pub days: u32,
    /// 1 to [`Window::MAX_COMMITS`]; the caller checks the range.
    pub max_commits: u32,
}

impl Window {
    pub const DEFAULT_DAYS: u32 = 365;
    pub const DEFAULT_COMMITS: u32 = 5_000;
    pub const MAX_DAYS: u32 = 3_650;
    pub const MAX_COMMITS: u32 = 50_000;

    /// True when both fields are in their ranges.
    pub fn in_range(&self) -> bool {
        (1..=Self::MAX_DAYS).contains(&self.days)
            && (1..=Self::MAX_COMMITS).contains(&self.max_commits)
    }

    /// The canonical `window_json`:
    /// `{"days":D,"max_commits":C,"walk":"all-parents"}`.
    pub fn to_json(&self) -> String {
        format!(
            "{{\"days\":{},\"max_commits\":{},\"walk\":\"all-parents\"}}",
            self.days, self.max_commits
        )
    }
}

impl Default for Window {
    /// 365 days, 5,000 commits.
    fn default() -> Self {
        Self {
            days: Self::DEFAULT_DAYS,
            max_commits: Self::DEFAULT_COMMITS,
        }
    }
}

/// What a git read answered: a failure, or (A8) a path that is not
/// tracked at HEAD.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitError {
    /// A repository that opened as a root but could not be read.
    Read(String),
    /// The asked path is an entry of no tree at HEAD, so it has no
    /// partners to count; the caller answers not_found and points at git.
    NotTracked { path: String, head: String },
}

impl GitError {
    pub(crate) fn new(err: impl fmt::Display) -> Self {
        Self::Read(err.to_string())
    }
}

impl fmt::Display for GitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(err) => write!(f, "git history could not be read: {err}"),
            Self::NotTracked { path, head } => write!(
                f,
                "{path} is not tracked at HEAD ({head}); use git log for its history"
            ),
        }
    }
}

impl Error for GitError {}

/// HEAD's commit oid at `root`, as the hex text a [`Scan`] stores in
/// `last_oid`, without walking any history. `Ok(None)` for exactly the
/// roots [`mine`] answers `None` for, through the same isolated,
/// root-only open. `index` compares it with the stored scan's head to
/// decide whether to mine.
pub fn head(root: &Path) -> Result<Option<String>, GitError> {
    Ok(history::open(root)?.map(|(_, head)| head.to_string()))
}

/// The committer time, in unix seconds, of the commit `hex` names at
/// `root`. `Ok(None)` when `root` is not the top of a git work tree, HEAD
/// is unborn, or `hex` names no commit there. Reads objects only.
pub fn commit_time(root: &Path, hex: &str) -> Result<Option<i64>, GitError> {
    let Some((repo, _)) = history::open(root)? else {
        return Ok(None);
    };
    let Ok(oid) = gix::ObjectId::from_hex(hex.as_bytes()) else {
        return Ok(None);
    };
    match repo.find_commit(oid) {
        Ok(commit) => Ok(Some(commit.time().map_err(GitError::new)?.seconds)),
        Err(_) => Ok(None),
    }
}

/// The raw co-change counts of `path` at `root` over `window`: every other
/// tracked path with the kept non-merge commits it shares, no decay, no
/// lift floor, bulk commits skipped and counted, sorted by count then
/// path. Computed at query time with the same in-process history walk
/// [`mine`] uses; nothing is stored and nothing is written.
///
/// A8: a `path` that is not tracked at HEAD answers
/// [`GitError::NotTracked`] with HEAD's id, never an empty partner list,
/// so a caller can say so and point at git. `Ok(None)` in exactly the
/// cases [`mine`] answers `None`.
pub fn cochange_counts(
    root: &Path,
    window: &Window,
    path: &str,
) -> Result<Option<CountScan>, GitError> {
    let Some(history) = history::read(root, window)? else {
        return Ok(None);
    };
    let Some(tracked) = history::tracks(root, path)? else {
        return Ok(None);
    };
    if !tracked {
        return Err(GitError::NotTracked {
            path: path.to_owned(),
            head: history.head.clone(),
        });
    }
    Ok(Some(count::count(&history, path)))
}
/// The co-change scan of `root`, counting only paths in `indexed_paths`
/// (root-relative, `/`-separated, as the store keeps them).
///
/// `Ok(None)` when `root` is not the top of a git work tree: it has no
/// `.git`, the repository does not open, its work tree is elsewhere (so
/// `root` is a subdirectory or the repository is bare), or HEAD is
/// unborn. The same repository, HEAD and window always give an equal scan.
pub fn mine(
    root: &Path,
    window: &Window,
    indexed_paths: &BTreeSet<String>,
) -> Result<Option<Scan>, GitError> {
    let Some(history) = history::read(root, window)? else {
        return Ok(None);
    };
    Ok(Some(score::score(&history, window, indexed_paths)))
}
