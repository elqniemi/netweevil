//! Makes an edit from two versions of a feed: what the second one has that the
//! first one has not, and the other way round.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::{Result, ensure};
use netweevil_transit::PreparedTransitRouter;
use serde::{Deserialize, Serialize};

use crate::days::{Dates, clock};
use crate::document::{
    ChangeAction, EditChange, EditLine, EditStop, LineService, LineStop, MoveStop, RemoveTrips,
    SetRoute, TransitEdit, TripSelection,
};
use crate::index::{BaseSlot, FeedIndex};
use crate::running::distance_m;
use crate::work::FeedWork;

/// A stop with the same id at this distance has moved.
const MOVED_M: f64 = 25.0;
/// A stop with another id is the same one when it has the name and is as near
/// as this.
const SAME_M: f64 = 30.0;
/// Most changes of an edit made this way. Two feeds that differ by more are
/// better used as two feeds.
const MAX_CHANGES: usize = 20_000;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CompareOptions {
    /// Compare only these routes. Empty: all.
    pub route_ids: Vec<String>,
    /// Routes that the second feed does not have stay. For a second feed with
    /// the changed lines only.
    pub keep_missing_routes: bool,
    /// Leave the geometry of changed trips out, for a smaller document.
    pub without_paths: bool,
}

/// What two feeds have in common and what not.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CompareSummary {
    /// Dates of both feeds. Other dates were not compared.
    pub first_date: Option<String>,
    pub last_date: Option<String>,
    pub same_runs: u64,
    pub added_runs: u64,
    pub removed_runs: u64,
    pub added_routes: u64,
    pub removed_routes: u64,
    pub changed_routes: u64,
    pub added_stops: u64,
    pub moved_stops: u64,
}

/// One call as both feeds can have it: the stop, its times after the first
/// departure, and whether it takes and leaves passengers.
type SameCall = (StopKey, i64, i64, bool, bool);

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum StopKey {
    Base(u32),
    New(u32),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct Pattern {
    calls: Vec<SameCall>,
    headsign: String,
    direction: u32,
}

/// A departure of the second feed that the first one does not have yet.
struct Open {
    trip: u32,
    slot: BaseSlot,
    dates: Dates,
}

/// Compares `changed` with `base` and gives the edit that turns one into the
/// other.
pub fn edit_from_feeds(
    base: &Arc<PreparedTransitRouter>,
    changed: &Arc<PreparedTransitRouter>,
    options: &CompareOptions,
) -> Result<(TransitEdit, CompareSummary)> {
    let (old, new) = (
        FeedWork::new(FeedIndex::new(base)?),
        FeedWork::new(FeedIndex::new(changed)?),
    );
    let (old_bundle, new_bundle) = (old.index.bundle(), new.index.bundle());
    // Dates of the second feed as dates of the first one.
    let to_old = new
        .index
        .dates
        .iter()
        .map(|date| old.index.date(*date))
        .collect::<Vec<_>>();
    let common = Dates::new(to_old.iter().flatten().copied().collect());
    ensure!(!common.is_empty(), "the two feeds have no date in common");
    let every_date = common.len() == old.index.dates.len();
    let mut summary = CompareSummary {
        first_date: common
            .iter()
            .next()
            .map(|date| old.index.dates[date as usize].to_string()),
        last_date: common
            .iter()
            .last()
            .map(|date| old.index.dates[date as usize].to_string()),
        ..CompareSummary::default()
    };
    let date_list = |dates: &Dates| -> Vec<String> {
        if every_date && *dates == common {
            return Vec::new();
        }
        dates
            .iter()
            .map(|date| old.index.dates[date as usize].to_string())
            .collect()
    };

    let mut stops = Vec::new();
    let mut moved = Vec::new();
    let stop_keys = new_bundle
        .stops
        .iter()
        .zip(0_u32..)
        .map(|(stop, number)| {
            let place = [stop.lon, stop.lat];
            if let Some(same) = old.index.stop(&stop.stop_id) {
                if distance_m(place, old.place(same)) > MOVED_M {
                    moved.push((same, number));
                }
                return StopKey::Base(same);
            }
            let like = old
                .index
                .stops_like(&stop.name, stop.lon, stop.lat)
                .into_iter();
            let near = like
                .map(|stop| (distance_m(place, old.place(stop)), stop))
                .filter(|(distance, _)| *distance <= SAME_M)
                .min_by(|a, b| a.0.total_cmp(&b.0));
            near.map_or(StopKey::New(number), |(_, stop)| StopKey::Base(stop))
        })
        .collect::<Vec<_>>();

    let compared = |route_id: &str| {
        options.route_ids.is_empty() || options.route_ids.iter().any(|id| id == route_id)
    };
    let mut matched = BTreeSet::new();
    let (mut removals, mut additions, mut renames) = (Vec::new(), Vec::new(), Vec::new());
    let mut new_stops = BTreeSet::new();
    for (route, number) in new_bundle.routes.iter().zip(0_u32..) {
        if !compared(&route.route_id) {
            continue;
        }
        let same = old.index.route(&route.route_id);
        let mut open = BTreeMap::<(Pattern, i64), Vec<Open>>::new();
        for &trip in new.index.trips_of(number) {
            for slot in new.index.slots(trip) {
                let dates = slot.runs.iter().filter_map(|run| to_old[run.0 as usize]);
                let dates = Dates::new(dates.collect());
                if dates.is_empty() {
                    continue;
                }
                let key = |stop: u32| stop_keys[stop as usize].clone();
                let pattern = pattern_of(&new, trip, &slot, key);
                let start_s = i64::from(slot.start_s);
                let same = open.entry((pattern, start_s)).or_default();
                same.push(Open { trip, slot, dates });
            }
        }
        if let Some(same) = same {
            matched.insert(same);
            let record = &old_bundle.routes[same as usize];
            let names = [
                (&record.short_name, &route.short_name),
                (&record.long_name, &route.long_name),
            ];
            if record.mode != route.mode || names.iter().any(|(old, new)| old != new) {
                let other = |(old, new): (&String, &String)| (old != new).then(|| new.clone());
                renames.push(ChangeAction::SetRoute(SetRoute {
                    select: TripSelection::of_route(&route.route_id),
                    mode: (record.mode != route.mode).then_some(route.mode),
                    short_name: other(names[0]),
                    long_name: other(names[1]),
                }));
            }
            let mut gone = BTreeMap::<Dates, Vec<String>>::new();
            let (removed_before, open_before) = (summary.removed_runs, open.len());
            for &trip in old.index.trips_of(same) {
                let slots = old.index.slots(trip);
                let many = slots.len() > 1;
                for slot in slots {
                    let all = Dates::new(slot.runs.iter().map(|run| run.0).collect());
                    let mut left = all.and(&common);
                    if left.is_empty() {
                        continue;
                    }
                    let key = (
                        pattern_of(&old, trip, &slot, StopKey::Base),
                        i64::from(slot.start_s),
                    );
                    for other in open.get_mut(&key).into_iter().flatten() {
                        let both = left.and(&other.dates);
                        summary.same_runs += both.len() as u64;
                        left = left.minus(&both);
                        other.dates = other.dates.minus(&both);
                    }
                    if left.is_empty() {
                        continue;
                    }
                    summary.removed_runs += left.len() as u64;
                    let trip_id = old_bundle.trips[trip as usize].trip_id.clone();
                    if many {
                        // One start of a trip with a headway.
                        removals.push(ChangeAction::RemoveTrips(RemoveTrips {
                            select: TripSelection {
                                trip_ids: vec![trip_id],
                                dates: date_list(&left),
                                from_time: Some(clock(slot.start_s)),
                                to_time: Some(clock(slot.start_s + 1)),
                                ..TripSelection::default()
                            },
                        }));
                    } else {
                        gone.entry(left).or_default().push(trip_id);
                    }
                }
            }
            for (dates, trip_ids) in gone {
                removals.push(ChangeAction::RemoveTrips(RemoveTrips {
                    select: TripSelection {
                        trip_ids,
                        dates: date_list(&dates),
                        ..TripSelection::default()
                    },
                }));
            }
            open.retain(|_, trips| trips.iter().any(|trip| !trip.dates.is_empty()));
            summary.changed_routes += u64::from(
                summary.removed_runs > removed_before || !open.is_empty() && open_before > 0,
            );
        } else if open.is_empty() {
            continue;
        } else {
            summary.added_routes += 1;
        }

        // One line for each stop sequence with its times.
        let mut by_pattern = BTreeMap::<Pattern, Vec<(i64, Open)>>::new();
        for ((pattern, start_s), trips) in open {
            let left = trips.into_iter().filter(|trip| !trip.dates.is_empty());
            let same = by_pattern.entry(pattern).or_default();
            same.extend(left.map(|trip| (start_s, trip)));
        }
        for (index, (pattern, trips)) in by_pattern.into_iter().enumerate() {
            let Some((_, first)) = trips.first() else {
                continue;
            };
            let sample = new.base_trip(first.trip, &first.slot, Dates::default());
            let ways = new.ways(&sample);
            let mut line_stops = Vec::with_capacity(pattern.calls.len());
            for (position, (stop, arrival_s, departure_s, pickup, drop_off)) in
                pattern.calls.iter().enumerate()
            {
                let before_s = position
                    .checked_sub(1)
                    .map(|before| pattern.calls[before].2);
                let last = position + 1 == pattern.calls.len();
                let inner = position > 0 && !last;
                let way = position.checked_sub(1).and_then(|leg| ways[leg].as_ref());
                line_stops.push(LineStop {
                    stop_id: Some(match stop {
                        StopKey::Base(stop) => old.stop(*stop).stop_id.clone(),
                        StopKey::New(stop) => {
                            new_stops.insert(*stop);
                            new.stop(*stop).stop_id.clone()
                        }
                    }),
                    travel_s: before_s.map(|before_s| (arrival_s - before_s).max(0) as u32),
                    dwell_s: inner.then(|| (departure_s - arrival_s).max(0) as u32),
                    path: way
                        .filter(|_| !options.without_paths)
                        .map(|way| way.to_vec()),
                    no_pickup: !pickup && !last,
                    no_drop_off: !drop_off && position > 0,
                    ..LineStop::default()
                });
            }
            let mut services = BTreeMap::<Dates, Vec<String>>::new();
            for (start_s, trip) in trips {
                summary.added_runs += trip.dates.len() as u64;
                let departures = services.entry(trip.dates).or_default();
                departures.push(clock(start_s.max(0) as u32));
            }
            let is_first = same.is_none() && index == 0;
            additions.push(ChangeAction::AddLine(Box::new(EditLine {
                line_id: if is_first {
                    route.route_id.clone()
                } else {
                    format!("{}-edit-{}", route.route_id, index + 1)
                },
                route_id: (!is_first).then(|| route.route_id.clone()),
                short_name: route.short_name.clone(),
                long_name: route.long_name.clone(),
                mode: route.mode,
                headsign: Some(pattern.headsign),
                stops: line_stops,
                bidirectional: false,
                direction: pattern.direction,
                services: services
                    .into_iter()
                    .map(|(dates, departures)| LineService {
                        dates: date_list(&dates),
                        departures,
                        ..LineService::default()
                    })
                    .collect(),
                ..EditLine::default()
            })));
        }
    }
    if !options.keep_missing_routes {
        let mut gone = Vec::new();
        for (route, number) in old_bundle.routes.iter().zip(0_u32..) {
            if matched.contains(&number) || !compared(&route.route_id) {
                continue;
            }
            let runs = old
                .index
                .trips_of(number)
                .iter()
                .flat_map(|trip| old.index.slots(*trip));
            let runs = runs
                .flat_map(|slot| slot.runs)
                .filter(|run| common.contains(run.0))
                .count();
            if runs > 0 {
                summary.removed_routes += 1;
                summary.removed_runs += runs as u64;
                gone.push(route.route_id.clone());
            }
        }
        if !gone.is_empty() {
            let select = TripSelection {
                route_ids: gone,
                dates: date_list(&common),
                ..TripSelection::default()
            };
            removals.push(if every_date {
                ChangeAction::RemoveRoutes(RemoveTrips { select })
            } else {
                ChangeAction::RemoveTrips(RemoveTrips { select })
            });
        }
    }
    for stop in new_stops {
        let record = new.stop(stop);
        summary.added_stops += 1;
        stops.push(EditStop {
            stop_id: record.stop_id.clone(),
            name: record.name.clone(),
            lon: record.lon,
            lat: record.lat,
            binding: None,
            fare_like_stop_id: None,
        });
    }
    // Stops move last, so that new trips of this edit go to the new place too.
    let moves = moved.into_iter().map(|(old_stop, new_stop)| {
        summary.moved_stops += 1;
        let record = new.stop(new_stop);
        ChangeAction::MoveStop(MoveStop {
            stop_id: old.stop(old_stop).stop_id.clone(),
            lon: Some(record.lon),
            lat: Some(record.lat),
            name: Some(record.name.clone()),
            ..MoveStop::default()
        })
    });
    let moves = moves.collect::<Vec<_>>();
    let parts = [renames, removals, additions, moves];
    let changes = parts
        .into_iter()
        .flatten()
        .map(EditChange::from)
        .collect::<Vec<_>>();
    ensure!(
        changes.len() <= MAX_CHANGES,
        "the feeds differ in {} places, more than the {MAX_CHANGES} of an edit; compare fewer routes",
        changes.len()
    );
    let mut edit = TransitEdit {
        schema_version: crate::TRANSIT_EDIT_SCHEMA_VERSION,
        label: format!("{} from {}", old_bundle.feed_id, new_bundle.feed_id),
        stops,
        changes,
        ..TransitEdit::default()
    };
    edit.record_base(std::slice::from_ref(base))?;
    edit.validate()?;
    Ok((edit, summary))
}

fn pattern_of(
    work: &FeedWork,
    trip: u32,
    slot: &BaseSlot,
    key: impl Fn(u32) -> StopKey,
) -> Pattern {
    let calls = work.index.calls(trip, slot);
    let start_s = calls.first().map_or(0, |call| call.departure_s);
    let last = calls.len().saturating_sub(1);
    let calls = calls.iter().enumerate().map(|(position, call)| {
        let arrival_s = if position == 0 {
            0
        } else {
            call.arrival_s - start_s
        };
        let departure_s = if position == last {
            arrival_s
        } else {
            call.departure_s - start_s
        };
        (
            key(call.stop),
            arrival_s,
            departure_s,
            call.pickup || position == last,
            call.drop_off || position == 0,
        )
    });
    Pattern {
        calls: calls.collect(),
        headsign: work.index.bundle().trips[trip as usize].headsign.clone(),
        direction: work.index.direction(trip).unwrap_or(0),
    }
}
