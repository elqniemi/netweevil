//! One analysis on every scenario of a plan, and the comparison.

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use netweevil_scenario::compare::{Analysis, Difference, Indicator, Table, difference, indicators};
use netweevil_scenario::simulation::Spread;
use netweevil_scenario::{ResolvedPlan, ResolvedScenario, ScenarioError, StreetChanges};
use serde::Serialize;
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use super::simulation::{self, RunFiles, Views};
use super::{Input, NetworkFacts, PlanOptions, Planned, ScenarioInfo, is_json, prepare};
use crate::error::ApiError;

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

/// The answer of the handler on one network.
pub(super) struct Answer {
    pub(super) status: StatusCode,
    content_type: Option<HeaderValue>,
    pub(super) body: Bytes,
    table: Option<Table>,
}

/// One scenario of the plan. Scenarios with equal networks share an answer.
pub(super) struct Outcome {
    pub(super) id: String,
    pub(super) label: Option<String>,
    pub(super) info: ScenarioInfo,
    pub(super) answer: Arc<Answer>,
}

pub(super) struct PlanRun {
    pub(super) baseline: Outcome,
    pub(super) scenarios: Vec<Outcome>,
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
    let input = Input::of(planned.analysis, parts, &body)?;
    let policy = options.conflicts.unwrap_or(plan.conflicts);

    // Equal networks answer once. Changes that wait for a time do not count
    // when the request gives none.
    let all = std::iter::once(&plan.baseline).chain(&plan.scenarios);
    let mut groups = Vec::<(&ResolvedScenario, Result<StreetChanges, ScenarioError>)>::new();
    let mut known = HashMap::<String, usize>::new();
    let mut group_of = Vec::new();
    for scenario in all.clone() {
        let changes = StreetChanges::of(scenario, &runtime.topology, &input.engines);
        let group = match &changes {
            Ok(changes) => *known
                .entry(changes.key.clone())
                .or_insert_with(|| groups.len()),
            Err(_) => groups.len(),
        };
        if group == groups.len() {
            groups.push((scenario, changes));
        }
        group_of.push(group);
    }

    let total = groups.len();
    let done = std::sync::atomic::AtomicUsize::new(0);
    let (input, runtime, done) = (&input, &runtime, &done);
    // The futures do nothing until the stream polls them.
    let work = groups
        .into_iter()
        .map(|(scenario, changes)| {
            let body = body.clone();
            async move {
                if watch.cancelled() {
                    return Err(ApiError::conflict("the plan was cancelled"));
                }
                let ready = async { prepare(runtime, scenario, changes?, input, policy).await };
                let (network, response) = match ready.await {
                    Ok(prepared) => {
                        let network = prepared.network.clone();
                        let response = planned.call(prepared.network, parts, body).await;
                        (network, response)
                    }
                    Err(error) => (None, error.into_response()),
                };
                let answer = Answer::read(planned.analysis, response).await?;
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

    let mut outcomes = Vec::new();
    for (scenario, group) in all.zip(group_of) {
        let changes = StreetChanges::of(scenario, &runtime.topology, &input.engines).ok();
        let mut info = ScenarioInfo::of(scenario, changes.as_ref(), input);
        let (answer, facts) = &answers[group];
        if let (Some(facts), Some(changes)) = (facts, &changes) {
            info.add(facts, changes);
        }
        outcomes.push(Outcome {
            id: scenario.id.clone(),
            label: scenario.label.clone(),
            info,
            answer: Arc::clone(answer),
        });
    }
    let mut outcomes = outcomes.into_iter();
    Ok(PlanRun {
        baseline: outcomes.next().expect("a plan has a baseline"),
        scenarios: outcomes.collect(),
    })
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

    pub(super) async fn read(analysis: Analysis, response: Response) -> Result<Self, ApiError> {
        let (parts, body) = response.into_parts();
        let body = axum::body::to_bytes(body, usize::MAX)
            .await
            .map_err(|error| ApiError::internal(error.to_string()))?;
        let text = body.clone();
        let table = if parts.status.is_success() {
            crate::rt::spawn_blocking(move || analysis.table(&text))
                .await
                .map_err(|error| ApiError::internal(error.to_string()))??
        } else {
            None
        };
        // Rejections of the framework are plain text.
        let body = if parts.status.is_success() || is_json(&parts.headers) {
            body
        } else {
            let text = String::from_utf8_lossy(&body);
            serde_json::json!({ "error": text }).to_string().into()
        };
        Ok(Self {
            status: parts.status,
            content_type: parts.headers.get(header::CONTENT_TYPE).cloned(),
            body,
            table,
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
            indicators(baseline, &scenarios)
        });
        let views = (analysis == Analysis::Simulation).then(|| Views::of(self));
        if let Some(views) = &views {
            views.per_seed(&mut figures);
        }
        let mut scenarios = Vec::new();
        for (index, (outcome, table)) in self.scenarios.iter().zip(&tables).enumerate() {
            let compared = baseline
                .as_ref()
                .zip(table.as_ref())
                .map(|(baseline, table)| difference(baseline, table, options.max_differences));
            let mut result = outcome.result(compared, options)?;
            result.edges = views
                .as_ref()
                .and_then(|views| views.edges(index, options.max_differences));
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
            },
            baseline: self.baseline.result(None, options)?,
            scenarios,
            indicators: figures,
            spread,
        };
        let bytes =
            serde_json::to_vec(&document).map_err(|error| ApiError::internal(error.to_string()))?;
        Ok((bytes, summary))
    }

    /// One Arrow stream with the scenario id in the first column.
    pub(super) fn to_arrow(&self) -> Result<Vec<u8>, ApiError> {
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
        netweevil_columnar::join_ipc_streams("scenario", &streams)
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
                self.to_arrow()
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
