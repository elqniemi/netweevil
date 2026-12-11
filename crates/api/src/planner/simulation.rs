//! Simulations on scenarios: `POST /v1/simulation/run`, the simulation
//! analysis of a plan, and the runs behind `POST /v1/simulation` with a
//! scenario or a plan.
//!
//! Every scenario runs with the fleets, demand, settings and seeds of the
//! request unless a `simulation` change says otherwise. The runs of a plan
//! share the [`SimulationReference`] of its baseline, so the same link and
//! the same agent have the same random numbers in every scenario.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use netweevil_core::TopologyBundle;
use netweevil_scenario::compare::{Analysis, Difference, Indicator};
use netweevil_scenario::simulation::{
    SimulationView, Spread, apply, change_between, edge_difference, spread,
};
use netweevil_scenario::{
    AppliedChange, ChangeKind, ConflictPolicy, PLAN_SCHEMA, PlannedAnalysis, ResolvedScenario,
    ScenarioError, StreetChanges, convert, key_hash, resolve_plan, resolve_scenario,
};
use netweevil_simulate::{
    RunRecord, SimNetwork, SimulationCommand, SimulationHandle, SimulationReference,
    SimulationResult, SimulationRunner, SimulationScenario, build_link_graph, edge_bins_to_geojson,
    edge_usage_to_geojson,
};
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};
use tokio::sync::Semaphore;

use super::plan::{Answer, Outcome, PlanRun, Unattended, Watch, parallel_scenarios};
use super::{Input, Members, NetworkFacts, PlanOptions, ScenarioInfo, prepare, store};
use crate::error::ApiError;
use crate::simulation::{ExportQuery, render_export};
use crate::state::{ApiState, ServiceRuntime};

const MAX_SEEDS: usize = 100;
/// Simulations that one `POST /v1/simulation` creates. Each holds its network
/// and its results in memory.
const MAX_CREATED: usize = 32;

/// The body of `POST /v1/simulation/run` without the members of the planner.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RunRequest {
    /// The simulation document of the baseline.
    simulation: Value,
    #[serde(default)]
    seeds: Option<Seeds>,
    /// Files for each scenario and seed. Only a job has a place for them.
    #[serde(default)]
    exports: Vec<String>,
    #[serde(default)]
    export_options: ExportOptions,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum Seeds {
    /// This many, from the seed of the document on.
    Count(usize),
    List(Vec<u64>),
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct ExportOptions {
    crs: Option<String>,
    interval_s: Option<f64>,
    timezone: Option<String>,
}

/// Exports of a job: the name and the extension of the file.
const EXPORTS: [(&str, &str); 18] = [
    ("result", "json"),
    ("links-csv", "csv"),
    ("links-geojson", "geojson"),
    ("busy-segments", "geojson"),
    ("congestion", "geojson"),
    ("trajectories-csv", "csv"),
    ("trips-csv", "csv"),
    ("counts-csv", "csv"),
    ("matsim-network", "xml"),
    ("matsim-plans", "xml"),
    ("matsim-events", "xml"),
    ("sumo-nodes", "xml"),
    ("sumo-edges", "xml"),
    ("sumo-routes", "xml"),
    ("sumo-trips", "xml"),
    ("sumo-edge-data", "xml"),
    ("sumo-fcd", "xml"),
    ("traffic", "json"),
];

/// Where a job keeps the runs of one analysis, so that a resumed job does
/// not repeat them.
#[derive(Debug, Clone)]
pub(super) struct RunFiles {
    pub(super) directory: PathBuf,
}

/// One finished run on disk.
#[derive(Serialize, Deserialize)]
struct StoredRun {
    /// Equal keys stand for equal runs.
    key: String,
    scenario: Value,
    record: Box<RawValue>,
    exports: Vec<String>,
}

impl RunFiles {
    fn record(&self, scenario: &str, seed: u64) -> PathBuf {
        self.directory.join(format!("{scenario}-{seed}.run.json"))
    }

    /// The record of an earlier job, when it is of the same run.
    fn stored(&self, scenario: &str, seed: u64, key: &str) -> Option<Box<RawValue>> {
        let text = std::fs::read(self.record(scenario, seed)).ok()?;
        let stored = serde_json::from_slice::<StoredRun>(&text).ok()?;
        (stored.key == key).then_some(stored.record)
    }
}

/// Writes a file so that a stopped job leaves the whole file or none.
pub(super) fn write_whole(path: &Path, bytes: &[u8]) -> Result<(), ApiError> {
    let directory = path.parent().expect("a file has a directory");
    let partial = path.with_extension("partial");
    std::fs::create_dir_all(directory)
        .and_then(|()| std::fs::write(&partial, bytes))
        .and_then(|()| std::fs::rename(&partial, path))
        .map_err(|error| ApiError::internal(format!("writing {}: {error}", path.display())))
}

/// One scenario with its simulation document.
struct Case {
    scenario: ResolvedScenario,
    changes: StreetChanges,
    document: SimulationScenario,
    conflicts: Vec<netweevil_scenario::Conflict>,
}

/// The network of a case, ready for its runs.
struct Ready {
    runner: SimulationRunner,
    topology: Arc<TopologyBundle>,
    facts: Option<NetworkFacts>,
}

/// A request resolved for a list of scenarios, the baseline first.
struct Study {
    runtime: Arc<ServiceRuntime>,
    policy: ConflictPolicy,
    seeds: Vec<u64>,
    exports: Vec<ExportQuery>,
    /// Profiles of the fleets of all scenarios. Every network loads all of
    /// them, because the profiles decide where links end.
    profiles: Vec<String>,
    input: Input,
    scenarios: Vec<ResolvedScenario>,
    /// For each scenario.
    cases: Vec<Result<Case, ApiError>>,
}

impl Study {
    fn open(
        state: &ApiState,
        request: RunRequest,
        scenarios: Vec<ResolvedScenario>,
        policy: ConflictPolicy,
    ) -> Result<Self, ApiError> {
        let runtime = state.runtime()?;
        let exports = exports(&request)?;
        let mut simulation = request.simulation;
        if request
            .exports
            .iter()
            .any(|name| name.starts_with("links-"))
        {
            if simulation["time"]["engine"] != "queue" {
                return Err(ApiError::bad_request(
                    "the link exports need the queue engine (time.engine)",
                ));
            }
            simulation["output"]["link_intervals"] = true.into();
        }
        let cases = scenarios
            .iter()
            .map(|scenario| case(state, &runtime, &simulation, scenario.clone()))
            .collect::<Vec<_>>();
        let mut profiles = BTreeSet::new();
        for case in cases.iter().flatten() {
            profiles.extend(case.document.fleets.iter().map(|f| f.profile_id.clone()));
        }
        profiles.retain(|id| runtime.profiles.contains_key(id));
        let profiles = profiles.into_iter().collect::<Vec<_>>();
        let first = cases.first().and_then(|case| case.as_ref().ok());
        let seeds = seeds(
            request.seeds,
            first.map_or(1, |case| case.document.scenario.seed),
        )?;
        Ok(Self {
            runtime,
            policy,
            seeds,
            exports,
            input: Input {
                engines: Analysis::Simulation.engines().to_vec(),
                // Simulated time has no date: `at` decides about changes
                // with time limits.
                has_time: false,
                text: profiles.join("\n").into(),
                names_profile: true,
                uses_transit: false,
            },
            profiles,
            scenarios,
            cases,
        })
    }

    /// Builds the network of a case and a runner on it.
    async fn ready(
        &self,
        case: &Case,
        reference: Option<&Arc<SimulationReference>>,
    ) -> Result<Ready, ApiError> {
        let network = self.network(case).await?;
        let facts = network.as_ref().map(|network| NetworkFacts::of(network));
        let network = network.unwrap_or_else(|| Arc::clone(&self.runtime));
        let engines = self
            .profiles
            .iter()
            .map(|id| (id.clone(), Arc::clone(&network.profiles[id].engine)))
            .collect::<BTreeMap<_, _>>();
        let topology = Arc::clone(&network.topology);
        let (document, shared) = (case.document.clone(), Arc::clone(&topology));
        // Building the runner compiles the simulation network (CPU bound).
        let runner =
            crate::rt::spawn_blocking(move || SimulationRunner::new(document, shared, engines))
                .await
                .map_err(|error| ApiError::internal(format!("simulation build failed: {error}")))?
                .map_err(|error| ApiError::bad_request(format!("{error:#}")))?
                .keep_agents()
                .portable();
        Ok(Ready {
            runner: match reference {
                Some(reference) => runner.with_reference(Arc::clone(reference)),
                None => runner,
            },
            topology,
            facts,
        })
    }

    async fn network(&self, case: &Case) -> Result<Option<Arc<ServiceRuntime>>, ApiError> {
        let changes = case.changes.clone();
        if self.policy == ConflictPolicy::Error
            && let Some(conflict) = case.conflicts.first()
        {
            return Err(ScenarioError::ConflictingChanges(format!(
                "{} and {} set '{}' to different values",
                conflict.loser, conflict.winner, conflict.property
            ))
            .into());
        }
        let prepared = prepare(
            &self.runtime,
            &case.scenario,
            changes,
            &self.input,
            self.policy,
        )
        .await?;
        Ok(prepared.network)
    }

    /// What a response says about the scenario.
    fn info(&self, case: &Case, facts: Option<&NetworkFacts>) -> ScenarioInfo {
        let mut info = ScenarioInfo::of(&case.scenario, Some((&case.changes, &self.input)));
        if let Some(facts) = facts {
            info.add(facts, &case.changes);
        }
        let changes = case.changes.simulation.iter();
        info.changes.extend(changes.map(|change| AppliedChange {
            change: change.origin.clone(),
            kind: change.kind.name(),
            edges: 0,
            turns: 0,
            items: 0,
            data: Vec::new(),
        }));
        info.conflicts.extend(case.conflicts.iter().cloned());
        info
    }

    /// Everything that decides the numbers of a run, without the names of
    /// the documents: equal runs have equal reproductions.
    fn reproduction(&self, case: &Case, baseline: &Case) -> Value {
        let content = |case: &Case| {
            let document = serde_json::to_string(&case.document).unwrap_or_default();
            json!({"network": case.changes.key_hash(), "simulation": key_hash(&document)})
        };
        let manifest = &self.runtime.dataset_manifest;
        let profiles = self.profiles.iter().map(|id| {
            let document = &self.runtime.profiles[id].document;
            let document = serde_json::to_string(document).unwrap_or_default();
            (id.clone(), key_hash(&document).into())
        });
        json!({
            "software": env!("CARGO_PKG_VERSION"),
            "math": "portable",
            "dataset_id": manifest.dataset_id.0,
            "topology_id": manifest.topology_bundle.as_ref().map(|bundle| &bundle.bundle_id.0),
            "profiles": profiles.collect::<Map<_, _>>(),
            "seeds": self.seeds,
            "network": case.changes.key_hash(),
            // The key is the content of the changes, without their names.
            "changes": serde_json::from_str::<Value>(&case.changes.key)
                .unwrap_or_else(|_| json!([])),
            // Links and agents have the random numbers of this run.
            "reference": content(baseline),
            "simulation": case.document,
        })
    }
}

/// The document of a scenario, checked and with its cell layers read.
fn case(
    state: &ApiState,
    runtime: &ServiceRuntime,
    simulation: &Value,
    scenario: ResolvedScenario,
) -> Result<Case, ApiError> {
    let engines = Analysis::Simulation.engines();
    let mut changes = StreetChanges::of(&scenario, &runtime.topology, engines)?;
    // A simulation takes its demand from its own document, so these say
    // nothing to it; they are listed, not left out in silence.
    let data = scenario.changes.iter().filter(|resolved| {
        use netweevil_scenario::ChangeKind::{Demand, Indoor, Places};
        matches!(resolved.change.kind, Demand(_) | Places(_) | Indoor(_))
    });
    changes
        .not_applicable
        .extend(data.map(|resolved| resolved.origin.clone()));
    let mut patched = simulation.clone();
    let conflicts = apply(&mut patched, &changes.simulation)?;
    let wrong = |error: String| {
        ApiError::from(ScenarioError::invalid(format!(
            "the simulation of scenario '{}': {error}",
            scenario.id
        )))
    };
    let mut document = serde_json::from_value::<SimulationScenario>(patched)
        .map_err(|error| wrong(error.to_string()))?;
    document
        .validate()
        .map_err(|error| wrong(format!("{error:#}")))?;
    let typed = serde_json::to_value(&document).map_err(ScenarioError::internal)?;
    for change in &changes.simulation {
        if let ChangeKind::Simulation(content) = &change.kind
            && let Some(name) = unknown_member(&content.members, &typed)
        {
            return Err(wrong(format!(
                "change '{}' sets '{name}', which a simulation does not have",
                change.origin
            )));
        }
    }
    let directory = state.workspace.paths.cell_layers_dir.clone();
    document
        .resolve_cell_layers(&|layer_id, column| {
            netweevil_h3::CellLayer::load(&directory, layer_id)?.weighted(column)
        })
        .map_err(|error| wrong(format!("{error:#}")))?;
    Ok(Case {
        scenario,
        changes,
        document,
        conflicts,
    })
}

/// A member of a change that the simulation document does not know, such as
/// a misspelled setting.
fn unknown_member(members: &Map<String, Value>, document: &Value) -> Option<String> {
    let is_set = |value: &Value| match value {
        Value::Null => false,
        Value::Array(list) => !list.is_empty(),
        Value::Object(members) => !members.is_empty(),
        _ => true,
    };
    for (name, value) in members {
        let Value::Object(values) = value else {
            continue;
        };
        let id_name = match name.as_str() {
            "fleets" => Some("fleet_id"),
            "zones" => Some("zone_id"),
            _ => None,
        };
        let check = |path: &str, values: &Map<String, Value>, known: &Value| {
            let unknown = values
                .iter()
                .find(|(member, value)| is_set(value) && known.get(member.as_str()).is_none());
            unknown.map(|(member, _)| format!("{path}.{member}"))
        };
        let Some(id_name) = id_name else {
            if let Some(unknown) = check(name, values, &document[name]) {
                return Some(unknown);
            }
            continue;
        };
        for (id, values) in values {
            let items = document[name].as_array().into_iter().flatten();
            let item = items.into_iter().find(|item| item[id_name] == **id);
            if let (Some(item), Value::Object(values)) = (item, values)
                && let Some(unknown) = check(&format!("{name}.{id}"), values, item)
            {
                return Some(unknown);
            }
        }
    }
    None
}

fn seeds(given: Option<Seeds>, first: u64) -> Result<Vec<u64>, ApiError> {
    let seeds = match given {
        None => vec![first],
        Some(Seeds::Count(count)) => (0..count as u64).map(|i| first.wrapping_add(i)).collect(),
        Some(Seeds::List(list)) => list,
    };
    let different = seeds.iter().collect::<BTreeSet<_>>().len();
    if seeds.is_empty() || seeds.len() > MAX_SEEDS || different < seeds.len() {
        return Err(ApiError::bad_request(format!(
            "'seeds' is a number from 1 to {MAX_SEEDS}, or a list of different seeds"
        )));
    }
    Ok(seeds)
}

fn exports(request: &RunRequest) -> Result<Vec<ExportQuery>, ApiError> {
    let options = &request.export_options;
    // A mistake shows before the runs, not after them.
    crate::simulation::parse_crs(options.crs.as_deref(), (0.0, 0.0))?;
    let query = |name: &String| {
        if !EXPORTS.iter().any(|(known, _)| known == name) {
            let known = EXPORTS.map(|(name, _)| name).join(", ");
            return Err(ApiError::bad_request(format!(
                "unknown export '{name}'; known are {known}"
            )));
        }
        Ok(ExportQuery {
            format: name.clone(),
            crs: options.crs.clone(),
            interval_s: options.interval_s,
            timezone: options.timezone.clone(),
        })
    };
    request.exports.iter().map(query).collect()
}

/// Stops a run whose future is dropped, for example when a client leaves.
struct CancelOnDrop(SimulationHandle);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        if !self.0.is_finished() {
            self.0.send(SimulationCommand::Cancel);
        }
    }
}

struct Finished {
    record: RunRecord,
    result: SimulationResult,
    network: Arc<SimNetwork>,
}

/// Runs a simulation to its end. `report` gets the finished share.
async fn run_to_end(
    runner: SimulationRunner,
    watch: &dyn Watch,
    report: impl Fn(f64),
) -> Result<Finished, ApiError> {
    let handle = runner.handle();
    let network = runner.network();
    let guard = CancelOnDrop(handle.clone());
    let task = crate::rt::spawn_blocking(move || runner.run());
    #[cfg(target_family = "wasm")]
    let result = {
        let _ = (watch, &report);
        task.await
    };
    #[cfg(not(target_family = "wasm"))]
    let result = {
        let mut task = std::pin::pin!(task);
        loop {
            let pause = std::time::Duration::from_millis(100);
            match tokio::time::timeout(pause, task.as_mut()).await {
                Ok(result) => break result,
                Err(_) if watch.cancelled() => handle.send(SimulationCommand::Cancel),
                Err(_) => {
                    let status = handle.status();
                    report((status.sim_time_s / status.duration_s.max(1.0)).clamp(0.0, 1.0));
                }
            }
        }
    };
    let result = result
        .map_err(|error| ApiError::internal(format!("simulation task failed: {error}")))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    drop(guard);
    if result.summary.cancelled {
        return Err(cancelled());
    }
    crate::rt::spawn_blocking(move || {
        let record = RunRecord::new(&result, &handle.take_agents(), &network);
        Finished {
            record,
            result,
            network,
        }
    })
    .await
    .map_err(|error| ApiError::internal(format!("simulation task failed: {error}")))
}

fn cancelled() -> ApiError {
    ApiError::conflict("the plan was cancelled")
}

/// Progress over all runs of a plan.
struct Progress<'a> {
    watch: &'a dyn Watch,
    shares: Mutex<Vec<f64>>,
}

impl Progress<'_> {
    fn set(&self, run: usize, share: f64) {
        let (total, done, count) = {
            let mut shares = self.shares.lock().unwrap_or_else(|e| e.into_inner());
            shares[run] = share;
            let done = shares.iter().filter(|share| **share >= 1.0).count();
            let total = shares.iter().sum::<f64>() / shares.len() as f64;
            (total, done, shares.len())
        };
        let message = format!("{done} of {count} simulations finished");
        self.watch.note(total, &message);
    }
}

/// Runs a simulation on every scenario, the baseline first.
pub(super) async fn run(
    state: &ApiState,
    body: &[u8],
    scenarios: Vec<ResolvedScenario>,
    policy: ConflictPolicy,
    watch: &dyn Watch,
) -> Result<PlanRun, ApiError> {
    let request = serde_json::from_slice::<RunRequest>(body)
        .map_err(|error| ApiError::bad_request(format!("simulation request: {error}")))?;
    let files = watch.files();
    if files.is_none() && !request.exports.is_empty() {
        return Err(ApiError::bad_request(
            "'exports' are files of a job: use POST /v1/plans/run, or POST /v1/simulation and the export of each simulation",
        ));
    }
    let study = Study::open(state, request, scenarios, policy)?;
    let baseline = study.cases[0].as_ref().map_err(Clone::clone)?;

    // Scenarios with equal runs share them.
    let mut groups = Vec::<&Case>::new();
    let mut known = HashMap::<(&str, String, usize), usize>::new();
    let mut group_of = Vec::new();
    for (index, case) in study.cases.iter().enumerate() {
        // Files have the name of their scenario.
        let place = if study.exports.is_empty() { 0 } else { index };
        group_of.push(case.as_ref().ok().map(|case| {
            let document = serde_json::to_string(&case.document).unwrap_or_default();
            *known
                .entry((&case.changes.key, document, place))
                .or_insert_with(|| {
                    groups.push(case);
                    groups.len() - 1
                })
        }));
    }

    let first = study.ready(baseline, None).await?;
    let reference = Arc::new(first.runner.reference());
    let first = Arc::new(first);
    let permits = Semaphore::new(parallel_scenarios());
    let count = groups.len() * study.seeds.len();
    let progress = Progress {
        watch,
        shares: Mutex::new(vec![0.0; count]),
    };
    let context = Context {
        study: &study,
        baseline,
        files: files.as_ref(),
        permits: &permits,
        progress: &progress,
    };
    let (context, first, reference) = (&context, &first, &reference);
    let work = groups
        .iter()
        .enumerate()
        .map(|(index, case)| async move { context.runs(index, case, first, reference).await })
        .collect::<Vec<_>>();
    let answers = futures_util::stream::iter(work)
        .buffered(parallel_scenarios())
        .collect::<Vec<_>>()
        .await;
    if watch.cancelled() {
        return Err(cancelled());
    }
    let asked = Bytes::copy_from_slice(body);
    let read_answer = |response| {
        let layers = state.cell_layers();
        Answer::read(Analysis::Simulation, asked.clone(), response, layers)
    };
    let mut read = Vec::new();
    for answer in answers {
        let (response, facts) = match answer {
            Ok((body, facts)) => (json_response(body), facts),
            Err(error) => (error.into_response(), None),
        };
        let answer = read_answer(response).await?;
        read.push((Arc::new(answer), facts));
    }

    let mut outcomes = Vec::new();
    for ((scenario, case), group) in study.scenarios.iter().zip(&study.cases).zip(group_of) {
        outcomes.push(match (case, group) {
            (Ok(case), Some(group)) => {
                let (answer, facts) = &read[group];
                Outcome {
                    id: case.scenario.id.clone(),
                    label: case.scenario.label.clone(),
                    info: study.info(case, facts.as_ref()),
                    answer: Arc::clone(answer),
                    topology: facts.as_ref().map(|facts| Arc::clone(&facts.topology)),
                }
            }
            (Err(error), _) => {
                let response = error.clone().into_response();
                let answer = read_answer(response).await?;
                Outcome {
                    id: scenario.id.clone(),
                    label: scenario.label.clone(),
                    info: ScenarioInfo::of(scenario, None),
                    answer: Arc::new(answer),
                    topology: None,
                }
            }
            (Ok(_), None) => unreachable!("every case has a group"),
        });
    }
    let mut outcomes = outcomes.into_iter();
    Ok(PlanRun {
        baseline: outcomes.next().expect("a plan has a baseline"),
        scenarios: outcomes.collect(),
        analysis: Analysis::Simulation,
        request: serde_json::from_slice(body).unwrap_or_default(),
        runtime: state.runtime()?,
        label: None,
    })
}

struct Context<'a> {
    study: &'a Study,
    baseline: &'a Case,
    files: Option<&'a RunFiles>,
    permits: &'a Semaphore,
    progress: &'a Progress<'a>,
}

impl Context<'_> {
    /// All seeds of one case: the body of the response.
    async fn runs(
        &self,
        index: usize,
        case: &Case,
        first: &Arc<Ready>,
        reference: &Arc<SimulationReference>,
    ) -> Result<(Bytes, Option<NetworkFacts>), ApiError> {
        let study = self.study;
        let id = case.scenario.id.as_str();
        let reproduction = study.reproduction(case, self.baseline);
        let exports = study.exports.iter().map(|export| &export.format);
        let exports = exports.cloned().collect::<Vec<_>>();
        let key = |seed: u64| {
            let mut content = reproduction.clone();
            content["seeds"] = Value::Null;
            key_hash(&json!([content, case.changes.key, seed, exports]).to_string())
        };
        let mut records = study
            .seeds
            .iter()
            .map(|seed| self.files?.stored(id, *seed, &key(*seed)))
            .collect::<Vec<_>>();
        let place = |seed: usize| index * study.seeds.len() + seed;
        for (seed, record) in records.iter().enumerate() {
            if record.is_some() {
                self.progress.set(place(seed), 1.0);
            }
        }
        let facts = if records.iter().all(Option::is_some) {
            let network = study.network(case).await?;
            network.map(|network| NetworkFacts::of(&network))
        } else {
            let own;
            let ready = if index == 0 {
                first.as_ref()
            } else {
                own = study.ready(case, Some(reference)).await?;
                &own
            };
            let missing = study.seeds.iter().enumerate();
            let missing = missing.filter(|(seed, _)| records[*seed].is_none());
            let work = missing
                .map(|(position, &seed)| {
                    let key = key(seed);
                    async move {
                        let _permit = self.permits.acquire().await;
                        if self.progress.watch.cancelled() {
                            return Err(cancelled());
                        }
                        // Complete only when the record is stored.
                        let report =
                            |share: f64| self.progress.set(place(position), share.min(0.99));
                        let runner = ready
                            .runner
                            .with_seed(seed)
                            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
                        let finished = run_to_end(runner, self.progress.watch, report).await?;
                        let record = self
                            .store(case, seed, key, finished, &ready.topology)
                            .await?;
                        self.progress.set(place(position), 1.0);
                        Ok((position, record))
                    }
                })
                .collect::<Vec<_>>();
            let made = futures_util::stream::iter(work)
                .buffer_unordered(parallel_scenarios())
                .collect::<Vec<Result<_, ApiError>>>()
                .await;
            for made in made {
                let (position, record) = made?;
                records[position] = Some(record);
            }
            ready.facts.clone()
        };
        let header = &case.document.scenario;
        let body = serde_json::to_vec(&RunBody {
            simulation: json!({
                "id": header.id, "label": header.label, "engine": case.document.time.engine,
                "duration_s": case.document.time.duration_s,
            }),
            runs: records.into_iter().flatten().collect(),
            reproduction,
        });
        let body = body.map_err(|error| ApiError::internal(error.to_string()))?;
        Ok((body.into(), facts))
    }

    /// Writes the files of a finished run and gives its record.
    async fn store(
        &self,
        case: &Case,
        seed: u64,
        key: String,
        finished: Finished,
        topology: &Arc<TopologyBundle>,
    ) -> Result<Box<RawValue>, ApiError> {
        let Finished {
            record,
            result,
            network,
        } = finished;
        let raw = serde_json::value::to_raw_value(&record)
            .map_err(|error| ApiError::internal(error.to_string()))?;
        let Some(files) = self.files else {
            return Ok(raw);
        };
        let stem = format!("{}-{seed}", case.scenario.id);
        let result = Arc::new(result);
        let mut written = Vec::new();
        for query in &self.study.exports {
            let (result, network) = (Arc::clone(&result), Arc::clone(&network));
            let (topology, query_copy) = (Arc::clone(topology), query.clone());
            let response = crate::rt::spawn_blocking(move || {
                export(&result, &network, &topology, &query_copy)
            })
            .await
            .map_err(|error| ApiError::internal(format!("export task failed: {error}")))??;
            let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .map_err(|error| ApiError::internal(error.to_string()))?;
            let extension = EXPORTS
                .iter()
                .find(|(name, _)| *name == query.format)
                .map_or("txt", |found| found.1);
            let name = format!("{stem}.{}.{extension}", query.format);
            write_whole(&files.directory.join(&name), &bytes)?;
            written.push(name);
        }
        // Last, so that a record stands for a complete run.
        let stored = StoredRun {
            key,
            scenario: json!({
                "id": case.scenario.id, "version": case.scenario.version,
                "key": case.changes.key_hash(), "seed": seed,
            }),
            record: raw,
            exports: written,
        };
        let bytes =
            serde_json::to_vec(&stored).map_err(|error| ApiError::internal(error.to_string()))?;
        write_whole(&files.record(&case.scenario.id, seed), &bytes)?;
        Ok(stored.record)
    }
}

#[derive(Serialize)]
struct RunBody {
    simulation: Value,
    runs: Vec<Box<RawValue>>,
    reproduction: Value,
}

fn json_response(body: Bytes) -> Response {
    let kind = [(axum::http::header::CONTENT_TYPE, "application/json")];
    (StatusCode::OK, kind, Body::from(body)).into_response()
}

fn export(
    result: &SimulationResult,
    network: &SimNetwork,
    topology: &TopologyBundle,
    query: &ExportQuery,
) -> Result<Response, ApiError> {
    let intervals = || {
        let found = result.link_intervals.as_ref();
        found.ok_or_else(|| ApiError::bad_request("the run has no link results"))
    };
    Ok(match query.format.as_str() {
        "result" => axum::Json(result).into_response(),
        "links-csv" => intervals()?.to_csv().into_response(),
        "links-geojson" => {
            let graph = build_link_graph(network);
            axum::Json(intervals()?.to_geojson(&graph, network)).into_response()
        }
        "busy-segments" => {
            axum::Json(edge_usage_to_geojson(&result.edge_usage, network, 1)).into_response()
        }
        "congestion" => {
            axum::Json(edge_bins_to_geojson(&result.edge_bins, network, 0.0)).into_response()
        }
        _ => return render_export(result, network, topology, query),
    })
}

fn unchanged() -> ResolvedScenario {
    ResolvedScenario {
        id: "baseline".into(),
        ..Default::default()
    }
}

/// `POST /v1/simulation/run` without a scenario.
pub(super) async fn run_handler(State(state): State<ApiState>, body: Bytes) -> Response {
    let policy = ConflictPolicy::default();
    match run(&state, &body, vec![unchanged()], policy, &Unattended).await {
        Ok(found) => found.baseline.answer.response(),
        Err(error) => error.into_response(),
    }
}

/// `POST /v1/simulation/run` with `scenario`: the run that the scenario has
/// in a plan with an unchanged baseline.
pub(super) async fn run_on_scenario(
    state: &ApiState,
    body: &[u8],
    scenario: ResolvedScenario,
    options: &PlanOptions,
) -> Result<Response, ApiError> {
    let policy = options.conflicts.unwrap_or_default();
    let request = serde_json::from_slice::<RunRequest>(body)
        .map_err(|error| ApiError::bad_request(format!("simulation request: {error}")))?;
    if !request.exports.is_empty() {
        return Err(ApiError::bad_request(
            "'exports' are files of a job: use POST /v1/plans/run",
        ));
    }
    let study = Study::open(state, request, vec![unchanged(), scenario], policy)?;
    let baseline = study.cases[0].as_ref().map_err(Clone::clone)?;
    let case = study.cases[1].as_ref().map_err(Clone::clone)?;
    let first = Arc::new(study.ready(baseline, None).await?);
    let reference = Arc::new(first.runner.reference());
    let permits = Semaphore::new(parallel_scenarios());
    let progress = Progress {
        watch: &Unattended,
        shares: Mutex::new(vec![0.0; 2 * study.seeds.len()]),
    };
    let context = Context {
        study: &study,
        baseline,
        files: None,
        permits: &permits,
        progress: &progress,
    };
    let (body, facts) = context.runs(1, case, &first, &reference).await?;
    let info = study.info(case, facts.as_ref());
    Ok(super::describe(json_response(body), &info).await)
}

/// What a plan result says about simulations beyond the agents.
pub(super) struct Views {
    baseline: Option<SimulationView>,
    scenarios: Vec<Option<SimulationView>>,
}

impl Views {
    pub(super) fn of(run: &PlanRun) -> Self {
        let read = |outcome: &Outcome| {
            let answer = &outcome.answer;
            answer.status.is_success().then_some(())?;
            SimulationView::read(&answer.body).ok()
        };
        Self {
            baseline: read(&run.baseline),
            scenarios: run.scenarios.iter().map(read).collect(),
        }
    }

    /// Counts the agents that arrived per seed, like the other figures.
    pub(super) fn per_seed(&self, figures: &mut [Indicator]) {
        let seeds = self.baseline.as_ref().map_or(1, |view| view.seeds()) as f64;
        for figure in figures.iter_mut().filter(|f| f.name == "reached_items") {
            let values = figure
                .values
                .iter_mut()
                .flat_map(|value| [&mut value.value, &mut value.change]);
            for number in values.chain([&mut figure.baseline]).flatten() {
                *number /= seeds;
            }
        }
    }

    /// The edges of one scenario against the baseline.
    pub(super) fn edges(&self, scenario: usize, max_items: usize) -> Option<Difference> {
        let (baseline, scenario) = (self.baseline.as_ref()?, self.scenarios[scenario].as_ref()?);
        Some(edge_difference(baseline, scenario, max_items))
    }

    pub(super) fn spread(&self, run: &PlanRun) -> Vec<Spread> {
        let Some(baseline) = &self.baseline else {
            return Vec::new();
        };
        let ids = run.scenarios.iter().map(|outcome| outcome.id.as_str());
        let scenarios = ids.zip(self.scenarios.iter().map(Option::as_ref));
        spread(baseline, &scenarios.collect::<Vec<_>>())
    }
}

/// The runs of an analysis that a job has finished so far.
pub(super) fn finished_runs(files: &RunFiles) -> Vec<Value> {
    #[derive(Deserialize)]
    struct View {
        scenario: Value,
        record: RecordView,
        exports: Vec<String>,
    }
    #[derive(Deserialize)]
    struct RecordView {
        figures: Value,
    }
    let entries = std::fs::read_dir(&files.directory);
    let mut paths = entries
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.to_string_lossy().ends_with(".run.json"))
        .collect::<Vec<_>>();
    paths.sort();
    let read = |path: &PathBuf| {
        let view = serde_json::from_slice::<View>(&std::fs::read(path).ok()?).ok()?;
        let name = path.file_name()?.to_string_lossy().into_owned();
        let mut files = vec![name];
        files.extend(view.exports);
        Some(json!({
            "scenario": view.scenario["id"], "seed": view.scenario["seed"],
            "version": view.scenario["version"],
            "figures": view.record.figures, "files": files,
        }))
    };
    paths.iter().filter_map(read).collect()
}

/// The body of `POST /v1/simulation` with the members of the planner.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct PlannedSimulation {
    simulation: Value,
    #[serde(default)]
    scenario: Option<Value>,
    #[serde(default)]
    plan: Option<Value>,
    #[serde(default)]
    seeds: Option<Seeds>,
    #[serde(default)]
    plan_options: PlanOptions,
}

/// True for the planner form: an object with a `simulation`.
pub(crate) fn is_planned_simulation(body: &[u8]) -> bool {
    memchr::memmem::find(body, b"\"simulation\"").is_some()
        && serde_json::from_slice::<Members<'_>>(body)
            .is_ok_and(|members| members.0.iter().any(|(name, _)| name == "simulation"))
}

/// A simulation that is ready to start.
pub(crate) struct ReadySimulation {
    pub(crate) runner: SimulationRunner,
    pub(crate) topology: Arc<TopologyBundle>,
    /// Id of the simulation document.
    pub(crate) document_id: String,
    /// Scenario, plan, seed and reproduction, for the information about the
    /// simulation.
    pub(crate) facts: Value,
}

/// The simulations of a request with a scenario, a plan or seeds: one for
/// each scenario and seed, the baseline of a plan first.
pub(crate) async fn ready_simulations(
    state: &ApiState,
    request: PlannedSimulation,
) -> Result<Vec<ReadySimulation>, ApiError> {
    let documents = store(state);
    let mut policy = request.plan_options.conflicts;
    let (scenarios, plan) = match (&request.scenario, &request.plan) {
        (Some(_), Some(_)) => {
            let error = "a request takes 'scenario' or 'plan', not both";
            return Err(ScenarioError::invalid(error).into());
        }
        (Some(scenario), None) => (
            vec![unchanged(), resolve_scenario(&documents, scenario)?],
            None,
        ),
        (None, Some(plan)) => {
            let plan = resolve_plan(&documents, plan)?;
            policy = policy.or(Some(plan.conflicts));
            let facts = json!({"id": plan.id, "version": plan.version});
            let scenarios = std::iter::once(plan.baseline).chain(plan.scenarios);
            (scenarios.collect::<Vec<_>>(), Some(facts))
        }
        (None, None) => (vec![unchanged()], None),
    };
    let run = RunRequest {
        simulation: request.simulation,
        seeds: request.seeds,
        exports: Vec::new(),
        export_options: ExportOptions::default(),
    };
    let study = Study::open(state, run, scenarios, policy.unwrap_or_default())?;
    let skipped = usize::from(request.scenario.is_some());
    let count = (study.cases.len() - skipped) * study.seeds.len();
    if count > MAX_CREATED {
        return Err(ApiError::bad_request(format!(
            "the request gives {count} simulations, and the limit is {MAX_CREATED}; use POST /v1/plans/run with the analysis simulation/run"
        )));
    }
    let baseline = study.cases[0].as_ref().map_err(Clone::clone)?;
    let first = study.ready(baseline, None).await?;
    let reference = Arc::new(first.runner.reference());
    let mut first = Some(first);
    let mut result = Vec::new();
    for (index, case) in study.cases.iter().enumerate() {
        let case = case.as_ref().map_err(Clone::clone)?;
        let baseline_runner = first.take().filter(|_| index == 0);
        if index < skipped {
            continue;
        }
        let ready = match baseline_runner {
            Some(ready) => ready,
            None => study.ready(case, Some(&reference)).await?,
        };
        let info = study.info(case, ready.facts.as_ref());
        let reproduction = study.reproduction(case, baseline);
        for &seed in &study.seeds {
            let runner = ready.runner.with_seed(seed);
            result.push(ReadySimulation {
                runner: runner.map_err(|error| ApiError::bad_request(format!("{error:#}")))?,
                topology: Arc::clone(&ready.topology),
                document_id: case.document.scenario.id.clone(),
                facts: json!({
                    "plan": plan, "scenario": info, "seed": seed, "reproduction": reproduction,
                }),
            });
        }
    }
    Ok(result)
}

/// Simulation documents as a plan: the first is the baseline, and each other
/// one becomes a scenario with what it changes.
pub(super) fn plan_of(documents: &[Value]) -> Result<Value, ApiError> {
    let typed = documents
        .iter()
        .map(|document| {
            let typed = serde_json::from_value::<SimulationScenario>(document.clone()).map_err(
                |error| ScenarioError::invalid(format!("a simulation document: {error}")),
            )?;
            typed
                .validate()
                .map_err(|error| ScenarioError::invalid(format!("{error:#}")))?;
            serde_json::to_value(&typed).map_err(ScenarioError::internal)
        })
        .collect::<Result<Vec<_>, ScenarioError>>()?;
    let (Some(base), Some(original)) = (typed.first(), documents.first()) else {
        return Err(ScenarioError::invalid("give at least one simulation document").into());
    };
    let name = |document: &Value| {
        convert::document_id(document["scenario"]["id"].as_str().unwrap_or("simulation"))
    };
    let mut ids = BTreeSet::from(["baseline".to_string()]);
    let scenarios = typed.iter().skip(1).map(|document| {
        let mut id = name(document);
        while !ids.insert(id.clone()) {
            id.push_str("-2");
        }
        let mut scenario = json!({
            "schema": netweevil_scenario::SCENARIO_SCHEMA, "id": id,
        });
        if let Some(label) = document["scenario"]["label"]
            .as_str()
            .filter(|l| !l.is_empty())
        {
            scenario["label"] = label.into();
        }
        let change = change_between(base, document);
        scenario["changes"] = change
            .map(|change| {
                let mut members = change.members;
                members.insert("id".into(), "simulation".into());
                members.insert("kind".into(), "simulation".into());
                Value::Object(members)
            })
            .into_iter()
            .collect();
        scenario
    });
    let scenarios = scenarios.collect::<Vec<_>>();
    let analysis = PlannedAnalysis {
        id: "simulation".into(),
        analysis: Analysis::Simulation.name().into(),
        label: None,
        request: json!({ "simulation": original }),
    };
    Ok(json!({
        "schema": PLAN_SCHEMA,
        "id": name(base),
        "scenarios": scenarios,
        "analyses": [analysis],
    }))
}
