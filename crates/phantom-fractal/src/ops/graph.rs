//! `graph`: the index as one [`lapis_graph::GraphSnapshot`], for a canvas.
//!
//! Files or symbols, with the stored edges between them. A focus returns
//! only its neighbourhood out to `--depth`; above the node cap the
//! highest-ranked nodes are kept and `truncated` is set. `generated_at` comes
//! from the index, never the clock, so an unchanged index serializes to the
//! same bytes.
//!
//! The reply's `data` is the snapshot's own fields, from the shared type, plus
//! the reply-level `exact` and `reasons`. It is true only when `reasons` is
//! empty, as for `impact`. An edge is `exact` only when the store scores it
//! 1.0 and its reason is not a dispatch tier: a dispatch reason names a
//! candidate or an interface method, not the code that runs.
use super::impact::{ReasonOut, reason_out};
use super::lookup::{Names, Query, Retry, current_index, lookup};
use super::{Failure, Reply, canonical_repo, fresh};
use lapis_graph::{GraphEdge, GraphNode, GraphSnapshot};
use phantom_fractal_analyze::{
    CompletenessReason, DiffState, Ranks, ReasonCount, rank as compute_rank, reasons_of,
};
use phantom_fractal_extract::{default_registry, diff_with};
use phantom_fractal_git::Base;
use phantom_fractal_proto::ErrorKind;
use phantom_fractal_store::{EdgeRow, GraphFile, GraphSymbol, Store, SymbolFacts};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
/// Nodes returned when no cap is asked for.
pub(crate) const MAX_NODES_DEFAULT: u64 = 2_000;
/// The most nodes a snapshot may keep, matching `SNAPSHOT_NODE_CAP`.
pub(crate) const MAX_NODES_MAX: u64 = 20_000;
/// Hops from a focus when `--depth` is not given.
pub(crate) const DEPTH_DEFAULT: u8 = 1;
/// The deepest neighbourhood `--depth` walks.
pub(crate) const DEPTH_MAX: u8 = 5;
/// The edge kinds a code graph is built from: the symbol-to-symbol ones.
const EDGE_KINDS: [&str; 3] = ["call", "impl", "embeds"];
/// Reasons that reach a target through a dispatch tier. `interface-method`
/// names the interface's method, not the method that runs, so a 1.0 edge of
/// that reason is not exact and the reply's `interface_dispatch` carries the
/// uncertainty. `unique-method` (0.5 Rust, 0.70 Go) and `embedded-method`
/// (0.95 Go) are never stored at 1.0 today; they stay here as a guard, so a
/// tier change cannot quietly make one exact.
const DISPATCH_REASONS: [&str; 3] = ["unique-method", "interface-method", "embedded-method"];
/// The instant `generated_at` carries when the index has no git head.
const NO_INDEX_TIME: &str = "1970-01-01T00:00:00Z";
/// Which nodes the graph lists.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) enum GraphKind {
    /// One node per indexed file, edges aggregated between files.
    #[default]
    File,
    /// One node per indexed symbol, with the stored edges.
    Symbol,
}
impl GraphKind {
    /// The kind named `text`, as the command and the tool spell it.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        match text {
            "file" => Some(Self::File),
            "symbol" => Some(Self::Symbol),
            _ => None,
        }
    }
}
/// What `graph` is asked for.
pub(crate) struct GraphRequest {
    pub(crate) kind: GraphKind,
    /// An indexed file path, or a symbol as `show` takes it. When given,
    /// only its neighbourhood out to `depth` is returned.
    pub(crate) focus: Option<String>,
    /// Hops in both directions from `focus`. Ignored without one.
    pub(crate) depth: u8,
    /// The most nodes returned. Above it the highest-ranked are kept.
    pub(crate) max_nodes: u64,
    /// The indexed tree.
    pub(crate) repo: PathBuf,
}
/// `data` of a successful `graph`: the snapshot's own fields, flattened, then
/// the reply-level verdict.
#[derive(Serialize)]
pub(crate) struct GraphResult {
    #[serde(flatten)]
    graph: GraphSnapshot,
    /// True only when `reasons` is empty.
    exact: bool,
    reasons: Vec<ReasonOut>,
}
/// One node before it becomes a [`GraphNode`].
struct Node {
    id: String,
    path: Option<String>,
    title: String,
    kind: String,
    lang: Option<String>,
    rank: Option<f64>,
    /// The symbol row, for a symbol node.
    symbol: Option<i64>,
    /// The file row, for a file node and for a symbol node's file.
    file: Option<i64>,
}
/// One edge before it becomes a [`GraphEdge`].
struct Edge {
    src: String,
    dst: String,
    exact: bool,
    confidence: Option<f64>,
    reasons: Option<Vec<String>>,
    weight: Option<u32>,
}
/// The whole index at one granularity: nodes, edges, and the neighbourhood
/// walks use.
struct Universe {
    kind: GraphKind,
    nodes: BTreeMap<String, Node>,
    edges: Vec<Edge>,
    adjacent: BTreeMap<String, BTreeSet<String>>,
    /// Symbol row id to node id, for focus resolution.
    by_symbol: BTreeMap<i64, String>,
}
impl Universe {
    /// Every file or every symbol of `store`, and the stored symbol edges
    /// between them, ranked by the analyze crate's own PageRank.
    fn load(store: &Store, names: &Names, kind: GraphKind) -> Result<Self, Failure> {
        let ranks = compute_rank(store)?;
        let files = store.graph_files()?;
        let symbols = store.graph_symbols()?;
        let by_id: BTreeMap<i64, &GraphSymbol> =
            symbols.iter().map(|symbol| (symbol.id, symbol)).collect();
        let (nodes, by_symbol) = nodes(kind, &files, &symbols, names, &ranks);
        let edges = edges(kind, store, &by_id)?;
        Ok(Self {
            kind,
            adjacent: adjacency(&edges),
            nodes,
            edges,
            by_symbol,
        })
    }
    /// The node `text` names, as `show` takes a symbol and a path names a file.
    fn resolve(
        &self,
        store: &Store,
        names: &Names,
        text: &str,
        repo: &Path,
    ) -> Result<String, Failure> {
        match self.kind {
            GraphKind::File => self.resolve_file(text),
            GraphKind::Symbol => self.resolve_symbol(store, names, text, repo),
        }
    }
    fn resolve_file(&self, text: &str) -> Result<String, Failure> {
        let path = text.strip_prefix("./").unwrap_or(text);
        if self.nodes.contains_key(path) {
            return Ok(path.to_owned());
        }
        Err(Failure::new(
            ErrorKind::NotFound,
            "no indexed file has that path",
        ))
    }
    fn resolve_symbol(
        &self,
        store: &Store,
        names: &Names,
        text: &str,
        repo: &Path,
    ) -> Result<String, Failure> {
        if let Some(id) = store.symbol_by_stable_key(text)?
            && let Some(node) = self.by_symbol.get(&id)
        {
            return Ok(node.clone());
        }
        let query = Query {
            repo,
            text,
            retry: Retry::Verb("graph"),
        };
        let found = lookup(store, names, &query)?;
        self.by_symbol
            .get(&found.id)
            .cloned()
            .ok_or_else(|| Failure::new(ErrorKind::NotFound, "the symbol is not in this index"))
    }
    /// The nodes within `depth` hops of `start` in either direction, and the
    /// edges between them, or the whole graph without a start.
    fn region<'a>(&'a self, start: Option<&'a str>, depth: u8) -> (Vec<&'a Node>, Vec<&'a Edge>) {
        let Some(start) = start else {
            return (self.nodes.values().collect(), self.edges.iter().collect());
        };
        let seen = self.walk(start, depth);
        let edges = self
            .edges
            .iter()
            .filter(|edge| seen.contains(edge.src.as_str()) && seen.contains(edge.dst.as_str()))
            .collect();
        let nodes = seen.iter().filter_map(|id| self.nodes.get(*id)).collect();
        (nodes, edges)
    }
    /// Every node within `depth` hops of `start`, `start` included.
    fn walk<'a>(&'a self, start: &'a str, depth: u8) -> BTreeSet<&'a str> {
        let mut seen: BTreeSet<&str> = BTreeSet::from([start]);
        let mut frontier: VecDeque<(&str, u8)> = VecDeque::from([(start, 0)]);
        while let Some((id, hops)) = frontier.pop_front() {
            if hops == depth {
                continue;
            }
            for next in self.adjacent.get(id).into_iter().flatten() {
                if seen.insert(next.as_str()) {
                    frontier.push_back((next.as_str(), hops + 1));
                }
            }
        }
        seen
    }
}
/// The file or symbol nodes of `kind`, and the symbol id to node id map.
fn nodes(
    kind: GraphKind,
    files: &[GraphFile],
    symbols: &[GraphSymbol],
    names: &Names,
    ranks: &Ranks,
) -> (BTreeMap<String, Node>, BTreeMap<i64, String>) {
    let file_rank: BTreeMap<i64, f64> = ranks.files.iter().copied().collect();
    let symbol_rank: BTreeMap<i64, f64> = ranks.symbols.iter().copied().collect();
    let mut out = BTreeMap::new();
    let mut by_symbol = BTreeMap::new();
    match kind {
        GraphKind::File => {
            for file in files {
                out.insert(
                    file.path.clone(),
                    Node {
                        id: file.path.clone(),
                        path: Some(file.path.clone()),
                        title: file.path.clone(),
                        kind: "file".to_owned(),
                        lang: Some(file.lang.clone()),
                        rank: file_rank.get(&file.id).copied(),
                        symbol: None,
                        file: Some(file.id),
                    },
                );
            }
        }
        GraphKind::Symbol => {
            for symbol in symbols {
                by_symbol.insert(symbol.id, symbol.stable_key.clone());
                out.insert(
                    symbol.stable_key.clone(),
                    Node {
                        id: symbol.stable_key.clone(),
                        path: Some(symbol.path.clone()),
                        title: names.display_of(symbol.id, &symbol.path, &symbol.name),
                        kind: symbol.kind.clone(),
                        lang: Some(symbol.lang.clone()),
                        rank: symbol_rank.get(&symbol.id).copied(),
                        symbol: Some(symbol.id),
                        file: Some(symbol.file_id),
                    },
                );
            }
        }
    }
    (out, by_symbol)
}
/// The edges of `kind`: one per stored symbol edge, or one per file pair.
fn edges(
    kind: GraphKind,
    store: &Store,
    by_id: &BTreeMap<i64, &GraphSymbol>,
) -> Result<Vec<Edge>, Failure> {
    match kind {
        GraphKind::Symbol => symbol_edges(store, by_id),
        GraphKind::File => file_edges(store, by_id),
    }
}
/// Every stored symbol-to-symbol edge, as one graph edge each.
fn symbol_edges(store: &Store, by_id: &BTreeMap<i64, &GraphSymbol>) -> Result<Vec<Edge>, Failure> {
    let mut out = Vec::new();
    for row in symbol_edge_rows(store)? {
        let Some((source, target)) = pair(by_id, &row) else {
            continue;
        };
        let exact = edge_is_exact(row.confidence, &row.reason);
        out.push(Edge {
            src: source.stable_key.clone(),
            dst: target.stable_key.clone(),
            exact,
            confidence: Some(row.confidence),
            reasons: (!exact).then(|| vec![row.reason.clone()]),
            weight: None,
        });
    }
    Ok(out)
}
/// The stored symbol edges between two distinct files, one bundle per pair.
fn file_edges(store: &Store, by_id: &BTreeMap<i64, &GraphSymbol>) -> Result<Vec<Edge>, Failure> {
    let mut bundles: BTreeMap<(String, String), Edge> = BTreeMap::new();
    for row in symbol_edge_rows(store)? {
        let Some((source, target)) = pair(by_id, &row) else {
            continue;
        };
        if source.file_id == target.file_id {
            continue;
        }
        let bundle = bundles
            .entry((source.path.clone(), target.path.clone()))
            .or_insert_with(|| Edge {
                src: source.path.clone(),
                dst: target.path.clone(),
                exact: false,
                confidence: None,
                reasons: None,
                weight: Some(0),
            });
        bundle.weight = bundle.weight.map(|weight| weight + 1);
        let exact = edge_is_exact(row.confidence, &row.reason);
        bundle.exact |= exact;
        if !exact {
            bundle
                .reasons
                .get_or_insert_with(Vec::new)
                .push(row.reason.clone());
        }
    }
    Ok(bundles.into_values().map(sorted_reasons).collect())
}
/// One file edge with its reasons deduplicated and sorted.
fn sorted_reasons(mut edge: Edge) -> Edge {
    edge.reasons = edge.reasons.map(|mut reasons| {
        reasons.sort();
        reasons.dedup();
        reasons
    });
    edge
}
/// The two symbols of a stored edge, when the index holds both.
fn pair<'a>(
    by_id: &'a BTreeMap<i64, &'a GraphSymbol>,
    row: &EdgeRow,
) -> Option<(&'a GraphSymbol, &'a GraphSymbol)> {
    Some((*by_id.get(&row.src_id)?, *by_id.get(&row.dst_id)?))
}
/// Every stored symbol-to-symbol edge row, over the graph's edge kinds.
fn symbol_edge_rows(store: &Store) -> Result<Vec<EdgeRow>, Failure> {
    let mut out = Vec::new();
    for kind in EDGE_KINDS {
        // Every stored edge of these kinds joins two symbols: call edges come
        // from the resolver's symbol refs, impl and embeds links from symbol
        // rows, so no module endpoint can appear here.
        out.extend(store.edges_of_kind(kind)?);
    }
    Ok(out)
}
/// Undirected adjacency over `edges`.
fn adjacency(edges: &[Edge]) -> BTreeMap<String, BTreeSet<String>> {
    let mut adjacent: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for edge in edges {
        adjacent
            .entry(edge.src.clone())
            .or_default()
            .insert(edge.dst.clone());
        adjacent
            .entry(edge.dst.clone())
            .or_default()
            .insert(edge.src.clone());
    }
    adjacent
}
/// The graph of the index at `request.repo`, with its `meta`.
pub(crate) fn graph(request: &GraphRequest) -> Result<Reply<GraphResult>, Failure> {
    checked(request)?;
    let (store, names) = current_index(&request.repo)?;
    let root = canonical_repo(&request.repo)?;
    let meta = fresh::meta(&root, &store)?;
    let result = answer(&store, &names, &root, request, meta.stale)?;
    Ok(Reply::with_meta(result, meta))
}

/// The reply `data` for an index whose `meta` is already read.
fn answer(
    store: &Store,
    names: &Names,
    root: &Path,
    request: &GraphRequest,
    stale: bool,
) -> Result<GraphResult, Failure> {
    let universe = Universe::load(store, names, request.kind)?;
    let start = focus(&universe, store, names, request.focus.as_deref(), root)?;
    let (nodes, edges) = universe.region(start.as_deref(), request.depth);
    let (nodes, edges, truncated) = capped(nodes, edges, request.max_nodes);
    let reasons = completeness(store, root, request.kind, &nodes, stale, truncated)?;
    let exact = reasons.is_empty();
    let graph = snapshot(root, store, &nodes, &edges, truncated);
    Ok(GraphResult {
        graph,
        exact,
        reasons: reasons.into_iter().map(reason_out).collect(),
    })
}

/// The node `focus` names, when one was asked for.
fn focus(
    universe: &Universe,
    store: &Store,
    names: &Names,
    text: Option<&str>,
    root: &Path,
) -> Result<Option<String>, Failure> {
    text.map(|text| universe.resolve(store, names, text, root))
        .transpose()
}
/// `--depth` and `--max-nodes` out of range are usage.
fn checked(request: &GraphRequest) -> Result<(), Failure> {
    if !(1..=DEPTH_MAX).contains(&request.depth) {
        return Err(Failure::new(ErrorKind::Usage, "depth must be 1 to 5"));
    }
    if !(1..=MAX_NODES_MAX).contains(&request.max_nodes) {
        return Err(Failure::new(
            ErrorKind::Usage,
            "max_nodes must be 1 to 20000",
        ));
    }
    Ok(())
}
/// The region cut to `max_nodes`, busiest first, with the edges between the
/// kept nodes. The third value is true when the cut happened.
fn capped<'a>(
    mut nodes: Vec<&'a Node>,
    mut edges: Vec<&'a Edge>,
    max_nodes: u64,
) -> (Vec<&'a Node>, Vec<&'a Edge>, bool) {
    let cap = usize::try_from(max_nodes).unwrap_or(usize::MAX);
    let truncated = nodes.len() > cap;
    if truncated {
        nodes.sort_by(|a, b| {
            b.rank
                .unwrap_or(0.0)
                .total_cmp(&a.rank.unwrap_or(0.0))
                .then_with(|| a.id.cmp(&b.id))
        });
        nodes.truncate(cap);
        let kept: BTreeSet<&str> = nodes.iter().map(|node| node.id.as_str()).collect();
        edges.retain(|edge| kept.contains(edge.src.as_str()) && kept.contains(edge.dst.as_str()));
    }
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    edges.sort_by(|a, b| edge_order(a, b));
    (nodes, edges, truncated)
}
/// Edges by source, then target, then reason, confidence and weight.
fn edge_order(a: &Edge, b: &Edge) -> std::cmp::Ordering {
    a.src
        .cmp(&b.src)
        .then_with(|| a.dst.cmp(&b.dst))
        .then_with(|| a.reasons.cmp(&b.reasons))
        .then_with(|| {
            a.confidence
                .unwrap_or(0.0)
                .total_cmp(&b.confidence.unwrap_or(0.0))
        })
        .then_with(|| a.weight.cmp(&b.weight))
}
/// Why the graph may be incomplete: the completeness reasons over every
/// symbol the returned nodes cover, the diff reasons on a stale index, and
/// `truncated` when the cap cut it.
fn completeness(
    store: &Store,
    root: &Path,
    kind: GraphKind,
    nodes: &[&Node],
    stale: bool,
    truncated: bool,
) -> Result<Vec<ReasonCount>, Failure> {
    let diff = diff_state(root, store, stale);
    let facts = facts(store, nodes, kind)?;
    let mut reasons = reasons_of(store, &facts, &diff)?;
    let (calls, macros, placed_macros) = origin_counts(store, kind, nodes, &facts)?;
    reasons = with_counts(reasons, calls, macros.saturating_add(placed_macros));
    if truncated {
        reasons.push(ReasonCount {
            reason: CompletenessReason::Truncated,
            count: None,
        });
    }
    Ok(reasons)
}

/// The unplaced refs the region makes, which `reasons_of` does not see: it
/// reads the caller side, the refs that name a region symbol. A file-level ref
/// (a const initialiser call) belongs to a file region too.
fn origin_counts(
    store: &Store,
    kind: GraphKind,
    nodes: &[&Node],
    facts: &[SymbolFacts],
) -> Result<(i64, i64, i64), Failure> {
    let symbols: BTreeSet<i64> = facts.iter().map(|facts| facts.id).collect();
    let names: BTreeSet<&str> = facts.iter().map(|facts| facts.name.as_str()).collect();
    let files: BTreeSet<i64> = match kind {
        GraphKind::File => nodes.iter().filter_map(|node| node.file).collect(),
        GraphKind::Symbol => BTreeSet::new(),
    };
    let (calls, macros) = store.unplaced_refs_from(&symbols, &files, &names)?;
    let placed =
        i64::try_from(store.placed_macro_arg_edges_in_region(&symbols)?).unwrap_or(i64::MAX);
    Ok((calls, macros, placed))
}
/// `reasons` with `calls` added to `unresolved_refs` and `macros` to
/// `macro_boundary`, kept in [`CompletenessReason::ALL`] order.
fn with_counts(mut reasons: Vec<ReasonCount>, calls: i64, macros: i64) -> Vec<ReasonCount> {
    for (reason, count) in [
        (CompletenessReason::UnresolvedRefs, calls),
        (CompletenessReason::MacroBoundary, macros),
    ] {
        let Some(add) = u64::try_from(count).ok().filter(|count| *count > 0) else {
            continue;
        };
        match reasons.iter_mut().find(|entry| entry.reason == reason) {
            Some(entry) => entry.count = entry.count.map(|count| count.saturating_add(add)),
            None => reasons.push(ReasonCount {
                reason,
                count: Some(add),
            }),
        }
    }
    reasons.sort_by_key(|entry| {
        CompletenessReason::ALL
            .iter()
            .position(|reason| *reason == entry.reason)
            .unwrap_or(usize::MAX)
    });
    reasons
}
/// The snapshot `data` carries, with `degree` counted within the region.
fn snapshot(
    root: &Path,
    store: &Store,
    nodes: &[&Node],
    edges: &[&Edge],
    truncated: bool,
) -> GraphSnapshot {
    let mut degree: BTreeMap<&str, u32> = BTreeMap::new();
    for edge in edges {
        *degree.entry(edge.src.as_str()).or_insert(0) += 1;
        *degree.entry(edge.dst.as_str()).or_insert(0) += 1;
    }
    GraphSnapshot {
        generated_at: generated_at(root, store),
        vault: label(root),
        truncated,
        nodes: nodes
            .iter()
            .map(|node| graph_node(node, degree.get(node.id.as_str()).copied()))
            .collect(),
        edges: edges.iter().map(|edge| graph_edge(edge)).collect(),
    }
}
fn graph_node(node: &Node, degree: Option<u32>) -> GraphNode {
    GraphNode {
        id: node.id.clone(),
        path: node.path.clone(),
        title: node.title.clone(),
        domain: None,
        kind: Some(node.kind.clone()),
        degree: degree.unwrap_or(0),
        dangling: false,
        x: None,
        y: None,
        lang: node.lang.clone(),
        rank: node.rank,
    }
}
fn graph_edge(edge: &Edge) -> GraphEdge {
    GraphEdge {
        src: edge.src.clone(),
        dst: edge.dst.clone(),
        dst_raw: None,
        resolved: true,
        exact: Some(edge.exact),
        confidence: edge.confidence,
        reasons: edge.reasons.clone(),
        weight: edge.weight,
    }
}
/// True only when the store asserts the dependency: confidence 1.0 and a
/// reason that is not a dispatch tier.
fn edge_is_exact(confidence: f64, reason: &str) -> bool {
    confidence == 1.0 && !DISPATCH_REASONS.contains(&reason)
}
/// The stored facts of every symbol the returned nodes cover, which the
/// completeness reasons are evaluated over: the symbols themselves at symbol
/// granularity, and every symbol of the returned files at file granularity.
fn facts(store: &Store, nodes: &[&Node], kind: GraphKind) -> Result<Vec<SymbolFacts>, Failure> {
    let all = store.symbol_facts_all()?;
    Ok(match kind {
        GraphKind::Symbol => {
            let ids: BTreeSet<i64> = nodes.iter().filter_map(|node| node.symbol).collect();
            all.into_iter()
                .filter(|facts| ids.contains(&facts.id))
                .collect()
        }
        GraphKind::File => {
            let paths: BTreeSet<&str> = nodes
                .iter()
                .filter_map(|node| node.path.as_deref())
                .collect();
            all.into_iter()
                .filter(|facts| paths.contains(facts.file.as_str()))
                .collect()
        }
    })
}
/// What the work tree changed against HEAD that the index does not hold.
/// Only a stale index is diffed; anything unreadable leaves `stale_index`
/// alone rather than failing the read.
fn diff_state(root: &Path, store: &Store, stale: bool) -> DiffState {
    let mut state = DiffState {
        stale_index: stale,
        ..DiffState::default()
    };
    if !stale {
        return state;
    }
    let Ok(registry) = default_registry() else {
        return state;
    };
    let Ok(Some(diff)) = diff_with(root, &Base::Head, &registry) else {
        return state;
    };
    let unindexed = diff
        .changed
        .iter()
        .filter(|symbol| matches!(store.symbol_by_stable_key(&symbol.key), Ok(None)))
        .count();
    state.unindexed_changes = u64::try_from(unindexed).unwrap_or(u64::MAX);
    state.manifest_changed = diff.manifest_changed;
    state
}
/// The repo label replies already use: the tree's directory name.
fn label(root: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| ".".to_owned())
}
/// The index's own time: the committer time of the commit the last pass
/// stored. Not the clock, so an unchanged index serializes the same bytes.
fn generated_at(root: &Path, store: &Store) -> String {
    let Ok(Some(head)) = store.index_head() else {
        return NO_INDEX_TIME.to_owned();
    };
    match phantom_fractal_git::commit_time(root, &head) {
        Ok(Some(seconds)) => iso8601(seconds),
        _ => NO_INDEX_TIME.to_owned(),
    }
}
/// `YYYY-MM-DDTHH:MM:SSZ` in UTC for unix `seconds`, the shape Lapis writes.
fn iso8601(seconds: i64) -> String {
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3_600,
        rest / 60 % 60,
        rest % 60
    )
}
/// The proleptic Gregorian date of `days` since 1970-01-01 (Hinnant's
/// `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { year + 1 } else { year }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso8601_matches_known_instants() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso8601(1_700_000_000), "2023-11-14T22:13:20Z");
        assert_eq!(iso8601(1_750_000_000), "2025-06-15T15:06:40Z");
        assert_eq!(iso8601(-86_400), "1969-12-31T00:00:00Z");
    }

    #[test]
    fn kinds_parse_their_names_only() {
        assert!(matches!(GraphKind::parse("file"), Some(GraphKind::File)));
        assert!(matches!(
            GraphKind::parse("symbol"),
            Some(GraphKind::Symbol)
        ));
        assert!(GraphKind::parse("files").is_none());
    }

    #[test]
    fn out_of_range_arguments_are_usage() {
        for (depth, max_nodes) in [(0, 2_000), (DEPTH_MAX + 1, 2_000), (1, 0)] {
            let request = GraphRequest {
                kind: GraphKind::File,
                focus: None,
                depth,
                max_nodes,
                repo: PathBuf::new(),
            };
            assert!(checked(&request).is_err(), "{depth} {max_nodes}");
        }
    }

    #[test]
    fn the_vault_label_is_the_tree_directory() {
        assert_eq!(label(Path::new("/a/b/notes")), "notes");
        assert_eq!(label(Path::new("/")), ".");
    }

    /// Hinnant's inverse, so every day can be checked against it.
    fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
        let y = if month <= 2 { year - 1 } else { year };
        let era = if y >= 0 { y } else { y - 399 } / 400;
        let yoe = (y - era * 400) as u64;
        let mp = if month > 2 { month - 3 } else { month + 9 } as u64;
        let doy = (153 * mp + 2) / 5 + u64::from(day) - 1;
        let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
        era * 146_097 + doe as i64 - 719_468
    }

    #[test]
    fn civil_days_round_trip_over_three_millennia() {
        // Before 0000-03-01 the era term goes negative, so the range starts
        // well before it.
        let start = days_from_civil(-1000, 1, 1);
        let end = days_from_civil(2100, 12, 31);
        for days in start..=end {
            let (year, month, day) = civil_from_days(days);
            assert_eq!(days_from_civil(year, month, day), days, "{days}");
        }
    }

    #[test]
    fn a_dispatch_tier_is_never_exact() {
        assert!(edge_is_exact(1.0, "path-exact"));
        assert!(edge_is_exact(1.0, "local"));
        assert!(!edge_is_exact(1.0, "interface-method"));
        assert!(!edge_is_exact(0.95, "local"));
    }
}
