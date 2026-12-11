//! Exact re-customization of a hierarchy after a few edges change.
//!
//! Customization gives every arc `a = x -> y` the value
//! `min(base(a), min over lower triangles x -> v -> y of w(x -> v) + w(v -> y))`,
//! where every triangle middle `v` ranks below both endpoints. An arc's
//! value can therefore change only when its base weight changes or the value
//! of one of its triangle children changes. When some edges get a new cost
//! (or close), only base arcs of transitions into or out of those edges
//! change. Starting from the old customization, this module recomputes
//! exactly those arcs and then, in increasing order of their lower
//! endpoint's rank, every arc a changed value can reach. Each recomputed
//! arc uses the full formula over children that are already final, so every
//! weight equals what a complete customization of the new metric produces.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use netweevil_core::{
    CCH_WEIGHT_INFINITY, Column, CompiledProfileBundle, DatasetAccelerationBundle, TopologyBundle,
    add_cch_weights,
};
use netweevil_profile::{CostBaseArcs, ServiceAreaMetric};

use crate::*;

/// A hierarchy arc by its position in the ranked weights.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct RankedArc {
    is_downward: bool,
    position: u64,
}

/// The ranked hierarchy of `metrics`, which differs from the metric
/// `base_graph` was built for only on `changed_edges`. `topology` must have
/// the edges `base_graph` was built from, and the turn costs of all other
/// transitions must be unchanged.
pub(crate) fn recustomize_changed_edges(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    base_graph: &RoutingGraph,
    changed_edges: &[u32],
) -> Option<RankedCch> {
    let base = base_graph.acceleration.as_deref()?;
    let transitions = touched_transitions(topology, base_graph, changed_edges);
    let weights = recustomize_transitions(
        topology,
        metrics,
        None,
        base.source.as_ref(),
        base.ranked.weight_columns(),
        &transitions,
    );
    Some(base.ranked.with_weights(weights.upward, weights.downward))
}

/// The transitions into and out of `changed_edges` whose weight can differ
/// from the one in `base_graph`. Edges the base graph cannot route on keep
/// infinite base arcs, so only its incoming edges and other changed edges
/// can lead into a changed edge with a new weight; the latter are found as
/// transitions out of those edges.
pub(crate) fn touched_transitions(
    topology: &TopologyBundle,
    base_graph: &RoutingGraph,
    changed_edges: &[u32],
) -> Vec<(u32, u32)> {
    let transitions = &topology.edge_based_topology;
    let mut touched = Vec::with_capacity(changed_edges.len() * 6);
    for &edge in changed_edges {
        let from = topology.routing_edge(edge as usize).from.0;
        touched.extend(
            base_graph
                .incoming_edges(from as usize)
                .iter()
                .map(|&previous| (previous, edge)),
        );
        touched.extend(
            transitions.edge_transition_edges[transitions.edge_transition_first_out[edge as usize]
                as usize
                ..transitions.edge_transition_first_out[edge as usize + 1] as usize]
                .iter()
                .map(|&next| (edge, next)),
        );
    }
    touched
}

/// Arc weights from [`recustomize_transitions`].
pub(crate) struct RecustomizedWeights {
    pub(crate) upward: Column<u32>,
    pub(crate) downward: Column<u32>,
    /// A changed weight is too large to encode, which makes both arrays
    /// unusable.
    pub(crate) overflow: bool,
}

/// Arc weights of `metrics` from those of a customization that differs from
/// it only in the costs of the transitions `touched`. `metric` tells which
/// weight set it is (see [`CostBaseArcs::new`]). Only the memory pages that
/// hold changed weights are copied when the base weights are mapped.
pub(crate) fn recustomize_transitions(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    metric: Option<ServiceAreaMetric>,
    source: &DatasetAccelerationBundle,
    (upward, downward): (&Column<u32>, &Column<u32>),
    touched: &[(u32, u32)],
) -> RecustomizedWeights {
    if touched.is_empty() {
        return RecustomizedWeights {
            upward: upward.clone(),
            downward: downward.clone(),
            overflow: false,
        };
    }
    let base_arcs = CostBaseArcs::new(topology, metrics, metric);
    let (mut upward, mut downward) = (upward.private_copy(), downward.private_copy());
    let mut overflow = false;

    // The arc `tail -> head` (ranks) as a ranked position: upward when the
    // head ranks higher.
    let arc = |tail: u32, head: u32| -> Option<RankedArc> {
        let arc = HierarchyArc::between(source, tail, head)?;
        Some(RankedArc {
            is_downward: !arc.is_upward(),
            position: arc.position as u64,
        })
    };

    let mut queue = BinaryHeap::<Reverse<(u32, RankedArc, u32, u32)>>::new();
    let mut queued = [
        vec![0_u64; upward.len().div_ceil(64)],
        vec![0_u64; downward.len().div_ceil(64)],
    ];
    let mut enqueue = |queue: &mut BinaryHeap<_>, tail: u32, head: u32| {
        if tail == head {
            return;
        }
        let Some(target) = arc(tail, head) else {
            return;
        };
        let bits = &mut queued[usize::from(target.is_downward)];
        let (word, bit) = ((target.position / 64) as usize, target.position % 64);
        if bits[word] & (1 << bit) == 0 {
            bits[word] |= 1 << bit;
            queue.push(Reverse((tail.min(head), target, tail, head)));
        }
    };

    let rank = |edge: u32| source.edge_rank[edge as usize];
    for &(edge, next) in touched {
        enqueue(&mut queue, rank(edge), rank(next));
    }

    while let Some(Reverse((_, target, tail, head))) = queue.pop() {
        let mut value = base_arcs.base_weight(
            source.edge_order[tail as usize] as usize,
            source.edge_order[head as usize] as usize,
        );
        // Lower triangles `tail -> middle -> head` with middle below both.
        for &middle in &source.downward_head[source.downward_out_range(tail as usize)] {
            if middle >= head {
                continue;
            }
            let Some(right) = source.upward_position(middle, head) else {
                continue;
            };
            let left = source
                .downward_position(tail, middle)
                .expect("downward arc is in its head's row");
            let (left_weight, right_weight) = (downward[left], upward[right]);
            if left_weight == CCH_WEIGHT_INFINITY || right_weight == CCH_WEIGHT_INFINITY {
                continue;
            }
            value = value.min(add_cch_weights(left_weight, right_weight));
        }
        let weights = if target.is_downward {
            &mut downward
        } else {
            &mut upward
        };
        if weights[target.position as usize] == value {
            continue;
        }
        weights[target.position as usize] = value;
        overflow |= value == netweevil_core::CCH_WEIGHT_OVERFLOW;
        if target.is_downward {
            // `tail -> head` is the left child of `tail -> y` for every
            // upward arc `head -> y`.
            for &y in &source.upward_head[source.upward_range(head as usize)] {
                enqueue(&mut queue, tail, y);
            }
        } else {
            // `tail -> head` is the right child of `x -> head` for every
            // downward arc `x -> tail`.
            for &x in &source.downward_tail[source.downward_range(tail as usize)] {
                enqueue(&mut queue, x, head);
            }
        }
    }
    RecustomizedWeights {
        upward: upward.freeze(),
        downward: downward.freeze(),
        overflow,
    }
}

#[cfg(test)]
pub(crate) mod tests;
