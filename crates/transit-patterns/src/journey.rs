//! Turns the rides of a found journey into the legs of a route result.

use anyhow::{Context, Result};

use super::raptor::Ride;
use super::router::{PatternTransitRouter, WalkSet};
use super::{LONG_SHAPE, PatternTimetable, STOP_MASK};
use netweevil_transit::internals::StreetCandidate;
use netweevil_transit::internals::{
    build_transit_route_stop_segments, build_transit_route_stops, coalesce_transit_legs,
    nearest_shape_point_indexes, shape_geometry_between_stops, shape_visit,
    street_geometry_if_requested, summarize_legs, transit_geometry_requested,
};
use netweevil_transit::{
    TransitLeg, TransitLegType, TransitOutcome, TransitRouteRequest, TransitRouteResult,
    TransitShape,
};

/// A leg on foot or by another street mode, without its end points.
fn street_leg(leg_type: TransitLegType, departure_s: u32, time_s: u32) -> TransitLeg {
    TransitLeg {
        leg_type,
        from_id: String::new(),
        to_id: String::new(),
        from_name: String::new(),
        to_name: String::new(),
        departure_s,
        arrival_s: departure_s.saturating_add(time_s),
        mode: None,
        street_mode: None,
        route_id: None,
        route_short_name: None,
        trip_id: None,
        run_index: None,
        headsign: None,
        geometry: Vec::new(),
        geometry_elevation_source: None,
        network_path: None,
    }
}

impl PatternTransitRouter {
    /// The result of a journey that leaves the origin at `departure_s` and
    /// takes `rides` in order.
    pub(super) fn route_result(
        &self,
        request: &TransitRouteRequest,
        walks: &WalkSet,
        access: &[StreetCandidate],
        egress: &[StreetCandidate],
        departure_s: u32,
        rides: &[Ride],
    ) -> Result<TransitRouteResult> {
        let (arrival_s, mut legs) =
            self.journey_legs(request, walks, access, egress, departure_s, rides)?;
        let stops = if request.returns.include_stops {
            build_transit_route_stops(&legs)
        } else {
            Vec::new()
        };
        let stop_segments = if request.returns.include_stop_segments {
            build_transit_route_stop_segments(&legs)
        } else {
            Vec::new()
        };
        coalesce_transit_legs(&mut legs);
        Ok(TransitRouteResult {
            route_id: request.route_id.clone(),
            time_context: self.frame.time_context(),
            outcome: TransitOutcome::Scheduled,
            summary: summarize_legs(departure_s, arrival_s, &legs),
            legs,
            stops,
            stop_segments,
            diagnostics: self.frame.import_diagnostics.clone(),
            alternatives: Vec::new(),
        })
    }

    /// Street legs, transfer walks, and one transit leg per pair of calls.
    fn journey_legs(
        &self,
        request: &TransitRouteRequest,
        walks: &WalkSet,
        access: &[StreetCandidate],
        egress: &[StreetCandidate],
        departure_s: u32,
        rides: &[Ride],
    ) -> Result<(u32, Vec<TransitLeg>)> {
        let timetable = &*self.timetable;
        let point = |stop: u32| timetable.stop_points[stop as usize];
        let id = |stop: u32| timetable.stop_ids.get(stop).to_string();
        let name = |stop: u32| timetable.stop_names.get(stop).to_string();
        let candidate = |candidates: &[StreetCandidate], stop: u32| {
            candidates
                .iter()
                .find(|candidate| candidate.stop_index == stop)
                .cloned()
                .context("the journey uses a stop without street access")
        };

        let (first, last) = rides
            .first()
            .zip(rides.last())
            .context("the journey has no ride")?;
        let first_stop = timetable.ride_stop(first, first.board);
        let last_stop = timetable.ride_stop(last, last.alight);

        let mut legs = Vec::new();
        let street = candidate(access, first_stop)?;
        let origin = &request.origin;
        legs.push(TransitLeg {
            from_id: origin.id.clone(),
            from_name: origin.id.clone(),
            to_id: id(first_stop),
            to_name: name(first_stop),
            street_mode: Some(street.mode),
            geometry: street_geometry_if_requested(
                request,
                street.network_path.as_ref(),
                [origin.lon, origin.lat],
                point(first_stop),
            ),
            network_path: street.network_path,
            ..street_leg(TransitLegType::Access, departure_s, street.time_s)
        });

        let mut arrival_s = departure_s;
        let mut at = first_stop;
        for ride in rides {
            let board = timetable.ride_stop(ride, ride.board);
            if board != at {
                let (walk_s, network_path) = walks.walk(at, board, &request.modes)?;
                let leave_s = arrival_s.saturating_add(request.modes.transfer_slack_s);
                legs.push(TransitLeg {
                    from_id: id(at),
                    from_name: name(at),
                    to_id: id(board),
                    to_name: name(board),
                    street_mode: Some(netweevil_transit::AccessMode::Walk),
                    geometry: street_geometry_if_requested(
                        request,
                        network_path.as_ref(),
                        point(at),
                        point(board),
                    ),
                    network_path,
                    ..street_leg(TransitLegType::Transfer, leave_s, walk_s)
                });
            }
            arrival_s = self.ride_legs(request, ride, &mut legs);
            at = timetable.ride_stop(ride, ride.alight);
        }

        let street = candidate(egress, last_stop)?;
        let destination = &request.destination;
        let leg = TransitLeg {
            from_id: id(last_stop),
            from_name: name(last_stop),
            to_id: destination.id.clone(),
            to_name: destination.id.clone(),
            street_mode: Some(street.mode),
            geometry: street_geometry_if_requested(
                request,
                street.network_path.as_ref(),
                point(last_stop),
                [destination.lon, destination.lat],
            ),
            network_path: street.network_path,
            ..street_leg(TransitLegType::Egress, arrival_s, street.time_s)
        };
        let arrival_s = leg.arrival_s;
        legs.push(leg);
        Ok((arrival_s, legs))
    }

    /// Appends the legs of a ride and returns when it ends.
    fn ride_legs(
        &self,
        request: &TransitRouteRequest,
        ride: &Ride,
        legs: &mut Vec<TransitLeg>,
    ) -> u32 {
        let timetable = &*self.timetable;
        let pattern = &timetable.patterns[ride.pattern as usize];
        let trip_row = pattern.first_trip + ride.trip;
        let trip = timetable.pattern_trips[trip_row as usize];
        let gtfs_trip = timetable.pattern_trip_gtfs[trip_row as usize];
        let route = timetable.route(pattern.route);
        let headsign = timetable.trip_headsigns[gtfs_trip as usize];
        let start_s =
            timetable.header.day_offsets_s[ride.day as usize].saturating_add(trip.start_s);
        // Distinct for every trip and service date of the feed; wraps only
        // when the feed has more than 2^32 of them.
        let run_index = trip_row
            .wrapping_mul(timetable.header.day_offsets_s.len() as u32)
            .wrapping_add(ride.day);
        let shape = transit_geometry_requested(request)
            .then(|| timetable.shape(timetable.trip_shapes[gtfs_trip as usize]));

        let mut arrival_s = start_s;
        for position in ride.board..ride.alight {
            let from = timetable.ride_stop(ride, position);
            let to = timetable.ride_stop(ride, position + 1);
            let departure_s = start_s
                .saturating_add(timetable.departures(pattern, position)[trip.profile as usize]);
            arrival_s = start_s
                .saturating_add(timetable.arrivals(pattern, position + 1)[trip.profile as usize]);
            let geometry = shape
                .as_ref()
                .map(|shape| {
                    ride_geometry(
                        shape.as_ref(),
                        timetable.stop_points[from as usize],
                        timetable.stop_points[to as usize],
                    )
                })
                .unwrap_or_default();
            legs.push(TransitLeg {
                leg_type: TransitLegType::Transit,
                from_id: timetable.stop_ids.get(from).to_string(),
                to_id: timetable.stop_ids.get(to).to_string(),
                from_name: timetable.stop_names.get(from).to_string(),
                to_name: timetable.stop_names.get(to).to_string(),
                departure_s,
                arrival_s,
                mode: Some(route.mode),
                street_mode: None,
                route_id: Some(route.route_id.clone()),
                route_short_name: Some(route.short_name.clone()),
                trip_id: Some(timetable.trip_ids.get(gtfs_trip).to_string()),
                run_index: Some(run_index),
                headsign: Some(timetable.headsigns.get(headsign).to_string()),
                geometry,
                geometry_elevation_source: None,
                network_path: None,
            });
        }
        arrival_s
    }
}

/// The stretch of a shape between two successive calls, as the connection
/// engine draws it.
fn ride_geometry(shape: Option<&TransitShape>, from: [f64; 2], to: [f64; 2]) -> Vec<[f64; 3]> {
    let line = match shape {
        Some(shape) => {
            let (from_index, to_index) = shape_visit(
                &nearest_shape_point_indexes(&shape.points, from),
                &nearest_shape_point_indexes(&shape.points, to),
            );
            shape_geometry_between_stops(shape, from, to, from_index, to_index)
        }
        None => vec![from, to],
    };
    line.into_iter().map(|[lon, lat]| [lon, lat, 0.0]).collect()
}

impl PatternTimetable {
    fn ride_stop(&self, ride: &Ride, position: u32) -> u32 {
        self.calls(&self.patterns[ride.pattern as usize])[position as usize] & STOP_MASK
    }

    /// The points of a shape; `None` for a trip without one.
    fn shape(&self, shape: u32) -> Option<TransitShape> {
        if shape == super::intern::NONE {
            return None;
        }
        let [start, end] = self.shape_ranges[shape as usize];
        let range = (start & !LONG_SHAPE) as usize..end as usize;
        let points = if start & LONG_SHAPE != 0 {
            self.shape_points[range].iter().copied().collect()
        } else {
            self.shape_points_e7[range]
                .iter()
                .map(|point| point.map(|value| f64::from(value) / 1e7))
                .collect()
        };
        Some(TransitShape {
            shape_id: String::new(),
            points,
        })
    }
}
