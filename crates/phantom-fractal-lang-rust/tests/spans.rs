//! Exact byte spans for Rust items and methods (SPEC-w22 G1a).
//!
//! Every helper answers a `Result` and each check propagates with `?`, so a
//! missing item or a wrong span reads as an error naming it, never a panic
//! and never an `assert!` inside a `Result`-returning function.
use std::error::Error;
use std::io;

use phantom_fractal_lang::{Extract, Item, Language, Method};
use phantom_fractal_lang_rust::RustLanguage;

/// What a probe answers: a failure is a report, not a panic.
type Probe = Result<(), Box<dyn Error>>;

/// A checked expectation. `true` passes, `false` answers the named failure.
fn ensure(
    condition: impl FnOnce() -> bool,
    failure: impl FnOnce() -> String,
) -> Result<(), io::Error> {
    if condition() {
        Ok(())
    } else {
        Err(io::Error::other(failure()))
    }
}

fn extract(src: &str) -> Result<Extract, Box<dyn Error>> {
    Ok(RustLanguage::new()?.extract(src)?)
}

/// The source text a span names, checked against the text it indexes.
fn span(src: &str, start: u32, end: u32) -> Result<&str, io::Error> {
    let start = usize::try_from(start).map_err(|_| io::Error::other("start out of range"))?;
    let end = usize::try_from(end).map_err(|_| io::Error::other("end out of range"))?;
    let text = src
        .get(start..end)
        .ok_or_else(|| io::Error::other(format!("span {start}..{end} is not the source")))?;
    ensure(
        || src.is_char_boundary(start) && src.is_char_boundary(end),
        || format!("span {start}..{end} is not a character boundary"),
    )?;
    Ok(text)
}

fn item<'a>(extract: &'a Extract, name: &str) -> Result<&'a Item, io::Error> {
    extract
        .items
        .iter()
        .find(|item| item.name == name)
        .ok_or_else(|| io::Error::other(format!("no item {name}")))
}

fn method<'a>(extract: &'a Extract, name: &str) -> Result<&'a Method, io::Error> {
    extract
        .methods
        .iter()
        .find(|method| method.name == name)
        .ok_or_else(|| io::Error::other(format!("no method {name}")))
}

/// An item's span starts at its first token after any attributes and runs to
/// its closing brace.
#[test]
fn an_item_span_excludes_its_attributes() -> Probe {
    let src = "/// Doc.\n#[inline]\npub fn alpha<T>(t: T) -> T {\n    t\n}\n\npub struct S;\n";
    let extract = extract(src)?;
    let alpha = item(&extract, "alpha")?;
    let text = span(src, alpha.start_byte, alpha.end_byte)?;
    ensure(|| text.starts_with("pub fn alpha"), || format!("{text:?}"))?;
    ensure(|| text.ends_with('}'), || format!("{text:?}"))?;
    ensure(|| !text.contains("#[inline]"), || format!("{text:?}"))?;
    let unit = item(&extract, "S")?;
    let unit_text = span(src, unit.start_byte, unit.end_byte)?;
    ensure(|| unit_text == "pub struct S;", || format!("{unit:?}"))?;
    Ok(())
}

/// A method's span is its `fn`, not the `impl` block around it.
#[test]
fn a_method_span_is_the_fn_alone() -> Probe {
    let src = "pub struct S;\n\nimpl S {\n    #[inline]\n    pub fn beta(&self) -> u8 {\n        1\n    }\n}\n";
    let extract = extract(src)?;
    let beta = method(&extract, "beta")?;
    let text = span(src, beta.start_byte, beta.end_byte)?;
    ensure(|| text.starts_with("pub fn beta"), || format!("{text:?}"))?;
    ensure(|| text.ends_with('}'), || format!("{text:?}"))?;
    ensure(|| !text.contains("impl S"), || format!("{text:?}"))?;
    ensure(|| !text.contains("#[inline]"), || format!("{text:?}"))?;
    Ok(())
}

/// Every span in a file with multibyte text lands on a character boundary.
#[test]
fn every_span_is_a_character_boundary() -> Probe {
    let src = "// é 日本語\npub fn héllo() -> &'static str {\n    \"é日\"\n}\n\npub struct Ünïcode {\n    pub é: u8,\n}\n\nimpl Ünïcode {\n    pub fn mé(&self) -> u8 {\n        self.é\n    }\n}\n";
    let extract = extract(src)?;
    let mut checked = 0;
    for item in &extract.items {
        span(src, item.start_byte, item.end_byte)?;
        ensure(|| item.start_byte < item.end_byte, || format!("{item:?}"))?;
        checked += 1;
    }
    for method in &extract.methods {
        span(src, method.start_byte, method.end_byte)?;
        ensure(
            || method.start_byte < method.end_byte,
            || format!("{method:?}"),
        )?;
        checked += 1;
    }
    ensure(|| checked == 3, || format!("{checked} spans, want 3"))?;
    Ok(())
}
