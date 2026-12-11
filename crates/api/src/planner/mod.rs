//! Scenarios and plans on the analysis endpoints.
//!
//! [`planned`] wraps the handler of an analysis. A request without the
//! members `scenario` and `plan` goes to the handler as it came. For a
//! scenario the handler runs on an [`ApiState`] whose runtime is the network
//! of the scenario; for a plan it runs once for each different network
//! (`plan`). The handlers do not know about scenarios.

mod data;
mod documents;
mod edits;
mod geometry;
mod network;
mod plan;
mod results;
mod simulation;
#[cfg(test)]
mod tests;
mod updates;

use std::borrow::Cow;
use std::sync::{Arc, LazyLock};
use std::time::Instant;

use axum::RequestExt;
use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::middleware::{Next, from_fn_with_state};
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodRouter, get, post};
use memchr::memmem::{self, Finder};
use netweevil_query::PreparedRoutingEngine;
use netweevil_scenario::compare::Analysis;
use netweevil_scenario::weighted::MATRIX_THRESHOLDS_S;
use netweevil_scenario::{
    AppliedChange, Conflict, ConflictPolicy, Engine, FileStore, ResolvedScenario, ScenarioError,
    Source, StreetChanges, key_hash, resolve_plan, resolve_scenario,
};
use serde::de::{MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;
use tower::ServiceExt;

use crate::error::ApiError;
use crate::state::{ApiState, ServiceRuntime};
use data::Data;

pub(crate) use data::ScenarioData;
pub(crate) use documents::routes;
pub(crate) use edits::EditStates;
pub(crate) use network::{ScenarioCache, ScenarioEngine, ScenarioNetwork};
pub(crate) use plan::parallel_scenarios;
pub(crate) use simulation::{PlannedSimulation, is_planned_simulation, ready_simulations};
pub(crate) use updates::planner_check_result;
pub use updates::{PlannerUpdate, check_planner_documents};

/// Facts about the scenario of a response that is not JSON.
const SCENARIO_HEADER: &str = "x-netweevil-scenario";

/// The handler of an analysis. `POST /v1/plans/run` uses it too.
fn endpoint(analysis: Analysis) -> MethodRouter<ApiState> {
    use crate::{arrow, handlers};
    match analysis {
        Analysis::Route => post(handlers::route_handler),
        Analysis::Directions => post(handlers::directions_handler),
        Analysis::BarebonesRoute => post(crate::barebones::barebones_route_handler),
        Analysis::BarebonesBatch => post(crate::barebones::barebones_batch_handler),
        Analysis::Waypoints => post(crate::waypoints::waypoints_handler),
        Analysis::Trip => post(crate::trip::trip_handler),
        Analysis::Match => post(crate::trace_matching::trace_match_handler),
        Analysis::Locate => post(crate::locate::locate_handler),
        Analysis::Od => post(handlers::od_handler),
        Analysis::Matrix => post(handlers::matrix_handler),
        Analysis::Accessibility => post(handlers::accessibility_handler),
        Analysis::ServiceArea => post(handlers::service_area_handler),
        Analysis::ServiceAreaSequence => post(handlers::service_area_sequence_handler),
        Analysis::Betweenness => post(handlers::betweenness_handler),
        Analysis::Expansion => post(crate::expansion::expansion_handler),
        Analysis::LocationAllocation => {
            post(crate::location_allocation::location_allocation_handler)
        }
        Analysis::Vrp => post(crate::vrp::vrp_handler),
        Analysis::Dispatch => post(crate::h3::layers::dispatch_handler),
        Analysis::Surge => post(crate::h3::layers::surge_handler),
        Analysis::IndoorRoute => post(crate::indoor::indoor_route_handler),
        Analysis::DoorToDoor => post(crate::indoor::door_to_door_handler),
        Analysis::H3Network => get(crate::h3::h3_network_handler),
        Analysis::NetworkEdges => post(crate::network::network_edges_handler),
        Analysis::Simulation => post(simulation::run_handler),
        Analysis::Tiles => get(crate::tiles::network_tile_handler),
        Analysis::ArrowMatrix => post(arrow::arrow_matrix_handler),
        Analysis::ArrowRoutes => post(arrow::arrow_routes_handler),
        Analysis::ArrowOd => post(arrow::arrow_od_handler),
        Analysis::ArrowServiceArea => post(arrow::arrow_service_area_handler),
        Analysis::ArrowAccessibility => post(arrow::arrow_accessibility_handler),
        Analysis::ArrowSnap => post(arrow::arrow_snap_handler),
    }
}

fn is_get(analysis: Analysis) -> bool {
    matches!(analysis, Analysis::H3Network | Analysis::Tiles)
}

/// An analysis endpoint and what it takes to run it on other networks.
#[derive(Clone)]
struct Planned {
    state: ApiState,
    analysis: Analysis,
    handler: MethodRouter<ApiState>,
}

impl Planned {
    fn new(state: &ApiState, analysis: Analysis) -> Self {
        Self {
            state: state.clone(),
            analysis,
            handler: endpoint(analysis),
        }
    }

    /// Runs the handler on a network; `None` is the loaded one. `state`
    /// has the data of the scenario.
    async fn call(
        &self,
        state: Option<ApiState>,
        network: Option<Arc<ServiceRuntime>>,
        parts: &Parts,
        body: Bytes,
    ) -> Response {
        let state = state.unwrap_or_else(|| self.state.clone());
        let state = match network {
            Some(network) => state.on_scenario(network),
            None => state,
        };
        let request = Request::from_parts(parts.clone(), Body::from(body));
        match self
            .handler
            .clone()
            .with_state::<()>(state)
            .oneshot(request)
            .await
        {
            Ok(response) => response,
            Err(never) => match never {},
        }
    }
}

/// The route of an analysis that takes `scenario` and `plan`.
pub(crate) fn planned(state: &ApiState, analysis: Analysis) -> MethodRouter<ApiState> {
    let context = Arc::new(Planned::new(state, analysis));
    endpoint(analysis).layer(from_fn_with_state(context, with_plan))
}

/// A route whose engine takes no scenario yet: a request with one gets the
/// error `not_supported_yet` instead of a result without the changes.
pub(crate) fn not_planned(
    engine: Engine,
    handler: MethodRouter<ApiState>,
) -> MethodRouter<ApiState> {
    handler.layer(from_fn_with_state(engine, without_plan))
}

static SCENARIO_MEMBER: LazyLock<Finder<'static>> = LazyLock::new(|| Finder::new(b"\"scenario\""));
static PLAN_MEMBER: LazyLock<Finder<'static>> = LazyLock::new(|| Finder::new(b"\"plan\""));

/// What a request asks of the planner.
#[derive(Default)]
struct Asked {
    scenario: Option<Value>,
    plan: Option<Value>,
    options: PlanOptions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub(crate) struct PlanOptions {
    /// Put the response of each scenario in the result.
    responses: bool,
    /// Listed items for each scenario.
    max_differences: usize,
    /// In place of the policy of the plan.
    #[serde(skip_serializing_if = "Option::is_none")]
    conflicts: Option<ConflictPolicy>,
    /// Give the listed items a GeoJSON geometry. A run as a job does it
    /// unless this is false.
    #[serde(skip_serializing_if = "Option::is_none")]
    geometry: Option<bool>,
    /// Travel times for the weighted destinations of a matrix.
    thresholds_s: Vec<f64>,
}

impl Default for PlanOptions {
    fn default() -> Self {
        Self {
            responses: true,
            max_differences: 1000,
            conflicts: None,
            geometry: None,
            thresholds_s: MATRIX_THRESHOLDS_S.to_vec(),
        }
    }
}

/// The members of a JSON object, unparsed and in order.
struct Members<'a>(Vec<(Cow<'a, str>, &'a RawValue)>);

impl<'de: 'a, 'a> Deserialize<'de> for Members<'a> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Collect<'a>(std::marker::PhantomData<&'a ()>);
        impl<'de: 'a, 'a> Visitor<'de> for Collect<'a> {
            type Value = Members<'a>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                formatter.write_str("a JSON object")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut members = Vec::new();
                while let Some(name) = map.next_key::<Cow<'a, str>>()? {
                    members.push((name, map.next_value::<&'a RawValue>()?));
                }
                Ok(Members(members))
            }
        }
        deserializer.deserialize_map(Collect(std::marker::PhantomData))
    }
}

/// Takes the members of the planner out of a request body. `None` when the
/// body has none of them at its top level; the handler then gets it as it
/// is, also when it is not valid JSON.
fn take_members(body: &Bytes) -> Result<Option<(Asked, Bytes)>, ApiError> {
    if SCENARIO_MEMBER.find(body).is_none() && PLAN_MEMBER.find(body).is_none() {
        return Ok(None);
    }
    let Ok(Members(members)) = serde_json::from_slice::<Members<'_>>(body) else {
        return Ok(None);
    };
    if !members
        .iter()
        .any(|(name, _)| name == "scenario" || name == "plan")
    {
        return Ok(None);
    }
    let mut asked = Asked::default();
    let mut rest = Vec::with_capacity(body.len());
    rest.push(b'{');
    for (name, raw) in members {
        let wrong = |error: serde_json::Error| {
            ApiError::from(ScenarioError::invalid(format!("'{name}': {error}")))
        };
        match name.as_ref() {
            "scenario" => asked.scenario = serde_json::from_str(raw.get()).map_err(wrong)?,
            "plan" => asked.plan = serde_json::from_str(raw.get()).map_err(wrong)?,
            "plan_options" => asked.options = serde_json::from_str(raw.get()).map_err(wrong)?,
            _ => {
                if rest.len() > 1 {
                    rest.push(b',');
                }
                serde_json::to_writer(&mut rest, &name).expect("a member name is JSON");
                rest.push(b':');
                rest.extend_from_slice(raw.get().as_bytes());
            }
        }
    }
    rest.push(b'}');
    Ok(Some((asked, rest.into())))
}

/// References in the query, for endpoints whose body is not JSON.
fn query_members(uri: &Uri) -> Option<Asked> {
    #[derive(Deserialize)]
    struct References {
        scenario: Option<String>,
        plan: Option<String>,
    }
    let query = uri.query()?;
    if !query.contains("scenario=") && !query.contains("plan=") {
        return None;
    }
    let found = axum::extract::Query::<References>::try_from_uri(uri)
        .ok()?
        .0;
    (found.scenario.is_some() || found.plan.is_some()).then(|| Asked {
        scenario: found.scenario.map(Value::String),
        plan: found.plan.map(Value::String),
        options: PlanOptions::default(),
    })
}

/// Reads the body under the limit of the route, with the answer that the
/// `Bytes` extractor gives for a body it cannot read.
async fn read_body(request: Request) -> Result<(Parts, Bytes), Box<Response>> {
    let (parts, body) = request.with_limited_body().into_parts();
    match axum::body::to_bytes(body, usize::MAX).await {
        Ok(bytes) => Ok((parts, bytes)),
        Err(error) => {
            let mut source = std::error::Error::source(&error);
            let mut too_long = false;
            while let Some(inner) = source {
                too_long |= inner.to_string().contains("length limit exceeded");
                source = inner.source();
            }
            let status = if too_long || error.to_string().contains("length limit exceeded") {
                StatusCode::PAYLOAD_TOO_LARGE
            } else {
                StatusCode::BAD_REQUEST
            };
            let message = format!("Failed to buffer the request body: {error}");
            Err(Box::new((status, message).into_response()))
        }
    }
}

async fn with_plan(State(planned): State<Arc<Planned>>, request: Request, next: Next) -> Response {
    let get = request.method() == Method::GET;
    let asked = if get || planned.analysis.is_arrow() {
        query_members(request.uri())
    } else {
        None
    };
    if get {
        return match asked {
            Some(asked) => {
                let (parts, _) = request.into_parts();
                answer(&planned, parts, Bytes::new(), asked).await
            }
            None => next.run(request).await,
        };
    }
    let (mut parts, body) = match read_body(request).await {
        Ok(read) => read,
        Err(response) => return *response,
    };
    let taken = match asked {
        Some(asked) => Some((asked, body.clone())),
        None => match take_members(&body) {
            Ok(taken) => taken,
            Err(error) => return error.into_response(),
        },
    };
    match taken {
        Some((asked, rest)) => {
            parts.headers.remove(header::CONTENT_LENGTH);
            answer(&planned, parts, rest, asked).await
        }
        None => next.run(Request::from_parts(parts, Body::from(body))).await,
    }
}

async fn without_plan(State(engine): State<Engine>, request: Request, next: Next) -> Response {
    let (parts, body) = match read_body(request).await {
        Ok(read) => read,
        Err(response) => return *response,
    };
    match take_members(&body) {
        Ok(Some((asked, _))) if asked.scenario.is_some() || asked.plan.is_some() => {
            ApiError::from(ScenarioError::not_supported(engine, None, "")).into_response()
        }
        Err(error) => error.into_response(),
        _ => next.run(Request::from_parts(parts, Body::from(body))).await,
    }
}

async fn answer(planned: &Planned, parts: Parts, body: Bytes, asked: Asked) -> Response {
    let result = match (asked.scenario, asked.plan) {
        (Some(_), Some(_)) => {
            Err(ScenarioError::invalid("a request takes 'scenario' or 'plan', not both").into())
        }
        (Some(scenario), None) => {
            run_scenario(planned, &parts, body, &scenario, &asked.options).await
        }
        (None, Some(plan)) => run_plan(planned, &parts, body, &plan, &asked.options).await,
        // Both are null.
        (None, None) => Ok(planned.call(None, None, &parts, body).await),
    };
    result.unwrap_or_else(IntoResponse::into_response)
}

fn store(state: &ApiState) -> FileStore {
    FileStore::new(state.workspace.paths.state_dir.join("planner"))
}

/// [`resolve_scenario`] for the loaded build of the dataset.
pub(super) fn resolve_scenario_here(
    state: &ApiState,
    value: &Value,
) -> Result<ResolvedScenario, ApiError> {
    let mut resolved = resolve_scenario(&store(state), value)?;
    on_this_build(state, &mut resolved)?;
    Ok(resolved)
}

/// [`resolve_plan`] for the loaded build of the dataset.
pub(super) fn resolve_plan_here(
    state: &ApiState,
    value: &Value,
) -> Result<netweevil_scenario::ResolvedPlan, ApiError> {
    let mut resolved = resolve_plan(&store(state), value)?;
    on_this_build(state, &mut resolved.baseline)?;
    for scenario in &mut resolved.scenarios {
        on_this_build(state, scenario)?;
    }
    Ok(resolved)
}

/// Documents made on another build of the loaded dataset. One that names
/// edges or nodes by id is refused: the ids can stand for other streets now.
/// One that names none applies with a warning.
fn on_this_build(state: &ApiState, scenario: &mut ResolvedScenario) -> Result<(), ApiError> {
    let Ok(runtime) = state.runtime() else {
        return Ok(());
    };
    let loaded = runtime.dataset_manifest.topology_bundle.as_ref();
    let loaded = loaded.map_or("", |bundle| bundle.bundle_id.0.as_str());
    let dataset = &runtime.dataset_manifest.dataset_id.0;
    for made_on in &scenario.made_on {
        if made_on.topology == loaded {
            continue;
        }
        if made_on.names_ids {
            return Err(ScenarioError::Conflict(format!(
                "{} was made on another build of dataset '{dataset}' (topology '{}', loaded \
                 '{loaded}') and names edges or nodes by id; move it to this build first: \
                 POST /v1/planner/check with migrate and save, or `netweevil scenario check \
                 <id> --migrate`",
                made_on.document, made_on.topology
            ))
            .into());
        }
        scenario.warnings.push(format!(
            "{} was made on another build of dataset '{dataset}' (topology '{}'); it names no \
             edge or node ids and applies as it is",
            made_on.document, made_on.topology
        ));
    }
    Ok(())
}

async fn run_scenario(
    planned: &Planned,
    parts: &Parts,
    body: Bytes,
    scenario: &Value,
    options: &PlanOptions,
) -> Result<Response, ApiError> {
    let runtime = planned.state.runtime()?;
    let resolved = resolve_scenario_here(&planned.state, scenario)?;
    if planned.analysis == Analysis::Simulation {
        return simulation::run_on_scenario(&planned.state, &body, resolved, options).await;
    }
    let mut data = Data::of(
        &planned.state,
        &resolved,
        &runtime.topology,
        planned.analysis,
        &body,
    )?;
    let body = data.share.body.take().map_or(body, Bytes::from);
    let input = Input::of(planned.analysis, parts, &body);
    let changes = StreetChanges::of(&resolved, &runtime.topology, &input.engines)?;
    let policy = options.conflicts.unwrap_or_default();
    let mut prepared = prepare(&runtime, &resolved, changes, &input, policy).await?;
    prepared.info.add_data(&data);
    let state = data.state(&planned.state);
    let response = planned.call(state, prepared.network, parts, body).await;
    Ok(describe(response, &prepared.info).await)
}

/// An engine on the network of a scenario, for callers without HTTP.
#[derive(Clone)]
pub struct EngineOnScenario {
    pub engine: Arc<PreparedRoutingEngine>,
    /// What a response says about the scenario, as JSON.
    pub facts: Value,
    /// The network has time rules that the dataset does not have.
    pub has_time_rules: bool,
}

/// The engine of a loaded profile on the network of `scenario`, a reference
/// or a document.
pub(crate) async fn engine_on(
    state: &ApiState,
    scenario: &Value,
    profile_id: &str,
) -> Result<EngineOnScenario, ApiError> {
    let runtime = state.runtime()?;
    let scenario = resolve_scenario_here(state, scenario)?;
    let input = Input {
        text: Bytes::from(profile_id.to_string()),
        ..Input::street()
    };
    let changes = StreetChanges::of(&scenario, &runtime.topology, &input.engines)?;
    let policy = ConflictPolicy::default();
    let prepared = prepare(&runtime, &scenario, changes, &input, policy).await?;
    let network = prepared.network.as_ref().unwrap_or(&runtime);
    let profile = crate::state::resolve_profile(network, Some(profile_id))?;
    let street = network.scenario.as_ref().map(|network| &network.street);
    Ok(EngineOnScenario {
        engine: Arc::clone(&profile.engine),
        facts: serde_json::to_value(&prepared.info).map_err(ScenarioError::internal)?,
        has_time_rules: street.is_some_and(|street| street.has_time_rules),
    })
}

/// What the preparation of a network needs to know about a request.
struct Input {
    engines: Vec<Engine>,
    has_time: bool,
    /// Profiles named in the request, and the default one when a part of
    /// the request can leave it out.
    text: Bytes,
    names_profile: bool,
    /// It also routes on a timetable, which takes no scenario yet.
    uses_transit: bool,
}

impl Input {
    /// The street network alone, for no request in particular.
    fn street() -> Self {
        Self {
            engines: vec![Engine::Street],
            has_time: true,
            text: Bytes::new(),
            names_profile: true,
            uses_transit: false,
        }
    }

    fn of(analysis: Analysis, parts: &Parts, body: &Bytes) -> Self {
        let text = if body.is_empty() {
            Bytes::from(parts.uri.query().unwrap_or("").to_string())
        } else {
            body.clone()
        };
        let nested = matches!(analysis, Analysis::LocationAllocation | Analysis::Vrp);
        let uses_transit = analysis == Analysis::LocationAllocation && uses_transit(body);
        let mut engines = analysis.engines().to_vec();
        engines.extend(uses_transit.then_some(Engine::Transit));
        Self {
            engines,
            uses_transit,
            has_time: states_a_time(&text),
            names_profile: !nested && memmem::find(&text, b"profile_id").is_some(),
            text,
        }
    }

    fn profiles(&self, runtime: &ServiceRuntime) -> Vec<String> {
        runtime
            .profiles
            .keys()
            .filter(|id| {
                (!self.names_profile && **id == runtime.default_profile_id)
                    || memmem::find(&self.text, id.as_bytes()).is_some()
            })
            .cloned()
            .collect()
    }
}

fn uses_transit(body: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct Body {
        request: Modes,
    }
    #[derive(Deserialize)]
    struct Modes {
        #[serde(default)]
        modes: Vec<Mode>,
    }
    #[derive(Deserialize)]
    struct Mode {
        #[serde(default, rename = "type")]
        kind: String,
    }
    serde_json::from_slice::<Body>(body)
        .is_ok_and(|body| body.request.modes.iter().any(|mode| mode.kind == "transit"))
}

/// Whether the request gives a departure or arrival time.
fn states_a_time(body: &[u8]) -> bool {
    [
        &b"\"departure_time"[..],
        b"\"arrive_by\"",
        b"\"start_time\"",
    ]
    .iter()
    .any(|name| {
        memmem::find_iter(body, name).any(|at| {
            let value = body[at + name.len()..]
                .iter()
                .skip_while(|byte| **byte != b':')
                .skip(1)
                .find(|byte| !byte.is_ascii_whitespace());
            value.is_some_and(|byte| *byte != b'n')
        })
    })
}

/// The network of one scenario, ready for a request.
struct Prepared {
    /// `None` when the loaded network gives the result.
    network: Option<Arc<ServiceRuntime>>,
    info: ScenarioInfo,
}

/// What the changes of a scenario did to its network.
#[derive(Clone)]
struct NetworkFacts {
    /// The network, for the places of new edges.
    topology: Arc<netweevil_core::TopologyBundle>,
    changed_edges: usize,
    applied: Vec<AppliedChange>,
    conflicts: Vec<Conflict>,
    warnings: Vec<String>,
}

impl NetworkFacts {
    fn of(network: &ServiceRuntime) -> Self {
        let topology = Arc::clone(&network.topology);
        let network = network.scenario.as_ref();
        let network = network.expect("a scenario network has its changes");
        let street = &network.street;
        let mut edges = network.changed_edges();
        edges.extend(street.traffic.overlay.edges());
        edges.sort_unstable();
        edges.dedup();
        Self {
            topology,
            changed_edges: edges.len(),
            applied: street.applied.clone(),
            conflicts: street.conflicts.clone(),
            warnings: street.warnings.clone(),
        }
    }
}

/// The `scenario` member of a response.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ScenarioInfo {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<u32>,
    /// Equal keys stand for equal networks and equal data.
    key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    at: Option<String>,
    /// The stored documents behind the scenario.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    sources: Vec<Source>,
    /// Edges whose attributes, access, rules or cost differ.
    changed_edges: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    changes: Vec<AppliedChange>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    conflicts: Vec<Conflict>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    inactive: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    not_applicable: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
    /// Time to make the network ready; left out of the body, because equal
    /// requests give equal bodies.
    #[serde(skip)]
    prepare_ms: f64,
    #[serde(skip)]
    cached: bool,
}

impl ScenarioInfo {
    /// The facts that need no look at the network.
    fn of(scenario: &ResolvedScenario, changes: Option<(&StreetChanges, &Input)>) -> Self {
        let mut info = Self {
            id: scenario.id.clone(),
            label: scenario.label.clone(),
            version: scenario.version,
            key: changes
                .map(|(changes, _)| changes.key_hash())
                .unwrap_or_default(),
            at: scenario.at.clone(),
            sources: scenario.sources.clone(),
            changed_edges: 0,
            changes: Vec::new(),
            conflicts: Vec::new(),
            inactive: Vec::new(),
            not_applicable: Vec::new(),
            warnings: scenario.warnings.clone(),
            prepare_ms: 0.0,
            cached: true,
        };
        if let Some((changes, input)) = changes {
            info.inactive.clone_from(&changes.inactive);
            info.not_applicable.clone_from(&changes.not_applicable);
            if !input.has_time {
                // Without a time these wait in the rules of the edges.
                info.inactive.extend(changes.timed().map(str::to_string));
            }
        }
        info
    }

    /// Adds what the changes did. The network can come from another document
    /// with equal changes, so the changes get the names of this one.
    fn add(&mut self, facts: &NetworkFacts, changes: &StreetChanges) {
        self.changed_edges = facts.changed_edges;
        // Facts about the data are there already.
        let data = std::mem::replace(&mut self.changes, facts.applied.clone());
        let data_warnings = std::mem::replace(&mut self.warnings, facts.warnings.clone());
        self.conflicts.clone_from(&facts.conflicts);
        for (applied, change) in self.changes.iter_mut().zip(&changes.changes) {
            let old = std::mem::replace(&mut applied.change, change.origin.clone());
            if old == change.origin {
                continue;
            }
            for conflict in &mut self.conflicts {
                for name in [&mut conflict.winner, &mut conflict.loser] {
                    if *name == old {
                        name.clone_from(&change.origin);
                    }
                }
            }
            for warning in &mut self.warnings {
                *warning = warning.replace(&format!("'{old}'"), &format!("'{}'", change.origin));
            }
        }
        self.changes.extend(data);
        self.warnings.extend(data_warnings);
    }

    /// Adds what the changes of the data did.
    fn add_data(&mut self, data: &Data) {
        if !data.key.is_empty() {
            self.key = key_hash(&format!("{}{}", self.key, data.key));
        }
        self.inactive.extend(data.inactive.iter().cloned());
        self.not_applicable
            .extend(data.share.not_applicable.iter().cloned());
        self.changes.extend(data.share.applied.iter().cloned());
        self.warnings.extend(data.share.warnings.iter().cloned());
    }

    fn header(&self) -> HeaderValue {
        let value = serde_json::json!({
            "id": self.id,
            "version": self.version,
            "key": self.key,
            "changed_edges": self.changed_edges,
            "cached": self.cached,
            "prepare_ms": (self.prepare_ms * 10.0).round() / 10.0,
        });
        HeaderValue::from_str(&value.to_string()).unwrap_or_else(|_| HeaderValue::from_static("{}"))
    }
}

/// Makes the network of a scenario and the engines that the request needs.
async fn prepare(
    runtime: &Arc<ServiceRuntime>,
    scenario: &ResolvedScenario,
    changes: StreetChanges,
    input: &Input,
    policy: ConflictPolicy,
) -> Result<Prepared, ApiError> {
    let started = Instant::now();
    let mut info = ScenarioInfo::of(scenario, Some((&changes, input)));
    if changes.is_empty() {
        return Ok(Prepared {
            network: None,
            info,
        });
    }
    if input.uses_transit {
        return Err(ScenarioError::not_supported(
            Engine::Transit,
            None,
            "location-allocation with a transit mode uses its timetable",
        )
        .into());
    }
    let (network, cached) = runtime.scenarios.network(runtime, &changes).await?;
    let street = &network
        .scenario
        .as_ref()
        .expect("a scenario network has its changes")
        .street;
    if policy == ConflictPolicy::Error
        && let Some(conflict) = street.conflicts.first()
    {
        return Err(ScenarioError::ConflictingChanges(format!(
            "{} and {} set '{}' to different values on {} edges",
            conflict.loser, conflict.winner, conflict.property, conflict.edges
        ))
        .into());
    }
    let worker = Arc::clone(&network);
    let profiles = input.profiles(&network);
    crate::rt::spawn_blocking(move || network::prepare_profiles(&worker, &profiles))
        .await
        .map_err(|error| ApiError::internal(format!("scenario failed: {error}")))?
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    runtime.scenarios.trim();
    info.add(&NetworkFacts::of(&network), &changes);
    info.prepare_ms = started.elapsed().as_secs_f64() * 1000.0;
    info.cached = cached;
    Ok(Prepared {
        network: Some(network),
        info,
    })
}

fn is_json(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|kind| {
            kind.starts_with("application/json") || kind.starts_with("application/geo+json")
        })
}

/// Adds the facts about the scenario to a response: as a header, and as the
/// first member of a JSON object.
async fn describe(response: Response, info: &ScenarioInfo) -> Response {
    let (mut parts, body) = response.into_parts();
    parts.headers.insert(SCENARIO_HEADER, info.header());
    if !is_json(&parts.headers) || !parts.status.is_success() {
        return Response::from_parts(parts, body);
    }
    let body = match axum::body::to_bytes(body, usize::MAX).await {
        Ok(body) => body,
        Err(error) => return ApiError::internal(error.to_string()).into_response(),
    };
    let Some(rest) = body.strip_prefix(b"{") else {
        return Response::from_parts(parts, Body::from(body));
    };
    let info = serde_json::to_vec(info).expect("scenario facts are JSON");
    let mut described = Vec::with_capacity(body.len() + info.len() + 16);
    described.extend_from_slice(b"{\"scenario\":");
    described.extend_from_slice(&info);
    if !rest.trim_ascii_start().starts_with(b"}") {
        described.push(b',');
    }
    described.extend_from_slice(rest);
    parts.headers.remove(header::CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(described))
}

async fn run_plan(
    planned: &Planned,
    parts: &Parts,
    body: Bytes,
    plan: &Value,
    options: &PlanOptions,
) -> Result<Response, ApiError> {
    let resolved = resolve_plan_here(&planned.state, plan)?;
    plan::run(planned, parts, body, &resolved, options, &plan::Unattended)
        .await?
        .into_response(&resolved, planned.analysis, options)
        .await
}
