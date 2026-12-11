use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Args, Subcommand};
use netweevil_core::CompiledProfileBundle;
use netweevil_core::TopologyBundle;
use netweevil_persist::manifest::{RunKind, RunStatus, new_run_manifest};
use netweevil_persist::{
    WorkspacePaths, read_acceleration_bundle, read_compiled_profile_bundle,
    read_compiled_profile_manifests, read_dataset_manifest, read_topology_bundle,
    write_run_manifest,
};
use netweevil_profile::{ProfileDocument, load_profile};
use netweevil_query::PreparedRoutingEngine;
use netweevil_simulate::interchange::LinkCount;
use netweevil_simulate::{
    EngineKind, SimNetwork, SimRunState, SimulationResult, SimulationRunner, SimulationScenario,
    build_sim_network, compare_counts, compare_results, edge_bins_to_geojson,
    edge_usage_to_geojson, frames_to_temporal_geojson, load_scenario,
};

use crate::planner::PlannerArgs;
use crate::{algorithm_info, software_info};

mod exchange;
mod planned;

use exchange::{
    ExportContext, ExportFormat, read_counts, read_od_matrix, read_trips, write_export,
};

#[derive(Subcommand, Debug)]
pub(crate) enum SimulateCommand {
    /// Validate a simulation scenario file without running it.
    Validate {
        /// Scenario file (YAML, TOML or JSON).
        scenario: PathBuf,
    },
    /// Run an agent-based traffic simulation scenario.
    Run(SimulateRunArgs),
    /// Write exports from the result file of an earlier run.
    Export(SimulateExportArgs),
    /// Compare the result files of two runs and print the deltas.
    Compare(SimulateCompareArgs),
    /// Scale the demand of a scenario until the run matches link counts.
    Calibrate(SimulateCalibrateArgs),
}

#[derive(clap::ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EngineArg {
    /// Fixed time steps over all active agents.
    Tick,
    /// Events on link queues; faster, and needed for link results and
    /// assignment.
    Queue,
}

/// The dataset and the profiles of a run.
#[derive(Args, Debug)]
pub(crate) struct SimulateDataArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Profile files; every fleet's profile_id must resolve to one of these
    /// (compile them first with `netweevil profile compile`).
    #[arg(long = "profile")]
    profiles: Vec<PathBuf>,
}

/// Options of the exports.
#[derive(Args, Debug)]
pub(crate) struct SimulateExportOptions {
    /// Files to write next to the result. Repeat the flag for more than
    /// one.
    #[arg(long = "export", value_enum)]
    exports: Vec<ExportFormat>,
    /// Coordinates of MATSim files: `utm` (the zone of the dataset),
    /// `wgs84`, or the EPSG code of a UTM zone.
    #[arg(long, default_value = "utm")]
    crs: String,
    /// Interval in seconds of the counts, SUMO edge data and traffic
    /// exports.
    #[arg(long, default_value_t = 900.0)]
    export_interval_s: f64,
    /// IANA time zone of the traffic export. Time 0 of the run is midnight.
    #[arg(long, default_value = "UTC")]
    timezone: String,
}

#[derive(Args, Debug)]
pub(crate) struct SimulateExportArgs {
    /// Result file of `simulate run` (`simulation-<id>-result.json`).
    result: PathBuf,
    #[command(flatten)]
    data: SimulateDataArgs,
    #[command(flatten)]
    options: SimulateExportOptions,
    /// Output directory (defaults to the directory of the result).
    #[arg(long)]
    out_dir: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub(crate) struct SimulateCompareArgs {
    /// Result file of the base run.
    base: PathBuf,
    /// Result file of the run to compare with the base.
    other: PathBuf,
    /// Write the comparison as JSON.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Edges with the largest change in traversals to list in the JSON.
    #[arg(long, default_value_t = 200)]
    edges: usize,
}

#[derive(Args, Debug)]
pub(crate) struct SimulateCalibrateArgs {
    /// Scenario file (YAML/TOML/JSON).
    scenario: PathBuf,
    #[command(flatten)]
    data: SimulateDataArgs,
    /// Observed link counts: CSV (`edge_id,start_s,end_s,count`), SUMO edge
    /// data, or MATSim events (.xml or .xml.gz).
    #[arg(long)]
    counts: PathBuf,
    /// Interval in seconds for counts that come from MATSim events.
    #[arg(long, default_value_t = 900.0)]
    counts_interval_s: f64,
    /// Largest number of runs.
    #[arg(long, default_value_t = 5)]
    iterations: u32,
    /// Stop when the demand multiplier of an iteration is this close to 1.
    #[arg(long, default_value_t = 0.02)]
    tolerance: f64,
    /// Engine of the runs; the scenario decides when the flag is absent.
    #[arg(long, value_enum)]
    engine: Option<EngineArg>,
    /// Where to write the scenario with the calibrated demand (JSON).
    #[arg(long)]
    out: PathBuf,
}

#[derive(Args, Debug)]
pub(crate) struct SimulateRunArgs {
    /// Simulation scenario file (YAML/TOML/JSON).
    #[arg(value_name = "SCENARIO")]
    document: PathBuf,
    #[command(flatten)]
    data: SimulateDataArgs,
    #[command(flatten)]
    planner: PlannerArgs,
    /// Run several seeds and report the spread: a number of seeds, or a
    /// list such as `1,2,3`.
    #[arg(long, value_name = "COUNT_OR_LIST")]
    seeds: Option<String>,
    /// With `--scenario`, `--plan` or `--seeds`: also write the full result
    /// of every run.
    #[arg(long)]
    keep_results: bool,
    /// Engine of the run; the scenario decides when the flag is absent.
    #[arg(long, value_enum)]
    engine: Option<EngineArg>,
    /// Trips that replace the demand of a fleet: CSV, MATSim plans or a
    /// SUMO route or trip file (.gz is read too).
    #[arg(long)]
    trips: Option<PathBuf>,
    /// Keep the routes of the trip file. Without the flag the engine
    /// routes each trip.
    #[arg(long)]
    keep_routes: bool,
    /// OD matrix CSV (`origin,destination,trips[,start_s,end_s]` over zone
    /// ids) that replaces the demand of a fleet.
    #[arg(long)]
    od_matrix: Option<PathBuf>,
    /// Fleet that takes `--trips` or `--od-matrix` (defaults to the first).
    #[arg(long)]
    demand_fleet: Option<String>,
    /// Observed link counts to compare the run with: CSV, SUMO edge data
    /// or MATSim events.
    #[arg(long)]
    counts: Option<PathBuf>,
    #[command(flatten)]
    export: SimulateExportOptions,
    /// Write the result without trajectories and frames.
    #[arg(long)]
    summary_only: bool,
    /// Output directory (defaults to .netweevil/runs).
    #[arg(long)]
    out_dir: Option<PathBuf>,
    /// Also write a temporal GeoJSON of agent frames for the QGIS
    /// temporal controller.
    #[arg(long)]
    temporal_geojson: bool,
    /// Minimum traversals for an edge to appear in the busy-segments output.
    #[arg(long, default_value_t = 1)]
    min_traversals: u32,
}

pub(crate) fn simulate_validate(scenario_path: &Path) -> Result<()> {
    let scenario = load_scenario(scenario_path)?;
    println!(
        "scenario '{}' is valid: {} fleet(s), {} zone(s), {:.0}s horizon at {:.2}s ticks",
        scenario.scenario.id,
        scenario.fleets.len(),
        scenario.zones.len(),
        scenario.time.duration_s,
        scenario.time.tick_s,
    );
    for fleet in &scenario.fleets {
        println!(
            "  fleet '{}': {} agent(s) via profile '{}'",
            fleet.fleet_id, fleet.agent_count, fleet.profile_id
        );
    }
    Ok(())
}

pub(crate) fn simulate_command(paths: &WorkspacePaths, command: SimulateCommand) -> Result<()> {
    match command {
        SimulateCommand::Validate { scenario } => simulate_validate(&scenario),
        SimulateCommand::Run(args) => simulate_run(paths, args),
        SimulateCommand::Export(args) => simulate_export(paths, args),
        SimulateCommand::Compare(args) => simulate_compare(args),
        SimulateCommand::Calibrate(args) => simulate_calibrate(paths, args),
    }
}

/// The loaded dataset and one routing engine per profile.
struct SimulationData {
    topology: Arc<TopologyBundle>,
    engines: BTreeMap<String, Arc<PreparedRoutingEngine>>,
    first_profile_document: ProfileDocument,
}

impl SimulationData {
    /// The simulation network without a run, for imports and exports.
    fn network(&self, scenario: &SimulationScenario) -> Result<Arc<SimNetwork>> {
        let mut metrics = Vec::new();
        let mut seen: Vec<&str> = Vec::new();
        for fleet in &scenario.fleets {
            if seen.contains(&fleet.profile_id.as_str()) {
                continue;
            }
            seen.push(&fleet.profile_id);
            let engine = self.engines.get(&fleet.profile_id).with_context(|| {
                format!("no --profile covers the profile_id '{}'", fleet.profile_id)
            })?;
            metrics.push(engine.metrics_arc());
        }
        build_sim_network(&self.topology, &metrics)
    }
}

fn load_simulation_data(
    paths: &WorkspacePaths,
    data: &SimulateDataArgs,
    scenario: &SimulationScenario,
) -> Result<SimulationData> {
    if data.profiles.is_empty() {
        anyhow::bail!(
            "pass at least one --profile covering the fleet profile_ids: {}",
            scenario
                .fleets
                .iter()
                .map(|fleet| fleet.profile_id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }

    let dataset_manifest = read_dataset_manifest(paths, &data.dataset)
        .with_context(|| format!("reading dataset manifest for '{}'", data.dataset))?;
    let topology_ref = dataset_manifest
        .topology_bundle
        .clone()
        .context("dataset is missing a topology bundle; run `netweevil dataset import` first")?;
    println!("loading topology bundle {}", topology_ref.path);
    let topology = Arc::new(
        read_topology_bundle(&topology_ref.path)
            .with_context(|| format!("reading topology bundle {}", topology_ref.path))?,
    );
    let acceleration = dataset_manifest
        .acceleration_bundle
        .as_ref()
        .map(|bundle_ref| {
            read_acceleration_bundle(&bundle_ref.path)
                .with_context(|| format!("reading acceleration bundle {}", bundle_ref.path))
                .map(Arc::new)
        })
        .transpose()?;
    if acceleration.is_none() {
        eprintln!(
            "warning: dataset '{}' has no acceleration bundle; agent dispatch will fall back to \
             plain bidirectional Dijkstra and can be orders of magnitude slower. Re-import the \
             dataset with `netweevil dataset import` to build one.",
            data.dataset
        );
    }

    let compiled_manifests = read_compiled_profile_manifests(paths)?;
    let mut engines: BTreeMap<String, Arc<PreparedRoutingEngine>> = BTreeMap::new();
    let mut first_profile_document: Option<ProfileDocument> = None;
    for profile_path in &data.profiles {
        let document = load_profile(profile_path)
            .with_context(|| format!("loading {}", profile_path.display()))?;
        document.validate()?;
        let compiled_manifest = compiled_manifests
            .iter()
            .find(|manifest| manifest.dataset_id.0 == data.dataset && manifest.profile == document)
            .with_context(|| {
                format!(
                    "compiled bundle for profile '{}' not found; run `netweevil profile compile --dataset {} --profile {}` first",
                    document.profile.id,
                    data.dataset,
                    profile_path.display()
                )
            })?;
        let compiled_bundle: CompiledProfileBundle =
            read_compiled_profile_bundle(&compiled_manifest.bundle.path).with_context(|| {
                format!(
                    "reading compiled profile bundle {}",
                    compiled_manifest.bundle.path
                )
            })?;
        println!(
            "profile '{}' ready ({} mode)",
            document.profile.id,
            serde_json::to_string(&document.profile.mode)?.trim_matches('"')
        );
        let engine = Arc::new(
            PreparedRoutingEngine::new(
                topology.clone(),
                Arc::new(compiled_bundle),
                acceleration.clone(),
            )
            .with_context(|| format!("preparing routing engine for '{}'", document.profile.id))?,
        );
        if first_profile_document.is_none() {
            first_profile_document = Some(document.clone());
        }
        engines.insert(document.profile.id.clone(), engine);
    }
    Ok(SimulationData {
        topology,
        engines,
        first_profile_document: first_profile_document
            .context("no profile documents were loaded")?,
    })
}

fn load_run_scenario(paths: &WorkspacePaths, path: &Path) -> Result<SimulationScenario> {
    let mut scenario = load_scenario(path)?;
    scenario.resolve_cell_layers(&|layer_id, column| {
        netweevil_h3::CellLayer::load(&paths.cell_layers_dir, layer_id)?.weighted(column)
    })?;
    Ok(scenario)
}

fn apply_engine(scenario: &mut SimulationScenario, engine: Option<EngineArg>) {
    match engine {
        Some(EngineArg::Tick) => scenario.time.engine = EngineKind::Tick,
        Some(EngineArg::Queue) => scenario.time.engine = EngineKind::Queue,
        None => {}
    }
}

/// Runs a scenario and prints progress every two seconds.
fn run_with_progress(
    scenario: &SimulationScenario,
    data: &SimulationData,
) -> Result<(SimulationResult, Arc<SimNetwork>)> {
    let runner = SimulationRunner::new(
        scenario.clone(),
        data.topology.clone(),
        data.engines.clone(),
    )
    .context("building simulation runner")?;
    let network = runner.network();
    let handle = runner.handle();

    // Progress reporter while the engine runs on this thread.
    let progress_handle = handle.clone();
    // The reporter stops when the run ends, not at its next report.
    let (done, ended) = std::sync::mpsc::channel::<()>();
    let reporter = std::thread::spawn(move || {
        loop {
            let wait = ended.recv_timeout(std::time::Duration::from_secs(2));
            if wait != Err(std::sync::mpsc::RecvTimeoutError::Timeout) {
                break;
            }
            let status = progress_handle.status();
            match status.state {
                SimRunState::Completed | SimRunState::Cancelled | SimRunState::Failed => break,
                SimRunState::Pending => {}
                _ => {
                    let note = if status.message.starts_with("assignment") {
                        format!(" [{}]", status.message)
                    } else {
                        String::new()
                    };
                    println!(
                        "  t={:>6.0}s active={} arrived={}/{} frames={}{note}",
                        status.sim_time_s,
                        status.agents_active,
                        status.agents_arrived,
                        status.agents_total,
                        status.frames_available,
                    );
                }
            }
        }
    });

    println!(
        "running scenario '{}' (seed {})",
        scenario.scenario.id, scenario.scenario.seed
    );
    let result = runner.run().context("running simulation");
    drop(done);
    let _ = reporter.join();
    let result = result?;
    Ok((result, network))
}

fn print_count_comparison(
    counts: &[LinkCount],
    result: &SimulationResult,
) -> Result<netweevil_simulate::CountComparison> {
    let trajectories = result
        .trajectories
        .as_deref()
        .context("a comparison with counts needs output.store_trajectories: true")?;
    let comparison = compare_counts(trajectories, counts, result.summary.simulated_s);
    println!(
        "counts: {} row(s), observed {:.0}, simulated {:.0}, RMSE {:.1} ({:.1}%), mean GEH {:.2}, GEH<5 {:.1}%, demand scale {:.3}",
        comparison.rows.len(),
        comparison.observed_total,
        comparison.simulated_total,
        comparison.rmse,
        comparison.rmse_pct,
        comparison.mean_geh,
        comparison.geh_below_5_share * 100.0,
        comparison.suggested_scale,
    );
    Ok(comparison)
}

pub(crate) fn simulate_run(paths: &WorkspacePaths, args: SimulateRunArgs) -> Result<()> {
    let mut scenario = load_run_scenario(paths, &args.document)?;
    apply_engine(&mut scenario, args.engine);
    let planned =
        args.planner.scenario.is_some() || args.planner.plan.is_some() || args.seeds.is_some();
    if planned && args.trips.is_none() && args.od_matrix.is_none() {
        return planned::run(paths, &args, &scenario);
    }
    if args.keep_results && !planned {
        anyhow::bail!("--keep-results needs --scenario, --plan or --seeds");
    }
    let data = load_simulation_data(paths, &args.data, &scenario)?;

    if args.trips.is_some() || args.od_matrix.is_some() {
        let fleet_index = match &args.demand_fleet {
            Some(fleet_id) => scenario
                .fleets
                .iter()
                .position(|fleet| &fleet.fleet_id == fleet_id)
                .with_context(|| format!("--demand-fleet '{fleet_id}' is not in the scenario"))?,
            None => 0,
        };
        if let Some(path) = &args.trips {
            let network = data.network(&scenario)?;
            let trips = read_trips(path, &args.export.crs, &network, args.keep_routes)?;
            println!("{} trip(s) read from {}", trips.len(), path.display());
            let fleet = &mut scenario.fleets[fleet_index];
            fleet.agent_count = 0;
            fleet.demand.od_matrix = None;
            fleet.demand.trips = trips;
        }
        if let Some(path) = &args.od_matrix {
            let matrix = read_od_matrix(path)?;
            println!(
                "{} OD pair(s) read from {}",
                matrix.entries.len(),
                path.display()
            );
            let fleet = &mut scenario.fleets[fleet_index];
            fleet.agent_count = 0;
            fleet.demand.od_matrix = Some(matrix);
        }
        scenario.validate()?;
        if planned {
            drop(data);
            return planned::run(paths, &args, &scenario);
        }
    }
    let link_exports = args
        .export
        .exports
        .iter()
        .any(|format| matches!(format, ExportFormat::LinksCsv | ExportFormat::LinksGeojson));
    if link_exports {
        if scenario.time.engine != EngineKind::Queue {
            anyhow::bail!("the link exports need the queue engine; pass --engine queue");
        }
        scenario.output.link_intervals = true;
    }
    let counts = args
        .counts
        .as_ref()
        .map(|path| read_counts(path, args.export.export_interval_s))
        .transpose()?;
    let SimulationData {
        first_profile_document,
        ..
    } = &data;
    let first_profile_document = first_profile_document.clone();
    let topology = data.topology.clone();

    let (mut result, network) = run_with_progress(&scenario, &data)?;

    let out_dir = args
        .out_dir
        .clone()
        .unwrap_or_else(|| paths.runs_dir.clone());
    fs::create_dir_all(&out_dir)
        .with_context(|| format!("creating output directory {}", out_dir.display()))?;
    let stem = format!("simulation-{}", scenario.scenario.id);

    let mut export_paths = Vec::new();
    let mut exports = args.export.exports.clone();
    exports.sort();
    exports.dedup();
    for format in exports {
        export_paths.extend(write_export(
            &ExportContext {
                result: &result,
                network: &network,
                topology: &topology,
                out_dir: &out_dir,
                stem: &stem,
                crs: &args.export.crs,
                interval_s: args.export.export_interval_s,
                timezone: &args.export.timezone,
            },
            format,
        )?);
    }
    if let Some(counts) = &counts {
        let comparison = print_count_comparison(counts, &result)?;
        let path = out_dir.join(format!("{stem}-counts-comparison.csv"));
        fs::write(&path, comparison.to_csv())
            .with_context(|| format!("writing {}", path.display()))?;
        export_paths.push(path);
    }

    let temporal = args.temporal_geojson.then(|| {
        let fleet_ids: Vec<String> = result
            .fleets
            .iter()
            .map(|fleet| fleet.fleet_id.clone())
            .collect();
        frames_to_temporal_geojson(&result.frames, &network, &fleet_ids, "2026-01-01T00:00:00")
    });
    if args.summary_only {
        result.trajectories = None;
        result.frames.clear();
    }
    let result_path = out_dir.join(format!("{stem}-result.json"));
    netweevil_persist::write_compact_json(&result_path, &result)?;

    let busy_path = out_dir.join(format!("{stem}-busy-segments.geojson"));
    netweevil_persist::write_compact_json(
        &busy_path,
        &edge_usage_to_geojson(&result.edge_usage, &network, args.min_traversals),
    )?;

    let congestion_path = out_dir.join(format!("{stem}-congestion.geojson"));
    netweevil_persist::write_compact_json(
        &congestion_path,
        &edge_bins_to_geojson(&result.edge_bins, &network, 0.0),
    )?;

    let mut temporal_path = None;
    if let Some(temporal) = &temporal {
        let path = out_dir.join(format!("{stem}-temporal.geojson"));
        netweevil_persist::write_compact_json(&path, temporal)?;
        temporal_path = Some(path);
    }

    let mut manifest = new_run_manifest(
        RunKind::Simulation,
        args.data.dataset.clone(),
        &first_profile_document,
        args.document.display().to_string(),
        RunStatus::Succeeded,
        format!(
            "Simulation '{}' moved {} agent(s) across {} fleet(s): {} arrived, {} reroute(s), {:.0}s simulated in {} ms wall time.",
            scenario.scenario.id,
            result.summary.agents_total,
            result.fleets.len(),
            result.summary.agents_arrived,
            result.summary.total_reroutes,
            result.summary.simulated_s,
            result.summary.wall_time_ms,
        ),
        software_info(),
        None,
        algorithm_info("mesoscopic_queue_simulation", "none"),
        match scenario.time.engine {
            EngineKind::Tick => {
                "Agent-based mesoscopic queue simulation: exact shortest-path dispatch per agent, \
                 density-dependent edge speeds, storage/outflow capacities with spillback, traffic \
                 signal gates, and live congested rerouting. Deterministic for a fixed scenario seed."
            }
            EngineKind::Queue => {
                "Agent-based event-driven queue simulation: exact shortest-path dispatch per agent, \
                 links between junctions with density-dependent running times and exit queues, \
                 outflow and storage capacities with spillback, traffic signal gates, and rerouting \
                 rounds on live link times. Deterministic for a fixed scenario seed."
            }
        },
    )?;
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;

    println!("simulation result written to {}", result_path.display());
    println!("busy segments written to {}", busy_path.display());
    println!("congestion bins written to {}", congestion_path.display());
    if let Some(path) = temporal_path {
        println!("temporal frames written to {}", path.display());
    }
    for path in &export_paths {
        println!("export written to {}", path.display());
    }
    println!("run manifest written to {}", manifest_path.display());
    if let Some(network) = &result.network {
        println!(
            "  network: {:.0} vehicle-km, {:.1} vehicle-h, {:.1} delay-h, mean speed {:.1} km/h",
            network.vehicle_km, network.vehicle_hours, network.delay_hours, network.mean_speed_kph
        );
    }
    if let Some(emissions) = &result.emissions {
        println!(
            "  emissions: {:.1} kg CO2, {:.1} l fuel",
            emissions.co2_kg, emissions.fuel_l
        );
    }
    if let Some(assignment) = &result.assignment {
        for iteration in &assignment.iterations {
            println!(
                "  assignment iteration {}: gap {:.4}, mean travel {:.0}s, {} of {} replanned agent(s) switched",
                iteration.iteration,
                iteration.relative_gap,
                iteration.mean_travel_time_s,
                iteration.switched,
                iteration.replanned,
            );
        }
        println!(
            "  assignment {}",
            if assignment.converged {
                "converged"
            } else {
                "stopped at the iteration limit"
            }
        );
    }
    for fleet in &result.fleets {
        println!(
            "  fleet '{}' [{}]: dispatched {}/{} arrived {} mean travel {:.0}s mean delay {:.0}s reroutes {}",
            fleet.fleet_id,
            fleet.mode,
            fleet.dispatched,
            fleet.requested,
            fleet.arrived,
            fleet.mean_travel_time_s.unwrap_or(0.0),
            fleet.mean_delay_s.unwrap_or(0.0),
            fleet.reroutes,
        );
    }
    Ok(())
}

fn read_result(path: &Path) -> Result<SimulationResult> {
    let file = fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    serde_json::from_reader(std::io::BufReader::new(file))
        .with_context(|| format!("parsing simulation result {}", path.display()))
}

pub(crate) fn simulate_export(paths: &WorkspacePaths, args: SimulateExportArgs) -> Result<()> {
    if args.options.exports.is_empty() {
        anyhow::bail!("pass at least one --export");
    }
    let result = read_result(&args.result)?;
    let data = load_simulation_data(paths, &args.data, &result.scenario)?;
    let network = data.network(&result.scenario)?;
    let out_dir = match &args.out_dir {
        Some(dir) => dir.clone(),
        None => args
            .result
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_default(),
    };
    fs::create_dir_all(&out_dir)
        .with_context(|| format!("creating output directory {}", out_dir.display()))?;
    let stem = format!("simulation-{}", result.scenario.scenario.id);
    let mut exports = args.options.exports.clone();
    exports.sort();
    exports.dedup();
    for format in exports {
        for path in write_export(
            &ExportContext {
                result: &result,
                network: &network,
                topology: &data.topology,
                out_dir: &out_dir,
                stem: &stem,
                crs: &args.options.crs,
                interval_s: args.options.export_interval_s,
                timezone: &args.options.timezone,
            },
            format,
        )? {
            println!("export written to {}", path.display());
        }
    }
    Ok(())
}

pub(crate) fn simulate_compare(args: SimulateCompareArgs) -> Result<()> {
    let base = read_result(&args.base)?;
    let other = read_result(&args.other)?;
    let comparison = compare_results(&base, &other, args.edges);
    print!("{}", comparison.to_text());
    if let Some(path) = &args.out {
        netweevil_persist::write_json(path, &comparison)?;
        println!("comparison written to {}", path.display());
    }
    Ok(())
}

pub(crate) fn simulate_calibrate(
    paths: &WorkspacePaths,
    args: SimulateCalibrateArgs,
) -> Result<()> {
    let mut scenario = load_run_scenario(paths, &args.scenario)?;
    apply_engine(&mut scenario, args.engine);
    scenario.output.store_trajectories = true;
    let data = load_simulation_data(paths, &args.data, &scenario)?;
    let counts = read_counts(&args.counts, args.counts_interval_s)?;
    if counts.is_empty() {
        anyhow::bail!("{} has no counts", args.counts.display());
    }
    println!(
        "{} count(s) read from {}",
        counts.len(),
        args.counts.display()
    );

    let mut total_scale = 1.0f64;
    for iteration in 1..=args.iterations.max(1) {
        println!("calibration run {iteration} at demand scale {total_scale:.3}");
        let (result, _) = run_with_progress(&scenario, &data)?;
        let comparison = print_count_comparison(&counts, &result)?;
        let step = comparison.suggested_scale.clamp(0.25, 4.0);
        if (step - 1.0).abs() <= args.tolerance || iteration == args.iterations.max(1) {
            break;
        }
        scenario.scale_demand(step);
        scenario.validate()?;
        total_scale *= step;
    }
    netweevil_persist::write_json(&args.out, &scenario)?;
    println!(
        "calibrated scenario written to {} (demand scale {total_scale:.3})",
        args.out.display()
    );
    Ok(())
}

fn print_out_dir(directory: &Path) {
    println!(
        "runs of every scenario and seed are in {}",
        directory.display()
    );
}
