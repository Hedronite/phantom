use phantom_fractal_lang::{CallRef, RefKind};

pub(crate) const TS_BUILTINS: &[&str] = &[
    "map", "filter", "reduce", "forEach", "then", "catch", "finally", "bind", "call", "apply",
    "push", "pop", "slice", "join", "split", "trim", "toString", "valueOf",
];

fn opaque_dynamic_callee(text: &str) -> bool {
    text == "import" || text == "require"
}

fn eval_like_callee(text: &str) -> bool {
    text.contains("eval") || text.contains("Function")
}

fn bracket_indexed_callee(text: &str) -> bool {
    text.contains('[') && text.contains(']')
}

pub(crate) fn should_skip_call(call_ref: &CallRef) -> bool {
    if call_ref.kind == RefKind::ValueRef {
        return true;
    }
    let text = &call_ref.text;
    opaque_dynamic_callee(text)
        || eval_like_callee(text)
        || bracket_indexed_callee(text)
        || text.contains("?.")
}

fn untyped_method_call(call_ref: &CallRef) -> bool {
    call_ref.kind == RefKind::MethodCall
        && matches!(
            call_ref.receiver_type.as_deref(),
            Some("any") | Some("unknown") | None
        )
}

fn truncated_signature(call_ref: &CallRef) -> bool {
    call_ref
        .receiver_type
        .as_deref()
        .is_some_and(|t| t.contains('…'))
}

fn builtin_method_name(call_ref: &CallRef) -> bool {
    call_ref.kind == RefKind::MethodCall
        && TS_BUILTINS
            .iter()
            .any(|&b| b == call_ref.text.rsplit('.').next().unwrap_or(""))
}

pub(crate) fn call_confidence(call_ref: &CallRef) -> f64 {
    if should_skip_call(call_ref) {
        return 0.0;
    }
    if call_ref.shadowed || untyped_method_call(call_ref) || truncated_signature(call_ref) {
        return 0.5;
    }
    if builtin_method_name(call_ref) {
        return 0.5;
    }
    1.0
}
#[cfg(test)]
mod ban_tests {
    use super::*;
    use phantom_fractal_lang::{CallRef, RefKind};

    fn cref(text: &str, kind: RefKind) -> CallRef {
        CallRef {
            id: 1,
            from: None,
            module: None,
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
    fn confidence_branches() {
        assert_eq!(call_confidence(&cref("import", RefKind::Call)), 0.0);
        assert_eq!(call_confidence(&cref("x.m", RefKind::MethodCall)), 0.5);
        let mut shadowed = cref("f", RefKind::Call);
        shadowed.shadowed = true;
        assert_eq!(call_confidence(&shadowed), 0.5);
        assert_eq!(call_confidence(&cref("f", RefKind::Call)), 1.0);
    }
}
