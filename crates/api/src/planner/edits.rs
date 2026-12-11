//! Edit logs over HTTP: one call for each action of a user of a map editor.
//! Every call answers with the new version, what the operations did and what
//! differs from the state before.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};

use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use netweevil_persist::manifest::now_rfc3339;
use netweevil_scenario::base::Base;
use netweevil_scenario::edits::dataset::{ApplyOptions, EditedDataset, apply_to_dataset};
use netweevil_scenario::edits::diff::{StateDifference, difference};
use netweevil_scenario::edits::log::{Authorship, EditLog, EditState, Step};
use netweevil_scenario::edits::{from_osm_changes, geojson, nearest};
use netweevil_scenario::{FileStore, ScenarioError, StreetState};
use serde::Deserialize;
use serde_json::{Value, json};

use super::network::with_context;
use super::store;
use crate::error::ApiError;
use crate::jobs::spawn_job;
use crate::state::{ApiState, ServiceRuntime};
use crate::workspace::{JobStarted, ensure_no_runtime_job, reload_if_loaded};

pub(super) fn routes() -> Router<ApiState> {
    Router::new()
        .route("/v1/planner/edits/{id}/changes", post(change))
        .route("/v1/planner/edits/{id}/undo", post(undo))
        .route("/v1/planner/edits/{id}/redo", post(redo))
        .route("/v1/planner/edits/{id}/goto", post(goto))
        .route("/v1/planner/edits/{id}/names", post(name))
        .route("/v1/planner/edits/{id}/history", get(history))
        .route("/v1/planner/edits/{id}/state", get(get_state))
        .route("/v1/planner/edits/{id}/compare", get(compare))
        .route("/v1/planner/edits/{id}/file", get(get_file).post(read_file))
        .route("/v1/planner/edits/{id}/snap", post(snap))
        .route("/v1/planner/edits/{id}/apply", post(apply))
}

/// Differences that an answer lists when the request gives no limit.
const DIFFERENCES: usize = 1000;

/// Members of every request that appends to a log.
#[derive(Deserialize, Default)]
struct Append {
    /// The version that the client saw; 0 for a new log. Another one is an
    /// error, so that two users do not overwrite each other.
    #[serde(default)]
    expected_version: Option<u32>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    comment: Option<String>,
    /// Check and answer, but store nothing.
    #[serde(default)]
    dry_run: bool,
    #[serde(default)]
    max_differences: Option<usize>,
}

impl Append {
    fn by(&self) -> Authorship {
        Authorship {
            author: self.author.clone(),
            comment: self.comment.clone(),
            created_at: now_rfc3339().ok(),
        }
    }
}

/// Networks of the edit states that an editor used last. A cursor that
/// snaps and the next change both start from one of them.
#[derive(Default)]
pub(crate) struct EditStates(Mutex<VecDeque<(String, Arc<StreetState>)>>);

impl EditStates {
    const KEPT: usize = 4;

    /// The network of a list of operations of the log `id`.
    fn evaluate(
        &self,
        dataset: &EditedDataset<'_>,
        id: &str,
        operations: &[Value],
    ) -> Result<Arc<StreetState>, ScenarioError> {
        let key = format!("{id} {}", json!(operations));
        let kept = || self.0.lock().unwrap_or_else(PoisonError::into_inner);
        {
            let mut kept = kept();
            if let Some(index) = kept.iter().position(|(known, _)| *known == key) {
                let found = kept.remove(index).expect("the index is in the list");
                let network = found.1.clone();
                kept.push_back(found);
                return Ok(network);
            }
        }
        let network = Arc::new(dataset.evaluate(operations, id)?);
        let mut kept = kept();
        if kept.len() == Self::KEPT {
            kept.pop_front();
        }
        kept.push_back((key, network.clone()));
        Ok(network)
    }
}

/// Runs `work` with the loaded dataset on a worker thread.
async fn with_dataset<T: Send + 'static>(
    state: &ApiState,
    work: impl FnOnce(&FileStore, &ServiceRuntime, &EditedDataset<'_>) -> Result<T, ApiError>
    + Send
    + 'static,
) -> Result<T, ApiError> {
    let (runtime, store) = (state.runtime()?, store(state));
    crate::rt::spawn_blocking(move || {
        with_context(&runtime, true, |context| {
            let dataset = EditedDataset {
                manifest: &runtime.dataset_manifest,
                topology: &runtime.topology,
                context,
            };
            work(&store, &runtime, &dataset)
        })
    })
    .await
    .map_err(|error| ApiError::internal(format!("the edit failed: {error}")))?
}

fn names<'a>(dataset: &EditedDataset<'a>) -> &'a [String] {
    dataset.context.names.unwrap_or_default()
}

/// Appends a step and describes what it did.
async fn append(
    state: &ApiState,
    id: String,
    step: Step,
    options: Append,
) -> Result<Json<Value>, ApiError> {
    let answer = with_dataset(state, move |store, runtime, dataset| {
        let log = EditLog { store, id: &id };
        let limit = options.max_differences.unwrap_or(DIFFERENCES);
        answer_step(&log, &runtime.edit_states, dataset, &step, &options, limit).map_err(Into::into)
    });
    Ok(Json(answer.await?))
}

fn answer_step(
    log: &EditLog<'_>,
    networks: &EditStates,
    dataset: &EditedDataset<'_>,
    step: &Step,
    options: &Append,
    limit: usize,
) -> Result<Value, ScenarioError> {
    let manifest = dataset.manifest;
    let bundle = manifest.topology_bundle.as_ref();
    let base = Base {
        dataset_id: &manifest.dataset_id.0,
        topology_id: bundle.map_or("", |bundle| bundle.bundle_id.0.as_str()),
        topology: dataset.topology,
        names: dataset.context.names,
        unknown_elements: None,
        transit: None,
    };
    // Names and notes change no street.
    let same = matches!(step, Step::Name { .. });
    let check = |own: usize, state: &EditState| -> Result<Value, ScenarioError> {
        if same {
            return Ok(json!({}));
        }
        let before = log.state(&log.latest()?)?;
        on_this_build(dataset, log, &before)?;
        let old = networks.evaluate(dataset, log.id, &before.operations)?;
        let new = networks.evaluate(dataset, log.id, &state.operations)?;
        let made = &new.operations[new.operations.len() - own..];
        Ok(json!({
            "operations": made,
            "difference": difference(&old, &new, names(dataset), limit),
        }))
    };
    let (version, action, entry, mut body) = if options.dry_run {
        let latest = log.latest()?;
        let next = log.next(&latest, step)?;
        let state = log.state(&next)?;
        let body = check(next.operations.len(), &state)?;
        (latest.info.version, next.action, next, body)
    } else {
        let (entry, body) = log.append(
            step,
            options.expected_version,
            &options.by(),
            Some(base),
            |entry, state| check(entry.operations.len(), state),
        )?;
        (entry.info.version, entry.action, entry, body)
    };
    let stored = entry.operations.iter();
    let ids = stored.map(|operation| operation["id"].clone());
    body["id"] = log.id.into();
    body["version"] = version.into();
    body["action"] = json!(action);
    body["stored"] = (!options.dry_run).into();
    body["operation_ids"] = ids.collect::<Vec<_>>().into();
    body["can_undo"] = (!entry.holds.is_empty() || !entry.operations.is_empty()).into();
    body["can_redo"] = (!entry.undone.is_empty()).into();
    Ok(body)
}

#[derive(Deserialize)]
struct ChangeRequest {
    operations: Vec<Value>,
    #[serde(flatten)]
    options: Append,
}

async fn change(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(request): Json<ChangeRequest>,
) -> Result<Json<Value>, ApiError> {
    append(&state, id, Step::Edit(request.operations), request.options).await
}

async fn undo(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(options): Json<Append>,
) -> Result<Json<Value>, ApiError> {
    append(&state, id, Step::Undo, options).await
}

async fn redo(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(options): Json<Append>,
) -> Result<Json<Value>, ApiError> {
    append(&state, id, Step::Redo, options).await
}

/// A state is the number of an entry or a name.
fn state_text(value: &Value) -> Result<String, ApiError> {
    match value {
        Value::String(name) => Ok(name.clone()),
        Value::Number(version) => Ok(version.to_string()),
        _ => Err(ApiError::bad_request(
            "'state' is a version or the name of a state",
        )),
    }
}

#[derive(Deserialize)]
struct GotoRequest {
    state: Value,
    #[serde(flatten)]
    options: Append,
}

async fn goto(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(request): Json<GotoRequest>,
) -> Result<Json<Value>, ApiError> {
    let step = Step::Goto(state_text(&request.state)?);
    append(&state, id, step, request.options).await
}

#[derive(Deserialize)]
struct NameRequest {
    name: String,
    /// The current state when absent.
    #[serde(default)]
    state: Option<Value>,
    #[serde(flatten)]
    options: Append,
}

async fn name(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(request): Json<NameRequest>,
) -> Result<Json<Value>, ApiError> {
    let step = Step::Name {
        name: request.name,
        state: request.state.as_ref().map(state_text).transpose()?,
    };
    append(&state, id, step, request.options).await
}

async fn history(
    State(state): State<ApiState>,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    let store = store(&state);
    let log = EditLog {
        store: &store,
        id: &id,
    };
    Ok(Json(log.history()?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StateQuery {
    #[serde(default)]
    state: Option<String>,
}

async fn get_state(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<StateQuery>,
) -> Result<Json<EditState>, ApiError> {
    let store = store(&state);
    let log = EditLog {
        store: &store,
        id: &id,
    };
    Ok(Json(log.state(&log.find(query.state.as_deref())?)?))
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DifferenceFormat {
    #[default]
    Json,
    Geojson,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CompareQuery {
    /// A version, a name or `base`, the dataset without edits.
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    format: DifferenceFormat,
    #[serde(default)]
    max_items: Option<usize>,
}

/// Refuses a state of a log whose ids belong to another build of the
/// dataset: on this one they can name other streets.
fn on_this_build(
    dataset: &EditedDataset<'_>,
    log: &EditLog<'_>,
    state: &EditState,
) -> Result<(), ScenarioError> {
    let present = dataset.manifest.topology_bundle.as_ref();
    let present = present.map_or("", |bundle| bundle.bundle_id.0.as_str());
    match state.topology.as_deref() {
        Some(made_on) if made_on != present && !state.operations.is_empty() => {
            Err(ScenarioError::Conflict(format!(
                "the edits '{}' were made on another build of dataset '{}'; move them to this \
                 one first (check with migrate)",
                log.id, dataset.manifest.dataset_id.0
            )))
        }
        _ => Ok(()),
    }
}

/// The network of a state of a log.
fn evaluated(
    log: &EditLog<'_>,
    networks: &EditStates,
    dataset: &EditedDataset<'_>,
    state: Option<&str>,
) -> Result<(EditState, Arc<StreetState>), ScenarioError> {
    let state = match state {
        Some("base") => EditState::default(),
        state => log.state(&log.find(state)?)?,
    };
    on_this_build(dataset, log, &state)?;
    let network = networks.evaluate(dataset, log.id, &state.operations)?;
    Ok((state, network))
}

async fn compare(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<CompareQuery>,
) -> Result<Response, ApiError> {
    let found: StateDifference = with_dataset(&state, move |store, runtime, dataset| {
        let log = EditLog { store, id: &id };
        let from = query.from.as_deref().unwrap_or("base");
        let (_, old) = evaluated(&log, &runtime.edit_states, dataset, Some(from))?;
        let (_, new) = evaluated(&log, &runtime.edit_states, dataset, query.to.as_deref())?;
        let limit = query.max_items.unwrap_or(DIFFERENCES);
        Ok(difference(&old, &new, names(dataset), limit))
    })
    .await?;
    Ok(match query.format {
        DifferenceFormat::Json => Json(found).into_response(),
        DifferenceFormat::Geojson => geojson_response(&found.to_geojson()),
    })
}

fn geojson_response(value: &Value) -> Response {
    let kind = [(header::CONTENT_TYPE, "application/geo+json")];
    (kind, value.to_string()).into_response()
}

#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(rename_all = "snake_case")]
enum FileFormat {
    OsmChange,
    Geojson,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct FileQuery {
    format: FileFormat,
    #[serde(default)]
    state: Option<String>,
}

/// What a change file leaves out, as a JSON list.
const NOT_EXPORTED_HEADER: &str = "x-netweevil-not-exported";

async fn get_file(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Query(query): Query<FileQuery>,
) -> Result<Response, ApiError> {
    with_dataset(&state, move |store, runtime, dataset| {
        let log = EditLog { store, id: &id };
        let (state, network) =
            evaluated(&log, &runtime.edit_states, dataset, query.state.as_deref())?;
        Ok(match query.format {
            FileFormat::Geojson => {
                geojson_response(&geojson::to_geojson(&network, &state.operations))
            }
            FileFormat::OsmChange => {
                let export = network.to_osm_changes(&dataset.source()?)?;
                let left_out = json!(export.not_exported).to_string();
                let left_out = header::HeaderValue::from_str(&left_out)
                    .unwrap_or_else(|_| header::HeaderValue::from_static("[]"));
                let mut response =
                    ([(header::CONTENT_TYPE, "application/xml")], export.to_xml()).into_response();
                let headers = response.headers_mut();
                headers.insert(NOT_EXPORTED_HEADER, left_out);
                response
            }
        })
    })
    .await
}

#[derive(Deserialize)]
struct ReadRequest {
    format: FileFormat,
    /// The text of a change file or of a GeoJSON file.
    #[serde(default)]
    text: Option<String>,
    /// GeoJSON as a value, in place of `text`.
    #[serde(default)]
    document: Option<Value>,
    #[serde(flatten)]
    options: Append,
}

async fn read_file(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(request): Json<ReadRequest>,
) -> Result<Json<Value>, ApiError> {
    let ReadRequest {
        format,
        text,
        document,
        options,
    } = request;
    let answer = with_dataset(&state, move |store, runtime, dataset| {
        let log = EditLog { store, id: &id };
        let mut notes = (Vec::new(), 0);
        let operations = match (format, text, document) {
            (FileFormat::OsmChange, Some(text), None) => {
                let objects = netweevil_ingest::network_edit::read_osm_change(&text)
                    .map_err(|error| ScenarioError::invalid(format!("{error:#}")))?;
                let prefix = format!("i{}.", log.latest()?.info.version + 1);
                let source = dataset.source()?;
                let found = from_osm_changes(&source, dataset.topology, &objects, &prefix)?;
                notes = (found.not_imported, found.ignored);
                found.operations
            }
            (FileFormat::Geojson, Some(text), None) => {
                let document = serde_json::from_str(&text)
                    .map_err(|error| ScenarioError::invalid(error.to_string()))?;
                geojson::from_geojson(&document)?
            }
            (FileFormat::Geojson, None, Some(document)) => geojson::from_geojson(&document)?,
            _ => {
                return Err(ApiError::bad_request(
                    "give 'text', or 'document' with the format geojson",
                ));
            }
        };
        if operations.is_empty() {
            let why = match notes.0.is_empty() {
                true => "the file changes no street".to_string(),
                false => format!("nothing was read: {}", notes.0.join("; ")),
            };
            return Err(ScenarioError::invalid(why).into());
        }
        let limit = options.max_differences.unwrap_or(DIFFERENCES);
        let step = Step::Import(operations);
        let mut body = answer_step(&log, &runtime.edit_states, dataset, &step, &options, limit)?;
        body["not_imported"] = notes.0.into();
        body["ignored"] = notes.1.into();
        Ok(body)
    });
    Ok(Json(answer.await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SnapRequest {
    lon: f64,
    lat: f64,
    #[serde(default = "snap_radius")]
    radius_m: f64,
    #[serde(default)]
    state: Option<Value>,
}

fn snap_radius() -> f64 {
    25.0
}

/// The nodes and streets near a position in a state of a log, for the
/// cursor of an editor. A log without entries gives the dataset.
async fn snap(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(request): Json<SnapRequest>,
) -> Result<Json<Value>, ApiError> {
    let found = with_dataset(&state, move |store, runtime, dataset| {
        let log = EditLog { store, id: &id };
        let wanted = request.state.as_ref().map(state_text).transpose()?;
        let state = match wanted {
            Some(wanted) => log.state(&log.find(Some(&wanted))?)?,
            None => log.state(&log.latest()?)?,
        };
        on_this_build(dataset, &log, &state)?;
        let network = runtime
            .edit_states
            .evaluate(dataset, log.id, &state.operations)?;
        let at = [request.lon, request.lat];
        Ok(json!(nearest(
            &network,
            names(dataset),
            at,
            request.radius_m
        )?))
    });
    Ok(Json(found.await?))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplyRequest {
    #[serde(default)]
    expected_version: Option<u32>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    comment: Option<String>,
    /// Apply also when the dataset cannot hold some of the edits.
    #[serde(default)]
    partial: bool,
}

/// `POST /v1/planner/edits/{id}/apply`: puts the edits into the dataset as
/// a job and loads the result.
async fn apply(
    State(state): State<ApiState>,
    Path(id): Path<String>,
    Json(request): Json<ApplyRequest>,
) -> Result<Json<JobStarted>, ApiError> {
    let runtime = state.runtime()?;
    let store = store(&state);
    // Mistakes that need no work show at once.
    let latest = EditLog {
        store: &store,
        id: &id,
    }
    .find(None)?;
    if let Some(expected) = request.expected_version
        && expected != latest.info.version
    {
        return Err(ScenarioError::Conflict(format!(
            "the edits '{id}' are at version {}, not {expected}",
            latest.info.version
        ))
        .into());
    }
    ensure_no_runtime_job(&state.workspace)?;
    let workspace = Arc::clone(&state.workspace);
    let label = format!("Apply the edits '{id}'");
    let options = ApplyOptions {
        by: Authorship {
            author: request.author,
            comment: request.comment,
            created_at: now_rfc3339().ok(),
        },
        partial: request.partial,
        expected_version: request.expected_version,
    };
    let job_id = spawn_job(
        Arc::clone(&state.workspace),
        "dataset-update",
        &label,
        move |job| {
            let made = with_context(&runtime, true, |context| {
                let dataset = EditedDataset {
                    manifest: &runtime.dataset_manifest,
                    topology: &runtime.topology,
                    context,
                };
                let log = EditLog {
                    store: &store,
                    id: &id,
                };
                apply_to_dataset(&workspace.paths, &dataset, &log, &options, |event| {
                    job.progress(event.stage.label(), &event.message, event.stage_percent);
                })
                .map_err(ApiError::from)
            });
            let (applied, _) = made.map_err(|error| anyhow::anyhow!(error.into_parts().1))?;
            let dataset_id = applied.dataset_id.clone();
            let mut result = serde_json::to_value(applied)?;
            result["reloaded"] = reload_if_loaded(&workspace, &dataset_id, &job)?;
            // The other documents name edges of the build before the edits.
            result["planner"] = super::planner_check_result(&workspace.paths, &dataset_id, false);
            Ok(result)
        },
    );
    Ok(Json(JobStarted { job_id }))
}
