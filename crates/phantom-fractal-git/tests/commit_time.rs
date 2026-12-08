//! `commit_time` reads the committer time of a stored commit, and nothing
//! else: no repo, an unborn HEAD, or an unknown id is `None`.
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicU32, Ordering};

/// A fresh directory under the system temp dir, removed on drop.
struct TempDir(PathBuf);
impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let path = std::env::temp_dir().join(format!(
            "phantom-fractal-git-commit-time-{label}-{}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp dir");
        Self(path.canonicalize().expect("canonical temp dir"))
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Runs `git` in `root` with a fixed identity and no outside config.
fn git(root: &Path, args: &[&str], date: Option<&str>) -> String {
    let mut command = Command::new("git");
    command
        .current_dir(root)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Test")
        .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
        .env("GIT_COMMITTER_NAME", "Test")
        .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
        .env("LC_ALL", "C")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "core.autocrlf=false",
        ]);
    if let Some(date) = date {
        command
            .env("GIT_AUTHOR_DATE", date)
            .env("GIT_COMMITTER_DATE", date);
    }
    let output = command.args(args).output().expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("utf-8 output")
}

#[test]
fn commit_time_reads_the_stored_commit_and_nothing_else() {
    let dir = TempDir::new("repo");
    let root = dir.path();
    git(root, &["init", "-q", "-b", "main"], None);
    fs::write(root.join("a.txt"), "a\n").expect("write");
    git(root, &["add", "a.txt"], None);
    // 2025-06-15T15:06:40Z.
    git(
        root,
        &["commit", "-q", "-m", "one"],
        Some("2025-06-15T15:06:40Z"),
    );
    let head = git(root, &["rev-parse", "HEAD"], None).trim().to_owned();
    assert_eq!(
        phantom_fractal_git::commit_time(root, &head).expect("read"),
        Some(1_750_000_000)
    );
    assert_eq!(
        phantom_fractal_git::commit_time(root, &"0".repeat(40)).expect("unknown"),
        None,
        "an id no commit answers is None"
    );
    let elsewhere = TempDir::new("plain");
    assert_eq!(
        phantom_fractal_git::commit_time(elsewhere.path(), &head).expect("not a repo"),
        None,
        "a directory that is not a work tree is None"
    );
    assert_eq!(
        phantom_fractal_git::commit_time(root, "not-hex").expect("malformed"),
        None,
        "a malformed id is None"
    );
}
