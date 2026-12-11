//! Changes of where trips go and how long they take.

use std::collections::BTreeSet;

use anyhow::Result;
use netweevil_transit::{TransitMode, TransitRoute};

use crate::apply::Applier;
use crate::document::{
    CloseStops, CutLine, EditStop, ExtendLine, InsertStops, JoinLines, KeepTime, LineStop,
    MoveStop, ReplaceStop, Reroute, Running, SetDwellTimes, SetRunningTimes, SkipStops, SplitLine,
};
use crate::index::Call;
use crate::report::Severity;
use crate::running::{Speed, Way, default_dwell_s, distance_m, joined, length_m};
use crate::work::{Course, FeedWork, Picked, WorkTrip};

/// A stop of a new part of a line, in the numbers of a feed.
#[derive(Debug, Clone)]
pub(crate) struct Leg {
    pub(crate) stop: u32,
    pub(crate) travel_s: Option<u32>,
    pub(crate) dwell_s: u32,
    /// The way from the stop before.
    pub(crate) way: Option<Way>,
    pub(crate) pickup: bool,
    pub(crate) drop_off: bool,
}

/// Position of the first call at one of the stops.
fn position(trip: &WorkTrip, stops: &BTreeSet<u32>) -> Option<usize> {
    trip.calls
        .iter()
        .position(|call| stops.contains(&call.stop))
}

/// Positions of calls at two places, as near to each other as the trip has
/// them.
fn positions(trip: &WorkTrip, a: &BTreeSet<u32>, b: &BTreeSet<u32>) -> Option<(usize, usize)> {
    let at = |stops: &BTreeSet<u32>| {
        let calls = trip.calls.iter().enumerate();
        calls
            .filter(|(_, call)| stops.contains(&call.stop))
            .map(|(index, _)| index)
            .collect::<Vec<_>>()
    };
    let (a, b) = (at(a), at(b));
    let pairs = a.iter().flat_map(|a| b.iter().map(move |b| (*a, *b)));
    pairs
        .filter(|(a, b)| a != b)
        .min_by_key(|(a, b)| a.abs_diff(*b))
}

/// The seconds for each metre of a part of a trip.
fn own_speed(work: &FeedWork, trip: &WorkTrip, ways: &[Option<Way>]) -> Speed {
    let (mut seconds, mut along_m, mut straight_m) = (0.0, 0.0, 0.0);
    let lengths = work.lengths(&trip.calls, ways);
    for (pair, length_m) in trip.calls.windows(2).zip(lengths) {
        seconds += (pair[1].arrival_s - pair[0].departure_s) as f64;
        along_m += length_m;
        straight_m += distance_m(work.place(pair[0].stop), work.place(pair[1].stop));
    }
    // A trip without length or time tells nothing: 30 km/h.
    let rate = |metres: f64| {
        if seconds > 0.0 && metres > 1.0 {
            seconds / metres
        } else {
            3.6 / 30.0
        }
    };
    Speed::Own {
        along: rate(along_m),
        straight: rate(straight_m),
    }
}

/// The speed that a trip has between two of its calls.
fn own_speed_between(
    work: &FeedWork,
    trip: &WorkTrip,
    ways: &[Option<Way>],
    part: (usize, usize),
) -> Speed {
    let (from, to) = part;
    let part = WorkTrip {
        calls: trip.calls[from..=to].to_vec(),
        ..trip.clone()
    };
    own_speed(work, &part, &ways[from..to])
}

/// New calls after `from`: each with the time that its leg takes.
pub(crate) fn run_legs(
    work: &FeedWork,
    from: u32,
    start_s: i64,
    legs: &[Leg],
    speed: Speed,
) -> (Vec<Call>, Vec<Option<Way>>) {
    let mut place = work.place(from);
    let mut time_s = start_s;
    let (mut calls, mut ways) = (Vec::new(), Vec::new());
    for leg in legs {
        let to = work.place(leg.stop);
        let travel_s = leg
            .travel_s
            .unwrap_or_else(|| speed.seconds(leg.way.as_ref(), place, to));
        let arrival_s = time_s + i64::from(travel_s);
        time_s = arrival_s + i64::from(leg.dwell_s);
        calls.push(Call {
            stop: leg.stop,
            arrival_s,
            departure_s: time_s,
            pickup: leg.pickup,
            drop_off: leg.drop_off,
        });
        ways.push(leg.way.clone());
        place = to;
    }
    (calls, ways)
}

fn reversed(way: &Option<Way>) -> Option<Way> {
    let way = way.as_ref()?;
    Some(way.iter().rev().copied().collect())
}

/// The same part of a line from its other end. `last` is the leg from the last
/// stop of `legs` to the end; the result has it as its first leg.
fn turned(legs: &[Leg], last: &Leg) -> (Vec<Leg>, Leg) {
    let mut turned = Vec::new();
    let mut onward = last;
    for leg in legs.iter().rev() {
        turned.push(Leg {
            travel_s: onward.travel_s,
            way: reversed(&onward.way),
            ..leg.clone()
        });
        onward = leg;
    }
    let end = Leg {
        travel_s: onward.travel_s,
        way: reversed(&onward.way),
        ..last.clone()
    };
    (turned, end)
}

/// Ends and starts of trips have no time at the stop.
fn trim_ends(trip: &mut WorkTrip) {
    if let Some(first) = trip.calls.first_mut() {
        first.arrival_s = first.departure_s;
        first.drop_off = false;
    }
    if let Some(last) = trip.calls.last_mut() {
        last.departure_s = last.arrival_s;
        last.pickup = false;
    }
}

impl Applier<'_> {
    /// The stops of a new part of a line in the numbers of a feed, with the
    /// ways between them. `before` is the place in front of the first one.
    pub(crate) fn legs(
        &mut self,
        feed: usize,
        stops: &[LineStop],
        before: Option<[f64; 2]>,
        running: &Running,
        mode: TransitMode,
        new_ids: &str,
        use_stops_within_m: Option<f64>,
    ) -> Option<Vec<Leg>> {
        let dwell_s = default_dwell_s(running, mode);
        let mut place = before;
        let mut legs = Vec::with_capacity(stops.len());
        let mut complete = true;
        for (index, stop) in stops.iter().enumerate() {
            let number = match (&stop.stop_id, stop.lon, stop.lat) {
                (Some(id), None, None) => {
                    let found = self.stop_in(feed, stop.feed_id.as_deref(), id);
                    if found.is_none() {
                        self.unknown_stop(id);
                    }
                    found
                }
                (id, Some(lon), Some(lat)) => {
                    let near = use_stops_within_m
                        .and_then(|within_m| self.stop_near(feed, [lon, lat], within_m, mode));
                    Some(near.unwrap_or_else(|| {
                        let stop_id = id.clone();
                        let stop_id = stop_id.unwrap_or_else(|| format!("{new_ids}_{}", index + 1));
                        // A stop that the line passes two times is one stop.
                        let known = self.feeds[feed].added_stop(&stop_id);
                        let known =
                            known.filter(|stop| self.feeds[feed].place(*stop) == [lon, lat]);
                        known.unwrap_or_else(|| {
                            let name = stop.name.clone().unwrap_or_else(|| stop_id.clone());
                            let stop = EditStop {
                                stop_id,
                                name,
                                lon,
                                lat,
                                binding: None,
                                fare_like_stop_id: None,
                            };
                            let edit_id = self.layer().edit.edit_id.clone();
                            self.new_stop(feed, stop, edit_id)
                        })
                    }))
                }
                _ => None,
            };
            let Some(number) = number else {
                complete = false;
                continue;
            };
            self.check_closed_stop(feed, number);
            let here = self.feeds[feed].place(number);
            let way = place
                .and_then(|from| self.way(stop.path.as_deref(), running, from, here, index + 1));
            place = Some(here);
            legs.push(Leg {
                stop: number,
                travel_s: stop.travel_s,
                dwell_s: stop.dwell_s.unwrap_or(dwell_s),
                way,
                pickup: !stop.no_pickup,
                drop_off: !stop.no_drop_off,
            });
        }
        complete.then_some(legs)
    }

    /// The way between two places: the given path, else one on the network
    /// that the line follows. `None` is a straight line.
    pub(crate) fn way(
        &mut self,
        path: Option<&[[f64; 2]]>,
        running: &Running,
        from: [f64; 2],
        to: [f64; 2],
        number: usize,
    ) -> Option<Way> {
        if let Some(path) = path {
            let way = joined(path, from, to);
            if way.is_none() {
                self.issue(
                    Severity::Warning,
                    "path_not_joined",
                    format!(
                        "the path to stop {number} does not join its two stops and was left out"
                    ),
                );
            }
            if way.is_some() {
                return way;
            }
        }
        let follow = running.follow.as_ref()?;
        let found = match self.finder {
            Some(finder) => finder.find(follow, from, to),
            None => Err(anyhow::anyhow!("no street dataset is loaded")),
        };
        match found {
            Ok(points) => {
                let way = joined(&points, from, to);
                if let Some(way) = &way {
                    self.keep_way(number, way);
                }
                way
            }
            Err(error) => {
                self.issue(
                    Severity::Warning,
                    "no_way_found",
                    format!("the way to stop {number} is a straight line: {error:#}"),
                );
                None
            }
        }
    }

    /// One change of the stops of trips needs the numbers of its new stops in
    /// every feed that has such trips.
    fn legs_by_feed(
        &mut self,
        selected: &[Vec<Picked>],
        stops: &[LineStop],
        before: Option<&str>,
        running: &Running,
        new_ids: &str,
    ) -> Vec<Option<Vec<Leg>>> {
        let before = before.and_then(|stop_id| self.stop_place(None, stop_id));
        (0..self.feeds.len())
            .map(|feed| {
                let pick = selected[feed].first()?;
                let work = &self.feeds[feed];
                let mode = work.route(work.look(pick).route).mode;
                self.legs(feed, stops, before, running, mode, new_ids, None)
            })
            .collect()
    }

    /// What new stops without an id are called: after the line or change.
    fn new_ids(&self) -> String {
        let edit = self.layer().edit.edit_id.as_str();
        let edit = if edit.is_empty() { "edit" } else { edit };
        match &self.change {
            Some(change) => format!("{edit}_{}", change.replace([' ', '(', ')'], "")),
            None => edit.to_owned(),
        }
    }

    pub(crate) fn insert_stops(&mut self, change: &InsertStops) -> Result<()> {
        let ends = [&change.after_stop_id, &change.before_stop_id].map(|id| {
            id.as_ref()
                .map(|id| self.stop_sets(std::slice::from_ref(id), change.exact_stops))
        });
        let [after, before] = ends;
        let selected = self.select(&change.select)?;
        let new_ids = self.new_ids();
        let legs = self.legs_by_feed(
            &selected,
            &change.stops,
            change.after_stop_id.as_deref(),
            &change.running,
            &new_ids,
        );
        let changed = self.transform(&change.select, |work, feed, trip| {
            let legs = legs[feed].as_ref()?;
            let after = after.as_ref().map(|sets| &sets[feed]);
            let before = before.as_ref().map(|sets| &sets[feed]);
            // The gap between two calls, and whether the trip runs the way
            // that the change is written.
            let gap = match (after, before) {
                (Some(after), Some(before)) => {
                    let (a, b) = positions(&trip, after, before)?;
                    (a.abs_diff(b) == 1).then_some((a.min(b), a < b))?
                }
                (Some(after), None) => (position(&trip, after)?, true),
                (None, Some(before)) => (position(&trip, before)?.checked_sub(1)?, true),
                (None, None) => return None,
            };
            let (from, forward) = gap;
            (from + 1 < trip.calls.len()).then_some(())?;
            let end = Leg {
                stop: trip.calls[from + 1].stop,
                travel_s: None,
                dwell_s: 0,
                way: None,
                pickup: true,
                drop_off: true,
            };
            Some(vec![put_between(
                work,
                trip,
                (from, from + 1),
                legs,
                end,
                forward,
                &change.running,
            )])
        })?;
        if changed == 0 {
            self.no_effect("no trip of the selection has the two stops one after the other");
        }
        Ok(())
    }

    pub(crate) fn reroute(&mut self, change: &Reroute) -> Result<()> {
        let from = self.stop_sets(
            std::slice::from_ref(&change.from_stop_id),
            change.exact_stops,
        );
        let to = self.stop_sets(std::slice::from_ref(&change.to_stop_id), change.exact_stops);
        let selected = self.select(&change.select)?;
        let new_ids = self.new_ids();
        let legs = self.legs_by_feed(
            &selected,
            &change.stops,
            Some(&change.from_stop_id),
            &change.running,
            &new_ids,
        );
        // The way from the last new stop, or from the start, to the end.
        let end = self.stop_place(None, &change.to_stop_id);
        let start = self.stop_place(None, &change.from_stop_id);
        let mut last_ways = Vec::new();
        for (feed, legs) in legs.iter().enumerate() {
            let last = legs.as_ref().map(|legs| {
                legs.last()
                    .map_or(start, |leg| Some(self.feeds[feed].place(leg.stop)))
            });
            let way = match (last.flatten(), end) {
                (Some(last), Some(end)) => self.way(
                    change.last_path.as_deref(),
                    &change.running,
                    last,
                    end,
                    change.stops.len() + 1,
                ),
                _ => None,
            };
            last_ways.push(way);
        }
        let changed = self.transform(&change.select, |work, feed, trip| {
            let legs = legs[feed].as_ref()?;
            let (a, b) = positions(&trip, &from[feed], &to[feed])?;
            let end = Leg {
                stop: trip.calls[b].stop,
                travel_s: change.last_travel_s,
                dwell_s: 0,
                way: last_ways[feed].clone(),
                pickup: true,
                drop_off: true,
            };
            let part = (a.min(b), a.max(b));
            Some(vec![put_between(
                work,
                trip,
                part,
                legs,
                end,
                a < b,
                &change.running,
            )])
        })?;
        if changed == 0 {
            self.no_effect("no trip of the selection stops at both ends of the new way");
        }
        Ok(())
    }

    pub(crate) fn extend_line(&mut self, change: &ExtendLine) -> Result<()> {
        let at = self.stop_sets(std::slice::from_ref(&change.at_stop_id), change.exact_stops);
        let selected = self.select(&change.select)?;
        let new_ids = self.new_ids();
        let legs = self.legs_by_feed(
            &selected,
            &change.stops,
            Some(&change.at_stop_id),
            &change.running,
            &new_ids,
        );
        let running = &change.running;
        let changed = self.transform(&change.select, |work, feed, mut trip| {
            let legs = legs[feed].as_ref()?;
            let ends_here = at[feed].contains(&trip.calls.last()?.stop);
            let starts_here = at[feed].contains(&trip.calls.first()?.stop);
            if !ends_here && !starts_here {
                return None;
            }
            let mode = work.route(trip.route).mode;
            let dwell_s = i64::from(default_dwell_s(running, mode));
            let mut ways = work.ways(&trip);
            let speed = Speed::or_own(running, own_speed(work, &trip, &ways));
            if ends_here {
                let last = trip.calls.last_mut()?;
                let old_name = work.stop(last.stop).name.clone();
                last.departure_s = last.arrival_s + dwell_s;
                last.pickup = true;
                let (stop, start_s) = (last.stop, last.departure_s);
                let (calls, new_ways) = run_legs(work, stop, start_s, legs, speed);
                let end = calls.last()?.stop;
                trip.calls.extend(calls);
                ways.extend(new_ways);
                if crate::apply::same_name(&trip.headsign, &old_name) {
                    trip.headsign.clone_from(&work.stop(end).name);
                }
            }
            if starts_here {
                let first = trip.calls[0];
                let end = Leg {
                    stop: first.stop,
                    travel_s: None,
                    dwell_s: 0,
                    way: None,
                    pickup: true,
                    drop_off: true,
                };
                // From the far end to the stop where the trip starts now.
                let (outer, rest) = legs.split_last()?;
                let (mut onward, last) = turned(rest, outer);
                onward.push(Leg {
                    stop: end.stop,
                    ..last
                });
                let (mut calls, new_ways) = run_legs(work, outer.stop, 0, &onward, speed);
                let here = calls.pop()?;
                let shift_s = first.departure_s - dwell_s - here.arrival_s;
                for call in &mut calls {
                    call.arrival_s += shift_s;
                    call.departure_s += shift_s;
                }
                trip.calls[0].arrival_s = first.departure_s - dwell_s;
                trip.calls[0].drop_off = true;
                let start = Call {
                    stop: outer.stop,
                    arrival_s: shift_s,
                    departure_s: shift_s,
                    pickup: true,
                    drop_off: false,
                };
                trip.calls.splice(0..0, [start].into_iter().chain(calls));
                ways.splice(0..0, new_ways);
            }
            trip.course = Course::Ways(ways);
            trim_ends(&mut trip);
            Some(vec![trip])
        })?;
        if changed == 0 {
            self.no_effect("no trip of the selection starts or ends at `at_stop_id`");
        }
        Ok(())
    }

    /// Takes calls out of trips. Returns the number of trips that changed.
    pub(crate) fn pass(
        &mut self,
        select: &crate::document::TripSelection,
        stops: &[BTreeSet<u32>],
        saves_s: u32,
        keep_times: bool,
    ) -> Result<usize> {
        self.transform(select, |work, feed, mut trip| {
            let stops = &stops[feed];
            position(&trip, stops)?;
            let shape = match &trip.course {
                Course::Base(shape) => Some(*shape),
                Course::Ways(_) => None,
            };
            let ways = match shape {
                Some(_) => vec![None; trip.calls.len() - 1],
                None => work.ways(&trip),
            };
            let mut kept = Vec::with_capacity(trip.calls.len());
            let mut kept_ways = Vec::<Option<Way>>::new();
            let mut saved_s = 0;
            let mut open = None::<(Option<Way>, [f64; 2])>;
            for (index, call) in trip.calls.iter().enumerate() {
                let here = work.place(call.stop);
                // The way since the last kept stop, through passed ones.
                let way = index.checked_sub(1).and_then(|leg| ways[leg].clone());
                let way = match open.take() {
                    Some((before, middle)) => {
                        let start = kept.last().map(|call: &Call| work.place(call.stop));
                        start.map(|start| concat(start, before, middle, way, here))
                    }
                    None => way,
                };
                if stops.contains(&call.stop) {
                    if !kept.is_empty() && !keep_times {
                        let dwell_s = call.departure_s - call.arrival_s;
                        saved_s += dwell_s + i64::from(saves_s);
                    }
                    open = Some((way, here));
                    continue;
                }
                if !kept.is_empty() {
                    kept_ways.push(way);
                }
                let mut call = *call;
                // Time cannot be saved below a running time of 0.
                let earliest_s = kept.last().map_or(i64::MIN, |last: &Call| last.departure_s);
                call.arrival_s = (call.arrival_s - saved_s).max(earliest_s);
                call.departure_s = (call.departure_s - saved_s).max(call.arrival_s);
                kept.push(call);
            }
            trip.calls = kept;
            if shape.is_none() {
                trip.course = Course::Ways(kept_ways);
            }
            trim_ends(&mut trip);
            Some(vec![trip])
        })
    }

    pub(crate) fn skip_stops(&mut self, change: &SkipStops) -> Result<()> {
        let stops = self.stop_sets(&change.stop_ids, change.exact_stops);
        let passed = self.pass(&change.select, &stops, change.saves_s, change.keep_times)?;
        if passed == 0 {
            self.no_effect("no trip of the selection calls at the stops");
        }
        Ok(())
    }

    pub(crate) fn close_stops(&mut self, change: &CloseStops) -> Result<()> {
        let stops = self.stop_sets(&change.stop_ids, change.exact_stops);
        // Only trips that call there: the whole timetable is not looked at.
        let select = crate::document::TripSelection {
            stop_ids: if change.select.stop_ids.is_empty() {
                change.stop_ids.clone()
            } else {
                change.select.stop_ids.clone()
            },
            ..change.select.clone()
        };
        let passed = self.pass(&select, &stops, 0, true)?;
        if passed == 0 {
            self.no_effect("no trip of the selection calls at the stops");
        }
        let every_trip = change.select == crate::document::TripSelection::default();
        for (feed, stops) in stops.into_iter().enumerate().filter(|_| every_trip) {
            let work = &mut self.feeds[feed];
            for stop in stops {
                work.closed_stops.entry(stop).or_insert(work.edit);
            }
        }
        Ok(())
    }

    pub(crate) fn move_stop(&mut self, change: &MoveStop) -> Result<()> {
        let mut known = false;
        for feed in 0..self.feeds.len() {
            let Some(&from) = self.stop_set(feed, &change.stop_id, true).first() else {
                continue;
            };
            known = true;
            let record = self.feeds[feed].stop(from).clone();
            let moved = match (change.lon, change.lat) {
                (Some(lon), Some(lat)) => [lon, lat],
                _ => [record.lon, record.lat],
            };
            let edit_id = self.layer().edit.edit_id.clone();
            let new_id = change.new_stop_id.clone();
            let stop = EditStop {
                stop_id: new_id.unwrap_or_else(|| format!("{}@{edit_id}", record.stop_id)),
                name: change.name.clone().unwrap_or_else(|| record.name.clone()),
                lon: moved[0],
                lat: moved[1],
                // A stop at another place is not on the same street.
                binding: record.binding.filter(|_| moved == [record.lon, record.lat]),
                fare_like_stop_id: (from < self.feeds[feed].index.bundle().stops.len() as u32)
                    .then(|| record.stop_id.clone()),
            };
            let to = self.new_stop(feed, stop, edit_id);
            self.moved.insert((feed, from), to);
            let select = crate::document::TripSelection {
                feed_ids: vec![self.feeds[feed].feed_id().to_owned()],
                stop_ids: if change.select.stop_ids.is_empty() {
                    vec![change.stop_id.clone()]
                } else {
                    change.select.stop_ids.clone()
                },
                ..change.select.clone()
            };
            self.swap_stop(&select, feed, from, to)?;
        }
        if !known {
            self.unknown_stop(&change.stop_id);
        }
        Ok(())
    }

    pub(crate) fn replace_stop(&mut self, change: &ReplaceStop) -> Result<()> {
        let mut known = false;
        for feed in 0..self.feeds.len() {
            let Some(&from) = self.stop_set(feed, &change.stop_id, true).first() else {
                continue;
            };
            known = true;
            let Some(to) = self.stop_in(feed, None, &change.with_stop_id) else {
                self.unknown_stop(&change.with_stop_id);
                return Ok(());
            };
            self.check_closed_stop(feed, to);
            let select = crate::document::TripSelection {
                feed_ids: vec![self.feeds[feed].feed_id().to_owned()],
                stop_ids: if change.select.stop_ids.is_empty() {
                    vec![change.stop_id.clone()]
                } else {
                    change.select.stop_ids.clone()
                },
                ..change.select.clone()
            };
            self.swap_stop(&select, feed, from, to)?;
        }
        if !known {
            self.unknown_stop(&change.stop_id);
        }
        Ok(())
    }

    fn swap_stop(
        &mut self,
        select: &crate::document::TripSelection,
        feed: usize,
        from: u32,
        to: u32,
    ) -> Result<()> {
        self.transform(select, |work, at, mut trip| {
            if at != feed || !trip.calls.iter().any(|call| call.stop == from) {
                return None;
            }
            let moved_m = distance_m(work.place(from), work.place(to));
            // The old shape still passes a stop that moved a few metres.
            if moved_m > 50.0 {
                let mut ways = work.ways(&trip);
                for (index, call) in trip.calls.iter().enumerate() {
                    if call.stop == from {
                        for leg in [index.checked_sub(1), Some(index)].into_iter().flatten() {
                            if let Some(way) = ways.get_mut(leg) {
                                *way = None;
                            }
                        }
                    }
                }
                trip.course = Course::Ways(ways);
            }
            for call in &mut trip.calls {
                if call.stop == from {
                    call.stop = to;
                }
            }
            Some(vec![trip])
        })?;
        Ok(())
    }

    pub(crate) fn cut_line(&mut self, change: &CutLine) -> Result<()> {
        let ends = [&change.from_stop_id, &change.to_stop_id].map(|id| {
            id.as_ref()
                .map(|id| self.stop_sets(std::slice::from_ref(id), change.exact_stops))
        });
        let [from, to] = ends;
        let changed = self.transform(&change.select, |work, feed, trip| {
            let from = from.as_ref().map(|sets| &sets[feed]);
            let to = to.as_ref().map(|sets| &sets[feed]);
            let (start, end) = match (from, to) {
                (Some(from), Some(to)) => {
                    let (a, b) = positions(&trip, from, to)?;
                    (a.min(b), a.max(b))
                }
                (Some(from), None) => (position(&trip, from)?, trip.calls.len() - 1),
                (None, Some(to)) => (0, position(&trip, to)?),
                (None, None) => return None,
            };
            if (start, end) == (0, trip.calls.len() - 1) {
                return None;
            }
            Some(vec![part_of(work, &trip, start, end)])
        })?;
        if changed == 0 {
            self.no_effect("no trip of the selection gets shorter");
        }
        Ok(())
    }

    pub(crate) fn split_line(&mut self, change: &SplitLine) -> Result<()> {
        let at = self.stop_sets(std::slice::from_ref(&change.at_stop_id), change.exact_stops);
        let toward = self.stop_sets(
            std::slice::from_ref(&change.toward_stop_id),
            change.exact_stops,
        );
        let selected = self.select(&change.select)?;
        let mut lines = vec![None; self.feeds.len()];
        for (feed, picked) in selected.iter().enumerate() {
            let Some(pick) = picked.first() else { continue };
            let work = &self.feeds[feed];
            let like = work.look(pick).route;
            let record = work.route(like).clone();
            let route = TransitRoute {
                route_id: change.line_id.clone(),
                short_name: change.short_name.clone().unwrap_or(record.short_name),
                long_name: change.long_name.clone().unwrap_or(record.long_name),
                mode: record.mode,
            };
            lines[feed] = Some(self.new_route(feed, route, Some(like)));
        }
        let changed = self.transform(&change.select, |work, feed, trip| {
            let (stop, far) = positions(&trip, &at[feed], &toward[feed])?;
            if stop == 0 || stop + 1 == trip.calls.len() {
                return None;
            }
            let mut first = part_of(work, &trip, 0, stop);
            let mut second = part_of(work, &trip, stop, trip.calls.len() - 1);
            let new = if far > stop { &mut second } else { &mut first };
            new.route = lines[feed]?;
            new.trip_id = format!("{}+{}", trip.trip_id, change.line_id);
            first
                .headsign
                .clone_from(&work.stop(trip.calls[stop].stop).name);
            Some(vec![first, second])
        })?;
        if changed == 0 {
            self.no_effect(
                "no trip of the selection goes through `at_stop_id` to `toward_stop_id`",
            );
        }
        Ok(())
    }

    pub(crate) fn join_lines(&mut self, change: &JoinLines) -> Result<()> {
        let at = change
            .at_stop_id
            .as_ref()
            .map(|id| self.stop_sets(std::slice::from_ref(id), change.exact_stops));
        let picked = self.select(&change.select)?;
        let with = self.select(&change.with)?;
        let mut joined_trips = 0;
        for (feed, (a, b)) in picked.into_iter().zip(with).enumerate() {
            let work = &self.feeds[feed];
            let index = &work.index;
            let base_stops = index.bundle().stops.len() as u32;
            let same_place = |from: u32, to: u32| {
                let near = from < base_stops && index.same_place(from).contains(&to);
                (from == to || !change.exact_stops && near)
                    && at.as_ref().is_none_or(|sets| sets[feed].contains(&from))
            };
            // Dates that are still free, by position in each list.
            let mut lists = [a, b].map(|list| {
                let trips = list.into_iter().map(|pick| {
                    let trip = work.look(&pick).into_owned();
                    let free = pick.dates.clone();
                    (pick, trip, free)
                });
                trips.collect::<Vec<_>>()
            });
            let mut made = Vec::new();
            // Trips of `with` that follow a trip of `select`, then the others.
            for (first, second) in [(0, 1), (1, 0)] {
                let mut order = (0..lists[first].len()).collect::<Vec<_>>();
                order.sort_by_key(|index| lists[first][*index].1.end_s());
                let mut later = (0..lists[second].len()).collect::<Vec<_>>();
                later.sort_by_key(|index| lists[second][*index].1.start_s());
                for before in order {
                    let end_s = lists[first][before].1.end_s();
                    let from =
                        later.partition_point(|index| lists[second][*index].1.start_s() < end_s);
                    for &after in &later[from..] {
                        let next = &lists[second][after].1;
                        if next.start_s() > end_s + i64::from(change.max_wait_s) {
                            break;
                        }
                        let trip = &lists[first][before].1;
                        let dates = lists[first][before].2.and(&lists[second][after].2);
                        let last = trip.calls.last().map_or(0, |call| call.stop);
                        if dates.is_empty() || !same_place(last, next.calls[0].stop) {
                            continue;
                        }
                        let mut whole = join(work, trip, next);
                        whole.route = lists[0].first().map_or(whole.route, |own| own.1.route);
                        whole.dates = dates.clone();
                        made.push(whole);
                        lists[first][before].2 = lists[first][before].2.minus(&dates);
                        lists[second][after].2 = lists[second][after].2.minus(&dates);
                    }
                }
            }
            joined_trips += made.len();
            let used = lists.into_iter().flatten().filter_map(|(pick, _, free)| {
                let used = pick.dates.minus(&free);
                (!used.is_empty()).then_some(Picked {
                    dates: used,
                    ..pick
                })
            });
            let used = used.collect::<Vec<_>>();
            let work = &mut self.feeds[feed];
            for pick in used {
                work.remove(&pick);
            }
            for trip in made {
                work.add(trip);
            }
        }
        if joined_trips == 0 {
            self.no_effect("no trip ends where and when a trip of the other line starts");
        }
        Ok(())
    }

    pub(crate) fn set_running_times(&mut self, change: &SetRunningTimes) -> Result<()> {
        let part = match (&change.from_stop_id, &change.to_stop_id) {
            (Some(from), Some(to)) => Some((
                self.stop_sets(std::slice::from_ref(from), false),
                self.stop_sets(std::slice::from_ref(to), false),
            )),
            _ => None,
        };
        let speed = match (change.average_speed_kph, change.speed_profile) {
            (Some(speed), _) => Some(Speed::Average(speed)),
            (None, Some(profile)) => Some(Speed::Profile(profile)),
            (None, None) => None,
        };
        let changed = self.transform(&change.select, |work, feed, mut trip| {
            let (from, to) = match &part {
                Some((from, to)) => {
                    let (a, b) = positions(&trip, &from[feed], &to[feed])?;
                    (a.min(b), a.max(b))
                }
                None => (0, trip.calls.len() - 1),
            };
            let legs = (from..to)
                .map(|leg| trip.calls[leg + 1].arrival_s - trip.calls[leg].departure_s)
                .collect::<Vec<_>>();
            let new = if let Some(speed) = speed {
                let ways = work.ways(&trip);
                (from..to)
                    .map(|leg| {
                        let ends = [leg, leg + 1].map(|at| work.place(trip.calls[at].stop));
                        i64::from(speed.seconds(ways[leg].as_ref(), ends[0], ends[1]))
                    })
                    .collect::<Vec<_>>()
            } else {
                let total = legs.iter().sum::<i64>();
                let target = match (change.factor, change.add_s) {
                    (Some(factor), _) => (total as f64 * factor).round() as i64,
                    (None, add_s) => total + i64::from(add_s.unwrap_or_default()),
                };
                spread(&legs, target.max(0))
            };
            let start_s = trip.start_s();
            let end_s = trip.end_s();
            let mut shift_s = 0;
            for (leg, (old, new)) in legs.iter().zip(&new).enumerate() {
                let at = from + leg + 1;
                shift_s += new - old;
                trip.calls[at].arrival_s += shift_s;
                trip.calls[at].departure_s += shift_s;
            }
            for call in &mut trip.calls[to + 1..] {
                call.arrival_s += shift_s;
                call.departure_s += shift_s;
            }
            debug_assert_eq!(trip.start_s(), start_s);
            if change.keep == KeepTime::Arrival {
                trip.shift(end_s - trip.end_s());
            }
            Some(vec![trip])
        })?;
        if changed == 0 && part.is_some() {
            self.no_effect("no trip of the selection stops at both ends of the part");
        }
        Ok(())
    }

    pub(crate) fn set_dwell_times(&mut self, change: &SetDwellTimes) -> Result<()> {
        let stops = (!change.stop_ids.is_empty()).then(|| self.stop_sets(&change.stop_ids, false));
        let changed = self.transform(&change.select, |_, feed, mut trip| {
            let last = trip.calls.len() - 1;
            let mut shift_s = 0;
            let mut changed = false;
            for (index, call) in trip.calls.iter_mut().enumerate() {
                let dwell_s = call.departure_s - call.arrival_s;
                call.arrival_s += shift_s;
                let here = stops
                    .as_ref()
                    .is_none_or(|sets| sets[feed].contains(&call.stop));
                if here && index > 0 && index < last {
                    let new = match (change.dwell_s, change.add_s, change.factor) {
                        (Some(dwell_s), _, _) => i64::from(dwell_s),
                        (_, Some(add_s), _) => dwell_s + i64::from(add_s),
                        (_, _, factor) => (dwell_s as f64 * factor.unwrap_or(1.0)).round() as i64,
                    };
                    changed |= new.max(0) != dwell_s;
                    shift_s += new.max(0) - dwell_s;
                }
                call.departure_s += shift_s;
            }
            changed.then(|| vec![trip])
        })?;
        if changed == 0 {
            self.no_effect("no trip of the selection waits longer or shorter");
        }
        Ok(())
    }
}

/// New whole numbers in proportion to `parts` that add up to `total`.
fn spread(parts: &[i64], total: i64) -> Vec<i64> {
    let old = parts.iter().sum::<i64>();
    let count = parts.len() as i64;
    let (mut done, mut given) = (0, 0);
    parts
        .iter()
        .enumerate()
        .map(|(index, part)| {
            done += part;
            let until = if old > 0 {
                (i128::from(total) * i128::from(done) / i128::from(old)) as i64
            } else {
                total * (index as i64 + 1) / count
            };
            let own = until - given;
            given = until;
            own
        })
        .collect()
}

/// One way from two, over the stop in the middle.
fn concat(
    from: [f64; 2],
    before: Option<Way>,
    middle: [f64; 2],
    after: Option<Way>,
    to: [f64; 2],
) -> Way {
    let mut points = before.map_or_else(|| vec![from, middle], |way| way.to_vec());
    match after {
        Some(way) => points.extend_from_slice(&way[1..]),
        None => points.push(to),
    }
    points.into()
}

/// The calls of a trip from one position to another, both included.
fn part_of(work: &FeedWork, trip: &WorkTrip, from: usize, to: usize) -> WorkTrip {
    let mut part = trip.clone();
    part.calls = trip.calls[from..=to].to_vec();
    part.course = Course::Ways(work.ways(trip)[from..to].to_vec());
    let end_name = work.stop(trip.calls[to].stop).name.clone();
    if to + 1 < trip.calls.len() {
        part.headsign = end_name;
    }
    trim_ends(&mut part);
    part
}

/// One vehicle run from two. It waits at the stop in the middle.
fn join(work: &FeedWork, first: &WorkTrip, second: &WorkTrip) -> WorkTrip {
    let mut whole = first.clone();
    let mut ways = work.ways(first);
    ways.extend(work.ways(second));
    if let Some(middle) = whole.calls.last_mut() {
        middle.departure_s = second.start_s();
        middle.pickup = second.calls[0].pickup;
    }
    whole.calls.extend_from_slice(&second.calls[1..]);
    whole.headsign.clone_from(&second.headsign);
    whole.course = Course::Ways(ways);
    whole.trip_id = format!("{}+{}", first.trip_id, second.trip_id);
    whole
}

/// Puts new stops between two calls of a trip, in place of the calls between
/// them. The calls after them move by the time that the new way takes more.
fn put_between(
    work: &FeedWork,
    mut trip: WorkTrip,
    (from, to): (usize, usize),
    legs: &[Leg],
    end: Leg,
    forward: bool,
    running: &Running,
) -> WorkTrip {
    let mut ways = work.ways(&trip);
    let speed = Speed::or_own(running, own_speed_between(work, &trip, &ways, (from, to)));
    let (mut legs, mut end) = if forward {
        (legs.to_vec(), end)
    } else {
        turned(legs, &end)
    };
    end.stop = trip.calls[to].stop;
    let ends = [trip.calls[from].stop, end.stop].map(|stop| work.place(stop));
    // The two directions can stop at different sides of a place: a way is
    // used when it still joins its stops.
    let mut before = ends[0];
    for leg in legs.iter_mut().chain(std::iter::once(&mut end)) {
        let here = work.place(leg.stop);
        leg.way = leg.way.take().and_then(|way| joined(&way, before, here));
        before = here;
    }
    legs.push(end);
    let start_s = trip.calls[from].departure_s;
    let (mut calls, new_ways) = run_legs(work, trip.calls[from].stop, start_s, &legs, speed);
    let arrival_s = calls.pop().map_or(start_s, |call| call.arrival_s);
    let shift_s = arrival_s - trip.calls[to].arrival_s;
    for call in &mut trip.calls[to..] {
        call.arrival_s += shift_s;
        call.departure_s += shift_s;
    }
    trip.calls.splice(from + 1..to, calls);
    ways.splice(from..to, new_ways);
    trip.course = Course::Ways(ways);
    trip
}

/// The length of a trip in metres.
pub(crate) fn trip_length_m(work: &FeedWork, trip: &WorkTrip) -> f64 {
    match &trip.course {
        Course::Ways(ways) => work.lengths(&trip.calls, ways).iter().sum(),
        Course::Base(_) => {
            let ways = work.ways(trip);
            ways.iter()
                .zip(trip.calls.windows(2))
                .map(|(way, pair)| match way {
                    Some(way) => length_m(way),
                    None => distance_m(work.place(pair[0].stop), work.place(pair[1].stop)),
                })
                .sum()
        }
    }
}
