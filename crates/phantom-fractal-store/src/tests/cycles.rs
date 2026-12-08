//! The `cycles` store accessors over a two-crate workspace fixture
//! (SPEC-w22 G1a): ids, package context, and both test filters.
use super::{TempDb, assert_outside_workspace, seed_cycle_graph};
use crate::TestFilter;

#[test]
fn module_labels_keep_two_crates_that_both_name_a_module_crate() {
    let db = TempDb::new("cycles-labels");
    assert_outside_workspace(db.path());
    let store = crate::Store::open(db.path()).expect("open");
    seed_cycle_graph(db.path());
    let labels = store.module_labels().expect("labels");
    assert_eq!(labels.len(), 3, "{labels:?}");
    let pairs: Vec<(&str, &str)> = labels
        .iter()
        .map(|label| (label.path.as_str(), label.package.as_str()))
        .collect();
    assert!(pairs.contains(&("crate", "alpha")), "{pairs:?}");
    assert!(pairs.contains(&("crate", "beta")), "{pairs:?}");
    assert!(pairs.contains(&("crate::inner", "alpha")), "{pairs:?}");
    let mut ids: Vec<i64> = labels.iter().map(|label| label.id).collect();
    ids.sort_unstable();
    ids.dedup();
    assert_eq!(ids.len(), 3, "three distinct ids");
}

#[test]
fn import_module_edges_drop_the_self_edge_and_keep_the_cycle() {
    let db = TempDb::new("cycles-imports");
    assert_outside_workspace(db.path());
    let store = crate::Store::open(db.path()).expect("open");
    seed_cycle_graph(db.path());
    let imports = store.import_module_edges().expect("imports");
    assert_eq!(imports.len(), 2, "the self-edge is dropped: {imports:?}");
    assert!(
        imports
            .iter()
            .all(|edge| edge.dst_module != edge.src_module),
        "{imports:?}"
    );
    let pairs: Vec<(i64, i64)> = imports
        .iter()
        .map(|edge| (edge.src_module, edge.dst_module))
        .collect();
    assert!(
        pairs.contains(&(1, 2)) && pairs.contains(&(2, 1)),
        "{pairs:?}"
    );
}

#[test]
fn call_edges_respect_the_test_filter_and_the_confidence_floor() {
    let db = TempDb::new("cycles-calls");
    assert_outside_workspace(db.path());
    let store = crate::Store::open(db.path()).expect("open");
    seed_cycle_graph(db.path());
    let mut all: Vec<(i64, i64, f64)> = store
        .call_edges(0.0, TestFilter::KeepTests)
        .expect("calls")
        .into_iter()
        .map(|edge| (edge.src_id, edge.dst_id, edge.confidence))
        .collect();
    all.sort_by_key(|&(src, dst, _)| (src, dst));
    // Both edges arrive with their own ids and confidence, not a constant.
    assert_eq!(all, vec![(1, 2, 1.0), (4, 1, 0.5)], "every column survives");
    let kept: Vec<(i64, i64)> = store
        .call_edges(0.0, TestFilter::ExcludeTests)
        .expect("calls")
        .into_iter()
        .map(|edge| (edge.src_id, edge.dst_id))
        .collect();
    assert_eq!(kept, vec![(1, 2)], "the test edge is dropped: {kept:?}");
    let high: Vec<f64> = store
        .call_edges(1.0, TestFilter::KeepTests)
        .expect("calls")
        .into_iter()
        .map(|edge| edge.confidence)
        .collect();
    assert_eq!(high, vec![1.0], "only the 1.0 edge survives: {high:?}");
    let named = store
        .call_edges(0.0, TestFilter::KeepTests)
        .expect("calls")
        .into_iter()
        .map(|edge| (edge.src_name, edge.dst_name))
        .collect::<Vec<(String, String)>>();
    assert!(
        named
            .iter()
            .any(|(src, dst)| src == "alpha/src/lib.rs::alpha_fn"
                && dst == "alpha/src/inner.rs::inner_fn"),
        "both ends are named: {named:?}"
    );
}

/// An import edge whose destination is a symbol projects to the module the
/// symbol lives in, and an edge to a symbol with no module is dropped.
#[test]
fn an_import_to_a_symbol_projects_to_its_module() {
    let db = TempDb::new("cycles-symbol-import");
    assert_outside_workspace(db.path());
    let store = crate::Store::open(db.path()).expect("open");
    seed_cycle_graph(db.path());
    let conn = rusqlite::Connection::open(db.path()).expect("sqlite");
    conn.execute_batch(
        "INSERT INTO edges(kind, src_kind, src_id, dst_kind, dst_id, confidence, reason) VALUES
             ('import', 'module', 1, 'symbol', 2, 0.5, 'qualified');
         INSERT INTO edges(kind, src_kind, src_id, dst_kind, dst_id, confidence, reason) VALUES
             ('import', 'module', 3, 'symbol', 999, 0.5, 'dangling');",
    )
    .expect("edges");
    let imports = store.import_module_edges().expect("imports");
    let projected: Vec<(i64, i64, f64)> = imports
        .iter()
        .map(|edge| (edge.src_module, edge.dst_module, edge.confidence))
        .collect();
    assert!(
        projected.contains(&(1, 2, 0.5)),
        "module 1 imports the module symbol 2 lives in: {projected:?}"
    );
    assert!(
        !projected.iter().any(|&(src, _, _)| src == 3),
        "an edge to an unknown symbol has no module: {projected:?}"
    );
}
