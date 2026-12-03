use phantom_fractal_lang::{Link, LinkKind, LinkReason, Node, ResolveInput, UseBinding};

use super::context::TsIndex;
use super::module_ctx::{EXPORT_TYPE_ONLY, TsModuleCtx};

pub(crate) fn collect_import_links(input: &ResolveInput, idx: &TsIndex<'_>, out: &mut Vec<Link>) {
    let mctx = TsModuleCtx::build(input, idx);
    for u in &input.uses {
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
    let Some(module) = u.module else {
        return;
    };
    if u.scope == EXPORT_TYPE_ONLY {
        return;
    }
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

fn resolve_import_target(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    mctx: &TsModuleCtx<'_>,
    u: &UseBinding,
    fallback_module: i64,
) -> Node {
    if let Some(sym) = input
        .symbols
        .iter()
        .find(|s| s.file == u.path || s.name == u.path)
    {
        return Node::Symbol(sym.id);
    }
    if let Some(file) = mctx.resolve_specifier_file_input(&u.path, &u.file, input) {
        if let Some(mod_id) = idx.module_for_file(&file) {
            return Node::Module(mod_id);
        }
    }
    if let Some(mod_id) = idx.module_for_file(&u.path) {
        return Node::Module(mod_id);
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
