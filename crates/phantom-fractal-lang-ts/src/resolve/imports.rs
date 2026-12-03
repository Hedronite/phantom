//! Cross-file import binding resolution.

use phantom_fractal_lang::{Id, ResolveInput, Symbol, SymbolKind, UseBinding};

use super::context::TsIndex;
use super::module_ctx::{EXPORT_DEFAULT, EXPORT_NAMESPACE, TsModuleCtx};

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
    lookup_exported_callable(idx, mod_id, exported, local_name, binding)
}

fn lookup_exported_callable<'a>(
    idx: &'a TsIndex<'a>,
    mod_id: Id,
    exported: &str,
    local_name: &str,
    binding: &UseBinding,
) -> ImportLookup<'a> {
    let name = if exported == EXPORT_DEFAULT {
        "default"
    } else if exported == EXPORT_NAMESPACE {
        local_name
    } else {
        exported
    };
    if binding.glob {
        let hits: Vec<&Symbol> = idx.callable_in_mod(mod_id, name);
        return match hits.len() {
            1 => ImportLookup::Callable(hits[0]),
            _ => ImportLookup::Ambiguous,
        };
    }
    let hits: Vec<&Symbol> = idx
        .callable_in_mod(mod_id, name)
        .into_iter()
        .filter(|s| {
            matches!(
                s.kind,
                SymbolKind::Function | SymbolKind::Class | SymbolKind::Var
            )
        })
        .collect();
    match hits.len() {
        1 => ImportLookup::Callable(hits[0]),
        0 => ImportLookup::Missing,
        _ => ImportLookup::Ambiguous,
    }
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
