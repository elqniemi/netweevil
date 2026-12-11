//! Groups trips into patterns and lays out the timetable arrays.

use std::collections::HashMap;

use anyhow::{Context, Result, ensure};
use netweevil_core::Column;
use rayon::prelude::*;

use super::intern::{Interner, NONE};
use super::{DROP_OFF, PICKUP, Pattern, PatternTimetable, PatternTrip, STOP_MASK};

/// Groups per parallel batch; bounds the memory of grouped trips that are not
/// written to the flat arrays yet.
const GROUP_BATCH: usize = 2048;

/// Trips with the same route, calls and transfer-rule class, in import order.
struct Group {
    route: u32,
    rule_trip: u32,
    calls: u32,
    trips: Vec<GroupTrip>,
}

#[derive(Clone, Copy)]
struct GroupTrip {
    start_s: u32,
    profile: u32,
    days: u32,
    gtfs_trip: u32,
}

/// Collects trips and turns them into patterns.
#[derive(Default)]
pub(super) struct PatternBuilder {
    /// Distinct call sequences: stop index and flags per call.
    calls: Interner<u32>,
    /// Distinct profiles: arrival and departure per call after the start.
    profiles: Interner<u32>,
    groups: Vec<Group>,
    group_by_key: HashMap<(u32, u32, u32), u32>,
    max_call_s: u32,
    pub(super) connection_count: u64,
}

/// One scheduled call of a trip, in seconds of the service day.
#[derive(Debug, Clone, Copy)]
pub(super) struct Call {
    pub(super) stop: u32,
    pub(super) pickup: bool,
    pub(super) drop_off: bool,
    pub(super) arrival_s: u32,
    pub(super) departure_s: u32,
}

impl PatternBuilder {
    /// Adds one vehicle run of a GTFS trip, at `shift_s` after the times in
    /// `calls`. A vehicle that would arrive at a call after it departs there
    /// cannot be ridden through that call, so the run is cut there.
    pub(super) fn add(
        &mut self,
        route: u32,
        rule_trip: u32,
        gtfs_trip: u32,
        days: u32,
        calls: &[Call],
        starts: &[u32],
        scratch: &mut (Vec<u32>, Vec<u32>),
    ) -> Result<()> {
        let Some(first) = calls.first() else {
            return Ok(());
        };
        let anchor_s = first.departure_s;
        let mut from = 0;
        for at in 1..calls.len() {
            let last = at + 1 == calls.len();
            if !last && calls[at].arrival_s <= calls[at].departure_s {
                continue;
            }
            let run = &calls[from..=at];
            from = at;
            let (stops, profile) = &mut *scratch;
            stops.clear();
            profile.clear();
            // A run starts when it leaves its first call. Times before the
            // anchor (bad data) count as the anchor, as in the connection
            // import.
            let start_s = run[0].departure_s.saturating_sub(anchor_s);
            let after_start = |time_s: u32| time_s.saturating_sub(anchor_s).saturating_sub(start_s);
            for (position, call) in run.iter().enumerate() {
                let (head, tail) = (position == 0, position + 1 == run.len());
                let mut entry = call.stop;
                if call.pickup && !tail {
                    entry |= PICKUP;
                }
                if call.drop_off && !head {
                    entry |= DROP_OFF;
                }
                stops.push(entry);
                let arrival_s = after_start(call.arrival_s);
                let departure_s = after_start(call.departure_s);
                profile.push(if head { departure_s } else { arrival_s });
                profile.push(if tail { arrival_s } else { departure_s });
            }
            let duration_s = profile.last().copied().unwrap_or_default();
            let call_entry = self.calls.intern(stops)?.0;
            let profile = self.profiles.intern(profile)?.0;
            let key = (route, rule_trip, call_entry);
            let groups = &mut self.groups;
            let group = *self.group_by_key.entry(key).or_insert_with(|| {
                groups.push(Group {
                    route,
                    rule_trip,
                    calls: call_entry,
                    trips: Vec::new(),
                });
                groups.len() as u32 - 1
            });
            self.connection_count += (run.len() - 1) as u64 * starts.len() as u64;
            for start in starts {
                let start_s = start.saturating_add(start_s);
                self.max_call_s = self.max_call_s.max(start_s.saturating_add(duration_s));
                self.groups[group as usize].trips.push(GroupTrip {
                    start_s,
                    profile,
                    days,
                    gtfs_trip,
                });
            }
        }
        Ok(())
    }

    /// Splits every group into patterns whose trips never overtake each
    /// other, and writes the pattern arrays of `timetable`.
    pub(super) fn finish(
        self,
        timetable: &mut PatternTimetable,
        day_sets: &mut Interner<u64>,
    ) -> Result<()> {
        timetable.header.max_call_s = self.max_call_s;
        timetable.header.connection_count = self.connection_count;
        // Trips of one day never run into the trips of the next day of the
        // same pattern when they span less than the shortest day.
        let shortest_day_s = timetable
            .header
            .day_offsets_s
            .windows(2)
            .map(|pair| pair[1] - pair[0])
            .min()
            .unwrap_or(u32::MAX);

        let mut patterns = Vec::<Pattern>::new();
        let mut pattern_stops = Vec::<u32>::new();
        let mut profiles = Vec::<u32>::new();
        let mut trips = Vec::<PatternTrip>::new();
        let mut trip_days = Vec::<u32>::new();
        let mut trip_gtfs = Vec::<u32>::new();
        let mut union = vec![0_u64; timetable.header.day_words as usize];

        let mut groups = self.groups;
        // Neighbouring patterns of a route end up on neighbouring pages.
        groups.sort_by_key(|group| (group.route, group.calls, group.rule_trip));
        for batch in groups.chunks_mut(GROUP_BATCH) {
            let chains = batch
                .par_iter_mut()
                .map(|group| overtaking_free(group, &self.profiles, shortest_day_s))
                .collect::<Vec<_>>();
            for (group, chains) in batch.iter().zip(chains) {
                for chain in chains {
                    let calls = self.calls.get(group.calls);
                    let mut local = Vec::<u32>::new();
                    let mut local_by_profile = HashMap::<u32, u32>::new();
                    let first_trip = trips.len();
                    union.fill(0);
                    for trip in &chain {
                        let profile = *local_by_profile.entry(trip.profile).or_insert_with(|| {
                            local.push(trip.profile);
                            local.len() as u32 - 1
                        });
                        trips.push(PatternTrip {
                            start_s: trip.start_s,
                            profile,
                        });
                        trip_days.push(trip.days);
                        trip_gtfs.push(trip.gtfs_trip);
                        for (union, word) in union.iter_mut().zip(day_sets.get(trip.days)) {
                            *union |= word;
                        }
                    }
                    patterns.push(Pattern {
                        route: group.route,
                        rule_trip: group.rule_trip,
                        days: day_sets.intern(&union)?.0,
                        first_stop: u32::try_from(pattern_stops.len())
                            .context("the feed has too many pattern calls")?,
                        stop_count: calls.len() as u32,
                        first_trip: u32::try_from(first_trip)
                            .context("the feed has too many trips")?,
                        trip_count: chain.len() as u32,
                        profile_count: local.len() as u32,
                        first_profile: profiles.len() as u64,
                    });
                    pattern_stops.extend_from_slice(calls);
                    for column in 0..2 * calls.len() {
                        profiles.extend(
                            local
                                .iter()
                                .map(|profile| self.profiles.get(*profile)[column]),
                        );
                    }
                }
            }
            for group in batch {
                group.trips = Vec::new();
            }
        }
        ensure!(
            u32::try_from(trips.len()).is_ok() && u32::try_from(pattern_stops.len()).is_ok(),
            "the feed has too many trips or pattern calls"
        );

        let (offsets, calls) = calls_by_stop(timetable.stop_count(), &patterns, &pattern_stops);
        timetable.stop_pattern_offsets = offsets;
        timetable.stop_patterns = calls;
        timetable.patterns = patterns.into();
        timetable.pattern_stops = pattern_stops.into();
        timetable.profiles = profiles.into();
        timetable.pattern_trips = trips.into();
        timetable.pattern_trip_days = trip_days.into();
        timetable.pattern_trip_gtfs = trip_gtfs.into();
        Ok(())
    }
}

/// Partitions the trips of a group into chains in which each trip is at no
/// call earlier than the trip before it, and the last trip of a service day
/// is at every call before the first trip of the next day.
fn overtaking_free(
    group: &mut Group,
    profiles: &Interner<u32>,
    shortest_day_s: u32,
) -> Vec<Vec<GroupTrip>> {
    let mut trips = std::mem::take(&mut group.trips);
    let times = |trip: &GroupTrip| {
        let start_s = trip.start_s;
        profiles
            .get(trip.profile)
            .iter()
            .map(move |offset| start_s.saturating_add(*offset))
    };
    trips.sort_by(|left, right| {
        left.start_s
            .cmp(&right.start_s)
            .then_with(|| {
                if left.profile == right.profile {
                    std::cmp::Ordering::Equal
                } else {
                    times(left).cmp(times(right))
                }
            })
            .then_with(|| left.gtfs_trip.cmp(&right.gtfs_trip))
    });
    let follows = |last: &GroupTrip, trip: &GroupTrip| {
        last.profile == trip.profile
            || times(last)
                .zip(times(trip))
                .all(|(last_s, trip_s)| last_s <= trip_s)
    };
    let same_day = |first: &GroupTrip, trip: &GroupTrip| {
        times(first)
            .zip(times(trip))
            .all(|(first_s, trip_s)| trip_s.saturating_sub(first_s) <= shortest_day_s)
    };
    let mut chains = Vec::<Vec<GroupTrip>>::new();
    for trip in trips {
        let chain = chains.iter_mut().find(|chain| {
            chain.last().is_none_or(|last| follows(last, &trip)) && same_day(&chain[0], &trip)
        });
        match chain {
            Some(chain) => chain.push(trip),
            None => chains.push(vec![trip]),
        }
    }
    chains
}

/// The `[pattern, position and flags]` lists of the stops.
fn calls_by_stop(
    stop_count: usize,
    patterns: &[Pattern],
    pattern_stops: &[u32],
) -> (Column<u32>, Column<[u32; 2]>) {
    let mut offsets = vec![0_u32; stop_count + 1];
    for call in pattern_stops {
        offsets[(call & STOP_MASK) as usize + 1] += 1;
    }
    for stop in 0..stop_count {
        offsets[stop + 1] += offsets[stop];
    }
    let mut next = offsets.clone();
    let mut calls = vec![[NONE; 2]; pattern_stops.len()];
    for (index, pattern) in patterns.iter().enumerate() {
        let row = &pattern_stops[pattern.first_stop as usize..][..pattern.stop_count as usize];
        for (position, call) in row.iter().enumerate() {
            let slot = &mut next[(call & STOP_MASK) as usize];
            calls[*slot as usize] = [index as u32, position as u32 | (call & !STOP_MASK)];
            *slot += 1;
        }
    }
    (offsets.into(), calls.into())
}
