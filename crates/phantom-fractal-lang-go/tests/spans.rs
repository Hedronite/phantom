#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]
//! Exact byte spans for Go items and methods (SPEC-w22 G1a).

use phantom_fractal_lang::{Item, Language, Method};
use phantom_fractal_lang_go::GoLanguage;

fn extract(src: &str) -> phantom_fractal_lang::Extract {
    GoLanguage::new().extract(src).expect("source parses")
}

fn span(src: &str, start: u32, end: u32) -> &str {
    let (start, end) = (start as usize, end as usize);
    assert!(start <= end, "inverted span {start}..{end}");
    assert!(end <= src.len(), "span past the source {start}..{end}");
    assert!(src.is_char_boundary(start), "start not a boundary: {start}");
    assert!(src.is_char_boundary(end), "end not a boundary: {end}");
    &src[start..end]
}

fn item<'a>(extract: &'a phantom_fractal_lang::Extract, name: &str) -> &'a Item {
    extract
        .items
        .iter()
        .find(|item| item.name == name)
        .unwrap_or_else(|| panic!("no item {name}"))
}

fn method<'a>(extract: &'a phantom_fractal_lang::Extract, name: &str) -> &'a Method {
    extract
        .methods
        .iter()
        .find(|method| method.name == name)
        .unwrap_or_else(|| panic!("no method {name}"))
}

/// Two names in one `var` spec are one AST node, so they share its span.
/// G2 later reads this sameness as `ambiguous_span`.
#[test]
fn a_multi_name_spec_gives_both_names_the_same_span() {
    let src = "package p\n\nvar a, b = 1, 2\n";
    let extract = extract(src);
    let (a, b) = (item(&extract, "a"), item(&extract, "b"));
    assert_eq!(
        (a.start_byte, a.end_byte),
        (b.start_byte, b.end_byte),
        "one spec, one span"
    );
    assert_eq!(span(src, a.start_byte, a.end_byte), "a, b = 1, 2");
}

/// A func item's span runs from `func` to its closing brace, and a method's
/// is the same shape with its receiver.
#[test]
fn a_function_and_a_method_each_span_their_own_definition() {
    let src = "package p\n\nfunc Free() int {\n\treturn 1\n}\n\nfunc (r Recv) Bound() int {\n\treturn 2\n}\n\ntype Recv struct{}\n";
    let extract = extract(src);
    let free = span(
        src,
        item(&extract, "Free").start_byte,
        item(&extract, "Free").end_byte,
    );
    assert!(free.starts_with("func Free()"), "{free:?}");
    assert!(free.ends_with('}'), "{free:?}");
    assert!(!free.contains("Bound"), "{free:?}");
    let bound = span(
        src,
        method(&extract, "Bound").start_byte,
        method(&extract, "Bound").end_byte,
    );
    assert!(bound.starts_with("func (r Recv) Bound()"), "{bound:?}");
    assert!(bound.ends_with('}'), "{bound:?}");
}

/// Every span in a file with multibyte text lands on a character boundary.
#[test]
fn every_span_is_a_character_boundary() {
    let src = "package p\n\n// é 日本語\nvar héllo = \"é日\"\n\ntype Ünï struct {\n\té int\n}\n\nfunc (u Ünï) Mé() int {\n\treturn u.é\n}\n";
    let extract = extract(src);
    let mut checked = 0;
    for item in &extract.items {
        span(src, item.start_byte, item.end_byte);
        assert!(item.start_byte < item.end_byte, "{item:?}");
        checked += 1;
    }
    for method in &extract.methods {
        span(src, method.start_byte, method.end_byte);
        assert!(method.start_byte < method.end_byte, "{method:?}");
        checked += 1;
    }
    assert_eq!(checked, 3, "one var, one type, one method");
}
