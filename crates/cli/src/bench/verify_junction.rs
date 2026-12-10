//! `netweevil bench verify junction`: a dataset compacted to junctions
//! against the uncompacted import of the same source.
//!
//! The check walks every edge of the compacted dataset along the chain of
//! reference edges it replaced. It then compares routes between junctions,
//! routes between coordinates, guidance text and service areas.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use clap::Args;
use netweevil_core::TopologyBundle;
use netweevil_persist::{WorkspacePaths, read_dataset_manifest, write_json};
use netweevil_profile::ReturnGeometry;
use netweevil_query::{
    DirectionsContext, DirectionsOptions, EngineMode, PreparedRoutingEngine,
    ServiceAreaBoundaryMode,
};
use serde::Serialize;

use super::{
    Bucket, CorpusRow, EngineChoice, ServiceAreaBenchOutput, SplitMix64, load_engine, offset_point,
    percentile, read_corpus, route_request, service_area_request,
};

/// Slack for coordinates stored as 1e-7 degrees, in metres.
const QUANTISATION_M: f64 = 0.02;

#[derive(Args, Debug)]
pub(crate) struct VerifyJunctionArgs {
    /// Id of the dataset imported with `--compact=junction`.
    #[arg(long)]
    dataset: String,
    /// Id of the uncompacted import of the same source.
    #[arg(long)]
    reference: String,
    /// Routing profile file (YAML or TOML), compiled on both datasets.
    #[arg(long)]
    profile: PathBuf,
    /// Route corpora (CSV) from `bench corpus`; may be given several times.
    /// Their rows are routed between coordinates.
    #[arg(long)]
    corpus: Vec<PathBuf>,
    /// Number of random pairs of junctions, and of random pairs of
    /// coordinates.
    #[arg(long, default_value_t = 2000)]
    random: usize,
    /// Largest distance of a random coordinate from its junction, in metres.
    #[arg(long, default_value_t = 30.0)]
    jitter_m: f64,
    /// Seed of the random pairs.
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Number of junction pairs whose guidance text is compared.
    #[arg(long, default_value_t = 200)]
    guidance: usize,
    /// Number of junctions whose service area is compared.
    #[arg(long, default_value_t = 20)]
    service_areas: usize,
    /// Travel time limit of the service areas, in seconds.
    #[arg(long, default_value_t = 300.0)]
    service_area_s: f64,
    /// Cost differences between junctions up to this count as equal, on
    /// top of the rounding of the search. The engine searches on weights in
    /// units of 1/1024, so a route of `n` edges is within `n / 2048` of the
    /// cheapest; the two datasets give routes of different edge counts.
    #[arg(long, default_value_t = 0.01)]
    noise_cost: f64,
    /// Print at most this many examples per group.
    #[arg(long, default_value_t = 5)]
    show: usize,
    /// Write the report as JSON to this path.
    #[arg(long)]
    json: Option<PathBuf>,
}

#[derive(Debug, Default, Serialize)]
struct TopologyReport {
    nodes: usize,
    reference_nodes: usize,
    edges: usize,
    reference_edges: usize,
    /// Nodes of the dataset with no reference node at their coordinates.
    nodes_without_reference: usize,
    /// Edges with no chain of reference edges between their nodes.
    edges_without_chain: usize,
    /// Reference edges that no edge or more than one edge replaced.
    reference_edges_not_covered_once: usize,
    /// Edges whose turns onto other edges differ from the reference.
    edges_with_other_transitions: usize,
    /// Largest difference between an edge and the sum of its chain.
    max_length_difference_m: f64,
    max_ascent_difference_m: f64,
    max_travel_time_difference_s: f64,
    max_cost_difference: f64,
    /// Edges usable where a chain edge is not, or the other way round.
    usability_differences: usize,
    interior_points: usize,
    /// Largest distance between an edge polyline and its chain, measured
    /// from the vertices and segment midpoints of each to the other.
    max_hausdorff_m: f64,
    /// Largest distance along an edge between a removed node and its
    /// nearest place on the polyline.
    max_along_shift_m: f64,
    tolerance_m: f64,
    recorded_max_along_shift_m: f64,
}

#[derive(Debug, Default, Serialize)]
struct RouteGroupReport {
    requests: usize,
    routed: usize,
    failed_alike: usize,
    /// Routed on the compacted dataset only. The uncompacted dataset has
    /// more nodes, so the nearest snap candidates of a point can all lie
    /// on a part of it that the other end cannot be reached from.
    routed_on_dataset_only: usize,
    routed_on_reference_only: usize,
    /// Of the routes between junctions: those with an end the profile
    /// cannot snap to at the junction itself. They are held to the bound
    /// of routes between coordinates, not to equal cost.
    not_at_a_junction: usize,
    /// Routes whose cost differs by more than the noise level.
    cost_differences: usize,
    max_cost_difference: f64,
    max_distance_difference_m: f64,
    max_time_difference_s: f64,
    median_distance_difference_m: f64,
    p99_distance_difference_m: f64,
    /// Routes with an end that snaps more than half the bound away from
    /// where it snaps on the reference: between two roads at nearly one
    /// distance the nearer one can change. They are not held to the bound.
    snapped_elsewhere: usize,
    /// Routes whose distance differs by more than the snapping bound.
    beyond_bound: usize,
    bound_m: f64,
}

#[derive(Debug, Default, Serialize)]
struct GuidanceReport {
    routes: usize,
    same_text: usize,
    different_text: usize,
    /// Routes one dataset gives directions for and the other does not.
    on_one_only: usize,
    failed: usize,
}

/// Service areas compared in one boundary mode.
#[derive(Debug, Default, Serialize)]
struct ServiceAreaModeReport {
    compared: usize,
    max_area_difference_share: f64,
    mean_area_difference_share: f64,
}

#[derive(Debug, Default, Serialize)]
struct ServiceAreaReport {
    origins: usize,
    threshold_s: f64,
    /// Edges are cut where the limit is reached.
    cut_at_boundary: ServiceAreaModeReport,
    /// An edge that crosses the limit counts whole. Edges between
    /// junctions are longer, so they reach further past the limit.
    overlap: ServiceAreaModeReport,
}

#[derive(Debug, Serialize)]
struct JunctionReport {
    dataset: String,
    reference: String,
    profile_id: String,
    seed: u64,
    topology: TopologyReport,
    junction_routes: RouteGroupReport,
    coordinate_routes: RouteGroupReport,
    guidance: GuidanceReport,
    service_areas: ServiceAreaReport,
    examples: Vec<String>,
}

fn coordinate_key(lon: f64, lat: f64) -> (u64, u64) {
    (lon.to_bits(), lat.to_bits())
}

fn out_edges(topology: &TopologyBundle, node: usize) -> &[u32] {
    let ebt = &topology.edge_based_topology;
    &ebt.node_edge_order[ebt.node_first_out[node] as usize..ebt.node_first_out[node + 1] as usize]
}

fn transitions(topology: &TopologyBundle, edge: usize) -> &[u32] {
    let ebt = &topology.edge_based_topology;
    &ebt.edge_transition_edges[ebt.edge_transition_first_out[edge] as usize
        ..ebt.edge_transition_first_out[edge + 1] as usize]
}

/// Metres east and north of `origin`.
fn local(origin: (f64, f64), point: (f64, f64)) -> (f64, f64) {
    const METRES_PER_DEGREE: f64 = 111_194.926_644_558_7;
    (
        (point.0 - origin.0) * METRES_PER_DEGREE * origin.1.to_radians().cos(),
        (point.1 - origin.1) * METRES_PER_DEGREE,
    )
}

/// Distance in metres from a point to the nearest place on a line.
fn distance_to_line(point: (f64, f64), line: &[(f64, f64)]) -> f64 {
    let mut nearest = f64::INFINITY;
    for piece in line.windows(2) {
        let (ax, ay) = local(point, piece[0]);
        let (bx, by) = local(point, piece[1]);
        let (dx, dy) = (bx - ax, by - ay);
        let length_sq = dx * dx + dy * dy;
        let t = if length_sq > 0.0 {
            (-(ax * dx + ay * dy) / length_sq).clamp(0.0, 1.0)
        } else {
            0.0
        };
        nearest = nearest.min((ax + t * dx).hypot(ay + t * dy));
    }
    if line.len() == 1 {
        let (x, y) = local(point, line[0]);
        nearest = x.hypot(y);
    }
    nearest
}

/// Largest distance from the vertices and segment midpoints of `from` to
/// the line `to`.
fn directed_distance(from: &[(f64, f64)], to: &[(f64, f64)]) -> f64 {
    let mut largest = 0.0_f64;
    for point in from {
        largest = largest.max(distance_to_line(*point, to));
    }
    for piece in from.windows(2) {
        let middle = (
            (piece[0].0 + piece[1].0) / 2.0,
            (piece[0].1 + piece[1].1) / 2.0,
        );
        largest = largest.max(distance_to_line(middle, to));
    }
    largest
}

/// The chain of reference edges from a reference node along one way to
/// the next node the compacted dataset kept.
fn walk_chain(
    reference: &TopologyBundle,
    kept: &[bool],
    first_edge: u32,
    way_id: i64,
    direction: i8,
) -> Option<Vec<u32>> {
    let mut chain = vec![first_edge];
    let mut edge = first_edge as usize;
    loop {
        let routing = reference.routing_edge(edge);
        let node = routing.to.0 as usize;
        if kept[node] {
            return Some(chain);
        }
        let next = out_edges(reference, node).iter().copied().find(|&next| {
            let next = next as usize;
            reference.edge_source_way_id(next) == way_id
                && reference.edge_source_direction(next) == direction
                && reference.routing_edge(next).to != routing.from
        })?;
        chain.push(next);
        edge = next as usize;
        if chain.len() > 1_000_000 {
            return None;
        }
    }
}

struct Chains {
    /// First and last reference edge of each edge of the dataset.
    ends: Vec<Option<(u32, u32)>>,
}

fn verify_topology(
    engine: &PreparedRoutingEngine,
    reference_engine: &PreparedRoutingEngine,
    report: &mut TopologyReport,
    examples: &mut Vec<String>,
    show: usize,
) -> Chains {
    let topology = engine.topology();
    let reference = reference_engine.topology();
    let metrics = engine.metrics_arc();
    let reference_metrics = reference_engine.metrics_arc();
    report.nodes = topology.nodes.len();
    report.reference_nodes = reference.nodes.len();
    report.edges = topology.edge_count();
    report.reference_edges = reference.edge_count();

    let mut reference_nodes_at = HashMap::<(u64, u64), Vec<u32>>::new();
    for (index, node) in reference.nodes.iter().enumerate() {
        reference_nodes_at
            .entry(coordinate_key(node.lon(), node.lat()))
            .or_default()
            .push(index as u32);
    }
    let kept_coordinates = topology
        .nodes
        .iter()
        .map(|node| coordinate_key(node.lon(), node.lat()))
        .collect::<HashSet<_>>();
    let kept = reference
        .nodes
        .iter()
        .map(|node| kept_coordinates.contains(&coordinate_key(node.lon(), node.lat())))
        .collect::<Vec<_>>();
    report.nodes_without_reference = topology
        .nodes
        .iter()
        .filter(|node| !reference_nodes_at.contains_key(&coordinate_key(node.lon(), node.lat())))
        .count();

    let mut covered = vec![0_u8; reference.edge_count()];
    let mut ends = vec![None; topology.edge_count()];
    let note = |examples: &mut Vec<String>, count: usize, text: String| {
        if count <= show {
            examples.push(text);
        }
    };
    for edge in 0..topology.edge_count() {
        let routing = topology.routing_edge(edge);
        let from = &topology.nodes[routing.from.0 as usize];
        let to = &topology.nodes[routing.to.0 as usize];
        let to_key = coordinate_key(to.lon(), to.lat());
        let way_id = topology.edge_source_way_id(edge);
        let direction = topology.edge_source_direction(edge);
        let length = f64::from(routing.length_m);
        let mut found: Option<Vec<u32>> = None;
        let tails = reference_nodes_at
            .get(&coordinate_key(from.lon(), from.lat()))
            .map(Vec::as_slice)
            .unwrap_or_default();
        // Several chains of one way can leave a node (a loop). The polyline
        // tells them apart: take the chain nearest to it.
        let line = topology
            .edge_points(edge)
            .map(|point| (point.lon, point.lat))
            .collect::<Vec<_>>();
        let mut found_distance = f64::INFINITY;
        for &tail in tails {
            for &first in out_edges(reference, tail as usize) {
                if reference.edge_source_way_id(first as usize) != way_id
                    || reference.edge_source_direction(first as usize) != direction
                {
                    continue;
                }
                let Some(chain) = walk_chain(reference, &kept, first, way_id, direction) else {
                    continue;
                };
                let last =
                    reference.routing_edge(*chain.last().expect("a chain has an edge") as usize);
                let head = &reference.nodes[last.to.0 as usize];
                if coordinate_key(head.lon(), head.lat()) != to_key {
                    continue;
                }
                let chain_line = chain_points(reference, &chain);
                let distance = directed_distance(&chain_line, &line)
                    .max(directed_distance(&line, &chain_line));
                if distance < found_distance {
                    found_distance = distance;
                    found = Some(chain);
                }
            }
        }
        let Some(chain) = found else {
            report.edges_without_chain += 1;
            note(
                examples,
                report.edges_without_chain,
                format!(
                    "no chain: edge {edge} of way {way_id} from ({:.7}, {:.7})",
                    from.lon(),
                    from.lat()
                ),
            );
            continue;
        };
        ends[edge] = Some((chain[0], *chain.last().expect("a chain has an edge")));
        for &part in &chain {
            covered[part as usize] = covered[part as usize].saturating_add(1);
        }

        // Sums.
        let sum = |value: &dyn Fn(usize) -> f64| {
            chain.iter().map(|&part| value(part as usize)).sum::<f64>()
        };
        let chain_length = sum(&|part| f64::from(reference.routing_edge(part).length_m));
        report.max_length_difference_m = report
            .max_length_difference_m
            .max((chain_length - length).abs());
        let chain_ascent = sum(&|part| f64::from(reference.edge_ascent_m(part)));
        report.max_ascent_difference_m = report
            .max_ascent_difference_m
            .max((chain_ascent - f64::from(topology.edge_ascent_m(edge))).abs());
        let metric = &metrics.edge_metrics[edge];
        let chain_usable = chain.iter().all(|&part| {
            reference_metrics.edge_metrics[part as usize]
                .generalized_cost()
                .is_some()
        });
        match (metric.generalized_cost(), chain_usable) {
            (Some(cost), true) => {
                let chain_cost = sum(&|part| {
                    reference_metrics.edge_metrics[part]
                        .generalized_cost()
                        .unwrap_or_default()
                });
                let chain_time = sum(&|part| {
                    reference_metrics.edge_metrics[part]
                        .travel_time_s()
                        .unwrap_or_default()
                });
                report.max_cost_difference =
                    report.max_cost_difference.max((chain_cost - cost).abs());
                report.max_travel_time_difference_s = report
                    .max_travel_time_difference_s
                    .max((chain_time - metric.travel_time_s().unwrap_or_default()).abs());
            }
            (None, false) => {}
            _ => {
                report.usability_differences += 1;
                note(
                    examples,
                    report.usability_differences,
                    format!("usable on one dataset only: edge {edge} of way {way_id}"),
                );
            }
        }

        // Geometry.
        report.interior_points += line.len() - 2;
        report.max_hausdorff_m = report.max_hausdorff_m.max(found_distance);
        // Each removed node lies on the piece between the two polyline
        // points around it. Its place there, as a share of the edge, is
        // compared with the share of the length before it.
        let shape = topology.edge_points(edge).collect::<Vec<_>>();
        let mut piece = 0;
        let mut along = 0.0;
        for &part in &chain[..chain.len() - 1] {
            along += f64::from(reference.routing_edge(part as usize).length_m);
            let node = &reference.nodes[reference.routing_edge(part as usize).to.0 as usize];
            let here = (node.lon(), node.lat());
            if piece + 2 < shape.len() {
                let next = (shape[piece + 1].lon, shape[piece + 1].lat);
                let (x, y) = local(here, next);
                if x.hypot(y) <= QUANTISATION_M {
                    piece += 1;
                    continue;
                }
            }
            let (from, to) = (shape[piece], shape[piece + 1]);
            let (ax, ay) = local(here, (from.lon, from.lat));
            let (bx, by) = local(here, (to.lon, to.lat));
            let (dx, dy) = (bx - ax, by - ay);
            let length_sq = dx * dx + dy * dy;
            let t = if length_sq > 0.0 {
                (-(ax * dx + ay * dy) / length_sq).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let share = from.share + (to.share - from.share) * t;
            report.max_along_shift_m = report
                .max_along_shift_m
                .max((share * chain_length - along).abs());
        }
    }
    report.reference_edges_not_covered_once = covered.iter().filter(|&&count| count != 1).count();

    // Turns: the edges a route may continue onto are the same.
    let first_of = ends
        .iter()
        .map(|ends| ends.map(|(first, _)| first))
        .collect::<Vec<_>>();
    for (edge, ends) in ends.iter().enumerate() {
        let Some((_, last)) = *ends else {
            continue;
        };
        let mut here = transitions(topology, edge)
            .iter()
            .filter_map(|&next| first_of[next as usize])
            .collect::<Vec<_>>();
        let mut there = transitions(reference, last as usize).to_vec();
        here.sort_unstable();
        there.sort_unstable();
        if here != there || here.len() != transitions(topology, edge).len() {
            report.edges_with_other_transitions += 1;
            note(
                examples,
                report.edges_with_other_transitions,
                format!(
                    "other turns: edge {edge} of way {}",
                    topology.edge_source_way_id(edge)
                ),
            );
        }
    }
    Chains { ends }
}

fn chain_points(reference: &TopologyBundle, chain: &[u32]) -> Vec<(f64, f64)> {
    let mut points = Vec::with_capacity(chain.len() + 1);
    let first = reference.routing_edge(chain[0] as usize);
    let node = &reference.nodes[first.from.0 as usize];
    points.push((node.lon(), node.lat()));
    for &part in chain {
        let node = &reference.nodes[reference.routing_edge(part as usize).to.0 as usize];
        points.push((node.lon(), node.lat()));
    }
    points
}

#[allow(clippy::too_many_arguments)]
fn compare_routes(
    engine: &PreparedRoutingEngine,
    reference: &PreparedRoutingEngine,
    rows: &[CorpusRow],
    noise_cost: f64,
    search_rounding: bool,
    bound_m: f64,
    off_junction_bound_m: f64,
    label: &str,
    show: usize,
    examples: &mut Vec<String>,
) -> RouteGroupReport {
    let mut report = RouteGroupReport {
        requests: rows.len(),
        bound_m,
        ..RouteGroupReport::default()
    };
    let mut distance_differences = Vec::new();
    for row in rows {
        // The edge path, which the rounding bound needs, comes with the
        // geometry.
        let request = route_request(
            row,
            if search_rounding {
                ReturnGeometry::Full
            } else {
                ReturnGeometry::None
            },
        );
        match (
            engine.execute_route(&request),
            reference.execute_route(&request),
        ) {
            (Ok(here), Ok(there)) => {
                report.routed += 1;
                let cost = (here.summary.total_generalized_cost
                    - there.summary.total_generalized_cost)
                    .abs();
                let distance = here
                    .summary
                    .total_distance_m
                    .abs_diff(there.summary.total_distance_m) as f64;
                let time =
                    (here.summary.total_travel_time_s - there.summary.total_travel_time_s).abs();
                report.max_cost_difference = report.max_cost_difference.max(cost);
                report.max_distance_difference_m = report.max_distance_difference_m.max(distance);
                report.max_time_difference_s = report.max_time_difference_s.max(time);
                distance_differences.push(distance);
                let mut noted = false;
                let rounding = if search_rounding {
                    (here.edge_path.len() + there.edge_path.len()) as f64 / 2048.0
                } else {
                    0.0
                };
                // A junction the profile cannot start or end at snaps to
                // the nearest edge it can use. Such a route is one between
                // coordinates and is held to the distance bound.
                let off_junction = search_rounding
                    && [
                        &here.origin,
                        &here.destination,
                        &there.origin,
                        &there.destination,
                    ]
                    .iter()
                    .any(|point| point.snap_distance_m > 0.01);
                let bound_m = if off_junction {
                    report.not_at_a_junction += 1;
                    off_junction_bound_m
                } else {
                    bound_m
                };
                if !off_junction && cost > noise_cost + rounding {
                    report.cost_differences += 1;
                    noted = report.cost_differences <= show;
                }
                let moved = |here: &netweevil_query::SnappedPoint,
                             there: &netweevil_query::SnappedPoint| {
                    let (x, y) = local(
                        (there.snapped_lon, there.snapped_lat),
                        (here.snapped_lon, here.snapped_lat),
                    );
                    x.hypot(y)
                };
                if moved(&here.origin, &there.origin) > bound_m / 2.0
                    || moved(&here.destination, &there.destination) > bound_m / 2.0
                {
                    report.snapped_elsewhere += 1;
                } else if distance > bound_m {
                    report.beyond_bound += 1;
                    noted |= report.beyond_bound <= show;
                }
                if noted {
                    examples.push(format!(
                        "{label}: {} ({:.7}, {:.7}) -> ({:.7}, {:.7}) cost {:.4} / {:.4}, distance {} / {} m",
                        row.id,
                        row.source_lon,
                        row.source_lat,
                        row.target_lon,
                        row.target_lat,
                        here.summary.total_generalized_cost,
                        there.summary.total_generalized_cost,
                        here.summary.total_distance_m,
                        there.summary.total_distance_m,
                    ));
                }
            }
            (Err(_), Err(_)) => report.failed_alike += 1,
            (here, _) => {
                let count = if here.is_ok() {
                    report.routed_on_dataset_only += 1;
                    report.routed_on_dataset_only
                } else {
                    report.routed_on_reference_only += 1;
                    report.routed_on_reference_only
                };
                if count <= show {
                    examples.push(format!(
                        "{label}: {} ({:.7}, {:.7}) -> ({:.7}, {:.7}) routed on {} only",
                        row.id,
                        row.source_lon,
                        row.source_lat,
                        row.target_lon,
                        row.target_lat,
                        if here.is_ok() {
                            "the compacted dataset"
                        } else {
                            "the reference"
                        }
                    ));
                }
            }
        }
    }
    distance_differences.sort_by(f64::total_cmp);
    report.median_distance_difference_m = percentile(&distance_differences, 0.5);
    report.p99_distance_difference_m = percentile(&distance_differences, 0.99);
    report
}

/// Area of a GeoJSON Polygon or MultiPolygon in square metres.
fn geojson_area_m2(geometry: &serde_json::Value) -> f64 {
    fn ring_area(ring: &serde_json::Value) -> f64 {
        let points = ring
            .as_array()
            .map(|points| {
                points
                    .iter()
                    .filter_map(|point| Some((point.get(0)?.as_f64()?, point.get(1)?.as_f64()?)))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let Some(&origin) = points.first() else {
            return 0.0;
        };
        let mut doubled = 0.0;
        for pair in points.windows(2) {
            let (ax, ay) = local(origin, pair[0]);
            let (bx, by) = local(origin, pair[1]);
            doubled += ax * by - bx * ay;
        }
        (doubled / 2.0).abs()
    }
    fn polygon_area(polygon: &serde_json::Value) -> f64 {
        let rings = polygon.as_array().map(Vec::as_slice).unwrap_or_default();
        let outer = rings.first().map(ring_area).unwrap_or_default();
        outer - rings.iter().skip(1).map(ring_area).sum::<f64>()
    }
    match geometry.get("type").and_then(serde_json::Value::as_str) {
        Some("Polygon") => polygon_area(&geometry["coordinates"]),
        Some("MultiPolygon") => geometry["coordinates"]
            .as_array()
            .map(|polygons| polygons.iter().map(polygon_area).sum())
            .unwrap_or_default(),
        _ => 0.0,
    }
}

pub(crate) fn verify_junction(paths: &WorkspacePaths, args: VerifyJunctionArgs) -> Result<()> {
    let manifest = read_dataset_manifest(paths, &args.dataset)
        .with_context(|| format!("reading dataset manifest for '{}'", args.dataset))?;
    let compaction = manifest
        .compaction
        .as_ref()
        .filter(|compaction| !compaction.mode.is_tolerance())
        .with_context(|| {
            format!(
                "dataset '{}' was not imported with `--compact=junction`",
                args.dataset
            )
        })?;
    let loaded = load_engine(
        paths,
        &args.dataset,
        &args.profile,
        EngineChoice::Accelerated,
    )?;
    let reference = load_engine(
        paths,
        &args.reference,
        &args.profile,
        EngineChoice::Accelerated,
    )?
    .engine;
    let engine = loaded.engine;
    let mut examples = Vec::new();

    let mut topology = TopologyReport {
        tolerance_m: compaction.tolerance_m,
        recorded_max_along_shift_m: compaction.max_along_shift_m,
        ..TopologyReport::default()
    };
    eprintln!("[verify] walking {} edges", engine.topology().edge_count());
    let chains = verify_topology(&engine, &reference, &mut topology, &mut examples, args.show);
    drop(chains.ends);

    // Junctions a route of this profile can start and end at.
    let mut usable_nodes = Vec::new();
    {
        let network = engine.topology();
        let mut usable = vec![false; network.nodes.len()];
        for edge in 0..network.edge_count() {
            if engine.is_routable_edge(edge) {
                let routing = network.routing_edge(edge);
                usable[routing.from.0 as usize] = true;
                usable[routing.to.0 as usize] = true;
            }
        }
        usable_nodes.extend((0..usable.len()).filter(|&node| usable[node]));
    }
    if usable_nodes.is_empty() {
        bail!("the profile can use no edge of dataset '{}'", args.dataset);
    }
    let mut random = SplitMix64::new(args.seed);
    let pick = |random: &mut SplitMix64, jitter_m: f64| {
        let node = &engine.topology().nodes
            [usable_nodes[(random.next_u64() % usable_nodes.len() as u64) as usize]];
        if jitter_m > 0.0 {
            offset_point(
                (node.lon(), node.lat()),
                random.next_range(0.0, std::f64::consts::TAU),
                random.next_range(0.0, jitter_m),
            )
        } else {
            (node.lon(), node.lat())
        }
    };
    let pairs = |random: &mut SplitMix64, prefix: &str, jitter_m: f64| {
        (0..args.random)
            .map(|index| {
                let source = pick(random, jitter_m);
                let target = pick(random, jitter_m);
                CorpusRow {
                    id: format!("{prefix}{index}"),
                    source_lon: source.0,
                    source_lat: source.1,
                    target_lon: target.0,
                    target_lat: target.1,
                    bucket: Bucket::Short,
                }
            })
            .collect::<Vec<_>>()
    };
    let junction_rows = pairs(&mut random, "junction", 0.0);
    let mut coordinate_rows = pairs(&mut random, "coordinate", args.jitter_m);
    for path in &args.corpus {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("corpus");
        for mut row in read_corpus(path)? {
            row.id = format!("{stem}:{}", row.id);
            coordinate_rows.push(row);
        }
    }

    // A snapped place moves by at most the tolerance across the road and by
    // the tolerance plus the recorded shift along it, at each end.
    let bound_m =
        2.0 * (2.0 * compaction.tolerance_m + compaction.max_along_shift_m) + 2.0 * QUANTISATION_M;
    eprintln!("[verify] {} routes between junctions", junction_rows.len());
    let junction_routes = compare_routes(
        &engine,
        &reference,
        &junction_rows,
        args.noise_cost,
        true,
        f64::INFINITY,
        bound_m,
        "junctions",
        args.show,
        &mut examples,
    );
    eprintln!(
        "[verify] {} routes between coordinates",
        coordinate_rows.len()
    );
    let coordinate_routes = compare_routes(
        &engine,
        &reference,
        &coordinate_rows,
        f64::INFINITY,
        false,
        bound_m,
        bound_m,
        "coordinates",
        args.show,
        &mut examples,
    );

    // Guidance text.
    let mut guidance = GuidanceReport::default();
    if args.guidance > 0 {
        let names = crate::analyze::load_edge_name_bundle(paths, &args.dataset)?;
        let reference_names = crate::analyze::load_edge_name_bundle(paths, &args.reference)?;
        let options = DirectionsOptions::default();
        for row in junction_rows.iter().take(args.guidance) {
            guidance.routes += 1;
            let request = route_request(row, ReturnGeometry::Full);
            let text = |engine: &PreparedRoutingEngine, names| {
                engine
                    .execute_directions(
                        &request,
                        DirectionsContext::new(names),
                        &options,
                        EngineMode::Auto,
                    )
                    .ok()
                    .map(|result| {
                        result
                            .maneuvers
                            .into_iter()
                            .map(|maneuver| maneuver.instruction)
                            .collect::<Vec<_>>()
                    })
            };
            match (text(&engine, &names), text(&reference, &reference_names)) {
                (Some(here), Some(there)) if here == there => guidance.same_text += 1,
                (Some(here), Some(there)) => {
                    guidance.different_text += 1;
                    if guidance.different_text <= args.show {
                        let at = here
                            .iter()
                            .zip(&there)
                            .position(|(here, there)| here != there)
                            .unwrap_or(here.len().min(there.len()));
                        examples.push(format!(
                            "guidance: {} ({:.7}, {:.7}) -> ({:.7}, {:.7}) step {at}: {:?} / {:?}",
                            row.id,
                            row.source_lon,
                            row.source_lat,
                            row.target_lon,
                            row.target_lat,
                            here.get(at),
                            there.get(at)
                        ));
                    }
                }
                (None, None) => guidance.failed += 1,
                (here, _) => {
                    guidance.on_one_only += 1;
                    if guidance.on_one_only <= args.show {
                        examples.push(format!(
                            "guidance: {} ({:.7}, {:.7}) -> ({:.7}, {:.7}) on {} only",
                            row.id,
                            row.source_lon,
                            row.source_lat,
                            row.target_lon,
                            row.target_lat,
                            if here.is_some() {
                                "the compacted dataset"
                            } else {
                                "the reference"
                            }
                        ));
                    }
                }
            }
        }
    }

    // Service areas.
    let mut service_areas = ServiceAreaReport {
        origins: junction_rows.len().min(args.service_areas),
        threshold_s: args.service_area_s,
        ..ServiceAreaReport::default()
    };
    for (mode, group) in [
        (
            ServiceAreaBoundaryMode::CutAtBoundary,
            &mut service_areas.cut_at_boundary,
        ),
        (ServiceAreaBoundaryMode::Overlap, &mut service_areas.overlap),
    ] {
        let mut area_sum = 0.0;
        for row in junction_rows.iter().take(args.service_areas) {
            let mut request =
                service_area_request(row, args.service_area_s, ServiceAreaBenchOutput::Polygon);
            request.boundary_mode = mode;
            let measure = |engine: &PreparedRoutingEngine| {
                let result = engine.execute_service_area(&request).ok()?;
                let area = result
                    .features
                    .iter()
                    .filter_map(|feature| feature.geometry.as_ref())
                    .map(geojson_area_m2)
                    .sum::<f64>();
                Some(area)
            };
            if let (Some(here), Some(there)) = (measure(&engine), measure(&reference))
                && there > 0.0
            {
                group.compared += 1;
                let area = (here - there).abs() / there;
                area_sum += area;
                group.max_area_difference_share = group.max_area_difference_share.max(area);
            }
        }
        if group.compared > 0 {
            group.mean_area_difference_share = area_sum / group.compared as f64;
        }
    }

    let report = JunctionReport {
        dataset: args.dataset.clone(),
        reference: args.reference.clone(),
        profile_id: loaded.profile_id,
        seed: args.seed,
        topology,
        junction_routes,
        coordinate_routes,
        guidance,
        service_areas,
        examples,
    };
    let t = &report.topology;
    println!(
        "junction compaction check: {} against {} / {}",
        report.dataset, report.reference, report.profile_id
    );
    println!(
        "  nodes {} of {}   directed edges {} of {}   interior points {}",
        t.nodes, t.reference_nodes, t.edges, t.reference_edges, t.interior_points
    );
    println!(
        "  nodes without a reference node {}   edges without a chain {}   reference edges not replaced once {}   edges with other turns {}   usable on one only {}",
        t.nodes_without_reference,
        t.edges_without_chain,
        t.reference_edges_not_covered_once,
        t.edges_with_other_transitions,
        t.usability_differences
    );
    println!(
        "  largest difference from the chain sum: length {:.6} m, ascent {:.6} m, travel time {:.6} s, cost {:.6}",
        t.max_length_difference_m,
        t.max_ascent_difference_m,
        t.max_travel_time_difference_s,
        t.max_cost_difference
    );
    println!(
        "  largest distance between polyline and chain {:.3} m (tolerance {} m)   largest shift along an edge {:.3} m (recorded {:.3} m)",
        t.max_hausdorff_m, t.tolerance_m, t.max_along_shift_m, t.recorded_max_along_shift_m
    );
    for (name, group) in [
        ("junctions", &report.junction_routes),
        ("coordinates", &report.coordinate_routes),
    ] {
        println!(
            "  routes between {name}: {} requests, {} routed, {} failed alike, {} routed on the compacted dataset only, {} on the reference only",
            group.requests,
            group.routed,
            group.failed_alike,
            group.routed_on_dataset_only,
            group.routed_on_reference_only
        );
        println!(
            "    largest difference: cost {:.6}, distance {:.3} m, time {:.3} s   distance median {:.3} m, p99 {:.3} m",
            group.max_cost_difference,
            group.max_distance_difference_m,
            group.max_time_difference_s,
            group.median_distance_difference_m,
            group.p99_distance_difference_m
        );
        if group.bound_m.is_finite() {
            println!(
                "    an end snaps to another place: {}   others beyond the bound of {:.2} m: {}",
                group.snapped_elsewhere, group.bound_m, group.beyond_bound
            );
        } else {
            println!(
                "    cost differs by more than {} and the rounding of the search: {}   not at a junction for the profile: {}, of them snapping to another place: {}, others beyond the bound: {}",
                args.noise_cost,
                group.cost_differences,
                group.not_at_a_junction,
                group.snapped_elsewhere,
                group.beyond_bound
            );
        }
    }
    println!(
        "  guidance: {} routes, {} with the same text, {} with other text, {} on one dataset only, {} failed alike",
        report.guidance.routes,
        report.guidance.same_text,
        report.guidance.different_text,
        report.guidance.on_one_only,
        report.guidance.failed
    );
    for (name, group) in [
        ("cut at the limit", &report.service_areas.cut_at_boundary),
        ("whole edges", &report.service_areas.overlap),
    ] {
        println!(
            "  service areas of {} s, {name}: {} compared, area differs by {:.3} % on average (at most {:.3} %)",
            report.service_areas.threshold_s,
            group.compared,
            group.mean_area_difference_share * 100.0,
            group.max_area_difference_share * 100.0
        );
    }
    for example in &report.examples {
        println!("    {example}");
    }
    if let Some(path) = &args.json {
        write_json(path, &report)?;
        println!("report written to {}", path.display());
    }

    let t = &report.topology;
    let mut failures = Vec::new();
    if t.nodes_without_reference > 0
        || t.edges_without_chain > 0
        || t.reference_edges_not_covered_once > 0
        || t.edges_with_other_transitions > 0
        || t.usability_differences > 0
    {
        failures.push("the junction topology differs from the reference".to_owned());
    }
    if t.max_length_difference_m > 1e-3 {
        failures.push("edge lengths are not the sums of their chains".to_owned());
    }
    if t.max_hausdorff_m > t.tolerance_m + QUANTISATION_M {
        failures.push("an edge polyline is farther from its chain than the tolerance".to_owned());
    }
    if report.junction_routes.cost_differences > 0
        || report.junction_routes.routed_on_reference_only > 0
    {
        failures.push(format!(
            "{} routes between junctions differ in cost and {} are routed on the reference only",
            report.junction_routes.cost_differences,
            report.junction_routes.routed_on_reference_only
        ));
    }
    if report.coordinate_routes.beyond_bound + report.junction_routes.beyond_bound > 0 {
        failures.push(format!(
            "{} routes between coordinates differ by more than the bound",
            report.coordinate_routes.beyond_bound + report.junction_routes.beyond_bound
        ));
    }
    if !failures.is_empty() {
        bail!("{}", failures.join("; "));
    }
    Ok(())
}
