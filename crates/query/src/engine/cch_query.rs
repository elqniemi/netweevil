//! Point-to-point CCH query used by single routes and waypoint legs.
//!
//! The query runs on the hierarchy renumbered by contraction rank
//! ([`RankedCch`]). Both searches climb towards high ranks, and every query
//! shares the top of the hierarchy, so with rank-ordered rows and labels
//! most of the work hits the same few hot cache lines. One 24-byte label per
//! state holds both directions' costs and parents in a zero-allocated
//! array, so a query commits memory only for the states it labels. Both
//! queues are 4-ary [`StateHeap`]s of 16-byte entries.

use std::sync::Arc;

use anyhow::Result;
use netweevil_core::{Column, DatasetAccelerationBundle, TopologyBundle, decode_cch_weight};

use crate::*;

static PAIRWISE_CCH_SCRATCH: ScratchPool<PairwiseCchScratch> = ScratchPool::new();

/// The customized hierarchy of one metric: the dataset hierarchy, whose
/// rank-ordered rows every hierarchy search walks, and the arc weights
/// aligned with its arc positions. Metrics customized on the same hierarchy
/// (traffic buckets) share it and carry only their weights. Weights loaded
/// from a compiled profile bundle stay in its memory map.
#[derive(Clone)]
pub(crate) struct RankedCch {
    hierarchy: Arc<DatasetAccelerationBundle>,
    upward_weight: Column<u32>,
    downward_weight: Column<u32>,
}

impl RankedCch {
    /// `hierarchy` with weights aligned with its upward and downward arc
    /// positions.
    pub(crate) fn new(
        hierarchy: Arc<DatasetAccelerationBundle>,
        upward_weight: Column<u32>,
        downward_weight: Column<u32>,
    ) -> Self {
        debug_assert_eq!(upward_weight.len(), hierarchy.upward_head.len());
        debug_assert_eq!(downward_weight.len(), hierarchy.downward_tail.len());
        Self {
            hierarchy,
            upward_weight: upward_weight.into_shared(),
            downward_weight: downward_weight.into_shared(),
        }
    }

    /// The upward and downward weights, for private copies.
    pub(crate) fn weight_columns(&self) -> (&Column<u32>, &Column<u32>) {
        (&self.upward_weight, &self.downward_weight)
    }

    /// Upward arcs `(head rank, weight)` leaving `rank`.
    #[inline]
    pub(crate) fn upward_row(&self, rank: usize) -> impl Iterator<Item = (u32, u32)> + '_ {
        let range = self.hierarchy.upward_range(rank);
        self.hierarchy.upward_head[range.clone()]
            .iter()
            .copied()
            .zip(self.upward_weight[range].iter().copied())
    }

    /// Positions of the downward arcs entering `rank`.
    #[inline]
    pub(crate) fn downward_range(&self, rank: usize) -> std::ops::Range<usize> {
        self.hierarchy.downward_range(rank)
    }

    /// Downward arcs `(tail rank, weight)` entering `rank`.
    #[inline]
    pub(crate) fn downward_row(&self, rank: usize) -> impl Iterator<Item = (u32, u32)> + '_ {
        let range = self.hierarchy.downward_range(rank);
        self.hierarchy.downward_tail[range.clone()]
            .iter()
            .copied()
            .zip(self.downward_weight[range].iter().copied())
    }

    /// The downward arc `(tail rank, weight)` at a position of a
    /// [`Self::downward_range`].
    pub(crate) fn downward_arc(&self, position: usize) -> (u32, u32) {
        (
            self.hierarchy.downward_tail[position],
            self.downward_weight[position],
        )
    }

    /// Weight of the arc at `position` of the upward or downward arcs.
    #[inline]
    pub(crate) fn weight(&self, is_upward: bool, position: usize) -> u32 {
        if is_upward {
            self.upward_weight[position]
        } else {
            self.downward_weight[position]
        }
    }

    /// The `(upward, downward)` weight arrays, aligned with the arc
    /// positions.
    pub(crate) fn weights(&self) -> (&[u32], &[u32]) {
        (&self.upward_weight, &self.downward_weight)
    }

    /// This hierarchy with other weights.
    pub(crate) fn with_weights(&self, upward: Column<u32>, downward: Column<u32>) -> Self {
        Self::new(self.hierarchy.clone(), upward, downward)
    }

    /// Whether `other` shares this hierarchy.
    #[cfg(test)]
    pub(crate) fn shares_topology(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.hierarchy, &other.hierarchy)
    }

    /// The `(upward, downward)` weights as vectors.
    #[cfg(test)]
    pub(crate) fn weight_vectors(&self) -> (Vec<u32>, Vec<u32>) {
        (self.upward_weight.to_vec(), self.downward_weight.to_vec())
    }
}

/// Search state of one rank. Parents are the neighbouring rank on the path;
/// the hierarchy has at most one upward and one downward arc per ordered
/// pair, so the arc is recovered from the pair when unpacking.
///
/// Costs are stored with [`encode_cost`] and parents with [`encode_link`],
/// so the empty label is all zero bytes and the label array can come from a
/// zeroed allocation. Seed costs are arbitrary `f64` phantom offsets, so the
/// costs stay `f64` rather than fixed-point sums of hierarchy weights.
#[derive(Clone, Copy)]
#[repr(C)]
struct CchLabel {
    forward: u64,
    backward: u64,
    forward_parent: u32,
    backward_parent: u32,
}

// SAFETY: every field is an integer, for which all-zero bytes are valid.
unsafe impl bytemuck::Zeroable for CchLabel {}
// SAFETY: `repr(C)` integer fields of 8, 8, 4 and 4 bytes leave no padding.
unsafe impl bytemuck::Pod for CchLabel {}

const NO_PARENT: u32 = u32::MAX;

impl CchLabel {
    const EMPTY: Self = Self {
        forward: 0,
        backward: 0,
        forward_parent: 0,
        backward_parent: 0,
    };

    #[inline]
    fn forward(&self) -> f64 {
        decode_cost(self.forward)
    }

    #[inline]
    fn backward(&self) -> f64 {
        decode_cost(self.backward)
    }

    #[inline]
    fn forward_parent(&self) -> u32 {
        decode_link(self.forward_parent)
    }

    #[inline]
    fn backward_parent(&self) -> u32 {
        decode_link(self.backward_parent)
    }

    #[inline]
    fn is_empty(&self) -> bool {
        self.forward == 0 && self.backward == 0
    }

    /// `(cost, parent)` of one direction.
    #[inline]
    fn side(&self, backward: bool) -> (f64, u32) {
        if backward {
            (self.backward(), self.backward_parent())
        } else {
            (self.forward(), self.forward_parent())
        }
    }

    #[inline]
    fn set_side(&mut self, backward: bool, cost: f64, parent: u32) {
        if backward {
            self.backward = encode_cost(cost);
            self.backward_parent = encode_link(parent);
        } else {
            self.forward = encode_cost(cost);
            self.forward_parent = encode_link(parent);
        }
    }
}

#[derive(Default)]
struct PairwiseCchScratch {
    labels: ZeroedArray<CchLabel>,
    touched: Vec<u32>,
    forward_heap: StateHeap,
    backward_heap: StateHeap,
    forward_arcs: Vec<HierarchyArc>,
    unpack_stack: UnpackStack,
}

impl PairwiseCchScratch {
    fn prepare(&mut self, state_count: usize) {
        let release = release_after(self.labels.len(), self.touched.len());
        self.labels.reset(state_count, &self.touched, release);
        reset_touched(&mut self.touched, release);
        self.forward_heap.clear();
        self.backward_heap.clear();
    }

    #[inline]
    fn update(&mut self, backward: bool, rank: u32, cost: f64, parent: u32) -> bool {
        if !cost.is_finite() {
            return false;
        }
        let label = self.labels.get_mut(rank as usize);
        if cost + f64::EPSILON >= label.side(backward).0 {
            return false;
        }
        if label.is_empty() {
            self.touched.push(rank);
        }
        label.set_side(backward, cost, parent);
        true
    }

    fn update_forward(&mut self, rank: u32, cost: f64, parent: u32) -> bool {
        self.update(false, rank, cost, parent)
    }

    fn update_backward(&mut self, rank: u32, cost: f64, parent: u32) -> bool {
        self.update(true, rank, cost, parent)
    }
}

/// Point-to-point query that minimizes the quantized CCH metric.
///
/// Forward search relaxes upward arcs from the origin seeds; backward search
/// relaxes downward arcs toward the destination seeds. Each direction runs
/// until its queue minimum plus the opposite seed lower bound reaches the
/// best known up-down cost. The sum rule
/// used by same-graph bidirectional Dijkstra is NOT sound here because the
/// two directions explore disjoint arc sets, so a meeting state is only ever
/// labeled by the side that reaches it.
///
/// Complete contraction preserves the optimum of the quantized metric.
/// No follow-up search optimizes the original floating-point metric.
pub(crate) fn accelerated_route_query_seeded(
    topology: &TopologyBundle,
    routing_graph: &RoutingGraph,
    origin_seeds: &[(usize, f64)],
    destination_seeds: &[(usize, f64)],
    initial_path: Option<RoutePath>,
) -> Result<Option<RoutePath>> {
    let Some(acceleration) = routing_graph.acceleration.as_ref() else {
        return Ok(None);
    };
    count_hierarchy_route_search();
    PAIRWISE_CCH_SCRATCH.with(|scratch| {
        scratch.prepare(topology.edge_count());
        Ok(pairwise_query(
            scratch,
            acceleration,
            origin_seeds,
            destination_seeds,
            initial_path,
        ))
    })
}

/// The search of [`accelerated_route_query_seeded`] on a prepared scratch.
fn pairwise_query(
    scratch: &mut PairwiseCchScratch,
    acceleration: &AccelerationGraph,
    origin_seeds: &[(usize, f64)],
    destination_seeds: &[(usize, f64)],
    initial_path: Option<RoutePath>,
) -> Option<RoutePath> {
    let source = acceleration.source.as_ref();
    let ranked = &acceleration.ranked;
    let edge_rank = source.edge_rank.as_slice();
    let edge_order = source.edge_order.as_slice();

    // Destination phantoms subtract the unused part of the final edge. A
    // queue minimum alone is therefore not a lower bound on a complete path.
    let minimum_origin_cost = minimum_seed_cost(origin_seeds);
    let minimum_destination_cost = minimum_seed_cost(destination_seeds);

    // Queue entries carry the edge index for tie-breaking (lowest cost,
    // then highest edge, as on the original arrays) and the rank as the
    // payload.
    for &(edge_index, cost) in origin_seeds {
        let rank = edge_rank[edge_index];
        if scratch.update_forward(rank, cost, NO_PARENT) {
            scratch.forward_heap.push(edge_index, rank as usize, cost);
        }
    }
    for &(edge_index, cost) in destination_seeds {
        let rank = edge_rank[edge_index];
        if scratch.update_backward(rank, cost, NO_PARENT) {
            scratch.backward_heap.push(edge_index, rank as usize, cost);
        }
    }

    let mut best_cost = initial_path
        .as_ref()
        .map(|path| path.total_generalized_cost)
        .unwrap_or(f64::INFINITY);
    let mut best_rank = None;

    loop {
        let next_forward_cost = scratch.forward_heap.peek_cost();
        let next_backward_cost = scratch.backward_heap.peek_cost();
        let forward_active = next_forward_cost + minimum_destination_cost < best_cost;
        let backward_active = next_backward_cost + minimum_origin_cost < best_cost;
        if !forward_active && !backward_active {
            break;
        }

        if forward_active && (next_forward_cost <= next_backward_cost || !backward_active) {
            let Some((_, rank, cost)) = scratch.forward_heap.pop() else {
                break;
            };
            let label = scratch.labels.get(rank);
            if cost > label.forward() {
                continue;
            }
            if label.backward().is_finite() {
                let candidate_cost = cost + label.backward();
                if candidate_cost < best_cost {
                    best_cost = candidate_cost;
                    best_rank = Some(rank);
                }
            }

            for (head, weight) in ranked.upward_row(rank) {
                let next_cost = cost + decode_cch_weight(weight);
                if scratch.update_forward(head, next_cost, rank as u32) {
                    scratch.forward_heap.push(
                        edge_order[head as usize] as usize,
                        head as usize,
                        next_cost,
                    );
                }
            }
        } else {
            let Some((_, rank, cost)) = scratch.backward_heap.pop() else {
                break;
            };
            let label = scratch.labels.get(rank);
            if cost > label.backward() {
                continue;
            }
            if label.forward().is_finite() {
                let candidate_cost = label.forward() + cost;
                if candidate_cost < best_cost {
                    best_cost = candidate_cost;
                    best_rank = Some(rank);
                }
            }

            for (tail, weight) in ranked.downward_row(rank) {
                let next_cost = cost + decode_cch_weight(weight);
                if scratch.update_backward(tail, next_cost, rank as u32) {
                    scratch.backward_heap.push(
                        edge_order[tail as usize] as usize,
                        tail as usize,
                        next_cost,
                    );
                }
            }
        }
    }

    let Some(meeting_rank) = best_rank else {
        return initial_path;
    };
    Some(reconstruct_pairwise_path(
        acceleration,
        scratch,
        meeting_rank,
        best_cost,
    ))
}

fn reconstruct_pairwise_path(
    acceleration: &AccelerationGraph,
    scratch: &mut PairwiseCchScratch,
    meeting_rank: usize,
    total_generalized_cost: f64,
) -> RoutePath {
    let source = acceleration.source.as_ref();
    let mut forward_arcs = std::mem::take(&mut scratch.forward_arcs);
    forward_arcs.clear();
    let mut cursor = meeting_rank as u32;
    loop {
        let parent = scratch.labels.get(cursor as usize).forward_parent();
        if parent == NO_PARENT {
            break;
        }
        forward_arcs.push(
            HierarchyArc::between(source, parent, cursor)
                .expect("forward parent is joined by an upward arc"),
        );
        cursor = parent;
    }
    let mut edge_indexes = vec![source.edge_order[cursor as usize] as usize];
    let mut unpack_stack = std::mem::take(&mut scratch.unpack_stack);
    for &arc in forward_arcs.iter().rev() {
        push_unpacked_arc(acceleration, &mut unpack_stack, arc, &mut edge_indexes);
    }

    let mut cursor = meeting_rank as u32;
    loop {
        let parent = scratch.labels.get(cursor as usize).backward_parent();
        if parent == NO_PARENT {
            break;
        }
        push_unpacked_arc(
            acceleration,
            &mut unpack_stack,
            HierarchyArc::between(source, cursor, parent)
                .expect("backward parent is joined by a downward arc"),
            &mut edge_indexes,
        );
        cursor = parent;
    }
    scratch.unpack_stack = unpack_stack;
    scratch.forward_arcs = forward_arcs;

    RoutePath {
        edge_indexes,
        total_generalized_cost,
    }
}

thread_local! {
    static HIERARCHY_ROUTE_SEARCHES: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn count_hierarchy_route_search() {
    HIERARCHY_ROUTE_SEARCHES.set(HIERARCHY_ROUTE_SEARCHES.get() + 1);
}

/// Point-to-point hierarchy searches this thread has run so far.
/// `netweevil bench verify static` reports the searches per route from it.
pub fn hierarchy_route_search_count() -> u64 {
    HIERARCHY_ROUTE_SEARCHES.get()
}

/// Orientations of one physical attachment that one
/// [`accelerated_orientation_query`] takes on each side.
pub(crate) const MAX_ORIENTATIONS: usize = 2;

/// Costs closer than this count as tied in the orientation query.
const ORIENTATION_TIE: f64 = 1e-12;

/// The label of one state in the orientation query: for every origin
/// orientation a forward cost and parent, for every destination orientation
/// a backward cost and parent. Slots `0..2` are forward, `2..4` backward.
/// A bit of `ties` is set when another parent reaches the slot at the same
/// cost. Encoded like [`CchLabel`], so the empty label is all zero bytes.
#[derive(Clone, Copy)]
#[repr(C)]
struct OrientationLabel {
    costs: [u64; 2 * MAX_ORIENTATIONS],
    parents: [u32; 2 * MAX_ORIENTATIONS],
    ties: u32,
    touched: u32,
}

// SAFETY: every field is an integer, for which all-zero bytes are valid.
unsafe impl bytemuck::Zeroable for OrientationLabel {}
// SAFETY: `repr(C)` integer fields of 32, 16, 4 and 4 bytes leave no padding.
unsafe impl bytemuck::Pod for OrientationLabel {}

impl OrientationLabel {
    #[inline]
    fn cost(&self, slot: usize) -> f64 {
        decode_cost(self.costs[slot])
    }

    #[inline]
    fn parent(&self, slot: usize) -> u32 {
        decode_link(self.parents[slot])
    }

    #[inline]
    fn tied(&self, slot: usize) -> bool {
        self.ties & (1 << slot) != 0
    }
}

#[derive(Default)]
struct OrientationScratch {
    labels: ZeroedArray<OrientationLabel>,
    touched: Vec<u32>,
    forward_heap: StateHeap,
    backward_heap: StateHeap,
    forward_arcs: Vec<HierarchyArc>,
    unpack_stack: UnpackStack,
}

impl OrientationScratch {
    fn prepare(&mut self, state_count: usize) {
        let release = release_after(self.labels.len(), self.touched.len());
        self.labels.reset(state_count, &self.touched, release);
        reset_touched(&mut self.touched, release);
        self.forward_heap.clear();
        self.backward_heap.clear();
    }

    /// The update rule of [`PairwiseCchScratch::update`] on one slot. It
    /// also records whether the cost that stays in the slot is tied with
    /// one from another parent.
    #[inline]
    fn update(&mut self, slot: usize, rank: u32, cost: f64, parent: u32) -> bool {
        if !cost.is_finite() {
            return false;
        }
        let label = self.labels.get_mut(rank as usize);
        let existing = decode_cost(label.costs[slot]);
        if cost + f64::EPSILON >= existing {
            if cost - existing <= ORIENTATION_TIE {
                label.ties |= 1 << slot;
            }
            return false;
        }
        if label.touched == 0 {
            label.touched = 1;
            self.touched.push(rank);
        }
        if existing - cost <= ORIENTATION_TIE {
            label.ties |= 1 << slot;
        } else {
            label.ties &= !(1 << slot);
        }
        label.costs[slot] = encode_cost(cost);
        label.parents[slot] = encode_link(parent);
        true
    }
}

static ORIENTATION_CCH_SCRATCH: ScratchPool<OrientationScratch> = ScratchPool::new();

/// What [`accelerated_orientation_query`] found for one pair.
pub(crate) enum OrientationAnswer {
    /// The pair was not asked for.
    Skipped,
    /// The result of [`accelerated_route_query_seeded`] for the pair.
    Route(Option<RoutePath>),
    /// Several routes of the pair cost the same. Which of them the pairwise
    /// query returns depends on the order of its two searches, so the
    /// caller has to run it.
    Tied,
}

/// One pair of an orientation query: its best cost so far and the state
/// where the two searches met for it.
#[derive(Clone, Copy)]
struct OrientationPair {
    asked: bool,
    best_cost: f64,
    meeting_rank: Option<usize>,
    tied: bool,
}

/// Runs [`accelerated_route_query_seeded`] for every asked pair of up to
/// [`MAX_ORIENTATIONS`] origin and destination orientations in one pass.
///
/// A route usually compares the two directions of the edge under its origin
/// with the two under its destination. The pairwise queries of those four
/// pairs repeat the forward search of each origin and the backward search
/// of each destination. Here every state has a label per orientation, each
/// orientation is searched once, and a forward label is joined with the
/// backward label of every destination orientation.
///
/// A slot runs the pairwise search rules, so a pair has the same optimal
/// cost and, when its optimal up-down path is unique, the same path as in
/// the pairwise query. When it is not unique the pairwise query picks by
/// the order in which its two searches happen to meet. Such pairs come back
/// as [`OrientationAnswer::Tied`]. To see every tie, a search here goes on
/// while its queue minimum can still equal the best cost, where the
/// pairwise query stops.
pub(crate) fn accelerated_orientation_query(
    topology: &TopologyBundle,
    routing_graph: &RoutingGraph,
    origin_seeds: &[Vec<(usize, f64)>],
    destination_seeds: &[Vec<(usize, f64)>],
    asked: [[bool; MAX_ORIENTATIONS]; MAX_ORIENTATIONS],
    initial_paths: [[Option<RoutePath>; MAX_ORIENTATIONS]; MAX_ORIENTATIONS],
) -> Option<[[OrientationAnswer; MAX_ORIENTATIONS]; MAX_ORIENTATIONS]> {
    let acceleration = routing_graph.acceleration.as_ref()?;
    if origin_seeds.len() > MAX_ORIENTATIONS
        || destination_seeds.len() > MAX_ORIENTATIONS
        || topology.edge_count() >= (u32::MAX / 2) as usize
    {
        return None;
    }
    count_hierarchy_route_search();
    Some(ORIENTATION_CCH_SCRATCH.with(|scratch| {
        scratch.prepare(topology.edge_count());
        orientation_query(
            scratch,
            acceleration,
            origin_seeds,
            destination_seeds,
            asked,
            initial_paths,
        )
    }))
}

fn orientation_query(
    scratch: &mut OrientationScratch,
    acceleration: &AccelerationGraph,
    origin_seeds: &[Vec<(usize, f64)>],
    destination_seeds: &[Vec<(usize, f64)>],
    asked: [[bool; MAX_ORIENTATIONS]; MAX_ORIENTATIONS],
    mut initial_paths: [[Option<RoutePath>; MAX_ORIENTATIONS]; MAX_ORIENTATIONS],
) -> [[OrientationAnswer; MAX_ORIENTATIONS]; MAX_ORIENTATIONS] {
    const BACKWARD: usize = MAX_ORIENTATIONS;
    let source = acceleration.source.as_ref();
    let ranked = &acceleration.ranked;
    let edge_rank = source.edge_rank.as_slice();
    let edge_order = source.edge_order.as_slice();

    let mut minimum_origin_cost = [0.0; MAX_ORIENTATIONS];
    let mut minimum_destination_cost = [0.0; MAX_ORIENTATIONS];
    for (origin, seeds) in origin_seeds.iter().enumerate() {
        minimum_origin_cost[origin] = minimum_seed_cost(seeds);
        for &(edge_index, cost) in seeds {
            let rank = edge_rank[edge_index];
            if scratch.update(origin, rank, cost, NO_PARENT) {
                scratch
                    .forward_heap
                    .push(edge_index, rank as usize * 2 + origin, cost);
            }
        }
    }
    for (destination, seeds) in destination_seeds.iter().enumerate() {
        minimum_destination_cost[destination] = minimum_seed_cost(seeds);
        for &(edge_index, cost) in seeds {
            let rank = edge_rank[edge_index];
            if scratch.update(BACKWARD + destination, rank, cost, NO_PARENT) {
                scratch
                    .backward_heap
                    .push(edge_index, rank as usize * 2 + destination, cost);
            }
        }
    }

    let mut pairs = [[OrientationPair {
        asked: false,
        best_cost: f64::NEG_INFINITY,
        meeting_rank: None,
        tied: false,
    }; MAX_ORIENTATIONS]; MAX_ORIENTATIONS];
    for origin in 0..origin_seeds.len() {
        for destination in 0..destination_seeds.len() {
            if asked[origin][destination] {
                pairs[origin][destination].asked = true;
                pairs[origin][destination].best_cost = initial_paths[origin][destination]
                    .as_ref()
                    .map(|path| path.total_generalized_cost)
                    .unwrap_or(f64::INFINITY);
            }
        }
    }

    // A queue entry is of use while it can still equal or improve the best
    // cost of a pair of its orientation. Costs in a queue only grow and
    // best costs only fall, so an entry that is of no use is dropped.
    let forward_useful = |pairs: &[[OrientationPair; MAX_ORIENTATIONS]; MAX_ORIENTATIONS],
                          origin: usize,
                          cost: f64| {
        (0..MAX_ORIENTATIONS).any(|destination| {
            let pair = &pairs[origin][destination];
            pair.asked && cost + minimum_destination_cost[destination] <= pair.best_cost
        })
    };
    let backward_useful = |pairs: &[[OrientationPair; MAX_ORIENTATIONS]; MAX_ORIENTATIONS],
                           destination: usize,
                           cost: f64| {
        (0..MAX_ORIENTATIONS).any(|origin| {
            let pair = &pairs[origin][destination];
            pair.asked && cost + minimum_origin_cost[origin] <= pair.best_cost
        })
    };
    let meet = |pair: &mut OrientationPair, rank: usize, cost: f64| {
        if !pair.asked {
            return;
        }
        if cost < pair.best_cost {
            // The pairwise query takes any lower cost; a route that is
            // lower by a rounding error only is as good as tied.
            pair.tied = pair.meeting_rank.is_some_and(|previous| previous != rank)
                && pair.best_cost - cost <= ORIENTATION_TIE;
            pair.best_cost = cost;
            pair.meeting_rank = Some(rank);
        } else if cost - pair.best_cost <= ORIENTATION_TIE
            && pair.meeting_rank.is_some_and(|previous| previous != rank)
        {
            pair.tied = true;
        }
    };

    loop {
        while let Some((payload, cost)) = scratch.forward_heap.peek() {
            if forward_useful(&pairs, payload & 1, cost) {
                break;
            }
            scratch.forward_heap.pop();
        }
        while let Some((payload, cost)) = scratch.backward_heap.peek() {
            if backward_useful(&pairs, payload & 1, cost) {
                break;
            }
            scratch.backward_heap.pop();
        }
        let next_forward_cost = scratch.forward_heap.peek_cost();
        let next_backward_cost = scratch.backward_heap.peek_cost();
        let forward_active = scratch.forward_heap.peek().is_some();
        let backward_active = scratch.backward_heap.peek().is_some();
        if !forward_active && !backward_active {
            break;
        }

        if forward_active && (next_forward_cost <= next_backward_cost || !backward_active) {
            let Some((_, payload, cost)) = scratch.forward_heap.pop() else {
                break;
            };
            let (rank, origin) = (payload >> 1, payload & 1);
            let label = scratch.labels.get(rank);
            if cost > label.cost(origin) {
                continue;
            }
            for (destination, pair) in pairs[origin].iter_mut().enumerate() {
                let backward = label.cost(BACKWARD + destination);
                if backward.is_finite() {
                    meet(pair, rank, cost + backward);
                }
            }
            for (head, weight) in ranked.upward_row(rank) {
                let next_cost = cost + decode_cch_weight(weight);
                if scratch.update(origin, head, next_cost, rank as u32) {
                    scratch.forward_heap.push(
                        edge_order[head as usize] as usize,
                        head as usize * 2 + origin,
                        next_cost,
                    );
                }
            }
        } else {
            let Some((_, payload, cost)) = scratch.backward_heap.pop() else {
                break;
            };
            let (rank, destination) = (payload >> 1, payload & 1);
            let label = scratch.labels.get(rank);
            if cost > label.cost(BACKWARD + destination) {
                continue;
            }
            for (origin, row) in pairs.iter_mut().enumerate() {
                let forward = label.cost(origin);
                if forward.is_finite() {
                    meet(&mut row[destination], rank, forward + cost);
                }
            }
            for (tail, weight) in ranked.downward_row(rank) {
                let next_cost = cost + decode_cch_weight(weight);
                if scratch.update(BACKWARD + destination, tail, next_cost, rank as u32) {
                    scratch.backward_heap.push(
                        edge_order[tail as usize] as usize,
                        tail as usize * 2 + destination,
                        next_cost,
                    );
                }
            }
        }
    }

    std::array::from_fn(|origin| {
        std::array::from_fn(|destination| {
            let pair = pairs[origin][destination];
            if !pair.asked {
                return OrientationAnswer::Skipped;
            }
            if pair.tied {
                return OrientationAnswer::Tied;
            }
            let Some(meeting_rank) = pair.meeting_rank else {
                return OrientationAnswer::Route(initial_paths[origin][destination].take());
            };
            match reconstruct_orientation_path(
                acceleration,
                scratch,
                meeting_rank,
                origin,
                BACKWARD + destination,
                pair.best_cost,
            ) {
                Some(path) => OrientationAnswer::Route(Some(path)),
                None => OrientationAnswer::Tied,
            }
        })
    })
}

/// [`reconstruct_pairwise_path`] on the slots of one pair; `None` when a
/// label on the path is tied.
fn reconstruct_orientation_path(
    acceleration: &AccelerationGraph,
    scratch: &mut OrientationScratch,
    meeting_rank: usize,
    forward_slot: usize,
    backward_slot: usize,
    total_generalized_cost: f64,
) -> Option<RoutePath> {
    let source = acceleration.source.as_ref();
    let mut forward_arcs = std::mem::take(&mut scratch.forward_arcs);
    forward_arcs.clear();
    let mut tied = false;
    let mut cursor = meeting_rank as u32;
    loop {
        let label = scratch.labels.get(cursor as usize);
        tied |= label.tied(forward_slot);
        let parent = label.parent(forward_slot);
        if parent == NO_PARENT {
            break;
        }
        forward_arcs.push(
            HierarchyArc::between(source, parent, cursor)
                .expect("forward parent is joined by an upward arc"),
        );
        cursor = parent;
    }
    let origin_rank = cursor;
    let mut backward_arcs = Vec::new();
    let mut cursor = meeting_rank as u32;
    loop {
        let label = scratch.labels.get(cursor as usize);
        tied |= label.tied(backward_slot);
        let parent = label.parent(backward_slot);
        if parent == NO_PARENT {
            break;
        }
        backward_arcs.push(
            HierarchyArc::between(source, cursor, parent)
                .expect("backward parent is joined by a downward arc"),
        );
        cursor = parent;
    }
    let path = (!tied).then(|| {
        let mut edge_indexes = vec![source.edge_order[origin_rank as usize] as usize];
        let mut unpack_stack = std::mem::take(&mut scratch.unpack_stack);
        for &arc in forward_arcs.iter().rev().chain(&backward_arcs) {
            push_unpacked_arc(acceleration, &mut unpack_stack, arc, &mut edge_indexes);
        }
        scratch.unpack_stack = unpack_stack;
        RoutePath {
            edge_indexes,
            total_generalized_cost,
        }
    });
    scratch.forward_arcs = forward_arcs;
    path
}

/// One state settled by [`recorded_hierarchy_search`].
pub(crate) struct HierarchySettle {
    pub(crate) edge_index: u32,
    pub(crate) cost: f64,
    /// Settled by the backward search toward the destination.
    pub(crate) backward: bool,
    /// Edge of the state this label was relaxed from over a hierarchy arc;
    /// `None` for seeds.
    pub(crate) previous_edge_index: Option<u32>,
}

/// The search of [`accelerated_route_query_seeded`], recording each state
/// as either direction settles it. Returns the settles in order, whether
/// `max_states` stopped the search, and the best up-down cost. `None`
/// without a hierarchy.
pub(crate) fn recorded_hierarchy_search(
    routing_graph: &RoutingGraph,
    origin_seeds: &[(usize, f64)],
    destination_seeds: &[(usize, f64)],
    max_states: usize,
) -> Option<(Vec<HierarchySettle>, bool, Option<f64>)> {
    let acceleration = routing_graph.acceleration.as_ref()?;
    let source = acceleration.source.as_ref();
    let ranked = &acceleration.ranked;
    let edge_rank = source.edge_rank.as_slice();
    let edge_order = source.edge_order.as_slice();
    let minimum_origin_cost = minimum_seed_cost(origin_seeds);
    let minimum_destination_cost = minimum_seed_cost(destination_seeds);

    let mut labels = rustc_hash::FxHashMap::<u32, CchLabel>::default();
    let mut forward_heap = StateHeap::default();
    let mut backward_heap = StateHeap::default();
    for &(edge_index, cost) in origin_seeds {
        let rank = edge_rank[edge_index];
        let label = labels.entry(rank).or_insert(CchLabel::EMPTY);
        if cost < label.forward() {
            label.set_side(false, cost, NO_PARENT);
            forward_heap.push(edge_index, rank as usize, cost);
        }
    }
    for &(edge_index, cost) in destination_seeds {
        let rank = edge_rank[edge_index];
        let label = labels.entry(rank).or_insert(CchLabel::EMPTY);
        if cost < label.backward() {
            label.set_side(true, cost, NO_PARENT);
            backward_heap.push(edge_index, rank as usize, cost);
        }
    }

    let mut settles = Vec::new();
    let mut best_cost = f64::INFINITY;
    let mut truncated = false;
    loop {
        let next_forward_cost = forward_heap.peek_cost();
        let next_backward_cost = backward_heap.peek_cost();
        let forward_active = next_forward_cost + minimum_destination_cost < best_cost;
        let backward_active = next_backward_cost + minimum_origin_cost < best_cost;
        if !forward_active && !backward_active {
            break;
        }
        let backward =
            !(forward_active && (next_forward_cost <= next_backward_cost || !backward_active));
        let popped = if backward {
            backward_heap.pop()
        } else {
            forward_heap.pop()
        };
        let Some((_, rank, cost)) = popped else {
            break;
        };
        let label = labels[&(rank as u32)];
        let (own, parent) = label.side(backward);
        let (other, _) = label.side(!backward);
        if cost > own {
            continue;
        }
        if settles.len() >= max_states {
            truncated = true;
            break;
        }
        settles.push(HierarchySettle {
            edge_index: edge_order[rank],
            cost,
            backward,
            previous_edge_index: (parent != NO_PARENT).then(|| edge_order[parent as usize]),
        });
        if other.is_finite() {
            best_cost = best_cost.min(cost + other);
        }
        let mut relax = |next: u32, weight: u32| {
            let next_cost = cost + decode_cch_weight(weight);
            let label = labels.entry(next).or_insert(CchLabel::EMPTY);
            if next_cost + f64::EPSILON >= label.side(backward).0 {
                return;
            }
            label.set_side(backward, next_cost, rank as u32);
            if backward {
                backward_heap.push(edge_order[next as usize] as usize, next as usize, next_cost);
            } else {
                forward_heap.push(edge_order[next as usize] as usize, next as usize, next_cost);
            }
        };
        if backward {
            for (tail, weight) in ranked.downward_row(rank) {
                relax(tail, weight);
            }
        } else {
            for (head, weight) in ranked.upward_row(rank) {
                relax(head, weight);
            }
        }
    }
    Some((
        settles,
        truncated,
        best_cost.is_finite().then_some(best_cost),
    ))
}

#[cfg(test)]
mod tests;
