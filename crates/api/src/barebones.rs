//! `POST /v1/route/barebones` and `POST /v1/route/barebones/batch`: static
//! routes answered with status, travel time, distance, generalized cost and
//! an optional encoded polyline. The values equal the summary of
//! `POST /v1/route` for the same points and snap distance. There is no
//! `{service, result}` envelope and no GeoJSON form.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use netweevil_query::{
    BarebonesBatchRequest, BarebonesBatchResult, BarebonesRoute, BarebonesRouteRequest,
};
use tracing::info;

use crate::dto::EngineModeRequest;
use crate::error::ApiError;
use crate::handlers::{run_analysis, run_inline_analysis};
use crate::state::{ApiState, resolve_profile};

pub(crate) type BarebonesRouteExecutionRequest = EngineModeRequest<BarebonesRouteRequest>;
pub(crate) type BarebonesBatchExecutionRequest = EngineModeRequest<BarebonesBatchRequest>;

pub(crate) async fn barebones_route_handler(
    State(state): State<ApiState>,
    Json(payload): Json<BarebonesRouteExecutionRequest>,
) -> Result<Json<BarebonesRoute>, ApiError> {
    let runtime = state.runtime()?;
    let profile = resolve_profile(runtime.as_ref(), payload.profile_id.as_deref())?;
    info!(
        endpoint = "route_barebones",
        profile_id = %profile.document.profile.id,
        engine_mode = ?payload.engine_mode,
        "request"
    );
    let engine = Arc::clone(&profile.engine);
    let (request, mode) = (payload.request, payload.engine_mode);
    let route = run_inline_analysis(&state, "route_barebones", None, move || {
        engine.execute_barebones_route(&request, mode)
    })
    .await?;
    Ok(Json(route))
}

/// Runs on the routing worker pool; the pairs are routed in parallel.
pub(crate) async fn barebones_batch_handler(
    State(state): State<ApiState>,
    Json(payload): Json<BarebonesBatchExecutionRequest>,
) -> Result<Json<BarebonesBatchResult>, ApiError> {
    let runtime = state.runtime()?;
    let profile = resolve_profile(runtime.as_ref(), payload.profile_id.as_deref())?;
    info!(
        endpoint = "route_barebones_batch",
        profile_id = %profile.document.profile.id,
        engine_mode = ?payload.engine_mode,
        pair_count = payload.request.pairs.len(),
        "request"
    );
    let engine = Arc::clone(&profile.engine);
    let (request, mode) = (payload.request, payload.engine_mode);
    let result = run_analysis(&state, "route_barebones_batch", None, move || {
        engine.execute_barebones_batch(&request, mode)
    })
    .await?;
    Ok(Json(result))
}

#[cfg(test)]
mod tests;
