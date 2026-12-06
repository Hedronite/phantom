//! `fract facts`: SQL-capped structural facts (SPEC-w19 G3a).

use std::path::{Component, Path, PathBuf};

use phantom_fractal_lang::{DOC_SUMMARY_CHARS, SIGNATURE_CHARS};
use phantom_fractal_proto::{ErrorKind, LimitNote};
use phantom_fractal_store::{
    FactsCallRow, FactsFilter, FactsImportEdgeRow, FactsImportRow, FactsItemRow,
    FactsSummaryCounts, Store, StoreError,
};
use serde::Serialize;

use super::budget::{Shed, Tokens, drop_last};
use super::find::visibility_text;
use super::{Failure, Reply, answer_limited, canonical_repo, open_index};

pub(crate) const FACTS_LIMIT_DEFAULT: u64 = 200;
pub(crate) const FACTS_LIMIT_MIN: u64 = 1;
pub(crate) const FACTS_LIMIT_CAP: u64 = 1000;

const TS_PREFIX_CHARS: usize = 240;

/// Which fact stream to return.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FactsKind {
    Summary,
    Items,
    Imports,
    Calls,
    ImportEdges,
}

impl FactsKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Summary => "summary",
            Self::Items => "items",
            Self::Imports => "imports",
            Self::Calls => "calls",
            Self::ImportEdges => "import-edges",
        }
    }
}

/// Parsed CLI request.
pub(crate) struct FactsRequest {
    pub(crate) kind: FactsKind,
    pub(crate) lang: Option<String>,
    pub(crate) path_prefix: Option<String>,
    pub(crate) visibility: Vec<String>,
    pub(crate) repo: PathBuf,
    pub(crate) limit: Option<u64>,
    pub(crate) max_tokens: Option<u64>,
}

#[derive(Clone)]
struct FactsLimit {
    asked: u64,
    used: u64,
}

impl FactsLimit {
    fn new(asked: Option<u64>) -> Result<Self, Failure> {
        let asked = asked.unwrap_or(FACTS_LIMIT_DEFAULT);
        if asked < FACTS_LIMIT_MIN {
            return Err(Failure::new(
                ErrorKind::Usage,
                format!("limit must be at least {FACTS_LIMIT_MIN}"),
            ));
        }
        Ok(Self {
            asked,
            used: asked.min(FACTS_LIMIT_CAP),
        })
    }

    fn fetch(&self) -> u64 {
        self.used.saturating_add(1)
    }

    fn note(&self) -> Option<LimitNote> {
        (self.asked > FACTS_LIMIT_CAP).then_some(LimitNote {
            asked: self.asked,
            used: self.used,
        })
    }
}

#[derive(Clone, Serialize)]
pub(crate) struct FactsResult {
    kind: &'static str,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
    absence_not_proved: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    counts: Option<SummaryOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    items: Option<Vec<ItemOut>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    imports: Option<Vec<ImportOut>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    calls: Option<Vec<CallOut>>,
    #[serde(skip_serializing_if = "Option::is_none", rename = "import_edges")]
    import_edges: Option<Vec<ImportEdgeOut>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tokens: Option<Tokens>,
}

#[derive(Clone, Serialize)]
struct SummaryOut {
    items: u64,
    imports: u64,
    calls: u64,
    #[serde(rename = "import_edges")]
    import_edges: u64,
}

#[derive(Clone, Serialize)]
struct ItemOut {
    id: i64,
    kind: String,
    name: String,
    path: String,
    line: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    visibility: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    doc_summary: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature_truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    doc_summary_truncated: Option<bool>,
}

#[derive(Clone, Serialize)]
struct ImportOut {
    id: i64,
    path: String,
    line: Option<i64>,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    alias: Option<String>,
    glob: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    visibility: Option<String>,
    scope: String,
}

#[derive(Clone, Serialize)]
struct CallOut {
    id: i64,
    src_id: i64,
    dst_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line: Option<i64>,
    confidence: f64,
    reason: String,
    #[serde(skip_serializing_if = "call_src_placed")]
    src_unplaced: bool,
}

#[derive(Clone, Serialize)]
struct ImportEdgeOut {
    id: i64,
    src_kind: String,
    src_id: i64,
    dst_kind: String,
    dst_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    confidence: f64,
    reason: String,
}

impl Shed for FactsResult {
    fn sheddable(&self) -> usize {
        self.items.as_ref().map_or(0, Vec::len)
            + self.imports.as_ref().map_or(0, Vec::len)
            + self.calls.as_ref().map_or(0, Vec::len)
            + self.import_edges.as_ref().map_or(0, Vec::len)
    }

    fn shed(&mut self, mut count: usize) {
        let mut dropped = false;
        if let Some(list) = self.items.as_mut() {
            let before = list.len();
            drop_last(list, &mut count);
            dropped |= list.len() < before;
        }
        if let Some(list) = self.imports.as_mut() {
            let before = list.len();
            drop_last(list, &mut count);
            dropped |= list.len() < before;
        }
        if let Some(list) = self.calls.as_mut() {
            let before = list.len();
            drop_last(list, &mut count);
            dropped |= list.len() < before;
        }
        if let Some(list) = self.import_edges.as_mut() {
            let before = list.len();
            drop_last(list, &mut count);
            dropped |= list.len() < before;
        }
        if dropped {
            self.truncated = Some(true);
        }
    }

    fn set_tokens(&mut self, tokens: Tokens) {
        self.tokens = Some(tokens);
    }
}

fn validate_path_prefix(prefix: &str) -> Result<(), Failure> {
    if prefix.is_empty() {
        return Ok(());
    }
    if prefix.starts_with('/') {
        return Err(Failure::new(
            ErrorKind::Usage,
            "facts --path must be a relative path prefix, not an absolute path",
        ));
    }
    for component in Path::new(prefix).components() {
        match component {
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(Failure::new(
                    ErrorKind::Usage,
                    "facts --path must not contain .. or an absolute prefix",
                ));
            }
            Component::CurDir | Component::Normal(_) => {}
        }
    }
    Ok(())
}

fn parse_lang(text: &str) -> Result<String, Failure> {
    match text {
        "rust" | "go" | "ts" => Ok(text.to_owned()),
        other => Err(Failure::new(
            ErrorKind::Usage,
            format!("facts --lang must be rust, go, or ts, not {other}"),
        )),
    }
}

fn visibility_stored(cli: &str) -> Result<String, Failure> {
    match cli {
        "pub" | "public" => Ok("public".to_owned()),
        "pub(crate)" | "crate" => Ok("crate".to_owned()),
        "private" => Ok("private".to_owned()),
        other if other.starts_with("restricted:") => Ok(other.to_owned()),
        other => Err(Failure::new(
            ErrorKind::Usage,
            format!("facts --visibility: unknown restriction {other}"),
        )),
    }
}

fn absence_for_items(source_skipped: Option<u64>, build_excluded: Option<u64>) -> bool {
    source_skipped.map(|n| n > 0).unwrap_or(true)
        || build_excluded.map(|n| n > 0).unwrap_or(false)
}

fn capped_text(text: &str, max: usize) -> (String, bool) {
    if text.chars().count() <= max {
        return (text.to_owned(), false);
    }
    let cut: String = text.chars().take(max.saturating_sub(1)).collect();
    (format!("{cut}…"), true)
}

fn item_out(row: FactsItemRow) -> Result<ItemOut, Failure> {
    let line = row
        .line
        .and_then(|line| u32::try_from(line).ok())
        .ok_or(StoreError::UnreadableStamp)?;
    if row.lang == "ts" {
        let (text_prefix, signature_truncated) = match row.signature.as_deref() {
            Some(sig) => capped_text(sig, TS_PREFIX_CHARS),
            None => (String::new(), false),
        };
        return Ok(ItemOut {
            id: row.id,
            kind: row.kind,
            name: row.name,
            path: row.path,
            line,
            visibility: None,
            signature: None,
            text_prefix: (!text_prefix.is_empty()).then_some(text_prefix),
            doc_summary: None,
            signature_truncated: signature_truncated.then_some(true),
            doc_summary_truncated: None,
        });
    }
    let (signature, signature_truncated) = row
        .signature
        .as_deref()
        .map(|sig| capped_text(sig, SIGNATURE_CHARS))
        .unwrap_or_default();
    let (doc_summary, doc_summary_truncated) = row
        .doc_summary
        .as_deref()
        .map(|doc| capped_text(doc, DOC_SUMMARY_CHARS))
        .unwrap_or_default();
    Ok(ItemOut {
        id: row.id,
        kind: row.kind,
        name: row.name,
        path: row.path,
        line,
        visibility: Some(visibility_text(&row.visibility)),
        signature: (!signature.is_empty()).then_some(signature),
        text_prefix: None,
        doc_summary: (!doc_summary.is_empty()).then_some(doc_summary),
        signature_truncated: signature_truncated.then_some(true),
        doc_summary_truncated: doc_summary_truncated.then_some(true),
    })
}

fn import_out(row: FactsImportRow) -> ImportOut {
    let visibility = if row.lang == "ts" {
        None
    } else {
        Some(visibility_text(&row.visibility))
    };
    ImportOut {
        id: row.id,
        path: row.path,
        line: row.line,
        text: row.text,
        alias: row.alias,
        glob: row.glob,
        visibility,
        scope: row.scope,
    }
}

fn call_out(row: FactsCallRow) -> CallOut {
    CallOut {
        id: row.id,
        src_id: row.src_id,
        dst_id: row.dst_id,
        path: row.path,
        line: row.line,
        confidence: row.confidence,
        reason: row.reason,
        src_unplaced: row.src_id == 0,
    }
}

fn import_edge_out(row: FactsImportEdgeRow) -> ImportEdgeOut {
    ImportEdgeOut {
        id: row.id,
        src_kind: row.src_kind,
        src_id: row.src_id,
        dst_kind: row.dst_kind,
        dst_id: row.dst_id,
        path: row.path,
        confidence: row.confidence,
        reason: row.reason,
    }
}

fn store_filter(request: &FactsRequest) -> Result<FactsFilter, Failure> {
    if request.lang.as_deref() == Some("ts") && !request.visibility.is_empty() {
        return Err(Failure::new(
            ErrorKind::Usage,
            "facts --visibility cannot be used with --lang ts",
        ));
    }
    if let Some(prefix) = request.path_prefix.as_deref() {
        validate_path_prefix(prefix)?;
    }
    let lang = match request.lang.as_deref() {
        None => None,
        Some(text) => Some(parse_lang(text)?),
    };
    let visibility = if request.visibility.is_empty() {
        None
    } else {
        Some(
            request
                .visibility
                .iter()
                .map(|text| visibility_stored(text))
                .collect::<Result<Vec<_>, _>>()?,
        )
    };
    Ok(FactsFilter {
        lang,
        path_prefix: request.path_prefix.clone(),
        visibility,
    })
}

fn provenance(store: &Store) -> Result<(Option<u64>, Option<u64>), StoreError> {
    Ok((store.source_skipped()?, store.build_excluded_count()?))
}

fn base_result(
    kind: FactsKind,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
) -> FactsResult {
    let absence_not_proved = match kind {
        FactsKind::Calls | FactsKind::ImportEdges => true,
        FactsKind::Summary | FactsKind::Items | FactsKind::Imports => {
            absence_for_items(source_skipped, build_excluded)
        }
    };
    FactsResult {
        kind: kind.as_str(),
        source_skipped,
        build_excluded,
        absence_not_proved,
        counts: None,
        items: None,
        imports: None,
        calls: None,
        import_edges: None,
        truncated: None,
        tokens: None,
    }
}

fn call_src_placed(flag: &bool) -> bool {
    !flag
}

/// CLI `--kind` spelling.
pub(crate) fn parse_facts_kind(text: &str) -> Result<FactsKind, Failure> {
    match text {
        "summary" => Ok(FactsKind::Summary),
        "items" => Ok(FactsKind::Items),
        "imports" => Ok(FactsKind::Imports),
        "calls" => Ok(FactsKind::Calls),
        "import-edges" => Ok(FactsKind::ImportEdges),
        other => Err(Failure::new(
            ErrorKind::Usage,
            format!(
                "facts --kind must be summary, items, imports, calls, or import-edges, not {other}"
            ),
        )),
    }
}

/// Entry from `main` after argument parsing.
pub(crate) fn dispatch_facts(request: FactsRequest) -> Result<Reply<FactsResult>, Failure> {
    facts(&request)
}

/// Load facts for one indexed tree.
pub(crate) fn facts(request: &FactsRequest) -> Result<Reply<FactsResult>, Failure> {
    let limit = FactsLimit::new(request.limit)?;
    if request.max_tokens == Some(0) {
        return Err(Failure::new(
            ErrorKind::Usage,
            "max-tokens must be at least 1",
        ));
    }
    let filter = store_filter(request)?;
    let repo = canonical_repo(&request.repo)?;
    let store = open_index(&repo)?;
    let (source_skipped, build_excluded) = provenance(&store)?;
    let fetch = limit.fetch();

    let (mut data, sql_truncated) = match request.kind {
        FactsKind::Summary => {
            let counts = store.facts_summary(&filter)?;
            let mut data = base_result(request.kind, source_skipped, build_excluded);
            data.counts = Some(summary_out(counts));
            (data, false)
        }
        FactsKind::Items => {
            let page = store.facts_items(&filter, fetch)?;
            let mut data = base_result(request.kind, source_skipped, build_excluded);
            data.items = Some(
                page.rows
                    .into_iter()
                    .map(item_out)
                    .collect::<Result<Vec<_>, _>>()?,
            );
            (data, page.truncated)
        }
        FactsKind::Imports => {
            let page = store.facts_imports(&filter, fetch)?;
            let mut data = base_result(request.kind, source_skipped, build_excluded);
            data.imports = Some(page.rows.into_iter().map(import_out).collect());
            (data, page.truncated)
        }
        FactsKind::Calls => {
            let page = store.facts_calls(&filter, fetch)?;
            let mut data = base_result(request.kind, source_skipped, build_excluded);
            data.calls = Some(page.rows.into_iter().map(call_out).collect());
            (data, page.truncated)
        }
        FactsKind::ImportEdges => {
            let page = store.facts_import_edges(&filter, fetch)?;
            let mut data = base_result(request.kind, source_skipped, build_excluded);
            data.import_edges = Some(page.rows.into_iter().map(import_edge_out).collect());
            (data, page.truncated)
        }
    };
    if sql_truncated {
        data.truncated = Some(true);
    }
    answer_limited(
        data,
        &store,
        &repo,
        request.max_tokens,
        limit.note(),
    )
}

fn summary_out(counts: FactsSummaryCounts) -> SummaryOut {
    SummaryOut {
        items: counts.items,
        imports: counts.imports,
        calls: counts.calls,
        import_edges: counts.import_edges,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use phantom_fractal_store::FactsCallRow;

    #[test]
    fn absence_rules() {
        assert!(absence_for_items(None, Some(0)));
        assert!(absence_for_items(Some(1), Some(0)));
        assert!(absence_for_items(Some(0), Some(1)));
        assert!(!absence_for_items(Some(0), Some(0)));
        assert!(!absence_for_items(Some(0), None));
    }

    #[test]
    fn call_out_unplaced_only_for_zero() {
        let row = |src_id| FactsCallRow {
            id: 1,
            src_id,
            dst_id: 2,
            path: Some("src/a.rs".to_owned()),
            line: Some(1),
            confidence: 1.0,
            reason: "direct".into(),
        };
        assert!(!call_out(row(4)).src_unplaced);
        assert!(call_out(row(0)).src_unplaced);
    }

    #[test]
    fn call_src_placed_predicate() {
        assert!(!call_src_placed(&true));
        assert!(call_src_placed(&false));
    }

    #[test]
    fn visibility_stored_maps_cli_spelling() {
        assert_eq!(
            visibility_stored("pub").expect("pub"),
            "public"
        );
        assert_eq!(
            visibility_stored("crate").expect("crate"),
            "crate"
        );
        assert!(visibility_stored("not-a-visibility").is_err());
        assert_eq!(
            visibility_stored("restricted:foo").expect("restricted"),
            "restricted:foo"
        );
    }

    #[test]
    fn parse_facts_kind_rejects_unknown() {
        assert!(parse_facts_kind("nope").is_err());
    }
}