use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use netweevil_core::{
    CompiledProfileBundle, DatasetAccelerationBundle, DrivingSide, EdgeNameBundle, TopologyBundle,
};
use netweevil_persist::manifest::{CompiledProfileManifest, RunKind, RunStatus, new_run_manifest};
use netweevil_persist::{
    WorkspacePaths, read_acceleration_bundle, read_compiled_profile_bundle,
    read_compiled_profile_manifests, read_dataset_manifest, read_edge_name_bundle,
    read_topology_bundle, write_json, write_run_manifest,
};
use netweevil_profile::{ProfileDocument, ReturnGeometry, load_profile};
use netweevil_query::{
    AccessibilityCategoryRequest, AccessibilityRequest, AccessibilityResult, BetweennessRequest,
    DirectionsContext, DirectionsOptions, DirectionsResult, DistanceUnits, EngineMode,
    MatrixResult, OdResult, PreparedRoutingEngine, RouteBatchResult, RouteRequest, RouteResult,
    ScenarioBatchRequest, ScenarioBatchResult, ServiceAreaResult, ServiceAreaSequenceRequest,
    ServiceAreaSequenceResult, TemporalRequestOptions, TripResult, analysis_failure,
    execute_scenario_batch, load_betweenness_request, load_od_pairs_from, load_point_set_from,
    load_route_batch, load_route_request, load_scenario_batch_request, load_service_area_request,
    load_service_area_sequence_request, load_trip_request, read_request_document,
};
use netweevil_report::{
    write_betweenness_result, write_matrix_result, write_od_result, write_route_batch_result,
    write_route_result, write_service_area_result, write_service_area_sequence_result,
};
use netweevil_transit::{
    AccessMode, TransitRouteRequest, TransitRouteResult, TransitStreetAccessModel,
    load_transit_request,
};
use serde::{Deserialize, Serialize};

use crate::planner::{Call, PlannerArgs};
use crate::transit::catalog::{print_credit, request_dates};
use crate::transit::prepare_cli_transit_street_estimator;
use crate::{algorithm_info, software_info};

#[derive(Debug)]
pub(crate) struct StoredRun {
    pub(crate) result_path: PathBuf,
    pub(crate) manifest_path: PathBuf,
    pub(crate) summary: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Copy)]
struct EngineDescription {
    route_engine: &'static str,
    route_summary: &'static str,
    batch_engine: &'static str,
    batch_summary: &'static str,
    acceleration: &'static str,
}

#[derive(Subcommand, Debug)]
pub(crate) enum AnalyzeCommand {
    /// Route between an origin and a destination, with optional vias.
    Route(RouteArgs),
    /// Route a request and give turn-by-turn instructions, like
    /// `POST /v1/directions`.
    Directions(DirectionsArgs),
    /// Route each request in a batch file.
    RouteBatch(RouteBatchArgs),
    /// Route each origin-destination pair in a pairs file.
    Od(OdArgs),
    /// Calculate travel times and distances from all origins to all
    /// destinations.
    Matrix(MatrixArgs),
    /// Count the destinations of each category that origins reach within
    /// time thresholds.
    Accessibility(AccessibilityArgs),
    /// Find the network that origins reach within a time or distance limit.
    ServiceArea(ServiceAreaArgs),
    /// Calculate one service area for each departure time in a series.
    ServiceAreaSequence(ServiceAreaSequenceArgs),
    /// Count how many shortest paths use each edge.
    Betweenness(BetweennessArgs),
    /// Route one request under each scenario and compare the results.
    ScenarioBatch(ScenarioBatchArgs),
    /// Route with closed roads and certainty scores, and find clearly
    /// different alternatives.
    ResilientRoute(resilience::ResilientRouteArgs),
    /// Close each bridge and tunnel of a route in turn and report the extra
    /// travel time, for one pair or for many.
    Bottlenecks(resilience::BottlenecksArgs),
    /// List the bridges and tunnels of a network as map features with a
    /// status.
    Structures(resilience::StructuresArgs),
    /// Find a public transit journey in an imported GTFS feed.
    TransitRoute(TransitRouteArgs),
    /// Find a public transit journey for each request in a batch file.
    TransitBatch(TransitBatchArgs),
    /// Put stops in the best visiting order and route the legs.
    Trip(TripArgs),
    /// Choose facility sites for a demand surface over one or more travel
    /// modes (p-median, coverage, p-center and related problems).
    LocationAllocation(location_allocation::LocationAllocationArgs),
    /// Plan routes for a fleet of vehicles that serve jobs and shipments
    /// (capacities, time windows, pickup and delivery, reloads).
    Vrp(vrp::VrpArgs),
    /// Route inside an imported indoor site.
    IndoorRoute(crate::indoor::IndoorRouteArgs),
    /// Route from a street point or an indoor point to another, through
    /// the best pair of site entrances.
    DoorToDoor(crate::indoor::DoorToDoorArgs),
}

#[derive(Args, Debug)]
pub(crate) struct TripArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Trip request (.json, .yml or .yaml).
    #[arg(long)]
    request: PathBuf,
    #[command(flatten)]
    planner: PlannerArgs,
    #[command(flatten)]
    cost: CostModelArgs,
    /// `.json` writes the full result; `.geojson` writes legs and stops.
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub(crate) struct RouteArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Request file (JSON or YAML).
    #[arg(long)]
    request: PathBuf,
    #[command(flatten)]
    temporal: TemporalOverrideArgs,
    /// Write only the status, travel time, distance and generalized cost,
    /// like `POST /v1/route/barebones`. A request geometry other than
    /// `none` adds a 6-digit encoded polyline. Static requests only;
    /// `--out` must be a .json file.
    #[arg(long)]
    barebones: bool,
    #[command(flatten)]
    cost: CostModelArgs,
    /// Result file. The extension selects the format. Omit it to write
    /// JSON to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub(crate) struct DirectionsArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Route request (.json, .yml or .yaml): a bare route request, or a
    /// `/v1/directions` body with `request` and `directions_options`.
    #[arg(long)]
    request: PathBuf,
    /// Instruction language as a BCP 47 tag (`nl`, `de-CH`, `zh-HK`).
    /// Tags without a phrase table fall back to English with a warning.
    #[arg(long)]
    language: Option<String>,
    /// Distance units of the instructions.
    #[arg(long, value_enum)]
    units: Option<DirectionsUnits>,
    /// Side of the road traffic keeps to; defaults to the dataset's side
    /// at the origin, or right-hand traffic.
    #[arg(long, value_enum)]
    driving_side: Option<DirectionsDrivingSide>,
    /// Feature attribute that classifies stairs, escalators, lifts and
    /// moving walkways; defaults to the profile's `facilities.attribute`.
    #[arg(long)]
    facility_attribute: Option<String>,
    #[command(flatten)]
    temporal: TemporalOverrideArgs,
    #[command(flatten)]
    cost: CostModelArgs,
    /// Directions result (.json); defaults to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum DirectionsUnits {
    Metric,
    Imperial,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum DirectionsDrivingSide {
    Left,
    Right,
}

impl DirectionsArgs {
    /// Command-line options replace the matching request-file options.
    fn apply_to(&self, options: &mut DirectionsOptions) {
        if let Some(language) = &self.language {
            options.language = Some(language.clone());
        }
        if let Some(units) = self.units {
            options.units = match units {
                DirectionsUnits::Metric => DistanceUnits::Metric,
                DirectionsUnits::Imperial => DistanceUnits::Imperial,
            };
        }
        if let Some(side) = self.driving_side {
            options.driving_side = Some(match side {
                DirectionsDrivingSide::Left => DrivingSide::Left,
                DirectionsDrivingSide::Right => DrivingSide::Right,
            });
        }
        if let Some(attribute) = &self.facility_attribute {
            options.facility_attribute = Some(attribute.clone());
        }
    }
}

/// `analyze directions` request file: the `/v1/directions` body. A bare
/// route request is read as `{"request": ...}` with default options.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct DirectionsDocument {
    /// The API's profile selector. The CLI takes the profile from
    /// `--profile`, so a different id is an error rather than ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    profile_id: Option<String>,
    #[serde(default)]
    engine_mode: EngineMode,
    request: RouteRequest,
    #[serde(default)]
    directions_options: DirectionsOptions,
}

fn load_directions_request(path: &Path) -> Result<DirectionsDocument> {
    let value: serde_json::Value = read_request_document(path, "directions request")?;
    if value.get("request").is_none() {
        return Ok(DirectionsDocument {
            profile_id: None,
            engine_mode: EngineMode::Auto,
            request: serde_json::from_value(value)
                .with_context(|| format!("parsing route request {}", path.display()))?,
            directions_options: DirectionsOptions::default(),
        });
    }
    serde_json::from_value(value)
        .with_context(|| format!("parsing directions request {}", path.display()))
}

#[derive(Args, Debug)]
pub(crate) struct RouteBatchArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Route batch file (JSON or YAML).
    #[arg(long)]
    requests: PathBuf,
    #[command(flatten)]
    temporal: TemporalOverrideArgs,
    #[command(flatten)]
    cost: CostModelArgs,
    /// Result file. The extension selects the format. Omit it to write
    /// JSON to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub(crate) struct OdArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Origin-destination pairs: a request document (JSON, YAML), a CSV
    /// table, or a GIS file with one line for each pair (GeoPackage,
    /// GeoJSON, GeoParquet).
    #[arg(long)]
    pairs: PathBuf,
    /// Layer of the pairs file, for a GeoPackage with more than one.
    #[arg(long, value_name = "LAYER")]
    pairs_layer: Option<String>,
    #[command(flatten)]
    points: PointFileArgs,
    #[command(flatten)]
    temporal: TemporalOverrideArgs,
    #[command(flatten)]
    cost: CostModelArgs,
    /// Result file. The extension selects the format. Omit it to write
    /// JSON to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Memory the analysis may use for its searches, such as `2GB`. Selects
    /// the low-memory mode, which works through the request in blocks and
    /// gives the same result.
    #[arg(long, value_name = "SIZE")]
    memory_budget: Option<netweevil_query::MemoryBudget>,
}

#[derive(Args, Debug)]
pub(crate) struct MatrixArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Origin point set: a request document (JSON, YAML), a CSV table, or
    /// a GIS point file (GeoPackage, GeoJSON, GeoParquet).
    #[arg(long)]
    origins: PathBuf,
    /// Destination point set, in the same formats.
    #[arg(long)]
    destinations: PathBuf,
    /// Layer of the origins file, for a GeoPackage with more than one.
    #[arg(long, value_name = "LAYER")]
    origins_layer: Option<String>,
    /// Layer of the destinations file, for a GeoPackage with more than one.
    #[arg(long, value_name = "LAYER")]
    destinations_layer: Option<String>,
    #[command(flatten)]
    points: PointFileArgs,
    #[command(flatten)]
    temporal: TemporalOverrideArgs,
    #[command(flatten)]
    cost: CostModelArgs,
    /// Result file. The extension selects the format. Omit it to write
    /// JSON to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Memory the analysis may use for its searches, such as `2GB`. Selects
    /// the low-memory mode, which works through the request in blocks and
    /// gives the same result.
    #[arg(long, value_name = "SIZE")]
    memory_budget: Option<netweevil_query::MemoryBudget>,
}

#[derive(Args, Debug)]
pub(crate) struct AccessibilityArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Origin point set: a request document (JSON, YAML), a CSV table, or
    /// a GIS point file (GeoPackage, GeoJSON, GeoParquet).
    #[arg(long)]
    origins: PathBuf,
    /// Destination category as `category=path` to a point set, in the same
    /// formats. Repeat it for each category.
    #[arg(long = "destination")]
    destinations: Vec<String>,
    /// Layer of the origins file, for a GeoPackage with more than one.
    #[arg(long, value_name = "LAYER")]
    origins_layer: Option<String>,
    /// Layer of the destination files, for GeoPackages with more than one.
    #[arg(long, value_name = "LAYER")]
    destinations_layer: Option<String>,
    #[command(flatten)]
    points: PointFileArgs,
    /// Travel time thresholds in seconds, separated by commas.
    #[arg(long, value_delimiter = ',', default_values_t = [300.0, 600.0, 900.0, 1200.0])]
    thresholds_s: Vec<f64>,
    /// Longest travel time in seconds to search from each origin.
    #[arg(long, default_value_t = 1200.0)]
    max_travel_time_s: f64,
    /// What the thresholds bound. With `money` or `generalized-cost` the
    /// thresholds and the longest travel time are in that unit.
    #[arg(long, value_enum, default_value_t = ImpedanceArg::TravelTime)]
    impedance: ImpedanceArg,
    #[command(flatten)]
    temporal: TemporalOverrideArgs,
    #[command(flatten)]
    cost: CostModelArgs,
    /// Result file. The extension selects the format. Omit it to write
    /// JSON to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Memory the analysis may use for its searches, such as `2GB`. Selects
    /// the low-memory mode, which works through the request in blocks and
    /// gives the same result.
    #[arg(long, value_name = "SIZE")]
    memory_budget: Option<netweevil_query::MemoryBudget>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ImpedanceArg {
    TravelTime,
    Money,
    GeneralizedCost,
}

#[derive(Args, Debug)]
pub(crate) struct ServiceAreaArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Request file (JSON or YAML).
    #[arg(long)]
    request: PathBuf,
    /// Point file with the origins (GeoPackage, GeoJSON, GeoParquet, CSV, or
    /// a point-set document). They replace the origins of the request.
    #[arg(long)]
    origins: Option<PathBuf>,
    /// Layer of the origins file, for a GeoPackage with more than one.
    #[arg(long, value_name = "LAYER")]
    origins_layer: Option<String>,
    #[command(flatten)]
    points: PointFileArgs,
    #[command(flatten)]
    temporal: TemporalOverrideArgs,
    #[command(flatten)]
    cost: CostModelArgs,
    /// Result file. The extension selects the format. Omit it to write
    /// JSON to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
    /// Memory the analysis may use for its searches, such as `2GB`. Selects
    /// the low-memory mode, which works through the request in blocks and
    /// gives the same result.
    #[arg(long, value_name = "SIZE")]
    memory_budget: Option<netweevil_query::MemoryBudget>,
}

/// How the GIS point files of a command are read (GeoPackage, GeoJSON,
/// GeoParquet, CSV). Request documents (JSON, YAML) do not use these.
#[derive(Args, Debug, Clone, Default)]
pub(crate) struct PointFileArgs {
    /// Attribute with the ids of the points of a GIS point file. Without it
    /// the ids are the feature ids, the `fid` or `id` attribute, or the row
    /// numbers.
    #[arg(long, value_name = "COLUMN")]
    id_column: Option<String>,
    /// CRS of a GIS point file that does not declare one, such as
    /// `EPSG:28992`. A GeoPackage declares its own.
    #[arg(long, value_name = "CRS")]
    crs: Option<String>,
}

impl PointFileArgs {
    /// The file at `path`, read with these options and `layer`.
    fn file(&self, path: &Path, layer: Option<&String>) -> netweevil_query::PointFileReference {
        netweevil_query::PointFileReference {
            layer: layer.cloned(),
            id_column: self.id_column.clone(),
            crs: self.crs.clone(),
            ..netweevil_query::PointFileReference::new(path)
        }
    }
}

#[derive(Args, Debug)]
pub(crate) struct ServiceAreaSequenceArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Request file (JSON or YAML).
    #[arg(long)]
    request: PathBuf,
    #[command(flatten)]
    temporal: TemporalOverrideArgs,
    /// Result file. The extension selects the format. Omit it to write
    /// JSON to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub(crate) struct BetweennessArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Request file (JSON or YAML).
    #[arg(long)]
    request: PathBuf,
    #[command(flatten)]
    temporal: TemporalOverrideArgs,
    #[command(flatten)]
    cost: CostModelArgs,
    /// Result file. The extension selects the format. Omit it to write
    /// JSON to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
}

// Command-line overrides for the temporal fields embedded in request files.
//
// Optional scalar flags replace only their matching request-file field. CLI
// overlays are appended so request-file overlays remain active and the later
// CLI entries retain their precedence. Files are read here and sent inline;
// the engine never opens paths named by a request.
#[derive(Args, Debug, Clone, Default)]
pub(crate) struct TemporalOverrideArgs {
    /// Override the request departure time (RFC 3339).
    #[arg(long)]
    departure_time: Option<String>,
    #[command(flatten)]
    planner: PlannerArgs,
    /// Replace the request holidays with a local holiday calendar (JSON/YAML).
    #[arg(long)]
    holiday_calendar: Option<PathBuf>,
    /// Append a local temporal overlay file (CSV/Parquet); repeatable.
    #[arg(long = "overlay")]
    overlays: Vec<PathBuf>,
    /// Let time-dependent route searches return a route that costs at most
    /// (1 + EPSILON) times the optimum, from 0 to 1. Much faster than the
    /// exact search. Applies to routes, OD pairs and matrix cells with a
    /// departure time; all other results stay exact.
    #[arg(long, value_name = "EPSILON")]
    approximation_epsilon: Option<f64>,
}

impl TemporalOverrideArgs {
    fn apply_to(&self, temporal: &mut TemporalRequestOptions) -> Result<()> {
        if let Some(departure_time) = &self.departure_time {
            temporal.departure_time = Some(departure_time.clone());
            // `departure_time` and `arrive_by` are alternative time anchors;
            // an explicit CLI departure must be able to override either form.
            temporal.arrive_by = None;
        }
        self.apply_non_departure_to(temporal)
    }

    fn apply_non_departure_to(&self, temporal: &mut TemporalRequestOptions) -> Result<()> {
        if let Some(overlay) = self.planner.overlay()? {
            temporal.scenario = Some(netweevil_query::load_scenario_overlay(overlay)?);
        }
        if let Some(holiday_calendar) = &self.holiday_calendar {
            temporal.holidays = netweevil_query::load_holiday_calendar(holiday_calendar)?;
        }
        for overlay in &self.overlays {
            temporal
                .overlays
                .push(netweevil_query::load_temporal_overlay(overlay)?);
        }
        if let Some(epsilon) = self.approximation_epsilon {
            let options = netweevil_query::ApproximationOptions { epsilon };
            options.validate()?;
            temporal.approximation = Some(options);
        }
        Ok(())
    }

    fn apply_to_service_area_sequence(
        &self,
        request: &mut ServiceAreaSequenceRequest,
    ) -> Result<()> {
        self.apply_non_departure_to(&mut request.request.temporal)?;
        if let Some(departure_time) = &self.departure_time {
            request.departure_times = vec![departure_time.clone()];
            request.start_time = None;
            request.end_time = None;
            request.step_s = None;
        }
        Ok(())
    }
}

/// A monetary cost model for street requests.
#[derive(Args, Debug, Clone, Default)]
pub(crate) struct CostModelArgs {
    /// Route under a cost model file (JSON/YAML): rates, tolls, cost zones
    /// and the objective. Replaces the `cost_model` of the request.
    #[arg(long)]
    cost_model: Option<PathBuf>,
}

impl CostModelArgs {
    /// Sets the model of the flag, then resolves zones that name a stored
    /// cell layer; the engine never opens the layer store.
    fn apply_to(
        &self,
        paths: &WorkspacePaths,
        temporal: &mut TemporalRequestOptions,
    ) -> Result<()> {
        self.apply_to_model(paths, &mut temporal.cost_model)
    }

    fn apply_to_model(
        &self,
        paths: &WorkspacePaths,
        model: &mut Option<netweevil_query::CostModel>,
    ) -> Result<()> {
        if let Some(path) = &self.cost_model {
            *model = Some(netweevil_query::load_cost_model(path)?);
        }
        inline_cost_model_layers(paths, model.as_mut())
    }
}

/// Replaces the stored-layer zones of `model` by the cells of the layers.
pub(crate) fn inline_cost_model_layers(
    paths: &WorkspacePaths,
    model: Option<&mut netweevil_query::CostModel>,
) -> Result<()> {
    match model {
        Some(model) => model.inline_stored_layers(|layer_id| {
            netweevil_h3::CellLayer::load(&paths.cell_layers_dir, layer_id)
        }),
        None => Ok(()),
    }
}

fn apply_matrix_temporal_overrides(
    overrides: &TemporalOverrideArgs,
    origins: &mut netweevil_query::PointSetDocument,
    destinations: &mut netweevil_query::PointSetDocument,
) -> Result<()> {
    match (
        origins.temporal.requires_exact_labels(),
        destinations.temporal.requires_exact_labels(),
    ) {
        (true, true) => {
            overrides.apply_to(&mut origins.temporal)?;
            overrides.apply_to(&mut destinations.temporal)
        }
        (false, true) => overrides.apply_to(&mut destinations.temporal),
        _ => overrides.apply_to(&mut origins.temporal),
    }
}

#[derive(Args, Debug)]
pub(crate) struct ScenarioBatchArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Scenario batch request (JSON or YAML).
    #[arg(long)]
    request: PathBuf,
    /// Result file (JSON). Omit it to write to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub(crate) struct TransitRouteArgs {
    #[command(flatten)]
    feeds: crate::transit_network::TransitFeedArgs,
    /// `--scenario` and `--plan` run on the street dataset of
    /// `--street-dataset` with the profile of `--street-profile`.
    #[command(flatten)]
    planner: PlannerArgs,
    /// Transit route request (JSON).
    #[arg(long)]
    request: PathBuf,
    /// Street dataset used when the request selects network access/egress.
    #[arg(long)]
    street_dataset: Option<String>,
    /// Foot profile used when the request selects network access/egress.
    #[arg(long)]
    street_profile: Option<PathBuf>,
    /// Indoor profile for an origin or destination inside an indoor site:
    /// a built-in name (`walk`, `wheelchair`, ...) or a JSON object.
    #[arg(long, default_value = "walk")]
    indoor_profile: String,
    #[command(flatten)]
    fares: crate::transit::TransitFareArgs,
    /// Result file (JSON). Omit it to write to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub(crate) struct TransitBatchArgs {
    #[command(flatten)]
    feeds: crate::transit_network::TransitFeedArgs,
    /// `--scenario` and `--plan` run on the street dataset of
    /// `--street-dataset` with the profile of `--street-profile`.
    #[command(flatten)]
    planner: PlannerArgs,
    /// Transit batch file (JSON) with a `requests` list.
    #[arg(long)]
    requests: PathBuf,
    /// Street dataset used by network access/egress requests in the batch.
    #[arg(long)]
    street_dataset: Option<String>,
    /// Foot profile used by network access/egress requests in the batch.
    #[arg(long)]
    street_profile: Option<PathBuf>,
    #[command(flatten)]
    fares: crate::transit::TransitFareArgs,
    /// Result file (JSON). Omit it to write to the runs directory.
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Debug, Deserialize)]
struct TransitBatchDocument {
    #[serde(default)]
    requests: Vec<TransitRouteRequest>,
}

#[derive(Debug, Serialize)]
struct TransitBatchItemResult {
    request_index: usize,
    route_id: String,
    result: TransitRouteResult,
}

#[derive(Debug, Serialize)]
struct TransitBatchResult {
    route_count: usize,
    scheduled_count: usize,
    unreachable_count: usize,
    failed_count: usize,
    items: Vec<TransitBatchItemResult>,
    failures: Vec<TransitBatchFailure>,
}

#[derive(Debug, Serialize)]
struct TransitBatchFailure {
    request_index: usize,
    route_id: String,
    error: String,
}

pub(crate) fn analyze_route(paths: &WorkspacePaths, args: RouteArgs) -> Result<()> {
    let profile = load_profile(&args.profile)?;
    profile.validate()?;
    let mut request = load_route_request(&args.request)?;
    args.temporal.apply_to(&mut request.temporal)?;
    args.cost.apply_to(paths, &mut request.temporal)?;
    let call = Call {
        dataset: &args.dataset,
        profiles: std::slice::from_ref(&args.profile),
        analysis: "route",
        traffic: None,
        out: args.out.as_deref(),
    };
    if args.temporal.planner.start(paths, &call, || {
        Ok(serde_json::json!({ "request": request }))
    })? {
        return Ok(());
    }
    if args.barebones {
        let (result, stored) = barebones::run_barebones_route_analysis(
            paths,
            &args.dataset,
            &profile,
            &args.request,
            &request,
            args.out,
        )?;
        println!(
            "barebones route '{}': {}",
            request.route_id,
            serde_json::to_string(&result.status)?.trim_matches('"')
        );
        println!("route result written to {}", stored.result_path.display());
        println!("run manifest written to {}", stored.manifest_path.display());
        return Ok(());
    }
    let stored = match run_route_analysis(
        paths,
        &args.dataset,
        &profile,
        &args.request,
        request,
        args.out,
    ) {
        Ok(stored) => stored,
        Err(error) => {
            emit_structured_failure_diagnostics(&error);
            return Err(error);
        }
    };
    println!("route result written to {}", stored.result_path.display());
    println!("run manifest written to {}", stored.manifest_path.display());
    Ok(())
}

pub(crate) fn analyze_directions(paths: &WorkspacePaths, args: DirectionsArgs) -> Result<()> {
    let profile = load_profile(&args.profile)?;
    profile.validate()?;
    let (result, stored) = match run_directions_analysis(paths, &profile, &args) {
        Ok(Some(run)) => run,
        Ok(None) => return Ok(()),
        Err(error) => {
            emit_structured_failure_diagnostics(&error);
            return Err(error);
        }
    };
    for warning in &result.warnings {
        eprintln!("warning: {warning}");
    }
    println!(
        "directions '{}': {} maneuvers in '{}', {} m, {:.0} s",
        result.route.route_id,
        result.maneuvers.len(),
        result.language,
        result.route.summary.total_distance_m,
        result.route.summary.total_travel_time_s,
    );
    println!(
        "directions result written to {}",
        stored.result_path.display()
    );
    println!("run manifest written to {}", stored.manifest_path.display());
    Ok(())
}

pub(crate) fn analyze_trip(paths: &WorkspacePaths, args: TripArgs) -> Result<()> {
    let profile = load_profile(&args.profile)?;
    profile.validate()?;
    let mut request = load_trip_request(&args.request)?;
    args.cost.apply_to_model(paths, &mut request.cost_model)?;
    let call = Call {
        dataset: &args.dataset,
        profiles: std::slice::from_ref(&args.profile),
        analysis: "trip",
        traffic: None,
        out: args.out.as_deref(),
    };
    if args.planner.start(paths, &call, || {
        Ok(serde_json::json!({ "request": request }))
    })? {
        return Ok(());
    }
    let geojson = args
        .out
        .as_deref()
        .and_then(|path| path.extension())
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("geojson"));
    if geojson && matches!(request.returns.geometry, ReturnGeometry::None) {
        request.returns.geometry = ReturnGeometry::Full;
    }
    let (prepared, compiled_manifest) = prepared_engine(paths, &args.dataset, &profile)?;
    let result = prepared
        .execute_trip(&request)
        .with_context(|| format!("executing trip '{}'", request.trip_id))?;
    let optimization = &result.optimization;
    let mut manifest = new_run_manifest(
        RunKind::Trip,
        args.dataset.clone(),
        &profile,
        args.request.display().to_string(),
        RunStatus::Succeeded,
        format!(
            "Trip '{}' ordered {} stops ({:?}) by {} with generalized cost {:.1}; time windows {}.",
            result.trip_id,
            request.stops.len(),
            result.mode,
            optimization.method,
            result.total_generalized_cost,
            if result.time_windows_met {
                "met"
            } else {
                "missed"
            },
        ),
        software_info(),
        Some(compiled_manifest.bundle.bundle_id.0.clone()),
        algorithm_info(optimization.method.clone(), "stop_matrix_many_to_many"),
        "Directed stop matrix from the many-to-many engine; exact Held-Karp (with Pareto time labels under windows) up to the exact stop limit, otherwise seeded iterated local search with 2-opt, Or-opt and or-3opt moves; legs routed again with the requested returns.",
    )?;
    record_effective_request(&mut manifest, &request)?;
    let result_path = args.out.unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("{}-result.json", manifest.run_id))
    });
    if geojson {
        write_json(&result_path, &trip_geojson(&result))?;
    } else {
        write_json(&result_path, &result)?;
    }
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;
    println!(
        "trip '{}': {} legs, cost {:.1}, {:.0} s travel, method {}",
        result.trip_id,
        result.legs.len(),
        result.total_generalized_cost,
        result.total_travel_time_s,
        optimization.method
    );
    println!("trip result written to {}", result_path.display());
    println!("run manifest written to {}", manifest_path.display());
    Ok(())
}

/// Legs as line strings and visits as points, in visit order.
fn trip_geojson(result: &TripResult) -> serde_json::Value {
    let mut features = result
        .legs
        .iter()
        .enumerate()
        .filter_map(|(index, leg)| {
            let coordinates = leg
                .geometry
                .as_ref()?
                .iter()
                .map(|point| [point[0], point[1]])
                .collect::<Vec<_>>();
            Some(serde_json::json!({
                "type": "Feature",
                "geometry": {"type": "LineString", "coordinates": coordinates},
                "properties": {
                    "kind": "trip_leg",
                    "leg_index": index,
                    "from_stop": result.stop_order[index],
                    "to_stop": result.stop_order[index + 1],
                    "distance_m": leg.summary.total_distance_m,
                    "travel_time_s": leg.summary.total_travel_time_s,
                    "generalized_cost": leg.summary.total_generalized_cost,
                },
            }))
        })
        .collect::<Vec<_>>();
    for (position, visit) in result.visits.iter().enumerate() {
        let snapped = result
            .legs
            .get(position)
            .map(|leg| &leg.origin)
            .or_else(|| result.legs.last().map(|leg| &leg.destination));
        if let Some(snapped) = snapped {
            features.push(serde_json::json!({
                "type": "Feature",
                "geometry": {
                    "type": "Point",
                    "coordinates": [snapped.snapped_lon, snapped.snapped_lat],
                },
                "properties": {
                    "kind": "trip_stop",
                    "visit_index": position,
                    "stop_index": visit.stop_index,
                    "point_id": visit.point_id,
                    "arrival_s": visit.arrival_s,
                    "departure_s": visit.departure_s,
                    "wait_s": visit.wait_s,
                    "lateness_s": visit.lateness_s,
                },
            }));
        }
    }
    serde_json::json!({
        "type": "FeatureCollection",
        "trip_id": result.trip_id,
        "stop_order": result.stop_order,
        "total_generalized_cost": result.total_generalized_cost,
        "optimization": result.optimization,
        "features": features,
    })
}

pub(crate) fn analyze_route_batch(paths: &WorkspacePaths, args: RouteBatchArgs) -> Result<()> {
    let profile = load_profile(&args.profile)?;
    profile.validate()?;
    let mut requests = load_route_batch(&args.requests)?;
    for entry in &mut requests.requests {
        args.temporal.apply_to(&mut entry.request.temporal)?;
        args.cost.apply_to(paths, &mut entry.request.temporal)?;
    }
    if args.out.as_deref().is_some_and(output_needs_geometry) {
        for entry in &mut requests.requests {
            if matches!(entry.request.returns.geometry, ReturnGeometry::None) {
                entry.request.returns.geometry = ReturnGeometry::Full;
            }
        }
    }
    anyhow::ensure!(
        args.temporal.planner.plan.is_none(),
        "a route batch takes --scenario only: its routes are separate requests, and a plan \
         compares one response per analysis; use `analyze od --plan` for many routes with the \
         same options, or `plan run` with one route analysis per request"
    );
    let call = Call {
        dataset: &args.dataset,
        profiles: std::slice::from_ref(&args.profile),
        analysis: "route",
        traffic: None,
        out: None,
    };
    args.temporal
        .planner
        .start(paths, &call, || Ok(serde_json::Value::Null))?;
    let stored = match run_route_batch_analysis(
        paths,
        &args.dataset,
        &profile,
        &args.requests,
        requests,
        args.out,
    ) {
        Ok(stored) => stored,
        Err(error) => {
            emit_structured_failure_diagnostics(&error);
            return Err(error);
        }
    };
    println!(
        "route batch result written to {}",
        stored.result_path.display()
    );
    println!("run manifest written to {}", stored.manifest_path.display());
    Ok(())
}

pub(crate) fn analyze_od(paths: &WorkspacePaths, args: OdArgs) -> Result<()> {
    let profile = load_profile(&args.profile)?;
    profile.validate()?;
    let pairs = args.points.file(&args.pairs, args.pairs_layer.as_ref());
    let mut request = load_od_pairs_from(&pairs)?;
    args.temporal.apply_to(&mut request.temporal)?;
    args.cost.apply_to(paths, &mut request.temporal)?;
    if args.memory_budget.is_some() {
        request.temporal.memory_budget = args.memory_budget;
    }
    let budget = netweevil_query::resolve_budget([request.temporal.memory_budget])?;
    if output_forces_geometry(args.out.as_deref(), budget)
        && matches!(request.returns.geometry, ReturnGeometry::None)
    {
        request.returns.geometry = ReturnGeometry::Full;
    }
    let call = Call {
        dataset: &args.dataset,
        profiles: std::slice::from_ref(&args.profile),
        analysis: "od",
        traffic: None,
        out: args.out.as_deref(),
    };
    if args.temporal.planner.start(paths, &call, || {
        Ok(serde_json::json!({ "request": request }))
    })? {
        return Ok(());
    }
    let stored = match run_od_analysis(
        paths,
        &args.dataset,
        &profile,
        &args.pairs,
        request,
        args.out,
    ) {
        Ok(stored) => stored,
        Err(error) => {
            emit_structured_failure_diagnostics(&error);
            return Err(error);
        }
    };
    println!("OD result written to {}", stored.result_path.display());
    println!("run manifest written to {}", stored.manifest_path.display());
    Ok(())
}

pub(crate) fn analyze_matrix(paths: &WorkspacePaths, args: MatrixArgs) -> Result<()> {
    let profile = load_profile(&args.profile)?;
    profile.validate()?;
    let origins = args.points.file(&args.origins, args.origins_layer.as_ref());
    let mut origins = load_point_set_from(&origins)?;
    let destinations = args
        .points
        .file(&args.destinations, args.destinations_layer.as_ref());
    let mut destinations = load_point_set_from(&destinations)?;
    apply_matrix_temporal_overrides(&args.temporal, &mut origins, &mut destinations)?;
    args.cost.apply_to(paths, &mut origins.temporal)?;
    inline_cost_model_layers(paths, destinations.temporal.cost_model.as_mut())?;
    if args.memory_budget.is_some() {
        // The flag stands for the whole request. Set on one side only, a
        // smaller budget in the other document would still bind.
        origins.temporal.memory_budget = args.memory_budget;
        destinations.temporal.memory_budget = args.memory_budget;
    }
    let budget = netweevil_query::resolve_budget([
        origins.temporal.memory_budget,
        destinations.temporal.memory_budget,
    ])?;
    if output_forces_geometry(args.out.as_deref(), budget) {
        if matches!(origins.returns.geometry, ReturnGeometry::None) {
            origins.returns.geometry = ReturnGeometry::Full;
        }
        if matches!(destinations.returns.geometry, ReturnGeometry::None) {
            destinations.returns.geometry = ReturnGeometry::Full;
        }
    }
    let call = Call {
        dataset: &args.dataset,
        profiles: std::slice::from_ref(&args.profile),
        analysis: "matrix",
        traffic: None,
        out: args.out.as_deref(),
    };
    if args.temporal.planner.start(paths, &call, || {
        Ok(serde_json::json!({
            "request": { "origins": origins, "destinations": destinations }
        }))
    })? {
        return Ok(());
    }
    let stored = match run_matrix_analysis(
        paths,
        &args.dataset,
        &profile,
        &args.origins,
        &args.destinations,
        origins,
        destinations,
        args.out,
    ) {
        Ok(stored) => stored,
        Err(error) => {
            emit_structured_failure_diagnostics(&error);
            return Err(error);
        }
    };
    println!("matrix result written to {}", stored.result_path.display());
    println!("run manifest written to {}", stored.manifest_path.display());
    Ok(())
}

pub(crate) fn analyze_accessibility(paths: &WorkspacePaths, args: AccessibilityArgs) -> Result<()> {
    let profile = load_profile(&args.profile)?;
    profile.validate()?;
    let origins = args.points.file(&args.origins, args.origins_layer.as_ref());
    let mut origins = load_point_set_from(&origins)?;
    args.temporal.apply_to(&mut origins.temporal)?;
    args.cost.apply_to(paths, &mut origins.temporal)?;
    if args.memory_budget.is_some() {
        origins.temporal.memory_budget = args.memory_budget;
    }
    let mut categories = load_accessibility_categories(&args.destinations, |path| {
        args.points.file(path, args.destinations_layer.as_ref())
    })?;
    if args.memory_budget.is_some() {
        // The flag stands for the whole request, as for a matrix.
        for category in &mut categories {
            category.destinations.temporal.memory_budget = args.memory_budget;
        }
    }
    let request = AccessibilityRequest {
        impedance: match args.impedance {
            ImpedanceArg::TravelTime => netweevil_query::AccessibilityImpedance::TravelTime,
            ImpedanceArg::Money => netweevil_query::AccessibilityImpedance::Money,
            ImpedanceArg::GeneralizedCost => {
                netweevil_query::AccessibilityImpedance::GeneralizedCost
            }
        },
        origins,
        categories,
        thresholds_s: args.thresholds_s,
        max_travel_time_s: args.max_travel_time_s,
    };
    let call = Call {
        dataset: &args.dataset,
        profiles: std::slice::from_ref(&args.profile),
        analysis: "accessibility",
        traffic: None,
        out: args.out.as_deref(),
    };
    if args.temporal.planner.start(paths, &call, || {
        Ok(serde_json::json!({ "request": request }))
    })? {
        return Ok(());
    }
    note_one_piece_result(netweevil_query::resolve_budget(
        std::iter::once(request.origins.temporal.memory_budget).chain(
            request
                .categories
                .iter()
                .map(|category| category.destinations.temporal.memory_budget),
        ),
    )?);
    let stored = match run_accessibility_analysis(
        paths,
        &args.dataset,
        &profile,
        &args.origins,
        &request,
        args.out,
    ) {
        Ok(stored) => stored,
        Err(error) => {
            emit_structured_failure_diagnostics(&error);
            return Err(error);
        }
    };
    println!(
        "accessibility result written to {}",
        stored.result_path.display()
    );
    println!("run manifest written to {}", stored.manifest_path.display());
    Ok(())
}

pub(crate) fn analyze_service_area(paths: &WorkspacePaths, args: ServiceAreaArgs) -> Result<()> {
    let profile = load_profile(&args.profile)?;
    profile.validate()?;
    let mut request = match &args.origins {
        Some(origins) => {
            let origins = args.points.file(origins, args.origins_layer.as_ref());
            let origins = load_point_set_from(&origins)?.points;
            netweevil_query::load_service_area_request_with_origins(&args.request, origins)?
        }
        None => load_service_area_request(&args.request)?,
    };
    args.temporal.apply_to(&mut request.temporal)?;
    args.cost.apply_to(paths, &mut request.temporal)?;
    if args.memory_budget.is_some() {
        request.temporal.memory_budget = args.memory_budget;
    }
    if args.out.as_deref().is_some_and(output_needs_geometry) {
        request.returns.geometry = true;
    }
    let call = Call {
        dataset: &args.dataset,
        profiles: std::slice::from_ref(&args.profile),
        analysis: "service-area",
        traffic: None,
        out: args.out.as_deref(),
    };
    if args.temporal.planner.start(paths, &call, || {
        Ok(serde_json::json!({ "request": request }))
    })? {
        return Ok(());
    }
    note_one_piece_result(netweevil_query::resolve_budget([request
        .temporal
        .memory_budget])?);
    let stored = run_service_area_analysis(
        paths,
        &args.dataset,
        &profile,
        &args.request,
        &request,
        args.out,
    )?;
    println!(
        "service-area result written to {}",
        stored.result_path.display()
    );
    println!("run manifest written to {}", stored.manifest_path.display());
    Ok(())
}

pub(crate) fn analyze_service_area_sequence(
    paths: &WorkspacePaths,
    args: ServiceAreaSequenceArgs,
) -> Result<()> {
    let profile = load_profile(&args.profile)?;
    profile.validate()?;
    let mut request = load_service_area_sequence_request(&args.request)?;
    args.temporal.apply_to_service_area_sequence(&mut request)?;
    if args.out.as_deref().is_some_and(output_needs_geometry) {
        request.request.returns.geometry = true;
    }
    let call = Call {
        dataset: &args.dataset,
        profiles: std::slice::from_ref(&args.profile),
        analysis: "service-area-sequence",
        traffic: None,
        out: args.out.as_deref(),
    };
    if args.temporal.planner.start(paths, &call, || {
        Ok(serde_json::json!({ "request": request }))
    })? {
        return Ok(());
    }
    let stored = run_service_area_sequence_analysis(
        paths,
        &args.dataset,
        &profile,
        &args.request,
        &request,
        args.out,
    )?;
    println!(
        "service-area sequence result written to {}",
        stored.result_path.display()
    );
    println!("run manifest written to {}", stored.manifest_path.display());
    Ok(())
}

pub(crate) fn analyze_betweenness(paths: &WorkspacePaths, args: BetweennessArgs) -> Result<()> {
    let profile = load_profile(&args.profile)?;
    profile.validate()?;
    let mut request = load_betweenness_request(&args.request)?;
    args.temporal.apply_to(&mut request.temporal)?;
    args.cost.apply_to(paths, &mut request.temporal)?;
    let call = Call {
        dataset: &args.dataset,
        profiles: std::slice::from_ref(&args.profile),
        analysis: "betweenness",
        traffic: None,
        out: args.out.as_deref(),
    };
    if args.temporal.planner.start(paths, &call, || {
        Ok(serde_json::json!({ "request": request }))
    })? {
        return Ok(());
    }
    let stored = run_betweenness_analysis(
        paths,
        &args.dataset,
        &profile,
        &args.request,
        &request,
        args.out,
    )?;
    println!(
        "betweenness result written to {}",
        stored.result_path.display()
    );
    println!("run manifest written to {}", stored.manifest_path.display());
    Ok(())
}

pub(crate) fn analyze_scenario_batch(
    paths: &WorkspacePaths,
    args: ScenarioBatchArgs,
) -> Result<()> {
    let profile = load_profile(&args.profile)?;
    profile.validate()?;
    let request = load_scenario_batch_request(&args.request)?;
    let stored = run_scenario_batch_analysis(
        paths,
        &args.dataset,
        &profile,
        &args.request,
        &request,
        args.out,
    )?;
    println!(
        "scenario-batch result written to {}",
        stored.result_path.display()
    );
    println!("run manifest written to {}", stored.manifest_path.display());
    Ok(())
}

/// A transit analysis with `--scenario` or `--plan`, through the endpoint
/// in this process.
#[allow(clippy::too_many_arguments)]
fn transit_on_scenario(
    paths: &WorkspacePaths,
    planner: &PlannerArgs,
    street_dataset: &Option<String>,
    street_profile: &Option<PathBuf>,
    analysis: &str,
    out: Option<&Path>,
    feed_ids: Vec<String>,
    body: serde_json::Value,
) -> Result<()> {
    let (Some(dataset), Some(profile)) = (street_dataset, street_profile) else {
        anyhow::bail!(
            "--scenario and --plan of a transit analysis run on a street dataset: give --street-dataset and --street-profile"
        );
    };
    let profiles = [profile.clone()];
    let call = Call {
        dataset,
        profiles: &profiles,
        analysis,
        traffic: None,
        out,
    };
    crate::planner::run_transit(planner, paths, &call, feed_ids, body)?;
    Ok(())
}

pub(crate) fn analyze_transit_route(paths: &WorkspacePaths, args: TransitRouteArgs) -> Result<()> {
    let mut request = load_transit_request(&args.request)?;
    if args.planner.scenario.is_some() || args.planner.plan.is_some() {
        args.fares.apply(&mut request)?;
        let (mut body, feed_ids) = args.feeds.request_body(paths, &[&request.time.datetime])?;
        body["request"] = serde_json::to_value(&request)?;
        return transit_on_scenario(
            paths,
            &args.planner,
            &args.street_dataset,
            &args.street_profile,
            "transit-route",
            args.out.as_deref(),
            feed_ids,
            body,
        );
    }
    let router = args
        .feeds
        .open(paths, &[&request.time.datetime], Some(&request.modes))?;
    args.fares.apply(&mut request)?;
    let street_estimator = if validate_network_street_access_modes(&request)? {
        let (Some(dataset_id), Some(profile_path)) = (
            args.street_dataset.as_deref(),
            args.street_profile.as_deref(),
        ) else {
            anyhow::bail!(
                "transit route '{}' sets modes.street_access=network; provide both --street-dataset and --street-profile",
                request.route_id
            );
        };
        Some(prepare_cli_transit_street_estimator(
            paths,
            dataset_id,
            profile_path,
            &*router.stops(),
        )?)
    } else {
        None
    };
    let catalog = netweevil_site::SiteCatalog::new(paths.clone());
    let composite = crate::indoor::indoor_transit_estimator(
        &catalog,
        &mut request,
        street_estimator
            .as_ref()
            .map(|estimator| estimator as &dyn netweevil_transit::StreetTimeEstimator),
        &args.indoor_profile,
    )?;
    let street: Option<&dyn netweevil_transit::StreetTimeEstimator> = match composite.as_ref() {
        Some(composite) => Some(composite),
        None => street_estimator
            .as_ref()
            .map(|estimator| estimator as &dyn netweevil_transit::StreetTimeEstimator),
    };
    let result = router
        .execute_route(&request, street)
        .with_context(|| format!("executing transit route '{}'", request.route_id))?;
    let result_path = args.out.unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("transit-route-{}.json", request.route_id))
    });
    write_transit_result(&result_path, &result, &router)?;
    println!("transit route result written to {}", result_path.display());
    router.manifests.iter().for_each(print_credit);
    Ok(())
}

pub(crate) fn analyze_transit_batch(paths: &WorkspacePaths, args: TransitBatchArgs) -> Result<()> {
    let mut document = load_transit_batch(&args.requests)?;
    if args.planner.scenario.is_some() || args.planner.plan.is_some() {
        for request in &mut document.requests {
            args.fares.apply(request)?;
        }
        let dates = request_dates(&document.requests);
        let (mut body, feed_ids) = args.feeds.request_body(paths, &dates)?;
        body["requests"] = serde_json::to_value(&document.requests)?;
        return transit_on_scenario(
            paths,
            &args.planner,
            &args.street_dataset,
            &args.street_profile,
            "transit-batch",
            args.out.as_deref(),
            feed_ids,
            body,
        );
    }
    let routed = document
        .requests
        .iter()
        .map(|request| &request.modes)
        .find(|modes| modes.transfer_profile_id.is_some());
    let router = args
        .feeds
        .open(paths, &request_dates(&document.requests), routed)?;
    for request in &mut document.requests {
        args.fares.apply(request)?;
    }
    let mut first_network_request = None;
    for request in &document.requests {
        if netweevil_site::transit_access::is_indoor_point(&request.origin)
            || netweevil_site::transit_access::is_indoor_point(&request.destination)
        {
            anyhow::bail!(
                "transit request '{}' starts or ends indoors; route it with `analyze transit-route`",
                request.route_id
            );
        }
        if validate_network_street_access_modes(request)? && first_network_request.is_none() {
            first_network_request = Some(request);
        }
    }
    let street_estimator = if let Some(request) = first_network_request {
        let (Some(dataset_id), Some(profile_path)) = (
            args.street_dataset.as_deref(),
            args.street_profile.as_deref(),
        ) else {
            anyhow::bail!(
                "transit batch route '{}' sets modes.street_access=network; provide both --street-dataset and --street-profile",
                request.route_id
            );
        };
        Some(prepare_cli_transit_street_estimator(
            paths,
            dataset_id,
            profile_path,
            &*router.stops(),
        )?)
    } else {
        None
    };
    let mut items = Vec::new();
    let mut failures = Vec::new();
    let mut scheduled_count = 0_usize;
    let mut unreachable_count = 0_usize;

    for (index, request) in document.requests.iter().enumerate() {
        match router.execute_route(
            request,
            street_estimator
                .as_ref()
                .map(|estimator| estimator as &dyn netweevil_transit::StreetTimeEstimator),
        ) {
            Ok(result) => {
                match result.outcome {
                    netweevil_transit::TransitOutcome::Scheduled => scheduled_count += 1,
                    netweevil_transit::TransitOutcome::Unreachable => unreachable_count += 1,
                }
                items.push(TransitBatchItemResult {
                    request_index: index + 1,
                    route_id: request.route_id.clone(),
                    result,
                });
            }
            Err(error) => failures.push(TransitBatchFailure {
                request_index: index + 1,
                route_id: request.route_id.clone(),
                error: error.to_string(),
            }),
        }
    }

    let result = TransitBatchResult {
        route_count: document.requests.len(),
        scheduled_count,
        unreachable_count,
        failed_count: failures.len(),
        items,
        failures,
    };
    let result_path = args.out.unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("transit-batch-{}.json", router.label))
    });
    write_transit_result(&result_path, &result, &router)?;
    println!("transit batch result written to {}", result_path.display());
    println!(
        "transit batch completed with {} scheduled, {} unreachable, and {} failed routes",
        result.scheduled_count, result.unreachable_count, result.failed_count
    );
    router.manifests.iter().for_each(print_credit);
    Ok(())
}

/// Writes a result, with the credit of the catalogue feeds as one more field:
/// `credit` for one feed, `credits` for several. With edits, `edits` says
/// which and what did not fit.
fn write_transit_result<T: Serialize>(
    path: &Path,
    result: &T,
    feeds: &crate::transit_network::OpenFeeds,
) -> Result<()> {
    #[derive(Serialize)]
    struct Credited<'a, T> {
        #[serde(flatten)]
        result: &'a T,
        #[serde(skip_serializing_if = "Option::is_none")]
        credit: Option<netweevil_transit::TransitFeedCredit>,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        credits: Vec<netweevil_transit::TransitNamedCredit>,
        #[serde(skip_serializing_if = "Option::is_none")]
        edits: Option<&'a netweevil_transit_edits::EditBrief>,
    }
    let mut credits = feeds
        .manifests
        .iter()
        .filter_map(|manifest| manifest.named_credit())
        .collect::<Vec<_>>();
    if credits.is_empty() && feeds.edits.is_none() {
        return write_json(path, result);
    }
    let credit = (feeds.manifests.len() == 1)
        .then(|| credits.pop())
        .flatten()
        .map(|named| named.credit);
    write_json(
        path,
        &Credited {
            result,
            credit,
            credits,
            edits: feeds.edits.as_ref(),
        },
    )
}

fn load_transit_batch(path: &Path) -> Result<TransitBatchDocument> {
    let raw = fs::read_to_string(path)
        .with_context(|| format!("reading transit batch {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("parsing transit batch {}", path.display()))
}

fn validate_network_street_access_modes(request: &TransitRouteRequest) -> Result<bool> {
    if request.modes.street_access != TransitStreetAccessModel::Network {
        return Ok(false);
    }

    let access = request.modes.validated_access_modes()?;
    let egress = request.modes.validated_egress_modes()?;
    if access
        .iter()
        .chain(egress.iter())
        .any(|mode| *mode != AccessMode::Walk)
    {
        anyhow::bail!(
            "transit route '{}' uses modes.street_access=network, but the CLI street estimator currently supports walk-only access and egress",
            request.route_id
        );
    }
    Ok(true)
}

fn record_effective_request<T: Serialize>(
    manifest: &mut netweevil_persist::manifest::RunManifest,
    request: &T,
) -> Result<()> {
    let mut request =
        serde_json::to_value(request).context("serializing effective analysis request")?;
    if let Some(scenario) = crate::planner::selected_scenario() {
        request["planner_scenario"] = scenario.clone();
    }
    manifest.effective_request = Some(request);
    Ok(())
}

pub(crate) fn run_route_analysis(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    request_path: &Path,
    mut request: netweevil_query::RouteRequest,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    if out.as_deref().is_some_and(output_needs_geometry)
        && matches!(request.returns.geometry, ReturnGeometry::None)
    {
        request.returns.geometry = ReturnGeometry::Full;
    }
    let (prepared, compiled_manifest) = prepared_engine(paths, dataset_id, profile)?;
    let engine = engine_description_for_route(&prepared, &request);
    let edge_names = if request.returns.segment_rows {
        load_edge_names(paths, dataset_id)?
    } else {
        None
    };
    let result = if let Some(edge_names) = edge_names.as_ref() {
        prepared.execute_route_with_edge_names(&request, edge_names)
    } else {
        prepared.execute_route(&request)
    }
    .with_context(|| format!("executing route '{}'", request.route_id))?;
    store_route_run(
        paths,
        dataset_id,
        profile,
        request_path,
        &request,
        &result,
        &compiled_manifest,
        engine,
        out,
    )
}

fn run_route_batch_analysis(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    requests_path: &Path,
    requests: netweevil_query::RouteBatchDocument,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    let (prepared, compiled_manifest) = prepared_engine(paths, dataset_id, profile)?;
    let engine = engine_description_for_route_batch(&prepared, &requests);

    let needs_edge_names = requests
        .requests
        .iter()
        .any(|entry| entry.request.returns.segment_rows);
    let edge_names = if needs_edge_names {
        load_edge_names(paths, dataset_id)?
    } else {
        None
    };

    let mut items = Vec::with_capacity(requests.requests.len());
    let mut succeeded_count = 0_usize;
    let mut failed_count = 0_usize;
    let mut warnings = Vec::new();
    let route_count = requests.requests.len();

    for (index, entry) in requests.requests.iter().enumerate() {
        if let Some(profile_id) = entry.profile_id.as_deref()
            && profile_id != profile.profile.id
        {
            anyhow::bail!(
                "route '{}' requests profile_id '{}' but CLI batch is using profile '{}'",
                entry.request.route_id,
                profile_id,
                profile.profile.id
            );
        }

        let execution = if let Some(edge_names) = edge_names.as_ref() {
            prepared.execute_route_with_edge_names(&entry.request, edge_names)
        } else {
            prepared.execute_route(&entry.request)
        };

        match execution {
            Ok(route) => {
                succeeded_count += 1;
                if !route.warnings.is_empty() {
                    warnings.extend(route.warnings.clone());
                }
                items.push(netweevil_query::RouteBatchItemResult {
                    route_id: route.route_id.clone(),
                    origin_id: entry.request.origin.id.clone(),
                    destination_id: entry.request.destination.id.clone(),
                    status: netweevil_query::BatchItemStatus::Succeeded,
                    route: Some(route),
                    error: None,
                });
            }
            Err(error) => {
                failed_count += 1;
                items.push(netweevil_query::RouteBatchItemResult {
                    route_id: entry.request.route_id.clone(),
                    origin_id: entry.request.origin.id.clone(),
                    destination_id: entry.request.destination.id.clone(),
                    status: netweevil_query::BatchItemStatus::Failed,
                    route: None,
                    error: Some(error.to_string()),
                });
            }
        }

        if route_count <= 20 || (index + 1) % 10 == 0 || index + 1 == route_count {
            eprintln!(
                "[route-batch] solved {}/{} routes ({} succeeded, {} failed)",
                index + 1,
                route_count,
                succeeded_count,
                failed_count
            );
        }
    }

    let result = RouteBatchResult {
        route_count: items.len(),
        succeeded_count,
        failed_count,
        items,
        warnings,
    };

    store_route_batch_run(
        paths,
        dataset_id,
        profile,
        requests_path,
        &requests,
        &result,
        &compiled_manifest,
        engine,
        out,
    )
}

fn run_betweenness_analysis(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    request_path: &Path,
    request: &BetweennessRequest,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    let (prepared, compiled_manifest) = prepared_engine(paths, dataset_id, profile)?;
    let engine = engine_description_for_temporal_options(&prepared, &request.temporal);
    let result = prepared
        .execute_betweenness(request)
        .with_context(|| format!("executing betweenness '{}'", request.analysis_id))?;
    let mut manifest = new_run_manifest(
        RunKind::Betweenness,
        dataset_id.to_string(),
        profile,
        request_path.display().to_string(),
        RunStatus::Succeeded,
        format!(
            "Betweenness '{}' routed {} of {} weighted OD pairs and scored {} directed edges.",
            result.analysis_id,
            result.routed_pair_count,
            result.requested_pair_count,
            result.edges.len(),
        ),
        software_info(),
        Some(compiled_manifest.bundle.bundle_id.0.clone()),
        algorithm_info(
            if request.temporal.is_temporal() {
                "time_dependent_exact_edge_dijkstra"
            } else {
                "demand_weighted_one_to_many_edge_trees"
            },
            engine.acceleration,
        ),
        "Weighted origin-to-destination shortest paths are accumulated on every traversed directed edge; static unrestricted origins reuse one-to-many trees, while temporal or sequence-restricted requests use exact pairwise routing.",
    )?;
    record_effective_request(&mut manifest, request)?;
    let result_path = out.unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("{}-result.json", manifest.run_id))
    });
    write_betweenness_result(&result_path, &result)?;
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;
    Ok(StoredRun {
        result_path,
        manifest_path,
        summary: Some(serde_json::json!({
            "analysis_id": result.analysis_id,
            "requested_pair_count": result.requested_pair_count,
            "routed_pair_count": result.routed_pair_count,
            "unreachable_pair_count": result.unreachable_pair_count,
            "routed_demand": result.routed_demand,
            "edge_count": result.edges.len(),
            "time_dependent": result.time_dependent,
        })),
    })
}

fn run_scenario_batch_analysis(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    request_path: &Path,
    request: &ScenarioBatchRequest,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    let (prepared, compiled_manifest) = prepared_engine(paths, dataset_id, profile)?;
    let result = execute_scenario_batch(&prepared, request)
        .with_context(|| format!("executing scenario batch '{}'", request.batch_id))?;
    let analysis_count = request.routes.len()
        + request.service_areas.len()
        + request.accessibility.len()
        + request.od.len()
        + request.matrices.len()
        + request.betweenness.len();
    let failure_count = scenario_batch_failure_count(&result);
    let mut manifest = new_run_manifest(
        RunKind::ScenarioBatch,
        dataset_id.to_string(),
        profile,
        request_path.display().to_string(),
        RunStatus::Succeeded,
        format!(
            "Scenario batch '{}' evaluated {} analysis request(s) against {} scenario(s), with {} individual execution failure(s).",
            result.batch_id,
            analysis_count,
            result.scenarios.len(),
            failure_count,
        ),
        software_info(),
        Some(compiled_manifest.bundle.bundle_id.0.clone()),
        algorithm_info(
            "scenario_batch_exact_overlay_replay",
            "static_baseline+exact_temporal_scenarios",
        ),
        "Each analysis is executed once as a baseline and once per scenario overlay; route time, disconnected demand, reachable network, and accessibility changes are diffed against the baseline.",
    )?;
    record_effective_request(&mut manifest, request)?;
    let result_path = out.unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("{}-result.json", manifest.run_id))
    });
    if result_path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| !extension.eq_ignore_ascii_case("json"))
    {
        anyhow::bail!("scenario-batch output must be JSON; use a .json path");
    }
    write_json(&result_path, &result)?;
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;
    Ok(StoredRun {
        result_path,
        manifest_path,
        summary: Some(serde_json::json!({
            "batch_id": result.batch_id,
            "scenario_count": result.scenarios.len(),
            "analysis_count": analysis_count,
            "failure_count": failure_count,
        })),
    })
}

fn scenario_batch_failure_count(result: &ScenarioBatchResult) -> usize {
    fn snapshot_failure_count(snapshot: &netweevil_query::ScenarioAnalysisSnapshot) -> usize {
        snapshot
            .routes
            .iter()
            .filter(|item| item.error.is_some())
            .count()
            + snapshot
                .service_areas
                .iter()
                .filter(|item| item.error.is_some())
                .count()
            + snapshot
                .accessibility
                .iter()
                .filter(|item| item.error.is_some())
                .count()
            + snapshot
                .od
                .iter()
                .filter(|item| item.error.is_some())
                .count()
            + snapshot
                .matrices
                .iter()
                .filter(|item| item.error.is_some())
                .count()
            + snapshot
                .betweenness
                .iter()
                .filter(|item| item.error.is_some())
                .count()
    }

    snapshot_failure_count(&result.baseline)
        + result
            .scenarios
            .iter()
            .map(|scenario| snapshot_failure_count(&scenario.analyses))
            .sum::<usize>()
}

pub(crate) fn run_od_analysis(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    pairs_path: &Path,
    mut request: netweevil_query::OdPairsDocument,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    let budget = netweevil_query::resolve_budget([request.temporal.memory_budget])?;
    if output_forces_geometry(out.as_deref(), budget)
        && matches!(request.returns.geometry, ReturnGeometry::None)
    {
        request.returns.geometry = ReturnGeometry::Full;
    }
    let (prepared, compiled_manifest) = prepared_engine(paths, dataset_id, profile)?;
    let engine = engine_description_for_temporal_options(&prepared, &request.temporal);
    // In the low-memory mode a CSV result is written block by block, so the
    // pairs are never held in one piece.
    let stream_to = block_wise_csv(
        out.as_deref(),
        budget,
        request.temporal.cost_model.is_some(),
    );
    let result = match stream_to {
        Some(path) => {
            let mut stream = netweevil_report::OdCsvStream::create(path, &request)?;
            prepared
                .execute_od_blocks(&request, &mut |block| stream.write_block(block))
                .and_then(|result| stream.finish().map(|()| result))
        }
        None => prepared.execute_od(&request),
    }
    .with_context(|| format!("executing OD pairs from '{}'", pairs_path.display()))?;
    let streamed = stream_to.is_some();
    store_od_run(
        paths,
        dataset_id,
        profile,
        pairs_path,
        &request,
        &result,
        &compiled_manifest,
        engine,
        out,
        streamed,
    )
}

pub(crate) fn run_matrix_analysis(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    origins_path: &Path,
    destinations_path: &Path,
    mut origins: netweevil_query::PointSetDocument,
    mut destinations: netweevil_query::PointSetDocument,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    let budget = netweevil_query::resolve_budget([
        origins.temporal.memory_budget,
        destinations.temporal.memory_budget,
    ])?;
    if output_forces_geometry(out.as_deref(), budget) {
        if matches!(origins.returns.geometry, ReturnGeometry::None) {
            origins.returns.geometry = ReturnGeometry::Full;
        }
        if matches!(destinations.returns.geometry, ReturnGeometry::None) {
            destinations.returns.geometry = ReturnGeometry::Full;
        }
    }
    let (prepared, compiled_manifest) = prepared_engine(paths, dataset_id, profile)?;
    let engine = if origins.temporal.is_temporal() {
        engine_description_for_temporal_options(&prepared, &origins.temporal)
    } else {
        engine_description_for_temporal_options(&prepared, &destinations.temporal)
    };
    // In the low-memory mode a CSV result is written block by block, so the
    // matrix is never held in one piece.
    let stream_to = block_wise_csv(
        out.as_deref(),
        budget,
        origins.temporal.cost_model.is_some() || destinations.temporal.cost_model.is_some(),
    );
    let result = match stream_to {
        Some(path) => {
            let mut stream =
                netweevil_report::MatrixCsvStream::create(path, &origins, &destinations)?;
            prepared
                .execute_matrix_blocks(&origins, &destinations, &mut |block| {
                    stream.write_block(block)
                })
                .and_then(|result| stream.finish().map(|()| result))
        }
        None => prepared.execute_matrix(&origins, &destinations),
    }
    .with_context(|| {
        format!(
            "executing matrix from '{}' to '{}'",
            origins_path.display(),
            destinations_path.display()
        )
    })?;
    let streamed = stream_to.is_some();
    store_matrix_run(
        paths,
        dataset_id,
        profile,
        origins_path,
        destinations_path,
        &origins,
        &destinations,
        &result,
        &compiled_manifest,
        engine,
        out,
        streamed,
    )
}

fn load_accessibility_categories(
    specs: &[String],
    file: impl Fn(&Path) -> netweevil_query::PointFileReference,
) -> Result<Vec<AccessibilityCategoryRequest>> {
    if specs.is_empty() {
        anyhow::bail!(
            "at least one --destination category=path argument is required for accessibility analysis"
        );
    }
    specs
        .iter()
        .map(|spec| {
            let (category_id, path) = spec.split_once('=').with_context(|| {
                format!("destination spec '{spec}' must use category=path syntax")
            })?;
            let category_id = category_id.trim();
            if category_id.is_empty() {
                anyhow::bail!("destination spec '{spec}' has an empty category");
            }
            let path = PathBuf::from(path.trim());
            let destinations = load_point_set_from(&file(&path)).with_context(|| {
                format!("loading accessibility destinations {}", path.display())
            })?;
            Ok(AccessibilityCategoryRequest {
                category_id: category_id.to_string(),
                destinations,
            })
        })
        .collect()
}

fn run_accessibility_analysis(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    origins_path: &Path,
    request: &AccessibilityRequest,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    let (prepared, compiled_manifest) = prepared_engine(paths, dataset_id, profile)?;
    let mut engine = engine_description_for_temporal_options(&prepared, &request.origins.temporal);
    if request.origins.temporal.is_temporal() {
        engine.batch_engine = "time_dependent_bounded_accessibility";
        engine.batch_summary = "Exact time-dependent bounded one-to-many expansion evaluates edge-entry rules, scenario overrides, waiting, and overlays before reducing reachable destination categories.";
    }
    let result = prepared
        .execute_accessibility(request)
        .with_context(|| format!("executing accessibility from '{}'", origins_path.display()))?;
    store_accessibility_run(
        paths,
        dataset_id,
        profile,
        origins_path,
        request,
        &result,
        &compiled_manifest,
        engine,
        out,
    )
}

pub(crate) fn run_service_area_analysis(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    request_path: &Path,
    request: &netweevil_query::ServiceAreaRequest,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    let (prepared, compiled_manifest) = prepared_engine(paths, dataset_id, profile)?;
    let mut engine = engine_description_for_temporal_options(&prepared, &request.temporal);
    if request.temporal.is_temporal() {
        engine.batch_engine = "time_dependent_exact_service_area";
        engine.batch_summary = "Exact time-dependent one-to-many edge expansion evaluates rules, scenario overrides, waiting, and overlays at edge entry for every reachable service-area segment.";
    }
    let result = prepared
        .execute_service_area(request)
        .with_context(|| format!("executing service-area '{}'", request.analysis_id))?;
    store_service_area_run(
        paths,
        dataset_id,
        profile,
        request_path,
        request,
        &result,
        &compiled_manifest,
        engine,
        out,
    )
}

fn run_service_area_sequence_analysis(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    request_path: &Path,
    request: &ServiceAreaSequenceRequest,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    let (prepared, compiled_manifest) = prepared_engine(paths, dataset_id, profile)?;
    let result = prepared
        .execute_service_area_sequence(request)
        .with_context(|| format!("executing service-area sequence '{}'", request.sequence_id))?;
    store_service_area_sequence_run(
        paths,
        dataset_id,
        profile,
        request_path,
        request,
        &result,
        &compiled_manifest,
        out,
    )
}

fn store_service_area_sequence_run(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    request_path: &Path,
    request: &ServiceAreaSequenceRequest,
    result: &ServiceAreaSequenceResult,
    compiled_manifest: &CompiledProfileManifest,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    let feature_count = result
        .frames
        .iter()
        .map(|frame| frame.result.features.len())
        .sum::<usize>();
    let mut manifest = new_run_manifest(
        RunKind::ServiceAreaSequence,
        dataset_id.to_string(),
        profile,
        request_path.display().to_string(),
        RunStatus::Succeeded,
        format!(
            "Service-area sequence '{}' completed {} temporal frame(s) with {} output feature(s).",
            result.sequence_id, result.frame_count, feature_count
        ),
        software_info(),
        Some(compiled_manifest.bundle.bundle_id.0.clone()),
        algorithm_info(
            "time_dependent_exact_fifo_service_area_sequence",
            "none_temporal_exact",
        ),
        "The same service-area request was replayed at each requested departure datetime with exact edge-entry temporal rules; GeoJSON frames carry departure_time for QGIS instant-mode animation.",
    )?;
    record_effective_request(&mut manifest, request)?;
    manifest.connectivity_policy = Some(request.request.connectivity.clone());
    manifest.fallback_policy = Some(request.request.fallback.clone());
    let result_path = out.unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("{}-result.json", manifest.run_id))
    });
    write_service_area_sequence_result(&result_path, result)?;
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;
    Ok(StoredRun {
        result_path,
        manifest_path,
        summary: Some(serde_json::json!({
            "sequence_id": result.sequence_id,
            "frame_count": result.frame_count,
            "feature_count": feature_count,
        })),
    })
}

fn store_route_run(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    request_path: &Path,
    request: &netweevil_query::RouteRequest,
    result: &RouteResult,
    compiled_manifest: &CompiledProfileManifest,
    engine: EngineDescription,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    let mut manifest = new_run_manifest(
        RunKind::Route,
        dataset_id.to_string(),
        profile,
        request_path.display().to_string(),
        RunStatus::Succeeded,
        format!(
            "Route '{}' solved from node {} to node {} across {} edges with outcome '{}' and {} violation(s).",
            result.route_id,
            result.origin.snapped_node_id,
            result.destination.snapped_node_id,
            result.summary.segment_count,
            serde_json::to_string(&result.outcome)?.trim_matches('"'),
            result.summary.violation_count,
        ),
        software_info(),
        Some(compiled_manifest.bundle.bundle_id.0.clone()),
        algorithm_info(engine.route_engine, engine.acceleration),
        engine.route_summary,
    )?;
    record_effective_request(&mut manifest, request)?;
    manifest.connectivity_policy = Some(request.connectivity.clone());
    manifest.fallback_policy = Some(request.fallback.clone());
    let result_path = out.unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("{}-result.json", manifest.run_id))
    });
    write_route_result(&result_path, request, result)?;
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;
    Ok(StoredRun {
        result_path,
        manifest_path,
        summary: Some(serde_json::json!({
            "route_id": result.route_id,
            "total_distance_m": result.summary.total_distance_m,
            "total_travel_time_s": result.summary.total_travel_time_s,
            "total_generalized_cost": result.summary.total_generalized_cost,
            "illegal_movement_penalty_s": result.summary.illegal_movement_penalty_s,
            "illegal_movement_penalty_cost": result.summary.illegal_movement_penalty_cost,
            "violation_count": result.summary.violation_count,
            "violation_types": result.summary.violation_types,
            "segment_count": result.summary.segment_count,
        })),
    })
}

/// Routes the request file of `args` with `profile` and describes it with
/// the directions engine behind `/v1/directions`, then stores the result
/// and its run manifest.
fn run_directions_analysis(
    paths: &WorkspacePaths,
    profile: &ProfileDocument,
    args: &DirectionsArgs,
) -> Result<Option<(DirectionsResult, StoredRun)>> {
    if let Some(out) = &args.out
        && !out
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        anyhow::bail!(
            "directions results are written as JSON; use a .json --out path instead of {}",
            out.display()
        );
    }
    let mut document = load_directions_request(&args.request)?;
    if let Some(profile_id) = &document.profile_id
        && *profile_id != profile.profile.id
    {
        anyhow::bail!(
            "the request names profile_id '{profile_id}' but --profile loads '{}'",
            profile.profile.id
        );
    }
    args.temporal.apply_to(&mut document.request.temporal)?;
    args.cost.apply_to(paths, &mut document.request.temporal)?;
    args.apply_to(&mut document.directions_options);
    document
        .directions_options
        .use_profile_facility_attribute(profile);

    let call = Call {
        dataset: &args.dataset,
        profiles: std::slice::from_ref(&args.profile),
        analysis: "directions",
        traffic: None,
        out: args.out.as_deref(),
    };
    let body = || {
        Ok(serde_json::json!({
            "request": document.request,
            "directions_options": document.directions_options,
        }))
    };
    if args.temporal.planner.start(paths, &call, body)? {
        return Ok(None);
    }
    let (prepared, compiled_manifest) = prepared_engine(paths, &args.dataset, profile)?;
    let engine = engine_description_for_route(&prepared, &document.request);
    let names = load_edge_name_bundle(paths, &args.dataset)?;
    let result = prepared
        .execute_directions(
            &document.request,
            DirectionsContext::new(&names),
            &document.directions_options,
            document.engine_mode,
        )
        .with_context(|| format!("executing directions '{}'", document.request.route_id))?;

    let route = &result.route;
    let mut manifest = new_run_manifest(
        RunKind::Directions,
        args.dataset.clone(),
        profile,
        args.request.display().to_string(),
        RunStatus::Succeeded,
        format!(
            "Directions '{}' describe {} edges from node {} to node {} with {} maneuvers in '{}'.",
            route.route_id,
            route.summary.segment_count,
            route.origin.snapped_node_id,
            route.destination.snapped_node_id,
            result.maneuvers.len(),
            result.language,
        ),
        software_info(),
        Some(compiled_manifest.bundle.bundle_id.0.clone()),
        algorithm_info(engine.route_engine, engine.acceleration),
        format!(
            "{} Maneuvers are detected along the routed edge sequence from the edge-based graph, street names and guidance tags, and rendered with the '{}' phrase table.",
            engine.route_summary, result.language
        ),
    )?;
    record_effective_request(&mut manifest, &document)?;
    manifest.connectivity_policy = Some(document.request.connectivity.clone());
    manifest.fallback_policy = Some(document.request.fallback.clone());
    let result_path = args.out.clone().unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("{}-result.json", manifest.run_id))
    });
    write_json(&result_path, &result)?;
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;
    let summary = serde_json::json!({
        "route_id": route.route_id,
        "maneuver_count": result.maneuvers.len(),
        "language": result.language,
        "total_distance_m": route.summary.total_distance_m,
        "total_travel_time_s": route.summary.total_travel_time_s,
        "total_generalized_cost": route.summary.total_generalized_cost,
        "segment_count": route.summary.segment_count,
    });
    Ok(Some((
        result,
        StoredRun {
            result_path,
            manifest_path,
            summary: Some(summary),
        },
    )))
}

fn store_route_batch_run(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    requests_path: &Path,
    requests: &netweevil_query::RouteBatchDocument,
    result: &RouteBatchResult,
    compiled_manifest: &CompiledProfileManifest,
    engine: EngineDescription,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    let mut manifest = new_run_manifest(
        RunKind::RouteBatch,
        dataset_id.to_string(),
        profile,
        requests_path.display().to_string(),
        RunStatus::Succeeded,
        format!(
            "Route batch completed with {} succeeded routes and {} failed routes.",
            result.succeeded_count, result.failed_count
        ),
        software_info(),
        Some(compiled_manifest.bundle.bundle_id.0.clone()),
        algorithm_info(engine.route_engine, engine.acceleration),
        format!(
            "{} Route-batch execution reused one prepared routing engine for {} route requests and wrote one consolidated result file.",
            engine.route_summary, result.route_count,
        ),
    )?;
    record_effective_request(&mut manifest, requests)?;
    manifest.connectivity_policy = requests
        .requests
        .first()
        .map(|entry| entry.request.connectivity.clone());
    manifest.fallback_policy = requests
        .requests
        .first()
        .map(|entry| entry.request.fallback.clone());

    let result_path = out.unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("{}-result.json", manifest.run_id))
    });
    write_route_batch_result(&result_path, requests, result)?;
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;
    Ok(StoredRun {
        result_path,
        manifest_path,
        summary: Some(serde_json::json!({
            "route_count": result.route_count,
            "succeeded_count": result.succeeded_count,
            "failed_count": result.failed_count,
        })),
    })
}

fn store_od_run(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    pairs_path: &Path,
    request: &netweevil_query::OdPairsDocument,
    result: &OdResult,
    compiled_manifest: &CompiledProfileManifest,
    engine: EngineDescription,
    out: Option<PathBuf>,
    // The result file was written block by block while the batch ran.
    written: bool,
) -> Result<StoredRun> {
    let mut manifest = new_run_manifest(
        RunKind::Od,
        dataset_id.to_string(),
        profile,
        pairs_path.display().to_string(),
        RunStatus::Succeeded,
        format!(
            "OD batch completed with {} succeeded pairs, {} ignored pairs, and {} failed pairs.",
            result.succeeded_count, result.ignored_count, result.failed_count
        ),
        software_info(),
        Some(compiled_manifest.bundle.bundle_id.0.clone()),
        algorithm_info(engine.batch_engine, engine.acceleration),
        engine.batch_summary,
    )?;
    record_effective_request(&mut manifest, request)?;
    manifest.connectivity_policy = Some(request.connectivity.clone());
    manifest.fallback_policy = Some(request.fallback.clone());
    let result_path = out.unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("{}-result.json", manifest.run_id))
    });
    if !written {
        write_od_result(&result_path, request, result)?;
    }
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;
    Ok(StoredRun {
        result_path,
        manifest_path,
        summary: Some(serde_json::json!({
            "pair_count": result.pair_count,
            "succeeded_count": result.succeeded_count,
            "ignored_count": result.ignored_count,
            "failed_count": result.failed_count,
        })),
    })
}

fn store_matrix_run(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    origins_path: &Path,
    destinations_path: &Path,
    origins: &netweevil_query::PointSetDocument,
    destinations: &netweevil_query::PointSetDocument,
    result: &MatrixResult,
    compiled_manifest: &CompiledProfileManifest,
    engine: EngineDescription,
    out: Option<PathBuf>,
    // The result file was written block by block while the matrix ran.
    written: bool,
) -> Result<StoredRun> {
    let mut manifest = new_run_manifest(
        RunKind::Matrix,
        dataset_id.to_string(),
        profile,
        format!(
            "{} | {}",
            origins_path.display(),
            destinations_path.display()
        ),
        RunStatus::Succeeded,
        format!(
            "Matrix batch completed with {} succeeded cells, {} ignored cells, and {} failed cells.",
            result.succeeded_count, result.ignored_count, result.failed_count
        ),
        software_info(),
        Some(compiled_manifest.bundle.bundle_id.0.clone()),
        algorithm_info(engine.batch_engine, engine.acceleration),
        engine.batch_summary,
    )?;
    manifest.effective_request = Some(serde_json::json!({
        "origins": origins,
        "destinations": destinations,
    }));
    manifest.connectivity_policy = Some(
        if origins.connectivity == netweevil_query::ConnectivityPolicy::default() {
            destinations.connectivity.clone()
        } else {
            origins.connectivity.clone()
        },
    );
    manifest.fallback_policy = Some(
        if origins.fallback == netweevil_query::FallbackPolicy::default() {
            destinations.fallback.clone()
        } else {
            origins.fallback.clone()
        },
    );
    let result_path = out.unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("{}-result.json", manifest.run_id))
    });
    if !written {
        write_matrix_result(&result_path, origins, destinations, result)?;
    }
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;
    Ok(StoredRun {
        result_path,
        manifest_path,
        summary: Some(serde_json::json!({
            "origin_count": result.origin_count,
            "destination_count": result.destination_count,
            "cell_count": result.cell_count,
            "succeeded_count": result.succeeded_count,
            "ignored_count": result.ignored_count,
            "failed_count": result.failed_count,
        })),
    })
}

fn store_accessibility_run(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    origins_path: &Path,
    request: &AccessibilityRequest,
    result: &AccessibilityResult,
    compiled_manifest: &CompiledProfileManifest,
    engine: EngineDescription,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    let category_list = request
        .categories
        .iter()
        .map(|category| category.category_id.as_str())
        .collect::<Vec<_>>()
        .join(",");
    let mut manifest = new_run_manifest(
        RunKind::Accessibility,
        dataset_id.to_string(),
        profile,
        format!("{} | {}", origins_path.display(), category_list),
        RunStatus::Succeeded,
        format!(
            "Accessibility reduction completed with {} succeeded origin-category rows and {} failed rows across {} origin(s), {} category/categories, and {} destination(s).",
            result.succeeded_count,
            result.failed_count,
            result.origin_count,
            result.category_count,
            result.destination_count
        ),
        software_info(),
        Some(compiled_manifest.bundle.bundle_id.0.clone()),
        algorithm_info(
            if request.origins.temporal.is_temporal() {
                engine.batch_engine
            } else {
                "bounded_single_origin_accessibility"
            },
            engine.acceleration,
        ),
        format!(
            "{} Accessibility execution performs one exact bounded legal-network expansion per unique snapped origin up to {:.0}s, snaps all destinations once, and reduces each category to nearest destination and threshold counts without materializing all OD cells.",
            engine.batch_summary, result.max_travel_time_s
        ),
    )?;
    record_effective_request(&mut manifest, request)?;
    manifest.connectivity_policy = Some(request.origins.connectivity.clone());
    manifest.fallback_policy = Some(request.origins.fallback.clone());
    let result_path = out.unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("{}-result.json", manifest.run_id))
    });
    write_accessibility_result(&result_path, result)?;
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;
    Ok(StoredRun {
        result_path,
        manifest_path,
        summary: Some(serde_json::json!({
            "origin_count": result.origin_count,
            "category_count": result.category_count,
            "destination_count": result.destination_count,
            "row_count": result.row_count,
            "succeeded_count": result.succeeded_count,
            "failed_count": result.failed_count,
            "skipped_origin_count": result.skipped_origin_count,
        })),
    })
}

fn store_service_area_run(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    request_path: &Path,
    request: &netweevil_query::ServiceAreaRequest,
    result: &ServiceAreaResult,
    compiled_manifest: &CompiledProfileManifest,
    engine: EngineDescription,
    out: Option<PathBuf>,
) -> Result<StoredRun> {
    let mut manifest = new_run_manifest(
        RunKind::ServiceArea,
        dataset_id.to_string(),
        profile,
        request_path.display().to_string(),
        RunStatus::Succeeded,
        format!(
            "Service-area '{}' completed with {} feature(s) across {} threshold(s) using output_mode={:?} and multi_origin_mode={:?}; {} origin(s) processed, {} skipped, {} with fallback.",
            result.analysis_id,
            result.features.len(),
            result.threshold_count,
            result.output_mode,
            result.multi_origin_mode,
            result.processed_origin_count,
            result.skipped_origin_count,
            result.fallback_origin_count
        ),
        software_info(),
        Some(compiled_manifest.bundle.bundle_id.0.clone()),
        algorithm_info(engine.batch_engine, engine.acceleration),
        format!(
            "{} Service-area execution reuses one exact legal-network expansion per unique snapped origin and threshold metric, then emits cumulative or ring bands as network and/or polygon outputs.",
            engine.batch_summary
        ),
    )?;
    record_effective_request(&mut manifest, request)?;
    manifest.connectivity_policy = Some(request.connectivity.clone());
    manifest.fallback_policy = Some(request.fallback.clone());
    let result_path = out.unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("{}-result.json", manifest.run_id))
    });
    write_service_area_result(&result_path, request, result)?;
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;

    Ok(StoredRun {
        result_path,
        manifest_path,
        summary: Some(serde_json::json!({
            "analysis_id": result.analysis_id,
            "outcome": result.outcome,
            "origin_count": result.origin_count,
            "processed_origin_count": result.processed_origin_count,
            "skipped_origin_count": result.skipped_origin_count,
            "fallback_origin_count": result.fallback_origin_count,
            "threshold_count": result.threshold_count,
            "feature_count": result.features.len(),
        })),
    })
}

fn emit_structured_failure_diagnostics(error: &anyhow::Error) {
    let Some(failure) = analysis_failure(error) else {
        return;
    };

    eprintln!("analysis failed: {}", failure.message);
    for diagnostic in &failure.diagnostics {
        eprintln!(
            "  - [{:?}] {:?}: {}",
            diagnostic.severity, diagnostic.code, diagnostic.message
        );
        if !diagnostic.point_ids.is_empty() {
            eprintln!("    points: {}", diagnostic.point_ids.join(", "));
        }
        if !diagnostic.component_ids.is_empty() {
            eprintln!(
                "    components: {}",
                diagnostic
                    .component_ids
                    .iter()
                    .map(u32::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            );
        }
        for suggestion in &diagnostic.suggested_actions {
            eprintln!("    suggestion: {suggestion}");
        }
    }
}

/// The engine of a compiled profile, on the network of `--scenario` when the
/// command has one.
pub(crate) fn prepared_engine(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
) -> Result<(Arc<PreparedRoutingEngine>, CompiledProfileManifest)> {
    let (topology, acceleration, manifest, bundle) =
        load_route_execution_inputs(paths, dataset_id, profile)?;
    let engine = crate::planner::scenario_or(&profile.profile.id, || {
        PreparedRoutingEngine::new(
            Arc::new(topology),
            Arc::new(bundle),
            acceleration.map(Arc::new),
        )
        .context("preparing routing engine")
    })?;
    Ok((engine, manifest))
}

pub(crate) fn load_route_execution_inputs(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
) -> Result<(
    TopologyBundle,
    Option<DatasetAccelerationBundle>,
    CompiledProfileManifest,
    CompiledProfileBundle,
)> {
    let dataset_manifest = read_dataset_manifest(paths, dataset_id)
        .with_context(|| format!("reading dataset manifest for '{dataset_id}'"))?;
    let topology_ref = dataset_manifest
        .topology_bundle
        .clone()
        .context("dataset is missing a topology bundle; run `netweevil dataset import` first")?;
    let topology: TopologyBundle = read_topology_bundle(&topology_ref.path)
        .with_context(|| format!("reading topology bundle {}", topology_ref.path))?;
    let acceleration = dataset_manifest
        .acceleration_bundle
        .as_ref()
        .map(|bundle_ref| {
            read_acceleration_bundle(&bundle_ref.path)
                .with_context(|| format!("reading acceleration bundle {}", bundle_ref.path))
        })
        .transpose()?;
    let compiled_manifest = read_compiled_profile_manifests(paths)?
        .into_iter()
        .find(|manifest| manifest.dataset_id.0 == dataset_id && manifest.profile == *profile)
        .context("compiled profile bundle not found; run `netweevil profile compile` first")?;
    let compiled_bundle: CompiledProfileBundle =
        read_compiled_profile_bundle(&compiled_manifest.bundle.path).with_context(|| {
            format!(
                "reading compiled profile bundle {}; if the dataset was re-imported with a newer format, run `netweevil profile compile` again",
                compiled_manifest.bundle.path
            )
        })?;
    Ok((topology, acceleration, compiled_manifest, compiled_bundle))
}

fn load_edge_names(paths: &WorkspacePaths, dataset_id: &str) -> Result<Option<Vec<String>>> {
    Ok(Some(load_edge_name_bundle(paths, dataset_id)?.names))
}

/// Street names and guidance tags of the dataset's edges.
pub(crate) fn load_edge_name_bundle(
    paths: &WorkspacePaths,
    dataset_id: &str,
) -> Result<EdgeNameBundle> {
    let dataset_manifest = read_dataset_manifest(paths, dataset_id)
        .with_context(|| format!("reading dataset manifest for '{dataset_id}'"))?;
    if let Some(bundle_ref) = dataset_manifest.edge_name_bundle.as_ref() {
        return read_edge_name_bundle(&bundle_ref.path)
            .with_context(|| format!("reading edge-name bundle {}", bundle_ref.path));
    }
    anyhow::bail!(
        "dataset '{}' is missing the edge-name bundle required by the current format; remove the old cached dataset and re-import it",
        dataset_id
    )
}

fn engine_description_from(prepared: &PreparedRoutingEngine) -> EngineDescription {
    let effective = prepared.effective_engine_description(netweevil_query::EngineMode::Auto);
    let (route_summary, batch_summary) = match effective.route_engine {
        "cch_with_restriction_sequence_validation" => (
            "Customizable contraction hierarchy query over the compiled directed edge graph with edge-phantom snapping; candidate paths are validated against multi-edge turn-restriction sequences with an exact automaton fallback.",
            "Customizable contraction hierarchy queries reuse endpoint search spaces and duplicate snapped solves; invalid multi-edge turn sequences resume an exact Dijkstra frontier for the current origin.",
        ),
        "accelerated_pairwise_turns" => (
            "Customizable contraction hierarchy query over the compiled directed edge graph with edge-phantom snapping for endpoints and pairwise turn prohibitions.",
            "Customizable contraction hierarchy queries with per-batch snap reuse and duplicate snapped-pair solve reuse for OD and matrix execution.",
        ),
        "dijkstra_exact_multi_edge_turns" => (
            "Exact forward Dijkstra shortest-path search over the compiled directed edge graph with prepared edge spatial indexing for snapping and multi-edge turn-restriction sequences.",
            "Exact forward Dijkstra shortest-path searches over the compiled directed edge graph with prepared edge spatial indexing for snapping and multi-edge turn-restriction sequences, with per-batch snap reuse and duplicate snapped-pair solve reuse for OD and matrix execution.",
        ),
        _ => (
            "Exact bidirectional shortest-path search over the compiled directed edge graph with edge-phantom snapping for endpoints and pairwise turn prohibitions.",
            "Exact bidirectional shortest-path searches over the compiled directed edge graph with edge-phantom snapping for endpoints and pairwise turn prohibitions, with per-batch snap reuse and duplicate snapped-pair solve reuse for OD and matrix execution.",
        ),
    };
    EngineDescription {
        route_engine: effective.route_engine,
        route_summary,
        batch_engine: effective.batch_engine,
        batch_summary,
        acceleration: effective.acceleration,
    }
}

fn engine_description_for_route(
    prepared: &PreparedRoutingEngine,
    request: &netweevil_query::RouteRequest,
) -> EngineDescription {
    let mut description = engine_description_from(prepared);
    if !request.temporal.constraints.is_empty() || request.temporal.pareto.is_some() {
        description.route_engine = "component_nondominated_label_setting";
        description.route_summary = "Exact nondominated label-setting over generalized cost and named component dimensions, with hard component budgets and a per-state label guard.";
        description.acceleration = "spatial_index+edge_phantoms+turn_automaton";
    } else if request.temporal.is_temporal() {
        description.route_engine = "time_dependent_nondominated_label_setting";
        description.route_summary = "Exact time-dependent nondominated label-setting evaluates edge rules, scenario overrides, and temporal overlays at edge entry time.";
        description.acceleration = "spatial_index+edge_phantoms+turn_automaton";
    }
    description
}

fn engine_description_for_temporal_options(
    prepared: &PreparedRoutingEngine,
    temporal: &netweevil_query::TemporalRequestOptions,
) -> EngineDescription {
    let mut description = engine_description_from(prepared);
    if !temporal.constraints.is_empty() || temporal.pareto.is_some() {
        description.route_engine = "component_nondominated_label_setting";
        description.route_summary = "Exact nondominated label-setting over generalized cost and named component dimensions, with hard component budgets and a per-state label guard.";
        description.batch_engine = "component_nondominated_pairwise_label_setting";
        description.batch_summary = "Exact pairwise nondominated label-setting over generalized cost, temporal state, and named component dimensions; label guards fail rather than approximate.";
        description.acceleration = "spatial_index+edge_phantoms+turn_automaton";
    } else if temporal.is_temporal() {
        description.route_engine = "time_dependent_nondominated_label_setting";
        description.route_summary = "Exact time-dependent nondominated label-setting evaluates edge rules, scenario overrides, and temporal overlays at edge entry time.";
        description.batch_engine = "time_dependent_exact_pairwise_label_setting";
        description.batch_summary = "Exact time-dependent pairwise label-setting evaluates edge-entry rules, scenario overrides, waiting, and overlays independently for each requested pair.";
        description.acceleration = "spatial_index+edge_phantoms+turn_automaton";
    }
    description
}

fn engine_description_for_route_batch(
    prepared: &PreparedRoutingEngine,
    requests: &netweevil_query::RouteBatchDocument,
) -> EngineDescription {
    let has_component_search = requests.requests.iter().any(|entry| {
        !entry.request.temporal.constraints.is_empty() || entry.request.temporal.pareto.is_some()
    });
    let has_temporal_search = requests
        .requests
        .iter()
        .any(|entry| entry.request.temporal.is_temporal());
    let has_static_search = requests
        .requests
        .iter()
        .any(|entry| !entry.request.temporal.is_temporal());
    let representative = requests.requests.iter().find(|entry| {
        if has_component_search {
            !entry.request.temporal.constraints.is_empty()
                || entry.request.temporal.pareto.is_some()
        } else {
            entry.request.temporal.is_temporal()
        }
    });
    let mut description = representative.map_or_else(
        || engine_description_from(prepared),
        |entry| engine_description_for_route(prepared, &entry.request),
    );
    if has_static_search && has_temporal_search {
        description.route_engine = "mixed_static_and_exact_temporal_dispatch";
        description.route_summary = "Each route is dispatched by its effective request: static routes use the prepared accelerated engine, while temporal/component routes use exact label-setting with edge-entry evaluation.";
        description.acceleration = "mixed_cch_static+exact_temporal";
    }
    description
}

fn is_csv(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("csv"))
}

/// Whether the result file makes a matrix or OD request return route
/// geometry that it did not ask for. A CSV file written under a memory
/// budget does not: a route line per row would be most of a large file, so
/// its geometry column holds the straight line between the points unless
/// the request sets `returns.geometry`.
fn output_forces_geometry(
    out: Option<&Path>,
    budget: Option<netweevil_query::MemoryBudget>,
) -> bool {
    out.is_some_and(|path| output_needs_geometry(path) && !(budget.is_some() && is_csv(path)))
}

/// The file that a matrix or OD batch under a memory budget writes block by
/// block: a CSV file, unless the request has a cost model, whose money is
/// added to a finished result. Says on stderr what the budget means for the
/// chosen file.
fn block_wise_csv(
    out: Option<&Path>,
    budget: Option<netweevil_query::MemoryBudget>,
    cost_model: bool,
) -> Option<&Path> {
    let budget = budget?;
    match out {
        Some(path) if is_csv(path) && !cost_model => {
            eprintln!(
                "note: memory budget {budget}: the rows are written block by block, in block order. They have route geometry only if the request sets returns.geometry."
            );
            Some(path)
        }
        Some(path) if is_csv(path) => {
            eprintln!(
                "note: memory budget {budget}: a request with a cost model builds its result in one piece, which the budget does not count."
            );
            None
        }
        _ => {
            eprintln!(
                "note: memory budget {budget}: this result format is built in one piece, which the budget does not count. Write a .csv file to have the rows written block by block."
            );
            None
        }
    }
}

/// Says on stderr that an accessibility or service-area run with a memory
/// budget still builds its result in one piece. These analyses have no
/// result format that is written block by block.
fn note_one_piece_result(budget: Option<netweevil_query::MemoryBudget>) {
    if let Some(budget) = budget {
        eprintln!(
            "note: memory budget {budget}: the origins are worked through a few at a time. The result is built in one piece, which the budget does not count."
        );
    }
}

fn output_needs_geometry(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| {
            ext.eq_ignore_ascii_case("csv")
                || ext.eq_ignore_ascii_case("geojson")
                || ext.eq_ignore_ascii_case("gpkg")
                || ext.eq_ignore_ascii_case("geopackage")
                || ext.eq_ignore_ascii_case("geoparquet")
                || ext.eq_ignore_ascii_case("gpq")
        })
        .unwrap_or(false)
}

fn write_accessibility_result(path: &Path, result: &AccessibilityResult) -> Result<()> {
    match path.extension().and_then(|ext| ext.to_str()) {
        Some(ext) if ext.eq_ignore_ascii_case("json") => write_json(path, result),
        Some(ext) if ext.eq_ignore_ascii_case("csv") => write_accessibility_csv(path, result),
        other => anyhow::bail!(
            "accessibility output extension {:?} is unsupported; use .json or .csv",
            other
        ),
    }
}

fn write_accessibility_csv(path: &Path, result: &AccessibilityResult) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("creating {}", parent.display()))?;
    }
    let threshold_keys = result
        .thresholds_s
        .iter()
        .map(|threshold| accessibility_threshold_key(*threshold))
        .collect::<Vec<_>>();
    let mut output = String::new();
    let mut header = vec![
        "origin_id".to_string(),
        "category_id".to_string(),
        "status".to_string(),
        "outcome".to_string(),
        "fallback_used".to_string(),
        "origin_component_id".to_string(),
        "origin_hop_distance_m".to_string(),
        "origin_snap_distance_m".to_string(),
        "destination_count".to_string(),
        "snapped_destination_count".to_string(),
        "nearest_destination_id".to_string(),
        "nearest_travel_time_s".to_string(),
        "nearest_destination_snap_distance_m".to_string(),
    ];
    header.extend(
        threshold_keys
            .iter()
            .map(|threshold| format!("count_within_{threshold}s")),
    );
    header.push("error".to_string());
    push_csv_line(&mut output, &header);

    for row in &result.rows {
        let mut values = vec![
            row.origin_id.clone(),
            row.category_id.clone(),
            batch_status_name(row.status).to_string(),
            outcome_name(row.outcome).to_string(),
            row.fallback_used.to_string(),
            optional_csv(row.origin_component_id),
            optional_csv(row.origin_hop_distance_m),
            optional_csv(row.origin_snap_distance_m),
            row.destination_count.to_string(),
            row.snapped_destination_count.to_string(),
            row.nearest_destination_id.clone().unwrap_or_default(),
            optional_csv(row.nearest_travel_time_s),
            optional_csv(row.nearest_destination_snap_distance_m),
        ];
        values.extend(threshold_keys.iter().map(|threshold| {
            row.counts_within_threshold_s
                .get(threshold)
                .copied()
                .unwrap_or_default()
                .to_string()
        }));
        values.push(row.error.clone().unwrap_or_default());
        push_csv_line(&mut output, &values);
    }
    fs::write(path, output).with_context(|| format!("writing {}", path.display()))
}

fn accessibility_threshold_key(threshold_s: f64) -> String {
    if (threshold_s.fract()).abs() <= f64::EPSILON {
        format!("{threshold_s:.0}")
    } else {
        threshold_s.to_string()
    }
}

fn batch_status_name(status: netweevil_query::BatchItemStatus) -> &'static str {
    match status {
        netweevil_query::BatchItemStatus::Succeeded => "succeeded",
        netweevil_query::BatchItemStatus::Ignored => "ignored",
        netweevil_query::BatchItemStatus::Failed => "failed",
    }
}

fn outcome_name(outcome: netweevil_query::AnalysisOutcome) -> &'static str {
    match outcome {
        netweevil_query::AnalysisOutcome::Legal => "legal",
        netweevil_query::AnalysisOutcome::Degraded => "degraded",
        netweevil_query::AnalysisOutcome::Partial => "partial",
        netweevil_query::AnalysisOutcome::Unreachable => "unreachable",
    }
}

fn optional_csv<T: ToString>(value: Option<T>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

fn push_csv_line(output: &mut String, values: &[String]) {
    output.push_str(
        &values
            .iter()
            .map(|value| csv_escape(value))
            .collect::<Vec<_>>()
            .join(","),
    );
    output.push('\n');
}

fn csv_escape(value: &str) -> String {
    if value.contains(',') || value.contains('"') || value.contains('\n') || value.contains('\r') {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

mod barebones;
mod location_allocation;
mod point_file;
mod resilience;
pub(crate) use location_allocation::analyze_location_allocation;
pub(crate) use point_file::GIS_READERS as GIS_POINT_FILE_READERS;
pub(crate) use resilience::{analyze_bottlenecks, analyze_resilient_route, analyze_structures};
mod vrp;
pub(crate) use vrp::{analyze_vrp, read_fleet};

#[cfg(test)]
mod tests;
