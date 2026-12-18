//! Routes under closures and certainty scores, the structure inventory and
//! the bottleneck sweep, with the current closures of the running API.
//!
//! The API keeps one closure set and one set of certainty scores for each
//! loaded dataset: what an operator has closed and scored. A request of this
//! module runs with them unless it says `"current": false`. They are kept in
//! memory and end with the process. Nothing is customized when they change,
//! so a change takes effect with the next request.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use axum::Json;
use axum::extract::{Query, State};
use axum::http::HeaderValue;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use netweevil_query::{
    BottleneckRequest, CertaintyOptions, ClosureSet, EffectiveEngineDescription, ResilienceContext,
    ResilienceRouteRequest, StructuresRequest, bottlenecks_csv, bottlenecks_geojson,
    execute_bottlenecks, execute_resilience_route, execute_structures, resilience_routes_geojson,
    structures_geojson,
};
use serde::{Deserialize, Serialize};
use tracing::info;

use crate::dto::{AnalysisResponse, ResponseFormatQuery};
use crate::error::ApiError;
use crate::geojson::{geojson_response, wants_geojson};
use crate::handlers::{execution_context, run_analysis};
use crate::state::{ApiState, ServiceRuntime, load_edge_names, resolve_profile};

/// What an operator has closed and scored on one dataset.
#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct CurrentState {
    /// Goes up with every change.
    revision: u64,
    closures: ClosureSet,
    #[serde(skip_serializing_if = "Option::is_none")]
    certainty: Option<CertaintyOptions>,
}

/// The current state of each dataset, by workspace folder and dataset id.
fn current_states() -> &'static Mutex<HashMap<String, CurrentState>> {
    static STATES: OnceLock<Mutex<HashMap<String, CurrentState>>> = OnceLock::new();
    STATES.get_or_init(Mutex::default)
}

fn state_key(runtime: &ServiceRuntime) -> String {
    format!(
        "{}\n{}",
        runtime.workspace_root.display(),
        runtime.dataset_manifest.dataset_id.0
    )
}

fn current(runtime: &ServiceRuntime) -> CurrentState {
    current_states()
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .get(&state_key(runtime))
        .cloned()
        .unwrap_or_default()
}

fn change(runtime: &ServiceRuntime, change: impl FnOnce(&mut CurrentState)) -> CurrentState {
    let mut states = current_states()
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    let state = states.entry(state_key(runtime)).or_default();
    change(state);
    state.revision += 1;
    state.clone()
}

fn yes() -> bool {
    true
}

/// The envelope of the analyses of this module.
#[derive(Debug, Deserialize)]
pub(crate) struct ResilienceEnvelope<T> {
    #[serde(default)]
    profile_id: Option<String>,
    /// `false` leaves the current closures and scores of the API out.
    #[serde(default = "yes")]
    current: bool,
    request: T,
}

const ENGINE: EffectiveEngineDescription = EffectiveEngineDescription {
    route_engine: "closure_overlay_astar",
    batch_engine: "closure_overlay_astar",
    acceleration: "spatial_index+edge_phantoms+cch_lower_bounds",
};

/// Adds the current state to the closures and the scores of a request. The
/// scores of a request replace the current ones.
fn with_current(
    runtime: &ServiceRuntime,
    use_current: bool,
    closures: &mut ClosureSet,
    certainty: &mut Option<CertaintyOptions>,
) {
    if !use_current {
        return;
    }
    let state = current(runtime);
    closures.merge(&state.closures);
    if certainty.is_none() {
        *certainty = state.certainty;
    }
}

fn text_response(content_type: &'static str, body: String) -> Response {
    (
        [(header::CONTENT_TYPE, HeaderValue::from_static(content_type))],
        body,
    )
        .into_response()
}

fn wants_csv(query: &ResponseFormatQuery) -> bool {
    query
        .format
        .as_deref()
        .is_some_and(|value| value.eq_ignore_ascii_case("csv"))
}

pub(crate) async fn routes_handler(
    State(state): State<ApiState>,
    Query(query): Query<ResponseFormatQuery>,
    Json(payload): Json<ResilienceEnvelope<ResilienceRouteRequest>>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let profile = resolve_profile(runtime.as_ref(), payload.profile_id.as_deref())?;
    let mut request = payload.request;
    with_current(
        runtime.as_ref(),
        payload.current,
        &mut request.closures,
        &mut request.certainty,
    );
    info!(
        endpoint = "resilience_routes",
        profile_id = %profile.document.profile.id,
        route_id = %request.route_id,
        closures = request.closures.len(),
        "request"
    );
    let service = execution_context(runtime.as_ref(), profile, ENGINE);
    let engine = Arc::clone(&profile.engine);
    let names = load_edge_names(runtime.as_ref())?;
    let route_id = request.route_id.clone();
    let result = run_analysis(&state, "resilience_routes", Some(&route_id), move || {
        let context = ResilienceContext::new(engine.as_ref(), Some(names.as_ref()));
        execute_resilience_route(&context, &request)
    })
    .await?;
    if wants_geojson(&query) {
        return geojson_response(resilience_routes_geojson(&result));
    }
    Ok(Json(AnalysisResponse { service, result }).into_response())
}

pub(crate) async fn bottlenecks_handler(
    State(state): State<ApiState>,
    Query(query): Query<ResponseFormatQuery>,
    Json(payload): Json<ResilienceEnvelope<BottleneckRequest>>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let profile = resolve_profile(runtime.as_ref(), payload.profile_id.as_deref())?;
    let mut request = payload.request;
    with_current(
        runtime.as_ref(),
        payload.current,
        &mut request.closures,
        &mut request.certainty,
    );
    info!(
        endpoint = "resilience_bottlenecks",
        profile_id = %profile.document.profile.id,
        analysis_id = %request.analysis_id,
        closures = request.closures.len(),
        "request"
    );
    let service = execution_context(runtime.as_ref(), profile, ENGINE);
    let engine = Arc::clone(&profile.engine);
    let names = load_edge_names(runtime.as_ref())?;
    let analysis_id = request.analysis_id.clone();
    let result = run_analysis(
        &state,
        "resilience_bottlenecks",
        Some(&analysis_id),
        move || {
            let context = ResilienceContext::new(engine.as_ref(), Some(names.as_ref()));
            execute_bottlenecks(&context, &request)
        },
    )
    .await?;
    if wants_geojson(&query) {
        return geojson_response(bottlenecks_geojson(&result));
    }
    if wants_csv(&query) {
        return Ok(text_response(
            "text/csv; charset=utf-8",
            bottlenecks_csv(&result),
        ));
    }
    Ok(Json(AnalysisResponse { service, result }).into_response())
}

pub(crate) async fn structures_handler(
    State(state): State<ApiState>,
    Query(query): Query<ResponseFormatQuery>,
    Json(payload): Json<ResilienceEnvelope<StructuresRequest>>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let profile = resolve_profile(runtime.as_ref(), payload.profile_id.as_deref())?;
    let mut request = payload.request;
    if payload.current {
        let state = current(runtime.as_ref());
        request.closures.merge(&state.closures);
        if let Some(route) = &mut request.route
            && route.certainty.is_none()
        {
            route.certainty = state.certainty;
        }
    }
    info!(
        endpoint = "resilience_structures",
        profile_id = %profile.document.profile.id,
        closures = request.closures.len(),
        "request"
    );
    let service = execution_context(runtime.as_ref(), profile, ENGINE);
    let engine = Arc::clone(&profile.engine);
    let names = load_edge_names(runtime.as_ref())?;
    let result = run_analysis(&state, "resilience_structures", None, move || {
        let context = ResilienceContext::new(engine.as_ref(), Some(names.as_ref()));
        execute_structures(&context, &request)
    })
    .await?;
    if wants_geojson(&query) {
        return geojson_response(structures_geojson(&result));
    }
    Ok(Json(AnalysisResponse { service, result }).into_response())
}

/// The body of `POST /v1/resilience/closures`.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ClosureChange {
    /// Closures to add.
    #[serde(default)]
    close: ClosureSet,
    /// Entries to take out, written as they were added.
    #[serde(default)]
    reopen: ClosureSet,
    /// `true` empties the set before `close` is added.
    #[serde(default)]
    replace: bool,
}

pub(crate) async fn list_closures(State(state): State<ApiState>) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    Ok(Json(current(runtime.as_ref())).into_response())
}

pub(crate) async fn change_closures(
    State(state): State<ApiState>,
    Json(payload): Json<ClosureChange>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    if payload.close.is_empty() && payload.reopen.is_empty() && !payload.replace {
        return Err(ApiError::bad_request(
            "give `close`, `reopen` or `replace: true`",
        ));
    }
    let after = change(runtime.as_ref(), |state| {
        if payload.replace {
            state.closures = ClosureSet::default();
        }
        state.closures.remove(&payload.reopen);
        state.closures.merge(&payload.close);
    });
    info!(
        endpoint = "resilience_closures",
        closures = after.closures.len(),
        revision = after.revision,
        "current closures changed"
    );
    Ok(Json(after).into_response())
}

pub(crate) async fn clear_closures(State(state): State<ApiState>) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let after = change(runtime.as_ref(), |state| {
        state.closures = ClosureSet::default();
    });
    Ok(Json(after).into_response())
}

pub(crate) async fn set_certainty(
    State(state): State<ApiState>,
    Json(payload): Json<CertaintyOptions>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    payload
        .validate()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let after = change(runtime.as_ref(), |state| {
        state.certainty = Some(payload);
    });
    info!(
        endpoint = "resilience_certainty",
        scores = after.certainty.as_ref().map_or(0, |c| c.scores.len()),
        revision = after.revision,
        "current certainty scores changed"
    );
    Ok(Json(serde_json::json!({
        "revision": after.revision,
        "score_count": after.certainty.as_ref().map_or(0, |c| c.scores.len()),
    }))
    .into_response())
}

pub(crate) async fn clear_certainty(State(state): State<ApiState>) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let after = change(runtime.as_ref(), |state| {
        state.certainty = None;
    });
    Ok(Json(serde_json::json!({"revision": after.revision, "score_count": 0})).into_response())
}
