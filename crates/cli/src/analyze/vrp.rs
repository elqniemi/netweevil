//! `analyze vrp`: plan vehicle routes, as `POST /v1/vrp` does, from a
//! request file, a VROOM problem or a benchmark instance, with flags on
//! top.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::{Args, ValueEnum};
use netweevil_fleetplan::vrp::io::vroom::{looks_like_vroom, read_vroom_solution};
use netweevil_fleetplan::vrp::io::{
    Rounding, VrplibWeights, parse_instance, read_stops_csv, read_vrplib_solution, write_solomon,
    write_vrplib,
};
use netweevil_fleetplan::vrp::{SolveOptions, StopReason};
use netweevil_fleetplan::{
    OutputFormat, OutputOptions, PlanHost, Rendered, StreetEngine, VroomRun, VrpOutcome, VrpRequest,
};
use netweevil_h3::CellLayer;
use netweevil_persist::manifest::{RunKind, RunStatus, new_run_manifest};
use netweevil_persist::{WorkspacePaths, write_json, write_run_manifest};
use netweevil_profile::{ProfileDocument, load_profile};
use netweevil_query::{PreparedRoutingEngine, read_request_document};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;

use super::point_file::{point_rows, text};
use crate::planner::{Call, PlannerArgs};

use super::{StoredRun, inline_cost_model_layers, prepared_engine};
use crate::{algorithm_info, software_info};

#[derive(Args, Debug)]
pub(crate) struct VrpArgs {
    /// Id of an imported dataset. Not needed for a benchmark instance,
    /// nor for a VROOM problem that has its own matrices.
    #[arg(long)]
    dataset: Option<String>,
    /// Routing profile file (YAML or TOML). Repeat it for every profile
    /// a vehicle type uses; a type names a profile by its id and the
    /// first is the default.
    #[arg(long)]
    profile: Vec<PathBuf>,
    #[command(flatten)]
    planner: PlannerArgs,
    /// The problem: a vehicle routing request (.json, .yml or .yaml), as
    /// the `request` of `POST /v1/vrp` or the whole payload; a VROOM
    /// problem (.json); a VRPLIB instance (.vrp); or a Solomon instance
    /// (.txt). The flags below replace parts of a request.
    #[arg(long, alias = "input")]
    request: Option<PathBuf>,
    /// Format of `--request`. `auto` tells by the file name and content.
    #[arg(long, value_enum, default_value = "auto")]
    input_format: InputFormatArg,
    /// Fleet file (.json, .yml or .yaml) with `depots`, `vehicle_types`
    /// and `vehicles`; replaces the fleet of the request. `h3 dispatch
    /// --fleet` reads the same file.
    #[arg(long)]
    fleet: Option<PathBuf>,
    /// Jobs: CSV with `lon`, `lat` and optional `id`, `delivery`,
    /// `pickup`, `service_s`, `earliest_s`, `latest_s`, `prize` and
    /// `group` columns, or GeoJSON points with those properties.
    /// Replaces the jobs of the request.
    #[arg(long)]
    jobs: Option<PathBuf>,
    /// Jobs from the cells of a stored layer; replaces the job layers of
    /// the request.
    #[arg(long)]
    jobs_layer: Option<String>,
    /// Column of `--jobs-layer` with the amount to deliver.
    #[arg(long, requires = "jobs_layer")]
    jobs_column: Option<String>,
    /// What a leg costs; replaces the objective of the request.
    #[arg(long, value_enum)]
    minimize: Option<MinimizeArg>,
    /// Instant that is second 0 of the plan (RFC 3339). Travel times are
    /// those of this instant where the API has traffic; the CLI loads no
    /// traffic and uses the travel times of the profile.
    #[arg(long)]
    departure_time: Option<String>,
    /// Wall-clock limit of the search in seconds.
    #[arg(long, value_name = "SECONDS")]
    time_limit: Option<f64>,
    /// Iteration limit of the search, per thread.
    #[arg(long)]
    max_iterations: Option<u64>,
    /// Seed of the search.
    #[arg(long)]
    seed: Option<u64>,
    /// Search threads. Default: the processors of the machine, at most 16.
    #[arg(long)]
    threads: Option<usize>,
    /// Route every leg again and store the path of each route.
    #[arg(long)]
    geometry: bool,
    /// How a benchmark instance turns coordinates into distances.
    #[arg(long, value_enum, default_value = "exact")]
    round: RoundArg,
    /// Routes to start from, for a benchmark instance: a CVRPLIB
    /// solution (.sol), a CSV of stops (.csv) or a VROOM solution (.json).
    #[arg(long)]
    initial_solution: Option<PathBuf>,
    /// Store the plan as this cell layer. Needs jobs from a cell layer.
    #[arg(long)]
    store_layer: Option<String>,
    /// Also write the problem that was solved, with its matrices: a
    /// VRPLIB instance (.vrp) or a Solomon instance (.txt).
    #[arg(long, value_name = "FILE")]
    export_problem: Option<PathBuf>,
    /// Format of the result. Default: by the extension of `--out`
    /// (.json, .geojson, .csv, .sol), else `json`.
    #[arg(long, value_enum)]
    output_format: Option<OutputFormatArg>,
    /// Result file. Omit it to write to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum InputFormatArg {
    /// By extension and content.
    Auto,
    /// A NetWeevil vehicle routing request.
    Netweevil,
    /// A VROOM problem.
    Vroom,
    /// A VRPLIB/TSPLIB instance.
    Vrplib,
    /// A Solomon instance.
    Solomon,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum OutputFormatArg {
    /// The full result.
    Json,
    /// A VROOM solution.
    Vroom,
    /// Routes, stops and unassigned jobs as features.
    Geojson,
    /// One row per stop.
    Csv,
    /// A CVRPLIB solution.
    Sol,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum MinimizeArg {
    Time,
    Distance,
    Money,
    Generalized,
    Cost,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum RoundArg {
    /// Full precision.
    Exact,
    /// Nearest integer, as CVRPLIB does for the X instances.
    Nearest,
    /// Truncated to one decimal, as DIMACS does for Solomon and
    /// Gehring-Homberger instances.
    Dimacs,
}

struct LoadedProfile {
    document: ProfileDocument,
    bundle_id: String,
    engine: Arc<PreparedRoutingEngine>,
}

struct CliHost {
    profile_ids: Vec<String>,
    profiles: BTreeMap<String, LoadedProfile>,
    layers_dir: PathBuf,
}

impl PlanHost for CliHost {
    fn street_engine(
        &self,
        profile_id: Option<&str>,
        _at: Option<OffsetDateTime>,
    ) -> Result<StreetEngine> {
        let profile_id = match profile_id {
            Some(profile_id) => profile_id,
            None => self
                .profile_ids
                .first()
                .context("the problem needs the street network: give --dataset and --profile")?,
        };
        let profile = self
            .profiles
            .get(profile_id)
            .ok_or_else(|| anyhow!("profile '{profile_id}' is not among the --profile files"))?;
        Ok(StreetEngine {
            profile_id: profile_id.to_string(),
            engine: Arc::clone(&profile.engine),
            traffic: None,
        })
    }

    fn cell_layer(&self, layer_id: &str) -> Result<CellLayer> {
        CellLayer::load(&self.layers_dir, layer_id)
    }
}

fn job_points(path: &Path) -> Result<Value> {
    let jobs = point_rows(path)?
        .into_iter()
        .enumerate()
        .map(|(index, (mut properties, lon, lat))| {
            let mut job = Map::new();
            let id = properties.remove("id").as_ref().and_then(text);
            job.insert("id".into(), id.unwrap_or_else(|| index.to_string()).into());
            job.insert("lon".into(), lon.into());
            job.insert("lat".into(), lat.into());
            for key in ["delivery", "pickup"] {
                if let Some(value) = properties.remove(key) {
                    ensure!(value.is_number(), "job {index}: {key} is not a number");
                    job.insert(key.into(), json!([value]));
                }
            }
            for key in ["service_s", "prize"] {
                if let Some(value) = properties.remove(key) {
                    ensure!(value.is_number(), "job {index}: {key} is not a number");
                    job.insert(key.into(), value);
                }
            }
            let earliest = properties.remove("earliest_s").filter(Value::is_number);
            let latest = properties.remove("latest_s").filter(Value::is_number);
            if earliest.is_some() || latest.is_some() {
                let mut window = Map::new();
                if let Some(earliest) = earliest {
                    window.insert("earliest_s".into(), earliest);
                }
                if let Some(latest) = latest {
                    window.insert("latest_s".into(), latest);
                }
                job.insert("time_windows".into(), json!([window]));
            }
            if let Some(group) = properties.remove("group").as_ref().and_then(text) {
                job.insert("group".into(), group.into());
            }
            Ok(Value::Object(job))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(jobs.into())
}

/// A fleet file is the `fleet` object, or an object that has one.
pub(crate) fn read_fleet(path: &Path) -> Result<Value> {
    let mut document: Value = read_request_document(path, "fleet file")?;
    let fleet = match document.get_mut("fleet") {
        Some(fleet) => fleet.take(),
        None => document,
    };
    ensure!(
        fleet.is_object(),
        "fleet file {} is not an object",
        path.display()
    );
    Ok(fleet)
}

fn search_options(args: &VrpArgs, mut options: SolveOptions) -> SolveOptions {
    if let Some(seed) = args.seed {
        options.seed = seed;
    }
    if args.threads.is_some() {
        options.threads = args.threads;
    }
    if args.time_limit.is_some() {
        options.time_limit_s = args.time_limit;
    }
    if args.max_iterations.is_some() {
        options.max_iterations = args.max_iterations;
    }
    options
}

fn effective_request(
    args: &VrpArgs,
    document: Option<Value>,
) -> Result<(VrpRequest, Option<String>)> {
    let mut store_layer = args.store_layer.clone();
    let mut request = match document {
        Some(mut document) => match document.get_mut("request") {
            Some(inner) => {
                let inner = inner.take();
                if store_layer.is_none() {
                    store_layer = document["store_layer"].as_str().map(str::to_string);
                }
                inner
            }
            None => document,
        },
        None => json!({}),
    };
    ensure!(request.is_object(), "the request is not an object");
    if let Some(path) = &args.fleet {
        request["fleet"] = read_fleet(path)?;
    }
    if let Some(path) = &args.jobs {
        request["jobs"] = job_points(path)?;
    }
    if let Some(layer_id) = &args.jobs_layer {
        let mut layer = json!({"layer_id": layer_id});
        if let Some(column) = &args.jobs_column {
            layer["column"] = column.as_str().into();
        }
        request["job_layers"] = json!([layer]);
    }
    if let Some(minimize) = args.minimize {
        request["objective"]["minimize"] = match minimize {
            MinimizeArg::Time => "time",
            MinimizeArg::Distance => "distance",
            MinimizeArg::Money => "money",
            MinimizeArg::Generalized => "generalized",
            MinimizeArg::Cost => "cost",
        }
        .into();
    }
    if let Some(departure) = &args.departure_time {
        request["departure_time"] = departure.as_str().into();
    }
    if args.geometry {
        request["output"]["geometry"] = true.into();
    }
    ensure!(
        request.get("fleet").is_some(),
        "no fleet: give --fleet or a request with a fleet"
    );
    let mut request: VrpRequest =
        serde_json::from_value(request).context("parsing the vehicle routing request")?;
    request.options = search_options(args, std::mem::take(&mut request.options));
    Ok((request, store_layer))
}

enum Input {
    Native(Box<VrpRequest>),
    Vroom(
        Box<netweevil_fleetplan::vrp::io::vroom::VroomInput>,
        VroomRun,
    ),
    Instance(Box<netweevil_fleetplan::vrp::io::Instance>, SolveOptions),
}

fn extension(path: &Path) -> Option<String> {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
}

fn read_input(args: &VrpArgs) -> Result<(Input, Option<String>)> {
    let Some(path) = &args.request else {
        ensure!(
            matches!(
                args.input_format,
                InputFormatArg::Auto | InputFormatArg::Netweevil
            ),
            "--input-format needs --request"
        );
        let (request, store_layer) = effective_request(args, None)?;
        return Ok((Input::Native(Box::new(request)), store_layer));
    };
    let kind = match (args.input_format, extension(path).as_deref()) {
        (InputFormatArg::Auto, Some("vrp")) => InputFormatArg::Vrplib,
        (InputFormatArg::Auto, Some("txt")) => InputFormatArg::Solomon,
        (InputFormatArg::Auto, Some("json")) => {
            let document: Value = read_request_document(path, "vehicle routing request")?;
            if looks_like_vroom(&document) {
                InputFormatArg::Vroom
            } else {
                InputFormatArg::Netweevil
            }
        }
        (InputFormatArg::Auto, _) => InputFormatArg::Netweevil,
        (kind, _) => kind,
    };
    match kind {
        InputFormatArg::Vrplib | InputFormatArg::Solomon => {
            let raw = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            let rounding = match args.round {
                RoundArg::Exact => Rounding::Exact,
                RoundArg::Nearest => Rounding::Nearest,
                RoundArg::Dimacs => Rounding::TruncateOneDecimal,
            };
            let instance = parse_instance(&raw, rounding)
                .with_context(|| format!("parsing {}", path.display()))?;
            let mut options = search_options(args, SolveOptions::default());
            if let Some(start) = &args.initial_solution {
                let raw = std::fs::read_to_string(start)
                    .with_context(|| format!("reading {}", start.display()))?;
                options.initial_routes = match extension(start).as_deref() {
                    Some("sol") => read_vrplib_solution(&raw, &instance.problem)?.routes,
                    Some("csv") => read_stops_csv(&raw, &instance.problem)?,
                    Some("json") => read_vroom_solution(&raw, &instance.problem)?,
                    _ => bail!(
                        "unsupported solution file {}; use .sol, .csv or .json",
                        start.display()
                    ),
                };
            }
            Ok((Input::Instance(Box::new(instance), options), None))
        }
        InputFormatArg::Vroom => {
            let document: Value = read_request_document(path, "VROOM problem")?;
            let geometry = args.geometry
                || document
                    .pointer("/options/g")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
            let input = serde_json::from_value(document).context("parsing the VROOM problem")?;
            let run = VroomRun {
                options: search_options(args, SolveOptions::default()),
                output: OutputOptions {
                    geometry,
                    ..OutputOptions::default()
                },
                departure_time: args.departure_time.clone(),
                snap_max_distance_m: None,
            };
            Ok((Input::Vroom(Box::new(input), run), None))
        }
        InputFormatArg::Netweevil | InputFormatArg::Auto => {
            let document: Value = read_request_document(path, "vehicle routing request")?;
            let (request, store_layer) = effective_request(args, Some(document))?;
            Ok((Input::Native(Box::new(request)), store_layer))
        }
    }
}

fn write_text(path: &Path, text: &str) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

pub(super) fn run_vrp_analysis(
    paths: &WorkspacePaths,
    args: &VrpArgs,
) -> Result<(VrpOutcome, StoredRun)> {
    let (mut input, store_layer) = read_input(args)?;
    ensure!(
        args.initial_solution.is_none() || matches!(input, Input::Instance(..)),
        "--initial-solution applies to a benchmark instance; a request has `initial_solution`"
    );
    if let Input::Native(request) = &mut input {
        for model in request.cost_models_mut() {
            inline_cost_model_layers(paths, Some(model))?;
        }
    }
    let mut host = CliHost {
        profile_ids: Vec::new(),
        profiles: BTreeMap::new(),
        layers_dir: paths.cell_layers_dir.clone(),
    };
    if let Some(dataset) = &args.dataset {
        ensure!(!args.profile.is_empty(), "--dataset needs --profile");
        for path in &args.profile {
            let document = load_profile(path)?;
            document.validate()?;
            let profile_id = document.profile.id.clone();
            ensure!(
                !host.profile_ids.contains(&profile_id),
                "profile '{profile_id}' is given twice"
            );
            let (engine, compiled_manifest) = prepared_engine(paths, dataset, &document)
                .with_context(|| format!("preparing routing engine of '{profile_id}'"))?;
            host.profile_ids.push(profile_id.clone());
            host.profiles.insert(
                profile_id,
                LoadedProfile {
                    document,
                    bundle_id: compiled_manifest.bundle.bundle_id.0.clone(),
                    engine,
                },
            );
        }
    } else {
        ensure!(
            !matches!(input, Input::Native(_)),
            "a vehicle routing request needs --dataset and --profile"
        );
    }
    let outcome = match &input {
        Input::Native(request) => netweevil_fleetplan::run(&host, request, &mut |_| true)?,
        Input::Vroom(problem, run) => {
            netweevil_fleetplan::run_vroom(&host, problem, run, &mut |_| true)?
        }
        Input::Instance(instance, options) => {
            netweevil_fleetplan::run_instance(instance, options, &mut |_| true)?
        }
    };
    if let Some(layer_id) = &store_layer {
        std::fs::create_dir_all(&paths.cell_layers_dir)?;
        outcome
            .cell_layer(layer_id)?
            .save(&paths.cell_layers_dir)
            .with_context(|| format!("storing cell layer '{layer_id}'"))?;
    }
    if let Some(path) = &args.export_problem {
        let instance = outcome.instance();
        match extension(path).as_deref() {
            Some("vrp") => {
                let written = write_vrplib(&instance, VrplibWeights::Auto)?;
                for dropped in &written.dropped {
                    println!("warning: {} does not state {dropped}", path.display());
                }
                write_text(path, &written.text)?;
            }
            Some("txt") => write_text(path, &write_solomon(&instance)?)?,
            _ => bail!(
                "unsupported problem file {}; use .vrp or .txt",
                path.display()
            ),
        }
    }

    let format = match (args.output_format, &args.out) {
        (Some(format), _) => match format {
            OutputFormatArg::Json => OutputFormat::Json,
            OutputFormatArg::Vroom => OutputFormat::Vroom,
            OutputFormatArg::Geojson => OutputFormat::Geojson,
            OutputFormatArg::Csv => OutputFormat::Csv,
            OutputFormatArg::Sol => OutputFormat::Sol,
        },
        (None, Some(path)) => extension(path)
            .as_deref()
            .and_then(OutputFormat::of_extension)
            .with_context(|| {
                format!(
                    "unsupported result file {}; use .json, .geojson, .csv or .sol, or give --output-format",
                    path.display()
                )
            })?,
        (None, None) => OutputFormat::Json,
    };
    let result = &outcome.result;
    let plan = &result.plan;
    let message = format!(
        "Vehicle routing planned {} routes for {} jobs and {} shipments with {} vehicles; {} unassigned; cost {:.3} ({}).",
        plan.summary.routes,
        result.jobs,
        result.shipments,
        result.vehicles,
        plan.summary.unassigned,
        plan.summary.cost,
        result.objective.minimize,
    );
    let default = host
        .profile_ids
        .first()
        .map(|profile_id| &host.profiles[profile_id]);
    let mut manifest = match (&args.dataset, default) {
        (Some(dataset), Some(default)) => {
            let mut manifest = new_run_manifest(
                RunKind::VehicleRouting,
                dataset.clone(),
                &default.document,
                match &args.request {
                    Some(path) => path.display().to_string(),
                    None => "command line".to_string(),
                },
                RunStatus::Succeeded,
                message,
                software_info(),
                Some(default.bundle_id.clone()),
                algorithm_info("vehicle_routing", "many_to_many"),
                "One travel time, distance and money matrix per street profile and cost model (bucket many-to-many on the customizable contraction hierarchy), then the netweevil-vrp search: ruin and recreate with granular local search on parallel islands.",
            )?;
            if let Input::Native(request) = &input {
                let mut value = serde_json::to_value(request)?;
                if let Some(path) = &args.jobs {
                    // Jobs of a file stay in the file.
                    value["jobs"] = json!({"file": path.display().to_string()});
                }
                manifest.effective_request = Some(value);
            }
            Some(manifest)
        }
        _ => None,
    };
    let result_path = match (&args.out, &manifest) {
        (Some(path), _) => path.clone(),
        (None, Some(manifest)) => paths.runs_dir.join(format!(
            "{}-result.{}",
            manifest.run_id,
            match format {
                OutputFormat::Json | OutputFormat::Vroom => "json",
                OutputFormat::Geojson => "geojson",
                OutputFormat::Csv => "csv",
                OutputFormat::Sol => "sol",
            }
        )),
        (None, None) => bail!("without --dataset the result needs --out"),
    };
    match outcome.render(format)? {
        Rendered::Json(value) => write_json(&result_path, &value)?,
        Rendered::Text(text) => write_text(&result_path, &text)?,
    }
    let manifest_path = match &mut manifest {
        Some(manifest) => {
            manifest.result_path = Some(result_path.display().to_string());
            write_run_manifest(paths, manifest)?
        }
        None => PathBuf::new(),
    };
    let summary = json!({
        "feasible": plan.feasible,
        "summary": plan.summary,
        "objective": result.objective,
        "timings": result.timings,
    });
    Ok((
        outcome,
        StoredRun {
            result_path,
            manifest_path,
            summary: Some(summary),
        },
    ))
}

pub(crate) fn analyze_vrp(paths: &WorkspacePaths, args: VrpArgs) -> Result<()> {
    let call = Call {
        dataset: args.dataset.as_deref().unwrap_or_default(),
        profiles: &args.profile,
        analysis: "vrp",
        traffic: None,
        out: args.out.as_deref(),
    };
    let body = || match read_input(&args)?.0 {
        Input::Native(mut request) => {
            for model in request.cost_models_mut() {
                inline_cost_model_layers(paths, Some(model))?;
            }
            Ok(json!({ "request": request }))
        }
        _ => bail!("--plan takes a vehicle routing request, not a VROOM problem or an instance"),
    };
    if args.planner.start(paths, &call, body)? {
        return Ok(());
    }
    let (outcome, stored) = run_vrp_analysis(paths, &args)?;
    let result = &outcome.result;
    for matrix in &result.matrices {
        println!(
            "profile '{}'{}: {} locations, matrices built in {:.0} ms",
            matrix.profile_id,
            if matrix.cost_model {
                " with a cost model"
            } else {
                ""
            },
            matrix.locations,
            matrix.build_ms
        );
    }
    let plan = &result.plan;
    let summary = &plan.summary;
    println!(
        "{} routes for {} jobs and {} shipments, {} unassigned: cost {:.3} ({}), {:.1} km, {:.0} s travel{}",
        summary.routes,
        result.jobs,
        result.shipments,
        summary.unassigned,
        summary.cost,
        result.objective.minimize,
        summary.distance_m / 1000.0,
        summary.travel_time_s,
        summary
            .money
            .map_or(String::new(), |money| format!(", money {money:.2}")),
    );
    println!(
        "search: {} iterations on {} threads in {:.2} s, stopped by {}",
        plan.stats.iterations,
        plan.stats.threads,
        plan.stats.elapsed_s,
        match plan.stats.stop_reason {
            StopReason::TimeLimit => "the time limit",
            StopReason::MaxIterations => "the iteration limit",
            StopReason::NoImprovement => "no improvement",
            StopReason::TargetCost => "the target cost",
            StopReason::Cancelled => "a cancel",
        }
    );
    for warning in &result.warnings {
        println!("warning: {warning}");
    }
    println!(
        "vehicle routing result written to {}",
        stored.result_path.display()
    );
    if !stored.manifest_path.as_os_str().is_empty() {
        println!("run manifest written to {}", stored.manifest_path.display());
    }
    Ok(())
}
