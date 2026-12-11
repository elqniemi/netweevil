//! `analyze location-allocation`: choose facility sites for a demand
//! surface, as `POST /v1/location-allocation` does, from a request file,
//! from flags, or from a file with flags on top.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::{Args, ValueEnum};
use netweevil_feeds::CatalogReference;
use netweevil_feedstore::stored_region_feeds;
use netweevil_h3::CellLayer;
use netweevil_persist::manifest::{RunKind, RunStatus, new_run_manifest};
use netweevil_persist::{WorkspacePaths, write_json, write_run_manifest};
use netweevil_profile::{ProfileDocument, load_profile};
use netweevil_query::{PreparedRoutingEngine, read_request_document};
use netweevil_siting::{
    PointColumns, SitingHost, SitingOutcome, SitingRequest, StopNetwork, StreetEngine, Table,
    demand_from_rows, points_from_file, sites_from_rows,
};
use netweevil_transit::{PreparedTransitRouter, TransitFeedManifest, TransitModeOptions};
use netweevil_transit_edits::{EditHost, StreetHost, unchosen_feeds};
use netweevil_transit_network::{FeedSelection, NetworkStore};

use crate::transit_edits::{edit_host, edit_use, ready_edits, warn_notes};
use crate::transit_network::RealtimeArg;
use serde_json::{Value, json};

use crate::planner::{Call, PlannerArgs};

use super::{StoredRun, inline_cost_model_layers, prepared_engine};
use crate::transit::catalog::{OfflineArgs, is_reference, print_credit};
use crate::transit::{prepare_registered_transit_router, read_transit_manifest};
use crate::{algorithm_info, software_info};

#[derive(Args, Debug)]
pub(crate) struct LocationAllocationArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML). Repeat it for every street
    /// mode; a mode names a profile by its id and the first is the default.
    #[arg(long, required = true)]
    profile: Vec<PathBuf>,
    /// Id of an imported transit feed. Repeat it for every feed a transit
    /// mode uses. `catalog:<region>/<name>` fetches a feed of the catalogue
    /// on first use, and `catalog:<region>` all feeds of a region; a mode
    /// then names the feed as `fi_hsl` for `fi/hsl`.
    #[arg(long)]
    feed: Vec<String>,
    #[command(flatten)]
    offline: OfflineArgs,
    /// Location-allocation request (.json, .yml or .yaml), as the
    /// `request` of `POST /v1/location-allocation` or the whole payload.
    /// The flags below replace parts of it.
    #[arg(long)]
    request: Option<PathBuf>,
    /// Demand points: CSV with `lon` and `lat` columns (or a `wkt` column
    /// of points) and optional `id`, `weight` and `segment` columns,
    /// GeoJSON points with those properties, or a GeoPackage point layer
    /// as `FILE.gpkg[:LAYER]`. Other numeric columns become weight fields
    /// for scenarios.
    #[arg(long, conflicts_with = "demand_layer")]
    demand: Option<PathBuf>,
    /// Demand from a stored cell layer.
    #[arg(long, requires = "demand_column")]
    demand_layer: Option<String>,
    /// Weight column of `--demand-layer`, or of the `--demand` file in
    /// place of `weight`.
    #[arg(long)]
    demand_column: Option<String>,
    /// Candidate sites: CSV, GeoJSON points or a GeoPackage point layer
    /// (`FILE.gpkg[:LAYER]`) with optional `id`, `role`, `capacity`,
    /// `fixed_cost` and `attractiveness` columns.
    #[arg(long, group = "candidate_source")]
    candidates: Option<PathBuf>,
    /// Candidate sites from the cells of a stored layer.
    #[arg(long, group = "candidate_source")]
    candidates_layer: Option<String>,
    /// Every demand location is a candidate site.
    #[arg(long, group = "candidate_source")]
    candidates_from_demand: bool,
    /// Candidate sites on a grid of this spacing (metres) over the demand.
    #[arg(long, group = "candidate_source", value_name = "METRES")]
    candidates_grid: Option<f64>,
    /// Candidate sites at the centres of H3 cells of this resolution over
    /// the demand.
    #[arg(long, group = "candidate_source", value_name = "RESOLUTION")]
    candidates_h3: Option<u8>,
    /// Travel mode as `NAME[:CUTOFF_S]`, where NAME is the id of a
    /// `--profile` (a street mode) or of a `--feed` (a transit mode, which
    /// needs `--datetime`). `FEED+FEED` is one transit mode over several
    /// feeds. Repeat it; replaces the modes of the request.
    #[arg(long, value_name = "NAME[:CUTOFF_S]")]
    mode: Vec<String>,
    /// Live data in the transit modes given by `--mode` [default: off].
    #[arg(long, value_enum, requires = "mode", value_name = "MODE")]
    realtime: Option<RealtimeArg>,
    /// Timetable edit of the transit modes given by `--mode`, as
    /// `<edit>[@<version>][:<variant>]` or `<file>.json[:<variant>]`;
    /// repeatable, the lowest first.
    #[arg(long, requires = "mode", value_name = "EDIT")]
    edit: Vec<String>,
    /// Deadline (demand travels to the facility) or departure of transit
    /// modes given by `--mode`, as local `YYYY-MM-DDTHH:MM:SS`.
    #[arg(long)]
    datetime: Option<String>,
    /// Problem to solve; replaces the objective of the request.
    #[arg(long, value_enum)]
    problem: Option<ProblemKind>,
    /// Coverage threshold on the impedance (seconds for time) of
    /// `max-coverage` and `set-cover`.
    #[arg(long, value_name = "IMPEDANCE")]
    coverage: Option<f64>,
    /// Facilities to choose, required ones included.
    #[arg(long)]
    facilities: Option<usize>,
    /// Who travels.
    #[arg(long, value_enum)]
    direction: Option<DirectionArg>,
    /// Scenario written to a `.geojson` or `.csv` result and to
    /// `--store-layer`; the base problem when absent.
    #[arg(long)]
    scenario: Option<String>,
    /// Run on the street network of a planner scenario: the id of a stored
    /// one, or a scenario file (JSON/YAML). (`--scenario` names a scenario
    /// of the demand.)
    #[arg(long, value_name = "ID_OR_FILE")]
    network_scenario: Option<PathBuf>,
    /// Run the baseline and each scenario of a plan and compare them: the
    /// id of a stored plan, or a plan file (JSON/YAML). Writes JSON.
    #[arg(long, value_name = "ID_OR_FILE", conflicts_with = "network_scenario")]
    plan: Option<PathBuf>,
    /// Store the allocation as this cell layer. Needs demand from cells.
    #[arg(long)]
    store_layer: Option<String>,
    /// Result file. `.json` writes the full result, `.geojson` the chosen
    /// sites and allocation lines, `.csv` one allocation row per demand
    /// point, `.gpkg` the sites, allocation, demand and candidates layers.
    /// Omit it to write JSON to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
    /// The one table a `.geojson`, `.csv` or `.gpkg` `--out` holds.
    #[arg(long, value_enum)]
    table: Option<TableArg>,
    /// Another result file as `TABLE=FILE`, where TABLE is `sites`,
    /// `allocation`, `demand` or `candidates` and FILE ends in `.geojson`,
    /// `.csv` or `.gpkg`. Repeat it.
    #[arg(long, value_name = "TABLE=FILE")]
    write: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum TableArg {
    /// Chosen sites with their load and catchment.
    Sites,
    /// One line per demand point, to the site that serves it.
    Allocation,
    /// Demand points with their weight and service.
    Demand,
    /// Every candidate site and whether it was chosen.
    Candidates,
}

impl From<TableArg> for Table {
    fn from(table: TableArg) -> Self {
        match table {
            TableArg::Sites => Table::Sites,
            TableArg::Allocation => Table::Allocation,
            TableArg::Demand => Table::Demand,
            TableArg::Candidates => Table::Candidates,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ProblemKind {
    /// Minimize the weighted impedance to the nearest facility.
    PMedian,
    /// Maximize the demand within `--coverage`.
    MaxCoverage,
    /// Minimize the largest impedance to the nearest facility.
    PCenter,
    /// The fewest facilities that put all demand within `--coverage`.
    SetCover,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum DirectionArg {
    /// Demand travels to the facility.
    ToFacility,
    /// The facility serves the demand.
    FromFacility,
}

/// `FILE` or `FILE.gpkg:LAYER` as a path and the layer it names.
fn file_and_layer(path: &Path) -> (PathBuf, Option<String>) {
    let text = path.to_string_lossy();
    match text.rsplit_once(':') {
        Some((file, layer))
            if file.to_ascii_lowercase().ends_with(".gpkg") && !layer.is_empty() =>
        {
            (PathBuf::from(file), Some(layer.to_string()))
        }
        _ => (path.to_path_buf(), None),
    }
}

/// Demand points of a file, in request form.
fn demand_points(path: &Path, weight_column: Option<&str>) -> Result<Value> {
    let columns = PointColumns {
        weight: weight_column.map(str::to_string),
        ..PointColumns::default()
    };
    let (file, layer) = file_and_layer(path);
    let points = demand_from_rows(
        points_from_file(&file, layer.as_deref(), &columns)?,
        &columns,
    )?;
    Ok(json!({"type": "points", "points": points}))
}

/// Candidate sites of a file, in request form.
fn candidate_points(path: &Path) -> Result<Value> {
    let columns = PointColumns::default();
    let (file, layer) = file_and_layer(path);
    let points = sites_from_rows(
        points_from_file(&file, layer.as_deref(), &columns)?,
        &columns,
    )?;
    Ok(json!({"type": "points", "points": points}))
}

/// Writes one result file by its extension. `table` picks the table of a
/// `.geojson` or `.csv` file; without it they hold what they always did.
fn write_result(
    path: &Path,
    outcome: &SitingOutcome,
    scenario: Option<&str>,
    table: Option<Table>,
) -> Result<()> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    let write_text = |text: String| -> Result<()> {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))
    };
    match (extension.as_deref(), table) {
        (Some("geojson"), None) => write_json(path, &outcome.geojson(scenario, usize::MAX)?),
        (Some("geojson"), Some(table)) => {
            write_json(path, &outcome.feature_table(table, scenario)?.to_geojson())
        }
        (Some("csv"), None | Some(Table::Allocation)) => {
            write_text(outcome.allocation_csv(scenario)?)
        }
        (Some("csv"), Some(table)) => write_text(outcome.feature_table(table, scenario)?.to_csv()),
        (Some("gpkg"), None) => {
            if let Some(parent) = path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                std::fs::create_dir_all(parent)?;
            }
            outcome.write_geopackage(path, scenario)
        }
        (Some("gpkg"), Some(table)) => {
            netweevil_siting::write_geopackage(path, &[outcome.feature_table(table, scenario)?])
        }
        (Some("json"), None) => write_json(path, &outcome.result),
        (Some("json"), Some(_)) => {
            bail!("a .json result holds the whole result; use .geojson for one table")
        }
        _ => bail!(
            "unsupported result file {}; use .json, .geojson, .csv or .gpkg",
            path.display()
        ),
    }
}

struct LoadedProfile {
    document: ProfileDocument,
    bundle_id: String,
    engine: Arc<PreparedRoutingEngine>,
}

/// The workspace on disk as the solver's source of engines and layers.
struct CliHost {
    dataset_id: String,
    edits: EditHost,
    default_profile: String,
    profiles: BTreeMap<String, LoadedProfile>,
    paths: WorkspacePaths,
    feeds: BTreeMap<String, Arc<PreparedTransitRouter>>,
    /// Of the loaded feeds.
    manifests: Vec<TransitFeedManifest>,
    offline: OfflineArgs,
    layers_dir: PathBuf,
}

impl CliHost {
    /// The loaded feeds of a catalogue reference; the reference itself when
    /// there are none.
    fn expand(&self, name: &str) -> Vec<String> {
        let feeds = match CatalogReference::parse(name) {
            Some(CatalogReference::Region(region)) => stored_region_feeds(&self.manifests, &region),
            Some(CatalogReference::Feed(id)) => {
                let of_feed = self.manifests.iter().find(|manifest| {
                    let origin = manifest.origin.as_ref();
                    origin.is_some_and(|origin| origin.catalog_id == id)
                });
                of_feed.into_iter().collect()
            }
            None => Vec::new(),
        };
        match feeds.as_slice() {
            [] => vec![name.to_owned()],
            feeds => feeds.iter().map(|feed| feed.feed_id.clone()).collect(),
        }
    }
}

impl StreetHost for CliHost {
    fn dataset_id(&self) -> &str {
        &self.dataset_id
    }

    fn engine(&self, profile_id: &str) -> Result<Arc<PreparedRoutingEngine>> {
        Ok(self.street_engine(Some(profile_id))?.engine)
    }
}

impl SitingHost for CliHost {
    fn street_engine(&self, profile_id: Option<&str>) -> Result<StreetEngine> {
        let profile_id = profile_id.unwrap_or(&self.default_profile);
        let profile = self.profiles.get(profile_id).ok_or_else(|| {
            anyhow!("mode profile '{profile_id}' is not among the --profile files")
        })?;
        Ok(StreetEngine {
            profile_id: profile_id.to_string(),
            engine: Arc::clone(&profile.engine),
        })
    }

    fn stop_network(
        &self,
        feeds: &FeedSelection,
        modes: &TransitModeOptions,
    ) -> Result<Arc<dyn StopNetwork>> {
        let store = NetworkStore::new(self.paths.transit_networks_dir());
        let edits = self.edits.store.choose(&feeds.edits)?;
        let of_edit = unchosen_feeds(feeds, &edits);
        let feeds = of_edit.as_ref().unwrap_or(feeds);
        let ids = feeds.resolve(|set| store.feeds_of_set(set), |name| Ok(self.expand(name)))?;
        let routers =
            ids.iter()
                .map(|feed_id| {
                    self.feeds.get(feed_id).cloned().ok_or_else(|| {
                        anyhow!("transit feed '{feed_id}' is not among the --feed ids")
                    })
                })
                .collect::<Result<Vec<_>>>()?;
        if feeds.is_plain(&ids) {
            return Ok(routers[0].clone());
        }
        let ready = match edits.is_empty() {
            true => None,
            false => Some(ready_edits(
                &self.edits,
                &edits,
                &routers,
                Some(modes),
                Some(self),
            )?),
        };
        if let Some(edits) = &ready {
            warn_notes(&edits.notes);
        }
        let view = crate::transit_network::join(
            &self.paths,
            &store,
            routers,
            feeds,
            self.offline,
            ready.as_ref(),
        )?;
        Ok(Arc::new(view))
    }

    fn cell_layer(&self, layer_id: &str) -> Result<CellLayer> {
        CellLayer::load(&self.layers_dir, layer_id)
    }
}

/// The request of the file with the flags applied, and the layer to store.
fn effective_request(
    args: &LocationAllocationArgs,
    profile_ids: &[String],
) -> Result<(SitingRequest, Option<String>)> {
    let mut store_layer = args.store_layer.clone();
    let mut request = match &args.request {
        Some(path) => {
            let mut document: Value = read_request_document(path, "location-allocation request")?;
            if let Some(inner) = document.get_mut("request") {
                let inner = inner.take();
                if store_layer.is_none() {
                    store_layer = document["store_layer"].as_str().map(str::to_string);
                }
                inner
            } else {
                document
            }
        }
        None => json!({}),
    };
    ensure!(request.is_object(), "the request is not an object");
    if let Some(path) = &args.demand {
        request["demand"] = demand_points(path, args.demand_column.as_deref())?;
    } else if let (Some(layer_id), Some(column)) = (&args.demand_layer, &args.demand_column) {
        request["demand"] = json!({"type": "layer", "layer_id": layer_id, "column": column});
    }
    if let Some(path) = &args.candidates {
        request["candidates"] = candidate_points(path)?;
    } else if let Some(layer_id) = &args.candidates_layer {
        request["candidates"] = json!({"type": "layer", "layer_id": layer_id});
    } else if args.candidates_from_demand {
        request["candidates"] = json!({"type": "demand"});
    } else if let Some(spacing_m) = args.candidates_grid {
        request["candidates"] = json!({"type": "grid", "spacing_m": spacing_m});
    } else if let Some(resolution) = args.candidates_h3 {
        request["candidates"] = json!({"type": "h3", "resolution": resolution});
    }
    if !args.mode.is_empty() {
        let modes = args
            .mode
            .iter()
            .map(|spec| {
                let (name, cutoff) = match spec.split_once(':') {
                    Some((name, cutoff)) => (
                        name,
                        Some(cutoff.parse::<f64>().with_context(|| {
                            format!("--mode {spec}: the cutoff is not a number of seconds")
                        })?),
                    ),
                    None => (spec.as_str(), None),
                };
                let mut mode = if profile_ids.iter().any(|id| id == name) {
                    json!({"type": "street", "name": name, "profile_id": name})
                } else if name
                    .split('+')
                    .all(|feed| args.feed.iter().any(|id| id == feed))
                {
                    let datetime = args
                        .datetime
                        .as_deref()
                        .context("a transit --mode needs --datetime")?;
                    let mut mode = json!({"type": "transit", "name": name, "datetime": datetime});
                    match name.split('+').collect::<Vec<_>>().as_slice() {
                        [feed_id] => mode["feed_id"] = json!(feed_id),
                        feed_ids => mode["feed_ids"] = json!(feed_ids),
                    }
                    if !args.edit.is_empty() {
                        let edits = args.edit.iter().map(|raw| edit_use(raw));
                        mode["edits"] = serde_json::to_value(edits.collect::<Result<Vec<_>>>()?)?;
                    }
                    if let Some(realtime) = args.realtime {
                        mode["realtime"] = serde_json::to_value(realtime.mode())?;
                    }
                    mode
                } else {
                    bail!(
                        "--mode {spec}: '{name}' is neither a --profile id ({}) nor a --feed id",
                        profile_ids.join(", ")
                    );
                };
                if let Some(cutoff) = cutoff {
                    mode["cutoff_s"] = cutoff.into();
                }
                Ok(mode)
            })
            .collect::<Result<Vec<_>>>()?;
        request["modes"] = modes.into();
    } else if request.get("modes").is_none() {
        request["modes"] = json!([{"type": "street", "name": profile_ids[0]}]);
    }
    if let Some(problem) = args.problem {
        let coverage = || -> Result<Value> {
            let max = args.coverage.context("this --problem needs --coverage")?;
            Ok(json!({"type": "impedance", "max": max}))
        };
        request["problem"]["objective"] = match problem {
            ProblemKind::PMedian => json!({"type": "minimize_impedance"}),
            ProblemKind::PCenter => json!({"type": "minimize_max_impedance"}),
            ProblemKind::MaxCoverage => {
                json!({"type": "maximize_coverage", "coverage": coverage()?})
            }
            ProblemKind::SetCover => json!({
                "type": "minimize_facilities",
                "target": {"type": "coverage", "coverage": coverage()?}
            }),
        };
    } else if request.get("problem").is_none() {
        request["problem"] = json!({"objective": {"type": "minimize_impedance"}});
    }
    if let Some(facilities) = args.facilities {
        request["problem"]["facilities"] = facilities.into();
    }
    if let Some(direction) = args.direction {
        request["direction"] = match direction {
            DirectionArg::ToFacility => "to_facility",
            DirectionArg::FromFacility => "from_facility",
        }
        .into();
    }
    ensure!(
        request.get("demand").is_some(),
        "no demand: give --demand, --demand-layer or a request with demand"
    );
    ensure!(
        request.get("candidates").is_some(),
        "no candidate sites: give --candidates, --candidates-layer, --candidates-from-demand, --candidates-grid, --candidates-h3 or a request with candidates"
    );
    let request =
        serde_json::from_value(request).context("parsing the location-allocation request")?;
    Ok((request, store_layer))
}

/// The ids of the profiles, the request, and the layer to store.
fn complete_request(
    paths: &WorkspacePaths,
    args: &LocationAllocationArgs,
) -> Result<(Vec<String>, SitingRequest, Option<String>)> {
    let mut profile_ids = Vec::new();
    for path in &args.profile {
        let document = load_profile(path)?;
        document.validate()?;
        let profile_id = document.profile.id.clone();
        ensure!(
            !profile_ids.contains(&profile_id),
            "profile '{profile_id}' is given twice"
        );
        profile_ids.push(profile_id);
    }
    let (mut request, store_layer) = effective_request(args, &profile_ids)?;
    for model in request.cost_models_mut() {
        inline_cost_model_layers(paths, Some(model))?;
    }
    Ok((profile_ids, request, store_layer))
}

/// Solves the request of `args` and stores the result with a run manifest.
pub(super) fn run_location_allocation_analysis(
    paths: &WorkspacePaths,
    args: &LocationAllocationArgs,
) -> Result<(SitingOutcome, StoredRun)> {
    let mut profiles = BTreeMap::new();
    let (profile_ids, request, store_layer) = complete_request(paths, args)?;
    ensure!(
        args.network_scenario.is_none() || args.feed.is_empty(),
        "--network-scenario does not change the timetable of a --feed yet"
    );
    for path in &args.profile {
        let document = load_profile(path)?;
        let (engine, compiled_manifest) = prepared_engine(paths, &args.dataset, &document)
            .with_context(|| format!("preparing routing engine of '{}'", document.profile.id))?;
        profiles.insert(
            document.profile.id.clone(),
            LoadedProfile {
                document,
                bundle_id: compiled_manifest.bundle.bundle_id.0.clone(),
                engine,
            },
        );
    }
    let mut feeds = BTreeMap::new();
    let mut manifests = Vec::new();
    for feed_id in &args.feed {
        let manifest = read_transit_manifest(paths, feed_id)?;
        let router = prepare_registered_transit_router(&manifest)?;
        let router = router.connections("location-allocation with a transit mode")?;
        feeds.insert(feed_id.clone(), Arc::clone(router));
        manifests.push(manifest);
    }
    let host = CliHost {
        dataset_id: args.dataset.clone(),
        edits: edit_host(paths),
        default_profile: profile_ids[0].clone(),
        profiles,
        paths: paths.clone(),
        feeds,
        manifests,
        offline: args.offline,
        layers_dir: paths.cell_layers_dir.clone(),
    };
    let outcome = netweevil_siting::run(&host, &request)?;
    let scenario = args.scenario.as_deref();
    if let Some(layer_id) = &store_layer {
        outcome
            .allocation_layer(scenario, layer_id)?
            .save(&paths.cell_layers_dir)
            .with_context(|| format!("storing cell layer '{layer_id}'"))?;
    }
    let result = &outcome.result;
    let default = &host.profiles[&profile_ids[0]];
    let mut manifest = new_run_manifest(
        RunKind::LocationAllocation,
        args.dataset.clone(),
        &default.document,
        match &args.request {
            Some(path) => path.display().to_string(),
            None => "command line".to_string(),
        },
        RunStatus::Succeeded,
        format!(
            "Location-allocation chose {} of {} candidate sites for {} demand points over modes [{}]; {} = {:.3} ({:?}).",
            result.solution.chosen.len(),
            result.candidate_count,
            result.demand_count,
            result.mode_names.join(", "),
            result.solution.objective.name,
            result.solution.objective.value,
            result.solution.status,
        ),
        software_info(),
        Some(default.bundle_id.clone()),
        algorithm_info("location_allocation", "sparse_many_to_many"),
        "Sparse cost layer per travel mode within its cutoff (street: bucket many-to-many on the customizable contraction hierarchy; transit: one stop-level search per candidate site with straight-line access legs), fused per demand point, then the netweevil-facility solver.",
    )?;
    manifest.effective_request = Some(match &args.demand {
        // Inline demand of a file stays in the file.
        Some(path) => {
            let mut value = serde_json::to_value(&request)?;
            value["demand"] = json!({"type": "points", "file": path.display().to_string()});
            value
        }
        None => serde_json::to_value(&request)?,
    });
    let result_path = args.out.clone().unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("{}-result.json", manifest.run_id))
    });
    write_result(
        &result_path,
        &outcome,
        scenario,
        args.table.map(Table::from),
    )?;
    for spec in &args.write {
        let (table, file) = spec
            .split_once('=')
            .with_context(|| format!("--write {spec}: expected TABLE=FILE"))?;
        write_result(
            Path::new(file),
            &outcome,
            scenario,
            Some(Table::parse(table)?),
        )?;
    }
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;
    let summary = json!({
        "demand_count": result.demand_count,
        "candidate_count": result.candidate_count,
        "chosen": result.sites.iter().map(|site| site.id.clone()).collect::<Vec<_>>(),
        "status": result.solution.status,
        "objective": result.solution.objective,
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

/// The dates of the transit modes, from `--datetime` and the request.
fn transit_dates(args: &LocationAllocationArgs) -> Result<Vec<String>> {
    if let Some(datetime) = &args.datetime {
        return Ok(vec![datetime.clone()]);
    }
    let Some(path) = &args.request else {
        return Ok(Vec::new());
    };
    let request: Value = read_request_document(path, "location-allocation request")?;
    let request = request.get("request").unwrap_or(&request);
    Ok(request["modes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|mode| Some(mode.get("datetime")?.as_str()?.to_string()))
        .collect())
}

pub(crate) fn analyze_location_allocation(
    paths: &WorkspacePaths,
    mut args: LocationAllocationArgs,
) -> Result<()> {
    if args.feed.iter().any(|feed| is_reference(feed)) {
        let dates = transit_dates(&args)?;
        let dates = dates.iter().map(String::as_str).collect::<Vec<_>>();
        args.feed = args.offline.resolve_all(paths, &args.feed, &dates)?;
    }
    let planner = PlannerArgs {
        scenario: args.network_scenario.clone(),
        plan: args.plan.clone(),
    };
    let call = Call {
        dataset: &args.dataset,
        profiles: &args.profile,
        analysis: "location-allocation",
        traffic: None,
        out: args.out.as_deref(),
    };
    let body = || Ok(json!({ "request": complete_request(paths, &args)?.1 }));
    if planner.start(paths, &call, body)? {
        return Ok(());
    }
    let (outcome, stored) = run_location_allocation_analysis(paths, &args)?;
    for feed_id in &args.feed {
        print_credit(&read_transit_manifest(paths, feed_id)?);
    }
    let result = &outcome.result;
    for mode in &result.modes {
        println!(
            "mode '{}' ({}): {} pairs within {:.0} s, built in {:.0} ms",
            mode.name, mode.network, mode.pairs, mode.cutoff_s, mode.build_ms
        );
    }
    let solution = &result.solution;
    println!(
        "{} of {} candidate sites for {} demand points: {} = {:.3} ({:?}), solved in {:.0} ms",
        solution.chosen.len(),
        result.candidate_count,
        result.demand_count,
        solution.objective.name,
        solution.objective.value,
        solution.status,
        result.timings.solve_ms,
    );
    for warning in &result.warnings {
        println!("warning: {warning}");
    }
    println!(
        "location-allocation result written to {}",
        stored.result_path.display()
    );
    println!("run manifest written to {}", stored.manifest_path.display());
    Ok(())
}
