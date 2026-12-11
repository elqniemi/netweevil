//! Routing-analysis endpoints. Every POST handler follows the same lifecycle:
//! resolve the profile, log the request, upgrade geometry when GeoJSON was
//! asked for, describe the effective engine, run the analysis on the routing
//! worker pool ([`run_analysis`]), then render JSON or GeoJSON
//! ([`analysis_response`]).

use std::sync::Arc;

use anyhow::Result;
use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use netweevil_profile::ReturnGeometry;
use netweevil_query::{
    DirectionsContext, DirectionsOptions, EffectiveEngineDescription, EngineMode,
    TemporalRequestOptions, execute_scenario_batch,
};
use serde::Serialize;
use serde_json::Value;
use tracing::{info, warn};

use crate::dto::{
    AccessibilityExecutionRequest, AnalysisResponse, BetweennessExecutionRequest, DatasetInfo,
    DirectionsExecutionRequest, ExecutionContext, HealthResponse, MatrixExecutionRequest,
    OdExecutionRequest, ProfileInfo, ReadinessResponse, ResponseFormatQuery, RouteExecutionRequest,
    ScenarioBatchExecutionRequest, ServiceAreaExecutionRequest,
    ServiceAreaSequenceExecutionRequest, ServiceInfoResponse, TransitFeedInfo,
};
use crate::dynamic_profiles::resolve_dynamic_profile;
use crate::error::ApiError;
use crate::geojson::{
    betweenness_result_geojson, geojson_response, matrix_result_geojson, od_result_geojson,
    route_result_geojson, scenario_batch_result_geojson, service_area_result_geojson,
    service_area_sequence_result_geojson, wants_geojson,
};
use crate::large_json::{JsonParts, drop_in_parallel};
use crate::state::{
    ApiState, LoadedProfile, ServiceRuntime, execute_inline_on_routing_worker,
    execute_on_routing_worker, load_edge_names, resolve_profile,
};

pub(crate) async fn healthz() -> Json<HealthResponse> {
    Json(HealthResponse { status: "ok" })
}

pub(crate) async fn readyz(State(state): State<ApiState>) -> Response {
    match state.workspace.runtime() {
        Some(runtime) => Json(ReadinessResponse {
            status: "ready",
            dataset_id: Some(runtime.dataset_manifest.dataset_id.0.clone()),
            default_profile_id: Some(runtime.default_profile_id.clone()),
        })
        .into_response(),
        None => (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(ReadinessResponse {
                status: "setup",
                dataset_id: None,
                default_profile_id: None,
            }),
        )
            .into_response(),
    }
}

pub(crate) async fn service_info(
    State(state): State<ApiState>,
) -> Result<Json<ServiceInfoResponse>, ApiError> {
    let runtime = state.runtime()?;
    Ok(Json(build_service_info(runtime.as_ref())))
}

pub(crate) async fn list_profiles(
    State(state): State<ApiState>,
) -> Result<Json<Vec<ProfileInfo>>, ApiError> {
    let runtime = state.runtime()?;
    Ok(Json(build_profile_infos(runtime.as_ref())))
}

pub(crate) async fn get_profile(
    State(state): State<ApiState>,
    AxumPath(profile_id): AxumPath<String>,
) -> Result<Json<ProfileInfo>, ApiError> {
    let runtime = state.runtime()?;
    let profile = runtime
        .profiles
        .get(&profile_id)
        .ok_or_else(|| ApiError::not_found(format!("unknown profile_id '{}'", profile_id)))?;
    Ok(Json(profile_info(profile)))
}

/// Runs one analysis on the routing worker pool, logging and translating a
/// failure the way every analysis endpoint does.
pub(crate) async fn run_analysis<T>(
    state: &ApiState,
    endpoint: &'static str,
    analysis_id: Option<&str>,
    job: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T, ApiError>
where
    T: Send + 'static,
{
    let runtime = state.runtime()?;
    let result = execute_on_routing_worker(runtime.as_ref(), job).await;
    analysis_result(endpoint, analysis_id, result)
}

/// [`run_analysis`] for single-route work, executed on the request's own
/// thread (see [`execute_inline_on_routing_worker`]).
pub(crate) async fn run_inline_analysis<T>(
    state: &ApiState,
    endpoint: &'static str,
    analysis_id: Option<&str>,
    job: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T, ApiError>
where
    T: Send + 'static,
{
    let runtime = state.runtime()?;
    let result = execute_inline_on_routing_worker(runtime.as_ref(), job).await;
    analysis_result(endpoint, analysis_id, result)
}

fn analysis_result<T>(
    endpoint: &'static str,
    analysis_id: Option<&str>,
    result: Result<T>,
) -> Result<T, ApiError> {
    result.map_err(|error| {
        warn!(
            endpoint,
            analysis_id = analysis_id.unwrap_or("-"),
            %error,
            "request failed"
        );
        ApiError::from_execution_error(error)
    })
}

/// Renders an analysis result as the `{service, result}` JSON envelope, or as
/// the endpoint's GeoJSON when `?format=geojson` was requested.
fn analysis_response<T: Serialize>(
    query: &ResponseFormatQuery,
    service: ExecutionContext,
    result: T,
    to_geojson: impl FnOnce(&ExecutionContext, &T) -> Value,
) -> Result<Response, ApiError> {
    if wants_geojson(query) {
        return geojson_response(to_geojson(&service, &result));
    }
    Ok(Json(AnalysisResponse { service, result }).into_response())
}

pub(crate) async fn route_handler(
    State(state): State<ApiState>,
    Query(query): Query<ResponseFormatQuery>,
    Json(payload): Json<RouteExecutionRequest>,
) -> Result<Response, ApiError> {
    execute_route_response(state, query, payload, None).await
}

pub(crate) async fn directions_handler(
    State(state): State<ApiState>,
    Query(query): Query<ResponseFormatQuery>,
    Json(payload): Json<DirectionsExecutionRequest>,
) -> Result<Response, ApiError> {
    execute_route_response(
        state,
        query,
        payload.route,
        Some(payload.directions_options),
    )
    .await
}

/// `directions` carries the directions options of `/v1/directions`.
async fn execute_route_response(
    state: ApiState,
    query: ResponseFormatQuery,
    payload: RouteExecutionRequest,
    mut directions: Option<DirectionsOptions>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let dynamic = if payload.profile.is_some() || payload.profile_overrides.is_some() {
        Some(
            resolve_dynamic_profile(
                Arc::clone(&runtime),
                payload.profile_id.as_deref(),
                payload.profile,
                payload.profile_overrides,
            )
            .await?,
        )
    } else {
        None
    };
    let engine = if let Some(dynamic) = &dynamic {
        Arc::clone(&dynamic.engine)
    } else {
        let profile = resolve_profile(runtime.as_ref(), payload.profile_id.as_deref())?;
        if let Some(options) = directions.as_mut() {
            options.use_profile_facility_attribute(&profile.document);
        }
        Arc::clone(&profile.engine)
    };
    info!(
        endpoint = "route",
        profile_id = %engine.metrics().profile_id,
        route_id = %payload.request.route_id,
        engine_mode = ?payload.engine_mode,
        format = query.format.as_deref().unwrap_or("json"),
        "request"
    );
    let mut request = payload.request;
    crate::cost_model::inline_request_cost_model(&state, &mut request.temporal)?;
    let engine_mode = payload.engine_mode;
    if wants_geojson(&query) {
        request.returns.geometry = ReturnGeometry::Full;
    }
    let effective_engine = engine.effective_route_engine_description(&request, engine_mode);
    let service = ExecutionContext {
        dataset_id: runtime.dataset_manifest.dataset_id.0.clone(),
        profile_id: engine.metrics().profile_id.clone(),
        route_engine: effective_engine.route_engine.to_string(),
        batch_engine: effective_engine.batch_engine.to_string(),
        acceleration: effective_engine.acceleration.to_string(),
    };
    let route_id = request.route_id.clone();
    let edge_names = if request.returns.segment_rows || directions.is_some() {
        Some(load_edge_names(runtime.as_ref())?)
    } else {
        None
    };
    if directions.is_none()
        && dynamic.is_none()
        && let Some(router) = crate::traffic::router_for(
            runtime.as_ref(),
            &engine.metrics().profile_id,
            &request.temporal,
            engine_mode,
        )?
    {
        return crate::traffic::route_response(
            &state, runtime, router, &query, request, edge_names,
        )
        .await;
    }
    let result = run_inline_analysis(&state, "route", Some(&route_id), move || {
        if let Some(options) = directions {
            let names = edge_names.expect("directions load edge names");
            return engine
                .execute_directions(
                    &request,
                    DirectionsContext::new(&names),
                    &options,
                    engine_mode,
                )
                .map(RouteOutput::Directions);
        }
        let result = if let Some(edge_names) = edge_names.as_deref() {
            engine.execute_route_with_edge_names_and_mode(&request, &edge_names.names, engine_mode)
        } else {
            engine.execute_route_with_mode(&request, engine_mode)
        }?;
        Ok(RouteOutput::Route(result))
    })
    .await?;
    let route = match &result {
        RouteOutput::Route(route) => route,
        RouteOutput::Directions(directions) => &directions.route,
    };
    info!(
        endpoint = "route",
        route_id = %route.route_id,
        distance_m = route.summary.total_distance_m,
        time_s = route.summary.total_travel_time_s,
        segments = route.summary.segment_count,
        "response"
    );
    let mut response = match result {
        RouteOutput::Directions(result) => {
            analysis_response(&query, service, result, |context, result| {
                let mut geojson = route_result_geojson(runtime.as_ref(), context, &result.route);
                geojson["maneuvers"] =
                    serde_json::to_value(&result.maneuvers).expect("serializable maneuvers");
                geojson["language"] = result.language.clone().into();
                geojson["units"] = serde_json::to_value(result.units).expect("serializable units");
                geojson["driving_side"] =
                    serde_json::to_value(result.driving_side).expect("serializable side");
                geojson
            })?
        }
        RouteOutput::Route(result) => {
            analysis_response(&query, service, result, |context, result| {
                route_result_geojson(runtime.as_ref(), context, result)
            })?
        }
    };
    if let Some(dynamic) = dynamic {
        response.headers_mut().insert(
            "x-netweevil-profile-cache",
            dynamic.cache_status.parse().unwrap(),
        );
        response.headers_mut().insert(
            "x-netweevil-profile-prepare-ms",
            format!("{:.3}", dynamic.prepare_ms).parse().unwrap(),
        );
    }
    Ok(response)
}

enum RouteOutput {
    Route(netweevil_query::RouteResult),
    Directions(netweevil_query::DirectionsResult),
}

pub(crate) async fn od_handler(
    State(state): State<ApiState>,
    Query(query): Query<ResponseFormatQuery>,
    Json(payload): Json<OdExecutionRequest>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let profile = resolve_profile(runtime.as_ref(), payload.profile_id.as_deref())?;
    info!(
        endpoint = "od",
        profile_id = %profile.document.profile.id,
        pair_count = payload.request.pairs.len(),
        engine_mode = ?payload.engine_mode,
        format = query.format.as_deref().unwrap_or("json"),
        "request"
    );
    let mut request = payload.request;
    crate::cost_model::inline_request_cost_model(&state, &mut request.temporal)?;
    let engine_mode = payload.engine_mode;
    if wants_geojson(&query) {
        request.returns.geometry = ReturnGeometry::Full;
    }
    if let Some(router) = crate::traffic::router_for(
        runtime.as_ref(),
        &profile.document.profile.id,
        &request.temporal,
        engine_mode,
    )? {
        return crate::traffic::od_response(&state, Arc::clone(&runtime), router, &query, request)
            .await;
    }
    let effective_engine = effective_engine_for_temporal_options(
        profile.engine.effective_engine_description(engine_mode),
        &request.temporal,
        "time_dependent_exact_pairwise_label_setting",
    );
    let service = execution_context(runtime.as_ref(), profile, effective_engine);
    let engine = Arc::clone(&profile.engine);
    let geojson = wants_geojson(&query);
    let (service, result, body) = run_analysis(&state, "od", None, move || {
        let mut result = engine.execute_od_with_mode(&request, engine_mode)?;
        if geojson {
            return Ok((service, result, None));
        }
        let pairs = std::mem::take(&mut result.pairs);
        let envelope = AnalysisResponse { service, result };
        let body = JsonParts::splice(&envelope, "pairs", &pairs)?;
        drop_in_parallel(pairs);
        Ok((envelope.service, envelope.result, Some(body)))
    })
    .await?;
    info!(
        endpoint = "od",
        pair_count = result.pair_count,
        succeeded = result.succeeded_count,
        ignored = result.ignored_count,
        failed = result.failed_count,
        "response"
    );
    match body {
        Some(body) => Ok(body.into_response()),
        None => analysis_response(&query, service, result, od_result_geojson),
    }
}

pub(crate) async fn matrix_handler(
    State(state): State<ApiState>,
    Query(query): Query<ResponseFormatQuery>,
    Json(payload): Json<MatrixExecutionRequest>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let profile = resolve_profile(runtime.as_ref(), payload.profile_id.as_deref())?;
    let origin_count = payload.request.origins.points.len();
    let destination_count = payload.request.destinations.points.len();
    info!(
        endpoint = "matrix",
        profile_id = %profile.document.profile.id,
        engine_mode = ?payload.engine_mode,
        origins = origin_count,
        destinations = destination_count,
        cells = origin_count * destination_count,
        format = query.format.as_deref().unwrap_or("json"),
        "request"
    );
    let mut request = payload.request;
    crate::cost_model::inline_request_cost_model(&state, &mut request.origins.temporal)?;
    crate::cost_model::inline_request_cost_model(&state, &mut request.destinations.temporal)?;
    let engine_mode = payload.engine_mode;
    if wants_geojson(&query) {
        request.origins.returns.geometry = ReturnGeometry::Full;
        request.destinations.returns.geometry = ReturnGeometry::Full;
    }
    let temporal = if request.origins.temporal.is_temporal() {
        &request.origins.temporal
    } else {
        &request.destinations.temporal
    };
    if let Some(router) = crate::traffic::router_for(
        runtime.as_ref(),
        &profile.document.profile.id,
        temporal,
        engine_mode,
    )? {
        return crate::traffic::matrix_response(
            &state,
            Arc::clone(&runtime),
            router,
            &query,
            request.origins,
            request.destinations,
        )
        .await;
    }
    let effective_engine = effective_engine_for_temporal_options(
        profile.engine.effective_engine_description(engine_mode),
        temporal,
        "time_dependent_exact_pairwise_label_setting",
    );
    let service = execution_context(runtime.as_ref(), profile, effective_engine);
    let engine = Arc::clone(&profile.engine);
    let geojson = wants_geojson(&query);
    let (service, result, body) = run_analysis(&state, "matrix", None, move || {
        let mut result = engine.execute_matrix_with_mode(
            &request.origins,
            &request.destinations,
            engine_mode,
        )?;
        if geojson {
            return Ok((service, result, None));
        }
        let cells = std::mem::take(&mut result.cells);
        let envelope = AnalysisResponse { service, result };
        let body = JsonParts::splice(&envelope, "cells", &cells)?;
        drop_in_parallel(cells);
        Ok((envelope.service, envelope.result, Some(body)))
    })
    .await?;
    info!(
        endpoint = "matrix",
        cells = result.cell_count,
        succeeded = result.succeeded_count,
        ignored = result.ignored_count,
        failed = result.failed_count,
        "response"
    );
    match body {
        Some(body) => Ok(body.into_response()),
        None => analysis_response(&query, service, result, matrix_result_geojson),
    }
}

pub(crate) async fn accessibility_handler(
    State(state): State<ApiState>,
    Json(payload): Json<AccessibilityExecutionRequest>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let profile = resolve_profile(runtime.as_ref(), payload.profile_id.as_deref())?;
    info!(
        endpoint = "accessibility",
        profile_id = %profile.document.profile.id,
        origins = payload.request.origins.points.len(),
        categories = payload.request.categories.len(),
        engine_mode = ?payload.engine_mode,
        "request"
    );
    let effective_engine = effective_engine_for_temporal_options(
        profile
            .engine
            .effective_engine_description(payload.engine_mode),
        &payload.request.origins.temporal,
        "time_dependent_bounded_accessibility",
    );
    let service = execution_context(runtime.as_ref(), profile, effective_engine);
    let engine = Arc::clone(&profile.engine);
    let engine_mode = payload.engine_mode;
    let mut request = payload.request;
    crate::cost_model::inline_request_cost_model(&state, &mut request.origins.temporal)?;
    for category in &mut request.categories {
        crate::cost_model::inline_request_cost_model(&state, &mut category.destinations.temporal)?;
    }
    let result = run_analysis(&state, "accessibility", None, move || {
        engine.execute_accessibility_with_mode(&request, engine_mode)
    })
    .await?;
    info!(
        endpoint = "accessibility",
        rows = result.row_count,
        succeeded = result.succeeded_count,
        failed = result.failed_count,
        "response"
    );
    Ok(Json(AnalysisResponse { service, result }).into_response())
}

pub(crate) async fn service_area_handler(
    State(state): State<ApiState>,
    Query(query): Query<ResponseFormatQuery>,
    Json(payload): Json<ServiceAreaExecutionRequest>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let profile = resolve_profile(runtime.as_ref(), payload.profile_id.as_deref())?;
    info!(
        endpoint = "service_area",
        profile_id = %profile.document.profile.id,
        analysis_id = %payload.request.analysis_id,
        origins = payload.request.origins.len(),
        thresholds = payload.request.thresholds.len(),
        format = query.format.as_deref().unwrap_or("json"),
        "request"
    );
    let mut request = payload.request;
    crate::cost_model::inline_request_cost_model(&state, &mut request.temporal)?;
    if wants_geojson(&query) {
        request.returns.geometry = true;
    }
    if let Some(router) = crate::traffic::router_for(
        runtime.as_ref(),
        &profile.document.profile.id,
        &request.temporal,
        EngineMode::Auto,
    )? {
        return crate::traffic::service_area_response(
            &state,
            Arc::clone(&runtime),
            router,
            &query,
            request,
        )
        .await;
    }
    let effective_engine = effective_engine_for_temporal_options(
        profile
            .engine
            .effective_engine_description(EngineMode::Auto),
        &request.temporal,
        "time_dependent_exact_service_area",
    );
    let service = execution_context(runtime.as_ref(), profile, effective_engine);
    let engine = Arc::clone(&profile.engine);
    let analysis_id = request.analysis_id.clone();
    let result = run_analysis(&state, "service_area", Some(&analysis_id), move || {
        engine.execute_service_area(&request)
    })
    .await?;
    info!(
        endpoint = "service_area",
        analysis_id = %result.analysis_id,
        features = result.features.len(),
        processed_origins = result.processed_origin_count,
        skipped_origins = result.skipped_origin_count,
        "response"
    );
    analysis_response(&query, service, result, service_area_result_geojson)
}

pub(crate) async fn service_area_sequence_handler(
    State(state): State<ApiState>,
    Query(query): Query<ResponseFormatQuery>,
    Json(payload): Json<ServiceAreaSequenceExecutionRequest>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let profile = resolve_profile(runtime.as_ref(), payload.profile_id.as_deref())?;
    info!(
        endpoint = "service_area_sequence",
        profile_id = %profile.document.profile.id,
        sequence_id = %payload.request.sequence_id,
        format = query.format.as_deref().unwrap_or("json"),
        "request"
    );
    let mut request = payload.request;
    if wants_geojson(&query) {
        request.request.returns.geometry = true;
    }
    let effective_engine = EffectiveEngineDescription {
        route_engine: "time_dependent_nondominated_label_setting",
        batch_engine: "time_dependent_exact_service_area_sequence",
        acceleration: "spatial_index+edge_phantoms+turn_automaton",
    };
    let service = execution_context(runtime.as_ref(), profile, effective_engine);
    let engine = Arc::clone(&profile.engine);
    let sequence_id = request.sequence_id.clone();
    let result = run_analysis(
        &state,
        "service_area_sequence",
        Some(&sequence_id),
        move || engine.execute_service_area_sequence(&request),
    )
    .await?;
    analysis_response(
        &query,
        service,
        result,
        service_area_sequence_result_geojson,
    )
}

pub(crate) async fn betweenness_handler(
    State(state): State<ApiState>,
    Query(query): Query<ResponseFormatQuery>,
    Json(payload): Json<BetweennessExecutionRequest>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let profile = resolve_profile(runtime.as_ref(), payload.profile_id.as_deref())?;
    info!(
        endpoint = "betweenness",
        profile_id = %profile.document.profile.id,
        analysis_id = %payload.request.analysis_id,
        origins = payload.request.origins.len(),
        destinations = payload.request.destinations.len(),
        "request"
    );
    let effective_engine = effective_engine_for_temporal_options(
        profile
            .engine
            .effective_engine_description(EngineMode::Auto),
        &payload.request.temporal,
        "time_dependent_exact_betweenness",
    );
    let service = execution_context(runtime.as_ref(), profile, effective_engine);
    let engine = Arc::clone(&profile.engine);
    let request = payload.request;
    let analysis_id = request.analysis_id.clone();
    let result = run_analysis(&state, "betweenness", Some(&analysis_id), move || {
        engine.execute_betweenness(&request)
    })
    .await?;
    analysis_response(&query, service, result, betweenness_result_geojson)
}

pub(crate) async fn scenario_batch_handler(
    State(state): State<ApiState>,
    Query(query): Query<ResponseFormatQuery>,
    Json(payload): Json<ScenarioBatchExecutionRequest>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let profile = resolve_profile(runtime.as_ref(), payload.profile_id.as_deref())?;
    let mut request = payload.request;
    info!(
        endpoint = "scenario_batch",
        profile_id = %profile.document.profile.id,
        batch_id = %request.batch_id,
        scenarios = request.scenarios.len(),
        routes = request.routes.len(),
        service_areas = request.service_areas.len(),
        accessibility = request.accessibility.len(),
        od = request.od.len(),
        matrices = request.matrices.len(),
        betweenness = request.betweenness.len(),
        "request"
    );
    if wants_geojson(&query) {
        for route in &mut request.routes {
            route.returns.geometry = ReturnGeometry::Full;
        }
        for service_area in &mut request.service_areas {
            service_area.returns.geometry = true;
        }
        for od in &mut request.od {
            od.request.returns.geometry = ReturnGeometry::Full;
        }
        for matrix in &mut request.matrices {
            matrix.origins.returns.geometry = ReturnGeometry::Full;
            matrix.destinations.returns.geometry = ReturnGeometry::Full;
        }
    }
    let effective_engine = EffectiveEngineDescription {
        route_engine: "scenario_batch_overlay_replay",
        batch_engine: "scenario_batch_overlay_replay",
        acceleration: "static_baseline+exact_temporal_scenarios",
    };
    let service = execution_context(runtime.as_ref(), profile, effective_engine);
    let engine = Arc::clone(&profile.engine);
    let batch_id = request.batch_id.clone();
    let result = run_analysis(&state, "scenario_batch", Some(&batch_id), move || {
        execute_scenario_batch(engine.as_ref(), &request)
    })
    .await?;
    analysis_response(&query, service, result, |context, result| {
        scenario_batch_result_geojson(runtime.as_ref(), context, result)
    })
}

fn effective_engine_for_temporal_options(
    base: EffectiveEngineDescription,
    temporal: &TemporalRequestOptions,
    temporal_batch_engine: &'static str,
) -> EffectiveEngineDescription {
    if !temporal.constraints.is_empty() || temporal.pareto.is_some() {
        return EffectiveEngineDescription {
            route_engine: "component_nondominated_label_setting",
            batch_engine: "component_nondominated_pairwise_label_setting",
            acceleration: "spatial_index+edge_phantoms+turn_automaton",
        };
    }
    if temporal.is_temporal() {
        return EffectiveEngineDescription {
            route_engine: "time_dependent_nondominated_label_setting",
            batch_engine: temporal_batch_engine,
            acceleration: "spatial_index+edge_phantoms+turn_automaton",
        };
    }
    base
}

pub(crate) fn build_service_info(service: &ServiceRuntime) -> ServiceInfoResponse {
    let topology_meta = service.dataset_manifest.topology_meta.as_ref();
    let topology_bounds = service
        .topology
        .spatial_index
        .as_ref()
        .map(|index| index.bounds);
    ServiceInfoResponse {
        workspace_root: service.workspace_root.display().to_string(),
        dataset: DatasetInfo {
            dataset_id: service.dataset_manifest.dataset_id.0.clone(),
            label: service.dataset_manifest.label.clone(),
            source_path: service.dataset_manifest.source_path.clone(),
            imported_at: service.dataset_manifest.imported_at.clone(),
            updated_at: service
                .dataset_manifest
                .last_update
                .as_ref()
                .map(|update| update.updated_at.clone()),
            topology_bounds,
            node_count: topology_meta.map(|meta| meta.node_count),
            edge_count: topology_meta.map(|meta| meta.edge_count),
            turn_count: topology_meta.map(|meta| meta.turn_count),
            connected_components: topology_meta.and_then(|meta| meta.connected_components.clone()),
        },
        default_profile_id: service.default_profile_id.clone(),
        loaded_profiles: build_profile_infos(service),
        loaded_transit_feeds: build_transit_feed_infos(service),
        capabilities: service.capabilities.clone(),
        engine: service.engine,
    }
}

fn build_profile_infos(service: &ServiceRuntime) -> Vec<ProfileInfo> {
    service.profiles.values().map(profile_info).collect()
}

fn build_transit_feed_infos(service: &ServiceRuntime) -> Vec<TransitFeedInfo> {
    service
        .transit_feeds()
        .iter()
        .map(|feed| TransitFeedInfo {
            feed_id: feed.manifest.feed_id.clone(),
            source_path: feed.manifest.source_path.clone(),
            service_start_date: feed.manifest.service_start_date.clone(),
            service_days: feed.manifest.service_days,
            agency_timezone: feed.manifest.agency_timezone.clone(),
            time_origin_unix_s: feed.manifest.time_origin_unix_s,
            stop_count: feed.manifest.stop_count,
            route_count: feed.manifest.route_count,
            trip_count: feed.manifest.trip_count,
            connection_count: feed.manifest.connection_count,
            bound_stop_count: feed.manifest.bound_stop_count,
            timetable: feed.manifest.timetable,
            realtime_details: feed
                .router
                .connections("realtime")
                .is_ok_and(|router| router.bundle().details.is_some()),
            transfer_profile_ids: feed
                .router
                .transfer_profile_ids()
                .into_iter()
                .map(str::to_string)
                .collect(),
            credit: feed.manifest.origin.as_ref().map(|origin| origin.credit()),
        })
        .collect()
}

fn profile_info(profile: &LoadedProfile) -> ProfileInfo {
    ProfileInfo {
        profile_id: profile.document.profile.id.clone(),
        label: profile.document.profile.label.clone(),
        mode: serde_json::to_string(&profile.document.profile.mode)
            .unwrap_or_else(|_| "\"unknown\"".to_string())
            .trim_matches('"')
            .to_string(),
        defaults_pack: profile.document.profile.defaults_pack.clone(),
        source_path: profile.source_path.display().to_string(),
        created_at: profile.manifest.created_at.clone(),
        edge_count: profile.manifest.edge_count,
        default_returns: serde_json::to_value(&profile.document.returns).unwrap_or_default(),
    }
}

pub(crate) fn execution_context(
    service: &ServiceRuntime,
    profile: &LoadedProfile,
    engine: EffectiveEngineDescription,
) -> ExecutionContext {
    ExecutionContext {
        dataset_id: service.dataset_manifest.dataset_id.0.clone(),
        profile_id: profile.document.profile.id.clone(),
        route_engine: engine.route_engine.to_string(),
        batch_engine: engine.batch_engine.to_string(),
        acceleration: engine.acceleration.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temporal_execution_context_does_not_advertise_static_acceleration() {
        let base = EffectiveEngineDescription {
            route_engine: "accelerated_pairwise_turns",
            batch_engine: "accelerated_pairwise_turns_batch_reuse",
            acceleration: "spatial_index+edge_phantoms+cch",
        };
        let temporal = TemporalRequestOptions {
            departure_time: Some("2026-07-10T09:59:00+08:00".to_string()),
            ..TemporalRequestOptions::default()
        };
        let effective = effective_engine_for_temporal_options(
            base,
            &temporal,
            "time_dependent_bounded_accessibility",
        );
        assert_eq!(
            effective.batch_engine,
            "time_dependent_bounded_accessibility"
        );
        assert_eq!(
            effective.acceleration,
            "spatial_index+edge_phantoms+turn_automaton"
        );
    }
}
