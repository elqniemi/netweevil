//! The transition graph between edge states in the form the hierarchy build
//! walks it.
//!
//! Every edge continues into every edge that leaves its head node, so the
//! successors of a state are the edges leaving its head and its
//! predecessors the edges entering its tail. Two edge lists per node hold
//! both directions of every transition in 20 bytes per edge, where an
//! explicit arc list needs several times that. The build reads nothing else
//! of the topology, which can be released once this graph exists.

use std::sync::atomic::{AtomicU32, Ordering};

use netweevil_core::{EdgeBasedTopology, TopologyBundle};
use rayon::prelude::*;

/// Edge states and their transitions, both ways.
pub(crate) struct StateGraph {
    tail: Vec<u32>,
    head: Vec<u32>,
    /// Edges leaving each node, in index order.
    out_first: Vec<u32>,
    out_edges: Vec<u32>,
    /// Edges entering each node, in index order.
    in_first: Vec<u32>,
    in_edges: Vec<u32>,
}

impl StateGraph {
    pub(crate) fn new(topology: &TopologyBundle) -> Self {
        // A topology without transitions has states but no arcs.
        let linked = topology.edge_based_topology != EdgeBasedTopology::default();
        let routing = &topology.edge_layers.routing;
        let tail = routing.iter().map(|edge| edge.from.0).collect::<Vec<_>>();
        let head = routing.iter().map(|edge| edge.to.0).collect::<Vec<_>>();
        let nodes = topology.nodes.len();
        let grouped = |key: &[u32]| {
            if linked {
                group_by_node(nodes, key)
            } else {
                (vec![0; nodes + 1], Vec::new())
            }
        };
        let ((out_first, out_edges), (in_first, in_edges)) =
            rayon::join(|| grouped(&tail), || grouped(&head));
        Self {
            tail,
            head,
            out_first,
            out_edges,
            in_first,
            in_edges,
        }
    }

    /// Number of edge states.
    pub(crate) fn len(&self) -> usize {
        self.tail.len()
    }

    /// States `state` continues into, ascending; contains `state` when the
    /// edge is a loop.
    pub(crate) fn successors(&self, state: usize) -> &[u32] {
        row(&self.out_first, &self.out_edges, self.head[state])
    }

    /// States that continue into `state`, ascending; contains `state` when
    /// the edge is a loop.
    pub(crate) fn predecessors(&self, state: usize) -> &[u32] {
        row(&self.in_first, &self.in_edges, self.tail[state])
    }

    /// Number of transitions between two different states.
    pub(crate) fn arc_count(&self) -> u64 {
        (0..self.len())
            .into_par_iter()
            .map(|state| {
                let successors = self.successors(state);
                let is_loop = !successors.is_empty() && self.tail[state] == self.head[state];
                successors.len() as u64 - u64::from(is_loop)
            })
            .sum()
    }

    /// Neighbours of `state` in either direction, ascending, without
    /// repetition and without `state` itself.
    pub(crate) fn neighbours(&self, state: usize) -> impl Iterator<Item = u32> + '_ {
        let mut left = self.successors(state).iter().copied().peekable();
        let mut right = self.predecessors(state).iter().copied().peekable();
        std::iter::from_fn(move || {
            let next = match (left.peek(), right.peek()) {
                (Some(&a), Some(&b)) => a.min(b),
                (Some(&a), None) => a,
                (None, Some(&b)) => b,
                (None, None) => return None,
            };
            left.next_if_eq(&next);
            right.next_if_eq(&next);
            Some(next)
        })
        .filter(move |&neighbour| neighbour as usize != state)
    }
}

fn row<'a>(first: &[u32], entries: &'a [u32], node: u32) -> &'a [u32] {
    let node = node as usize;
    &entries[first[node] as usize..first[node + 1] as usize]
}

/// Edges grouped by their node in `key`, in index order within a node.
fn group_by_node(node_count: usize, key: &[u32]) -> (Vec<u32>, Vec<u32>) {
    let mut first = vec![0_u32; node_count + 1];
    for &node in key {
        first[node as usize + 1] += 1;
    }
    for node in 0..node_count {
        first[node + 1] += first[node];
    }
    let mut cursor = first[..node_count].to_vec();
    let mut edges = vec![0_u32; key.len()];
    for (edge, &node) in key.iter().enumerate() {
        let slot = &mut cursor[node as usize];
        edges[*slot as usize] = edge as u32;
        *slot += 1;
    }
    (first, edges)
}

/// Rows handed to one task of [`fill_rows`].
const ROWS_PER_TASK: usize = 1 << 14;

/// Fills the rows of `entries` that the offsets `first` delimit, in
/// parallel: `fill` gets a row number and the row.
pub(super) fn fill_rows<T: Send>(
    first: &[u32],
    entries: &mut [T],
    fill: impl Fn(usize, &mut [T]) + Sync,
) {
    let rows = first.len() - 1;
    let mut rest = entries;
    let mut tasks = Vec::with_capacity(rows.div_ceil(ROWS_PER_TASK));
    for start in (0..rows).step_by(ROWS_PER_TASK) {
        let end = (start + ROWS_PER_TASK).min(rows);
        let (chunk, tail) =
            std::mem::take(&mut rest).split_at_mut((first[end] - first[start]) as usize);
        rest = tail;
        tasks.push((start..end, chunk));
    }
    tasks.into_par_iter().for_each(|(rows, mut chunk)| {
        for row in rows {
            let (slots, rest) =
                std::mem::take(&mut chunk).split_at_mut((first[row + 1] - first[row]) as usize);
            fill(row, slots);
            chunk = rest;
        }
    });
}

/// Values written from several threads, each slot by one of them.
pub(super) struct SharedCounts(Vec<AtomicU32>);

impl SharedCounts {
    pub(super) fn zeroed(len: usize) -> Self {
        Self((0..len).map(|_| AtomicU32::new(0)).collect())
    }

    pub(super) fn set(&self, index: usize, value: u32) {
        self.0[index].store(value, Ordering::Relaxed);
    }

    pub(super) fn into_vec(self) -> Vec<u32> {
        self.0.into_iter().map(AtomicU32::into_inner).collect()
    }
}
