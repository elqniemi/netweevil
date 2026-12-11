//! Travel time and fare between points and every stop within reach.
//!
//! Analyses that join one transit search per point with their own access
//! legs (a facility location problem with a hundred thousand demand points
//! and a thousand sites) need, per point, the stops a journey can end or
//! start at, with the time, the boardings and the fare of that journey.
//! The search is the service-area search; this module reads its labels
//! instead of the stop rows of a service-area result, and prices the rides
//! of each stop's journey with the fare rules of a route request.
//!
//! The journey of a stop is its fastest one (fewest boardings among equal
//! times), as in a service area. Its fare is the fare of that journey, not
//! the cheapest fare between the two places.

use std::collections::HashMap;

use anyhow::Result;
use rayon::prelude::*;

use crate::backward::{BackwardIndex, BackwardStance, BackwardStateKey, BackwardStep};
use crate::fare_engine::{FareEngine, Ride, StepDetail};
use crate::fare_model::{TransitFareSource, from_milli};
use crate::legs::haversine_m;
use crate::model::{
    TransitCatchmentMode, TransitConnection, TransitModeOptions, TransitPoint, TransitQueryTime,
    TransitServiceAreaRequest, TransitServiceAreaReturnOptions,
};
use crate::runtime::{PrevStep, StateKey, TransitRuntime};
use crate::service_area::{
    BackwardOriginSearchScratch, OriginSearchScratch, search_service_area_origin,
    search_service_area_target,
};

/// One search per point: journeys that leave the point after `time`, or
/// that reach it by `time` when `time.arrive_by` is set.
#[derive(Debug, Clone)]
pub struct TransitStopCostRequest<'a> {
    /// `[lon, lat]` positions.
    pub points: &'a [[f64; 2]],
    pub time: TransitQueryTime,
    pub modes: &'a TransitModeOptions,
    pub max_travel_time_s: u32,
    /// Price every journey with these fare rules. `optimize` is not used:
    /// the journeys are the fastest ones.
    pub fares: Option<&'a crate::TransitFareOptions>,
}

/// A stop within reach of a point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitStopCost {
    /// Index into the bundle's stops.
    pub stop_index: u32,
    /// Seconds between the request time and the stop, the street leg at
    /// the point's end included.
    pub travel_time_s: u32,
    /// Vehicles boarded; zero for a stop reached on foot alone.
    pub boardings: u8,
    /// Fare of the journey's rides; zero without fare rules.
    pub fare: f32,
    /// Whether a fare rule priced every ride. A ride no rule matches
    /// counts as free.
    pub priced: bool,
}

#[derive(Debug, Clone, Default)]
pub struct TransitStopCosts {
    /// Per request point, its stops in ascending stop order.
    pub points: Vec<Vec<TransitStopCost>>,
    /// Currency and source of the fares, when the request priced them.
    pub currency: Option<String>,
    pub fare_source: Option<TransitFareSource>,
}

/// One ride under construction from the connections of a run.
struct RideBuilder<'a, 'b> {
    runtime: &'a TransitRuntime<'b>,
    engine: &'a FareEngine,
    rides: Vec<Ride>,
}

impl RideBuilder<'_, '_> {
    fn hop_m(&self, connection: &TransitConnection) -> f64 {
        let stops = &self.runtime.bundle.stops;
        let (from, to) = (
            &stops[connection.from_stop_index as usize],
            &stops[connection.to_stop_index as usize],
        );
        haversine_m(from.lon, from.lat, to.lon, to.lat)
    }

    fn start(&mut self, connection: &TransitConnection) {
        self.rides.push(Ride {
            route: connection.route_index,
            board_stop: connection.from_stop_index,
            alight_stop: connection.to_stop_index,
            departure_s: connection.departure_s,
            arrival_s: connection.arrival_s,
            zones: self.engine.stop_zone_bit(connection.from_stop_index)
                | self.engine.stop_zone_bit(connection.to_stop_index),
            distance_m: self.hop_m(connection),
        });
    }

    /// Adds a connection after the last one of the open ride.
    fn extend(&mut self, connection: &TransitConnection) {
        let hop_m = self.hop_m(connection);
        let zone = self.engine.stop_zone_bit(connection.to_stop_index);
        let ride = self.rides.last_mut().expect("a ride is open");
        ride.alight_stop = connection.to_stop_index;
        ride.arrival_s = connection.arrival_s;
        ride.zones |= zone;
        ride.distance_m += hop_m;
    }

    /// Adds a connection before the first one of the open ride.
    fn extend_front(&mut self, connection: &TransitConnection) {
        let hop_m = self.hop_m(connection);
        let zone = self.engine.stop_zone_bit(connection.from_stop_index);
        let ride = self.rides.last_mut().expect("a ride is open");
        ride.board_stop = connection.from_stop_index;
        ride.departure_s = connection.departure_s;
        ride.zones |= zone;
        ride.distance_m += hop_m;
    }

    /// Fare of the rides and whether every ride was priced.
    fn price(&self) -> (f32, bool) {
        let (total, steps) = self.engine.price_rides(&self.rides);
        let priced = steps.iter().all(|step| step.detail != StepDetail::Unpriced);
        (from_milli(self.engine.capped(total)) as f32, priced)
    }
}

/// Rides of the journey that ends in `state`, first ride first.
fn forward_rides(
    builder: &mut RideBuilder<'_, '_>,
    prev: &HashMap<StateKey, PrevStep>,
    mut state: StateKey,
) {
    builder.rides.clear();
    let next_connection = &builder.runtime.departures_by_stop.next_connection;
    // Walks from the last connection to the first, so each ride is built
    // back to front and the rides come out in reverse.
    let mut open = false;
    while let Some(step) = prev.get(&state) {
        match step {
            PrevStep::Access { .. } => break,
            PrevStep::Transfer { previous, .. } => {
                open = false;
                state = *previous;
            }
            PrevStep::Transit {
                previous,
                connection,
            } => {
                if open {
                    builder.extend_front(connection);
                } else {
                    builder.start(connection);
                }
                // The ride goes on backward while the rider came in on the
                // connection before this one of the same run.
                open = next_connection
                    .get(previous.connection_index as usize)
                    .is_some_and(|next| *next == state.connection_index);
                state = *previous;
            }
        }
    }
    builder.rides.reverse();
}

/// Rides of the journey that starts in `state`, first ride first.
fn backward_rides(
    builder: &mut RideBuilder<'_, '_>,
    next: &HashMap<BackwardStateKey, BackwardStep>,
    mut state: BackwardStateKey,
) {
    builder.rides.clear();
    let mut open = false;
    while let Some(step) = next.get(&state) {
        match step {
            BackwardStep::Egress { .. } => break,
            BackwardStep::Board { next } => {
                open = false;
                state = *next;
            }
            BackwardStep::Transfer { next, .. } => {
                open = false;
                state = *next;
            }
            BackwardStep::Ride { connection, next } => {
                if open {
                    builder.extend(connection);
                } else {
                    builder.start(connection);
                }
                open = matches!(next.stance, BackwardStance::Aboard(_));
                state = *next;
            }
        }
    }
}

fn point_of(index: usize, position: [f64; 2]) -> TransitPoint {
    TransitPoint {
        id: index.to_string(),
        lon: position[0],
        lat: position[1],
        site_id: None,
        level: None,
        poi: None,
        space: None,
        z: None,
    }
}

pub(crate) fn stop_costs(
    runtime: &TransitRuntime<'_>,
    engine: Option<&FareEngine>,
    request: &TransitStopCostRequest<'_>,
) -> Result<TransitStopCosts> {
    let search = TransitServiceAreaRequest {
        analysis_id: String::new(),
        catchment_mode: TransitCatchmentMode::Stops,
        origins: Vec::new(),
        time: request.time.clone(),
        modes: request.modes.clone(),
        max_travel_time_s: request.max_travel_time_s,
        // The labels are read from the search scratch instead.
        returns: TransitServiceAreaReturnOptions {
            include_stops: false,
            include_stop_segments: false,
            include_geometry: false,
            max_stops: 0,
            max_stop_segments: 0,
            max_geometry_points: 0,
        },
    };
    let anchor_s = runtime.request_time_seconds(&request.time.datetime)?;
    let points = if request.time.arrive_by {
        let egress_modes = request.modes.validated_egress_modes()?;
        let max_egress_distance_m = egress_modes
            .iter()
            .map(|mode| mode.max_egress_distance_m(request.modes))
            .fold(0.0_f64, f64::max);
        let search_start_s = anchor_s.saturating_sub(request.time.search_window_s);
        let time_floor_s = anchor_s.saturating_sub(request.max_travel_time_s);
        let owned_index;
        let index = match runtime.backward_index {
            Some(index) => index,
            None => {
                owned_index = BackwardIndex::build(
                    runtime.bundle,
                    runtime.departures_by_stop,
                    runtime.all_transfer_candidates(),
                );
                &owned_index
            }
        };
        request
            .points
            .par_iter()
            .enumerate()
            .map_init(
                || (BackwardOriginSearchScratch::default(), Vec::new()),
                |(scratch, rides), (point_index, position)| {
                    let output = search_service_area_target(
                        runtime,
                        index,
                        &search,
                        &egress_modes,
                        max_egress_distance_m,
                        anchor_s,
                        search_start_s,
                        time_floor_s,
                        point_index,
                        &point_of(point_index, *position),
                        scratch,
                    )?;
                    if output.skipped_diagnostic.is_some() {
                        return Ok(Vec::new());
                    }
                    // The latest departure per stop, fewest boardings among
                    // equals, as a service area reports it.
                    let mut best = HashMap::<u32, (u32, u8, BackwardStateKey)>::new();
                    for (state, departure_s) in &scratch.best {
                        let (state, departure_s) = (*state, *departure_s);
                        if matches!(state.stance, BackwardStance::Aboard(_))
                            || departure_s < time_floor_s
                        {
                            continue;
                        }
                        let entry = best.entry(state.stop_index).or_insert((
                            departure_s,
                            state.boardings,
                            state,
                        ));
                        if (departure_s, std::cmp::Reverse((state.boardings, state)))
                            > (entry.0, std::cmp::Reverse((entry.1, entry.2)))
                        {
                            *entry = (departure_s, state.boardings, state);
                        }
                    }
                    let mut builder = engine.map(|engine| RideBuilder {
                        runtime,
                        engine,
                        rides: std::mem::take(rides),
                    });
                    let mut stops = best
                        .into_iter()
                        .map(|(stop_index, (departure_s, boardings, state))| {
                            let (fare, priced) = match builder.as_mut() {
                                Some(builder) if boardings > 0 => {
                                    backward_rides(builder, &scratch.next, state);
                                    builder.price()
                                }
                                _ => (0.0, true),
                            };
                            TransitStopCost {
                                stop_index,
                                travel_time_s: anchor_s.saturating_sub(departure_s),
                                boardings,
                                fare,
                                priced,
                            }
                        })
                        .collect::<Vec<_>>();
                    if let Some(builder) = builder {
                        *rides = builder.rides;
                    }
                    stops.sort_unstable_by_key(|stop| stop.stop_index);
                    Ok(stops)
                },
            )
            .collect::<Result<Vec<_>>>()?
    } else {
        let access_modes = request.modes.validated_access_modes()?;
        let max_access_distance_m = access_modes
            .iter()
            .map(|mode| mode.max_access_distance_m(request.modes))
            .fold(0.0_f64, f64::max);
        let search_end_s = anchor_s.saturating_add(request.time.search_window_s);
        let time_limit_s = anchor_s.saturating_add(request.max_travel_time_s);
        request
            .points
            .par_iter()
            .enumerate()
            .map_init(
                || (OriginSearchScratch::default(), Vec::new()),
                |(scratch, rides), (point_index, position)| {
                    let output = search_service_area_origin(
                        runtime,
                        &search,
                        &access_modes,
                        max_access_distance_m,
                        anchor_s,
                        search_end_s,
                        time_limit_s,
                        point_index,
                        &point_of(point_index, *position),
                        scratch,
                    )?;
                    if output.skipped_diagnostic.is_some() {
                        return Ok(Vec::new());
                    }
                    // The earliest arrival per stop, fewest boardings among
                    // equals, as a service area reports it.
                    let mut best = HashMap::<u32, (u32, u8, StateKey)>::new();
                    for (state, arrival_s) in &scratch.best {
                        let (state, arrival_s) = (*state, *arrival_s);
                        if (state.connection_index != u32::MAX && !state.can_alight)
                            || arrival_s > time_limit_s
                        {
                            continue;
                        }
                        let entry = best.entry(state.stop_index).or_insert((
                            arrival_s,
                            state.boardings,
                            state,
                        ));
                        // The last fields only make the choice among equal
                        // journeys the same on every run.
                        let order = |state: &StateKey| {
                            (
                                state.connection_index,
                                state.transfer_from_connection,
                                state.can_alight,
                            )
                        };
                        if (arrival_s, state.boardings, order(&state))
                            < (entry.0, entry.1, order(&entry.2))
                        {
                            *entry = (arrival_s, state.boardings, state);
                        }
                    }
                    let mut builder = engine.map(|engine| RideBuilder {
                        runtime,
                        engine,
                        rides: std::mem::take(rides),
                    });
                    let mut stops = best
                        .into_iter()
                        .map(|(stop_index, (arrival_s, boardings, state))| {
                            let (fare, priced) = match builder.as_mut() {
                                Some(builder) if boardings > 0 => {
                                    forward_rides(builder, &scratch.prev, state);
                                    builder.price()
                                }
                                _ => (0.0, true),
                            };
                            TransitStopCost {
                                stop_index,
                                travel_time_s: arrival_s.saturating_sub(anchor_s),
                                boardings,
                                fare,
                                priced,
                            }
                        })
                        .collect::<Vec<_>>();
                    if let Some(builder) = builder {
                        *rides = builder.rides;
                    }
                    stops.sort_unstable_by_key(|stop| stop.stop_index);
                    Ok(stops)
                },
            )
            .collect::<Result<Vec<_>>>()?
    };
    Ok(TransitStopCosts {
        points,
        currency: engine.map(|engine| engine.currency.clone()),
        fare_source: engine.map(|engine| engine.source),
    })
}
