//! Endpoints for parts, scenarios and plans, and plan runs as jobs.

use std::path::PathBuf;
use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, State};
use axum::http::{Method, Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use netweevil_persist::manifest::now_rfc3339;
use netweevil_scenario::base::{Base, check, stamp};
use netweevil_scenario::bundle::{PlannerBundle, closure, export, import};
use netweevil_scenario::compare::Analysis;
use netweevil_scenario::store::{SaveOptions, delete, list, save, validate};
use netweevil_scenario::{
    ConflictPolicy, DocumentKind, Engine, PlannedAnalysis, PlannerStore, Reference, ResolvedPlan,
    ScenarioError, StreetChanges, convert, resolve_plan, resolve_scenario,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::plan::Watch;
use super::{Input, PlanOptions, Planned, changed_edges, is_get, plan, prepare, store};
use crate::error::ApiError;
use crate::jobs::{JobHandle, spawn_async_job};
use crate::state::{ApiState, ServiceRuntime, load_edge_names};
use crate::workspace::JobStarted;

pub(crate) fn routes() -> Router<ApiState> {
    Router::new()
        .route(
            "/v1/planner/{kind}",
            get(list_documents).post(save_document),
        )
        .route(
            "/v1/planner/{kind}/{id}",
            get(get_document).delete(delete_document),
        )
        .route("/v1/planner/{kind}/{id}/export", get(export_document))
        .route("/v1/planner/import", post(import_documents))
        .route("/v1/planner/check", post(check_document))
        .route("/v1/planner/convert", post(convert_document))
        .route("/v1/planner/resolve", post(resolve_document))
        .route("/v1/plans/run", post(run_plan_job))
        .route(
            "/v1/plans/runs/{run_id}/{analysis_id}",
            get(get_plan_result),
        )
        .merge(super::edits::routes())
}

fn kind_of(name: &str) -> Result<DocumentKind, ApiError> {
    DocumentKind::ALL
        .into_iter()
        .find(|kind| kind.plural() == name)
        .ok_or_else(|| {
            ApiError::not_found(format!(
                "unknown document kind '{name}': use parts, scenarios, plans or edits"
            ))
        })
}

async fn list_documents(
    State(state): State<ApiState>,
    Path(kind): Path<String>,
) -> Result<Response, ApiError> {
    Ok(Json(list(&store(&state), kind_of(&kind)?)?).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SaveRequest {
    document: Value,
    /// The version the author started from; 0 for a new document.
    #[serde(default)]
    expected_version: Option<u32>,
    #[serde(default)]
    author: Option<String>,
    #[serde(default)]
    comment: Option<String>,
}

/// Calls `work` with the loaded dataset, or with `None` in setup mode.
fn with_base<T>(
    runtime: Option<&ServiceRuntime>,
    document: &Value,
    work: impl FnOnce(Option<Base<'_>>) -> T,
) -> Result<T, ApiError> {
    let Some(runtime) = runtime else {
        return Ok(work(None));
    };
    let names = document
        .to_string()
        .contains("\"names\"")
        .then(|| load_edge_names(runtime))
        .transpose()?;
    let topology_id = runtime
        .dataset_manifest
        .topology_bundle
        .as_ref()
        .map_or("", |bundle| bundle.bundle_id.0.as_str());
    Ok(work(Some(Base {
        dataset_id: &runtime.dataset_manifest.dataset_id.0,
        topology_id,
        topology: &runtime.topology,
        names: names.as_ref().map(|names| names.names.as_slice()),
    })))
}

async fn save_document(
    State(state): State<ApiState>,
    Path(kind): Path<String>,
    Json(request): Json<SaveRequest>,
) -> Result<Response, ApiError> {
    let kind = kind_of(&kind)?;
    let mut document = request.document;
    validate(kind, &document)?;
    // A document that names its base keeps it: the check and the migration
    // compare with it.
    let has_base = document.get("base").is_some_and(|base| !base.is_null());
    if !has_base {
        let runtime = state.runtime().ok();
        let copy = document.clone();
        with_base(runtime.as_deref(), &copy, |base| match base {
            Some(base) => stamp(&mut document, base),
            None => Ok(()),
        })??;
    }
    let options = SaveOptions {
        expected_version: request.expected_version,
        author: request.author,
        comment: request.comment,
        created_at: now_rfc3339().ok(),
    };
    let saved = save(&store(&state), kind, &document, &options)?;
    Ok((StatusCode::CREATED, Json(saved)).into_response())
}

#[derive(Deserialize)]
struct VersionQuery {
    version: Option<u32>,
}

async fn get_document(
    State(state): State<ApiState>,
    Path((kind, id)): Path<(String, String)>,
    Query(query): Query<VersionQuery>,
) -> Result<Json<Value>, ApiError> {
    let mut reference = Reference::parse(&id)?;
    reference.version = query.version.or(reference.version);
    Ok(Json(store(&state).find(kind_of(&kind)?, &reference)?))
}

#[derive(Deserialize)]
struct DeleteQuery {
    #[serde(default)]
    force: bool,
}

async fn delete_document(
    State(state): State<ApiState>,
    Path((kind, id)): Path<(String, String)>,
    Query(query): Query<DeleteQuery>,
) -> Result<StatusCode, ApiError> {
    delete(&store(&state), kind_of(&kind)?, &id, query.force)?;
    Ok(StatusCode::NO_CONTENT)
}

async fn export_document(
    State(state): State<ApiState>,
    Path((kind, id)): Path<(String, String)>,
    Query(query): Query<VersionQuery>,
) -> Result<Json<PlannerBundle>, ApiError> {
    let mut reference = Reference::parse(&id)?;
    reference.version = query.version.or(reference.version);
    Ok(Json(export(&store(&state), kind_of(&kind)?, &reference)?))
}

async fn import_documents(
    State(state): State<ApiState>,
    Json(bundle): Json<PlannerBundle>,
) -> Result<Response, ApiError> {
    let imported = import(&store(&state), &bundle, now_rfc3339().ok())?;
    Ok(Json(json!({ "documents": imported })).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckRequest {
    /// `part`, `scenario` or `plan`, with `id`.
    #[serde(default)]
    kind: Option<String>,
    /// A reference to a stored document.
    #[serde(default)]
    id: Option<String>,
    /// A document with its `schema`, in place of a reference.
    #[serde(default)]
    document: Option<Value>,
    /// Return the documents with the edge ids of the loaded dataset.
    #[serde(default)]
    migrate: bool,
    /// Store the migrated documents as new versions.
    #[serde(default)]
    save: bool,
    #[serde(default)]
    author: Option<String>,
}

async fn check_document(
    State(state): State<ApiState>,
    Json(request): Json<CheckRequest>,
) -> Result<Response, ApiError> {
    let store = store(&state);
    let (kind, document) = match (request.document, request.id) {
        (Some(document), None) => {
            let kind = DocumentKind::of(&document)
                .ok_or_else(|| ScenarioError::invalid("the document has no known 'schema'"))?;
            validate(kind, &document)?;
            (kind, document)
        }
        (None, Some(id)) => {
            let name = request.kind.as_deref().unwrap_or("scenario");
            let kind = DocumentKind::ALL
                .into_iter()
                .find(|kind| kind.singular() == name || kind.plural() == name)
                .ok_or_else(|| ScenarioError::invalid(format!("unknown kind '{name}'")))?;
            (kind, store.find(kind, &Reference::parse(&id)?)?)
        }
        _ => {
            return Err(ScenarioError::invalid("a check takes 'document' or 'id'").into());
        }
    };
    let runtime = state.runtime()?;
    let documents = closure(&store, kind, document)?;
    let texts = documents.iter().map(|document| document.value.clone());
    let all = Value::Array(texts.collect());
    let report = with_base(Some(&runtime), &all, |base| {
        let base = base.expect("a dataset is loaded");
        check(&documents, base, request.migrate || request.save)
    })??;
    let mut body = serde_json::to_value(&report).map_err(ScenarioError::internal)?;
    if request.save {
        let mut saved = Vec::new();
        for document in &report.migrated {
            let kind = DocumentKind::of(document).expect("a checked document has its schema");
            let options = SaveOptions {
                author: request.author.clone(),
                comment: Some(format!("Migrated to {}", report.topology)),
                created_at: now_rfc3339().ok(),
                ..Default::default()
            };
            let stored = save(&store, kind, document, &options)?;
            saved.push(json!({
                "kind": kind, "id": stored["id"], "version": stored["version"],
            }));
        }
        body["saved"] = saved.into();
    }
    Ok(Json(body).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConvertRequest {
    /// An overlay document (`features`).
    #[serde(default)]
    overlay: Option<Value>,
    /// The `request` of `POST /v1/scenario-batch`.
    #[serde(default)]
    scenario_batch: Option<netweevil_query::ScenarioBatchRequest>,
    /// Profile of the analyses of a scenario batch.
    #[serde(default)]
    profile_id: Option<String>,
}

async fn convert_document(Json(request): Json<ConvertRequest>) -> Result<Json<Value>, ApiError> {
    Ok(Json(match (request.overlay, request.scenario_batch) {
        (Some(overlay), None) => convert::overlay_scenario(&overlay)?.to_value(),
        (None, Some(batch)) => {
            convert::batch_plan(&batch, request.profile_id.as_deref())?.to_value()
        }
        _ => {
            return Err(
                ScenarioError::invalid("a conversion takes 'overlay' or 'scenario_batch'").into(),
            );
        }
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolveRequest {
    #[serde(default)]
    scenario: Option<Value>,
    #[serde(default)]
    plan: Option<Value>,
    /// List the ids of the changed edges.
    #[serde(default)]
    edges: bool,
}

/// `POST /v1/planner/resolve`: what scenarios do to the street network,
/// without an analysis.
async fn resolve_document(
    State(state): State<ApiState>,
    Json(request): Json<ResolveRequest>,
) -> Result<Response, ApiError> {
    let store = store(&state);
    let scenarios = match (request.scenario, request.plan) {
        (Some(scenario), None) => vec![resolve_scenario(&store, &scenario)?],
        (None, Some(plan)) => {
            let plan = resolve_plan(&store, &plan)?;
            std::iter::once(plan.baseline)
                .chain(plan.scenarios)
                .collect()
        }
        _ => return Err(ScenarioError::invalid("give 'scenario' or 'plan'").into()),
    };
    let runtime = state.runtime()?;
    let input = Input {
        engines: vec![Engine::Street],
        has_time: true,
        text: Bytes::new(),
        names_profile: true,
    };
    let mut resolved = Vec::new();
    for scenario in &scenarios {
        let changes = StreetChanges::of(scenario, &runtime.topology, &input.engines)?;
        let timed = changes.timed().map(str::to_string).collect::<Vec<_>>();
        let last_wins = ConflictPolicy::LastWins;
        let prepared = prepare(&runtime, scenario, changes, &input, last_wins).await?;
        let mut value = serde_json::to_value(&prepared.info).map_err(ScenarioError::internal)?;
        value["timed"] = timed.into();
        if request.edges {
            let network = prepared.network.as_ref();
            let network = network.and_then(|network| network.scenario.as_ref());
            let edges = network.map(|network| changed_edges(&network.street.patch));
            value["edges"] = json!(edges.unwrap_or_default());
        }
        let network = prepared.network.as_ref();
        if let Some(network) = network.and_then(|network| network.scenario.as_ref())
            && !network.street.operations.is_empty()
        {
            value["operations"] = json!(network.street.operations);
        }
        resolved.push(value);
    }
    Ok(Json(json!({ "scenarios": resolved })).into_response())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PlanRunRequest {
    plan: Value,
    /// Endpoint of one analysis, such as `matrix`. Without it the job runs
    /// the `analyses` of the plan.
    #[serde(default)]
    analysis: Option<String>,
    /// The body of that endpoint.
    #[serde(default)]
    request: Value,
    #[serde(default)]
    plan_options: PlanOptions,
}

/// Reports scenarios as progress of a job.
struct JobWatch {
    job: JobHandle,
    analysis: String,
    /// Analyses before this one, and all of them.
    position: (usize, usize),
}

impl Watch for JobWatch {
    fn progress(&self, done: usize, total: usize, scenario: &str) {
        let (before, all) = self.position;
        let share = (before as f64 + done as f64 / total as f64) / all as f64;
        self.job.progress(
            &self.analysis,
            &format!("{done} of {total} networks, last '{scenario}'"),
            Some(share * 100.0),
        );
    }

    fn cancelled(&self) -> bool {
        self.job.cancelled()
    }
}

/// `POST /v1/plans/run`: evaluates a plan as a job. Results are files of the
/// run; the job holds the indicators and the counts of each scenario.
async fn run_plan_job(
    State(state): State<ApiState>,
    Json(request): Json<PlanRunRequest>,
) -> Result<Json<JobStarted>, ApiError> {
    // Mistakes in the plan show at once, not in the job.
    state.runtime()?;
    let plan = resolve_plan(&store(&state), &request.plan)?;
    let analyses = match request.analysis {
        Some(analysis) => vec![PlannedAnalysis {
            id: "analysis".into(),
            analysis,
            label: None,
            request: request.request,
        }],
        None => plan.analyses.clone(),
    };
    if analyses.is_empty() {
        return Err(ScenarioError::invalid(
            "give 'analysis' and 'request', or a plan with 'analyses'",
        )
        .into());
    }
    let analyses = analyses
        .into_iter()
        .map(|planned| {
            let analysis = Analysis::parse(&planned.analysis)?;
            Ok((analysis, planned))
        })
        .collect::<Result<Vec<_>, ScenarioError>>()?;
    let stamp = now_rfc3339().unwrap_or_default();
    let digits = stamp.chars().filter(char::is_ascii_digit).take(17);
    let run_id = format!("plan-{}-{}", plan.id, digits.collect::<String>());
    let label = format!("Plan '{}'", plan.label.as_deref().unwrap_or(&plan.id));
    let options = request.plan_options;
    let workspace = Arc::clone(&state.workspace);
    let job_id = spawn_async_job(workspace, "plan", &label, move |job| async move {
        run_analyses(state, plan, analyses, options, run_id, job).await
    })
    .await;
    Ok(Json(JobStarted { job_id }))
}

fn run_dir(state: &ApiState, run_id: &str) -> PathBuf {
    state.workspace.paths.runs_dir.join(run_id)
}

async fn run_analyses(
    state: ApiState,
    plan: ResolvedPlan,
    analyses: Vec<(Analysis, PlannedAnalysis)>,
    options: PlanOptions,
    run_id: String,
    job: JobHandle,
) -> anyhow::Result<Value> {
    let failed = |id: &str, error: ApiError| anyhow::anyhow!("{id}: {}", error.into_parts().1);
    let directory = run_dir(&state, &run_id);
    let plan = Arc::new(plan);
    let count = analyses.len();
    let mut results = Vec::new();
    for (index, (analysis, planned)) in analyses.into_iter().enumerate() {
        let id = planned.id.clone();
        let watch = JobWatch {
            job: job.clone(),
            analysis: id.clone(),
            position: (index, count),
        };
        let (parts, body) = analysis_request(analysis, &planned.request)?;
        let context = Planned::new(&state, analysis);
        let run = plan::run(&context, &parts, body, &plan, &options, &watch)
            .await
            .map_err(|error| failed(&id, error))?;
        if let Some((status, body)) = run.mistake() {
            anyhow::bail!("{id}: {status}: {}", String::from_utf8_lossy(body));
        }
        let path = directory.join(result_file(analysis, &id));
        let (plan, options) = (Arc::clone(&plan), options.clone());
        let (written, bytes, summary) = crate::rt::spawn_blocking(move || {
            let (bytes, summary) = if analysis.is_arrow() {
                (run.to_arrow()?, None)
            } else {
                let (bytes, summary) = run.to_json(&plan, analysis, &options)?;
                (bytes, Some(summary))
            };
            let write = std::fs::create_dir_all(path.parent().expect("a file has a directory"))
                .and_then(|()| std::fs::write(&path, &bytes));
            write.map_err(|error| {
                ApiError::internal(format!("writing {}: {error}", path.display()))
            })?;
            Ok::<_, ApiError>((path, bytes.len(), summary))
        })
        .await?
        .map_err(|error| failed(&id, error))?;
        results.push(json!({
            "id": id,
            "label": planned.label,
            "analysis": analysis.name(),
            "path": written.display().to_string(),
            "bytes": bytes,
            "url": format!("/v1/plans/runs/{run_id}/{id}"),
            "summary": summary,
        }));
    }
    Ok(json!({ "run_id": run_id, "plan_id": plan.id, "analyses": results }))
}

fn result_file(analysis: Analysis, id: &str) -> String {
    let extension = if analysis.is_arrow() { "arrow" } else { "json" };
    format!("{id}.{extension}")
}

/// The request that an endpoint would get for `request`.
fn analysis_request(
    analysis: Analysis,
    request: &Value,
) -> anyhow::Result<(axum::http::request::Parts, Bytes)> {
    let mut uri = analysis.path().to_string();
    let mut body = Bytes::new();
    if is_get(analysis) {
        for (index, (name, value)) in request.as_object().into_iter().flatten().enumerate() {
            let text = match value {
                Value::String(text) => text.clone(),
                other => other.to_string(),
            };
            let text = text.bytes().map(|byte| match byte {
                b if b.is_ascii_alphanumeric() || b"-_.,".contains(&b) => char::from(b).to_string(),
                b => format!("%{b:02X}"),
            });
            let text = text.collect::<String>();
            uri.push_str(&format!(
                "{}{name}={text}",
                if index == 0 { '?' } else { '&' }
            ));
        }
    } else {
        body = serde_json::to_vec(request)?.into();
    }
    let method = if is_get(analysis) {
        Method::GET
    } else {
        Method::POST
    };
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::CONTENT_TYPE, "application/json")
        .body(())?;
    Ok((request.into_parts().0, body))
}

/// `GET /v1/plans/runs/{run_id}/{analysis_id}`
async fn get_plan_result(
    State(state): State<ApiState>,
    Path((run_id, analysis_id)): Path<(String, String)>,
) -> Result<Response, ApiError> {
    netweevil_scenario::store::check_id(&analysis_id)?;
    // Run ids join a prefix, a plan id and a time, so they can be longer.
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte);
    if !run_id.starts_with("plan-") || !run_id.bytes().all(plain) {
        return Err(ApiError::not_found(format!("unknown plan run '{run_id}'")));
    }
    let directory = run_dir(&state, &run_id);
    for (extension, kind) in [
        ("json", "application/json"),
        ("arrow", "application/vnd.apache.arrow.stream"),
    ] {
        let path = directory.join(format!("{analysis_id}.{extension}"));
        if path.is_file() {
            let bytes = crate::rt::spawn_blocking(move || std::fs::read(path))
                .await
                .map_err(|error| ApiError::internal(error.to_string()))?
                .map_err(|error| ApiError::internal(error.to_string()))?;
            return Ok(([(header::CONTENT_TYPE, kind)], bytes).into_response());
        }
    }
    Err(ApiError::not_found(format!(
        "the run '{run_id}' has no result '{analysis_id}'"
    )))
}
