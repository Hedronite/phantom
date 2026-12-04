//! Cross-file import binding resolution.

use phantom_fractal_lang::{Id, ResolveInput, Symbol, SymbolKind, UseBinding};

use super::context::TsIndex;
use super::module_ctx::{EXPORT_DEFAULT, EXPORT_NAMESPACE, TsModuleCtx};

#[derive(Debug)]
pub(crate) enum ImportLookup<'a> {
    Callable(&'a Symbol),
    Ambiguous,
    Missing,
}

pub(crate) fn resolve_imported_callable<'a>(
    ctx: &TsModuleCtx<'a>,
    idx: &'a TsIndex<'a>,
    input: &ResolveInput,
    file: &str,
    local_name: &str,
) -> ImportLookup<'a> {
    let Some(binding) = TsModuleCtx::find_binding(&input.uses, file, local_name) else {
        return ImportLookup::Missing;
    };
    if binding.scope == EXPORT_NAMESPACE {
        return ImportLookup::Missing;
    }
    let Some(target_file) = ctx.resolve_specifier_file_input(&binding.path, file, input) else {
        return ImportLookup::Missing;
    };
    let exported = TsModuleCtx::exported_name(binding);
    let resolved_file = ctx
        .resolve_export_file(&target_file, exported)
        .unwrap_or(target_file);
    let Some(mod_id) = idx.module_for_file(&resolved_file) else {
        return ImportLookup::Missing;
    };
    lookup_exported_callable(idx, mod_id, exported, binding)
}

fn exported_callable_name(exported: &str) -> &str {
    if exported == EXPORT_DEFAULT {
        "default"
    } else {
        exported
    }
}

fn callable_lookup_from_hits<'a>(hits: Vec<&'a Symbol>) -> ImportLookup<'a> {
    match hits.len() {
        1 => ImportLookup::Callable(hits[0]),
        0 => ImportLookup::Missing,
        _ => ImportLookup::Ambiguous,
    }
}

fn value_export_hits<'a>(idx: &'a TsIndex<'a>, mod_id: Id, name: &str) -> Vec<&'a Symbol> {
    idx.callable_in_mod(mod_id, name)
        .into_iter()
        .filter(|s| {
            matches!(
                s.kind,
                SymbolKind::Function | SymbolKind::Class | SymbolKind::Var
            )
        })
        .collect()
}

fn lookup_exported_callable<'a>(
    idx: &'a TsIndex<'a>,
    mod_id: Id,
    exported: &str,
    binding: &UseBinding,
) -> ImportLookup<'a> {
    let name = exported_callable_name(exported);
    if binding.glob {
        let hits = idx.callable_in_mod(mod_id, name);
        return match hits.len() {
            1 => ImportLookup::Callable(hits[0]),
            _ => ImportLookup::Ambiguous,
        };
    }
    callable_lookup_from_hits(value_export_hits(idx, mod_id, name))
}

pub(crate) fn resolve_namespace_method<'a>(
    ctx: &TsModuleCtx<'a>,
    idx: &'a TsIndex<'a>,
    input: &ResolveInput,
    file: &str,
    qual: &str,
    method: &str,
) -> ImportLookup<'a> {
    let Some(binding) = TsModuleCtx::find_binding(&input.uses, file, qual) else {
        return ImportLookup::Missing;
    };
    if binding.scope != EXPORT_NAMESPACE {
        return ImportLookup::Missing;
    }
    let Some(target_file) = ctx.resolve_specifier_file_input(&binding.path, file, input) else {
        return ImportLookup::Missing;
    };
    let Some(mod_id) = idx.module_for_file(&target_file) else {
        return ImportLookup::Missing;
    };
    let hits: Vec<&Symbol> = idx.callable_in_mod(mod_id, method);
    match hits.len() {
        1 => ImportLookup::Callable(hits[0]),
        0 => ImportLookup::Missing,
        _ => ImportLookup::Ambiguous,
    }
}

#[cfg(test)]
mod import_lookup_tests {
    use phantom_fractal_lang::{Module, ResolveInput, Symbol, SymbolKind, Target, TargetKind};

    use super::*;

    fn lib() -> Target {
        Target {
            id: 1,
            package: "p".into(),
            name: "p".into(),
            kind: TargetKind::Lib,
            root: String::new(),
        }
    }

    fn mod_file(id: i64, file: &str) -> Module {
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
    fn default_export_maps_to_default_symbol_name() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![mod_file(1, "a.ts"), mod_file(2, "b.ts")],
            symbols: vec![Symbol {
                id: 20,
                kind: SymbolKind::Function,
                name: "default".into(),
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
                scope: EXPORT_DEFAULT.into(),
                file: "a.ts".into(),
                path: "./b.ts".into(),
                alias: Some("D".into()),
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        match resolve_imported_callable(&ctx, &idx, &input, "a.ts", "D") {
            ImportLookup::Callable(s) => assert_eq!(s.id, 20),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn missing_import_binding_returns_missing() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![mod_file(1, "a.ts")],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        assert!(matches!(
            resolve_imported_callable(&ctx, &idx, &input, "a.ts", "nope"),
            ImportLookup::Missing
        ));
    }

    #[test]
    fn glob_binding_single_export_resolves() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![mod_file(1, "a.ts"), mod_file(2, "b.ts")],
            symbols: vec![Symbol {
                id: 22,
                kind: SymbolKind::Function,
                name: "only".into(),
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
                scope: "only".into(),
                file: "a.ts".into(),
                path: "./b.ts".into(),
                alias: Some("only".into()),
                glob: true,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        match resolve_imported_callable(&ctx, &idx, &input, "a.ts", "only") {
            ImportLookup::Callable(s) => assert_eq!(s.id, 22),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn bound_import_missing_export_returns_missing() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![mod_file(1, "a.ts"), mod_file(2, "b.ts")],
            uses: vec![UseBinding {
                id: 1,
                module: Some(1),
                scope: "ghost".into(),
                file: "a.ts".into(),
                path: "./b.ts".into(),
                alias: Some("ghost".into()),
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        assert!(matches!(
            resolve_imported_callable(&ctx, &idx, &input, "a.ts", "ghost"),
            ImportLookup::Missing
        ));
    }

    #[test]
    fn namespace_binding_rejects_value_import_lookup() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![mod_file(1, "a.ts"), mod_file(2, "b.ts")],
            uses: vec![UseBinding {
                id: 1,
                module: Some(1),
                scope: EXPORT_NAMESPACE.into(),
                file: "a.ts".into(),
                path: "./b.ts".into(),
                alias: Some("ns".into()),
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        assert!(matches!(
            resolve_imported_callable(&ctx, &idx, &input, "a.ts", "ns"),
            ImportLookup::Missing
        ));
    }

    #[test]
    fn duplicate_exported_symbols_are_ambiguous() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![mod_file(1, "a.ts"), mod_file(2, "b.ts")],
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
                    kind: SymbolKind::Class,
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
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        assert!(matches!(
            resolve_imported_callable(&ctx, &idx, &input, "a.ts", "dup"),
            ImportLookup::Ambiguous
        ));
    }

    #[test]
    fn namespace_missing_method_returns_missing() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![mod_file(1, "a.ts"), mod_file(2, "lib.ts")],
            uses: vec![UseBinding {
                id: 1,
                module: Some(1),
                scope: EXPORT_NAMESPACE.into(),
                file: "a.ts".into(),
                path: "./lib.ts".into(),
                alias: Some("ns".into()),
                glob: false,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        assert!(matches!(
            resolve_namespace_method(&ctx, &idx, &input, "a.ts", "ns", "missing"),
            ImportLookup::Missing
        ));
    }

    #[test]
    fn namespace_method_unique_resolves() {
        let input = ResolveInput {
            targets: vec![lib()],
            modules: vec![mod_file(1, "a.ts"), mod_file(2, "lib.ts")],
            symbols: vec![Symbol {
                id: 30,
                kind: SymbolKind::Function,
                name: "run".into(),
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
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let ctx = TsModuleCtx::build(&input, &idx);
        match resolve_namespace_method(&ctx, &idx, &input, "a.ts", "ns", "run") {
            ImportLookup::Callable(s) => assert_eq!(s.id, 30),
            other => panic!("{other:?}"),
        }
    }
}
