//! `netweevil` — the command-line interface for OSM routing research:
//! dataset import, profile compilation, analyses (route/OD/matrix/service
//! areas/accessibility), GTFS transit, traffic simulation, reports,
//! performance benchmarks, and the local HTTP API server.

/// Sends every `println!` of this crate through [`out::line`], so that
/// `--output json` can hold the lines back and print one JSON document.
macro_rules! println {
    () => { $crate::out::line(String::new()) };
    ($($arg:tt)*) => { $crate::out::line(format!($($arg)*)) };
}

mod analyze;
mod api;
mod bench;
mod cache;
mod dataset;
mod demand;
mod edits;
mod experiment;
mod h3;
mod indoor;
mod out;
mod planner;
mod profile;
mod progress_bar;
mod report;
mod simulate;
mod traffic;
mod transit;
mod transit_edits;
mod transit_network;

use std::env;

use anyhow::{Context, Result};
use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};
use netweevil_persist::WorkspacePaths;
use netweevil_persist::manifest::{AlgorithmInfo, SoftwareInfo};
use tracing_subscriber::EnvFilter;

use crate::analyze::{
    AnalyzeCommand, analyze_accessibility, analyze_betweenness, analyze_directions, analyze_matrix,
    analyze_od, analyze_route, analyze_route_batch, analyze_scenario_batch, analyze_service_area,
    analyze_service_area_sequence, analyze_transit_batch, analyze_transit_route, analyze_trip,
};
use crate::api::{ApiCommand, BootstrapArgs, McpCommand, api_serve, bootstrap, mcp_serve};
use crate::bench::{
    BenchCommand, bench_bulk, bench_compare, bench_corpus, bench_cost_model, bench_http, bench_run,
    bench_traffic, bench_transit, bench_trip, bench_verify,
};
use crate::cache::{CacheCommand, cache_list, cache_prune};
use crate::dataset::{
    DatasetCommand, dataset_audit, dataset_compact, dataset_fetch, dataset_import, dataset_list,
    dataset_update,
};
use crate::demand::{DemandCommand, demand_command};
use crate::edits::{EditsCommand, edits_command};
use crate::experiment::{ExperimentCommand, experiment_run};
use crate::h3::{H3Command, h3_command};
use crate::indoor::{IndoorCommand, indoor_command};
use crate::planner::{PlanCommand, ScenarioCommand, plan_command, scenario_command};
use crate::profile::{ProfileCommand, profile_compile, profile_validate};
use crate::report::{ReportCommand, report_render};
use crate::simulate::{SimulateCommand, simulate_command};
use crate::traffic::{TrafficCommand, traffic_command};
use crate::transit::{
    TransitBindingsCommand, TransitCommand, TransitTransfersCommand, transit_apply_bindings,
    transit_build_transfers, transit_clip, transit_import, transit_list,
};

fn main() -> std::process::ExitCode {
    tracing_subscriber::fmt()
        .with_env_filter(EnvFilter::from_default_env())
        .with_target(false)
        // Logs go to stderr so that stdout holds only results (JSON, tables)
        // and the MCP stream of `mcp serve`.
        .with_writer(std::io::stderr)
        .compact()
        .init();

    let matches = Cli::command().get_matches();
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(error) => error.exit(),
    };
    out::set_json_mode(cli.output == OutputFormat::Json);
    netweevil_query::set_point_file_readers(analyze::GIS_POINT_FILE_READERS);
    // The subcommand path, for example `analyze route`.
    let mut names = Vec::new();
    let mut level = &matches;
    while let Some((name, sub)) = level.subcommand() {
        names.push(name.to_string());
        level = sub;
    }
    let bar =
        progress_bar::ProgressBar::for_command(cli.progress, names.first().map(String::as_str));
    let outcome = match &bar {
        Some(bar) => bar.run(|| run(cli)),
        None => run(cli),
    };
    out::finish(&names.join(" "), outcome)
}

/// Environment variable that sets how searches hold their per-state labels:
/// `auto` (the default), `dense` or `sparse`.
const SEARCH_MEMORY_ENV: &str = "NETWEEVIL_SEARCH_MEMORY";

/// Applies [`SEARCH_MEMORY_ENV`] to every search of this process.
fn apply_search_memory_setting() -> Result<()> {
    let Some(value) = env::var_os(SEARCH_MEMORY_ENV) else {
        return Ok(());
    };
    let mode = value
        .to_str()
        .unwrap_or_default()
        .parse::<netweevil_query::SearchMemory>()
        .map_err(|error| anyhow::anyhow!("{SEARCH_MEMORY_ENV}: {error}"))?;
    netweevil_query::set_search_memory(mode);
    Ok(())
}

/// Environment variable that turns the memory checks of imports and profile
/// compiles `off`, for the imports of an API server as for `dataset import`.
const MEMORY_CHECK_ENV: &str = "NETWEEVIL_MEMORY_CHECK";

/// Applies [`MEMORY_CHECK_ENV`] to this process.
fn apply_memory_check_setting() -> Result<()> {
    match env::var_os(MEMORY_CHECK_ENV)
        .as_deref()
        .map(|value| value.to_str().unwrap_or_default())
    {
        None | Some("on") => {}
        Some("off") => netweevil_ingest::set_memory_check(false),
        Some(other) => {
            anyhow::bail!("{MEMORY_CHECK_ENV}: '{other}' is not one of on, off")
        }
    }
    Ok(())
}

fn run(cli: Cli) -> Result<()> {
    apply_search_memory_setting()?;
    apply_memory_check_setting()?;
    let cwd = env::current_dir().context("resolving current directory")?;
    let paths = WorkspacePaths::discover(cwd)?;

    match cli.command {
        Command::Dataset { command: dataset } => match dataset {
            DatasetCommand::Import(args) => dataset_import(&paths, args),
            DatasetCommand::Fetch(args) => dataset_fetch(&paths, args),
            DatasetCommand::Audit(args) => dataset_audit(&paths, args),
            DatasetCommand::Update(args) => dataset_update(&paths, args),
            DatasetCommand::Compact(args) => dataset_compact(&paths, args),
            DatasetCommand::List => dataset_list(&paths),
            DatasetCommand::States { dataset } => dataset::dataset_states(&paths, &dataset),
            DatasetCommand::Restore { dataset, state } => {
                dataset::dataset_restore(&paths, &dataset, state)
            }
        },
        Command::Transit { command: transit } => match transit {
            TransitCommand::Catalog { command } => {
                transit::catalog::transit_catalog(&paths, command)
            }
            TransitCommand::Fetch(args) => transit::transit_fetch(&paths, *args),
            TransitCommand::Import(args) => transit_import(&paths, args),
            TransitCommand::Clip(args) => transit_clip(&paths, args),
            TransitCommand::Bindings { command } => match command {
                TransitBindingsCommand::Apply(args) => transit_apply_bindings(&paths, args),
            },
            TransitCommand::Transfers { command } => match command {
                TransitTransfersCommand::Build(args) => transit_build_transfers(&paths, args),
            },
            TransitCommand::List => transit_list(&paths),
            TransitCommand::Edit { command } => transit_edits::edit(&paths, command),
            TransitCommand::FeedSet { command } => transit_network::feed_set(&paths, command),
            TransitCommand::Links { command } => transit_network::links(&paths, command),
            TransitCommand::Realtime { command } => transit_network::realtime(&paths, command),
        },
        Command::Traffic { command } => traffic_command(&paths, command),
        Command::Indoor { command } => indoor_command(&paths, command),
        Command::H3 { command } => h3_command(&paths, command),
        Command::Demand { command } => demand_command(&paths, command),
        Command::Profile { command: profile } => match profile {
            ProfileCommand::Validate { profile } => profile_validate(&profile),
            ProfileCommand::Compile {
                dataset,
                profile,
                skip_memory_check,
            } => {
                if skip_memory_check {
                    netweevil_ingest::set_memory_check(false);
                }
                profile_compile(&paths, &dataset, &profile)
            }
        },
        Command::Analyze { command: analyze } => match analyze {
            AnalyzeCommand::Route(args) => analyze_route(&paths, args),
            AnalyzeCommand::Directions(args) => analyze_directions(&paths, args),
            AnalyzeCommand::RouteBatch(args) => analyze_route_batch(&paths, args),
            AnalyzeCommand::Od(args) => analyze_od(&paths, args),
            AnalyzeCommand::Matrix(args) => analyze_matrix(&paths, args),
            AnalyzeCommand::Accessibility(args) => analyze_accessibility(&paths, args),
            AnalyzeCommand::ServiceArea(args) => analyze_service_area(&paths, args),
            AnalyzeCommand::ServiceAreaSequence(args) => {
                analyze_service_area_sequence(&paths, args)
            }
            AnalyzeCommand::Betweenness(args) => analyze_betweenness(&paths, args),
            AnalyzeCommand::ScenarioBatch(args) => analyze_scenario_batch(&paths, args),
            AnalyzeCommand::ResilientRoute(args) => analyze::analyze_resilient_route(&paths, args),
            AnalyzeCommand::Bottlenecks(args) => analyze::analyze_bottlenecks(&paths, args),
            AnalyzeCommand::Structures(args) => analyze::analyze_structures(&paths, args),
            AnalyzeCommand::TransitRoute(args) => analyze_transit_route(&paths, args),
            AnalyzeCommand::TransitBatch(args) => analyze_transit_batch(&paths, args),
            AnalyzeCommand::Trip(args) => analyze_trip(&paths, args),
            AnalyzeCommand::LocationAllocation(args) => {
                analyze::analyze_location_allocation(&paths, args)
            }
            AnalyzeCommand::Vrp(args) => analyze::analyze_vrp(&paths, args),
            AnalyzeCommand::IndoorRoute(args) => indoor::analyze_indoor_route(&paths, args),
            AnalyzeCommand::DoorToDoor(args) => indoor::analyze_door_to_door(&paths, args),
        },
        Command::Scenario { command } => scenario_command(&paths, command),
        Command::Plan { command } => plan_command(&paths, command),
        Command::Edits { command } => edits_command(&paths, command),
        Command::Experiment {
            command: experiment,
        } => match experiment {
            ExperimentCommand::Run { study } => experiment_run(&paths, &study),
        },
        Command::Simulate { command: simulate } => simulate_command(&paths, simulate),
        Command::Report { command: report } => match report {
            ReportCommand::Render { manifest, out } => report_render(&manifest, out.as_deref()),
        },
        Command::Cache { command: cache } => match cache {
            CacheCommand::List => cache_list(&paths),
            CacheCommand::Prune { dry_run } => cache_prune(&paths, dry_run),
        },
        Command::Bench { command: bench } => match bench {
            BenchCommand::Corpus(args) => bench_corpus(&paths, args),
            BenchCommand::Run(args) => bench_run(&paths, args),
            BenchCommand::Http(args) => bench_http(args),
            BenchCommand::Compare(args) => bench_compare(args),
            BenchCommand::Trip(args) => bench_trip(&paths, args),
            BenchCommand::Transit(args) => bench_transit(&paths, args),
            BenchCommand::Traffic(args) => bench_traffic(&paths, args),
            BenchCommand::CostModel(args) => bench_cost_model(&paths, args),
            BenchCommand::Bulk(args) => bench_bulk(args),
            BenchCommand::Verify(command) => bench_verify(&paths, command),
        },
        Command::Api { command: api } => match api {
            ApiCommand::Serve(args) => api_serve(paths, args),
        },
        Command::Mcp { command: mcp } => match mcp {
            McpCommand::Serve(args) => mcp_serve(paths, args),
        },
        Command::Bootstrap(args) => bootstrap(paths, args),
    }
}

#[derive(Parser, Debug)]
#[command(
    name = "netweevil",
    version,
    about = "Analyze OSM road networks, GTFS transit and traffic on your computer",
    after_help = "With `--output json`, a command prints one JSON document on stdout when it ends: \
                  `ok`, `command`, `messages`, the `files` that it wrote, the `result` when that \
                  is a JSON file of at most 1 MB, and `error` with `causes` on failure. Log lines \
                  go to stderr. Exit codes: 0 success, 1 failure, 2 wrong arguments."
)]
struct Cli {
    /// Output on stdout: `text`, or `json` for one JSON document when the command ends
    #[arg(long, global = true, value_enum, default_value_t = OutputFormat::Text)]
    output: OutputFormat,
    /// Progress line of long analyses on stderr: `auto` shows it on a terminal, `on` always
    #[arg(long, global = true, value_enum, default_value_t = progress_bar::ProgressMode::Auto)]
    progress: progress_bar::ProgressMode,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum OutputFormat {
    Text,
    Json,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Import, update, audit and list road network datasets.
    Dataset {
        #[command(subcommand)]
        command: DatasetCommand,
    },
    /// Import GTFS feeds and prepare them for transit routing.
    Transit {
        #[command(subcommand)]
        command: TransitCommand,
    },
    /// Import historical speeds and route with traffic.
    Traffic {
        #[command(subcommand)]
        command: TrafficCommand,
    },
    /// Import, list, show and remove indoor sites.
    Indoor {
        #[command(subcommand)]
        command: IndoorCommand,
    },
    /// Build and convert H3 cell layers: population, POIs, network density.
    H3 {
        #[command(subcommand)]
        command: H3Command,
    },
    /// Build demand, candidate-site and environment layers from OSM,
    /// Overture and custom data.
    Demand {
        #[command(subcommand)]
        command: DemandCommand,
    },
    /// Validate routing profiles and compile them for a dataset.
    Profile {
        #[command(subcommand)]
        command: ProfileCommand,
    },
    /// Run routing analyses and save each result as a run.
    Analyze {
        #[command(subcommand)]
        command: AnalyzeCommand,
    },
    /// Store, check, share and convert scenarios, parts and plans.
    Scenario {
        #[command(subcommand)]
        command: ScenarioCommand,
    },
    /// Compare the scenarios of a plan over its analyses.
    Plan {
        #[command(subcommand)]
        command: PlanCommand,
    },
    /// Change the street network, with undo, history and change files.
    Edits {
        #[command(subcommand)]
        command: EditsCommand,
    },
    /// Run reproducible study files.
    Experiment {
        #[command(subcommand)]
        command: ExperimentCommand,
    },
    /// Validate and run agent-based traffic simulations.
    Simulate {
        #[command(subcommand)]
        command: SimulateCommand,
    },
    /// Render reports from run manifests.
    Report {
        #[command(subcommand)]
        command: ReportCommand,
    },
    /// List and prune compiled profiles and bundle files.
    Cache {
        #[command(subcommand)]
        command: CacheCommand,
    },
    /// Measure routing speed and quality.
    Bench {
        #[command(subcommand)]
        command: BenchCommand,
    },
    /// Run the HTTP API server.
    Api {
        #[command(subcommand)]
        command: ApiCommand,
    },
    /// Run the Model Context Protocol (MCP) server for AI agents.
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Start the API and web console in setup mode for a new workspace.
    Bootstrap(BootstrapArgs),
}

pub(crate) fn software_info() -> SoftwareInfo {
    SoftwareInfo {
        executable: "netweevil".to_string(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        git_commit: option_env!("NETWEEVIL_GIT_COMMIT").map(ToString::to_string),
    }
}

/// Every CLI run executes over the same directed-edge graph model, so callers
/// only vary the engine and acceleration labels.
pub(crate) fn algorithm_info(
    engine: impl Into<String>,
    acceleration: impl Into<String>,
) -> AlgorithmInfo {
    AlgorithmInfo {
        engine: engine.into(),
        graph_model: "directed_edge_graph".to_string(),
        acceleration: acceleration.into(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use clap::CommandFactory;

    use super::Cli;

    /// Every subcommand needs its own `about` text. A text shared by siblings
    /// means the doc comment of a flattened argument struct leaked.
    #[test]
    fn every_subcommand_has_its_own_about_text() {
        fn walk(command: &clap::Command, path: &str, problems: &mut Vec<String>) {
            let mut seen = BTreeSet::new();
            for sub in command.get_subcommands() {
                let sub_path = format!("{path} {}", sub.get_name());
                let about = sub.get_about().map(ToString::to_string).unwrap_or_default();
                if about.trim().is_empty() {
                    problems.push(format!("{sub_path}: no about text"));
                } else if !seen.insert(about.clone()) {
                    problems.push(format!("{sub_path}: about text repeats a sibling: {about}"));
                }
                walk(sub, &sub_path, problems);
            }
        }
        let command = Cli::command();
        command.clone().debug_assert();
        let mut problems = Vec::new();
        walk(&command, "netweevil", &mut problems);
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }
}
