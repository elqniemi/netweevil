//! Barebones routes: status, travel time, distance, generalized cost and an
//! optional encoded polyline, without the detail of a [`RouteResult`].
//!
//! A barebones route runs the same snapping, hierarchy search, unpacking and
//! candidate selection as a static [`PreparedRoutingEngine::execute_route`]
//! with default options, so its numbers equal the summary of that route bit
//! for bit. It skips the path analysis, node and edge paths, segment rows,
//! breakdowns, annotations, alternatives, diagnostics and the snapped point
//! records. Unpacking is not skipped: the totals sum the original
//! floating-point edge costs of the unpacked edges, and the multi-edge turn
//! restriction check needs the edges too.

use anyhow::{Result, bail};
use netweevil_core::TopologyBundle;
use netweevil_core::progress;
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};

use crate::*;

/// Geometry of a barebones route.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarebonesGeometry {
    #[default]
    None,
    /// Encoded polyline, 5 decimal places.
    Polyline5,
    /// Encoded polyline, 6 decimal places.
    Polyline6,
}

impl BarebonesGeometry {
    fn precision(self) -> Option<u32> {
        match self {
            Self::None => None,
            Self::Polyline5 => Some(5),
            Self::Polyline6 => Some(6),
        }
    }
}

/// One static route between two `[lon, lat]` points.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BarebonesRouteRequest {
    pub origin: [f64; 2],
    pub destination: [f64; 2],
    #[serde(default = "default_snap_max_distance_m")]
    pub snap_max_distance_m: f64,
    #[serde(default)]
    pub geometry: BarebonesGeometry,
}

/// Static routes for `[origin_lon, origin_lat, destination_lon,
/// destination_lat]` pairs, answered as flat arrays in pair order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BarebonesBatchRequest {
    pub pairs: Vec<[f64; 4]>,
    #[serde(default = "default_snap_max_distance_m")]
    pub snap_max_distance_m: f64,
    #[serde(default)]
    pub geometry: BarebonesGeometry,
}

fn default_snap_max_distance_m() -> f64 {
    SnapOptions::default().max_distance_m
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BarebonesStatus {
    Ok,
    /// Both points snapped, but no legal route connects them.
    NoRoute,
    /// A point has no routable edge or node within `snap_max_distance_m`.
    NoSnap,
}

/// Totals of a barebones route. The values are absent unless `status` is
/// `ok`; `geometry` is present only when requested.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BarebonesRoute {
    pub status: BarebonesStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub travel_time_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance_m: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generalized_cost: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<String>,
}

impl BarebonesRoute {
    fn without_route(status: BarebonesStatus) -> Self {
        Self {
            status,
            travel_time_s: None,
            distance_m: None,
            generalized_cost: None,
            geometry: None,
        }
    }
}

/// Barebones routes in pair order: entry `i` of each array belongs to pair
/// `i`. Values are `null` unless the status is `ok`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct BarebonesBatchResult {
    pub status: Vec<BarebonesStatus>,
    pub travel_time_s: Vec<Option<f64>>,
    pub distance_m: Vec<Option<u64>>,
    pub generalized_cost: Vec<Option<f64>>,
    /// Present only when geometry was requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<Vec<Option<String>>>,
}

impl BarebonesRouteRequest {
    /// The barebones form of a full route request. Fails for options that
    /// barebones routes do not support: anything that changes the route
    /// (time, scenarios, avoid sets, vehicles, failure modes, connectivity
    /// policies, snap filters and constraints, elevations, alternatives,
    /// constraints, Pareto routes) or asks for detail beyond geometry.
    /// `full` and `segments` geometry become a 6-digit polyline.
    pub fn from_route_request(request: &RouteRequest) -> Result<Self> {
        let mut unsupported = Vec::new();
        if request.origin.z.is_some() || request.destination.z.is_some() {
            unsupported.push("origin.z/destination.z");
        }
        let snap = SnapOptions {
            max_distance_m: request.snap.max_distance_m,
            ..SnapOptions::default()
        };
        if request.snap != snap {
            unsupported.push("snap options other than max_distance_m");
        }
        if request.connectivity != ConnectivityPolicy::default() {
            unsupported.push("connectivity");
        }
        if request.fallback != FallbackPolicy::default() {
            unsupported.push("fallback");
        }
        if request.alternatives.max_routes > 1 {
            unsupported.push("alternatives");
        }
        let temporal = TemporalRequestOptions {
            traffic: request.temporal.traffic,
            // The budget changes how a batch runs, not what a route is.
            memory_budget: request.temporal.memory_budget,
            ..TemporalRequestOptions::default()
        };
        if request.temporal != temporal {
            unsupported.push(
                "departure_time, arrive_by, scenario, holidays, overlays, avoid, vehicle, constraints and pareto",
            );
        }
        let returns = netweevil_profile::ReturnConfig {
            geometry: request.returns.geometry,
            ..Default::default()
        };
        if request.returns != returns {
            unsupported.push("returns other than geometry");
        }
        if !unsupported.is_empty() {
            bail!(
                "barebones routes support static routes only; remove {}",
                unsupported.join(", ")
            );
        }
        Ok(Self {
            origin: [request.origin.lon, request.origin.lat],
            destination: [request.destination.lon, request.destination.lat],
            snap_max_distance_m: request.snap.max_distance_m,
            geometry: match request.returns.geometry {
                netweevil_profile::ReturnGeometry::None => BarebonesGeometry::None,
                _ => BarebonesGeometry::Polyline6,
            },
        })
    }
}

impl PreparedRoutingEngine {
    /// A barebones route. Its values equal the summary of
    /// [`Self::execute_route_with_mode`] for the same points and snap
    /// distance; an unreachable or unsnappable pair is a status, not an
    /// error.
    pub fn execute_barebones_route(
        &self,
        request: &BarebonesRouteRequest,
        mode: EngineMode,
    ) -> Result<BarebonesRoute> {
        let snap = barebones_snap_options(request.snap_max_distance_m)?;
        validate_coordinate("origin", request.origin)?;
        validate_coordinate("destination", request.destination)?;
        let (graph, _) = self.routing_graph_for_mode(mode);
        let context = BarebonesContext {
            topology: self.topology(),
            metrics: self.metrics(),
            graph,
            snap,
            precision: request.geometry.precision(),
        };
        let origin = match context.snap(request.origin, true)? {
            Ok(candidates) => candidates,
            Err(status) => return Ok(BarebonesRoute::without_route(status)),
        };
        let destination = match context.snap(request.destination, false)? {
            Ok(candidates) => candidates,
            Err(status) => return Ok(BarebonesRoute::without_route(status)),
        };
        context.route(&origin, &destination)
    }

    /// Barebones routes for many pairs, computed in parallel. Each pair's
    /// values equal those of [`Self::execute_barebones_route`]; equal
    /// coordinates are snapped once.
    pub fn execute_barebones_batch(
        &self,
        request: &BarebonesBatchRequest,
        mode: EngineMode,
    ) -> Result<BarebonesBatchResult> {
        let snap = barebones_snap_options(request.snap_max_distance_m)?;
        for (index, pair) in request.pairs.iter().enumerate() {
            validate_coordinate(&format!("pairs[{index}] origin"), [pair[0], pair[1]])?;
            validate_coordinate(&format!("pairs[{index}] destination"), [pair[2], pair[3]])?;
        }
        let (graph, _) = self.routing_graph_for_mode(mode);
        let context = BarebonesContext {
            topology: self.topology(),
            metrics: self.metrics(),
            graph,
            snap,
            precision: request.geometry.precision(),
        };
        let (origin_slots, origin_points) =
            intern_points(request.pairs.iter().map(|pair| [pair[0], pair[1]]));
        let (destination_slots, destination_points) =
            intern_points(request.pairs.iter().map(|pair| [pair[2], pair[3]]));
        let snap_stage = progress::stage(
            SNAP_STAGE,
            (origin_points.len() + destination_points.len()) as u64,
        );
        let snap_all = |points: &[[f64; 2]], is_origin: bool| {
            points
                .par_iter()
                .map(|&point| {
                    snap_stage.check()?;
                    let snapped = context.snap(point, is_origin);
                    snap_stage.advance(1);
                    snapped
                })
                .collect::<Result<Vec<_>>>()
        };
        let origins = snap_all(&origin_points, true)?;
        let destinations = snap_all(&destination_points, false)?;
        drop(snap_stage);
        let routes_stage = progress::stage("routes", request.pairs.len() as u64);
        let routes = origin_slots
            .par_iter()
            .zip(destination_slots.par_iter())
            .map_init(
                || StageTicks::new(&routes_stage),
                |ticks, (&origin, &destination)| {
                    routes_stage.check()?;
                    let route = match (&origins[origin], &destinations[destination]) {
                        (Ok(origin), Ok(destination)) => context.route(origin, destination),
                        (Err(status), _) | (_, Err(status)) => {
                            Ok(BarebonesRoute::without_route(*status))
                        }
                    };
                    ticks.tick();
                    route
                },
            )
            .collect::<Result<Vec<_>>>()?;
        drop(routes_stage);

        let mut result = BarebonesBatchResult {
            status: Vec::with_capacity(routes.len()),
            travel_time_s: Vec::with_capacity(routes.len()),
            distance_m: Vec::with_capacity(routes.len()),
            generalized_cost: Vec::with_capacity(routes.len()),
            geometry: context.precision.map(|_| Vec::with_capacity(routes.len())),
        };
        for route in routes {
            result.status.push(route.status);
            result.travel_time_s.push(route.travel_time_s);
            result.distance_m.push(route.distance_m);
            result.generalized_cost.push(route.generalized_cost);
            if let Some(geometry) = result.geometry.as_mut() {
                geometry.push(route.geometry);
            }
        }
        Ok(result)
    }
}

struct BarebonesContext<'a> {
    topology: &'a TopologyBundle,
    metrics: &'a netweevil_core::CompiledProfileBundle,
    graph: &'a RoutingGraph,
    snap: SnapOptions,
    precision: Option<u32>,
}

impl BarebonesContext<'_> {
    /// Snap candidates as a static route request snaps them, or the status
    /// of a point that does not snap.
    fn snap(
        &self,
        [lon, lat]: [f64; 2],
        is_origin: bool,
    ) -> Result<Result<Vec<SnappedPoint>, BarebonesStatus>> {
        let point = LabeledPoint {
            id: if is_origin { "origin" } else { "destination" }.to_string(),
            lon,
            lat,
            z: None,
        };
        match snap_candidates_with_options(self.topology, self.graph, &point, &self.snap, is_origin)
        {
            Ok(candidates) => Ok(Ok(candidates)),
            Err(error) => failure_status(error).map(Err),
        }
    }

    fn route(
        &self,
        origin_candidates: &[SnappedPoint],
        destination_candidates: &[SnappedPoint],
    ) -> Result<BarebonesRoute> {
        let (origin, destination, path, _) = match route_between_candidates(
            self.topology,
            self.metrics,
            self.graph,
            self.snap.max_distance_m,
            &ConnectivityPolicy::default(),
            &FallbackPolicy::default(),
            origin_candidates,
            destination_candidates,
        ) {
            Ok(selected) => selected,
            Err(error) => return failure_status(error).map(BarebonesRoute::without_route),
        };
        let (distance_m, travel_time_s) = path_totals(
            self.topology,
            self.metrics,
            self.graph,
            &path.edge_indexes,
            &origin,
            &destination,
        );
        let geometry = self.precision.map(|precision| {
            let points =
                build_route_geometry(self.topology, &path.edge_indexes, &origin, &destination);
            encode_polyline(points.iter().map(|point| [point[0], point[1]]), precision)
        });
        Ok(BarebonesRoute {
            status: BarebonesStatus::Ok,
            travel_time_s: Some(travel_time_s),
            distance_m: Some(distance_m),
            // `finalize_route_path` sums the generalized cost in the order
            // that the route summary does; a strict static route adds no
            // illegal-movement penalty.
            generalized_cost: Some(path.total_generalized_cost),
            geometry,
        })
    }
}

/// Distance and travel time of a path, summed in the order and with the
/// rounding of `analyze_route_path`, so the values equal the route summary.
fn path_totals(
    topology: &TopologyBundle,
    metrics: &netweevil_core::CompiledProfileBundle,
    graph: &RoutingGraph,
    edge_indexes: &[usize],
    origin: &SnappedPoint,
    destination: &SnappedPoint,
) -> (u64, f64) {
    let mut distance_m = 0_u64;
    let mut travel_time_s = 0.0;
    let mut previous_edge_index = None;
    for (position, &edge_index) in edge_indexes.iter().enumerate() {
        let factor = edge_traversal_factor(
            edge_index,
            position == 0,
            position + 1 == edge_indexes.len(),
            origin,
            destination,
        );
        distance_m += (topology.routing_edge(edge_index).length_m as f64 * factor).round() as u64;
        travel_time_s += metrics.edge_metrics[edge_index]
            .travel_time_s()
            .unwrap_or_default()
            * factor;
        if let Some(previous_edge_index) = previous_edge_index {
            travel_time_s +=
                graph.turn_seconds_between(topology, metrics, previous_edge_index, edge_index);
        }
        previous_edge_index = Some(edge_index);
    }
    (distance_m, travel_time_s)
}

/// The status of an expected routing failure; other errors pass through.
fn failure_status(error: anyhow::Error) -> Result<BarebonesStatus> {
    let Some(failure) = analysis_failure(&error) else {
        return Err(error);
    };
    if failure
        .diagnostics
        .iter()
        .any(|diagnostic| diagnostic.code == AnalysisDiagnosticCode::SnapNoCandidate)
    {
        return Ok(BarebonesStatus::NoSnap);
    }
    if failure.outcome == AnalysisOutcome::Unreachable {
        return Ok(BarebonesStatus::NoRoute);
    }
    Err(error)
}

fn barebones_snap_options(max_distance_m: f64) -> Result<SnapOptions> {
    if !max_distance_m.is_finite() || max_distance_m < 0.0 {
        bail!("snap_max_distance_m must be a finite non-negative value");
    }
    Ok(SnapOptions {
        max_distance_m,
        ..SnapOptions::default()
    })
}

fn validate_coordinate(label: &str, [lon, lat]: [f64; 2]) -> Result<()> {
    if !(lon.is_finite() && lat.is_finite())
        || !(-180.0..=180.0).contains(&lon)
        || !(-90.0..=90.0).contains(&lat)
    {
        bail!("{label} must be a finite [lon, lat] within geographic bounds");
    }
    Ok(())
}

/// Each point's slot in the returned list of distinct points.
fn intern_points(points: impl Iterator<Item = [f64; 2]>) -> (Vec<usize>, Vec<[f64; 2]>) {
    let mut index = FxHashMap::<[u64; 2], usize>::default();
    let mut distinct = Vec::new();
    let slots = points
        .map(|point| {
            *index
                .entry([point[0].to_bits(), point[1].to_bits()])
                .or_insert_with(|| {
                    distinct.push(point);
                    distinct.len() - 1
                })
        })
        .collect();
    (slots, distinct)
}

/// Encodes `[lon, lat]` points as a polyline (latitude first) with
/// `precision` decimal places.
pub fn encode_polyline(points: impl IntoIterator<Item = [f64; 2]>, precision: u32) -> String {
    let scale = 10_f64.powi(precision as i32);
    let mut output = String::new();
    let mut previous = [0_i64; 2];
    for [lon, lat] in points {
        let current = [(lat * scale).round() as i64, (lon * scale).round() as i64];
        push_polyline_value(current[0] - previous[0], &mut output);
        push_polyline_value(current[1] - previous[1], &mut output);
        previous = current;
    }
    output
}

fn push_polyline_value(value: i64, output: &mut String) {
    let mut value = if value < 0 { !(value << 1) } else { value << 1 };
    while value >= 0x20 {
        output.push(char::from((0x20 | (value & 0x1f)) as u8 + 63));
        value >>= 5;
    }
    output.push(char::from(value as u8 + 63));
}
