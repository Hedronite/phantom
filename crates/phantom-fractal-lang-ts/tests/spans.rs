//! Exact byte spans for TypeScript items and methods (SPEC-w22 G1a).
//!
//! Every helper answers a `Result` and each test propagates with `?`, so a
//! missing item or a wrong span reads as an error naming it, never a panic
//! and never an `assert!` inside a `Result`-returning function.
use std::error::Error;
use std::io;

use phantom_fractal_lang::{Extract, Item, Language, Method};
use phantom_fractal_lang_ts::TsLanguage;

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
    Ok(TsLanguage::new().extract(src)?)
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

/// A `const` binding's span is its declarator, and two declarators in one
/// statement are two spans, not the declaration's.
#[test]
fn two_declarators_in_one_statement_have_their_own_spans() -> Probe {
    let src = "export const a = 1, b = 2;\n";
    let extract = extract(src)?;
    let (a, b) = (item(&extract, "a")?, item(&extract, "b")?);
    let distinct = (a.start_byte, a.end_byte) != (b.start_byte, b.end_byte);
    ensure(|| distinct, || "two declarators, two spans".to_owned())?;
    let first = span(src, a.start_byte, a.end_byte)?;
    ensure(|| first == "a = 1", || format!("{a:?}"))?;
    let second = span(src, b.start_byte, b.end_byte)?;
    ensure(|| second == "b = 2", || format!("{b:?}"))?;
    Ok(())
}

/// A class method spans its own definition inside the class body.
#[test]
fn a_method_span_is_the_method_alone() -> Probe {
    let src = "export class K {\n  m(): number {\n    return 1;\n  }\n}\n";
    let extract = extract(src)?;
    let m = method(&extract, "m")?;
    let text = span(src, m.start_byte, m.end_byte)?;
    ensure(|| text.starts_with("m(): number"), || format!("{text:?}"))?;
    ensure(|| text.ends_with('}'), || format!("{text:?}"))?;
    ensure(|| !text.contains("class K"), || format!("{text:?}"))?;
    Ok(())
}

/// Every span in a file with multibyte text lands on a character boundary.
#[test]
fn every_span_is_a_character_boundary() -> Probe {
    let src = "// é 日本語\nconst héllo = \"é日\";\n\nexport class Ünï {\n  mé(): number {\n    return 1;\n  }\n}\n";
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
