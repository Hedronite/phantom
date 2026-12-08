//! Completeness reasons and the risk level (SPEC-w5 G2c).
#![expect(
    clippy::expect_used,
    reason = "intentional invariant panics whose expect messages document the reason"
)]

use std::collections::BTreeSet;

use phantom_fractal_store::{StoreError, SymbolFacts};

use crate::{Counts, DiffState, ImpactSource, namespace};

/// The callee names the TypeScript extractor files code evaluated from
/// text, or a module named at run time, under. `__ts_dynamic__` is the
/// name an index made before the split stores.
const TS_DYNAMIC_GLOBAL: [&str; 2] = ["__ts_dynamic_global__", "__ts_dynamic__"];
/// The callee name of a computed member call, `obj[k]()`.
const TS_DYNAMIC_COMPUTED: &str = "__ts_dynamic_computed__";

/// Why an impact answer may miss users of the target. A missing reason
/// that applies would be a false "exact"; an extra one only lowers trust.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CompletenessReason {
    /// Calls or method calls named like the target that no edge places.
    UnresolvedRefs,
    /// Call-shaped names like the target inside macro tokens that no edge
    /// places (SPEC-w12 G1b). A placed one is an ordinary caller.
    MacroBoundary,
    /// The target is a trait-impl method, which dynamic or generic calls
    /// can reach without an edge.
    TraitDispatch,
    /// The index pass skipped `.rs` files, or the count is unknown.
    ParseSkippedFiles,
    /// A `pub` item of a lib, which code outside the indexed tree can call.
    ExternalUsersPossible,
    /// The index is stale against the tree (SPEC-w9 G2a): what it holds
    /// may not be what the change is walked over. [`crate::impact_many`]
    /// only.
    StaleIndex,
    /// Changed symbols the index does not hold, so no walk starts from
    /// them, counted. [`crate::impact_many`] only.
    UnindexedChanges,
    /// Target is a Go method reachable through structural interface satisfaction.
    InterfaceDispatch,
    /// Target name is referenced in a non-call value position (Go callback/func value).
    ValueReference,
    /// Source files were excluded by build constraints/tags.
    BuildExcluded,
    /// A workspace manifest changed without indexed symbol edits to walk.
    ManifestChanged,
    /// A non-literal `import()` / `require()` edge the resolver does not place.
    TypeScriptDynamicImport,
    /// A callee known only from ambient `.d.ts` or unindexed JS.
    TypeScriptAmbientTarget,
    /// The answer was cut to its node cap, so what it holds is a partial
    /// graph. A graph reply only.
    Truncated,
}

impl CompletenessReason {
    /// Every reason, in the fixed order of an answer.
    pub const ALL: [Self; 14] = [
        Self::UnresolvedRefs,
        Self::MacroBoundary,
        Self::TraitDispatch,
        Self::ParseSkippedFiles,
        Self::ExternalUsersPossible,
        Self::StaleIndex,
        Self::UnindexedChanges,
        Self::InterfaceDispatch,
        Self::ValueReference,
        Self::BuildExcluded,
        Self::ManifestChanged,
        Self::TypeScriptDynamicImport,
        Self::TypeScriptAmbientTarget,
        Self::Truncated,
    ];

    const TEXTS: &[(Self, &str)] = &[
        (Self::UnresolvedRefs, "unresolved_refs"),
        (Self::MacroBoundary, "macro_boundary"),
        (Self::TraitDispatch, "trait_dispatch"),
        (Self::ParseSkippedFiles, "parse_skipped_files"),
        (Self::ExternalUsersPossible, "external_users_possible"),
        (Self::StaleIndex, "stale_index"),
        (Self::UnindexedChanges, "unindexed_changes"),
        (Self::InterfaceDispatch, "interface_dispatch"),
        (Self::ValueReference, "value_reference"),
        (Self::BuildExcluded, "build_excluded"),
        (Self::ManifestChanged, "manifest_changed"),
        (Self::TypeScriptDynamicImport, "typescript_dynamic_import"),
        (Self::TypeScriptAmbientTarget, "typescript_ambient_target"),
        (Self::Truncated, "truncated"),
    ];

    /// The stable snake-case name.
    pub fn as_str(self) -> &'static str {
        Self::TEXTS
            .iter()
            .find(|(reason, _)| *reason == self)
            .expect("all CompletenessReason variants covered")
            .1
    }
}

/// One reason, with its count where it can be counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReasonCount {
    pub reason: CompletenessReason,
    pub count: Option<u64>,
}

/// How much a change to the target is likely to break.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Risk {
    Low,
    Medium,
    High,
    Critical,
    /// More users may be unseen than seen.
    Unknown,
}

impl Risk {
    /// The stable lowercase name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Critical => "critical",
            Self::Unknown => "unknown",
        }
    }
}

/// The reasons that apply to `target`, in [`CompletenessReason::ALL`]
/// order. The two diff reasons never apply to one target.
pub(crate) fn reasons(
    source: &impl ImpactSource,
    target: &SymbolFacts,
) -> Result<Vec<ReasonCount>, StoreError> {
    impact_reasons(source, std::slice::from_ref(target), &DiffState::default())
}

/// The reasons that apply to walking from all of `targets` at once, in
/// [`CompletenessReason::ALL`] order. Unresolved and macro-boundary refs
/// are summed over the targets' distinct names; trait dispatch and
/// external users apply when they apply to any target.
struct ReasonInputs {
    unresolved: i64,
    macro_args: i64,
    value_refs: i64,
    skipped: Option<u64>,
    build_excluded: Option<u64>,
    trait_dispatch: bool,
    interface_dispatch: bool,
    external_users: bool,
    ts_dynamic_import: bool,
    ts_ambient: bool,
}

pub fn reasons_of(
    source: &impl ImpactSource,
    targets: &[SymbolFacts],
    diff: &DiffState,
) -> Result<Vec<ReasonCount>, StoreError> {
    let inputs = collect_reason_inputs(source, targets)?;
    let mut out = Vec::new();
    for reason in CompletenessReason::ALL {
        if let Some(count) = eval_reason(reason, &inputs, diff) {
            out.push(ReasonCount { reason, count });
        }
    }
    Ok(out)
}

fn collect_reason_inputs(
    source: &impl ImpactSource,
    targets: &[SymbolFacts],
) -> Result<ReasonInputs, StoreError> {
    let names: BTreeSet<&str> = targets.iter().map(|target| target.name.as_str()).collect();
    let (unresolved, macro_args, value_refs) = sum_name_counts(source, &names)?;
    let placed_inbound = placed_macro_inbound(source, targets)?;
    Ok(ReasonInputs {
        unresolved,
        macro_args: macro_args.saturating_add(placed_inbound),
        value_refs,
        skipped: source.rs_skipped()?,
        build_excluded: source.build_excluded_for_targets(targets)?,
        trait_dispatch: has_trait_dispatch(targets),
        interface_dispatch: has_go_method(source, targets)?,
        external_users: has_external_users(source, targets)?,
        ts_dynamic_import: has_typescript_dynamic(source, targets)?,
        ts_ambient: has_typescript_ambient(source, targets),
    })
}

fn placed_macro_inbound(
    source: &impl ImpactSource,
    targets: &[SymbolFacts],
) -> Result<i64, StoreError> {
    let mut total = 0i64;
    for target in targets {
        total = total.saturating_add(
            i64::try_from(source.inbound_macro_arg_edges(target.id)?).unwrap_or(i64::MAX),
        );
    }
    Ok(total)
}

fn sum_name_counts(
    source: &impl ImpactSource,
    names: &BTreeSet<&str>,
) -> Result<(i64, i64, i64), StoreError> {
    source.name_counts(names)
}

fn eval_reason(
    reason: CompletenessReason,
    inputs: &ReasonInputs,
    diff: &DiffState,
) -> Option<Option<u64>> {
    eval_call_reason(reason, inputs)
        .or_else(|| eval_target_reason(reason, inputs))
        .or_else(|| eval_diff_reason(reason, diff))
        .flatten()
}

fn eval_call_reason(
    reason: CompletenessReason,
    inputs: &ReasonInputs,
) -> Option<Option<Option<u64>>> {
    Some(match reason {
        CompletenessReason::UnresolvedRefs => counted(inputs.unresolved),
        CompletenessReason::MacroBoundary => counted(inputs.macro_args),
        CompletenessReason::ValueReference => counted(inputs.value_refs),
        CompletenessReason::TraitDispatch => inputs.trait_dispatch.then_some(None),
        _ => return None,
    })
}

fn typescript_target_reason(
    reason: CompletenessReason,
    inputs: &ReasonInputs,
) -> Option<Option<Option<u64>>> {
    Some(match reason {
        CompletenessReason::TypeScriptDynamicImport => inputs.ts_dynamic_import.then_some(None),
        CompletenessReason::TypeScriptAmbientTarget => inputs.ts_ambient.then_some(None),
        _ => return None,
    })
}

fn eval_target_reason(
    reason: CompletenessReason,
    inputs: &ReasonInputs,
) -> Option<Option<Option<u64>>> {
    if let Some(ts) = typescript_target_reason(reason, inputs) {
        return Some(ts);
    }
    Some(match reason {
        CompletenessReason::InterfaceDispatch => inputs.interface_dispatch.then_some(None),
        CompletenessReason::ExternalUsersPossible => inputs.external_users.then_some(None),
        CompletenessReason::ParseSkippedFiles => skipped_count(inputs.skipped),
        CompletenessReason::BuildExcluded => inputs.build_excluded.filter(|&n| n > 0).map(Some),
        _ => return None,
    })
}

fn eval_diff_reason(reason: CompletenessReason, diff: &DiffState) -> Option<Option<Option<u64>>> {
    Some(match reason {
        CompletenessReason::StaleIndex => diff.stale_index.then_some(None),
        CompletenessReason::UnindexedChanges => {
            (diff.unindexed_changes > 0).then_some(Some(diff.unindexed_changes))
        }
        CompletenessReason::ManifestChanged => diff.manifest_changed.then_some(None),
        _ => return None,
    })
}

fn skipped_count(skipped: Option<u64>) -> Option<Option<u64>> {
    match skipped {
        None => Some(None),
        Some(0) => None,
        Some(count) => Some(Some(count)),
    }
}

fn has_trait_dispatch(targets: &[SymbolFacts]) -> bool {
    targets
        .iter()
        .any(|target| target.kind == "method" && target.trait_name.is_some())
}

fn has_go_method(source: &impl ImpactSource, targets: &[SymbolFacts]) -> Result<bool, StoreError> {
    for target in targets {
        if target.kind == "method" && is_go_file(source, &target.file)? {
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_external_users(
    source: &impl ImpactSource,
    targets: &[SymbolFacts],
) -> Result<bool, StoreError> {
    for target in targets {
        if target.package_workspace_private == Some(true) {
            continue;
        }
        if target.visibility == "public"
            && target.target_kind.as_deref() == Some("lib")
            && !is_go_internal_or_main(source, target)?
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn is_ts_ambient_path(path: &str) -> bool {
    path.ends_with(".d.ts")
        || path.ends_with(".d.mts")
        || path.ends_with(".d.cts")
        || path.ends_with(".js")
        || path.ends_with(".cjs")
        || path.ends_with(".mjs")
}

fn is_typescript_file(path: &str) -> bool {
    path.ends_with(".ts")
        || path.ends_with(".tsx")
        || path.ends_with(".mts")
        || path.ends_with(".cts")
}

fn ts_unresolved_any(source: &impl ImpactSource, names: &[&str]) -> Result<bool, StoreError> {
    for name in names {
        if source.unresolved_named(name)? > 0 {
            return Ok(true);
        }
    }
    Ok(false)
}

fn has_low_confidence_caller(
    source: &impl ImpactSource,
    targets: &[&SymbolFacts],
) -> Result<bool, StoreError> {
    for target in targets {
        if source
            .callers(target.id)?
            .iter()
            .any(|h| h.confidence < 1.0)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

/// A computed member call reaches a method or a class by any name, and a
/// free function only as a member of a module object. A function stored
/// in an object or array is a value reference, which has its own reason.
fn computed_call_reaches(
    source: &impl ImpactSource,
    targets: &[&SymbolFacts],
) -> Result<bool, StoreError> {
    if !ts_unresolved_any(source, &[TS_DYNAMIC_COMPUTED])? {
        return Ok(false);
    }
    if targets
        .iter()
        .any(|t| matches!(t.kind.as_str(), "method" | "class"))
    {
        return Ok(true);
    }
    let Some(uses) = source.ts_module_uses()? else {
        return Ok(true);
    };
    Ok(targets
        .iter()
        .any(|t| namespace::reachable(&uses, &t.name, &t.file)))
}

/// Code evaluated from text or a module named at run time reaches every
/// TypeScript target; so does a low-confidence caller of one. A computed
/// member call reaches only what [`computed_call_reaches`] says.
fn has_typescript_dynamic(
    source: &impl ImpactSource,
    targets: &[SymbolFacts],
) -> Result<bool, StoreError> {
    let ts_targets: Vec<_> = targets
        .iter()
        .filter(|t| is_typescript_file(&t.file))
        .collect();
    if ts_targets.is_empty() {
        return Ok(false);
    }
    if ts_unresolved_any(source, &TS_DYNAMIC_GLOBAL)?
        || has_low_confidence_caller(source, &ts_targets)?
    {
        return Ok(true);
    }
    computed_call_reaches(source, &ts_targets)
}

fn has_typescript_ambient(_source: &impl ImpactSource, targets: &[SymbolFacts]) -> bool {
    targets.iter().any(|t| is_ts_ambient_path(&t.file))
}

fn is_go_file(source: &impl ImpactSource, path: &str) -> Result<bool, StoreError> {
    if path.ends_with(".go") {
        return Ok(true);
    }
    Ok(source.file_lang(path)?.as_deref() == Some("go"))
}

fn is_go_internal_or_main(
    source: &impl ImpactSource,
    target: &SymbolFacts,
) -> Result<bool, StoreError> {
    if !is_go_file(source, &target.file)? {
        return Ok(false);
    }
    Ok(source.target_name(target.id)?.as_deref() == Some("main") || is_internal_path(&target.file))
}

fn is_internal_path(path: &str) -> bool {
    path.starts_with("internal/") || path.contains("/internal/")
}

/// `Some(Some(n))` for a positive count, else none.
fn counted(count: i64) -> Option<Option<u64>> {
    u64::try_from(count)
        .ok()
        .filter(|&count| count > 0)
        .map(Some)
}

/// The call graph holds calls, not reads of a value or uses of a type, so
/// only a function, a method or a class can be fully answered by it. A
/// module is a container: a change inside it is a change to the member
/// symbols it holds, each walked on its own.
fn is_callable_kind(kind: &str) -> bool {
    matches!(kind, "function" | "method" | "class" | "module")
}

/// [`reasons_of`] for a walk from `targets`: a target that is read rather
/// than called (a `const`, a `var`, a type, an enum, a struct, a trait)
/// adds `value_reference` with no count, unless value references name it
/// and it is already there with theirs.
pub(crate) fn impact_reasons(
    source: &impl ImpactSource,
    targets: &[SymbolFacts],
    diff: &DiffState,
) -> Result<Vec<ReasonCount>, StoreError> {
    let mut out = reasons_of(source, targets, diff)?;
    let read = targets.iter().any(|target| !is_callable_kind(&target.kind));
    if read
        && !out
            .iter()
            .any(|r| r.reason == CompletenessReason::ValueReference)
    {
        out.push(ReasonCount {
            reason: CompletenessReason::ValueReference,
            count: None,
        });
        out.sort_by_key(|r| order_of(r.reason));
    }
    Ok(out)
}

/// The place of `reason` in [`CompletenessReason::ALL`].
fn order_of(reason: CompletenessReason) -> usize {
    CompletenessReason::ALL
        .iter()
        .position(|known| *known == reason)
        .unwrap_or(CompletenessReason::ALL.len())
}

/// True when every reason is `external_users_possible`, so nothing inside
/// the indexed tree is unseen.
pub(crate) fn intra_repo_exact(reasons: &[ReasonCount]) -> bool {
    reasons
        .iter()
        .all(|reason| reason.reason == CompletenessReason::ExternalUsersPossible)
}

/// The first level that holds, in order: `critical` at 25 or more direct
/// users; `unknown` when unresolved plus macro-boundary refs reach
/// `max(1, direct)`; `high` at 10 direct or 50 total; `medium` at 3
/// direct or 10 total; else `low`. Tests are never counted.
pub(crate) fn risk(counts: &Counts, reasons: &[ReasonCount]) -> Risk {
    let unseen: u64 = reasons
        .iter()
        .filter(|reason| {
            matches!(
                reason.reason,
                CompletenessReason::UnresolvedRefs | CompletenessReason::MacroBoundary
            )
        })
        .filter_map(|reason| reason.count)
        .sum();
    if counts.direct >= 25 {
        Risk::Critical
    } else if unseen >= counts.direct.max(1) {
        Risk::Unknown
    } else if counts.direct >= 10 || counts.total >= 50 {
        Risk::High
    } else if counts.direct >= 3 || counts.total >= 10 {
        Risk::Medium
    } else {
        Risk::Low
    }
}

#[cfg(test)]
mod typescript_reason_tests {
    use super::{CompletenessReason, ReasonInputs, eval_target_reason};

    #[test]
    fn typescript_target_reasons_follow_input_flags() {
        let inputs = ReasonInputs {
            unresolved: 0,
            macro_args: 0,
            value_refs: 0,
            skipped: Some(0),
            build_excluded: None,
            trait_dispatch: false,
            interface_dispatch: false,
            external_users: false,
            ts_dynamic_import: true,
            ts_ambient: true,
        };
        assert_eq!(
            eval_target_reason(CompletenessReason::TypeScriptDynamicImport, &inputs),
            Some(Some(None))
        );
        assert_eq!(
            eval_target_reason(CompletenessReason::TypeScriptAmbientTarget, &inputs),
            Some(Some(None))
        );
    }

    #[test]
    fn ts_ambient_path_suffixes() {
        for path in ["a.d.ts", "a.d.mts", "a.d.cts", "a.js", "a.cjs", "a.mjs"] {
            assert!(super::is_ts_ambient_path(path), "{path}");
        }
        assert!(!super::is_ts_ambient_path("a.ts"));
        assert!(!super::is_ts_ambient_path("a.tsx"));
    }

    #[test]
    fn typescript_file_suffixes() {
        for path in ["a.ts", "a.tsx", "a.mts", "a.cts"] {
            assert!(super::is_typescript_file(path), "{path}");
        }
        assert!(!super::is_typescript_file("a.js"));
    }
}
