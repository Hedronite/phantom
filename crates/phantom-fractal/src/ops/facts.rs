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

fn facts_list_len<T>(list: &Option<Vec<T>>) -> usize {
    list.as_ref().map_or(0, Vec::len)
}

fn facts_sheddable_count(result: &FactsResult) -> usize {
    [
        facts_list_len(&result.items),
        facts_list_len(&result.imports),
        facts_list_len(&result.calls),
        facts_list_len(&result.import_edges),
    ]
    .iter()
    .sum()
}

fn facts_shed_list<T>(list: &mut Vec<T>, count: &mut usize) -> bool {
    let before = list.len();
    drop_last(list, count);
    list.len() < before
}

fn facts_shed_option<T>(items: &mut Option<Vec<T>>, count: &mut usize) -> bool {
    items
        .as_mut()
        .is_some_and(|list| facts_shed_list(list, count))
}

fn facts_mark_truncated(truncated: &mut Option<bool>, dropped: bool) {
    if dropped {
        *truncated = Some(true);
    }
}

fn facts_shed_rows(result: &mut FactsResult, mut count: usize) {
    facts_mark_truncated(
        &mut result.truncated,
        facts_shed_option(&mut result.items, &mut count),
    );
    facts_mark_truncated(
        &mut result.truncated,
        facts_shed_option(&mut result.imports, &mut count),
    );
    facts_mark_truncated(
        &mut result.truncated,
        facts_shed_option(&mut result.calls, &mut count),
    );
    facts_mark_truncated(
        &mut result.truncated,
        facts_shed_option(&mut result.import_edges, &mut count),
    );
}

impl Shed for FactsResult {
    fn sheddable(&self) -> usize {
        facts_sheddable_count(self)
    }

    fn shed(&mut self, count: usize) {
        facts_shed_rows(self, count);
    }

    fn set_tokens(&mut self, tokens: Tokens) {
        self.tokens = Some(tokens);
    }
}

fn path_prefix_component_allowed(component: Component<'_>) -> bool {
    !matches!(
        component,
        Component::ParentDir | Component::RootDir | Component::Prefix(_)
    )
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
    if Path::new(prefix)
        .components()
        .all(path_prefix_component_allowed)
    {
        return Ok(());
    }
    Err(Failure::new(
        ErrorKind::Usage,
        "facts --path must not contain .. or an absolute prefix",
    ))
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
    source_skipped.map(|n| n > 0).unwrap_or(true) || build_excluded.map(|n| n > 0).unwrap_or(false)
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

fn facts_reject_ts_visibility(lang: Option<&str>, visibility: &[String]) -> Result<(), Failure> {
    if lang == Some("ts") && !visibility.is_empty() {
        return Err(Failure::new(
            ErrorKind::Usage,
            "facts --visibility cannot be used with --lang ts",
        ));
    }
    Ok(())
}

fn facts_filter_lang(raw: Option<&str>) -> Result<Option<String>, Failure> {
    raw.map(parse_lang).transpose()
}

fn facts_filter_visibility(raw: &[String]) -> Result<Option<Vec<String>>, Failure> {
    if raw.is_empty() {
        return Ok(None);
    }
    raw.iter()
        .map(|text| visibility_stored(text))
        .collect::<Result<Vec<_>, _>>()
        .map(Some)
}

fn store_filter(request: &FactsRequest) -> Result<FactsFilter, Failure> {
    facts_reject_ts_visibility(request.lang.as_deref(), &request.visibility)?;
    if let Some(prefix) = request.path_prefix.as_deref() {
        validate_path_prefix(prefix)?;
    }
    Ok(FactsFilter {
        lang: facts_filter_lang(request.lang.as_deref())?,
        path_prefix: request.path_prefix.clone(),
        visibility: facts_filter_visibility(&request.visibility)?,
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

const FACTS_KINDS: [(&str, FactsKind); 5] = [
    ("summary", FactsKind::Summary),
    ("items", FactsKind::Items),
    ("imports", FactsKind::Imports),
    ("calls", FactsKind::Calls),
    ("import-edges", FactsKind::ImportEdges),
];

/// CLI `--kind` spelling.
pub(crate) fn parse_facts_kind(text: &str) -> Result<FactsKind, Failure> {
    FACTS_KINDS
        .iter()
        .find(|(name, _)| *name == text)
        .map(|(_, kind)| *kind)
        .ok_or_else(|| {
            Failure::new(
                ErrorKind::Usage,
                format!(
                    "facts --kind must be summary, items, imports, calls, or import-edges, not {text}"
                ),
            )
        })
}

/// Entry from `main` after argument parsing.
pub(crate) fn dispatch_facts(request: FactsRequest) -> Result<Reply<FactsResult>, Failure> {
    facts(&request)
}

struct FactsSession {
    limit: FactsLimit,
    filter: FactsFilter,
    store: Store,
    repo: PathBuf,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
}

fn facts_open_store(
    request: &FactsRequest,
) -> Result<(Store, PathBuf, Option<u64>, Option<u64>), Failure> {
    let repo = canonical_repo(&request.repo)?;
    let store = open_index(&repo)?;
    let counts = provenance(&store)?;
    Ok((store, repo, counts.0, counts.1))
}

fn facts_session(request: &FactsRequest) -> Result<FactsSession, Failure> {
    facts_check_max_tokens(request.max_tokens)?;
    let limit = FactsLimit::new(request.limit)?;
    let filter = store_filter(request)?;
    let (store, repo, source_skipped, build_excluded) = facts_open_store(request)?;
    Ok(FactsSession {
        limit,
        filter,
        store,
        repo,
        source_skipped,
        build_excluded,
    })
}

fn facts_answer(
    session: &FactsSession,
    request: &FactsRequest,
) -> Result<Reply<FactsResult>, Failure> {
    let fetch = session.limit.fetch();
    let (mut data, sql_truncated) = facts_load(
        &session.store,
        request.kind,
        &session.filter,
        fetch,
        session.source_skipped,
        session.build_excluded,
    )?;
    facts_apply_sql_truncated(&mut data, sql_truncated);
    answer_limited(
        data,
        &session.store,
        &session.repo,
        request.max_tokens,
        session.limit.note(),
    )
}

fn facts_check_max_tokens(max_tokens: Option<u64>) -> Result<(), Failure> {
    if max_tokens == Some(0) {
        return Err(Failure::new(
            ErrorKind::Usage,
            "max-tokens must be at least 1",
        ));
    }
    Ok(())
}

fn facts_apply_sql_truncated(data: &mut FactsResult, sql_truncated: bool) {
    if sql_truncated {
        data.truncated = Some(true);
    }
}

fn facts_load_summary(
    store: &Store,
    filter: &FactsFilter,
    kind: FactsKind,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
) -> Result<(FactsResult, bool), Failure> {
    let counts = store.facts_summary(filter)?;
    let mut data = base_result(kind, source_skipped, build_excluded);
    data.counts = Some(summary_out(counts));
    Ok((data, false))
}

fn facts_load_items(
    store: &Store,
    filter: &FactsFilter,
    fetch: u64,
    kind: FactsKind,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
) -> Result<(FactsResult, bool), Failure> {
    let page = store.facts_items(filter, fetch)?;
    let mut data = base_result(kind, source_skipped, build_excluded);
    data.items = Some(
        page.rows
            .into_iter()
            .map(item_out)
            .collect::<Result<Vec<_>, _>>()?,
    );
    Ok((data, page.truncated))
}

fn facts_load_imports(
    store: &Store,
    filter: &FactsFilter,
    fetch: u64,
    kind: FactsKind,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
) -> Result<(FactsResult, bool), Failure> {
    let page = store.facts_imports(filter, fetch)?;
    let mut data = base_result(kind, source_skipped, build_excluded);
    data.imports = Some(page.rows.into_iter().map(import_out).collect());
    Ok((data, page.truncated))
}

fn facts_load_calls(
    store: &Store,
    filter: &FactsFilter,
    fetch: u64,
    kind: FactsKind,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
) -> Result<(FactsResult, bool), Failure> {
    let page = store.facts_calls(filter, fetch)?;
    let mut data = base_result(kind, source_skipped, build_excluded);
    data.calls = Some(page.rows.into_iter().map(call_out).collect());
    Ok((data, page.truncated))
}

fn facts_load_import_edges(
    store: &Store,
    filter: &FactsFilter,
    fetch: u64,
    kind: FactsKind,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
) -> Result<(FactsResult, bool), Failure> {
    let page = store.facts_import_edges(filter, fetch)?;
    let mut data = base_result(kind, source_skipped, build_excluded);
    data.import_edges = Some(page.rows.into_iter().map(import_edge_out).collect());
    Ok((data, page.truncated))
}

fn facts_load_summary_kind(
    store: &Store,
    filter: &FactsFilter,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
) -> Result<(FactsResult, bool), Failure> {
    facts_load_summary(
        store,
        filter,
        FactsKind::Summary,
        source_skipped,
        build_excluded,
    )
}

fn facts_load_items_kind(
    store: &Store,
    filter: &FactsFilter,
    fetch: u64,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
) -> Result<(FactsResult, bool), Failure> {
    facts_load_items(
        store,
        filter,
        fetch,
        FactsKind::Items,
        source_skipped,
        build_excluded,
    )
}

fn facts_load_imports_kind(
    store: &Store,
    filter: &FactsFilter,
    fetch: u64,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
) -> Result<(FactsResult, bool), Failure> {
    facts_load_imports(
        store,
        filter,
        fetch,
        FactsKind::Imports,
        source_skipped,
        build_excluded,
    )
}

fn facts_load_calls_kind(
    store: &Store,
    filter: &FactsFilter,
    fetch: u64,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
) -> Result<(FactsResult, bool), Failure> {
    facts_load_calls(
        store,
        filter,
        fetch,
        FactsKind::Calls,
        source_skipped,
        build_excluded,
    )
}

fn facts_load_import_edges_kind(
    store: &Store,
    filter: &FactsFilter,
    fetch: u64,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
) -> Result<(FactsResult, bool), Failure> {
    facts_load_import_edges(
        store,
        filter,
        fetch,
        FactsKind::ImportEdges,
        source_skipped,
        build_excluded,
    )
}

fn facts_load(
    store: &Store,
    kind: FactsKind,
    filter: &FactsFilter,
    fetch: u64,
    source_skipped: Option<u64>,
    build_excluded: Option<u64>,
) -> Result<(FactsResult, bool), Failure> {
    match kind {
        FactsKind::Summary => {
            facts_load_summary_kind(store, filter, source_skipped, build_excluded)
        }
        FactsKind::Items => {
            facts_load_items_kind(store, filter, fetch, source_skipped, build_excluded)
        }
        FactsKind::Imports => {
            facts_load_imports_kind(store, filter, fetch, source_skipped, build_excluded)
        }
        FactsKind::Calls => {
            facts_load_calls_kind(store, filter, fetch, source_skipped, build_excluded)
        }
        FactsKind::ImportEdges => {
            facts_load_import_edges_kind(store, filter, fetch, source_skipped, build_excluded)
        }
    }
}

/// Load facts for one indexed tree.
pub(crate) fn facts(request: &FactsRequest) -> Result<Reply<FactsResult>, Failure> {
    facts_answer(&facts_session(request)?, request)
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
    #![expect(
        clippy::expect_used,
        reason = "intentional invariant panics whose expect messages document the reason"
    )]
    use super::*;
    use crate::ops::budget::{Tokens, fit};
    use phantom_fractal_proto::Meta;
    use phantom_fractal_store::FactsCallRow;

    fn sample_item(id: i64) -> ItemOut {
        ItemOut {
            id,
            kind: "function".into(),
            name: format!("sym_{id}"),
            path: format!("src/f{id}.rs"),
            line: 1,
            visibility: Some("public".into()),
            signature: Some(format!("pub fn sym_{id}() {{}}")),
            text_prefix: None,
            doc_summary: None,
            signature_truncated: None,
            doc_summary_truncated: None,
        }
    }

    fn result_with_items(count: usize) -> FactsResult {
        FactsResult {
            kind: "items",
            source_skipped: Some(0),
            build_excluded: Some(0),
            absence_not_proved: false,
            counts: None,
            items: Some((0..count as i64).map(sample_item).collect()),
            imports: None,
            calls: None,
            import_edges: None,
            truncated: None,
            tokens: None,
        }
    }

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
        assert_eq!(visibility_stored("pub").ok().as_deref(), Some("public"));
        assert_eq!(visibility_stored("crate").ok().as_deref(), Some("crate"));
        assert!(visibility_stored("not-a-visibility").is_err());
        assert_eq!(
            visibility_stored("restricted:foo").ok().as_deref(),
            Some("restricted:foo")
        );
    }

    #[test]
    fn parse_facts_kind_rejects_unknown() {
        assert!(parse_facts_kind("nope").is_err());
    }

    #[test]
    fn parse_facts_kind_accepts_sealed_spellings() {
        for (text, expected) in FACTS_KINDS {
            assert_eq!(parse_facts_kind(text).ok(), Some(expected));
        }
    }

    #[test]
    fn facts_limit_note_only_above_cap() {
        let at_cap = FactsLimit::new(Some(1000)).ok().expect("limit");
        assert!(at_cap.note().is_none());
        let over = FactsLimit::new(Some(1001)).ok().expect("limit");
        let note = over.note().expect("note");
        assert_eq!(note.asked, 1001);
        assert_eq!(note.used, 1000);
    }

    #[test]
    fn facts_limit_rejects_zero() {
        assert!(FactsLimit::new(Some(0)).is_err());
    }

    #[test]
    fn validate_path_prefix_cases() {
        assert!(validate_path_prefix("").is_ok());
        assert!(validate_path_prefix("src/lib").is_ok());
        assert!(validate_path_prefix("/etc").is_err());
        assert!(validate_path_prefix("../x").is_err());
    }

    #[test]
    fn facts_check_max_tokens_rejects_zero() {
        assert!(facts_check_max_tokens(Some(0)).is_err());
        assert!(facts_check_max_tokens(Some(1)).is_ok());
        assert!(facts_check_max_tokens(None).is_ok());
    }

    #[test]
    fn facts_sheddable_counts_all_lists() {
        let mut result = result_with_items(2);
        assert_eq!(facts_sheddable_count(&result), 2);
        result.imports = Some(vec![]);
        result.calls = Some(vec![]);
        result.import_edges = Some(vec![]);
        assert_eq!(facts_sheddable_count(&result), 2);
    }

    #[test]
    fn facts_sheddable_adds_item_and_import_lengths() {
        let imp = ImportOut {
            id: 1,
            path: "src/a.rs".into(),
            line: Some(1),
            text: "use x;".into(),
            alias: None,
            glob: false,
            visibility: Some("public".into()),
            scope: "root".into(),
        };
        let result = FactsResult {
            kind: "items",
            source_skipped: Some(0),
            build_excluded: Some(0),
            absence_not_proved: false,
            counts: None,
            items: Some(vec![sample_item(1), sample_item(2)]),
            imports: Some(vec![imp]),
            calls: None,
            import_edges: None,
            truncated: None,
            tokens: None,
        };
        assert_eq!(facts_sheddable_count(&result), 3);
    }

    #[test]
    fn facts_sheddable_sums_each_list_kind() {
        let imp = ImportOut {
            id: 1,
            path: "src/a.rs".into(),
            line: Some(1),
            text: "use x;".into(),
            alias: None,
            glob: false,
            visibility: Some("public".into()),
            scope: "root".into(),
        };
        let result = FactsResult {
            kind: "imports",
            source_skipped: Some(0),
            build_excluded: Some(0),
            absence_not_proved: true,
            counts: None,
            items: None,
            imports: Some(vec![imp.clone(), imp]),
            calls: None,
            import_edges: None,
            truncated: None,
            tokens: None,
        };
        assert_eq!(facts_sheddable_count(&result), 2);
    }

    #[test]
    fn store_filter_maps_lang_and_visibility() {
        let req = FactsRequest {
            kind: FactsKind::Items,
            lang: Some("go".into()),
            path_prefix: None,
            visibility: vec!["pub".into()],
            repo: PathBuf::from("."),
            limit: None,
            max_tokens: None,
        };
        let filter = store_filter(&req).ok().expect("filter");
        assert_eq!(filter.lang.as_deref(), Some("go"));
        assert_eq!(filter.visibility, Some(vec!["public".to_owned()]));
    }

    #[test]
    fn facts_shed_rows_sets_truncated_and_drops_last() {
        let mut result = result_with_items(3);
        facts_shed_rows(&mut result, 1);
        assert_eq!(result.truncated, Some(true));
        assert_eq!(result.items.as_ref().map(Vec::len), Some(2));
    }

    #[test]
    fn facts_shed_rows_can_drop_imports_calls_and_edges() {
        let mut result = FactsResult {
            kind: "calls",
            source_skipped: Some(0),
            build_excluded: Some(0),
            absence_not_proved: true,
            counts: None,
            items: None,
            imports: Some(vec![]),
            calls: Some(vec![call_out(FactsCallRow {
                id: 1,
                src_id: 2,
                dst_id: 3,
                path: None,
                line: None,
                confidence: 1.0,
                reason: "direct".into(),
            })]),
            import_edges: Some(vec![ImportEdgeOut {
                id: 1,
                src_kind: "module".into(),
                src_id: 1,
                dst_kind: "module".into(),
                dst_id: 2,
                path: None,
                confidence: 1.0,
                reason: "direct".into(),
            }]),
            truncated: None,
            tokens: None,
        };
        facts_shed_rows(&mut result, 2);
        assert_eq!(result.truncated, Some(true));
        assert_eq!(result.calls.as_ref().map(Vec::len), Some(0));
        assert_eq!(result.import_edges.as_ref().map(Vec::len), Some(0));
    }

    #[test]
    fn facts_shed_zero_keeps_truncated_unset() {
        let mut result = result_with_items(2);
        facts_shed_rows(&mut result, 0);
        assert!(result.truncated.is_none());
        assert_eq!(result.items.as_ref().map(Vec::len), Some(2));
    }

    #[test]
    fn facts_set_tokens_round_trip() {
        let mut result = result_with_items(1);
        let tokens = Tokens::fixed(50, 40, 2);
        result.set_tokens(tokens);
        let value = serde_json::to_value(&result).expect("json");
        assert_eq!(value["tokens"]["omitted"], 2);
    }

    #[test]
    fn facts_shed_impl_drops_via_trait() {
        let mut result = result_with_items(4);
        assert_eq!(result.sheddable(), 4);
        result.shed(2);
        assert_eq!(result.items.as_ref().map(Vec::len), Some(2));
        assert_eq!(result.truncated, Some(true));
    }

    #[test]
    fn facts_fit_sheds_items_for_tight_budget() {
        let data = result_with_items(40);
        let meta = Meta {
            stale: false,
            head: None,
            index_head: None,
            rank_epoch: 0,
            limit: None,
            stale_cause: None,
        };
        let fitted = fit(data, Some(200), &meta).ok().expect("fit");
        assert_eq!(fitted.truncated, Some(true));
        let value = serde_json::to_value(&fitted).expect("json");
        assert!(value["tokens"]["omitted"].as_u64().is_some_and(|n| n > 0));
        assert!(
            fitted.items.as_ref().is_some_and(|items| items.len() < 40),
            "expected fewer than 40 items after shedding"
        );
    }

    #[test]
    fn facts_reject_ts_visibility_with_pub() {
        assert!(super::facts_reject_ts_visibility(Some("ts"), &["pub".to_owned()]).is_err());
        assert!(super::facts_reject_ts_visibility(Some("rust"), &["pub".to_owned()]).is_ok());
    }
}
