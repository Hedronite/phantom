//! Extra resolver wiring tests for mutation coverage (W18 PF1).
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

use phantom_fractal_lang::{
    CallRef, Module, Reason, RefKind, ResolveInput, Resolver, Symbol, SymbolKind, Target,
    TargetKind, UseBinding,
};

use super::context::TsIndex;
use super::module_ctx::{EXPORT_DEFAULT, EXPORT_NAMESPACE, EXPORT_TYPE_ONLY, TsModuleCtx};
use crate::TsResolver;

fn lib_target(id: i64) -> Target {
    Target {
        id,
        package: "p".into(),
        name: "p".into(),
        kind: TargetKind::Lib,
        root: String::new(),
    }
}

fn file_module(id: i64, file: &str) -> Module {
    Module {
        id,
        target: 1,
        parent: None,
        path: file.into(),
        file: file.into(),
        scope: String::new(),
    }
}

#[test]
fn module_ctx_binding_and_exported_name() {
    let uses = vec![
        UseBinding {
            id: 1,
            module: Some(1),
            scope: "runCheck".into(),
            file: "cli.ts".into(),
            path: "./check.js".into(),
            alias: Some("runCheck".into()),
            glob: false,
        },
        UseBinding {
            id: 2,
            module: Some(1),
            scope: EXPORT_TYPE_ONLY.into(),
            file: "cli.ts".into(),
            path: "./t".into(),
            alias: Some("T".into()),
            glob: false,
        },
    ];
    let input = ResolveInput {
        uses,
        ..ResolveInput::default()
    };
    let idx = TsIndex::build(&input);
    let _ctx = TsModuleCtx::build(&input, &idx);
    assert!(TsModuleCtx::find_binding(&input.uses, "cli.ts", "runCheck").is_some());
    assert!(TsModuleCtx::find_binding(&input.uses, "cli.ts", "T").is_none());
    assert_eq!(TsModuleCtx::exported_name(&input.uses[0]), "runCheck");
    assert_eq!(
        TsModuleCtx::exported_name(&UseBinding {
            id: 3,
            module: Some(1),
            scope: EXPORT_DEFAULT.into(),
            file: "a.ts".into(),
            path: "./b".into(),
            alias: Some("D".into()),
            glob: false,
        }),
        EXPORT_DEFAULT
    );
    assert_eq!(
        TsModuleCtx::exported_name(&UseBinding {
            id: 4,
            module: Some(1),
            scope: EXPORT_NAMESPACE.into(),
            file: "a.ts".into(),
            path: "./b".into(),
            alias: Some("ns".into()),
            glob: false,
        }),
        EXPORT_NAMESPACE
    );
}

#[test]
fn infer_repo_root_from_modules() {
    let input = ResolveInput {
        modules: vec![file_module(1, "pkg/a.ts"), file_module(2, "pkg/b.ts")],
        ..ResolveInput::default()
    };
    let root = super::module_ctx::infer_repo_root(&input);
    assert!(root.to_string_lossy().starts_with("pkg"), "{root:?}");
}

#[test]
fn self_method_single_owner_resolves() {
    let input = ResolveInput {
        targets: vec![lib_target(1)],
        modules: vec![file_module(1, "a.ts")],
        symbols: vec![
            Symbol {
                id: 10,
                kind: SymbolKind::Method,
                name: "m".into(),
                owner: Some("C".into()),
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 11,
                kind: SymbolKind::Function,
                name: "f".into(),
                owner: Some("C".into()),
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
        ],
        refs: vec![CallRef {
            id: 1,
            from: Some(11),
            module: Some(1),
            scope: String::new(),
            file: "a.ts".into(),
            kind: RefKind::MethodCall,
            text: "this.m".into(),
            receiver: Some("this".into()),
            receiver_type: None,
            shadowed: false,
        }],
        ..ResolveInput::default()
    };
    let (edges, _) = TsResolver::new().resolve(&input);
    let edge = edges
        .iter()
        .find(|e| e.reason == Reason::SelfMethod)
        .expect("self method edge");
    assert_eq!(edge.target, 10);
}

#[test]
fn typed_method_resolves_with_hint() {
    let input = ResolveInput {
        targets: vec![lib_target(1)],
        modules: vec![file_module(1, "a.ts")],
        symbols: vec![
            Symbol {
                id: 9,
                kind: SymbolKind::Class,
                name: "Registry".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 10,
                kind: SymbolKind::Method,
                name: "register".into(),
                owner: Some("Registry".into()),
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 11,
                kind: SymbolKind::Function,
                name: "f".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
        ],
        refs: vec![CallRef {
            id: 1,
            from: Some(11),
            module: Some(1),
            scope: String::new(),
            file: "a.ts".into(),
            kind: RefKind::MethodCall,
            text: "x.register".into(),
            receiver: Some("x".into()),
            receiver_type: Some("type:Registry".into()),
            shadowed: false,
        }],
        ..ResolveInput::default()
    };
    let (edges, _) = TsResolver::new().resolve(&input);
    assert!(
        edges.iter().any(|e| e.reason == Reason::TypedMethod),
        "{edges:?}"
    );
}

#[test]
fn namespace_import_call_resolves() {
    let input = ResolveInput {
        targets: vec![lib_target(1)],
        modules: vec![file_module(1, "a.ts"), file_module(2, "lib.ts")],
        symbols: vec![Symbol {
            id: 20,
            kind: SymbolKind::Function,
            name: "fn".into(),
            owner: None,
            owner_path: None,
            trait_name: None,
            scope: String::new(),
            module: Some(2),
            file: "lib.ts".into(),
            signature: None,
        }],
        uses: vec![UseBinding {
            id: 1,
            module: Some(1),
            scope: EXPORT_NAMESPACE.into(),
            file: "a.ts".into(),
            path: "./lib.ts".into(),
            alias: Some("ns".into()),
            glob: false,
        }],
        refs: vec![CallRef {
            id: 1,
            from: None,
            module: Some(1),
            scope: String::new(),
            file: "a.ts".into(),
            kind: RefKind::MethodCall,
            text: "ns.fn".into(),
            receiver: Some("ns".into()),
            receiver_type: None,
            shadowed: false,
        }],
        ..ResolveInput::default()
    };
    let (edges, _) = TsResolver::new().resolve(&input);
    assert!(
        edges
            .iter()
            .any(|e| e.reason == Reason::UseAlias && e.target == 20),
        "{edges:?}"
    );
}

#[test]
fn import_ambiguous_increments_unresolved() {
    let input = ResolveInput {
        targets: vec![lib_target(1)],
        modules: vec![
            file_module(1, "a.ts"),
            file_module(2, "one.ts"),
            file_module(3, "two.ts"),
        ],
        symbols: vec![
            Symbol {
                id: 20,
                kind: SymbolKind::Function,
                name: "dup".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(2),
                file: "one.ts".into(),
                signature: None,
            },
            Symbol {
                id: 21,
                kind: SymbolKind::Function,
                name: "dup".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(3),
                file: "two.ts".into(),
                signature: None,
            },
        ],
        uses: vec![UseBinding {
            id: 1,
            module: Some(1),
            scope: String::new(),
            file: "a.ts".into(),
            path: "one.ts".into(),
            alias: None,
            glob: true,
        }],
        refs: vec![CallRef {
            id: 1,
            from: None,
            module: Some(1),
            scope: String::new(),
            file: "a.ts".into(),
            kind: RefKind::Call,
            text: "dup".into(),
            receiver: None,
            receiver_type: None,
            shadowed: false,
        }],
        ..ResolveInput::default()
    };
    let (_, counts) = TsResolver::new().resolve(&input);
    assert!(counts.unresolved >= 1);
}

#[test]
fn self_method_colliding_names_unresolved() {
    let input = ResolveInput {
        targets: vec![lib_target(1)],
        modules: vec![file_module(1, "a.ts")],
        symbols: vec![
            Symbol {
                id: 10,
                kind: SymbolKind::Method,
                name: "m".into(),
                owner: Some("A".into()),
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 11,
                kind: SymbolKind::Method,
                name: "m".into(),
                owner: Some("B".into()),
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 12,
                kind: SymbolKind::Function,
                name: "caller".into(),
                owner: Some("A".into()),
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
        ],
        refs: vec![CallRef {
            id: 1,
            from: Some(12),
            module: Some(1),
            scope: String::new(),
            file: "a.ts".into(),
            kind: RefKind::MethodCall,
            text: "this.m".into(),
            receiver: Some("this".into()),
            receiver_type: None,
            shadowed: false,
        }],
        ..ResolveInput::default()
    };
    let (edges, counts) = TsResolver::new().resolve(&input);
    assert!(edges.is_empty());
    assert_eq!(counts.unresolved, 1);
}

#[test]
fn module_scope_imported_call_resolves_use_alias() {
    let input = ResolveInput {
        targets: vec![lib_target(1)],
        modules: vec![file_module(1, "a.ts"), file_module(2, "b.ts")],
        symbols: vec![Symbol {
            id: 20,
            kind: SymbolKind::Function,
            name: "run".into(),
            owner: None,
            owner_path: None,
            trait_name: None,
            scope: String::new(),
            module: Some(2),
            file: "b.ts".into(),
            signature: None,
        }],
        uses: vec![UseBinding {
            id: 1,
            module: Some(1),
            scope: "run".into(),
            file: "a.ts".into(),
            path: "./b.ts".into(),
            alias: Some("run".into()),
            glob: false,
        }],
        refs: vec![CallRef {
            id: 1,
            from: None,
            module: Some(1),
            scope: String::new(),
            file: "a.ts".into(),
            kind: RefKind::Call,
            text: "run".into(),
            receiver: None,
            receiver_type: None,
            shadowed: false,
        }],
        ..ResolveInput::default()
    };
    let (edges, _) = TsResolver::new().resolve(&input);
    assert!(
        edges
            .iter()
            .any(|e| e.reason == Reason::UseAlias && e.target == 20),
        "{edges:?}"
    );
}

#[test]
fn duplicate_exported_callable_is_ambiguous() {
    let input = ResolveInput {
        targets: vec![lib_target(1)],
        modules: vec![file_module(1, "a.ts"), file_module(2, "b.ts")],
        symbols: vec![
            Symbol {
                id: 20,
                kind: SymbolKind::Function,
                name: "dup".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(2),
                file: "b.ts".into(),
                signature: None,
            },
            Symbol {
                id: 21,
                kind: SymbolKind::Var,
                name: "dup".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(2),
                file: "b.ts".into(),
                signature: None,
            },
        ],
        uses: vec![UseBinding {
            id: 1,
            module: Some(1),
            scope: "dup".into(),
            file: "a.ts".into(),
            path: "./b.ts".into(),
            alias: Some("dup".into()),
            glob: false,
        }],
        refs: vec![CallRef {
            id: 1,
            from: None,
            module: Some(1),
            scope: String::new(),
            file: "a.ts".into(),
            kind: RefKind::Call,
            text: "dup".into(),
            receiver: None,
            receiver_type: None,
            shadowed: false,
        }],
        ..ResolveInput::default()
    };
    let (edges, counts) = TsResolver::new().resolve(&input);
    assert!(edges.is_empty());
    assert_eq!(counts.unresolved, 1);
}

#[test]
fn namespace_import_ambiguous_method_unresolved() {
    let input = ResolveInput {
        targets: vec![lib_target(1)],
        modules: vec![file_module(1, "a.ts"), file_module(2, "lib.ts")],
        symbols: vec![
            Symbol {
                id: 20,
                kind: SymbolKind::Function,
                name: "fn".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(2),
                file: "lib.ts".into(),
                signature: None,
            },
            Symbol {
                id: 21,
                kind: SymbolKind::Function,
                name: "fn".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(2),
                file: "lib.ts".into(),
                signature: None,
            },
        ],
        uses: vec![UseBinding {
            id: 1,
            module: Some(1),
            scope: EXPORT_NAMESPACE.into(),
            file: "a.ts".into(),
            path: "./lib.ts".into(),
            alias: Some("ns".into()),
            glob: false,
        }],
        refs: vec![CallRef {
            id: 1,
            from: None,
            module: Some(1),
            scope: String::new(),
            file: "a.ts".into(),
            kind: RefKind::MethodCall,
            text: "ns.fn".into(),
            receiver: Some("ns".into()),
            receiver_type: None,
            shadowed: false,
        }],
        ..ResolveInput::default()
    };
    let (edges, counts) = TsResolver::new().resolve(&input);
    assert!(edges.is_empty());
    assert_eq!(counts.unresolved, 1);
}
