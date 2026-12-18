//! Arrow endpoints: `POST /v1/arrow/*` answers the bulk analyses as Arrow
//! IPC streams (or Parquet or CSV) instead of JSON.
//!
//! Each endpoint runs the engine call of its JSON endpoint and turns the
//! result model into record batches in `netweevil-columnar`. Matrices and
//! route batches are computed block by block: a block is sent as soon as it
//! is ready, a slow reader holds the computation back, and a closed
//! connection stops it before the next block.
//!
//! The functions named `prepare_*` do everything up to the engine call and
//! are shared with the in-process handle in [`crate::embed`].

use std::sync::Arc;

use anyhow::Result;
use axum::body::{Body, Bytes};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::stream;
use netweevil_columnar::{
    ARROW_STREAM_MIME, CSV_MIME, DEFAULT_MATRIX_BLOCK_CELLS, DEFAULT_ROUTE_BLOCK_PAIRS,
    IpcStreamEncoder, META_DATASET_ID, META_PROFILE_ID, MatrixPlan, MatrixTableRequest,
    PARQUET_MIME, RecordBatch, RouteTableGeometry, RoutesPlan, Schema, SchemaRef,
    accessibility_batch, append_pairs, decode_ipc_stream, encode_ipc_stream, od_batch,
    service_area_batch, snap_batch, write_csv, write_parquet,
};
use netweevil_profile::ReturnGeometry;
use netweevil_query::{
    AccessibilityRequest, BarebonesBatchRequest, BarebonesGeometry, EngineMode, OdPairsDocument,
    PreparedRoutingEngine, ServiceAreaRequest, SnapOptions,
};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use tokio::sync::mpsc;
use tracing::{info, warn};

use crate::dto::{EngineModeRequest, ProfiledRequest};
use crate::error::ApiError;
use crate::handlers::run_analysis;
use crate::state::{ApiState, ServiceRuntime, resolve_profile};

/// Request bodies of the Arrow endpoints may hold millions of pairs.
pub(crate) const ARROW_BODY_LIMIT: usize = 1024 * 1024 * 1024;

/// A whole table in memory.
pub(crate) type Table = (SchemaRef, Vec<RecordBatch>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TableFormat {
    Arrow,
    Parquet,
    Csv,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum MatrixLayout {
    Dense,
    Long,
}

/// Query parameters of the Arrow endpoints.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct TableQuery {
    /// `arrow` (default), `parquet` or `csv`.
    pub(crate) format: Option<String>,
    /// Matrix layout: `dense` or `long`.
    pub(crate) layout: Option<String>,
    /// Route geometry: `none`, `polyline5`, `polyline6` or `wkb`. Replaces
    /// the `geometry` of a JSON route batch.
    pub(crate) geometry: Option<String>,
    /// Cells (matrix) or pairs (routes) computed per record batch.
    pub(crate) block_size: Option<usize>,
    /// Options of requests whose body is an Arrow table.
    pub(crate) profile_id: Option<String>,
    pub(crate) engine_mode: Option<EngineMode>,
    pub(crate) snap_max_distance_m: Option<f64>,
}

impl TableQuery {
    pub(crate) fn format(&self) -> Result<TableFormat, ApiError> {
        match self.format.as_deref() {
            None | Some("arrow") => Ok(TableFormat::Arrow),
            Some("parquet") => Ok(TableFormat::Parquet),
            Some("csv") => Ok(TableFormat::Csv),
            Some(other) => Err(ApiError::bad_request(format!(
                "format must be arrow, parquet or csv, not {other:?}"
            ))),
        }
    }

    /// Dense for Arrow streams, long for Parquet and CSV files.
    fn matrix_layout(&self, format: TableFormat) -> Result<MatrixLayout, ApiError> {
        match (self.layout.as_deref(), format) {
            (None, TableFormat::Arrow) | (Some("dense"), TableFormat::Arrow) => {
                Ok(MatrixLayout::Dense)
            }
            (Some("dense"), TableFormat::Parquet) => Ok(MatrixLayout::Dense),
            (Some("dense"), TableFormat::Csv) => Err(ApiError::bad_request(
                "CSV has no dense matrix layout; use layout=long",
            )),
            (None, _) | (Some("long"), _) => Ok(MatrixLayout::Long),
            (Some(other), _) => Err(ApiError::bad_request(format!(
                "layout must be dense or long, not {other:?}"
            ))),
        }
    }
}

fn is_arrow_body(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| value.starts_with(ARROW_STREAM_MIME))
}

pub(crate) fn parse_json<T: DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    serde_json::from_slice(body)
        .map_err(|error| ApiError::bad_request(format!("invalid JSON request body: {error}")))
}

/// Adds the dataset and profile to the metadata of a table schema.
fn tagged(schema: &Schema, runtime: &ServiceRuntime, profile_id: &str) -> SchemaRef {
    let mut metadata = schema.metadata().clone();
    metadata.insert(
        META_DATASET_ID.to_string(),
        runtime.dataset_manifest.dataset_id.0.clone(),
    );
    metadata.insert(META_PROFILE_ID.to_string(), profile_id.to_string());
    Arc::new(schema.clone().with_metadata(metadata))
}

fn retag(schema: &SchemaRef, batches: Vec<RecordBatch>) -> Result<Vec<RecordBatch>> {
    batches
        .into_iter()
        .map(|batch| Ok(batch.with_schema(Arc::clone(schema))?))
        .collect()
}

fn engine_of(
    runtime: &ServiceRuntime,
    profile_id: Option<&str>,
) -> Result<(Arc<PreparedRoutingEngine>, String), ApiError> {
    let profile = resolve_profile(runtime, profile_id)?;
    Ok((
        Arc::clone(&profile.engine),
        profile.document.profile.id.clone(),
    ))
}

/// A matrix ready to be computed block by block, and its tagged schemas
/// (dense, long).
pub(crate) fn prepare_matrix(
    state: &ApiState,
    profile_id: Option<&str>,
    mut request: MatrixTableRequest,
    block_cells: Option<usize>,
) -> Result<(MatrixPlan, SchemaRef, SchemaRef), ApiError> {
    let runtime = state.runtime()?;
    let (engine, profile_id) = engine_of(&runtime, profile_id)?;
    crate::cost_model::inline_cost_model(state, request.cost_model.as_mut())?;
    info!(
        endpoint = "arrow_matrix",
        profile_id = %profile_id,
        origins = request.origins.len(),
        destinations = request.destinations.len(),
        "request"
    );
    let plan = MatrixPlan::new(
        engine,
        &request,
        block_cells.unwrap_or(DEFAULT_MATRIX_BLOCK_CELLS).max(1),
    )
    .map_err(crate::h3::bad_request)?;
    let dense = tagged(&plan.schema(), &runtime, &profile_id);
    let long = tagged(&plan.long_schema(), &runtime, &profile_id);
    Ok((plan, dense, long))
}

/// A barebones route batch ready to be routed block by block.
pub(crate) fn prepare_routes(
    state: &ApiState,
    profile_id: Option<&str>,
    engine_mode: EngineMode,
    request: BarebonesBatchRequest,
    geometry: RouteTableGeometry,
    block_pairs: Option<usize>,
) -> Result<(RoutesPlan, SchemaRef), ApiError> {
    let runtime = state.runtime()?;
    let (engine, profile_id) = engine_of(&runtime, profile_id)?;
    info!(
        endpoint = "arrow_routes",
        profile_id = %profile_id,
        pair_count = request.pairs.len(),
        "request"
    );
    let plan = RoutesPlan::new(
        engine,
        engine_mode,
        request,
        geometry,
        block_pairs.unwrap_or(DEFAULT_ROUTE_BLOCK_PAIRS),
    );
    let schema = tagged(&plan.schema(), &runtime, &profile_id);
    Ok((plan, schema))
}

fn no_traffic_form(endpoint: &str) -> ApiError {
    ApiError::bad_request(format!(
        "requests answered with traffic speeds have no Arrow form; use POST {endpoint} or set traffic: off"
    ))
}

/// The OD analysis of `POST /v1/od` as a table.
pub(crate) fn prepare_od(
    state: &ApiState,
    payload: EngineModeRequest<OdPairsDocument>,
) -> Result<impl FnOnce() -> Result<Table> + Send + 'static, ApiError> {
    let runtime = state.runtime()?;
    let (engine, profile_id) = engine_of(&runtime, payload.profile_id.as_deref())?;
    let mut request = payload.request;
    crate::cost_model::inline_request_cost_model(state, &mut request.temporal)?;
    let engine_mode = payload.engine_mode;
    if crate::traffic::router_for(&runtime, &profile_id, &request.temporal, engine_mode)?.is_some()
    {
        return Err(no_traffic_form("/v1/od"));
    }
    info!(
        endpoint = "arrow_od",
        profile_id = %profile_id,
        pair_count = request.pairs.len(),
        "request"
    );
    let with_geometry = request.returns.geometry != ReturnGeometry::None;
    Ok(move || {
        let result = engine.execute_od_with_mode(&request, engine_mode)?;
        let batch = od_batch(&result, with_geometry)?;
        let schema = tagged(&batch.schema(), &runtime, &profile_id);
        Ok((Arc::clone(&schema), retag(&schema, vec![batch])?))
    })
}

/// The service areas of `POST /v1/service-area` as a table of features.
pub(crate) fn prepare_service_area(
    state: &ApiState,
    payload: ProfiledRequest<ServiceAreaRequest>,
) -> Result<impl FnOnce() -> Result<Table> + Send + 'static, ApiError> {
    let runtime = state.runtime()?;
    let (engine, profile_id) = engine_of(&runtime, payload.profile_id.as_deref())?;
    let request = payload.request;
    if crate::traffic::router_for(&runtime, &profile_id, &request.temporal, EngineMode::Auto)?
        .is_some()
    {
        return Err(no_traffic_form("/v1/service-area"));
    }
    info!(
        endpoint = "arrow_service_area",
        profile_id = %profile_id,
        origins = request.origins.len(),
        thresholds = request.thresholds.len(),
        "request"
    );
    Ok(move || {
        let result = engine.execute_service_area(&request)?;
        let batch = service_area_batch(&result)?;
        let schema = tagged(&batch.schema(), &runtime, &profile_id);
        Ok((Arc::clone(&schema), retag(&schema, vec![batch])?))
    })
}

/// The accessibility analysis of `POST /v1/accessibility` as a table.
pub(crate) fn prepare_accessibility(
    state: &ApiState,
    payload: EngineModeRequest<AccessibilityRequest>,
) -> Result<impl FnOnce() -> Result<Table> + Send + 'static, ApiError> {
    let runtime = state.runtime()?;
    let (engine, profile_id) = engine_of(&runtime, payload.profile_id.as_deref())?;
    let (request, engine_mode) = (payload.request, payload.engine_mode);
    info!(
        endpoint = "arrow_accessibility",
        profile_id = %profile_id,
        origins = request.origins.points.len(),
        categories = request.categories.len(),
        "request"
    );
    Ok(move || {
        let result = engine.execute_accessibility_with_mode(&request, engine_mode)?;
        let batch = accessibility_batch(&result)?;
        let schema = tagged(&batch.schema(), &runtime, &profile_id);
        Ok((Arc::clone(&schema), retag(&schema, vec![batch])?))
    })
}

/// Points to snap with a profile, as a route from or to them would.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct SnapTableRequest {
    pub(crate) points: Vec<[f64; 2]>,
    #[serde(default = "default_snap_max_distance_m")]
    pub(crate) snap_max_distance_m: f64,
    #[serde(default)]
    pub(crate) direction: SnapDirection,
}

fn default_snap_max_distance_m() -> f64 {
    SnapOptions::default().max_distance_m
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SnapDirection {
    #[default]
    Origin,
    Destination,
}

pub(crate) fn prepare_snap(
    state: &ApiState,
    payload: ProfiledRequest<SnapTableRequest>,
) -> Result<impl FnOnce() -> Result<Table> + Send + 'static, ApiError> {
    let runtime = state.runtime()?;
    let (engine, profile_id) = engine_of(&runtime, payload.profile_id.as_deref())?;
    let request = payload.request;
    Ok(move || {
        let batch = snap_batch(
            &engine,
            &request.points,
            request.snap_max_distance_m,
            request.direction == SnapDirection::Origin,
        )?;
        let schema = tagged(&batch.schema(), &runtime, &profile_id);
        Ok((Arc::clone(&schema), retag(&schema, vec![batch])?))
    })
}

/// A route batch request from an HTTP body: the JSON envelope of
/// `POST /v1/route/barebones/batch`, or an Arrow table of pairs with the
/// options in the query string.
pub(crate) fn parse_routes_request(
    headers: &HeaderMap,
    query: &TableQuery,
    body: &[u8],
) -> Result<
    (
        Option<String>,
        EngineMode,
        BarebonesBatchRequest,
        RouteTableGeometry,
    ),
    ApiError,
> {
    let geometry = query
        .geometry
        .as_deref()
        .map(RouteTableGeometry::parse)
        .transpose()
        .map_err(crate::h3::bad_request)?;
    if is_arrow_body(headers) {
        let (_, batches) = decode_ipc_stream(body).map_err(crate::h3::bad_request)?;
        let mut pairs = Vec::with_capacity(batches.iter().map(RecordBatch::num_rows).sum());
        for batch in &batches {
            append_pairs(batch, &mut pairs).map_err(crate::h3::bad_request)?;
        }
        return Ok((
            query.profile_id.clone(),
            query.engine_mode.unwrap_or_default(),
            BarebonesBatchRequest {
                pairs,
                snap_max_distance_m: query
                    .snap_max_distance_m
                    .unwrap_or_else(default_snap_max_distance_m),
                geometry: BarebonesGeometry::None,
            },
            geometry.unwrap_or_default(),
        ));
    }
    let payload: EngineModeRequest<BarebonesBatchRequest> = parse_json(body)?;
    let geometry = geometry.unwrap_or(RouteTableGeometry::of(payload.request.geometry));
    Ok((
        payload.profile_id,
        payload.engine_mode,
        payload.request,
        geometry,
    ))
}

fn content_type(format: TableFormat) -> &'static str {
    match format {
        TableFormat::Arrow => ARROW_STREAM_MIME,
        TableFormat::Parquet => PARQUET_MIME,
        TableFormat::Csv => CSV_MIME,
    }
}

/// Bytes of a whole table in `format`.
pub(crate) fn encode_table(
    format: TableFormat,
    schema: &SchemaRef,
    batches: &[RecordBatch],
) -> Result<Vec<u8>> {
    match format {
        TableFormat::Arrow => encode_ipc_stream(schema, batches),
        TableFormat::Parquet => {
            let mut bytes = Vec::new();
            write_parquet(&mut bytes, schema, batches)?;
            Ok(bytes)
        }
        TableFormat::Csv => {
            let mut bytes = Vec::new();
            write_csv(&mut bytes, batches)?;
            Ok(bytes)
        }
    }
}

fn bytes_response(format: TableFormat, bytes: Vec<u8>) -> Response {
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, content_type(format))],
        bytes,
    )
        .into_response()
}

/// Runs a prepared table job on the routing worker pool and answers with the
/// whole table.
async fn table_response(
    state: &ApiState,
    endpoint: &'static str,
    format: TableFormat,
    job: impl FnOnce() -> Result<Table> + Send + 'static,
) -> Result<Response, ApiError> {
    let bytes = run_analysis(state, endpoint, None, move || {
        let (schema, batches) = job()?;
        encode_table(format, &schema, &batches)
    })
    .await?;
    Ok(bytes_response(format, bytes))
}

/// Answers with an Arrow IPC stream whose record batches come from `next`,
/// which runs on a blocking thread holding one routing worker permit.
///
/// The first batch is computed before the response starts, so a request
/// that fails at once gets an error status. A later failure aborts the
/// connection: the stream then ends without its end marker and Arrow
/// readers report it as truncated.
async fn stream_response(
    state: &ApiState,
    endpoint: &'static str,
    schema: SchemaRef,
    mut next: impl FnMut() -> Option<Result<RecordBatch>> + Send + 'static,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    let permit = runtime
        .routing_workers
        .clone()
        .acquire_owned()
        .await
        .map_err(|error| ApiError::internal(format!("routing worker pool closed: {error}")))?;
    // One block waits in the channel while the next is computed; a reader
    // that falls behind blocks the producer in `blocking_send`.
    let (sender, mut receiver) = mpsc::channel::<Result<Vec<u8>>>(1);
    tokio::task::spawn_blocking(crate::progress::in_scope(move || {
        let _permit = permit;
        let mut encoder = match IpcStreamEncoder::new(&schema) {
            Ok(encoder) => encoder,
            Err(error) => {
                let _ = sender.blocking_send(Err(error));
                return;
            }
        };
        let mut pending = encoder.start();
        loop {
            match next() {
                Some(Ok(batch)) => match encoder.batch(&batch) {
                    Ok(bytes) => pending.extend_from_slice(&bytes),
                    Err(error) => {
                        let _ = sender.blocking_send(Err(error));
                        return;
                    }
                },
                Some(Err(error)) => {
                    let _ = sender.blocking_send(Err(error));
                    return;
                }
                None => break,
            }
            if sender
                .blocking_send(Ok(std::mem::take(&mut pending)))
                .is_err()
            {
                // The reader went away: stop before the next block.
                info!(endpoint, "stream cancelled by the client");
                return;
            }
        }
        match encoder.finish() {
            Ok(bytes) => pending.extend_from_slice(&bytes),
            Err(error) => {
                let _ = sender.blocking_send(Err(error));
                return;
            }
        }
        let _ = sender.blocking_send(Ok(pending));
    }));
    let first = match receiver.recv().await {
        Some(Ok(bytes)) => bytes,
        Some(Err(error)) => {
            warn!(endpoint, %error, "request failed");
            return Err(ApiError::from_execution_error(error));
        }
        None => return Err(ApiError::internal("table producer stopped")),
    };
    let rest = stream::unfold(receiver, move |mut receiver| async move {
        let item = receiver.recv().await?;
        let item = item.map(Bytes::from).map_err(|error| {
            warn!(endpoint, %error, "stream failed after it started");
            std::io::Error::other(format!("{error:#}"))
        });
        Some((item, receiver))
    });
    let body = stream::once(std::future::ready(Ok::<_, std::io::Error>(Bytes::from(
        first,
    ))));
    Ok((
        StatusCode::OK,
        [(header::CONTENT_TYPE, ARROW_STREAM_MIME)],
        Body::from_stream(futures_util::StreamExt::chain(body, rest)),
    )
        .into_response())
}

pub(crate) async fn arrow_matrix_handler(
    State(state): State<ApiState>,
    Query(query): Query<TableQuery>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let format = query.format()?;
    let layout = query.matrix_layout(format)?;
    let payload: ProfiledRequest<MatrixTableRequest> = parse_json(&body)?;
    let (mut plan, dense, long) = prepare_matrix(
        &state,
        payload.profile_id.as_deref(),
        payload.request,
        query.block_size,
    )?;
    let schema = match layout {
        MatrixLayout::Dense => dense,
        MatrixLayout::Long => long,
    };
    let block_schema = Arc::clone(&schema);
    let mut next = move || {
        plan.next_block().map(|block| {
            let block = block?;
            match layout {
                MatrixLayout::Dense => block.into_batch(&block_schema),
                MatrixLayout::Long => block.long_batch(&block_schema),
            }
        })
    };
    if format == TableFormat::Arrow {
        return stream_response(&state, "arrow_matrix", schema, next).await;
    }
    table_response(&state, "arrow_matrix", format, move || {
        let mut batches = Vec::new();
        while let Some(batch) = next() {
            batches.push(batch?);
        }
        Ok((schema, batches))
    })
    .await
}

pub(crate) async fn arrow_routes_handler(
    State(state): State<ApiState>,
    Query(query): Query<TableQuery>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let format = query.format()?;
    let (profile_id, engine_mode, request, geometry) =
        parse_routes_request(&headers, &query, &body)?;
    drop(body);
    let (mut plan, schema) = prepare_routes(
        &state,
        profile_id.as_deref(),
        engine_mode,
        request,
        geometry,
        query.block_size,
    )?;
    let block_schema = Arc::clone(&schema);
    let mut next = move || {
        plan.next_batch()
            .map(|batch| Ok(batch?.with_schema(Arc::clone(&block_schema))?))
    };
    if format == TableFormat::Arrow {
        return stream_response(&state, "arrow_routes", schema, next).await;
    }
    table_response(&state, "arrow_routes", format, move || {
        let mut batches = Vec::new();
        while let Some(batch) = next() {
            batches.push(batch?);
        }
        Ok((schema, batches))
    })
    .await
}

pub(crate) async fn arrow_od_handler(
    State(state): State<ApiState>,
    Query(query): Query<TableQuery>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let format = query.format()?;
    let job = prepare_od(&state, parse_json(&body)?)?;
    table_response(&state, "arrow_od", format, job).await
}

pub(crate) async fn arrow_service_area_handler(
    State(state): State<ApiState>,
    Query(query): Query<TableQuery>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let format = query.format()?;
    let job = prepare_service_area(&state, parse_json(&body)?)?;
    table_response(&state, "arrow_service_area", format, job).await
}

pub(crate) async fn arrow_accessibility_handler(
    State(state): State<ApiState>,
    Query(query): Query<TableQuery>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let format = query.format()?;
    let job = prepare_accessibility(&state, parse_json(&body)?)?;
    table_response(&state, "arrow_accessibility", format, job).await
}

pub(crate) async fn arrow_snap_handler(
    State(state): State<ApiState>,
    Query(query): Query<TableQuery>,
    body: Bytes,
) -> Result<Response, ApiError> {
    let format = query.format()?;
    let job = prepare_snap(&state, parse_json(&body)?)?;
    table_response(&state, "arrow_snap", format, job).await
}

#[cfg(test)]
pub(crate) mod tests;
