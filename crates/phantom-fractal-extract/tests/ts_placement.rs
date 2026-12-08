#![allow(unused_variables, dead_code, unused_imports)]
//! SymbolIndex placement for W19 TS callable shapes (`fixtures/ts-placement`).
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

mod common;

use std::collections::HashSet;

use common::{TempDir, copy_tree};
use phantom_fractal_extract::index;
use phantom_fractal_lang::{Id, RefKind};
use phantom_fractal_store::Store;
use std::path::Path;

const FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../fixtures/ts-placement");

fn call_mark_ids(store: &Store) -> Vec<Option<Id>> {
    let input = store.resolve_input().expect("resolve input");
    input
        .refs
        .iter()
        .filter(|r| r.kind == RefKind::Call && r.text == "mark")
        .map(|r| r.from)
        .collect()
}

#[test]
fn six_callable_shapes_place_mark_calls() {
    let repo = TempDir::new("ts-placement");
    copy_tree(Path::new(FIXTURE), repo.path());
    let db = TempDir::new("ts-placement-db");
    let mut store = Store::open(&db.path().join("graph.db")).expect("open store");
    index(repo.path(), &mut store).expect("index");
    let placed: Vec<Id> = call_mark_ids(&store).into_iter().flatten().collect();
    assert_eq!(placed.len(), 7, "every mark() call gets from_symbol");
    assert!(
        placed.iter().all(|&id| id != 0),
        "from_symbol ids must be non-zero: {placed:?}"
    );
    let unique: HashSet<_> = placed.iter().copied().collect();
    assert!(
        unique.len() >= 6,
        "distinct enclosing symbols for the six shapes: {unique:?}"
    );
}
