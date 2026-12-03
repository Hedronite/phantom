//! TypeScript call resolver (W18 G2b).

mod bans;
mod calls;
mod context;
mod links;

use std::collections::HashMap;

use phantom_fractal_lang::{
    Edge, Graph, Id, Reason, ResolveCounts, ResolveInput, Resolver,
    Symbol, SymbolKind,
};

use calls::resolve_calls;
use context::TsIndex;
use links::collect_import_links;

#[derive(Debug, Default, Clone, Copy)]
pub struct TsResolver;

impl TsResolver {
    pub fn new() -> Self {
        Self
    }
}

impl Resolver for TsResolver {
    fn name(&self) -> &'static str {
        "ts"
    }

    fn resolve(&self, input: &ResolveInput) -> (Vec<Edge>, ResolveCounts) {
        let g = self.resolve_graph(input);
        (g.calls, g.counts)
    }

    fn resolve_graph(&self, input: &ResolveInput) -> Graph {
        let idx = TsIndex::build(input);
        let mut links = Vec::new();
        collect_import_links(input, &idx, &mut links);
        let (calls, counts) = resolve_calls(input, &idx);
        Graph {
            calls,
            counts,
            links,
        }
    }
}

pub(crate) fn symbol_is_class(sym: &Symbol) -> bool {
    sym.kind == SymbolKind::Class
}

pub(crate) fn unique_callable<'a>(
    idx: &'a TsIndex<'a>,
    module: Id,
    name: &str,
) -> Option<&'a Symbol> {
    let hits = idx.callable_in_mod(module, name);
    if hits.len() == 1 {
        Some(hits[0])
    } else {
        None
    }
}

pub(crate) fn push_edge(
    out: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
    ref_id: Id,
    source: Id,
    target: Id,
    confidence: f64,
    reason: Reason,
) {
    if confidence >= 1.0 {
        counts.edges += 1;
    }
    out.push(Edge {
        ref_id,
        source,
        target,
        confidence,
        reason,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use phantom_fractal_lang::{CallRef, Module, RefKind, Target, TargetKind};

    fn minimal_input() -> ResolveInput {
        ResolveInput {
            targets: vec![Target {
                id: 1,
                package: "pkg".into(),
                name: "pkg".into(),
                kind: TargetKind::Lib,
                root: "src/a.ts".into(),
            }],
            modules: vec![Module {
                id: 1,
                target: 1,
                parent: None,
                path: String::new(),
                file: "src/a.ts".into(),
                scope: String::new(),
            }],
            symbols: vec![Symbol {
                id: 10,
                kind: SymbolKind::Function,
                name: "foo".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "src/a.ts".into(),
                signature: None,
            }],
            uses: vec![],
            refs: vec![CallRef {
                id: 1,
                from: Some(10),
                module: Some(1),
                scope: String::new(),
                file: "src/a.ts".into(),
                kind: RefKind::Call,
                text: "foo".into(),
                receiver: None,
                receiver_type: None,
                shadowed: false,
            }],
            deps: vec![],
        }
    }

    #[test]
    fn local_call_resolves_exact() {
        let input = minimal_input();
        let (edges, counts) = TsResolver::new().resolve(&input);
        assert_eq!(counts.edges, 1);
        assert_eq!(edges[0].target, 10);
        assert!((edges[0].confidence - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn value_ref_skips_call_edge() {
        let mut input = minimal_input();
        input.refs[0].kind = RefKind::ValueRef;
        let (edges, counts) = TsResolver::new().resolve(&input);
        assert!(edges.is_empty());
        assert_eq!(counts.edges, 0);
    }
}
