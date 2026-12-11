//! Timetable edits: the stored documents, and what can be asked of a stack of
//! edits beside a route. See `docs/concepts/transit-edits.md`.

use std::io::Cursor;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use netweevil_persist::read_json;
use netweevil_transit::{
    GtfsScenario, PreparedTransitRouter, TransitFeedManifest, transit_import_summary,
};
use netweevil_transit_edits::{
    ChosenEdit, CompareOptions, CompareSummary, EditReport, EditSummary, EditedFeeds,
    ExportContent, FilledWays, FleetOptions, FleetReport, StreetHost, TrackNetwork, TransitEdit,
    UnknownEdit, VersionConflict, edit_from_feeds, layers,
};
use netweevil_transit_network::{EditUse, FeedSelection};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::error::ApiError;
use crate::gtfs_editor::read_scenario;
use crate::jobs::spawn_job;
use crate::state::{ApiState, ServiceRuntime, Workspace, execute_on_routing_worker};
use crate::transit_feeds::{RequestFeeds, edit_error, request_feeds};
use crate::workspace::{
    JobStarted, register_transit_feed, remove_transit_feed, write_transit_feed,
};

const EDITS: &str = "timetable edits";

async fn blocking<T: Send + 'static>(
    job: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    crate::rt::spawn_blocking(job)
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
}

// --- Documents --------------------------------------------------------------

/// `GET /v1/transit-edits`
pub(crate) async fn list_edits(
    State(state): State<ApiState>,
) -> Result<Json<Vec<EditSummary>>, ApiError> {
    let workspace = Arc::clone(&state.workspace);
    blocking(move || workspace.transit.edits.store.list().map_err(edit_error))
        .await
        .map(Json)
}

#[derive(Debug, Deserialize)]
pub(crate) struct VersionQuery {
    version: Option<u32>,
}

/// `GET /v1/transit-edits/{edit_id}`: the document, in its latest version.
pub(crate) async fn get_edit(
    State(state): State<ApiState>,
    Path(edit_id): Path<String>,
    Query(query): Query<VersionQuery>,
) -> Result<Json<TransitEdit>, ApiError> {
    let store = &state.workspace.transit.edits.store;
    let edit = store.get(&edit_id, query.version).map_err(edit_error)?;
    edit.map(Json).ok_or_else(|| {
        let version = query.version;
        edit_error(UnknownEdit { edit_id, version }.into())
    })
}

#[derive(Debug, Deserialize)]
pub(crate) struct PutQuery {
    /// The version that the writer has seen; 0 for a new edit.
    expected_version: Option<u32>,
}

#[derive(Debug, Serialize)]
pub(crate) struct PutEditResponse {
    edit: TransitEdit,
    is_new_version: bool,
    /// Whether the base feeds were loaded, so that the document knows them.
    base_recorded: bool,
}

/// `PUT /v1/transit-edits/{edit_id}`: stores a document as the next version.
pub(crate) async fn put_edit(
    State(state): State<ApiState>,
    Path(edit_id): Path<String>,
    Query(query): Query<PutQuery>,
    Json(document): Json<Value>,
) -> Result<Json<PutEditResponse>, ApiError> {
    let mut edit = TransitEdit::from_value(&document).map_err(edit_error)?;
    if edit.edit_id.is_empty() {
        edit.edit_id.clone_from(&edit_id);
    }
    if edit.edit_id != edit_id {
        return Err(ApiError::bad_request(format!(
            "the document is edit '{}', not '{edit_id}'",
            edit.edit_id
        )));
    }
    let workspace = Arc::clone(&state.workspace);
    blocking(move || {
        let routers = workspace
            .runtime()
            .and_then(|runtime| base_routers(&workspace, &runtime, &edit));
        if let Some(routers) = &routers {
            edit.record_base(routers).map_err(edit_error)?;
        }
        let stored = workspace
            .transit
            .edits
            .store
            .put(edit, query.expected_version)
            .map_err(|error| match error.is::<VersionConflict>() {
                true => ApiError::conflict(error.to_string()),
                false => edit_error(error),
            })?;
        Ok(PutEditResponse {
            edit: stored.edit,
            is_new_version: stored.is_new_version,
            base_recorded: routers.is_some(),
        })
    })
    .await
    .map(Json)
}

/// The feeds that an edit was made for, when all of them are loaded.
fn base_routers(
    workspace: &Workspace,
    runtime: &ServiceRuntime,
    edit: &TransitEdit,
) -> Option<Vec<Arc<PreparedTransitRouter>>> {
    let mut feed_ids = edit.base.feed_ids.clone();
    if let Some(set) = &edit.base.feed_set {
        feed_ids.extend(workspace.transit.store.feeds_of_set(set).ok()??);
    }
    if feed_ids.is_empty() {
        return None;
    }
    let routers = feed_ids.iter().map(|feed_id| {
        let feed = runtime.transit_feed(feed_id)?;
        feed.router.connections(EDITS).ok().cloned()
    });
    routers.collect()
}

/// `DELETE /v1/transit-edits/{edit_id}`: removes all versions.
pub(crate) async fn delete_edit(
    State(state): State<ApiState>,
    Path(edit_id): Path<String>,
) -> Result<Json<Value>, ApiError> {
    let workspace = Arc::clone(&state.workspace);
    blocking(move || {
        let store = &workspace.transit.edits.store;
        match store.delete(&edit_id).map_err(edit_error)? {
            true => Ok(Json(json!({ "deleted": edit_id }))),
            false => Err(ApiError::not_found(format!("there is no edit '{edit_id}'"))),
        }
    })
    .await
}

// --- A stack of edits on its feeds ------------------------------------------

/// The feeds and edits of a request, as a route request names them.
struct Stack {
    routers: Vec<Arc<PreparedTransitRouter>>,
    edits: Vec<ChosenEdit>,
    runtime: Arc<ServiceRuntime>,
    workspace: Arc<Workspace>,
}

impl Stack {
    fn of(state: &ApiState, selection: &FeedSelection) -> Result<Self, ApiError> {
        if selection.edits.is_empty() {
            return Err(ApiError::bad_request("name an edit in `edits`"));
        }
        let runtime = state.runtime()?;
        let RequestFeeds::Network(feeds) = request_feeds(state, &runtime, selection)? else {
            return Err(ApiError::internal("a request with edits is a network"));
        };
        let (routers, edits) = feeds.into_edits();
        Ok(Self {
            routers,
            edits,
            runtime,
            workspace: Arc::clone(&state.workspace),
        })
    }

    fn apply(&self) -> Result<EditedFeeds> {
        let edits = &self.workspace.transit.edits;
        edits.apply(&self.edits, &self.routers, Some(&*self.runtime))
    }

    /// The feed of an export or a build: the one named, or the only one.
    fn feed_id(&self, named: Option<&str>) -> Result<String> {
        let mut ids = self
            .routers
            .iter()
            .map(|router| router.bundle().feed_id.as_str());
        match named {
            Some(named) => ids
                .find(|id| *id == named)
                .with_context(|| format!("the request has no feed '{named}'")),
            None => {
                let first = ids.next().context("the request has no feed")?;
                anyhow::ensure!(
                    ids.next().is_none(),
                    "name the feed in `output_of`: the request has several"
                );
                Ok(first)
            }
        }
        .map(str::to_owned)
    }
}

/// Applies the edits of a request on a worker and answers from the result.
async fn on_stack<T: Send + 'static>(
    state: &ApiState,
    selection: &FeedSelection,
    job: impl FnOnce(&Stack, EditedFeeds) -> Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    let stack = Stack::of(state, selection)?;
    let runtime = Arc::clone(&stack.runtime);
    execute_on_routing_worker(&runtime, move || {
        let edited = stack.apply()?;
        job(&stack, edited)
    })
    .await
    .map_err(edit_error)
}

/// `POST /v1/transit-edits/apply/check`: what each change does, conflicts of
/// the stack, and what the feeds no longer have.
pub(crate) async fn check(
    State(state): State<ApiState>,
    Json(feeds): Json<FeedSelection>,
) -> Result<Json<EditReport>, ApiError> {
    on_stack(&state, &feeds, |_, mut edited| {
        edited.overlays()?;
        Ok(edited.report().clone())
    })
    .await
    .map(Json)
}

#[derive(Debug, Serialize)]
pub(crate) struct MapResponse {
    report: EditReport,
    map: Value,
}

/// `POST /v1/transit-edits/apply/map`: the changed lines and stops.
pub(crate) async fn map(
    State(state): State<ApiState>,
    Json(feeds): Json<FeedSelection>,
) -> Result<Json<MapResponse>, ApiError> {
    on_stack(&state, &feeds, |_, edited| {
        Ok(MapResponse {
            map: edited.geojson(),
            report: edited.report().clone(),
        })
    })
    .await
    .map(Json)
}

#[derive(Debug, Deserialize)]
pub(crate) struct FleetRequest {
    #[serde(flatten)]
    feeds: FeedSelection,
    #[serde(flatten)]
    options: FleetOptions,
}

/// `POST /v1/transit-edits/apply/fleet`: vehicles and vehicle kilometres.
pub(crate) async fn fleet(
    State(state): State<ApiState>,
    Json(payload): Json<FleetRequest>,
) -> Result<Json<FleetReport>, ApiError> {
    let options = payload.options;
    on_stack(&state, &payload.feeds, move |_, edited| {
        edited.fleet(&options)
    })
    .await
    .map(Json)
}

#[derive(Debug, Deserialize)]
pub(crate) struct ExportRequest {
    #[serde(flatten)]
    feeds: FeedSelection,
    /// Which feed to write, when the request has several.
    #[serde(default)]
    output_of: Option<String>,
    #[serde(default)]
    content: ExportContent,
}

/// `POST /v1/transit-edits/apply/export`: a GTFS zip.
pub(crate) async fn export(
    State(state): State<ApiState>,
    Json(payload): Json<ExportRequest>,
) -> Result<Response, ApiError> {
    let ExportRequest {
        feeds,
        output_of,
        content,
    } = payload;
    let (name, bytes, left_out) = on_stack(&state, &feeds, move |stack, edited| {
        let feed_id = stack.feed_id(output_of.as_deref())?;
        let documents = stack.edits.iter().map(|chosen| &chosen.edit);
        let mut bytes = Cursor::new(Vec::new());
        let summary = edited.write_gtfs(
            &feed_id,
            content,
            &documents.collect::<Vec<_>>(),
            &mut bytes,
        )?;
        let names = stack.edits.iter().map(|chosen| {
            match (chosen.edit.edit_id.as_str(), &chosen.variant) {
                ("", _) => "edit".to_owned(),
                (id, Some(variant)) => format!("{id}-{variant}"),
                (id, None) => id.to_owned(),
            }
        });
        let names = names.collect::<Vec<_>>().join("-");
        let name = match content {
            ExportContent::Full => format!("{names}.gtfs.zip"),
            ExportContent::Changes => format!("{names}.changes.gtfs.zip"),
        };
        Ok((name, bytes.into_inner(), summary.left_out.join("; ")))
    })
    .await?;
    let mut response = (
        [
            (header::CONTENT_TYPE, "application/zip".to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        bytes,
    )
        .into_response();
    if let Ok(value) = left_out.parse()
        && !left_out.is_empty()
    {
        response.headers_mut().insert("x-netweevil-left-out", value);
    }
    Ok(response)
}

#[derive(Debug, Deserialize)]
pub(crate) struct BuildRequest {
    #[serde(flatten)]
    feeds: FeedSelection,
    #[serde(default)]
    output_of: Option<String>,
    /// Id of the built feed.
    output_feed_id: String,
    #[serde(default)]
    label: Option<String>,
    /// Load the feed into the running server.
    #[serde(default = "yes")]
    load: bool,
}

fn yes() -> bool {
    true
}

/// How the manifest of a built feed starts, to tell it from an import.
const BUILT: &str = "edits:";

/// `POST /v1/transit-edits/apply/build`: starts a job that stores the feed
/// with its edits as a feed of its own.
pub(crate) async fn build(
    State(state): State<ApiState>,
    Json(payload): Json<BuildRequest>,
) -> Result<Json<JobStarted>, ApiError> {
    let stack = Stack::of(&state, &payload.feeds)?;
    let output = payload.output_feed_id;
    if !crate::workspace::is_identifier(&output) {
        return Err(ApiError::bad_request(format!(
            "output_feed_id '{output}' needs letters, digits, '_' and '-'"
        )));
    }
    let workspace = Arc::clone(&state.workspace);
    let job_id = spawn_job(
        Arc::clone(&state.workspace),
        "transit-edit-build",
        &output.clone(),
        move |job| {
            let feed_id = stack.feed_id(payload.output_of.as_deref())?;
            job.progress("Build", "Applying the edits", None);
            let bundle = stack.apply()?.build(&feed_id, &output)?;
            let manifest = workspace
                .paths
                .transit_feeds_dir
                .join(format!("{output}.json"));
            if manifest.exists() {
                let before: TransitFeedManifest = read_json(&manifest)?;
                anyhow::ensure!(
                    before.source_path.starts_with(BUILT),
                    "feed '{output}' exists and was not built from edits; choose another output_feed_id"
                );
                remove_transit_feed(&workspace, &output)?;
            }
            job.progress("Write", "Writing the feed", None);
            let names = stack.edits.iter().map(edit_name).collect::<Vec<_>>();
            let names = names.join(" + ");
            let label = payload.label.filter(|label| !label.trim().is_empty());
            let label = label.unwrap_or_else(|| format!("{feed_id} with {names}"));
            let summary = transit_import_summary(&bundle);
            write_transit_feed(
                &workspace.paths,
                bundle,
                &label,
                &format!("{BUILT}{names} on {feed_id}"),
            )?;
            let mut loaded = false;
            if payload.load {
                job.progress("Load", "Loading the feed", None);
                loaded = register_transit_feed(&workspace, &output)?;
            }
            Ok(json!({
                "feed_id": output,
                "label": label,
                "stop_count": summary.stop_count,
                "route_count": summary.route_count,
                "trip_count": summary.trip_count,
                "connection_count": summary.connection_count,
                "loaded": loaded,
            }))
        },
    );
    Ok(Json(JobStarted { job_id }))
}

/// `<edit>@<version>:<variant>`, as a request writes it.
fn edit_name(chosen: &ChosenEdit) -> String {
    let mut name = match chosen.edit.edit_id.as_str() {
        "" => "an unnamed edit".to_owned(),
        id => id.to_owned(),
    };
    if chosen.edit.version > 0 {
        name.push_str(&format!("@{}", chosen.edit.version));
    }
    if let Some(variant) = &chosen.variant {
        name.push_str(&format!(":{variant}"));
    }
    name
}

// --- Documents from something else ------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct FillRequest {
    edit: Value,
    /// The feeds, with the edits below this one in `edits`.
    #[serde(flatten)]
    feeds: FeedSelection,
}

#[derive(Debug, Serialize)]
pub(crate) struct FillResponse {
    edit: TransitEdit,
    #[serde(flatten)]
    filled: FilledWays,
}

/// `POST /v1/transit-edits/convert/fill`: finds the ways that follow streets
/// or rail and writes them into the document.
pub(crate) async fn fill(
    State(state): State<ApiState>,
    Json(payload): Json<FillRequest>,
) -> Result<Json<FillResponse>, ApiError> {
    let mut edit = TransitEdit::from_value(&payload.edit).map_err(edit_error)?;
    // The document goes through the request as the top of the stack, which
    // also gives the feeds of its base.
    let lower = payload.feeds.edits.len();
    let mut selection = payload.feeds;
    selection.edits.push(EditUse::inline(
        payload.edit,
        edit.variants.first().map(|v| v.variant_id.clone()),
    ));
    let stack = Stack::of(&state, &selection)?;
    let runtime = Arc::clone(&stack.runtime);
    execute_on_routing_worker(&runtime, move || {
        let host = &stack.workspace.transit.edits;
        let filled = host.with_finder(Some(&*stack.runtime), |finder| {
            let finder = finder.context("no street dataset is loaded")?;
            edit.fill_ways(&layers(&stack.edits[..lower]), &stack.routers, finder)
        })?;
        Ok(FillResponse { edit, filled })
    })
    .await
    .map(Json)
    .map_err(edit_error)
}

#[derive(Debug, Deserialize)]
pub(crate) struct CompareRequest {
    base_feed_id: String,
    changed_feed_id: String,
    #[serde(default)]
    edit_id: String,
    #[serde(default)]
    label: String,
    #[serde(flatten)]
    options: CompareOptions,
}

#[derive(Debug, Serialize)]
pub(crate) struct CompareResponse {
    edit: TransitEdit,
    summary: CompareSummary,
}

/// `POST /v1/transit-edits/convert/compare`: the edit that turns one loaded
/// feed into another one.
pub(crate) async fn compare(
    State(state): State<ApiState>,
    Json(payload): Json<CompareRequest>,
) -> Result<Json<CompareResponse>, ApiError> {
    let runtime = state.runtime()?;
    let router = |feed_id: &str| {
        let feed = runtime.transit_feed(feed_id).ok_or_else(|| {
            ApiError::not_found(format!("transit feed '{feed_id}' is not loaded"))
        })?;
        let router = feed.router.connections(EDITS).cloned();
        router.map_err(|error| ApiError::bad_request(error.to_string()))
    };
    let (base, changed) = (
        router(&payload.base_feed_id)?,
        router(&payload.changed_feed_id)?,
    );
    blocking(move || {
        let (mut edit, summary) =
            edit_from_feeds(&base, &changed, &payload.options).map_err(edit_error)?;
        edit.edit_id = payload.edit_id;
        edit.label = payload.label;
        edit.validate().map_err(edit_error)?;
        Ok(CompareResponse { edit, summary })
    })
    .await
    .map(Json)
}

#[derive(Debug, Deserialize)]
pub(crate) struct ScenarioRequest {
    /// A stored scenario, or the document in `scenario`.
    #[serde(default)]
    scenario_id: Option<String>,
    #[serde(default)]
    scenario: Option<GtfsScenario>,
}

/// `POST /v1/transit-edits/convert/scenario`: a GTFS scenario as an edit.
pub(crate) async fn from_scenario(
    State(state): State<ApiState>,
    Json(payload): Json<ScenarioRequest>,
) -> Result<Json<TransitEdit>, ApiError> {
    let workspace = Arc::clone(&state.workspace);
    blocking(move || {
        let scenario = match (payload.scenario, payload.scenario_id) {
            (Some(scenario), None) => scenario,
            (None, Some(id)) => read_scenario(&workspace.paths, &id)?,
            _ => {
                return Err(ApiError::bad_request(
                    "give either `scenario_id` or `scenario`",
                ));
            }
        };
        scenario_edit(&workspace, &scenario)
    })
    .await
    .map(Json)
}

/// A GTFS editor scenario as a timetable edit, on the loaded feed that it
/// was made for when there is one.
pub(crate) fn scenario_edit(
    workspace: &Workspace,
    scenario: &GtfsScenario,
) -> Result<TransitEdit, ApiError> {
    let base = scenario.base_feed_id.as_deref().and_then(|feed_id| {
        let feed = workspace.runtime()?.transit_feed(feed_id)?;
        feed.router.connections(EDITS).ok().cloned()
    });
    TransitEdit::from_scenario(scenario, base.as_deref()).map_err(edit_error)
}

/// The feeds of `selection` with its edits applied, on the calling thread.
pub(crate) fn apply_selection(
    state: &ApiState,
    selection: &FeedSelection,
) -> Result<EditedFeeds, ApiError> {
    Stack::of(state, selection)?.apply().map_err(edit_error)
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TracksRequest {
    /// An upload with the OSM file of the dataset, for a workspace that no
    /// longer has the file that the dataset was imported from (the browser
    /// app removes it after the import).
    #[serde(default)]
    source: Option<String>,
}

/// `POST /v1/workspace/rail-tracks`: starts a job that reads the rail tracks of
/// the active dataset, which lines with `follow: rail` need.
pub(crate) async fn build_tracks(
    State(state): State<ApiState>,
    payload: Option<Json<TracksRequest>>,
) -> Result<Json<JobStarted>, ApiError> {
    let runtime = state.runtime()?;
    let workspace = Arc::clone(&state.workspace);
    let dataset_id = runtime.dataset_id().to_owned();
    let source = match payload.and_then(|Json(request)| request.source) {
        Some(name) => Some(
            crate::workspace::resolve_upload(&workspace.paths, &name)
                .map_err(|error| ApiError::bad_request(error.to_string()))?,
        ),
        None => None,
    };
    let job_id = spawn_job(
        Arc::clone(&state.workspace),
        "rail-tracks",
        &dataset_id.clone(),
        move |job| {
            job.progress("Read", "Reading the tracks of the OSM file", None);
            let source =
                source.unwrap_or_else(|| runtime.dataset_manifest.source_path.clone().into());
            let tracks = TrackNetwork::from_osm(&source)?;
            job.progress("Write", "Writing the track network", None);
            let path = workspace.transit.edits.write_tracks(&dataset_id, &tracks)?;
            Ok(json!({
                "dataset_id": dataset_id,
                "point_count": tracks.point_count(),
                "path": path.display().to_string(),
            }))
        },
    );
    Ok(Json(JobStarted { job_id }))
}
