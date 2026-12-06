//! `order --diff`: advisory, fail-closed ordering for TOPS (SPEC-w19 G2).

use std::collections::BTreeSet;
use std::path::PathBuf;

use phantom_fractal_analyze::{Hit, ImpactOptions, ManyImpact, reason_tier, sort_tests};
use phantom_fractal_extract::{Registry, default_registry};
use phantom_fractal_proto::{ErrorKind, LimitNote};
use phantom_fractal_store::Store;
use serde::Serialize;

use super::budget::{self, Shed, Tokens};
use super::diff::{BaseOut, DiffRequest, diff_base, diff_walk, open_diff_context};
use super::impact::reason_out;
use super::{Failure, Reply};

pub(crate) const ORDER_LIMIT_DEFAULT: u64 = 200;
pub(crate) const ORDER_LIMIT_MIN: u64 = 1;
pub(crate) const ORDER_LIMIT_CAP: u64 = 1000;

const EXIT_NOT_FRESH: u8 = 1;

/// What `order --diff` is asked for.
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

impl Shed for OrderResult {
    fn sheddable(&self) -> usize {
        self.tests.as_ref().map_or(0, Vec::len)
            + self.affected_files.as_ref().map_or(0, Vec::len)
            + self.changed_files.len()
    }

    fn shed(&mut self, mut count: usize) {
        if let Some(tests) = &mut self.tests {
            let before = tests.len();
            while count > 0 && !tests.is_empty() {
                tests.pop();
                count -= 1;
            }
            if tests.len() < before {
                self.truncated = Some(true);
            }
        }
        if let Some(files) = &mut self.affected_files {
            let before = files.len();
            while count > 0 && !files.is_empty() {
                files.pop();
                count -= 1;
            }
            if files.len() < before {
                self.truncated = Some(true);
            }
        }
        let before = self.changed_files.len();
        super::budget::drop_last(&mut self.changed_files, &mut count);
        if self.changed_files.len() < before {
            self.truncated = Some(true);
        }
    }

    fn set_tokens(&mut self, tokens: Tokens) {
        self.tokens = Some(tokens);
    }
}

pub(crate) fn order_diff(request: &OrderRequest) -> OrderEmitted {
    let registry = match default_registry() {
        Ok(registry) => registry,
        Err(err) => {
            return OrderEmitted {
                reply: Err(Failure::new(ErrorKind::Usage, format!("extract: {err}"))),
                exit: EXIT_NOT_FRESH,
            };
        }
    };
    order_diff_with(request, &registry)
}

pub(crate) fn order_diff_with(request: &OrderRequest, registry: &Registry<'_>) -> OrderEmitted {
    let diff_request = DiffRequest {
        against: request.against.clone(),
        repo: request.repo.clone(),
        options: request.options,
        summary: false,
        max_tokens: None,
    };
    if let Err(err) = check_order(request) {
        return OrderEmitted {
            reply: Err(err),
            exit: EXIT_NOT_FRESH,
        };
    }
    let (store, _names, root) = match open_diff_context(&diff_request) {
        Ok(context) => context,
        Err(failure) => {
            return OrderEmitted {
                reply: Err(failure),
                exit: EXIT_NOT_FRESH,
            };
        }
    };
    let walked = match diff_walk(&store, &root, &diff_request, registry) {
        Ok(walked) => walked,
        Err(failure) => {
            return OrderEmitted {
                reply: Err(failure),
                exit: EXIT_NOT_FRESH,
            };
        }
    };
    let limit = match OrderLimit::new(request.limit) {
        Ok(limit) => limit,
        Err(failure) => {
            return OrderEmitted {
                reply: Err(failure),
                exit: EXIT_NOT_FRESH,
            };
        }
    };
    let block_lists = !request.allow_stale && !walked.answer.exact;
    let limit_note = limit.note();
    let result = assemble(&store, request, &walked, block_lists, limit);
    let mut meta = walked.meta;
    meta.limit = limit_note;
    let fitted = match budget::fit(result, request.max_tokens, &meta) {
        Ok(data) => data,
        Err(failure) => {
            return OrderEmitted {
                reply: Err(failure),
                exit: if request.allow_stale {
                    0
                } else {
                    EXIT_NOT_FRESH
                },
            };
        }
    };
    let exit = if request.allow_stale || walked.answer.exact {
        0
    } else {
        EXIT_NOT_FRESH
    };
    OrderEmitted {
        reply: Ok(Reply::with_meta(fitted, meta)),
        exit,
    }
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

fn assemble(
    store: &Store,
    request: &OrderRequest,
    walked: &super::diff::DiffWalk,
    block_lists: bool,
    limit: OrderLimit,
) -> OrderResult {
    let changed_files = changed_files(&walked.changes, &walked.changed);
    let base = diff_base(&request.against, walked.changes.base_oid.clone());
    let reasons = walked
        .answer
        .reasons
        .iter()
        .cloned()
        .map(reason_out)
        .collect();
    let locks = (
        true,
        "lower_bound",
        "not_selected",
        walked.changes.manifest_changed,
        walked.answer.exact,
        walked.meta.stale,
    );
    if block_lists {
        return OrderResult {
            advisory_only: locks.0,
            tests_are: locks.1,
            mutants: locks.2,
            base,
            stale: locks.5,
            manifest_changed: locks.3,
            exact: locks.4,
            reasons,
            changed_files,
            tests: None,
            packages: None,
            affected_files: None,
            test_files: None,
            unscoped: None,
            truncated: None,
            tokens: None,
        };
    }
    let (tests, packages, affected_files, test_files, unscoped, mut truncated) =
        ordered_lists(store, &walked.answer, limit.used);
    if limit.asked > ORDER_LIMIT_CAP {
        truncated = true;
    }
    OrderResult {
        advisory_only: locks.0,
        tests_are: locks.1,
        mutants: locks.2,
        base,
        stale: locks.5,
        manifest_changed: locks.3,
        exact: locks.4,
        reasons,
        changed_files,
        tests: Some(tests),
        packages: Some(packages),
        affected_files: Some(affected_files),
        test_files: Some(test_files),
        unscoped: Some(unscoped),
        truncated: truncated.then_some(true),
        tokens: None,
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

fn ordered_lists(store: &Store, answer: &ManyImpact, limit: u64) -> OrderedLists {
    let mut hits: Vec<Hit> = answer
        .tests
        .iter()
        .filter(|hit| {
            store
                .symbol_scope(hit.symbol.id)
                .ok()
                .flatten()
                .and_then(|scope| scope.file_lang)
                .as_deref()
                != Some("ts")
        })
        .cloned()
        .collect();
    sort_tests(&mut hits);
    let cap = usize::try_from(limit).unwrap_or(usize::MAX);
    let truncated = hits.len() > cap;
    hits.truncate(cap);
    let mut packages = BTreeSet::new();
    let mut affected = BTreeSet::new();
    for group in &answer.groups {
        for hit in &group.hits {
            affected.insert(hit.symbol.file.clone());
        }
    }
    let mut test_files = BTreeSet::new();
    let mut unscoped = Vec::new();
    let mut rows = Vec::with_capacity(hits.len());
    for hit in &hits {
        let scope = store.symbol_scope(hit.symbol.id).ok().flatten();
        let lang = scope.as_ref().and_then(|s| s.file_lang.as_deref());
        let import_path = (lang == Some("go"))
            .then(|| scope.as_ref().and_then(|s| s.module_path.clone()))
            .flatten();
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
        affected.insert(hit.symbol.file.clone());
        test_files.insert(hit.symbol.file.clone());
        rows.push(OrderTestRow {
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
        });
    }
    let packages: Vec<PackageRow> = packages.into_iter().collect();
    let affected_files: Vec<String> = affected.into_iter().collect();
    let test_files: Vec<String> = test_files.into_iter().collect();
    (
        rows,
        packages,
        affected_files,
        test_files,
        unscoped,
        truncated,
    )
}

#[cfg(test)]
mod tests {
    use phantom_fractal_analyze::ImpactOptions;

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
    fn limit_above_cap_requests_truncated_flag() {
        let limit = OrderLimit::new(Some(2000));
        assert!(matches!(limit, Ok(l) if l.note().is_some()));
        let at_cap = OrderLimit::new(Some(ORDER_LIMIT_CAP));
        assert!(matches!(at_cap, Ok(l) if l.note().is_none()));
        let used_limit = OrderLimit::new(Some(50));
        assert!(matches!(used_limit, Ok(l) if l.note().is_none()));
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
}
