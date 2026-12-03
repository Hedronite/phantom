use phantom_fractal_lang::{CallRef, Edge, Id, Reason, RefKind, ResolveCounts, ResolveInput};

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
    _input: &ResolveInput,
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
    let name = call_ref.text.rsplit('.').next().unwrap_or(&call_ref.text);
    if call_ref.kind == RefKind::MethodCall && TS_BUILTINS.contains(&name) {
        counts.unresolved += 1;
        return;
    }
    let Some(target) = unique_callable(idx, module, name) else {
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
