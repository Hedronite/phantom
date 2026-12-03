use phantom_fractal_lang::{
    CallRef, Edge, Id, Reason, RefKind, ResolveCounts, ResolveInput, SymbolKind,
};

use super::bans::TS_BUILTINS;
use super::bans::{call_confidence, should_skip_call};
use super::context::TsIndex;
use super::{push_edge, unique_callable};

pub(crate) fn resolve_calls(input: &ResolveInput, idx: &TsIndex<'_>) -> (Vec<Edge>, ResolveCounts) {
    let mut edges = Vec::new();
    let mut counts = ResolveCounts::default();
    for call_ref in &input.refs {
        resolve_one(input, idx, call_ref, &mut edges, &mut counts);
    }
    (edges, counts)
}

fn resolve_one(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    call_ref: &CallRef,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) {
    if should_skip_call(call_ref) {
        if call_ref.kind != RefKind::ValueRef {
            counts.unresolved += 1;
        }
        return;
    }
    if call_ref.text == "jsx-error" {
        counts.unresolved += 1;
        return;
    }
    let Some(source) = call_ref.from else {
        counts.no_source += 1;
        return;
    };
    let Some(module) = call_ref.module else {
        counts.unresolved += 1;
        return;
    };
    let confidence = call_confidence(call_ref);
    if confidence < 1.0 {
        counts.method_calls += u64::from(call_ref.kind == RefKind::MethodCall);
        counts.unresolved += 1;
        return;
    }
    let name = callee_name(call_ref);
    if call_ref.kind == RefKind::MethodCall && TS_BUILTINS.iter().any(|&b| b == name) {
        counts.unresolved += 1;
        return;
    }
    if ambiguous_method(input, module, &name, call_ref) {
        counts.unresolved += 1;
        return;
    }
    if call_ref.text.starts_with("super.") {
        if let Some(target) = unique_method(idx, module, &name) {
            push_edge(
                edges,
                counts,
                call_ref.id,
                source,
                target.id,
                1.0,
                Reason::Local,
            );
        } else {
            counts.unresolved += 1;
        }
        return;
    }
    if let Some(class) = unique_class(idx, module, &name)
        && call_ref.kind == RefKind::Call
    {
        push_edge(
            edges,
            counts,
            call_ref.id,
            source,
            class.id,
            1.0,
            Reason::Local,
        );
        return;
    }
    let Some(target) = unique_callable(idx, module, &name) else {
        counts.unresolved += 1;
        return;
    };
    push_edge(
        edges,
        counts,
        call_ref.id,
        source,
        target.id,
        confidence,
        Reason::Local,
    );
}

fn callee_name(call_ref: &CallRef) -> String {
    call_ref
        .text
        .rsplit('.')
        .next()
        .unwrap_or(&call_ref.text)
        .to_owned()
}

fn unique_method<'a>(
    idx: &'a TsIndex<'_>,
    module: Id,
    name: &str,
) -> Option<&'a phantom_fractal_lang::Symbol> {
    let hits: Vec<_> = idx
        .methods_named(module, name)
        .into_iter()
        .filter(|s| s.kind == SymbolKind::Method)
        .collect();
    if hits.len() == 1 { Some(hits[0]) } else { None }
}

fn unique_class<'a>(
    idx: &'a TsIndex<'_>,
    module: Id,
    name: &str,
) -> Option<&'a phantom_fractal_lang::Symbol> {
    let hits = idx.callable_in_mod(module, name);
    let classes: Vec<_> = hits
        .iter()
        .copied()
        .filter(|s| s.kind == SymbolKind::Class)
        .collect();
    if classes.len() == 1 {
        Some(classes[0])
    } else {
        None
    }
}

fn ambiguous_method(input: &ResolveInput, module: Id, name: &str, call_ref: &CallRef) -> bool {
    if call_ref.kind != RefKind::MethodCall {
        return call_ref.shadowed;
    }
    let count = input
        .symbols
        .iter()
        .filter(|s| s.module == Some(module) && s.kind == SymbolKind::Method && s.name == name)
        .count();
    count > 1 || call_ref.shadowed
}
