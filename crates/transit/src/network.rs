//! What a search reads of a timetable.
//!
//! The searches are generic over [`SearchNetwork`]. [`TransitRuntime`] is one
//! prepared feed, and the only network this crate compiles the searches for.
//! `netweevil-transit-network` compiles them once more for joined feeds with
//! live data and edits on top, so that neither pays for the other.

use std::ops::Deref;

use anyhow::Result;

use crate::bounds::{
    ArrivalEstimate, ForwardReach, Reachability, earliest_arrival_estimate, forward_reach,
    reachability,
};
use crate::fare_engine::{FareEngine, FareStep, Money, Ride, StepDetail};
use crate::fare_model::{TransitFareSource, TransitJourneyFare};
use crate::live_model::{TransitLegRealtime, TransitLinkReason, TransitRunStatus};
use crate::model::{
    AccessMode, TransitConnection, TransitLeg, TransitModeOptions, TransitRoute, TransitShape,
    TransitStop, TransitStreetPath, TransitTimeContext, TransitTrip,
};
use crate::runtime::{StopCandidate, StreetCandidate, StreetTimeEstimator, TransitRuntime};

/// A walk that ends at a stop.
pub struct ReverseTransferWalk {
    pub from_stop_index: u32,
    pub travel_time_s: u32,
    pub network_transfer: Option<u32>,
}

/// The states that can still reach the destination by a deadline.
pub trait ReachableStates {
    fn connection_useful(&self, connection_index: u32, connection: &TransitConnection) -> bool;
    fn latest_on_foot(&self, stop_index: u32) -> Option<u32>;
    fn on_foot_in_time(&self, stop_index: u32, time_s: u32) -> bool;
    fn alight_in_time(&self, stop_index: u32, time_s: u32) -> bool;
    fn departure_in_time(&self, stop_index: u32, departure_s: u32) -> bool;
}

/// The states a rider who leaves the origin at a given time can be in.
pub trait ReachedStates {
    fn connection_useful(&self, connection_index: u32, connection: &TransitConnection) -> bool;
    fn on_foot_by(&self, stop_index: u32, time_s: u32) -> bool;
    fn alighted_by(&self, stop_index: u32, time_s: u32) -> bool;
}

/// A timetable as the searches see it. Stops, routes, trips, runs and
/// connections are numbers; `u32::MAX` stands for "none" where a number of a
/// connection is given or returned.
pub trait SearchNetwork: Sync {
    /// A connection, borrowed or made on the spot.
    type Connection<'b>: Deref<Target = TransitConnection>
    where
        Self: 'b;
    type Reachable: ReachableStates;
    type Reached: ReachedStates;
    type Fares: FarePricing;

    fn stop_count(&self) -> usize;
    fn stop(&self, stop_index: u32) -> &TransitStop;
    fn route(&self, route_index: u32) -> &TransitRoute;
    fn trip(&self, trip_index: u32) -> &TransitTrip;
    /// The shape of a trip and its number.
    fn trip_shape(&self, trip_index: u32) -> Option<(u32, &TransitShape)>;
    fn route_allowed(&self, route_index: u32) -> bool;

    fn connection(&self, connection_index: u32) -> Option<Self::Connection<'_>>;
    /// The next connection of the same vehicle.
    fn next_connection(&self, connection_index: u32) -> u32;
    fn previous_connection(&self, connection_index: u32) -> u32;
    /// Connections that leave a stop at or after `from_s`, in time order.
    fn departures_from(
        &self,
        stop_index: u32,
        from_s: u32,
    ) -> impl Iterator<Item = (u32, Self::Connection<'_>)>;
    /// Connections that end at a stop no later than `limit_s`, latest first.
    fn arrivals_until(
        &self,
        stop_index: u32,
        limit_s: u32,
    ) -> impl Iterator<Item = (u32, Self::Connection<'_>)>;

    /// False when no connection leaves a stop.
    fn has_departures(&self, stop_index: u32) -> bool;

    /// Walks from a stop of at most `max_distance_m`, the stop itself included.
    fn transfers_from(
        &self,
        stop_index: u32,
        max_distance_m: f64,
    ) -> impl Iterator<Item = StopCandidate>;
    /// Walks to a stop of at most `max_distance_m`.
    fn transfers_to(
        &self,
        stop_index: u32,
        max_distance_m: f64,
        walk_speed_kph: f64,
    ) -> impl Iterator<Item = ReverseTransferWalk>;
    /// The street path of a transfer that names one.
    fn transfer_path(
        &self,
        from_stop_index: u32,
        to_stop_index: u32,
        network_transfer: Option<u32>,
    ) -> Result<Option<TransitStreetPath>>;
    /// `connection_index` when a transfer rule can apply to a rider who
    /// alights from it and walks on, else `u32::MAX`.
    fn transfer_walk_context(&self, connection_index: u32) -> u32;
    /// The same for a rider who walks to the departure of `connection_index`.
    fn backward_transfer_context(&self, connection_index: u32) -> u32;
    /// Whether the transfer rules allow the change. `true` when one of the
    /// two is "none".
    fn transfer_allowed(&self, from_index: u32, to_index: u32) -> Result<bool>;

    fn nearby_access_stops(&self, lon: f64, lat: f64, max_distance_m: f64) -> Vec<StopCandidate>;
    fn street_estimator(&self) -> Option<&dyn StreetTimeEstimator>;

    fn request_time_seconds(&self, raw: &str) -> Result<u32>;
    fn time_context(&self) -> TransitTimeContext;
    fn diagnostics(&self) -> Vec<String>;

    /// Whether the passes below can bound a search.
    fn is_bounded(&self) -> bool;
    /// Longest single connection.
    fn max_ride_s(&self) -> u32;
    fn earliest_arrival_estimate(
        &self,
        access: &[StreetCandidate],
        egress: &[StreetCandidate],
        modes: &TransitModeOptions,
        departure_s: u32,
        search_end_s: u32,
    ) -> ArrivalEstimate;
    #[allow(clippy::too_many_arguments)]
    fn reachability(
        &self,
        egress: &[StreetCandidate],
        modes: &TransitModeOptions,
        departure_s: u32,
        search_end_s: u32,
        min_arrival_s: u32,
        deadline_s: u32,
    ) -> Option<Self::Reachable>;
    fn forward_reach(
        &self,
        access: &[StreetCandidate],
        modes: &TransitModeOptions,
        earliest_departure_s: u32,
        min_arrival_s: u32,
        deadline_s: u32,
    ) -> Option<Self::Reached>;

    fn fares(&self) -> Option<&Self::Fares>;

    /// The stop a leg names. Only several feeds need the feed of the leg.
    fn find_stop(&self, feed_id: Option<&str>, stop_id: &str) -> Option<&TransitStop>;
    /// Feed of a stop, when results name feeds.
    fn stop_feed_id(&self, _stop_index: u32) -> Option<&str> {
        None
    }
    fn link_reason(&self, _from_stop: u32, _to_stop: u32) -> Option<TransitLinkReason> {
        None
    }
    /// Run number to report; results name runs by the numbers of their feed.
    fn reported_run(&self, connection: &TransitConnection) -> u32 {
        connection.run_index
    }
    /// Live state of the run of a connection, when results tell it.
    fn run_status(&self, _connection: &TransitConnection) -> Option<TransitRunStatus> {
        None
    }
    fn leg_realtime(
        &self,
        _connection_index: u32,
        _connection: &TransitConnection,
    ) -> Option<TransitLegRealtime> {
        None
    }
}

/// Prices the rides of a finished journey.
pub trait RidePricing: Sync {
    fn stop_zone_bit(&self, stop_index: u32) -> u64;
    /// The fare after the cap, and whether a rule priced every ride.
    fn price(&self, rides: &[Ride]) -> (Money, bool);
    fn currency(&self) -> &str;
    fn source(&self) -> TransitFareSource;
}

/// What the cost-aware search and the fare report ask of the fare rules.
pub trait FarePricing: Sync {
    /// The open tickets of a rider.
    type Tickets: Clone + Default + Sync;
    type Scratch: Default;

    fn needs_distance(&self) -> bool;
    fn needs_zones(&self) -> bool;
    fn zone_bit(&self, stop_index: u32) -> u64;
    /// See [`FareEngine::board_class`].
    fn board_class(&self, stop_index: u32) -> Option<u32>;
    /// See [`FareEngine::transitions`].
    fn transitions(
        &self,
        tickets: &Self::Tickets,
        ride: &Ride,
        horizon_s: u32,
        scratch: &mut Self::Scratch,
        out: &mut Vec<FareStep<Self::Tickets>>,
    );
    /// See [`FareEngine::dominates`].
    fn dominates(&self, a: &Self::Tickets, cost_a: Money, b: &Self::Tickets, cost_b: Money)
    -> bool;
    fn floor(&self, tickets: &Self::Tickets, paid: Money) -> Money;
    fn capped(&self, fare: Money) -> Money;
    fn time_varying_in(&self, from_s: u32, to_s: u32) -> bool;
    fn has_street_costs(&self) -> bool;
    fn street_cost(&self, mode: AccessMode, time_s: u32, distance_m: f64) -> Money;
    /// Whether a transfer rule of the stop names the arriving route or trip.
    fn is_specific_origin(&self, stop_index: u32) -> bool;
    /// A number that runs of the same stop sequence share at this position,
    /// or `u32::MAX`.
    fn slot(&self, connection_index: u32) -> u32;
    /// Slots below this belong to sequences whose runs never overtake.
    fn slot_count(&self) -> usize;
    /// Straight-line length of the connections of a slot.
    fn slot_m(&self, slot: u32) -> Option<f64>;
    /// How many slots leave a stop, or `u32::MAX` when a run there has none.
    fn stop_slots(&self, stop_index: u32) -> u32;
    fn journey_fare(&self, modes: &TransitModeOptions, legs: &[TransitLeg]) -> TransitJourneyFare;
}

impl RidePricing for FareEngine {
    #[inline]
    fn stop_zone_bit(&self, stop_index: u32) -> u64 {
        FareEngine::stop_zone_bit(self, stop_index)
    }

    fn price(&self, rides: &[Ride]) -> (Money, bool) {
        let (total, steps) = self.price_rides(rides);
        let priced = steps.iter().all(|step| step.detail != StepDetail::Unpriced);
        (self.capped(total), priced)
    }

    fn currency(&self) -> &str {
        &self.currency
    }

    fn source(&self) -> TransitFareSource {
        self.source
    }
}

impl ReachableStates for Reachability {
    #[inline]
    fn connection_useful(&self, connection_index: u32, _connection: &TransitConnection) -> bool {
        Reachability::connection_useful(self, connection_index)
    }

    fn latest_on_foot(&self, stop_index: u32) -> Option<u32> {
        Reachability::latest_on_foot(self, stop_index)
    }

    #[inline]
    fn on_foot_in_time(&self, stop_index: u32, time_s: u32) -> bool {
        Reachability::on_foot_in_time(self, stop_index, time_s)
    }

    #[inline]
    fn alight_in_time(&self, stop_index: u32, time_s: u32) -> bool {
        Reachability::alight_in_time(self, stop_index, time_s)
    }

    #[inline]
    fn departure_in_time(&self, stop_index: u32, departure_s: u32) -> bool {
        Reachability::departure_in_time(self, stop_index, departure_s)
    }
}

impl ReachedStates for ForwardReach {
    #[inline]
    fn connection_useful(&self, connection_index: u32, _connection: &TransitConnection) -> bool {
        ForwardReach::connection_useful(self, connection_index)
    }

    #[inline]
    fn on_foot_by(&self, stop_index: u32, time_s: u32) -> bool {
        ForwardReach::on_foot_by(self, stop_index, time_s)
    }

    #[inline]
    fn alighted_by(&self, stop_index: u32, time_s: u32) -> bool {
        ForwardReach::alighted_by(self, stop_index, time_s)
    }
}

impl<'a> SearchNetwork for TransitRuntime<'a> {
    type Connection<'b>
        = &'b TransitConnection
    where
        Self: 'b;
    type Reachable = Reachability;
    type Reached = ForwardReach;
    type Fares = crate::fare_search::FareContext<'a>;

    fn stop_count(&self) -> usize {
        self.bundle.stops.len()
    }

    #[inline]
    fn stop(&self, stop_index: u32) -> &TransitStop {
        &self.bundle.stops[stop_index as usize]
    }

    fn route(&self, route_index: u32) -> &TransitRoute {
        &self.bundle.routes[route_index as usize]
    }

    fn trip(&self, trip_index: u32) -> &TransitTrip {
        &self.bundle.trips[trip_index as usize]
    }

    fn trip_shape(&self, trip_index: u32) -> Option<(u32, &TransitShape)> {
        let shape_index = self.trip(trip_index).shape_index?;
        let shape = self.bundle.shapes.get(shape_index as usize)?;
        Some((shape_index, shape))
    }

    #[inline]
    fn route_allowed(&self, route_index: u32) -> bool {
        self.allowed_routes[route_index as usize]
    }

    #[inline]
    fn connection(&self, connection_index: u32) -> Option<&TransitConnection> {
        self.bundle.connections.get(connection_index as usize)
    }

    #[inline]
    fn next_connection(&self, connection_index: u32) -> u32 {
        self.departures_by_stop
            .next_connection
            .get(connection_index as usize)
            .copied()
            .unwrap_or(u32::MAX)
    }

    #[inline]
    fn previous_connection(&self, connection_index: u32) -> u32 {
        self.backward().previous_connection(connection_index)
    }

    #[inline]
    fn departures_from(
        &self,
        stop_index: u32,
        from_s: u32,
    ) -> impl Iterator<Item = (u32, &TransitConnection)> {
        let connections = &self.bundle.connections;
        let departures = self
            .departures_by_stop
            .by_stop
            .get(stop_index as usize)
            .unwrap_or_default();
        let start =
            departures.partition_point(|index| connections[*index as usize].departure_s < from_s);
        departures[start..]
            .iter()
            .map(move |index| (*index, &connections[*index as usize]))
    }

    #[inline]
    fn arrivals_until(
        &self,
        stop_index: u32,
        limit_s: u32,
    ) -> impl Iterator<Item = (u32, &TransitConnection)> {
        let connections = &self.bundle.connections;
        let arrivals = self.backward().arrivals(stop_index);
        let end =
            arrivals.partition_point(|index| connections[*index as usize].arrival_s <= limit_s);
        arrivals[..end]
            .iter()
            .rev()
            .map(move |index| (*index, &connections[*index as usize]))
    }

    #[inline]
    fn has_departures(&self, stop_index: u32) -> bool {
        self.departures_by_stop
            .by_stop
            .get(stop_index as usize)
            .is_some_and(|departures| !departures.is_empty())
    }

    #[inline]
    fn transfers_from(
        &self,
        stop_index: u32,
        max_distance_m: f64,
    ) -> impl Iterator<Item = StopCandidate> {
        self.transfer_candidates(stop_index)
            .iter()
            .take_while(move |transfer| transfer.distance_m <= max_distance_m)
            .copied()
    }

    #[inline]
    fn transfers_to(
        &self,
        stop_index: u32,
        max_distance_m: f64,
        walk_speed_kph: f64,
    ) -> impl Iterator<Item = ReverseTransferWalk> {
        self.backward().reverse_transfer_walks(
            self.all_transfer_candidates(),
            stop_index,
            max_distance_m,
            walk_speed_kph,
        )
    }

    fn transfer_path(
        &self,
        _from_stop_index: u32,
        _to_stop_index: u32,
        network_transfer: Option<u32>,
    ) -> Result<Option<TransitStreetPath>> {
        TransitRuntime::transfer_path(self, network_transfer)
    }

    #[inline]
    fn transfer_walk_context(&self, connection_index: u32) -> u32 {
        TransitRuntime::transfer_walk_context(self, connection_index)
    }

    #[inline]
    fn backward_transfer_context(&self, connection_index: u32) -> u32 {
        TransitRuntime::backward_transfer_context(self, connection_index)
    }

    #[inline]
    fn transfer_allowed(&self, from_index: u32, to_index: u32) -> Result<bool> {
        let connections = &self.bundle.connections;
        let (Some(from), Some(to)) = (
            connections.get(from_index as usize),
            connections.get(to_index as usize),
        ) else {
            return Ok(true);
        };
        self.departures_by_stop
            .transfer_rules
            .allows(self.bundle, from, to)
    }

    fn nearby_access_stops(&self, lon: f64, lat: f64, max_distance_m: f64) -> Vec<StopCandidate> {
        TransitRuntime::nearby_access_stops(self, lon, lat, max_distance_m)
    }

    fn street_estimator(&self) -> Option<&dyn StreetTimeEstimator> {
        self.street_estimator
    }

    fn request_time_seconds(&self, raw: &str) -> Result<u32> {
        crate::timetable_time::request_time_seconds(self.bundle, raw)
    }

    fn time_context(&self) -> TransitTimeContext {
        self.bundle.time_context()
    }

    fn diagnostics(&self) -> Vec<String> {
        self.bundle.import_diagnostics.clone()
    }

    fn is_bounded(&self) -> bool {
        self.search_bounds.is_some()
    }

    fn max_ride_s(&self) -> u32 {
        self.search_bounds
            .as_ref()
            .map_or(0, |bounds| bounds.shape.max_ride_s)
    }

    fn earliest_arrival_estimate(
        &self,
        access: &[StreetCandidate],
        egress: &[StreetCandidate],
        modes: &TransitModeOptions,
        departure_s: u32,
        search_end_s: u32,
    ) -> ArrivalEstimate {
        let Some(bounds) = self.search_bounds.as_ref() else {
            return ArrivalEstimate::Unknown;
        };
        earliest_arrival_estimate(
            self.bundle,
            bounds.shape,
            &self.allowed_routes,
            self.all_transfer_candidates(),
            access,
            egress,
            modes,
            departure_s,
            search_end_s,
        )
    }

    fn reachability(
        &self,
        egress: &[StreetCandidate],
        modes: &TransitModeOptions,
        departure_s: u32,
        search_end_s: u32,
        min_arrival_s: u32,
        deadline_s: u32,
    ) -> Option<Reachability> {
        let bounds = self.search_bounds.as_ref()?;
        reachability(
            self.bundle,
            bounds.shape,
            &self.allowed_routes,
            &bounds.walks,
            egress,
            modes,
            departure_s,
            search_end_s,
            min_arrival_s,
            deadline_s,
        )
    }

    fn forward_reach(
        &self,
        access: &[StreetCandidate],
        modes: &TransitModeOptions,
        earliest_departure_s: u32,
        min_arrival_s: u32,
        deadline_s: u32,
    ) -> Option<ForwardReach> {
        let bounds = self.search_bounds.as_ref()?;
        forward_reach(
            self.bundle,
            bounds.shape,
            &self.allowed_routes,
            self.all_transfer_candidates(),
            access,
            modes,
            earliest_departure_s,
            min_arrival_s,
            deadline_s,
        )
    }

    fn fares(&self) -> Option<&Self::Fares> {
        self.fares.as_ref()
    }

    fn find_stop(&self, _feed_id: Option<&str>, stop_id: &str) -> Option<&TransitStop> {
        self.bundle
            .stops
            .iter()
            .find(|stop| stop.stop_id == stop_id)
    }
}
