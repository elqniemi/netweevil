use std::sync::Arc;

use anyhow::{Result, bail};
use netweevil_core::{
    Column, CompiledProfileBundle, DatasetAccelerationBundle, HierarchyExtension,
    RoutingGraphArrays, TopologyBundle,
};
use rayon::prelude::*;

use crate::*;

#[derive(Clone)]
pub(crate) struct RoutePath {
    pub(crate) edge_indexes: Vec<usize>,
    pub(crate) total_generalized_cost: f64,
}

/// Search graph of one profile. The adjacency arrays, hierarchy, automata
/// and lazily built tables are reference counted, so graphs that differ only
/// in their restriction automata
/// ([`RoutingGraph::without_restriction_sequences`]) or only in edge costs
/// (traffic bucket engines, [`RoutingGraph::with_metrics`]) share them. The
/// arrays are shared columns: views of the compiled profile file, or arrays
/// built in memory.
#[derive(Clone)]
pub(crate) struct RoutingGraph {
    pub(crate) edge_spatial_index: Arc<crate::edge_spatial_index::EdgeSpatialIndex>,
    pub(super) first_out: Column<u32>,
    /// End of the row of each node in `edge_order`. A row normally ends where
    /// the next one starts, and then this is `first_out` from its second
    /// value on, in the same memory. Rows of a patched graph
    /// (`network_patch`) can end earlier. The other `*_end` arrays work the
    /// same way.
    pub(super) row_end: Column<u32>,
    pub(super) edge_order: Column<u32>,
    pub(super) incoming_first_out: Column<u32>,
    pub(super) incoming_end: Column<u32>,
    pub(super) incoming_edge_order: Column<u32>,
    pub(crate) edge_costs: Column<f64>,
    pub(super) transition_first_out: Column<u32>,
    pub(super) transition_end: Column<u32>,
    pub(crate) transition_edges: Column<u32>,
    pub(crate) transition_costs: Column<f64>,
    pub(super) reverse_transition_first_out: Column<u32>,
    pub(super) reverse_transition_end: Column<u32>,
    /// Every row of the four arrays above ends where the next one starts, as
    /// in a graph that no network patch changed. Searches then read the end
    /// from the start array, next to the start, and not from a second array.
    pub(super) full_rows: bool,
    pub(crate) reverse_transition_edges: Column<u32>,
    /// Forward transition of each reverse transition, so reverse searches
    /// read the forward costs instead of a permuted copy.
    pub(super) reverse_transition_forward: Column<u32>,
    pub(crate) acceleration: Option<Arc<AccelerationGraph>>,
    /// True when the attached acceleration weights were customized with the
    /// request's failure-mode penalties baked in (degraded graphs only);
    /// plain acceleration weights must never serve failure-mode searches.
    pub(crate) acceleration_includes_failure_penalties: bool,
    pub(crate) automaton: Arc<RestrictionAutomaton>,
    pub(crate) reverse_automaton: Arc<RestrictionAutomaton>,
    /// Original edge of each virtual reverse edge, indexed by edge. Empty
    /// for graphs without virtual edges.
    pub(crate) virtual_reverse_of: Arc<[Option<usize>]>,
    pub(crate) includes_temporal_materialized_directions: bool,
    /// Pairwise turn restrictions under a time condition. Time-dependent
    /// graphs keep these transitions and searches check the condition when
    /// the vehicle reaches the junction; static graphs apply such
    /// restrictions as their `applies_statically` flag says and leave this
    /// empty.
    pub(crate) conditional_turns: Arc<ConditionalTurns>,
    /// Turn penalty seconds per forward transition, unless they take too
    /// many distinct values.
    pub(super) turn_seconds: Option<Arc<TransitionTurnSeconds>>,
}

/// `(from edge, to edge, temporal rule set)` of time-conditional pairwise
/// turn restrictions, sorted. The restriction is in force while its rule
/// set evaluates unavailable, like an edge schedule.
#[derive(Debug, Default)]
pub(crate) struct ConditionalTurns {
    turns: Vec<(u32, u32, u32)>,
}

impl ConditionalTurns {
    /// The time-conditional pairwise restrictions of `topology` that bind
    /// `mode_bit`, whether or not static routing applies them.
    pub(crate) fn for_mode(topology: &TopologyBundle, mode_bit: u16) -> Self {
        let mut turns = topology
            .turn_restrictions
            .iter()
            .filter(|restriction| {
                restriction.mode_mask.contains(mode_bit) && restriction.edge_path.len() == 2
            })
            .filter_map(|restriction| {
                let condition = restriction.condition?;
                Some((
                    restriction.edge_path[0].0,
                    restriction.edge_path[1].0,
                    condition.rule_set_id,
                ))
            })
            .collect::<Vec<_>>();
        turns.sort_unstable();
        turns.dedup();
        Self { turns }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.turns.is_empty()
    }

    /// Rule sets of the conditional restrictions on `from -> to`.
    pub(crate) fn rule_sets(&self, from: usize, to: usize) -> impl Iterator<Item = usize> + '_ {
        let key = (from as u32, to as u32);
        let start = self
            .turns
            .partition_point(|&(from, to, _)| (from, to) < key);
        self.turns[start..]
            .iter()
            .take_while(move |&&(from, to, _)| (from, to) == key)
            .map(|&(_, _, rule_set)| rule_set as usize)
    }
}

/// Turn penalty seconds per forward transition as an index into the few
/// distinct penalty values, so searches avoid recomputing turn geometry.
pub(crate) struct TransitionTurnSeconds {
    pub(super) values: Vec<f64>,
    pub(super) classes: Column<u8>,
}

impl TransitionTurnSeconds {
    pub(crate) fn get(&self, transition_index: usize) -> f64 {
        self.values[self.classes[transition_index] as usize]
    }
}

/// Ends of the rows that start at `first`, when no row ends early.
pub(crate) fn row_ends(first: &Column<u32>) -> Column<u32> {
    first.view(1.min(first.len())..first.len())
}

impl RoutingGraph {
    /// Whether every row ends where the next one starts.
    fn rows_are_full(&self) -> bool {
        self.transition_end
            .same_values_in_memory(&row_ends(&self.transition_first_out))
    }

    /// Exact `turn_penalty_seconds` for every forward transition. `None`
    /// when more than 256 distinct values occur; callers then compute turns
    /// directly.
    pub(crate) fn transition_turn_seconds(&self) -> Option<&TransitionTurnSeconds> {
        self.turn_seconds.as_deref()
    }

    /// `turn_penalty_seconds(previous_edge, next_edge)`, read from the
    /// transition table when the graph has one and the transition belongs to
    /// this graph; computed from the turn geometry otherwise.
    /// The table holds the same values, so both paths agree bit for bit.
    /// `topology` and `metrics` must be the ones the graph was built from.
    pub(crate) fn turn_seconds_between(
        &self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        previous_edge: usize,
        next_edge: usize,
    ) -> f64 {
        if let Some(table) = self.transition_turn_seconds()
            && previous_edge < self.edge_costs.len()
            && let Some(transition_index) = self
                .transition_range(previous_edge)
                .find(|&index| self.transition_edges[index] as usize == next_edge)
        {
            return table.get(transition_index);
        }
        turn_penalty_seconds(topology, metrics, previous_edge, next_edge)
    }

    pub(crate) fn outgoing_edges(&self, node_index: usize) -> &[u32] {
        let start = self.first_out[node_index] as usize;
        let end = if self.full_rows {
            self.first_out[node_index + 1]
        } else {
            self.row_end[node_index]
        } as usize;
        &self.edge_order[start..end]
    }

    pub(crate) fn incoming_edges(&self, node_index: usize) -> &[u32] {
        let start = self.incoming_first_out[node_index] as usize;
        let end = if self.full_rows {
            self.incoming_first_out[node_index + 1]
        } else {
            self.incoming_end[node_index]
        } as usize;
        &self.incoming_edge_order[start..end]
    }

    pub(crate) fn has_restriction_sequences(&self) -> bool {
        !self.automaton.is_trivial()
    }

    pub(crate) fn transition_range(&self, edge_index: usize) -> std::ops::Range<usize> {
        let end = if self.full_rows {
            self.transition_first_out[edge_index + 1]
        } else {
            self.transition_end[edge_index]
        };
        self.transition_first_out[edge_index] as usize..end as usize
    }

    /// Cost of the reverse transition at `reverse_index`: the cost of its
    /// forward transition.
    pub(crate) fn reverse_transition_cost(&self, reverse_index: usize) -> f64 {
        self.transition_costs[self.reverse_transition_forward[reverse_index] as usize]
    }

    pub(crate) fn reverse_transition_range(&self, edge_index: usize) -> std::ops::Range<usize> {
        let end = if self.full_rows {
            self.reverse_transition_first_out[edge_index + 1]
        } else {
            self.reverse_transition_end[edge_index]
        };
        self.reverse_transition_first_out[edge_index] as usize..end as usize
    }

    #[cfg(test)]
    pub(crate) fn has_edge_transition(&self, from_edge: usize, to_edge: usize) -> bool {
        self.transition_range(from_edge)
            .any(|index| self.transition_edges[index] == to_edge as u32)
    }
}

pub(crate) struct AccelerationGraph {
    pub(crate) source: Arc<DatasetAccelerationBundle>,
    /// The customized profile. Its generalized-cost arc weights may be
    /// absent: [`Self::ranked`] holds them.
    pub(crate) metrics: Arc<CompiledProfileBundle>,
    /// The hierarchy with the cost weights.
    pub(crate) ranked: RankedCch,
    /// Service-area weight sets customized on first use when the compiled
    /// profile was loaded without them. `None` for graphs whose weights
    /// carry request-specific penalties (failure modes), which must never
    /// gain plain per-metric weights.
    pub(crate) deferred_metric_weights: Option<Arc<DeferredMetricWeights>>,
    /// For the graph of a network patch: where its deferred weights come
    /// from, so that they are patched too and not customized in full.
    pub(crate) patched_from: Option<PatchedFrom>,
    pub(crate) unpack: UnpackTable,
    /// Lower-bound customization for restriction-aware A* potentials,
    /// built on first use.
    pub(crate) lower_bounds: std::sync::OnceLock<Option<LowerBoundWeights>>,
    /// The time-dependent graph of this metric with its lower-bound
    /// customization, built by the first request that sets `approximation`.
    pub(crate) temporal_bounds: std::sync::OnceLock<Option<Arc<crate::temporal::TemporalBounds>>>,
}

/// The graph that a patched graph differs from, and how.
#[derive(Clone)]
pub(crate) struct PatchedFrom {
    pub(crate) base: Arc<AccelerationGraph>,
    pub(crate) topology: Arc<TopologyBundle>,
    /// Transitions whose weights can differ (see `touched_transitions`).
    pub(crate) transitions: Arc<[(u32, u32)]>,
    /// The hierarchy with the states of edges that the base does not have.
    pub(crate) new_states: Option<Arc<HierarchyExtension>>,
}

impl PatchedFrom {
    /// The hierarchy of the patched graph.
    pub(crate) fn hierarchy(&self) -> &Arc<DatasetAccelerationBundle> {
        match &self.new_states {
            Some(new_states) => &new_states.hierarchy,
            None => &self.base.source,
        }
    }

    /// The weights of `metric` for the patched graph, whose network and
    /// metrics are given, from those of the base graph. `None` when a weight
    /// is too large to encode.
    pub(crate) fn weights(
        &self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        metric: Option<netweevil_profile::ServiceAreaMetric>,
        base: (&Column<u32>, &Column<u32>),
    ) -> ArcWeights {
        let states = self.base.source.state_count() as u32;
        let known = self
            .transitions
            .iter()
            .copied()
            .filter(|&(from, to)| from < states && to < states)
            .collect::<Vec<_>>();
        let weights =
            recustomize_transitions(topology, metrics, metric, &self.base.source, base, &known);
        if weights.overflow {
            return None;
        }
        match &self.new_states {
            None => Some((weights.upward, weights.downward)),
            Some(new_states) => customize_new_states(
                new_states,
                topology,
                metrics,
                metric,
                (&weights.upward, &weights.downward),
            ),
        }
    }
}

type ArcWeights = Option<(Column<u32>, Column<u32>)>;

/// Travel-time and distance CCH weights customized on first use and shared
/// by every routing graph of one prepared engine. Only service areas read
/// them, so route-only servers never hold them in memory.
#[derive(Default)]
pub(crate) struct DeferredMetricWeights {
    travel_time: std::sync::OnceLock<ArcWeights>,
    distance: std::sync::OnceLock<ArcWeights>,
}

impl AccelerationGraph {
    fn compiled_metric_weights(
        &self,
        metric_kind: crate::service_area::ServiceAreaMetricKind,
    ) -> Option<(&Column<u32>, &Column<u32>)> {
        let compiled = self.metrics.acceleration.as_ref()?;
        let (upward, downward) = match metric_kind {
            crate::service_area::ServiceAreaMetricKind::TravelTimeS => {
                (&compiled.time_upward_weight, &compiled.time_downward_weight)
            }
            crate::service_area::ServiceAreaMetricKind::DistanceM => (
                &compiled.distance_upward_weight,
                &compiled.distance_downward_weight,
            ),
        };
        (compiled.source_hierarchy_key == self.source.hierarchy_key
            && upward.len() == self.source.upward_head.len()
            && downward.len() == self.source.downward_tail.len())
        .then_some((upward, downward))
    }

    fn deferred_cell(
        &self,
        metric_kind: crate::service_area::ServiceAreaMetricKind,
    ) -> Option<(
        &std::sync::OnceLock<ArcWeights>,
        netweevil_profile::ServiceAreaMetric,
    )> {
        let deferred = self.deferred_metric_weights.as_deref()?;
        Some(match metric_kind {
            crate::service_area::ServiceAreaMetricKind::TravelTimeS => (
                &deferred.travel_time,
                netweevil_profile::ServiceAreaMetric::TravelTime,
            ),
            crate::service_area::ServiceAreaMetricKind::DistanceM => (
                &deferred.distance,
                netweevil_profile::ServiceAreaMetric::Distance,
            ),
        })
    }

    /// Customized weight sets for a service-area metric over the hierarchy
    /// arcs, or `None` when no arc-aligned weights exist for that metric.
    /// Deferred weights are customized on the first call (blocking
    /// concurrent callers until done); `topology` must be the topology this
    /// graph was built from. Callers fall back to Dijkstra on `None`.
    pub(crate) fn metric_weights(
        &self,
        metric_kind: crate::service_area::ServiceAreaMetricKind,
        topology: &TopologyBundle,
    ) -> Option<(&[u32], &[u32])> {
        self.metric_weight_columns(metric_kind, topology)
            .map(|(upward, downward)| (upward.as_slice(), downward.as_slice()))
    }

    fn metric_weight_columns(
        &self,
        metric_kind: crate::service_area::ServiceAreaMetricKind,
        topology: &TopologyBundle,
    ) -> Option<(&Column<u32>, &Column<u32>)> {
        if let Some(weights) = self.compiled_metric_weights(metric_kind) {
            return Some(weights);
        }
        let (cell, metric) = self.deferred_cell(metric_kind)?;
        cell.get_or_init(|| {
            if let Some(from) = &self.patched_from
                && let Some(base) = from.base.metric_weight_columns(metric_kind, &from.topology)
            {
                return from.weights(topology, &self.metrics, Some(metric), base);
            }
            build_detached(|| {
                netweevil_profile::customize_service_area_metric(
                    topology,
                    &self.metrics,
                    &self.source,
                    metric,
                )
            })
            .map(|(upward, downward)| (Column::share(upward), Column::share(downward)))
        })
        .as_ref()
        .map(|(upward, downward)| (upward, downward))
    }

    /// Whether [`Self::metric_weights`] can return weights, without
    /// customizing deferred ones.
    pub(crate) fn has_metric_weights(
        &self,
        metric_kind: crate::service_area::ServiceAreaMetricKind,
    ) -> bool {
        self.compiled_metric_weights(metric_kind).is_some()
            || self
                .deferred_cell(metric_kind)
                .is_some_and(|(cell, _)| cell.get().is_none_or(Option::is_some))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct SearchStateKey {
    pub(crate) edge_index: usize,
    pub(crate) automaton_state: usize,
}

pub(crate) const NO_PREVIOUS_EDGE: u32 = u32::MAX;
pub(crate) const NO_PREVIOUS_ARC: u32 = u32::MAX;

pub(crate) struct EdgeBasedTopologyView<'a> {
    pub(crate) node_first_out: &'a [u32],
    pub(crate) node_edge_order: &'a [u32],
    pub(crate) edge_transition_first_out: &'a [u32],
    pub(crate) edge_transition_edges: &'a [u32],
}

pub(crate) fn edge_based_topology_view(
    topology: &TopologyBundle,
) -> Option<EdgeBasedTopologyView<'_>> {
    let edge_topology = topology.contiguous_adjacency();
    let edge_count = topology.edge_count();
    if edge_topology.node_first_out.len() != topology.nodes.len() + 1
        || edge_topology.node_edge_order.len() != edge_count
        || edge_topology.edge_transition_first_out.len() != edge_count + 1
    {
        return None;
    }
    let expected_transition_len = edge_topology
        .edge_transition_first_out
        .last()
        .copied()
        .unwrap_or_default() as usize;
    if edge_topology.edge_transition_edges.len() != expected_transition_len {
        return None;
    }
    Some(EdgeBasedTopologyView {
        node_first_out: &edge_topology.node_first_out,
        node_edge_order: &edge_topology.node_edge_order,
        edge_transition_first_out: &edge_topology.edge_transition_first_out,
        edge_transition_edges: &edge_topology.edge_transition_edges,
    })
}

#[allow(clippy::needless_range_loop)]
pub(crate) fn build_edge_based_topology_fallback(
    topology: &TopologyBundle,
) -> netweevil_core::EdgeBasedTopology {
    let mut out_degree = vec![0_u32; topology.nodes.len()];
    let edge_count = topology.edge_count();
    let mut head = vec![0_u32; edge_count];
    for edge_index in 0..edge_count {
        let edge = topology.routing_edge(edge_index);
        out_degree[edge.from.0 as usize] += 1;
        head[edge_index] = edge.to.0;
    }

    let mut node_first_out = vec![0_u32; topology.nodes.len() + 1];
    for (node_index, degree) in out_degree.iter().enumerate() {
        node_first_out[node_index + 1] = node_first_out[node_index] + degree;
    }

    let mut node_edge_order = vec![0_u32; edge_count];
    let mut write_positions = node_first_out[..topology.nodes.len()].to_vec();
    for edge_index in 0..edge_count {
        let edge = topology.routing_edge(edge_index);
        let write_index = &mut write_positions[edge.from.0 as usize];
        node_edge_order[*write_index as usize] = edge_index as u32;
        *write_index += 1;
    }

    let mut edge_transition_first_out = vec![0_u32; edge_count + 1];
    for edge_index in 0..edge_count {
        let head_node = head[edge_index] as usize;
        edge_transition_first_out[edge_index + 1] = edge_transition_first_out[edge_index]
            + (node_first_out[head_node + 1] - node_first_out[head_node]);
    }

    let mut edge_transition_edges = vec![0_u32; edge_transition_first_out[edge_count] as usize];
    let mut transition_write_positions = edge_transition_first_out[..edge_count].to_vec();
    for edge_index in 0..edge_count {
        let head_node = head[edge_index] as usize;
        for &next_edge in &node_edge_order
            [node_first_out[head_node] as usize..node_first_out[head_node + 1] as usize]
        {
            let write_index = &mut transition_write_positions[edge_index];
            edge_transition_edges[*write_index as usize] = next_edge;
            *write_index += 1;
        }
    }

    netweevil_core::EdgeBasedTopology {
        node_first_out: node_first_out.into(),
        node_edge_order: node_edge_order.into(),
        edge_transition_first_out: edge_transition_first_out.into(),
        edge_transition_edges: edge_transition_edges.into(),
        rows: Default::default(),
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RoutingGraphBuildOptions {
    pub(crate) ignore_multi_edge_restriction_sequences: bool,
    pub(crate) search_time_turn_restrictions: bool,
    pub(crate) include_temporal_materialized_directions: bool,
}

pub(crate) fn build_routing_graph(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
) -> Result<RoutingGraph> {
    build_routing_graph_with_options(topology, metrics, RoutingGraphBuildOptions::default())
}

/// Builds the exact-search graph used when request-owned temporal direction
/// rules may enable reverse edges that are intentionally absent from the
/// static graph and its CCH weights.
pub(crate) fn build_temporal_routing_graph(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
) -> Result<RoutingGraph> {
    build_routing_graph_with_options(
        topology,
        metrics,
        RoutingGraphBuildOptions {
            include_temporal_materialized_directions: true,
            ..RoutingGraphBuildOptions::default()
        },
    )
}

pub(crate) fn build_routing_graph_with_options(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    options: RoutingGraphBuildOptions,
) -> Result<RoutingGraph> {
    build_routing_graph_with_options_from_shared(topology, Arc::new(metrics.clone()), None, options)
}

#[cfg(test)]
pub(crate) fn build_routing_graph_from_shared(
    topology: &TopologyBundle,
    metrics: Arc<CompiledProfileBundle>,
    acceleration: Option<Arc<DatasetAccelerationBundle>>,
) -> Result<RoutingGraph> {
    build_routing_graph_with_options_from_shared(
        topology,
        metrics,
        acceleration,
        RoutingGraphBuildOptions::default(),
    )
}

pub(crate) fn build_routing_graph_with_options_from_shared(
    topology: &TopologyBundle,
    metrics: Arc<CompiledProfileBundle>,
    acceleration: Option<Arc<DatasetAccelerationBundle>>,
    options: RoutingGraphBuildOptions,
) -> Result<RoutingGraph> {
    build_routing_graph_with_weights(topology, metrics, None, acceleration, options)
}

/// [`build_routing_graph_with_options_from_shared`] with the hierarchy's
/// cost weights passed separately (see [`build_acceleration_graph`]).
pub(crate) fn build_routing_graph_with_weights(
    topology: &TopologyBundle,
    metrics: Arc<CompiledProfileBundle>,
    weights: Option<CchWeights>,
    acceleration: Option<Arc<DatasetAccelerationBundle>>,
    options: RoutingGraphBuildOptions,
) -> Result<RoutingGraph> {
    let edge_count = topology.edge_count();
    let mode_bit = metrics.mode.access_bit();
    let time_dependent = options.include_temporal_materialized_directions;
    let restrictions = StaticRestrictions::collect(topology, mode_bit, options);
    // Compiled profiles carry the arrays of the plain static graph.
    let stored = if time_dependent || options.search_time_turn_restrictions {
        None
    } else {
        metrics.routing_graph().cloned()
    };
    // Stored lower-bound weights belong to the stored arrays and to the
    // cost weights of the bundle: a graph with other transitions or other
    // weights customizes its own.
    let stored_lower_bounds = stored.is_some() && weights.is_none();
    let arrays = match stored {
        Some(arrays) => {
            arrays
                .validate(topology.nodes.len(), edge_count)
                .map_err(|error| {
                    anyhow::anyhow!("{error}; recompile the profile against the current dataset")
                })?;
            arrays
        }
        None => build_search_arrays(topology, &metrics, time_dependent, restrictions.pairs)?,
    };
    let reverse_restricted_sequences = restrictions
        .sequences
        .iter()
        .map(|sequence| sequence.iter().rev().copied().collect::<Vec<_>>())
        .collect::<Vec<_>>();
    let shared = SharedArrays::new(topology, arrays);
    Ok(RoutingGraph {
        edge_spatial_index: shared.edge_spatial_index,
        row_end: row_ends(&shared.first_out),
        first_out: shared.first_out,
        edge_order: shared.edge_order,
        incoming_end: row_ends(&shared.incoming_first_out),
        incoming_first_out: shared.incoming_first_out,
        incoming_edge_order: shared.incoming_edge_order,
        edge_costs: shared.edge_costs,
        transition_end: row_ends(&shared.transition_first_out),
        transition_first_out: shared.transition_first_out,
        transition_edges: shared.transition_edges,
        transition_costs: shared.transition_costs,
        reverse_transition_end: row_ends(&shared.reverse_transition_first_out),
        full_rows: true,
        reverse_transition_first_out: shared.reverse_transition_first_out,
        reverse_transition_edges: shared.reverse_transition_edges,
        reverse_transition_forward: shared.reverse_transition_forward,
        turn_seconds: shared.turn_seconds,
        // Temporal-inclusive graphs intentionally run exact searches: their
        // scenario-only directions are absent from the static CCH weights.
        // Do not invoke the acceleration loader here, because a missing
        // dataset bundle is expected and warning that the user must re-import
        // would be misleading.
        acceleration: if options.include_temporal_materialized_directions {
            None
        } else {
            build_acceleration_graph(metrics, weights, acceleration, edge_count)?.map(|graph| {
                if stored_lower_bounds
                    && let Some(bounds) = LowerBoundWeights::stored(&graph.metrics, &graph.source)
                {
                    // The lock is new, so nothing is in it yet.
                    let _ = graph.lower_bounds.set(Some(bounds));
                }
                Arc::new(graph)
            })
        },
        acceleration_includes_failure_penalties: false,
        automaton: Arc::new(RestrictionAutomaton::build(&restrictions.sequences)),
        reverse_automaton: Arc::new(RestrictionAutomaton::build(&reverse_restricted_sequences)),
        virtual_reverse_of: Arc::default(),
        includes_temporal_materialized_directions: options.include_temporal_materialized_directions,
        conditional_turns: Arc::new(if time_dependent {
            ConditionalTurns::for_mode(topology, mode_bit)
        } else {
            ConditionalTurns::default()
        }),
    })
}

/// The turn restrictions a static graph applies to one mode.
pub(crate) struct StaticRestrictions {
    /// Forbidden turns `(from edge, to edge)`, left out of the transitions.
    pub(crate) pairs: Vec<(u32, u32)>,
    /// Restricted edge sequences, which searches track with an automaton.
    pub(super) sequences: Vec<Vec<usize>>,
}

impl StaticRestrictions {
    pub(crate) fn collect(
        topology: &TopologyBundle,
        mode_bit: u16,
        options: RoutingGraphBuildOptions,
    ) -> Self {
        // Time-dependent graphs keep conditional pairwise turns as
        // transitions and check them at the junction (see
        // `ConditionalTurns`); conditional sequences keep their static
        // treatment there too.
        let time_dependent = options.include_temporal_materialized_directions;
        let mut pairs = Vec::new();
        let mut sequences = Vec::new();
        for restriction in topology.turn_restrictions.iter().filter(|restriction| {
            restriction.mode_mask.contains(mode_bit) && restriction.applies_statically()
        }) {
            let path = &restriction.edge_path;
            let pairwise = path.len() == 2;
            if path.len() < 2 || (time_dependent && restriction.condition.is_some() && pairwise) {
                continue;
            }
            if pairwise && !options.search_time_turn_restrictions {
                pairs.push((path[0].0, path[1].0));
            } else if pairwise || !options.ignore_multi_edge_restriction_sequences {
                sequences.push(path.iter().map(|edge| edge.0 as usize).collect());
            }
        }
        Self { pairs, sequences }
    }
}

/// Search arrays as the shared columns of a graph. Profiles that agree on
/// the traversable edges share the arrays and the spatial index with each
/// other (see `shared_structure`).
struct SharedArrays {
    edge_spatial_index: Arc<crate::edge_spatial_index::EdgeSpatialIndex>,
    first_out: Column<u32>,
    edge_order: Column<u32>,
    incoming_first_out: Column<u32>,
    incoming_edge_order: Column<u32>,
    edge_costs: Column<f64>,
    transition_first_out: Column<u32>,
    transition_edges: Column<u32>,
    transition_costs: Column<f64>,
    reverse_transition_first_out: Column<u32>,
    reverse_transition_edges: Column<u32>,
    reverse_transition_forward: Column<u32>,
    turn_seconds: Option<Arc<TransitionTurnSeconds>>,
}

impl SharedArrays {
    fn new(topology: &TopologyBundle, arrays: RoutingGraphArrays) -> Self {
        let edge_order = U32_ARRAYS.intern(arrays.edge_order);
        let edge_costs = F64_ARRAYS.intern(arrays.edge_costs);
        let edge_spatial_index = if arrays.tree_nodes.values.is_empty() {
            shared_spatial_index(topology, &edge_order, &edge_costs, || {
                crate::edge_spatial_index::EdgeSpatialIndex::build(topology, &edge_costs)
            })
        } else {
            stored_spatial_index(topology, &edge_order, || {
                crate::edge_spatial_index::EdgeSpatialIndex::from_tree(
                    arrays.tree_nodes.values,
                    arrays.tree_edges.values,
                )
            })
        };
        let transition_edges = U32_ARRAYS.intern(arrays.transition_edges);
        let classes = arrays.turn_second_classes.values;
        let turn_seconds = (classes.len() == transition_edges.len()).then(|| {
            Arc::new(TransitionTurnSeconds {
                values: arrays.turn_second_values,
                classes,
            })
        });
        Self {
            edge_spatial_index,
            first_out: U32_ARRAYS.intern(arrays.first_out),
            edge_order,
            incoming_first_out: U32_ARRAYS.intern(arrays.incoming_first_out),
            incoming_edge_order: U32_ARRAYS.intern(arrays.incoming_edge_order),
            edge_costs,
            transition_first_out: U32_ARRAYS.intern(arrays.transition_first_out),
            transition_edges,
            transition_costs: F64_ARRAYS.intern(arrays.transition_costs),
            reverse_transition_first_out: U32_ARRAYS.intern(arrays.reverse_transition_first_out),
            reverse_transition_edges: U32_ARRAYS.intern(arrays.reverse_transition_edges),
            reverse_transition_forward: U32_ARRAYS.intern(arrays.reverse_transition_forward),
            turn_seconds,
        }
    }
}

impl RoutingGraph {
    /// This graph without its multi-edge restriction sequences, sharing
    /// every array, the hierarchy and the lazily built tables. For graphs
    /// built without search-time turn restrictions, whose pairwise
    /// restrictions are removed transitions and so still apply; the result
    /// matches building with `ignore_multi_edge_restriction_sequences`.
    pub(crate) fn without_restriction_sequences(&self) -> Self {
        Self {
            edge_spatial_index: self.edge_spatial_index.clone(),
            first_out: self.first_out.clone(),
            row_end: self.row_end.clone(),
            edge_order: self.edge_order.clone(),
            incoming_first_out: self.incoming_first_out.clone(),
            incoming_end: self.incoming_end.clone(),
            incoming_edge_order: self.incoming_edge_order.clone(),
            edge_costs: self.edge_costs.clone(),
            transition_first_out: self.transition_first_out.clone(),
            transition_end: self.transition_end.clone(),
            transition_edges: self.transition_edges.clone(),
            transition_costs: self.transition_costs.clone(),
            reverse_transition_first_out: self.reverse_transition_first_out.clone(),
            reverse_transition_end: self.reverse_transition_end.clone(),
            full_rows: self.full_rows,
            reverse_transition_edges: self.reverse_transition_edges.clone(),
            reverse_transition_forward: self.reverse_transition_forward.clone(),
            acceleration: self.acceleration.clone(),
            acceleration_includes_failure_penalties: self.acceleration_includes_failure_penalties,
            automaton: Arc::new(RestrictionAutomaton::build(&[])),
            reverse_automaton: Arc::new(RestrictionAutomaton::build(&[])),
            virtual_reverse_of: self.virtual_reverse_of.clone(),
            includes_temporal_materialized_directions: self
                .includes_temporal_materialized_directions,
            conditional_turns: self.conditional_turns.clone(),
            turn_seconds: self.turn_seconds.clone(),
        }
    }

    /// This graph re-costed for `metrics`, sharing every metric-independent
    /// array. Returns `None` when `metrics` changes which edges are
    /// traversable (a closure), the turn times or the mode, all of which
    /// change the adjacency or the turn table; callers then build a fresh graph. `base_metrics`
    /// must be the metrics this graph was built from, and the hierarchy's
    /// customized weights for `metrics` come from `weights` or, when that is
    /// `None`, from `metrics` itself.
    pub(crate) fn with_metrics(
        &self,
        topology: &TopologyBundle,
        base_metrics: &CompiledProfileBundle,
        metrics: Arc<CompiledProfileBundle>,
        weights: &mut Option<CchWeights>,
    ) -> Option<Self> {
        if self.includes_temporal_materialized_directions
            || self.acceleration_includes_failure_penalties
            || metrics.mode != base_metrics.mode
            || !same_turn_times(&metrics, base_metrics)
            || metrics.edge_metrics.len() != self.edge_costs.len()
        {
            return None;
        }
        let mode_bit = metrics.mode.access_bit();
        let edge_costs = metrics
            .edge_metrics
            .par_iter()
            .enumerate()
            .map(|(edge_index, metric)| {
                // The builder's static usability: no scenario-materialized
                // direction and no access that holds only under a time
                // condition.
                let traversable =
                    netweevil_profile::is_statically_usable(topology, edge_index, mode_bit)
                        && metric.travel_time_s().is_some();
                let cost = metric.generalized_cost().filter(|_| traversable);
                (cost.is_some() == self.edge_costs[edge_index].is_finite())
                    .then(|| cost.unwrap_or(f64::INFINITY))
            })
            .collect::<Option<Vec<_>>>()?;
        // The builder's arithmetic: head cost plus turn seconds times the
        // time weight plus the destination-only entry cost, so the costs
        // equal those of a fresh build bit for bit.
        let turn_seconds = self.transition_turn_seconds();
        let weight = metrics.turn_costs.cost_time_weight;
        let cost_at = |edge_index: usize, transition_index: usize| {
            let next_edge = self.transition_edges[transition_index] as usize;
            let seconds = match turn_seconds {
                Some(turn_seconds) => turn_seconds.get(transition_index),
                None => turn_penalty_seconds(topology, base_metrics, edge_index, next_edge),
            };
            edge_costs[next_edge]
                + (seconds * weight
                    + transition_access_cost(topology, &metrics, edge_index, next_edge))
        };
        let transition_costs = if self.rows_are_full() {
            // Transition ranges are consecutive in edge order, so the
            // per-edge rows concatenate to the transition array.
            (0..edge_costs.len())
                .into_par_iter()
                .flat_map_iter(|edge_index| {
                    let cost_at = &cost_at;
                    self.transition_range(edge_index)
                        .map(move |transition_index| cost_at(edge_index, transition_index))
                })
                .collect::<Vec<_>>()
        } else {
            // Unused slots of a patched graph are never read.
            let mut costs = vec![f64::INFINITY; self.transition_edges.len()];
            for edge_index in 0..edge_costs.len() {
                for transition_index in self.transition_range(edge_index) {
                    costs[transition_index] = cost_at(edge_index, transition_index);
                }
            }
            costs
        };
        if transition_costs.len() != self.transition_edges.len() {
            return None;
        }
        let acceleration = match &self.acceleration {
            Some(base) => Some(Arc::new(base.with_metrics(metrics, weights)?)),
            None => None,
        };
        Some(Self {
            edge_spatial_index: self.edge_spatial_index.clone(),
            first_out: self.first_out.clone(),
            row_end: self.row_end.clone(),
            edge_order: self.edge_order.clone(),
            incoming_first_out: self.incoming_first_out.clone(),
            incoming_end: self.incoming_end.clone(),
            incoming_edge_order: self.incoming_edge_order.clone(),
            edge_costs: Column::share(edge_costs),
            transition_first_out: self.transition_first_out.clone(),
            transition_end: self.transition_end.clone(),
            transition_edges: self.transition_edges.clone(),
            transition_costs: Column::share(transition_costs),
            reverse_transition_first_out: self.reverse_transition_first_out.clone(),
            reverse_transition_end: self.reverse_transition_end.clone(),
            full_rows: self.full_rows,
            reverse_transition_edges: self.reverse_transition_edges.clone(),
            reverse_transition_forward: self.reverse_transition_forward.clone(),
            acceleration,
            acceleration_includes_failure_penalties: false,
            automaton: self.automaton.clone(),
            reverse_automaton: self.reverse_automaton.clone(),
            virtual_reverse_of: self.virtual_reverse_of.clone(),
            includes_temporal_materialized_directions: false,
            conditional_turns: self.conditional_turns.clone(),
            // Turn seconds depend only on the topology and the turn costs,
            // which `with_metrics` requires to be unchanged.
            turn_seconds: self.turn_seconds.clone(),
        })
    }
}

/// Whether two profiles charge bit-identical turn times. The weight of
/// that time in the cost may differ: it scales every transition cost and
/// leaves the adjacency and the turn-seconds table alone.
fn same_turn_times(left: &CompiledProfileBundle, right: &CompiledProfileBundle) -> bool {
    let bits = |metrics: &CompiledProfileBundle| {
        let turns = metrics.turn_costs;
        [
            turns.left_penalty_s,
            turns.right_penalty_s,
            turns.uturn_penalty_s,
            turns.traffic_signal_penalty_s,
            turns.roundabout_entry_penalty_s,
            turns.destination_only_penalty_s,
        ]
        .map(f64::to_bits)
    };
    bits(left) == bits(right)
}

/// Whether two profiles charge bit-identical turn costs.
fn same_turn_costs(left: &CompiledProfileBundle, right: &CompiledProfileBundle) -> bool {
    let bits = |metrics: &CompiledProfileBundle| {
        let turns = metrics.turn_costs;
        [
            turns.left_penalty_s,
            turns.right_penalty_s,
            turns.uturn_penalty_s,
            turns.traffic_signal_penalty_s,
            turns.roundabout_entry_penalty_s,
            turns.cost_time_weight,
            turns.destination_only_penalty_s,
        ]
        .map(f64::to_bits)
    };
    bits(left) == bits(right)
}

impl RoutingGraph {
    /// This graph for `metrics`, which may raise edge costs and close edges
    /// but routes on no edge this graph cannot (avoid sets). The adjacency is
    /// this graph's with closed edges filtered out, in the order a fresh
    /// build lists them, and transition costs use the builder's arithmetic,
    /// so the graph equals a fresh build. `ranked` carries the hierarchy
    /// customized for `metrics` and is taken only when the graph is built.
    /// `None` when `metrics` opens an edge or changes the mode or turn costs,
    /// or when this graph has no turn table or is not a plain static graph.
    pub(crate) fn with_closed_edges(
        &self,
        topology: &TopologyBundle,
        base_metrics: &CompiledProfileBundle,
        metrics: &Arc<CompiledProfileBundle>,
        ranked: &mut Option<RankedCch>,
    ) -> Option<Result<Self>> {
        let turn_seconds = self.transition_turn_seconds()?;
        if self.includes_temporal_materialized_directions
            || self.acceleration_includes_failure_penalties
            || !self.virtual_reverse_of.is_empty()
            || metrics.mode != base_metrics.mode
            || !same_turn_costs(metrics, base_metrics)
            || metrics.edge_metrics.len() != self.edge_costs.len()
            || ranked.is_none() != self.acceleration.is_none()
        {
            return None;
        }
        let mode_bit = metrics.mode.access_bit();
        let edge_count = self.edge_costs.len();
        let mut edge_costs = vec![f64::INFINITY; edge_count];
        for (edge_index, metric) in metrics.edge_metrics.iter().enumerate() {
            let traversable =
                netweevil_profile::is_statically_usable(topology, edge_index, mode_bit)
                    && metric.travel_time_s().is_some();
            if let Some(cost) = metric.generalized_cost().filter(|_| traversable) {
                if !self.edge_costs[edge_index].is_finite() {
                    return None;
                }
                edge_costs[edge_index] = cost;
            }
        }
        let open = |edge: u32| edge_costs[edge as usize].is_finite();

        let node_count = self.first_out.len() - 1;
        let filter_csr = |first_out: &[u32], row_end: &[u32], items: &[u32]| {
            let mut new_first_out = Vec::with_capacity(first_out.len());
            let mut new_items = Vec::with_capacity(items.len());
            new_first_out.push(0);
            for node in 0..node_count {
                new_items.extend(
                    items[first_out[node] as usize..row_end[node] as usize]
                        .iter()
                        .copied()
                        .filter(|&edge| open(edge)),
                );
                new_first_out.push(new_items.len() as u32);
            }
            (new_first_out, new_items)
        };
        let (first_out, edge_order) = filter_csr(&self.first_out, &self.row_end, &self.edge_order);
        let (incoming_first_out, incoming_edge_order) = filter_csr(
            &self.incoming_first_out,
            &self.incoming_end,
            &self.incoming_edge_order,
        );

        // Forward transitions of open edges into open edges, in this graph's
        // order, with costs by the builder's arithmetic.
        let weight = metrics.turn_costs.cost_time_weight;
        let mut transition_first_out = Vec::with_capacity(edge_count + 1);
        let mut transition_edges = Vec::with_capacity(self.transition_edges.len());
        let mut transition_costs = Vec::with_capacity(self.transition_edges.len());
        let mut classes = Vec::with_capacity(self.transition_edges.len());
        let mut kept = vec![u32::MAX; self.transition_edges.len()];
        transition_first_out.push(0);
        for edge_index in 0..edge_count {
            if open(edge_index as u32) {
                for transition_index in self.transition_range(edge_index) {
                    let next_edge = self.transition_edges[transition_index];
                    if !open(next_edge) {
                        continue;
                    }
                    kept[transition_index] = transition_edges.len() as u32;
                    transition_edges.push(next_edge);
                    transition_costs.push(
                        edge_costs[next_edge as usize]
                            + (turn_seconds.get(transition_index) * weight
                                + transition_access_cost(
                                    topology,
                                    base_metrics,
                                    edge_index,
                                    next_edge as usize,
                                )),
                    );
                    classes.push(turn_seconds.classes[transition_index]);
                }
            }
            transition_first_out.push(transition_edges.len() as u32);
        }
        let mut reverse_transition_first_out = Vec::with_capacity(edge_count + 1);
        let mut reverse_transition_edges = Vec::with_capacity(transition_edges.len());
        let mut reverse_transition_forward = Vec::with_capacity(transition_edges.len());
        reverse_transition_first_out.push(0);
        for edge_index in 0..edge_count {
            for reverse_index in self.reverse_transition_range(edge_index) {
                let forward = kept[self.reverse_transition_forward[reverse_index] as usize];
                if forward != u32::MAX {
                    reverse_transition_edges.push(self.reverse_transition_edges[reverse_index]);
                    reverse_transition_forward.push(forward);
                }
            }
            reverse_transition_first_out.push(reverse_transition_edges.len() as u32);
        }

        let acceleration = match (ranked.take(), self.acceleration.as_ref()) {
            (Some(ranked), Some(base)) => match build_acceleration_graph(
                metrics.clone(),
                Some(CchWeights::Ranked(ranked)),
                Some(base.source.clone()),
                edge_count,
            ) {
                Ok(acceleration) => acceleration.map(Arc::new),
                Err(error) => return Some(Err(error)),
            },
            _ => None,
        };
        let shared = SharedArrays::new(
            topology,
            RoutingGraphArrays {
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
                turn_second_values: turn_seconds.values.clone(),
                turn_second_classes: classes.into(),
                ..RoutingGraphArrays::default()
            },
        );
        Some(Ok(Self {
            edge_spatial_index: shared.edge_spatial_index,
            row_end: row_ends(&shared.first_out),
            first_out: shared.first_out,
            edge_order: shared.edge_order,
            incoming_end: row_ends(&shared.incoming_first_out),
            incoming_first_out: shared.incoming_first_out,
            incoming_edge_order: shared.incoming_edge_order,
            edge_costs: shared.edge_costs,
            transition_end: row_ends(&shared.transition_first_out),
            transition_first_out: shared.transition_first_out,
            transition_edges: shared.transition_edges,
            transition_costs: shared.transition_costs,
            reverse_transition_end: row_ends(&shared.reverse_transition_first_out),
            full_rows: true,
            reverse_transition_first_out: shared.reverse_transition_first_out,
            reverse_transition_edges: shared.reverse_transition_edges,
            reverse_transition_forward: shared.reverse_transition_forward,
            turn_seconds: shared.turn_seconds,
            acceleration,
            acceleration_includes_failure_penalties: false,
            automaton: self.automaton.clone(),
            reverse_automaton: self.reverse_automaton.clone(),
            virtual_reverse_of: Arc::default(),
            includes_temporal_materialized_directions: false,
            // Only time-dependent graphs carry conditional turns, and those
            // are never filtered here.
            conditional_turns: Arc::default(),
        }))
    }
}

impl AccelerationGraph {
    /// The graph of a network patch: the hierarchy `source`, this graph's or
    /// an extension of it, with the weights `ranked` of `metrics`.
    pub(super) fn patched(
        &self,
        source: Arc<DatasetAccelerationBundle>,
        metrics: Arc<CompiledProfileBundle>,
        ranked: RankedCch,
    ) -> Self {
        Self {
            unpack: UnpackTable::new(&source),
            source,
            metrics,
            ranked,
            deferred_metric_weights: None,
            patched_from: None,
            lower_bounds: std::sync::OnceLock::new(),
            temporal_bounds: std::sync::OnceLock::new(),
        }
    }

    /// The same hierarchy with the customized weights of `metrics`, taken
    /// from `weights` when given and from the bundle otherwise. Shares the
    /// hierarchy; only the weights are new. `None` when the weights do not
    /// fit the hierarchy or overflow, in which case a fresh build falls back
    /// to exact search.
    fn with_metrics(
        &self,
        metrics: Arc<CompiledProfileBundle>,
        weights: &mut Option<CchWeights>,
    ) -> Option<Self> {
        let compiled = metrics.acceleration.as_ref()?;
        let fits = |upward: &[u32], downward: &[u32]| {
            upward.len() == self.source.upward_head.len()
                && downward.len() == self.source.downward_tail.len()
        };
        // Customized weights move into the graph once they are known to
        // fit; otherwise the caller keeps them for a fresh build.
        let (upward_weight, downward_weight): (Column<u32>, Column<u32>) = match weights {
            Some(CchWeights::Arcs((upward, downward))) => {
                if !fits(upward, downward) || weights_overflow(upward, downward) {
                    return None;
                }
                let Some(CchWeights::Arcs((upward, downward))) = weights.take() else {
                    unreachable!("matched above");
                };
                (upward.into(), downward.into())
            }
            _ if has_weights_for(&metrics, &self.source)
                && fits(&compiled.upward_weight, &compiled.downward_weight)
                && !compiled.has_cost_weight_overflow() =>
            {
                (
                    compiled.upward_weight.clone(),
                    compiled.downward_weight.clone(),
                )
            }
            _ => return None,
        };
        let ranked = self.ranked.with_weights(upward_weight, downward_weight);
        Some(Self {
            source: self.source.clone(),
            metrics,
            ranked,
            deferred_metric_weights: None,
            patched_from: None,
            unpack: UnpackTable::new(&self.source),
            lower_bounds: std::sync::OnceLock::new(),
            temporal_bounds: std::sync::OnceLock::new(),
        })
    }
}

/// Whether a weight was too large to encode, which makes both arrays
/// unusable.
fn weights_overflow(upward: &[u32], downward: &[u32]) -> bool {
    upward
        .par_iter()
        .chain(downward.par_iter())
        .any(|weight| *weight == netweevil_core::CCH_WEIGHT_OVERFLOW)
}

/// `(upward, downward)` generalized-cost weights of a hierarchy, aligned
/// with its arc positions, as customization emits them.
pub(crate) type CchArcWeights = (Vec<u32>, Vec<u32>);

/// Generalized-cost weights for a new acceleration graph.
pub(crate) enum CchWeights {
    /// Weights from customization.
    Arcs(CchArcWeights),
    /// A ranked hierarchy already carrying the weights (re-customized from
    /// another graph over the same dataset hierarchy).
    Ranked(RankedCch),
}

/// The customization tables of one engine's hierarchy and traversable
/// edges, built by the first derived metric and shared with the engines
/// derived from it.
pub(crate) type SharedCustomizer = std::sync::OnceLock<Option<netweevil_profile::CostCustomizer>>;

/// Whether `metrics` carries generalized-cost weights customized on
/// `source`: arrays of the hierarchy's lengths recorded for its key.
pub(crate) fn has_weights_for(
    metrics: &CompiledProfileBundle,
    source: &DatasetAccelerationBundle,
) -> bool {
    metrics.acceleration.as_ref().is_some_and(|compiled| {
        compiled.source_hierarchy_key == source.hierarchy_key
            && compiled.upward_weight.len() == source.upward_head.len()
            && compiled.downward_weight.len() == source.downward_tail.len()
    })
}

/// When `metrics` carries an acceleration header for `dataset_acceleration`
/// but no arc weights customized on it (metrics derived in memory, or a
/// bundle compiled against another hierarchy), customize the
/// generalized-cost weights now and return them for
/// [`build_routing_graph_with_weights`]; the bundle itself is left as it
/// is. Returns `None` for bundles that carry weights for this hierarchy and
/// for bundles that do not belong together, which
/// [`build_acceleration_graph`] reports.
pub(crate) fn customize_loaded_metrics(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    dataset_acceleration: Option<&DatasetAccelerationBundle>,
    customizer: Option<(&SharedCustomizer, &CompiledProfileBundle)>,
) -> Option<CchWeights> {
    let (Some(source), Some(compiled)) = (dataset_acceleration, metrics.acceleration.as_ref())
    else {
        return None;
    };
    if has_weights_for(metrics, source)
        || source.source_topology_bundle_id != metrics.source_topology_bundle_id
        || !source.is_current_format()
        || compiled.algorithm != netweevil_core::CCH_ALGORITHM
        || compiled.schema_version != netweevil_core::COMPILED_ACCELERATION_SCHEMA_VERSION
        || metrics.edge_metrics.len() != topology.edge_count()
    {
        return None;
    }
    if !compiled.upward_weight.is_empty() {
        tracing::warn!(
            profile = %metrics.profile_id,
            "compiled profile weights belong to another CCH hierarchy; customizing at load. \
             Recompile the profile to load its weights directly"
        );
    }
    // Metrics derived from an engine's own (traffic buckets, cost models)
    // reuse its customization tables when they route on the same edges.
    if let Some((shared, base_metrics)) = customizer
        && let Some(weights) = shared
            .get_or_init(|| netweevil_profile::CostCustomizer::new(topology, base_metrics, source))
            .as_ref()
            .and_then(|customizer| customizer.customize(topology, metrics, source))
    {
        return Some(CchWeights::Arcs(weights));
    }
    let weights = netweevil_profile::customize_acceleration(
        topology,
        metrics,
        source,
        compiled.source_acceleration_bundle_id.clone(),
    );
    Some(CchWeights::Arcs((
        weights.upward_weight.into_vec(),
        weights.downward_weight.into_vec(),
    )))
}

/// The ranked hierarchy of `metrics` over `dataset_acceleration`. The cost
/// weights come from `weights` when given (customized at load) and from the
/// bundle's acceleration otherwise, where a mapped bundle's weights are
/// read in place.
pub(crate) fn build_acceleration_graph(
    metrics: Arc<CompiledProfileBundle>,
    weights: Option<CchWeights>,
    dataset_acceleration: Option<Arc<DatasetAccelerationBundle>>,
    edge_count: usize,
) -> Result<Option<AccelerationGraph>> {
    let Some(acceleration) = metrics.acceleration.as_ref() else {
        if dataset_acceleration.is_some() {
            tracing::warn!(
                profile = %metrics.profile_id,
                "compiled profile has no CCH weights although the dataset has an acceleration \
                 bundle; queries fall back to the exact engine. Recompile the profile to restore \
                 accelerated routing"
            );
        }
        return Ok(None);
    };
    let overflow = match &weights {
        Some(CchWeights::Arcs((upward, downward))) => weights_overflow(upward, downward),
        Some(CchWeights::Ranked(ranked)) => {
            let (upward, downward) = ranked.weights();
            weights_overflow(upward, downward)
        }
        // Recorded in the bundle, so that loading one reads no weights.
        None => acceleration.has_cost_weight_overflow(),
    };
    if overflow {
        return Ok(None);
    }
    let Some(topology_source) = dataset_acceleration else {
        // Profiles compiled without a dataset CCH bundle in reach run on the
        // exact engine only.
        tracing::warn!(
            profile = %metrics.profile_id,
            "dataset has no acceleration bundle; queries fall back to the exact engine. \
             Re-import the dataset to build the CCH"
        );
        return Ok(None);
    };
    if topology_source.source_topology_bundle_id != metrics.source_topology_bundle_id {
        bail!(
            "dataset acceleration bundle does not match the compiled topology bundle; re-import the dataset and recompile the profile"
        );
    }
    if !topology_source.is_current_format() {
        bail!(
            "dataset acceleration bundle uses an outdated format (algorithm '{}', schema {}); re-import the dataset",
            topology_source.algorithm,
            topology_source.schema_version
        );
    }
    if acceleration.algorithm != netweevil_core::CCH_ALGORITHM
        || acceleration.schema_version != netweevil_core::COMPILED_ACCELERATION_SCHEMA_VERSION
    {
        bail!(
            "compiled profile acceleration uses an outdated format; recompile the profile against the current dataset"
        );
    }
    if weights.is_none() && acceleration.source_hierarchy_key != topology_source.hierarchy_key {
        bail!(
            "compiled profile weights belong to another CCH hierarchy; recompile the profile against the current dataset"
        );
    }
    if topology_source.state_count() != edge_count || topology_source.validate().is_err() {
        bail!(
            "acceleration topology does not match topology edge count; re-import the dataset and recompile the profile"
        );
    }
    let upward_len = topology_source.upward_head.len();
    let downward_len = topology_source.downward_tail.len();
    for (upward, downward) in [
        (
            &acceleration.time_upward_weight,
            &acceleration.time_downward_weight,
        ),
        (
            &acceleration.distance_upward_weight,
            &acceleration.distance_downward_weight,
        ),
    ] {
        let present = !upward.is_empty() || !downward.is_empty();
        if present && (upward.len() != upward_len || downward.len() != downward_len) {
            bail!("acceleration per-metric weight arrays are inconsistent; recompile the profile");
        }
    }

    let ranked = match weights {
        Some(CchWeights::Ranked(ranked)) => ranked,
        Some(CchWeights::Arcs((upward, downward))) => {
            RankedCch::new(topology_source.clone(), upward.into(), downward.into())
        }
        None => RankedCch::new(
            topology_source.clone(),
            acceleration.upward_weight.clone(),
            acceleration.downward_weight.clone(),
        ),
    };
    let (upward_weight, downward_weight) = ranked.weights();
    if upward_weight.len() != upward_len || downward_weight.len() != downward_len {
        bail!(
            "acceleration arc weights do not match the hierarchy; re-import the dataset and recompile the profile"
        );
    }
    Ok(Some(AccelerationGraph {
        unpack: UnpackTable::new(&topology_source),
        source: topology_source,
        metrics,
        ranked,
        deferred_metric_weights: None,
        patched_from: None,
        lower_bounds: std::sync::OnceLock::new(),
        temporal_bounds: std::sync::OnceLock::new(),
    }))
}
