//! Files around a simulation run: demand and counts that come in, and the
//! exports that go out.

use std::fs::{self, File};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use clap::ValueEnum;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use netweevil_core::TopologyBundle;
use netweevil_simulate::interchange::{
    CoordSystem, LinkCount, Utm, link_counts_from_trajectories, link_counts_from_trips,
    link_counts_to_csv, matsim_network_xml, matsim_plans_xml, od_matrix_from_csv,
    parse_link_counts_csv, parse_matsim_events, parse_matsim_plans, parse_sumo_demand,
    parse_sumo_edge_data, parse_trips_csv, sumo_edge_data_xml, sumo_edges_xml, sumo_fcd_xml,
    sumo_nodes_xml, sumo_routes_xml, sumo_trips_xml, trajectories_to_csv, trips_from_trajectories,
    trips_to_csv, write_matsim_events,
};
use netweevil_simulate::{
    OdMatrixDemand, SimNetwork, SimulationResult, TripSpec, build_link_graph,
    traffic_source_from_trajectories,
};

/// A file that `simulate run --export` and `simulate export` write.
#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ExportFormat {
    /// Flow, density, speed, queue and travel time per link and interval
    /// (queue engine).
    LinksCsv,
    /// One line per link with totals and the slowest interval (queue
    /// engine).
    LinksGeojson,
    /// One row per agent and edge with entry and exit time.
    TrajectoriesCsv,
    /// The trips of the run with the routes that the agents drove.
    TripsCsv,
    /// Vehicles that entered each edge per interval.
    CountsCsv,
    /// MATSim network.xml of the first fleet.
    MatsimNetwork,
    /// MATSim plans with the driven routes.
    MatsimPlans,
    /// MATSim events.xml.gz.
    MatsimEvents,
    /// SUMO plain node and edge files for netconvert.
    SumoNetwork,
    /// SUMO routes with the driven edges.
    SumoRoutes,
    /// SUMO trips between the endpoints.
    SumoTrips,
    /// SUMO edge data (meandata) per interval.
    SumoEdgeData,
    /// SUMO floating car data from the frames.
    SumoFcd,
    /// Simulated speeds as a traffic source for `traffic import`.
    Traffic,
}

/// Coordinates of MATSim files.
pub(crate) fn parse_crs(text: &str, network_center: Option<(f64, f64)>) -> Result<CoordSystem> {
    match text.to_ascii_lowercase().as_str() {
        "wgs84" => Ok(CoordSystem::Wgs84),
        "utm" => {
            let (lon, lat) =
                network_center.context("the UTM zone needs the bounds of the dataset")?;
            Ok(CoordSystem::Utm(Utm::for_point(lon, lat)))
        }
        _ => CoordSystem::from_epsg(text).with_context(|| {
            format!("--crs '{text}' is not supported; use utm, wgs84, EPSG:4326 or the EPSG code of a UTM zone")
        }),
    }
}

pub(crate) fn network_center(network: &SimNetwork) -> (f64, f64) {
    let [min_lon, min_lat, max_lon, max_lat] = netweevil_simulate::network_bounds_bbox(network);
    ((min_lon + max_lon) / 2.0, (min_lat + max_lat) / 2.0)
}

fn is_gz(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()) == Some("gz")
}

/// A reader that unpacks `.gz` files.
pub(crate) fn open_reader(path: &Path) -> Result<Box<dyn BufRead>> {
    let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    Ok(if is_gz(path) {
        Box::new(BufReader::new(GzDecoder::new(file)))
    } else {
        Box::new(BufReader::new(file))
    })
}

pub(crate) fn read_text(path: &Path) -> Result<String> {
    let mut text = String::new();
    open_reader(path)?
        .read_to_string(&mut text)
        .with_context(|| format!("reading {}", path.display()))?;
    Ok(text)
}

fn write_text(path: &Path, text: &str) -> Result<()> {
    fs::write(path, text).with_context(|| format!("writing {}", path.display()))
}

/// The start of a file, to tell the XML dialects apart.
fn sniff(text: &str) -> &str {
    let end = text
        .char_indices()
        .nth(4000)
        .map(|(index, _)| index)
        .unwrap_or(text.len());
    &text[..end]
}

/// Trips from a CSV table, MATSim plans or a SUMO route or trip file.
pub(crate) fn read_trips(
    path: &Path,
    crs: &str,
    network: &SimNetwork,
    keep_routes: bool,
) -> Result<Vec<TripSpec>> {
    let text = read_text(path)?;
    let head = sniff(&text);
    let mut trips = if head.contains("<population") || head.contains("<plans") {
        let crs = parse_crs(crs, Some(network_center(network)))?;
        parse_matsim_plans(&text, crs, None, keep_routes)
            .with_context(|| format!("reading MATSim plans {}", path.display()))?
    } else if head.contains("<routes") {
        parse_sumo_demand(&text, network)
            .with_context(|| format!("reading SUMO demand {}", path.display()))?
    } else if head.trim_start().starts_with('<') {
        bail!(
            "{} is not a MATSim plans file or a SUMO route file",
            path.display()
        );
    } else {
        parse_trips_csv(&text).with_context(|| format!("reading trips {}", path.display()))?
    };
    if !keep_routes {
        for trip in &mut trips {
            trip.route.clear();
        }
    }
    Ok(trips)
}

pub(crate) fn read_od_matrix(path: &Path) -> Result<OdMatrixDemand> {
    od_matrix_from_csv(&read_text(path)?)
        .with_context(|| format!("reading OD matrix {}", path.display()))
}

/// Link counts from a CSV table, SUMO edge data or MATSim events.
pub(crate) fn read_counts(path: &Path, interval_s: f64) -> Result<Vec<LinkCount>> {
    let mut reader = open_reader(path)?;
    let head = String::from_utf8_lossy(reader.fill_buf()?).into_owned();
    if head.contains("<events") {
        let trips = parse_matsim_events(reader)
            .with_context(|| format!("reading MATSim events {}", path.display()))?;
        return Ok(link_counts_from_trips(&trips, interval_s));
    }
    let mut text = String::new();
    reader.read_to_string(&mut text)?;
    if head.contains("<meandata") || head.contains("<interval") {
        parse_sumo_edge_data(&text)
            .with_context(|| format!("reading SUMO edge data {}", path.display()))
    } else {
        parse_link_counts_csv(&text).with_context(|| format!("reading counts {}", path.display()))
    }
}

pub(crate) struct ExportContext<'a> {
    pub result: &'a SimulationResult,
    pub network: &'a SimNetwork,
    pub topology: &'a TopologyBundle,
    pub out_dir: &'a Path,
    pub stem: &'a str,
    pub crs: &'a str,
    pub interval_s: f64,
    pub timezone: &'a str,
}

/// Writes one export and returns the files it made.
pub(crate) fn write_export(
    context: &ExportContext<'_>,
    format: ExportFormat,
) -> Result<Vec<PathBuf>> {
    let ExportContext {
        result,
        network,
        topology,
        out_dir,
        stem,
        ..
    } = *context;
    let path = |suffix: &str| out_dir.join(format!("{stem}-{suffix}"));
    let trajectories = || {
        result
            .trajectories
            .as_deref()
            .context("the result has no trajectories; run with output.store_trajectories: true")
    };
    let link_intervals = || {
        result.link_intervals.as_ref().context(
            "the result has no link intervals; they need time.engine: queue and output.link_intervals: true",
        )
    };
    let mode = result
        .fleets
        .first()
        .map(|fleet| fleet.mode.as_str())
        .unwrap_or("car");
    let mut written = Vec::new();
    match format {
        ExportFormat::LinksCsv => {
            let file = path("links.csv");
            write_text(&file, &link_intervals()?.to_csv())?;
            written.push(file);
        }
        ExportFormat::LinksGeojson => {
            let file = path("links.geojson");
            let graph = build_link_graph(network);
            netweevil_persist::write_compact_json(
                &file,
                &link_intervals()?.to_geojson(&graph, network),
            )?;
            written.push(file);
        }
        ExportFormat::TrajectoriesCsv => {
            let file = path("trajectories.csv");
            write_text(&file, &trajectories_to_csv(trajectories()?))?;
            written.push(file);
        }
        ExportFormat::TripsCsv => {
            let file = path("trips.csv");
            write_text(
                &file,
                &trips_to_csv(&trips_from_trajectories(trajectories()?, true)),
            )?;
            written.push(file);
        }
        ExportFormat::CountsCsv => {
            let file = path("counts.csv");
            write_text(
                &file,
                &link_counts_to_csv(&link_counts_from_trajectories(
                    trajectories()?,
                    context.interval_s,
                )),
            )?;
            written.push(file);
        }
        ExportFormat::MatsimNetwork => {
            let crs = parse_crs(context.crs, Some(network_center(network)))?;
            let file = path("matsim-network.xml");
            write_text(&file, &matsim_network_xml(network, 0, mode, crs))?;
            written.push(file);
        }
        ExportFormat::MatsimPlans => {
            let crs = parse_crs(context.crs, Some(network_center(network)))?;
            let file = path("matsim-plans.xml");
            write_text(&file, &matsim_plans_xml(trajectories()?, mode, crs))?;
            written.push(file);
        }
        ExportFormat::MatsimEvents => {
            let file = path("matsim-events.xml.gz");
            let out =
                File::create(&file).with_context(|| format!("creating {}", file.display()))?;
            let mut encoder = GzEncoder::new(BufWriter::new(out), Compression::default());
            write_matsim_events(trajectories()?, mode, &mut encoder)?;
            encoder.finish()?.flush()?;
            written.push(file);
        }
        ExportFormat::SumoNetwork => {
            let nodes = path("sumo.nod.xml");
            let edges = path("sumo.edg.xml");
            write_text(&nodes, &sumo_nodes_xml(network, 0))?;
            write_text(&edges, &sumo_edges_xml(network, 0))?;
            written.extend([nodes, edges]);
        }
        ExportFormat::SumoRoutes => {
            let file = path("sumo.rou.xml");
            write_text(&file, &sumo_routes_xml(trajectories()?))?;
            written.push(file);
        }
        ExportFormat::SumoTrips => {
            let file = path("sumo.trips.xml");
            write_text(
                &file,
                &sumo_trips_xml(&trips_from_trajectories(trajectories()?, false)),
            )?;
            written.push(file);
        }
        ExportFormat::SumoEdgeData => {
            let file = path("sumo-edgedata.xml");
            write_text(
                &file,
                &sumo_edge_data_xml(trajectories()?, network, context.interval_s),
            )?;
            written.push(file);
        }
        ExportFormat::SumoFcd => {
            if result.frames.is_empty() {
                bail!("the result has no frames; run with output.store_frames: true");
            }
            let file = path("sumo-fcd.xml");
            write_text(
                &file,
                &sumo_fcd_xml(result.frames.iter().map(|frame| frame.as_ref()), network),
            )?;
            written.push(file);
        }
        ExportFormat::Traffic => {
            let csv_name = format!("{stem}-traffic-assignments.csv");
            let bucket_minutes = [5u16, 10, 15, 20, 30, 60]
                .into_iter()
                .find(|minutes| *minutes as f64 * 60.0 >= context.interval_s)
                .unwrap_or(60);
            let export = traffic_source_from_trajectories(
                trajectories()?,
                network,
                &|edge| {
                    (
                        topology.edge_source_way_id(edge),
                        topology.edge_source_direction(edge),
                    )
                },
                &format!("simulation_{}", result.scenario.scenario.id),
                context.timezone,
                bucket_minutes,
                &csv_name,
                1,
            );
            let document = path("traffic.json");
            let assignments = out_dir.join(&csv_name);
            netweevil_persist::write_json(&document, &export.document)?;
            write_text(&assignments, &export.assignments_csv)?;
            println!(
                "traffic source covers {} directed feature(s) in {bucket_minutes}-minute buckets",
                export.features
            );
            written.extend([document, assignments]);
        }
    }
    Ok(written)
}
