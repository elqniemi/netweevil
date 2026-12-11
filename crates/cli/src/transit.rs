use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use netweevil_api::transit_clip::TransitClipRequest;
use netweevil_core::{CompiledProfileBundle, TopologyBundle, TravelMode};
use netweevil_persist::{
    WorkspacePaths, read_acceleration_bundle, read_compiled_profile_bundle,
    read_compiled_profile_manifests, read_dataset_manifest, read_topology_bundle, write_json,
};
use netweevil_profile::{ProfileDocument, ReturnConfig, ReturnGeometry, load_profile};
use netweevil_query::{
    LabeledPoint, PreparedRoutingEngine, RouteRequest, SnapOptions, SnappedPoint,
};
use netweevil_transit::{
    GtfsClipOptions, GtfsClipReport, GtfsTripPolicy, StreetTimeEstimator, TransitFareModel,
    TransitFareObjective, TransitFareSource, TransitFeedManifest, TransitImportOptions,
    TransitRouteRequest, TransitStop, TransitStopBindingTarget, TransitStreetPath,
    TransitTimetableLayout, TransitTransferBuildOptions, TransitTransferTableManifest,
    apply_transit_stop_bindings, build_packed_transit_transfer_table, clip_gtfs, import_gtfs,
    import_gtfs_clipped, load_transit_stop_bindings, read_packed_transit_transfer_table,
    read_transit_bundle, transit_import_summary, write_packed_transit_transfer_table,
    write_transit_bundle,
};
use netweevil_transit_patterns::{
    PatternImportOptions, PatternTimetable, TransitFeedRouter, import_gtfs_patterns,
    remove_other_layout_bundle,
};

pub(crate) mod catalog;
mod fetch;

use catalog::{OfflineArgs, TransitCatalogCommand};
pub(crate) use fetch::{TransitFetchArgs, transit_fetch};

#[derive(Subcommand, Debug)]
pub(crate) enum TransitCommand {
    /// Find public transit feeds in the feed catalogue.
    Catalog {
        #[command(subcommand)]
        command: TransitCatalogCommand,
    },
    /// Download feeds of the catalogue, and import them.
    ///
    /// The zip files stay in `datasets/`. The command shows the licence of
    /// each feed first. Keys come from environment variables or from a
    /// credentials file; `transit catalog show` names the variable.
    Fetch(Box<TransitFetchArgs>),
    /// Import a GTFS feed for a window of service days.
    ///
    /// The region and filter options keep a part of the feed: a national
    /// feed for a street dataset of one province, for example.
    Import(TransitImportArgs),
    /// Write a part of a GTFS feed to a new GTFS zip file.
    ///
    /// The region, the service window and the agency, route type and route
    /// filters work together. The output is a GTFS feed whose tables refer
    /// only to rows that it has.
    Clip(TransitClipCommandArgs),
    /// Bind transit stops to exact network nodes or edges.
    Bindings {
        #[command(subcommand)]
        command: TransitBindingsCommand,
    },
    /// Build stop-to-stop transfer tables over the street network.
    Transfers {
        #[command(subcommand)]
        command: TransitTransfersCommand,
    },
    /// List the imported transit feeds.
    List,
    /// Name sets of feeds, to use in place of a list of feed ids.
    FeedSet {
        #[command(subcommand)]
        command: crate::transit_network::FeedSetCommand,
    },
    /// Change timetables with small documents, without a new import.
    Edit {
        #[command(subcommand)]
        command: crate::transit_edits::EditCommand,
    },
    /// Inspect, route and correct the transfers between stops of different
    /// feeds.
    Links {
        #[command(subcommand)]
        command: crate::transit_network::LinksCommand,
    },
    /// Set the GTFS Realtime addresses of the feeds.
    Realtime {
        #[command(subcommand)]
        command: crate::transit_network::RealtimeCommand,
    },
}

/// Fare flags of the transit route commands. They add to, and override, the
/// `fares` object of each request.
#[derive(Args, Debug, Default)]
pub(crate) struct TransitFareArgs {
    /// Report the fare of every journey, from this source.
    #[arg(long, value_enum, value_name = "SOURCE")]
    fares: Option<FareSourceArg>,
    /// Fare model (JSON) to price journeys with instead of the feed's fares.
    #[arg(long, value_name = "FILE")]
    fare_model: Option<PathBuf>,
    /// Search for journeys by cost as well as arrival time.
    #[arg(long, value_enum, value_name = "OBJECTIVE")]
    fare_objective: Option<FareObjectiveArg>,
    /// Money per hour of travel time, for `generalized-cost` and for the
    /// balanced journey of a Pareto set.
    #[arg(long, value_name = "AMOUNT")]
    value_of_time: Option<f64>,
    /// Highest cost a journey may have (fare plus street costs).
    #[arg(long, value_name = "AMOUNT")]
    max_cost: Option<f64>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum FareSourceArg {
    /// The fare model when given, else GTFS Fares V2, else Fares V1.
    Auto,
    /// `fare_attributes.txt` and `fare_rules.txt`.
    GtfsV1,
    /// `fare_products.txt`, `fare_leg_rules.txt` and `fare_transfer_rules.txt`.
    GtfsV2,
    /// The fare model of `--fare-model` or of the request.
    Custom,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum FareObjectiveArg {
    /// Every journey no other beats on arrival, cost and transfers.
    Pareto,
    /// Earliest arrival, then lowest cost; inside `--max-cost` when given.
    Fastest,
    /// Lowest cost, then earliest arrival.
    Cheapest,
    /// Lowest cost plus `--value-of-time` times the travel time.
    GeneralizedCost,
}

impl TransitFareArgs {
    pub(crate) fn apply(&self, request: &mut TransitRouteRequest) -> Result<()> {
        let optimize = self.fare_objective.is_some()
            || self.value_of_time.is_some()
            || self.max_cost.is_some();
        if self.fares.is_none() && self.fare_model.is_none() && !optimize {
            return Ok(());
        }
        let fares = request.fares.get_or_insert_default();
        if let Some(source) = self.fares {
            fares.source = match source {
                FareSourceArg::Auto => TransitFareSource::Auto,
                FareSourceArg::GtfsV1 => TransitFareSource::GtfsV1,
                FareSourceArg::GtfsV2 => TransitFareSource::GtfsV2,
                FareSourceArg::Custom => TransitFareSource::Custom,
            };
        }
        if let Some(path) = self.fare_model.as_deref() {
            let raw = fs::read_to_string(path)
                .with_context(|| format!("reading fare model {}", path.display()))?;
            let model: TransitFareModel = serde_json::from_str(&raw)
                .with_context(|| format!("parsing fare model {}", path.display()))?;
            fares.model = Some(model);
        }
        if optimize {
            let optimize = fares.optimize.get_or_insert_default();
            if let Some(objective) = self.fare_objective {
                optimize.objective = match objective {
                    FareObjectiveArg::Pareto => TransitFareObjective::Pareto,
                    FareObjectiveArg::Fastest => TransitFareObjective::Fastest,
                    FareObjectiveArg::Cheapest => TransitFareObjective::Cheapest,
                    FareObjectiveArg::GeneralizedCost => TransitFareObjective::GeneralizedCost,
                };
            }
            if self.value_of_time.is_some() {
                optimize.value_of_time = self.value_of_time;
            }
            if self.max_cost.is_some() {
                optimize.max_cost = self.max_cost;
            }
        }
        Ok(())
    }
}

#[derive(Subcommand, Debug)]
pub(crate) enum TransitBindingsCommand {
    /// Apply a stop binding table to an imported feed.
    ///
    /// The table replaces all current bindings of the feed.
    Apply(TransitBindingsApplyArgs),
}

#[derive(Subcommand, Debug)]
pub(crate) enum TransitTransfersCommand {
    /// Route transfers between nearby stops with a foot profile.
    ///
    /// The command registers the transfer table on the feed.
    Build(TransitTransfersBuildArgs),
}

#[derive(Args, Debug)]
pub(crate) struct TransitImportArgs {
    /// GTFS zip archive or directory of GTFS text files.
    source: PathBuf,
    /// Id of the new transit feed.
    #[arg(long)]
    name: String,
    /// How to store the timetable. `patterns` is for very large feeds.
    #[arg(long, value_enum, value_name = "LAYOUT", default_value_t = TimetableArg::Connections)]
    timetable: TimetableArg,
    /// First service date to import (YYYY-MM-DD). Optional with
    /// `--timetable patterns` [default: the first date of the calendar].
    #[arg(long, required_unless_present = "timetable")]
    service_start: Option<String>,
    /// Number of service days to import from the first date [default: 7, or
    /// the rest of the calendar with `--timetable patterns`].
    #[arg(long)]
    service_days: Option<u32>,
    /// Optional JSON/CSV stop binding table applied before the bundle is
    /// written. The same operation is available later through
    /// `transit bindings apply`.
    #[arg(long)]
    stop_bindings: Option<PathBuf>,
    /// Keep the trip and stop details that live data needs, and that improve
    /// the links to the stops of other feeds.
    #[arg(long)]
    realtime: bool,
    #[command(flatten)]
    clip: TransitClipArgs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum TimetableArg {
    /// One record per ride and service date, held in memory. Supports every
    /// feature.
    Connections,
    /// Trip patterns with each time stored once for the whole calendar, read
    /// from the file. Without fares, alternatives and the GTFS editor.
    Patterns,
}

/// Region and filters of `transit import` and `transit clip`.
#[derive(Args, Debug, Default)]
#[command(next_help_heading = "Region and filters")]
pub(crate) struct TransitClipArgs {
    /// Keep the trips that call in the area of this imported street dataset.
    #[arg(long, value_name = "DATASET", conflicts_with_all = ["bbox", "polygon"])]
    clip_dataset: Option<String>,
    /// With `--clip-dataset`: use only the part of the dataset in this
    /// country or state. An ISO code (`NL`, `NL-GR`) or a name.
    #[arg(long, value_name = "AREA", requires = "clip_dataset")]
    clip_admin_area: Option<String>,
    /// Keep the trips that call in this box: `west,south,east,north`.
    #[arg(long, value_name = "W,S,E,N", value_parser = parse_clip_bbox, allow_hyphen_values = true, conflicts_with = "polygon")]
    bbox: Option<[f64; 4]>,
    /// Keep the trips that call in the polygons of this GeoJSON file.
    #[arg(long, value_name = "FILE")]
    polygon: Option<PathBuf>,
    /// Margin around the region in metres [default: 2000].
    #[arg(long, value_name = "METRES")]
    buffer_m: Option<f64>,
    /// Which stop times of a trip in the region stay [default: touching].
    #[arg(long, value_enum, value_name = "POLICY")]
    trips: Option<TripPolicyArg>,
    /// With `--trips touching`: calls kept outside the region on each side
    /// of a trip [default: 1].
    #[arg(long, value_name = "COUNT")]
    outside_stops: Option<u32>,
    /// Keep only this `agency_id`. Repeat the flag for more agencies.
    #[arg(long = "agency", value_name = "AGENCY_ID")]
    agencies: Vec<String>,
    /// Keep only this GTFS `route_type` (0 tram, 1 metro, 2 rail, 3 bus, 4
    /// ferry). Repeat the flag for more types.
    #[arg(long = "route-type", value_name = "TYPE")]
    route_types: Vec<u32>,
    /// Keep only this `route_id`. Repeat the flag for more routes.
    #[arg(long = "route", value_name = "ROUTE_ID")]
    routes: Vec<String>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum TripPolicyArg {
    /// From the first call in the region to the last, with the calls outside
    /// the region between them and `--outside-stops` calls on each side.
    Touching,
    /// Only the calls in the region.
    Inside,
    /// All calls of a trip that calls in the region.
    Whole,
}

fn parse_clip_bbox(value: &str) -> Result<[f64; 4], String> {
    let numbers = value
        .split(',')
        .map(|part| part.trim().parse::<f64>())
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| format!("'{value}' is not west,south,east,north"))?;
    let bbox: [f64; 4] = numbers
        .try_into()
        .map_err(|_| format!("'{value}' is not west,south,east,north"))?;
    if bbox[0] >= bbox[2] || bbox[1] >= bbox[3] {
        return Err(format!("'{value}' is not west,south,east,north"));
    }
    Ok(bbox)
}

impl TransitClipArgs {
    fn request(&self) -> Result<TransitClipRequest> {
        let polygon = match self.polygon.as_deref() {
            Some(path) => {
                let raw = fs::read_to_string(path)
                    .with_context(|| format!("reading polygon file {}", path.display()))?;
                Some(
                    serde_json::from_str(&raw)
                        .with_context(|| format!("parsing GeoJSON {}", path.display()))?,
                )
            }
            None => None,
        };
        Ok(TransitClipRequest {
            dataset: self.clip_dataset.clone(),
            admin_area: self.clip_admin_area.clone(),
            bbox: self.bbox,
            polygon,
            buffer_m: self.buffer_m,
            trips: self.trips.map(|policy| match policy {
                TripPolicyArg::Touching => GtfsTripPolicy::Touching,
                TripPolicyArg::Inside => GtfsTripPolicy::Inside,
                TripPolicyArg::Whole => GtfsTripPolicy::Whole,
            }),
            outside_stops: self.outside_stops,
            agencies: self.agencies.clone(),
            route_types: self.route_types.clone(),
            routes: self.routes.clone(),
        })
    }

    /// `None` when no region or filter flag was given.
    fn options(&self, paths: &WorkspacePaths) -> Result<Option<GtfsClipOptions>> {
        let request = self.request()?;
        if request.is_empty() {
            return Ok(None);
        }
        request.resolve(paths, None).map(Some)
    }
}

#[derive(Args, Debug)]
pub(crate) struct TransitClipCommandArgs {
    /// GTFS zip archive or directory of GTFS text files.
    source: PathBuf,
    /// GTFS zip file to write.
    #[arg(long, value_name = "FILE")]
    out: PathBuf,
    /// First service date to keep (YYYY-MM-DD). Without it, all dates stay.
    #[arg(long)]
    service_start: Option<String>,
    /// Number of service days to keep from the first date [default: 7].
    #[arg(long, requires = "service_start")]
    service_days: Option<u32>,
    /// Print the report as JSON.
    #[arg(long)]
    json: bool,
    #[command(flatten)]
    clip: TransitClipArgs,
}

fn print_clip_report(report: &GtfsClipReport) {
    println!("{:<28}{:>12}{:>12}", "file", "rows", "kept");
    for table in &report.tables {
        println!("{:<28}{:>12}{:>12}", table.file, table.rows, table.kept);
    }
    if report.buffer_m.is_some() {
        println!(
            "{} stops in the region; {} trips and {} shapes shortened",
            report.stops_in_region, report.trips_shortened, report.shapes_shortened
        );
    }
    for note in &report.notes {
        println!("note: {note}");
    }
}

pub(crate) fn transit_clip(paths: &WorkspacePaths, args: TransitClipCommandArgs) -> Result<()> {
    let mut options = args.clip.options(paths)?.unwrap_or_default();
    options.service_start_date = args.service_start.clone();
    options.service_days = args.service_days;
    if options.region.is_none()
        && options.service_start_date.is_none()
        && options.agencies.is_empty()
        && options.route_types.is_empty()
        && options.routes.is_empty()
    {
        bail!(
            "give a region (--clip-dataset, --bbox or --polygon), a service window (--service-start) or a filter (--agency, --route-type, --route)"
        );
    }
    let started = std::time::Instant::now();
    let report = clip_gtfs(&args.source, &args.out, &options)
        .with_context(|| format!("filtering GTFS feed {}", args.source.display()))?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_clip_report(&report);
        println!(
            "filtered GTFS feed written to {} in {:.1}s",
            args.out.display(),
            started.elapsed().as_secs_f64()
        );
    }
    Ok(())
}

#[derive(Args, Debug)]
pub(crate) struct TransitBindingsApplyArgs {
    /// Imported transit feed identifier, or `catalog:<region>/<name>`.
    #[arg(long)]
    feed: String,
    #[command(flatten)]
    offline: OfflineArgs,
    /// JSON or CSV binding table.
    bindings: PathBuf,
}

#[derive(Args, Debug)]
pub(crate) struct TransitTransfersBuildArgs {
    /// Imported transit feed identifier, or `catalog:<region>/<name>`.
    #[arg(long)]
    feed: String,
    #[command(flatten)]
    offline: OfflineArgs,
    /// Street/indoor dataset containing the bound stops.
    #[arg(long)]
    dataset: String,
    /// Compiled foot profile used to route station transfers.
    #[arg(long)]
    profile: PathBuf,
    /// Maximum straight-line stop separation considered for transfer routing.
    #[arg(long, default_value_t = 500.0)]
    max_transfer_distance_m: f64,
    /// Maximum nearest candidate stops routed from each stop.
    #[arg(long, default_value_t = 32)]
    max_candidates_per_stop: usize,
    /// Optional output path. `.json` produces readable JSON; other extensions
    /// use the packed binary layout. The generated table is registered on the feed.
    #[arg(long)]
    out: Option<PathBuf>,
}

/// `transit import --timetable patterns`.
fn transit_import_patterns(paths: &WorkspacePaths, args: &TransitImportArgs) -> Result<()> {
    if args.realtime {
        bail!("--realtime needs --timetable connections; patterns have no live data");
    }
    let bundle_path = paths
        .transit_bundles_dir
        .join(TransitTimetableLayout::Patterns.bundle_file_name(&args.name));
    let options = PatternImportOptions {
        name: args.name.clone(),
        source_label: args.source.display().to_string(),
        service_start_date: args.service_start.clone(),
        service_days: args.service_days,
        clip: args.clip.options(paths)?,
    };
    let (mut timetable, clip_report) =
        import_gtfs_patterns(&args.source, &bundle_path, &options)
            .with_context(|| format!("importing GTFS feed {}", args.source.display()))?;
    if let Some(report) = &clip_report {
        print_clip_report(report);
    }
    let binding_summary = args
        .stop_bindings
        .as_deref()
        .map(|path| timetable.apply_stop_bindings(&load_transit_stop_bindings(path)?))
        .transpose()?;
    let summary = timetable.summary();
    let mut manifest = summary.manifest(
        &args.name,
        &args.source.display().to_string(),
        netweevil_persist::manifest::now_rfc3339()?,
        &bundle_path,
    );
    manifest.stop_binding_source_path = args
        .stop_bindings
        .as_ref()
        .map(|path| path.display().to_string());
    timetable.write(&bundle_path)?;
    write_transit_manifest(paths, &manifest)?;
    remove_other_layout_bundle(&manifest);
    println!(
        "imported transit feed '{}' with {} stops, {} routes, {} trips in {} patterns, for {} service days from {}",
        manifest.feed_id,
        manifest.stop_count,
        manifest.route_count,
        manifest.trip_count,
        summary.pattern_count,
        manifest.service_days,
        manifest.service_start_date,
    );
    println!("imported {} transfer rules", summary.transfer_rule_count);
    for diagnostic in &summary.diagnostics {
        println!("transit import note: {diagnostic}");
    }
    println!("pattern timetable written to {}", bundle_path.display());
    if let Some(summary) = binding_summary {
        println!(
            "applied {} stop bindings ({} stops remain unbound)",
            summary.bound_stop_count, summary.unbound_stop_count
        );
    }
    Ok(())
}

pub(crate) fn transit_import(paths: &WorkspacePaths, args: TransitImportArgs) -> Result<()> {
    if args.timetable == TimetableArg::Patterns {
        return transit_import_patterns(paths, &args);
    }
    let service_start = args
        .service_start
        .context("--service-start is required with --timetable connections")?;
    let service_days = args.service_days.unwrap_or(7);
    let options = TransitImportOptions {
        name: args.name.clone(),
        source_label: args.source.display().to_string(),
        service_start_date: service_start.clone(),
        service_days,
        realtime_details: args.realtime,
    };
    let (mut bundle, clip_report) = match args.clip.options(paths)? {
        Some(clip) => {
            let (bundle, report) = import_gtfs_clipped(&args.source, options, &clip)
                .with_context(|| format!("importing GTFS feed {}", args.source.display()))?;
            (bundle, Some(report))
        }
        None => (
            import_gtfs(&args.source, options)
                .with_context(|| format!("importing GTFS feed {}", args.source.display()))?,
            None,
        ),
    };
    if let Some(report) = &clip_report {
        print_clip_report(report);
    }
    let binding_summary = if let Some(path) = args.stop_bindings.as_deref() {
        let table = load_transit_stop_bindings(path)?;
        Some(apply_transit_stop_bindings(&mut bundle, &table)?)
    } else {
        None
    };
    let summary = transit_import_summary(&bundle);
    let bundle_path = paths
        .transit_bundles_dir
        .join(TransitTimetableLayout::Connections.bundle_file_name(&args.name));
    write_transit_bundle(&bundle_path, &bundle)?;
    let manifest = TransitFeedManifest {
        feed_id: args.name.clone(),
        label: format!("GTFS transit feed {}", args.name),
        source_path: args.source.display().to_string(),
        imported_at: netweevil_persist::manifest::now_rfc3339()?,
        service_start_date: service_start,
        service_days,
        agency_timezone: summary.agency_timezone.clone(),
        time_origin_unix_s: summary.time_origin_unix_s,
        stop_count: summary.stop_count as u64,
        route_count: summary.route_count as u64,
        trip_count: summary.trip_count as u64,
        connection_count: summary.connection_count as u64,
        timetable: TransitTimetableLayout::Connections,
        bundle_path: bundle_path.display().to_string(),
        stop_binding_source_path: args
            .stop_bindings
            .as_ref()
            .map(|path| path.display().to_string()),
        bound_stop_count: binding_summary
            .as_ref()
            .map_or(0, |summary| summary.bound_stop_count as u64),
        transfer_tables: Vec::new(),
        origin: None,
    };
    let manifest_path = paths
        .transit_feeds_dir
        .join(format!("{}.json", manifest.feed_id));
    write_json(&manifest_path, &manifest)?;
    remove_other_layout_bundle(&manifest);
    println!(
        "imported transit feed '{}' with {} stops, {} routes, {} trips, {} scheduled connections",
        manifest.feed_id,
        manifest.stop_count,
        manifest.route_count,
        manifest.trip_count,
        manifest.connection_count
    );
    println!("imported {} transfer rules", summary.transfer_rule_count);
    for diagnostic in &summary.diagnostics {
        println!("transit import note: {diagnostic}");
    }
    println!("transit bundle written to {}", bundle_path.display());
    if let Some(summary) = binding_summary {
        println!(
            "applied {} stop bindings ({} stops remain unbound)",
            summary.bound_stop_count, summary.unbound_stop_count
        );
    }
    println!(
        "transit feed manifest written to {}",
        manifest_path.display()
    );
    Ok(())
}

pub(crate) fn transit_apply_bindings(
    paths: &WorkspacePaths,
    args: TransitBindingsApplyArgs,
) -> Result<()> {
    let feed = args.offline.resolve_stored(paths, &args.feed)?;
    let mut manifest = read_transit_manifest(paths, &feed)?;
    let table = load_transit_stop_bindings(&args.bindings)?;
    let bundle_path = paths
        .transit_bundles_dir
        .join(manifest.timetable.bundle_file_name(&manifest.feed_id));
    let summary = match manifest.timetable {
        TransitTimetableLayout::Connections => {
            let mut bundle = read_transit_bundle(&manifest.bundle_path)
                .with_context(|| format!("reading transit bundle {}", manifest.bundle_path))?;
            let summary = apply_transit_stop_bindings(&mut bundle, &table)?;
            write_transit_bundle(&bundle_path, &bundle)?;
            summary
        }
        TransitTimetableLayout::Patterns => {
            let mut timetable = PatternTimetable::open(&manifest.bundle_path)?;
            let summary = timetable.apply_stop_bindings(&table)?;
            timetable.write(&bundle_path)?;
            summary
        }
    };

    let invalidated_transfer_count = manifest.transfer_tables.len();
    manifest.bundle_path = bundle_path.display().to_string();
    manifest.stop_binding_source_path = Some(args.bindings.display().to_string());
    manifest.bound_stop_count = summary.bound_stop_count as u64;
    manifest.transfer_tables.clear();
    write_transit_manifest(paths, &manifest)?;

    println!(
        "applied {} stop bindings to feed '{}' ({} stops remain unbound)",
        summary.bound_stop_count, manifest.feed_id, summary.unbound_stop_count
    );
    println!(
        "updated transit bundle written to {}",
        bundle_path.display()
    );
    if invalidated_transfer_count > 0 {
        println!(
            "removed {} stale transfer-table registration(s); rebuild them against the new bindings",
            invalidated_transfer_count
        );
    }
    Ok(())
}

pub(crate) fn transit_build_transfers(
    paths: &WorkspacePaths,
    args: TransitTransfersBuildArgs,
) -> Result<()> {
    let feed = args.offline.resolve_stored(paths, &args.feed)?;
    let mut manifest = read_transit_manifest(paths, &feed)?;
    let bundle = match manifest.timetable {
        TransitTimetableLayout::Connections => read_transit_bundle(&manifest.bundle_path)
            .with_context(|| format!("reading transit bundle {}", manifest.bundle_path))?,
        TransitTimetableLayout::Patterns => {
            PatternTimetable::open(&manifest.bundle_path)?.stops_bundle()
        }
    };
    let profile = load_transfer_profile(&args.profile)?;
    let engine = load_transfer_routing_engine(paths, &args.dataset, &profile)?;
    let estimator = BoundStopTransferEstimator::new(Arc::new(engine), &bundle.stops)?;
    let started = std::time::Instant::now();
    let table = build_packed_transit_transfer_table(
        &bundle,
        &TransitTransferBuildOptions {
            dataset_id: args.dataset.clone(),
            profile_id: profile.profile.id.clone(),
            max_transfer_distance_m: args.max_transfer_distance_m,
            max_candidates_per_stop: args.max_candidates_per_stop,
        },
        &estimator,
    )?;
    let output_path = args.out.unwrap_or_else(|| {
        paths.transit_bundles_dir.join(format!(
            "transfers-{}-{}-{}.bin",
            manifest.feed_id, args.dataset, table.profile_id
        ))
    });
    let build_elapsed = started.elapsed();
    write_packed_transit_transfer_table(&output_path, &table)?;

    // Runtime selection is profile-keyed, so a feed may register only one
    // dataset-specific table for a given profile at a time.
    manifest
        .transfer_tables
        .retain(|entry| entry.profile_id != table.profile_id);
    manifest.transfer_tables.push(TransitTransferTableManifest {
        profile_id: table.profile_id.clone(),
        profile: serde_json::to_value(&profile)?,
        dataset_id: table.dataset_id.clone(),
        path: output_path.display().to_string(),
        created_at: netweevil_persist::manifest::now_rfc3339()?,
        transfer_count: table.len() as u64,
        max_transfer_distance_m: table.max_transfer_distance_m,
    });
    manifest.transfer_tables.sort_by(|left, right| {
        left.profile_id
            .cmp(&right.profile_id)
            .then_with(|| left.dataset_id.cmp(&right.dataset_id))
    });
    write_transit_manifest(paths, &manifest)?;

    println!(
        "built {} directed network transfers for feed '{}' with profile '{}' in {:.1}s",
        table.len(),
        manifest.feed_id,
        table.profile_id,
        build_elapsed.as_secs_f64()
    );
    println!("transfer table written to {}", output_path.display());
    Ok(())
}

pub(crate) fn load_transfer_profile(path: &Path) -> Result<ProfileDocument> {
    let profile = load_profile(path)
        .with_context(|| format!("loading transfer profile {}", path.display()))?;
    profile.validate()?;
    if profile.profile.mode != TravelMode::Foot {
        bail!(
            "transit transfer profile '{}' uses mode {:?}; a foot profile is required",
            profile.profile.id,
            profile.profile.mode
        );
    }
    Ok(profile)
}

fn write_transit_manifest(paths: &WorkspacePaths, manifest: &TransitFeedManifest) -> Result<()> {
    let path = paths
        .transit_feeds_dir
        .join(format!("{}.json", manifest.feed_id));
    write_json(path, manifest)
}

pub(crate) fn prepare_registered_transit_router(
    manifest: &TransitFeedManifest,
) -> Result<TransitFeedRouter> {
    let tables = manifest
        .transfer_tables
        .iter()
        .map(|entry| {
            read_packed_transit_transfer_table(&entry.path)
                .with_context(|| format!("reading transit transfer table {}", entry.path))
        })
        .collect::<Result<Vec<_>>>()?;
    TransitFeedRouter::open(manifest, tables)
}

pub(crate) fn load_transfer_routing_engine(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
) -> Result<PreparedRoutingEngine> {
    let dataset_manifest = read_dataset_manifest(paths, dataset_id)
        .with_context(|| format!("reading dataset manifest for '{dataset_id}'"))?;
    let topology_ref = dataset_manifest
        .topology_bundle
        .as_ref()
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
        .context(
            "compiled profile bundle not found; run `netweevil profile compile` for this dataset and profile first",
        )?;
    let compiled: CompiledProfileBundle =
        read_compiled_profile_bundle(&compiled_manifest.bundle.path).with_context(|| {
            format!(
                "reading compiled profile bundle {}",
                compiled_manifest.bundle.path
            )
        })?;
    PreparedRoutingEngine::new(
        Arc::new(topology),
        Arc::new(compiled),
        acceleration.map(Arc::new),
    )
    .context("preparing transfer routing engine")
}

pub(crate) fn prepare_cli_transit_street_estimator<'a>(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile_path: &Path,
    stops: impl IntoIterator<Item = &'a TransitStop>,
) -> Result<BoundStopTransferEstimator> {
    let profile = load_profile(profile_path)
        .with_context(|| format!("loading pedestrian profile {}", profile_path.display()))?;
    profile.validate()?;
    if profile.profile.mode != TravelMode::Foot {
        bail!(
            "transit network access profile '{}' uses mode {:?}; a foot profile is required",
            profile.profile.id,
            profile.profile.mode
        );
    }
    let engine = load_transfer_routing_engine(paths, dataset_id, &profile)?;
    BoundStopTransferEstimator::new(Arc::new(engine), stops)
}

#[derive(Clone)]
struct ResolvedStopCandidates {
    point: LabeledPoint,
    origins: Vec<SnappedPoint>,
    destinations: Vec<SnappedPoint>,
}

pub(crate) struct BoundStopTransferEstimator {
    engine: Arc<PreparedRoutingEngine>,
    stops: HashMap<StopKey, ResolvedStopCandidates>,
}

/// Two feeds can have the same stop id for different stops, so the position
/// is part of the key.
type StopKey = (String, [u64; 2]);

fn stop_key(stop: &TransitStop) -> StopKey {
    (
        stop.stop_id.clone(),
        [stop.lon.to_bits(), stop.lat.to_bits()],
    )
}

impl BoundStopTransferEstimator {
    pub(crate) fn new<'a>(
        engine: Arc<PreparedRoutingEngine>,
        all_stops: impl IntoIterator<Item = &'a TransitStop>,
    ) -> Result<Self> {
        let topology = engine.topology();
        let edge_index_by_id = (0..topology.edge_count())
            .map(|index| (index as u32, index as u32))
            .collect::<HashMap<_, _>>();
        let mut stops = HashMap::new();
        for stop in all_stops {
            match resolve_stop_candidates(engine.as_ref(), stop, &edge_index_by_id) {
                Ok(Some(candidates)) => {
                    stops.insert(stop_key(stop), candidates);
                }
                Ok(None) if stop.binding.is_none() => {}
                Ok(None) => bail!(
                    "bound transit stop '{}' could not be resolved on the routing graph",
                    stop.stop_id
                ),
                Err(_) if stop.binding.is_none() => {}
                Err(error) => {
                    return Err(error).with_context(|| {
                        format!("resolving bound transit stop '{}'", stop.stop_id)
                    });
                }
            }
        }
        Ok(Self { engine, stops })
    }

    fn route_candidates(
        &self,
        route_id: String,
        from: &ResolvedStopCandidates,
        to: &ResolvedStopCandidates,
    ) -> Option<TransitStreetPath> {
        let request = transfer_route_request(route_id, from.point.clone(), to.point.clone());
        let result = self
            .engine
            .execute_route_between_candidates(&request, &from.origins, &to.destinations)
            .ok()?;
        Some(route_result_to_street_path(result))
    }

    fn point_candidates(
        &self,
        id: &str,
        lon: f64,
        lat: f64,
        z: Option<f64>,
        max_endpoint_snap_distance_m: f64,
    ) -> Option<ResolvedStopCandidates> {
        let point = LabeledPoint {
            id: id.to_string(),
            lon,
            lat,
            z,
        };
        let mut origins = self
            .engine
            .snap_route_candidates_with_options(
                &point,
                &SnapOptions {
                    max_distance_m: max_endpoint_snap_distance_m,
                    z_window_m: z.map(|_| 1.0),
                    ..SnapOptions::default()
                },
                true,
            )
            .ok()?;
        let mut destinations = self
            .engine
            .snap_route_candidates_with_options(
                &point,
                &SnapOptions {
                    max_distance_m: max_endpoint_snap_distance_m,
                    z_window_m: z.map(|_| 1.0),
                    ..SnapOptions::default()
                },
                false,
            )
            .ok()?;
        origins.truncate(8);
        destinations.truncate(8);
        (!origins.is_empty() && !destinations.is_empty()).then_some(ResolvedStopCandidates {
            point,
            origins,
            destinations,
        })
    }
}

impl StreetTimeEstimator for BoundStopTransferEstimator {
    fn street_time_s(
        &self,
        _mode: netweevil_transit::AccessMode,
        _egress: bool,
        from_lon: f64,
        from_lat: f64,
        to_lon: f64,
        to_lat: f64,
    ) -> Option<u32> {
        let request = transfer_route_request(
            "transit_transfer_fallback".to_string(),
            LabeledPoint {
                id: "from".to_string(),
                lon: from_lon,
                lat: from_lat,
                z: None,
            },
            LabeledPoint {
                id: "to".to_string(),
                lon: to_lon,
                lat: to_lat,
                z: None,
            },
        );
        self.engine
            .execute_route(&request)
            .ok()
            .map(|route| route_time_s(&route))
    }

    fn point_to_stop_path_with_snap_limit(
        &self,
        _mode: netweevil_transit::AccessMode,
        from: &netweevil_transit::TransitPoint,
        stop: &TransitStop,
        max_endpoint_snap_distance_m: f64,
    ) -> Option<TransitStreetPath> {
        self.route_candidates(
            format!("access_{}", stop.stop_id),
            &self.point_candidates(
                "transit_access_origin",
                from.lon,
                from.lat,
                from.z,
                max_endpoint_snap_distance_m,
            )?,
            self.stops.get(&stop_key(stop))?,
        )
    }

    fn stop_to_point_path_with_snap_limit(
        &self,
        _mode: netweevil_transit::AccessMode,
        stop: &TransitStop,
        to: &netweevil_transit::TransitPoint,
        max_endpoint_snap_distance_m: f64,
    ) -> Option<TransitStreetPath> {
        self.route_candidates(
            format!("egress_{}", stop.stop_id),
            self.stops.get(&stop_key(stop))?,
            &self.point_candidates(
                "transit_egress_destination",
                to.lon,
                to.lat,
                to.z,
                max_endpoint_snap_distance_m,
            )?,
        )
    }

    fn stop_to_stop_path(
        &self,
        _mode: netweevil_transit::AccessMode,
        from: &TransitStop,
        to: &TransitStop,
    ) -> Option<TransitStreetPath> {
        self.route_candidates(
            format!("transfer_{}_{}", from.stop_id, to.stop_id),
            self.stops.get(&stop_key(from))?,
            self.stops.get(&stop_key(to))?,
        )
    }
}

fn resolve_stop_candidates(
    engine: &PreparedRoutingEngine,
    stop: &TransitStop,
    edge_index_by_id: &HashMap<u32, u32>,
) -> Result<Option<ResolvedStopCandidates>> {
    let topology = engine.topology();
    let point = binding_point(stop);
    let (mut origins, mut destinations) = match stop.binding.as_ref() {
        Some(TransitStopBindingTarget::Node { node_id }) => {
            let candidate = exact_node_candidate(topology, &point, *node_id)?;
            (vec![candidate.clone()], vec![candidate])
        }
        Some(TransitStopBindingTarget::Edge { edge_id, fraction }) => {
            let edge_index = *edge_index_by_id
                .get(edge_id)
                .with_context(|| format!("binding references unknown edge_id {edge_id}"))?;
            let candidate = exact_edge_candidate(
                topology,
                &point,
                edge_index,
                fraction.unwrap_or_else(|| projected_edge_fraction(topology, edge_index, &point)),
            )?;
            (vec![candidate.clone()], vec![candidate])
        }
        Some(TransitStopBindingTarget::Coordinate {
            z,
            z_window_m,
            attribute_filter,
            ..
        }) => {
            let options = SnapOptions {
                max_distance_m: 500.0,
                z_window_m: *z_window_m,
                attribute_filters: attribute_filter.clone(),
                point_constraints: Default::default(),
            };
            let mut origins = engine.snap_route_candidates_with_options(&point, &options, true)?;
            let mut destinations =
                engine.snap_route_candidates_with_options(&point, &options, false)?;
            if z.is_some() && z_window_m.is_none() {
                retain_nearest_z(&mut origins, z.unwrap_or_default());
                retain_nearest_z(&mut destinations, z.unwrap_or_default());
            }
            (origins, destinations)
        }
        None => (
            engine
                .snap_route_candidates(&point, 500.0, true)
                .ok()
                .unwrap_or_default(),
            engine
                .snap_route_candidates(&point, 500.0, false)
                .ok()
                .unwrap_or_default(),
        ),
    };
    origins.truncate(8);
    destinations.truncate(8);
    if origins.is_empty() || destinations.is_empty() {
        return Ok(None);
    }
    Ok(Some(ResolvedStopCandidates {
        point,
        origins,
        destinations,
    }))
}

fn binding_point(stop: &TransitStop) -> LabeledPoint {
    match stop.binding.as_ref() {
        Some(TransitStopBindingTarget::Coordinate { lon, lat, z, .. }) => LabeledPoint {
            id: stop.stop_id.clone(),
            lon: *lon,
            lat: *lat,
            z: *z,
        },
        _ => LabeledPoint {
            id: stop.stop_id.clone(),
            lon: stop.lon,
            lat: stop.lat,
            z: None,
        },
    }
}

fn exact_node_candidate(
    topology: &TopologyBundle,
    point: &LabeledPoint,
    node_id: u32,
) -> Result<SnappedPoint> {
    let node = topology
        .nodes
        .get(node_id as usize)
        .with_context(|| format!("binding references unknown node_id {node_id}"))?;
    Ok(SnappedPoint {
        point_id: point.id.clone(),
        requested_lon: point.lon,
        requested_lat: point.lat,
        snapped_node_id: node_id,
        snapped_lon: node.lon(),
        snapped_lat: node.lat(),
        snapped_z: node.elevation_m().unwrap_or_default(),
        snap_distance_m: 0.0,
        snapped_edge_id: None,
        snapped_edge_fraction: None,
        snapped_from_node_id: None,
        snapped_to_node_id: None,
        component_id: topology.node_component_id(node_id),
    })
}

fn exact_edge_candidate(
    topology: &TopologyBundle,
    point: &LabeledPoint,
    edge_index: u32,
    fraction: f64,
) -> Result<SnappedPoint> {
    if !fraction.is_finite() || !(0.0..=1.0).contains(&fraction) {
        bail!("edge binding fraction must be in [0, 1]");
    }
    let edge = topology.routing_edge(edge_index as usize);
    let from = &topology.nodes[edge.from.0 as usize];
    let to = &topology.nodes[edge.to.0 as usize];
    // An edge with a polyline is placed along it; a straight edge between
    // its nodes.
    let (snapped_lon, snapped_lat, z) = if topology.edge_has_interior(edge_index as usize) {
        let place = topology.edge_point_at(edge_index as usize, fraction);
        (place.lon, place.lat, place.z_or_zero())
    } else {
        let z = match (from.elevation_m(), to.elevation_m()) {
            (Some(from), Some(to)) => from + (to - from) * fraction,
            _ => 0.0,
        };
        (
            from.lon() + (to.lon() - from.lon()) * fraction,
            from.lat() + (to.lat() - from.lat()) * fraction,
            z,
        )
    };
    Ok(SnappedPoint {
        point_id: point.id.clone(),
        requested_lon: point.lon,
        requested_lat: point.lat,
        snapped_node_id: if fraction <= 0.5 {
            edge.from.0
        } else {
            edge.to.0
        },
        snapped_lon,
        snapped_lat,
        snapped_z: z,
        snap_distance_m: 0.0,
        // Query endpoint candidates use the routing edge index here.
        snapped_edge_id: Some(edge_index),
        snapped_edge_fraction: Some(fraction),
        snapped_from_node_id: Some(edge.from.0),
        snapped_to_node_id: Some(edge.to.0),
        component_id: topology.edge_component_id(edge_index),
    })
}

fn projected_edge_fraction(
    topology: &TopologyBundle,
    edge_index: u32,
    point: &LabeledPoint,
) -> f64 {
    if topology.edge_has_interior(edge_index as usize) {
        return netweevil_query::edge_share_nearest_point(
            topology,
            edge_index as usize,
            point.lon,
            point.lat,
        );
    }
    let edge = topology.routing_edge(edge_index as usize);
    let from = &topology.nodes[edge.from.0 as usize];
    let to = &topology.nodes[edge.to.0 as usize];
    let cos_lat = from.lat().to_radians().cos().abs().max(0.01);
    let point_x = (point.lon - from.lon()) * cos_lat;
    let point_y = point.lat - from.lat();
    let edge_x = (to.lon() - from.lon()) * cos_lat;
    let edge_y = to.lat() - from.lat();
    let length_sq = edge_x.mul_add(edge_x, edge_y * edge_y);
    if length_sq <= f64::EPSILON {
        0.0
    } else {
        ((point_x * edge_x + point_y * edge_y) / length_sq).clamp(0.0, 1.0)
    }
}

fn retain_nearest_z(candidates: &mut Vec<SnappedPoint>, z: f64) {
    if let Some(nearest) = candidates
        .iter()
        .map(|candidate| (candidate.snapped_z - z).abs())
        .min_by(f64::total_cmp)
    {
        candidates.retain(|candidate| (candidate.snapped_z - z).abs() <= nearest + 1.0e-6);
    }
}

fn transfer_route_request(
    route_id: String,
    origin: LabeledPoint,
    destination: LabeledPoint,
) -> RouteRequest {
    RouteRequest {
        route_id,
        origin,
        destination,
        snap: Default::default(),
        connectivity: Default::default(),
        fallback: Default::default(),
        returns: ReturnConfig {
            geometry: ReturnGeometry::Full,
            segment_rows: true,
            ..ReturnConfig::default()
        },
        alternatives: Default::default(),
        temporal: Default::default(),
    }
}

fn route_time_s(route: &netweevil_query::RouteResult) -> u32 {
    (route.summary.total_travel_time_s.ceil() as u32).max(1)
}

fn route_result_to_street_path(route: netweevil_query::RouteResult) -> TransitStreetPath {
    TransitStreetPath {
        travel_time_s: route_time_s(&route),
        distance_m: Some(route.summary.network_distance_m as f64),
        edge_path: route.edge_path,
        geometry: route.geometry.unwrap_or_default(),
        components: route.summary.components,
        indoor: None,
    }
}

pub(crate) fn transit_list(paths: &WorkspacePaths) -> Result<()> {
    for manifest in read_transit_manifests(paths)? {
        let transfer_profiles = manifest
            .transfer_tables
            .iter()
            .map(|table| table.profile_id.as_str())
            .collect::<Vec<_>>()
            .join(",");
        println!(
            "{}\t{}..+{}d\t{} stops ({} bound)\t{} connections{}\ttransfers [{}]\t{}{}",
            manifest.feed_id,
            manifest.service_start_date,
            manifest.service_days,
            manifest.stop_count,
            manifest.bound_stop_count,
            manifest.connection_count,
            if manifest.timetable.is_default() {
                String::new()
            } else {
                format!(" ({})", manifest.timetable)
            },
            transfer_profiles,
            manifest.source_path,
            match &manifest.origin {
                Some(origin) => format!("\tcatalog:{}", origin.credit()),
                None => String::new(),
            }
        );
    }
    Ok(())
}

pub(crate) fn read_transit_manifests(paths: &WorkspacePaths) -> Result<Vec<TransitFeedManifest>> {
    let mut manifests = Vec::new();
    if !paths.transit_feeds_dir.exists() {
        return Ok(manifests);
    }
    for entry in fs::read_dir(&paths.transit_feeds_dir)
        .with_context(|| format!("reading {}", paths.transit_feeds_dir.display()))?
    {
        let entry = entry?;
        if entry
            .path()
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
        {
            manifests.push(netweevil_persist::read_json(entry.path())?);
        }
    }
    manifests.sort_by(|left, right| left.feed_id.cmp(&right.feed_id));
    Ok(manifests)
}

pub(crate) fn read_transit_manifest(
    paths: &WorkspacePaths,
    feed_id: &str,
) -> Result<TransitFeedManifest> {
    let path = paths.transit_feeds_dir.join(format!("{feed_id}.json"));
    netweevil_persist::read_json(&path)
        .with_context(|| format!("reading transit feed manifest {}", path.display()))
}

#[cfg(test)]
mod tests;
