//! The static search arrays of a profile: adjacency lists, transition
//! costs, turn seconds and the snapping tree.
//!
//! `profile compile` builds them with [`compile_routing_graph`] and stores
//! them in the compiled profile; engines whose metrics have no stored
//! arrays (traffic buckets, avoid sets, cost models, time-dependent graphs)
//! build them here too.

use std::sync::atomic::{AtomicU32, Ordering};

use anyhow::{Context, Result};
use netweevil_core::{CompiledProfileBundle, KeyedColumn, RoutingGraphArrays, TopologyBundle};
use rayon::prelude::*;

use crate::*;

/// Rows of an adjacency list handled as one parallel task.
const ROW_CHUNK: usize = 16 * 1024;
/// Distinct turn times a one-byte class per transition can tell apart.
const MAX_TURN_CLASSES: usize = 256;

/// The mutable slices of `values` that belong to consecutive chunks of
/// [`ROW_CHUNK`] rows of the offsets `first`.
fn row_chunks<'a, T>(first: &[u32], mut values: &'a mut [T]) -> Vec<&'a mut [T]> {
    let rows = first.len() - 1;
    let mut chunks = Vec::with_capacity(rows.div_ceil(ROW_CHUNK));
    for start in (0..rows).step_by(ROW_CHUNK) {
        let end = (start + ROW_CHUNK).min(rows);
        let (chunk, rest) = values.split_at_mut((first[end] - first[start]) as usize);
        chunks.push(chunk);
        values = rest;
    }
    chunks
}

/// Offsets of rows with the given lengths.
fn offsets(degrees: Vec<u32>) -> Vec<u32> {
    let mut first = degrees;
    let mut total = 0;
    for slot in &mut first {
        total += std::mem::replace(slot, total);
    }
    first.push(total);
    first
}

/// The rows of `(first, items)` with only the items `keep(row, item)`
/// accepts, in their order.
fn filter_rows(
    first: &[u32],
    items: &[u32],
    keep: impl Fn(usize, u32) -> bool + Sync,
) -> (Vec<u32>, Vec<u32>) {
    let row = |row: usize| &items[first[row] as usize..first[row + 1] as usize];
    let kept = |index: usize| {
        let keep = &keep;
        row(index)
            .iter()
            .copied()
            .filter(move |&item| keep(index, item))
    };
    let rows = first.len() - 1;
    let new_first = offsets(
        (0..rows)
            .into_par_iter()
            .with_min_len(ROW_CHUNK / 16)
            .map(|index| kept(index).count() as u32)
            .collect(),
    );
    let mut new_items = vec![0_u32; new_first[rows] as usize];
    row_chunks(&new_first, &mut new_items)
        .into_par_iter()
        .enumerate()
        .for_each(|(chunk, slots)| {
            let start = chunk * ROW_CHUNK;
            let end = (start + ROW_CHUNK).min(rows);
            for (slot, item) in slots.iter_mut().zip((start..end).flat_map(&kept)) {
                *slot = item;
            }
        });
    (new_first, new_items)
}

/// Groups the items `0..item_count` by `row_of(item)`: the offsets of the
/// `row_count` rows, and the items of each row in ascending order.
fn group_by_row(
    row_count: usize,
    item_count: usize,
    row_of: impl Fn(usize) -> u32 + Sync,
) -> (Vec<u32>, Vec<u32>) {
    let mut degrees = vec![0_u32; row_count];
    let mut items = vec![0_u32; item_count];
    {
        let counters = as_atomics(&mut degrees);
        (0..item_count).into_par_iter().for_each(|item| {
            counters[row_of(item) as usize].fetch_add(1, Ordering::Relaxed);
        });
    }
    let first = offsets(degrees);
    {
        let mut next = first[..row_count].to_vec();
        let next = as_atomics(&mut next);
        let slots = as_atomics(&mut items);
        (0..item_count).into_par_iter().for_each(|item| {
            let slot = next[row_of(item) as usize].fetch_add(1, Ordering::Relaxed);
            slots[slot as usize].store(item as u32, Ordering::Relaxed);
        });
    }
    // Threads filled each row in any order; the rows are short.
    row_chunks(&first, &mut items)
        .into_par_iter()
        .enumerate()
        .for_each(|(chunk, mut slots)| {
            let start = chunk * ROW_CHUNK;
            for row in start..(start + ROW_CHUNK).min(row_count) {
                let (items, rest) = slots.split_at_mut((first[row + 1] - first[row]) as usize);
                items.sort_unstable();
                slots = rest;
            }
        });
    (first, items)
}

fn as_atomics(values: &mut [u32]) -> &[AtomicU32] {
    // SAFETY: `AtomicU32` has the size and, on every supported target, the
    // alignment of `u32`, and the exclusive borrow rules out plain accesses
    // to the values while the atomics live.
    unsafe { std::slice::from_raw_parts(values.as_mut_ptr().cast(), values.len()) }
}

/// Turns no search may take, for lookup by the edge they leave.
struct ForbiddenTurns {
    /// Edges with a forbidden turn, as a bitset.
    from: Vec<u64>,
    /// `(from edge, to edge)`, sorted.
    turns: Vec<(u32, u32)>,
}

impl ForbiddenTurns {
    fn new(edge_count: usize, mut turns: Vec<(u32, u32)>) -> Self {
        turns.sort_unstable();
        turns.dedup();
        let mut from = vec![0_u64; edge_count.div_ceil(64)];
        for &(edge, _) in &turns {
            from[edge as usize / 64] |= 1 << (edge % 64);
        }
        Self { from, turns }
    }

    fn contains(&self, from: usize, to: u32) -> bool {
        self.from[from / 64] & (1 << (from % 64)) != 0
            && self.turns.binary_search(&(from as u32, to)).is_ok()
    }
}

/// Costs and turn classes of the transitions of one chunk of edges. Classes
/// index `values`, the chunk's distinct turn times in order of appearance.
struct TurnChunk {
    values: Vec<f64>,
    overflow: bool,
}

/// Builds every search array except the snapping tree. `forbidden` lists
/// the turns left out of the transitions.
pub(crate) fn build_search_arrays(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    include_temporal_materialized_directions: bool,
    forbidden: Vec<(u32, u32)>,
) -> Result<RoutingGraphArrays> {
    let edge_count = topology.edge_count();
    let node_count = topology.nodes.len();
    let mode_bit = metrics.mode.access_bit();
    let edge_costs = (0..edge_count)
        .into_par_iter()
        .map(|edge_index| {
            // Scenario-materialized directions and edges the mode may use
            // only under a time condition belong to time-dependent searches
            // alone.
            if !include_temporal_materialized_directions
                && !netweevil_profile::is_statically_usable(topology, edge_index, mode_bit)
            {
                return f64::INFINITY;
            }
            let metric = &metrics.edge_metrics[edge_index];
            match (metric.generalized_cost(), metric.travel_time_s()) {
                (Some(cost), Some(_)) => cost,
                _ => f64::INFINITY,
            }
        })
        .collect::<Vec<_>>();
    let open = |edge: u32| edge_costs[edge as usize].is_finite();

    let adjacency = edge_based_topology_view(topology).context(
        "topology bundle is missing persisted edge-based adjacency; re-import the dataset with the current format",
    )?;
    let (first_out, edge_order) = filter_rows(
        adjacency.node_first_out,
        adjacency.node_edge_order,
        |_, edge| open(edge),
    );
    // Edges into a node are listed by their position in `edge_order`.
    let (incoming_first_out, incoming_positions) =
        group_by_row(node_count, edge_order.len(), |position| {
            topology.routing_edge(edge_order[position] as usize).to.0
        });
    let incoming_edge_order = incoming_positions
        .into_par_iter()
        .map(|position| edge_order[position as usize])
        .collect::<Vec<_>>();

    let forbidden = ForbiddenTurns::new(edge_count, forbidden);
    let (transition_first_out, transition_edges) = filter_rows(
        adjacency.edge_transition_first_out,
        adjacency.edge_transition_edges,
        |edge, next| open(edge as u32) && open(next) && !forbidden.contains(edge, next),
    );
    let transition_count = transition_edges.len();

    let mut transition_costs = vec![0.0_f64; transition_count];
    let mut classes = vec![0_u8; transition_count];
    let weight = metrics.turn_costs.cost_time_weight;
    let chunks = row_chunks(&transition_first_out, &mut transition_costs)
        .into_par_iter()
        .zip(row_chunks(&transition_first_out, &mut classes))
        .enumerate()
        .map(|(chunk, (costs, classes))| {
            let start = chunk * ROW_CHUNK;
            let base = transition_first_out[start] as usize;
            let mut turns = TurnChunk {
                values: Vec::new(),
                overflow: false,
            };
            for edge in start..(start + ROW_CHUNK).min(edge_count) {
                for transition in
                    transition_first_out[edge] as usize..transition_first_out[edge + 1] as usize
                {
                    let next = transition_edges[transition] as usize;
                    let seconds = turn_penalty_seconds(topology, metrics, edge, next);
                    // `turn_penalty_cost`, with the seconds at hand.
                    costs[transition - base] = edge_costs[next]
                        + (seconds * weight
                            + transition_access_cost(topology, metrics, edge, next));
                    if let Some(class) = turn_class_of(&mut turns.values, seconds) {
                        classes[transition - base] = class;
                    } else {
                        turns.overflow = true;
                    }
                }
            }
            turns
        })
        .collect::<Vec<_>>();
    let turn_second_values =
        merge_turn_classes(&chunks, row_chunks(&transition_first_out, &mut classes));
    let (turn_second_values, turn_second_classes) = match turn_second_values {
        Some(values) => (values, classes),
        None => (Vec::new(), Vec::new()),
    };

    let (reverse_transition_first_out, reverse_transition_forward) =
        group_by_row(edge_count, transition_count, |transition| {
            transition_edges[transition]
        });
    let mut tails = vec![0_u32; transition_count];
    row_chunks(&transition_first_out, &mut tails)
        .into_par_iter()
        .enumerate()
        .for_each(|(chunk, mut tails)| {
            let start = chunk * ROW_CHUNK;
            for edge in start..(start + ROW_CHUNK).min(edge_count) {
                let degree = transition_first_out[edge + 1] - transition_first_out[edge];
                let (row, rest) = tails.split_at_mut(degree as usize);
                row.fill(edge as u32);
                tails = rest;
            }
        });
    let reverse_transition_edges = reverse_transition_forward
        .par_iter()
        .map(|&transition| tails[transition as usize])
        .collect::<Vec<_>>();

    Ok(RoutingGraphArrays {
        first_out: first_out.into(),
        edge_order: edge_order.into(),
        incoming_first_out: incoming_first_out.into(),
        incoming_edge_order: incoming_edge_order.into(),
        edge_costs: edge_costs.into(),
        transition_first_out: transition_first_out.into(),
        transition_edges: transition_edges.into(),
        transition_costs: transition_costs.into(),
        reverse_transition_first_out: reverse_transition_first_out.into(),
        reverse_transition_edges: reverse_transition_edges.into(),
        reverse_transition_forward: reverse_transition_forward.into(),
        tree_nodes: KeyedColumn::default(),
        tree_edges: KeyedColumn::default(),
        turn_second_values,
        turn_second_classes: turn_second_classes.into(),
    })
}

/// Index of `seconds` among `values` by its bits, appending it when it is
/// new. `None` when there is no class left for it.
pub(crate) fn turn_class_of(values: &mut Vec<f64>, seconds: f64) -> Option<u8> {
    let class = values
        .iter()
        .position(|known| known.to_bits() == seconds.to_bits())
        .unwrap_or_else(|| {
            if values.len() < MAX_TURN_CLASSES {
                values.push(seconds);
                values.len() - 1
            } else {
                MAX_TURN_CLASSES
            }
        });
    u8::try_from(class).ok()
}

/// Renumbers the classes of every chunk to one list of distinct values, in
/// order of appearance. `None` when there are too many values.
fn merge_turn_classes(chunks: &[TurnChunk], classes: Vec<&mut [u8]>) -> Option<Vec<f64>> {
    let mut values = Vec::new();
    let maps = chunks
        .iter()
        .map(|chunk| {
            if chunk.overflow {
                return None;
            }
            chunk
                .values
                .iter()
                .map(|&seconds| turn_class_of(&mut values, seconds))
                .collect::<Option<Vec<_>>>()
        })
        .collect::<Option<Vec<_>>>()?;
    classes
        .into_par_iter()
        .zip(maps)
        .for_each(|(classes, map)| {
            for class in classes {
                *class = map[usize::from(*class)];
            }
        });
    Some(values)
}

/// Builds the search arrays of a compiled profile and attaches them to it,
/// so that a stored bundle carries them and engines need not build them.
/// `topology` must be the topology the profile was compiled on.
pub fn compile_routing_graph(
    topology: &TopologyBundle,
    metrics: &mut CompiledProfileBundle,
) -> Result<()> {
    validate_execution_inputs(topology, metrics)?;
    let options = RoutingGraphBuildOptions::default();
    let restrictions = StaticRestrictions::collect(topology, metrics.mode.access_bit(), options);
    let mut arrays = build_search_arrays(topology, metrics, false, restrictions.pairs)?;
    let (nodes, edges) = crate::edge_spatial_index::build_tree(topology, &arrays.edge_costs.values);
    arrays.tree_nodes = nodes.into();
    arrays.tree_edges = edges.into();
    metrics.attach_routing_graph(arrays);
    Ok(())
}

#[cfg(test)]
mod tests;
