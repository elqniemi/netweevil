//! Restriction-aware A* for candidates whose hierarchy path violates a
//! multi-edge restriction.
//!
//! The search runs on the same state space and floating-point transition
//! costs as the restriction-aware Dijkstra fallback, so it returns the same
//! optimal cost. Its potential is a CCH distance to the destination seeds
//! under a lower-bound customization: every transition starts at
//! `floor(1024 * cost)` units, so each hierarchy distance is a lower bound
//! on the original cost of any path, restrictions only remove paths, and the
//! potential is consistent. Potentials are evaluated lazily over upward arcs
//! (`pi(x) = min(B(x), min over x -> y of w(x -> y) + pi(y))`, where `B` is
//! the complete backward search space of the destination seeds), as in
//! CH-potentials.

use std::collections::BinaryHeap;
use std::sync::Arc;

use anyhow::{Context, Result};
use netweevil_core::{
    CCH_WEIGHT_INFINITY, CCH_WEIGHT_OVERFLOW, CCH_WEIGHT_SCALE, Column, CompiledProfileBundle,
    DatasetAccelerationBundle, TopologyBundle, decode_cch_weight,
};
use rustc_hash::FxHashMap;

use crate::*;

/// Hierarchy weights whose base arcs round transition costs down: built in
/// memory, or the columns of a compiled profile that stores them.
pub(crate) struct LowerBoundWeights {
    upward: Column<u32>,
    downward: Column<u32>,
}

impl LowerBoundWeights {
    /// The weights a compiled profile stores for `source`, when it stores
    /// them.
    pub(crate) fn stored(
        metrics: &CompiledProfileBundle,
        source: &DatasetAccelerationBundle,
    ) -> Option<Self> {
        let compiled = metrics.acceleration.as_ref()?;
        let (upward, downward) = (
            &compiled.lower_bound_upward_weight,
            &compiled.lower_bound_downward_weight,
        );
        (!upward.is_empty()
            && upward.len() == source.upward_head.len()
            && downward.len() == source.downward_tail.len())
        .then(|| Self {
            upward: upward.clone(),
            downward: downward.clone(),
        })
    }

    /// The upward and the downward weights.
    #[cfg(test)]
    pub(crate) fn arrays(&self) -> (&[u32], &[u32]) {
        (&self.upward, &self.downward)
    }
}

/// Lower-bound weights for `routing_graph`: those its compiled profile
/// stores, or else customized on first use (the first restricted fallback of
/// the graph; concurrent callers wait for the same customization), so
/// engines that never need them never hold them. `None` when the graph has
/// no hierarchy or a transition has no hierarchy arc, in which case callers
/// keep the Dijkstra fallback.
///
/// The customization holds eight bytes for every pair of hierarchy arcs and
/// visits every lower triangle. A large network whose profile stores no
/// weights customizes them only when the machine has the memory
/// ([`customizes_lower_bounds`]); otherwise it has none.
pub(crate) fn lower_bound_weights(routing_graph: &RoutingGraph) -> Option<&LowerBoundWeights> {
    let acceleration = routing_graph.acceleration.as_ref()?;
    acceleration
        .lower_bounds
        .get_or_init(|| {
            let source = acceleration.source.as_ref();
            let bytes = (source.upward_head.len() as u64 + source.downward_tail.len() as u64)
                * std::mem::size_of::<u32>() as u64;
            let memory = netweevil_core::memory_limit().map(|limit| limit.bytes);
            if !customizes_lower_bounds(search_memory(), source.state_count(), bytes, memory) {
                tracing::warn!(
                    profile = %acceleration.metrics.profile_id,
                    bytes,
                    "compiled profile stores no lower-bound weights, and they are not customized \
                     in memory; routes that a multi-edge restriction blocks use the slower exact \
                     search. Compile the profile again to store them"
                );
                return None;
            }
            build_lower_bound_weights(routing_graph, acceleration, |_| 0.0)
        })
        .as_ref()
}

/// Whether an engine customizes, in memory, lower-bound weights of `bytes`
/// that its compiled profile does not store.
///
/// A network below [`SPARSE_SEARCH_STATES`] edge states does, as every
/// network did before profiles stored the weights. A larger one does when
/// the weights take at most half of the memory of the machine (`memory`,
/// `None` on a system that does not report it): its profile is from a
/// version that stored none, and the customization is what that version did.
/// The sparse setting asks for little memory, so it never does.
pub(crate) fn customizes_lower_bounds(
    mode: SearchMemory,
    states: usize,
    bytes: u64,
    memory: Option<u64>,
) -> bool {
    match mode {
        SearchMemory::Dense => true,
        SearchMemory::Sparse => false,
        SearchMemory::Auto => {
            states < SPARSE_SEARCH_STATES || memory.is_none_or(|memory| bytes <= memory / 2)
        }
    }
}

/// Whether `profile compile` stores lower-bound weights for a network of
/// `edge_count` directed edges (see [`compile_lower_bound_weights`]).
pub fn stores_lower_bound_weights(edge_count: usize) -> bool {
    sparse_labels(edge_count)
}

/// Customizes the lower-bound weights of `metrics` on `hierarchy` and keeps
/// them in the compiled profile, so that a stored bundle carries them and an
/// engine reads them from the file. Does this only for networks that search
/// with sparse memory ([`stores_lower_bound_weights`]); for others, and
/// when the weights cannot be built, `metrics` comes back as it is and
/// engines customize on first use as before. Call it after
/// [`compile_routing_graph`], with the topology and hierarchy of the
/// compile.
pub fn compile_lower_bound_weights(
    topology: &TopologyBundle,
    metrics: CompiledProfileBundle,
    hierarchy: &DatasetAccelerationBundle,
) -> Result<CompiledProfileBundle> {
    if !stores_lower_bound_weights(topology.edge_count()) || metrics.acceleration.is_none() {
        return Ok(metrics);
    }
    let metrics = Arc::new(metrics);
    let weights = {
        let graph = build_routing_graph_with_weights(
            topology,
            metrics.clone(),
            None,
            Some(Arc::new(hierarchy.clone())),
            RoutingGraphBuildOptions::default(),
        )?;
        graph
            .acceleration
            .as_deref()
            .and_then(|acceleration| build_lower_bound_weights(&graph, acceleration, |_| 0.0))
    };
    // The graph is gone, so the bundle has one owner again.
    let mut metrics = Arc::unwrap_or_clone(metrics);
    if let (Some(weights), Some(compiled)) = (weights, metrics.acceleration.as_mut()) {
        compiled.lower_bound_upward_weight = weights.upward;
        compiled.lower_bound_downward_weight = weights.downward;
    }
    Ok(metrics)
}

/// Lower-bound weights of `acceleration`'s hierarchy for the transitions of
/// `routing_graph`, which may be a different graph over the same edges (the
/// time-dependent graph of the same metric). `edge_reduction` is the amount
/// by which an edge can cost less than its cost in `routing_graph`; it is
/// taken off every transition into the edge.
pub(crate) fn build_lower_bound_weights(
    routing_graph: &RoutingGraph,
    acceleration: &AccelerationGraph,
    edge_reduction: impl Fn(usize) -> f64,
) -> Option<LowerBoundWeights> {
    let source = acceleration.source.as_ref();
    let mut upward = vec![CCH_WEIGHT_INFINITY; source.upward_head.len()];
    let mut downward = vec![CCH_WEIGHT_INFINITY; source.downward_tail.len()];
    for edge in 0..routing_graph.edge_costs.len() {
        for transition in routing_graph.transition_range(edge) {
            let next = routing_graph.transition_edges[transition] as usize;
            let cost = routing_graph.transition_costs[transition];
            if next == edge || !cost.is_finite() {
                continue;
            }
            let scaled = ((cost - edge_reduction(next)).max(0.0) * CCH_WEIGHT_SCALE).floor();
            if scaled >= f64::from(CCH_WEIGHT_OVERFLOW) {
                return None;
            }
            let arc =
                HierarchyArc::between(source, source.edge_rank[edge], source.edge_rank[next])?;
            let weight = if arc.is_upward() {
                &mut upward[arc.position]
            } else {
                &mut downward[arc.position]
            };
            *weight = (*weight).min(scaled as u32);
        }
    }
    relax_lower_triangles(acceleration, &mut upward, &mut downward);
    if upward.contains(&CCH_WEIGHT_OVERFLOW) || downward.contains(&CCH_WEIGHT_OVERFLOW) {
        return None;
    }
    Some(LowerBoundWeights {
        upward: upward.into(),
        downward: downward.into(),
    })
}

#[derive(Default)]
pub(crate) struct AStarScratch {
    backward: FxHashMap<u32, f64>,
    backward_heap: BinaryHeap<State>,
    potential: FxHashMap<u32, f64>,
    potential_stack: Vec<u32>,
    dist: FxHashMap<SearchStateKey, f64>,
    previous: FxHashMap<SearchStateKey, Option<SearchStateKey>>,
    heap: BinaryHeap<State>,
}

static ASTAR_SCRATCH: ScratchPool<AStarScratch> = ScratchPool::new();

/// Runs `search` with a cleared scratch whose potentials are the
/// lower-bound distances to `destination_seeds`.
pub(crate) fn with_destination_potentials<R>(
    acceleration: &AccelerationGraph,
    weights: &LowerBoundWeights,
    destination_seeds: &[(usize, f64)],
    search: impl FnOnce(&mut AStarScratch) -> R,
) -> R {
    ASTAR_SCRATCH.with(|scratch| {
        scratch.clear();
        scratch.search_backward(acceleration, weights, destination_seeds);
        search(scratch)
    })
}

impl AStarScratch {
    fn clear(&mut self) {
        clear_map(&mut self.backward);
        clear_heap(&mut self.backward_heap);
        clear_map(&mut self.potential);
        self.potential_stack.clear();
        self.potential_stack.shrink_to(RETAINED_SCRATCH_ENTRIES);
        clear_map(&mut self.dist);
        clear_map(&mut self.previous);
        clear_heap(&mut self.heap);
    }

    /// Complete backward search space of the destination seeds under the
    /// lower-bound weights.
    fn search_backward(
        &mut self,
        acceleration: &AccelerationGraph,
        weights: &LowerBoundWeights,
        destination_seeds: &[(usize, f64)],
    ) {
        for &(edge, adjustment) in destination_seeds {
            let known = self.backward.entry(edge as u32).or_insert(f64::INFINITY);
            if adjustment < *known {
                *known = adjustment;
                self.backward_heap.push(State {
                    edge_index: edge,
                    automaton_state: 0,
                    cost: adjustment,
                    score: adjustment,
                });
            }
        }
        while let Some(State {
            edge_index, cost, ..
        }) = self.backward_heap.pop()
        {
            if cost > self.backward[&(edge_index as u32)] {
                continue;
            }
            let source = acceleration.source.as_ref();
            let rank = source.edge_rank[edge_index] as usize;
            for position in source.downward_range(rank) {
                let weight = weights.downward[position];
                if weight == CCH_WEIGHT_INFINITY {
                    continue;
                }
                let (tail_rank, _) = acceleration.ranked.downward_arc(position);
                let previous = source.edge_order[tail_rank as usize];
                let next_cost = cost + decode_cch_weight(weight);
                let known = self.backward.entry(previous).or_insert(f64::INFINITY);
                if next_cost < *known {
                    *known = next_cost;
                    self.backward_heap.push(State {
                        edge_index: previous as usize,
                        automaton_state: 0,
                        cost: next_cost,
                        score: next_cost,
                    });
                }
            }
        }
    }

    /// Lower bound on the remaining cost from `edge` to any destination seed.
    pub(crate) fn potential(
        &mut self,
        acceleration: &AccelerationGraph,
        weights: &LowerBoundWeights,
        edge: u32,
    ) -> f64 {
        if let Some(&known) = self.potential.get(&edge) {
            return known;
        }
        let source = acceleration.source.as_ref();
        self.potential_stack.push(edge);
        while let Some(&state) = self.potential_stack.last() {
            if self.potential.contains_key(&state) {
                self.potential_stack.pop();
                continue;
            }
            let arcs = source.upward_range(source.edge_rank[state as usize] as usize);
            let head_edge = |slot: usize| source.edge_order[source.upward_head[slot] as usize];
            let mut pending = false;
            for slot in arcs.clone() {
                let head = head_edge(slot);
                if weights.upward[slot] != CCH_WEIGHT_INFINITY
                    && !self.potential.contains_key(&head)
                {
                    self.potential_stack.push(head);
                    pending = true;
                }
            }
            if pending {
                continue;
            }
            let mut best = self.backward.get(&state).copied().unwrap_or(f64::INFINITY);
            for slot in arcs {
                let weight = weights.upward[slot];
                if weight == CCH_WEIGHT_INFINITY {
                    continue;
                }
                best = best.min(decode_cch_weight(weight) + self.potential[&head_edge(slot)]);
            }
            self.potential.insert(state, best);
            self.potential_stack.pop();
        }
        self.potential[&edge]
    }
}

/// Exact restriction-aware shortest path between seeded endpoints. Returns
/// `Ok(None)` when no path beats `initial_upper_bound`, mirroring
/// `RestrictedSearchScratch::route_to`; returns `Err` only on internal
/// reconstruction failure. Callers must check `lower_bound_weights` first.
pub(crate) fn restricted_astar_route(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    weights: &LowerBoundWeights,
    origin_seeds: &[(usize, f64)],
    destination_seeds: &[(usize, f64)],
    initial_upper_bound: Option<RoutePath>,
    fallback: &FallbackPolicy,
) -> Result<Option<RoutePath>> {
    let acceleration = routing_graph
        .acceleration
        .as_ref()
        .expect("lower-bound weights require acceleration");
    ASTAR_SCRATCH.with(|scratch| {
        scratch.clear();
        scratch.search_backward(acceleration, weights, destination_seeds);

        let mut destination_adjustments = FxHashMap::<usize, f64>::default();
        for &(edge, adjustment) in destination_seeds {
            destination_adjustments
                .entry(edge)
                .and_modify(|known| *known = known.min(adjustment))
                .or_insert(adjustment);
        }

        for &(edge_index, cost) in origin_seeds {
            let (_, edge_penalty_cost) =
                edge_failure_mode_penalty(metrics, routing_graph, fallback, edge_index);
            let cost = cost + edge_penalty_cost;
            let potential = scratch.potential(acceleration, weights, edge_index as u32);
            if !cost.is_finite() || !potential.is_finite() {
                continue;
            }
            let automaton_state = routing_graph.automaton.transition(0, edge_index);
            let key = SearchStateKey {
                edge_index,
                automaton_state,
            };
            if scratch.dist.get(&key).is_some_and(|&known| known <= cost) {
                continue;
            }
            scratch.dist.insert(key, cost);
            scratch.previous.insert(key, None);
            scratch.heap.push(State {
                edge_index,
                automaton_state,
                cost,
                score: cost + potential,
            });
        }

        let mut best_cost = initial_upper_bound
            .as_ref()
            .map(|path| path.total_generalized_cost)
            .unwrap_or(f64::INFINITY);
        let mut best_state = None;
        // The potential never overestimates the remaining cost, so the
        // minimum key bounds every unexplored completion.
        while scratch
            .heap
            .peek()
            .is_some_and(|state| state.score < best_cost)
        {
            let State {
                edge_index,
                automaton_state,
                cost,
                ..
            } = scratch.heap.pop().expect("peeked state");
            let key = SearchStateKey {
                edge_index,
                automaton_state,
            };
            if cost > scratch.dist[&key] {
                continue;
            }
            if let Some(&adjustment) = destination_adjustments.get(&edge_index)
                && cost + adjustment < best_cost
            {
                best_cost = cost + adjustment;
                best_state = Some(key);
            }
            for transition_index in routing_graph.transition_range(edge_index) {
                let next_edge = routing_graph.transition_edges[transition_index] as usize;
                let Some((_, penalty_cost)) = transition_failure_mode_penalty(
                    topology,
                    metrics,
                    routing_graph,
                    automaton_state,
                    edge_index,
                    next_edge,
                    fallback,
                ) else {
                    continue;
                };
                let next_cost =
                    cost + routing_graph.transition_costs[transition_index] + penalty_cost;
                let next_automaton_state = routing_graph
                    .automaton
                    .transition(automaton_state, next_edge);
                let next_key = SearchStateKey {
                    edge_index: next_edge,
                    automaton_state: next_automaton_state,
                };
                if next_cost + f64::EPSILON
                    >= scratch
                        .dist
                        .get(&next_key)
                        .copied()
                        .unwrap_or(f64::INFINITY)
                {
                    continue;
                }
                let potential = scratch.potential(acceleration, weights, next_edge as u32);
                if !potential.is_finite() {
                    continue;
                }
                scratch.dist.insert(next_key, next_cost);
                scratch.previous.insert(next_key, Some(key));
                scratch.heap.push(State {
                    edge_index: next_edge,
                    automaton_state: next_automaton_state,
                    cost: next_cost,
                    score: next_cost + potential,
                });
            }
        }

        let Some(mut cursor) = best_state else {
            return Ok(initial_upper_bound);
        };
        let mut edge_indexes = Vec::new();
        loop {
            edge_indexes.push(cursor.edge_index);
            let previous = scratch
                .previous
                .get(&cursor)
                .context("failed to reconstruct restricted route path")?;
            let Some(previous) = previous else {
                break;
            };
            cursor = *previous;
        }
        edge_indexes.reverse();
        Ok(Some(RoutePath {
            edge_indexes,
            total_generalized_cost: best_cost,
        }))
    })
}

/// What a large search knows of an edge in the automaton state 0, which
/// nearly every state of a search is in: its potential, which holds for
/// every search to the same destination, and its label in one search. The
/// two are read together, so they share a cache line. The empty cell is all
/// zero bytes.
#[derive(Clone, Copy)]
#[repr(C)]
struct OverlayCell {
    /// Bits of the potential, when `destination` is the number of the
    /// destination of the search.
    potential: u64,
    /// Bits of the cost, when `search` is the number of the running search.
    cost: u64,
    /// [`encode_link`] of the edge before this one; zero for a seed.
    previous_edge: u32,
    /// Automaton state of the edge before this one.
    previous_state: u32,
    /// Number of the search that wrote the label; zero for none.
    search: u32,
    /// Number of the destination that the potential is for; zero for none.
    destination: u32,
}

// SAFETY: every field is an integer, for which all-zero bytes are valid.
unsafe impl bytemuck::Zeroable for OverlayCell {}

/// The cells of the large searches of an [`OverlaySearch`], one for each
/// edge, with the numbers that void what an earlier search and an earlier
/// destination wrote. So the next search needs no reset, and the next
/// destination gets the array as it is, with the pages that it holds.
#[derive(Default)]
pub(crate) struct OverlayCells {
    cells: ZeroedArray<OverlayCell>,
    /// Number of the last search.
    search: u32,
    /// Number of the last destination.
    destination: u32,
}

/// Cells that no search is using.
pub(crate) static OVERLAY_SEARCH_CELLS: ScratchPool<OverlayCells> = ScratchPool::new();

/// Bytes of the cells of the largest network whose cells go back to the
/// pool: eight million edges. Larger arrays are freed with their search.
const POOLED_OVERLAY_CELL_BYTES: usize = 256 << 20;

/// Labels of one search in the maps of the scratch before the search moves
/// to the cells. A search below this labels a small part of the network, and
/// the maps hold it in less memory than the pages of the cells that it would
/// write to; above it, the cells are more than twice as fast.
const OVERLAY_MAP_LABELS: usize = 1 << 16;

/// What a test sets in place of [`OVERLAY_MAP_LABELS`]; `usize::MAX` for
/// nothing.
#[cfg(test)]
static OVERLAY_MAP_LABELS_IN_TESTS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(usize::MAX);

/// Runs `run` with searches that move to the cells once they hold `labels`
/// labels. The test networks are too small for [`OVERLAY_MAP_LABELS`]. One
/// caller at a time; a search of another test that runs meanwhile moves at
/// the same number, which changes no result.
#[cfg(test)]
pub(crate) fn with_overlay_map_labels<R>(labels: usize, run: impl FnOnce() -> R) -> R {
    use std::sync::atomic::Ordering;
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());
    struct Restore;
    impl Drop for Restore {
        fn drop(&mut self) {
            OVERLAY_MAP_LABELS_IN_TESTS.store(usize::MAX, Ordering::SeqCst);
        }
    }
    let _guard = ONE_AT_A_TIME
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore;
    OVERLAY_MAP_LABELS_IN_TESTS.store(labels, Ordering::SeqCst);
    run()
}

fn overlay_map_labels() -> usize {
    #[cfg(test)]
    {
        let labels = OVERLAY_MAP_LABELS_IN_TESTS.load(std::sync::atomic::Ordering::SeqCst);
        if labels != usize::MAX {
            return labels;
        }
    }
    OVERLAY_MAP_LABELS
}

impl OverlayCells {
    /// Makes the cells those of a new destination on a network of
    /// `edge_count` edges.
    fn begin(&mut self, edge_count: usize) {
        if self.cells.len() != edge_count || self.destination == u32::MAX {
            self.clear(edge_count);
        }
        self.destination += 1;
    }

    /// Leaves `edge_count` empty cells.
    fn clear(&mut self, edge_count: usize) {
        self.cells = ZeroedArray::default();
        self.cells.reset(edge_count, &[], false);
        self.search = 0;
        self.destination = 0;
    }
}

/// Exact shortest paths to one set of destination seeds on a network whose
/// edges are closed or cost more than in the compiled profile, one search
/// after the other.
///
/// The potential is the lower-bound distance to the destination seeds, as in
/// [`restricted_astar_route`]. A closed edge removes paths and an extra cost
/// raises them, so the potential stays a lower bound and stays consistent
/// for every search. The backward search space and the potentials are kept
/// between the searches: they depend on the destination only.
///
/// The lower bound is far off when the closed edges or the extra costs
/// of every search force a long way around. [`overlay_potentials`] gives
/// potentials that know them.
///
/// A search starts in the maps of the scratch. One that closes a bridge
/// labels the roads around the detour and stays there. A search for an
/// alternative leaves the corridor of the best route and labels a third to a
/// half of a network of three countries; once it holds
/// [`OVERLAY_MAP_LABELS`] labels it moves to an array of cells
/// ([`OverlayCells`]) and goes on there. The states inside a multi-edge
/// restriction are few and stay in the maps.
pub(crate) struct OverlaySearch<'a> {
    routing_graph: &'a RoutingGraph,
    acceleration: &'a AccelerationGraph,
    weights: &'a LowerBoundWeights,
    destination_adjustments: FxHashMap<usize, f64>,
    scratch: AStarScratch,
    /// The cells, from the first large search on. They hold the potentials
    /// from then on.
    cells: Option<Box<OverlayCells>>,
    /// Whether the labels of the running search are in the cells.
    in_cells: bool,
    /// Labels in the maps after which a search moves to the cells.
    map_labels: usize,
    /// The potentials of every edge, in place of the lower-bound distances:
    /// see [`overlay_potentials`].
    exact: Option<Arc<[f64]>>,
}

impl Drop for OverlaySearch<'_> {
    fn drop(&mut self) {
        if let Some(cells) = self.cells.take()
            && cells.cells.len() * std::mem::size_of::<OverlayCell>() <= POOLED_OVERLAY_CELL_BYTES
        {
            OVERLAY_SEARCH_CELLS.give(cells);
        }
    }
}

impl<'a> OverlaySearch<'a> {
    /// `None` when the graph has no hierarchy or no lower-bound weights.
    ///
    /// With `exact`, the potentials are those of [`overlay_potentials`] for
    /// the same seeds. Every search must then close at least the edges and
    /// add at least the extra costs that the potentials were made with.
    pub(crate) fn new(
        routing_graph: &'a RoutingGraph,
        destination_seeds: &[(usize, f64)],
        exact: Option<Arc<[f64]>>,
    ) -> Option<Self> {
        let acceleration = routing_graph.acceleration.as_deref()?;
        let weights = lower_bound_weights(routing_graph)?;
        let mut scratch = AStarScratch::default();
        if exact.is_none() {
            scratch.search_backward(acceleration, weights, destination_seeds);
        }
        let mut destination_adjustments = FxHashMap::<usize, f64>::default();
        for &(edge, adjustment) in destination_seeds {
            destination_adjustments
                .entry(edge)
                .and_modify(|known| *known = known.min(adjustment))
                .or_insert(adjustment);
        }
        Some(Self {
            routing_graph,
            acceleration,
            weights,
            destination_adjustments,
            scratch,
            cells: None,
            in_cells: false,
            map_labels: overlay_map_labels(),
            exact,
        })
    }

    /// The potential of `edge`, when it is evaluated.
    #[inline]
    fn known_potential(&self, edge: u32) -> Option<f64> {
        match &self.cells {
            Some(cells) => {
                let cell = cells.cells.get(edge as usize);
                (cell.destination == cells.destination).then(|| f64::from_bits(cell.potential))
            }
            None => self.scratch.potential.get(&edge).copied(),
        }
    }

    #[inline]
    fn set_potential(&mut self, edge: u32, potential: f64) {
        match &mut self.cells {
            Some(cells) => {
                let destination = cells.destination;
                let cell = cells.cells.get_mut(edge as usize);
                cell.potential = potential.to_bits();
                cell.destination = destination;
            }
            None => {
                self.scratch.potential.insert(edge, potential);
            }
        }
    }

    /// Lower bound on the remaining cost from `edge` to any destination
    /// seed, as [`AStarScratch::potential`] gives it.
    #[inline]
    fn potential(&mut self, edge: usize) -> f64 {
        if let Some(exact) = &self.exact {
            return exact[edge];
        }
        match self.known_potential(edge as u32) {
            Some(potential) => potential,
            None => self.evaluate_potential(edge as u32),
        }
    }

    #[cold]
    #[inline(never)]
    fn evaluate_potential(&mut self, edge: u32) -> f64 {
        let acceleration = self.acceleration;
        let source = acceleration.source.as_ref();
        let weights = self.weights;
        let mut stack = std::mem::take(&mut self.scratch.potential_stack);
        stack.push(edge);
        while let Some(&state) = stack.last() {
            if self.known_potential(state).is_some() {
                stack.pop();
                continue;
            }
            let arcs = source.upward_range(source.edge_rank[state as usize] as usize);
            let head_edge = |slot: usize| source.edge_order[source.upward_head[slot] as usize];
            let mut pending = false;
            for slot in arcs.clone() {
                let head = head_edge(slot);
                if weights.upward[slot] != CCH_WEIGHT_INFINITY
                    && self.known_potential(head).is_none()
                {
                    stack.push(head);
                    pending = true;
                }
            }
            if pending {
                continue;
            }
            let mut best = self
                .scratch
                .backward
                .get(&state)
                .copied()
                .unwrap_or(f64::INFINITY);
            for slot in arcs {
                let weight = weights.upward[slot];
                if weight == CCH_WEIGHT_INFINITY {
                    continue;
                }
                let onward = self
                    .known_potential(head_edge(slot))
                    .expect("the potentials of the heads are evaluated first");
                best = best.min(decode_cch_weight(weight) + onward);
            }
            self.set_potential(state, best);
            stack.pop();
        }
        self.scratch.potential_stack = stack;
        self.known_potential(edge)
            .expect("the potential of the edge is evaluated")
    }

    /// The cell of the label of `key`, when the labels of its automaton
    /// state are in the cells.
    #[inline]
    fn label_cells(&self, key: SearchStateKey) -> Option<&OverlayCells> {
        match &self.cells {
            Some(cells) if self.in_cells && key.automaton_state == 0 => Some(cells),
            _ => None,
        }
    }

    /// The cost of a state in the running search; infinite while it has
    /// none.
    #[inline]
    fn cost_of(&self, key: SearchStateKey) -> f64 {
        match self.label_cells(key) {
            Some(cells) => {
                let cell = cells.cells.get(key.edge_index);
                if cell.search == cells.search {
                    f64::from_bits(cell.cost)
                } else {
                    f64::INFINITY
                }
            }
            None => self
                .scratch
                .dist
                .get(&key)
                .copied()
                .unwrap_or(f64::INFINITY),
        }
    }

    /// Records the cost of `key`, reached from `previous`.
    #[inline]
    fn label(&mut self, key: SearchStateKey, cost: f64, previous: Option<SearchStateKey>) {
        match &mut self.cells {
            Some(cells) if self.in_cells && key.automaton_state == 0 => {
                write_label(cells, key.edge_index, cost, previous);
            }
            _ => {
                self.scratch.dist.insert(key, cost);
                self.scratch.previous.insert(key, previous);
            }
        }
    }

    /// The state that `key` was reached from; `None` for a seed.
    fn previous_of(&self, key: SearchStateKey) -> Result<Option<SearchStateKey>> {
        let Some(cells) = self.label_cells(key) else {
            return self
                .scratch
                .previous
                .get(&key)
                .copied()
                .context("failed to reconstruct the route path");
        };
        let cell = cells.cells.get(key.edge_index);
        anyhow::ensure!(
            cell.search == cells.search,
            "failed to reconstruct the route path"
        );
        let previous_edge = decode_link(cell.previous_edge);
        Ok(
            (previous_edge != NO_PREVIOUS_EDGE).then_some(SearchStateKey {
                edge_index: previous_edge as usize,
                automaton_state: cell.previous_state as usize,
            }),
        )
    }

    /// Moves the running search from the maps to the cells: the labels of
    /// the automaton state 0, and with the first move the potentials.
    #[cold]
    #[inline(never)]
    fn move_to_cells(&mut self) {
        let edge_count = self.routing_graph.edge_costs.len();
        let mut cells = self.cells.take().unwrap_or_else(|| {
            let mut cells = OVERLAY_SEARCH_CELLS.take();
            cells.begin(edge_count);
            cells
        });
        if cells.search == u32::MAX {
            // The numbers are used up: start again with empty cells. Their
            // potentials go with them and are evaluated again.
            cells.clear(edge_count);
            cells.destination = 1;
        }
        cells.search += 1;
        let destination = cells.destination;
        for (edge, potential) in self.scratch.potential.drain() {
            let cell = cells.cells.get_mut(edge as usize);
            cell.potential = potential.to_bits();
            cell.destination = destination;
        }
        let previous = &self.scratch.previous;
        for (key, &cost) in &self.scratch.dist {
            if key.automaton_state == 0 {
                write_label(&mut cells, key.edge_index, cost, previous[key]);
            }
        }
        self.scratch.dist.retain(|key, _| key.automaton_state != 0);
        self.scratch
            .previous
            .retain(|key, _| key.automaton_state != 0);
        self.cells = Some(cells);
        self.in_cells = true;
    }

    /// The cheapest path from `origin_seeds` that uses no edge for which
    /// `closed` holds, when entering an edge costs `extra` of it on top of
    /// its compiled cost (`extra` is never negative). `None` when there is
    /// no path, or none below `upper_bound`. The cost of the path includes
    /// the extra costs.
    pub(crate) fn route(
        &mut self,
        origin_seeds: &[(usize, f64)],
        closed: impl Fn(usize) -> bool,
        extra: impl Fn(usize) -> f64,
        upper_bound: f64,
    ) -> Result<Option<RoutePath>> {
        let routing_graph = self.routing_graph;
        self.in_cells = false;
        clear_map(&mut self.scratch.dist);
        clear_map(&mut self.scratch.previous);
        clear_heap(&mut self.scratch.heap);
        for &(edge_index, cost) in origin_seeds {
            if closed(edge_index) {
                continue;
            }
            let cost = cost + extra(edge_index);
            let potential = self.potential(edge_index);
            if !cost.is_finite() || !potential.is_finite() {
                continue;
            }
            let automaton_state = routing_graph.automaton.transition(0, edge_index);
            let key = SearchStateKey {
                edge_index,
                automaton_state,
            };
            if self.cost_of(key) <= cost {
                continue;
            }
            self.label(key, cost, None);
            self.scratch.heap.push(State {
                edge_index,
                automaton_state,
                cost,
                score: cost + potential,
            });
        }

        let mut best_cost = upper_bound;
        let mut best_state = None;
        let mut settled = 0_u32;
        while self
            .scratch
            .heap
            .peek()
            .is_some_and(|state| state.score < best_cost)
        {
            settled = settled.wrapping_add(1);
            if settled.is_multiple_of(16_384) {
                netweevil_core::progress::check_cancelled()?;
            }
            if !self.in_cells && self.scratch.dist.len() >= self.map_labels {
                self.move_to_cells();
            }
            let State {
                edge_index,
                automaton_state,
                cost,
                ..
            } = self.scratch.heap.pop().expect("peeked state");
            let key = SearchStateKey {
                edge_index,
                automaton_state,
            };
            if cost > self.cost_of(key) {
                continue;
            }
            if let Some(&adjustment) = self.destination_adjustments.get(&edge_index)
                && cost + adjustment < best_cost
            {
                best_cost = cost + adjustment;
                best_state = Some(key);
            }
            for transition_index in routing_graph.transition_range(edge_index) {
                let next_edge = routing_graph.transition_edges[transition_index] as usize;
                if closed(next_edge)
                    || routing_graph
                        .automaton
                        .prohibited_sequence_len(automaton_state, next_edge)
                        .is_some()
                {
                    continue;
                }
                let next_cost =
                    cost + routing_graph.transition_costs[transition_index] + extra(next_edge);
                let next_automaton_state = routing_graph
                    .automaton
                    .transition(automaton_state, next_edge);
                let next_key = SearchStateKey {
                    edge_index: next_edge,
                    automaton_state: next_automaton_state,
                };
                if next_cost + f64::EPSILON >= self.cost_of(next_key) {
                    continue;
                }
                let potential = self.potential(next_edge);
                if !potential.is_finite() {
                    continue;
                }
                self.label(next_key, next_cost, Some(key));
                self.scratch.heap.push(State {
                    edge_index: next_edge,
                    automaton_state: next_automaton_state,
                    cost: next_cost,
                    score: next_cost + potential,
                });
            }
        }

        let Some(mut cursor) = best_state else {
            return Ok(None);
        };
        let mut edge_indexes = Vec::new();
        loop {
            edge_indexes.push(cursor.edge_index);
            let Some(previous) = self.previous_of(cursor)? else {
                break;
            };
            cursor = previous;
        }
        edge_indexes.reverse();
        Ok(Some(RoutePath {
            edge_indexes,
            total_generalized_cost: best_cost,
        }))
    }
}

/// What [`overlay_potentials`] takes off a distance, as a share of it and in
/// units of cost. A distance to the destination is a sum from the
/// destination backward; a search adds the same costs forward. The two sums
/// round differently, by far less than this.
const POTENTIAL_MARGIN_SHARE: f64 = 1.0 / (1_u64 << 30) as f64;
const POTENTIAL_MARGIN: f64 = 1e-9;

/// Potentials of an [`OverlaySearch`] to `destination_seeds` that know the
/// closed edges and the extra costs: for each edge the cost of the cheapest
/// way from its end to a destination seed that uses no edge of `closed`,
/// with `extra` for entering an edge. Infinite for an edge with no way.
///
/// The potential of a search must not be above the cost that is left. These
/// are that cost, less a margin for rounding, on the network that `closed`
/// and `extra` describe. A search that closes more edges or adds more cost
/// has more left, so they hold for it too, and they are consistent. They do
/// not hold for a search that closes less or adds less. Multi-edge
/// restrictions are left out, which only lowers them.
///
/// One search over the whole network backward, and eight bytes for each
/// edge: worth it when many searches to these seeds follow.
pub(crate) fn overlay_potentials(
    routing_graph: &RoutingGraph,
    destination_seeds: &[(usize, f64)],
    closed: impl Fn(usize) -> bool,
    extra: impl Fn(usize) -> f64,
) -> Result<Arc<[f64]>> {
    let mut distance = vec![f64::INFINITY; routing_graph.edge_costs.len()];
    let mut heap = BinaryHeap::new();
    for &(edge, adjustment) in destination_seeds {
        if !closed(edge) && adjustment < distance[edge] {
            distance[edge] = adjustment;
            heap.push(State {
                edge_index: edge,
                automaton_state: 0,
                cost: adjustment,
                score: adjustment,
            });
        }
    }
    let mut settled = 0_u32;
    while let Some(State {
        edge_index, cost, ..
    }) = heap.pop()
    {
        if cost > distance[edge_index] {
            continue;
        }
        settled = settled.wrapping_add(1);
        if settled.is_multiple_of(16_384) {
            netweevil_core::progress::check_cancelled()?;
        }
        // A search pays the extra cost of this edge when it enters it,
        // whichever edge it comes from.
        let onward = cost + extra(edge_index);
        for reverse_index in routing_graph.reverse_transition_range(edge_index) {
            let previous = routing_graph.reverse_transition_edges[reverse_index] as usize;
            let candidate = onward + routing_graph.reverse_transition_cost(reverse_index);
            if candidate < distance[previous] && !closed(previous) {
                distance[previous] = candidate;
                heap.push(State {
                    edge_index: previous,
                    automaton_state: 0,
                    cost: candidate,
                    score: candidate,
                });
            }
        }
    }
    for value in &mut distance {
        if value.is_finite() {
            *value -= value.abs() * POTENTIAL_MARGIN_SHARE + POTENTIAL_MARGIN;
        }
    }
    Ok(distance.into())
}

/// Writes the label of the automaton state 0 of `edge` for the running
/// search of `cells`.
#[inline]
fn write_label(cells: &mut OverlayCells, edge: usize, cost: f64, previous: Option<SearchStateKey>) {
    let search = cells.search;
    let cell = cells.cells.get_mut(edge);
    cell.search = search;
    cell.cost = cost.to_bits();
    (cell.previous_edge, cell.previous_state) = match previous {
        Some(previous) => (
            encode_link(previous.edge_index as u32),
            previous.automaton_state as u32,
        ),
        None => (encode_link(NO_PREVIOUS_EDGE), 0),
    };
}
