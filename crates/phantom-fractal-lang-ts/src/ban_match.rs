//! The one predicate that marks a callee as dynamic evaluation.
//!
//! Both layers ask the same question. The extractor marks the reference
//! `__ts_dynamic_global__`; the resolver drops it before any edge is pushed. A
//! second copy of the rule would let the two disagree, so both call here.
//!
//! The match is whole-identifier: `eval` and `Function` are banned only as
//! an identifier, never as the tail of a longer name. So `evaluate()`,
//! `revalidate()`, `myEval()`, `parseFunction()` and `getFunctionName()`
//! are ordinary calls, while `eval`, `globalThis.eval`, `x.eval()`,
//! `(0, eval)`, `Function`, `new Function`, `globalThis.Function`,
//! `new (Function)()` and `Function.prototype.call` all are not.

/// True when `needle` appears in `text` as a whole identifier: the byte
/// before it and the byte after it are not ASCII alphanumeric, `_` or `$`.
pub(crate) fn has_ident_token(text: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    let bytes = text.as_bytes();
    text.match_indices(needle)
        .any(|(start, _)| ident_boundary(bytes, start, start + needle.len()))
}

fn ident_boundary(bytes: &[u8], start: usize, end: usize) -> bool {
    let left = start == 0 || !is_ident_byte(bytes[start - 1]);
    let right = end == bytes.len() || !is_ident_byte(bytes[end]);
    left && right
}

fn is_ident_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
}

/// A callee that evaluates source text: `eval` in any of its global
/// spellings, or the `Function` constructor in any of its.
pub(crate) fn is_eval_or_function_callee(text: &str) -> bool {
    has_ident_token(text, "eval") || has_ident_token(text, "Function")
}

#[cfg(test)]
mod ban_match_tests {
    use super::*;

    #[test]
    fn bans_every_eval_and_function_spelling() {
        for text in [
            "eval",
            "eval()",
            "globalThis.eval",
            "window.eval",
            "self.eval",
            "x.eval",
            "x.eval()",
            "obj.eval()",
            "(0, eval)",
            "Function",
            "Function()",
            "new Function",
            "new Function('x')",
            "globalThis.Function",
            "new (Function)()",
            "Function.prototype.call",
            "window.Function",
        ] {
            assert!(is_eval_or_function_callee(text), "{text}");
        }
    }

    #[test]
    fn allows_names_that_only_contain_the_words() {
        for text in [
            "evaluate",
            "evaluate()",
            "revalidate",
            "myEval",
            "myEval()",
            "parseFunction",
            "parseFunction()",
            "isFunction",
            "getFunctionName",
            "Functional",
            "eval_count",
            "$eval",
        ] {
            assert!(!is_eval_or_function_callee(text), "{text}");
        }
    }

    #[test]
    fn boundaries_are_both_sides() {
        assert!(has_ident_token("a.eval(b)", "eval"));
        assert!(!has_ident_token("a.evalx(b)", "eval"));
        assert!(!has_ident_token("a.xeval(b)", "eval"));
        assert!(has_ident_token("eval", "eval"));
        assert!(!has_ident_token("", "eval"));
        assert!(!has_ident_token("eval", ""));
        assert!(!has_ident_token("e_eval", "eval"));
        assert!(!has_ident_token("eval$", "eval"));
        assert!(has_ident_token("eval)", "eval"));
        assert!(has_ident_token("(eval", "eval"));
    }
}
