//! Scenarios and plans on the command line: `--scenario` and `--plan` of the
//! analyses, `netweevil scenario` for the documents, and `netweevil plan` for
//! runs, reports and exports.
//!
//! The work happens in the API crate, loaded into this process
//! ([`Service`]): a scenario gives the engine that an analysis runs on, and
//! a plan goes through the endpoint of the analysis.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand, ValueEnum};
use netweevil_api::EngineOnScenario;
use netweevil_api::embed::{Service, ServiceOptions};
use netweevil_persist::{WorkspacePaths, write_json};
use netweevil_profile::load_profile;
use netweevil_query::{
    AnalysisKind, PreparedRoutingEngine, load_experiment, load_od_pairs, load_point_set,
    load_route_request, load_service_area_request,
};
use netweevil_report::plan::{PlanFormat, PlanResult, PlanTableKind, render_plan_html, write_plan};
use netweevil_scenario::convert::{StudyAnalysis, study_plan};
use netweevil_scenario::{DocumentKind, parse_text};
use netweevil_simulate::load_scenario;
use serde_json::{Value, json};

/// The network of an analysis.
#[derive(Args, Debug, Clone, Default)]
pub(crate) struct PlannerArgs {
    /// Run on the network of a scenario: the id (`id` or `id@version`) of a
    /// stored one, or a scenario file (JSON/YAML).
    #[arg(long, value_name = "ID_OR_FILE")]
    pub(crate) scenario: Option<PathBuf>,
    /// Run the baseline and each scenario of a plan and compare them: the id
    /// of a stored plan, or a plan file (JSON/YAML). Writes JSON.
    #[arg(long, value_name = "ID_OR_FILE", conflicts_with = "scenario")]
    pub(crate) plan: Option<PathBuf>,
}

/// The analysis that a command is about to run.
pub(crate) struct Call<'a> {
    pub(crate) dataset: &'a str,
    /// The first one is the default.
    pub(crate) profiles: &'a [PathBuf],
    /// Path of the endpoint without `/v1/`.
    pub(crate) analysis: &'a str,
    /// Traffic set that a plan loads.
    pub(crate) traffic: Option<&'a str>,
    pub(crate) out: Option<&'a Path>,
}

/// The scenario of this process. A command runs one analysis, so the loaders
/// of the analyses look here instead of passing it through every function.
static SELECTED: OnceLock<Selected> = OnceLock::new();

struct Selected {
    service: Service,
    scenario: Value,
}

impl PlannerArgs {
    /// Prepares the scenario, or runs the plan. Returns whether the command
    /// is done. `body` gives the request body of the endpoint.
    pub(crate) fn start(
        &self,
        paths: &WorkspacePaths,
        call: &Call<'_>,
        body: impl FnOnce() -> Result<Value>,
    ) -> Result<bool> {
        if let Some(plan) = &self.plan {
            run_analysis(paths, call, &read_document(plan)?, body()?)?;
            return Ok(true);
        }
        let Some(scenario) = &self.scenario else {
            return Ok(false);
        };
        let scenario = read_document(scenario)?;
        if is_overlay(&scenario) {
            return Ok(false);
        }
        let service = open(paths, call.dataset, call.profiles, None)?;
        let selected = SELECTED.set(Selected { service, scenario });
        ensure!(selected.is_ok(), "a command takes one scenario");
        Ok(false)
    }

    /// The scenario file when it is a temporal overlay, the older form that
    /// goes into the request.
    pub(crate) fn overlay(&self) -> Result<Option<&Path>> {
        Ok(match &self.scenario {
            Some(path) if is_overlay(&read_document(path)?) => Some(path),
            _ => None,
        })
    }
}

/// A transit analysis with `--scenario` or `--plan`. It goes through the
/// endpoint in this process, with the feeds `feed_ids` and those that the
/// `feeds` changes of the documents add. Writes the response, or the plan
/// result, as JSON. `false` without either option.
pub(crate) fn run_transit(
    planner: &PlannerArgs,
    paths: &WorkspacePaths,
    target: &Call<'_>,
    mut feed_ids: Vec<String>,
    mut body: Value,
) -> Result<bool> {
    let (document, member) = match (&planner.scenario, &planner.plan) {
        (Some(scenario), _) => (read_document(scenario)?, "scenario"),
        (None, Some(plan)) => (read_document(plan)?, "plan"),
        (None, None) => return Ok(false),
    };
    added_feeds(&document, &mut feed_ids);
    feed_ids.sort();
    feed_ids.dedup();
    let (default, others) = target.profiles.split_first().context(
        "a transit analysis on a scenario runs on a street dataset: give --street-dataset and --street-profile",
    )?;
    let service = Service::open(&ServiceOptions {
        root: paths.root.clone(),
        dataset_id: Some(target.dataset.to_string()),
        default_profile: Some(default.clone()),
        profiles: others.to_vec(),
        transit_feeds: feed_ids,
        ..Default::default()
    })?;
    if member == "plan" {
        run_plan_on(&service, paths, target, &document, body)?;
        return Ok(true);
    }
    body["scenario"] = document;
    let uri = format!("/v1/{}", target.analysis);
    let bytes = call(&service, "POST", &uri, Some(&body))?;
    let response = serde_json::from_slice::<Value>(&bytes).context("reading the response")?;
    let facts = &response["scenario"];
    println!(
        "scenario {}: {} changed edges",
        facts["id"], facts["changed_edges"]
    );
    for member in ["inactive", "not_applicable", "warnings"] {
        for note in facts[member].as_array().into_iter().flatten() {
            println!("{}: {note}", member.replace('_', " "));
        }
    }
    let out = target.out.map(Path::to_path_buf).unwrap_or_else(|| {
        let id = facts["id"].as_str().unwrap_or("scenario");
        paths
            .runs_dir
            .join(format!("{}-{id}.json", target.analysis))
    });
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&out, bytes).with_context(|| format!("writing {}", out.display()))?;
    println!("result written to {}", out.display());
    Ok(true)
}

/// Feeds that the `feeds` changes written out in `document` add.
fn added_feeds(document: &Value, feeds: &mut Vec<String>) {
    match document {
        Value::Object(members) => {
            if members.get("kind").and_then(Value::as_str) == Some("feeds") {
                for member in ["add", "replace"] {
                    let ids = members.get(member).and_then(Value::as_array);
                    feeds.extend(
                        ids.into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .map(str::to_owned),
                    );
                }
            }
            members.values().for_each(|value| added_feeds(value, feeds));
        }
        Value::Array(items) => items.iter().for_each(|item| added_feeds(item, feeds)),
        _ => {}
    }
}

/// The engine of a profile on the network of `--scenario`, or `None` without
/// one. Tells on the terminal what the scenario changes.
pub(crate) fn engine_on_scenario(profile_id: &str) -> Result<Option<EngineOnScenario>> {
    let Some(selected) = SELECTED.get() else {
        return Ok(None);
    };
    let made = selected
        .service
        .engine_on_scenario(&selected.scenario, profile_id)?;
    let facts = &made.facts;
    println!(
        "scenario {}: {} changed edges",
        facts["id"], facts["changed_edges"]
    );
    for member in ["inactive", "not_applicable", "warnings"] {
        for note in facts[member].as_array().into_iter().flatten() {
            println!("{}: {note}", member.replace('_', " "));
        }
    }
    Ok(Some(made))
}

/// The engine for an analysis, when the inputs of the dataset are loaded.
pub(crate) fn scenario_or(
    profile_id: &str,
    base: impl FnOnce() -> Result<PreparedRoutingEngine>,
) -> Result<Arc<PreparedRoutingEngine>> {
    Ok(match engine_on_scenario(profile_id)? {
        Some(made) => made.engine,
        None => Arc::new(base()?),
    })
}

/// The scenario for the run manifest.
pub(crate) fn selected_scenario() -> Option<&'static Value> {
    SELECTED.get().map(|selected| &selected.scenario)
}

/// A reference as a string, or the document in a file.
pub(crate) fn read_document(path: &Path) -> Result<Value> {
    if !path.is_file() {
        let text = path.to_str().context("the id is not valid text")?;
        ensure!(
            path.extension()
                .is_none_or(|e| !["json", "yml", "yaml"].iter().any(|known| e == *known)),
            "reading {}: no such file",
            path.display()
        );
        return Ok(text.into());
    }
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    parse_text(&text).with_context(|| format!("parsing {}", path.display()))
}

fn is_overlay(document: &Value) -> bool {
    document.get("features").is_some() && document.get("schema").is_none()
}

pub(crate) fn open(
    paths: &WorkspacePaths,
    dataset: &str,
    profiles: &[PathBuf],
    traffic: Option<String>,
) -> Result<Service> {
    let (default, others) = profiles.split_first().context("give --profile")?;
    Service::open(&ServiceOptions {
        root: paths.root.clone(),
        dataset_id: Some(dataset.to_string()),
        default_profile: Some(default.clone()),
        profiles: others.to_vec(),
        traffic,
        ..Default::default()
    })
}

/// Calls an endpoint in this process and gives its body.
pub(crate) fn call(
    service: &Service,
    method: &str,
    uri: &str,
    body: Option<&Value>,
) -> Result<Vec<u8>> {
    let bytes = body.map(serde_json::to_vec).transpose()?;
    let reply = service.request(
        method,
        uri,
        Some("application/json"),
        bytes.unwrap_or_default(),
    )?;
    if !(200..300).contains(&reply.status) {
        let text = String::from_utf8_lossy(&reply.body);
        let message = serde_json::from_slice::<Value>(&reply.body)
            .ok()
            .and_then(|body| body["error"].as_str().map(str::to_string));
        bail!("{}", message.unwrap_or_else(|| text.into_owned()));
    }
    Ok(reply.body)
}

pub(crate) fn call_json(
    service: &Service,
    method: &str,
    uri: &str,
    body: Option<&Value>,
) -> Result<Value> {
    serde_json::from_slice(&call(service, method, uri, body)?).context("reading the response")
}

/// Runs one analysis for a plan and writes the comparison.
fn run_analysis(
    paths: &WorkspacePaths,
    target: &Call<'_>,
    plan: &Value,
    body: Value,
) -> Result<()> {
    let traffic = target.traffic.map(str::to_string);
    let service = open(paths, target.dataset, target.profiles, traffic)?;
    run_plan_on(&service, paths, target, plan, body)
}

/// [`run_analysis`] on a service that is open.
fn run_plan_on(
    service: &Service,
    paths: &WorkspacePaths,
    target: &Call<'_>,
    plan: &Value,
    mut body: Value,
) -> Result<()> {
    if let Some(out) = target.out {
        ensure!(
            out.extension().is_some_and(|e| e == "json"),
            "a plan result is JSON; use a .json --out path instead of {}",
            out.display()
        );
    }
    body["plan"] = plan.clone();
    // Reports and exports of the result draw maps.
    body["plan_options"] = json!({ "geometry": true });
    let uri = format!("/v1/{}", target.analysis);
    let bytes = call(service, "POST", &uri, Some(&body))?;
    let result = PlanResult::from_slice(&bytes)?;
    print_figures(&result);
    let out = target.out.map(Path::to_path_buf).unwrap_or_else(|| {
        paths.runs_dir.join(format!(
            "plan-{}-{}.json",
            result.plan.id,
            target.analysis.replace('/', "-")
        ))
    });
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(&out, bytes).with_context(|| format!("writing {}", out.display()))?;
    println!("plan result written to {}", out.display());
    Ok(())
}

fn print_figures(result: &PlanResult) {
    for scenario in &result.scenarios {
        match (&scenario.difference, &scenario.error) {
            (Some(found), _) => println!(
                "scenario '{}': {} of {} items changed, {} gained, {} lost",
                scenario.id, found.changed, found.compared, found.gained, found.lost
            ),
            (None, Some(error)) => println!(
                "scenario '{}' failed ({}): {}",
                scenario.id, scenario.status, error["error"]
            ),
            (None, None) => println!("scenario '{}': no comparison", scenario.id),
        }
    }
    for indicator in &result.indicators {
        let values = indicator
            .values
            .iter()
            .map(|value| match value.change {
                Some(change) => format!("{} {change:+.2}", value.scenario),
                None => format!("{} -", value.scenario),
            })
            .collect::<Vec<_>>();
        let unit = match indicator.unit.as_str() {
            "" => String::new(),
            unit => format!(" [{unit}]"),
        };
        println!(
            "{}{unit}: baseline {}, {}",
            indicator.title(),
            indicator
                .baseline
                .map_or("-".into(), |value| format!("{value:.2}")),
            values.join(", ")
        );
    }
    for spread in &result.spread {
        for value in &spread.values {
            let change = &value.change;
            if change.mean == 0.0 && change.sd == 0.0 {
                continue;
            }
            println!(
                "{} over {} seeds, scenario '{}': {:+.2}, 95% from {:+.2} to {:+.2}, {}{}",
                spread.name,
                spread.seeds,
                value.scenario,
                change.mean,
                change.low_95,
                change.high_95,
                if change.p_value < 0.001 {
                    "p < 0.001".to_string()
                } else {
                    format!("p = {:.3}", change.p_value)
                },
                if change.significant {
                    ""
                } else {
                    " (not significant)"
                },
            );
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum KindArg {
    Part,
    Scenario,
    Plan,
    Edits,
}

impl KindArg {
    fn kind(self) -> DocumentKind {
        match self {
            Self::Part => DocumentKind::Part,
            Self::Scenario => DocumentKind::Scenario,
            Self::Plan => DocumentKind::Plan,
            Self::Edits => DocumentKind::Edits,
        }
    }
}

/// The dataset to compare documents with.
#[derive(Args, Debug)]
pub(crate) struct DatasetArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    pub(crate) dataset: String,
    /// Routing profile file (YAML or TOML). Repeat it for more profiles;
    /// the first is the default.
    #[arg(long, required = true)]
    pub(crate) profile: Vec<PathBuf>,
}

#[derive(Subcommand, Debug)]
pub(crate) enum ScenarioCommand {
    /// List the stored parts, scenarios, plans and edit logs.
    List {
        /// Only documents of this kind.
        #[arg(long, value_enum)]
        kind: Option<KindArg>,
    },
    /// Print a stored document.
    Show {
        /// Id of the document (`id` or `id@version`).
        id: String,
        #[arg(long, value_enum, default_value = "scenario")]
        kind: KindArg,
    },
    /// Store a part, scenario or plan file as a new version.
    Save {
        /// Document (JSON/YAML) with its `schema`.
        file: PathBuf,
        /// Fail when another version than this one is the newest; 0 for a
        /// new document.
        #[arg(long)]
        expected_version: Option<u32>,
        /// Name of the person who saves this version.
        #[arg(long)]
        author: Option<String>,
        /// Reason for this version.
        #[arg(long)]
        comment: Option<String>,
        /// Dataset that the document belongs to, with `--profile`. Edge ids
        /// in the document can then follow an update of the dataset.
        #[arg(long, requires = "profile")]
        dataset: Option<String>,
        /// Routing profile file that loads with `--dataset`.
        #[arg(long)]
        profile: Vec<PathBuf>,
    },
    /// Delete all versions of a document.
    Delete {
        /// Id of the document.
        id: String,
        #[arg(long, value_enum, default_value = "scenario")]
        kind: KindArg,
        /// Delete it although other documents use it.
        #[arg(long)]
        force: bool,
    },
    /// Write a document and everything it uses to one file.
    Export {
        /// Id of the document (`id` or `id@version`).
        id: String,
        #[arg(long, value_enum, default_value = "scenario")]
        kind: KindArg,
        /// Bundle file (JSON).
        #[arg(long)]
        out: PathBuf,
    },
    /// Store the documents of an exported file.
    Import {
        /// Bundle file that `scenario export` wrote.
        file: PathBuf,
    },
    /// Compare a document with a dataset, for example after an update.
    Check {
        /// Id of a stored document, or a file.
        document: PathBuf,
        #[arg(long, value_enum, default_value = "scenario")]
        kind: KindArg,
        #[command(flatten)]
        dataset: DatasetArgs,
        /// Store new versions with the edge ids of the dataset.
        #[arg(long)]
        migrate: bool,
        /// Report (JSON). Omit it to print the report.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Show which edges a scenario, or each scenario of a plan, changes.
    Resolve {
        /// Id of a stored document, or a file.
        document: PathBuf,
        /// `scenario` or `plan`.
        #[arg(long, value_enum, default_value = "scenario")]
        kind: KindArg,
        #[command(flatten)]
        dataset: DatasetArgs,
        /// List the ids of the changed edges.
        #[arg(long)]
        edges: bool,
    },
    /// Make a planner document from an overlay, a scenario batch, a study, a
    /// simulation scenario or a GTFS editor scenario.
    Convert {
        /// Overlay file, `scenario-batch` request, `experiment` study,
        /// simulation scenario or GTFS editor scenario.
        file: PathBuf,
        /// A simulation scenario that becomes a scenario of the plan, with
        /// what it changes of the first file. Repeat it for more.
        #[arg(long = "variant")]
        variants: Vec<PathBuf>,
        /// Profile id for the analyses of a scenario batch.
        #[arg(long)]
        profile_id: Option<String>,
        /// Planner document (JSON).
        #[arg(long)]
        out: PathBuf,
    },
}

/// Opens the store without a dataset.
pub(crate) fn documents(paths: &WorkspacePaths) -> Result<Service> {
    Service::open(&ServiceOptions {
        root: paths.root.clone(),
        ..Default::default()
    })
}

pub(crate) fn print_json(value: &Value) -> Result<()> {
    println!("{}", serde_json::to_string_pretty(value)?);
    Ok(())
}

/// A reference as a path segment; ids have no character that needs escapes.
fn uri(kind: KindArg, id: &str) -> Result<String> {
    let reference = netweevil_scenario::Reference::parse(id)?;
    let plural = kind.kind().plural();
    Ok(match reference.version {
        Some(version) => format!("/v1/planner/{plural}/{}?version={version}", reference.id),
        None => format!("/v1/planner/{plural}/{}", reference.id),
    })
}

pub(crate) fn scenario_command(paths: &WorkspacePaths, command: ScenarioCommand) -> Result<()> {
    match command {
        ScenarioCommand::List { kind } => {
            let service = documents(paths)?;
            let kinds = match kind {
                Some(kind) => vec![kind],
                None => vec![
                    KindArg::Part,
                    KindArg::Scenario,
                    KindArg::Plan,
                    KindArg::Edits,
                ],
            };
            for kind in kinds {
                let uri = format!("/v1/planner/{}", kind.kind().plural());
                let list = call_json(&service, "GET", &uri, None)?;
                for document in list.as_array().into_iter().flatten() {
                    println!(
                        "{} {} version {}{}",
                        kind.kind().singular(),
                        document["id"].as_str().unwrap_or_default(),
                        document["version"],
                        document["label"]
                            .as_str()
                            .map_or(String::new(), |label| format!(": {label}")),
                    );
                }
            }
            Ok(())
        }
        ScenarioCommand::Show { id, kind } => {
            let service = documents(paths)?;
            print_json(&call_json(&service, "GET", &uri(kind, &id)?, None)?)
        }
        ScenarioCommand::Save {
            file,
            expected_version,
            author,
            comment,
            dataset,
            profile,
        } => {
            let document = read_file(&file)?;
            let kind = DocumentKind::of(&document)
                .context("the file has no planner `schema`, such as \"netweevil.scenario/1\"")?;
            let service = match &dataset {
                Some(dataset) => open(paths, dataset, &profile, None)?,
                None => documents(paths)?,
            };
            let body = json!({
                "document": document, "expected_version": expected_version,
                "author": author, "comment": comment,
            });
            let uri = format!("/v1/planner/{}", kind.plural());
            let saved = call_json(&service, "POST", &uri, Some(&body))?;
            println!(
                "stored {} '{}' version {}",
                kind.singular(),
                saved["id"].as_str().unwrap_or_default(),
                saved["version"]
            );
            Ok(())
        }
        ScenarioCommand::Delete { id, kind, force } => {
            let uri = format!("{}?force={force}", uri(kind, &id)?);
            call(&documents(paths)?, "DELETE", &uri, None)?;
            println!("deleted {} '{id}'", kind.kind().singular());
            Ok(())
        }
        ScenarioCommand::Export { id, kind, out } => {
            let uri = uri(kind, &id)?;
            let uri = match uri.split_once('?') {
                Some((path, query)) => format!("{path}/export?{query}"),
                None => format!("{uri}/export"),
            };
            let bundle = call_json(&documents(paths)?, "GET", &uri, None)?;
            write_json(&out, &bundle)?;
            println!("planner bundle written to {}", out.display());
            Ok(())
        }
        ScenarioCommand::Import { file } => {
            let bundle = read_file(&file)?;
            let service = documents(paths)?;
            let imported = call_json(&service, "POST", "/v1/planner/import", Some(&bundle))?;
            for edit in imported["timetable_edits"].as_array().into_iter().flatten() {
                println!(
                    "{} timetable edit '{}' version {}",
                    edit["state"].as_str().unwrap_or_default(),
                    edit["edit_id"].as_str().unwrap_or_default(),
                    edit["version"]
                );
            }
            for document in imported["documents"].as_array().into_iter().flatten() {
                println!(
                    "{} {} '{}' version {}",
                    document["state"].as_str().unwrap_or_default(),
                    document["kind"].as_str().unwrap_or_default(),
                    document["id"].as_str().unwrap_or_default(),
                    document["version"]
                );
            }
            Ok(())
        }
        ScenarioCommand::Check {
            document,
            kind,
            dataset,
            migrate,
            out,
        } => {
            let service = open(paths, &dataset.dataset, &dataset.profile, None)?;
            let document = read_document(&document)?;
            let body = match document {
                Value::String(id) => {
                    json!({"kind": kind.kind(), "id": id, "migrate": migrate, "save": migrate})
                }
                document => {
                    ensure!(
                        !migrate,
                        "--migrate stores new versions of a stored document"
                    );
                    json!({ "document": document })
                }
            };
            let report = call_json(&service, "POST", "/v1/planner/check", Some(&body))?;
            match out {
                Some(out) => {
                    println!("status: {}", report["status"].as_str().unwrap_or_default());
                    write_json(&out, &report)?;
                    println!("check report written to {}", out.display());
                    Ok(())
                }
                None => print_json(&report),
            }
        }
        ScenarioCommand::Resolve {
            document,
            kind,
            dataset,
            edges,
        } => {
            let member = match kind {
                KindArg::Scenario => "scenario",
                KindArg::Plan => "plan",
                KindArg::Part | KindArg::Edits => bail!("resolve takes a scenario or a plan"),
            };
            let service = open(paths, &dataset.dataset, &dataset.profile, None)?;
            let body = json!({ member: read_document(&document)?, "edges": edges });
            print_json(&call_json(
                &service,
                "POST",
                "/v1/planner/resolve",
                Some(&body),
            )?)
        }
        ScenarioCommand::Convert {
            file,
            variants,
            profile_id,
            out,
        } => {
            let converted = convert(paths, &file, &variants, profile_id.as_deref())?;
            write_json(&out, &converted)?;
            println!("planner document written to {}", out.display());
            Ok(())
        }
    }
}

pub(crate) fn read_file(path: &Path) -> Result<Value> {
    ensure!(path.is_file(), "reading {}: no such file", path.display());
    read_document(path)
}

fn convert(
    paths: &WorkspacePaths,
    file: &Path,
    variants: &[PathBuf],
    profile_id: Option<&str>,
) -> Result<Value> {
    // A simulation scenario is the only one of these with fleets.
    if !variants.is_empty() || std::fs::read_to_string(file)?.contains("fleet_id") {
        let files = std::iter::once(file).chain(variants.iter().map(PathBuf::as_path));
        let simulations = files
            .map(|file| anyhow::Ok(serde_json::to_value(load_scenario(file)?)?))
            .collect::<Result<Vec<_>>>()?;
        let body = json!({ "simulations": simulations });
        let service = documents(paths)?;
        return call_json(&service, "POST", "/v1/planner/convert", Some(&body));
    }
    if file.extension().is_some_and(|e| e == "toml") {
        return study(file);
    }
    let document = read_file(file)?;
    if document.get("experiment").is_some() {
        return study(file);
    }
    let body = if document.get("batch_id").is_some() {
        // The loader reads the overlay files that the batch names.
        let batch = netweevil_query::load_scenario_batch_request(file)?;
        json!({ "scenario_batch": batch, "profile_id": profile_id })
    } else if is_overlay(&document) {
        json!({ "overlay": document })
    } else if document.get("scenario_id").is_some() {
        // A scenario of the GTFS editor becomes a timetable edit.
        json!({ "gtfs_scenario": document })
    } else {
        bail!(
            "{} is not an overlay, a scenario batch, a study, a simulation scenario or a GTFS editor scenario",
            file.display()
        );
    };
    let service = documents(paths)?;
    let mut converted = call_json(&service, "POST", "/v1/planner/convert", Some(&body))?;
    if converted["id"].as_str().is_none_or(str::is_empty) {
        let stem = file.file_stem().and_then(|stem| stem.to_str());
        converted["id"] =
            netweevil_scenario::convert::document_id(stem.unwrap_or("scenario")).into();
    }
    Ok(converted)
}

/// A study file with its request files read into one plan.
fn study(file: &Path) -> Result<Value> {
    let study = load_experiment(file)?;
    let directory = file.parent().unwrap_or(Path::new("."));
    let read = |path: &Option<PathBuf>, what: &str| {
        let path = path
            .as_ref()
            .with_context(|| format!("a study scenario has no {what}"))?;
        anyhow::Ok(directory.join(path))
    };
    let mut analyses = Vec::new();
    for (index, spec) in study.scenarios.iter().enumerate() {
        let (analysis, request) = match spec.analysis {
            AnalysisKind::Route => (
                "route",
                json!(load_route_request(read(&spec.request, "request")?)?),
            ),
            AnalysisKind::Od => ("od", json!(load_od_pairs(read(&spec.request, "request")?)?)),
            AnalysisKind::ServiceArea => (
                "service-area",
                json!(load_service_area_request(read(&spec.request, "request")?)?),
            ),
            AnalysisKind::Matrix => (
                "matrix",
                json!({
                    "origins": load_point_set(read(&spec.origins, "origins")?)?,
                    "destinations": load_point_set(read(&spec.destinations, "destinations")?)?,
                }),
            ),
        };
        let profile = load_profile(directory.join(&spec.profile))?;
        analyses.push(StudyAnalysis {
            id: crate::experiment::scenario_id(index, spec),
            analysis,
            profile_id: profile.profile.id,
            request,
        });
    }
    let header = &study.experiment;
    Ok(study_plan(&header.id, &header.label, analyses).to_value())
}

#[derive(Subcommand, Debug)]
pub(crate) enum PlanCommand {
    /// Run the analyses of a plan for the baseline and each scenario.
    Run(PlanRunArgs),
    /// Make one HTML report from the results of a plan.
    Report {
        /// Result files (JSON) of `plan run` or of an analysis with `--plan`.
        #[arg(required = true)]
        results: Vec<PathBuf>,
        /// Report file (HTML).
        #[arg(long)]
        out: PathBuf,
    },
    /// Write the differences or indicators of a plan result as a table.
    Export {
        /// Result file (JSON) of `plan run` or of an analysis with `--plan`.
        result: PathBuf,
        /// Output file: `.geojson`, `.gpkg`, `.csv`, `.parquet`, `.arrow` or
        /// `.html`. GeoJSON and GeoPackage hold both tables.
        #[arg(long)]
        out: PathBuf,
        /// Table for a format that holds one.
        #[arg(long, value_enum, default_value = "differences")]
        table: TableArg,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum TableArg {
    /// One row for each item that differs.
    Differences,
    /// One row for each indicator and scenario.
    Indicators,
}

fn read_result(path: &Path) -> Result<PlanResult> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    PlanResult::from_slice(&bytes).with_context(|| format!("parsing {}", path.display()))
}

fn write_report(results: &[PlanResult], out: &Path) -> Result<()> {
    if let Some(parent) = out.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(out, render_plan_html(results))
        .with_context(|| format!("writing {}", out.display()))?;
    println!("plan report written to {}", out.display());
    Ok(())
}

/// Writes one result in the format of the file extension.
fn write_export(result: &PlanResult, table: PlanTableKind, out: &Path) -> Result<()> {
    let extension = out.extension().and_then(|found| found.to_str());
    let format = PlanFormat::parse(extension.unwrap_or_default())
        .with_context(|| format!("writing {}", out.display()))?;
    write_plan(result, format, table, out)?;
    println!("plan export written to {}", out.display());
    for scenario in &result.scenarios {
        let omitted = scenario.difference.as_ref().map_or(0, |d| d.items_omitted);
        if omitted > 0 && table == PlanTableKind::Differences {
            println!(
                "scenario '{}': {omitted} more items differ; run the plan with a larger --max-differences",
                scenario.id
            );
        }
    }
    Ok(())
}

#[derive(Args, Debug)]
pub(crate) struct PlanRunArgs {
    /// Id of a stored plan, or a plan file (JSON/YAML).
    #[arg(required_unless_present = "resume")]
    plan: Option<PathBuf>,
    /// Go on with a run that stopped: the name of its directory in
    /// `.netweevil/runs`. Analyses and simulations that are done stay.
    #[arg(long, value_name = "RUN_ID", conflicts_with_all = ["plan", "analysis", "request"])]
    resume: Option<String>,
    #[command(flatten)]
    dataset: DatasetArgs,
    /// Id of an imported traffic set.
    #[arg(long)]
    traffic: Option<String>,
    /// Imported transit feed that the transit analyses of the plan use.
    /// Repeat it for more.
    #[arg(long = "transit-feed", value_name = "FEED")]
    transit_feeds: Vec<String>,
    /// Run this analysis in place of those of the plan: the path of an
    /// endpoint without `/v1/`, such as `matrix`.
    #[arg(long, requires = "request")]
    analysis: Option<String>,
    /// Request body (JSON/YAML) of `--analysis`.
    #[arg(long, requires = "analysis")]
    request: Option<PathBuf>,
    /// Report (HTML) of all analyses of the run.
    #[arg(long)]
    report: Option<PathBuf>,
    /// Directory for a copy of each result and its exports.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Format to write to `--out` besides JSON: geojson, gpkg, csv, parquet
    /// or arrow. Repeat it for more.
    #[arg(long, requires = "out")]
    export: Vec<String>,
    /// Items that differ to list for each scenario.
    #[arg(long, default_value_t = 1000)]
    max_differences: usize,
}

pub(crate) fn plan_command(paths: &WorkspacePaths, command: PlanCommand) -> Result<()> {
    match command {
        PlanCommand::Run(args) => run_plan(paths, args),
        PlanCommand::Report { results, out } => {
            let results = results.iter().map(|path| read_result(path));
            write_report(&results.collect::<Result<Vec<_>>>()?, &out)
        }
        PlanCommand::Export { result, out, table } => {
            let table = match table {
                TableArg::Differences => PlanTableKind::Differences,
                TableArg::Indicators => PlanTableKind::Indicators,
            };
            write_export(&read_result(&result)?, table, &out)
        }
    }
}

fn run_plan(paths: &WorkspacePaths, args: PlanRunArgs) -> Result<()> {
    // A wrong name shows before the work, not after it.
    let formats = args.export.iter().map(|name| PlanFormat::parse(name));
    let formats = formats.collect::<Result<Vec<_>>>()?;
    let dataset = &args.dataset;
    let mut body = match (&args.resume, &args.plan) {
        (Some(run_id), _) => json!({ "resume": run_id }),
        (None, Some(plan)) => json!({
            "plan": read_document(plan)?,
            "plan_options": { "max_differences": args.max_differences },
        }),
        (None, None) => bail!("give a plan or --resume"),
    };
    if let (Some(analysis), Some(request)) = (&args.analysis, &args.request) {
        body["analysis"] = analysis.as_str().into();
        body["request"] = read_file(request)?;
    }
    let (default, others) = dataset.profile.split_first().context("give --profile")?;
    let service = Service::open(&ServiceOptions {
        root: paths.root.clone(),
        dataset_id: Some(dataset.dataset.clone()),
        default_profile: Some(default.clone()),
        profiles: others.to_vec(),
        traffic: args.traffic,
        transit_feeds: args.transit_feeds,
        ..Default::default()
    })?;
    let (_, results) = run_job(&service, &body)?;
    let mut documents = Vec::new();
    for (id, path, result) in results {
        if let Some(out) = &args.out {
            std::fs::create_dir_all(out)?;
            let name = path.file_name().context("a result is a file")?;
            std::fs::copy(&path, out.join(name))?;
            if let Some(result) = &result {
                for format in &formats {
                    let file = out.join(format!("{id}.{}", format.extension()));
                    write_export(result, PlanTableKind::Differences, &file)?;
                }
            }
        }
        documents.extend(result);
    }
    if let Some(report) = &args.report {
        ensure!(
            !documents.is_empty(),
            "the run has no JSON result to report"
        );
        write_report(&documents, report)?;
    }
    Ok(())
}

/// One analysis of a run: its id, its file and, for JSON, its document.
pub(crate) type RunResult = (String, std::path::PathBuf, Option<PlanResult>);

/// Runs a plan as a job and prints its figures. Returns the run id and the
/// results.
pub(crate) fn run_job(service: &Service, body: &Value) -> Result<(String, Vec<RunResult>)> {
    let started = call_json(service, "POST", "/v1/plans/run", Some(body))?;
    let run_id = started["run_id"].as_str().unwrap_or_default();
    eprintln!("plan run {run_id}");
    let result = wait_for_job(service, &started)?;
    let mut results = Vec::new();
    for analysis in result["analyses"].as_array().into_iter().flatten() {
        let id = analysis["id"].as_str().unwrap_or_default();
        println!(
            "analysis '{id}' ({})",
            analysis["analysis"].as_str().unwrap_or_default()
        );
        let path = analysis["path"].as_str().unwrap_or_default();
        let result = path
            .ends_with(".json")
            .then(|| read_result(Path::new(path)))
            .transpose()?;
        if let Some(result) = &result {
            print_figures(result);
        }
        println!("plan result written to {path}");
        results.push((id.to_string(), path.into(), result));
    }
    Ok((run_id.to_string(), results))
}

/// Reports the progress of a job and gives its result.
pub(crate) fn wait_for_job(service: &Service, started: &Value) -> Result<Value> {
    let job_id = started["job_id"].as_str().context("the job has no id")?;
    let uri = format!("/v1/workspace/jobs/{job_id}");
    let mut last = String::new();
    let job = loop {
        let job = call_json(service, "GET", &uri, None)?;
        if job["state"] != "running" {
            break job;
        }
        let text = [&job["stage"], &job["message"]]
            .map(|part| part.as_str().unwrap_or_default())
            .join(": ");
        if text != last {
            eprintln!("{text}");
            last = text;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    if job["state"] != "done" {
        bail!("{}", job["error"].as_str().unwrap_or("the job failed"));
    }
    Ok(job["result"].clone())
}
