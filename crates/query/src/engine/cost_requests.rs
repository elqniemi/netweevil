//! Cost models on requests that are not a single priced path: multi-stop
//! trips, waypoint routes, matched traces, and reach bounded by money or
//! generalized cost (service areas, accessibility).
//!
//! Trips, waypoint routes and traces run on the cached engine of the model
//! (see `cost_engine`) and report money per leg or matching. Reach runs on
//! a cached impedance engine: one whose travel time is the money or the
//! generalized cost of each edge (see [`crate::impedance`]).

use std::sync::Arc;

use anyhow::{Result, bail, ensure};
use netweevil_core::VehicleParams;

use crate::cost_model::{CostModelPlan, resolve_cost_model, single_cost_model};
use crate::impedance::{
    Impedance, LimitScale, impedance_metrics, restore_accessibility_result,
    restore_service_area_result, scaled_accessibility_request, scaled_service_area_request,
    service_area_impedance,
};
use crate::vehicle::{VehicleChange, resolve_request_vehicle};
use crate::*;

impl PreparedRoutingEngine {
    /// A trip under its `cost_model`: the order minimizes the objective of
    /// the model, the legs report money, the trip its total.
    pub(crate) fn execute_trip_with_cost_model(
        &self,
        request: &TripRequest,
    ) -> Result<Option<TripResult>> {
        let Some(engine) = self.trip_cost_target(request)? else {
            return Ok(None);
        };
        let mut inner = request.clone();
        inner.cost_model = None;
        let mut result = engine.execute_trip(&inner)?;
        if let (Some(cost), Some(&first)) = (engine.cost_model(), result.stop_order.first()) {
            let (start_fee, total) =
                cost.finish_legs(&mut result.legs, &request.stops[first].point);
            result.money_start_fee = Some(start_fee);
            result.total_money = Some(total);
        }
        Ok(Some(result))
    }

    pub(crate) fn trip_cost_target(
        &self,
        request: &TripRequest,
    ) -> Result<Option<Arc<PreparedRoutingEngine>>> {
        if request.cost_model.is_none() {
            return Ok(None);
        }
        let options = TemporalRequestOptions {
            cost_model: request.cost_model.clone(),
            vehicle: request.vehicle.clone(),
            ..TemporalRequestOptions::default()
        };
        self.cost_target([&options], EngineMode::Auto)
    }

    /// A waypoint route under its `cost_model`, as for trips.
    pub(crate) fn execute_waypoints_with_cost_model(
        &self,
        request: &WaypointRequest,
    ) -> Result<Option<WaypointResult>> {
        let Some(engine) = self.cost_target([&request.temporal], EngineMode::Auto)? else {
            return Ok(None);
        };
        let mut inner = request.clone();
        inner.temporal.cost_model = None;
        let mut result = engine.execute_waypoints(&inner)?;
        if let (Some(cost), Some(&first)) = (engine.cost_model(), result.waypoint_order.first()) {
            let (start_fee, total) =
                cost.finish_legs(&mut result.legs, &request.waypoints[first].point);
            result.money_start_fee = Some(start_fee);
            result.total_money = Some(total);
        }
        Ok(Some(result))
    }

    /// A matched trace with the money of each matching. The model does not
    /// change the match: observations decide the path. Money is that of the
    /// matched edges at the travel times of the profile.
    pub(crate) fn execute_trace_match_with_cost_model(
        &self,
        request: &TraceMatchRequest,
    ) -> Result<Option<TraceMatchResult>> {
        let Some(engine) = self.cost_target([&request.temporal], EngineMode::Auto)? else {
            return Ok(None);
        };
        let mut inner = request.clone();
        inner.temporal.cost_model = None;
        let mut result = self.execute_trace_match(&inner)?;
        let Some(cost) = engine.cost_model() else {
            return Ok(Some(result));
        };
        let (topology, metrics) = (engine.topology(), engine.metrics());
        let (graph, _) = engine.routing_graph_for_mode(EngineMode::Auto);
        for index in 0..result.matchings.len() {
            let matching = &result.matchings[index];
            let ends = matching
                .observation_indices
                .first()
                .zip(matching.observation_indices.last())
                .and_then(|(&first, &last)| {
                    let origin = result.tracepoints.get(first)?.as_ref()?.snapped.clone();
                    let destination = result.tracepoints.get(last)?.as_ref()?.snapped.clone();
                    Some((first, origin, destination))
                });
            let Some((first, origin, destination)) = ends else {
                continue;
            };
            let edges = matching
                .edge_path
                .iter()
                .map(|&edge| edge as usize)
                .collect::<Vec<_>>();
            let path = finalize_route_path(topology, metrics, graph, edges, &origin, &destination);
            let analysis = analyze_route_path(
                topology,
                metrics,
                graph,
                &FallbackPolicy::default(),
                &path,
                &origin,
                &destination,
            )?;
            let mut components = analysis.summary.components;
            let start = &request.observations[first].point;
            cost.finish_components(
                &mut components,
                analysis.summary.total_travel_time_s,
                Some(cost.start_fee_at(start.lon, start.lat)),
            );
            result.matchings[index].components = components;
        }
        Ok(Some(result))
    }

    /// The engine whose travel time is `impedance` under `model`, and its
    /// time units per impedance unit. Cached like cost engines.
    fn impedance_engine(
        &self,
        impedance: Impedance,
        model: Option<&CostModel>,
    ) -> Result<(Arc<PreparedRoutingEngine>, f64)> {
        if let Some(model) = model {
            model.validate()?;
        }
        let model = match (impedance, model) {
            (Impedance::Money, None) => bail!("a money bound needs a cost_model"),
            // Money of an edge does not depend on the objective.
            (Impedance::Money, Some(model)) => Some(CostModel {
                optimize: CostObjective::Fastest,
                value_of_time_per_hour: None,
                breakdown: false,
                ..model.clone()
            }),
            (Impedance::GeneralizedCost, Some(model)) => Some(CostModel {
                breakdown: false,
                ..model.clone()
            }),
            (Impedance::GeneralizedCost, None) => None,
        };
        let key = (
            format!(
                "impedance:{}:{}",
                impedance.name(),
                serde_json::to_string(&model)?
            ),
            false,
        );
        let engine = self.cost_engines.get_or_build(key, || {
            let started = std::time::Instant::now();
            let per_minute = model.as_ref().map_or(0.0, |model| model.per_minute);
            let (metrics, scale, resolved) = match &model {
                Some(model) => {
                    let CostModelPlan { resolved, metrics } = resolve_cost_model(
                        self.topology.as_ref(),
                        self.metrics.as_ref(),
                        self.avoid_spatial_index(),
                        model,
                    )?;
                    let (metrics, scale) = impedance_metrics(&metrics, impedance, per_minute)?;
                    (metrics, scale, Some(resolved))
                }
                None => {
                    let (metrics, scale) =
                        impedance_metrics(self.metrics.as_ref(), impedance, per_minute)?;
                    (metrics, scale, None)
                }
            };
            let mut engine = self.derive_engine(Arc::new(metrics), false)?;
            tracing::debug!(
                impedance = impedance.name(),
                scale,
                prepare_ms = started.elapsed().as_secs_f64() * 1000.0,
                "impedance engine prepared"
            );
            engine.cost = resolved.map(|mut resolved| {
                resolved.impedance_scale = scale;
                Arc::new(resolved)
            });
            engine.avoid_applied = self.avoid_applied;
            Ok(engine)
        })?;
        let scale = engine
            .cost
            .as_ref()
            .map_or(1.0, |cost| cost.impedance_scale);
        Ok((engine, scale))
    }

    /// The engine a request vehicle that restores edges runs on.
    fn vehicle_base(
        &self,
        vehicle: Option<&VehicleParams>,
    ) -> Result<Option<Arc<PreparedRoutingEngine>>> {
        Ok(
            match resolve_request_vehicle(self.topology(), self.metrics(), vehicle)? {
                VehicleChange::Replaces { vehicle, edges } => {
                    Some(self.vehicle_engine(vehicle, edges)?)
                }
                _ => None,
            },
        )
    }

    /// A service area whose thresholds bound money or generalized cost,
    /// `None` for travel-time and distance thresholds.
    pub(crate) fn execute_impedance_service_area(
        &self,
        request: &ServiceAreaRequest,
        mode: EngineMode,
    ) -> Result<Option<ServiceAreaResult>> {
        let Some(impedance) = service_area_impedance(request)? else {
            return Ok(None);
        };
        ensure!(
            !request.temporal.is_temporal(),
            "money and generalized_cost thresholds are static; remove departure_time, arrive_by, scenario and overlays"
        );
        let vehicle_engine = self.vehicle_base(request.temporal.vehicle.as_ref())?;
        let base = vehicle_engine.as_deref().unwrap_or(self);
        let (engine, scale) =
            base.impedance_engine(impedance, request.temporal.cost_model.as_ref())?;
        let mut limits = LimitScale::new(scale);
        let inner = scaled_service_area_request(request, &mut limits);
        let mut result = engine.execute_service_area_with_mode(&inner, mode)?;
        let edge_metrics = &base.metrics().edge_metrics;
        restore_service_area_result(&mut result, request.thresholds[0].metric, &limits, |edge| {
            edge_metrics
                .get(edge as usize)
                .and_then(|metric| metric.travel_time_s())
        });
        Ok(Some(result))
    }

    /// Accessibility with a money or generalized-cost impedance, `None`
    /// for travel time.
    pub(crate) fn execute_impedance_accessibility(
        &self,
        request: &AccessibilityRequest,
        mode: EngineMode,
    ) -> Result<Option<AccessibilityResult>> {
        let Some(impedance) = Impedance::of_accessibility(request.impedance) else {
            return Ok(None);
        };
        let parts = || {
            std::iter::once(&request.origins.temporal).chain(
                request
                    .categories
                    .iter()
                    .map(|category| &category.destinations.temporal),
            )
        };
        ensure!(
            parts().all(|options| !options.is_temporal()),
            "accessibility by money or generalized_cost is static; remove departure_time, arrive_by, scenario and overlays"
        );
        let model = single_cost_model(parts().map(|options| options.cost_model.as_ref()))?;
        let vehicle = crate::vehicle::single_request_vehicle(
            parts().map(|options| options.vehicle.as_ref()),
        )?;
        let vehicle_engine = self.vehicle_base(vehicle)?;
        let base = vehicle_engine.as_deref().unwrap_or(self);
        let (engine, scale) = base.impedance_engine(impedance, model)?;
        let (inner, thresholds) = scaled_accessibility_request(request, scale);
        let mut result = engine.execute_accessibility_with_mode(&inner, mode)?;
        restore_accessibility_result(&mut result, request, &thresholds, scale);
        Ok(Some(result))
    }
}
