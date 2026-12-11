//! `POST /v1/location-allocation`: choose facility sites for a demand
//! surface over the loaded street profiles and transit feeds.
//!
//! The work is `netweevil_siting::run`; this module resolves its inputs
//! from the loaded workspace, runs it on a routing worker or as a tracked
//! job, and shapes the response.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, anyhow};
use axum::Json;
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use netweevil_h3::{CellLayer, CellLayerSummary, validate_layer_id};
use netweevil_siting::{
    FeatureTable, SitingHost, SitingOutcome, SitingRequest, SitingResult, StopNetwork,
    StreetEngine, Table, TravelMode,
};
use netweevil_transit::{TransitModeOptions, TransitNamedCredit};
use netweevil_transit_network::{FeedSelection, is_catalog_reference};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::info;

use crate::error::ApiError;
use crate::geojson::geojson_response;
use crate::jobs::spawn_job;
use crate::state::{ApiState, ServiceRuntime, execute_on_routing_worker};
use crate::transit_feeds::{RequestFeeds, request_feeds};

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
    /// Tables of the same solution, added to a JSON response as
    /// `exports[]`.
    #[serde(default)]
    exports: Vec<ExportRequest>,
}

/// One further rendering of the solution: what the query parameters
/// `format`, `table`, `scenario` and `max_lines` select.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ExportRequest {
    /// `geojson` or `csv`.
    format: String,
    #[serde(default)]
    table: Option<String>,
    #[serde(default)]
    scenario: Option<String>,
    #[serde(default)]
    max_lines: Option<usize>,
}

/// An [`ExportRequest`] with its names checked.
#[derive(Debug, Clone)]
struct Export {
    csv: bool,
    table: Option<Table>,
    scenario: Option<String>,
    max_lines: usize,
}

impl Export {
    fn of(request: &ExportRequest) -> Result<Self, ApiError> {
        let csv = if request.format.eq_ignore_ascii_case("csv") {
            true
        } else if request.format.eq_ignore_ascii_case("geojson") {
            false
        } else {
            return Err(ApiError::bad_request(format!(
                "unknown export format '{}': use geojson or csv",
                request.format
            )));
        };
        let table = request
            .table
            .as_deref()
            .map(Table::parse)
            .transpose()
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
        Ok(Self {
            csv,
            table,
            scenario: request.scenario.clone(),
            max_lines: request.max_lines.unwrap_or(DEFAULT_GEOJSON_LINES),
        })
    }

    /// `{format, table?, scenario?, content}`: `content` is a GeoJSON
    /// collection or the CSV text.
    fn render(&self, outcome: &SitingOutcome) -> anyhow::Result<Value> {
        let scenario = self.scenario.as_deref();
        let content = match (self.csv, self.table) {
            (true, None | Some(Table::Allocation)) => {
                Value::String(outcome.allocation_csv(scenario)?)
            }
            (true, Some(table)) => Value::String(outcome.feature_table(table, scenario)?.to_csv()),
            (false, None) => outcome.geojson(scenario, self.max_lines)?,
            (false, Some(table)) => {
                let mut table = outcome.feature_table(table, scenario)?;
                limit_lines(&mut table, self.max_lines);
                table.to_geojson()
            }
        };
        let mut export = serde_json::json!({
            "format": if self.csv { "csv" } else { "geojson" },
            "content": content,
        });
        if let Some(table) = self.table {
            export["table"] = Value::String(table.name().to_string());
        }
        if let Some(scenario) = scenario {
            export["scenario"] = Value::String(scenario.to_string());
        }
        Ok(export)
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct LocationAllocationQuery {
    format: Option<String>,
    /// Scenario of the GeoJSON response and the stored layer; the base
    /// problem when absent.
    scenario: Option<String>,
    /// Most allocation lines of a GeoJSON response.
    max_lines: Option<usize>,
    /// One table of the solution instead of the whole result: `sites`,
    /// `allocation`, `demand` or `candidates`, as GeoJSON or CSV.
    table: Option<String>,
}

/// What the response body holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shape {
    Json,
    /// Chosen sites and allocation lines in one collection.
    GeoJson,
    GeoJsonTable(Table),
    Csv(Table),
}

impl Shape {
    fn of(query: &LocationAllocationQuery) -> Result<Self, ApiError> {
        let table = query
            .table
            .as_deref()
            .map(Table::parse)
            .transpose()
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
        let format = query.format.as_deref().unwrap_or("json");
        if format.eq_ignore_ascii_case("geojson") {
            Ok(table.map_or(Self::GeoJson, Self::GeoJsonTable))
        } else if format.eq_ignore_ascii_case("csv") {
            Ok(Self::Csv(table.unwrap_or(Table::Allocation)))
        } else if table.is_some() {
            Err(ApiError::bad_request(
                "table needs format=geojson or format=csv",
            ))
        } else {
            Ok(Self::Json)
        }
    }
}

/// The heaviest `max_lines` lines of an allocation table.
fn limit_lines(table: &mut FeatureTable, max_lines: usize) {
    if table.name != Table::Allocation.name() || table.rows.len() <= max_lines {
        return;
    }
    let weight = table
        .columns
        .iter()
        .position(|(name, _)| *name == "weight")
        .expect("allocation tables have a weight");
    let of = |row: &(_, Vec<Value>)| row.1[weight].as_f64().unwrap_or(0.0);
    table
        .rows
        .sort_by(|left, right| of(right).total_cmp(&of(left)));
    table.rows.truncate(max_lines);
}

#[derive(Debug, Serialize)]
pub(crate) struct LocationAllocationResponse {
    dataset_id: String,
    result: SitingResult,
    /// Licence and attribution of the transit feeds that came from the feed
    /// catalogue.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    credits: Vec<TransitNamedCredit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stored_layer: Option<CellLayerSummary>,
}

/// The loaded workspace as the solver's source of engines and layers.
struct RuntimeHost {
    state: ApiState,
    runtime: Arc<ServiceRuntime>,
    layers_dir: PathBuf,
    /// Of the feeds that the modes used.
    credits: Mutex<Vec<TransitNamedCredit>>,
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

    fn stop_network(
        &self,
        feeds: &FeedSelection,
        modes: &TransitModeOptions,
    ) -> anyhow::Result<Arc<dyn StopNetwork>> {
        if let Some(feed_id) = &feeds.feed_id
            && !is_catalog_reference(feed_id)
            && self.runtime.transit_feed(feed_id).is_none()
        {
            anyhow::bail!("transit feed '{feed_id}' is not loaded");
        }
        let mut feeds = request_feeds(&self.state, &self.runtime, feeds)
            .map_err(|error| anyhow!("{}", error.into_parts().1))?;
        let credits = match &mut feeds {
            RequestFeeds::One(feed) => feed.manifest.named_credit().into_iter().collect(),
            RequestFeeds::Network(feeds) => feeds.take_credits(),
        };
        let mut known = self.credits.lock().unwrap_or_else(|e| e.into_inner());
        for credit in credits {
            if !known.contains(&credit) {
                known.push(credit);
            }
        }
        drop(known);
        Ok(match feeds {
            RequestFeeds::One(feed) => feed
                .router
                .connections("location-allocation with a transit mode")
                .cloned()?,
            RequestFeeds::Network(feeds) => Arc::new(feeds.view(modes)?.0),
        })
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
    fn run(&self) -> anyhow::Result<Solved> {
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
        let credits = self.host.credits.lock();
        Ok(Solved {
            outcome,
            stored,
            credits: credits.unwrap_or_else(|e| e.into_inner()).clone(),
        })
    }
}

struct Solved {
    outcome: SitingOutcome,
    stored: Option<CellLayerSummary>,
    credits: Vec<TransitNamedCredit>,
}

/// A catalogue feed that is not loaded gives its own answer, with the
/// request that gets the feed.
fn check_catalog_feeds(
    state: &ApiState,
    runtime: &ServiceRuntime,
    request: &SitingRequest,
) -> Result<(), ApiError> {
    for mode in &request.modes {
        let TravelMode::Transit {
            feed_id, feed_ids, ..
        } = mode
        else {
            continue;
        };
        let names = feed_id.iter().chain(feed_ids);
        if names.into_iter().any(|name| is_catalog_reference(name)) {
            let selection = FeedSelection {
                feed_id: feed_id.clone(),
                feed_ids: feed_ids.clone(),
                ..FeedSelection::default()
            };
            request_feeds(state, runtime, &selection)?;
        }
    }
    Ok(())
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
    let shape = Shape::of(&query)?;
    if !payload.exports.is_empty() && shape != Shape::Json {
        return Err(ApiError::bad_request(
            "exports adds tables to the JSON response; leave format out",
        ));
    }
    let exports = payload
        .exports
        .iter()
        .map(Export::of)
        .collect::<Result<Vec<_>, _>>()?;
    if payload.run_async && matches!(shape, Shape::Csv(_)) {
        return Err(ApiError::bad_request(
            "format=csv is not available with async; use format=geojson or JSON",
        ));
    }
    info!(
        endpoint = "location-allocation",
        modes = request.modes.len(),
        scenarios = request.scenarios.len(),
        run_async = payload.run_async,
        format = query.format.as_deref().unwrap_or("json"),
        "request"
    );
    check_catalog_feeds(&state, &runtime, &request)?;
    let dataset_id = runtime.dataset_manifest.dataset_id.0.clone();
    let execution = Execution {
        host: RuntimeHost {
            state: state.clone(),
            runtime: Arc::clone(&runtime),
            layers_dir: state.workspace.paths.cell_layers_dir.clone(),
            credits: Mutex::default(),
        },
        request,
        store_layer: payload.store_layer,
        replace_layer: payload.replace_layer,
        scenario: query.scenario.clone(),
    };
    let max_lines = query.max_lines.unwrap_or(DEFAULT_GEOJSON_LINES);
    let scenario = query.scenario.clone();
    let json_body = move |solved: Solved| -> anyhow::Result<Value> {
        let Solved {
            outcome,
            stored: stored_layer,
            credits,
        } = solved;
        let mut collection = match shape {
            Shape::Json | Shape::Csv(_) => {
                let rendered = exports
                    .iter()
                    .map(|export| export.render(&outcome))
                    .collect::<anyhow::Result<Vec<_>>>()?;
                let mut value = serde_json::to_value(LocationAllocationResponse {
                    dataset_id,
                    result: outcome.result,
                    credits,
                    stored_layer,
                })?;
                if !rendered.is_empty() {
                    value["exports"] = Value::Array(rendered);
                }
                return Ok(value);
            }
            Shape::GeoJson => outcome.geojson(scenario.as_deref(), max_lines)?,
            Shape::GeoJsonTable(table) => {
                let mut table = outcome.feature_table(table, scenario.as_deref())?;
                limit_lines(&mut table, max_lines);
                table.to_geojson()
            }
        };
        collection["dataset_id"] = Value::String(dataset_id);
        if let Some(stored) = stored_layer {
            collection["stored_layer"] = serde_json::to_value(stored)?;
        }
        if !credits.is_empty() {
            collection["credits"] = serde_json::to_value(credits)?;
        }
        Ok(collection)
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
                json_body(execution.run()?)
            },
        );
        return Ok(Json(crate::workspace::JobStarted { job_id }).into_response());
    }
    let solved = execute_on_routing_worker(runtime.as_ref(), move || execution.run())
        .await
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let bad_request = |error: anyhow::Error| ApiError::bad_request(format!("{error:#}"));
    if let Shape::Csv(table) = shape {
        let scenario = query.scenario.as_deref();
        let outcome = &solved.outcome;
        let csv = match table {
            // One row per allocation entry, unserved demand included.
            Table::Allocation => outcome.allocation_csv(scenario),
            table => outcome
                .feature_table(table, scenario)
                .map(|table| table.to_csv()),
        }
        .map_err(bad_request)?;
        return Ok((
            [(
                axum::http::header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static("text/csv; charset=utf-8"),
            )],
            csv,
        )
            .into_response());
    }
    let value = json_body(solved).map_err(bad_request)?;
    if shape == Shape::Json {
        Ok(Json(value).into_response())
    } else {
        geojson_response(value)
    }
}

#[cfg(test)]
mod tests;
