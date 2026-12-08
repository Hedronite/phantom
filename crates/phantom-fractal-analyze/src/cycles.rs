//! Strongly connected components over a compact CSR graph.
//!
//! A cycle in the call or import graph is an SCC of size two or more. The
//! graph arrives as a flat edge list, is packed once into compressed
//! sparse row form, and is walked by Tarjan's algorithm with an explicit
//! frame stack, so a deeply nested graph costs heap rather than call
//! depth and cannot overflow the thread's stack.
//!
//! Everything here is deterministic: nodes are visited in index order and
//! each node's successors keep the order the caller gave them. Every slot
//! is read through `get`/`get_mut` rather than indexing, so a malformed
//! edge can only lose itself, never read or write outside the packed
//! arrays.

/// A directed graph in compressed sparse row form.
#[derive(Debug, Clone)]
pub struct Csr {
    /// `offsets[n]` is `targets.len()`; `offsets[i]` starts node `i`.
    offsets: Vec<u32>,
    /// Each edge's destination, grouped by source.
    targets: Vec<u32>,
}

impl Csr {
    /// One pass over `edges` counts the out-degree, a prefix sum turns the
    /// counts into offsets, and a second pass fills `targets`. Edges that
    /// name a node outside `0..nodes` are dropped.
    #[must_use]
    pub fn build(nodes: usize, edges: &[(u32, u32)]) -> Self {
        let kept: Vec<(u32, u32)> = edges
            .iter()
            .copied()
            .filter(|&(src, dst)| fits(nodes, src, dst))
            .collect();
        let offsets = offsets_of(nodes, &kept);
        let targets = targets_of(&offsets, &kept);
        Self { offsets, targets }
    }

    /// The node count the graph was built for.
    #[must_use]
    pub fn len(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    /// The graph has no node at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// `node`'s successors, in the order the edges were given. A node index
    /// outside the graph answers with none.
    #[must_use]
    pub fn successors(&self, node: u32) -> &[u32] {
        let at = usize::try_from(node).ok().unwrap_or(usize::MAX);
        let Some(start) = self.offsets.get(at) else {
            return &[];
        };
        let Some(end) = self.offsets.get(at.saturating_add(1)) else {
            return &[];
        };
        let (start, end) = (
            usize::try_from(*start).unwrap_or(usize::MAX),
            usize::try_from(*end).unwrap_or(usize::MAX),
        );
        self.targets.get(start..end).unwrap_or(&[])
    }
}

/// True when both ends name a node the graph has.
fn fits(nodes: usize, src: u32, dst: u32) -> bool {
    usize::try_from(src).is_ok_and(|src| src < nodes)
        && usize::try_from(dst).is_ok_and(|dst| dst < nodes)
}

/// Add one to `slot`, or nothing when the index is outside `slots`.
fn bump(slots: &mut [u32], index: usize) {
    if let Some(slot) = slots.get_mut(index) {
        *slot = slot.saturating_add(1);
    }
}

/// `offsets[i]` is where node `i`'s successors start; `offsets[nodes]` is
/// the edge count.
fn offsets_of(nodes: usize, edges: &[(u32, u32)]) -> Vec<u32> {
    let mut offsets = vec![0u32; nodes.saturating_add(1)];
    for &(src, _) in edges {
        bump(
            &mut offsets,
            usize::try_from(src).unwrap_or(usize::MAX).saturating_add(1),
        );
    }
    for node in 1..=nodes {
        let Some(previous) = offsets.get(node.saturating_sub(1)).copied() else {
            continue;
        };
        if let Some(slot) = offsets.get_mut(node) {
            *slot = slot.saturating_add(previous);
        }
    }
    offsets
}

/// Each node's destinations, written into the slot its offset reserves.
fn targets_of(offsets: &[u32], edges: &[(u32, u32)]) -> Vec<u32> {
    let mut cursor = offsets.to_vec();
    let total = offsets.last().copied().unwrap_or(0);
    let mut targets = vec![0u32; usize::try_from(total).unwrap_or(usize::MAX)];
    for &(src, dst) in edges {
        let at = usize::try_from(src).unwrap_or(usize::MAX);
        let Some(slot) = cursor.get(at).copied() else {
            continue;
        };
        let slot = usize::try_from(slot).unwrap_or(usize::MAX);
        if let Some(cell) = targets.get_mut(slot) {
            *cell = dst;
            bump(&mut cursor, at);
        }
    }
    targets
}

/// One entry of the explicit Tarjan call stack.
struct Frame {
    node: u32,
    next: usize,
}

/// Tarjan's bookkeeping, kept in one place so the walk itself reads as a
/// loop and no function carries more than a handful of arguments.
struct Tarjan {
    index: Vec<u32>,
    low: Vec<u32>,
    on_stack: Vec<bool>,
    pending: Vec<u32>,
    frames: Vec<Frame>,
    found: Vec<Vec<u32>>,
    next_index: u32,
}

impl Tarjan {
    fn new(nodes: usize) -> Self {
        Self {
            index: vec![u32::MAX; nodes],
            low: vec![0u32; nodes],
            on_stack: vec![false; nodes],
            pending: Vec::new(),
            frames: Vec::new(),
            found: Vec::new(),
            next_index: 0,
        }
    }

    fn slot(node: u32) -> Option<usize> {
        usize::try_from(node).ok()
    }

    fn low_of(&self, node: u32) -> u32 {
        Self::slot(node)
            .and_then(|at| self.low.get(at).copied())
            .unwrap_or(0)
    }

    fn set_low(&mut self, node: u32, value: u32) {
        if let Some(slot) = Self::slot(node).and_then(|at| self.low.get_mut(at)) {
            *slot = value;
        }
    }

    fn index_of(&self, node: u32) -> u32 {
        Self::slot(node)
            .and_then(|at| self.index.get(at).copied())
            .unwrap_or(u32::MAX)
    }

    /// Start `node`: give it the next index, a matching lowlink, push it on
    /// the pending stack, and open a frame for it.
    fn open(&mut self, node: u32) {
        let Some(at) = Self::slot(node) else {
            return;
        };
        let assigned = self.next_index;
        self.next_index = self.next_index.saturating_add(1);
        if let Some(slot) = self.index.get_mut(at) {
            *slot = assigned;
        }
        if let Some(slot) = self.low.get_mut(at) {
            *slot = assigned;
        }
        self.pending.push(node);
        if let Some(slot) = self.on_stack.get_mut(at) {
            *slot = true;
        }
        self.frames.push(Frame { node, next: 0 });
    }

    /// Walk from `root` until its component closes and the frames unwind.
    fn walk(&mut self, graph: &Csr, root: u32) {
        self.open(root);
        while let Some(frame) = self.frames.last_mut() {
            let node = frame.node;
            let successors = graph.successors(node);
            if let Some(&next) = successors.get(frame.next) {
                frame.next += 1;
                if self.index_of(next) == u32::MAX {
                    self.open(next);
                } else if Self::slot(next)
                    .and_then(|at| self.on_stack.get(at).copied())
                    .unwrap_or(false)
                {
                    let low = self.low_of(node).min(self.low_of(next));
                    self.set_low(node, low);
                }
                continue;
            }
            self.close_frame(node);
        }
    }

    /// Pop `node`'s frame, fold its lowlink into its parent's, and take its
    /// component off the pending stack when it is a root.
    fn close_frame(&mut self, node: u32) {
        self.frames.pop();
        if let Some(parent) = self.frames.last() {
            let low = self.low_of(parent.node).min(self.low_of(node));
            self.set_low(parent.node, low);
        }
        if self.low_of(node) == self.index_of(node) {
            let member = self.take_component(node);
            self.found.push(member);
        }
    }

    /// The component whose root is `node`, popped in one go.
    fn take_component(&mut self, node: u32) -> Vec<u32> {
        let mut member = Vec::new();
        while let Some(popped) = self.pending.pop() {
            if let Some(slot) = Self::slot(popped).and_then(|at| self.on_stack.get_mut(at)) {
                *slot = false;
            }
            member.push(popped);
            if popped == node {
                break;
            }
        }
        member
    }
}

/// Every strongly connected component, each as its member indices.
///
/// Components come back in the order Tarjan closes them, and a node's
/// members in the order they were popped, which is the reverse of their
/// discovery. [`cycles`] normalises both for output.
#[must_use]
pub fn components(graph: &Csr) -> Vec<Vec<u32>> {
    let nodes = graph.len();
    let mut tarjan = Tarjan::new(nodes);
    for root in 0..nodes {
        let node = u32::try_from(root).unwrap_or(u32::MAX);
        if tarjan.index_of(node) == u32::MAX {
            tarjan.walk(graph, node);
        }
    }
    tarjan.found
}

/// The components that are cycles: SCCs of two or more nodes.
///
/// Each is normalised: members ascending, and the components ordered by
/// their smallest member, so the same graph always prints the same way.
#[must_use]
pub fn cycles(graph: &Csr) -> Vec<Vec<u32>> {
    let mut found: Vec<Vec<u32>> = components(graph)
        .into_iter()
        .filter(|member| member.len() >= 2)
        .map(|mut member| {
            member.sort_unstable();
            member
        })
        .collect();
    found.sort_unstable();
    found
}

#[cfg(test)]
mod cycle_tests {
    use super::*;

    #[test]
    fn a_two_node_cycle_is_one_component() {
        let graph = Csr::build(2, &[(0, 1), (1, 0)]);
        assert_eq!(cycles(&graph), vec![vec![0, 1]]);
    }

    #[test]
    fn a_self_loop_is_not_a_cycle_of_two() {
        let graph = Csr::build(1, &[(0, 0)]);
        assert!(cycles(&graph).is_empty());
    }

    #[test]
    fn a_chain_has_no_cycle() {
        let graph = Csr::build(3, &[(0, 1), (1, 2)]);
        assert!(cycles(&graph).is_empty());
    }

    #[test]
    fn a_three_node_cycle_and_an_acyclic_tail() {
        let graph = Csr::build(5, &[(0, 1), (1, 2), (2, 0), (2, 3), (3, 4)]);
        assert_eq!(cycles(&graph), vec![vec![0, 1, 2]]);
    }

    #[test]
    fn two_disjoint_cycles_are_ordered_by_their_smallest_member() {
        let graph = Csr::build(6, &[(4, 5), (5, 4), (0, 1), (1, 0)]);
        assert_eq!(cycles(&graph), vec![vec![0, 1], vec![4, 5]]);
    }

    #[test]
    fn nested_cycles_are_one_component() {
        // 0 -> 1 -> 2 -> 0 and 1 -> 3 -> 1 share nodes, so they are one SCC.
        let graph = Csr::build(4, &[(0, 1), (1, 2), (2, 0), (1, 3), (3, 1)]);
        assert_eq!(cycles(&graph), vec![vec![0, 1, 2, 3]]);
    }

    #[test]
    fn only_indices_below_the_node_count_fit() {
        // `2` is the first index the two-node graph does not have, so the
        // bound is exclusive: an inclusive one would accept it.
        assert!(fits(2, 0, 0));
        assert!(fits(2, 1, 1));
        assert!(!fits(2, 2, 0), "a source at the count does not fit");
        assert!(!fits(2, 0, 2), "a destination at the count does not fit");
        assert!(!fits(2, 9, 0));
        assert!(!fits(2, 0, 9));
        assert!(!fits(0, 0, 0), "an empty graph has no node 0");
    }

    #[test]
    fn out_of_range_edges_are_dropped() {
        // `1` is in range; `2` is exactly one past the two-node graph, on
        // the source side and then on the destination side, and `9` is far
        // past it. An inclusive bound would keep `2` and write outside the
        // packed arrays.
        let graph = Csr::build(2, &[(0, 1), (1, 9), (9, 0), (2, 0), (0, 2)]);
        assert!(cycles(&graph).is_empty());
        assert_eq!(graph.successors(0), &[1]);
        assert_eq!(graph.successors(1), &[] as &[u32]);
        // A node index one past the end answers with no successors.
        assert_eq!(graph.successors(2), &[] as &[u32]);
    }

    #[test]
    fn a_graph_with_nodes_is_not_empty() {
        assert!(!Csr::build(1, &[]).is_empty());
        assert!(!Csr::build(2, &[(0, 1)]).is_empty());
        assert!(Csr::build(0, &[]).is_empty());
    }

    #[test]
    fn an_empty_graph_has_no_cycle() {
        let graph = Csr::build(0, &[]);
        assert!(graph.is_empty());
        assert_eq!(graph.len(), 0);
        assert!(cycles(&graph).is_empty());
    }

    /// A path long enough that a recursive Tarjan would exhaust the default
    /// stack: the walk must stay on the heap and still find the cycle.
    #[test]
    fn a_deep_graph_does_not_overflow_the_stack() {
        const NODES: u32 = 200_000;
        let mut edges = Vec::with_capacity(usize::try_from(NODES).unwrap_or(0));
        for node in 0..NODES - 1 {
            edges.push((node, node + 1));
        }
        edges.push((NODES - 1, NODES - 2));
        let graph = Csr::build(usize::try_from(NODES).unwrap_or(0), &edges);
        let found = cycles(&graph);
        assert_eq!(found.len(), 1);
        let first = found.first().cloned().unwrap_or_default();
        assert_eq!(first.len(), 2);
        assert_eq!(first, [NODES - 2, NODES - 1]);
    }

    #[test]
    fn successors_keep_the_edge_order() {
        let graph = Csr::build(3, &[(0, 2), (0, 1)]);
        assert_eq!(graph.successors(0), &[2, 1]);
        assert_eq!(graph.successors(2), &[] as &[u32]);
    }
}
