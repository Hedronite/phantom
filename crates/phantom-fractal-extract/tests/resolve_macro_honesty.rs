#![allow(unused_variables, dead_code, unused_imports)]
//! Macro-token path edges stay below 1.0 confidence (W17 P2).
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

mod common;
mod fixture;

use fixture::{run, setup};
use phantom_fractal_lang::{Reason, RefKind};
use phantom_fractal_lang_rust::{MACRO_ARG_CONFIDENCE_CAP, resolve};

const FIXTURE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/resolve-macro-honesty"
);

#[test]
fn macro_arg_path_edges_are_capped_below_one() {
    let mut s = setup(FIXTURE);
    run(&mut s);
    let input = s.store.resolve_input().expect("resolve input");
    let (edges, _) = resolve(&input);
    let macro_ids: std::collections::HashSet<_> = input
        .refs
        .iter()
        .filter(|r| r.kind == RefKind::MacroArg)
        .map(|r| r.id)
        .collect();
    let macro_edges: Vec<_> = edges
        .iter()
        .filter(|e| macro_ids.contains(&e.ref_id))
        .collect();
    assert!(!macro_edges.is_empty(), "expected placed macro_arg edges");
    for e in &macro_edges {
        assert!(e.confidence < 1.0, "macro_arg edge must be < 1.0: {:?}", e);
        assert!(e.confidence <= MACRO_ARG_CONFIDENCE_CAP + 1e-9);
        if e.reason == Reason::PathExact {
            assert!((e.confidence - MACRO_ARG_CONFIDENCE_CAP).abs() < 1e-9);
        }
    }
}
