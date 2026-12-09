//! `analyze location-allocation`: choose facility sites for a demand
//! surface, as `POST /v1/location-allocation` does, from a request file,
//! from flags, or from a file with flags on top.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail, ensure};
use clap::{Args, ValueEnum};
use netweevil_h3::CellLayer;
use netweevil_persist::manifest::{RunKind, RunStatus, new_run_manifest};
use netweevil_persist::{WorkspacePaths, write_json, write_run_manifest};
use netweevil_profile::{ProfileDocument, load_profile};
use netweevil_query::{PreparedRoutingEngine, read_request_document};
use netweevil_siting::{SitingHost, SitingOutcome, SitingRequest, StreetEngine};
use netweevil_transit::{PreparedTransitRouter, read_transit_bundle};
use serde_json::{Map, Value, json};

use super::{StoredRun, inline_cost_model_layers, load_route_execution_inputs};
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
    /// mode uses.
    #[arg(long)]
    feed: Vec<String>,
    /// Location-allocation request (.json, .yml or .yaml), as the
    /// `request` of `POST /v1/location-allocation` or the whole payload.
    /// The flags below replace parts of it.
    #[arg(long)]
    request: Option<PathBuf>,
    /// Demand points: CSV with `lon`, `lat` and optional `id`, `weight`
    /// and `segment` columns, or GeoJSON points with those properties.
    /// Other numeric columns become weight fields for scenarios.
    #[arg(long, conflicts_with = "demand_layer")]
    demand: Option<PathBuf>,
    /// Demand from a stored cell layer.
    #[arg(long, requires = "demand_column")]
    demand_layer: Option<String>,
    /// Weight column of `--demand-layer`.
    #[arg(long)]
    demand_column: Option<String>,
    /// Candidate sites: CSV with `lon`, `lat` and optional `id`,
    /// `capacity`, `fixed_cost` and `attractiveness` columns, or GeoJSON
    /// points with those properties.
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
    /// needs `--datetime`). Repeat it; replaces the modes of the request.
    #[arg(long, value_name = "NAME[:CUTOFF_S]")]
    mode: Vec<String>,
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
    /// Store the allocation as this cell layer. Needs demand from cells.
    #[arg(long)]
    store_layer: Option<String>,
    /// Result file. `.json` writes the full result, `.geojson` the chosen
    /// sites and allocation lines, `.csv` one allocation row per demand
    /// point. Omit it to write JSON to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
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

/// Column value as a JSON number, or nothing when it is not one.
fn number(text: &str) -> Option<Value> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(Value::from)
}

/// Splits one CSV line; quoted cells may hold commas and doubled quotes.
fn csv_cells(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => cells.push(std::mem::take(&mut cell)),
            other => cell.push(other),
        }
    }
    cells.push(cell);
    cells
}

/// Rows of a point file as `(properties, lon, lat)`.
pub(super) fn point_rows(path: &Path) -> Result<Vec<(Map<String, Value>, f64, f64)>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading point file {}", path.display()))?;
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("csv") => {
            let mut lines = raw.lines().filter(|line| !line.trim().is_empty());
            let header = csv_cells(lines.next().context("the CSV file is empty")?);
            let column = |names: &[&str]| {
                header
                    .iter()
                    .position(|name| names.contains(&name.trim().to_ascii_lowercase().as_str()))
            };
            let lon = column(&["lon", "lng", "longitude", "x"]).context("no lon column")?;
            let lat = column(&["lat", "latitude", "y"]).context("no lat column")?;
            lines
                .enumerate()
                .map(|(row, line)| {
                    let cells = csv_cells(line);
                    let coordinate = |index: usize| {
                        cells
                            .get(index)
                            .and_then(|cell| cell.trim().parse::<f64>().ok())
                            .with_context(|| format!("row {}: bad coordinate", row + 2))
                    };
                    let mut properties = Map::new();
                    for (index, name) in header.iter().enumerate() {
                        if index == lon || index == lat {
                            continue;
                        }
                        let Some(cell) = cells.get(index).filter(|cell| !cell.trim().is_empty())
                        else {
                            continue;
                        };
                        let value = number(cell).unwrap_or_else(|| Value::from(cell.trim()));
                        properties.insert(name.trim().to_string(), value);
                    }
                    Ok((properties, coordinate(lon)?, coordinate(lat)?))
                })
                .collect()
        }
        Some("geojson" | "json") => {
            let document: Value = serde_json::from_str(&raw).context("parsing GeoJSON")?;
            let features = document["features"]
                .as_array()
                .context("the file is not a GeoJSON feature collection")?;
            features
                .iter()
                .enumerate()
                .map(|(index, feature)| {
                    let geometry = &feature["geometry"];
                    ensure!(
                        geometry["type"] == "Point",
                        "feature {index} is not a Point"
                    );
                    let coordinate = |axis: usize| {
                        geometry["coordinates"][axis]
                            .as_f64()
                            .with_context(|| format!("feature {index}: bad coordinates"))
                    };
                    let properties = feature["properties"]
                        .as_object()
                        .cloned()
                        .unwrap_or_default();
                    Ok((properties, coordinate(0)?, coordinate(1)?))
                })
                .collect()
        }
        _ => bail!(
            "unsupported point file {}; use .csv or .geojson",
            path.display()
        ),
    }
}

pub(super) fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

/// Demand points of a file, in request form.
fn demand_points(path: &Path) -> Result<Value> {
    let points = point_rows(path)?
        .into_iter()
        .enumerate()
        .map(|(index, (mut properties, lon, lat))| {
            let mut point = Map::new();
            let id = properties.remove("id").as_ref().and_then(text);
            point.insert("id".into(), id.unwrap_or_else(|| index.to_string()).into());
            point.insert("lon".into(), lon.into());
            point.insert("lat".into(), lat.into());
            if let Some(weight) = properties.remove("weight") {
                ensure!(weight.is_number(), "demand {index}: weight is not a number");
                point.insert("weight".into(), weight);
            }
            if let Some(segment) = properties.remove("segment").as_ref().and_then(text) {
                point.insert("segment".into(), segment.into());
            }
            let fields = properties
                .into_iter()
                .filter(|(_, value)| value.is_number())
                .collect::<Map<_, _>>();
            if !fields.is_empty() {
                point.insert("fields".into(), fields.into());
            }
            Ok(Value::Object(point))
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(json!({"type": "points", "points": points}))
}

/// Candidate sites of a file, in request form.
fn candidate_points(path: &Path) -> Result<Value> {
    let points = point_rows(path)?
        .into_iter()
        .enumerate()
        .map(|(index, (mut properties, lon, lat))| {
            let mut point = Map::new();
            let id = properties.remove("id").as_ref().and_then(text);
            point.insert("id".into(), id.unwrap_or_else(|| index.to_string()).into());
            point.insert("lon".into(), lon.into());
            point.insert("lat".into(), lat.into());
            for key in ["capacity", "fixed_cost", "attractiveness"] {
                if let Some(value) = properties.remove(key).filter(Value::is_number) {
                    point.insert(key.into(), value);
                }
            }
            Value::Object(point)
        })
        .collect::<Vec<_>>();
    Ok(json!({"type": "points", "points": points}))
}

struct LoadedProfile {
    document: ProfileDocument,
    bundle_id: String,
    engine: Arc<PreparedRoutingEngine>,
}

/// The workspace on disk as the solver's source of engines and layers.
struct CliHost {
    default_profile: String,
    profiles: BTreeMap<String, LoadedProfile>,
    feeds: BTreeMap<String, Arc<PreparedTransitRouter>>,
    layers_dir: PathBuf,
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

    fn transit_router(&self, feed_id: &str) -> Result<Arc<PreparedTransitRouter>> {
        self.feeds
            .get(feed_id)
            .cloned()
            .ok_or_else(|| anyhow!("transit feed '{feed_id}' is not among the --feed ids"))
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
        request["demand"] = demand_points(path)?;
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
                } else if args.feed.iter().any(|id| id == name) {
                    let datetime = args
                        .datetime
                        .as_deref()
                        .context("a transit --mode needs --datetime")?;
                    json!({"type": "transit", "name": name, "feed_id": name, "datetime": datetime})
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

/// Solves the request of `args` and stores the result with a run manifest.
pub(super) fn run_location_allocation_analysis(
    paths: &WorkspacePaths,
    args: &LocationAllocationArgs,
) -> Result<(SitingOutcome, StoredRun)> {
    let mut profiles = BTreeMap::new();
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
    for path in &args.profile {
        let document = load_profile(path)?;
        let (topology, acceleration, compiled_manifest, compiled_bundle) =
            load_route_execution_inputs(paths, &args.dataset, &document)?;
        let engine = PreparedRoutingEngine::new(
            Arc::new(topology),
            Arc::new(compiled_bundle),
            acceleration.map(Arc::new),
        )
        .with_context(|| format!("preparing routing engine of '{}'", document.profile.id))?;
        profiles.insert(
            document.profile.id.clone(),
            LoadedProfile {
                document,
                bundle_id: compiled_manifest.bundle.bundle_id.0.clone(),
                engine: Arc::new(engine),
            },
        );
    }
    let mut feeds = BTreeMap::new();
    for feed_id in &args.feed {
        let manifest = read_transit_manifest(paths, feed_id)?;
        let bundle = read_transit_bundle(&manifest.bundle_path)
            .with_context(|| format!("reading transit bundle {}", manifest.bundle_path))?;
        feeds.insert(
            feed_id.clone(),
            Arc::new(prepare_registered_transit_router(&manifest, bundle)?),
        );
    }
    let host = CliHost {
        default_profile: profile_ids[0].clone(),
        profiles,
        feeds,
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
    let extension = result_path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("geojson") => write_json(&result_path, &outcome.geojson(scenario, usize::MAX)?)?,
        Some("csv") => {
            if let Some(parent) = result_path
                .parent()
                .filter(|parent| !parent.as_os_str().is_empty())
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&result_path, outcome.allocation_csv(scenario)?)
                .with_context(|| format!("writing {}", result_path.display()))?;
        }
        Some("json") => write_json(&result_path, result)?,
        _ => bail!(
            "unsupported result file {}; use .json, .geojson or .csv",
            result_path.display()
        ),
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

pub(crate) fn analyze_location_allocation(
    paths: &WorkspacePaths,
    args: LocationAllocationArgs,
) -> Result<()> {
    let (outcome, stored) = run_location_allocation_analysis(paths, &args)?;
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
