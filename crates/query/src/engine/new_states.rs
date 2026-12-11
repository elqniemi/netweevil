//! Weights of the arcs of new edges in an extended hierarchy
//! ([`HierarchyExtension`]).
//!
//! The states of new edges rank above every imported state, so the weights
//! between imported states are final before this runs. The weight from a new
//! edge to an imported state is the cost of the cheapest climb to it, which
//! one pass over the climbed states in rank order finds; the other direction
//! works the same way along downward arcs. Arcs between two new edges take
//! the best of the direct turn, the imported states that both reach, and the
//! new edges that rank below both. Every weight equals the one that a full
//! customization of the extended hierarchy gives.

use netweevil_core::{
    CCH_WEIGHT_INFINITY, CCH_WEIGHT_OVERFLOW, Column, CompiledProfileBundle, HierarchyExtension,
    TopologyBundle, add_cch_weights,
};
use netweevil_profile::{CostBaseArcs, ServiceAreaMetric};
use rayon::prelude::*;
use rustc_hash::FxHashMap;

/// The weights of the extended hierarchy of `extension` from those of its
/// base hierarchy, for the costs of `metrics` (see [`CostBaseArcs::new`] for
/// `metric`). `None` when a weight is too large to encode.
pub(crate) fn customize_new_states(
    extension: &HierarchyExtension,
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    metric: Option<ServiceAreaMetric>,
    (upward, downward): (&Column<u32>, &Column<u32>),
) -> Option<(Column<u32>, Column<u32>)> {
    let hierarchy = extension.hierarchy.as_ref();
    let base_arcs = CostBaseArcs::new(topology, metrics, metric);
    let first = extension.first_state;
    let count = extension.incoming.len();
    let edge_of = |rank: u32| hierarchy.edge_order[rank as usize] as usize;
    let (mut upward, mut downward) = extension.weights(upward, downward);

    // Costs of the climbs from (`forward`) and towards each new edge, aligned
    // with the ranks of `outgoing` and `incoming`.
    let climbs = |spaces: &[Vec<u32>], forward: bool| {
        spaces
            .par_iter()
            .enumerate()
            .map(|(offset, ranks)| {
                let edge = first as usize + offset;
                let position = ranks
                    .iter()
                    .enumerate()
                    .map(|(position, &rank)| (rank, position as u32))
                    .collect::<FxHashMap<_, _>>();
                let mut costs = ranks
                    .iter()
                    .map(|&rank| {
                        if forward {
                            base_arcs.base_weight(edge, edge_of(rank))
                        } else {
                            base_arcs.base_weight(edge_of(rank), edge)
                        }
                    })
                    .collect::<Vec<_>>();
                for (index, &middle) in ranks.iter().enumerate() {
                    let cost = costs[index];
                    if cost == CCH_WEIGHT_INFINITY {
                        continue;
                    }
                    let (range, heads, weights) = if forward {
                        (
                            hierarchy.upward_range(middle as usize),
                            &hierarchy.upward_head,
                            &upward,
                        )
                    } else {
                        (
                            hierarchy.downward_range(middle as usize),
                            &hierarchy.downward_tail,
                            &downward,
                        )
                    };
                    for arc in range {
                        let higher = heads[arc];
                        if higher >= first {
                            break;
                        }
                        let slot = &mut costs[position[&higher] as usize];
                        *slot = (*slot).min(add_cch_weights(cost, weights[arc]));
                    }
                }
                costs
            })
            .collect::<Vec<_>>()
    };
    let from_new = climbs(&extension.outgoing, true);
    let to_new = climbs(&extension.incoming, false);

    let mut between = vec![CCH_WEIGHT_INFINITY; count * count];
    between
        .par_chunks_mut(count.max(1))
        .enumerate()
        .for_each(|(from, row)| {
            let out = extension.outgoing[from]
                .iter()
                .copied()
                .zip(from_new[from].iter().copied())
                .filter(|&(_, cost)| cost != CCH_WEIGHT_INFINITY)
                .collect::<FxHashMap<_, _>>();
            for (to, slot) in row.iter_mut().enumerate() {
                if from == to {
                    continue;
                }
                let mut best = base_arcs.base_weight(first as usize + from, first as usize + to);
                for (rank, &cost) in extension.incoming[to].iter().zip(&to_new[to]) {
                    if cost != CCH_WEIGHT_INFINITY
                        && let Some(&before) = out.get(rank)
                    {
                        best = best.min(add_cch_weights(before, cost));
                    }
                }
                *slot = best;
            }
        });
    for middle in 0..count {
        for from in middle + 1..count {
            let before = between[from * count + middle];
            if before == CCH_WEIGHT_INFINITY {
                continue;
            }
            for to in middle + 1..count {
                if from != to {
                    let through = add_cch_weights(before, between[middle * count + to]);
                    let slot = &mut between[from * count + to];
                    *slot = (*slot).min(through);
                }
            }
        }
    }

    let mut overflow = false;
    let mut set = |tail: u32, head: u32, weight: u32| {
        if weight == CCH_WEIGHT_INFINITY {
            return;
        }
        overflow |= weight == CCH_WEIGHT_OVERFLOW;
        if tail < head {
            let position = hierarchy.upward_position(tail, head);
            upward[position.expect("arc of a new state")] = weight;
        } else {
            let position = hierarchy.downward_position(tail, head);
            downward[position.expect("arc of a new state")] = weight;
        }
    };
    for offset in 0..count {
        let state = first + offset as u32;
        for (&rank, &cost) in extension.outgoing[offset].iter().zip(&from_new[offset]) {
            set(state, rank, cost);
        }
        for (&rank, &cost) in extension.incoming[offset].iter().zip(&to_new[offset]) {
            set(rank, state, cost);
        }
        for other in 0..count {
            if other != offset {
                set(state, first + other as u32, between[offset * count + other]);
            }
        }
    }
    (!overflow).then(|| (upward.freeze(), downward.freeze()))
}
