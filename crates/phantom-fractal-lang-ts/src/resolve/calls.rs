use phantom_fractal_lang::{
    CallRef, Edge, Id, Reason, RefKind, ResolveCounts, ResolveInput, SymbolKind,
};

use super::bans::{call_confidence, should_skip_call};
use super::context::TsIndex;
use super::imports::{ImportLookup, resolve_imported_callable, resolve_namespace_method};
use super::module_ctx::TsModuleCtx;
use super::{push_edge, unique_callable};

pub(crate) fn resolve_calls(input: &ResolveInput, idx: &TsIndex<'_>) -> (Vec<Edge>, ResolveCounts) {
    let mctx = TsModuleCtx::build(input, idx);
    let mut edges = Vec::new();
    let mut counts = ResolveCounts::default();
    for call_ref in &input.refs {
        resolve_one(input, idx, &mctx, call_ref, &mut edges, &mut counts);
    }
    (edges, counts)
}

fn resolve_one(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    mctx: &TsModuleCtx<'_>,
    call_ref: &CallRef,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) {
    if prefetch_skip(call_ref, counts) {
        return;
    }
    let Some((source, module)) = call_sources(call_ref, counts) else {
        return;
    };
    let name = callee_name(call_ref);
    match source {
        Some(source) => resolve_enclosed_call(
            input, idx, mctx, call_ref, source, module, &name, edges, counts,
        ),
        None => resolve_module_scope_call(input, idx, mctx, call_ref, module, &name, edges, counts),
    }
}

fn resolve_enclosed_call(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    mctx: &TsModuleCtx<'_>,
    call_ref: &CallRef,
    source: Id,
    module: Id,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) {
    if dispatch_super(call_ref, idx, module, source, name, edges, counts) {
        return;
    }
    if dispatch_class_ctor(call_ref, idx, module, source, name, edges, counts) {
        return;
    }
    dispatch_callable(
        call_ref, idx, mctx, input, module, source, name, edges, counts,
    );
}

fn call_allows_value_import(call_ref: &CallRef) -> bool {
    call_ref.kind == RefKind::Call && call_ref.receiver.is_none()
}

fn receiver_is_this(call_ref: &CallRef) -> bool {
    call_ref.receiver.as_deref() == Some("this")
}

fn method_on_owner<'a>(
    symbols: &'a [phantom_fractal_lang::Symbol],
    owner: &str,
    name: &str,
) -> Option<&'a phantom_fractal_lang::Symbol> {
    symbols.iter().find(|s| {
        s.kind == SymbolKind::Method && s.owner.as_deref() == Some(owner) && s.name == name
    })
}

fn try_value_import_call(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    mctx: &TsModuleCtx<'_>,
    call_ref: &CallRef,
    source: Id,
    file: &str,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) -> bool {
    if !call_allows_value_import(call_ref) {
        return false;
    }
    try_import_edge(
        input, idx, mctx, call_ref, source, file, name, edges, counts,
    )
}

fn self_method_kind_allowed(only_method_kind: bool, kind: RefKind) -> bool {
    !only_method_kind || kind == RefKind::MethodCall
}

fn try_self_method_call(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    call_ref: &CallRef,
    source: Id,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
    only_method_kind: bool,
) -> bool {
    if !self_method_kind_allowed(only_method_kind, call_ref.kind) {
        return false;
    }
    if !receiver_is_this(call_ref) {
        return false;
    }
    dispatch_self_method(input, idx, call_ref, source, name, edges, counts)
}

fn try_method_call_tiers(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    mctx: &TsModuleCtx<'_>,
    call_ref: &CallRef,
    module: Id,
    source: Id,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) -> bool {
    if call_ref.kind != RefKind::MethodCall {
        return false;
    }
    if let Some(qual) = call_ref.receiver.as_deref() {
        if try_namespace_edge(
            input, idx, mctx, call_ref, source, qual, name, edges, counts,
        ) {
            return true;
        }
    }
    dispatch_typed_method(
        input, idx, mctx, call_ref, module, source, name, edges, counts,
    )
}

fn push_local_callable(
    input: &ResolveInput,
    call_ref: &CallRef,
    idx: &TsIndex<'_>,
    module: Id,
    source: Id,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
    check_ambiguous: bool,
    module_scope: bool,
) {
    if low_confidence(call_ref, counts) {
        return;
    }
    if check_ambiguous && ambiguous_method(input, module, name, call_ref) {
        counts.unresolved = counts.unresolved.saturating_add(1);
        return;
    }
    let Some(target) = unique_callable(idx, module, name) else {
        counts.unresolved += 1;
        return;
    };
    let edge_source = if module_scope { target.id } else { source };
    push_edge(
        edges,
        counts,
        call_ref.id,
        edge_source,
        target.id,
        1.0,
        Reason::Local,
    );
}

fn module_scope_edge(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    mctx: &TsModuleCtx<'_>,
    call_ref: &CallRef,
    module: Id,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) -> bool {
    dispatch_class_ctor(call_ref, idx, module, 0, name, edges, counts)
        || try_value_import_call(
            input,
            idx,
            mctx,
            call_ref,
            0,
            call_ref.file.as_str(),
            name,
            edges,
            counts,
        )
        || try_self_method_call(input, idx, call_ref, 0, name, edges, counts, true)
        || try_method_call_tiers(input, idx, mctx, call_ref, module, 0, name, edges, counts)
}

fn resolve_module_scope_call(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    mctx: &TsModuleCtx<'_>,
    call_ref: &CallRef,
    module: Id,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) {
    if module_scope_edge(input, idx, mctx, call_ref, module, name, edges, counts) {
        return;
    }
    push_local_callable(
        input, call_ref, idx, module, 0, name, edges, counts, false, true,
    );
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

fn call_sources(call_ref: &CallRef, counts: &mut ResolveCounts) -> Option<(Option<Id>, Id)> {
    let Some(module) = call_ref.module else {
        counts.unresolved += 1;
        return None;
    };
    Some((call_ref.from, module))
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
    mctx: &TsModuleCtx<'_>,
    input: &ResolveInput,
    module: Id,
    source: Id,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) {
    if try_value_import_call(
        input,
        idx,
        mctx,
        call_ref,
        source,
        &call_ref.file,
        name,
        edges,
        counts,
    ) {
        return;
    }
    if try_self_method_call(input, idx, call_ref, source, name, edges, counts, false) {
        return;
    }
    if try_method_call_tiers(
        input, idx, mctx, call_ref, module, source, name, edges, counts,
    ) {
        return;
    }
    push_local_callable(
        input, call_ref, idx, module, source, name, edges, counts, true, false,
    );
}

fn try_import_edge(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    mctx: &TsModuleCtx<'_>,
    call_ref: &CallRef,
    source: Id,
    file: &str,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) -> bool {
    match resolve_imported_callable(mctx, idx, input, file, name) {
        ImportLookup::Callable(target) => {
            push_edge(
                edges,
                counts,
                call_ref.id,
                source,
                target.id,
                1.0,
                Reason::UseAlias,
            );
            true
        }
        ImportLookup::Ambiguous => {
            counts.unresolved += 1;
            true
        }
        ImportLookup::Missing => false,
    }
}

fn try_namespace_edge(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    mctx: &TsModuleCtx<'_>,
    call_ref: &CallRef,
    source: Id,
    qual: &str,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) -> bool {
    match resolve_namespace_method(mctx, idx, input, &call_ref.file, qual, name) {
        ImportLookup::Callable(target) => {
            push_edge(
                edges,
                counts,
                call_ref.id,
                source,
                target.id,
                1.0,
                Reason::UseAlias,
            );
            true
        }
        ImportLookup::Ambiguous => {
            counts.unresolved += 1;
            true
        }
        ImportLookup::Missing => false,
    }
}

fn owner_class_for_source(input: &ResolveInput, source: Id) -> Option<String> {
    input
        .symbols
        .iter()
        .find(|s| s.id == source)
        .and_then(|s| s.owner.clone())
}

fn dispatch_self_method(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    call_ref: &CallRef,
    source: Id,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) -> bool {
    let Some(owner) = owner_class_for_source(input, source) else {
        return false;
    };
    let owners_with_name = input
        .symbols
        .iter()
        .filter(|s| s.kind == SymbolKind::Method && s.name == name)
        .filter_map(|s| s.owner.as_deref())
        .collect::<std::collections::HashSet<_>>();
    if owners_with_name.len() > 1 {
        counts.unresolved += 1;
        return true;
    }
    let Some(target) = method_on_owner(&input.symbols, owner.as_str(), name) else {
        return false;
    };
    let _ = idx;
    push_edge(
        edges,
        counts,
        call_ref.id,
        source,
        target.id,
        0.9,
        Reason::SelfMethod,
    );
    true
}

/// The hint names a class, and only a class reachable from the call's own
/// module counts: one declared there, or one its imports bring in. A
/// same-named class in neither is not the type the call was written
/// against, so it never becomes an edge.
fn dispatch_typed_method(
    input: &ResolveInput,
    idx: &TsIndex<'_>,
    mctx: &TsModuleCtx<'_>,
    call_ref: &CallRef,
    module: Id,
    source: Id,
    name: &str,
    edges: &mut Vec<Edge>,
    counts: &mut ResolveCounts,
) -> bool {
    let Some(hint) = call_ref.receiver_type.as_deref() else {
        return false;
    };
    let ty = hint
        .strip_prefix("type:")
        .or_else(|| hint.strip_prefix("new:"))
        .unwrap_or(hint);
    let Some(owner) = reachable_class(mctx, idx, input, &call_ref.file, module, ty) else {
        return false;
    };
    let hits: Vec<_> = idx
        .methods_named(owner, name)
        .into_iter()
        .filter(|s| s.owner.as_deref() == Some(ty))
        .collect();
    if hits.len() != 1 {
        return false;
    }
    push_edge(
        edges,
        counts,
        call_ref.id,
        source,
        hits[0].id,
        0.8,
        Reason::TypedMethod,
    );
    true
}

/// The module a class named `ty` is declared in and the call can see: the
/// call's own module first, then whatever its imports resolve to.
fn reachable_class(
    mctx: &TsModuleCtx<'_>,
    idx: &TsIndex<'_>,
    input: &ResolveInput,
    file: &str,
    module: Id,
    ty: &str,
) -> Option<Id> {
    if declares_class(idx, module, ty) {
        return Some(module);
    }
    imported_class_module(mctx, idx, input, file, ty)
}

/// The module an import of `ty` lands on, when that module declares the
/// class. A binding that resolves to no module, or to one without the
/// class, is no answer.
fn imported_class_module(
    mctx: &TsModuleCtx<'_>,
    idx: &TsIndex<'_>,
    input: &ResolveInput,
    file: &str,
    ty: &str,
) -> Option<Id> {
    let binding = TsModuleCtx::find_binding(&input.uses, file, ty)?;
    let target_file = mctx.resolve_specifier_file_input(&binding.path, file, input)?;
    let exported = TsModuleCtx::exported_name(binding);
    let resolved = mctx
        .resolve_export_file(&target_file, exported)
        .unwrap_or(target_file);
    let mod_id = idx.module_for_file(&resolved)?;
    declares_class(idx, mod_id, ty).then_some(mod_id)
}

fn declares_class(idx: &TsIndex<'_>, module: Id, ty: &str) -> bool {
    idx.callable_in_mod(module, ty)
        .into_iter()
        .any(|s| s.kind == SymbolKind::Class)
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
    #![expect(
        clippy::expect_used,
        reason = "intentional invariant panics whose expect messages document the reason"
    )]
    use super::*;
    use phantom_fractal_lang::{
        CallRef, Id, Module, RefKind, Symbol, SymbolKind, Target, TargetKind,
    };

    fn lib_target() -> Target {
        Target {
            id: 1,
            package: "p".into(),
            name: "p".into(),
            kind: TargetKind::Lib,
            root: "a.ts".into(),
        }
    }

    fn module_a() -> Module {
        Module {
            id: 1,
            target: 1,
            parent: None,
            path: "a.ts".into(),
            file: "a.ts".into(),
            scope: String::new(),
        }
    }

    fn call_ref(id: Id, from: Option<Id>, kind: RefKind, text: &str) -> CallRef {
        CallRef {
            id,
            from,
            module: Some(1),
            scope: String::new(),
            file: "a.ts".into(),
            kind,
            text: text.into(),
            receiver: None,
            receiver_type: None,
            shadowed: false,
        }
    }

    #[test]
    fn unique_method_single_hit() {
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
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

    #[test]
    fn resolve_skips_prefetch_and_counts() {
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            refs: vec![
                call_ref(1, Some(1), RefKind::ValueRef, "x"),
                call_ref(2, Some(1), RefKind::Call, "import"),
                call_ref(3, Some(1), RefKind::Call, "jsx-error"),
            ],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let (_, counts) = resolve_calls(&input, &idx);
        assert_eq!(counts.unresolved, 2);
        assert_eq!(counts.edges, 0);
    }

    #[test]
    fn resolve_missing_source_and_module() {
        let mut no_src = call_ref(1, None, RefKind::Call, "f");
        no_src.module = Some(1);
        let mut no_mod = call_ref(2, Some(1), RefKind::Call, "f");
        no_mod.module = None;
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            refs: vec![no_src, no_mod],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let (_, counts) = resolve_calls(&input, &idx);
        assert_eq!(counts.no_source, 0);
        assert_eq!(counts.unresolved, 2);
    }

    #[test]
    fn self_method_kind_gate() {
        assert!(!super::self_method_kind_allowed(true, RefKind::Call));
        assert!(super::self_method_kind_allowed(true, RefKind::MethodCall));
        assert!(super::self_method_kind_allowed(false, RefKind::Call));
    }

    #[test]
    fn try_self_method_call_respects_kind_gate() {
        let input = ResolveInput::default();
        let idx = TsIndex::build(&input);
        let mut edges = Vec::new();
        let mut counts = ResolveCounts::default();
        let mut call = call_ref(1, None, RefKind::Call, "this.m");
        call.receiver = Some("this".into());
        assert!(!super::try_self_method_call(
            &input,
            &idx,
            &call,
            0,
            "m",
            &mut edges,
            &mut counts,
            true
        ));
        assert!(edges.is_empty());
    }

    #[test]
    fn module_scope_new_expression_links_class_ctor() {
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: vec![Symbol {
                id: 10,
                kind: SymbolKind::Class,
                name: "Box".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            }],
            refs: vec![call_ref(1, None, RefKind::Call, "Box")],
            ..ResolveInput::default()
        };
        let (edges, counts) = resolve_calls(&input, &TsIndex::build(&input));
        assert_eq!(counts.edges, 1);
        assert_eq!(edges[0].target, 10);
    }

    #[test]
    fn try_method_call_tiers_direct_typed_method() {
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: vec![
                Symbol {
                    id: 9,
                    kind: SymbolKind::Class,
                    name: "Svc".into(),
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
                    name: "run".into(),
                    owner: Some("Svc".into()),
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "a.ts".into(),
                    signature: None,
                },
            ],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mctx = TsModuleCtx::build(&input, &idx);
        let mut edges = Vec::new();
        let mut counts = ResolveCounts::default();
        let mut call = call_ref(1, None, RefKind::MethodCall, "Svc.run");
        call.receiver = Some("Svc".into());
        call.receiver_type = Some("type:Svc".into());
        assert!(super::try_method_call_tiers(
            &input,
            &idx,
            &mctx,
            &call,
            1,
            0,
            "run",
            &mut edges,
            &mut counts
        ));
        assert_eq!(edges[0].reason, Reason::TypedMethod);
    }

    #[test]
    fn module_scope_call_links_to_same_file_function() {
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: vec![Symbol {
                id: 10,
                kind: SymbolKind::Function,
                name: "f".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            }],
            refs: vec![call_ref(1, None, RefKind::Call, "f")],
            ..ResolveInput::default()
        };
        let (edges, counts) = resolve_calls(&input, &TsIndex::build(&input));
        assert_eq!(counts.edges, 1);
        assert_eq!(edges[0].target, 10);
        assert!((edges[0].confidence - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn resolve_low_confidence_method_call() {
        let mut m = call_ref(1, Some(2), RefKind::MethodCall, "arr.map");
        m.receiver_type = Some("any".into());
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: vec![Symbol {
                id: 2,
                kind: SymbolKind::Function,
                name: "caller".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            }],
            refs: vec![m],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let (_, counts) = resolve_calls(&input, &idx);
        assert_eq!(counts.method_calls, 1);
        assert_eq!(counts.unresolved, 1);
    }

    #[test]
    fn resolve_super_class_and_callable_edges() {
        let symbols = vec![
            Symbol {
                id: 2,
                kind: SymbolKind::Method,
                name: "m".into(),
                owner: Some("Base".into()),
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 3,
                kind: SymbolKind::Class,
                name: "Svc".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 4,
                kind: SymbolKind::Function,
                name: "helper".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 5,
                kind: SymbolKind::Function,
                name: "caller".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
        ];
        let mut super_call = call_ref(1, Some(5), RefKind::MethodCall, "super.m");
        super_call.receiver_type = Some("Base".into());
        let refs = vec![
            super_call,
            call_ref(2, Some(5), RefKind::Call, "Svc"),
            call_ref(3, Some(5), RefKind::Call, "helper"),
        ];
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols,
            refs,
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let (edges, counts) = resolve_calls(&input, &idx);
        assert_eq!(counts.edges, 3);
        assert_eq!(edges.len(), 3);
    }

    #[test]
    fn resolve_builtin_and_ambiguous_methods_unresolved() {
        let symbols = vec![
            Symbol {
                id: 2,
                kind: SymbolKind::Method,
                name: "map".into(),
                owner: Some("A".into()),
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 3,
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
                id: 4,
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
                id: 5,
                kind: SymbolKind::Function,
                name: "caller".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
        ];
        let mut twin = call_ref(2, Some(5), RefKind::MethodCall, "this.m");
        twin.receiver_type = Some("Sub".into());
        let refs = vec![
            call_ref(1, Some(5), RefKind::MethodCall, "items.map"),
            twin.clone(),
        ];
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: symbols.clone(),
            refs,
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let (edges, counts) = resolve_calls(&input, &idx);
        assert!(edges.is_empty());
        assert_eq!(counts.unresolved, 2);
        assert_eq!(counts.edges, 0);
        assert!(unique_class(&idx, 1, "Svc").is_none());
        assert!(ambiguous_method(&input, 1, "m", &twin));
        let twin_only = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols,
            refs: vec![twin],
            ..ResolveInput::default()
        };
        let (_, twin_counts) = resolve_calls(&twin_only, &idx);
        assert_eq!(twin_counts.unresolved, 1);
        assert_eq!(twin_counts.edges, 0);
    }

    #[test]
    fn dispatch_callable_builtin_increments_unresolved() {
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: vec![Symbol {
                id: 5,
                kind: SymbolKind::Function,
                name: "caller".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            }],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mctx = TsModuleCtx::build(&input, &idx);
        let mut edges = Vec::new();
        let mut counts = ResolveCounts::default();
        let mut call = call_ref(1, Some(5), RefKind::MethodCall, "items.map");
        call.receiver_type = Some("Item[]".into());
        dispatch_callable(
            &call,
            &idx,
            &mctx,
            &input,
            1,
            5,
            "map",
            &mut edges,
            &mut counts,
        );
        assert_eq!(counts.unresolved, 1);
        assert_eq!(counts.edges, 0);
    }

    #[test]
    fn dispatch_callable_ambiguous_increments_unresolved() {
        let symbols = vec![
            Symbol {
                id: 2,
                kind: SymbolKind::Method,
                name: "m".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 3,
                kind: SymbolKind::Method,
                name: "m".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 6,
                kind: SymbolKind::Function,
                name: "caller".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
        ];
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols,
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mctx = TsModuleCtx::build(&input, &idx);
        let mut edges = Vec::new();
        let mut counts = ResolveCounts::default();
        let mut call = call_ref(1, Some(6), RefKind::MethodCall, "this.m");
        call.receiver_type = Some("T".into());
        dispatch_callable(
            &call,
            &idx,
            &mctx,
            &input,
            1,
            6,
            "m",
            &mut edges,
            &mut counts,
        );
        assert_eq!(counts.unresolved, 1);
        assert_eq!(counts.edges, 0);
        assert_eq!(counts.no_source, 0);
        assert_eq!(counts.method_calls, 0);
    }

    #[test]
    fn dispatch_helpers_directly() {
        let cr = call_ref(1, Some(5), RefKind::Call, "import");
        let mut counts = ResolveCounts::default();
        assert!(prefetch_skip(&cr, &mut counts));
        assert_eq!(counts.unresolved, 1);
        counts = ResolveCounts::default();
        let vr = call_ref(2, Some(5), RefKind::ValueRef, "x");
        assert!(prefetch_skip(&vr, &mut counts));
        assert_eq!(counts.unresolved, 0);
        counts = ResolveCounts::default();
        let mut no_mod = call_ref(3, None, RefKind::Call, "f");
        no_mod.module = None;
        assert!(call_sources(&no_mod, &mut counts).is_none());
        assert_eq!(counts.unresolved, 1);
        assert_eq!(counts.no_source, 0);
        counts = ResolveCounts::default();
        assert!(low_confidence(
            &call_ref(4, Some(5), RefKind::MethodCall, "a.map"),
            &mut counts
        ));
        assert_eq!(counts.method_calls, 1);
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: vec![
                Symbol {
                    id: 2,
                    kind: SymbolKind::Method,
                    name: "m".into(),
                    owner: None,
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "a.ts".into(),
                    signature: None,
                },
                Symbol {
                    id: 3,
                    kind: SymbolKind::Class,
                    name: "Svc".into(),
                    owner: None,
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "a.ts".into(),
                    signature: None,
                },
            ],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mut edges = Vec::new();
        counts = ResolveCounts::default();
        let mut super_call = call_ref(5, Some(3), RefKind::MethodCall, "super.m");
        super_call.receiver_type = Some("Base".into());
        assert!(dispatch_super(
            &super_call,
            &idx,
            1,
            3,
            "m",
            &mut edges,
            &mut counts
        ));
        assert_eq!(counts.edges, 1);
        let non_super = call_ref(6, Some(3), RefKind::Call, "f");
        assert!(!dispatch_super(
            &non_super,
            &idx,
            1,
            3,
            "f",
            &mut edges,
            &mut counts
        ));
        counts = ResolveCounts::default();
        edges.clear();
        assert!(dispatch_class_ctor(
            &call_ref(7, Some(3), RefKind::Call, "Svc"),
            &idx,
            1,
            3,
            "Svc",
            &mut edges,
            &mut counts
        ));
        assert!(!dispatch_class_ctor(
            &non_super,
            &idx,
            1,
            3,
            "f",
            &mut edges,
            &mut counts
        ));
        let mut shadowed_call = call_ref(8, Some(3), RefKind::Call, "g");
        shadowed_call.shadowed = true;
        assert!(ambiguous_method(&input, 1, "m", &shadowed_call));
        assert!(!ambiguous_method(
            &input,
            1,
            "m",
            &call_ref(9, Some(3), RefKind::Call, "g")
        ));
        counts = ResolveCounts::default();
        edges.clear();
        assert!(dispatch_super(
            &call_ref(10, Some(3), RefKind::MethodCall, "super.ghost"),
            &idx,
            1,
            3,
            "ghost",
            &mut edges,
            &mut counts
        ));
        assert_eq!(counts.unresolved, 1);
        assert_eq!(counts.edges, 0);
    }

    #[test]
    fn unique_method_rejects_non_method_and_extra_counts() {
        let symbols = vec![
            Symbol {
                id: 2,
                kind: SymbolKind::Method,
                name: "m".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 3,
                kind: SymbolKind::Method,
                name: "m".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
        ];
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols,
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        assert!(unique_method(&idx, 1, "m").is_none());
        let twin_symbols = vec![
            Symbol {
                id: 4,
                kind: SymbolKind::Method,
                name: "x".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 5,
                kind: SymbolKind::Method,
                name: "x".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
            Symbol {
                id: 6,
                kind: SymbolKind::Function,
                name: "caller".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            },
        ];
        let mut twin_call = call_ref(1, Some(6), RefKind::MethodCall, "this.x");
        twin_call.receiver_type = Some("T".into());
        let refs = vec![twin_call];
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: twin_symbols,
            refs,
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let (_, counts) = resolve_calls(&input, &idx);
        assert_eq!(counts.unresolved, 1);
        let builtin_input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: vec![Symbol {
                id: 6,
                kind: SymbolKind::Function,
                name: "caller".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            }],
            refs: vec![{
                let mut m = call_ref(2, Some(6), RefKind::MethodCall, "xs.map");
                m.receiver_type = Some("number[]".into());
                m
            }],
            ..ResolveInput::default()
        };
        let (_, counts) = resolve_calls(&builtin_input, &TsIndex::build(&builtin_input));
        assert_eq!(counts.unresolved, 1);
        let solo = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: vec![Symbol {
                id: 2,
                kind: SymbolKind::Method,
                name: "solo".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            }],
            ..ResolveInput::default()
        };
        assert!(!ambiguous_method(
            &solo,
            1,
            "solo",
            &call_ref(1, Some(1), RefKind::MethodCall, "this.solo")
        ));
        let mut shadow_call = call_ref(2, Some(1), RefKind::Call, "g");
        shadow_call.shadowed = true;
        assert!(ambiguous_method(&solo, 1, "solo", &shadow_call));
        let missing = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: vec![Symbol {
                id: 6,
                kind: SymbolKind::Function,
                name: "caller".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            }],
            refs: vec![call_ref(3, Some(6), RefKind::Call, "missingFn")],
            ..ResolveInput::default()
        };
        let (_, counts) = resolve_calls(&missing, &TsIndex::build(&missing));
        assert_eq!(counts.unresolved, 1);
        assert_eq!(counts.edges, 0);
        let builtin_kill = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: vec![
                Symbol {
                    id: 2,
                    kind: SymbolKind::Function,
                    name: "map".into(),
                    owner: None,
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "a.ts".into(),
                    signature: None,
                },
                Symbol {
                    id: 6,
                    kind: SymbolKind::Function,
                    name: "caller".into(),
                    owner: None,
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "a.ts".into(),
                    signature: None,
                },
            ],
            refs: vec![call_ref(4, Some(6), RefKind::Call, "items.map")],
            ..ResolveInput::default()
        };
        let (edges, counts) = resolve_calls(&builtin_kill, &TsIndex::build(&builtin_kill));
        assert_eq!(counts.edges, 1);
        assert_eq!(edges.len(), 1);
        let mut builtin_method = call_ref(5, Some(6), RefKind::MethodCall, "xs.map");
        builtin_method.receiver_type = Some("Rows".into());
        let builtin_input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: vec![Symbol {
                id: 6,
                kind: SymbolKind::Function,
                name: "caller".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(1),
                file: "a.ts".into(),
                signature: None,
            }],
            refs: vec![builtin_method],
            ..ResolveInput::default()
        };
        let (edges, counts) = resolve_calls(&builtin_input, &TsIndex::build(&builtin_input));
        assert!(edges.is_empty());
        assert_eq!(counts.unresolved, 1);
        let other_mod = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![
                module_a(),
                Module {
                    id: 2,
                    target: 1,
                    parent: None,
                    path: "b.ts".into(),
                    file: "b.ts".into(),
                    scope: String::new(),
                },
            ],
            symbols: vec![
                Symbol {
                    id: 2,
                    kind: SymbolKind::Method,
                    name: "m".into(),
                    owner: None,
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "a.ts".into(),
                    signature: None,
                },
                Symbol {
                    id: 3,
                    kind: SymbolKind::Method,
                    name: "m".into(),
                    owner: None,
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(2),
                    file: "b.ts".into(),
                    signature: None,
                },
            ],
            ..ResolveInput::default()
        };
        assert!(!ambiguous_method(
            &other_mod,
            1,
            "m",
            &call_ref(1, Some(1), RefKind::MethodCall, "this.m")
        ));
        let mut twin_shadow = call_ref(10, Some(6), RefKind::MethodCall, "this.m");
        twin_shadow.receiver_type = Some("T".into());
        twin_shadow.shadowed = true;
        let twin_input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
            symbols: vec![
                Symbol {
                    id: 2,
                    kind: SymbolKind::Method,
                    name: "m".into(),
                    owner: None,
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "a.ts".into(),
                    signature: None,
                },
                Symbol {
                    id: 6,
                    kind: SymbolKind::Function,
                    name: "caller".into(),
                    owner: None,
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "a.ts".into(),
                    signature: None,
                },
            ],
            refs: vec![twin_shadow],
            ..ResolveInput::default()
        };
        let (_, counts) = resolve_calls(&twin_input, &TsIndex::build(&twin_input));
        assert_eq!(counts.unresolved, 1);
    }

    #[test]
    fn dispatch_self_method_ignores_non_method_symbols() {
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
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
                    id: 12,
                    kind: SymbolKind::Function,
                    name: "caller".into(),
                    owner: Some("C".into()),
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "a.ts".into(),
                    signature: None,
                },
            ],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mut edges = Vec::new();
        let mut counts = ResolveCounts::default();
        let mut call = call_ref(1, Some(12), RefKind::MethodCall, "this.m");
        call.receiver = Some("this".into());
        dispatch_self_method(&input, &idx, &call, 12, "m", &mut edges, &mut counts);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target, 10);
        assert_eq!(edges[0].reason, Reason::SelfMethod);
    }

    #[test]
    fn module_scope_this_dispatches_self_path_not_import() {
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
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
                    id: 20,
                    kind: SymbolKind::Function,
                    name: "m".into(),
                    owner: None,
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "a.ts".into(),
                    signature: None,
                },
            ],
            uses: vec![phantom_fractal_lang::UseBinding {
                id: 1,
                module: Some(1),
                scope: "m".into(),
                file: "a.ts".into(),
                path: "./b.ts".into(),
                alias: Some("m".into()),
                glob: false,
            }],
            refs: vec![CallRef {
                id: 1,
                from: None,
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
        let (edges, _) = resolve_calls(&input, &TsIndex::build(&input));
        assert!(
            !edges
                .iter()
                .any(|e| e.reason == Reason::UseAlias && e.target == 20)
        );
    }

    #[test]
    fn module_scope_skips_import_for_method_calls() {
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![
                module_a(),
                Module {
                    id: 2,
                    target: 1,
                    parent: None,
                    path: "b.ts".into(),
                    file: "b.ts".into(),
                    scope: String::new(),
                },
            ],
            symbols: vec![Symbol {
                id: 20,
                kind: SymbolKind::Function,
                name: "map".into(),
                owner: None,
                owner_path: None,
                trait_name: None,
                scope: String::new(),
                module: Some(2),
                file: "b.ts".into(),
                signature: None,
            }],
            uses: vec![phantom_fractal_lang::UseBinding {
                id: 1,
                module: Some(1),
                scope: "map".into(),
                file: "a.ts".into(),
                path: "./b.ts".into(),
                alias: Some("map".into()),
                glob: false,
            }],
            refs: vec![CallRef {
                id: 1,
                from: None,
                module: Some(1),
                scope: String::new(),
                file: "a.ts".into(),
                kind: RefKind::MethodCall,
                text: "map".into(),
                receiver: None,
                receiver_type: None,
                shadowed: false,
            }],
            ..ResolveInput::default()
        };
        let (edges, counts) = resolve_calls(&input, &TsIndex::build(&input));
        assert!(edges.is_empty());
        assert!(!edges.iter().any(|e| e.reason == Reason::UseAlias));
        assert!(counts.unresolved >= 1);
    }

    #[test]
    fn enclosed_call_skips_import_for_indirect_call() {
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![
                module_a(),
                Module {
                    id: 2,
                    target: 1,
                    parent: None,
                    path: "b.ts".into(),
                    file: "b.ts".into(),
                    scope: String::new(),
                },
            ],
            symbols: vec![
                Symbol {
                    id: 5,
                    kind: SymbolKind::Var,
                    name: "obj".into(),
                    owner: None,
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "a.ts".into(),
                    signature: None,
                },
                Symbol {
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
                },
            ],
            uses: vec![phantom_fractal_lang::UseBinding {
                id: 1,
                module: Some(1),
                scope: "run".into(),
                file: "a.ts".into(),
                path: "./b.ts".into(),
                alias: Some("run".into()),
                glob: false,
            }],
            refs: vec![{
                let mut c = call_ref(1, Some(5), RefKind::MethodCall, "obj.run");
                c.receiver = Some("obj".into());
                c
            }],
            ..ResolveInput::default()
        };
        let (edges, _) = resolve_calls(&input, &TsIndex::build(&input));
        assert!(
            !edges
                .iter()
                .any(|e| e.reason == Reason::UseAlias && e.target == 20)
        );
    }

    #[test]
    fn enclosed_this_self_method_requires_this_receiver() {
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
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
                    id: 12,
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
        let (edges, _) = resolve_calls(&input, &TsIndex::build(&input));
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].reason, Reason::SelfMethod);
        assert_eq!(edges[0].target, 10);
    }

    #[test]
    fn self_method_picks_owner_method_not_foreign_same_name() {
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![module_a()],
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
                    id: 13,
                    kind: SymbolKind::Method,
                    name: "other".into(),
                    owner: Some("D".into()),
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
                    owner: Some("C".into()),
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "a.ts".into(),
                    signature: None,
                },
            ],
            ..ResolveInput::default()
        };
        let idx = TsIndex::build(&input);
        let mut edges = Vec::new();
        let mut counts = ResolveCounts::default();
        let mut call = call_ref(1, Some(12), RefKind::MethodCall, "this.m");
        call.receiver = Some("this".into());
        dispatch_self_method(&input, &idx, &call, 12, "m", &mut edges, &mut counts);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].target, 10);
        assert_ne!(edges[0].target, 11);
    }

    #[test]
    fn enclosed_value_import_call_resolves_use_alias() {
        let input = ResolveInput {
            targets: vec![lib_target()],
            modules: vec![
                module_a(),
                Module {
                    id: 2,
                    target: 1,
                    parent: None,
                    path: "b.ts".into(),
                    file: "b.ts".into(),
                    scope: String::new(),
                },
            ],
            symbols: vec![
                Symbol {
                    id: 5,
                    kind: SymbolKind::Function,
                    name: "caller".into(),
                    owner: None,
                    owner_path: None,
                    trait_name: None,
                    scope: String::new(),
                    module: Some(1),
                    file: "a.ts".into(),
                    signature: None,
                },
                Symbol {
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
                },
            ],
            uses: vec![phantom_fractal_lang::UseBinding {
                id: 1,
                module: Some(1),
                scope: "run".into(),
                file: "a.ts".into(),
                path: "./b.ts".into(),
                alias: Some("run".into()),
                glob: false,
            }],
            refs: vec![call_ref(1, Some(5), RefKind::Call, "run")],
            ..ResolveInput::default()
        };
        let (edges, _) = resolve_calls(&input, &TsIndex::build(&input));
        assert!(
            edges
                .iter()
                .any(|e| e.reason == Reason::UseAlias && e.target == 20),
            "{edges:?}"
        );
    }

    #[test]
    fn method_on_owner_helper_rejects_functions() {
        let method = Symbol {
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
        };
        let function = Symbol {
            id: 11,
            kind: SymbolKind::Function,
            name: "m".into(),
            owner: Some("C".into()),
            owner_path: None,
            trait_name: None,
            scope: String::new(),
            module: Some(1),
            file: "a.ts".into(),
            signature: None,
        };
        for symbols in [
            vec![method.clone(), function.clone()],
            vec![function, method],
        ] {
            let hit = method_on_owner(&symbols, "C", "m").expect("method");
            assert_eq!(hit.id, 10);
            assert_eq!(hit.kind, SymbolKind::Method);
        }
    }

    #[test]
    fn call_guard_helpers() {
        let mut call = call_ref(1, Some(2), RefKind::Call, "f");
        assert!(call_allows_value_import(&call));
        call.receiver = Some("x".into());
        assert!(!call_allows_value_import(&call));
        call.kind = RefKind::MethodCall;
        call.receiver = None;
        assert!(!call_allows_value_import(&call));
        call.receiver = Some("this".into());
        assert!(receiver_is_this(&call));
        call.receiver = Some("self".into());
        assert!(!receiver_is_this(&call));
    }
}
