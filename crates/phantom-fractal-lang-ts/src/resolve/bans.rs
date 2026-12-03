use phantom_fractal_lang::{CallRef, RefKind};

pub(crate) const TS_BUILTINS: &[&str] = &[
    "map", "filter", "reduce", "forEach", "then", "catch", "finally", "bind", "call", "apply",
    "push", "pop", "slice", "join", "split", "trim", "toString", "valueOf",
];

pub(crate) fn should_skip_call(call_ref: &CallRef) -> bool {
    if call_ref.kind == RefKind::ValueRef {
        return true;
    }
    if call_ref.text == "import" || call_ref.text == "require" {
        return true;
    }
    if call_ref.text.contains("eval") || call_ref.text.contains("Function") {
        return true;
    }
    if call_ref.text.contains('[') && call_ref.text.contains(']') {
        return true;
    }
    if call_ref.text.contains("?.") {
        return true;
    }
    false
}

pub(crate) fn call_confidence(call_ref: &CallRef) -> f64 {
    if should_skip_call(call_ref) {
        return 0.0;
    }
    if call_ref.shadowed {
        return 0.5;
    }
    if matches!(
        call_ref.receiver_type.as_deref(),
        Some("any") | Some("unknown") | None
    ) && call_ref.kind == RefKind::MethodCall
    {
        return 0.5;
    }
    if call_ref
        .receiver_type
        .as_deref()
        .is_some_and(|t| t.contains('…'))
    {
        return 0.5;
    }
    if call_ref.kind == RefKind::MethodCall
        && TS_BUILTINS.contains(&call_ref.text.rsplit('.').next().unwrap_or(""))
    {
        return 0.5;
    }
    1.0
}
