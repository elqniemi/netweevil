use std::collections::{BinaryHeap, HashMap, HashSet};

use anyhow::Result;
use netweevil_core::{CompiledProfileBundle, TopologyBundle};

use crate::*;

pub(crate) static EDGE_SEARCH_SCRATCH: ScratchPool<BidirectionalEdgeSearchScratch> =
    ScratchPool::new();
pub(crate) static ACCELERATION_SEARCH_SCRATCH: ScratchPool<BidirectionalAccelerationScratch> =
    ScratchPool::new();
pub(crate) static RESTRICTED_SEARCH_SCRATCH: ScratchPool<RestrictedSearchScratch> =
    ScratchPool::new();
pub(crate) static SINGLE_SOURCE_SEARCH_SCRATCH: ScratchPool<SingleSourceEdgeSearchScratch> =
    ScratchPool::new();

#[derive(Default)]
pub(crate) struct BidirectionalEdgeSearchScratch {
    /// Forward costs and previous edges.
    pub(crate) forward: SearchLabels,
    pub(crate) forward_heap: BinaryHeap<State>,
    /// Backward costs and next edges.
    pub(crate) backward: SearchLabels,
    pub(crate) backward_heap: BinaryHeap<State>,
}

impl BidirectionalEdgeSearchScratch {
    pub(crate) fn prepare(&mut self, edge_count: usize) {
        self.forward.prepare(edge_count);
        self.backward.prepare(edge_count);
        clear_heap(&mut self.forward_heap);
        clear_heap(&mut self.backward_heap);
    }

    pub(crate) fn update_forward(
        &mut self,
        edge_index: usize,
        cost: f64,
        previous_edge: u32,
    ) -> bool {
        self.forward.update(edge_index, cost, previous_edge)
    }

    pub(crate) fn update_backward(&mut self, edge_index: usize, cost: f64, next_edge: u32) -> bool {
        self.backward.update(edge_index, cost, next_edge)
    }
}

#[derive(Default)]
pub(crate) struct SingleSourceEdgeSearchScratch {
    pub(crate) labels: SearchLabels,
    pub(crate) heap: BinaryHeap<State>,
}

impl SingleSourceEdgeSearchScratch {
    pub(crate) fn prepare(&mut self, edge_count: usize) {
        self.labels.prepare(edge_count);
        clear_heap(&mut self.heap);
    }

    pub(crate) fn update(&mut self, edge_index: usize, cost: f64, previous_edge: u32) -> bool {
        self.labels.update(edge_index, cost, previous_edge)
    }

    /// Cost of `edge_index`, `+inf` when unreached.
    #[inline]
    pub(crate) fn cost(&self, edge_index: usize) -> f64 {
        self.labels.cost.get(edge_index)
    }
}

/// Costs and previous edges of a complete single-source search.
#[derive(Clone)]
pub(crate) struct SingleSourceEdgeTree {
    pub(crate) dist: CostArray,
    pub(crate) previous: LinkArray,
}

thread_local! {
    static SEPARATE_ORIENTATION_SEARCHES: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Runs `run` with one hierarchy search per pair of snap orientations on
/// this thread, as static routes ran before the orientation query. Tests
/// and `netweevil bench verify static` use it as the reference.
pub fn with_separate_orientation_searches<R>(run: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            SEPARATE_ORIENTATION_SEARCHES.set(self.0);
        }
    }
    let _restore = Restore(SEPARATE_ORIENTATION_SEARCHES.replace(true));
    run()
}

/// The hierarchy routes of the candidate pairs of one
/// [`route_between_candidates`] call.
///
/// The call compares every orientation of the origin attachment with every
/// orientation of the destination attachment. When it asks for the first of
/// those pairs, one [`accelerated_orientation_query`] answers all of them,
/// and the later pairs are served from here. Every answer is the route that
/// [`accelerated_route_query_seeded`] returns for its pair.
#[derive(Default)]
struct OrientationRoutes {
    routes: HashMap<(usize, usize), Option<RoutePath>>,
}

impl OrientationRoutes {
    #[allow(clippy::too_many_arguments)]
    fn route(
        &mut self,
        topology: &TopologyBundle,
        routing_graph: &RoutingGraph,
        snap_max_distance_m: f64,
        connectivity: &ConnectivityPolicy,
        origin_candidates: &[SnappedPoint],
        destination_candidates: &[SnappedPoint],
        failed_pairs: &HashSet<((u32, u64, u64), (u32, u64, u64))>,
        (origin_index, destination_index): (usize, usize),
    ) -> Result<Option<RoutePath>> {
        if let Some(route) = self.routes.remove(&(origin_index, destination_index)) {
            return Ok(route);
        }
        let pairwise = |origin_index: usize, destination_index: usize| {
            let origin = &origin_candidates[origin_index];
            let destination = &destination_candidates[destination_index];
            accelerated_route_query_seeded(
                topology,
                routing_graph,
                &origin_edge_seeds(routing_graph, origin),
                &destination_edge_seeds(routing_graph, destination),
                direct_same_edge_path(routing_graph, origin, destination),
            )
        };
        if SEPARATE_ORIENTATION_SEARCHES.get() {
            return pairwise(origin_index, destination_index);
        }

        // The orientations of both attachments that the caller can still
        // ask for: the pair itself first, then the later candidates on the
        // same physical attachment.
        let orientations =
            |candidates: &[SnappedPoint], first: usize| {
                let mut indexes = vec![first];
                indexes.extend((first + 1..candidates.len()).filter(|&index| {
                    same_physical_attachment(&candidates[index], &candidates[first])
                }));
                indexes
            };
        let origins = orientations(origin_candidates, origin_index);
        let destinations = orientations(destination_candidates, destination_index);
        if origins.len() > MAX_ORIENTATIONS
            || destinations.len() > MAX_ORIENTATIONS
            || origins.len() * destinations.len() == 1
        {
            return pairwise(origin_index, destination_index);
        }
        let mut asked = [[false; MAX_ORIENTATIONS]; MAX_ORIENTATIONS];
        let mut initial_paths: [[Option<RoutePath>; MAX_ORIENTATIONS]; MAX_ORIENTATIONS] =
            Default::default();
        let mut asked_count = 0;
        for (origin_slot, &origin_index) in origins.iter().enumerate() {
            for (destination_slot, &destination_index) in destinations.iter().enumerate() {
                let origin = &origin_candidates[origin_index];
                let destination = &destination_candidates[destination_index];
                if same_edge_reverse_pair(origin, destination)
                    || hop_info_for_pair(origin, destination, snap_max_distance_m, connectivity)
                        .is_none()
                    || failed_pairs.contains(&(snap_cache_key(origin), snap_cache_key(destination)))
                    || self.routes.contains_key(&(origin_index, destination_index))
                {
                    continue;
                }
                asked[origin_slot][destination_slot] = true;
                asked_count += 1;
                initial_paths[origin_slot][destination_slot] =
                    direct_same_edge_path(routing_graph, origin, destination);
            }
        }
        if asked_count < 2 || !asked[0][0] {
            return pairwise(origin_index, destination_index);
        }
        let origin_seeds: Vec<_> = origins
            .iter()
            .map(|&index| origin_edge_seeds(routing_graph, &origin_candidates[index]))
            .collect();
        let destination_seeds: Vec<_> = destinations
            .iter()
            .map(|&index| destination_edge_seeds(routing_graph, &destination_candidates[index]))
            .collect();
        let Some(answers) = accelerated_orientation_query(
            topology,
            routing_graph,
            &origin_seeds,
            &destination_seeds,
            asked,
            initial_paths,
        ) else {
            return pairwise(origin_index, destination_index);
        };
        let mut first = None;
        for (origin_slot, row) in answers.into_iter().enumerate() {
            for (destination_slot, answer) in row.into_iter().enumerate() {
                let route = match answer {
                    OrientationAnswer::Skipped => continue,
                    OrientationAnswer::Route(route) => route,
                    OrientationAnswer::Tied => {
                        pairwise(origins[origin_slot], destinations[destination_slot])?
                    }
                };
                if (origin_slot, destination_slot) == (0, 0) {
                    first = Some(route);
                } else {
                    self.routes.insert(
                        (origins[origin_slot], destinations[destination_slot]),
                        route,
                    );
                }
            }
        }
        Ok(first.expect("the pair itself was asked for"))
    }
}

pub(crate) fn route_between_candidates(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    snap_max_distance_m: f64,
    connectivity: &ConnectivityPolicy,
    fallback: &FallbackPolicy,
    origin_candidates: &[SnappedPoint],
    destination_candidates: &[SnappedPoint],
) -> Result<(SnappedPoint, SnappedPoint, RoutePath, HopSelectionInfo)> {
    let origin_components = candidate_component_ids(origin_candidates);
    let destination_components = candidate_component_ids(destination_candidates);
    if !origin_components.is_empty()
        && !destination_components.is_empty()
        && origin_components.is_disjoint(&destination_components)
        && matches!(connectivity.disconnected, DisconnectedNetworkMode::Strict)
    {
        return Err(no_route_failure(topology, origin_candidates, destination_candidates).into());
    }

    // Keep the first routable physical attachment, but compare its valid
    // orientations. Opposite edge projections can differ by nanometres; that
    // noise must not force a walk past an endpoint and back. Candidate counts
    // remain bounded by snapping, and other locations/floors are not searched
    // after an attachment succeeds.
    let mut attachment: Option<(usize, usize)> = None;
    let mut best: Option<(SnappedPoint, SnappedPoint, RoutePath, HopSelectionInfo, f64)> = None;
    let mut failed_pairs = HashSet::<((u32, u64, u64), (u32, u64, u64))>::new();
    // The limit error of the first penalized route that broke a limit,
    // returned when no orientation has a route within the limits.
    let mut limit_failure = None;
    let mut orientation_routes = OrientationRoutes::default();

    for (origin_index, origin) in origin_candidates.iter().enumerate() {
        if let Some((first_origin, _)) = attachment
            && !same_physical_attachment(origin, &origin_candidates[first_origin])
        {
            continue;
        }
        for (destination_index, destination) in destination_candidates.iter().enumerate() {
            if let Some((_, first_destination)) = attachment
                && !same_physical_attachment(
                    destination,
                    &destination_candidates[first_destination],
                )
            {
                continue;
            }
            if same_edge_reverse_pair(origin, destination) {
                continue;
            }
            let Some(hop_info) =
                hop_info_for_pair(origin, destination, snap_max_distance_m, connectivity)
            else {
                continue;
            };
            let key = (snap_cache_key(origin), snap_cache_key(destination));
            if failed_pairs.contains(&key) {
                continue;
            }
            let direct_path = direct_same_edge_path(routing_graph, origin, destination);
            let path = {
                let path = if routing_graph.has_restriction_sequences() {
                    let origin_seeds = origin_edge_seeds(routing_graph, origin);
                    let destination_seeds = destination_edge_seeds(routing_graph, destination);
                    if has_failure_modes(fallback) {
                        if routing_graph.acceleration.is_some()
                            && routing_graph.acceleration_includes_failure_penalties
                        {
                            // The customized weights already carry the
                            // pairwise failure penalties (customization is
                            // only attached for pairwise-only datasets), so
                            // hierarchy query minimizes the quantized metric
                            // without an automaton pass.
                            orientation_routes.route(
                                topology,
                                routing_graph,
                                snap_max_distance_m,
                                connectivity,
                                origin_candidates,
                                destination_candidates,
                                &failed_pairs,
                                (origin_index, destination_index),
                            )?
                        } else {
                            dijkstra_between_edge_seeds_with_failure_modes(
                                topology,
                                metrics,
                                routing_graph,
                                &origin_seeds,
                                &destination_seeds,
                                direct_path.clone(),
                                fallback,
                            )?
                        }
                    } else {
                        // Both searches ignore multi-edge restrictions. A
                        // legal candidate is optimal under the search metric,
                        // which is quantized when CCH is active. An illegal
                        // candidate requires the automaton search.
                        let pairwise_candidate = if routing_graph.acceleration.is_some() {
                            orientation_routes.route(
                                topology,
                                routing_graph,
                                snap_max_distance_m,
                                connectivity,
                                origin_candidates,
                                destination_candidates,
                                &failed_pairs,
                                (origin_index, destination_index),
                            )?
                        } else {
                            seeded_bidirectional_dijkstra_on_edge_transitions(
                                topology,
                                routing_graph,
                                &origin_seeds,
                                &destination_seeds,
                                direct_path.clone(),
                            )?
                        };
                        match pairwise_candidate {
                            Some(path)
                                if path_respects_restriction_sequences(
                                    routing_graph,
                                    &path.edge_indexes,
                                ) =>
                            {
                                Some(path)
                            }
                            Some(_) => restricted_route_between_edge_seeds(
                                topology,
                                metrics,
                                routing_graph,
                                &origin_seeds,
                                &destination_seeds,
                                direct_path.clone(),
                                fallback,
                            )?,
                            None => None,
                        }
                    }
                } else if routing_graph.acceleration.is_some() {
                    // The CCH query minimizes the quantized metric without
                    // a follow-up search on the base graph.
                    orientation_routes.route(
                        topology,
                        routing_graph,
                        snap_max_distance_m,
                        connectivity,
                        origin_candidates,
                        destination_candidates,
                        &failed_pairs,
                        (origin_index, destination_index),
                    )?
                } else {
                    let origin_seeds = origin_edge_seeds(routing_graph, origin);
                    let destination_seeds = destination_edge_seeds(routing_graph, destination);
                    if has_failure_modes(fallback) {
                        dijkstra_between_edge_seeds_with_failure_modes(
                            topology,
                            metrics,
                            routing_graph,
                            &origin_seeds,
                            &destination_seeds,
                            direct_path.clone(),
                            fallback,
                        )?
                    } else {
                        seeded_bidirectional_dijkstra_on_edge_transitions(
                            topology,
                            routing_graph,
                            &origin_seeds,
                            &destination_seeds,
                            direct_path.clone(),
                        )?
                    }
                };
                if path.is_none() {
                    failed_pairs.insert(key);
                }
                path
            };
            if let Some(path) = path {
                let path = finalize_route_path(
                    topology,
                    metrics,
                    routing_graph,
                    path.edge_indexes,
                    origin,
                    destination,
                );
                // The cheapest penalized route may break the illegal-movement
                // limits while a costlier route for the same orientation
                // keeps within them. The orientation counts as unroutable
                // only when no route does.
                let path = if has_failure_mode_limits(fallback) {
                    match route_within_failure_mode_limits(
                        topology,
                        metrics,
                        routing_graph,
                        fallback,
                        origin,
                        destination,
                        path,
                        direct_path,
                        &mut limit_failure,
                    )? {
                        Some(path) => path,
                        None => continue,
                    }
                } else {
                    path
                };
                // Failure modes are penalized relaxations, not a separate
                // selection rule: the orientations of one attachment compete
                // on cost including illegal-movement penalties, so a legal
                // orientation wins whenever it is no more expensive than a
                // penalized illegal one.
                let selection_cost =
                    selection_cost(topology, metrics, routing_graph, fallback, &path);
                attachment.get_or_insert((origin_index, destination_index));
                if best
                    .as_ref()
                    .is_none_or(|(_, _, _, _, previous)| selection_cost < *previous)
                {
                    best = Some((
                        origin.clone(),
                        destination.clone(),
                        path,
                        hop_info,
                        selection_cost,
                    ));
                }
            }
        }
    }

    match best {
        Some((origin, destination, path, hop_info, _)) => Ok((origin, destination, path, hop_info)),
        None => Err(limit_failure.unwrap_or_else(|| {
            no_route_failure(topology, origin_candidates, destination_candidates).into()
        })),
    }
}

/// `path` when its illegal movements are within the fallback limits;
/// otherwise the cheapest route for the same orientation that is, if any.
/// The first limit error is kept in `limit_failure` for the case that no
/// orientation has a route within the limits.
#[allow(clippy::too_many_arguments)]
fn route_within_failure_mode_limits(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    fallback: &FallbackPolicy,
    origin: &SnappedPoint,
    destination: &SnappedPoint,
    path: RoutePath,
    direct_path: Option<RoutePath>,
    limit_failure: &mut Option<anyhow::Error>,
) -> Result<Option<RoutePath>> {
    let within_limits = |path: &RoutePath| {
        analyze_route_path(
            topology,
            metrics,
            routing_graph,
            fallback,
            path,
            origin,
            destination,
        )
    };
    let Err(error) = within_limits(&path) else {
        return Ok(Some(path));
    };
    limit_failure.get_or_insert(error);
    let direct_path = direct_path
        .map(|path| {
            finalize_route_path(
                topology,
                metrics,
                routing_graph,
                path.edge_indexes,
                origin,
                destination,
            )
        })
        .filter(|path| within_limits(path).is_ok())
        .map(|path| RoutePath {
            total_generalized_cost: selection_cost(
                topology,
                metrics,
                routing_graph,
                fallback,
                &path,
            ),
            ..path
        });
    let limited = limited_failure_mode_route(
        topology,
        metrics,
        routing_graph,
        fallback,
        origin,
        destination,
        direct_path,
    )?;
    Ok(limited.map(|path| {
        finalize_route_path(
            topology,
            metrics,
            routing_graph,
            path.edge_indexes,
            origin,
            destination,
        )
    }))
}

/// Cost used to choose between candidate attachments: the route's generalized
/// cost plus any illegal-movement penalties its failure-mode search paid.
fn selection_cost(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    fallback: &FallbackPolicy,
    path: &RoutePath,
) -> f64 {
    if !has_failure_modes(fallback) {
        return path.total_generalized_cost;
    }
    path.total_generalized_cost
        + path_failure_mode_penalty_cost(
            topology,
            metrics,
            routing_graph,
            fallback,
            &path.edge_indexes,
        )
}

/// Visits the candidate pairs that [`route_between_candidates`] compares,
/// in its order, for searches that keep their own routes: all pairs until
/// `visit` reports a route, then only the other orientations of that
/// physical attachment. It leaves out the pairs that static routing leaves
/// out (an origin ahead of its destination on one edge, and pairs that the
/// connectivity policy forbids).
pub(crate) fn visit_attachment_pairs(
    origin_candidates: &[SnappedPoint],
    destination_candidates: &[SnappedPoint],
    snap_max_distance_m: f64,
    connectivity: &ConnectivityPolicy,
    mut visit: impl FnMut(&SnappedPoint, &SnappedPoint, HopSelectionInfo) -> Result<bool>,
) -> Result<()> {
    let mut attachment: Option<(usize, usize)> = None;
    for (origin_index, origin) in origin_candidates.iter().enumerate() {
        if let Some((first_origin, _)) = attachment
            && !same_physical_attachment(origin, &origin_candidates[first_origin])
        {
            continue;
        }
        for (destination_index, destination) in destination_candidates.iter().enumerate() {
            if let Some((_, first_destination)) = attachment
                && !same_physical_attachment(
                    destination,
                    &destination_candidates[first_destination],
                )
            {
                continue;
            }
            if same_edge_reverse_pair(origin, destination) {
                continue;
            }
            let Some(hop_info) =
                hop_info_for_pair(origin, destination, snap_max_distance_m, connectivity)
            else {
                continue;
            };
            if visit(origin, destination, hop_info)? {
                attachment.get_or_insert((origin_index, destination_index));
            }
        }
    }
    Ok(())
}

pub(crate) fn same_physical_attachment(left: &SnappedPoint, right: &SnappedPoint) -> bool {
    const TOLERANCE_M: f64 = 1e-4;
    // Only alternate directions of the same topological edge compete. At a
    // junction, coincident but distinct edges can carry different restrictions.
    let same_edge = left.snapped_edge_id.is_some()
        && right.snapped_edge_id.is_some()
        && left.snapped_from_node_id.is_some()
        && right.snapped_from_node_id.is_some()
        && ((left.snapped_from_node_id == right.snapped_from_node_id
            && left.snapped_to_node_id == right.snapped_to_node_id)
            || (left.snapped_from_node_id == right.snapped_to_node_id
                && left.snapped_to_node_id == right.snapped_from_node_id));
    let same_node = left.snapped_edge_id.is_none()
        && right.snapped_edge_id.is_none()
        && left.snapped_node_id == right.snapped_node_id;
    if !same_edge && !same_node {
        return false;
    }
    let same_height = if left.snapped_z.is_finite() && right.snapped_z.is_finite() {
        (left.snapped_z - right.snapped_z).abs() <= TOLERANCE_M
    } else {
        !left.snapped_z.is_finite() && !right.snapped_z.is_finite()
    };
    same_height
        && netweevil_core::geo::haversine_meters(
            left.snapped_lon,
            left.snapped_lat,
            right.snapped_lon,
            right.snapped_lat,
        ) <= TOLERANCE_M
}

pub(crate) fn route_between_candidates_with_banned_edges(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    snap_max_distance_m: f64,
    connectivity: &ConnectivityPolicy,
    fallback: &FallbackPolicy,
    origin_candidates: &[SnappedPoint],
    destination_candidates: &[SnappedPoint],
    banned_edges: &HashSet<usize>,
    max_generalized_cost: Option<f64>,
) -> Result<Option<(SnappedPoint, SnappedPoint, RoutePath, HopSelectionInfo)>> {
    let mut best: Option<(SnappedPoint, SnappedPoint, RoutePath, HopSelectionInfo, f64)> = None;
    for origin in origin_candidates {
        for destination in destination_candidates {
            if same_edge_reverse_pair(origin, destination) {
                continue;
            }
            let Some(hop_info) =
                hop_info_for_pair(origin, destination, snap_max_distance_m, connectivity)
            else {
                continue;
            };
            let direct_path =
                direct_same_edge_path(routing_graph, origin, destination).filter(|path| {
                    !path
                        .edge_indexes
                        .iter()
                        .any(|edge| banned_edges.contains(edge))
                });
            let origin_seeds = origin_edge_seeds(routing_graph, origin)
                .into_iter()
                .filter(|(edge, _)| !banned_edges.contains(edge))
                .collect::<Vec<_>>();
            let destination_seeds = destination_edge_seeds(routing_graph, destination)
                .into_iter()
                .filter(|(edge, _)| !banned_edges.contains(edge))
                .collect::<Vec<_>>();
            let Some(path) = seeded_route_with_banned_edges(
                topology,
                metrics,
                routing_graph,
                &origin_seeds,
                &destination_seeds,
                direct_path,
                fallback,
                banned_edges,
                max_generalized_cost,
            )?
            else {
                continue;
            };
            let path = finalize_route_path(
                topology,
                metrics,
                routing_graph,
                path.edge_indexes,
                origin,
                destination,
            );
            let selection_cost = selection_cost(topology, metrics, routing_graph, fallback, &path);
            if best
                .as_ref()
                .is_none_or(|(_, _, _, _, previous)| selection_cost < *previous)
            {
                best = Some((
                    origin.clone(),
                    destination.clone(),
                    path,
                    hop_info,
                    selection_cost,
                ));
            }
        }
    }
    Ok(best.map(|(origin, destination, path, hop_info, _)| (origin, destination, path, hop_info)))
}

fn seeded_route_with_banned_edges(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    origin_seeds: &[(usize, f64)],
    destination_seeds: &[(usize, f64)],
    initial_upper_bound: Option<RoutePath>,
    fallback: &FallbackPolicy,
    banned_edges: &HashSet<usize>,
    max_generalized_cost: Option<f64>,
) -> Result<Option<RoutePath>> {
    if !has_failure_modes(fallback) {
        let candidate = seeded_bidirectional_dijkstra_with_banned_edges(
            topology,
            routing_graph,
            origin_seeds,
            destination_seeds,
            initial_upper_bound.clone(),
            banned_edges,
            max_generalized_cost,
        )?;
        if !routing_graph.has_restriction_sequences()
            || candidate.as_ref().is_some_and(|path| {
                path_respects_restriction_sequences(routing_graph, &path.edge_indexes)
            })
        {
            return Ok(candidate);
        }
    }

    seeded_forward_dijkstra_with_banned_edges(
        topology,
        metrics,
        routing_graph,
        origin_seeds,
        destination_seeds,
        initial_upper_bound,
        fallback,
        banned_edges,
        max_generalized_cost,
    )
}

fn seeded_bidirectional_dijkstra_with_banned_edges(
    topology: &TopologyBundle,
    routing_graph: &RoutingGraph,
    origin_seeds: &[(usize, f64)],
    destination_seeds: &[(usize, f64)],
    initial_upper_bound: Option<RoutePath>,
    banned_edges: &HashSet<usize>,
    max_generalized_cost: Option<f64>,
) -> Result<Option<RoutePath>> {
    EDGE_SEARCH_SCRATCH.with(|scratch| {
        scratch.prepare(topology.edge_count());

        for &(edge_index, cost) in origin_seeds {
            if banned_edges.contains(&edge_index) {
                continue;
            }
            if !scratch.update_forward(edge_index, cost, NO_PREVIOUS_EDGE) {
                continue;
            }
            scratch.forward_heap.push(State {
                edge_index,
                automaton_state: 0,
                cost,
                score: cost,
            });
        }
        for &(edge_index, cost) in destination_seeds {
            if banned_edges.contains(&edge_index) {
                continue;
            }
            if !scratch.update_backward(edge_index, cost, NO_PREVIOUS_EDGE) {
                continue;
            }
            scratch.backward_heap.push(State {
                edge_index,
                automaton_state: 0,
                cost,
                score: cost,
            });
        }

        let mut best_path = initial_upper_bound.filter(|path| {
            max_generalized_cost.is_none_or(|limit| path.total_generalized_cost <= limit)
        });
        let mut best_cost = best_path
            .as_ref()
            .map(|path| path.total_generalized_cost)
            .unwrap_or_else(|| max_generalized_cost.unwrap_or(f64::INFINITY));
        let mut best_edge = None;

        while !(scratch.forward_heap.is_empty() || scratch.backward_heap.is_empty()) {
            let next_forward_cost = scratch
                .forward_heap
                .peek()
                .map(|state| state.cost)
                .unwrap_or(f64::INFINITY);
            let next_backward_cost = scratch
                .backward_heap
                .peek()
                .map(|state| state.cost)
                .unwrap_or(f64::INFINITY);
            if next_forward_cost + next_backward_cost >= best_cost {
                break;
            }

            if next_forward_cost <= next_backward_cost {
                let Some(State {
                    edge_index,
                    automaton_state: _,
                    cost,
                    score: _,
                }) = scratch.forward_heap.pop()
                else {
                    break;
                };
                if banned_edges.contains(&edge_index) || cost > scratch.forward.cost.get(edge_index)
                {
                    continue;
                }
                if scratch.backward.cost.get(edge_index).is_finite() {
                    let candidate_cost = cost + scratch.backward.cost.get(edge_index);
                    if candidate_cost < best_cost {
                        best_cost = candidate_cost;
                        best_edge = Some(edge_index);
                    }
                }
                if cost > best_cost {
                    continue;
                }

                for transition_index in routing_graph.transition_range(edge_index) {
                    let next_edge = routing_graph.transition_edges[transition_index] as usize;
                    if banned_edges.contains(&next_edge) {
                        continue;
                    }
                    let next_cost = cost + routing_graph.transition_costs[transition_index];
                    if next_cost >= best_cost
                        || !scratch.update_forward(next_edge, next_cost, edge_index as u32)
                    {
                        continue;
                    }
                    scratch.forward_heap.push(State {
                        edge_index: next_edge,
                        automaton_state: 0,
                        cost: next_cost,
                        score: next_cost,
                    });
                }
            } else {
                let Some(State {
                    edge_index,
                    automaton_state: _,
                    cost,
                    score: _,
                }) = scratch.backward_heap.pop()
                else {
                    break;
                };
                if banned_edges.contains(&edge_index)
                    || cost > scratch.backward.cost.get(edge_index)
                {
                    continue;
                }
                if scratch.forward.cost.get(edge_index).is_finite() {
                    let candidate_cost = scratch.forward.cost.get(edge_index) + cost;
                    if candidate_cost < best_cost {
                        best_cost = candidate_cost;
                        best_edge = Some(edge_index);
                    }
                }
                if cost > best_cost {
                    continue;
                }

                for transition_index in routing_graph.reverse_transition_range(edge_index) {
                    let previous_edge =
                        routing_graph.reverse_transition_edges[transition_index] as usize;
                    if banned_edges.contains(&previous_edge) {
                        continue;
                    }
                    let next_cost = cost + routing_graph.reverse_transition_cost(transition_index);
                    if next_cost >= best_cost
                        || !scratch.update_backward(previous_edge, next_cost, edge_index as u32)
                    {
                        continue;
                    }
                    scratch.backward_heap.push(State {
                        edge_index: previous_edge,
                        automaton_state: 0,
                        cost: next_cost,
                        score: next_cost,
                    });
                }
            }
        }

        if let Some(meeting_edge) = best_edge {
            best_path = Some(reconstruct_bidirectional_route_path(
                scratch,
                meeting_edge,
                best_cost,
            ));
        }

        Ok(best_path)
    })
}

fn seeded_forward_dijkstra_with_banned_edges(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    origin_seeds: &[(usize, f64)],
    destination_seeds: &[(usize, f64)],
    initial_upper_bound: Option<RoutePath>,
    fallback: &FallbackPolicy,
    banned_edges: &HashSet<usize>,
    max_generalized_cost: Option<f64>,
) -> Result<Option<RoutePath>> {
    let mut heap = BinaryHeap::new();
    let mut dist = HashMap::<SearchStateKey, f64>::new();
    let mut previous = HashMap::<SearchStateKey, Option<SearchStateKey>>::new();
    let mut destination_adjustments = HashMap::<usize, f64>::new();
    for &(edge_index, adjustment) in destination_seeds {
        destination_adjustments
            .entry(edge_index)
            .and_modify(|existing| *existing = existing.min(adjustment))
            .or_insert(adjustment);
    }

    let mut best_path = initial_upper_bound.filter(|path| {
        max_generalized_cost.is_none_or(|limit| path.total_generalized_cost <= limit)
    });
    let mut best_cost = best_path
        .as_ref()
        .map(|path| path.total_generalized_cost)
        .unwrap_or_else(|| max_generalized_cost.unwrap_or(f64::INFINITY));
    let mut best_state = None;

    for &(edge_index, cost) in origin_seeds {
        if banned_edges.contains(&edge_index) {
            continue;
        }
        let (_, edge_penalty_cost) =
            edge_failure_mode_penalty(metrics, routing_graph, fallback, edge_index);
        let seeded_cost = cost + edge_penalty_cost;
        if !seeded_cost.is_finite() {
            continue;
        }
        let automaton_state = routing_graph.automaton.transition(0, edge_index);
        let key = SearchStateKey {
            edge_index,
            automaton_state,
        };
        dist.insert(key, seeded_cost);
        previous.insert(key, None);
        heap.push(State {
            edge_index,
            automaton_state,
            cost: seeded_cost,
            score: seeded_cost,
        });
    }

    while let Some(State {
        edge_index,
        automaton_state,
        cost,
        score: _,
    }) = heap.pop()
    {
        let key = SearchStateKey {
            edge_index,
            automaton_state,
        };
        if cost > *dist.get(&key).unwrap_or(&f64::INFINITY) {
            continue;
        }
        if let Some(&adjustment) = destination_adjustments.get(&edge_index) {
            let candidate_cost = cost + adjustment;
            if candidate_cost < best_cost {
                best_cost = candidate_cost;
                best_state = Some(key);
            }
        }
        if cost >= best_cost {
            continue;
        }
        for transition_index in routing_graph.transition_range(edge_index) {
            let next_edge = routing_graph.transition_edges[transition_index] as usize;
            if banned_edges.contains(&next_edge) {
                continue;
            }
            let Some((_, penalty_cost)) = transition_failure_mode_penalty(
                topology,
                metrics,
                routing_graph,
                automaton_state,
                edge_index,
                next_edge,
                fallback,
            ) else {
                continue;
            };
            let next_cost = cost + routing_graph.transition_costs[transition_index] + penalty_cost;
            let next_automaton_state = routing_graph
                .automaton
                .transition(automaton_state, next_edge);
            let next_key = SearchStateKey {
                edge_index: next_edge,
                automaton_state: next_automaton_state,
            };
            if next_cost + f64::EPSILON < *dist.get(&next_key).unwrap_or(&f64::INFINITY) {
                dist.insert(next_key, next_cost);
                previous.insert(next_key, Some(key));
                heap.push(State {
                    edge_index: next_edge,
                    automaton_state: next_automaton_state,
                    cost: next_cost,
                    score: next_cost,
                });
            }
        }
    }

    let Some(mut cursor) = best_state else {
        return Ok(best_path);
    };
    let mut edge_indexes = Vec::new();
    loop {
        edge_indexes.push(cursor.edge_index);
        let previous_state = previous.get(&cursor).copied().flatten();
        let Some(previous_state) = previous_state else {
            break;
        };
        cursor = previous_state;
    }
    edge_indexes.reverse();
    best_path = Some(RoutePath {
        edge_indexes,
        total_generalized_cost: best_cost,
    });
    Ok(best_path)
}

pub(crate) fn same_edge_reverse_pair(origin: &SnappedPoint, destination: &SnappedPoint) -> bool {
    matches!(
        (
            origin.snapped_edge_id,
            origin.snapped_edge_fraction,
            destination.snapped_edge_id,
            destination.snapped_edge_fraction
        ),
        (Some(origin_edge), Some(origin_fraction), Some(destination_edge), Some(destination_fraction))
            if origin_edge == destination_edge && origin_fraction > destination_fraction
    )
}

pub(crate) fn direct_same_edge_path(
    routing_graph: &RoutingGraph,
    origin: &SnappedPoint,
    destination: &SnappedPoint,
) -> Option<RoutePath> {
    let (Some(edge_id), Some(origin_fraction), Some(destination_fraction)) = (
        origin.snapped_edge_id,
        origin.snapped_edge_fraction,
        destination.snapped_edge_fraction,
    ) else {
        if origin.snapped_edge_id.is_none()
            && destination.snapped_edge_id.is_none()
            && origin.snapped_node_id == destination.snapped_node_id
        {
            return Some(RoutePath {
                edge_indexes: Vec::new(),
                total_generalized_cost: 0.0,
            });
        }
        return None;
    };
    if destination.snapped_edge_id != Some(edge_id) || origin_fraction > destination_fraction {
        return None;
    }
    let edge_cost = routing_graph.edge_costs[edge_id as usize];
    if !edge_cost.is_finite() {
        return None;
    }
    Some(RoutePath {
        edge_indexes: vec![edge_id as usize],
        total_generalized_cost: edge_cost * (destination_fraction - origin_fraction),
    })
}

pub(crate) fn path_respects_restriction_sequences(
    routing_graph: &RoutingGraph,
    edge_indexes: &[usize],
) -> bool {
    if !routing_graph.has_restriction_sequences() {
        return true;
    }

    let mut automaton_state = 0_usize;
    for &edge_index in edge_indexes {
        if routing_graph
            .automaton
            .prohibited_sequence_len(automaton_state, edge_index)
            .is_some()
        {
            return false;
        }
        automaton_state = routing_graph
            .automaton
            .transition(automaton_state, edge_index);
    }

    true
}

pub(crate) fn origin_edge_seeds(
    routing_graph: &RoutingGraph,
    origin: &SnappedPoint,
) -> Vec<(usize, f64)> {
    if let (Some(edge_id), Some(fraction)) = (origin.snapped_edge_id, origin.snapped_edge_fraction)
    {
        let edge_cost = routing_graph.edge_costs[edge_id as usize];
        if edge_cost.is_finite() {
            return vec![(edge_id as usize, edge_cost * (1.0 - fraction))];
        }
        return Vec::new();
    }
    routing_graph
        .outgoing_edges(origin.snapped_node_id as usize)
        .iter()
        .filter_map(|&edge_index| {
            let edge_cost = routing_graph.edge_costs[edge_index as usize];
            edge_cost
                .is_finite()
                .then_some((edge_index as usize, edge_cost))
        })
        .collect()
}

pub(crate) fn destination_edge_seeds(
    routing_graph: &RoutingGraph,
    destination: &SnappedPoint,
) -> Vec<(usize, f64)> {
    if let (Some(edge_id), Some(fraction)) = (
        destination.snapped_edge_id,
        destination.snapped_edge_fraction,
    ) {
        let edge_cost = routing_graph.edge_costs[edge_id as usize];
        if edge_cost.is_finite() {
            return vec![(edge_id as usize, edge_cost * fraction - edge_cost)];
        }
        return Vec::new();
    }
    routing_graph
        .incoming_edges(destination.snapped_node_id as usize)
        .iter()
        .map(|&edge_index| (edge_index as usize, 0.0))
        .collect()
}

pub(crate) fn reconstruct_bidirectional_route_path(
    scratch: &BidirectionalEdgeSearchScratch,
    meeting_edge: usize,
    total_generalized_cost: f64,
) -> RoutePath {
    let mut cursor = meeting_edge;
    let mut edge_indexes = Vec::new();
    loop {
        edge_indexes.push(cursor);
        let previous_edge = scratch.forward.link.get(cursor);
        if previous_edge == NO_PREVIOUS_EDGE {
            break;
        }
        cursor = previous_edge as usize;
    }
    edge_indexes.reverse();

    let mut cursor = meeting_edge;
    loop {
        let next_edge = scratch.backward.link.get(cursor);
        if next_edge == NO_PREVIOUS_EDGE {
            break;
        }
        edge_indexes.push(next_edge as usize);
        cursor = next_edge as usize;
    }

    RoutePath {
        edge_indexes,
        total_generalized_cost,
    }
}
