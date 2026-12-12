//! Round-based search over patterns (RAPTOR).
//!
//! Round `k` rides every pattern that calls at a stop improved in round
//! `k - 1`, on the first trip that can be caught, and improves the stops
//! after it. The first round that reaches the best arrival has the fewest
//! boardings for it.
//!
//! The arrive-by search is the mirror image: it rides patterns towards their
//! first call, on the last trip that arrives in time, and looks for the
//! latest departure.
//!
//! One label per stop is enough because trips of a pattern never overtake
//! each other, also not across service days. Transfer rules that select
//! routes or trips break that at their stop pairs; those pairs keep one entry
//! per pattern instead ([`Conditional`]).

use std::collections::HashMap;

use anyhow::{Result, bail};

use super::intern::NONE;
use super::router::WalkSet;
use super::{
    DROP_OFF, PICKUP, Pattern, PatternTimetable, RULE_DESTINATION, RULE_ORIGIN, STOP_MASK,
    StoredRule,
};
use netweevil_transit::TransitModeOptions;

const UNREACHED: u32 = u32::MAX;

/// A ride of a journey: one trip of a pattern on one service day, from one
/// call to another.
#[derive(Debug, Clone, Copy)]
pub(super) struct Ride {
    pub(super) pattern: u32,
    pub(super) day: u32,
    /// Trip within the pattern.
    pub(super) trip: u32,
    pub(super) board: u32,
    pub(super) alight: u32,
    /// The ride before this one, or after it in an arrive-by search;
    /// [`NONE`] at the end of the chain.
    link: u32,
}

#[derive(Debug, Clone, Copy)]
struct Label {
    time_s: u32,
    ride: u32,
}

/// What a round learned about the far end of a ride at a stop pair whose
/// transfer rules depend on the two trips.
#[derive(Debug, Clone, Copy)]
struct Conditional {
    round: u32,
    /// Pattern and stop of the known ride (the arriving one, or the departing
    /// one in an arrive-by search).
    pattern: u32,
    stop: u32,
    /// Arrival of that ride (arrive-by: its departure).
    vehicle_s: u32,
    /// When the rider stands at this stop, transfer slack included
    /// (arrive-by: the latest alighting that still makes the walk).
    ready_s: u32,
    ride: u32,
}

/// A ride that ends (arrive-by: starts) at a stop with transfer rules.
#[derive(Debug, Clone, Copy)]
struct RuleEvent {
    stop: u32,
    pattern: u32,
    vehicle_s: u32,
    ride: u32,
}

/// Per-stop values that are reset through the list of stops they were set on.
#[derive(Default)]
struct Marks {
    labels: Vec<Label>,
    stops: Vec<u32>,
}

impl Marks {
    fn resize(&mut self, count: usize, unset: u32) {
        let unset = Label {
            time_s: unset,
            ride: NONE,
        };
        self.labels.clear();
        self.labels.resize(count, unset);
        self.stops.clear();
    }

    fn clear(&mut self, unset: u32) {
        for stop in self.stops.drain(..) {
            self.labels[stop as usize] = Label {
                time_s: unset,
                ride: NONE,
            };
        }
    }

    #[inline]
    fn set(&mut self, stop: u32, label: Label, unset: u32) {
        let slot = &mut self.labels[stop as usize];
        if slot.time_s == unset {
            self.stops.push(stop);
        }
        *slot = label;
    }
}

/// Search arrays, reused between queries.
#[derive(Default)]
pub(super) struct Scratch {
    stop_count: usize,
    unset: u32,
    /// Where a rider can board in this round, from the round before.
    ready: Marks,
    /// Where a rider can board in the next round.
    next_ready: Marks,
    /// Best vehicle arrival (arrive-by: boarding) of this round per stop.
    vehicle: Marks,
    /// Best values over all rounds.
    best_ready: Marks,
    best_vehicle: Marks,
    /// Time from each stop to the far end of the request.
    finish: Marks,
    /// First position to ride each queued pattern from.
    queue_position: Vec<u32>,
    queue: Vec<u32>,
    rides: Vec<Ride>,
    conditionals: HashMap<u32, Vec<Conditional>>,
    /// Stops whose conditional entries are new in the last and this round.
    conditional_stops: Vec<u32>,
    next_conditional_stops: Vec<u32>,
    rule_events: Vec<RuleEvent>,
}

impl Scratch {
    fn reset(&mut self, timetable: &PatternTimetable, unset: u32) {
        let stops = timetable.stop_count();
        let fresh = self.stop_count != stops || self.unset != unset;
        for marks in [
            &mut self.ready,
            &mut self.next_ready,
            &mut self.vehicle,
            &mut self.best_ready,
            &mut self.best_vehicle,
        ] {
            if fresh {
                marks.resize(stops, unset);
            } else {
                marks.clear(unset);
            }
        }
        if fresh {
            self.finish.resize(stops, UNREACHED);
            self.queue_position = vec![NONE; timetable.pattern_count()];
        } else {
            self.finish.clear(UNREACHED);
            for pattern in self.queue.drain(..) {
                self.queue_position[pattern as usize] = NONE;
            }
        }
        self.queue.clear();
        self.rides.clear();
        self.conditionals.clear();
        self.conditional_stops.clear();
        self.next_conditional_stops.clear();
        self.rule_events.clear();
        self.stop_count = stops;
        self.unset = unset;
    }

    /// The rides of a journey from the last one found, in chain order.
    fn chain(&self, mut ride: u32) -> Vec<Ride> {
        let mut rides = Vec::new();
        while ride != NONE {
            let record = self.rides[ride as usize];
            rides.push(record);
            ride = record.link;
        }
        rides
    }
}

/// The best journey: its time at the searched end and its rides in travel
/// order.
pub(super) struct Found {
    pub(super) time_s: u32,
    pub(super) rides: Vec<Ride>,
}

/// Best time at a stop and the boardings it takes.
#[derive(Debug, Clone, Copy)]
pub(super) struct StopTime {
    pub(super) stop: u32,
    pub(super) time_s: u32,
    pub(super) boardings: u8,
    /// The stop of the journey next to the request's point.
    pub(super) street_stop: u32,
    /// Whether a vehicle stops there at that time; otherwise the rider is on
    /// foot.
    pub(super) vehicle: bool,
}

/// One request against a timetable.
pub(super) struct Search<'a> {
    pub(super) timetable: &'a PatternTimetable,
    pub(super) modes: &'a TransitModeOptions,
    pub(super) walks: &'a WalkSet,
    allowed_routes: Vec<bool>,
    /// Service days with calls in the search window, and their starts.
    days: Vec<(u32, u32)>,
}

/// A trip of a pattern on a service day.
#[derive(Debug, Clone, Copy)]
struct Run {
    day: u32,
    trip: u32,
    /// Departure from the first call.
    start_s: u32,
    profile: u32,
}

impl<'a> Search<'a> {
    /// `from_s..=to_s` is every instant at which a ride of the search may
    /// call.
    pub(super) fn new(
        timetable: &'a PatternTimetable,
        modes: &'a TransitModeOptions,
        walks: &'a WalkSet,
        from_s: u32,
        to_s: u32,
    ) -> Self {
        let header = &timetable.header;
        Self {
            timetable,
            modes,
            walks,
            allowed_routes: (0..timetable.route_ids.len() as u32)
                .map(|route| modes.transit.contains(&timetable.route_mode(route)))
                .collect(),
            days: header
                .day_offsets_s
                .iter()
                .enumerate()
                .filter(|(_, start_s)| {
                    **start_s <= to_s && start_s.saturating_add(header.max_call_s) >= from_s
                })
                .map(|(day, start_s)| (day as u32, *start_s))
                .collect(),
        }
    }

    fn rideable(&self, pattern: &Pattern) -> bool {
        self.allowed_routes[pattern.route as usize]
            && self
                .days
                .iter()
                .any(|(day, _)| self.timetable.runs_on(pattern.days, *day))
    }

    /// The first run that leaves the call at or after `ready_s` and no later
    /// than `latest_s`, among the runs before `before`.
    fn first_run(
        &self,
        pattern: &Pattern,
        position: u32,
        ready_s: u32,
        latest_s: u32,
        before: Option<Run>,
    ) -> Option<Run> {
        let trips = self.timetable.trips(pattern);
        let departures = self.timetable.departures(pattern, position);
        for &(day, day_s) in &self.days {
            let mut end = trips.len();
            if let Some(before) = before {
                if day > before.day {
                    return None;
                }
                if day == before.day {
                    end = before.trip as usize;
                }
            }
            if !self.timetable.runs_on(pattern.days, day) {
                continue;
            }
            let ready_s = ready_s.saturating_sub(day_s);
            let first = trips[..end].partition_point(|trip| {
                trip.start_s
                    .saturating_add(departures[trip.profile as usize])
                    < ready_s
            });
            for (index, trip) in trips[..end].iter().enumerate().skip(first) {
                let start_s = day_s.saturating_add(trip.start_s);
                if start_s.saturating_add(departures[trip.profile as usize]) > latest_s {
                    // Every later trip and day leaves later still.
                    return None;
                }
                let set = self.timetable.pattern_trip_days[pattern.first_trip as usize + index];
                if self.timetable.runs_on(set, day) {
                    return Some(Run {
                        day,
                        trip: index as u32,
                        start_s,
                        profile: trip.profile,
                    });
                }
            }
        }
        None
    }

    /// The last run that reaches the call at or before `limit_s` and no
    /// earlier than `earliest_s`, among the runs after `after`.
    fn last_run(
        &self,
        pattern: &Pattern,
        position: u32,
        limit_s: u32,
        earliest_s: u32,
        after: Option<Run>,
    ) -> Option<Run> {
        let trips = self.timetable.trips(pattern);
        let arrivals = self.timetable.arrivals(pattern, position);
        for &(day, day_s) in self.days.iter().rev() {
            let mut start = 0;
            if let Some(after) = after {
                if day < after.day {
                    return None;
                }
                if day == after.day {
                    start = after.trip as usize + 1;
                }
            }
            let Some(limit_s) = limit_s.checked_sub(day_s) else {
                continue;
            };
            if !self.timetable.runs_on(pattern.days, day) {
                continue;
            }
            let end = start
                + trips[start..].partition_point(|trip| {
                    trip.start_s.saturating_add(arrivals[trip.profile as usize]) <= limit_s
                });
            for (index, trip) in trips[..end].iter().enumerate().skip(start).rev() {
                let start_s = day_s.saturating_add(trip.start_s);
                if start_s.saturating_add(arrivals[trip.profile as usize]) < earliest_s {
                    return None;
                }
                let set = self.timetable.pattern_trip_days[pattern.first_trip as usize + index];
                if self.timetable.runs_on(set, day) {
                    return Some(Run {
                        day,
                        trip: index as u32,
                        start_s,
                        profile: trip.profile,
                    });
                }
            }
        }
        None
    }

    /// Queues the patterns that call at the improved stops, each from its
    /// first such call, or up to its last one in an arrive-by search.
    fn queue_patterns(&self, scratch: &mut Scratch, call: u32, backward: bool) {
        for pattern in scratch.queue.drain(..) {
            scratch.queue_position[pattern as usize] = NONE;
        }
        for stop in scratch.ready.stops.iter().chain(&scratch.conditional_stops) {
            for &[pattern, entry] in self.timetable.stop_calls(*stop) {
                if entry & call == 0 {
                    continue;
                }
                let position = entry & STOP_MASK;
                let slot = &mut scratch.queue_position[pattern as usize];
                if *slot == NONE {
                    scratch.queue.push(pattern);
                    *slot = position;
                } else if backward {
                    *slot = (*slot).max(position);
                } else {
                    *slot = (*slot).min(position);
                }
            }
        }
    }

    // --- Depart after --------------------------------------------------------

    /// Earliest arrival for a rider who leaves at `departure_s` and boards no
    /// later than `search_end_s`. `access` and `egress` are stops with street
    /// times. Vehicle arrivals after `limit_s` are of no use. With `reached`,
    /// collects times at the stops; the best one of each stop is among them.
    pub(super) fn earliest_arrival(
        &self,
        scratch: &mut Scratch,
        access: &[(u32, u32)],
        egress: &[(u32, u32)],
        departure_s: u32,
        search_end_s: u32,
        limit_s: u32,
        mut reached: Option<&mut Vec<StopTime>>,
    ) -> Result<Option<Found>> {
        scratch.reset(self.timetable, UNREACHED);
        for &(stop, time_s) in egress {
            let label = Label { time_s, ride: NONE };
            scratch.finish.set(stop, label, UNREACHED);
        }
        for &(stop, time_s) in access {
            let time_s = departure_s.saturating_add(time_s);
            if time_s <= limit_s {
                let label = Label { time_s, ride: NONE };
                scratch.ready.set(stop, label, UNREACHED);
                scratch.best_ready.set(stop, label, UNREACHED);
                if let Some(reached) = reached.as_deref_mut() {
                    reached.push(StopTime {
                        stop,
                        time_s,
                        boardings: 0,
                        street_stop: stop,
                        vehicle: false,
                    });
                }
            }
        }
        // Latest vehicle arrival that can still improve the result, plus one.
        let mut bound_s = limit_s.saturating_add(1);
        let mut best = None::<(u32, u32)>;
        for round in 1..=u32::from(self.modes.max_transfers) + 1 {
            // Only a journey in this round can win a tie on egress.
            // Earlier rounds used fewer vehicles.
            let mut best_egress_s = 0;
            self.queue_patterns(scratch, PICKUP, false);
            if scratch.queue.is_empty() {
                break;
            }
            let queue = std::mem::take(&mut scratch.queue);
            for &index in &queue {
                let pattern = &self.timetable.patterns[index as usize];
                if !self.rideable(pattern) {
                    continue;
                }
                let mut run = None::<Run>;
                let mut board = 0;
                let mut link = NONE;
                let calls = self.timetable.calls(pattern);
                let first = scratch.queue_position[index as usize];
                for (position, &call) in (first..).zip(&calls[first as usize..]) {
                    let stop = call & STOP_MASK;
                    if let Some(aboard) = run {
                        let arrival_s = aboard.start_s.saturating_add(
                            self.timetable.arrivals(pattern, position)[aboard.profile as usize],
                        );
                        if arrival_s >= bound_s {
                            run = None;
                        } else if call & DROP_OFF != 0 {
                            let ruled = self.timetable.stop_flags[stop as usize] & RULE_ORIGIN != 0;
                            let better =
                                arrival_s < scratch.best_vehicle.labels[stop as usize].time_s;
                            if better || ruled {
                                let ride = scratch.rides.len() as u32;
                                scratch.rides.push(Ride {
                                    pattern: index,
                                    day: aboard.day,
                                    trip: aboard.trip,
                                    board,
                                    alight: position,
                                    link,
                                });
                                if ruled {
                                    scratch.rule_events.push(RuleEvent {
                                        stop,
                                        pattern: index,
                                        vehicle_s: arrival_s,
                                        ride,
                                    });
                                }
                                if better {
                                    let label = Label {
                                        time_s: arrival_s,
                                        ride,
                                    };
                                    scratch.best_vehicle.set(stop, label, UNREACHED);
                                    scratch.vehicle.set(stop, label, UNREACHED);
                                    let egress_s = scratch.finish.labels[stop as usize].time_s;
                                    let total_s = arrival_s.saturating_add(egress_s);
                                    if total_s != UNREACHED
                                        && best.is_none_or(|(best_s, _)| {
                                            (total_s, egress_s) < (best_s, best_egress_s)
                                        })
                                    {
                                        best = Some((total_s, ride));
                                        best_egress_s = egress_s;
                                        // A later stop may reach the destination with no walk.
                                        bound_s = bound_s.min(total_s + u32::from(egress_s > 0));
                                    }
                                }
                            }
                        }
                    }
                    if call & PICKUP != 0 {
                        let label = scratch.ready.labels[stop as usize];
                        let mut source = label.ride;
                        let mut ready_s = label.time_s.saturating_add(self.modes.board_slack_s);
                        if self.timetable.stop_flags[stop as usize] & RULE_DESTINATION != 0 {
                            self.conditional_boarding(
                                scratch,
                                round - 1,
                                stop,
                                index,
                                &mut ready_s,
                                &mut source,
                            )?;
                        }
                        if ready_s != UNREACHED {
                            let catches = run.is_none_or(|aboard| {
                                ready_s
                                    <= aboard.start_s.saturating_add(
                                        self.timetable.departures(pattern, position)
                                            [aboard.profile as usize],
                                    )
                            });
                            if catches
                                && let Some(earlier) =
                                    self.first_run(pattern, position, ready_s, search_end_s, run)
                            {
                                run = Some(earlier);
                                board = position;
                                link = source;
                            }
                        }
                    }
                    if run.is_some_and(|aboard| {
                        aboard.start_s.saturating_add(
                            self.timetable.departures(pattern, position)[aboard.profile as usize],
                        ) > search_end_s
                    }) {
                        run = None;
                    }
                }
            }
            scratch.queue = queue;
            self.walk_on(scratch, round, bound_s, reached.as_deref_mut())?;
        }
        Ok(best.map(|(time_s, ride)| {
            let mut rides = scratch.chain(ride);
            rides.reverse();
            Found { time_s, rides }
        }))
    }

    /// Ends a round: transfers from the stops that vehicles improved.
    fn walk_on(
        &self,
        scratch: &mut Scratch,
        round: u32,
        bound_s: u32,
        mut reached: Option<&mut Vec<StopTime>>,
    ) -> Result<()> {
        let slack_s = self.modes.transfer_slack_s;
        let improve = |next: &mut Marks, best: &mut Marks, stop: u32, label: Label| {
            // Vehicles must be boarded before the best arrival.
            if label.time_s < bound_s && label.time_s < best.labels[stop as usize].time_s {
                best.set(stop, label, UNREACHED);
                next.set(stop, label, UNREACHED);
            }
        };
        for &stop in &scratch.vehicle.stops {
            let label = scratch.vehicle.labels[stop as usize];
            let mut street_stop = NONE;
            if let Some(reached) = reached.as_deref_mut() {
                street_stop = self.first_stop(scratch, label.ride);
                reached.push(StopTime {
                    stop,
                    time_s: label.time_s,
                    boardings: round as u8,
                    street_stop,
                    vehicle: true,
                });
            }
            let ready_s = label.time_s.saturating_add(slack_s);
            let ruled = self.timetable.stop_flags[stop as usize] & RULE_ORIGIN != 0;
            // `None`: no transfer here, or one that depends on the trips.
            let ready_at = |to: u32, ready_s: u32| -> Option<u32> {
                if !ruled || self.timetable.stop_flags[to as usize] & RULE_DESTINATION == 0 {
                    return Some(ready_s);
                }
                match self.timetable.rules_between(stop, to) {
                    [] => Some(ready_s),
                    [rule] if rule.specificity() == 1 => (rule.forbidden == 0).then(|| {
                        ready_s.max(
                            label
                                .time_s
                                .saturating_add(rule.min_transfer_time_s)
                                .saturating_sub(self.modes.board_slack_s),
                        )
                    }),
                    _ => None,
                }
            };
            if let Some(time_s) = ready_at(stop, ready_s) {
                let label = Label { time_s, ..label };
                improve(
                    &mut scratch.next_ready,
                    &mut scratch.best_ready,
                    stop,
                    label,
                );
            }
            self.walks.leaving(stop, self.modes, |to, walk_s| {
                let ready_s = ready_s.saturating_add(walk_s);
                if let Some(reached) = reached.as_deref_mut() {
                    // Transfer rules restrict boarding, not being there.
                    reached.push(StopTime {
                        stop: to,
                        time_s: ready_s,
                        boardings: round as u8,
                        street_stop,
                        vehicle: false,
                    });
                }
                if let Some(time_s) = ready_at(to, ready_s) {
                    let label = Label { time_s, ..label };
                    improve(&mut scratch.next_ready, &mut scratch.best_ready, to, label);
                }
            });
        }
        let events = std::mem::take(&mut scratch.rule_events);
        for event in &events {
            let ready_s = event.vehicle_s.saturating_add(slack_s);
            let mut add = |to: u32, ready_s: u32| {
                if self.depends_on_trips(event.stop, to) {
                    add_conditional(
                        &mut scratch.conditionals,
                        &mut scratch.next_conditional_stops,
                        to,
                        Conditional {
                            round,
                            pattern: event.pattern,
                            stop: event.stop,
                            vehicle_s: event.vehicle_s,
                            ready_s,
                            ride: event.ride,
                        },
                        |new_s, known_s| new_s < known_s,
                    );
                }
            };
            add(event.stop, ready_s);
            self.walks.leaving(event.stop, self.modes, |to, walk_s| {
                add(to, ready_s.saturating_add(walk_s));
            });
        }
        scratch.next_round(events, UNREACHED);
        Ok(())
    }

    /// The stop where the journey of a ride first boards.
    fn first_stop(&self, scratch: &Scratch, mut ride: u32) -> u32 {
        loop {
            let record = scratch.rides[ride as usize];
            if record.link == NONE {
                let pattern = &self.timetable.patterns[record.pattern as usize];
                return self.timetable.calls(pattern)[record.board as usize] & STOP_MASK;
            }
            ride = record.link;
        }
    }

    /// Earliest boarding of `pattern` at `stop` after the rides whose
    /// transfer to it depends on the two trips.
    fn conditional_boarding(
        &self,
        scratch: &Scratch,
        round: u32,
        stop: u32,
        pattern: u32,
        ready_s: &mut u32,
        source: &mut u32,
    ) -> Result<()> {
        let Some(entries) = scratch.conditionals.get(&stop) else {
            return Ok(());
        };
        for entry in entries.iter().filter(|entry| entry.round == round) {
            let rules = self.timetable.rules_between(entry.stop, stop);
            let Some(minimum_s) = self.rule_minimum(rules, entry.pattern, pattern)? else {
                continue;
            };
            let time_s = entry
                .ready_s
                .saturating_add(self.modes.board_slack_s)
                .max(entry.vehicle_s.saturating_add(minimum_s));
            if time_s < *ready_s {
                *ready_s = time_s;
                *source = entry.ride;
            }
        }
        Ok(())
    }

    // --- Arrive by -------------------------------------------------------------

    /// Latest departure for a rider who arrives by `deadline_s` on vehicles
    /// that call no earlier than `search_start_s` before they are left.
    /// Vehicle departures before `floor_s` are of no use.
    pub(super) fn latest_departure(
        &self,
        scratch: &mut Scratch,
        access: &[(u32, u32)],
        egress: &[(u32, u32)],
        deadline_s: u32,
        search_start_s: u32,
        floor_s: u32,
        mut reached: Option<&mut Vec<StopTime>>,
    ) -> Result<Option<Found>> {
        // Labels count down; 0 is "not reached".
        scratch.reset(self.timetable, 0);
        for &(stop, time_s) in access {
            let label = Label { time_s, ride: NONE };
            scratch.finish.set(stop, label, UNREACHED);
        }
        for &(stop, time_s) in egress {
            let Some(time_s) = deadline_s.checked_sub(time_s).filter(|s| *s >= floor_s) else {
                continue;
            };
            let label = Label { time_s, ride: NONE };
            scratch.ready.set(stop, label, 0);
            scratch.best_ready.set(stop, label, 0);
            if let Some(reached) = reached.as_deref_mut() {
                reached.push(StopTime {
                    stop,
                    time_s,
                    boardings: 0,
                    street_stop: stop,
                    vehicle: false,
                });
            }
        }
        // A boarding before the best departure cannot improve it.
        let mut best = None::<(u32, u32)>;
        for round in 1..=u32::from(self.modes.max_transfers) + 1 {
            // As in the forward search, compare street legs within a round.
            let mut best_access_s = 0;
            self.queue_patterns(scratch, DROP_OFF, true);
            if scratch.queue.is_empty() {
                break;
            }
            let queue = std::mem::take(&mut scratch.queue);
            for &index in &queue {
                let pattern = &self.timetable.patterns[index as usize];
                if !self.rideable(pattern) {
                    continue;
                }
                let mut run = None::<Run>;
                let mut alight = 0;
                let mut link = NONE;
                let calls = self.timetable.calls(pattern);
                let last = scratch.queue_position[index as usize];
                for position in (0..=last).rev() {
                    let call = calls[position as usize];
                    let stop = call & STOP_MASK;
                    if let Some(aboard) = run {
                        let departure_s = aboard.start_s.saturating_add(
                            self.timetable.departures(pattern, position)[aboard.profile as usize],
                        );
                        if departure_s < floor_s
                            || best.is_some_and(|(best_s, _)| departure_s < best_s)
                        {
                            run = None;
                        } else if call & PICKUP != 0
                            && let Some(on_foot_s) =
                                departure_s.checked_sub(self.modes.board_slack_s)
                        {
                            let ruled =
                                self.timetable.stop_flags[stop as usize] & RULE_DESTINATION != 0;
                            let known = scratch.best_vehicle.labels[stop as usize];
                            let better = on_foot_s > known.time_s;
                            if better || ruled {
                                let ride = scratch.rides.len() as u32;
                                scratch.rides.push(Ride {
                                    pattern: index,
                                    day: aboard.day,
                                    trip: aboard.trip,
                                    board: position,
                                    alight,
                                    link,
                                });
                                if ruled {
                                    scratch.rule_events.push(RuleEvent {
                                        stop,
                                        pattern: index,
                                        vehicle_s: departure_s,
                                        ride,
                                    });
                                }
                                if better {
                                    let label = Label {
                                        time_s: on_foot_s,
                                        ride,
                                    };
                                    scratch.best_vehicle.set(stop, label, 0);
                                    scratch.vehicle.set(stop, label, 0);
                                    let access_s = scratch.finish.labels[stop as usize].time_s;
                                    if access_s != UNREACHED
                                        && let Some(leave_s) = on_foot_s.checked_sub(access_s)
                                        && best.is_none_or(|(best_s, _)| {
                                            leave_s > best_s
                                                || (leave_s == best_s && access_s < best_access_s)
                                        })
                                    {
                                        best = Some((leave_s, ride));
                                        best_access_s = access_s;
                                    }
                                }
                            }
                        }
                    }
                    if call & DROP_OFF != 0 {
                        let label = scratch.ready.labels[stop as usize];
                        let mut source = label.ride;
                        let mut limit_s = label.time_s;
                        if self.timetable.stop_flags[stop as usize] & RULE_ORIGIN != 0 {
                            self.conditional_alighting(
                                scratch,
                                round - 1,
                                stop,
                                index,
                                &mut limit_s,
                                &mut source,
                            )?;
                        }
                        if limit_s != 0 {
                            let catches = run.is_none_or(|aboard| {
                                limit_s
                                    >= aboard.start_s.saturating_add(
                                        self.timetable.arrivals(pattern, position)
                                            [aboard.profile as usize],
                                    )
                            });
                            if catches
                                && let Some(later) =
                                    self.last_run(pattern, position, limit_s, search_start_s, run)
                            {
                                run = Some(later);
                                alight = position;
                                link = source;
                            }
                        }
                    }
                    if run.is_some_and(|aboard| {
                        aboard.start_s.saturating_add(
                            self.timetable.arrivals(pattern, position)[aboard.profile as usize],
                        ) < search_start_s
                    }) {
                        run = None;
                    }
                }
            }
            scratch.queue = queue;
            self.walk_back(
                scratch,
                round,
                best.map_or(floor_s, |(best_s, _)| best_s.max(floor_s)),
                reached.as_deref_mut(),
            )?;
        }
        Ok(best.map(|(time_s, ride)| Found {
            time_s,
            rides: scratch.chain(ride),
        }))
    }

    /// Ends an arrive-by round: transfers to the stops where vehicles were
    /// boarded.
    fn walk_back(
        &self,
        scratch: &mut Scratch,
        round: u32,
        floor_s: u32,
        mut reached: Option<&mut Vec<StopTime>>,
    ) -> Result<()> {
        let slack_s = self.modes.transfer_slack_s;
        let board_slack_s = self.modes.board_slack_s;
        let improve = |next: &mut Marks, best: &mut Marks, stop: u32, label: Label| {
            if label.time_s >= floor_s && label.time_s > best.labels[stop as usize].time_s {
                best.set(stop, label, 0);
                next.set(stop, label, 0);
            }
        };
        for &stop in &scratch.vehicle.stops {
            let label = scratch.vehicle.labels[stop as usize];
            let mut street_stop = NONE;
            if let Some(reached) = reached.as_deref_mut() {
                street_stop = self.last_stop(scratch, label.ride);
                reached.push(StopTime {
                    stop,
                    time_s: label.time_s,
                    boardings: round as u8,
                    street_stop,
                    vehicle: true,
                });
            }
            let ruled = self.timetable.stop_flags[stop as usize] & RULE_DESTINATION != 0;
            let limit_at = |from: u32, limit_s: u32| -> Option<u32> {
                if !ruled || self.timetable.stop_flags[from as usize] & RULE_ORIGIN == 0 {
                    return Some(limit_s);
                }
                match self.timetable.rules_between(from, stop) {
                    [] => Some(limit_s),
                    [rule] if rule.specificity() == 1 => (rule.forbidden == 0)
                        .then(|| {
                            (label.time_s + board_slack_s).checked_sub(rule.min_transfer_time_s)
                        })
                        .flatten()
                        .map(|rule_s| limit_s.min(rule_s)),
                    _ => None,
                }
            };
            let Some(ready_s) = label.time_s.checked_sub(slack_s) else {
                continue;
            };
            if let Some(time_s) = limit_at(stop, ready_s) {
                let label = Label { time_s, ..label };
                improve(
                    &mut scratch.next_ready,
                    &mut scratch.best_ready,
                    stop,
                    label,
                );
            }
            self.walks.reaching(stop, self.modes, |from, walk_s| {
                let Some(limit_s) = ready_s.checked_sub(walk_s) else {
                    return;
                };
                if let Some(reached) = reached.as_deref_mut() {
                    reached.push(StopTime {
                        stop: from,
                        time_s: limit_s,
                        boardings: round as u8,
                        street_stop,
                        vehicle: false,
                    });
                }
                if let Some(time_s) = limit_at(from, limit_s) {
                    let label = Label { time_s, ..label };
                    improve(
                        &mut scratch.next_ready,
                        &mut scratch.best_ready,
                        from,
                        label,
                    );
                }
            });
        }
        let events = std::mem::take(&mut scratch.rule_events);
        for event in &events {
            let Some(ready_s) = event
                .vehicle_s
                .checked_sub(board_slack_s)
                .and_then(|time_s| time_s.checked_sub(slack_s))
            else {
                continue;
            };
            let mut add = |from: u32, ready_s: u32| {
                if self.depends_on_trips(from, event.stop) {
                    add_conditional(
                        &mut scratch.conditionals,
                        &mut scratch.next_conditional_stops,
                        from,
                        Conditional {
                            round,
                            pattern: event.pattern,
                            stop: event.stop,
                            vehicle_s: event.vehicle_s,
                            ready_s,
                            ride: event.ride,
                        },
                        |new_s, known_s| new_s > known_s,
                    );
                }
            };
            add(event.stop, ready_s);
            self.walks.reaching(event.stop, self.modes, |from, walk_s| {
                if let Some(ready_s) = ready_s.checked_sub(walk_s) {
                    add(from, ready_s);
                }
            });
        }
        scratch.next_round(events, 0);
        Ok(())
    }

    /// The stop where the journey of an arrive-by ride alights last.
    fn last_stop(&self, scratch: &Scratch, mut ride: u32) -> u32 {
        loop {
            let record = scratch.rides[ride as usize];
            if record.link == NONE {
                let pattern = &self.timetable.patterns[record.pattern as usize];
                return self.timetable.calls(pattern)[record.alight as usize] & STOP_MASK;
            }
            ride = record.link;
        }
    }

    /// Latest alighting from `pattern` at `stop` before the rides whose
    /// transfer from it depends on the two trips.
    fn conditional_alighting(
        &self,
        scratch: &Scratch,
        round: u32,
        stop: u32,
        pattern: u32,
        limit_s: &mut u32,
        source: &mut u32,
    ) -> Result<()> {
        let Some(entries) = scratch.conditionals.get(&stop) else {
            return Ok(());
        };
        for entry in entries.iter().filter(|entry| entry.round == round) {
            let rules = self.timetable.rules_between(stop, entry.stop);
            let Some(minimum_s) = self.rule_minimum(rules, pattern, entry.pattern)? else {
                continue;
            };
            let Some(rule_s) = entry.vehicle_s.checked_sub(minimum_s) else {
                continue;
            };
            let time_s = entry.ready_s.min(rule_s);
            if time_s > *limit_s {
                *limit_s = time_s;
                *source = entry.ride;
            }
        }
        Ok(())
    }

    // --- Transfer rules ----------------------------------------------------------

    /// Whether the rules between two stops select routes or trips.
    fn depends_on_trips(&self, from: u32, to: u32) -> bool {
        self.timetable.stop_flags[to as usize] & RULE_DESTINATION != 0
            && self
                .timetable
                .rules_between(from, to)
                .first()
                .is_some_and(|rule| rule.specificity() > 1)
    }

    /// The minimum time between the two vehicles of a transfer under the most
    /// specific rule that applies; `None` when it forbids the transfer.
    fn rule_minimum(&self, rules: &[StoredRule], from: u32, to: u32) -> Result<Option<u32>> {
        let from = &self.timetable.patterns[from as usize];
        let to = &self.timetable.patterns[to as usize];
        let mut selected = None::<&StoredRule>;
        for rule in rules {
            if selected.is_some_and(|selected| selected.specificity() > rule.specificity()) {
                break;
            }
            let matches = |trip: u32, route: u32, pattern: &Pattern| {
                if trip != NONE {
                    trip == pattern.rule_trip
                } else {
                    route == NONE || route == pattern.route
                }
            };
            if matches(rule.from_trip, rule.from_route, from)
                && matches(rule.to_trip, rule.to_route, to)
            {
                if selected.is_some() {
                    let trip = |pattern: &Pattern| {
                        self.timetable
                            .trip_ids
                            .get(self.timetable.pattern_trip_gtfs[pattern.first_trip as usize])
                    };
                    bail!(
                        "equally specific GTFS transfer rules apply to trip pair {} -> {}",
                        trip(from),
                        trip(to)
                    );
                }
                selected = Some(rule);
            }
        }
        Ok(match selected {
            None => Some(0),
            Some(rule) if rule.forbidden != 0 => None,
            Some(rule) => Some(rule.min_transfer_time_s),
        })
    }
}

impl Scratch {
    fn next_round(&mut self, mut events: Vec<RuleEvent>, unset: u32) {
        events.clear();
        self.rule_events = events;
        self.vehicle.clear(unset);
        self.ready.clear(unset);
        std::mem::swap(&mut self.ready, &mut self.next_ready);
        self.conditional_stops.clear();
        std::mem::swap(
            &mut self.conditional_stops,
            &mut self.next_conditional_stops,
        );
    }
}

/// Adds an entry unless the same pattern already came by at least as good.
fn add_conditional(
    conditionals: &mut HashMap<u32, Vec<Conditional>>,
    stops: &mut Vec<u32>,
    stop: u32,
    entry: Conditional,
    better: impl Fn(u32, u32) -> bool,
) {
    let entries = conditionals.entry(stop).or_default();
    for known in entries.iter_mut() {
        if known.pattern == entry.pattern && known.stop == entry.stop {
            if !better(entry.vehicle_s, known.vehicle_s) {
                return;
            }
            if known.round == entry.round {
                *known = entry;
                return;
            }
        }
    }
    entries.push(entry);
    stops.push(stop);
}

impl PatternTimetable {
    /// Restrictive rules between two stops, most specific first.
    fn rules_between(&self, from: u32, to: u32) -> &[StoredRule] {
        let key = |rule: &StoredRule| (rule.from_stop, rule.to_stop);
        let start = self.rules.partition_point(|rule| key(rule) < (from, to));
        let length = self.rules[start..].partition_point(|rule| key(rule) == (from, to));
        &self.rules[start..start + length]
    }
}

impl StoredRule {
    /// Precedence of the GTFS reference: trips before routes before stops.
    pub(super) fn specificity(&self) -> u8 {
        let side = |trip: u32, route: u32| {
            if trip != NONE {
                2
            } else {
                u8::from(route != NONE)
            }
        };
        match (
            side(self.from_trip, self.from_route),
            side(self.to_trip, self.to_route),
        ) {
            (2, 2) => 6,
            (2, 1) | (1, 2) => 5,
            (2, 0) | (0, 2) => 4,
            (1, 1) => 3,
            (1, 0) | (0, 1) => 2,
            _ => 1,
        }
    }

    pub(super) fn selectors(&self) -> [u32; 4] {
        [self.from_route, self.to_route, self.from_trip, self.to_trip]
    }
}
