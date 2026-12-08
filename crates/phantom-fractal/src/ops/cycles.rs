//! `fract cycles`: strongly connected components of the import or call
//! graph (SPEC-w22 G1a).
//!
//! A cycle is printed as its members in cycle order, rotated so the
//! lexicographically smallest name comes first, with the edges that witness
//! it inside the component. Both projections come from `edges`; nothing
//! here writes to the repository or the index.
//!
//! A node is keyed by its stored id, never by its name. Two crates in one
//! workspace both have a module whose path is `crate`, so a name-merged
//! graph would fuse two unrelated modules into a cycle that does not exist.
//! The name is for the printed reply only, and it carries the package
//! whenever a path is not unique.
use super::budget::{Shed, Tokens, drop_last};
use super::{Failure, Reply, answer_limited, canonical_repo, open_index};
use phantom_fractal_analyze::Csr;
use phantom_fractal_proto::{ErrorKind, LimitNote};
use phantom_fractal_store::{CallEdge, ModuleEdge, ModuleLabel, Store, TestFilter};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

/// Most components one reply lists. A larger `--limit` is used as this.
pub(crate) const CYCLES_LIMIT_CAP: u64 = 100;

/// Most witness edges one component lists.
pub(crate) const WITNESS_CAP: usize = 64;

/// Which graph to walk.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CyclesKind {
    /// Module to module, through import edges.
    Imports,
    /// Symbol to symbol, through call edges.
    Calls,
}

impl CyclesKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Imports => "imports",
            Self::Calls => "calls",
        }
    }

    /// `--kind` spelling, or nothing for an unknown one.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "imports" => Some(Self::Imports),
            "calls" => Some(Self::Calls),
            _ => None,
        }
    }

    /// [`parse`](Self::parse) with the usage failure a CLI wants.
    ///
    /// # Errors
    ///
    /// Returns a usage failure naming the accepted values when `text` is
    /// neither of them.
    pub(crate) fn parse_kind(text: &str) -> Result<Self, Failure> {
        Self::parse(text).ok_or_else(|| {
            Failure::new(
                ErrorKind::Usage,
                format!("cycles --kind must be imports or calls, not {text}"),
            )
        })
    }
}

/// Parsed request.
pub(crate) struct CyclesRequest {
    pub(crate) kind: CyclesKind,
    pub(crate) min_confidence: Option<f64>,
    pub(crate) exclude_tests: bool,
    pub(crate) limit: Option<u64>,
    pub(crate) max_tokens: Option<u64>,
    pub(crate) repo: PathBuf,
}

/// One witness edge, named at both ends.
#[derive(Clone, Serialize)]
pub(crate) struct WitnessEdge {
    src: String,
    dst: String,
    confidence: f64,
}

/// One component: its members and the edges that close it.
#[derive(Clone, Serialize)]
pub(crate) struct Component {
    size: usize,
    nodes: Vec<String>,
    edges: Vec<WitnessEdge>,
    #[serde(skip_serializing_if = "is_false")]
    truncated: bool,
}

fn is_false(flag: &bool) -> bool {
    !*flag
}

/// What `cycles` prints.
#[derive(Clone, Serialize)]
pub(crate) struct CyclesResult {
    kind: &'static str,
    /// Nodes the projection kept.
    nodes: usize,
    /// Edges the projection kept.
    edges: usize,
    /// Components found, before `--limit`.
    count: usize,
    components: Vec<Component>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_confidence: Option<f64>,
    #[serde(skip_serializing_if = "is_false", rename = "exclude_tests")]
    exclude_tests: bool,
    #[serde(skip_serializing_if = "is_false")]
    truncated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    tokens: Option<Tokens>,
}

impl Shed for CyclesResult {
    fn sheddable(&self) -> usize {
        self.components.len()
    }

    fn shed(&mut self, count: usize) {
        let before = self.components.len();
        let mut count = count;
        drop_last(&mut self.components, &mut count);
        if self.components.len() < before {
            self.truncated = true;
        }
    }

    fn set_tokens(&mut self, tokens: Tokens) {
        self.tokens = Some(tokens);
    }
}

/// A display name per dense index, and each stored id's dense index.
struct Labels {
    by_index: Vec<String>,
    index_of: HashMap<i64, u32>,
}

impl Labels {
    /// Sorted by name then id, so index order is name order and the walk is
    /// deterministic however the database returned the rows.
    fn new(mut nodes: Vec<(i64, String)>) -> Self {
        nodes.sort();
        nodes.dedup();
        let index_of = nodes
            .iter()
            .enumerate()
            .map(|(index, (id, _))| (*id, u32::try_from(index).unwrap_or(u32::MAX)))
            .collect();
        Self {
            by_index: nodes.into_iter().map(|(_, name)| name).collect(),
            index_of,
        }
    }

    fn index(&self, id: i64) -> Option<u32> {
        self.index_of.get(&id).copied()
    }

    fn name(&self, index: u32) -> &str {
        usize::try_from(index)
            .ok()
            .and_then(|at| self.by_index.get(at))
            .map(String::as_str)
            .unwrap_or("")
    }
}

/// A projected graph: dense nodes keyed by stored id, and a confidence per
/// edge.
struct Projection {
    labels: Labels,
    edges: Vec<(u32, u32, f64)>,
}

impl Projection {
    fn new(nodes: Vec<(i64, String)>) -> Self {
        Self {
            labels: Labels::new(nodes),
            edges: Vec::new(),
        }
    }

    /// One edge by stored id, dropped when either end is unknown or both are
    /// the same node.
    fn push(&mut self, src: i64, dst: i64, confidence: f64) {
        if src == dst {
            return;
        }
        let (Some(src), Some(dst)) = (self.labels.index(src), self.labels.index(dst)) else {
            return;
        };
        self.edges.push((src, dst, confidence));
    }

    fn csr(&self) -> Csr {
        let pairs: Vec<(u32, u32)> = self.edges.iter().map(|&(src, dst, _)| (src, dst)).collect();
        Csr::build(self.labels.by_index.len(), &pairs)
    }

    /// The in-component edges, sorted by both ends and deduplicated.
    fn inside(&self, member: &[u32]) -> Vec<(u32, u32, f64)> {
        let set: HashSet<u32> = member.iter().copied().collect();
        let mut inside: Vec<(u32, u32, f64)> = self
            .edges
            .iter()
            .copied()
            .filter(|(src, dst, _)| set.contains(src) && set.contains(dst))
            .collect();
        inside.sort_by_key(|&(src, dst, _)| (src, dst));
        inside.dedup_by(|a, b| a.0 == b.0 && a.1 == b.1);
        inside
    }

    /// One cycle, starting at the smallest name: each step takes the
    /// smallest unvisited successor inside the component. Members the walk
    /// cannot reach are appended in name order, so none is ever lost.
    fn ordered(&self, member: &[u32], inside: &[(u32, u32, f64)]) -> Vec<String> {
        let mut successors: HashMap<u32, Vec<u32>> = HashMap::new();
        for &(src, dst, _) in inside {
            successors.entry(src).or_default().push(dst);
        }
        for list in successors.values_mut() {
            list.sort_unstable();
            list.dedup();
        }
        let mut sorted = member.to_vec();
        sorted.sort_by_key(|&index| self.labels.name(index));
        let mut walked = Vec::with_capacity(member.len());
        let mut seen: HashSet<u32> = HashSet::new();
        let Some(&first) = sorted.first() else {
            return walked;
        };
        let mut at = first;
        loop {
            walked.push(self.labels.name(at).to_owned());
            seen.insert(at);
            let Some(next) = successors
                .get(&at)
                .and_then(|list| list.iter().copied().find(|next| !seen.contains(next)))
            else {
                break;
            };
            at = next;
        }
        for &index in &sorted {
            if !seen.contains(&index) {
                walked.push(self.labels.name(index).to_owned());
            }
        }
        walked
    }

    fn component(&self, member: &[u32]) -> Component {
        let inside = self.inside(member);
        let truncated = inside.len() > WITNESS_CAP;
        let edges = inside
            .iter()
            .take(WITNESS_CAP)
            .map(|&(src, dst, confidence)| WitnessEdge {
                src: self.labels.name(src).to_owned(),
                dst: self.labels.name(dst).to_owned(),
                confidence,
            })
            .collect();
        Component {
            size: member.len(),
            nodes: self.ordered(member, &inside),
            edges,
            truncated,
        }
    }
}

/// Appends `#<id>` to every name another node also holds, so the printed
/// reply never shows two nodes that read alike.
fn disambiguate(mut nodes: Vec<(i64, String)>) -> Vec<(i64, String)> {
    // An id reaches this list once per edge it touches, so collapse to one
    // row per id before counting names.
    nodes.sort();
    nodes.dedup_by_key(|(id, _)| *id);
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (_, name) in &nodes {
        *counts.entry(name.clone()).or_default() += 1;
    }
    nodes
        .into_iter()
        .map(|(id, name)| {
            if counts.get(&name).copied().unwrap_or(1) <= 1 {
                (id, name)
            } else {
                (id, format!("{name}#{id}"))
            }
        })
        .collect()
}

/// A display name per module id. A path only one module holds is the name;
/// a path several modules hold carries its package, so `crate` in two crates
/// of one workspace reads as `crate@alpha` and `crate@beta`.
fn module_names(labels: &[ModuleLabel]) -> Vec<(i64, String)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for label in labels {
        *counts.entry(label.path.clone()).or_default() += 1;
    }
    let named = labels
        .iter()
        .map(|label| {
            let shared = counts.get(&label.path).copied().unwrap_or(0) > 1;
            let name = if shared {
                format!("{}@{}", label.path, label.package)
            } else {
                label.path.clone()
            };
            (label.id, name)
        })
        .collect();
    disambiguate(named)
}

fn import_projection(edges: &[ModuleEdge], labels: &[ModuleLabel]) -> Projection {
    let mut projection = Projection::new(module_names(labels));
    for edge in edges {
        projection.push(edge.src_module, edge.dst_module, edge.confidence);
    }
    projection
}

fn call_projection(edges: &[CallEdge]) -> Projection {
    let mut names = Vec::with_capacity(edges.len().saturating_mul(2));
    for edge in edges {
        names.push((edge.src_id, edge.src_name.clone()));
        names.push((edge.dst_id, edge.dst_name.clone()));
    }
    let mut projection = Projection::new(disambiguate(names));
    for edge in edges {
        projection.push(edge.src_id, edge.dst_id, edge.confidence);
    }
    projection
}

fn limit_note(asked: Option<u64>) -> (u64, Option<LimitNote>) {
    let asked_value = asked.unwrap_or(CYCLES_LIMIT_CAP);
    if asked_value <= CYCLES_LIMIT_CAP {
        return (asked_value, None);
    }
    (
        CYCLES_LIMIT_CAP,
        Some(LimitNote {
            asked: asked_value,
            used: CYCLES_LIMIT_CAP,
        }),
    )
}

/// The first `limit` components, and whether any were dropped by the cap.
fn capped(mut components: Vec<Component>, limit: u64) -> (Vec<Component>, bool) {
    let keep = usize::try_from(limit).unwrap_or(usize::MAX);
    let truncated = components.len() > keep;
    components.truncate(keep);
    (components, truncated)
}

fn check_request(request: &CyclesRequest) -> Result<(), Failure> {
    if request
        .min_confidence
        .is_some_and(|value| value <= 0.0 || value > 1.0)
    {
        return Err(Failure::new(
            ErrorKind::Usage,
            "min-confidence must be above 0 and at most 1",
        ));
    }
    if matches!(request.limit, Some(0)) {
        return Err(Failure::new(ErrorKind::Usage, "limit must be at least 1"));
    }
    if matches!(request.max_tokens, Some(0)) {
        return Err(Failure::new(
            ErrorKind::Usage,
            "max-tokens must be at least 1",
        ));
    }
    Ok(())
}

fn projection_for(request: &CyclesRequest, store: &Store) -> Result<Projection, Failure> {
    match request.kind {
        CyclesKind::Imports => import_projection_for(store),
        CyclesKind::Calls => call_projection_for(request, store),
    }
}

/// The import graph: every module with its package context, then the edges
/// projected to modules.
fn import_projection_for(store: &Store) -> Result<Projection, Failure> {
    let labels = store.module_labels()?;
    let edges = store.import_module_edges()?;
    Ok(import_projection(&edges, &labels))
}

/// The call graph, filtered as the request asks.
fn call_projection_for(request: &CyclesRequest, store: &Store) -> Result<Projection, Failure> {
    let tests = if request.exclude_tests {
        TestFilter::ExcludeTests
    } else {
        TestFilter::KeepTests
    };
    let edges = store.call_edges(request.min_confidence.unwrap_or(0.0), tests)?;
    Ok(call_projection(&edges))
}

/// Entry from `main` after argument parsing.
///
/// # Errors
///
/// Returns a usage failure for an out-of-range request, and any store or
/// index failure raised while reading the graph.
pub(crate) fn dispatch_cycles(request: &CyclesRequest) -> Result<Reply<CyclesResult>, Failure> {
    check_request(request)?;
    let repo = canonical_repo(&request.repo)?;
    let store = open_index(&repo)?;
    let projection = projection_for(request, &store)?;
    let graph = projection.csr();
    let found: Vec<Component> = phantom_fractal_analyze::cycles(&graph)
        .iter()
        .map(|member| projection.component(member))
        .collect();
    let count = found.len();
    let (limit, note) = limit_note(request.limit);
    let (components, truncated) = capped(found, limit);
    let data = CyclesResult {
        kind: request.kind.as_str(),
        nodes: graph.len(),
        edges: projection.edges.len(),
        count,
        components,
        min_confidence: request.min_confidence,
        exclude_tests: request.exclude_tests,
        truncated,
        tokens: None,
    };
    answer_limited(data, &store, &repo, request.max_tokens, note)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn request(kind: CyclesKind) -> CyclesRequest {
        CyclesRequest {
            kind,
            min_confidence: None,
            exclude_tests: false,
            limit: None,
            max_tokens: None,
            repo: PathBuf::from("."),
        }
    }

    fn edge(src: &str, dst: &str) -> ModuleEdge {
        ModuleEdge {
            src_module: i64::from(src.as_bytes().first().copied().unwrap_or(b'0')),
            dst_module: i64::from(dst.as_bytes().first().copied().unwrap_or(b'0')),
            confidence: 1.0,
        }
    }

    fn json(data: &CyclesResult) -> Value {
        serde_json::to_value(data).unwrap_or(Value::Null)
    }

    /// A component over the dense indices `0..n` with the given edges.
    fn projection(n: u32, pairs: &[(u32, u32)]) -> Projection {
        let nodes = (0..n)
            .map(|index| (i64::from(index), format!("n{index}")))
            .collect();
        let mut built = Projection::new(nodes);
        for &(src, dst) in pairs {
            built.push(i64::from(src), i64::from(dst), 1.0);
        }
        built
    }

    #[test]
    fn kind_is_spelled_in_the_reply() {
        assert_eq!(CyclesKind::Imports.as_str(), "imports");
        assert_eq!(CyclesKind::Calls.as_str(), "calls");
        assert_eq!(CyclesKind::parse("calls"), Some(CyclesKind::Calls));
        assert_eq!(CyclesKind::parse("impl"), None);
        assert!(CyclesKind::parse_kind("imports").is_ok());
        assert!(CyclesKind::parse_kind("impl").is_err());
    }

    #[test]
    fn optional_flags_are_omitted_when_they_are_default() {
        let mut data = CyclesResult {
            kind: "imports",
            nodes: 0,
            edges: 0,
            count: 0,
            components: Vec::new(),
            min_confidence: None,
            exclude_tests: false,
            truncated: false,
            tokens: None,
        };
        let plain = json(&data);
        assert_eq!(plain.get("kind"), Some(&Value::from("imports")));
        assert!(plain.get("exclude_tests").is_none(), "{plain}");
        assert!(plain.get("truncated").is_none(), "{plain}");
        assert!(plain.get("min_confidence").is_none(), "{plain}");
        assert!(plain.get("tokens").is_none(), "{plain}");
        data.exclude_tests = true;
        data.truncated = true;
        data.min_confidence = Some(1.0);
        let set = json(&data);
        assert_eq!(set.get("exclude_tests"), Some(&Value::from(true)));
        assert_eq!(set.get("truncated"), Some(&Value::from(true)));
        assert_eq!(set.get("min_confidence"), Some(&Value::from(1.0)));
    }

    #[test]
    fn shedding_drops_from_the_end_and_flags_the_loss() {
        let component = Component {
            size: 2,
            nodes: vec!["a".to_owned()],
            edges: Vec::new(),
            truncated: false,
        };
        let mut data = CyclesResult {
            kind: "imports",
            nodes: 2,
            edges: 1,
            count: 2,
            components: vec![component.clone(), component],
            min_confidence: None,
            exclude_tests: false,
            truncated: false,
            tokens: None,
        };
        assert_eq!(data.sheddable(), 2);
        // Dropping nothing never claims a loss.
        data.shed(0);
        assert_eq!(data.components.len(), 2);
        assert!(!data.truncated, "an empty shed is not a truncation");
        data.shed(1);
        assert_eq!(data.components.len(), 1);
        assert!(data.truncated);
        data.set_tokens(Tokens::fixed(100, 10, 1));
        assert!(data.tokens.is_some(), "the budget is reported");
        // Asking for more than there is drops what there is.
        data.shed(9);
        assert!(data.components.is_empty());
        assert!(data.truncated);
    }

    #[test]
    fn inside_keeps_only_edges_with_both_ends_in_the_component() {
        let built = projection(3, &[(0, 1), (0, 1), (1, 0), (0, 2)]);
        let inside = built.inside(&[0, 1]);
        let pairs: Vec<(u32, u32)> = inside.iter().map(|&(src, dst, _)| (src, dst)).collect();
        // (0,2) leaves the component, and the repeated (0,1) collapses.
        assert_eq!(pairs, vec![(0, 1), (1, 0)]);
    }

    #[test]
    fn the_walk_follows_the_cycle_not_the_sorted_order() {
        // a -> c -> b -> a: name order is a, b, c but the cycle is a, c, b.
        let built = projection(3, &[(0, 2), (2, 1), (1, 0)]);
        let inside = built.inside(&[0, 1, 2]);
        assert_eq!(built.ordered(&[0, 1, 2], &inside), ["n0", "n2", "n1"]);
    }

    #[test]
    fn an_empty_component_has_no_members() {
        let built = projection(1, &[]);
        assert_eq!(built.ordered(&[], &[]), Vec::<String>::new());
    }

    #[test]
    fn members_the_walk_cannot_reach_are_appended() {
        // 0 -> 1 -> 0 is the cycle; 2 only feeds it, so it is unreachable
        // from 0 and must still be listed.
        let built = projection(3, &[(0, 1), (1, 0), (2, 0)]);
        let inside = built.inside(&[0, 1, 2]);
        assert_eq!(built.ordered(&[0, 1, 2], &inside), ["n0", "n1", "n2"]);
    }

    /// Nine nodes, all strongly connected: enough edges to cross the
    /// witness cap, and the exact edge count on both sides of it.
    fn dense(nodes: u32) -> Vec<(u32, u32)> {
        let mut pairs = Vec::new();
        for src in 0..nodes {
            for dst in 0..nodes {
                if src != dst {
                    pairs.push((src, dst));
                }
            }
        }
        pairs
    }

    #[test]
    fn the_witness_cap_is_exclusive_above_not_at() {
        let all = dense(9);
        let first = |count: usize| -> Vec<(u32, u32)> { all.iter().copied().take(count).collect() };
        let at = projection(9, &first(WITNESS_CAP));
        let over = projection(9, &first(WITNESS_CAP.saturating_add(1)));
        let member: Vec<u32> = (0..9).collect();
        let capped = at.component(&member);
        assert_eq!(capped.edges.len(), WITNESS_CAP);
        assert!(!capped.truncated, "exactly the cap is not truncation");
        let capped = over.component(&member);
        assert_eq!(capped.edges.len(), WITNESS_CAP);
        assert!(capped.truncated, "one past the cap is truncation");
    }

    #[test]
    fn the_component_limit_drops_the_overflow_and_says_so() {
        let component = || Component {
            size: 2,
            nodes: vec!["a".to_owned()],
            edges: Vec::new(),
            truncated: false,
        };
        let found = vec![component(), component(), component()];
        let (kept, truncated) = capped(found.clone(), 2);
        assert_eq!(kept.len(), 2);
        assert!(truncated);
        let (kept, truncated) = capped(found.clone(), 3);
        assert_eq!(kept.len(), 3);
        assert!(!truncated, "exactly the number found is not truncation");
        let (kept, truncated) = capped(found, 9);
        assert_eq!(kept.len(), 3);
        assert!(!truncated);
    }

    #[test]
    fn the_limit_asked_for_is_capped_at_the_constant() {
        let (used, note) = limit_note(None);
        assert_eq!(used, CYCLES_LIMIT_CAP);
        assert!(note.is_none());
        let (used, note) = limit_note(Some(20));
        assert_eq!(used, 20);
        assert!(note.is_none());
        let (used, note) = limit_note(Some(200));
        assert_eq!(used, CYCLES_LIMIT_CAP);
        assert_eq!(
            note.map(|note| (note.asked, note.used)),
            Some((200, CYCLES_LIMIT_CAP))
        );
    }

    #[test]
    fn an_out_of_range_request_is_refused() {
        let mut asked = request(CyclesKind::Imports);
        assert!(check_request(&asked).is_ok());
        asked.min_confidence = Some(0.0);
        assert!(check_request(&asked).is_err(), "zero confidence is refused");
        asked.min_confidence = Some(2.0);
        assert!(check_request(&asked).is_err(), "above one is refused");
        asked.min_confidence = Some(1.0);
        assert!(check_request(&asked).is_ok(), "exactly one is accepted");
        asked.min_confidence = Some(0.5);
        asked.limit = Some(0);
        assert!(check_request(&asked).is_err(), "a zero limit is refused");
        asked.limit = Some(1);
        asked.max_tokens = Some(0);
        assert!(check_request(&asked).is_err(), "a zero budget is refused");
        asked.max_tokens = Some(1);
        assert!(check_request(&asked).is_ok());
    }

    #[test]
    fn a_path_two_crates_share_carries_its_package() {
        let labels = vec![
            ModuleLabel {
                id: 1,
                path: "crate".to_owned(),
                package: "alpha".to_owned(),
                target: 1,
            },
            ModuleLabel {
                id: 2,
                path: "crate".to_owned(),
                package: "beta".to_owned(),
                target: 2,
            },
            ModuleLabel {
                id: 3,
                path: "crate::inner".to_owned(),
                package: "alpha".to_owned(),
                target: 1,
            },
        ];
        let names = module_names(&labels);
        assert_eq!(
            names,
            vec![
                (1, "crate@alpha".to_owned()),
                (2, "crate@beta".to_owned()),
                (3, "crate::inner".to_owned()),
            ]
        );
    }

    #[test]
    fn two_modules_that_still_read_alike_get_their_id() {
        let labels = vec![
            ModuleLabel {
                id: 7,
                path: "crate".to_owned(),
                package: "same".to_owned(),
                target: 1,
            },
            ModuleLabel {
                id: 8,
                path: "crate".to_owned(),
                package: "same".to_owned(),
                target: 2,
            },
        ];
        let names = module_names(&labels);
        assert_eq!(
            names,
            vec![
                (7, "crate@same#7".to_owned()),
                (8, "crate@same#8".to_owned())
            ]
        );
    }

    /// Two crates that each hold a module named `crate` must stay two nodes:
    /// a name-keyed graph would fuse them into one and report a cycle that
    /// is not there.
    #[test]
    fn same_named_modules_in_two_crates_do_not_form_a_cycle() {
        let labels = vec![
            ModuleLabel {
                id: 1,
                path: "crate".to_owned(),
                package: "alpha".to_owned(),
                target: 1,
            },
            ModuleLabel {
                id: 2,
                path: "crate".to_owned(),
                package: "beta".to_owned(),
                target: 2,
            },
        ];
        let edges = vec![edge("a", "b")];
        let built = import_projection(&edges, &labels);
        assert_eq!(built.labels.by_index.len(), 2, "two nodes, not one");
        let graph = built.csr();
        assert!(phantom_fractal_analyze::cycles(&graph).is_empty());
    }

    #[test]
    fn a_symbol_cycle_survives_the_call_projection() {
        let edges = vec![
            CallEdge {
                src_id: 1,
                dst_id: 2,
                confidence: 1.0,
                src_name: "a.rs::one".to_owned(),
                dst_name: "b.rs::two".to_owned(),
            },
            CallEdge {
                src_id: 2,
                dst_id: 1,
                confidence: 0.9,
                src_name: "b.rs::two".to_owned(),
                dst_name: "a.rs::one".to_owned(),
            },
        ];
        let built = call_projection(&edges);
        let graph = built.csr();
        let found = phantom_fractal_analyze::cycles(&graph);
        assert_eq!(found.len(), 1);
        let member = found.first().cloned().unwrap_or_default();
        assert_eq!(member.len(), 2);
        let component = built.component(&member);
        assert_eq!(component.size, 2);
        assert_eq!(component.nodes, ["a.rs::one", "b.rs::two"]);
        assert_eq!(component.edges.len(), 2);
    }

    #[test]
    fn a_self_call_is_not_a_cycle() {
        let edges = vec![CallEdge {
            src_id: 1,
            dst_id: 1,
            confidence: 1.0,
            src_name: "a.rs::one".to_owned(),
            dst_name: "a.rs::one".to_owned(),
        }];
        let built = call_projection(&edges);
        assert!(built.edges.is_empty(), "a self-edge is dropped");
        assert!(phantom_fractal_analyze::cycles(&built.csr()).is_empty());
    }

    #[test]
    fn import_edges_are_keyed_by_module_id_not_by_path() {
        let labels = vec![
            ModuleLabel {
                id: 10,
                path: "crate::a".to_owned(),
                package: "solo".to_owned(),
                target: 1,
            },
            ModuleLabel {
                id: 20,
                path: "crate::b".to_owned(),
                package: "solo".to_owned(),
                target: 1,
            },
        ];
        let edges = vec![
            ModuleEdge {
                src_module: 10,
                dst_module: 20,
                confidence: 1.0,
            },
            ModuleEdge {
                src_module: 20,
                dst_module: 10,
                confidence: 0.75,
            },
        ];
        let built = import_projection(&edges, &labels);
        let found = phantom_fractal_analyze::cycles(&built.csr());
        assert_eq!(found.len(), 1);
        let member = found.first().cloned().unwrap_or_default();
        let component = built.component(&member);
        assert_eq!(component.nodes, ["crate::a", "crate::b"]);
        assert_eq!(component.edges.len(), 2);
        assert_eq!(
            component.edges.first().map(|edge| edge.confidence),
            Some(1.0)
        );
    }
}
