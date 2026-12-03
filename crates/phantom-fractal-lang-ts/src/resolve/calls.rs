use phantom_fractal_lang::{CallRef, Edge, Id, Reason, RefKind, ResolveCounts, ResolveInput, SymbolKind};

use super::bans::{call_confidence, should_skip_call, TS_BUILTINS};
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
    if prefetch_skip(call_ref, counts) {
        return;
    }
    let (source, module) = match call_sources(call_ref, counts) {
        Some(pair) => pair,
        None => return,
    };
    if low_confidence(call_ref, counts) {
        return;
    }
    let name = callee_name(call_ref);
    if dispatch_super(call_ref, idx, module, source, &name, edges, counts) {
        return;
    }
    if dispatch_class_ctor(call_ref, idx, module, source, &name, edges, counts) {
        return;
    }
    dispatch_callable(call_ref, idx, input, module, source, &name, edges, counts);
}

fn prefetch_skip(call_ref: &CallRef, counts: &mut ResolveCounts) -> bool {
    if should_skip_call(call_ref) {
        if call_ref.kind != RefKind::ValueRef {
            counts.unresolved += 1;
        }
        return true;
    }
    if call_ref.text == "jsx-error" {
        counts.unresolved += 1;
        return true;
    }
    false
}

fn call_sources(call_ref: &CallRef, counts: &mut ResolveCounts) -> Option<(Id, Id)> {
    let Some(source) = call_ref.from else {
        counts.no_source += 1;
        return None;
    };
    let Some(module) = call_ref.module else {
        counts.unresolved += 1;
        return None;
    };
    Some((source, module))
}

fn low_confidence(call_ref: &CallRef, counts: &mut ResolveCounts) -> bool {
    let confidence = call_confidence(call_ref);
    if confidence < 1.0 {
        counts.method_calls += u64::from(call_ref.kind == RefKind::MethodCall);
        counts.unresolved += 1;
        return true;
    }
    false
}

fn dispatch_super(
    call_ref: &CallRef,
    idx: &TsIndex<'_>,
    module: Id,
    source: Id,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) -> bool {
    if !call_ref.text.starts_with("super.") {
        return false;
    }
    if let Some(target) = unique_method(idx, module, name) {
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
    true
}

fn dispatch_class_ctor(
    call_ref: &CallRef,
    idx: &TsIndex<'_>,
    module: Id,
    source: Id,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) -> bool {
    if call_ref.kind != RefKind::Call {
        return false;
    }
    let Some(class) = unique_class(idx, module, name) else {
        return false;
    };
    push_edge(
        edges,
        counts,
        call_ref.id,
        source,
        class.id,
        1.0,
        Reason::Local,
    );
    true
}

fn dispatch_callable(
    call_ref: &CallRef,
    idx: &TsIndex<'_>,
    input: &ResolveInput,
    module: Id,
    source: Id,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) {
    if call_ref.kind == RefKind::MethodCall && TS_BUILTINS.iter().any(|&b| b == name) {
        counts.unresolved += 1;
        return;
    }
    if ambiguous_method(input, module, name, call_ref) {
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
        1.0,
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
    let hits = idx.methods_named(module, name);
    if hits.len() == 1 && hits[0].kind == SymbolKind::Method {
        Some(hits[0])
    } else {
        None
    }
}

fn unique_class<'a>(
    idx: &'a TsIndex<'_>,
    module: Id,
    name: &str,
) -> Option<&'a phantom_fractal_lang::Symbol> {
    let classes: Vec<_> = idx
        .callable_in_mod(module, name)
        .into_iter()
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
#[cfg(test)]
mod call_tests {
    use super::*;
    use phantom_fractal_lang::{Module, Symbol, SymbolKind, Target, TargetKind};

    #[test]
    fn unique_method_single_hit() {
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
                id: 2,
                kind: SymbolKind::Method,
                name: "m".into(),
                owner: Some("C".into()),
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            }],
            uses: vec![],
            refs: vec![],
            deps: vec![],
        };
        let idx = TsIndex::build(&input);
        assert!(unique_method(&idx, 1, "m").is_some());
    }
}
