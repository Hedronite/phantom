//! Go scan-budget index must count toward `source_skipped` (rebuild parse_errors path).

mod common;

use std::fs;

use common::TempDir;
use phantom_fractal_extract::index;
use phantom_fractal_lang_go::with_test_scan_limits;
use phantom_fractal_lang_rust::RustLanguage;
use phantom_fractal_store::Store;

#[test]
fn go_scan_budget_index_increments_source_skipped() {
    let root = TempDir::new("go-scan-budget");
    fs::write(root.path().join("go.mod"), "module gbudget\n\ngo 1.26\n").expect("gomod");
    let mut src = String::from("package p\nfunc F() int {\nif x == 0 { return 0 }\n");
    for i in 1..120 {
        src.push_str(&format!("else if x == {i} {{ return {i} }}\n"));
    }
    src.push_str("return -1\n}\n");
    fs::write(root.path().join("big.go"), &src).expect("write");
    let db = TempDir::new("go-scan-budget-db");
    let mut store = Store::open(&db.path().join("g.db")).expect("open");
    let rust = RustLanguage::new().expect("rust");
    with_test_scan_limits(32, 131_072, || {
        index(root.path(), &mut store, &rust).expect("index");
    });
    assert!(
        store.source_skipped().expect("read").unwrap_or(0) >= 1,
        "rebuild must count scan-budget skips"
    );
}
