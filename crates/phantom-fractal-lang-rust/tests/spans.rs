#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]
//! Exact byte spans for Rust items and methods (SPEC-w22 G1a).

use phantom_fractal_lang::{Item, Language, Method};
use phantom_fractal_lang_rust::RustLanguage;

fn extract(src: &str) -> phantom_fractal_lang::Extract {
    RustLanguage::new()
        .expect("query compiles")
        .extract(src)
        .expect("source parses")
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

/// An item's span starts at its first token after any attributes and runs to
/// its closing brace.
#[test]
fn an_item_span_excludes_its_attributes() {
    let src = "/// Doc.\n#[inline]\npub fn alpha<T>(t: T) -> T {\n    t\n}\n\npub struct S;\n";
    let extract = extract(src);
    let text = span(
        src,
        item(&extract, "alpha").start_byte,
        item(&extract, "alpha").end_byte,
    );
    assert!(text.starts_with("pub fn alpha"), "{text:?}");
    assert!(text.ends_with('}'), "{text:?}");
    assert!(!text.contains("#[inline]"), "{text:?}");
    let unit = span(
        src,
        item(&extract, "S").start_byte,
        item(&extract, "S").end_byte,
    );
    assert_eq!(unit, "pub struct S;");
}

/// A method's span is its `fn`, not the `impl` block around it.
#[test]
fn a_method_span_is_the_fn_alone() {
    let src = "pub struct S;\n\nimpl S {\n    #[inline]\n    pub fn beta(&self) -> u8 {\n        1\n    }\n}\n";
    let extract = extract(src);
    let beta = method(&extract, "beta");
    let text = span(src, beta.start_byte, beta.end_byte);
    assert!(text.starts_with("pub fn beta"), "{text:?}");
    assert!(text.ends_with('}'), "{text:?}");
    assert!(!text.contains("impl S"), "{text:?}");
    assert!(!text.contains("#[inline]"), "{text:?}");
}

/// Every span in a file with multibyte text lands on a character boundary.
#[test]
fn every_span_is_a_character_boundary() {
    let src = "// é 日本語\npub fn héllo() -> &'static str {\n    \"é日\"\n}\n\npub struct Ünïcode {\n    pub é: u8,\n}\n\nimpl Ünïcode {\n    pub fn mé(é: u8) -> u8 {\n        é\n    }\n}\n";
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
    assert_eq!(checked, 3, "one fn, one struct, one method");
}
