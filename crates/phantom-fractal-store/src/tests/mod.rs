//! Shared throwaway fixtures for the store's tests, plus the module
//! split: `legacy` holds the W1/W2 rows still under grade, `dirs` the
//! directory work, `writes` the replace/remove/persist rows, `graph`
//! the crate-graph API rows, `lock` the W9 writer lock, `meta` the W9
//! meta setters, and `dump` the canonical dump.
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::UNIX_EPOCH;

/// A two-package workspace with one module per package both named `crate`,
/// plus an inline module, symbol call edges, and an import cycle inside one
/// package with a same-path module in the other.
///
/// This is the shape a multi-crate workspace has: `modules.path` is unique
/// only per target (`UNIQUE(target_id, path)`), so two crates both naming a
/// module `crate` are two rows with one display name and two ids.
pub(crate) fn seed_cycle_graph(path: &std::path::Path) {
    let conn = rusqlite::Connection::open(path).expect("seed sqlite");
    conn.execute_batch(
        "INSERT INTO packages(id, name, version, manifest_path) VALUES
             (1, 'alpha', '0.1.0', 'alpha/Cargo.toml'),
             (2, 'beta',  '0.1.0', 'beta/Cargo.toml');
         INSERT INTO targets(id, package_id, kind, name, root_file) VALUES
             (1, 1, 'lib', 'alpha', 'alpha/src/lib.rs'),
             (2, 2, 'lib', 'beta',  'beta/src/lib.rs');
         INSERT INTO files(id, path, lang, blake3, size, mtime_ns, parse_status) VALUES
             (1, 'alpha/src/lib.rs',   'rust', x'00', 1, 0, 'ok'),
             (2, 'alpha/src/inner.rs', 'rust', x'00', 1, 0, 'ok'),
             (3, 'beta/src/lib.rs',    'rust', x'00', 1, 0, 'ok');
         INSERT INTO modules(id, target_id, path, file_id, parent_id) VALUES
             (1, 1, 'crate', 1, NULL),
             (2, 1, 'crate::inner', 2, 1),
             (3, 2, 'crate', 3, NULL);
         INSERT INTO symbols(id, file_id, module_id, kind, name, qual_name, stable_key,
                             visibility, start_line, end_line, is_test) VALUES
             (1, 1, 1, 'function', 'alpha_fn',   'alpha_fn',   'a#alpha_fn#function#0',   'public',  1, 2, 0),
             (2, 2, 2, 'function', 'inner_fn',   'inner_fn',   'a#inner_fn#function#0',   'public',  1, 2, 0),
             (3, 3, 3, 'function', 'beta_fn',    'beta_fn',    'b#beta_fn#function#0',    'public',  1, 2, 0),
             (4, 1, 1, 'function', 'alpha_test', 'alpha_test', 'a#alpha_test#function#0', 'private', 5, 6, 1);
         INSERT INTO edges(kind, src_kind, src_id, dst_kind, dst_id, confidence, reason) VALUES
             ('import', 'module', 1, 'module', 2, 1.0, 'path-exact'),
             ('import', 'module', 2, 'module', 1, 1.0, 'path-exact'),
             ('import', 'module', 2, 'module', 2, 1.0, 'self'),
             ('call', 'symbol', 1, 'symbol', 2, 1.0, 'local'),
             ('call', 'symbol', 4, 'symbol', 1, 0.5, 'local');",
    )
    .expect("seed");
}

mod alias;
mod cochange;
mod cycles;
mod data_root;
mod defects;
mod detail;
mod dirs;
mod dump;
mod facts;
mod faults;
mod find;
mod graph;
mod hints;
mod legacy;
mod lift;
mod lock;
mod meta;
mod module_uses;
mod rank;
mod readonly;
mod reads;
mod reexport;
mod spans;
mod writes;

/// One process-wide guard for the tests that take or observe a global
/// test hook (the lock race window, the directory swap window): plain
/// libtest runs tests in threads of one process, so two hook-taking
/// tests would otherwise share a hook. `cargo nextest` isolates
/// processes and does not need it; it costs nothing there.
static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

struct TempDb {
    path: PathBuf,
}

impl TempDb {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "phantom-fractal-store-{label}-{}-{count}.db",
            process::id()
        ));
        Self { path }
    }
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDb {
    fn drop(&mut self) {
        let text = self.path.to_string_lossy().into_owned();
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(format!("{text}-wal"));
        let _ = fs::remove_file(format!("{text}-shm"));
    }
}

/// One throwaway data root with a `repos/<name>-<hash>` layout under it.
struct TempData {
    root: PathBuf,
}

impl TempData {
    fn new(label: &str) -> Self {
        static COUNTER: AtomicU32 = AtomicU32::new(0);
        let count = COUNTER.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "phantom-fractal-data-{label}-{}-{count}",
            process::id()
        ));
        Self { root }
    }

    fn repo_dir(&self) -> PathBuf {
        self.root
            .join("repos")
            .join(format!("ledger-{:08x}", process::id()))
    }

    fn db(&self) -> PathBuf {
        self.repo_dir().join("graph.db")
    }

    /// The whole data root, as the read-only tests snapshot it.
    fn data(&self) -> &Path {
        &self.root
    }
}

impl Drop for TempData {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn assert_outside_workspace(path: &Path) {
    let workspace = workspace_root().canonicalize().expect("workspace");
    let parent = path.parent().expect("parent").canonicalize().expect("temp");
    assert!(
        !parent.starts_with(&workspace),
        "database parent {parent:?} is inside {workspace:?}"
    );
}

fn list_worktree() -> Vec<String> {
    fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) => return,
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name();
            if name == "target" || name == ".git" {
                continue;
            }
            if path.is_dir() {
                walk(root, &path, out);
            } else if let Ok(rel) = path.strip_prefix(root) {
                out.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    let root = workspace_root().canonicalize().expect("workspace");
    let mut out = Vec::new();
    walk(&root, &root, &mut out);
    out.sort();
    out
}

fn file_bytes(path: &Path) -> Vec<u8> {
    fs::read(path).expect("read db")
}

fn assert_unchanged(path: &Path, before: &[u8]) {
    assert_eq!(file_bytes(path), before);
    let text = path.to_string_lossy();
    assert!(!Path::new(&format!("{text}-wal")).exists());
    assert!(!Path::new(&format!("{text}-shm")).exists());
}

fn file_mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    fs::metadata(path)
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()))
        .permissions()
        .mode()
        & 0o777
}

fn mkdir_explicit(path: &Path, mode: u32) {
    use std::os::unix::fs::DirBuilderExt;
    let mut dirs = std::fs::DirBuilder::new();
    dirs.mode(mode);
    dirs.create(path)
        .unwrap_or_else(|err| panic!("{}: {err}", path.display()));
}

fn fixture_for(name: &str) -> (String, i64) {
    let path = workspace_root().join("fixtures").join("extract").join(name);
    let source = fs::read_to_string(&path).expect("fixture");
    let mtime_ns = fs::metadata(&path)
        .ok()
        .and_then(|meta| meta.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .and_then(|dur| i64::try_from(dur.as_nanos()).ok())
        .unwrap_or(0);
    (source, mtime_ns)
}

fn fixture() -> (String, i64) {
    fixture_for("items.rs")
}

fn master_rows(path: &Path) -> Vec<(String, String)> {
    let conn = rusqlite::Connection::open(path).expect("sqlite");
    let mut statement = conn
        .prepare("SELECT type, name FROM sqlite_master ORDER BY 1, 2")
        .expect("master");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query")
        .map(|row| row.expect("row"))
        .collect()
}
