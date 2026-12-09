//! Dispatch of the queue engine: snap each endpoint once, route each
//! origin-destination pair once on the hierarchy without a route result,
//! and turn the edge paths into legs on links.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::Result;
use netweevil_query::{LabeledPoint, PreparedRoutingEngine, SnapOptions, SnappedPoint};

use crate::demand::{
    AgentDraft, CoordKey, DispatchReport, NO_SOURCE, PreparedDistribution, coord_key,
    prepare_distribution, zone_distribution,
};
use crate::links::{Leg, LinkGraph};
use crate::scenario::FleetConfig;
use crate::wall::{par_map, par_map_mut};
use crate::zones::PreparedZone;

/// Fixed routes by plan id (the id of an agent in the demand plan).
pub type RouteOverrides = Vec<Option<Arc<[u32]>>>;

/// The route of one draft.
pub(crate) struct RoutedDraft {
    pub(crate) legs: Vec<Leg>,
    /// Leg that starts at the pickup of a ride, or `u32::MAX`.
    pub(crate) via_leg: u32,
    /// Edge route, kept only on request.
    pub(crate) edges: Option<Arc<[u32]>>,
}

pub(crate) struct DispatchContext<'a> {
    pub(crate) fleet: &'a FleetConfig,
    /// Engine for the routes: free-flow, or with zone and live travel times.
    pub(crate) engine: &'a PreparedRoutingEngine,
    /// Engines with perturbed costs for agents on alternative routes.
    pub(crate) alternatives: &'a [Arc<PreparedRoutingEngine>],
    /// Edges closed for the mode of the fleet.
    pub(crate) closed_edges: Option<&'a [bool]>,
    pub(crate) links: &'a LinkGraph,
    pub(crate) zones: &'a [PreparedZone],
    pub(crate) network_bbox: [f64; 4],
    pub(crate) overrides: Option<&'a RouteOverrides>,
    pub(crate) keep_edges: bool,
}

type SnapMap = BTreeMap<CoordKey, usize>;

fn intern(map: &mut SnapMap, points: &mut Vec<[f64; 2]>, point: [f64; 2]) -> usize {
    *map.entry(coord_key(point)).or_insert_with(|| {
        points.push(point);
        points.len() - 1
    })
}

/// Routes `drafts`. Entry `i` of the result belongs to draft `i`; `None` is
/// a draft without a route.
pub(crate) fn route_drafts_fast(
    context: &DispatchContext<'_>,
    drafts: &mut [AgentDraft],
) -> Result<(Vec<Option<RoutedDraft>>, DispatchReport)> {
    let fleet = context.fleet;
    let fixed_demand = !fleet.demand.od_pairs.is_empty() || !fleet.demand.trips.is_empty();
    let origins = prepare_distribution(
        &fleet.demand.origins,
        context.network_bbox,
        context.zones,
        true,
        &fleet.fleet_id,
    )?;
    let destinations = prepare_distribution(
        &fleet.demand.destinations,
        context.network_bbox,
        context.zones,
        false,
        &fleet.fleet_id,
    )?;
    let matrix_zones: Vec<(PreparedDistribution<'_>, PreparedDistribution<'_>)> =
        match &fleet.demand.od_matrix {
            Some(matrix) => matrix
                .entries
                .iter()
                .map(|entry| {
                    Ok((
                        zone_distribution(context.zones, &entry.origin, &fleet.fleet_id)?,
                        zone_distribution(context.zones, &entry.destination, &fleet.fleet_id)?,
                    ))
                })
                .collect::<Result<_>>()?,
            None => Vec::new(),
        };
    let retryable = !fixed_demand
        && (fleet.demand.od_matrix.is_some() || (origins.retryable() && destinations.retryable()));
    let rounds = if retryable { 6 } else { 1 };
    let search_distance_m = SnapOptions::default().max_distance_m;
    let path_ok = |path: &[u32]| {
        !path.is_empty()
            && context
                .closed_edges
                .is_none_or(|closed| !path.iter().any(|edge| closed[*edge as usize]))
    };

    let mut paths: Vec<Option<(Vec<u32>, Option<usize>)>> = Vec::with_capacity(drafts.len());
    let mut errors: Vec<Option<String>> = vec![None; drafts.len()];
    paths.resize_with(drafts.len(), || None);
    let mut todo: Vec<usize> = Vec::with_capacity(drafts.len());
    for (index, draft) in drafts.iter().enumerate() {
        let fixed = context
            .overrides
            .and_then(|overrides| overrides.get(draft.agent_id as usize))
            .and_then(|route| route.as_deref())
            .or_else(|| {
                (draft.source_index != NO_SOURCE)
                    .then(|| fleet.demand.trips.get(draft.source_index as usize))
                    .flatten()
                    .map(|trip| trip.route.as_slice())
                    .filter(|route| !route.is_empty())
            });
        match fixed {
            Some(route)
                if route
                    .iter()
                    .all(|edge| (*edge as usize) < context.links.edge_link.len()) =>
            {
                paths[index] = Some((route.to_vec(), None));
            }
            Some(_) => errors[index] = Some("fixed route has an unknown edge id".to_string()),
            None => todo.push(index),
        }
    }

    for round in 0..rounds {
        if todo.is_empty() {
            break;
        }
        // Snap each endpoint of this round once.
        let (mut origin_map, mut origin_points) = (SnapMap::new(), Vec::new());
        let (mut destination_map, mut destination_points) = (SnapMap::new(), Vec::new());
        // (draft, origin slot, destination slot, engine variant) per leg.
        let mut jobs: Vec<(usize, usize, usize, usize)> = Vec::with_capacity(todo.len());
        for &index in &todo {
            let draft = &mut drafts[index];
            let variant = if draft.wants_alternative && !context.alternatives.is_empty() {
                1 + draft.rng.next_index(context.alternatives.len())
            } else {
                0
            };
            let mut leg = |from: [f64; 2], to: [f64; 2], variant: usize| {
                jobs.push((
                    index,
                    intern(&mut origin_map, &mut origin_points, from),
                    intern(&mut destination_map, &mut destination_points, to),
                    variant,
                ));
            };
            match draft.via {
                Some(via) => {
                    leg(draft.origin, via, 0);
                    leg(via, draft.destination, 0);
                }
                None => leg(draft.origin, draft.destination, variant),
            }
        }
        let snap = |points: &[[f64; 2]], is_origin: bool| -> Vec<Option<Vec<SnappedPoint>>> {
            par_map(points, |point| {
                context
                    .engine
                    .snap_route_candidates(
                        &LabeledPoint {
                            id: String::new(),
                            lon: point[0],
                            lat: point[1],
                            z: None,
                        },
                        search_distance_m,
                        is_origin,
                    )
                    .ok()
            })
        };
        let origin_snaps = snap(&origin_points, true);
        let destination_snaps = snap(&destination_points, false);

        // Route each (origin, destination, variant) once.
        let mut unique: BTreeMap<(usize, usize, usize), usize> = BTreeMap::new();
        let mut pairs: Vec<(usize, usize, usize)> = Vec::new();
        let job_pair: Vec<usize> = jobs
            .iter()
            .map(|&(_, origin, destination, variant)| {
                *unique
                    .entry((origin, destination, variant))
                    .or_insert_with(|| {
                        pairs.push((origin, destination, variant));
                        pairs.len() - 1
                    })
            })
            .collect();
        let routed: Vec<Result<Vec<u32>, String>> =
            par_map(&pairs, |&(origin, destination, variant)| {
                let (Some(from), Some(to)) =
                    (&origin_snaps[origin], &destination_snaps[destination])
                else {
                    return Err("no routable edge near an endpoint".to_string());
                };
                let engine = match variant {
                    0 => context.engine,
                    variant => context.alternatives[variant - 1].as_ref(),
                };
                let route = |engine: &PreparedRoutingEngine| match engine
                    .edge_path_between_candidates(from, to)
                {
                    Ok(Some(path)) if path_ok(&path) => Ok(path),
                    Ok(_) => Err("no route between the endpoints".to_string()),
                    Err(error) => Err(error.to_string()),
                };
                // An alternative that crosses a closure gives way to the
                // route of the main engine.
                match route(engine) {
                    Err(_) if variant > 0 => route(context.engine),
                    outcome => outcome,
                }
            });

        let mut failed = Vec::new();
        let mut cursor = 0;
        while cursor < jobs.len() {
            let index = jobs[cursor].0;
            let legs = if drafts[index].via.is_some() { 2 } else { 1 };
            let first = &routed[job_pair[cursor]];
            let outcome = if legs == 2 {
                match (first, &routed[job_pair[cursor + 1]]) {
                    (Ok(to_pickup), Ok(trip)) => {
                        let shared_edge = to_pickup.last() == trip.first();
                        let mut route = to_pickup.clone();
                        route.extend_from_slice(&trip[usize::from(shared_edge)..]);
                        let via = to_pickup.len();
                        let via = (via < route.len()).then_some(via);
                        Ok((route, via))
                    }
                    (Err(error), _) | (_, Err(error)) => Err(error.clone()),
                }
            } else {
                first.clone().map(|route| (route, None))
            };
            match outcome {
                Ok(path) => {
                    paths[index] = Some(path);
                    errors[index] = None;
                }
                Err(error) => {
                    errors[index] = Some(error);
                    failed.push(index);
                }
            }
            cursor += legs;
        }
        todo = failed;
        if round + 1 < rounds {
            // Draw new endpoints for the drafts without a route. Rides keep
            // their pickup and vehicle.
            todo.retain(|&index| drafts[index].via.is_none());
            for &index in &todo {
                let draft = &mut drafts[index];
                let (from, to) = match matrix_zones.get(draft.source_index as usize) {
                    Some((from, to)) if draft.source_index != NO_SOURCE => (from, to),
                    _ => (&origins, &destinations),
                };
                draft.origin = from.sample(&mut draft.rng);
                draft.destination = to.sample(&mut draft.rng);
            }
        }
    }

    let links = context.links;
    let keep_edges = context.keep_edges;
    let routed: Vec<Option<RoutedDraft>> = par_map_mut(&mut paths, |path| {
        let (edges, via) = path.take()?;
        let (legs, via_leg) = links.legs_of(&edges, via);
        Some(RoutedDraft {
            legs,
            via_leg: via_leg.unwrap_or(u32::MAX),
            edges: keep_edges.then(|| Arc::from(edges)),
        })
    });
    let mut report = DispatchReport {
        requested: drafts.len() as u32,
        ..DispatchReport::default()
    };
    for (route, error) in routed.iter().zip(errors) {
        if route.is_some() {
            report.dispatched += 1;
        } else {
            report.failed += 1;
            if report.sample_errors.len() < 5 {
                report
                    .sample_errors
                    .push(error.unwrap_or_else(|| "no route".to_string()));
            }
        }
    }
    Ok((routed, report))
}
