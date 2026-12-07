use phantom_fractal_lang::{CallRef, RefKind};

use crate::ban_match::is_eval_or_function_callee;

pub(crate) const TS_BUILTINS: &[&str] = &[
    "map", "filter", "reduce", "forEach", "then", "catch", "finally", "bind", "call", "apply",
    "push", "pop", "slice", "join", "split", "trim", "toString", "valueOf",
];

fn opaque_dynamic_callee(text: &str) -> bool {
    text == "import" || text == "require"
}

fn eval_like_callee(text: &str) -> bool {
    is_eval_or_function_callee(text)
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

    #[test]
    fn skip_eval_bracket_and_optional() {
        assert!(should_skip_call(&cref("eval()", RefKind::Call)));
        assert!(should_skip_call(&cref("new Function('')", RefKind::Call)));
        assert!(should_skip_call(&cref("x[y]()", RefKind::Call)));
        assert!(should_skip_call(&cref("obj?.m()", RefKind::MethodCall)));
        assert!(!should_skip_call(&cref("plain()", RefKind::Call)));
    }

    #[test]
    fn builtin_and_truncated_methods() {
        let mut m = cref("arr.map", RefKind::MethodCall);
        m.receiver_type = Some("number[]".into());
        assert_eq!(call_confidence(&m), 0.5);
        let mut t = cref("x.m", RefKind::MethodCall);
        t.receiver_type = Some("Foo…".into());
        assert_eq!(call_confidence(&t), 0.5);
    }

    #[test]
    fn the_same_matrix_ban_the_extractor_uses_holds_here() {
        for text in [
            "eval()",
            "globalThis.eval",
            "window.eval",
            "x.eval()",
            "(0, eval)",
            "Function",
            "new Function('x')",
            "globalThis.Function",
            "new (Function)()",
            "Function.prototype.call",
        ] {
            assert!(super::eval_like_callee(text), "{text}");
        }
        for text in [
            "evaluate()",
            "revalidate()",
            "myEval()",
            "parseFunction()",
            "isFunction()",
            "getFunctionName()",
            "safe()",
        ] {
            assert!(!super::eval_like_callee(text), "{text}");
        }
    }

    #[test]
    fn callee_helper_branches() {
        assert!(super::bracket_indexed_callee("a[b]()"));
        assert!(!super::bracket_indexed_callee("plain()"));
        assert!(!super::bracket_indexed_callee("broken["));
        assert!(!super::bracket_indexed_callee("broken]"));
        assert!(super::opaque_dynamic_callee("import"));
        assert!(super::opaque_dynamic_callee("require"));
        assert!(!super::opaque_dynamic_callee("fetch"));
        let mut tr = cref("x.m", RefKind::MethodCall);
        tr.receiver_type = Some("T…".into());
        assert!(super::truncated_signature(&tr));
        let mut bm = cref("xs.map", RefKind::MethodCall);
        bm.receiver_type = Some("number[]".into());
        assert!(super::builtin_method_name(&bm));
    }
}
