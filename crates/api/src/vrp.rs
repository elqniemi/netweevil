//! `POST /v1/vrp`: plan vehicle routes over the loaded street profiles.
//!
//! The work is `netweevil_fleetplan`; this module resolves its inputs
//! from the loaded workspace (engines, traffic, stored layers), runs it
//! on a routing worker or as a tracked job, and writes the plan in the
//! format the request asks for.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, anyhow};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use netweevil_fleetplan::vrp::io::vroom::{VroomInput, looks_like_vroom};
use netweevil_fleetplan::vrp::{Progress, SolveOptions};
use netweevil_fleetplan::{
    OutputFormat, OutputOptions, PlanHost, Rendered, StreetEngine, VroomRun, VrpOutcome, VrpRequest,
};
use netweevil_h3::{CellLayer, CellLayerSummary, validate_layer_id};
use serde::Deserialize;
use serde_json::Value;
use time::OffsetDateTime;
use tracing::info;

use crate::error::ApiError;
use crate::jobs::spawn_job;
use crate::state::{ApiState, ServiceRuntime, execute_on_routing_worker};

/// The members of the request body next to the problem.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope {
    /// A NetWeevil request.
    #[serde(default)]
    request: Option<VrpRequest>,
    /// A VROOM problem, instead of `request`.
    #[serde(default)]
    vroom: Option<VroomInput>,
    /// Search controls of a VROOM problem.
    #[serde(default)]
    options: Option<SolveOptions>,
    /// Output options of a VROOM problem.
    #[serde(default)]
    output: Option<OutputOptions>,
    /// Departure time of a VROOM problem.
    #[serde(default)]
    departure_time: Option<String>,
    /// Snap distance of a VROOM problem.
    #[serde(default)]
    snap_max_distance_m: Option<f64>,
    /// Store the plan as this cell layer. Needs jobs from a cell layer.
    #[serde(default)]
    store_layer: Option<String>,
    /// Overwrite `store_layer` when it exists.
    #[serde(default)]
    replace_layer: bool,
    /// Run as a tracked job and return its id at once.
    #[serde(default, rename = "async")]
    run_async: bool,
    /// Further formats of the same plan, added to a JSON response as
    /// `exports.<format>`: `vroom`, `geojson`, `csv` or `sol`.
    #[serde(default)]
    exports: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
pub(crate) struct VrpQuery {
    /// `json`, `vroom`, `geojson`, `csv` or `sol`.
    pub(crate) format: Option<String>,
}

enum Problem {
    Native(Box<VrpRequest>),
    Vroom(Box<VroomInput>, VroomRun),
}

/// The loaded workspace as the planner's source of engines and layers.
struct RuntimeHost {
    runtime: Arc<ServiceRuntime>,
    layers_dir: PathBuf,
}

impl PlanHost for RuntimeHost {
    fn street_engine(
        &self,
        profile_id: Option<&str>,
        at: Option<OffsetDateTime>,
    ) -> anyhow::Result<StreetEngine> {
        let profile_id = profile_id.unwrap_or(&self.runtime.default_profile_id);
        let profile = self
            .runtime
            .profiles
            .get(profile_id)
            .ok_or_else(|| anyhow!("unknown profile_id '{profile_id}'"))?;
        let router = self
            .runtime
            .traffic
            .as_ref()
            .and_then(|traffic| traffic.service.router(profile_id));
        if let (Some(at), Some(router)) = (at, router) {
            let (engine, selection) = router
                .engine_at(at, true)
                .with_context(|| format!("traffic of profile '{profile_id}'"))?;
            let traffic = match (&selection.traffic_id, selection.live_entries_applied) {
                (Some(traffic_id), 0) => traffic_id.clone(),
                (Some(traffic_id), _) => format!("{traffic_id}+live"),
                (None, 0) => return Ok(plain(profile_id, &profile.engine)),
                (None, _) => "live".to_string(),
            };
            return Ok(StreetEngine {
                profile_id: profile_id.to_string(),
                engine,
                traffic: Some(traffic),
            });
        }
        Ok(plain(profile_id, &profile.engine))
    }

    fn cell_layer(&self, layer_id: &str) -> anyhow::Result<CellLayer> {
        validate_layer_id(layer_id)?;
        if !CellLayer::path(&self.layers_dir, layer_id).exists() {
            anyhow::bail!("no cell layer '{layer_id}'");
        }
        CellLayer::load(&self.layers_dir, layer_id)
    }
}

fn plain(profile_id: &str, engine: &Arc<netweevil_query::PreparedRoutingEngine>) -> StreetEngine {
    StreetEngine {
        profile_id: profile_id.to_string(),
        engine: Arc::clone(engine),
        traffic: None,
    }
}

struct Execution {
    host: RuntimeHost,
    problem: Problem,
    store_layer: Option<String>,
    replace_layer: bool,
}

impl Execution {
    fn run(
        &self,
        on_progress: &mut dyn FnMut(&Progress) -> bool,
    ) -> anyhow::Result<(VrpOutcome, Option<CellLayerSummary>)> {
        let outcome = match &self.problem {
            Problem::Native(request) => netweevil_fleetplan::run(&self.host, request, on_progress)?,
            Problem::Vroom(input, run) => {
                netweevil_fleetplan::run_vroom(&self.host, input, run, on_progress)?
            }
        };
        let stored = match &self.store_layer {
            Some(layer_id) => {
                let layer = outcome.cell_layer(layer_id)?;
                let dir = &self.host.layers_dir;
                if CellLayer::path(dir, layer_id).exists() && !self.replace_layer {
                    anyhow::bail!("cell layer '{layer_id}' exists; set replace_layer");
                }
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("creating {}", dir.display()))?;
                layer
                    .save(dir)
                    .with_context(|| format!("storing cell layer '{layer_id}'"))?;
                Some(layer.summary())
            }
            None => None,
        };
        Ok((outcome, stored))
    }

    fn time_limit_s(&self) -> Option<f64> {
        match &self.problem {
            Problem::Native(request) => request.options.time_limit_s,
            Problem::Vroom(_, run) => run.options.time_limit_s,
        }
    }

    fn label(&self) -> String {
        match &self.problem {
            Problem::Native(request) => format!(
                "Vehicle routing '{}'",
                request.analysis_id.as_deref().unwrap_or("unnamed")
            ),
            Problem::Vroom(input, _) => format!(
                "Vehicle routing (VROOM, {} jobs)",
                input.jobs.len() + input.shipments.len()
            ),
        }
    }
}

/// The plan in `format`, as the JSON value a job stores. Text formats
/// are wrapped: `{"format", "content_type", "text"}`.
fn shape(
    outcome: &VrpOutcome,
    format: OutputFormat,
    dataset_id: &str,
    stored_layer: Option<CellLayerSummary>,
    exports: &[OutputFormat],
) -> anyhow::Result<Value> {
    let stored = stored_layer.map(serde_json::to_value).transpose()?;
    Ok(match (format, outcome.render(format)?) {
        (OutputFormat::Json, Rendered::Json(result)) => {
            let mut value = serde_json::json!({"dataset_id": dataset_id, "result": result});
            if let Some(stored) = stored {
                value["stored_layer"] = stored;
            }
            if !exports.is_empty() {
                let mut members = serde_json::Map::new();
                for export in exports {
                    let content = match outcome.render(*export)? {
                        Rendered::Json(value) => value,
                        Rendered::Text(text) => Value::String(text),
                    };
                    members.insert(export.name().to_string(), content);
                }
                value["exports"] = Value::Object(members);
            }
            value
        }
        (OutputFormat::Geojson, Rendered::Json(mut collection)) => {
            collection["dataset_id"] = Value::String(dataset_id.to_string());
            if let Some(stored) = stored {
                collection["stored_layer"] = stored;
            }
            collection
        }
        // A VROOM solution is returned as VROOM writes it.
        (_, Rendered::Json(value)) => value,
        (_, Rendered::Text(text)) => serde_json::json!({
            "format": format.name(),
            "content_type": format.content_type(),
            "text": text,
        }),
    })
}

fn respond(format: OutputFormat, value: Value) -> Result<Response, ApiError> {
    let content_type = HeaderValue::from_static(format.content_type());
    let body = match format {
        OutputFormat::Csv | OutputFormat::Sol => value["text"]
            .as_str()
            .unwrap_or_default()
            .to_string()
            .into_bytes(),
        _ => serde_json::to_vec(&value)
            .map_err(|error| ApiError::internal(format!("serializing the plan: {error}")))?,
    };
    Ok(([(header::CONTENT_TYPE, content_type)], body).into_response())
}

/// `POST /v1/vrp`
pub(crate) async fn vrp_handler(
    State(state): State<ApiState>,
    Query(query): Query<VrpQuery>,
    Json(body): Json<Value>,
) -> Result<Response, ApiError> {
    let runtime = state.runtime()?;
    // A body that is a VROOM problem itself is taken as one, and
    // answered as VROOM answers unless `format` says otherwise.
    let bare_vroom = looks_like_vroom(&body);
    let envelope: Envelope = if bare_vroom {
        let geometry = body
            .pointer("/options/g")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let input: VroomInput = serde_json::from_value(body)
            .map_err(|error| ApiError::bad_request(format!("VROOM problem: {error}")))?;
        Envelope {
            request: None,
            vroom: Some(input),
            options: None,
            output: Some(OutputOptions {
                geometry,
                ..OutputOptions::default()
            }),
            departure_time: None,
            snap_max_distance_m: None,
            store_layer: None,
            replace_layer: false,
            run_async: false,
            exports: Vec::new(),
        }
    } else {
        serde_json::from_value(body)
            .map_err(|error| ApiError::bad_request(format!("request body: {error}")))?
    };
    let format = match query.format.as_deref() {
        Some(name) => OutputFormat::parse(name).ok_or_else(|| {
            ApiError::bad_request(format!(
                "unknown format '{name}': use json, vroom, geojson, csv or sol"
            ))
        })?,
        None if bare_vroom => OutputFormat::Vroom,
        None => OutputFormat::Json,
    };
    if let Some(layer_id) = &envelope.store_layer {
        validate_layer_id(layer_id).map_err(crate::h3::bad_request)?;
    }
    if !envelope.exports.is_empty() && format != OutputFormat::Json {
        return Err(ApiError::bad_request(
            "exports adds formats to the JSON response; leave format out or use format=json",
        ));
    }
    let exports = envelope
        .exports
        .iter()
        .map(|name| {
            OutputFormat::parse(name)
                .filter(|export| *export != OutputFormat::Json)
                .ok_or_else(|| {
                    ApiError::bad_request(format!(
                        "unknown export '{name}': use vroom, geojson, csv or sol"
                    ))
                })
        })
        .collect::<Result<Vec<_>, _>>()?;
    let problem = match (envelope.request, envelope.vroom) {
        (Some(mut request), None) => {
            if envelope.options.is_some()
                || envelope.output.is_some()
                || envelope.departure_time.is_some()
                || envelope.snap_max_distance_m.is_some()
            {
                return Err(ApiError::bad_request(
                    "options, output, departure_time and snap_max_distance_m belong inside \
                     `request`; at the top level they apply to a `vroom` problem",
                ));
            }
            for model in request.cost_models_mut() {
                crate::cost_model::inline_cost_model(&state, Some(model))?;
            }
            Problem::Native(Box::new(request))
        }
        (None, Some(input)) => Problem::Vroom(
            Box::new(input),
            VroomRun {
                options: envelope.options.unwrap_or_default(),
                output: envelope.output.unwrap_or_default(),
                departure_time: envelope.departure_time,
                snap_max_distance_m: envelope.snap_max_distance_m,
            },
        ),
        _ => {
            return Err(ApiError::bad_request(
                "give one of `request` (a NetWeevil problem) and `vroom` (a VROOM problem)",
            ));
        }
    };
    info!(
        endpoint = "vrp",
        input = if matches!(problem, Problem::Vroom(..)) {
            "vroom"
        } else {
            "netweevil"
        },
        run_async = envelope.run_async,
        format = format.name(),
        "request"
    );
    let dataset_id = runtime.dataset_manifest.dataset_id.0.clone();
    let execution = Execution {
        host: RuntimeHost {
            runtime: Arc::clone(&runtime),
            layers_dir: state.workspace.paths.cell_layers_dir.clone(),
        },
        problem,
        store_layer: envelope.store_layer,
        replace_layer: envelope.replace_layer,
    };
    if envelope.run_async {
        let label = execution.label();
        let limit = execution.time_limit_s();
        let job_id = spawn_job(Arc::clone(&state.workspace), "vrp", &label, move |job| {
            job.progress("Matrices", "Building travel matrices", None);
            let limit = limit.filter(|limit| *limit > 0.0);
            let share = |elapsed_s: f64| limit.map(|limit| (elapsed_s / limit * 100.0).min(99.0));
            // The search reports after each round, and a round can take
            // seconds. With a time limit the share of the time that has
            // passed is known between the reports, so a ticker keeps it
            // current.
            let search = std::sync::Mutex::new(None::<(std::time::Instant, String)>);
            let finished = std::sync::atomic::AtomicBool::new(false);
            let (outcome, stored) = std::thread::scope(|scope| {
                if limit.is_some() {
                    scope.spawn(|| {
                        while !finished.load(std::sync::atomic::Ordering::Relaxed) {
                            std::thread::sleep(std::time::Duration::from_millis(200));
                            let search = search.lock().unwrap_or_else(|error| error.into_inner());
                            if let Some((started, message)) = search.as_ref()
                                && !finished.load(std::sync::atomic::Ordering::Relaxed)
                            {
                                job.progress(
                                    "Solve",
                                    message,
                                    share(started.elapsed().as_secs_f64()),
                                );
                            }
                        }
                    });
                }
                let result = execution.run(&mut |progress| {
                    let message = match progress.best_cost {
                        Some(cost) => {
                            format!("{} iterations, best cost {cost:.1}", progress.iterations)
                        }
                        None => format!("{} iterations, no complete plan yet", progress.iterations),
                    };
                    job.progress("Solve", &message, share(progress.elapsed_s));
                    let mut search = search.lock().unwrap_or_else(|error| error.into_inner());
                    let started = search.as_ref().map_or_else(
                        || {
                            std::time::Instant::now()
                                - std::time::Duration::from_secs_f64(progress.elapsed_s.max(0.0))
                        },
                        |(started, _)| *started,
                    );
                    *search = Some((started, message));
                    true
                });
                finished.store(true, std::sync::atomic::Ordering::Relaxed);
                result
            })?;
            shape(&outcome, format, &dataset_id, stored, &exports)
        });
        return Ok(Json(crate::workspace::JobStarted { job_id }).into_response());
    }
    let value = execute_on_routing_worker(runtime.as_ref(), move || {
        let (outcome, stored) = execution.run(&mut |_| true)?;
        shape(&outcome, format, &dataset_id, stored, &exports)
    })
    .await
    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    respond(format, value)
}

#[cfg(test)]
mod tests;
