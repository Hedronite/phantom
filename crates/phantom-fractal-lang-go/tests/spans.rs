//! Exact byte spans for Go items and methods (SPEC-w22 G1a).
//!
//! Every helper answers a `Result` and each test propagates with `?`, so a
//! missing item or a wrong span reads as an error naming it, never a panic
//! and never an `assert!` inside a `Result`-returning function.
use std::error::Error;
use std::io;

use phantom_fractal_lang::{Extract, Item, Language, Method};
use phantom_fractal_lang_go::GoLanguage;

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
    Ok(GoLanguage::new().extract(src)?)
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

/// Two names in one `var` spec are one AST node, so they share its span.
/// G2 later reads this sameness as `ambiguous_span`.
#[test]
fn a_multi_name_spec_gives_both_names_the_same_span() -> Probe {
    let src = "package p\n\nvar a, b = 1, 2\n";
    let extract = extract(src)?;
    let (a, b) = (item(&extract, "a")?, item(&extract, "b")?);
    let same = (a.start_byte, a.end_byte) == (b.start_byte, b.end_byte);
    ensure(|| same, || "one spec, one span".to_owned())?;
    let spec = span(src, a.start_byte, a.end_byte)?;
    ensure(|| spec == "a, b = 1, 2", || format!("{a:?}"))?;
    Ok(())
}

/// A func item's span runs from `func` to its closing brace, and a method's
/// is the same shape with its receiver.
#[test]
fn a_function_and_a_method_each_span_their_own_definition() -> Probe {
    let src = "package p\n\nfunc Free() int {\n\treturn 1\n}\n\nfunc (r Recv) Bound() int {\n\treturn 2\n}\n\ntype Recv struct{}\n";
    let extract = extract(src)?;
    let free = item(&extract, "Free")?;
    let text = span(src, free.start_byte, free.end_byte)?;
    ensure(|| text.starts_with("func Free()"), || format!("{text:?}"))?;
    ensure(|| text.ends_with('}'), || format!("{text:?}"))?;
    ensure(|| !text.contains("Bound"), || format!("{text:?}"))?;
    let bound = method(&extract, "Bound")?;
    let text = span(src, bound.start_byte, bound.end_byte)?;
    ensure(
        || text.starts_with("func (r Recv) Bound()"),
        || format!("{text:?}"),
    )?;
    ensure(|| text.ends_with('}'), || format!("{text:?}"))?;
    Ok(())
}

/// Every span in a file with multibyte text lands on a character boundary.
#[test]
fn every_span_is_a_character_boundary() -> Probe {
    let src = "package p\n\n// é 日本語\nvar héllo = \"é日\"\n\ntype Ünï struct {\n\té int\n}\n\nfunc (u Ünï) Mé() int {\n\treturn u.é\n}\n";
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
