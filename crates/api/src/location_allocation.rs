//! `POST /v1/location-allocation`: choose facility sites for a demand
//! surface over the loaded street profiles and transit feeds.
//!
//! The work is `netweevil_siting::run`; this module resolves its inputs
//! from the loaded workspace, runs it on a routing worker or as a tracked
//! job, and shapes the response.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, anyhow};
use axum::Json;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use netweevil_h3::{CellLayer, CellLayerSummary, validate_layer_id};
use netweevil_siting::{SitingHost, SitingOutcome, SitingRequest, SitingResult, StreetEngine};
use netweevil_transit::PreparedTransitRouter;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::info;

use crate::error::ApiError;
use crate::geojson::geojson_response;
use crate::jobs::spawn_job;
use crate::state::{ApiState, ServiceRuntime, execute_on_routing_worker};

/// Allocation lines of a GeoJSON response unless the request asks for
/// fewer.
const DEFAULT_GEOJSON_LINES: usize = 50_000;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct LocationAllocationExecutionRequest {
    request: SitingRequest,
    /// Store the allocation as this cell layer. Needs demand from cells.
    #[serde(default)]
    store_layer: Option<String>,
    /// Overwrite `store_layer` when it exists.
    #[serde(default)]
    replace_layer: bool,
    /// Run as a tracked job and return its id at once.
    #[serde(default, rename = "async")]
    run_async: bool,
}

#[derive(Debug, Deserialize)]
pub(crate) struct LocationAllocationQuery {
    format: Option<String>,
    /// Scenario of the GeoJSON response and the stored layer; the base
    /// problem when absent.
    scenario: Option<String>,
    /// Most allocation lines of a GeoJSON response.
    max_lines: Option<usize>,
}

#[derive(Debug, Serialize)]
pub(crate) struct LocationAllocationResponse {
    dataset_id: String,
    result: SitingResult,
    #[serde(skip_serializing_if = "Option::is_none")]
    stored_layer: Option<CellLayerSummary>,
}

/// The loaded workspace as the solver's source of engines and layers.
struct RuntimeHost {
    runtime: Arc<ServiceRuntime>,
    layers_dir: PathBuf,
}

impl SitingHost for RuntimeHost {
    fn street_engine(&self, profile_id: Option<&str>) -> anyhow::Result<StreetEngine> {
        let profile_id = profile_id.unwrap_or(&self.runtime.default_profile_id);
        let profile = self
            .runtime
            .profiles
            .get(profile_id)
            .ok_or_else(|| anyhow!("unknown profile_id '{profile_id}'"))?;
        Ok(StreetEngine {
            profile_id: profile_id.to_string(),
            engine: Arc::clone(&profile.engine),
        })
    }

    fn transit_router(&self, feed_id: &str) -> anyhow::Result<Arc<PreparedTransitRouter>> {
        self.runtime
            .transit_feed(feed_id)
            .map(|feed| Arc::clone(&feed.router))
            .ok_or_else(|| anyhow!("transit feed '{feed_id}' is not loaded"))
    }

    fn cell_layer(&self, layer_id: &str) -> anyhow::Result<CellLayer> {
        validate_layer_id(layer_id)?;
        if !CellLayer::path(&self.layers_dir, layer_id).exists() {
            anyhow::bail!("no cell layer '{layer_id}'");
        }
        CellLayer::load(&self.layers_dir, layer_id)
    }
}

struct Execution {
    host: RuntimeHost,
    request: SitingRequest,
    store_layer: Option<String>,
    replace_layer: bool,
    scenario: Option<String>,
}

impl Execution {
    fn run(&self) -> anyhow::Result<(SitingOutcome, Option<CellLayerSummary>)> {
        let outcome = netweevil_siting::run(&self.host, &self.request)?;
        let stored = match &self.store_layer {
            Some(layer_id) => {
                let layer = outcome.allocation_layer(self.scenario.as_deref(), layer_id)?;
                let dir = &self.host.layers_dir;
                if CellLayer::path(dir, layer_id).exists() && !self.replace_layer {
                    anyhow::bail!("cell layer '{layer_id}' exists; set replace_layer");
                }
                layer
                    .save(dir)
                    .with_context(|| format!("storing cell layer '{layer_id}'"))?;
                Some(layer.summary())
            }
            None => None,
        };
        Ok((outcome, stored))
    }
}

/// `POST /v1/location-allocation`
pub(crate) async fn location_allocation_handler(
    State(state): State<ApiState>,
    Query(query): Query<LocationAllocationQuery>,
    Json(payload): Json<LocationAllocationExecutionRequest>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let mut request = payload.request;
    for model in request.cost_models_mut() {
        crate::cost_model::inline_cost_model(&state, Some(model))?;
    }
    if let Some(layer_id) = &payload.store_layer {
        validate_layer_id(layer_id).map_err(crate::h3::bad_request)?;
    }
    let geojson = crate::h3::wants_geojson(query.format.as_deref());
    info!(
        endpoint = "location-allocation",
        modes = request.modes.len(),
        scenarios = request.scenarios.len(),
        run_async = payload.run_async,
        format = query.format.as_deref().unwrap_or("json"),
        "request"
    );
    let dataset_id = runtime.dataset_manifest.dataset_id.0.clone();
    let execution = Execution {
        host: RuntimeHost {
            runtime: Arc::clone(&runtime),
            layers_dir: state.workspace.paths.cell_layers_dir.clone(),
        },
        request,
        store_layer: payload.store_layer,
        replace_layer: payload.replace_layer,
        scenario: query.scenario.clone(),
    };
    let max_lines = query.max_lines.unwrap_or(DEFAULT_GEOJSON_LINES);
    let shape = move |outcome: SitingOutcome,
                      stored_layer: Option<CellLayerSummary>|
          -> anyhow::Result<Value> {
        if geojson {
            let mut collection = outcome.geojson(query.scenario.as_deref(), max_lines)?;
            collection["dataset_id"] = Value::String(dataset_id);
            if let Some(stored) = stored_layer {
                collection["stored_layer"] = serde_json::to_value(stored)?;
            }
            return Ok(collection);
        }
        Ok(serde_json::to_value(LocationAllocationResponse {
            dataset_id,
            result: outcome.result,
            stored_layer,
        })?)
    };
    if payload.run_async {
        let label = format!(
            "Location-allocation '{}'",
            execution
                .request
                .analysis_id
                .as_deref()
                .unwrap_or("unnamed")
        );
        let job_id = spawn_job(
            Arc::clone(&state.workspace),
            "location-allocation",
            &label,
            move |job| {
                job.progress("Solve", "Building cost layers and solving", None);
                let (outcome, stored) = execution.run()?;
                shape(outcome, stored)
            },
        );
        return Ok(Json(crate::workspace::JobStarted { job_id }).into_response());
    }
    let (outcome, stored) = execute_on_routing_worker(runtime.as_ref(), move || execution.run())
        .await
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let value =
        shape(outcome, stored).map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    if geojson {
        geojson_response(value)
    } else {
        Ok(Json(value).into_response())
    }
}

#[cfg(test)]
mod tests;
