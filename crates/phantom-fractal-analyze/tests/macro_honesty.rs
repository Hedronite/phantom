#![allow(unused_variables, dead_code, unused_imports)]
//! Impact and graph exactness with macro-token callers (W17 P2).
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use phantom_fractal_analyze::{ImpactOptions, impact};
use phantom_fractal_extract::index;
use phantom_fractal_lang_rust::RustLanguage;
use phantom_fractal_store::Store;

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/resolve-macro-honesty"
);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = std::env::temp_dir().join(format!(
            "phantom-analyze-{label}-{}-{nanos}-{}",
            process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).expect("temp");
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_tree(from: &Path, to: &Path) {
    for entry in fs::read_dir(from).expect("read_dir") {
        let entry = entry.expect("entry");
        let dest = to.join(entry.file_name());
        if entry.file_type().expect("ft").is_dir() {
            fs::create_dir_all(&dest).expect("mkdir");
            copy_tree(&entry.path(), &dest);
        } else {
            if let Some(parent) = dest.parent() {
                fs::create_dir_all(parent).ok();
            }
            fs::copy(entry.path(), &dest).expect("copy");
        }
    }
}

fn find_symbol(store: &Store, name: &str) -> i64 {
    store
        .resolve_input()
        .expect("input")
        .symbols
        .iter()
        .find(|s| s.name == name)
        .map(|s| s.id)
        .unwrap_or_else(|| panic!("symbol {name}"))
}

#[test]
fn impact_on_y_is_not_exact_when_only_macro_token_callers() {
    let repo = TempDir::new("macro");
    copy_tree(Path::new(FIXTURE), repo.0.as_path());
    let db = TempDir::new("db");
    let mut store = Store::open(&db.0.join("graph.db")).expect("open");
    let rust = RustLanguage::new().expect("rust");
    index(repo.0.as_path(), &mut store).expect("index");
    let y = find_symbol(&store, "y");
    let imp = impact(&store, y, &ImpactOptions::default()).expect("impact");
    assert!(
        !imp.exact,
        "impact y must be inexact when macro_arg callers cap < 1.0"
    );
    assert!(
        imp.reasons
            .iter()
            .any(|r| { r.reason.as_str() == "macro_boundary" }),
        "impact y must carry macro_boundary: {:?}",
        imp.reasons
    );
    let mb = imp
        .reasons
        .iter()
        .find(|r| r.reason.as_str() == "macro_boundary")
        .expect("macro_boundary");
    assert!(
        mb.count.unwrap_or(0) > 0,
        "macro_boundary count must cover placed macro callers"
    );
}
