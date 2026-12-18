//! Routes on a network with closed roads and certainty scores: clearly
//! different alternatives, an inventory of bridges and tunnels with a
//! status, and the bottleneck sweep that closes each structure of a route in
//! turn.
//!
//! Every search here is exact. It runs on the edge states and the transition
//! costs of the routing graph, with closed edges left out and with an extra
//! cost on scored edges, and it is directed by the lower-bound distances of
//! the hierarchy ([`OverlaySearch`]). No hierarchy is customized for a
//! closure, so a closure costs nothing to apply.

mod certainty;
mod closures;
mod output;
mod structures;
mod sweep;

use std::sync::Arc;
use std::time::Instant;

use anyhow::{Result, bail};
use netweevil_core::{EdgeNameBundle, TopologyBundle, VehicleParams};
use rustc_hash::FxHashSet;
use serde::{Deserialize, Serialize};

pub(crate) use certainty::CertaintyField;
pub use certainty::{CertaintyOptions, ScoreEntry, read_score_entries};
pub(crate) use closures::ResolvedClosures;
pub use closures::{ClosureLine, ClosurePoint, ClosureSet, StructureSelector};
pub use output::{
    bottlenecks_csv, bottlenecks_geojson, resilience_routes_geojson, structures_geojson,
};
pub use structures::{Structure, StructureIndex, StructureKind, StructureLimits};
pub use sweep::{
    BottleneckCandidates, BottleneckOutcome, BottleneckPair, BottleneckPairResult,
    BottleneckRequest, BottleneckResult, BottleneckRow, BottleneckTimings, execute_bottlenecks,
};

use crate::*;

/// How the alternatives of a request are found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResilienceAlternativeMethod {
    /// The best route, then routes that avoid the roads of the routes
    /// before them: each search makes the edges of the routes found so far
    /// more expensive.
    #[default]
    Penalty,
    /// The fastest route, the most certain route and the routes between
    /// them. Needs certainty scores.
    Tradeoff,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResilienceAlternatives {
    /// Number of routes, the best one included.
    #[serde(default = "one")]
    pub max_routes: usize,
    #[serde(default)]
    pub method: ResilienceAlternativeMethod,
    /// Largest cost of an alternative relative to the best route.
    #[serde(default = "default_max_cost_ratio")]
    pub max_cost_ratio: f64,
    /// Largest share of the length of an alternative that it may have in
    /// common with any route before it.
    #[serde(default = "default_max_shared_share")]
    pub max_shared_share: f64,
    /// Factor on the cost of the edges of each route found, for the
    /// searches after it.
    #[serde(default = "default_penalty_factor")]
    pub penalty_factor: f64,
    /// Upper limit of searches.
    #[serde(default = "default_search_attempts")]
    pub max_search_attempts: usize,
}

fn one() -> usize {
    1
}
fn default_max_cost_ratio() -> f64 {
    1.35
}
fn default_max_shared_share() -> f64 {
    0.5
}
fn default_penalty_factor() -> f64 {
    1.4
}
fn default_search_attempts() -> usize {
    16
}

impl Default for ResilienceAlternatives {
    fn default() -> Self {
        Self {
            max_routes: 1,
            method: ResilienceAlternativeMethod::default(),
            max_cost_ratio: default_max_cost_ratio(),
            max_shared_share: default_max_shared_share(),
            penalty_factor: default_penalty_factor(),
            max_search_attempts: default_search_attempts(),
        }
    }
}

impl ResilienceAlternatives {
    fn validate(&self) -> Result<()> {
        if self.max_routes == 0 || self.max_routes > 16 {
            bail!("alternatives.max_routes must be from 1 to 16");
        }
        if !(self.max_cost_ratio >= 1.0 && self.max_cost_ratio.is_finite()) {
            bail!("alternatives.max_cost_ratio must be at least 1");
        }
        if !(0.0..=1.0).contains(&self.max_shared_share) {
            bail!("alternatives.max_shared_share must be from 0 to 1");
        }
        if !(self.penalty_factor > 1.0 && self.penalty_factor <= 100.0) {
            bail!("alternatives.penalty_factor must be above 1 and at most 100");
        }
        if self.max_search_attempts == 0 || self.max_search_attempts > 200 {
            bail!("alternatives.max_search_attempts must be from 1 to 200");
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResilienceReturns {
    /// Adds the line of each route.
    #[serde(default = "yes")]
    pub geometry: bool,
    /// Adds the ids of the structures on each route, in travel order.
    #[serde(default)]
    pub structures: bool,
}

fn yes() -> bool {
    true
}

impl Default for ResilienceReturns {
    fn default() -> Self {
        Self {
            geometry: true,
            structures: false,
        }
    }
}

/// A route between two points with closures, certainty scores and
/// alternatives.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResilienceRouteRequest {
    pub route_id: String,
    pub origin: LabeledPoint,
    pub destination: LabeledPoint,
    #[serde(default)]
    pub snap: SnapOptions,
    /// Fields that replace those of the vehicle of the profile.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vehicle: Option<VehicleParams>,
    #[serde(default)]
    pub alternatives: ResilienceAlternatives,
    #[serde(default, skip_serializing_if = "ClosureSet::is_empty")]
    pub closures: ClosureSet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certainty: Option<CertaintyOptions>,
    #[serde(default)]
    pub returns: ResilienceReturns,
}

/// The section of a route with the lowest score.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WeakestSection {
    pub way_id: i64,
    pub score: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The bridge or tunnel that the section is part of.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structure_id: Option<String>,
    /// Where the route enters the section.
    pub lon: f64,
    pub lat: f64,
    /// Distance from the origin to that point along the route, in metres.
    pub position_m: f64,
}

/// What one route is in the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResilienceRouteRole {
    Best,
    Alternative,
    Fastest,
    MostCertain,
    Between,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResilienceRoute {
    /// 0 for the best route, then in the order found (penalty method) or by
    /// travel time (trade-off method).
    pub rank: u32,
    pub role: ResilienceRouteRole,
    pub travel_time_s: f64,
    pub distance_m: u64,
    /// Cost of the profile, without the cost of certainty.
    pub generalized_cost: f64,
    /// Travel time above that of route 0.
    pub extra_time_s: f64,
    /// Largest share of the length of this route that it has in common with
    /// a route of a lower rank.
    pub shared_share: f64,
    /// Product over the ways of the route of their score relative to the
    /// best score of the request. Absent without scores.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certainty: Option<f64>,
    /// The lowest score of a way of the route.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lowest_score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub weakest_section: Option<WeakestSection>,
    /// Number of bridges and tunnels on the route.
    pub structure_count: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub structure_ids: Option<Vec<String>>,
    /// `[lon, lat]` points.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub geometry: Option<Vec<[f64; 2]>>,
}

/// What the closures of a request came to.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ClosureSummary {
    /// Directed edges that the closures close.
    pub closed_edge_count: usize,
    /// Ids of the structures with a closed edge.
    pub closed_structure_ids: Vec<String>,
    /// Entries of the closures that match nothing on the network.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unmatched: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CertaintySummary {
    /// Ways with a score from the request.
    pub scored_way_count: usize,
    /// The best score of the request: route certainties are relative to it.
    pub reference_score: f64,
    pub default_score: f64,
    /// Ways below `min_score`, which no route uses.
    pub excluded_way_count: usize,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unmatched: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ResilienceTimings {
    /// Resolving closures and scores to edges.
    pub prepare_ms: f64,
    /// Snapping and searching.
    pub search_ms: f64,
    pub total_ms: f64,
    /// Route searches run.
    pub searches: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResilienceStatus {
    Ok,
    NoRoute,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResilienceRouteResult {
    pub route_id: String,
    pub status: ResilienceStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<SnappedPoint>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub destination: Option<SnappedPoint>,
    pub routes: Vec<ResilienceRoute>,
    pub closures: ClosureSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certainty: Option<CertaintySummary>,
    pub timings: ResilienceTimings,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// A request for the bridges and tunnels of a network as map features.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StructuresRequest {
    /// Which structures. Without a selector: every structure.
    #[serde(default)]
    pub select: StructureSelector,
    /// Routes that `select.scope` and `select.within_m` refer to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<ResilienceRouteRequest>,
    /// Closures besides those of `route`.
    #[serde(default, skip_serializing_if = "ClosureSet::is_empty")]
    pub closures: ClosureSet,
    /// Fields that replace those of the vehicle of the profile, for the
    /// status. Ignored when `route` is given: its vehicle applies.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vehicle: Option<VehicleParams>,
    /// Closes each returned structure on the best route of `route` alone and
    /// adds the extra travel time.
    #[serde(default)]
    pub detour: bool,
    /// Largest number of structures in the answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
}

/// Whether a vehicle can use a structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StructureStatus {
    Open,
    /// A closure of the request or of the server closes it.
    Closed,
    /// A limit of OSM (height, weight, width, length, axle load, hazardous
    /// goods) excludes the vehicle.
    NotPassable,
    /// The profile does not use it for another reason, such as access.
    NoAccess,
}

impl StructureStatus {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::Closed => "closed",
            Self::NotPassable => "not_passable",
            Self::NoAccess => "no_access",
        }
    }
}

/// One bridge or tunnel with what an operator needs to know.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructureFeature {
    pub id: String,
    pub kind: StructureKind,
    pub status: StructureStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Route number (`ref` in OSM).
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    pub way_ids: Vec<i64>,
    pub length_m: f64,
    pub road_class: netweevil_core::RoadClass,
    #[serde(flatten)]
    pub limits: StructureLimits,
    /// Ranks of the routes of the request that use the structure.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub on_routes: Vec<u32>,
    /// Distance from the origin along the best route, in metres.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position_m: Option<f64>,
    /// The lowest certainty score of a way of the structure.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub score: Option<f64>,
    /// Extra travel time of the best route without this structure;
    /// with `detour` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_time_s: Option<f64>,
    /// Whether a route is left without this structure; with `detour` only.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route_left: Option<bool>,
    pub lon: f64,
    pub lat: f64,
    /// One `[lon, lat]` line for each edge of one travel direction.
    pub lines: Vec<Vec<[f64; 2]>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StructuresResult {
    /// Structures on the network.
    pub total: usize,
    /// Structures that the selector matched, before `limit`.
    pub matched: usize,
    pub structures: Vec<StructureFeature>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub route: Option<ResilienceRouteResult>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// The closed edges and the extra edge costs of one request.
pub(crate) struct Overlay {
    pub(crate) closures: ResolvedClosures,
    /// Edges that the vehicle of the request cannot use and that of the
    /// profile can.
    pub(crate) vehicle_closed: FxHashSet<u32>,
    pub(crate) certainty: Option<CertaintyField>,
}

impl Overlay {
    pub(crate) fn closed(&self, edge: usize) -> bool {
        let edge = edge as u32;
        self.closures.edges.contains(&edge)
            || self.vehicle_closed.contains(&edge)
            || self
                .certainty
                .as_ref()
                .is_some_and(|field| field.below_floor(edge as usize))
    }

    /// The extra cost of `edge` with `weight` units of cost for each unit
    /// of hazard.
    pub(crate) fn extra(&self, edge: usize, weight: f64) -> f64 {
        match &self.certainty {
            Some(field) if weight > 0.0 => weight * field.hazard(edge),
            _ => 0.0,
        }
    }

    pub(crate) fn weight(&self) -> f64 {
        self.certainty.as_ref().map_or(0.0, |field| field.weight)
    }
}

/// One route with the edges it uses.
pub(crate) struct FoundRoute {
    pub(crate) origin: SnappedPoint,
    pub(crate) destination: SnappedPoint,
    pub(crate) path: RoutePath,
    pub(crate) summary: RouteSummary,
}

/// The engine, the structures and the names that the analyses of this module
/// work on.
pub struct ResilienceContext<'a> {
    pub(crate) engine: &'a PreparedRoutingEngine,
    pub(crate) names: Option<&'a EdgeNameBundle>,
    pub(crate) structures: Arc<StructureIndex>,
}

impl<'a> ResilienceContext<'a> {
    /// `names` is the edge-name bundle of the dataset. Without it,
    /// structures have no route number and closures by name match the names
    /// that the topology holds.
    pub fn new(engine: &'a PreparedRoutingEngine, names: Option<&'a EdgeNameBundle>) -> Self {
        Self {
            engine,
            names,
            structures: engine.structure_index(),
        }
    }

    pub fn structures(&self) -> &StructureIndex {
        &self.structures
    }

    pub(crate) fn topology(&self) -> &'a TopologyBundle {
        self.engine.topology()
    }

    pub(crate) fn graph(&self) -> &'a RoutingGraph {
        self.engine.routing_graph_for_mode(EngineMode::Auto).0
    }

    /// The warning for a dataset without bridge and tunnel flags.
    pub(crate) fn structure_warning(&self) -> Option<String> {
        self.structures.is_empty().then(|| {
            "this dataset has no bridge or tunnel flags: import it again with this version"
                .to_string()
        })
    }

    /// The overlay of a request: its closures, the edges that its vehicle
    /// cannot use, and its scores.
    pub(crate) fn overlay(
        &self,
        closures: &ClosureSet,
        vehicle: Option<&VehicleParams>,
        certainty: Option<&CertaintyOptions>,
    ) -> Result<Overlay> {
        let closures = closures.resolve(self)?;
        let vehicle_closed = match crate::vehicle::resolve_request_vehicle(
            self.topology(),
            self.engine.metrics(),
            vehicle,
        )? {
            crate::vehicle::VehicleChange::Unchanged => FxHashSet::default(),
            crate::vehicle::VehicleChange::Excludes(edges) => edges.into_iter().collect(),
            crate::vehicle::VehicleChange::Replaces { .. } => bail!(
                "the vehicle of the request can pass limits that exclude the vehicle of the \
                 profile; these analyses only add limits. Compile a profile with the smaller \
                 vehicle"
            ),
        };
        let certainty = certainty
            .map(|options| CertaintyField::resolve(self, options))
            .transpose()?;
        Ok(Overlay {
            closures,
            vehicle_closed,
            certainty,
        })
    }

    /// Whether the profile, with the vehicle of the request, can use
    /// `structure`, and whether `overlay` closes it.
    pub(crate) fn status(&self, structure: &Structure, overlay: &Overlay) -> StructureStatus {
        let metrics = self.engine.metrics();
        if structure
            .edges
            .iter()
            .any(|edge| overlay.closures.edges.contains(edge))
        {
            return StructureStatus::Closed;
        }
        if structure.edges.iter().any(|&edge| {
            metrics.vehicle.position(edge as usize).is_some()
                || overlay.vehicle_closed.contains(&edge)
        }) {
            return StructureStatus::NotPassable;
        }
        if structure.edges.iter().all(|&edge| {
            metrics.edge_metrics[edge as usize]
                .generalized_cost()
                .is_none()
        }) {
            return StructureStatus::NoAccess;
        }
        StructureStatus::Open
    }
}

/// The candidates of one end of a pair that are on the same piece of road,
/// with the seeds of all of them.
struct Attachment {
    candidates: Vec<SnappedPoint>,
}

fn attachments(candidates: Vec<SnappedPoint>) -> Vec<Attachment> {
    let mut groups: Vec<Attachment> = Vec::new();
    for candidate in candidates {
        match groups
            .iter_mut()
            .find(|group| same_physical_attachment(&group.candidates[0], &candidate))
        {
            Some(group) => group.candidates.push(candidate),
            None => groups.push(Attachment {
                candidates: vec![candidate],
            }),
        }
    }
    groups
}

/// Attachments of one end that a search tries, nearest first: every
/// candidate of the snap. With main roads only, the nearest roads are often
/// short pieces that lead nowhere; a pair with such a piece is given up
/// after a few edges (see [`destination_cut_off`]).
const MAX_ATTACHMENTS: usize = 8;

/// Edges that [`PairSearch::destination_cut_off`] visits at most.
const CUT_OFF_PROBE_EDGES: usize = 4096;

/// Whether the closed edges cut the destination off from the origin within
/// a few edges: every way into the edges of the destination ends nearby, and
/// the origin is not inside. A search for such a pair would visit the whole
/// network before it gives up, so this looks backwards from the destination
/// first, over at most [`CUT_OFF_PROBE_EDGES`] edges. Turn restrictions are
/// left out, which only makes the visited set larger.
fn destination_cut_off(
    graph: &RoutingGraph,
    origin_seeds: &[(usize, f64)],
    destination_edges: &[usize],
    closed: &dyn Fn(usize) -> bool,
) -> bool {
    let mut visited = FxHashSet::default();
    let mut queue = Vec::new();
    for &edge in destination_edges {
        if !closed(edge) && visited.insert(edge) {
            queue.push(edge);
        }
    }
    while let Some(edge) = queue.pop() {
        for slot in graph.reverse_transition_range(edge) {
            let previous = graph.reverse_transition_edges[slot] as usize;
            if closed(previous) || !visited.insert(previous) {
                continue;
            }
            if visited.len() > CUT_OFF_PROBE_EDGES {
                return false;
            }
            queue.push(previous);
        }
    }
    !origin_seeds
        .iter()
        .any(|&(edge, _)| !closed(edge) && visited.contains(&edge))
}

/// The search state of one origin and destination attachment: what stays
/// the same when more edges are closed.
pub(crate) struct PairSearch<'a> {
    context: &'a ResilienceContext<'a>,
    origins: Vec<SnappedPoint>,
    destinations: Vec<SnappedPoint>,
    origin_seeds: Vec<(usize, f64)>,
    /// Edges that the destination is on.
    destination_edges: Vec<usize>,
    /// Edges that the origin and the destination are attached to.
    attachment_edges: Vec<u32>,
    search: OverlaySearch<'a>,
    pub(crate) searches: usize,
}

impl<'a> PairSearch<'a> {
    fn new(
        context: &'a ResilienceContext<'a>,
        origins: Vec<SnappedPoint>,
        mut destinations: Vec<SnappedPoint>,
        closed: &dyn Fn(usize) -> bool,
    ) -> Result<Option<Self>> {
        let graph = context.graph();
        // A destination behind the origin on the same edge would be
        // reached at a negative cost; such a pair of orientations is not a
        // route.
        destinations.retain(|destination| {
            !origins
                .iter()
                .any(|origin| same_edge_reverse_pair(origin, destination))
        });
        if destinations.is_empty() {
            return Ok(None);
        }
        let origin_seeds = origins
            .iter()
            .flat_map(|origin| origin_edge_seeds(graph, origin))
            .collect::<Vec<_>>();
        let destination_seeds = destinations
            .iter()
            .flat_map(|destination| destination_edge_seeds(graph, destination))
            .collect::<Vec<_>>();
        let destination_edges = destination_seeds
            .iter()
            .map(|&(edge, _)| edge)
            .collect::<Vec<_>>();
        // Before the backward search, which is the costly part.
        if destination_cut_off(graph, &origin_seeds, &destination_edges, closed) {
            return Ok(None);
        }
        let Some(search) = OverlaySearch::new(graph, &destination_seeds) else {
            bail!(
                "this analysis needs the hierarchy of the dataset and its lower-bound weights; \
                 compile the profile again with `netweevil profile compile`"
            );
        };
        let attachment_edges = origin_seeds
            .iter()
            .chain(&destination_seeds)
            .map(|&(edge, _)| edge as u32)
            .collect();
        Ok(Some(Self {
            context,
            origins,
            destinations,
            origin_seeds,
            destination_edges,
            attachment_edges,
            search,
            searches: 0,
        }))
    }

    /// Whether closing `edges` closes an edge that an end is attached to.
    pub(crate) fn attached_to(&self, edges: &[u32]) -> bool {
        self.attachment_edges
            .iter()
            .any(|edge| edges.binary_search(edge).is_ok())
    }

    /// The cheapest route with the edges of `closed` left out and `extra`
    /// added to the cost of entering an edge.
    pub(crate) fn route(
        &mut self,
        closed: &dyn Fn(usize) -> bool,
        extra: &dyn Fn(usize) -> f64,
    ) -> Result<Option<FoundRoute>> {
        if destination_cut_off(
            self.context.graph(),
            &self.origin_seeds,
            &self.destination_edges,
            closed,
        ) {
            return Ok(None);
        }
        self.searches += 1;
        let Some(path) = self
            .search
            .route(&self.origin_seeds, closed, extra, f64::INFINITY)?
        else {
            return Ok(None);
        };
        let context = self.context;
        let graph = context.graph();
        let (Some(&first), Some(&last)) = (path.edge_indexes.first(), path.edge_indexes.last())
        else {
            return Ok(None);
        };
        let origin = self
            .origins
            .iter()
            .find(|origin| {
                origin_edge_seeds(graph, origin)
                    .iter()
                    .any(|&(edge, _)| edge == first)
            })
            .unwrap_or(&self.origins[0])
            .clone();
        let destination = self
            .destinations
            .iter()
            .find(|destination| {
                destination_edge_seeds(graph, destination)
                    .iter()
                    .any(|&(edge, _)| edge == last)
            })
            .unwrap_or(&self.destinations[0])
            .clone();
        let path = finalize_route_path(
            context.topology(),
            context.engine.metrics(),
            graph,
            path.edge_indexes,
            &origin,
            &destination,
        );
        let analysis = analyze_route_path(
            context.topology(),
            context.engine.metrics(),
            graph,
            &FallbackPolicy::default(),
            &path,
            &origin,
            &destination,
        )?;
        Ok(Some(FoundRoute {
            origin,
            destination,
            path,
            summary: analysis.summary,
        }))
    }
}

/// Snaps both points of a pair, leaving out the closed edges, and finds the
/// first pair of attachments with a route under `overlay`. Returns the
/// search of that pair and its best route.
pub(crate) fn open_pair<'a>(
    context: &'a ResilienceContext<'a>,
    origin: &LabeledPoint,
    destination: &LabeledPoint,
    snap: &SnapOptions,
    overlay: &Overlay,
    also_closed: &[u32],
) -> Result<Option<(PairSearch<'a>, FoundRoute)>> {
    let closed =
        |edge: usize| overlay.closed(edge) || also_closed.binary_search(&(edge as u32)).is_ok();
    let weight = overlay.weight();
    let extra = |edge: usize| overlay.extra(edge, weight);
    let snapped = |point: &LabeledPoint, is_origin: bool| {
        snap_candidates_excluding(
            context.topology(),
            context.graph(),
            point,
            snap,
            is_origin,
            &closed,
        )
        .map(attachments)
    };
    // A point with no road in reach is an error of the request; a point
    // whose roads are all closed has no route.
    let origins = match snapped(origin, true) {
        Ok(found) => found,
        Err(error) if overlay.closures.edges.is_empty() && also_closed.is_empty() => {
            return Err(error);
        }
        Err(_) => return Ok(None),
    };
    let destinations = match snapped(destination, false) {
        Ok(found) => found,
        Err(error) if overlay.closures.edges.is_empty() && also_closed.is_empty() => {
            return Err(error);
        }
        Err(_) => return Ok(None),
    };
    // Pieces of road that are cut off from the other end are left out: with
    // a network of main roads only, the roads nearest to a point are often
    // such pieces. The first origin attachment in a component that a
    // destination attachment is in too decides the component.
    let component = |attachment: &Attachment| {
        let candidate = &attachment.candidates[0];
        match candidate.snapped_edge_id {
            Some(edge) => context.topology().edge_component_id(edge),
            // A point at a junction snaps to the node.
            None => context
                .topology()
                .node_component_id(candidate.snapped_node_id),
        }
    };
    let shared = origins.iter().map(component).find(|origin| {
        origin.is_some()
            && destinations
                .iter()
                .any(|destination| component(destination) == *origin)
    });
    let in_shared = |attachment: &&Attachment| match shared {
        Some(shared) => component(attachment) == shared,
        // Without component ids.
        None => true,
    };
    for origin in origins.iter().filter(in_shared).take(MAX_ATTACHMENTS) {
        for destination in destinations.iter().filter(in_shared).take(MAX_ATTACHMENTS) {
            let Some(mut pair) = PairSearch::new(
                context,
                origin.candidates.clone(),
                destination.candidates.clone(),
                &closed,
            )?
            else {
                continue;
            };
            if let Some(route) = pair.route(&closed, &extra)? {
                return Ok(Some((pair, route)));
            }
        }
    }
    Ok(None)
}

/// Share of the length of `candidate` on edges that `other` uses too.
fn shared_share(topology: &TopologyBundle, candidate: &[usize], other: &FxHashSet<usize>) -> f64 {
    let (mut shared, mut total) = (0.0, 0.0);
    for &edge in candidate {
        let length = f64::from(topology.routing_edge(edge).length_m);
        total += length;
        if other.contains(&edge) {
            shared += length;
        }
    }
    if total > 0.0 { shared / total } else { 1.0 }
}

/// The routes of a request, best first, with the search of their pair.
pub(crate) struct RouteSet<'a> {
    pub(crate) pair: PairSearch<'a>,
    pub(crate) routes: Vec<(ResilienceRouteRole, FoundRoute)>,
}

/// Finds the best route and the alternatives of a pair under `overlay`.
pub(crate) fn find_routes<'a>(
    context: &'a ResilienceContext<'a>,
    origin: &LabeledPoint,
    destination: &LabeledPoint,
    snap: &SnapOptions,
    overlay: &Overlay,
    alternatives: &ResilienceAlternatives,
) -> Result<Option<RouteSet<'a>>> {
    alternatives.validate()?;
    let Some((mut pair, best)) = open_pair(context, origin, destination, snap, overlay, &[])?
    else {
        return Ok(None);
    };
    let topology = context.topology();
    let graph = context.graph();
    let closed = |edge: usize| overlay.closed(edge);
    let weight = overlay.weight();
    let mut routes = Vec::new();
    match alternatives.method {
        ResilienceAlternativeMethod::Penalty => {
            // Cost of a route as the search of the best route counts it:
            // with the certainty cost, without penalties.
            let cost = |route: &FoundRoute| {
                route.path.total_generalized_cost
                    + route
                        .path
                        .edge_indexes
                        .iter()
                        .map(|&edge| overlay.extra(edge, weight))
                        .sum::<f64>()
            };
            let limit = cost(&best).max(1.0) * alternatives.max_cost_ratio;
            let mut multiplier = rustc_hash::FxHashMap::<usize, f64>::default();
            let penalize = |multiplier: &mut rustc_hash::FxHashMap<usize, f64>,
                            route: &FoundRoute| {
                for &edge in &route.path.edge_indexes {
                    *multiplier.entry(edge).or_insert(1.0) *= alternatives.penalty_factor;
                }
            };
            penalize(&mut multiplier, &best);
            let mut used = vec![
                best.path
                    .edge_indexes
                    .iter()
                    .copied()
                    .collect::<FxHashSet<_>>(),
            ];
            routes.push((ResilienceRouteRole::Best, best));
            let mut attempts = 0;
            while routes.len() < alternatives.max_routes
                && attempts < alternatives.max_search_attempts
            {
                attempts += 1;
                netweevil_core::progress::check_cancelled()?;
                let extra = |edge: usize| {
                    let penalty = multiplier
                        .get(&edge)
                        .map_or(0.0, |factor| (factor - 1.0) * graph.edge_costs[edge]);
                    overlay.extra(edge, weight) + penalty
                };
                let Some(candidate) = pair.route(&closed, &extra)? else {
                    break;
                };
                penalize(&mut multiplier, &candidate);
                let different = used.iter().all(|other| {
                    shared_share(topology, &candidate.path.edge_indexes, other)
                        <= alternatives.max_shared_share
                });
                if different && cost(&candidate) <= limit {
                    used.push(candidate.path.edge_indexes.iter().copied().collect());
                    routes.push((ResilienceRouteRole::Alternative, candidate));
                }
            }
            // The best route stays first; the alternatives follow by cost.
            routes[1..].sort_by(|a, b| cost(&a.1).total_cmp(&cost(&b.1)));
        }
        ResilienceAlternativeMethod::Tradeoff => {
            let Some(field) = overlay.certainty.as_ref() else {
                bail!("alternatives.method `tradeoff` needs `certainty` with scores");
            };
            let hazard = |route: &FoundRoute| {
                route
                    .path
                    .edge_indexes
                    .iter()
                    .map(|&edge| field.hazard(edge))
                    .sum::<f64>()
            };
            let mut search = |weight: f64| -> Result<Option<FoundRoute>> {
                netweevil_core::progress::check_cancelled()?;
                pair.route(&closed, &|edge| weight * field.hazard(edge))
            };
            // The two ends: cost alone, and hazard before cost.
            let fastest = if weight > 0.0 {
                search(0.0)?.unwrap_or(best)
            } else {
                best
            };
            let most_certain = search(MOST_CERTAIN_WEIGHT)?;
            let mut found = vec![(hazard(&fastest), fastest)];
            if let Some(route) = most_certain
                && hazard(&route) + HAZARD_TOLERANCE < found[0].0
            {
                found.push((hazard(&route), route));
            }
            // Between two routes, the weight at which both cost the same
            // finds a route below their line, if there is one.
            let mut attempts = 2;
            let mut gaps = vec![(0_usize, 1_usize)];
            while found.len() < alternatives.max_routes
                && found.len() > 1
                && attempts < alternatives.max_search_attempts
            {
                let Some((left, right)) = gaps.pop() else {
                    break;
                };
                let (left_hazard, left_cost) =
                    (found[left].0, found[left].1.path.total_generalized_cost);
                let (right_hazard, right_cost) =
                    (found[right].0, found[right].1.path.total_generalized_cost);
                if left_hazard - right_hazard <= HAZARD_TOLERANCE {
                    continue;
                }
                let weight = (right_cost - left_cost) / (left_hazard - right_hazard);
                attempts += 1;
                let Some(route) = search(weight)? else {
                    continue;
                };
                let route_hazard = hazard(&route);
                let line =
                    route.path.total_generalized_cost + weight * route_hazard + COST_TOLERANCE;
                if line < left_cost + weight * left_hazard
                    && route_hazard < left_hazard - HAZARD_TOLERANCE
                    && route_hazard > right_hazard + HAZARD_TOLERANCE
                {
                    found.push((route_hazard, route));
                    let new = found.len() - 1;
                    // Widest gap first.
                    gaps.push((new, right));
                    gaps.push((left, new));
                    gaps.sort_by(|a, b| {
                        let width = |gap: &(usize, usize)| found[gap.0].0 - found[gap.1].0;
                        width(a).total_cmp(&width(b))
                    });
                }
            }
            found.sort_by(|a, b| {
                a.1.path
                    .total_generalized_cost
                    .total_cmp(&b.1.path.total_generalized_cost)
            });
            let last = found.len() - 1;
            for (position, (_, route)) in found.into_iter().enumerate() {
                let role = if position == 0 {
                    ResilienceRouteRole::Fastest
                } else if position == last {
                    ResilienceRouteRole::MostCertain
                } else {
                    ResilienceRouteRole::Between
                };
                routes.push((role, route));
            }
        }
    }
    Ok(Some(RouteSet { pair, routes }))
}

/// Cost for each unit of hazard in the search of the most certain route:
/// large enough that hazard decides before cost on any network (a year of
/// travel time for halving the certainty), small enough to keep the digits
/// of the cost.
const MOST_CERTAIN_WEIGHT: f64 = 4.5e7;
const HAZARD_TOLERANCE: f64 = 1e-9;
const COST_TOLERANCE: f64 = 1e-6;

/// The route of an answer from a found route.
pub(crate) fn describe_route(
    context: &ResilienceContext<'_>,
    overlay: &Overlay,
    returns: &ResilienceReturns,
    rank: u32,
    role: ResilienceRouteRole,
    route: &FoundRoute,
    earlier: &[&FoundRoute],
) -> ResilienceRoute {
    let topology = context.topology();
    let on_path = context
        .structures
        .on_path(topology, &route.path.edge_indexes);
    let shared = earlier
        .iter()
        .map(|other| {
            let edges = other.path.edge_indexes.iter().copied().collect();
            shared_share(topology, &route.path.edge_indexes, &edges)
        })
        .fold(0.0, f64::max);
    let (certainty, lowest_score, weakest_section) = match &overlay.certainty {
        Some(field) => {
            let (certainty, lowest, weakest) = field.of_path(context, &route.path.edge_indexes);
            (Some(certainty), Some(lowest), weakest)
        }
        None => (None, None, None),
    };
    ResilienceRoute {
        rank,
        role,
        travel_time_s: route.summary.total_travel_time_s,
        distance_m: route.summary.total_distance_m,
        generalized_cost: route.summary.total_generalized_cost,
        extra_time_s: earlier.first().map_or(0.0, |best| {
            route.summary.total_travel_time_s - best.summary.total_travel_time_s
        }),
        shared_share: shared,
        certainty,
        lowest_score,
        weakest_section,
        structure_count: on_path.len(),
        structure_ids: returns.structures.then(|| {
            on_path
                .iter()
                .map(|&(position, _)| context.structures.get(position).id.clone())
                .collect()
        }),
        geometry: returns.geometry.then(|| {
            build_route_geometry(
                topology,
                &route.path.edge_indexes,
                &route.origin,
                &route.destination,
            )
            .into_iter()
            .map(|[lon, lat, _]| [lon, lat])
            .collect()
        }),
    }
}

fn closure_summary(context: &ResilienceContext<'_>, overlay: &Overlay) -> ClosureSummary {
    let mut closed_structures = overlay
        .closures
        .edges
        .iter()
        .filter_map(|&edge| context.structures.of_edge(edge as usize))
        .collect::<Vec<_>>();
    closed_structures.sort_unstable();
    closed_structures.dedup();
    ClosureSummary {
        closed_edge_count: overlay.closures.edges.len(),
        closed_structure_ids: closed_structures
            .into_iter()
            .map(|position| context.structures.get(position).id.clone())
            .collect(),
        unmatched: overlay.closures.unmatched.clone(),
    }
}

/// Routes a request: the best route under its closures and scores, and its
/// alternatives.
pub fn execute_resilience_route(
    context: &ResilienceContext<'_>,
    request: &ResilienceRouteRequest,
) -> Result<ResilienceRouteResult> {
    let started = Instant::now();
    let overlay = context.overlay(
        &request.closures,
        request.vehicle.as_ref(),
        request.certainty.as_ref(),
    )?;
    let prepared = Instant::now();
    let set = find_routes(
        context,
        &request.origin,
        &request.destination,
        &request.snap,
        &overlay,
        &request.alternatives,
    )?;
    let mut result = ResilienceRouteResult {
        route_id: request.route_id.clone(),
        status: ResilienceStatus::NoRoute,
        origin: None,
        destination: None,
        routes: Vec::new(),
        closures: closure_summary(context, &overlay),
        certainty: overlay.certainty.as_ref().map(CertaintyField::summary),
        timings: ResilienceTimings::default(),
        warnings: Vec::new(),
    };
    if let Some(set) = &set {
        result.status = ResilienceStatus::Ok;
        result.origin = Some(set.routes[0].1.origin.clone());
        result.destination = Some(set.routes[0].1.destination.clone());
        for (rank, (role, route)) in set.routes.iter().enumerate() {
            let earlier = set.routes[..rank]
                .iter()
                .map(|(_, route)| route)
                .collect::<Vec<_>>();
            result.routes.push(describe_route(
                context,
                &overlay,
                &request.returns,
                rank as u32,
                *role,
                route,
                &earlier,
            ));
        }
        if result.routes.len() < request.alternatives.max_routes {
            result.warnings.push(format!(
                "{} of {} routes found within the limits of `alternatives`",
                result.routes.len(),
                request.alternatives.max_routes
            ));
        }
        result.timings.searches = set.pair.searches;
    }
    if request.returns.structures
        && let Some(warning) = context.structure_warning()
    {
        result.warnings.push(warning);
    }
    let ended = Instant::now();
    result.timings.prepare_ms = (prepared - started).as_secs_f64() * 1000.0;
    result.timings.search_ms = (ended - prepared).as_secs_f64() * 1000.0;
    result.timings.total_ms = (ended - started).as_secs_f64() * 1000.0;
    Ok(result)
}

/// Lists the bridges and tunnels that a selector matches, with their status.
pub fn execute_structures(
    context: &ResilienceContext<'_>,
    request: &StructuresRequest,
) -> Result<StructuresResult> {
    let mut warnings = Vec::new();
    warnings.extend(context.structure_warning());
    let topology = context.topology();
    let mut closures = request.closures.clone();
    let (vehicle, certainty) = match &request.route {
        Some(route) => {
            closures.merge(&route.closures);
            (route.vehicle.as_ref(), route.certainty.as_ref())
        }
        None => (request.vehicle.as_ref(), None),
    };
    let overlay = context.overlay(&closures, vehicle, certainty)?;
    let needs_routes = request.select.needs_routes() || request.detour;
    if needs_routes && request.route.is_none() {
        bail!("`select.scope`, `select.within_m` and `detour` need `route`");
    }
    let set = match &request.route {
        Some(route) => find_routes(
            context,
            &route.origin,
            &route.destination,
            &route.snap,
            &overlay,
            &route.alternatives,
        )?,
        None => None,
    };
    // Structures on each route, and the points of the routes for the
    // distance test.
    let mut on_routes = rustc_hash::FxHashMap::<u32, Vec<u32>>::default();
    let mut position_m = rustc_hash::FxHashMap::<u32, f64>::default();
    let mut route_edges = Vec::new();
    if let Some(set) = &set {
        for (rank, (_, route)) in set.routes.iter().enumerate() {
            for (structure, distance_m) in context
                .structures
                .on_path(topology, &route.path.edge_indexes)
            {
                on_routes.entry(structure).or_default().push(rank as u32);
                if rank == 0 {
                    position_m.insert(structure, distance_m);
                }
            }
            route_edges.extend(route.path.edge_indexes.iter().copied());
        }
    }
    let near = request
        .select
        .within_m
        .map(|within_m| closures::NearRoutes::new(topology, &route_edges, within_m));
    let mut matched = Vec::new();
    for (position, structure) in context.structures.structures().iter().enumerate() {
        let position = position as u32;
        let routes = on_routes.get(&position);
        if !request
            .select
            .matches_scope(routes.map(Vec::as_slice), near.as_ref(), structure)
        {
            continue;
        }
        let status = context.status(structure, &overlay);
        if !request.select.matches(context, structure, Some(status)) {
            continue;
        }
        matched.push((position, status));
    }
    let matched_count = matched.len();
    // Structures of the best route first, in travel order; then by id.
    matched.sort_by(|a, b| {
        let key = |entry: &(u32, StructureStatus)| {
            (
                position_m.get(&entry.0).copied().unwrap_or(f64::INFINITY),
                entry.0,
            )
        };
        let (left, right) = (key(a), key(b));
        left.0.total_cmp(&right.0).then(left.1.cmp(&right.1))
    });
    if let Some(limit) = request.limit {
        matched.truncate(limit);
    }
    let mut features = matched
        .iter()
        .map(|&(position, status)| {
            let structure = context.structures.get(position);
            let (name, reference) =
                structures::structure_name_and_ref(topology, context.names, structure);
            let [lon, lat] = structure.center();
            StructureFeature {
                id: structure.id.clone(),
                kind: structure.kind,
                status,
                name,
                reference,
                way_ids: structure.way_ids.clone(),
                length_m: structure.length_m,
                road_class: structure.road_class,
                limits: StructureLimits::of(topology, context.engine.metrics(), structure),
                on_routes: on_routes.get(&position).cloned().unwrap_or_default(),
                position_m: position_m.get(&position).copied(),
                score: overlay
                    .certainty
                    .as_ref()
                    .map(|field| field.lowest_score_of(topology, &structure.edges)),
                extra_time_s: None,
                route_left: None,
                lon,
                lat,
                lines: structures::structure_lines(topology, structure),
            }
        })
        .collect::<Vec<_>>();
    let mut route_result = None;
    if let (Some(route), Some(set)) = (&request.route, set) {
        if request.detour {
            let positions = matched
                .iter()
                .map(|&(position, _)| position)
                .collect::<Vec<_>>();
            let best_time = set.routes[0].1.summary.total_travel_time_s;
            let outcomes = sweep::rerun_closures(
                context,
                &route.origin,
                &route.destination,
                &route.snap,
                &overlay,
                &set.routes[0].1,
                &positions,
            )?;
            for (feature, outcome) in features.iter_mut().zip(outcomes) {
                feature.route_left = Some(outcome.is_some());
                feature.extra_time_s =
                    outcome.map(|rerun| rerun.summary.total_travel_time_s - best_time);
            }
        }
        let mut result = ResilienceRouteResult {
            route_id: route.route_id.clone(),
            status: ResilienceStatus::Ok,
            origin: Some(set.routes[0].1.origin.clone()),
            destination: Some(set.routes[0].1.destination.clone()),
            routes: Vec::new(),
            closures: closure_summary(context, &overlay),
            certainty: overlay.certainty.as_ref().map(CertaintyField::summary),
            timings: ResilienceTimings::default(),
            warnings: Vec::new(),
        };
        for (rank, (role, found)) in set.routes.iter().enumerate() {
            let earlier = set.routes[..rank]
                .iter()
                .map(|(_, route)| route)
                .collect::<Vec<_>>();
            result.routes.push(describe_route(
                context,
                &overlay,
                &route.returns,
                rank as u32,
                *role,
                found,
                &earlier,
            ));
        }
        route_result = Some(result);
    } else if let Some(route) = &request.route {
        warnings.push(format!("route '{}' has no route", route.route_id));
    }
    Ok(StructuresResult {
        total: context.structures.len(),
        matched: matched_count,
        structures: features,
        route: route_result,
        warnings,
    })
}

#[cfg(test)]
mod tests;
