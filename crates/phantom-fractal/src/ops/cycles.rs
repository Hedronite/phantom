//! `fract cycles`: strongly connected components of the import or call
//! graph (SPEC-w22 G1a).
//!
//! A cycle is printed as its members in cycle order, rotated so the
//! lexicographically smallest name comes first, with the edges that witness
//! it inside the component. Both projections come from `edges`; nothing
//! here writes to the repository or the index.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use phantom_fractal_analyze::Csr;
use phantom_fractal_proto::{ErrorKind, LimitNote};
use phantom_fractal_store::{CallEdge, ModuleEdge, ModuleLabel, Store};
use serde::Serialize;

use super::budget::{Shed, Tokens, drop_last};
use super::{Failure, Reply, answer_limited, canonical_repo, open_index};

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

/// A name per dense index, and each name's dense index.
struct Labels {
    by_index: Vec<String>,
    index_of: HashMap<String, u32>,
}

impl Labels {
    /// Sorted and deduplicated, so index order is name order.
    fn new(mut names: Vec<String>) -> Self {
        names.sort();
        names.dedup();
        let index_of = names
            .iter()
            .enumerate()
            .map(|(index, name)| (name.clone(), index as u32))
            .collect();
        Self {
            by_index: names,
            index_of,
        }
    }

    fn index(&self, name: &str) -> Option<u32> {
        self.index_of.get(name).copied()
    }

    fn name(&self, index: u32) -> &str {
        self.by_index
            .get(index as usize)
            .map(String::as_str)
            .unwrap_or("")
    }
}

/// A projected graph: dense nodes and a confidence per edge.
struct Projection {
    labels: Labels,
    edges: Vec<(u32, u32, f64)>,
}

impl Projection {
    fn new(names: Vec<String>) -> Self {
        Self {
            labels: Labels::new(names),
            edges: Vec::new(),
        }
    }

    /// One edge, dropped when either name is unknown or it is a self-edge.
    fn push(&mut self, src: &str, dst: &str, confidence: f64) {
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

fn import_projection(edges: &[ModuleEdge], labels: &[ModuleLabel]) -> Projection {
    let mut projection = Projection::new(labels.iter().map(|label| label.path.clone()).collect());
    let path_of: HashMap<i64, &str> = labels
        .iter()
        .map(|label| (label.id, label.path.as_str()))
        .collect();
    for edge in edges {
        let (Some(src), Some(dst)) = (path_of.get(&edge.src_module), path_of.get(&edge.dst_module))
        else {
            continue;
        };
        projection.push(src, dst, edge.confidence);
    }
    projection
}

fn call_projection(edges: &[CallEdge]) -> Projection {
    let mut names = Vec::with_capacity(edges.len().saturating_mul(2));
    for edge in edges {
        names.push(edge.src_name.clone());
        names.push(edge.dst_name.clone());
    }
    let mut projection = Projection::new(names);
    for edge in edges {
        projection.push(&edge.src_name, &edge.dst_name, edge.confidence);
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

fn check_request(request: &CyclesRequest) -> Result<(), Failure> {
    if request
        .min_confidence
        .is_some_and(|value| !(0.0..=1.0).contains(&value))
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
        CyclesKind::Imports => {
            let labels = store.module_labels()?;
            let edges = store.import_module_edges()?;
            Ok(import_projection(&edges, &labels))
        }
        CyclesKind::Calls => {
            let edges =
                store.call_edges(request.min_confidence.unwrap_or(0.0), request.exclude_tests)?;
            Ok(call_projection(&edges))
        }
    }
}

/// Entry from `main` after argument parsing.
pub(crate) fn dispatch_cycles(request: &CyclesRequest) -> Result<Reply<CyclesResult>, Failure> {
    check_request(request)?;
    let repo = canonical_repo(&request.repo)?;
    let store = open_index(&repo)?;
    let projection = projection_for(request, &store)?;
    let graph = projection.csr();
    let components: Vec<Component> = phantom_fractal_analyze::cycles(&graph)
        .iter()
        .map(|member| projection.component(member))
        .collect();
    let count = components.len();
    let (limit, note) = limit_note(request.limit);
    let mut components = components;
    let truncated = components.len() > usize::try_from(limit).unwrap_or(usize::MAX);
    components.truncate(usize::try_from(limit).unwrap_or(usize::MAX));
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
