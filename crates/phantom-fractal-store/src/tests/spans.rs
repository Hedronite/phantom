//! The two symbol insert sites persist an exact byte span, and
//! [`SymbolDetail`] hands it back (SPEC-w22 G1a).
//!
//! Every failure is a `Result` the test propagates with `?`, so a missing
//! symbol or a wrong span reads as an error naming it — no panic, no
//! `assert!` inside a `Result`-returning function — and every byte index
//! converts with `usize::try_from` / `i64::from`.
use std::error::Error;
use std::io;

use phantom_fractal_lang::{Extract, Item, Language, Method};
use phantom_fractal_lang_rust::RustLanguage;

use super::{TempDb, assert_outside_workspace};

/// A Rust file with one item and one method, so both insert sites run.
const SOURCE: &str = "pub struct Sv;\n\
    impl Sv {\n\
        pub fn method_here(&self) -> u8 {\n\
            1\n\
        }\n\
    }\n\
    pub fn item_here() -> u8 {\n\
        2\n\
    }\n";

/// What a probe answers.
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

/// The parsed fixture.
fn extract() -> Result<Extract, Box<dyn Error>> {
    Ok(RustLanguage::new()?.extract(SOURCE)?)
}

/// The fixture's item named `name`.
fn item<'a>(extract: &'a Extract, name: &str) -> Result<&'a Item, io::Error> {
    extract
        .items
        .iter()
        .find(|item| item.name == name)
        .ok_or_else(|| io::Error::other(format!("no item {name}")))
}

/// The fixture's method named `name`.
fn method<'a>(extract: &'a Extract, name: &str) -> Result<&'a Method, io::Error> {
    extract
        .methods
        .iter()
        .find(|method| method.name == name)
        .ok_or_else(|| io::Error::other(format!("no method {name}")))
}

/// An item's span as the stored ids.
fn item_span(name: &str) -> Result<(i64, i64), io::Error> {
    let extract = extract().map_err(|error| io::Error::other(error.to_string()))?;
    let item = item(&extract, name)?;
    Ok((i64::from(item.start_byte), i64::from(item.end_byte)))
}

/// A method's span as the stored ids.
fn method_span(name: &str) -> Result<(i64, i64), io::Error> {
    let extract = extract().map_err(|error| io::Error::other(error.to_string()))?;
    let method = method(&extract, name)?;
    Ok((i64::from(method.start_byte), i64::from(method.end_byte)))
}

/// A store over the fixture, indexed once.
fn indexed(label: &str) -> Result<crate::Store, Box<dyn Error>> {
    let db = TempDb::new(label);
    assert_outside_workspace(db.path());
    let mut store = crate::Store::open(db.path())?;
    let language = RustLanguage::new()?;
    store.put_source("src/lib.rs", SOURCE, 0, &language)?;
    Ok(store)
}

/// The stored span of one symbol, read through `symbol_detail`.
fn detail_span(store: &crate::Store, name: &str) -> Result<(Option<i64>, Option<i64>), io::Error> {
    let id = store
        .symbols_matching(name)
        .map_err(|error| io::Error::other(error.to_string()))?
        .first()
        .map(|hit| hit.id)
        .ok_or_else(|| io::Error::other(format!("no symbol {name}")))?;
    let detail = store
        .symbol_detail(id)
        .map_err(|error| io::Error::other(error.to_string()))?
        .ok_or_else(|| io::Error::other(format!("no detail {name}")))?;
    Ok((detail.start_byte, detail.end_byte))
}

#[test]
fn both_insert_sites_store_the_span_and_detail_reads_it() -> Probe {
    let store = indexed("spans")?;
    let item = item_span("item_here")?;
    let stored = detail_span(&store, "item_here")?;
    ensure(
        || stored == (Some(item.0), Some(item.1)),
        || "the item insert site".to_owned(),
    )?;
    let method = method_span("method_here")?;
    let stored = detail_span(&store, "method_here")?;
    ensure(
        || stored == (Some(method.0), Some(method.1)),
        || "the method insert site".to_owned(),
    )?;
    ensure(
        || item.0 < item.1,
        || format!("the item span is empty: {item:?}"),
    )?;
    ensure(
        || method.0 < method.1,
        || format!("the method span is empty: {method:?}"),
    )?;
    Ok(())
}

/// The item's stored span slices the item's own text, so the two insert
/// sites agree with the source and not just with each other.
#[test]
fn the_stored_item_span_is_the_item_text() -> Probe {
    let store = indexed("spans-text")?;
    let (start, end) = detail_span(&store, "item_here")?;
    let start = usize::try_from(start.ok_or_else(|| io::Error::other("no start"))?)?;
    let end = usize::try_from(end.ok_or_else(|| io::Error::other("no end"))?)?;
    let text = SOURCE
        .get(start..end)
        .ok_or_else(|| io::Error::other(format!("span {start}..{end} is not the source")))?;
    ensure(
        || text.starts_with("pub fn item_here"),
        || format!("{text:?}"),
    )?;
    ensure(|| text.ends_with('}'), || format!("{text:?}"))?;
    Ok(())
}

/// A read of the same file through `read_items` carries the span too.
#[test]
fn read_items_carries_the_span() -> Probe {
    let store = indexed("spans-read")?;
    let items = store.read_items("src/lib.rs")?;
    let item = items
        .iter()
        .find(|item| item.name == "item_here")
        .ok_or_else(|| io::Error::other("no stored item_here"))?;
    let stored = (i64::from(item.start_byte), i64::from(item.end_byte));
    ensure(
        || stored == item_span("item_here").unwrap_or((i64::MIN, i64::MIN)),
        || format!("{item:?}"),
    )?;
    Ok(())
}
