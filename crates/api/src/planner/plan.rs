//! One analysis on every scenario of a plan, and the comparison.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use netweevil_core::TopologyBundle;
use netweevil_scenario::charts::{Chart, charts};
use netweevil_scenario::compare::{Analysis, Difference, Indicator, Table, difference, indicators};
use netweevil_scenario::simulation::Spread;
use netweevil_scenario::weighted::{Weighted, Weights, weighted_indicators};
use netweevil_scenario::{ResolvedPlan, ResolvedScenario, ScenarioError, StreetChanges};
use netweevil_transit_network::FeedSelection;
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use super::data::Data;
use super::geometry::{Places, place};
use super::simulation::{self, RunFiles, Views};
use super::transit;
use super::{Input, NetworkFacts, PlanOptions, Planned, ScenarioInfo, is_json, prepare};
use crate::error::ApiError;
use crate::state::{ApiState, CellLayers, ServiceRuntime};

/// Who watches a plan run: nobody, or a job.
pub(super) trait Watch: Sync {
    fn progress(&self, done: usize, total: usize, scenario: &str);
    /// True stops the plan before the next scenario starts.
    fn cancelled(&self) -> bool;
    /// Progress inside long runs: the finished share and what runs now.
    fn note(&self, _share: f64, _message: &str) {}
    /// Where single runs are kept, so that a later job can go on.
    fn files(&self) -> Option<RunFiles> {
        None
    }
}

pub(super) struct Unattended;

impl Watch for Unattended {
    fn progress(&self, _: usize, _: usize, _: &str) {}
    fn cancelled(&self) -> bool {
        false
    }
}

/// One scenario before its network is made.
struct Case {
    changes: StreetChanges,
    data: Data,
    input: Input,
    /// The request of the scenario.
    body: Bytes,
}

impl Case {
    fn of(
        planned: &Planned,
        scenario: &ResolvedScenario,
        runtime: &ServiceRuntime,
        parts: &Parts,
        body: &Bytes,
    ) -> Result<Self, ApiError> {
        let (state, topology) = (&planned.state, &runtime.topology);
        let mut data = Data::of(state, scenario, topology, planned.analysis, body)?;
        let changed = data.share.body.take().map(Bytes::from);
        let body = changed.unwrap_or_else(|| body.clone());
        let input = Input::of(planned.analysis, parts, &body);
        let changes = StreetChanges::of(scenario, topology, &input.engines)?;
        Ok(Self {
            changes,
            data,
            input,
            body,
        })
    }
}

/// The answer of the handler on one network.
pub(super) struct Answer {
    /// The body that the handler got.
    request: Bytes,
    pub(super) status: StatusCode,
    content_type: Option<HeaderValue>,
    pub(super) body: Bytes,
    table: Option<Table>,
    weights: Weights,
}

/// One scenario of the plan. Scenarios with equal networks share an answer.
pub(super) struct Outcome {
    pub(super) id: String,
    pub(super) label: Option<String>,
    pub(super) info: ScenarioInfo,
    pub(super) answer: Arc<Answer>,
    /// The network of a changed scenario.
    pub(super) topology: Option<Arc<TopologyBundle>>,
}

pub(super) struct PlanRun {
    pub(super) baseline: Outcome,
    pub(super) scenarios: Vec<Outcome>,
    pub(super) analysis: Analysis,
    /// The request as it came, without the members of the planner.
    pub(super) request: Box<RawValue>,
    pub(super) runtime: Arc<ServiceRuntime>,
    /// The label of the analysis in the plan.
    pub(super) label: Option<String>,
    /// Vehicles and service of the timetable edits.
    pub(super) fleet: Vec<Indicator>,
}

/// Scenarios that are evaluated at the same time. Large analyses use all
/// processors by themselves; this overlaps their serial parts and the
/// preparation of the next network.
pub(crate) fn parallel_scenarios() -> usize {
    if cfg!(target_family = "wasm") {
        return 1;
    }
    let processors = std::thread::available_parallelism().map_or(1, usize::from);
    (processors / 2).clamp(1, 4)
}

pub(super) async fn run(
    planned: &Planned,
    parts: &Parts,
    body: Bytes,
    plan: &ResolvedPlan,
    options: &PlanOptions,
    watch: &dyn Watch,
) -> Result<PlanRun, ApiError> {
    check_request(planned.analysis, parts, &body)?;
    if planned.analysis == Analysis::Simulation {
        let scenarios = std::iter::once(&plan.baseline).chain(&plan.scenarios);
        let scenarios = scenarios.cloned().collect();
        let policy = options.conflicts.unwrap_or(plan.conflicts);
        return simulation::run(&planned.state, &body, scenarios, policy, watch).await;
    }
    let runtime = planned.state.runtime()?;
    let policy = options.conflicts.unwrap_or(plan.conflicts);

    // Equal networks answer once. Changes that wait for a time do not count
    // when the request gives none.
    let all = std::iter::once(&plan.baseline).chain(&plan.scenarios);
    let mut groups = Vec::<(&ResolvedScenario, Result<Case, ApiError>)>::new();
    let mut known = HashMap::<(String, String), usize>::new();
    let mut group_of = Vec::new();
    let mut infos = Vec::new();
    let mut selections = Vec::new();
    for scenario in all.clone() {
        let case = Case::of(planned, scenario, &runtime, parts, &body);
        let group = match &case {
            Ok(case) => *known
                .entry((case.changes.key.clone(), case.data.key.clone()))
                .or_insert_with(|| groups.len()),
            Err(_) => groups.len(),
        };
        let mut info = ScenarioInfo::of(
            scenario,
            case.as_ref().ok().map(|case| (&case.changes, &case.input)),
        );
        if let Ok(case) = &case {
            info.add_data(&case.data);
        }
        infos.push((info, case.as_ref().ok().map(|case| case.changes.clone())));
        if group == groups.len() {
            let selection = case.as_ref().ok().and_then(|case| {
                let changed = !case.data.transit_edits.is_empty();
                Some((
                    transit::fleet_selection(planned.analysis, &case.body)?,
                    changed,
                ))
            });
            selections.push(selection);
            groups.push((scenario, case));
        }
        group_of.push(group);
    }

    let total = groups.len();
    let done = std::sync::atomic::AtomicUsize::new(0);
    let (runtime, done) = (&runtime, &done);
    // The futures do nothing until the stream polls them.
    let work = groups
        .into_iter()
        .map(|(scenario, case)| {
            async move {
                if watch.cancelled() {
                    return Err(ApiError::conflict("the plan was cancelled"));
                }
                let ready = async {
                    let case = case?;
                    let Case { changes, input, .. } = &case;
                    let network = prepare(runtime, scenario, changes.clone(), input, policy)
                        .await?
                        .network;
                    Ok::<_, ApiError>((case, network))
                };
                let mut layers = planned.state.cell_layers();
                let (network, request, response) = match ready.await {
                    Ok((case, network)) => {
                        let state = case.data.state(&planned.state);
                        if let Some(state) = &state {
                            layers = state.cell_layers();
                        }
                        let request = case.body;
                        let response = planned
                            .call(state, network.clone(), parts, request.clone())
                            .await;
                        (network, request, response)
                    }
                    Err(error) => (None, Bytes::new(), error.into_response()),
                };
                let answer = Answer::read(planned.analysis, request, response, layers).await?;
                // The facts stay when the cache drops the network.
                let facts = network.map(|network| NetworkFacts::of(&network));
                let count = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
                watch.progress(count, total, &scenario.id);
                Ok((Arc::new(answer), facts))
            }
        })
        .collect::<Vec<_>>();
    let answers = futures_util::stream::iter(work)
        .buffered(parallel_scenarios())
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Result<Vec<_>, ApiError>>()?;

    let fleet = fleet(&planned.state, selections, &group_of, plan).await;
    let mut outcomes = Vec::new();
    for ((scenario, group), (mut info, changes)) in all.zip(group_of).zip(infos) {
        let (answer, facts) = &answers[group];
        if let (Some(facts), Some(changes)) = (facts, &changes) {
            info.add(facts, changes);
        }
        outcomes.push(Outcome {
            id: scenario.id.clone(),
            label: scenario.label.clone(),
            info,
            answer: Arc::clone(answer),
            topology: facts.as_ref().map(|facts| Arc::clone(&facts.topology)),
        });
    }
    let mut outcomes = outcomes.into_iter();
    Ok(PlanRun {
        baseline: outcomes.next().expect("a plan has a baseline"),
        scenarios: outcomes.collect(),
        analysis: planned.analysis,
        request: given_request(parts, &body),
        runtime: Arc::clone(runtime),
        label: None,
        fleet,
    })
}

/// The vehicle figures of the timetable edits of each scenario, when one of
/// them changes the timetable. A side whose edits cannot be applied has no
/// figures.
async fn fleet(
    state: &ApiState,
    selections: Vec<Option<((FeedSelection, Option<String>), bool)>>,
    group_of: &[usize],
    plan: &ResolvedPlan,
) -> Vec<Indicator> {
    if !selections.iter().flatten().any(|(_, changed)| *changed) {
        return Vec::new();
    }
    let state = state.clone();
    let figures = crate::rt::spawn_blocking(move || {
        selections
            .into_iter()
            .map(|selection| {
                let ((selection, date), _) = selection?;
                transit::route_figures(&state, &selection, date).ok()
            })
            .collect::<Vec<_>>()
    })
    .await
    .unwrap_or_default();
    let side = |index: usize| figures.get(group_of[index]).and_then(Option::as_ref);
    let Some(baseline) = side(0) else {
        return Vec::new();
    };
    let scenarios = plan
        .scenarios
        .iter()
        .enumerate()
        .filter_map(|(index, scenario)| Some((scenario.id.as_str(), side(index + 1)?)))
        .collect::<Vec<_>>();
    transit::fleet_indicators(baseline, &scenarios)
}

/// The request as `POST /v1/plans/run` takes it; null for an Arrow body.
fn given_request(parts: &Parts, body: &Bytes) -> Box<RawValue> {
    if body.is_empty() {
        let query = axum::extract::Query::<BTreeMap<String, String>>::try_from_uri(&parts.uri);
        let mut query = query.map(|query| query.0).unwrap_or_default();
        query.remove("plan");
        return serde_json::value::to_raw_value(&query).expect("a query is JSON");
    }
    serde_json::from_slice(body).unwrap_or_default()
}

fn check_request(analysis: Analysis, parts: &Parts, body: &Bytes) -> Result<(), ApiError> {
    if !analysis.takes_plan() {
        return Err(ScenarioError::invalid("a map tile takes a scenario, not a plan").into());
    }
    #[derive(serde::Deserialize)]
    struct Query {
        format: Option<String>,
    }
    let format = axum::extract::Query::<Query>::try_from_uri(&parts.uri)
        .ok()
        .and_then(|query| query.0.format);
    let expected = if analysis.is_arrow() { "arrow" } else { "json" };
    if let Some(format) = format.filter(|format| !format.eq_ignore_ascii_case(expected)) {
        return Err(ScenarioError::invalid(format!(
            "a plan gives {expected}, not '{format}'; run the analysis with 'scenario' for other formats"
        ))
        .into());
    }
    #[derive(serde::Deserialize)]
    struct Options {
        #[serde(default, rename = "async")]
        run_async: bool,
        #[serde(default)]
        store_layer: Option<String>,
    }
    if matches!(analysis, Analysis::LocationAllocation | Analysis::Vrp)
        && let Ok(options) = serde_json::from_slice::<Options>(body)
    {
        if options.run_async {
            return Err(ScenarioError::invalid(
                "a plan does not take 'async'; use POST /v1/plans/run for a job",
            )
            .into());
        }
        if options.store_layer.is_some() {
            return Err(ScenarioError::invalid(
                "a plan does not take 'store_layer': its scenarios would write one layer",
            )
            .into());
        }
    }
    Ok(())
}

impl Answer {
    /// The answer as the endpoint gives it without a plan.
    pub(super) fn response(&self) -> Response {
        let kind = [(header::CONTENT_TYPE, "application/json")];
        (self.status, kind, self.body.clone()).into_response()
    }

    pub(super) async fn read(
        analysis: Analysis,
        request: Bytes,
        response: Response,
        layers: CellLayers,
    ) -> Result<Self, ApiError> {
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX)
            .await
            .map_err(|error| ApiError::internal(error.to_string()))?;
        let (text, asked) = (body.clone(), request.clone());
        let (table, weights) = if parts.status.is_success() && !analysis.is_arrow() {
            crate::rt::spawn_blocking(move || {
                let load = |id: &str| {
                    let layer = layers.get(id);
                    layer.map_err(|error| ScenarioError::invalid(format!("{error:#}")))
                };
                let weights = Weights::read(analysis, &asked, &text, &load)?;
                Ok::<_, ScenarioError>((analysis.table(&text)?, weights))
            })
            .await
            .map_err(|error| ApiError::internal(error.to_string()))??
        } else {
            Default::default()
        };
        // Rejections of the framework are plain text.
        let body = if parts.status.is_success() || is_json(&parts.headers) {
            body
        } else {
            let text = String::from_utf8_lossy(&body);
            serde_json::json!({ "error": text }).to_string().into()
        };
        Ok(Self {
            request,
            status: parts.status,
            content_type: parts.headers.get(header::CONTENT_TYPE).cloned(),
            body,
            table,
            weights,
        })
    }

    /// The analysis ran and found no way: a result, not a mistake in the
    /// request.
    fn is_unreachable(&self) -> bool {
        #[derive(serde::Deserialize)]
        struct Failure {
            #[serde(default)]
            diagnostics: Vec<serde::de::IgnoredAny>,
        }
        self.status == StatusCode::BAD_REQUEST
            && serde_json::from_slice::<Failure>(&self.body)
                .is_ok_and(|failure| !failure.diagnostics.is_empty())
    }
}

#[derive(Serialize)]
pub(super) struct PlanFacts<'a> {
    id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    version: Option<u32>,
    analysis: &'static str,
    /// The label of the analysis in a plan document.
    #[serde(skip_serializing_if = "Option::is_none")]
    analysis_label: Option<&'a str>,
}

#[derive(Serialize)]
struct ScenarioResult<'a> {
    id: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<&'a str>,
    status: u16,
    scenario: &'a ScenarioInfo,
    #[serde(skip_serializing_if = "Option::is_none")]
    difference: Option<Difference>,
    /// Edges of a simulation; its `difference` has the agents.
    #[serde(skip_serializing_if = "Option::is_none")]
    edges: Option<Difference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a RawValue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response: Option<&'a RawValue>,
}

#[derive(Serialize)]
struct PlanResult<'a> {
    plan: PlanFacts<'a>,
    baseline: ScenarioResult<'a>,
    scenarios: Vec<ScenarioResult<'a>>,
    indicators: Vec<Indicator>,
    /// The indicators over several seeds of a simulation.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    spread: Vec<Spread>,
    charts: Vec<Chart>,
    rerun: Rerun<'a>,
}

/// Everything that a second run needs: the first four members are a body of
/// `POST /v1/plans/run`.
#[derive(Serialize)]
struct Rerun<'a> {
    analysis: &'static str,
    request: &'a RawValue,
    /// The plan with every change written out.
    plan: Value,
    plan_options: &'a PlanOptions,
    base: RerunBase<'a>,
}

#[derive(Serialize)]
struct RerunBase<'a> {
    software: &'static str,
    dataset_id: &'a str,
    topology: &'a str,
    /// Compilation of each loaded profile.
    profiles: BTreeMap<&'a str, &'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    traffic_set: Option<&'a str>,
}

/// What a job reports about a plan, without the responses.
#[derive(Debug, Clone, Serialize)]
pub(super) struct PlanSummary {
    pub(super) indicators: Vec<Indicator>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) spread: Vec<Spread>,
    pub(super) scenarios: Vec<Map<String, Value>>,
}

impl Outcome {
    fn result(
        &self,
        difference: Option<Difference>,
        options: &PlanOptions,
    ) -> Result<ScenarioResult<'_>, ApiError> {
        // The bytes of the endpoint, without another round of formatting.
        let body = serde_json::from_slice::<&RawValue>(&self.answer.body)
            .map_err(|error| ApiError::internal(error.to_string()))?;
        let failed = !self.answer.status.is_success();
        Ok(ScenarioResult {
            id: &self.id,
            label: self.label.as_deref(),
            status: self.answer.status.as_u16(),
            scenario: &self.info,
            difference,
            edges: None,
            error: failed.then_some(body),
            response: (!failed && options.responses).then_some(body),
        })
    }
}

impl PlanRun {
    /// The error of a request that no network can answer: a mistake in the
    /// request shows on the baseline.
    pub(super) fn mistake(&self) -> Option<(StatusCode, &Bytes)> {
        let answer = &self.baseline.answer;
        (!answer.status.is_success() && !answer.is_unreachable())
            .then_some((answer.status, &answer.body))
    }

    /// The tables of the baseline and the scenarios. An analysis of one item
    /// that found no way counts as that item without a result.
    fn tables(&self) -> (Option<Table>, Vec<Option<Table>>) {
        let like = std::iter::once(&self.baseline)
            .chain(&self.scenarios)
            .find_map(|outcome| outcome.answer.table.as_ref());
        let table = |outcome: &Outcome| {
            outcome.answer.table.clone().or_else(|| {
                like.filter(|_| outcome.answer.is_unreachable())
                    .map(Table::unreached)
            })
        };
        (
            table(&self.baseline),
            self.scenarios.iter().map(table).collect(),
        )
    }

    /// The JSON document of the plan, and its summary.
    pub(super) fn to_json(
        &self,
        plan: &ResolvedPlan,
        analysis: Analysis,
        options: &PlanOptions,
    ) -> Result<(Vec<u8>, PlanSummary), ApiError> {
        let (baseline, tables) = self.tables();
        let mut figures = baseline.as_ref().map_or_else(Vec::new, |baseline| {
            let scenarios = self
                .scenarios
                .iter()
                .zip(&tables)
                .map(|(outcome, table)| (outcome.id.as_str(), table.as_ref()))
                .collect::<Vec<_>>();
            let mut figures = indicators(baseline, &scenarios);
            let others = self
                .scenarios
                .iter()
                .zip(&tables)
                .map(|(outcome, table)| {
                    let weights = &outcome.answer.weights;
                    let side = table.as_ref().map(|table| Weighted { table, weights });
                    (outcome.id.as_str(), side)
                })
                .collect::<Vec<_>>();
            let first = Weighted {
                table: baseline,
                weights: &self.baseline.answer.weights,
            };
            let thresholds = &options.thresholds_s;
            figures.extend(weighted_indicators(analysis, first, &others, thresholds));
            figures.extend(self.fleet.iter().cloned());
            figures
        });
        let views = (analysis == Analysis::Simulation).then(|| Views::of(self));
        if let Some(views) = &views {
            views.per_seed(&mut figures);
        }
        let named = self
            .scenarios
            .iter()
            .zip(&tables)
            .map(|(outcome, table)| (outcome.id.as_str(), table.as_ref()))
            .collect::<Vec<_>>();
        let charts = charts(&figures, baseline.as_ref(), &named);
        let places = |outcome: &Outcome| {
            Places::read(analysis, &outcome.answer.request, &outcome.answer.body)
        };
        let base_places = (options.geometry == Some(true)).then(|| places(&self.baseline));
        let topology = |outcome: &Outcome| {
            let own = outcome.topology.as_ref();
            Arc::clone(own.unwrap_or(&self.runtime.topology))
        };
        let base_topology = topology(&self.baseline);
        let mut scenarios = Vec::new();
        for (index, (outcome, table)) in self.scenarios.iter().zip(&tables).enumerate() {
            let own = topology(outcome);
            let topologies = [base_topology.as_ref(), own.as_ref()];
            let placed = |mut found: Difference| {
                if let Some(base_places) = &base_places {
                    place(&mut found, topologies, base_places, &places(outcome));
                }
                found
            };
            let compared = baseline
                .as_ref()
                .zip(table.as_ref())
                .map(|(baseline, table)| {
                    placed(difference(baseline, table, options.max_differences))
                });
            let mut result = outcome.result(compared, options)?;
            result.edges = views
                .as_ref()
                .and_then(|views| views.edges(index, options.max_differences))
                .map(placed);
            scenarios.push(result);
        }
        let spread = views.map_or_else(Vec::new, |views| views.spread(self));
        let summary = PlanSummary {
            indicators: figures.clone(),
            spread: spread.clone(),
            scenarios: scenarios
                .iter()
                .map(|scenario| {
                    let mut line = Map::new();
                    line.insert("id".into(), scenario.id.into());
                    line.insert("status".into(), scenario.status.into());
                    if let Some(found) = &scenario.difference {
                        for (name, count) in [
                            ("compared", found.compared),
                            ("changed", found.changed),
                            ("gained", found.gained),
                            ("lost", found.lost),
                        ] {
                            line.insert(name.into(), count.into());
                        }
                    }
                    line
                })
                .collect(),
        };
        let document = PlanResult {
            plan: PlanFacts {
                id: &plan.id,
                label: plan.label.as_deref(),
                version: plan.version,
                analysis: analysis.name(),
                analysis_label: self.label.as_deref(),
            },
            baseline: self.baseline.result(None, options)?,
            scenarios,
            indicators: figures,
            spread,
            charts,
            rerun: self.rerun(plan, options),
        };
        let bytes =
            serde_json::to_vec(&document).map_err(|error| ApiError::internal(error.to_string()))?;
        Ok((bytes, summary))
    }

    fn rerun<'a>(&'a self, plan: &ResolvedPlan, options: &'a PlanOptions) -> Rerun<'a> {
        let runtime = &self.runtime;
        let manifest = &runtime.dataset_manifest;
        let topology = manifest.topology_bundle.as_ref();
        let traffic = runtime.traffic.as_ref();
        Rerun {
            analysis: self.analysis.name(),
            request: &self.request,
            plan: plan.to_document(),
            plan_options: options,
            base: RerunBase {
                software: concat!("netweevil ", env!("CARGO_PKG_VERSION")),
                dataset_id: &manifest.dataset_id.0,
                topology: topology.map_or("", |bundle| bundle.bundle_id.0.as_str()),
                profiles: runtime
                    .profiles
                    .iter()
                    .map(|(id, profile)| (id.as_str(), profile.manifest.compile_id.as_str()))
                    .collect(),
                traffic_set: traffic
                    .and_then(|traffic| traffic.service.historical())
                    .map(|historical| historical.traffic_id()),
            },
        }
    }

    /// One Arrow stream with the scenario id in the first column. What a
    /// second run needs is in the metadata `netweevil.rerun` of the schema.
    pub(super) fn to_arrow(
        &self,
        plan: &ResolvedPlan,
        options: &PlanOptions,
    ) -> Result<Vec<u8>, ApiError> {
        let outcomes = std::iter::once(&self.baseline).chain(&self.scenarios);
        let mut streams = Vec::new();
        for outcome in outcomes {
            if !outcome.answer.status.is_success() {
                // A table has no place for an error of one scenario.
                let message = serde_json::from_slice::<Value>(&outcome.answer.body)
                    .ok()
                    .and_then(|body| Some(body.get("error")?.as_str()?.to_string()))
                    .unwrap_or_else(|| outcome.answer.status.to_string());
                return Err(ApiError::bad_request(format!(
                    "scenario '{}': {message}",
                    outcome.id
                )));
            }
            streams.push((outcome.id.as_str(), outcome.answer.body.as_ref()));
        }
        let rerun = serde_json::to_string(&self.rerun(plan, options))
            .map_err(|error| ApiError::internal(error.to_string()))?;
        let metadata = [("netweevil.rerun", rerun)];
        netweevil_columnar::join_ipc_streams("scenario", &streams, &metadata)
            .map_err(|error| ApiError::internal(format!("{error:#}")))
    }

    fn content_type(&self) -> Option<&HeaderValue> {
        self.baseline.answer.content_type.as_ref()
    }

    pub(super) async fn into_response(
        self,
        plan: &ResolvedPlan,
        analysis: Analysis,
        options: &PlanOptions,
    ) -> Result<Response, ApiError> {
        if let Some((status, body)) = self.mistake() {
            let kind = [(header::CONTENT_TYPE, "application/json")];
            return Ok((status, kind, body.clone()).into_response());
        }
        let content_type = match self.content_type() {
            Some(found) if analysis.is_arrow() => found.clone(),
            _ => HeaderValue::from_static("application/json"),
        };
        let (plan, options) = (plan.clone(), options.clone());
        let body = crate::rt::spawn_blocking(move || {
            if analysis.is_arrow() {
                self.to_arrow(&plan, &options)
            } else {
                self.to_json(&plan, analysis, &options)
                    .map(|(body, _)| body)
            }
        })
        .await
        .map_err(|error| ApiError::internal(error.to_string()))??;
        Ok(([(header::CONTENT_TYPE, content_type)], Body::from(body)).into_response())
    }
}
