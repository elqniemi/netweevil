//! Cost models on a prepared engine: a small per-engine cache of engines
//! whose metric is the model's objective, with the hierarchy customized for
//! it, and the money of each edge as a cost component.

use std::sync::Arc;

use anyhow::Result;

use crate::cost_model::{CostModelPlan, resolve_cost_model, single_cost_model};
use crate::vehicle::{VehicleChange, resolve_request_vehicle};
use crate::*;

/// Canonical JSON of the model, plus whether the engine carries the
/// `IgnoreMultiEdgeRestrictions` graph.
pub(crate) type CostEngineKey = (String, bool);

impl PreparedRoutingEngine {
    /// The cost model this engine's metric applies, on engines from
    /// [`Self::cost_model_engine`].
    pub fn cost_model(&self) -> Option<&ResolvedCostModel> {
        self.cost.as_deref()
    }

    /// The engine that routes under `model`: its generalized cost is the
    /// model's objective and its components carry the money of each edge.
    /// Engines are cached by model, so the hierarchy is customized once per
    /// model and later requests with the same model only look it up.
    /// Results of the returned engine carry edge-accrued money components;
    /// the `execute_*` methods of this engine, given a request with a
    /// `cost_model`, also turn them into total money.
    pub fn cost_model_engine(&self, model: &CostModel) -> Result<Arc<PreparedRoutingEngine>> {
        self.cost_engine(model, EngineMode::Auto)
    }

    pub(crate) fn cost_engine(
        &self,
        model: &CostModel,
        mode: EngineMode,
    ) -> Result<Arc<PreparedRoutingEngine>> {
        let with_ignore_mode_graph = mode == EngineMode::IgnoreMultiEdgeRestrictions
            && self.ignore_multi_edge_restrictions_graph.is_some();
        let key = (serde_json::to_string(model)?, with_ignore_mode_graph);
        self.cost_engines.get_or_build(key, || {
            let started = std::time::Instant::now();
            let CostModelPlan { resolved, metrics } = resolve_cost_model(
                self.topology.as_ref(),
                self.metrics.as_ref(),
                self.avoid_spatial_index(),
                model,
            )?;
            let resolve_ms = started.elapsed().as_secs_f64() * 1000.0;
            let mut engine = self.derive_engine(Arc::new(metrics), with_ignore_mode_graph)?;
            tracing::debug!(
                zones = model.zones.len(),
                resolve_ms,
                prepare_ms = started.elapsed().as_secs_f64() * 1000.0,
                min_cost_scale = resolved.min_cost_scale(),
                "cost model engine prepared"
            );
            engine.cost = Some(Arc::new(resolved));
            // Avoid sets resolve on the edges this engine can route on, which
            // a cost model does not change.
            engine.avoid_applied = self.avoid_applied;
            Ok(engine)
        })
    }

    /// The engine to run a request with these runtime options on when they
    /// carry a cost model this engine does not apply yet. A request vehicle
    /// that restores edges is applied first, so the model prices the edges
    /// that vehicle can use. Callers run the request without its cost model
    /// on the returned engine and finish the result with its
    /// [`Self::cost_model`].
    pub(crate) fn cost_target<'a>(
        &self,
        options: impl IntoIterator<Item = &'a TemporalRequestOptions>,
        mode: EngineMode,
    ) -> Result<Option<Arc<PreparedRoutingEngine>>> {
        if self.cost.is_some() {
            return Ok(None);
        }
        let options = options.into_iter().collect::<Vec<_>>();
        let Some(model) =
            single_cost_model(options.iter().map(|options| options.cost_model.as_ref()))?
        else {
            return Ok(None);
        };
        let vehicle = crate::vehicle::single_request_vehicle(
            options.iter().map(|options| options.vehicle.as_ref()),
        )?;
        if let VehicleChange::Replaces { vehicle, edges } =
            resolve_request_vehicle(self.topology(), self.metrics(), vehicle)?
        {
            return self
                .vehicle_engine(vehicle, edges)?
                .cost_engine(model, mode)
                .map(Some);
        }
        self.cost_engine(model, mode).map(Some)
    }
}

/// `options` without its cost model, for the engine that already applies it.
pub(crate) fn without_cost_model(options: &TemporalRequestOptions) -> TemporalRequestOptions {
    TemporalRequestOptions {
        cost_model: None,
        ..options.clone()
    }
}

impl PreparedRoutingEngine {
    /// Totals from the per-search-space kernel, `None` when this engine
    /// cannot serve it: no hierarchy, or a model whose money is spread over
    /// breakdown components.
    pub(crate) fn matrix_totals(
        &self,
        request: &CostMatrixRequest<'_>,
        cost_model: Option<&ResolvedCostModel>,
    ) -> Result<Option<Vec<Option<PathTotals>>>> {
        if cost_model.is_some_and(|cost| cost.model().breakdown) {
            return Ok(None);
        }
        matrix_totals_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            &self.default_routing_graph,
            request.origins,
            request.destinations,
            &request.snap,
            cost_model.map(|_| MONEY_EDGES_COMPONENT),
        )
    }
}
