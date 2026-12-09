//! Bounded-suboptimal time-dependent routes (the `approximation` request
//! option).
//!
//! The search is the multi-label search of the exact engine with two
//! changes. Labels are ordered by `cost + (1 + epsilon) * potential`, and a
//! replay of the static hierarchy route gives the first upper bound. The
//! potential is the hierarchy distance to the destination under a
//! lower-bound customization of the time-dependent graph (CH-potentials).
//! It is a consistent lower bound on the remaining time-dependent cost
//! whenever no edge can cost less than its profile cost, which
//! [`TemporalBounds::exactness_obstacle`] checks for each request. Then the
//! cost of the returned route is at most `(1 + epsilon)` times the optimum of
//! the exact search. The search stops at once when the replayed static route
//! is already within the bound.

use std::sync::{Arc, Mutex};

use super::*;
use crate::{
    AccelerationGraph, ApproximationOptions, LowerBoundWeights, RouteApproximation,
    accelerated_route_query_seeded, build_lower_bound_weights, build_temporal_routing_graph,
    destination_edge_seeds, origin_edge_seeds, path_respects_restriction_sequences,
    with_destination_potentials,
};

pub(crate) const APPROXIMATE_TEMPORAL_ROUTE_METHOD: &str =
    "time_dependent_weighted_astar_ch_potentials";
pub(crate) const EXACT_TEMPORAL_ROUTE_METHOD: &str = "time_dependent_nondominated_label_setting";
pub(crate) const APPROXIMATE_TEMPORAL_ROUTE_WARNING: &str = "Time-dependent route used the bounded-suboptimal goal-directed label search (approximation.epsilon); its generalized cost is at most (1 + epsilon) times the optimum.";

/// The time-dependent graph of one metric with the lower-bound weights of
/// its transitions. Built once for each metric, by the first request that
/// sets `approximation`.
pub(crate) struct TemporalBounds {
    graph: RoutingGraph,
    /// Lower bounds without traffic speeds above the profile speed.
    weights: Arc<LowerBoundWeights>,
    /// Lower bounds for the traffic data that last asked for them: the
    /// whole week, and the most recent bucket windows first.
    traffic_weights: Mutex<Vec<TrafficBounds>>,
    /// Every edge costs at least its travel time times the time weight, so
    /// the cost of a route bounds its duration.
    cost_bounds_time: bool,
    /// For each cost component: no edge has a negative value.
    nonnegative_components: Vec<bool>,
    /// [`time_varying_speed_factor_edges`] of the dataset schedules.
    speed_factor_edges: Vec<(usize, i64)>,
}

/// Lower-bound weights for historical traffic whose speeds can be above the
/// profile speed.
struct TrafficBounds {
    historical: Arc<crate::HistoricalTraffic>,
    policy: crate::TrafficSpeedPolicy,
    /// The buckets the bound covers; `None` for the whole week.
    window: Option<(u32, u32)>,
    /// For each edge, the bound on `v_traffic / v_profile` in the weights.
    speed_ratio_bounds: Arc<[f32]>,
    weights: Option<Arc<LowerBoundWeights>>,
}

/// The bounds of the metric of `routing_graph`, or why it has none.
pub(crate) fn temporal_bounds(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
) -> Result<Arc<TemporalBounds>, &'static str> {
    let Some(acceleration) = routing_graph.acceleration.as_ref() else {
        return Err("the routing graph has no hierarchy");
    };
    if routing_graph.acceleration_includes_failure_penalties {
        return Err("the hierarchy weights include failure-mode penalties");
    }
    acceleration
        .temporal_bounds
        .get_or_init(|| {
            let graph = build_temporal_routing_graph(topology, metrics).ok()?;
            let nonnegative_components = metrics
                .components
                .iter()
                .map(|component| component.edge_values.iter().all(|value| *value >= 0.0))
                .collect::<Vec<_>>();
            let weights = Arc::new(build_lower_bound_weights(
                &graph,
                acceleration,
                |edge_index| speed_cost_reduction(topology, metrics, edge_index, 1.0),
            )?);
            let speed_factor_edges =
                time_varying_speed_factor_edges(topology, metrics, &TemporalContext::default());
            Some(Arc::new(TemporalBounds {
                graph,
                weights,
                traffic_weights: Mutex::new(Vec::new()),
                cost_bounds_time: cost_bounds_time(metrics),
                nonnegative_components,
                speed_factor_edges,
            }))
        })
        .clone()
        .ok_or("the hierarchy has no lower-bound weights for the time-dependent graph")
}

/// The largest amount by which speeds above the profile speed can take the
/// cost of an edge below its profile cost. The speed can rise by the speed
/// factors above 1 of the edge's schedule (`maxspeed:conditional` and
/// similar rules) and by `traffic_factor`, the bound on
/// `v_traffic / v_profile`. With all of them in force the travel time is
/// `1 / factor` of the profile time; the time cost and the components that
/// scale with the travel time shrink with it.
fn speed_cost_reduction(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    edge_index: usize,
    traffic_factor: f64,
) -> f64 {
    let mode_bit = metrics.mode.access_bit();
    let mut factor = traffic_factor.max(1.0);
    if let Some(rule_set) = imported_rule_set(topology, metrics, edge_index) {
        for rule in &rule_set.rules {
            if let TemporalEffect::SpeedFactor(rule_factor) = rule.effect
                && rule.applies_to_mode(mode_bit)
                && rule_factor.is_finite()
                && rule_factor > 1.0
            {
                factor *= f64::from(rule_factor);
            }
        }
    }
    if factor <= 1.0 {
        return 0.0;
    }
    let Some(travel_time_s) = metrics
        .edge_metrics
        .get(edge_index)
        .and_then(|metric| metric.travel_time_s())
    else {
        return 0.0;
    };
    let mut scaled_cost = travel_time_s * metrics.turn_costs.cost_time_weight.max(0.0);
    for component in &metrics.components {
        if component.scales_with_travel_time && component.weight > 0.0 {
            let value = f64::from(*component.edge_values.get(edge_index).unwrap_or(&0.0));
            scaled_cost += component.weight * value.max(0.0);
        }
    }
    scaled_cost * (1.0 - 1.0 / factor)
}

/// Bucket windows kept for one traffic data set, besides the whole week.
const CACHED_TRAFFIC_WINDOWS: usize = 3;

/// Whether every edge costs at least `time weight * travel time` after the
/// components that shrink with a higher speed are taken off. Then the same
/// holds at every speed, and a route that costs `c` takes at most
/// `c / time weight`.
fn cost_bounds_time(metrics: &CompiledProfileBundle) -> bool {
    let time_weight = metrics.turn_costs.cost_time_weight;
    if time_weight.is_nan() || time_weight <= 0.0 {
        return false;
    }
    metrics
        .edge_metrics
        .iter()
        .enumerate()
        .all(|(edge_index, metric)| {
            let (Some(cost), Some(travel_time_s)) =
                (metric.generalized_cost(), metric.travel_time_s())
            else {
                return true;
            };
            let scaled_components = metrics
                .components
                .iter()
                .filter(|component| component.scales_with_travel_time && component.weight > 0.0)
                .map(|component| {
                    component.weight
                        * f64::from(*component.edge_values.get(edge_index).unwrap_or(&0.0)).max(0.0)
                })
                .sum::<f64>();
            cost - scaled_components >= time_weight * travel_time_s
        })
}

/// A speed factor that can make an edge faster than its profile speed. A
/// factor that is not a number counts, to stay on the safe side.
fn above_one(factor: f32) -> bool {
    factor.is_nan() || factor > 1.0
}

impl TemporalBounds {
    pub(crate) fn graph(&self) -> &RoutingGraph {
        &self.graph
    }

    /// [`validate_speed_factor_wait_policy`] without its pass over all
    /// edges. Returns `false`, having checked nothing, when the scenario of
    /// `context` changes which edges have a time-varying speed factor.
    pub(crate) fn validate_speed_factor_wait_policy(
        &self,
        metrics: &CompiledProfileBundle,
        context: &TemporalContext,
    ) -> Result<bool> {
        let scenario_changes_edges = context.scenario_features.values().any(|feature| {
            feature.force_open
                || feature.replace_rules
                || feature
                    .rules
                    .iter()
                    .any(|rule| matches!(rule.effect, TemporalEffect::SpeedFactor(_)))
        });
        if scenario_changes_edges {
            return Ok(false);
        }
        validate_speed_factor_overlays(metrics, context, &self.speed_factor_edges)?;
        Ok(true)
    }

    /// Weights that are a lower bound on the time-dependent costs of
    /// `context`, or why there are none. The weights allow for the speed
    /// factors of the dataset schedules and for the historical traffic
    /// speeds. Beyond those, every edge must cost at least its profile cost
    /// at every entry time: no scenario or live speed above the bound, and
    /// no cost component below its static value.
    pub(crate) fn lower_bound_weights(
        &self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        acceleration: &AccelerationGraph,
        context: &TemporalContext,
    ) -> Result<Arc<LowerBoundWeights>, &'static str> {
        if let Some(reason) = self.exactness_obstacle(metrics, context) {
            return Err(reason);
        }
        let Some(traffic) = context.traffic.as_ref() else {
            return Ok(self.weights.clone());
        };
        let live_obstacle =
            "a live traffic speed is above the speed bound of the lower-bound weights";
        let historical = match traffic.historical.as_ref() {
            Some(historical) if traffic.policy != crate::TrafficSpeedPolicy::SlowDownOnly => {
                historical
            }
            // Without speeds above the profile speed the plain weights hold.
            _ => {
                let unit = vec![1.0_f32; metrics.edge_metrics.len()];
                return if traffic.live_exceeds_speed_ratio_bounds(
                    topology,
                    &metrics.edge_metrics,
                    &unit,
                ) {
                    Err(live_obstacle)
                } else {
                    Ok(self.weights.clone())
                };
            }
        };
        let (weights, speed_ratio_bounds) =
            self.traffic_bounds(topology, metrics, acceleration, traffic, historical, None);
        let Some(weights) = weights else {
            return Err("the hierarchy has no lower-bound weights for the traffic speeds");
        };
        if traffic.live_exceeds_speed_ratio_bounds(
            topology,
            &metrics.edge_metrics,
            &speed_ratio_bounds,
        ) {
            return Err(live_obstacle);
        }
        Ok(weights)
    }

    /// Tighter weights than [`Self::lower_bound_weights`] for a search from
    /// `departure` whose routes of interest cost less than `upper_bound`:
    /// they allow only for the traffic speeds of the buckets that such a
    /// route can meet. `None` when there are none; the weights of the whole
    /// week then apply.
    pub(crate) fn window_lower_bound_weights(
        &self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        acceleration: &AccelerationGraph,
        context: &TemporalContext,
        departure: OffsetDateTime,
        upper_bound: f64,
    ) -> Option<Arc<LowerBoundWeights>> {
        let traffic = context.traffic.as_ref()?;
        let historical = traffic.historical.as_ref()?;
        if traffic.policy == crate::TrafficSpeedPolicy::SlowDownOnly || !self.cost_bounds_time {
            return None;
        }
        // A label that costs less than the upper bound left at most this
        // long ago, so it enters and leaves its edges inside the window.
        let horizon_s = 1.01 * upper_bound / metrics.turn_costs.cost_time_weight;
        let window = historical.bucket_window(departure, horizon_s)?;
        let (weights, speed_ratio_bounds) = self.traffic_bounds(
            topology,
            metrics,
            acceleration,
            traffic,
            historical,
            Some(window),
        );
        let weights = weights?;
        (!traffic.live_exceeds_speed_ratio_bounds(
            topology,
            &metrics.edge_metrics,
            &speed_ratio_bounds,
        ))
        .then_some(weights)
    }

    /// The cached lower-bound weights of `historical` for `window`, with
    /// their per-edge speed bound; customized on first use.
    fn traffic_bounds(
        &self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        acceleration: &AccelerationGraph,
        traffic: &crate::traffic::TemporalTraffic,
        historical: &Arc<crate::HistoricalTraffic>,
        window: Option<(u32, u32)>,
    ) -> (Option<Arc<LowerBoundWeights>>, Arc<[f32]>) {
        let mut cached = self
            .traffic_weights
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        cached.retain(|bounds| {
            Arc::ptr_eq(&bounds.historical, historical) && bounds.policy == traffic.policy
        });
        let position = match cached.iter().position(|bounds| bounds.window == window) {
            Some(position) => position,
            None => {
                let speed_ratio_bounds: Arc<[f32]> = traffic
                    .historical_speed_ratio_bounds(topology, &metrics.edge_metrics, window)
                    .into();
                let weights = build_lower_bound_weights(&self.graph, acceleration, |edge_index| {
                    speed_cost_reduction(
                        topology,
                        metrics,
                        edge_index,
                        f64::from(speed_ratio_bounds[edge_index]),
                    )
                })
                .map(Arc::new);
                cached.push(TrafficBounds {
                    historical: historical.clone(),
                    policy: traffic.policy,
                    window,
                    speed_ratio_bounds,
                    weights,
                });
                cached.len() - 1
            }
        };
        // Most recent first; the oldest window goes when there are too many.
        let bounds = cached.remove(position);
        let result = (bounds.weights.clone(), bounds.speed_ratio_bounds.clone());
        cached.insert(0, bounds);
        if cached
            .iter()
            .filter(|bounds| bounds.window.is_some())
            .count()
            > CACHED_TRAFFIC_WINDOWS
            && let Some(oldest) = cached.iter().rposition(|bounds| bounds.window.is_some())
        {
            cached.remove(oldest);
        }
        result
    }

    /// Why no speed-aware lower bound holds for `context`, whatever the
    /// traffic speeds; `None` when one does.
    fn exactness_obstacle(
        &self,
        metrics: &CompiledProfileBundle,
        context: &TemporalContext,
    ) -> Option<&'static str> {
        let time_weight = metrics.turn_costs.cost_time_weight;
        if time_weight.is_nan() || time_weight < 0.0 {
            return Some("the profile has a negative time weight");
        }
        let scenario_speeds_up = context.scenario_features.values().any(|feature| {
            feature.speed_factor.is_some_and(above_one)
                || feature.rules.iter().any(|rule| {
                    matches!(rule.effect, TemporalEffect::SpeedFactor(factor) if above_one(factor))
                })
        });
        if scenario_speeds_up {
            return Some("the scenario raises a speed above the profile speed");
        }
        for (component, nonnegative) in metrics.components.iter().zip(&self.nonnegative_components)
        {
            if component.weight == 0.0 {
                continue;
            }
            // The time-dependent cost adds
            // `weight * value * (time multiplier * overlay - static overlay)`
            // with a time multiplier of at least 1.
            let (mut overlay_min, mut overlay_max) = (1.0_f64, 1.0_f64);
            let mut static_overlay = 1.0;
            if let Some(name) = component.overlay_name.as_deref() {
                // A missing overlay value counts as 0.
                (overlay_min, overlay_max) = (0.0, 0.0);
                for value in context
                    .overlays
                    .iter()
                    .flat_map(|series| series.by_feature.values().flatten())
                    .filter_map(|interval| interval.values.get(name))
                {
                    overlay_min = overlay_min.min(*value);
                    overlay_max = overlay_max.max(*value);
                }
                if component.invert_overlay {
                    (overlay_min, overlay_max) = (1.0 - overlay_max, 1.0 - overlay_min);
                } else {
                    static_overlay = 0.0;
                }
            }
            let never_cheaper =
                component.weight > 0.0 && *nonnegative && overlay_min >= static_overlay;
            let unchanged = overlay_min == static_overlay
                && overlay_max == static_overlay
                && (!component.scales_with_travel_time || static_overlay == 0.0);
            if !(never_cheaper || unchanged) {
                return Some("a cost component can be below its static value");
            }
        }
        None
    }
}

/// The `approximation` report of an exact route.
pub(crate) fn exact_route_approximation(
    options: &ApproximationOptions,
    method: &str,
    reason: &str,
) -> RouteApproximation {
    RouteApproximation {
        applied: false,
        epsilon: options.epsilon,
        max_cost_ratio: Some(1.0),
        method: method.to_string(),
        reason: Some(reason.to_string()),
    }
}

pub(crate) fn applied_route_approximation(options: &ApproximationOptions) -> RouteApproximation {
    RouteApproximation {
        applied: true,
        epsilon: options.epsilon,
        max_cost_ratio: Some(1.0 + options.epsilon),
        method: APPROXIMATE_TEMPORAL_ROUTE_METHOD.to_string(),
        reason: None,
    }
}

struct WeightedHeapEntry {
    label_id: usize,
    key: f64,
}

impl PartialEq for WeightedHeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.cmp(other) == Ordering::Equal
    }
}

impl Eq for WeightedHeapEntry {}

impl PartialOrd for WeightedHeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for WeightedHeapEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .key
            .total_cmp(&self.key)
            .then_with(|| other.label_id.cmp(&self.label_id))
    }
}

/// [`temporal_route_between_candidates`] with the bounded-suboptimal search.
/// `static_graph` is the graph with the hierarchy; `bounds` belongs to it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn approximate_temporal_route_between_candidates(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    static_graph: &RoutingGraph,
    bounds: &TemporalBounds,
    weights: &LowerBoundWeights,
    connectivity: &ConnectivityPolicy,
    snap_max_distance_m: f64,
    origin_candidates: &[SnappedPoint],
    destination_candidates: &[SnappedPoint],
    departure: OffsetDateTime,
    max_labels_per_state: usize,
    epsilon: f64,
    context: &TemporalContext,
) -> Result<Option<TemporalCandidatePath>> {
    let acceleration = static_graph
        .acceleration
        .as_ref()
        .expect("temporal bounds require a hierarchy");
    let mut best = None::<TemporalCandidatePath>;
    // With traffic, the first static route that is open bounds the duration
    // of every route of interest, and with it the traffic speeds that the
    // lower bound must allow for.
    let mut window_weights = None;
    if context.traffic.is_some() {
        'pairs: for destination in destination_candidates {
            for origin in origin_candidates {
                let Some(hop_info) =
                    hop_info_for_pair(origin, destination, snap_max_distance_m, connectivity)
                else {
                    continue;
                };
                let Some((generalized_cost, arrival, traversals)) = static_route_replay(
                    topology,
                    metrics,
                    static_graph,
                    bounds,
                    origin,
                    destination,
                    departure,
                    context,
                )?
                else {
                    continue;
                };
                window_weights = bounds.window_lower_bound_weights(
                    topology,
                    metrics,
                    acceleration,
                    context,
                    departure,
                    generalized_cost,
                );
                best = Some(TemporalCandidatePath {
                    origin: origin.clone(),
                    destination: destination.clone(),
                    departure,
                    arrival,
                    generalized_cost,
                    traversals,
                    hop_info,
                });
                break 'pairs;
            }
        }
    }
    let weights = window_weights.as_deref().unwrap_or(weights);
    for destination in destination_candidates {
        let destination_seeds = destination_edge_seeds(&bounds.graph, destination);
        // One set of potentials serves every origin of this destination.
        with_destination_potentials(
            acceleration,
            weights,
            &destination_seeds,
            |potentials| -> Result<()> {
                for origin in origin_candidates {
                    let Some(hop_info) =
                        hop_info_for_pair(origin, destination, snap_max_distance_m, connectivity)
                    else {
                        continue;
                    };
                    // A pair matters only when it beats the best route of
                    // the earlier pairs.
                    let cutoff = best
                        .as_ref()
                        .map_or(f64::INFINITY, |candidate| candidate.generalized_cost);
                    let Some((generalized_cost, arrival, traversals)) =
                        weighted_temporal_route_for_pair(
                            topology,
                            metrics,
                            static_graph,
                            acceleration,
                            bounds,
                            weights,
                            potentials,
                            origin,
                            destination,
                            departure,
                            max_labels_per_state,
                            epsilon,
                            context,
                            cutoff,
                        )?
                    else {
                        continue;
                    };
                    if generalized_cost < cutoff {
                        best = Some(TemporalCandidatePath {
                            origin: origin.clone(),
                            destination: destination.clone(),
                            departure,
                            arrival,
                            generalized_cost,
                            traversals,
                            hop_info,
                        });
                    }
                }
                Ok(())
            },
        )?;
    }
    Ok(best)
}

/// The static hierarchy route of the pair with its time-dependent cost: a
/// route of the search space of [`weighted_temporal_route_for_pair`], so its
/// cost is an upper bound. `None` when the hierarchy has no route, or the
/// route is closed at the times the replay reaches its edges.
#[allow(clippy::too_many_arguments)]
fn static_route_replay(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    static_graph: &RoutingGraph,
    bounds: &TemporalBounds,
    origin: &SnappedPoint,
    destination: &SnappedPoint,
    departure: OffsetDateTime,
    context: &TemporalContext,
) -> Result<Option<(f64, OffsetDateTime, Vec<TemporalTraversal>)>> {
    let origin_seeds = origin_edge_seeds(static_graph, origin);
    let destination_seeds = destination_edge_seeds(static_graph, destination);
    if origin_seeds.is_empty() || destination_seeds.is_empty() {
        return Ok(None);
    }
    let Some(path) = accelerated_route_query_seeded(
        topology,
        static_graph,
        &origin_seeds,
        &destination_seeds,
        None,
    )?
    else {
        return Ok(None);
    };
    let edges = path.edge_indexes;
    // The label search ends at the first destination edge that it enters and
    // starts with at least one other edge.
    let Some((&last, before_last)) = edges.split_last() else {
        return Ok(None);
    };
    if before_last.is_empty()
        || destination_fraction_for_edge(topology, destination, last).is_none()
        || before_last
            .iter()
            .any(|&edge| destination_fraction_for_edge(topology, destination, edge).is_some())
        || !path_respects_restriction_sequences(&bounds.graph, &edges)
    {
        return Ok(None);
    }
    let last_position = edges.len() - 1;
    let path = edges
        .iter()
        .enumerate()
        .map(|(position, &edge)| {
            let fraction = if position == last_position {
                destination_fraction_for_edge(topology, destination, edge).unwrap_or(1.0)
            } else if position == 0 && origin.snapped_edge_id == Some(edge as u32) {
                1.0 - origin.snapped_edge_fraction.unwrap_or(0.0)
            } else {
                1.0
            };
            (edge, fraction)
        })
        .collect::<Vec<_>>();
    Ok(replay_temporal_edge_path(
        topology,
        metrics,
        context,
        &bounds.graph.conditional_turns,
        &path,
        departure,
        departure + Duration::days(366),
    )
    .map(|(_, arrival, generalized_cost, traversals)| (generalized_cost, arrival, traversals)))
}

/// [`temporal_route_for_pair`] with labels ordered by
/// `cost + (1 + epsilon) * potential`. It makes the same labels under the
/// same dominance rule, and stops when no open label can improve the best
/// route by more than the bound allows. Routes that cost `cutoff` or more
/// are of no use to the caller; `None` when the pair has no cheaper route
/// within the bound.
#[allow(clippy::too_many_arguments)]
fn weighted_temporal_route_for_pair(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    static_graph: &RoutingGraph,
    acceleration: &AccelerationGraph,
    bounds: &TemporalBounds,
    weights: &LowerBoundWeights,
    potentials: &mut crate::AStarScratch,
    origin: &SnappedPoint,
    destination: &SnappedPoint,
    departure: OffsetDateTime,
    max_labels_per_state: usize,
    epsilon: f64,
    context: &TemporalContext,
    cutoff: f64,
) -> Result<Option<(f64, OffsetDateTime, Vec<TemporalTraversal>)>> {
    if origin.snapped_edge_id.is_none()
        && destination.snapped_edge_id.is_none()
        && origin.snapped_node_id == destination.snapped_node_id
    {
        return Ok(Some((0.0, departure, Vec::new())));
    }
    if let (
        Some(origin_edge),
        Some(origin_fraction),
        Some(destination_edge),
        Some(destination_fraction),
    ) = (
        origin.snapped_edge_id,
        origin.snapped_edge_fraction,
        destination.snapped_edge_id,
        destination.snapped_edge_fraction,
    ) && origin_edge == destination_edge
        && origin_fraction <= destination_fraction
    {
        let fraction = destination_fraction - origin_fraction;
        let Some(cost) = evaluate_edge_at(
            topology,
            metrics,
            context,
            origin_edge as usize,
            departure,
            fraction,
        ) else {
            return Ok(None);
        };
        return Ok(Some((
            cost.generalized_cost,
            cost.exit_time,
            vec![TemporalTraversal {
                edge_index: origin_edge as usize,
                fraction,
                turn_time_s: 0.0,
                cost,
            }],
        )));
    }

    let routing_graph = &bounds.graph;
    let inflation = 1.0 + epsilon;
    let seeds = if let (Some(edge_id), Some(fraction)) =
        (origin.snapped_edge_id, origin.snapped_edge_fraction)
    {
        vec![(edge_id as usize, 1.0 - fraction)]
    } else {
        routing_graph
            .outgoing_edges(origin.snapped_node_id as usize)
            .iter()
            .map(|edge_index| (*edge_index as usize, 1.0))
            .collect()
    };

    let mut labels = Vec::<TemporalLabel>::new();
    let mut state_labels = HashMap::<SearchStateKey, Vec<usize>>::new();
    let mut heap = BinaryHeap::<WeightedHeapEntry>::new();
    let mut best_target: Option<usize> = None;
    let mut best_cost = cutoff;

    for (edge_index, full_fraction) in seeds {
        let target_fraction = destination_fraction_for_edge(topology, destination, edge_index);
        let fraction = target_fraction.unwrap_or(full_fraction);
        let Some(cost) =
            evaluate_edge_at(topology, metrics, context, edge_index, departure, fraction)
        else {
            continue;
        };
        let generalized_cost = cost.generalized_cost;
        let label_id = labels.len();
        labels.push(TemporalLabel {
            state: SearchStateKey {
                edge_index,
                automaton_state: routing_graph.automaton.transition(0, edge_index),
            },
            arrival: cost.exit_time,
            generalized_cost,
            previous: None,
            traversal: TemporalTraversal {
                edge_index,
                fraction,
                turn_time_s: 0.0,
                cost,
            },
            active: true,
        });
        if target_fraction.is_some() {
            if generalized_cost < best_cost {
                best_cost = generalized_cost;
                best_target = Some(label_id);
            }
            continue;
        }
        let potential = potentials.potential(acceleration, weights, edge_index as u32);
        if generalized_cost + potential >= best_cost {
            continue;
        }
        if insert_nondominated_label(
            &mut labels,
            &mut state_labels,
            label_id,
            max_labels_per_state,
        )? {
            heap.push(WeightedHeapEntry {
                label_id,
                key: generalized_cost + inflation * potential,
            });
        }
    }

    // The static route is worth its hierarchy query only while an
    // open label can still beat the best route.
    let mut incumbent = None;
    if heap.peek().is_some_and(|entry| entry.key < best_cost) {
        incumbent = static_route_replay(
            topology,
            metrics,
            static_graph,
            bounds,
            origin,
            destination,
            departure,
            context,
        )?
        .filter(|candidate| candidate.0 < best_cost);
        if let Some(candidate) = incumbent.as_ref() {
            best_cost = candidate.0;
            best_target = None;
        }
    }
    while let Some(entry) = heap.pop() {
        // Keys only grow along the heap order: no open label can
        // beat the best route by more than the bound.
        if entry.key >= best_cost {
            break;
        }
        if !labels[entry.label_id].active {
            continue;
        }
        let current_state = labels[entry.label_id].state;
        let current_arrival = labels[entry.label_id].arrival;
        let current_cost = labels[entry.label_id].generalized_cost;
        for transition_index in routing_graph.transition_range(current_state.edge_index) {
            let next_edge = routing_graph.transition_edges[transition_index] as usize;
            if routing_graph
                .automaton
                .prohibited_sequence_len(current_state.automaton_state, next_edge)
                .is_some()
            {
                continue;
            }
            let target_fraction = destination_fraction_for_edge(topology, destination, next_edge);
            // The static transition cost bounds the time-dependent
            // one from below, so this rejects most transitions
            // before their edge is evaluated.
            let potential = if target_fraction.is_some() {
                0.0
            } else {
                let potential = potentials.potential(acceleration, weights, next_edge as u32);
                if current_cost + potential >= best_cost {
                    continue;
                }
                potential
            };
            if turn_restricted_at(
                topology,
                metrics,
                context,
                &routing_graph.conditional_turns,
                current_state.edge_index,
                next_edge,
                current_arrival,
            ) {
                continue;
            }
            let turn_time_s =
                turn_penalty_seconds(topology, metrics, current_state.edge_index, next_edge);
            let requested_entry = current_arrival + Duration::seconds_f64(turn_time_s);
            let fraction = target_fraction.unwrap_or(1.0);
            let Some(cost) = evaluate_edge_at(
                topology,
                metrics,
                context,
                next_edge,
                requested_entry,
                fraction,
            ) else {
                continue;
            };
            let generalized_cost = current_cost
                + turn_time_s * metrics.turn_costs.cost_time_weight
                + transition_access_cost(topology, metrics, current_state.edge_index, next_edge)
                + cost.generalized_cost;
            if generalized_cost + potential >= best_cost {
                continue;
            }
            let label_id = labels.len();
            labels.push(TemporalLabel {
                state: SearchStateKey {
                    edge_index: next_edge,
                    automaton_state: routing_graph
                        .automaton
                        .transition(current_state.automaton_state, next_edge),
                },
                arrival: cost.exit_time,
                generalized_cost,
                previous: Some(entry.label_id),
                traversal: TemporalTraversal {
                    edge_index: next_edge,
                    fraction,
                    turn_time_s,
                    cost,
                },
                active: true,
            });
            if target_fraction.is_some() {
                best_cost = generalized_cost;
                best_target = Some(label_id);
                continue;
            }
            if insert_nondominated_label(
                &mut labels,
                &mut state_labels,
                label_id,
                max_labels_per_state,
            )? {
                heap.push(WeightedHeapEntry {
                    label_id,
                    key: generalized_cost + inflation * potential,
                });
            }
        }
    }

    let Some(target) = best_target else {
        return Ok(incumbent);
    };
    let arrival = labels[target].arrival;
    let generalized_cost = labels[target].generalized_cost;
    let mut traversals = Vec::new();
    let mut cursor = Some(target);
    while let Some(label_id) = cursor {
        traversals.push(labels[label_id].traversal.clone());
        cursor = labels[label_id].previous;
    }
    traversals.reverse();
    Ok(Some((generalized_cost, arrival, traversals)))
}
