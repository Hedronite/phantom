#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]
//! The two symbol insert sites persist an exact byte span, and
//! [`SymbolDetail`] hands it back (SPEC-w22 G1a).
use super::{TempDb, assert_outside_workspace};
use phantom_fractal_lang::Language;
use phantom_fractal_lang_rust::RustLanguage;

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

fn item_span(name: &str) -> (i64, i64) {
    let language = RustLanguage::new().expect("query compiles");
    let extract = language.extract(SOURCE).expect("parse");
    let item = extract
        .items
        .iter()
        .find(|item| item.name == name)
        .unwrap_or_else(|| panic!("no item {name}"));
    (i64::from(item.start_byte), i64::from(item.end_byte))
}

fn method_span(name: &str) -> (i64, i64) {
    let language = RustLanguage::new().expect("query compiles");
    let extract = language.extract(SOURCE).expect("parse");
    let method = extract
        .methods
        .iter()
        .find(|method| method.name == name)
        .unwrap_or_else(|| panic!("no method {name}"));
    (i64::from(method.start_byte), i64::from(method.end_byte))
}

#[test]
fn both_insert_sites_store_the_span_and_detail_reads_it() {
    let db = TempDb::new("spans");
    assert_outside_workspace(db.path());
    let mut store = crate::Store::open(db.path()).expect("open");
    let language = RustLanguage::new().expect("query compiles");
    store
        .put_source("src/lib.rs", SOURCE, 0, &language)
        .expect("put");
    let detail = |name: &str| {
        let id = store
            .symbols_matching(name)
            .expect("match")
            .first()
            .map(|hit| hit.id)
            .unwrap_or_else(|| panic!("no symbol {name}"));
        store
            .symbol_detail(id)
            .expect("detail")
            .unwrap_or_else(|| panic!("no detail {name}"))
    };

    let item = detail("item_here");
    assert_eq!(
        (item.start_byte, item.end_byte),
        (
            Some(item_span("item_here").0),
            Some(item_span("item_here").1)
        ),
        "the item insert site"
    );
    let method = detail("method_here");
    assert_eq!(
        (method.start_byte, method.end_byte),
        (
            Some(method_span("method_here").0),
            Some(method_span("method_here").1)
        ),
        "the method insert site"
    );
    assert!(item.start_byte < item.end_byte, "{item:?}");
    assert!(method.start_byte < method.end_byte, "{method:?}");
    let text = &SOURCE[item.start_byte.unwrap() as usize..item.end_byte.unwrap() as usize];
    assert!(text.starts_with("pub fn item_here"), "{text:?}");
}

/// A read of the same file through `read_items` carries the span too.
#[test]
fn read_items_carries_the_span() {
    let db = TempDb::new("spans-read");
    assert_outside_workspace(db.path());
    let mut store = crate::Store::open(db.path()).expect("open");
    let language = RustLanguage::new().expect("query compiles");
    store
        .put_source("src/lib.rs", SOURCE, 0, &language)
        .expect("put");
    let items = store.read_items("src/lib.rs").expect("read");
    let item = items
        .iter()
        .find(|item| item.name == "item_here")
        .expect("item");
    assert_eq!(
        (i64::from(item.start_byte), i64::from(item.end_byte)),
        item_span("item_here"),
        "{item:?}"
    );
}
