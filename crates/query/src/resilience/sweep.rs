//! The bottleneck sweep: close each bridge and tunnel of a route alone and
//! route again.

use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use anyhow::{Result, bail};
use netweevil_core::{VehicleParams, progress};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use super::closures::{ClosureSet, StructureSelector};
use super::structures::{StructureKind, StructureLimits, structure_lines, structure_name_and_ref};
use super::{
    CertaintyOptions, CertaintySummary, ClosureSummary, FoundRoute, Overlay, PairSearch,
    ResilienceAlternatives, ResilienceContext, ResilienceReturns, ResilienceRoute,
    ResilienceStatus, StructureFeature, SweepPotentials, closure_summary, describe_route,
    find_routes, open_pair,
};
use crate::*;

/// One origin and destination of a sweep.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BottleneckPair {
    /// Defaults to `<origin id>-<destination id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub origin: LabeledPoint,
    pub destination: LabeledPoint,
}

/// Which structures a sweep closes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BottleneckCandidates {
    /// The structures on the best route of each pair.
    #[default]
    BestRoute,
    /// The structures on the best route and on the alternatives of each
    /// pair.
    AllRoutes,
    /// The structures that `select` matches, the same for every pair.
    Selection,
}

/// A bottleneck sweep for one pair or for many.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BottleneckRequest {
    pub analysis_id: String,
    /// One pair: `origin` and `destination`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<LabeledPoint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub destination: Option<LabeledPoint>,
    /// Every origin with every destination.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origins: Vec<LabeledPoint>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub destinations: Vec<LabeledPoint>,
    /// Listed pairs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pairs: Vec<BottleneckPair>,
    #[serde(default)]
    pub snap: SnapOptions,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vehicle: Option<VehicleParams>,
    /// Closures that hold for the baseline and for every rerun.
    #[serde(default, skip_serializing_if = "ClosureSet::is_empty")]
    pub closures: ClosureSet,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certainty: Option<CertaintyOptions>,
    /// The routes of each pair. `candidates: all_routes` takes the
    /// structures of all of them.
    #[serde(default)]
    pub alternatives: ResilienceAlternatives,
    #[serde(default)]
    pub candidates: BottleneckCandidates,
    /// Limits the candidates; with `candidates: selection` it names them.
    #[serde(default)]
    pub select: StructureSelector,
    #[serde(default)]
    pub returns: ResilienceReturns,
}

/// What closing a structure does to the best route of a pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BottleneckOutcome {
    /// Another route is the best one now.
    Detour,
    /// No route is left.
    NoRoute,
    /// The best route does not use the structure and stays as it is.
    Unaffected,
}

impl BottleneckOutcome {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Detour => "detour",
            Self::NoRoute => "no_route",
            Self::Unaffected => "unaffected",
        }
    }
}

/// One closed structure for one pair.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BottleneckRow {
    pub pair_id: String,
    pub structure_id: String,
    pub kind: StructureKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    pub way_ids: Vec<i64>,
    pub length_m: f64,
    pub road_class: netweevil_core::RoadClass,
    /// Ranks of the routes of the pair that use the structure.
    pub on_routes: Vec<u32>,
    /// Distance from the origin along the best route, in metres.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub position_m: Option<f64>,
    pub outcome: BottleneckOutcome,
    /// The best route with the structure closed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub travel_time_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub distance_m: Option<u64>,
    /// Difference to the best route with the structure open.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_time_s: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra_distance_m: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certainty: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lowest_score: Option<f64>,
    pub lon: f64,
    pub lat: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BottleneckPairResult {
    pub pair_id: String,
    pub origin_id: String,
    pub destination_id: String,
    pub status: ResilienceStatus,
    /// The routes of the pair with every candidate open.
    pub routes: Vec<ResilienceRoute>,
    /// Structures closed for this pair.
    pub candidate_count: usize,
    /// Structures whose closure leaves no route.
    pub no_route_count: usize,
    /// The structure whose closure costs the most time, when one costs any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worst_structure_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worst_extra_time_s: Option<f64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BottleneckTimings {
    pub prepare_ms: f64,
    pub baseline_ms: f64,
    pub rerun_ms: f64,
    pub total_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BottleneckResult {
    pub analysis_id: String,
    pub pairs: Vec<BottleneckPairResult>,
    /// One row for each pair and candidate: for each pair, the closures
    /// without a route first, then by extra time, largest first.
    pub rows: Vec<BottleneckRow>,
    /// The candidates of all pairs, each once, as map features.
    pub structures: Vec<StructureFeature>,
    pub closures: ClosureSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certainty: Option<CertaintySummary>,
    /// Rows whose route was searched again: the candidates on the best
    /// route of their pair.
    pub rerun_count: usize,
    pub timings: BottleneckTimings,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// The largest number of pairs of one sweep.
const MAX_PAIRS: usize = 400;
/// Closed structures that a result lists at most.
const MAX_CLOSED_FEATURES: usize = 5_000;

impl BottleneckRequest {
    fn resolved_pairs(&self) -> Result<Vec<(String, LabeledPoint, LabeledPoint)>> {
        let mut pairs = Vec::new();
        match (&self.origin, &self.destination) {
            (Some(origin), Some(destination)) => {
                pairs.push((
                    format!("{}-{}", origin.id, destination.id),
                    origin.clone(),
                    destination.clone(),
                ));
            }
            (None, None) => {}
            _ => bail!("give both `origin` and `destination`, or neither"),
        }
        if self.origins.is_empty() != self.destinations.is_empty() {
            bail!("give both `origins` and `destinations`, or neither");
        }
        for origin in &self.origins {
            for destination in &self.destinations {
                pairs.push((
                    format!("{}-{}", origin.id, destination.id),
                    origin.clone(),
                    destination.clone(),
                ));
            }
        }
        for pair in &self.pairs {
            pairs.push((
                pair.id
                    .clone()
                    .unwrap_or_else(|| format!("{}-{}", pair.origin.id, pair.destination.id)),
                pair.origin.clone(),
                pair.destination.clone(),
            ));
        }
        if pairs.is_empty() {
            bail!(
                "a bottleneck request needs `origin` and `destination`, `origins` and \
                 `destinations`, or `pairs`"
            );
        }
        if pairs.len() > MAX_PAIRS {
            bail!(
                "a bottleneck request has at most {MAX_PAIRS} pairs; this one has {}",
                pairs.len()
            );
        }
        let mut ids = pairs.iter().map(|pair| pair.0.as_str()).collect::<Vec<_>>();
        ids.sort_unstable();
        if ids.windows(2).any(|pair| pair[0] == pair[1]) {
            bail!("two pairs of the request have the same id");
        }
        Ok(pairs)
    }
}

/// The best route of a pair with one more structure closed.
pub(crate) enum Rerun {
    Unaffected,
    Route(Box<FoundRoute>),
    NoRoute,
}

/// What a row of the sweep keeps of its rerun.
enum RowOutcome {
    Unaffected,
    NoRoute,
    Route {
        travel_time_s: f64,
        distance_m: u64,
        /// Certainty and lowest score, with scores.
        certainty: Option<(f64, f64)>,
    },
}

/// Routes a pair again with the edges of `structure` closed on top of
/// `overlay`. `pair` is the search of the pair under `overlay` alone and
/// `best` its best route.
///
/// The answer is the route that [`open_pair`] finds with those edges
/// closed. Two shortcuts keep that: a structure that the best route does
/// not use leaves the best route the best one, because closing edges
/// removes routes and adds none; and the search of the pair is used again
/// when its attachments stay open, because the candidates of the two points
/// and the attachments before the one of `pair` are then what they were.
/// When that search finds no route, the full search runs, since another
/// attachment may still have one.
#[allow(clippy::too_many_arguments)]
fn rerun_one<'a>(
    context: &'a ResilienceContext<'a>,
    origin: &LabeledPoint,
    destination: &LabeledPoint,
    snap: &SnapOptions,
    overlay: &Overlay,
    pair: &mut PairSearch<'a>,
    best_edges: &rustc_hash::FxHashSet<usize>,
    structure_edges: &[u32],
) -> Result<Rerun> {
    if !uses_any(best_edges, structure_edges) {
        return Ok(Rerun::Unaffected);
    }
    if !pair.attached_to(structure_edges) {
        let closed = |edge: usize| {
            overlay.closed(edge) || structure_edges.binary_search(&(edge as u32)).is_ok()
        };
        let weight = overlay.weight();
        if let Some(route) = pair.route(&closed, &|edge| overlay.extra(edge, weight))? {
            return Ok(Rerun::Route(Box::new(route)));
        }
    }
    Ok(
        match open_pair(
            context,
            origin,
            destination,
            snap,
            overlay,
            structure_edges,
            None,
        )? {
            Some((_, route)) => Rerun::Route(Box::new(route)),
            None => Rerun::NoRoute,
        },
    )
}

/// The searches of the pairs of a sweep that no task is using.
///
/// A search holds what stays the same for a pair: the distances to its
/// destination, and for large searches an array as long as the network. A
/// task takes the search of its pair, or opens one, and hands it back. So a
/// pair is opened about once for each thread that works on it, not once for
/// each task.
///
/// The tasks come in pair order, so the searches of a pair are left behind
/// when its tasks are done. A task that opens a search drops the one handed
/// back longest ago if no task took it for a while: the new search then
/// uses its array again. So a sweep holds about one array for each thread.
struct PairSearches<'a> {
    free: Mutex<FreeSearches<'a>>,
    /// Searches kept at most, and the number of searches handed back after
    /// which one that was not taken is left behind.
    keep: usize,
}

#[derive(Default)]
struct FreeSearches<'a> {
    /// Pair, [`Self::given`] at the time, and the search; oldest first.
    searches: Vec<(usize, u64, PairSearch<'a>)>,
    /// Searches handed back so far.
    given: u64,
}

impl<'a> PairSearches<'a> {
    fn new() -> Self {
        Self {
            free: Mutex::default(),
            keep: rayon::current_num_threads().max(1),
        }
    }

    /// A free search of pair `pair`, the one handed back last.
    fn take(&self, pair: usize) -> Option<PairSearch<'a>> {
        let left_behind = {
            let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
            if let Some(position) = free.searches.iter().rposition(|entry| entry.0 == pair) {
                return Some(free.searches.remove(position).2);
            }
            let given = free.given;
            let keep = self.keep as u64;
            free.searches
                .first()
                .is_some_and(|entry| given - entry.1 >= keep)
                .then(|| free.searches.remove(0))
        };
        // Outside the lock: a search hands back a large array.
        drop(left_behind);
        None
    }

    fn give(&self, pair: usize, search: PairSearch<'a>) {
        let dropped = {
            let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
            free.given += 1;
            let given = free.given;
            free.searches.push((pair, given, search));
            (free.searches.len() > self.keep).then(|| free.searches.remove(0))
        };
        drop(dropped);
    }
}

impl Drop for PairSearches<'_> {
    fn drop(&mut self) {
        // The searches hand their arrays back to the pool of the engine. A
        // sweep had one for each thread; a route needs one.
        self.free
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .searches
            .clear();
        crate::engine::OVERLAY_SEARCH_CELLS.keep_at_most(RETAINED_SEARCH_ARRAYS);
    }
}

/// Arrays of large searches that stay in the pool of the engine after a
/// sweep, for the route requests that follow.
const RETAINED_SEARCH_ARRAYS: usize = 2;

/// For each structure of `positions`: the best route of the pair with that
/// structure closed, or `None` when no route is left. A structure that the
/// best route does not use gives the best route.
pub(crate) fn rerun_closures(
    context: &ResilienceContext<'_>,
    origin: &LabeledPoint,
    destination: &LabeledPoint,
    snap: &SnapOptions,
    overlay: &Overlay,
    best: &FoundRoute,
    positions: &[u32],
) -> Result<Vec<Option<FoundRoute>>> {
    let best_edges = best
        .path
        .edge_indexes
        .iter()
        .copied()
        .collect::<rustc_hash::FxHashSet<_>>();
    let stage = progress::stage("closure reruns", positions.len() as u64);
    let potentials = SweepPotentials::new(context.graph(), overlay);
    let searches = PairSearches::new();
    positions
        .par_iter()
        .map(|&position| -> Result<Option<FoundRoute>> {
            stage.check()?;
            let unaffected = || FoundRoute {
                origin: best.origin.clone(),
                destination: best.destination.clone(),
                path: RoutePath {
                    edge_indexes: best.path.edge_indexes.clone(),
                    total_generalized_cost: best.path.total_generalized_cost,
                },
                summary: best.summary.clone(),
            };
            let structure_edges = &context.structures.get(position).edges;
            // A structure off the best route needs no search.
            if !uses_any(&best_edges, structure_edges) {
                stage.advance(1);
                return Ok(Some(unaffected()));
            }
            let mut search = match searches.take(0) {
                Some(search) => search,
                None => {
                    let opened = open_pair(
                        context,
                        origin,
                        destination,
                        snap,
                        overlay,
                        &[],
                        potentials.as_ref(),
                    )?;
                    match opened {
                        Some((search, _)) => search,
                        None => return Ok(None),
                    }
                }
            };
            let rerun = rerun_one(
                context,
                origin,
                destination,
                snap,
                overlay,
                &mut search,
                &best_edges,
                structure_edges,
            );
            searches.give(0, search);
            stage.advance(1);
            Ok(match rerun? {
                Rerun::Unaffected => Some(unaffected()),
                Rerun::Route(route) => Some(*route),
                Rerun::NoRoute => None,
            })
        })
        .collect()
}

/// Whether a route with the edges `route_edges` uses one of `edges`.
fn uses_any(route_edges: &rustc_hash::FxHashSet<usize>, edges: &[u32]) -> bool {
    edges
        .iter()
        .any(|&edge| route_edges.contains(&(edge as usize)))
}

/// The baseline of one pair.
struct Baseline {
    routes: Vec<(super::ResilienceRouteRole, FoundRoute)>,
    best_edges: rustc_hash::FxHashSet<usize>,
    /// Candidate structures with the ranks of the routes that use each and
    /// the distance along the best route.
    candidates: Vec<(u32, Vec<u32>, Option<f64>)>,
    /// Warnings of the snap of the pair.
    warnings: Vec<String>,
}

/// Runs a bottleneck sweep.
pub fn execute_bottlenecks(
    context: &ResilienceContext<'_>,
    request: &BottleneckRequest,
) -> Result<BottleneckResult> {
    let started = Instant::now();
    let pairs = request.resolved_pairs()?;
    if request.select.needs_routes() {
        bail!("`select.scope` and `select.within_m` are not for a sweep: use `candidates`");
    }
    let overlay = context.overlay(
        &request.closures,
        request.vehicle.as_ref(),
        request.certainty.as_ref(),
    )?;
    let topology = context.topology();
    let mut warnings = Vec::new();
    warnings.extend(context.structure_warning());
    // The candidates of a selection are the same for every pair. A closed
    // structure is no candidate: it is closed in the baseline already.
    let selects = |position: u32| {
        let structure = context.structures.get(position);
        let status = context.status(structure, &overlay);
        status != super::StructureStatus::Closed
            && request.select.matches(context, structure, Some(status))
    };
    let selection = (request.candidates == BottleneckCandidates::Selection).then(|| {
        (0..context.structures.len() as u32)
            .filter(|&position| selects(position))
            .collect::<Vec<_>>()
    });
    let prepared = Instant::now();

    let alternatives = &request.alternatives;
    let stage = progress::stage("baseline routes", pairs.len() as u64);
    let baselines = pairs
        .par_iter()
        .map(|(_, origin, destination)| -> Result<Option<Baseline>> {
            stage.check()?;
            let set = find_routes(
                context,
                origin,
                destination,
                &request.snap,
                &overlay,
                alternatives,
            )?;
            stage.advance(1);
            let Some(set) = set else {
                return Ok(None);
            };
            let mut on_routes = rustc_hash::FxHashMap::<u32, Vec<u32>>::default();
            let mut position_m = rustc_hash::FxHashMap::<u32, f64>::default();
            let mut order = Vec::new();
            for (rank, (_, route)) in set.routes.iter().enumerate() {
                for (structure, distance_m) in context
                    .structures
                    .on_path(topology, &route.path.edge_indexes)
                {
                    let ranks = on_routes.entry(structure).or_default();
                    if ranks.is_empty() {
                        order.push(structure);
                    }
                    ranks.push(rank as u32);
                    if rank == 0 {
                        position_m.insert(structure, distance_m);
                    }
                }
            }
            let chosen = match request.candidates {
                BottleneckCandidates::BestRoute => order
                    .into_iter()
                    .filter(|structure| position_m.contains_key(structure))
                    .filter(|&structure| selects(structure))
                    .collect::<Vec<_>>(),
                BottleneckCandidates::AllRoutes => order
                    .into_iter()
                    .filter(|&structure| selects(structure))
                    .collect(),
                BottleneckCandidates::Selection => selection.clone().unwrap_or_default(),
            };
            let candidates = chosen
                .into_iter()
                .map(|structure| {
                    (
                        structure,
                        on_routes.remove(&structure).unwrap_or_default(),
                        position_m.get(&structure).copied(),
                    )
                })
                .collect();
            let best_edges = set.routes[0].1.path.edge_indexes.iter().copied().collect();
            Ok(Some(Baseline {
                warnings: set.pair.warnings,
                routes: set.routes,
                best_edges,
                candidates,
            }))
        })
        .collect::<Result<Vec<_>>>()?;
    drop(stage);
    // A point is in many pairs: its warning is given once.
    for warning in baselines.iter().flatten().flat_map(|pair| &pair.warnings) {
        if !warnings.contains(warning) {
            warnings.push(warning.clone());
        }
    }
    let baseline_done = Instant::now();

    // One task for each pair and candidate, in pair order, so that a worker
    // thread keeps the search of a pair for a run of tasks. A task keeps the
    // numbers of its route only: the routes of a large sweep would not fit
    // in memory.
    let tasks = baselines
        .iter()
        .enumerate()
        .flat_map(|(pair, baseline)| {
            baseline
                .iter()
                .flat_map(move |baseline| 0..baseline.candidates.len())
                .map(move |candidate| (pair, candidate))
        })
        .collect::<Vec<_>>();
    let task_count = tasks.len();
    let request_progress = progress::current();
    let stage = progress::stage("closure reruns", task_count as u64);
    let potentials = SweepPotentials::new(context.graph(), &overlay);
    let searches = PairSearches::new();
    let reruns = tasks
        .par_iter()
        .map(|&(pair_index, candidate)| -> Result<RowOutcome> {
            stage.check()?;
            // The searches check the progress of their thread, so that a
            // long one stops when the request is cancelled.
            let task = || -> Result<RowOutcome> {
                let (_, origin, destination) = &pairs[pair_index];
                let baseline = baselines[pair_index].as_ref().expect("task of a baseline");
                let structure = context.structures.get(baseline.candidates[candidate].0);
                // A structure off the best route needs no search.
                if !uses_any(&baseline.best_edges, &structure.edges) {
                    stage.advance(1);
                    return Ok(RowOutcome::Unaffected);
                }
                let mut search = match searches.take(pair_index) {
                    Some(search) => search,
                    None => {
                        let opened = open_pair(
                            context,
                            origin,
                            destination,
                            &request.snap,
                            &overlay,
                            &[],
                            potentials.as_ref(),
                        )?;
                        match opened {
                            Some((search, _)) => search,
                            None => return Ok(RowOutcome::NoRoute),
                        }
                    }
                };
                let rerun = rerun_one(
                    context,
                    origin,
                    destination,
                    &request.snap,
                    &overlay,
                    &mut search,
                    &baseline.best_edges,
                    &structure.edges,
                );
                searches.give(pair_index, search);
                stage.advance(1);
                Ok(match rerun? {
                    Rerun::Unaffected => RowOutcome::Unaffected,
                    Rerun::NoRoute => RowOutcome::NoRoute,
                    Rerun::Route(route) => RowOutcome::Route {
                        travel_time_s: route.summary.total_travel_time_s,
                        distance_m: route.summary.total_distance_m,
                        certainty: overlay.certainty.as_ref().map(|field| {
                            let (certainty, lowest, _) =
                                field.of_path(context, &route.path.edge_indexes);
                            (certainty, lowest)
                        }),
                    },
                })
            };
            match &request_progress {
                Some(progress) => progress::scope(progress, task),
                None => task(),
            }
        })
        .collect::<Result<Vec<_>>>()?;
    drop(searches);
    drop(stage);
    let rerun_done = Instant::now();

    let mut rows = Vec::with_capacity(task_count);
    let mut pair_results = Vec::with_capacity(pairs.len());
    let mut used_structures = Vec::new();
    let mut rerun_count = 0;
    let mut reruns = reruns.into_iter();
    for ((pair_id, origin, destination), baseline) in pairs.iter().zip(&baselines) {
        let Some(baseline) = baseline else {
            pair_results.push(BottleneckPairResult {
                pair_id: pair_id.clone(),
                origin_id: origin.id.clone(),
                destination_id: destination.id.clone(),
                status: ResilienceStatus::NoRoute,
                routes: Vec::new(),
                candidate_count: 0,
                no_route_count: 0,
                worst_structure_id: None,
                worst_extra_time_s: None,
            });
            continue;
        };
        let best = &baseline.routes[0].1;
        let mut pair_rows = Vec::with_capacity(baseline.candidates.len());
        for (position, on_routes, position_m) in &baseline.candidates {
            let structure = context.structures.get(*position);
            used_structures.push(*position);
            let rerun = reruns.next().expect("one rerun for each task");
            let (name, reference) = structure_name_and_ref(topology, context.names, structure);
            let [lon, lat] = structure.center();
            let mut row = BottleneckRow {
                pair_id: pair_id.clone(),
                structure_id: structure.id.clone(),
                kind: structure.kind,
                name,
                reference,
                way_ids: structure.way_ids.clone(),
                length_m: structure.length_m,
                road_class: structure.road_class,
                on_routes: on_routes.clone(),
                position_m: *position_m,
                outcome: BottleneckOutcome::NoRoute,
                travel_time_s: None,
                distance_m: None,
                extra_time_s: None,
                extra_distance_m: None,
                certainty: None,
                lowest_score: None,
                lon,
                lat,
            };
            let best_certainty = || {
                overlay.certainty.as_ref().map(|field| {
                    let (certainty, lowest, _) = field.of_path(context, &best.path.edge_indexes);
                    (certainty, lowest)
                })
            };
            let numbers = match rerun {
                RowOutcome::Unaffected => {
                    row.outcome = BottleneckOutcome::Unaffected;
                    Some((
                        best.summary.total_travel_time_s,
                        best.summary.total_distance_m,
                        best_certainty(),
                    ))
                }
                RowOutcome::Route {
                    travel_time_s,
                    distance_m,
                    certainty,
                } => {
                    rerun_count += 1;
                    row.outcome = BottleneckOutcome::Detour;
                    Some((travel_time_s, distance_m, certainty))
                }
                RowOutcome::NoRoute => {
                    rerun_count += 1;
                    None
                }
            };
            if let Some((travel_time_s, distance_m, certainty)) = numbers {
                row.travel_time_s = Some(travel_time_s);
                row.distance_m = Some(distance_m);
                row.extra_time_s = Some(travel_time_s - best.summary.total_travel_time_s);
                row.extra_distance_m =
                    Some(distance_m as i64 - best.summary.total_distance_m as i64);
                if let Some((certainty, lowest)) = certainty {
                    row.certainty = Some(certainty);
                    row.lowest_score = Some(lowest);
                }
            }
            pair_rows.push(row);
        }
        pair_rows.sort_by(|a, b| {
            let key = |row: &BottleneckRow| row.extra_time_s.unwrap_or(f64::INFINITY);
            key(b)
                .total_cmp(&key(a))
                .then_with(|| a.structure_id.cmp(&b.structure_id))
        });
        let worst = pair_rows
            .iter()
            .find(|row| row.extra_time_s.is_some_and(|extra| extra > 0.0));
        let mut routes = Vec::with_capacity(baseline.routes.len());
        for (rank, (role, route)) in baseline.routes.iter().enumerate() {
            let earlier = baseline.routes[..rank]
                .iter()
                .map(|(_, route)| route)
                .collect::<Vec<_>>();
            routes.push(describe_route(
                context,
                &overlay,
                &request.returns,
                rank as u32,
                *role,
                route,
                &earlier,
            ));
        }
        pair_results.push(BottleneckPairResult {
            pair_id: pair_id.clone(),
            origin_id: origin.id.clone(),
            destination_id: destination.id.clone(),
            status: ResilienceStatus::Ok,
            routes,
            candidate_count: pair_rows.len(),
            no_route_count: pair_rows
                .iter()
                .filter(|row| row.outcome == BottleneckOutcome::NoRoute)
                .count(),
            worst_structure_id: worst.map(|row| row.structure_id.clone()),
            worst_extra_time_s: worst.and_then(|row| row.extra_time_s),
        });
        rows.extend(pair_rows);
    }
    // The closed structures are listed too, so that a map can show them and
    // a user can open them again.
    used_structures.extend(
        closure_summary(context, &overlay)
            .closed_structure_ids
            .iter()
            .take(MAX_CLOSED_FEATURES)
            .filter_map(|id| context.structures.position(id)),
    );
    used_structures.sort_unstable();
    used_structures.dedup();
    let structures = used_structures
        .into_iter()
        .map(|position| {
            let structure = context.structures.get(position);
            let (name, reference) = structure_name_and_ref(topology, context.names, structure);
            let [lon, lat] = structure.center();
            StructureFeature {
                id: structure.id.clone(),
                kind: structure.kind,
                status: context.status(structure, &overlay),
                name,
                reference,
                way_ids: structure.way_ids.clone(),
                length_m: structure.length_m,
                road_class: structure.road_class,
                limits: StructureLimits::of(topology, context.engine.metrics(), structure),
                on_routes: Vec::new(),
                position_m: None,
                score: overlay
                    .certainty
                    .as_ref()
                    .map(|field| field.lowest_score_of(topology, &structure.edges)),
                extra_time_s: None,
                route_left: None,
                lon,
                lat,
                lines: if request.returns.geometry {
                    structure_lines(topology, structure)
                } else {
                    Vec::new()
                },
            }
        })
        .collect();
    let ended = Instant::now();
    Ok(BottleneckResult {
        analysis_id: request.analysis_id.clone(),
        pairs: pair_results,
        rows,
        structures,
        closures: closure_summary(context, &overlay),
        certainty: overlay
            .certainty
            .as_ref()
            .map(super::CertaintyField::summary),
        rerun_count,
        timings: BottleneckTimings {
            prepare_ms: (prepared - started).as_secs_f64() * 1000.0,
            baseline_ms: (baseline_done - prepared).as_secs_f64() * 1000.0,
            rerun_ms: (rerun_done - baseline_done).as_secs_f64() * 1000.0,
            total_ms: (ended - started).as_secs_f64() * 1000.0,
        },
        warnings,
    })
}
