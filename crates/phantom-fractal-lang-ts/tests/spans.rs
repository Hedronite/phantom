#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]
//! Exact byte spans for TypeScript items and methods (SPEC-w22 G1a).

use phantom_fractal_lang::{Item, Language, Method};
use phantom_fractal_lang_ts::TsLanguage;

fn extract(src: &str) -> phantom_fractal_lang::Extract {
    TsLanguage::new().extract(src).expect("source parses")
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

/// A `const` binding's span is its declarator, and two declarators in one
/// statement are two spans, not the declaration's.
#[test]
fn two_declarators_in_one_statement_have_their_own_spans() {
    let src = "export const a = 1, b = 2;\n";
    let extract = extract(src);
    let (a, b) = (item(&extract, "a"), item(&extract, "b"));
    assert_ne!(
        (a.start_byte, a.end_byte),
        (b.start_byte, b.end_byte),
        "two declarators, two spans"
    );
    assert_eq!(span(src, a.start_byte, a.end_byte), "a = 1");
    assert_eq!(span(src, b.start_byte, b.end_byte), "b = 2");
}

/// A class method spans its own definition inside the class body.
#[test]
fn a_method_span_is_the_method_alone() {
    let src = "export class K {\n  m(): number {\n    return 1;\n  }\n}\n";
    let extract = extract(src);
    let m = span(
        src,
        method(&extract, "m").start_byte,
        method(&extract, "m").end_byte,
    );
    assert!(m.starts_with("m(): number"), "{m:?}");
    assert!(m.ends_with('}'), "{m:?}");
    assert!(!m.contains("class K"), "{m:?}");
}

/// Every span in a file with multibyte text lands on a character boundary.
#[test]
fn every_span_is_a_character_boundary() {
    let src = "// é 日本語\nconst héllo = \"é日\";\n\nexport class Ünï {\n  mé(): number {\n    return 1;\n  }\n}\n";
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
    assert_eq!(checked, 3, "one const, one class, one method");
}
