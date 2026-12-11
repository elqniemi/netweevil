use std::collections::HashMap;
use std::hash::BuildHasher;

use anyhow::{Result, bail};

use crate::backward::{BackwardStateKey, BackwardStep};
use crate::model::{
    AccessMode, TransitBundle, TransitConnection, TransitLeg, TransitLegType, TransitModeOptions,
    TransitRouteRequest, TransitRouteStop, TransitRouteStopSegment, TransitRouteSummary,
    TransitShape, TransitStreetPath,
};
use crate::runtime::{PrevStep, StateKey, TransitRuntime};
use crate::shape_points::TransitShapePoints;

pub(crate) fn reconstruct_legs<S: BuildHasher>(
    bundle: &TransitBundle,
    runtime: &TransitRuntime,
    request: &TransitRouteRequest,
    prev: &HashMap<StateKey, PrevStep, S>,
    final_state: StateKey,
    arrival_s: u32,
    egress_time_s: u32,
    egress_mode: AccessMode,
    egress_network_path: Option<crate::model::TransitStreetPath>,
) -> Result<Vec<TransitLeg>> {
    let final_stop = &bundle.stops[final_state.stop_index as usize];
    let mut legs = vec![TransitLeg {
        leg_type: TransitLegType::Egress,
        from_id: final_stop.stop_id.clone(),
        to_id: request.destination.id.clone(),
        from_name: final_stop.name.clone(),
        to_name: request.destination.id.clone(),
        departure_s: arrival_s.saturating_sub(egress_time_s),
        arrival_s,
        mode: None,
        street_mode: Some(egress_mode),
        route_id: None,
        route_short_name: None,
        trip_id: None,
        run_index: None,
        headsign: None,
        geometry: street_geometry_if_requested(
            request,
            egress_network_path.as_ref(),
            [final_stop.lon, final_stop.lat],
            [request.destination.lon, request.destination.lat],
        ),
        geometry_elevation_source: None,
        network_path: egress_network_path,
    }];
    let mut cursor = final_state;
    while let Some(step) = prev.get(&cursor) {
        match step {
            PrevStep::Access {
                from_id,
                from_name,
                from_lon,
                from_lat,
                departure_s,
                time_s,
                mode,
                network_path,
            } => {
                let stop = &bundle.stops[cursor.stop_index as usize];
                let access_s = *time_s;
                legs.push(TransitLeg {
                    leg_type: TransitLegType::Access,
                    from_id: from_id.clone(),
                    to_id: stop.stop_id.clone(),
                    from_name: from_name.clone(),
                    to_name: stop.name.clone(),
                    departure_s: *departure_s,
                    arrival_s: departure_s.saturating_add(access_s),
                    mode: None,
                    street_mode: Some(*mode),
                    route_id: None,
                    route_short_name: None,
                    trip_id: None,
                    run_index: None,
                    headsign: None,
                    geometry: street_geometry_if_requested(
                        request,
                        network_path.as_ref(),
                        [*from_lon, *from_lat],
                        [stop.lon, stop.lat],
                    ),
                    geometry_elevation_source: None,
                    network_path: network_path.clone(),
                });
                break;
            }
            PrevStep::Transfer {
                previous,
                departure_s,
                travel_time_s,
                network_transfer,
            } => {
                let network_path = runtime.transfer_path(*network_transfer)?;
                let from = &bundle.stops[previous.stop_index as usize];
                let to = &bundle.stops[cursor.stop_index as usize];
                let walk_s = *travel_time_s;
                legs.push(TransitLeg {
                    leg_type: TransitLegType::Transfer,
                    from_id: from.stop_id.clone(),
                    to_id: to.stop_id.clone(),
                    from_name: from.name.clone(),
                    to_name: to.name.clone(),
                    departure_s: *departure_s,
                    arrival_s: departure_s.saturating_add(walk_s),
                    mode: None,
                    street_mode: Some(AccessMode::Walk),
                    route_id: None,
                    route_short_name: None,
                    trip_id: None,
                    run_index: None,
                    headsign: None,
                    geometry: street_geometry_if_requested(
                        request,
                        network_path.as_ref(),
                        [from.lon, from.lat],
                        [to.lon, to.lat],
                    ),
                    geometry_elevation_source: None,
                    network_path,
                });
                cursor = *previous;
            }
            PrevStep::Transit {
                previous,
                connection,
            } => {
                let from = &bundle.stops[connection.from_stop_index as usize];
                let to = &bundle.stops[connection.to_stop_index as usize];
                let route = &bundle.routes[connection.route_index as usize];
                let trip = &bundle.trips[connection.trip_index as usize];
                let _ = runtime;
                legs.push(TransitLeg {
                    leg_type: TransitLegType::Transit,
                    from_id: from.stop_id.clone(),
                    to_id: to.stop_id.clone(),
                    from_name: from.name.clone(),
                    to_name: to.name.clone(),
                    departure_s: connection.departure_s,
                    arrival_s: connection.arrival_s,
                    mode: Some(route.mode),
                    street_mode: None,
                    route_id: Some(route.route_id.clone()),
                    route_short_name: Some(route.short_name.clone()),
                    trip_id: Some(trip.trip_id.clone()),
                    run_index: Some(connection.run_index),
                    headsign: Some(trip.headsign.clone()),
                    geometry: transit_connection_geometry_if_requested(
                        request,
                        bundle,
                        *connection,
                    ),
                    geometry_elevation_source: None,
                    network_path: None,
                });
                cursor = *previous;
            }
        }
    }
    legs.reverse();
    Ok(legs)
}

/// Materializes an arrive-by journey from the latest-departure scan. The
/// scan's step chain already runs from the origin towards the destination, so
/// legs are emitted chronologically and every clock time is the concrete
/// scheduled one: the access leg is anchored to the first boarding, transfer
/// walks start a transfer slack after the preceding alighting, and the egress
/// leg starts at the last alighting. Returns the journey arrival time with the
/// legs.
#[allow(clippy::too_many_arguments)]
pub(crate) fn reconstruct_arrive_by_legs<S: BuildHasher>(
    runtime: &TransitRuntime<'_>,
    request: &TransitRouteRequest,
    next: &HashMap<BackwardStateKey, BackwardStep, S>,
    start_state: BackwardStateKey,
    departure_s: u32,
    access_time_s: u32,
    access_mode: AccessMode,
    access_network_path: Option<TransitStreetPath>,
) -> Result<(u32, Vec<TransitLeg>)> {
    let bundle = runtime.bundle;
    let access_stop = &bundle.stops[start_state.stop_index as usize];
    let mut previous_arrival_s = departure_s.saturating_add(access_time_s);
    let mut legs = vec![TransitLeg {
        leg_type: TransitLegType::Access,
        from_id: request.origin.id.clone(),
        to_id: access_stop.stop_id.clone(),
        from_name: request.origin.id.clone(),
        to_name: access_stop.name.clone(),
        departure_s,
        arrival_s: previous_arrival_s,
        mode: None,
        street_mode: Some(access_mode),
        route_id: None,
        route_short_name: None,
        trip_id: None,
        run_index: None,
        headsign: None,
        geometry: street_geometry_if_requested(
            request,
            access_network_path.as_ref(),
            [request.origin.lon, request.origin.lat],
            [access_stop.lon, access_stop.lat],
        ),
        geometry_elevation_source: None,
        network_path: access_network_path,
    }];

    let mut cursor = start_state;
    loop {
        let Some(step) = next.get(&cursor) else {
            bail!("arrive-by journey chain ended before reaching the destination");
        };
        match step {
            BackwardStep::Board { next } => cursor = *next,
            BackwardStep::Ride { connection, next } => {
                let from = &bundle.stops[connection.from_stop_index as usize];
                let to = &bundle.stops[connection.to_stop_index as usize];
                let route = &bundle.routes[connection.route_index as usize];
                let trip = &bundle.trips[connection.trip_index as usize];
                legs.push(TransitLeg {
                    leg_type: TransitLegType::Transit,
                    from_id: from.stop_id.clone(),
                    to_id: to.stop_id.clone(),
                    from_name: from.name.clone(),
                    to_name: to.name.clone(),
                    departure_s: connection.departure_s,
                    arrival_s: connection.arrival_s,
                    mode: Some(route.mode),
                    street_mode: None,
                    route_id: Some(route.route_id.clone()),
                    route_short_name: Some(route.short_name.clone()),
                    trip_id: Some(trip.trip_id.clone()),
                    run_index: Some(connection.run_index),
                    headsign: Some(trip.headsign.clone()),
                    geometry: transit_connection_geometry_if_requested(
                        request,
                        bundle,
                        *connection,
                    ),
                    geometry_elevation_source: None,
                    network_path: None,
                });
                previous_arrival_s = connection.arrival_s;
                cursor = *next;
            }
            BackwardStep::Transfer {
                next,
                travel_time_s,
                network_transfer,
            } => {
                let network_path = runtime.transfer_path(*network_transfer)?;
                let from = &bundle.stops[cursor.stop_index as usize];
                let to = &bundle.stops[next.stop_index as usize];
                let transfer_departure_s =
                    previous_arrival_s.saturating_add(request.modes.transfer_slack_s);
                previous_arrival_s = transfer_departure_s.saturating_add(*travel_time_s);
                legs.push(TransitLeg {
                    leg_type: TransitLegType::Transfer,
                    from_id: from.stop_id.clone(),
                    to_id: to.stop_id.clone(),
                    from_name: from.name.clone(),
                    to_name: to.name.clone(),
                    departure_s: transfer_departure_s,
                    arrival_s: previous_arrival_s,
                    mode: None,
                    street_mode: Some(AccessMode::Walk),
                    route_id: None,
                    route_short_name: None,
                    trip_id: None,
                    run_index: None,
                    headsign: None,
                    geometry: street_geometry_if_requested(
                        request,
                        network_path.as_ref(),
                        [from.lon, from.lat],
                        [to.lon, to.lat],
                    ),
                    geometry_elevation_source: None,
                    network_path,
                });
                cursor = *next;
            }
            BackwardStep::Egress {
                time_s,
                mode,
                network_path,
            } => {
                let from = &bundle.stops[cursor.stop_index as usize];
                let arrival_s = previous_arrival_s.saturating_add(*time_s);
                legs.push(TransitLeg {
                    leg_type: TransitLegType::Egress,
                    from_id: from.stop_id.clone(),
                    to_id: request.destination.id.clone(),
                    from_name: from.name.clone(),
                    to_name: request.destination.id.clone(),
                    departure_s: previous_arrival_s,
                    arrival_s,
                    mode: None,
                    street_mode: Some(*mode),
                    route_id: None,
                    route_short_name: None,
                    trip_id: None,
                    run_index: None,
                    headsign: None,
                    geometry: street_geometry_if_requested(
                        request,
                        network_path.as_ref(),
                        [from.lon, from.lat],
                        [request.destination.lon, request.destination.lat],
                    ),
                    geometry_elevation_source: None,
                    network_path: network_path.clone(),
                });
                return Ok((arrival_s, legs));
            }
        }
    }
}

pub(crate) fn coalesce_transit_legs(legs: &mut Vec<TransitLeg>) {
    let mut coalesced = Vec::<TransitLeg>::new();
    for leg in legs.drain(..) {
        if let Some(last) = coalesced.last_mut()
            && last.leg_type == TransitLegType::Transit
            && leg.leg_type == TransitLegType::Transit
            && last.run_index == leg.run_index
            && last.to_id == leg.from_id
        {
            last.to_id = leg.to_id;
            last.to_name = leg.to_name;
            last.arrival_s = leg.arrival_s;
            last.geometry.extend(leg.geometry.into_iter().skip(1));
            continue;
        }
        coalesced.push(leg);
    }
    *legs = coalesced;
    split_indoor_legs(legs);
}

/// Moves the indoor part of an access or egress path into its own `indoor`
/// leg, before the access leg or after the egress leg. The street leg keeps
/// the rest of the time, distance and geometry.
pub(crate) fn split_indoor_legs(legs: &mut Vec<TransitLeg>) {
    if !legs.iter().any(|leg| {
        leg.network_path
            .as_ref()
            .is_some_and(|path| path.indoor.is_some())
    }) {
        return;
    }
    let mut out = Vec::with_capacity(legs.len() + 2);
    for mut leg in legs.drain(..) {
        let access = leg.leg_type == TransitLegType::Access;
        if !access && leg.leg_type != TransitLegType::Egress {
            out.push(leg);
            continue;
        }
        let Some(part) = leg.network_path.as_mut().and_then(|p| p.indoor.take()) else {
            out.push(leg);
            continue;
        };
        let time_s = part
            .travel_time_s
            .min(leg.arrival_s.saturating_sub(leg.departure_s));
        let n = part.geometry.len();
        // Remove the indoor stretch from the street geometry (keeping the
        // shared entrance point).
        let trim = |geometry: &mut Vec<[f64; 3]>| {
            if n >= 2 && geometry.len() > n {
                if access {
                    geometry.drain(..n - 1);
                } else {
                    geometry.truncate(geometry.len() + 1 - n);
                }
            }
        };
        trim(&mut leg.geometry);
        if let Some(path) = leg.network_path.as_mut() {
            path.travel_time_s = path.travel_time_s.saturating_sub(time_s);
            if let Some(d) = path.distance_m.as_mut() {
                *d = (*d - part.distance_m).max(0.0);
            }
            trim(&mut path.geometry);
        }
        let mut indoor = TransitLeg {
            leg_type: TransitLegType::Indoor,
            from_id: String::new(),
            to_id: String::new(),
            from_name: String::new(),
            to_name: String::new(),
            departure_s: 0,
            arrival_s: 0,
            mode: None,
            street_mode: None,
            route_id: None,
            route_short_name: None,
            trip_id: None,
            run_index: None,
            headsign: None,
            geometry: part.geometry.clone(),
            geometry_elevation_source: Some("indoor".into()),
            network_path: None,
        };
        let entrance = (part.entrance_id.clone(), part.entrance_name.clone());
        let path = crate::model::TransitStreetPath {
            travel_time_s: time_s,
            distance_m: Some(part.distance_m),
            edge_path: Vec::new(),
            geometry: part.geometry.clone(),
            components: Default::default(),
            indoor: Some(part),
        };
        indoor.network_path = Some(path);
        if access {
            indoor.from_id = std::mem::replace(&mut leg.from_id, entrance.0.clone());
            indoor.from_name = std::mem::replace(&mut leg.from_name, entrance.1.clone());
            (indoor.to_id, indoor.to_name) = entrance;
            indoor.departure_s = leg.departure_s;
            indoor.arrival_s = leg.departure_s.saturating_add(time_s);
            leg.departure_s = indoor.arrival_s;
            out.push(indoor);
            out.push(leg);
        } else {
            indoor.to_id = std::mem::replace(&mut leg.to_id, entrance.0.clone());
            indoor.to_name = std::mem::replace(&mut leg.to_name, entrance.1.clone());
            (indoor.from_id, indoor.from_name) = entrance;
            indoor.arrival_s = leg.arrival_s;
            indoor.departure_s = leg.arrival_s.saturating_sub(time_s);
            leg.arrival_s = indoor.departure_s;
            out.push(leg);
            out.push(indoor);
        }
    }
    *legs = out;
}

pub(crate) fn build_transit_route_stops(legs: &[TransitLeg]) -> Vec<TransitRouteStop> {
    let mut stops = Vec::new();
    for leg in legs
        .iter()
        .filter(|leg| leg.leg_type == TransitLegType::Transit)
    {
        let Some((&from, &to)) = leg.geometry.first().zip(leg.geometry.last()) else {
            continue;
        };
        if stops
            .last()
            .is_none_or(|stop: &TransitRouteStop| stop.stop_id != leg.from_id)
        {
            stops.push(TransitRouteStop {
                sequence: stops.len() as u32 + 1,
                stop_id: leg.from_id.clone(),
                stop_name: leg.from_name.clone(),
                lon: from[0],
                lat: from[1],
                z: None,
                arrival_s: None,
                departure_s: Some(leg.departure_s),
                mode: leg.mode,
                route_id: leg.route_id.clone(),
                route_short_name: leg.route_short_name.clone(),
                trip_id: leg.trip_id.clone(),
                headsign: leg.headsign.clone(),
            });
        } else if let Some(previous) = stops.last_mut() {
            previous.departure_s = Some(leg.departure_s);
            previous.mode = leg.mode;
            previous.route_id = leg.route_id.clone();
            previous.route_short_name = leg.route_short_name.clone();
            previous.trip_id = leg.trip_id.clone();
            previous.headsign = leg.headsign.clone();
        }
        stops.push(TransitRouteStop {
            sequence: stops.len() as u32 + 1,
            stop_id: leg.to_id.clone(),
            stop_name: leg.to_name.clone(),
            lon: to[0],
            lat: to[1],
            z: None,
            arrival_s: Some(leg.arrival_s),
            departure_s: None,
            mode: leg.mode,
            route_id: leg.route_id.clone(),
            route_short_name: leg.route_short_name.clone(),
            trip_id: leg.trip_id.clone(),
            headsign: leg.headsign.clone(),
        });
    }
    stops
}

pub(crate) fn build_transit_route_stop_segments(
    legs: &[TransitLeg],
) -> Vec<TransitRouteStopSegment> {
    legs.iter()
        .filter(|leg| leg.leg_type == TransitLegType::Transit)
        .enumerate()
        .map(|(index, leg)| TransitRouteStopSegment {
            segment_index: index as u32 + 1,
            from_stop_id: leg.from_id.clone(),
            to_stop_id: leg.to_id.clone(),
            from_stop_name: leg.from_name.clone(),
            to_stop_name: leg.to_name.clone(),
            departure_s: leg.departure_s,
            arrival_s: leg.arrival_s,
            duration_s: leg.arrival_s.saturating_sub(leg.departure_s),
            mode: leg.mode,
            route_id: leg.route_id.clone(),
            route_short_name: leg.route_short_name.clone(),
            trip_id: leg.trip_id.clone(),
            headsign: leg.headsign.clone(),
            geometry: leg.geometry.clone(),
            geometry_elevation_source: leg.geometry_elevation_source.clone(),
        })
        .collect()
}

pub(crate) fn transit_leg_minimums_enabled(modes: &TransitModeOptions) -> bool {
    modes.min_transit_leg_duration_s > 0 || modes.min_transit_leg_distance_m > 0.0
}

pub(crate) fn transit_legs_satisfy_minimums(
    bundle: &TransitBundle,
    legs: &[TransitLeg],
    modes: &TransitModeOptions,
) -> bool {
    legs.iter()
        .filter(|leg| leg.leg_type == TransitLegType::Transit)
        .all(|leg| transit_leg_satisfies_minimums(bundle, leg, modes))
}

fn transit_leg_satisfies_minimums(
    bundle: &TransitBundle,
    leg: &TransitLeg,
    modes: &TransitModeOptions,
) -> bool {
    if !transit_leg_minimums_enabled(modes) {
        return true;
    }

    let duration_ok = modes.min_transit_leg_duration_s == 0
        || leg.arrival_s.saturating_sub(leg.departure_s) >= modes.min_transit_leg_duration_s;
    let distance_ok = modes.min_transit_leg_distance_m <= 0.0
        || transit_leg_distance_m(bundle, leg)
            .is_some_and(|distance_m| distance_m >= modes.min_transit_leg_distance_m);

    if modes.min_transit_leg_duration_s > 0 && modes.min_transit_leg_distance_m > 0.0 {
        duration_ok || distance_ok
    } else {
        duration_ok && distance_ok
    }
}

fn transit_leg_distance_m(bundle: &TransitBundle, leg: &TransitLeg) -> Option<f64> {
    if leg.geometry.len() >= 2 {
        return Some(linestring_distance_m(&leg.geometry));
    }

    let from = bundle
        .stops
        .iter()
        .find(|stop| stop.stop_id == leg.from_id)?;
    let to = bundle.stops.iter().find(|stop| stop.stop_id == leg.to_id)?;
    Some(haversine_m(from.lon, from.lat, to.lon, to.lat))
}

fn linestring_distance_m(points: &[[f64; 3]]) -> f64 {
    points
        .windows(2)
        .map(|window| haversine_m(window[0][0], window[0][1], window[1][0], window[1][1]))
        .sum()
}

pub(crate) fn summarize_legs(
    departure_s: u32,
    arrival_s: u32,
    legs: &[TransitLeg],
) -> TransitRouteSummary {
    let mut summary = TransitRouteSummary {
        departure_s,
        arrival_s: Some(arrival_s),
        total_travel_time_s: Some(arrival_s.saturating_sub(departure_s)),
        ..TransitRouteSummary::default()
    };
    let mut previous_arrival = departure_s;
    for leg in legs {
        if leg.departure_s > previous_arrival {
            summary.wait_time_s += leg.departure_s - previous_arrival;
        }
        let duration = leg.arrival_s.saturating_sub(leg.departure_s);
        match leg.leg_type {
            TransitLegType::Access | TransitLegType::Egress => {
                summary.access_egress_time_s += duration
            }
            TransitLegType::Indoor => summary.indoor_time_s += duration,
            TransitLegType::Transfer => summary.transfer_time_s += duration,
            TransitLegType::Transit => {
                summary.transit_time_s += duration;
                summary.boarding_count += 1;
            }
        }
        previous_arrival = leg.arrival_s;
    }
    summary
}

fn geometry_if_requested(
    request: &TransitRouteRequest,
    from: [f64; 2],
    to: [f64; 2],
) -> Vec<[f64; 3]> {
    if transit_geometry_requested(request) {
        vec![[from[0], from[1], 0.0], [to[0], to[1], 0.0]]
    } else {
        Vec::new()
    }
}

fn street_geometry_if_requested(
    request: &TransitRouteRequest,
    path: Option<&crate::model::TransitStreetPath>,
    from: [f64; 2],
    to: [f64; 2],
) -> Vec<[f64; 3]> {
    if transit_geometry_requested(request)
        && let Some(path) = path
        && !path.geometry.is_empty()
    {
        return path.geometry.clone();
    }
    geometry_if_requested(request, from, to)
}

fn transit_connection_geometry_if_requested(
    request: &TransitRouteRequest,
    bundle: &TransitBundle,
    connection: TransitConnection,
) -> Vec<[f64; 3]> {
    if transit_geometry_requested(request) {
        transit_connection_geometry(bundle, connection)
            .into_iter()
            .map(|point| [point[0], point[1], 0.0])
            .collect()
    } else {
        Vec::new()
    }
}

fn transit_geometry_requested(request: &TransitRouteRequest) -> bool {
    request.returns.include_geometry
        || request.returns.include_stops
        || request.returns.include_stop_segments
}

pub(crate) fn transit_connection_geometry(
    bundle: &TransitBundle,
    connection: TransitConnection,
) -> Vec<[f64; 2]> {
    transit_connection_geometry_cached(bundle, connection, &mut ShapePointIndexCache::default())
}

/// Memoizes the nearest-shape-point search per (shape, stop) pair. Segment
/// materialization touches the same trip shapes many times; without the cache
/// every segment re-scans the full shape polyline twice. A circular line
/// passes a stop more than once, so a stop can have several nearest points.
#[derive(Default)]
pub(crate) struct ShapePointIndexCache {
    indexes: HashMap<(u32, u32), Vec<usize>>,
}

impl ShapePointIndexCache {
    fn find(&mut self, shape: &TransitShape, shape_index: u32, stop_index: u32, point: [f64; 2]) {
        self.indexes
            .entry((shape_index, stop_index))
            .or_insert_with(|| nearest_shape_point_indexes(&shape.points, point));
    }

    fn get(&self, shape_index: u32, stop_index: u32) -> &[usize] {
        &self.indexes[&(shape_index, stop_index)]
    }
}

pub(crate) fn transit_connection_geometry_cached(
    bundle: &TransitBundle,
    connection: TransitConnection,
    cache: &mut ShapePointIndexCache,
) -> Vec<[f64; 2]> {
    let from = &bundle.stops[connection.from_stop_index as usize];
    let to = &bundle.stops[connection.to_stop_index as usize];
    let from_point = [from.lon, from.lat];
    let to_point = [to.lon, to.lat];
    let Some(shape_index) = bundle.trips[connection.trip_index as usize].shape_index else {
        return vec![from_point, to_point];
    };
    let Some(shape) = bundle.shapes.get(shape_index as usize) else {
        return vec![from_point, to_point];
    };
    if shape.points.len() < 2 {
        return vec![from_point, to_point];
    }
    cache.find(shape, shape_index, connection.from_stop_index, from_point);
    cache.find(shape, shape_index, connection.to_stop_index, to_point);
    let (from_index, to_index) = shape_visit(
        cache.get(shape_index, connection.from_stop_index),
        cache.get(shape_index, connection.to_stop_index),
    );
    shape_geometry_between_stops(shape, from_point, to_point, from_index, to_index)
}

fn shape_geometry_between_stops(
    shape: &TransitShape,
    from: [f64; 2],
    to: [f64; 2],
    from_index: usize,
    to_index: usize,
) -> Vec<[f64; 2]> {
    let mut geometry = Vec::new();
    push_unique_point(&mut geometry, from);
    if from_index <= to_index {
        for index in from_index..=to_index {
            push_unique_point(&mut geometry, shape.points.get(index));
        }
    } else {
        for index in (to_index..=from_index).rev() {
            push_unique_point(&mut geometry, shape.points.get(index));
        }
    }
    push_unique_point(&mut geometry, to);
    if geometry.len() < 2 {
        vec![from, to]
    } else {
        geometry
    }
}

/// The part of a shape between two stops that follow each other in a trip:
/// the shortest stretch that runs forwards, or the first point of each when
/// the shape never runs from one to the other.
fn shape_visit(from: &[usize], to: &[usize]) -> (usize, usize) {
    let mut best = (from[0], to[0]);
    if from.len() == 1 && to.len() == 1 {
        return best;
    }
    let mut shortest = usize::MAX;
    for &to_index in to {
        // Both lists are in shape order: the last visit before this one.
        let before = from.partition_point(|&index| index < to_index);
        if before > 0 && to_index - from[before - 1] < shortest {
            shortest = to_index - from[before - 1];
            best = (from[before - 1], to_index);
        }
    }
    best
}

/// The points of a shape nearest to a place, in shape order: several when
/// the shape passes the same point more than once, never none.
fn nearest_shape_point_indexes(points: &TransitShapePoints, target: [f64; 2]) -> Vec<usize> {
    let mut nearest = f64::INFINITY;
    let mut indexes = vec![0];
    points.for_each(|index, point| {
        // The latitude difference alone is a lower bound of the distance, and
        // rules most points out without the cosine.
        let dy = point[1] - target[1];
        if dy * dy > nearest {
            return;
        }
        let distance = point_distance_key(point, target);
        if distance < nearest {
            nearest = distance;
            indexes.clear();
            indexes.push(index);
        } else if distance == nearest && indexes.last() != Some(&index) {
            indexes.push(index);
        }
    });
    indexes
}

fn point_distance_key(left: [f64; 2], right: [f64; 2]) -> f64 {
    let mean_lat = ((left[1] + right[1]) * 0.5).to_radians();
    let lon_scale = mean_lat.cos().max(0.01);
    let dx = (left[0] - right[0]) * lon_scale;
    let dy = left[1] - right[1];
    dx.mul_add(dx, dy * dy)
}

fn push_unique_point(points: &mut Vec<[f64; 2]>, point: [f64; 2]) {
    if points
        .last()
        .is_none_or(|last| (last[0] - point[0]).abs() > 1e-10 || (last[1] - point[1]).abs() > 1e-10)
    {
        points.push(point);
    }
}

pub(crate) fn seconds_for_distance(distance_m: f64, speed_kph: f64) -> u32 {
    if speed_kph <= 0.0 {
        return u32::MAX / 4;
    }
    if distance_m == 0.0 && speed_kph.is_finite() {
        return 0;
    }
    ((distance_m / (speed_kph * 1000.0 / 3600.0)).ceil() as u32).max(1)
}

pub(crate) fn haversine_m(lon_a: f64, lat_a: f64, lon_b: f64, lat_b: f64) -> f64 {
    let earth_radius_m = 6_371_000.0_f64;
    let lat1 = lat_a.to_radians();
    let lat2 = lat_b.to_radians();
    let dlat = (lat_b - lat_a).to_radians();
    let dlon = (lon_b - lon_a).to_radians();
    let a = (dlat / 2.0).sin().powi(2) + lat1.cos() * lat2.cos() * (dlon / 2.0).sin().powi(2);
    2.0 * earth_radius_m * a.clamp(0.0, 1.0).sqrt().asin()
}
