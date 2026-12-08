//! What an edit will do, decided before anything is written (SPEC-w22
//! G2a, probe G2-8).
//!
//! A symbol is resolved to its stored byte span, the span is refused when
//! another symbol in the same file shares it, and the changes are grouped
//! by file and checked for overlap. Only then is the new text built, so a
//! refused plan has touched nothing.

use std::path::Path;

use phantom_fractal_proto::ErrorKind;
use phantom_fractal_store::Store;

use crate::ops::Failure;

use super::write::{self, Source};

/// One symbol an edit resolved, with the span it will replace.
#[derive(Debug)]
pub(crate) struct Resolved {
    /// The stored row id.
    pub(crate) id: i64,
    /// The symbol's name, for the reply.
    pub(crate) name: String,
    /// The repo-relative path.
    pub(crate) path: String,
    /// The first byte of the span.
    pub(crate) start: usize,
    /// One past the last byte of the span.
    pub(crate) end: usize,
}

/// One change to one file.
#[derive(Debug, Clone)]
pub(crate) struct Change {
    /// The repo-relative path.
    pub(crate) path: String,
    /// The span's first byte.
    pub(crate) start: usize,
    /// One past the span's last byte.
    pub(crate) end: usize,
    /// What replaces the span, already in the file's line ending.
    pub(crate) insert: String,
}

/// One file an edit will write, with its bytes.
#[derive(Debug)]
pub(crate) struct Planned {
    /// The repo-relative path the index knows.
    pub(crate) rel_path: String,
    /// The file as it stands, with the guards already run.
    pub(crate) source: Source,
    /// The bytes the file will hold.
    pub(crate) after: Vec<u8>,
    /// The changes this file receives, ascending by start.
    pub(crate) changes: Vec<Change>,
}

/// Resolves `symbol` to the one row it names, or refuses.
pub(crate) fn resolve(store: &Store, symbol: &str) -> Result<Resolved, Failure> {
    let matches = store.symbols_matching(symbol)?;
    let Some(first) = matches.first() else {
        return Err(Failure::new(
            ErrorKind::NotFound,
            format!("no symbol {symbol}"),
        ));
    };
    if matches.len() > 1 {
        return Err(Failure::new(
            ErrorKind::Ambiguous,
            format!("{symbol} matched {} symbols", matches.len()),
        ));
    }
    span_of(store, first.id)
}

/// The byte span of the row `id`, or a refusal naming why it cannot be
/// edited.
fn span_of(store: &Store, id: i64) -> Result<Resolved, Failure> {
    let detail = store
        .symbol_detail(id)?
        .ok_or_else(|| Failure::new(ErrorKind::NotFound, "no such symbol"))?;
    let (Some(start), Some(end)) = (detail.start_byte, detail.end_byte) else {
        return Err(Failure::new(
            ErrorKind::Usage,
            format!("{} has no byte span; reindex first", detail.name),
        ));
    };
    Ok(Resolved {
        id,
        name: detail.name,
        path: detail.path,
        start: usize::try_from(start).unwrap_or(usize::MAX),
        end: usize::try_from(end).unwrap_or(usize::MAX),
    })
}

/// Refuses a span two symbols share, which `replace` and `delete` cannot
/// tell apart: rewriting one would rewrite both.
pub(crate) fn first_clash(store: &Store, resolved: &Resolved) -> Result<Option<Failure>, Failure> {
    for row in store.symbol_spans()? {
        if let Some(failure) = clash(store, resolved, row.id, &row.path, &row.name)? {
            return Ok(Some(failure));
        }
    }
    Ok(None)
}

/// The refusal `row` causes, when it is another symbol in the same file
/// holding the same span.
fn clash(
    store: &Store,
    resolved: &Resolved,
    id: i64,
    path: &str,
    name: &str,
) -> Result<Option<Failure>, Failure> {
    if id == resolved.id || path != resolved.path {
        return Ok(None);
    }
    if shares_span(store, resolved, id)? {
        return Ok(Some(shared_span(resolved, name)));
    }
    Ok(None)
}

/// True when symbol `id` holds exactly the span `resolved` holds.
fn shares_span(store: &Store, resolved: &Resolved, id: i64) -> Result<bool, Failure> {
    let Some(other) = store.symbol_detail(id)? else {
        return Ok(false);
    };
    let start = i64::try_from(resolved.start).ok();
    let end = i64::try_from(resolved.end).ok();
    Ok(other.start_byte == start && other.end_byte == end)
}

/// The `ambiguous_span` refusal two symbols sharing a span answer.
fn shared_span(resolved: &Resolved, other: &str) -> Failure {
    Failure::new(
        ErrorKind::Ambiguous,
        format!(
            "ambiguous_span: {} and {} share one span; name one by hand",
            resolved.name, other
        ),
    )
}

/// The body a `replace` or `insert-after` writes, from `--body` or
/// `--body-file`.
pub(crate) fn body_of(inline: Option<&str>, file: Option<&Path>) -> Result<String, Failure> {
    match (inline, file) {
        (Some(text), None) => Ok(text.to_owned()),
        (None, Some(path)) => std::fs::read_to_string(path)
            .map_err(|_| Failure::new(ErrorKind::Usage, "the body file could not be read")),
        _ => Err(Failure::new(
            ErrorKind::Usage,
            "give exactly one of --body and --body-file",
        )),
    }
}

/// Plans one file: reads it, checks its digest, applies its changes, and
/// answers the bytes it will hold.
/// Whether a plan refuses a file whose bytes moved since the index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Freshness {
    /// Refuse the file; every write takes this.
    Require,
    /// Splice the changes anyway; a preview writes nothing, so the caller
    /// names the staleness as a completeness reason instead.
    Tolerate,
}

pub(crate) fn plan_file(
    root: &Path,
    store: &Store,
    path: &str,
    changes: &[Change],
) -> Result<Planned, Failure> {
    plan_file_with(root, store, path, changes, Freshness::Require)
}

/// The per-file plan for a preview: it splices the changes but does not
/// refuse a file whose bytes moved since the index, because nothing here
/// writes.
pub(crate) fn plan_file_preview(
    root: &Path,
    store: &Store,
    path: &str,
    changes: &[Change],
) -> Result<Planned, Failure> {
    plan_file_with(root, store, path, changes, Freshness::Tolerate)
}

/// The per-file plan, refusing a changed file when `freshness` requires it.
fn plan_file_with(
    root: &Path,
    store: &Store,
    path: &str,
    changes: &[Change],
    freshness: Freshness,
) -> Result<Planned, Failure> {
    let source = write::read_source(root, path)?;
    if freshness == Freshness::Require {
        verify_stored(store, path, &source)?;
    }
    let mut ordered: Vec<&Change> = changes.iter().collect();
    ordered.sort_by_key(|change| change.start);
    refuse_overlap(path, &ordered)?;
    let after = splice(&source.bytes, &ordered)?;
    Ok(Planned {
        rel_path: path.to_owned(),
        source,
        after,
        changes: ordered.into_iter().cloned().collect(),
    })
}

/// Refuses a file whose bytes are not the bytes the index stored. A
/// freshness probe compares time and size, which a same-size rewrite at
/// the same timestamp (or a post-index hardlink) does not move, so the
/// digest is compared here as well.
fn verify_stored(store: &Store, path: &str, source: &Source) -> Result<(), Failure> {
    let stored = store.stored_blake3(path)?;
    if stored.as_deref() == Some(blake3::hash(&source.bytes).as_bytes().as_slice()) {
        return Ok(());
    }
    Err(Failure::new(
        ErrorKind::Usage,
        format!("{path} changed since the index; reindex first"),
    ))
}

/// Refuses two changes whose spans overlap, which cannot both apply.
fn refuse_overlap(path: &str, ordered: &[&Change]) -> Result<(), Failure> {
    let mut reach = 0;
    for change in ordered {
        if change.start < reach {
            return Err(Failure::new(
                ErrorKind::Usage,
                format!("two edits overlap in {path}"),
            ));
        }
        reach = change.end;
    }
    Ok(())
}

/// The file's bytes with every change spliced in, ascending.
fn splice(bytes: &[u8], ordered: &[&Change]) -> Result<Vec<u8>, Failure> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut cursor = 0;
    for change in ordered {
        let before = bytes.get(cursor..change.start).ok_or_else(out_of_range)?;
        out.extend_from_slice(before);
        out.extend_from_slice(change.insert.as_bytes());
        cursor = change.end;
    }
    out.extend_from_slice(bytes.get(cursor..).unwrap_or_default());
    Ok(out)
}

/// The refusal a span that is not a byte range gets.
fn out_of_range() -> Failure {
    Failure::new(ErrorKind::Usage, "the span is not a byte range of its file")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// A body comes from `--body`, from a file, or from neither.
    #[test]
    fn a_body_has_exactly_one_source() {
        assert_eq!(body_of(Some("x"), None).ok().as_deref(), Some("x"));
        let path = std::env::temp_dir().join(format!("phantom-body-{}", std::process::id()));
        fs::write(&path, "from a file").expect("write");
        assert_eq!(
            body_of(None, Some(&path)).ok().as_deref(),
            Some("from a file")
        );
        assert!(body_of(None, None).is_err(), "neither is a refusal");
        assert!(
            body_of(Some("x"), Some(&path)).is_err(),
            "both is a refusal"
        );
        fs::remove_file(&path).ok();
    }

    /// Two changes that overlap are refused, and two that only touch are
    /// not.
    #[test]
    fn overlapping_changes_are_refused() {
        let first = Change {
            path: "a.rs".to_owned(),
            start: 0,
            end: 4,
            insert: String::new(),
        };
        let second = Change {
            path: "a.rs".to_owned(),
            start: 3,
            end: 8,
            insert: String::new(),
        };
        assert!(refuse_overlap("a.rs", &[&first, &second]).is_err());
        let third = Change {
            path: "a.rs".to_owned(),
            start: 4,
            end: 8,
            insert: String::new(),
        };
        assert!(refuse_overlap("a.rs", &[&first, &third]).is_ok());
    }
}

#[cfg(test)]
mod span_rules {
    use super::*;
    use phantom_fractal_lang_rust::RustLanguage;
    use std::fs;

    /// Two matches is `ambiguous`, one is resolved, none is `not_found`.
    #[test]
    fn a_lookup_answers_one_or_refuses() {
        let path = std::env::temp_dir().join(format!("phantom-plan-{}.db", std::process::id()));
        fs::remove_file(&path).ok();
        let store = Store::open(&path).expect("store");
        let missing = resolve(&store, "nothing");
        assert!(missing.is_err(), "an empty store resolves nothing");
        let empty = first_clash(
            &store,
            &Resolved {
                id: 1,
                name: "one".to_owned(),
                path: "src/a.rs".to_owned(),
                start: 0,
                end: 4,
            },
        )
        .ok()
        .expect("scan");
        assert!(empty.is_none(), "an empty store has no clash");
        fs::remove_file(&path).ok();
    }

    /// A store over one file with two functions, and the first item's span.
    fn two_spans(root: &std::path::Path) -> (Store, usize, usize) {
        let store = Store::open(&root.join("graph.db")).expect("store");
        let language = RustLanguage::new().expect("grammar");
        let mut store = store;
        let source = "pub fn one() -> u8 {\n    1\n}\n\npub fn two() -> u8 {\n    2\n}\n";
        store
            .put_source("src/a.rs", source, 0, &language)
            .expect("put");
        let rows = store.symbol_spans().expect("spans");
        let first = rows.first().cloned().expect("one row");
        let detail = store
            .symbol_detail(first.id)
            .ok()
            .flatten()
            .expect("detail");
        let start = usize::try_from(detail.start_byte.unwrap_or(0)).unwrap_or(0);
        let end = usize::try_from(detail.end_byte.unwrap_or(0)).unwrap_or(0);
        (store, start, end)
    }

    /// Two definitions of one name are `ambiguous`, never the first one
    /// silently.
    #[test]
    fn two_definitions_of_one_name_are_ambiguous() {
        let root = std::env::temp_dir().join(format!("phantom-plan-dup-{}", std::process::id()));
        fs::create_dir_all(&root).ok();
        let language = RustLanguage::new().expect("grammar");
        let mut store = Store::open(&root.join("graph.db")).expect("store");
        for path in ["src/a.rs", "src/b.rs"] {
            store
                .put_source(path, "pub fn dup() -> u8 {\n    1\n}\n", 0, &language)
                .expect("put");
        }
        let resolved = resolve(&store, "dup");
        assert!(resolved.is_err(), "two rows are not one answer");
        fs::remove_dir_all(&root).ok();
    }

    /// A span matches only when both ends match, so a neighbour that starts
    /// where it does but ends earlier is not a clash.
    #[test]
    fn a_shared_span_needs_both_ends() {
        let root = std::env::temp_dir().join(format!("phantom-plan-spans-{}", std::process::id()));
        fs::create_dir_all(&root).ok();
        let (store, start, end) = two_spans(&root);
        let probe = |finish: usize| Resolved {
            id: -1,
            name: "probe".to_owned(),
            path: "src/a.rs".to_owned(),
            start,
            end: finish,
        };
        assert!(
            first_clash(&store, &probe(end)).ok().flatten().is_some(),
            "the same span clashes"
        );
        assert!(
            first_clash(&store, &probe(end.saturating_sub(1)))
                .ok()
                .flatten()
                .is_none(),
            "one end is not enough"
        );
        fs::remove_dir_all(&root).ok();
    }
}
