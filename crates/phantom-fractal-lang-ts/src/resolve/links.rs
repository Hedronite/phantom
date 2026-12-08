#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]
use phantom_fractal_lang::{Link, LinkKind, LinkReason, Node, ResolveInput, UseBinding};

use super::context::TsIndex;
use super::module_ctx::{EXPORT_TYPE_ONLY, TsModuleCtx};

fn skip_import_link(u: &UseBinding) -> bool {
    u.scope == EXPORT_TYPE_ONLY || u.module.is_none()
}

pub(crate) fn collect_import_links(input: &ResolveInput, idx: &TsIndex<'_>, out: &mut Vec<Link>) {
    let mctx = TsModuleCtx::build(input, idx);
    for u in &input.uses {
        if skip_import_link(u) {
            continue;
        }
        push_import_link(input, idx, &mctx, u, out);
    }
}

fn push_import_link(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    mctx: &TsModuleCtx<'_>,
    u: &UseBinding,
    out: &mut Vec<Link>,
) {
    let module = u.module.expect("module filtered before push");
    let confidence = import_confidence(u);
    let target = resolve_import_target(input, idx, mctx, u, module);
    let reason = if u.alias.is_some() {
        LinkReason::UseAlias
    } else {
        LinkReason::PathExact
    };
    out.push(Link {
        kind: LinkKind::Import,
        source: Node::Module(module),
        target,
        confidence,
        reason,
        ref_id: Some(u.id),
    });
}

fn import_confidence(u: &UseBinding) -> f64 {
    if u.path.contains('(') || u.path.contains("${") {
        return 0.0;
    }
    if u.glob {
        return 0.5;
    }
    1.0
}

fn symbol_node_for_use(input: &ResolveInput, u: &UseBinding) -> Option<Node> {
    input
        .symbols
        .iter()
        .find(|s| s.file == u.path || s.name == u.path)
        .map(|sym| Node::Symbol(sym.id))
}

fn module_node_for_resolved(
    idx: &TsIndex<'_>,
    mctx: &TsModuleCtx<'_>,
    input: &ResolveInput,
    u: &UseBinding,
) -> Option<Node> {
    if let Some(file) = mctx.resolve_specifier_file_input(&u.path, &u.file, input) {
        let mod_id = idx.module_for_file(&file)?;
        return Some(Node::Module(mod_id));
    }
    idx.module_for_file(&u.path).map(Node::Module)
}

fn resolve_import_target(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    mctx: &TsModuleCtx<'_>,
    u: &UseBinding,
    fallback_module: i64,
) -> Node {
    if let Some(node) = symbol_node_for_use(input, u) {
        return node;
    }
    if let Some(node) = module_node_for_resolved(idx, mctx, input, u) {
        return node;
    }
    Node::Module(fallback_module)
}

#[cfg(test)]
mod link_tests {
    use super::*;
    use phantom_fractal_lang::{Module, Target, TargetKind};

    #[test]
    fn dynamic_import_has_zero_confidence() {
        let input = ResolveInput {
            targets: vec![Target {
                id: 1,
                package: "p".into(),
                name: "p".into(),
                kind: TargetKind::Lib,
                root: "a.ts".into(),
            }],
            modules: vec![Module {
                id: 1,
                target: 1,
                parent: None,
                path: "a.ts".into(),
                file: "a.ts".into(),
                scope: String::new(),
            }],
            uses: vec![UseBinding {
                id: 1,
                module: Some(1),
                scope: String::new(),
                file: "a.ts".into(),
                path: "./pkg(${id})".into(),
                alias: None,
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mut links = Vec::new();
        collect_import_links(&input, &idx, &mut links);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].confidence, 0.0);
    }

    #[test]
    fn use_without_module_skipped() {
        let input = ResolveInput {
            uses: vec![UseBinding {
                id: 1,
                module: None,
                scope: String::new(),
                file: "a.ts".into(),
                path: "./b.ts".into(),
                alias: None,
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mut links = Vec::new();
        collect_import_links(&input, &idx, &mut links);
        assert!(links.is_empty());
    }

    #[test]
    fn type_only_import_binding_skipped() {
        use super::super::module_ctx::EXPORT_TYPE_ONLY;
        let input = ResolveInput {
            modules: vec![Module {
                id: 1,
                target: 1,
                parent: None,
                path: "a.ts".into(),
                file: "a.ts".into(),
                scope: String::new(),
            }],
            uses: vec![UseBinding {
                id: 1,
                module: Some(1),
                scope: EXPORT_TYPE_ONLY.into(),
                file: "a.ts".into(),
                path: "./t.ts".into(),
                alias: Some("T".into()),
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mut links = Vec::new();
        collect_import_links(&input, &idx, &mut links);
        assert!(links.is_empty());
    }

    #[test]
    fn aliased_import_link_use_alias_reason() {
        let input = ResolveInput {
            modules: vec![Module {
                id: 1,
                target: 1,
                parent: None,
                path: "a.ts".into(),
                file: "a.ts".into(),
                scope: String::new(),
            }],
            uses: vec![UseBinding {
                id: 1,
                module: Some(1),
                scope: String::new(),
                file: "a.ts".into(),
                path: "./b.ts".into(),
                alias: Some("local".into()),
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mut links = Vec::new();
        collect_import_links(&input, &idx, &mut links);
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].reason, LinkReason::UseAlias);
    }

    #[test]
    fn paren_only_import_has_zero_confidence() {
        let input = ResolveInput {
            modules: vec![Module {
                id: 1,
                target: 1,
                parent: None,
                path: "a.ts".into(),
                file: "a.ts".into(),
                scope: String::new(),
            }],
            uses: vec![UseBinding {
                id: 1,
                module: Some(1),
                scope: String::new(),
                file: "a.ts".into(),
                path: "./x(y)".into(),
                alias: None,
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mut links = Vec::new();
        collect_import_links(&input, &idx, &mut links);
        assert_eq!(links[0].confidence, 0.0);
    }

    #[test]
    fn resolves_target_by_symbol_file_path() {
        use phantom_fractal_lang::{Symbol, SymbolKind};
        let input = ResolveInput {
            modules: vec![Module {
                id: 1,
                target: 1,
                parent: None,
                path: "a.ts".into(),
                file: "a.ts".into(),
                scope: String::new(),
            }],
            symbols: vec![Symbol {
                id: 9,
                kind: SymbolKind::Function,
                name: "fn".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "peer.ts".into(),
                signature: None,
            }],
            uses: vec![UseBinding {
                id: 1,
                module: Some(1),
                scope: String::new(),
                file: "a.ts".into(),
                path: "peer.ts".into(),
                alias: None,
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mut links = Vec::new();
        collect_import_links(&input, &idx, &mut links);
        assert_eq!(links[0].target, Node::Symbol(9));
    }

    #[test]
    fn resolves_target_by_symbol_name_only() {
        use phantom_fractal_lang::{Symbol, SymbolKind};
        let input = ResolveInput {
            modules: vec![Module {
                id: 1,
                target: 1,
                parent: None,
                path: "a.ts".into(),
                file: "a.ts".into(),
                scope: String::new(),
            }],
            symbols: vec![Symbol {
                id: 9,
                kind: SymbolKind::Function,
                name: "peer.ts".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "other.ts".into(),
                signature: None,
            }],
            uses: vec![UseBinding {
                id: 1,
                module: Some(1),
                scope: String::new(),
                file: "a.ts".into(),
                path: "peer.ts".into(),
                alias: None,
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mut links = Vec::new();
        collect_import_links(&input, &idx, &mut links);
        assert_eq!(links[0].target, Node::Symbol(9));
    }

    #[test]
    fn resolves_target_by_symbol_name() {
        use phantom_fractal_lang::{Symbol, SymbolKind};
        let input = ResolveInput {
            targets: vec![Target {
                id: 1,
                package: "p".into(),
                name: "p".into(),
                kind: TargetKind::Lib,
                root: "a.ts".into(),
            }],
            modules: vec![Module {
                id: 1,
                target: 1,
                parent: None,
                path: "a.ts".into(),
                file: "a.ts".into(),
                scope: String::new(),
            }],
            symbols: vec![Symbol {
                id: 9,
                kind: SymbolKind::Function,
                name: "dep.ts".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "dep.ts".into(),
                signature: None,
            }],
            uses: vec![UseBinding {
                id: 1,
                module: Some(1),
                scope: String::new(),
                file: "a.ts".into(),
                path: "dep.ts".into(),
                alias: None,
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mut links = Vec::new();
        collect_import_links(&input, &idx, &mut links);
        assert_eq!(links[0].target, Node::Symbol(9));
    }

    #[test]
    fn resolves_target_by_module_file() {
        let input = ResolveInput {
            modules: vec![
                Module {
                    id: 1,
                    target: 1,
                    parent: None,
                    path: "a.ts".into(),
                    file: "a.ts".into(),
                    scope: String::new(),
                },
                Module {
                    id: 2,
                    target: 1,
                    parent: None,
                    path: "peer.ts".into(),
                    file: "peer.ts".into(),
                    scope: String::new(),
                },
            ],
            uses: vec![UseBinding {
                id: 1,
                module: Some(1),
                scope: String::new(),
                file: "a.ts".into(),
                path: "peer.ts".into(),
                alias: None,
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mut links = Vec::new();
        collect_import_links(&input, &idx, &mut links);
        assert_eq!(links[0].target, Node::Module(2));
    }
}
