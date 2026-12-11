//! The goal-directed label search for time-dependent routes: the default
//! for routes with `departure_time` (exact), and the bounded-suboptimal
//! search of the `approximation` request option.
//!
//! The search is the multi-label search of the exhaustive engine with two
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
//!
//! # When the search equals the exhaustive one
//!
//! Both searches drop a label that another label of the same state beats in
//! cost and in arrival time. That rule is only sound while an earlier
//! arrival can do whatever a later one can. A street that is closed for a
//! window (without waiting), a turn restriction that lifts, or a traffic
//! speed that changes breaks it: the later label can pass where the earlier
//! one could not, or pay less. The two searches then keep different labels
//! and can return different routes. The exhaustive search runs one search
//! per pair of snap candidates and takes its first upper bound from an
//! earliest-arrival search; this search runs all candidates together and
//! takes it from the static route.
//!
//! [`TimeVariation`] therefore records, for every edge and turn the search
//! evaluates, when its time-dependent behaviour first changes after the
//! departure. A label that matters costs less than the returned route, so
//! it arrives before `departure + cost / time weight` (when every edge
//! costs at least its travel time times the time weight). When no evaluated
//! edge or turn changes before that instant, every label that matters saw a
//! network that does not depend on time, both searches are exact on it, and
//! their costs are equal. Otherwise the caller runs the exhaustive search
//! (`epsilon` 0) or reports that the bound is not proven (`epsilon` above
//! 0).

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
            let graph =
                crate::build_detached(|| build_temporal_routing_graph(topology, metrics)).ok()?;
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

/// How far ahead of the departure [`TimeVariation`] looks for the first
/// change of an edge or a turn.
const VARIATION_SCAN: Duration = Duration::hours(12);

/// When the time-dependent behaviour of the edges and turns that a search
/// evaluated first changes after the departure.
struct TimeVariation {
    departure: OffsetDateTime,
    scan_until: OffsetDateTime,
    edges: rustc_hash::FxHashSet<usize>,
    turns: rustc_hash::FxHashSet<(usize, usize)>,
    /// The first change of any evaluated edge or turn within the scan.
    first_change: Option<OffsetDateTime>,
    /// An evaluated edge or turn can change after the scan.
    changes_later: bool,
    /// The search stopped because a change lies within its time window.
    stopped: bool,
}

impl TimeVariation {
    fn new(departure: OffsetDateTime) -> Self {
        Self {
            departure,
            scan_until: departure + VARIATION_SCAN,
            edges: Default::default(),
            turns: Default::default(),
            first_change: None,
            changes_later: false,
            stopped: false,
        }
    }

    fn record(&mut self, change: Option<OffsetDateTime>) {
        match change {
            Some(change) => {
                self.first_change =
                    Some(self.first_change.map_or(change, |first| first.min(change)));
            }
            None => self.changes_later = true,
        }
    }

    /// The minutes after the departure up to the end of the scan; rules and
    /// live closures change on whole minutes only.
    fn minutes(&self) -> impl Iterator<Item = OffsetDateTime> + use<> {
        let first = self.departure
            - Duration::seconds(i64::from(self.departure.second()))
            - Duration::nanoseconds(i64::from(self.departure.nanosecond()))
            + Duration::minutes(1);
        let until = self.scan_until;
        std::iter::successors(Some(first), |minute| Some(*minute + Duration::minutes(1)))
            .take_while(move |minute| *minute <= until)
    }

    /// Records when the schedule, the traffic speed or an overlay value of
    /// `edge_index` first differs from its state at the departure.
    fn note_edge(
        &mut self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        context: &TemporalContext,
        edge_index: usize,
    ) {
        let feature = || topology.edge_source_way_id(edge_index);
        let rule_set = imported_rule_set(topology, metrics, edge_index);
        let scenario = if context.scenario_features.is_empty() {
            None
        } else {
            context.scenario_features.get(&feature())
        };
        let traffic = context
            .traffic
            .as_ref()
            .filter(|traffic| traffic.affects_edge(edge_index));
        if rule_set.is_none()
            && scenario.is_none()
            && traffic.is_none()
            && context.overlays.is_empty()
        {
            return;
        }
        if !self.edges.insert(edge_index) {
            return;
        }
        let mode_bit = metrics.mode.access_bit();
        if has_time_varying_rules(rule_set, scenario, mode_bit)
            || traffic.is_some_and(|traffic| traffic.has_closure(edge_index))
        {
            let zone = context.timezones(topology).edge_zone(topology, edge_index);
            let rules = |timestamp| {
                if traffic.is_some_and(|traffic| traffic.closed_at(edge_index, timestamp)) {
                    return RuleEvaluation::Unavailable;
                }
                evaluate_rules(
                    rule_set,
                    scenario,
                    mode_bit,
                    topology.edge_source_direction(edge_index),
                    timestamp,
                    zone,
                    &context.holidays,
                )
            };
            let at_departure = rules(self.departure);
            let change = self.minutes().find(|minute| rules(*minute) != at_departure);
            self.record(change);
        }
        if let (Some(traffic), Some(metric)) = (traffic, metrics.edge_metrics.get(edge_index)) {
            match traffic.first_speed_change(
                topology,
                metric,
                edge_index,
                self.departure,
                self.scan_until,
            ) {
                Ok(Some(change)) => self.record(Some(change)),
                Ok(None) => {}
                Err(()) => self.record(None),
            }
        }
        if !context.overlays.is_empty() {
            let feature = feature();
            let (from, until) = (
                self.departure.unix_timestamp(),
                self.scan_until.unix_timestamp(),
            );
            // Any interval boundary counts, whatever its values.
            for boundary in context
                .overlays
                .iter()
                .filter_map(|series| series.by_feature.get(&feature))
                .flatten()
                .flat_map(|interval| [interval.start_unix_s, interval.end_unix_s])
                .filter(|boundary| *boundary > from)
            {
                self.record(
                    (boundary <= until)
                        .then(|| OffsetDateTime::from_unix_timestamp(boundary).ok())
                        .flatten(),
                );
            }
        }
    }

    /// Records when a time-conditional restriction on the turn first
    /// starts or lifts.
    fn note_turn(
        &mut self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        context: &TemporalContext,
        turns: &crate::ConditionalTurns,
        from_edge: usize,
        to_edge: usize,
    ) {
        if turns.is_empty()
            || turns.rule_sets(from_edge, to_edge).next().is_none()
            || !self.turns.insert((from_edge, to_edge))
        {
            return;
        }
        let restricted = |timestamp| {
            turn_restricted_at(
                topology, metrics, context, turns, from_edge, to_edge, timestamp,
            )
        };
        let at_departure = restricted(self.departure);
        let change = self
            .minutes()
            .find(|minute| restricted(*minute) != at_departure);
        self.record(change);
    }

    /// Whether an evaluated edge or turn changes within the time window of
    /// the labels that cost less than `cost`: up to `horizon_s(cost)` after
    /// the departure, or at any time when there is no such bound.
    fn within(&self, horizon_s: Option<f64>) -> bool {
        match horizon_s {
            Some(horizon_s) => {
                let end = self.departure + Duration::seconds_f64(horizon_s);
                self.first_change.is_some_and(|change| change <= end)
                    || (self.changes_later && end > self.scan_until)
            }
            None => self.first_change.is_some() || self.changes_later,
        }
    }
}

/// Why a request that passed every other check still got the exhaustive
/// search, or a route without a proven bound.
pub(crate) const TIME_VARIATION_OBSTACLE: &str = "a schedule, turn restriction, overlay or traffic speed on the searched roads changes while the route is under way";

/// The `approximation` report of a goal-directed route whose bound is not
/// proven, because the network changed within the time window of the
/// search.
pub(crate) fn unproven_route_approximation(options: &ApproximationOptions) -> RouteApproximation {
    RouteApproximation {
        applied: true,
        epsilon: options.epsilon,
        max_cost_ratio: None,
        method: APPROXIMATE_TEMPORAL_ROUTE_METHOD.to_string(),
        reason: Some(format!(
            "{TIME_VARIATION_OBSTACLE}; the cost bound is not proven for this route"
        )),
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

/// A route of the goal-directed search with the snap candidates it joins,
/// as positions in the candidate lists of the request.
struct FoundRoute {
    generalized_cost: f64,
    arrival: OffsetDateTime,
    traversals: Vec<TemporalTraversal>,
    origin: usize,
    destination: usize,
}

/// A snap candidate with its position in the candidate list of the request.
type Candidate<'a> = (usize, &'a SnappedPoint);

/// Whether the pair needs no search: both ends on one node, or on one edge
/// with the destination ahead of the origin.
fn is_trivial_pair(origin: &SnappedPoint, destination: &SnappedPoint) -> bool {
    if origin.snapped_edge_id.is_none()
        && destination.snapped_edge_id.is_none()
        && origin.snapped_node_id == destination.snapped_node_id
    {
        return true;
    }
    matches!(
        (
            origin.snapped_edge_id,
            origin.snapped_edge_fraction,
            destination.snapped_edge_id,
            destination.snapped_edge_fraction,
        ),
        (Some(origin_edge), Some(origin_fraction), Some(destination_edge), Some(destination_fraction))
            if origin_edge == destination_edge && origin_fraction <= destination_fraction
    )
}

/// The origin and destination candidates that one search can serve
/// together: every pair of them is allowed by the connectivity policy, no
/// other pair is, and no pair is trivial. `None` when the allowed pairs are
/// not such a product; each pair then gets its own search.
fn joint_search_candidates<'a>(
    origin_candidates: &'a [SnappedPoint],
    destination_candidates: &'a [SnappedPoint],
    snap_max_distance_m: f64,
    connectivity: &ConnectivityPolicy,
) -> Option<(Vec<Candidate<'a>>, Vec<Candidate<'a>>)> {
    let allowed = |origin: &SnappedPoint, destination: &SnappedPoint| {
        !crate::same_edge_reverse_pair(origin, destination)
            && hop_info_for_pair(origin, destination, snap_max_distance_m, connectivity).is_some()
    };
    let origins = origin_candidates
        .iter()
        .enumerate()
        .filter(|(_, origin)| {
            destination_candidates
                .iter()
                .any(|destination| allowed(origin, destination))
        })
        .collect::<Vec<_>>();
    let destinations = destination_candidates
        .iter()
        .enumerate()
        .filter(|(_, destination)| {
            origin_candidates
                .iter()
                .any(|origin| allowed(origin, destination))
        })
        .collect::<Vec<_>>();
    let product = origins.iter().all(|(_, origin)| {
        destinations.iter().all(|(_, destination)| {
            allowed(origin, destination) && !is_trivial_pair(origin, destination)
        })
    });
    (product && !origins.is_empty() && !destinations.is_empty()).then_some((origins, destinations))
}

/// [`temporal_route_between_candidates`] with the goal-directed search: the
/// cheapest route over all allowed pairs of snap candidates, at most
/// `(1 + epsilon)` times the optimum. `static_graph` is the graph with the
/// hierarchy; `bounds` belongs to it.
///
/// One search serves all candidates together when it can
/// ([`joint_search_candidates`]). Otherwise, and when that search runs into
/// the label guard, each pair gets its own search.
///
/// The flag of the result tells whether an edge or turn that the search
/// evaluated changes within the time window of the route (see the module
/// documentation). The result then need not equal the exhaustive search.
/// With `stop_on_variation` the search ends as soon as that is certain and
/// returns no route with the flag.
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
    stop_on_variation: bool,
    context: &TemporalContext,
) -> Result<(Option<TemporalCandidatePath>, bool)> {
    let search = GoalDirectedSearch {
        topology,
        metrics,
        static_graph,
        acceleration: static_graph
            .acceleration
            .as_ref()
            .expect("temporal bounds require a hierarchy"),
        bounds,
        departure,
        max_labels_per_state,
        epsilon,
        context,
        stop_on_variation,
        variation: std::cell::RefCell::new(TimeVariation::new(departure)),
    };
    // Whether the network changed within the time window of `found`.
    let varies = |found: Option<&FoundRoute>| {
        let variation = search.variation.borrow();
        variation.stopped
            || variation.within(found.and_then(|found| search.horizon_s(found.generalized_cost)))
    };
    let candidate_path = |found: FoundRoute| {
        let origin = &origin_candidates[found.origin];
        let destination = &destination_candidates[found.destination];
        hop_info_for_pair(origin, destination, snap_max_distance_m, connectivity).map(|hop_info| {
            TemporalCandidatePath {
                origin: origin.clone(),
                destination: destination.clone(),
                departure,
                arrival: found.arrival,
                generalized_cost: found.generalized_cost,
                traversals: found.traversals,
                hop_info,
            }
        })
    };
    if let Some((origins, destinations)) = joint_search_candidates(
        origin_candidates,
        destination_candidates,
        snap_max_distance_m,
        connectivity,
    ) && let Ok(found) = search.joint_route(weights, &origins, &destinations)
    {
        let varies = varies(found.as_ref());
        return Ok((found.and_then(candidate_path), varies));
    }
    if search.variation.borrow().stopped {
        return Ok((None, true));
    }

    let mut best = None::<FoundRoute>;
    // With traffic, the first static route that is open bounds the duration
    // of every route of interest, and with it the traffic speeds that the
    // lower bound must allow for.
    let mut window_weights = None;
    if context.traffic.is_some() {
        'pairs: for (destination_index, destination) in destination_candidates.iter().enumerate() {
            for (origin_index, origin) in origin_candidates.iter().enumerate() {
                if crate::same_edge_reverse_pair(origin, destination)
                    || hop_info_for_pair(origin, destination, snap_max_distance_m, connectivity)
                        .is_none()
                {
                    continue;
                }
                let Some(found) = search.static_route_replay(
                    &[(origin_index, origin)],
                    &[(destination_index, destination)],
                )?
                else {
                    continue;
                };
                window_weights = search.window_weights(found.generalized_cost);
                best = Some(found);
                break 'pairs;
            }
        }
    }
    let weights = window_weights.as_deref().unwrap_or(weights);
    for (destination_index, destination) in destination_candidates.iter().enumerate() {
        let destination_seeds = destination_edge_seeds(&bounds.graph, destination);
        // One set of potentials serves every origin of this destination.
        with_destination_potentials(
            search.acceleration,
            weights,
            &destination_seeds,
            |potentials| -> Result<()> {
                for (origin_index, origin) in origin_candidates.iter().enumerate() {
                    if crate::same_edge_reverse_pair(origin, destination)
                        || hop_info_for_pair(origin, destination, snap_max_distance_m, connectivity)
                            .is_none()
                    {
                        continue;
                    }
                    // A pair matters only when it beats the best route of
                    // the earlier pairs, or equals it and comes first in
                    // (origin, destination) order, as in the exhaustive
                    // search.
                    let pair = (origin_index, destination_index);
                    let cutoff = best.as_ref().map_or(f64::INFINITY, |found| {
                        if pair < (found.origin, found.destination) {
                            found.generalized_cost.next_up()
                        } else {
                            found.generalized_cost
                        }
                    });
                    let Some(found) = search.pair_route(
                        weights,
                        potentials,
                        (origin_index, origin),
                        (destination_index, destination),
                        cutoff,
                    )?
                    else {
                        continue;
                    };
                    if found.generalized_cost < cutoff {
                        best = Some(found);
                    }
                    if search.variation.borrow().stopped {
                        break;
                    }
                }
                Ok(())
            },
        )?;
        if search.variation.borrow().stopped {
            return Ok((None, true));
        }
    }
    let varies = varies(best.as_ref());
    Ok((best.and_then(candidate_path), varies))
}

/// The request of one goal-directed route search.
struct GoalDirectedSearch<'a> {
    topology: &'a TopologyBundle,
    metrics: &'a CompiledProfileBundle,
    static_graph: &'a RoutingGraph,
    acceleration: &'a AccelerationGraph,
    bounds: &'a TemporalBounds,
    departure: OffsetDateTime,
    max_labels_per_state: usize,
    epsilon: f64,
    context: &'a TemporalContext,
    /// End the search when a change of the network lies within its time
    /// window for certain.
    stop_on_variation: bool,
    variation: std::cell::RefCell<TimeVariation>,
}

impl GoalDirectedSearch<'_> {
    /// The longest time after the departure at which a label that costs
    /// less than `cost` can arrive; `None` when the cost does not bound it.
    fn horizon_s(&self, cost: f64) -> Option<f64> {
        let time_weight = self.metrics.turn_costs.cost_time_weight;
        (self.bounds.cost_bounds_time && cost.is_finite()).then(|| 1.01 * cost / time_weight + 1.0)
    }

    fn note_edge(&self, edge_index: usize) {
        self.variation.borrow_mut().note_edge(
            self.topology,
            self.metrics,
            self.context,
            edge_index,
        );
    }

    fn note_turn(&self, from_edge: usize, to_edge: usize) {
        self.variation.borrow_mut().note_turn(
            self.topology,
            self.metrics,
            self.context,
            &self.bounds.graph.conditional_turns,
            from_edge,
            to_edge,
        );
    }

    /// [`TemporalBounds::window_lower_bound_weights`] for routes that cost
    /// less than `upper_bound`.
    fn window_weights(&self, upper_bound: f64) -> Option<Arc<LowerBoundWeights>> {
        self.bounds.window_lower_bound_weights(
            self.topology,
            self.metrics,
            self.acceleration,
            self.context,
            self.departure,
            upper_bound,
        )
    }

    /// One search from all `origins` to all `destinations`
    /// ([`joint_search_candidates`]).
    fn joint_route(
        &self,
        weights: &LowerBoundWeights,
        origins: &[Candidate<'_>],
        destinations: &[Candidate<'_>],
    ) -> Result<Option<FoundRoute>> {
        // The static route of the hierarchy over all candidates is the
        // first upper bound, and with traffic it bounds the speeds that the
        // lower bound must allow for.
        let incumbent = self.static_route_replay(origins, destinations)?;
        let window_weights = incumbent
            .as_ref()
            .filter(|_| self.context.traffic.is_some())
            .and_then(|found| self.window_weights(found.generalized_cost));
        let weights = window_weights.as_deref().unwrap_or(weights);
        let destination_seeds = destinations
            .iter()
            .flat_map(|(_, destination)| destination_edge_seeds(&self.bounds.graph, destination))
            .collect::<Vec<_>>();
        with_destination_potentials(
            self.acceleration,
            weights,
            &destination_seeds,
            |potentials| {
                let mut incumbent = Some(incumbent);
                self.label_search(
                    weights,
                    potentials,
                    origins,
                    destinations,
                    f64::INFINITY,
                    &mut || Ok(incumbent.take().flatten()),
                )
            },
        )
    }

    /// [`temporal_route_for_pair`] with the goal-directed search. Routes
    /// that cost `cutoff` or more are of no use to the caller; `None` when
    /// the pair has no cheaper route within the bound.
    fn pair_route(
        &self,
        weights: &LowerBoundWeights,
        potentials: &mut crate::AStarScratch,
        (origin_index, origin): Candidate<'_>,
        (destination_index, destination): Candidate<'_>,
        cutoff: f64,
    ) -> Result<Option<FoundRoute>> {
        let found = |generalized_cost, arrival, traversals| FoundRoute {
            generalized_cost,
            arrival,
            traversals,
            origin: origin_index,
            destination: destination_index,
        };
        if origin.snapped_edge_id.is_none()
            && destination.snapped_edge_id.is_none()
            && origin.snapped_node_id == destination.snapped_node_id
        {
            return Ok(Some(found(0.0, self.departure, Vec::new())));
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
            self.note_edge(origin_edge as usize);
            let Some(cost) = evaluate_edge_at(
                self.topology,
                self.metrics,
                self.context,
                origin_edge as usize,
                self.departure,
                fraction,
            ) else {
                return Ok(None);
            };
            return Ok(Some(found(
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
        let origins = [(origin_index, origin)];
        let destinations = [(destination_index, destination)];
        self.label_search(
            weights,
            potentials,
            &origins,
            &destinations,
            cutoff,
            &mut || self.static_route_replay(&origins, &destinations),
        )
    }

    /// The static hierarchy route from `origins` to `destinations` with its
    /// time-dependent cost: a route of the search space of
    /// [`Self::label_search`], so its cost is an upper bound. `None` when
    /// the hierarchy has no route, or the route is closed at the times the
    /// replay reaches its edges.
    fn static_route_replay(
        &self,
        origins: &[Candidate<'_>],
        destinations: &[Candidate<'_>],
    ) -> Result<Option<FoundRoute>> {
        let topology = self.topology;
        let origin_seeds = origins
            .iter()
            .flat_map(|(_, origin)| origin_edge_seeds(self.static_graph, origin))
            .collect::<Vec<_>>();
        let destination_seeds = destinations
            .iter()
            .flat_map(|(_, destination)| destination_edge_seeds(self.static_graph, destination))
            .collect::<Vec<_>>();
        if origin_seeds.is_empty() || destination_seeds.is_empty() {
            return Ok(None);
        }
        let Some(path) = accelerated_route_query_seeded(
            topology,
            self.static_graph,
            &origin_seeds,
            &destination_seeds,
            None,
        )?
        else {
            return Ok(None);
        };
        let edges = path.edge_indexes;
        // The label search ends at the first destination edge that it
        // enters and starts with at least one other edge.
        let Some((&last, before_last)) = edges.split_last() else {
            return Ok(None);
        };
        if before_last.is_empty()
            || !path_respects_restriction_sequences(&self.bounds.graph, &edges)
        {
            return Ok(None);
        }
        // The replayed route can be the result, so its edges and turns
        // count as evaluated.
        for (position, &edge) in edges.iter().enumerate() {
            self.note_edge(edge);
            if position > 0 {
                self.note_turn(edges[position - 1], edge);
            }
        }
        let first = edges[0];
        let last_position = edges.len() - 1;
        let mut best = None::<FoundRoute>;
        // The route belongs to each pair whose seeds hold its end edges;
        // with one candidate at each end that is the pair itself.
        for &(origin_index, origin) in origins {
            let starts_here = match origin.snapped_edge_id {
                Some(edge) => edge as usize == first,
                None => topology.routing_edge(first).from.0 == origin.snapped_node_id,
            };
            if !starts_here {
                continue;
            }
            for &(destination_index, destination) in destinations {
                if destination_fraction_for_edge(topology, destination, last).is_none()
                    || before_last.iter().any(|&edge| {
                        destination_fraction_for_edge(topology, destination, edge).is_some()
                    })
                {
                    continue;
                }
                let path = edges
                    .iter()
                    .enumerate()
                    .map(|(position, &edge)| {
                        let fraction = if position == last_position {
                            destination_fraction_for_edge(topology, destination, edge)
                                .unwrap_or(1.0)
                        } else if position == 0 && origin.snapped_edge_id == Some(edge as u32) {
                            1.0 - origin.snapped_edge_fraction.unwrap_or(0.0)
                        } else {
                            1.0
                        };
                        (edge, fraction)
                    })
                    .collect::<Vec<_>>();
                let Some((_, arrival, _, traversals)) = replay_temporal_edge_path(
                    topology,
                    self.metrics,
                    self.context,
                    &self.bounds.graph.conditional_turns,
                    &path,
                    self.departure,
                    self.departure + Duration::days(366),
                ) else {
                    continue;
                };
                let generalized_cost = label_order_cost(topology, self.metrics, &traversals);
                if best
                    .as_ref()
                    .is_none_or(|found| generalized_cost < found.generalized_cost)
                {
                    best = Some(FoundRoute {
                        generalized_cost,
                        arrival,
                        traversals,
                        origin: origin_index,
                        destination: destination_index,
                    });
                }
            }
        }
        Ok(best)
    }

    /// The label search of [`temporal_route_for_pair`] from the seeds of
    /// all `origins` to the nearest of `destinations`, with labels ordered
    /// by `cost + (1 + epsilon) * potential`. `potentials` holds the lower
    /// bounds to the destination seeds under `weights`. The search makes
    /// the labels of the exhaustive search under the same dominance rule,
    /// and stops when no open label can improve the best route by more
    /// than the bound allows.
    ///
    /// A route ends at the first edge of its destination that it enters.
    /// With several destinations a label also passes through such an edge
    /// on its way to the others.
    ///
    /// Routes that cost `cutoff` or more are of no use to the caller.
    /// `incumbent` gives the first upper bound; the search asks for it only
    /// while an open label can still beat the best route.
    fn label_search(
        &self,
        weights: &LowerBoundWeights,
        potentials: &mut crate::AStarScratch,
        origins: &[Candidate<'_>],
        destinations: &[Candidate<'_>],
        cutoff: f64,
        incumbent: &mut dyn FnMut() -> Result<Option<FoundRoute>>,
    ) -> Result<Option<FoundRoute>> {
        let (topology, metrics, context) = (self.topology, self.metrics, self.context);
        let acceleration = self.acceleration;
        let routing_graph = &self.bounds.graph;
        let inflation = 1.0 + self.epsilon;
        // With one destination no label continues past its edges.
        let pass_through = destinations.len() > 1;
        let targets_of = |edge_index: usize, targets: &mut Vec<(usize, f64)>| {
            targets.clear();
            targets.extend(destinations.iter().filter_map(|&(index, destination)| {
                destination_fraction_for_edge(topology, destination, edge_index)
                    .map(|fraction| (index, fraction))
            }));
        };

        let mut labels = Vec::<TemporalLabel>::new();
        // The origin of each seed label; seed labels come first.
        let mut seed_origins = Vec::<usize>::new();
        let mut state_labels = HashMap::<SearchStateKey, Vec<usize>>::new();
        let mut heap = BinaryHeap::<WeightedHeapEntry>::new();
        let mut targets = Vec::<(usize, f64)>::new();
        // The best route end: its label and its destination.
        let mut best_target: Option<(usize, usize)> = None;
        let mut best_cost = cutoff;

        for &(origin_index, origin) in origins {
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
            for (edge_index, full_fraction) in seeds {
                let state = SearchStateKey {
                    edge_index,
                    automaton_state: routing_graph.automaton.transition(0, edge_index),
                };
                let seed_label = |cost: EdgeTemporalCost, fraction: f64| TemporalLabel {
                    state,
                    arrival: cost.exit_time,
                    generalized_cost: cost.generalized_cost,
                    previous: None,
                    traversal: TemporalTraversal {
                        edge_index,
                        fraction,
                        turn_time_s: 0.0,
                        cost,
                    },
                    active: true,
                };
                self.note_edge(edge_index);
                targets_of(edge_index, &mut targets);
                for &(destination_index, fraction) in &targets {
                    let fraction = seed_fraction(Some(fraction), full_fraction);
                    let Some(cost) = evaluate_edge_at(
                        topology,
                        metrics,
                        context,
                        edge_index,
                        self.departure,
                        fraction,
                    ) else {
                        continue;
                    };
                    if cost.generalized_cost < best_cost {
                        best_cost = cost.generalized_cost;
                        best_target = Some((labels.len(), destination_index));
                        labels.push(seed_label(cost, fraction));
                        seed_origins.push(origin_index);
                    }
                }
                if !targets.is_empty() && !pass_through {
                    continue;
                }
                let Some(cost) = evaluate_edge_at(
                    topology,
                    metrics,
                    context,
                    edge_index,
                    self.departure,
                    full_fraction,
                ) else {
                    continue;
                };
                let generalized_cost = cost.generalized_cost;
                let potential = potentials.potential(acceleration, weights, edge_index as u32);
                if generalized_cost + potential >= best_cost {
                    continue;
                }
                let label_id = labels.len();
                labels.push(seed_label(cost, full_fraction));
                seed_origins.push(origin_index);
                if insert_nondominated_label(
                    &mut labels,
                    &mut state_labels,
                    label_id,
                    self.max_labels_per_state,
                )? {
                    heap.push(WeightedHeapEntry {
                        label_id,
                        key: generalized_cost + inflation * potential,
                    });
                }
            }
        }

        // The static route is worth its hierarchy query only while an
        // open label can still beat the best route.
        let mut static_route = None;
        if heap.peek().is_some_and(|entry| entry.key < best_cost) {
            static_route = incumbent()?.filter(|found| found.generalized_cost < best_cost);
            if let Some(found) = static_route.as_ref() {
                best_cost = found.generalized_cost;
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
            // The returned route costs at least the smaller of this key
            // and the best cost. A change of the network within the time
            // window of that cost stays within the final one.
            if self.stop_on_variation {
                let mut variation = self.variation.borrow_mut();
                if variation.within(self.horizon_s(entry.key.min(best_cost))) {
                    variation.stopped = true;
                    return Ok(None);
                }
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
                targets_of(next_edge, &mut targets);
                // The static transition cost bounds the time-dependent
                // one from below, so this rejects most transitions
                // before their edge is evaluated.
                let potential = if !targets.is_empty() && !pass_through {
                    0.0
                } else {
                    let potential = potentials.potential(acceleration, weights, next_edge as u32);
                    if targets.is_empty() && current_cost + potential >= best_cost {
                        continue;
                    }
                    potential
                };
                self.note_turn(current_state.edge_index, next_edge);
                self.note_edge(next_edge);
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
                let next_state = SearchStateKey {
                    edge_index: next_edge,
                    automaton_state: routing_graph
                        .automaton
                        .transition(current_state.automaton_state, next_edge),
                };
                let next_label = |fraction: f64| {
                    let cost = evaluate_edge_at(
                        topology,
                        metrics,
                        context,
                        next_edge,
                        requested_entry,
                        fraction,
                    )?;
                    let generalized_cost = current_cost
                        + turn_time_s * metrics.turn_costs.cost_time_weight
                        + transition_access_cost(
                            topology,
                            metrics,
                            current_state.edge_index,
                            next_edge,
                        )
                        + cost.generalized_cost;
                    Some(TemporalLabel {
                        state: next_state,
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
                    })
                };
                for &(destination_index, fraction) in &targets {
                    let Some(label) = next_label(fraction) else {
                        continue;
                    };
                    if label.generalized_cost < best_cost {
                        best_cost = label.generalized_cost;
                        best_target = Some((labels.len(), destination_index));
                        labels.push(label);
                    }
                }
                if !targets.is_empty() && !pass_through {
                    continue;
                }
                let Some(label) = next_label(1.0) else {
                    continue;
                };
                let generalized_cost = label.generalized_cost;
                if generalized_cost + potential >= best_cost {
                    continue;
                }
                let label_id = labels.len();
                labels.push(label);
                if insert_nondominated_label(
                    &mut labels,
                    &mut state_labels,
                    label_id,
                    self.max_labels_per_state,
                )? {
                    heap.push(WeightedHeapEntry {
                        label_id,
                        key: generalized_cost + inflation * potential,
                    });
                }
            }
        }

        let Some((target, destination)) = best_target else {
            return Ok(static_route);
        };
        let arrival = labels[target].arrival;
        let generalized_cost = labels[target].generalized_cost;
        let mut traversals = Vec::new();
        let mut cursor = target;
        loop {
            traversals.push(labels[cursor].traversal.clone());
            match labels[cursor].previous {
                Some(previous) => cursor = previous,
                None => break,
            }
        }
        traversals.reverse();
        Ok(Some(FoundRoute {
            generalized_cost,
            arrival,
            traversals,
            origin: seed_origins[cursor],
            destination,
        }))
    }
}

/// The cost of `traversals` summed in the order of the label search, so
/// that a replayed route and the label of the same route have the same
/// cost to the last bit.
fn label_order_cost(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    traversals: &[TemporalTraversal],
) -> f64 {
    let mut total = 0.0;
    let mut previous = None::<usize>;
    for traversal in traversals {
        total = match previous {
            None => traversal.cost.generalized_cost,
            Some(previous) => {
                total
                    + traversal.turn_time_s * metrics.turn_costs.cost_time_weight
                    + transition_access_cost(topology, metrics, previous, traversal.edge_index)
                    + traversal.cost.generalized_cost
            }
        };
        previous = Some(traversal.edge_index);
    }
    total
}
