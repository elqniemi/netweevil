use anyhow::Result;
use netweevil_core::{
    AccelerationBundleStats, CacheBundleId, DatasetAccelerationBundle, TopologyBundle,
};
use rayon::prelude::*;

use crate::heap::release_freed;
use crate::import::{DatasetImportProgress, DatasetImportStage, emit_progress};
use crate::topology::checked_u32;

use dissection::{LEAF_NODES, build_edge_cell, dissect};

/// Builds the metric-independent CCH topology for a dataset.
///
/// Edge states are ordered by nested dissection (separators last), then
/// contracted in that order via the elimination game: contracting state `v`
/// inserts a shortcut `x -> y` for every pair of arcs `x -> v` and `v -> y`
/// whose other endpoints outrank `v`. The insertion is complete (no budgets),
/// which is what makes hierarchy queries exact without any follow-up search
/// on the base graph.
pub(crate) fn build_dataset_acceleration_bundle_with_progress(
    states: RoadStates,
    source_topology_bundle_id: CacheBundleId,
    progress: &mut impl FnMut(DatasetImportProgress),
) -> Result<DatasetAccelerationBundle> {
    let RoadStates { graph, midpoints } = states;
    let edge_count = graph.len();

    emit_progress(
        progress,
        DatasetImportStage::BuildAcceleration,
        Some(0.0),
        format!("Ordering {edge_count} edge states by nested dissection"),
    );

    let edge_order = nested_dissection_order(&graph, midpoints)?;
    release_freed();

    build_with_order(&graph, source_topology_bundle_id, edge_order, progress)
}

/// What the hierarchy build reads of a topology: the transitions between
/// its edge states and where the edges are. A topology that is not needed
/// after this can be released before the build.
pub(crate) struct RoadStates {
    pub(crate) graph: StateGraph,
    pub(crate) midpoints: Midpoints,
}

impl RoadStates {
    pub(crate) fn new(topology: &TopologyBundle) -> Self {
        Self {
            graph: StateGraph::new(topology),
            midpoints: Midpoints::new(topology),
        }
    }
}

/// Full nested-dissection elimination order of the edge states of `graph`.
pub(crate) fn nested_dissection_order(
    graph: &StateGraph,
    midpoints: Midpoints,
) -> Result<Vec<u32>> {
    dissect(build_edge_cell(graph, midpoints)?, LEAF_NODES)
}

/// An elimination order carried over from a previous build of the dataset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PatchedOrder {
    pub(crate) order: Vec<u32>,
    /// Edge states that kept their previous relative rank.
    pub(crate) reused: usize,
    /// Edge states without a previous rank.
    pub(crate) inserted: usize,
}

/// Derives an elimination order for `states` from the ranks its edge
/// states had in a previous build (`previous_rank[edge]`, `None` for new
/// states).
///
/// Reused states keep their relative order, so the nested-dissection cells
/// and separators survive. A new state is placed directly after the
/// highest-ranked neighbour that already has a place: a state adjacent to
/// both sides of a separator lands in that separator, and one inside a cell
/// stays in that cell. States reachable only through other new states are
/// placed in breadth-first layers from the reused ones. New components with
/// no reused state are ordered by nested dissection and go first.
///
/// Every permutation yields a complete hierarchy, so the order only affects
/// shortcut count, never query results.
pub(crate) fn patch_edge_order(
    states: &RoadStates,
    previous_rank: &[Option<u32>],
) -> Result<PatchedOrder> {
    const UNPLACED: u32 = u32::MAX;
    let graph = &states.graph;
    let edge_count = graph.len();
    // Edge ids stay below the `UNPLACED` marker.
    checked_u32(edge_count, "edge states")?;
    assert_eq!(
        previous_rank.len(),
        edge_count,
        "one previous rank per edge"
    );
    let neighbours = |edge: usize| graph.neighbours(edge);

    let mut anchor = previous_rank
        .iter()
        .map(|rank| rank.unwrap_or(UNPLACED))
        .collect::<Vec<_>>();
    let mut sequence = vec![0_u32; edge_count];
    let mut next_sequence = 0_u32;
    let mut queued = vec![false; edge_count];
    let mut layer = (0..edge_count)
        .filter(|&edge| {
            previous_rank[edge].is_none()
                && neighbours(edge).any(|neighbour| previous_rank[neighbour as usize].is_some())
        })
        .collect::<Vec<_>>();
    for &edge in &layer {
        queued[edge] = true;
    }
    let mut layer_anchors = Vec::new();
    while !layer.is_empty() {
        // Anchors come from states placed before this layer only, so the
        // result does not depend on the order within a layer.
        layer_anchors.clear();
        layer_anchors.extend(layer.iter().map(|&edge| {
            neighbours(edge)
                .map(|neighbour| anchor[neighbour as usize])
                .filter(|&rank| rank != UNPLACED)
                .max()
                .expect("a layer state has a placed neighbour")
        }));
        for (&edge, &edge_anchor) in layer.iter().zip(&layer_anchors) {
            anchor[edge] = edge_anchor;
            sequence[edge] = next_sequence;
            next_sequence += 1;
        }
        let mut next_layer = Vec::new();
        for &edge in &layer {
            for neighbour in neighbours(edge) {
                let neighbour = neighbour as usize;
                if anchor[neighbour] == UNPLACED && !queued[neighbour] {
                    queued[neighbour] = true;
                    next_layer.push(neighbour);
                }
            }
        }
        layer = next_layer;
    }

    let isolated = (0..edge_count as u32)
        .filter(|&edge| anchor[edge as usize] == UNPLACED)
        .collect::<Vec<_>>();
    let mut order = if isolated.is_empty() {
        Vec::with_capacity(edge_count)
    } else {
        dissect(
            build_edge_cell(graph, states.midpoints.clone())?.induced(&isolated),
            LEAF_NODES,
        )?
    };
    let mut placed = (0..edge_count as u32)
        .filter(|&edge| anchor[edge as usize] != UNPLACED)
        .collect::<Vec<_>>();
    placed.par_sort_unstable_by_key(|&edge| {
        let edge = edge as usize;
        (anchor[edge], previous_rank[edge].is_none(), sequence[edge])
    });
    order.extend(placed);
    let reused = previous_rank.iter().flatten().count();
    Ok(PatchedOrder {
        order,
        reused,
        inserted: edge_count - reused,
    })
}

/// The hierarchy of `topology`, whose first edges are those that `base` was
/// built for, in the order of `base`. The edges after them go next to their
/// neighbours.
pub fn extended_acceleration(
    topology: &TopologyBundle,
    base: &DatasetAccelerationBundle,
) -> Result<DatasetAccelerationBundle> {
    let states = RoadStates::new(topology);
    let mut ranks = vec![None; topology.edge_count()];
    for (known, &rank) in ranks.iter_mut().zip(base.edge_rank.iter()) {
        *known = Some(rank);
    }
    let order = patch_edge_order(&states, &ranks)?.order;
    let topology_id = base.source_topology_bundle_id.clone();
    build_with_order(&states.graph, topology_id, order, &mut |_| {})
}

/// Builds the CCH bundle of `graph` contracted in `edge_order`.
pub(crate) fn build_with_order(
    graph: &StateGraph,
    source_topology_bundle_id: CacheBundleId,
    edge_order: Vec<u32>,
    progress: &mut impl FnMut(DatasetImportProgress),
) -> Result<DatasetAccelerationBundle> {
    let edge_count = graph.len();
    checked_u32(edge_count, "edge states")?;
    let mut edge_rank = vec![0_u32; edge_count];
    for (rank, &edge_index) in edge_order.iter().enumerate() {
        edge_rank[edge_index as usize] = rank as u32;
    }

    emit_progress(
        progress,
        DatasetImportStage::BuildAcceleration,
        Some(0.0),
        format!("Building CCH 0% ({edge_count} edge states)"),
    );
    let contraction = contraction::contract(graph, &edge_order, &edge_rank, progress)?;
    let stats = AccelerationBundleStats {
        base_arc_count: contraction.base_arc_count,
        shortcut_arc_count: contraction.shortcut_arc_count,
        total_arc_count: contraction.base_arc_count + contraction.shortcut_arc_count,
    };
    emit_progress(
        progress,
        DatasetImportStage::BuildAcceleration,
        Some(100.0),
        format!(
            "Building CCH 100% ({} arcs: {} base, {} shortcuts)",
            stats.total_arc_count, stats.base_arc_count, stats.shortcut_arc_count
        ),
    );
    DatasetAccelerationBundle::from_ranked_rows(
        source_topology_bundle_id,
        stats,
        edge_order,
        edge_rank,
        (contraction.upward_first_out, contraction.upward_head),
        (contraction.downward_first_in, contraction.downward_tail),
    )
    .map_err(anyhow::Error::msg)
}

pub(crate) use dissection::Midpoints;
pub(crate) use states::StateGraph;

mod contraction;
mod dissection;
mod flow;
mod states;
#[cfg(test)]
mod tests;
