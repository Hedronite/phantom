#![allow(unused_variables, dead_code, unused_imports)]
//! Go scan-budget index must count toward `source_skipped` (rebuild parse_errors path).
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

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
    let mut src =
        String::from("package p\n\nfunc F(x int) int {\n\tif x == 0 {\n\t\treturn 0\n\t}");
    for i in 1..120 {
        src.push_str(&format!(" else if x == {i} {{\n\t\treturn {i}\n\t}}"));
    }
    src.push_str("\n\treturn -1\n}\n");
    fs::write(root.path().join("big.go"), &src).expect("write");
    let db = TempDir::new("go-scan-budget-db");
    let mut store = Store::open(&db.path().join("g.db")).expect("open");
    let rust = RustLanguage::new().expect("rust");
    with_test_scan_limits(32, 131_072, || {
        index(root.path(), &mut store).expect("index");
    });
    assert_eq!(
        store.source_skipped().expect("read"),
        Some(1),
        "the rebuild must count exactly the scan-budget skip"
    );
}
