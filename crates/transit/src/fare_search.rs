//! Fares on route results: pricing the legs of a finished journey, and the
//! search that trades arrival time against money.
//!
//! The search keeps, per stop, every label no other label beats on arrival
//! time, money paid, boardings and open ticket together (see
//! [`FareEngine::dominates`]). Within its limits it is exact: it returns
//! every journey that no other journey beats on arrival time, cost and
//! boardings among those that board inside the search window and arrive no
//! later than `max_extra_time_s` after the fastest one.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::hash::{Hash, Hasher};

use anyhow::{Result, bail};

use crate::csr::Csr;
use crate::fare_engine::{FareEngine, FareScratch, FareState, FareStep, Money, Ride};
use crate::fare_model::{
    TransitFareObjective, TransitFareOptimization, TransitJourneyFare, to_milli,
};
use crate::legs::{
    build_transit_route_stop_segments, build_transit_route_stops, coalesce_transit_legs,
    haversine_m, reconstruct_legs, summarize_legs, transit_leg_minimums_enabled,
};
use crate::model::{
    AccessMode, TransitBundle, TransitConnection, TransitLeg, TransitLegType, TransitModeOptions,
    TransitOutcome, TransitPoint, TransitRouteAlternative, TransitRouteRequest, TransitRouteResult,
    TransitRouteSummary,
};
use crate::network::{FarePricing, ReachableStates, SearchNetwork};
use crate::runtime::{
    DepartureIndex, PrevStep, StateHasher, StateKey, StateMap, StreetCandidate,
    best_street_candidates,
};

/// Label comparisons a search may make before it stops and reports what it
/// has; about a second of work.
const MAX_COMPARISONS: u64 = 200_000_000;

/// What pricing needs beside the bundle, for one request.
#[derive(Clone, Copy)]
pub struct FareContext<'a> {
    pub engine: &'a FareEngine,
    pub index: &'a FareIndex,
    pub bundle: &'a TransitBundle,
    pub departures: &'a DepartureIndex,
}

/// Lookups shared by every fare request on a bundle.
pub struct FareIndex {
    pub stop_by_id: HashMap<String, u32>,
    /// Per connection, an id shared by the connections at the same position
    /// of runs with the same route and stop sequence. The ids of one run
    /// follow each other. They are below `slot_count` when a later run of
    /// that sequence never overtakes an earlier one.
    pub slot: Vec<u32>,
    pub slot_count: usize,
    /// Straight-line length of the connections with each id.
    pub slot_m: Vec<f64>,
    /// Per stop, the number of different slots among its boardable
    /// departures; `u32::MAX` when one of them has no slot.
    pub stop_slots: Vec<u32>,
    /// Stops with a `transfers.txt` rule that names the arriving route or
    /// trip.
    pub specific_origins: HashSet<u32>,
}

impl FareIndex {
    pub fn build(bundle: &TransitBundle, departures: &DepartureIndex) -> Self {
        let connections = &bundle.connections;
        let next = &departures.next_connection;
        let specific_origins = bundle
            .transfer_rules
            .iter()
            .filter(|rule| rule.from_route_index.is_some() || rule.from_trip_index.is_some())
            .map(|rule| rule.from_stop_index)
            .collect::<HashSet<_>>();
        let mut has_previous = vec![false; connections.len()];
        for &index in next {
            if let Some(flag) = has_previous.get_mut(index as usize) {
                *flag = true;
            }
        }
        let chain = |head: u32| {
            std::iter::successors(Some(head), |index| {
                Some(next[*index as usize]).filter(|next| *next != u32::MAX)
            })
        };
        // What the connections at one position of a stop sequence share.
        let shared = |index: u32| {
            let connection = &connections[index as usize];
            (
                connection.route_index,
                connection.from_stop_index,
                connection.to_stop_index,
                connection.pickup_allowed,
                connection.drop_off_allowed,
            )
        };
        // Sequences are found by hash; equal hashes are confirmed by walking
        // both runs. `same_hash` links the sequences that share a hash.
        let mut by_hash = StateMap::<u64, u32>::default();
        let mut same_hash = Vec::<Option<u32>>::new();
        let mut sequences = Vec::<u32>::new();
        let mut members = Vec::<(u32, u32)>::new();
        for head in 0..connections.len() as u32 {
            if has_previous[head as usize] {
                continue;
            }
            let mut hasher = StateHasher::default();
            for index in chain(head) {
                shared(index).hash(&mut hasher);
            }
            let hash = hasher.finish();
            let mut candidate = by_hash.get(&hash).copied();
            while let Some(id) = candidate
                && !chain(sequences[id as usize])
                    .map(shared)
                    .eq(chain(head).map(shared))
            {
                candidate = same_hash[id as usize];
            }
            let sequence = candidate.unwrap_or_else(|| {
                let id = sequences.len() as u32;
                sequences.push(head);
                same_hash.push(by_hash.insert(hash, id));
                id
            });
            members.push((sequence, head));
        }
        drop((has_previous, by_hash, same_hash));
        let mut heads = Csr::group(sequences.len(), members.iter().copied());
        drop(members);
        heads.for_each_row_mut(|heads| {
            heads.sort_by_key(|head| (connections[*head as usize].departure_s, *head));
        });
        let in_order = |heads: &[u32]| {
            !chain(heads[0])
                .any(|index| specific_origins.contains(&connections[index as usize].to_stop_index))
                && heads.windows(2).all(|pair| {
                    chain(pair[0]).zip(chain(pair[1])).all(|(earlier, later)| {
                        let earlier = &connections[earlier as usize];
                        let later = &connections[later as usize];
                        earlier.departure_s <= later.departure_s
                            && earlier.arrival_s <= later.arrival_s
                    })
                })
        };
        let (ordered, overtaking) = heads.rows().partition::<Vec<_>, _>(|heads| in_order(heads));
        let mut slot = vec![u32::MAX; connections.len()];
        let mut slot_m = Vec::new();
        let mut slot_count = 0;
        for (position, heads) in ordered.iter().chain(&overtaking).enumerate() {
            if position == ordered.len() {
                slot_count = slot_m.len();
            }
            let first = slot_m.len() as u32;
            for head in *heads {
                for (id, index) in (first..).zip(chain(*head)) {
                    slot[index as usize] = id;
                }
            }
            slot_m.extend(chain(heads[0]).map(|index| {
                let connection = &connections[index as usize];
                let (a, b) = (
                    &bundle.stops[connection.from_stop_index as usize],
                    &bundle.stops[connection.to_stop_index as usize],
                );
                haversine_m(a.lon, a.lat, b.lon, b.lat)
            }));
        }
        if overtaking.is_empty() {
            slot_count = slot_m.len();
        }
        let stop_slots = departures
            .by_stop
            .rows()
            .map(|departures| {
                let mut slots = departures
                    .iter()
                    .filter(|index| connections[**index as usize].pickup_allowed)
                    .map(|index| slot[*index as usize])
                    .collect::<Vec<_>>();
                slots.sort_unstable();
                slots.dedup();
                match slots.last() {
                    Some(&last) if last as usize >= slot_count => u32::MAX,
                    _ => slots.len() as u32,
                }
            })
            .collect();
        Self {
            stop_slots,
            stop_by_id: bundle
                .stops
                .iter()
                .enumerate()
                .map(|(index, stop)| (stop.stop_id.clone(), index as u32))
                .collect(),
            slot,
            slot_count,
            slot_m,
            specific_origins,
        }
    }
}

/// Distance a street leg is charged for: the routed path's, else the
/// straight line its time was derived from.
pub fn street_distance_m(
    mode: AccessMode,
    time_s: u32,
    path_distance_m: Option<f64>,
    modes: &TransitModeOptions,
) -> f64 {
    path_distance_m.unwrap_or_else(|| f64::from(time_s) * mode.speed_kph(modes) / 3.6)
}

/// The ride a transit leg stands for, with the stops it passes.
pub fn ride_of_leg(
    bundle: &TransitBundle,
    departures: &DepartureIndex,
    fares: &FareContext<'_>,
    leg: &TransitLeg,
) -> Ride {
    let engine = fares.engine;
    let stop = |stop_id: &str| fares.index.stop_by_id.get(stop_id).copied();
    let (Some(from), Some(to)) = (stop(&leg.from_id), stop(&leg.to_id)) else {
        return Ride {
            route: u32::MAX,
            board_stop: 0,
            alight_stop: 0,
            departure_s: leg.departure_s,
            arrival_s: leg.arrival_s,
            zones: 0,
            distance_m: 0.0,
        };
    };
    let stops = &bundle.stops;
    let hop_m = |a: u32, b: u32| {
        let (a, b) = (&stops[a as usize], &stops[b as usize]);
        haversine_m(a.lon, a.lat, b.lon, b.lat)
    };
    let at_stop = &departures.by_stop[from as usize];
    let start = at_stop
        .partition_point(|index| bundle.connections[*index as usize].departure_s < leg.departure_s);
    for &first in &at_stop[start..] {
        let connection = &bundle.connections[first as usize];
        if connection.departure_s != leg.departure_s {
            break;
        }
        if Some(connection.run_index) != leg.run_index {
            continue;
        }
        let mut zones = engine.stop_zone_bit(from);
        let mut distance_m = 0.0;
        let mut cursor = first;
        while let Some(connection) = bundle.connections.get(cursor as usize) {
            zones |= engine.stop_zone_bit(connection.to_stop_index);
            distance_m += hop_m(connection.from_stop_index, connection.to_stop_index);
            if connection.to_stop_index == to && connection.arrival_s == leg.arrival_s {
                return Ride {
                    route: connection.route_index,
                    board_stop: from,
                    alight_stop: to,
                    departure_s: leg.departure_s,
                    arrival_s: leg.arrival_s,
                    zones,
                    distance_m,
                };
            }
            cursor = departures.next_connection[cursor as usize];
        }
    }
    // A leg that is not a run of this timetable: price it by its ends.
    Ride {
        route: leg
            .route_id
            .as_ref()
            .and_then(|route_id| {
                bundle
                    .routes
                    .iter()
                    .position(|route| &route.route_id == route_id)
            })
            .map_or(u32::MAX, |route| route as u32),
        board_stop: from,
        alight_stop: to,
        departure_s: leg.departure_s,
        arrival_s: leg.arrival_s,
        zones: engine.stop_zone_bit(from) | engine.stop_zone_bit(to),
        distance_m: hop_m(from, to),
    }
}

/// The fare of a journey given as its legs.
pub(crate) fn journey_fare_of_legs(
    bundle: &TransitBundle,
    departures: &DepartureIndex,
    fares: &FareContext<'_>,
    modes: &TransitModeOptions,
    legs: &[TransitLeg],
) -> TransitJourneyFare {
    let mut rides = Vec::new();
    let mut street = Vec::new();
    for (index, leg) in legs.iter().enumerate() {
        match leg.leg_type {
            TransitLegType::Transit => {
                rides.push((index, ride_of_leg(bundle, departures, fares, leg)));
            }
            TransitLegType::Access | TransitLegType::Egress => {
                let mode = leg.street_mode.unwrap_or_default();
                let time_s = leg.arrival_s.saturating_sub(leg.departure_s);
                let distance_m = street_distance_m(
                    mode,
                    time_s,
                    leg.network_path.as_ref().and_then(|path| path.distance_m),
                    modes,
                );
                street.push((index, mode, time_s, distance_m));
            }
            TransitLegType::Transfer | TransitLegType::Indoor => {}
        }
    }
    fares.engine.journey_fare(bundle, &rides, &street)
}

impl FarePricing for FareContext<'_> {
    type Tickets = FareState;
    type Scratch = FareScratch;

    fn needs_distance(&self) -> bool {
        self.engine.needs_distance
    }

    fn needs_zones(&self) -> bool {
        self.engine.needs_zones()
    }

    #[inline]
    fn zone_bit(&self, stop_index: u32) -> u64 {
        self.engine.stop_zone_bit(stop_index)
    }

    #[inline]
    fn board_class(&self, stop_index: u32) -> Option<u32> {
        self.engine.board_class(stop_index)
    }

    #[inline]
    fn transitions(
        &self,
        tickets: &FareState,
        ride: &Ride,
        horizon_s: u32,
        scratch: &mut FareScratch,
        out: &mut Vec<FareStep>,
    ) {
        self.engine
            .transitions(tickets, ride, horizon_s, scratch, out);
    }

    #[inline]
    fn dominates(&self, a: &FareState, cost_a: Money, b: &FareState, cost_b: Money) -> bool {
        self.engine.dominates(a, cost_a, b, cost_b)
    }

    #[inline]
    fn floor(&self, tickets: &FareState, paid: Money) -> Money {
        self.engine.floor(tickets, paid)
    }

    #[inline]
    fn capped(&self, fare: Money) -> Money {
        self.engine.capped(fare)
    }

    fn time_varying_in(&self, from_s: u32, to_s: u32) -> bool {
        self.engine.time_varying_in(from_s, to_s)
    }

    fn has_street_costs(&self) -> bool {
        self.engine.has_street_costs()
    }

    fn street_cost(&self, mode: AccessMode, time_s: u32, distance_m: f64) -> Money {
        self.engine.street_cost(mode, time_s, distance_m)
    }

    fn is_specific_origin(&self, stop_index: u32) -> bool {
        self.index.specific_origins.contains(&stop_index)
    }

    #[inline]
    fn slot(&self, connection_index: u32) -> u32 {
        self.index.slot[connection_index as usize]
    }

    fn slot_count(&self) -> usize {
        self.index.slot_count
    }

    #[inline]
    fn slot_m(&self, slot: u32) -> Option<f64> {
        self.index.slot_m.get(slot as usize).copied()
    }

    #[inline]
    fn stop_slots(&self, stop_index: u32) -> u32 {
        self.index.stop_slots[stop_index as usize]
    }

    fn journey_fare(&self, modes: &TransitModeOptions, legs: &[TransitLeg]) -> TransitJourneyFare {
        journey_fare_of_legs(self.bundle, self.departures, self, modes, legs)
    }
}

/// Weighted travel time of a journey in seconds.
fn weighted_time_s(summary: &TransitRouteSummary, optimize: &TransitFareOptimization) -> f64 {
    f64::from(summary.transit_time_s)
        + optimize.walk_time_factor
            * f64::from(
                summary.access_egress_time_s + summary.transfer_time_s + summary.indoor_time_s,
            )
        + optimize.wait_time_factor * f64::from(summary.wait_time_s)
        + f64::from(optimize.transfer_penalty_s)
            * f64::from(summary.boarding_count.saturating_sub(1))
}

fn summary_fare<F: FarePricing>(
    fares: &F,
    request: &TransitRouteRequest,
    summary: &TransitRouteSummary,
    legs: &[TransitLeg],
) -> TransitJourneyFare {
    let mut fare = fares.journey_fare(&request.modes, legs);
    if let Some(optimize) = request
        .fares
        .as_ref()
        .and_then(|fares| fares.optimize.as_ref())
        && let Some(value_of_time) = optimize.value_of_time
    {
        fare.generalized_cost =
            Some(fare.total + value_of_time * weighted_time_s(summary, optimize) / 3600.0);
    }
    fare
}

/// Sets the fare on the journey of a result and on its alternatives.
pub(crate) fn annotate_result<F: FarePricing>(
    fares: &F,
    request: &TransitRouteRequest,
    result: &mut TransitRouteResult,
) {
    if result.outcome != TransitOutcome::Scheduled {
        return;
    }
    result.summary.fare = Some(summary_fare(fares, request, &result.summary, &result.legs));
    for alternative in &mut result.alternatives {
        alternative.summary.fare = Some(summary_fare(
            fares,
            request,
            &alternative.summary,
            &alternative.legs,
        ));
    }
}

type TicketsOf<N> = <<N as SearchNetwork>::Fares as FarePricing>::Tickets;

/// Straight-line length of a connection.
fn hop_m<N: SearchNetwork>(network: &N, connection: &TransitConnection) -> f64 {
    let from = network.stop(connection.from_stop_index);
    let to = network.stop(connection.to_stop_index);
    haversine_m(from.lon, from.lat, to.lon, to.lat)
}

/// One way to walk, cycle or drive between an endpoint and a stop.
struct StreetOption {
    candidate: StreetCandidate,
    cost: Money,
}

/// Street cost of a candidate, charged like the leg it becomes: without the
/// indoor part of its path.
fn candidate_cost<F: FarePricing>(
    engine: &F,
    candidate: &StreetCandidate,
    modes: &TransitModeOptions,
) -> Money {
    let path = candidate.network_path.as_ref();
    let mut time_s = candidate.time_s;
    let mut distance_m = path.and_then(|path| path.distance_m);
    if let Some(indoor) = path.and_then(|path| path.indoor.as_ref()) {
        time_s -= indoor.travel_time_s.min(time_s);
        distance_m = distance_m.map(|distance_m| (distance_m - indoor.distance_m).max(0.0));
    }
    engine.street_cost(
        candidate.mode,
        time_s,
        street_distance_m(candidate.mode, time_s, distance_m, modes),
    )
}

/// Street options per stop that no other option beats on both time and cost.
fn street_options<N: SearchNetwork>(
    network: &N,
    engine: &N::Fares,
    point: &TransitPoint,
    street_modes: &[AccessMode],
    modes: &TransitModeOptions,
    egress: bool,
) -> Vec<StreetOption> {
    if !engine.has_street_costs() {
        return best_street_candidates(network, point, street_modes, modes, egress)
            .into_iter()
            .map(|candidate| StreetOption { candidate, cost: 0 })
            .collect();
    }
    let mut options = Vec::<StreetOption>::new();
    for mode in street_modes {
        for candidate in best_street_candidates(network, point, &[*mode], modes, egress) {
            let cost = candidate_cost(engine, &candidate, modes);
            options.push(StreetOption { candidate, cost });
        }
    }
    options.sort_by_key(|option| {
        (
            option.candidate.stop_index,
            option.candidate.time_s,
            option.cost,
        )
    });
    let mut kept = Vec::<StreetOption>::new();
    for option in options {
        let beaten = kept.iter().rev().any(|known| {
            known.candidate.stop_index == option.candidate.stop_index && known.cost <= option.cost
        });
        if !beaten {
            kept.push(option);
        }
    }
    kept
}

#[derive(Clone, Copy)]
enum Via {
    Access(u32),
    Walk {
        departure_s: u32,
        walk_s: u32,
        network_transfer: Option<u32>,
    },
    Ride {
        board: u32,
        alight: u32,
    },
}

#[derive(Clone, Copy)]
struct Label<T> {
    time_s: u32,
    stop: u32,
    /// Connection the rider alighted from, kept while a `transfers.txt` rule
    /// of that stop can still apply. `u32::MAX` otherwise.
    rule_connection: u32,
    parent: u32,
    /// Transit fare paid so far, before the cap.
    paid: Money,
    /// Access street cost.
    street: Money,
    /// Weighted travel time so far in milliseconds, less the wait weight
    /// times the clock, so that waiting leaves it unchanged.
    weighted_ms: i64,
    state: T,
    boardings: u8,
    /// Alighted from a vehicle here, as opposed to having walked here.
    alighted: bool,
    dead: bool,
    via: Via,
}

/// A label in the bag of its stop, with what rules out most comparisons
/// without reading the label.
#[derive(Clone, Copy)]
struct BagEntry {
    time_s: u32,
    boardings: u8,
    label: u32,
    /// The cost [`Search::dominates`] compares first (see
    /// [`Search::cost_key`]).
    cost: Money,
}

impl BagEntry {
    /// False when [`Search::dominates`] is false for the two labels.
    fn may_dominate(&self, other: &Self) -> bool {
        self.time_s <= other.time_s && self.boardings <= other.boardings && self.cost <= other.cost
    }
}

struct Final {
    arrival_s: u32,
    total: Money,
    /// What the objective minimizes when it is a single number.
    score: Money,
    boardings: u8,
    label: u32,
    egress: u32,
}

struct Search<'a, N: SearchNetwork> {
    network: &'a N,
    engine: &'a N::Fares,
    objective: TransitFareObjective,
    max_cost: Option<Money>,
    capped: bool,
    /// Money per weighted millisecond; zero unless the objective is the
    /// generalized cost.
    money_per_ms: f64,
    wait_weight: i64,
    transfer_penalty_ms: i64,
    deadline_s: u32,
    labels: Vec<Label<TicketsOf<N>>>,
    /// Per stop: labels that walked there, then labels that alighted there.
    bags: Vec<Vec<BagEntry>>,
    heap: BinaryHeap<Reverse<(u32, Money, u32)>>,
    finals: Vec<Final>,
    comparisons: u64,
    truncated: bool,
}

impl<N: SearchNetwork> Search<'_, N> {
    fn time_money(&self, weighted_ms: i64) -> Money {
        (weighted_ms as f64 * self.money_per_ms).round() as Money
    }

    /// Whether `a` is at least as good as `b` for every way to go on.
    fn dominates(&self, a: &Label<TicketsOf<N>>, b: &Label<TicketsOf<N>>) -> bool {
        if a.time_s > b.time_s || a.boardings > b.boardings {
            return false;
        }
        if a.rule_connection != b.rule_connection && a.rule_connection != u32::MAX {
            // Rules that name no route or trip only ask for time since the
            // arrival, so the earlier arrival at the same stop passes
            // whenever the later one does.
            let (Some(own), Some(other)) = (
                self.network.connection(a.rule_connection),
                self.network.connection(b.rule_connection),
            ) else {
                return false;
            };
            if own.to_stop_index != other.to_stop_index
                || own.arrival_s > other.arrival_s
                || self.engine.is_specific_origin(own.to_stop_index)
            {
                return false;
            }
        }
        let extra_a = a.street + self.time_money(a.weighted_ms);
        let extra_b = b.street + self.time_money(b.weighted_ms);
        if self.capped {
            extra_a <= extra_b && self.engine.dominates(&a.state, a.paid, &b.state, b.paid)
        } else {
            self.engine
                .dominates(&a.state, a.paid + extra_a, &b.state, b.paid + extra_b)
        }
    }

    /// A cost that is no higher for `a` than for `b` whenever `a` dominates
    /// `b`: the first amount the fare engine compares.
    fn cost_key(&self, label: &Label<TicketsOf<N>>) -> Money {
        if self.capped {
            label.paid
        } else {
            label.paid + label.street + self.time_money(label.weighted_ms)
        }
    }

    /// Whether rider `a`, aboard a vehicle since `a_departure_s`, is at least
    /// as good as rider `b` boarding the same vehicle later from a stop of
    /// the same fare class.
    fn dominates_aboard(
        &self,
        a: &Label<TicketsOf<N>>,
        a_departure_s: u32,
        b: &Label<TicketsOf<N>>,
        departure_s: u32,
    ) -> bool {
        if a.boardings > b.boardings {
            return false;
        }
        // Weighted time once both sit in the vehicle.
        let aboard = |label: &Label<TicketsOf<N>>, departure_s: u32| {
            label.weighted_ms - (1000 - self.wait_weight) * i64::from(departure_s)
                + if label.boardings > 0 {
                    self.transfer_penalty_ms
                } else {
                    0
                }
        };
        let extra_a = a.street + self.time_money(aboard(a, a_departure_s));
        let extra_b = b.street + self.time_money(aboard(b, departure_s));
        if self.capped {
            extra_a <= extra_b && self.engine.dominates(&a.state, a.paid, &b.state, b.paid)
        } else {
            self.engine
                .dominates(&a.state, a.paid + extra_a, &b.state, b.paid + extra_b)
        }
    }

    /// Whether a journey already found is at least as good as anything a
    /// label with these lower bounds can become.
    fn beaten(&self, time_s: u32, total: Money, score: Money, boardings: u8) -> bool {
        match self.objective {
            TransitFareObjective::Pareto => self.finals.iter().any(|found| {
                found.arrival_s <= time_s && found.total <= total && found.boardings <= boardings
            }),
            TransitFareObjective::Fastest => self
                .finals
                .first()
                .is_some_and(|found| (found.arrival_s, found.total) <= (time_s, total)),
            TransitFareObjective::Cheapest => self
                .finals
                .first()
                .is_some_and(|found| (found.total, found.arrival_s) <= (total, time_s)),
            TransitFareObjective::GeneralizedCost => self
                .finals
                .first()
                .is_some_and(|found| (found.score, found.arrival_s) <= (score, time_s)),
        }
    }

    /// Lower bounds of the total cost and of the objective score of a label.
    fn bounds(&self, label: &Label<TicketsOf<N>>) -> (Money, Money) {
        let total = self.engine.floor(&label.state, label.paid) + label.street;
        let score =
            total + self.time_money(label.weighted_ms + self.wait_weight * i64::from(label.time_s));
        (total, score)
    }

    fn push(&mut self, label: Label<TicketsOf<N>>) {
        let (total, score) = self.bounds(&label);
        if self.max_cost.is_some_and(|max_cost| total > max_cost)
            || self.beaten(label.time_s, total, score, label.boardings)
        {
            return;
        }
        let slot = label.stop as usize * 2 + usize::from(label.alighted);
        let mut bag = std::mem::take(&mut self.bags[slot]);
        self.comparisons += bag.len() as u64 + 1;
        let entry = BagEntry {
            time_s: label.time_s,
            boardings: label.boardings,
            label: self.labels.len() as u32,
            cost: self.cost_key(&label),
        };
        // Most labels of a bag differ in time or cost the other way round;
        // the entries settle those pairs without a look at the labels.
        if bag.iter().any(|known| {
            known.may_dominate(&entry) && self.dominates(&self.labels[known.label as usize], &label)
        }) {
            self.bags[slot] = bag;
            return;
        }
        bag.retain(|known| {
            let beaten = entry.may_dominate(known)
                && self.dominates(&label, &self.labels[known.label as usize]);
            if beaten {
                self.labels[known.label as usize].dead = true;
            }
            !beaten
        });
        let id = entry.label;
        bag.push(entry);
        self.bags[slot] = bag;
        self.heap.push(Reverse((label.time_s, score, id)));
        self.labels.push(label);
    }

    fn finish(&mut self, found: Final) {
        if self.max_cost.is_some_and(|max_cost| found.total > max_cost) {
            return;
        }
        match self.objective {
            TransitFareObjective::Pareto => {
                if self.finals.iter().any(|known| {
                    known.arrival_s <= found.arrival_s
                        && known.total <= found.total
                        && known.boardings <= found.boardings
                }) {
                    return;
                }
                self.finals.retain(|known| {
                    !(found.arrival_s <= known.arrival_s
                        && found.total <= known.total
                        && found.boardings <= known.boardings)
                });
                self.finals.push(found);
            }
            objective => {
                let key = |found: &Final| match objective {
                    TransitFareObjective::Cheapest => {
                        (found.total, found.arrival_s, found.boardings)
                    }
                    TransitFareObjective::GeneralizedCost => {
                        (found.score, found.arrival_s, found.boardings)
                    }
                    _ => (
                        Money::from(found.arrival_s),
                        found.total as u32,
                        found.boardings,
                    ),
                };
                let better = self
                    .finals
                    .first()
                    .is_none_or(|known| key(&found) < key(known));
                if better {
                    self.finals.clear();
                    self.finals.push(found);
                }
            }
        }
    }
}

/// Runs the cost-aware search of a request with `fares.optimize`. `base` is
/// the earliest-arrival result of the same request.
pub(crate) fn optimize_route<N: SearchNetwork>(
    network: &N,
    request: &TransitRouteRequest,
    fares: &N::Fares,
    optimize: &TransitFareOptimization,
    base: TransitRouteResult,
) -> Result<TransitRouteResult> {
    if request.time.arrive_by {
        bail!(
            "fares.optimize supports depart-after requests only; arrive-by results can carry fares without it"
        );
    }
    if transit_leg_minimums_enabled(&request.modes) {
        bail!("fares.optimize cannot be combined with minimum transit leg constraints");
    }
    for (name, value) in [
        ("walk_time_factor", optimize.walk_time_factor),
        ("wait_time_factor", optimize.wait_time_factor),
        ("value_of_time", optimize.value_of_time.unwrap_or(0.0)),
        ("max_cost", optimize.max_cost.unwrap_or(0.0)),
    ] {
        if !value.is_finite() || value < 0.0 {
            bail!("fares.optimize.{name} must be finite and non-negative");
        }
    }
    let generalized = optimize.objective == TransitFareObjective::GeneralizedCost;
    if generalized && optimize.value_of_time.is_none() {
        bail!("fares.optimize.objective generalized_cost needs value_of_time");
    }
    let (Some(fastest_s), TransitOutcome::Scheduled) = (base.summary.arrival_s, base.outcome)
    else {
        return Ok(base);
    };
    let engine = fares;
    let modes = &request.modes;
    let departure_s = base.summary.departure_s;
    let search_end_s = departure_s.saturating_add(request.time.search_window_s);
    let max_cost = optimize.max_cost.map(to_milli);
    let extra_s = if optimize.objective == TransitFareObjective::Fastest && max_cost.is_none() {
        0
    } else {
        optimize.max_extra_time_s
    };
    let deadline_s = fastest_s.saturating_add(extra_s);

    let access = street_options(
        network,
        engine,
        &request.origin,
        &modes.validated_access_modes()?,
        modes,
        false,
    );
    let egress = street_options(
        network,
        engine,
        &request.destination,
        &modes.validated_egress_modes()?,
        modes,
        true,
    );
    let mut egress_at = HashMap::<u32, Vec<u32>>::new();
    for (index, option) in egress.iter().enumerate() {
        egress_at
            .entry(option.candidate.stop_index)
            .or_default()
            .push(index as u32);
    }
    let reach = {
        let egress = egress
            .iter()
            .map(|option| StreetCandidate {
                stop_index: option.candidate.stop_index,
                time_s: option.candidate.time_s,
                mode: option.candidate.mode,
                network_path: None,
            })
            .collect::<Vec<_>>();
        network.reachability(&egress, modes, departure_s, search_end_s, 0, deadline_s)
    };
    let reach = reach.as_ref();

    let wait_weight = (optimize.wait_time_factor * 1000.0).round() as i64;
    let walk_weight = (optimize.walk_time_factor * 1000.0).round() as i64;
    let mut search = Search {
        network,
        engine,
        objective: optimize.objective,
        max_cost,
        capped: engine.capped(Money::MAX) != Money::MAX,
        money_per_ms: if generalized {
            optimize.value_of_time.unwrap_or(0.0) / 3600.0
        } else {
            0.0
        },
        wait_weight,
        transfer_penalty_ms: i64::from(optimize.transfer_penalty_s) * 1000,
        deadline_s,
        labels: Vec::new(),
        bags: vec![Vec::new(); network.stop_count() * 2],
        heap: BinaryHeap::new(),
        finals: Vec::new(),
        comparisons: 0,
        truncated: false,
    };
    for (index, option) in access.iter().enumerate() {
        let time_s = departure_s.saturating_add(option.candidate.time_s);
        if reach.is_some_and(|reach| !reach.on_foot_in_time(option.candidate.stop_index, time_s)) {
            continue;
        }
        search.push(Label {
            time_s,
            stop: option.candidate.stop_index,
            rule_connection: u32::MAX,
            parent: u32::MAX,
            paid: 0,
            street: option.cost,
            weighted_ms: -wait_weight * i64::from(departure_s)
                + (walk_weight - wait_weight) * i64::from(option.candidate.time_s),
            state: TicketsOf::<N>::default(),
            boardings: 0,
            alighted: false,
            dead: false,
            via: Via::Access(index as u32),
        });
    }

    // Boarding a later run of a stop sequence cannot beat boarding the first
    // one unless fares or ticket time limits depend on the boarding time.
    let skip_later_runs = !engine.time_varying_in(departure_s, deadline_s);
    let mut boarded = vec![(0_u32, 0_u32); engine.slot_count()];
    // Per run, the riders whose tickets cannot expire differently: the label
    // that boarded, its departure and the class of its stop.
    let mut riders = StateMap::<u32, Vec<(u32, u32, u32)>>::default();
    let mut scratch = <N::Fares as FarePricing>::Scratch::default();
    let mut steps = Vec::<FareStep<TicketsOf<N>>>::new();
    let needs_distance = engine.needs_distance();
    let needs_zones = engine.needs_zones();

    while let Some(Reverse((_, _, id))) = search.heap.pop() {
        let label = search.labels[id as usize];
        if label.dead {
            continue;
        }
        if search.comparisons > MAX_COMPARISONS {
            search.truncated = true;
            break;
        }
        let (total, score) = search.bounds(&label);
        if search.beaten(label.time_s, total, score, label.boardings) {
            continue;
        }
        if label.alighted {
            if let Some(options) = egress_at.get(&label.stop) {
                for &option_index in options {
                    let option = &egress[option_index as usize];
                    let arrival_s = label.time_s.saturating_add(option.candidate.time_s);
                    if arrival_s > search.deadline_s {
                        continue;
                    }
                    let total = engine.capped(label.paid) + label.street + option.cost;
                    let weighted_ms = label.weighted_ms
                        + (walk_weight - wait_weight) * i64::from(option.candidate.time_s)
                        + wait_weight * i64::from(arrival_s);
                    search.finish(Final {
                        arrival_s,
                        total,
                        score: total + search.time_money(weighted_ms),
                        boardings: label.boardings,
                        label: id,
                        egress: option_index,
                    });
                }
            }
            let walk_departure_s = label.time_s.saturating_add(modes.transfer_slack_s);
            for transfer in network.transfers_from(label.stop, modes.max_transfer_distance_m) {
                if transfer.stop_index == label.stop {
                    continue;
                }
                let walk_s = transfer.walk_s(modes.walk_speed_kph);
                let time_s = walk_departure_s.saturating_add(walk_s);
                if time_s > search.deadline_s
                    || reach
                        .is_some_and(|reach| !reach.on_foot_in_time(transfer.stop_index, time_s))
                {
                    continue;
                }
                search.push(Label {
                    time_s,
                    stop: transfer.stop_index,
                    parent: id,
                    weighted_ms: label.weighted_ms
                        + (walk_weight - wait_weight) * i64::from(walk_s),
                    alighted: false,
                    via: Via::Walk {
                        departure_s: walk_departure_s,
                        walk_s,
                        network_transfer: transfer.network_transfer(),
                    },
                    ..label
                });
            }
        }

        if label.boardings > modes.max_transfers {
            continue;
        }
        let ready_s = label
            .time_s
            .saturating_add(modes.board_slack_s)
            .saturating_add(if label.alighted {
                modes.transfer_slack_s
            } else {
                0
            });
        let stamp = id + 1;
        // Stop once every stop sequence that leaves here has been boarded.
        let mut unboarded = if skip_later_runs {
            engine.stop_slots(label.stop)
        } else {
            u32::MAX
        };
        for (first, boarding) in network.departures_from(label.stop, ready_s) {
            if unboarded == 0 {
                break;
            }
            if boarding.departure_s > search_end_s
                || boarding.departure_s > search.deadline_s
                || reach
                    .is_some_and(|reach| !reach.departure_in_time(label.stop, boarding.departure_s))
            {
                break;
            }
            if !network.route_allowed(boarding.route_index)
                || !boarding.pickup_allowed
                || reach.is_some_and(|reach| !reach.connection_useful(first, &boarding))
            {
                continue;
            }
            let slot = engine.slot(first) as usize;
            let skippable = skip_later_runs && slot < boarded.len();
            if skippable && boarded[slot].0 == stamp && boarding.departure_s > boarded[slot].1 {
                continue;
            }
            if label.rule_connection != u32::MAX
                && !network.transfer_allowed(label.rule_connection, first)?
            {
                continue;
            }
            // A rider already aboard with a ticket and a fare at least as
            // good leaves nothing for this one to gain from the same run.
            let board_class = engine.board_class(label.stop).filter(|_| skip_later_runs);
            if let Some(class) = board_class
                && riders.get(&boarding.run_index).is_some_and(|aboard| {
                    aboard
                        .iter()
                        .any(|(rider, rider_departure_s, rider_class)| {
                            let rider_departure_s = *rider_departure_s;
                            *rider_class == class
                                && rider_departure_s <= boarding.departure_s
                                && search.dominates_aboard(
                                    &search.labels[*rider as usize],
                                    rider_departure_s,
                                    &label,
                                    boarding.departure_s,
                                )
                        })
                })
            {
                continue;
            }
            let mut zones = engine.zone_bit(label.stop);
            let mut distance_m = 0.0;
            let mut time_free = true;
            let mut cursor = first;
            let mut hop = slot as u32;
            while let Some(connection) = network.connection(cursor) {
                if connection.departure_s > search_end_s || connection.arrival_s > search.deadline_s
                {
                    break;
                }
                let to = connection.to_stop_index;
                if needs_zones {
                    zones |= engine.zone_bit(to);
                }
                if needs_distance {
                    distance_m += engine
                        .slot_m(hop)
                        .unwrap_or_else(|| hop_m(network, &connection));
                }
                if connection.drop_off_allowed
                    && reach.is_none_or(|reach| reach.alight_in_time(to, connection.arrival_s))
                {
                    let ride = Ride {
                        route: boarding.route_index,
                        board_stop: label.stop,
                        alight_stop: to,
                        departure_s: boarding.departure_s,
                        arrival_s: connection.arrival_s,
                        zones,
                        distance_m,
                    };
                    engine.transitions(
                        &label.state,
                        &ride,
                        search.deadline_s,
                        &mut scratch,
                        &mut steps,
                    );
                    let weighted_ms = label.weighted_ms
                        + (1000 - wait_weight)
                            * i64::from(connection.arrival_s - boarding.departure_s)
                        + if label.boardings > 0 {
                            search.transfer_penalty_ms
                        } else {
                            0
                        };
                    for step in &steps {
                        time_free &= step.time_free;
                        search.push(Label {
                            time_s: connection.arrival_s,
                            stop: to,
                            rule_connection: network.transfer_walk_context(cursor),
                            parent: id,
                            paid: label.paid + step.delta,
                            street: label.street,
                            weighted_ms,
                            state: step.state,
                            boardings: label.boardings + 1,
                            alighted: true,
                            dead: false,
                            via: Via::Ride {
                                board: first,
                                alight: cursor,
                            },
                        });
                    }
                }
                cursor = network.next_connection(cursor);
                hop = hop.saturating_add(1);
                if let Some(reach) = reach
                    && network
                        .connection(cursor)
                        .is_some_and(|next| !reach.connection_useful(cursor, &next))
                {
                    break;
                }
            }
            if let Some(class) = board_class
                && time_free
            {
                riders.entry(boarding.run_index).or_default().push((
                    id,
                    boarding.departure_s,
                    class,
                ));
            }
            if skippable && time_free && boarded[slot].0 != stamp {
                boarded[slot] = (stamp, boarding.departure_s);
                unboarded = unboarded.saturating_sub(1);
            }
        }
    }

    // Materialize the journeys found and price them from their legs.
    let mut journeys = Vec::new();
    for found in &search.finals {
        let mut prev = StateMap::<StateKey, PrevStep>::default();
        let key_of = |label_id: u32, label: &Label<TicketsOf<N>>| StateKey {
            stop_index: label.stop,
            boardings: label.boardings,
            connection_index: match label.via {
                Via::Ride { alight, .. } => alight,
                _ => u32::MAX,
            },
            can_alight: label.alighted,
            // Unique per walk, so that two walks to one stop stay apart.
            transfer_from_connection: match label.via {
                Via::Walk { .. } => label_id,
                _ => u32::MAX,
            },
        };
        let final_state = key_of(found.label, &search.labels[found.label as usize]);
        let mut cursor = found.label;
        while let Some(label) = search.labels.get(cursor as usize) {
            let state = key_of(cursor, label);
            let previous = search
                .labels
                .get(label.parent as usize)
                .map(|parent| key_of(label.parent, parent));
            match label.via {
                Via::Access(option) => {
                    let candidate = &access[option as usize].candidate;
                    prev.insert(
                        state,
                        PrevStep::Access {
                            from_id: request.origin.id.clone(),
                            from_name: request.origin.id.clone(),
                            from_lon: request.origin.lon,
                            from_lat: request.origin.lat,
                            departure_s,
                            time_s: candidate.time_s,
                            mode: candidate.mode,
                            network_path: candidate.network_path.clone(),
                        },
                    );
                }
                Via::Walk {
                    departure_s,
                    walk_s,
                    network_transfer,
                } => {
                    prev.insert(
                        state,
                        PrevStep::Transfer {
                            previous: previous.expect("a walk follows a ride"),
                            departure_s,
                            travel_time_s: walk_s,
                            network_transfer,
                        },
                    );
                }
                Via::Ride { board, alight } => {
                    // One step per connection of the ride, back to the label
                    // the rider boarded from.
                    let mut ridden = vec![board];
                    while *ridden.last().expect("non-empty") != alight {
                        ridden.push(network.next_connection(*ridden.last().expect("non-empty")));
                    }
                    let mut earlier = previous.expect("a ride follows a label");
                    for (position, index) in ridden.iter().enumerate() {
                        let connection =
                            *network.connection(*index).expect("a ride follows its run");
                        let here = if position + 1 == ridden.len() {
                            state
                        } else {
                            StateKey {
                                stop_index: connection.to_stop_index,
                                boardings: label.boardings,
                                connection_index: *index,
                                can_alight: true,
                                transfer_from_connection: u32::MAX,
                            }
                        };
                        prev.insert(
                            here,
                            PrevStep::Transit {
                                previous: earlier,
                                connection,
                            },
                        );
                        earlier = here;
                    }
                }
            }
            cursor = label.parent;
        }
        let option = &egress[found.egress as usize].candidate;
        let mut legs = reconstruct_legs(
            network,
            request,
            &prev,
            final_state,
            found.arrival_s,
            option.time_s,
            option.mode,
            option.network_path.clone(),
        )?;
        let stops = if request.returns.include_stops {
            build_transit_route_stops(&legs)
        } else {
            Default::default()
        };
        let stop_segments = if request.returns.include_stop_segments {
            build_transit_route_stop_segments(&legs)
        } else {
            Default::default()
        };
        coalesce_transit_legs(&mut legs);
        let mut summary = summarize_legs(departure_s, found.arrival_s, &legs);
        let fare = summary_fare(fares, request, &summary, &legs);
        // Several feeds can have more open tickets than a label holds.
        debug_assert!(
            to_milli(fare.total) <= found.total,
            "search and pricing agree"
        );
        summary.fare = Some(fare);
        journeys.push(TransitRouteAlternative {
            alternative_index: 0,
            rank: 0,
            summary,
            legs,
            stops,
            stop_segments,
        });
    }
    let mut diagnostics = base.diagnostics.clone();
    if search.truncated {
        diagnostics.push(
            "fare search stopped at its work limit; cheaper journeys may be missing".to_string(),
        );
    }
    if journeys.is_empty() {
        let mut result = base;
        if max_cost.is_some() {
            result.outcome = TransitOutcome::Unreachable;
            result.summary = TransitRouteSummary {
                departure_s,
                ..TransitRouteSummary::default()
            };
            result.legs.clear();
            result.stops.clear();
            result.stop_segments.clear();
            result.alternatives.clear();
            diagnostics.push("no scheduled journey found within fares.optimize.max_cost".into());
        } else {
            // The work limit cut the search before it finished a journey.
            annotate_result(fares, request, &mut result);
        }
        result.diagnostics = diagnostics;
        return Ok(result);
    }

    let total = |journey: &TransitRouteAlternative| {
        to_milli(journey.summary.fare.as_ref().map_or(0.0, |fare| fare.total))
    };
    let arrival = |journey: &TransitRouteAlternative| journey.summary.arrival_s.unwrap_or(u32::MAX);
    journeys.sort_by_key(|journey| (arrival(journey), total(journey)));
    let position_of =
        |journeys: &[TransitRouteAlternative],
         key: &dyn Fn(&TransitRouteAlternative) -> (i64, i64, i64)| {
            (0..journeys.len())
                .min_by_key(|index| key(&journeys[*index]))
                .expect("journeys are not empty")
        };
    let fastest = 0;
    let cheapest = position_of(&journeys, &|journey| {
        (total(journey), i64::from(arrival(journey)), 0)
    });
    let fewest = position_of(&journeys, &|journey| {
        (
            i64::from(journey.summary.boarding_count),
            i64::from(arrival(journey)),
            total(journey),
        )
    });
    // The balanced journey: lowest generalized cost when the request values
    // time, else lowest sum of time and cost, each scaled to the set's range.
    let balanced = if optimize.value_of_time.is_some() {
        position_of(&journeys, &|journey| {
            (
                to_milli(
                    journey
                        .summary
                        .fare
                        .as_ref()
                        .and_then(|fare| fare.generalized_cost)
                        .unwrap_or(0.0),
                ),
                i64::from(arrival(journey)),
                0,
            )
        })
    } else {
        let span = |values: &dyn Fn(&TransitRouteAlternative) -> i64| {
            let low = journeys.iter().map(values).min().unwrap_or(0);
            let high = journeys.iter().map(values).max().unwrap_or(0);
            (low, (high - low).max(1))
        };
        let (time_low, time_span) = span(&|journey| i64::from(arrival(journey)));
        let (cost_low, cost_span) = span(&total);
        position_of(&journeys, &|journey| {
            let time = (i64::from(arrival(journey)) - time_low) as f64 / time_span as f64;
            let cost = (total(journey) - cost_low) as f64 / cost_span as f64;
            (((time + cost) * 1e6) as i64, i64::from(arrival(journey)), 0)
        })
    };
    if optimize.objective == TransitFareObjective::Pareto {
        for (role, position) in [
            ("fastest", fastest),
            ("cheapest", cheapest),
            ("balanced", balanced),
            ("fewest_transfers", fewest),
        ] {
            if let Some(fare) = journeys[position].summary.fare.as_mut() {
                fare.roles.push(role.to_string());
            }
        }
        // Over the size limit the journeys with a role stay, then the
        // earliest arrivals.
        let limit = optimize.max_journeys.max(1);
        if journeys.len() > limit {
            let mut keep = vec![fastest, cheapest, balanced, fewest];
            keep.extend(0..journeys.len());
            let mut kept = Vec::new();
            for position in keep {
                if kept.len() < limit && !kept.contains(&position) {
                    kept.push(position);
                }
            }
            let mut position = 0;
            journeys.retain(|_| {
                position += 1;
                kept.contains(&(position - 1))
            });
        }
    }
    let mut journeys = journeys.into_iter();
    let main = journeys.next().expect("journeys are not empty");
    let alternatives = journeys
        .enumerate()
        .map(|(index, mut journey)| {
            journey.alternative_index = index as u32 + 1;
            journey.rank = index as u32 + 1;
            journey
        })
        .collect();
    Ok(TransitRouteResult {
        route_id: request.route_id.clone(),
        time_context: network.time_context(),
        outcome: TransitOutcome::Scheduled,
        summary: main.summary,
        legs: main.legs,
        stops: main.stops,
        stop_segments: main.stop_segments,
        diagnostics,
        alternatives,
        feeds: Vec::new(),
        realtime: None,
    })
}
