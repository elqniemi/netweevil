//! Reach bounded by money or generalized cost.
//!
//! Service areas and accessibility expand shortest paths of one metric:
//! travel time or distance. A bound in money, or in generalized cost, is the
//! same search over another edge weight. This module derives a metric whose
//! travel time is that weight, so the time kernels (hierarchy sweeps,
//! restriction automaton, inbound search) serve it unchanged and exactly.
//! Requests are scaled into the derived unit before the search and results
//! are scaled back after it.
//!
//! Money of an edge is its edge-accrued money plus the per-minute rate on
//! its travel time; a turn or signal delay costs the per-minute rate. The
//! start fee is not part of the weight: it does not depend on the path.

use std::collections::BTreeMap;

use anyhow::{Result, bail, ensure};
use netweevil_core::CompiledProfileBundle;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::*;

/// What an accessibility request measures reach in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessibilityImpedance {
    /// Seconds of travel time.
    #[default]
    TravelTime,
    /// Money under the request's `cost_model`, without the start fee.
    Money,
    /// Generalized cost: the objective of the `cost_model`, or of the
    /// profile without one.
    GeneralizedCost,
}

impl AccessibilityImpedance {
    pub fn is_travel_time(&self) -> bool {
        *self == Self::TravelTime
    }
}

/// The weight an impedance engine expands.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Impedance {
    Money,
    GeneralizedCost,
}

impl Impedance {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Money => "money",
            Self::GeneralizedCost => "generalized_cost",
        }
    }

    pub(crate) fn of_threshold(metric: ServiceAreaThresholdMetric) -> Option<Self> {
        match metric {
            ServiceAreaThresholdMetric::Money => Some(Self::Money),
            ServiceAreaThresholdMetric::GeneralizedCost => Some(Self::GeneralizedCost),
            ServiceAreaThresholdMetric::DistanceM | ServiceAreaThresholdMetric::TravelTimeS => None,
        }
    }

    pub(crate) fn of_accessibility(impedance: AccessibilityImpedance) -> Option<Self> {
        match impedance {
            AccessibilityImpedance::TravelTime => None,
            AccessibilityImpedance::Money => Some(Self::Money),
            AccessibilityImpedance::GeneralizedCost => Some(Self::GeneralizedCost),
        }
    }
}

/// `metrics` with the impedance of each edge as its travel time, and the
/// number of derived time units per impedance unit. `metrics` is the metric
/// of a cost model without breakdown for [`Impedance::Money`] (`per_minute`
/// is that model's rate), and any metric for
/// [`Impedance::GeneralizedCost`].
pub(crate) fn impedance_metrics(
    metrics: &CompiledProfileBundle,
    impedance: Impedance,
    per_minute: f64,
) -> Result<(CompiledProfileBundle, f64)> {
    let mut derived = metrics.clone();
    let (scale, turn_factor) = match impedance {
        Impedance::Money => {
            let Some(edges) = metrics
                .components
                .iter()
                .find(|component| component.name == MONEY_EDGES_COMPONENT)
            else {
                bail!("the cost model metric carries no money");
            };
            let money = |edge_index: usize, time_s: f64| {
                f64::from(*edges.edge_values.get(edge_index).unwrap_or(&0.0))
                    + per_minute * time_s / 60.0
            };
            // Hierarchy weights are fixed-point seconds. Scale money so the
            // network weighs what it does in seconds and rounding stays as
            // fine as for travel times, whatever the money unit is.
            let (time, total) = metrics
                .edge_metrics
                .par_iter()
                .enumerate()
                .filter_map(|(edge_index, metric)| {
                    let time_s = metric.travel_time_s()?;
                    Some((time_s, money(edge_index, time_s)))
                })
                .reduce(
                    || (0.0, 0.0),
                    |left, right| (left.0 + right.0, left.1 + right.1),
                );
            ensure!(
                total > 0.0 && time > 0.0,
                "a money bound needs a cost_model rate that charges the network (per_km, per_minute, toll_per_km or a zone charge)"
            );
            let scale = time / total;
            derived
                .edge_metrics
                .par_iter_mut()
                .enumerate()
                .with_min_len(4096)
                .for_each(|(edge_index, metric)| {
                    if let Some(time_s) = metric.travel_time_s() {
                        metric.set_travel_time_s(Some(money(edge_index, time_s) * scale));
                    }
                });
            (scale, per_minute / 60.0 * scale)
        }
        Impedance::GeneralizedCost => {
            ensure!(
                metrics.turn_costs.destination_only_penalty_s == 0.0,
                "a generalized_cost bound is not available for a profile with destination_only_penalty_s; use a money or travel_time_s bound"
            );
            derived
                .edge_metrics
                .par_iter_mut()
                .with_min_len(4096)
                .for_each(|metric| {
                    if metric.travel_time_s().is_some() {
                        metric.set_travel_time_s(metric.generalized_cost());
                    }
                });
            (1.0, metrics.turn_costs.cost_time_weight)
        }
    };
    let turns = &mut derived.turn_costs;
    for penalty in [
        &mut turns.left_penalty_s,
        &mut turns.right_penalty_s,
        &mut turns.uturn_penalty_s,
        &mut turns.traffic_signal_penalty_s,
        &mut turns.roundabout_entry_penalty_s,
    ] {
        *penalty *= turn_factor;
    }
    // Keep the generalized cost of a turn (seconds times weight) what it was.
    if turn_factor > 0.0 {
        turns.cost_time_weight /= turn_factor;
    }
    if let Some(acceleration) = derived.acceleration.as_mut() {
        // The stored time weights belong to the real travel times.
        acceleration.time_upward_weight = Default::default();
        acceleration.time_downward_weight = Default::default();
    }
    derived.metric_key = netweevil_core::fresh_metric_key();
    Ok((derived, scale))
}

/// The one impedance of a service-area request's thresholds, `None` when
/// all of them bound travel time or distance.
pub(crate) fn service_area_impedance(request: &ServiceAreaRequest) -> Result<Option<Impedance>> {
    let mut found = None;
    for threshold in &request.thresholds {
        match (Impedance::of_threshold(threshold.metric), found) {
            (Some(impedance), None) => found = Some(impedance),
            (Some(impedance), Some(known)) if impedance == known => {}
            (None, None) => {}
            _ => bail!(
                "money and generalized_cost thresholds cannot be mixed with each other or with travel_time_s and distance_m thresholds; send one request per metric"
            ),
        }
    }
    if found.is_some()
        && request
            .thresholds
            .iter()
            .any(|threshold| Impedance::of_threshold(threshold.metric).is_none())
    {
        bail!(
            "money and generalized_cost thresholds cannot be mixed with travel_time_s and distance_m thresholds; send one request per metric"
        );
    }
    Ok(found)
}

/// Limits in impedance units and in the derived time unit, for restoring
/// the request's own numbers in a result.
pub(crate) struct LimitScale {
    scale: f64,
    /// `(scaled, original)` of every limit the request names.
    known: Vec<(f64, f64)>,
}

impl LimitScale {
    pub(crate) fn new(scale: f64) -> Self {
        Self {
            scale,
            known: Vec::new(),
        }
    }

    pub(crate) fn scaled(&mut self, limit: f64) -> f64 {
        let scaled = limit * self.scale;
        self.known.push((scaled, limit));
        scaled
    }

    /// A limit of the request, bit for bit as it was sent.
    pub(crate) fn limit(&self, scaled: f64) -> f64 {
        self.known
            .iter()
            .find(|(known, _)| known.to_bits() == scaled.to_bits())
            .map_or(scaled / self.scale, |(_, original)| *original)
    }

    pub(crate) fn cost(&self, scaled: f64) -> f64 {
        scaled / self.scale
    }
}

/// `request` for the impedance engine: time thresholds in the derived unit,
/// without the cost model the engine already applies.
pub(crate) fn scaled_service_area_request(
    request: &ServiceAreaRequest,
    limits: &mut LimitScale,
) -> ServiceAreaRequest {
    let mut inner = request.clone();
    inner.temporal.cost_model = None;
    for threshold in &mut inner.thresholds {
        threshold.limit = limits.scaled(threshold.limit);
        threshold.metric = ServiceAreaThresholdMetric::TravelTimeS;
    }
    inner
}

/// Turns the result of the impedance engine into a result in impedance
/// units. `travel_time_s` gives the real travel time of an edge.
pub(crate) fn restore_service_area_result(
    result: &mut ServiceAreaResult,
    metric: ServiceAreaThresholdMetric,
    limits: &LimitScale,
    travel_time_s: impl Fn(u32) -> Option<f64>,
) {
    for feature in &mut result.features {
        feature.threshold_metric = metric;
        feature.threshold_limit = limits.limit(feature.threshold_limit);
        feature.band_start_limit = feature.band_start_limit.map(|limit| limits.limit(limit));
        feature.start_cost = feature.start_cost.map(|cost| limits.cost(cost));
        feature.end_cost = feature.end_cost.map(|cost| limits.cost(cost));
        if feature.segment_travel_time_s.is_some() {
            feature.segment_travel_time_s = match (
                feature.edge_index,
                feature.start_fraction,
                feature.end_fraction,
            ) {
                (Some(edge), Some(start), Some(end)) => {
                    travel_time_s(edge).map(|time| time * (end - start).abs())
                }
                _ => None,
            };
        }
    }
    for summary in &mut result.summaries {
        summary.threshold_metric = metric;
        summary.threshold_limit = limits.limit(summary.threshold_limit);
        summary.band_start_limit = summary.band_start_limit.map(|limit| limits.limit(limit));
    }
    for segment in &mut result.segments {
        segment.threshold_metric = metric;
        segment.threshold_limit = limits.limit(segment.threshold_limit);
        segment.band_start_limit = segment.band_start_limit.map(|limit| limits.limit(limit));
        segment.start_cost = limits.cost(segment.start_cost);
        segment.end_cost = limits.cost(segment.end_cost);
        if segment.segment_travel_time_s.is_some() {
            segment.segment_travel_time_s = travel_time_s(segment.edge_index)
                .map(|time| time * (segment.end_fraction - segment.start_fraction).abs());
        }
    }
}

/// The thresholds an accessibility request counts within, as the analysis
/// orders them.
fn accessibility_thresholds(request: &AccessibilityRequest) -> Vec<f64> {
    let mut thresholds = request.thresholds_s.clone();
    thresholds.retain(|threshold| threshold.is_finite() && *threshold > 0.0);
    thresholds.sort_by(|left, right| left.total_cmp(right));
    thresholds.dedup_by(|left, right| (*left - *right).abs() <= f64::EPSILON);
    thresholds
}

/// `request` for the impedance engine, and its thresholds in impedance
/// units in result order.
pub(crate) fn scaled_accessibility_request(
    request: &AccessibilityRequest,
    scale: f64,
) -> (AccessibilityRequest, Vec<f64>) {
    let mut inner = request.clone();
    inner.impedance = AccessibilityImpedance::TravelTime;
    inner.origins.temporal.cost_model = None;
    for category in &mut inner.categories {
        category.destinations.temporal.cost_model = None;
    }
    let mut thresholds = accessibility_thresholds(request);
    inner.thresholds_s = thresholds.iter().map(|limit| limit * scale).collect();
    inner.max_travel_time_s = request.max_travel_time_s * scale;
    if thresholds.is_empty() {
        thresholds.push(request.max_travel_time_s);
    }
    (inner, thresholds)
}

pub(crate) fn restore_accessibility_result(
    result: &mut AccessibilityResult,
    request: &AccessibilityRequest,
    thresholds: &[f64],
    scale: f64,
) {
    let keys = result
        .thresholds_s
        .iter()
        .map(|scaled| crate::accessibility::accessibility_threshold_key(*scaled))
        .zip(
            thresholds
                .iter()
                .map(|limit| crate::accessibility::accessibility_threshold_key(*limit)),
        )
        .collect::<Vec<_>>();
    let unit = match request.impedance {
        AccessibilityImpedance::Money => "money",
        _ => "generalized cost",
    };
    for row in &mut result.rows {
        row.nearest_travel_time_s = row.nearest_travel_time_s.map(|cost| cost / scale);
        // The analysis words its limit in the derived seconds.
        let limit = format!("No '{}' destination was reachable within ", row.category_id);
        if row
            .error
            .as_deref()
            .is_some_and(|error| error.starts_with(&limit) && error.ends_with(" seconds."))
        {
            row.error = Some(format!("{limit}{} of {unit}.", request.max_travel_time_s));
        }
        row.counts_within_threshold_s = keys
            .iter()
            .filter_map(|(scaled, original)| {
                Some((
                    original.clone(),
                    *row.counts_within_threshold_s.get(scaled)?,
                ))
            })
            .collect::<BTreeMap<_, _>>();
    }
    result.thresholds_s = thresholds.to_vec();
    result.max_travel_time_s = request.max_travel_time_s;
    result.impedance = request.impedance;
}
