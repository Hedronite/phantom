//! SQL facts reads (W19 G3a).
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

use phantom_fractal_lang_rust::RustLanguage;

use super::{TempDb, assert_outside_workspace};
use crate::Store;
use crate::facts::{FactsFilter, FactsSummaryCounts};

fn language() -> RustLanguage {
    RustLanguage::new().expect("grammar")
}

#[test]
fn summary_counts_and_page_truncation() {
    let db = TempDb::new("facts-page");
    assert_outside_workspace(db.path());
    let mut store = Store::open(db.path()).expect("open");
    let rust = language();
    store
        .put_source(
            "src/a.rs",
            "pub fn one() {}\npub fn two() {}\npub fn three() {}\n",
            0,
            &rust,
        )
        .expect("write");
    let filter = FactsFilter::default();
    let summary = store.facts_summary(&filter).expect("summary");
    assert_eq!(summary.items, 3);
    let page = store.facts_items(&filter, 4).expect("page");
    assert!(!page.truncated);
    assert_eq!(page.rows.len(), 3);
    let cut = store.facts_items(&filter, 3).expect("cut");
    assert!(cut.truncated);
    assert_eq!(cut.rows.len(), 2);
}

#[test]
fn summary_zero_when_empty() {
    let db = TempDb::new("facts-empty");
    assert_outside_workspace(db.path());
    let store = Store::open(db.path()).expect("open");
    let counts = store
        .facts_summary(&FactsFilter::default())
        .expect("summary");
    assert_eq!(counts, FactsSummaryCounts::default());
}

#[test]
fn items_visibility_filter_and_import_glob() {
    let db = TempDb::new("facts-vis");
    assert_outside_workspace(db.path());
    let mut store = Store::open(db.path()).expect("open");
    let rust = language();
    store
        .put_source(
            "src/mix.rs",
            "pub fn open() {}\nfn closed() {}\nuse std::collections::*;\n",
            0,
            &rust,
        )
        .expect("write");
    let all = store
        .facts_items(&FactsFilter::default(), 10)
        .expect("items")
        .rows;
    assert_eq!(all.len(), 2);
    let private = store
        .facts_items(
            &FactsFilter {
                visibility: Some(vec!["private".to_owned()]),
                ..FactsFilter::default()
            },
            10,
        )
        .expect("private")
        .rows;
    assert_eq!(private.len(), 1);
    assert_eq!(private[0].name, "closed");
    let imports = store
        .facts_imports(&FactsFilter::default(), 10)
        .expect("imports")
        .rows;
    assert_eq!(imports.len(), 1);
    assert!(imports[0].glob);
}

#[test]
fn imports_visibility_filter() {
    let db = TempDb::new("facts-ref-vis");
    assert_outside_workspace(db.path());
    let mut store = Store::open(db.path()).expect("open");
    let rust = language();
    store
        .put_source(
            "src/imp.rs",
            "use std::io;\npub use std::fmt::Debug;\n",
            0,
            &rust,
        )
        .expect("write");
    let all = store
        .facts_imports(&FactsFilter::default(), 10)
        .expect("all")
        .rows;
    assert_eq!(all.len(), 2);
    let public_only = store
        .facts_imports(
            &FactsFilter {
                visibility: Some(vec!["public".to_owned()]),
                ..FactsFilter::default()
            },
            10,
        )
        .expect("public")
        .rows;
    assert_eq!(public_only.len(), 1);
}

#[test]
fn path_prefix_does_not_treat_percent_as_like_wildcard() {
    let db = TempDb::new("facts-like-path");
    assert_outside_workspace(db.path());
    let mut store = Store::open(db.path()).expect("open");
    let rust = language();
    store
        .put_source("src%/ok.rs", "pub fn matched() {}\n", 0, &rust)
        .expect("percent path");
    store
        .put_source("src-evil/hidden.rs", "pub fn evil() {}\n", 0, &rust)
        .expect("evil path");
    let filter = FactsFilter {
        path_prefix: Some("src%".to_owned()),
        ..FactsFilter::default()
    };
    let rows = store.facts_items(&filter, 10).expect("items").rows;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].path, "src%/ok.rs");
    assert_eq!(rows[0].name, "matched");
}
