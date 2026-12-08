//! `order --diff`: advisory, fail-closed ordering for TOPS (SPEC-w19 G2).

use std::collections::BTreeSet;
use std::path::PathBuf;

use phantom_fractal_analyze::{
    CompletenessReason, Hit, ImpactOptions, ManyImpact, ReasonCount, reason_tier, sort_tests,
};
use phantom_fractal_extract::{Registry, default_registry};
use phantom_fractal_proto::{ErrorKind, LimitNote};
use phantom_fractal_store::Store;
use serde::Serialize;

use super::budget::{self, Shed, Tokens};
use super::diff::{BaseOut, DiffRequest, DiffWalk, diff_base, diff_walk_order, open_diff_context};
use super::impact::reason_out;
use super::{Failure, Reply};

pub(crate) const ORDER_LIMIT_DEFAULT: u64 = 200;
pub(crate) const ORDER_LIMIT_MIN: u64 = 1;
pub(crate) const ORDER_LIMIT_CAP: u64 = 1000;

const EXIT_NOT_FRESH: u8 = 1;

/// What `order --diff` is asked for.
#[derive(Clone)]
pub(crate) struct OrderRequest {
    pub(crate) against: Option<String>,
    pub(crate) repo: PathBuf,
    pub(crate) options: ImpactOptions,
    pub(crate) allow_stale: bool,
    pub(crate) limit: Option<u64>,
    pub(crate) max_tokens: Option<u64>,
}

/// Exit code plus envelope for `main`.
pub(crate) struct OrderEmitted {
    pub(crate) reply: Result<Reply<OrderResult>, Failure>,
    pub(crate) exit: u8,
}

#[derive(Clone, Serialize)]
pub(crate) struct OrderResult {
    advisory_only: bool,
    tests_are: &'static str,
    mutants: &'static str,
    base: BaseOut,
    stale: bool,
    manifest_changed: bool,
    exact: bool,
    reasons: Vec<super::impact::ReasonOut>,
    changed_files: Vec<ChangedFileOut>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tests: Option<Vec<OrderTestRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    packages: Option<Vec<PackageRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    affected_files: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    test_files: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unscoped: Option<Vec<UnscopedRow>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tokens: Option<Tokens>,
}

#[derive(Clone, Serialize)]
struct ChangedFileOut {
    path: String,
    change: &'static str,
}

#[derive(Clone, Serialize)]
struct OrderTestRow {
    depth: u8,
    reason_tier: u8,
    path: String,
    line: Option<i64>,
    name: String,
    id: i64,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    import_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    package_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_name: Option<String>,
}

#[derive(Clone, Serialize, PartialEq, Eq, PartialOrd, Ord)]
struct PackageRow {
    name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    manifest_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    import_path: Option<String>,
}

#[derive(Clone, Serialize)]
struct UnscopedRow {
    id: i64,
    path: String,
    line: Option<i64>,
    name: String,
}

#[derive(Clone)]
struct OrderLimit {
    asked: u64,
    used: u64,
}

impl OrderLimit {
    fn new(asked: Option<u64>) -> Result<Self, Failure> {
        let asked = asked.unwrap_or(ORDER_LIMIT_DEFAULT);
        if asked < ORDER_LIMIT_MIN {
            return Err(Failure::new(
                ErrorKind::Usage,
                format!("limit must be at least {ORDER_LIMIT_MIN}"),
            ));
        }
        Ok(Self {
            asked,
            used: asked.min(ORDER_LIMIT_CAP),
        })
    }

    fn note(&self) -> Option<LimitNote> {
        (self.asked > ORDER_LIMIT_CAP).then_some(LimitNote {
            asked: self.asked,
            used: self.used,
        })
    }
}

type OrderedLists = (
    Vec<OrderTestRow>,
    Vec<PackageRow>,
    Vec<String>,
    Vec<String>,
    Vec<UnscopedRow>,
    bool,
);

fn shed_pop<T>(items: &mut Vec<T>, count: &mut usize) -> bool {
    let before = items.len();
    while *count > 0 && !items.is_empty() {
        items.pop();
        *count -= 1;
    }
    items.len() < before
}

fn shed_option<T>(items: &mut Option<Vec<T>>, count: &mut usize) -> bool {
    items.as_mut().is_some_and(|list| shed_pop(list, count))
}

fn mark_truncated(truncated: &mut Option<bool>, dropped: bool) {
    if dropped {
        *truncated = Some(true);
    }
}

impl Shed for OrderResult {
    fn sheddable(&self) -> usize {
        self.tests.as_ref().map_or(0, Vec::len)
            + self.affected_files.as_ref().map_or(0, Vec::len)
            + self.changed_files.len()
    }

    fn shed(&mut self, mut count: usize) {
        mark_truncated(
            &mut self.truncated,
            shed_option(&mut self.tests, &mut count),
        );
        mark_truncated(
            &mut self.truncated,
            shed_option(&mut self.affected_files, &mut count),
        );
        let before = self.changed_files.len();
        super::budget::drop_last(&mut self.changed_files, &mut count);
        mark_truncated(&mut self.truncated, self.changed_files.len() < before);
    }

    fn set_tokens(&mut self, tokens: Tokens) {
        self.tokens = Some(tokens);
    }
}

struct OrderGate {
    exact: bool,
    block_lists: bool,
    exit: u8,
}

fn order_nonsymbol_changed(walked: &DiffWalk) -> bool {
    !walked.changes.files_only.is_empty()
}

fn order_graph_exact(walked: &DiffWalk, nonsymbol: bool) -> bool {
    walked.answer.exact && !nonsymbol
}

fn order_index_current(walked: &DiffWalk) -> bool {
    !walked.meta.stale && !walked.changes.manifest_changed
}

fn order_fresh(graph_exact: bool, index_current: bool) -> bool {
    graph_exact && index_current
}

fn order_gate_exit(allow_stale: bool, fresh: bool) -> u8 {
    if allow_stale || fresh {
        0
    } else {
        EXIT_NOT_FRESH
    }
}

fn order_gate(walked: &DiffWalk, allow_stale: bool) -> OrderGate {
    let nonsymbol = order_nonsymbol_changed(walked);
    let graph_exact = order_graph_exact(walked, nonsymbol);
    let index_current = order_index_current(walked);
    let fresh = order_fresh(graph_exact, index_current);
    OrderGate {
        exact: fresh,
        block_lists: !allow_stale && !fresh,
        exit: order_gate_exit(allow_stale, fresh),
    }
}

fn reason_rank(reason: CompletenessReason) -> usize {
    CompletenessReason::ALL
        .iter()
        .position(|row| *row == reason)
        .unwrap_or(CompletenessReason::ALL.len())
}

fn order_reasons(walked: &DiffWalk) -> Vec<super::impact::ReasonOut> {
    let mut reasons = walked.answer.reasons.clone();
    if walked.changes.files_only.is_empty() {
        return reasons.into_iter().map(reason_out).collect();
    }
    let extra = u64::try_from(walked.changes.files_only.len()).unwrap_or(u64::MAX);
    if let Some(row) = reasons
        .iter_mut()
        .find(|row| row.reason == CompletenessReason::UnindexedChanges)
    {
        row.count = Some(row.count.unwrap_or(0).saturating_add(extra));
    } else {
        reasons.push(ReasonCount {
            reason: CompletenessReason::UnindexedChanges,
            count: Some(extra),
        });
        reasons.sort_by_key(|row| reason_rank(row.reason));
    }
    reasons.into_iter().map(reason_out).collect()
}

pub(crate) fn dispatch_order(diff: bool, request: OrderRequest) -> OrderEmitted {
    if !diff {
        return fail_emit(Failure::new(ErrorKind::Usage, "order needs --diff"));
    }
    if let Err(err) = check_order(&request) {
        return fail_emit(err);
    }
    let registry = match default_registry() {
        Ok(registry) => registry,
        Err(err) => {
            return fail_emit(Failure::new(ErrorKind::Usage, format!("extract: {err}")));
        }
    };
    order_diff_with(&request, &registry)
}

fn fail_emit(failure: Failure) -> OrderEmitted {
    OrderEmitted {
        reply: Err(failure),
        exit: EXIT_NOT_FRESH,
    }
}

struct OrderPrepared {
    walked: OrderWalk,
    limit: OrderLimit,
}

fn prepare_order_diff(
    request: &OrderRequest,
    registry: &Registry<'_>,
) -> Result<OrderPrepared, Failure> {
    let diff_request = diff_request_for(request);
    let walked = load_order_walk(&diff_request, registry)?;
    let limit = OrderLimit::new(request.limit)?;
    Ok(OrderPrepared { walked, limit })
}

fn fit_order_result(
    result: OrderResult,
    request: &OrderRequest,
    meta: &phantom_fractal_proto::Meta,
) -> Result<OrderResult, Failure> {
    budget::fit(result, request.max_tokens, meta)
}

fn budget_fit_exit(allow_stale: bool) -> u8 {
    if allow_stale { 0 } else { EXIT_NOT_FRESH }
}

pub(crate) fn order_diff_with(request: &OrderRequest, registry: &Registry<'_>) -> OrderEmitted {
    let OrderPrepared { walked, limit } = match prepare_order_diff(request, registry) {
        Ok(prepared) => prepared,
        Err(failure) => return fail_emit(failure),
    };
    let gate = order_gate(&walked.walk, request.allow_stale);
    let reasons = order_reasons(&walked.walk);
    let limit_note = limit.note();
    let result = assemble(AssembleParts {
        store: &walked.store,
        request,
        walked: &walked.walk,
        block_lists: gate.block_lists,
        limit: &limit,
        exact: gate.exact,
        reasons,
    });
    let mut meta = walked.walk.meta.clone();
    meta.limit = limit_note;
    let fitted = match fit_order_result(result, request, &meta) {
        Ok(data) => data,
        Err(failure) => {
            return OrderEmitted {
                reply: Err(failure),
                exit: budget_fit_exit(request.allow_stale),
            };
        }
    };
    OrderEmitted {
        reply: Ok(Reply::with_meta(fitted, meta)),
        exit: gate.exit,
    }
}

struct OrderWalk {
    store: Store,
    walk: DiffWalk,
}

fn diff_request_for(request: &OrderRequest) -> DiffRequest {
    DiffRequest {
        against: request.against.clone(),
        repo: request.repo.clone(),
        options: request.options,
        summary: false,
        max_tokens: None,
    }
}

fn load_order_walk(
    diff_request: &DiffRequest,
    registry: &Registry<'_>,
) -> Result<OrderWalk, Failure> {
    let (store, _names, root) = open_diff_context(diff_request)?;
    let walk = diff_walk_order(&store, &root, diff_request, registry)?;
    Ok(OrderWalk { store, walk })
}

fn check_order(request: &OrderRequest) -> Result<(), Failure> {
    if !request.options.in_range() {
        return Err(Failure::new(
            ErrorKind::Usage,
            "depth must be 1 to 5 and min_confidence above 0 and at most 1",
        ));
    }
    budget::check(request.max_tokens)
}

struct AssembleParts<'a> {
    store: &'a Store,
    request: &'a OrderRequest,
    walked: &'a DiffWalk,
    block_lists: bool,
    limit: &'a OrderLimit,
    exact: bool,
    reasons: Vec<super::impact::ReasonOut>,
}

fn assemble(parts: AssembleParts<'_>) -> OrderResult {
    let changed_files = changed_files(&parts.walked.changes, &parts.walked.changed);
    let base = diff_base(
        &parts.request.against,
        parts.walked.changes.base_oid.clone(),
    );
    let head = OrderResult {
        advisory_only: true,
        tests_are: "lower_bound",
        mutants: "not_selected",
        base,
        stale: parts.walked.meta.stale,
        manifest_changed: parts.walked.changes.manifest_changed,
        exact: parts.exact,
        reasons: parts.reasons,
        changed_files,
        tests: None,
        packages: None,
        affected_files: None,
        test_files: None,
        unscoped: None,
        truncated: None,
        tokens: None,
    };
    if parts.block_lists {
        return head;
    }
    let (tests, packages, affected_files, test_files, unscoped, truncated) =
        ordered_lists(parts.store, &parts.walked.answer, parts.limit.used);
    OrderResult {
        tests: Some(tests),
        packages: Some(packages),
        affected_files: Some(affected_files),
        test_files: Some(test_files),
        unscoped: Some(unscoped),
        truncated: truncated.then_some(true),
        ..head
    }
}

fn changed_files(
    changes: &phantom_fractal_extract::Diff,
    changed: &[super::diff::ChangedOut],
) -> Vec<ChangedFileOut> {
    let mut out: Vec<ChangedFileOut> = changed
        .iter()
        .map(|row| ChangedFileOut {
            path: row.path.clone(),
            change: row.change,
        })
        .collect();
    for file in &changes.files_only {
        out.push(ChangedFileOut {
            path: file.path.clone(),
            change: file.change.as_str(),
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    out
}

fn orphan_scope(scope: &phantom_fractal_store::SymbolScope) -> bool {
    scope.package_name.is_none() && scope.target_kind.is_none()
}

fn test_hit_lang(store: &Store, hit: &Hit) -> Option<String> {
    store
        .symbol_scope(hit.symbol.id)
        .ok()
        .flatten()
        .and_then(|scope| scope.file_lang)
}

fn keep_order_test_hit(store: &Store, hit: &Hit) -> bool {
    test_hit_lang(store, hit).as_deref() != Some("ts")
}

fn cap_hits(hits: &mut Vec<Hit>, limit: u64) -> bool {
    sort_tests(hits);
    let cap = usize::try_from(limit).unwrap_or(usize::MAX);
    let truncated = hits.len() > cap;
    hits.truncate(cap);
    truncated
}

fn collect_group_files(answer: &ManyImpact) -> BTreeSet<String> {
    answer
        .groups
        .iter()
        .flat_map(|group| group.hits.iter())
        .map(|hit| hit.symbol.file.clone())
        .collect()
}

fn go_import_path(scope: &phantom_fractal_store::SymbolScope) -> Option<String> {
    if scope.file_lang.as_deref() == Some("go") {
        scope.module_path.clone()
    } else {
        None
    }
}

fn push_test_row(
    store: &Store,
    hit: &Hit,
    packages: &mut BTreeSet<PackageRow>,
    unscoped: &mut Vec<UnscopedRow>,
) -> OrderTestRow {
    let scope = store.symbol_scope(hit.symbol.id).ok().flatten();
    let import_path = scope.as_ref().and_then(go_import_path);
    if let Some(scope) = &scope {
        if orphan_scope(scope) {
            unscoped.push(UnscopedRow {
                id: hit.symbol.id,
                path: hit.symbol.file.clone(),
                line: hit.symbol.line,
                name: hit.symbol.name.clone(),
            });
        } else {
            packages.insert(PackageRow {
                name: scope.package_name.clone().unwrap_or_default(),
                manifest_path: scope.manifest_path.clone(),
                import_path: import_path.clone(),
            });
        }
    }
    OrderTestRow {
        depth: hit.depth,
        reason_tier: reason_tier(&hit.via.reason),
        path: hit.symbol.file.clone(),
        line: hit.symbol.line,
        name: hit.symbol.name.clone(),
        id: hit.symbol.id,
        reason: hit.via.reason.clone(),
        import_path,
        target_kind: scope.as_ref().and_then(|s| s.target_kind.clone()),
        package_name: scope.as_ref().and_then(|s| s.package_name.clone()),
        target_name: scope.as_ref().and_then(|s| s.target_name.clone()),
    }
}

fn ordered_lists(store: &Store, answer: &ManyImpact, limit: u64) -> OrderedLists {
    let mut hits: Vec<Hit> = answer
        .tests
        .iter()
        .filter(|hit| keep_order_test_hit(store, hit))
        .cloned()
        .collect();
    let truncated = cap_hits(&mut hits, limit);
    let mut packages = BTreeSet::new();
    let mut affected = collect_group_files(answer);
    let mut test_files = BTreeSet::new();
    let mut unscoped = Vec::new();
    let mut rows = Vec::with_capacity(hits.len());
    for hit in &hits {
        affected.insert(hit.symbol.file.clone());
        test_files.insert(hit.symbol.file.clone());
        rows.push(push_test_row(store, hit, &mut packages, &mut unscoped));
    }
    (
        rows,
        packages.into_iter().collect(),
        affected.into_iter().collect(),
        test_files.into_iter().collect(),
        unscoped,
        truncated,
    )
}

#[cfg(test)]
mod tests {
    #![expect(
        clippy::expect_used,
        reason = "intentional invariant panics whose expect messages document the reason"
    )]
    use phantom_fractal_analyze::{ImpactOptions, Via};

    use super::*;

    fn sample_result() -> OrderResult {
        OrderResult {
            advisory_only: true,
            tests_are: "lower_bound",
            mutants: "not_selected",
            base: diff_base(&None, "abcd".to_owned()),
            stale: false,
            manifest_changed: false,
            exact: true,
            reasons: vec![],
            changed_files: vec![
                ChangedFileOut {
                    path: "a.rs".to_owned(),
                    change: "modified",
                },
                ChangedFileOut {
                    path: "b.rs".to_owned(),
                    change: "modified",
                },
            ],
            tests: Some(vec![OrderTestRow {
                depth: 1,
                reason_tier: 0,
                path: "t.rs".to_owned(),
                line: Some(1),
                name: "t".to_owned(),
                id: 1,
                reason: "local".to_owned(),
                import_path: None,
                target_kind: None,
                package_name: None,
                target_name: None,
            }]),
            packages: None,
            affected_files: None,
            test_files: None,
            unscoped: None,
            truncated: None,
            tokens: None,
        }
    }

    #[test]
    fn check_order_rejects_out_of_range_options() {
        let request = OrderRequest {
            against: None,
            repo: PathBuf::from("."),
            options: ImpactOptions {
                max_depth: 0,
                ..ImpactOptions::default()
            },
            allow_stale: false,
            limit: None,
            max_tokens: None,
        };
        assert!(check_order(&request).is_err());
    }

    #[test]
    fn sheddable_counts_each_drop_target() {
        let result = sample_result();
        assert_eq!(result.sheddable(), 3);
        let mut with_affected = sample_result();
        with_affected.affected_files = Some(vec!["x.rs".to_owned()]);
        assert_eq!(with_affected.sheddable(), 4);
    }

    #[test]
    fn shed_drops_entries_and_sets_truncated() {
        let mut result = sample_result();
        result.affected_files = Some(vec!["z.rs".to_owned()]);
        result.shed(4);
        assert_eq!(result.tests.as_ref().map(Vec::len), Some(0));
        assert_eq!(result.affected_files.as_ref().map(Vec::len), Some(0));
        assert_eq!(result.changed_files.len(), 0);
        assert_eq!(result.truncated, Some(true));
    }

    #[test]
    fn shed_drops_only_while_count_remains() {
        let mut result = sample_result();
        result.shed(1);
        assert_eq!(result.tests.as_ref().map(Vec::len), Some(0));
        assert_eq!(result.changed_files.len(), 2);
        assert_eq!(result.truncated, Some(true));
    }

    #[test]
    fn shed_zero_keeps_lists_and_truncated_unset() {
        let mut result = sample_result();
        result.shed(0);
        assert_eq!(result.tests.as_ref().map(Vec::len), Some(1));
        assert_eq!(result.changed_files.len(), 2);
        assert!(result.truncated.is_none());
    }

    #[test]
    fn shed_zero_on_empty_tests_does_not_set_truncated() {
        let mut result = sample_result();
        result.tests = Some(vec![]);
        result.shed(0);
        assert!(result.truncated.is_none());
    }

    #[test]
    fn shed_zero_on_affected_files_does_not_set_truncated() {
        let mut result = sample_result();
        result.tests = Some(vec![]);
        result.affected_files = Some(vec!["a.rs".to_owned()]);
        result.shed(0);
        assert!(result.truncated.is_none());
    }

    #[test]
    fn shed_removes_one_test_when_two_present() {
        let mut result = sample_result();
        result.tests = Some(vec![
            OrderTestRow {
                depth: 1,
                reason_tier: 0,
                path: "a.rs".to_owned(),
                line: Some(1),
                name: "a".to_owned(),
                id: 1,
                reason: "local".to_owned(),
                import_path: None,
                target_kind: None,
                package_name: None,
                target_name: None,
            },
            OrderTestRow {
                depth: 1,
                reason_tier: 0,
                path: "b.rs".to_owned(),
                line: Some(2),
                name: "b".to_owned(),
                id: 2,
                reason: "local".to_owned(),
                import_path: None,
                target_kind: None,
                package_name: None,
                target_name: None,
            },
        ]);
        result.shed(1);
        assert_eq!(result.tests.as_ref().map(Vec::len), Some(1));
        assert_eq!(result.truncated, Some(true));
    }

    #[test]
    fn shed_drops_affected_files_when_tests_are_empty() {
        let mut result = sample_result();
        result.tests = Some(vec![]);
        result.affected_files = Some(vec!["z.rs".to_owned(), "y.rs".to_owned()]);
        result.shed(1);
        assert_eq!(result.affected_files.as_ref().map(Vec::len), Some(1));
        assert_eq!(result.truncated, Some(true));
        assert_eq!(result.changed_files.len(), 2);
    }

    #[test]
    fn shed_drops_changed_files_last() {
        let mut result = sample_result();
        result.tests = Some(vec![]);
        result.affected_files = Some(vec![]);
        result.shed(1);
        assert_eq!(result.changed_files.len(), 1);
        assert_eq!(result.truncated, Some(true));
    }

    #[test]
    fn set_tokens_records_budget() {
        let mut result = sample_result();
        result.set_tokens(budget::Tokens::fixed(10, 9, 1));
        assert!(result.tokens.is_some());
    }

    #[test]
    fn limit_above_cap_records_meta_only() {
        let limit = OrderLimit::new(Some(2000));
        assert!(matches!(limit, Ok(l) if l.note().is_some()));
        let at_cap = OrderLimit::new(Some(ORDER_LIMIT_CAP));
        assert!(matches!(at_cap, Ok(l) if l.note().is_none()));
        let used_limit = OrderLimit::new(Some(50));
        assert!(matches!(used_limit, Ok(l) if l.note().is_none()));
    }

    #[test]
    fn dispatch_order_without_diff_refuses() {
        let request = OrderRequest {
            against: None,
            repo: PathBuf::from("."),
            options: ImpactOptions::default(),
            allow_stale: false,
            limit: None,
            max_tokens: None,
        };
        let emitted = dispatch_order(false, request);
        assert_eq!(emitted.exit, EXIT_NOT_FRESH);
        assert!(emitted.reply.is_err());
    }

    #[test]
    fn shed_pop_stops_at_zero_count() {
        let mut items = vec![1, 2, 3];
        let mut count = 0usize;
        assert!(!shed_pop(&mut items, &mut count));
        assert_eq!(items.len(), 3);
    }

    #[test]
    fn prepare_order_diff_propagates_walk_failure() {
        let registry = default_registry().expect("registry");
        let request = OrderRequest {
            against: None,
            repo: PathBuf::from("/nonexistent-repo-root-for-order-test"),
            options: ImpactOptions::default(),
            allow_stale: false,
            limit: None,
            max_tokens: None,
        };
        assert!(prepare_order_diff(&request, &registry).is_err());
    }

    #[test]
    fn prepare_order_diff_rejects_limit_below_min() {
        let registry = default_registry().expect("registry");
        let request = OrderRequest {
            against: None,
            repo: PathBuf::from("."),
            options: ImpactOptions::default(),
            allow_stale: false,
            limit: Some(0),
            max_tokens: None,
        };
        assert!(prepare_order_diff(&request, &registry).is_err());
    }

    #[test]
    fn order_diff_with_checks_options_before_walk() {
        let registry = default_registry().expect("registry");
        let request = OrderRequest {
            against: None,
            repo: PathBuf::from("."),
            options: ImpactOptions {
                max_depth: 0,
                ..ImpactOptions::default()
            },
            allow_stale: false,
            limit: None,
            max_tokens: None,
        };
        let emitted = order_diff_with(&request, &registry);
        assert_eq!(emitted.exit, EXIT_NOT_FRESH);
        assert!(emitted.reply.is_err());
    }

    #[test]
    fn orphan_scope_requires_missing_package_and_target() {
        use phantom_fractal_store::SymbolScope;
        let orphan = SymbolScope {
            package_name: None,
            manifest_path: None,
            target_name: None,
            target_kind: None,
            root_file: None,
            module_path: None,
            file_lang: None,
        };
        assert!(orphan_scope(&orphan));
        let mapped = SymbolScope {
            package_name: Some("p".to_owned()),
            manifest_path: None,
            target_name: None,
            target_kind: Some("lib".to_owned()),
            root_file: None,
            module_path: None,
            file_lang: None,
        };
        assert!(!orphan_scope(&mapped));
        let package_only = SymbolScope {
            package_name: Some("p".to_owned()),
            manifest_path: None,
            target_name: None,
            target_kind: None,
            root_file: None,
            module_path: None,
            file_lang: None,
        };
        assert!(!orphan_scope(&package_only));
    }

    fn sample_walk(
        files_only: Vec<phantom_fractal_extract::FileOnly>,
        exact: bool,
        stale: bool,
        manifest_changed: bool,
    ) -> crate::ops::diff::DiffWalk {
        use phantom_fractal_analyze::{Counts, ManyImpact, Risk};
        use phantom_fractal_extract::Diff;
        use phantom_fractal_proto::Meta;
        crate::ops::diff::DiffWalk {
            changes: Diff {
                base_oid: "0".repeat(40),
                changed: vec![],
                files_only,
                manifest_changed,
                outside_span_changes: 0,
            },
            changed: vec![],
            answer: ManyImpact {
                sources: vec![],
                groups: vec![],
                tests: vec![],
                counts: Counts::default(),
                reasons: vec![],
                exact,
                intra_repo_exact: exact,
                risk: Risk::Unknown,
            },
            meta: Meta {
                stale,
                head: None,
                index_head: None,
                rank_epoch: 0,
                limit: None,
                stale_cause: None,
            },
        }
    }

    fn sample_hit(symbol: phantom_fractal_store::SymbolFacts) -> Hit {
        let site_file = symbol.file.clone();
        let site_line = symbol.line;
        Hit {
            symbol,
            depth: 1,
            confidence: 1.0,
            via: Via {
                callee: 0,
                reason: "local".to_owned(),
                site_file,
                site_line,
            },
        }
    }

    fn sample_facts(id: i64, file: &str, name: &str) -> phantom_fractal_store::SymbolFacts {
        phantom_fractal_store::SymbolFacts {
            id,
            name: name.to_owned(),
            kind: "function".to_owned(),
            file: file.to_owned(),
            line: Some(1),
            visibility: "pub".to_owned(),
            trait_name: None,
            is_test: true,
            package: None,
            target_kind: None,
            package_workspace_private: None,
        }
    }

    #[test]
    fn order_gate_blocks_nonsymbol_without_allow_stale() {
        use phantom_fractal_extract::FileOnly;
        use phantom_fractal_git::FileChange;
        let walk = sample_walk(
            vec![FileOnly {
                path: "docs/note.md".to_owned(),
                change: FileChange::Modified,
            }],
            true,
            false,
            false,
        );
        let gate = order_gate(&walk, false);
        assert!(gate.block_lists);
        assert_eq!(gate.exit, EXIT_NOT_FRESH);
        assert!(!gate.exact);
    }

    #[test]
    fn order_gate_allow_stale_lists_nonsymbol_with_inexact_answer() {
        use phantom_fractal_extract::FileOnly;
        use phantom_fractal_git::FileChange;
        let walk = sample_walk(
            vec![FileOnly {
                path: "docs/note.md".to_owned(),
                change: FileChange::Modified,
            }],
            true,
            false,
            false,
        );
        let gate = order_gate(&walk, true);
        assert!(!gate.block_lists);
        assert_eq!(gate.exit, 0);
        assert!(!gate.exact);
    }

    #[test]
    fn order_gate_fresh_graph_is_exact_and_open() {
        let walk = sample_walk(vec![], true, false, false);
        let gate = order_gate(&walk, false);
        assert!(!gate.block_lists);
        assert_eq!(gate.exit, 0);
        assert!(gate.exact);
    }

    #[test]
    fn order_gate_stale_blocks_without_allow_stale() {
        let walk = sample_walk(vec![], true, true, false);
        let gate = order_gate(&walk, false);
        assert!(gate.block_lists);
        assert_eq!(gate.exit, EXIT_NOT_FRESH);
        assert!(!gate.exact);
    }

    #[test]
    fn order_gate_manifest_blocks_without_allow_stale() {
        let walk = sample_walk(vec![], true, false, true);
        let gate = order_gate(&walk, false);
        assert!(gate.block_lists);
        assert_eq!(gate.exit, EXIT_NOT_FRESH);
        assert!(!gate.exact);
    }

    #[test]
    fn budget_fit_exit_follows_allow_stale() {
        assert_eq!(budget_fit_exit(true), 0);
        assert_eq!(budget_fit_exit(false), EXIT_NOT_FRESH);
    }

    #[test]
    fn reason_rank_orders_spec_reasons() {
        use phantom_fractal_analyze::CompletenessReason;
        let stale = reason_rank(CompletenessReason::StaleIndex);
        let uni = reason_rank(CompletenessReason::UnindexedChanges);
        assert!(stale < uni);
        assert_eq!(reason_rank(CompletenessReason::StaleIndex), stale);
    }

    #[test]
    fn order_reasons_merges_files_only_into_unindexed() {
        use phantom_fractal_analyze::{CompletenessReason, ReasonCount};
        use phantom_fractal_extract::FileOnly;
        use phantom_fractal_git::FileChange;
        let mut walk = sample_walk(
            vec![FileOnly {
                path: "docs/note.md".to_owned(),
                change: FileChange::Modified,
            }],
            false,
            false,
            false,
        );
        walk.answer.reasons = vec![ReasonCount {
            reason: CompletenessReason::StaleIndex,
            count: Some(1),
        }];
        let out = order_reasons(&walk);
        let reasons = serde_json::to_value(&out).expect("json");
        let rows = reasons.as_array().expect("array");
        assert_eq!(rows[0]["reason"], "stale_index");
        assert_eq!(rows[1]["reason"], "unindexed_changes");
        assert_eq!(rows[1]["count"], 1);
    }

    #[test]
    fn collect_group_files_collects_symbol_paths() {
        use phantom_fractal_analyze::Group;
        let hit = sample_hit(sample_facts(1, "src/group.rs", "g"));
        let answer = ManyImpact {
            sources: vec![],
            groups: vec![Group {
                depth: 1,
                total: 1,
                truncated: false,
                hits: vec![hit],
            }],
            tests: vec![],
            counts: phantom_fractal_analyze::Counts::default(),
            reasons: vec![],
            exact: true,
            intra_repo_exact: true,
            risk: phantom_fractal_analyze::Risk::Unknown,
        };
        let files = collect_group_files(&answer);
        assert_eq!(files.len(), 1);
        assert!(files.contains("src/group.rs"));
    }

    #[test]
    fn go_import_path_is_go_module_only() {
        use phantom_fractal_store::SymbolScope;
        let go = SymbolScope {
            package_name: None,
            manifest_path: None,
            target_name: None,
            target_kind: None,
            root_file: None,
            module_path: Some("example.com/pkg".to_owned()),
            file_lang: Some("go".to_owned()),
        };
        assert_eq!(go_import_path(&go).as_deref(), Some("example.com/pkg"));
        let rust = SymbolScope {
            module_path: Some("ignored".to_owned()),
            file_lang: Some("rust".to_owned()),
            ..go.clone()
        };
        assert!(go_import_path(&rust).is_none());
    }

    #[test]
    fn keep_order_test_hit_drops_ts_and_keeps_rust() {
        use phantom_fractal_lang::{Extract, Item, ItemKind, Language, Visibility};
        use phantom_fractal_lang_rust::RustLanguage;
        let tmp = std::env::temp_dir().join(format!("order-lang-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let mut store = Store::open(&tmp).expect("open");
        let rust = RustLanguage::new().expect("rust");
        store
            .put_source("lib.rs", "pub fn rust_fn() {}\n", 0, &rust)
            .expect("rust");
        struct TsLang;
        impl Language for TsLang {
            fn name(&self) -> &'static str {
                "ts"
            }
            fn extensions(&self) -> &'static [&'static str] {
                &["ts"]
            }
            fn extract(&self, _src: &str) -> Result<Extract, phantom_fractal_lang::ExtractError> {
                Ok(Extract {
                    items: vec![Item {
                        kind: ItemKind::Function,
                        name: "tsFn".to_owned(),
                        visibility: Visibility::Public,
                        start_line: 1,
                        end_line: 1,
                        signature: "function tsFn()".to_owned(),
                        doc_summary: None,
                        is_test: false,
                        start_byte: 0,
                        end_byte: 0,
                    }],
                    item_scopes: vec![String::new()],
                    item_owners: vec![None],
                    ..Extract::default()
                })
            }
        }
        store
            .put_source("app.ts", "export function tsFn() {}\n", 0, &TsLang)
            .expect("ts");
        let rust_id = store
            .graph_symbols()
            .expect("symbols")
            .into_iter()
            .find(|sym| sym.name == "rust_fn")
            .expect("rust_fn")
            .id;
        let rust_facts = store.symbol_facts(rust_id).expect("facts").expect("row");
        assert!(keep_order_test_hit(&store, &sample_hit(rust_facts)));
        let ts_id = store
            .graph_symbols()
            .expect("symbols")
            .into_iter()
            .find(|sym| sym.name == "tsFn")
            .expect("tsFn")
            .id;
        let ts_facts = store.symbol_facts(ts_id).expect("facts").expect("row");
        assert_eq!(
            test_hit_lang(&store, &sample_hit(ts_facts.clone())).as_deref(),
            Some("ts")
        );
        assert!(!keep_order_test_hit(&store, &sample_hit(ts_facts)));
        let _ = std::fs::remove_file(&tmp);
    }

    #[test]
    fn ordered_lists_includes_group_paths_in_affected_files() {
        use phantom_fractal_analyze::Group;
        let tmp = std::env::temp_dir().join(format!("order-aff-{}.db", std::process::id()));
        let _ = std::fs::remove_file(&tmp);
        let store = Store::open(&tmp).expect("open");
        let hit = sample_hit(sample_facts(7, "src/reached.rs", "reached"));
        let answer = ManyImpact {
            sources: vec![],
            groups: vec![Group {
                depth: 1,
                total: 1,
                truncated: false,
                hits: vec![hit],
            }],
            tests: vec![],
            counts: phantom_fractal_analyze::Counts::default(),
            reasons: vec![],
            exact: true,
            intra_repo_exact: true,
            risk: phantom_fractal_analyze::Risk::Unknown,
        };
        let (_, _, affected, _, _, _) = ordered_lists(&store, &answer, 100);
        assert!(affected.iter().any(|path| path == "src/reached.rs"));
        let _ = std::fs::remove_file(&tmp);
    }
}
