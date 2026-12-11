//! Finds the runs that live data names, and applies the data to them.
//!
//! The rules are in `docs/concepts/transit-feeds.md`.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use anyhow::Result;
use netweevil_transit::internals::parse_gtfs_time;
use netweevil_transit::{DETAIL_NONE, PreparedTransitRouter, TransitRunStatus, TransitTrip};
use serde::Serialize;

use super::alerts::SnapshotAlert;
use super::proto::{
    StopRelationship, StopTimeEvent, StopTimeUpdate, TripDescriptor, TripRelationship, TripUpdate,
};
use super::source::SourceData;
use crate::overlay::{FeedOverlay, NewRun, OverlayBuilder, RunCall, RunLookup, RunRef};

/// How the data of a feed fits its timetable.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MatchReport {
    pub trip_updates: u64,
    /// Trip updates that name a run of the timetable or add one.
    pub matched: u64,
    pub cancelled: u64,
    pub added: u64,
    /// Trip updates that were left out, by reason.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub unmatched: BTreeMap<&'static str, u64>,
    pub stop_updates: u64,
    /// Stop updates of matched runs that name no stop of the run, or more
    /// than one.
    pub unmatched_stop_updates: u64,
    pub alerts: u64,
    /// Vehicle positions and other entities that are not used.
    pub other_entities: u64,
}

impl MatchReport {
    /// Share of the trip updates that were used.
    pub fn match_rate(&self) -> Option<f64> {
        (self.trip_updates > 0).then(|| self.matched as f64 / self.trip_updates as f64)
    }

    fn add(&mut self, other: &Self) {
        self.trip_updates += other.trip_updates;
        self.matched += other.matched;
        self.cancelled += other.cancelled;
        self.added += other.added;
        for (reason, count) in &other.unmatched {
            *self.unmatched.entry(reason).or_default() += count;
        }
        self.stop_updates += other.stop_updates;
        self.unmatched_stop_updates += other.unmatched_stop_updates;
        self.alerts += other.alerts;
        self.other_entities += other.other_entities;
    }
}

/// A call of a cancelled run where riders could have boarded.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CancelledCall {
    pub(crate) stop: u32,
    pub(crate) departure_s: u32,
    pub(crate) run: u32,
    pub(crate) trip: u32,
}

/// The live data of one feed at one moment. Immutable.
pub struct RealtimeSnapshot {
    pub(crate) lookup: Arc<RunLookup>,
    pub(crate) edits: Option<Arc<FeedOverlay>>,
    pub(crate) overlay: Arc<FeedOverlay>,
    pub(crate) cancelled: Vec<CancelledCall>,
    pub(crate) alerts: Vec<SnapshotAlert>,
    pub(crate) data_time_unix_s: i64,
    pub(crate) report: MatchReport,
    source_reports: Vec<Option<MatchReport>>,
}

impl RealtimeSnapshot {
    pub fn feed_id(&self) -> &str {
        self.overlay.feed_id()
    }

    /// The changes to the timetable, the edits below them included.
    pub fn overlay(&self) -> &Arc<FeedOverlay> {
        &self.overlay
    }

    /// When the producer made the data.
    pub fn data_time_unix_s(&self) -> i64 {
        self.data_time_unix_s
    }

    pub fn report(&self) -> &MatchReport {
        &self.report
    }

    /// The report of each source, in the order they were given. `None` for a
    /// source that was left out because its data is old.
    pub fn source_reports(&self) -> &[Option<MatchReport>] {
        &self.source_reports
    }

    /// Memory beside the timetable, about.
    pub fn bytes(&self) -> usize {
        self.overlay.bytes() + self.cancelled.len() * size_of::<CancelledCall>()
    }
}

/// Makes snapshots for one prepared feed. Keep it while the feed is loaded.
pub struct RealtimeMatcher {
    lookup: Arc<RunLookup>,
    /// Trips by route and first departure, for updates without a trip id.
    by_start: OnceLock<HashMap<(u32, u32), Vec<u32>>>,
}

const UNKNOWN_TRIP: &str = "unknown_trip";
const UNKNOWN_ROUTE: &str = "unknown_route";
const OTHER_DATE: &str = "not_on_this_date";
const AMBIGUOUS: &str = "ambiguous";
const INVALID: &str = "invalid";
const REMOVED: &str = "removed_by_edit";

impl RealtimeMatcher {
    /// Fails for a feed that was imported without the details.
    pub fn new(router: Arc<PreparedTransitRouter>) -> Result<Self> {
        Ok(Self {
            lookup: Arc::new(RunLookup::new(router)?),
            by_start: OnceLock::new(),
        })
    }

    pub fn lookup(&self) -> &RunLookup {
        &self.lookup
    }

    /// Applies the sources of the feed to its timetable, or to an edit of it.
    /// Sources with data older than `max_age_s` are left out.
    pub fn snapshot(
        &self,
        edits: Option<&Arc<FeedOverlay>>,
        sources: &[&SourceData],
        now_unix_s: i64,
        max_age_s: i64,
    ) -> Result<RealtimeSnapshot> {
        let router = self.lookup.router();
        let mut build = Build {
            matcher: self,
            edits: edits.map(Arc::as_ref),
            builder: match edits {
                Some(edits) => OverlayBuilder::on(router, edits)?,
                None => OverlayBuilder::new(router),
            },
            origin_s: router.bundle().time_origin_unix_s,
            data_time_unix_s: 0,
            added_trips: HashMap::new(),
            cancelled: Vec::new(),
            report: MatchReport::default(),
        };
        // The time of the trip updates is the time of the snapshot. Alerts
        // often keep the time of their last change.
        let in_time = |source: &&SourceData| {
            !source.has_trip_updates() || now_unix_s - source.data_time_unix_s <= max_age_s
        };
        let used = sources
            .iter()
            .filter(|source| in_time(source))
            .collect::<Vec<_>>();
        let newest = |trips_only: bool| {
            used.iter()
                .filter(|source| !trips_only || source.has_trip_updates())
                .map(|source| source.data_time_unix_s)
                .max()
        };
        let data_time_unix_s = newest(true)
            .or_else(|| newest(false))
            .or_else(|| sources.iter().map(|source| source.data_time_unix_s).max())
            .unwrap_or_default();
        let mut alerts = Vec::new();
        let mut report = MatchReport::default();
        let mut source_reports = Vec::with_capacity(sources.len());
        for source in sources {
            if !in_time(&source) {
                source_reports.push(None);
                continue;
            }
            build.data_time_unix_s = source.data_time_unix_s;
            for entity in source.entities.values().filter(|entity| !entity.is_deleted) {
                if let Some(update) = &entity.trip_update {
                    build.report.trip_updates += 1;
                    match build.apply(update) {
                        Ok(()) => build.report.matched += 1,
                        Err(reason) => *build.report.unmatched.entry(reason).or_default() += 1,
                    }
                }
                if let Some(alert) = &entity.alert {
                    build.report.alerts += 1;
                    alerts.push(SnapshotAlert::new(&entity.id, alert, &self.lookup));
                }
                build.report.other_entities += u64::from(entity.other);
            }
            let own = std::mem::take(&mut build.report);
            report.add(&own);
            source_reports.push(Some(own));
        }
        build.cancelled.sort_unstable();
        Ok(RealtimeSnapshot {
            lookup: Arc::clone(&self.lookup),
            edits: edits.cloned(),
            overlay: build.builder.finish(),
            cancelled: build.cancelled,
            alerts,
            data_time_unix_s,
            report,
            source_reports,
        })
    }

    fn trips_starting(&self, route: u32, departure_s: u32) -> &[u32] {
        self.by_start
            .get_or_init(|| {
                let mut by_start = HashMap::<_, Vec<_>>::new();
                let details = self.lookup.details();
                for (trip, detail) in details.trips.iter().enumerate() {
                    let route = self.lookup.router().bundle().trips[trip].route_index;
                    let starts = details.starts.get(detail.starts as usize);
                    let departures = starts.map_or_else(
                        || vec![detail.first_departure_s],
                        |starts| starts.departures.iter().map(|start| start.0).collect(),
                    );
                    for departure_s in departures {
                        by_start
                            .entry((route, departure_s))
                            .or_default()
                            .push(trip as u32);
                    }
                }
                by_start
            })
            .get(&(route, departure_s))
            .map_or(&[], Vec::as_slice)
    }
}

type Matched<T> = std::result::Result<T, &'static str>;

struct Build<'a> {
    matcher: &'a RealtimeMatcher,
    edits: Option<&'a FeedOverlay>,
    builder: OverlayBuilder,
    origin_s: i64,
    data_time_unix_s: i64,
    added_trips: HashMap<(String, u32), u32>,
    cancelled: Vec<CancelledCall>,
    report: MatchReport,
}

/// Where a stop update belongs in a run.
enum Place {
    At(usize),
    /// Between two calls of the run, as for a stop that clipping took out.
    Before(usize),
}

impl Build<'_> {
    fn lookup(&self) -> &RunLookup {
        &self.matcher.lookup
    }

    fn apply(&mut self, update: &TripUpdate) -> Matched<()> {
        match update.trip.relationship {
            TripRelationship::Canceled | TripRelationship::Deleted => {
                let run = self.find_run(&update.trip, &update.stop_times)?;
                let calls = self.planned_calls(&run)?;
                self.remove(
                    &run,
                    &calls,
                    update.trip.relationship == TripRelationship::Canceled,
                );
                Ok(())
            }
            TripRelationship::Scheduled => self.apply_scheduled(update),
            TripRelationship::Unscheduled => match self.apply_scheduled(update) {
                Err(UNKNOWN_TRIP) => self.add(update),
                Err(OTHER_DATE) => self.repeat(update),
                applied => applied,
            },
            TripRelationship::Duplicated => self.repeat(update),
            TripRelationship::Replacement => self.replace(update),
            // Some producers say "added" for a trip of the timetable.
            TripRelationship::Added | TripRelationship::New => match self.replace(update) {
                Err(UNKNOWN_TRIP | OTHER_DATE) => self.add(update),
                applied => applied,
            },
            TripRelationship::Unknown(_) => Err(INVALID),
        }
    }

    fn seconds(&self, unix_s: i64) -> i64 {
        unix_s - self.origin_s
    }

    /// Rules 1 to 3 of the design page.
    fn find_run(&self, trip: &TripDescriptor, stops: &[StopTimeUpdate]) -> Matched<RunRef> {
        let lookup = self.lookup();
        let date = match trip.start_date.as_deref() {
            Some(date) => Some(lookup.date(date).ok_or(OTHER_DATE)?),
            None => None,
        };
        let start_s = trip
            .start_time
            .as_deref()
            .map(|time| parse_gtfs_time(time).map_err(|_| INVALID))
            .transpose()?;
        let Some(trip_id) = trip.trip_id.as_deref() else {
            return self.find_by_start(trip, date, start_s);
        };
        let index = lookup.trip(trip_id).ok_or(UNKNOWN_TRIP)?;
        let mut runs = lookup
            .runs(index)
            .filter(|run| date.is_none_or(|date| run.date == date))
            .collect::<Vec<_>>();
        if let Some(start_s) = start_s
            && runs.iter().any(|run| run.frequency_start.is_some())
        {
            let exact = lookup.exact_times(index);
            let distance = |run: &RunRef| {
                run.frequency_start
                    .map_or(u32::MAX, |f| f.0.abs_diff(start_s))
            };
            runs.retain(|run| {
                let headway_s = run.frequency_start.map_or(0, |frequency| frequency.1);
                if exact {
                    distance(run) == 0
                } else {
                    distance(run) <= headway_s / 2
                }
            });
            if let Some(nearest) = runs.iter().map(distance).min() {
                runs.retain(|run| distance(run) == nearest);
            }
        }
        match runs.as_slice() {
            [] => Err(OTHER_DATE),
            [run] => Ok(*run),
            _ if date.is_some() && start_s.is_none() => Err(AMBIGUOUS),
            _ => self.nearest_run(&runs, stops),
        }
    }

    fn find_by_start(
        &self,
        trip: &TripDescriptor,
        date: Option<u32>,
        start_s: Option<u32>,
    ) -> Matched<RunRef> {
        let lookup = self.lookup();
        let (Some(route_id), Some(date), Some(start_s)) = (&trip.route_id, date, start_s) else {
            return Err(INVALID);
        };
        let bundle = lookup.router().bundle();
        let route = bundle
            .routes
            .iter()
            .position(|route| &route.route_id == route_id)
            .ok_or(UNKNOWN_ROUTE)?;
        let mut found = self
            .matcher
            .trips_starting(route as u32, start_s)
            .iter()
            .filter(|candidate| {
                let direction = lookup.detail(**candidate).direction;
                trip.direction_id
                    .is_none_or(|wanted| direction == DETAIL_NONE || direction == wanted)
            })
            .flat_map(|candidate| lookup.runs(*candidate))
            .filter(|run| {
                run.date == date
                    && run
                        .frequency_start
                        .is_none_or(|frequency| frequency.0 == start_s)
            });
        match (found.next(), found.next()) {
            (Some(run), None) => Ok(run),
            (None, _) => Err(OTHER_DATE),
            _ => Err(AMBIGUOUS),
        }
    }

    /// The run nearest to the times of an update without a service date. The
    /// earlier one on a tie.
    fn nearest_run(&self, runs: &[RunRef], stops: &[StopTimeUpdate]) -> Matched<RunRef> {
        let timed = stops.iter().find_map(|stop| {
            let time = |event: &Option<StopTimeEvent>| event.and_then(|event| event.time);
            match (time(&stop.departure), time(&stop.arrival)) {
                (Some(time), _) => Some((stop, time, false)),
                (None, Some(time)) => Some((stop, time, true)),
                _ => None,
            }
        });
        // All runs of a trip have the same calls, shifted.
        let first = runs.first().ok_or(OTHER_DATE)?;
        let calls = self.lookup().calls(first);
        let (Some(start), Some(end)) = (calls.first(), calls.last()) else {
            return Err(OTHER_DATE);
        };
        let start_s = i64::from(start.departure_s);
        let (from_s, to_s, at_s) = match timed.and_then(|(stop, time, arriving)| {
            match self.place(stop, first, &calls, 0)? {
                Place::At(call) => {
                    let planned_s = if arriving {
                        calls[call].arrival_s
                    } else {
                        calls[call].departure_s
                    };
                    let offset_s = i64::from(planned_s) - start_s;
                    Some((offset_s, offset_s, self.seconds(time)))
                }
                Place::Before(_) => None,
            }
        }) {
            Some(offsets) => offsets,
            None => {
                let at_s = timed.map_or(self.data_time_unix_s, |(_, time, _)| time);
                (0, i64::from(end.arrival_s) - start_s, self.seconds(at_s))
            }
        };
        runs.iter()
            .min_by_key(|run| {
                let start_s = i64::from(run.start_s);
                let distance = (start_s + from_s - at_s).max(at_s - start_s - to_s).max(0);
                (distance, run.start_s, run.run)
            })
            .copied()
            .ok_or(OTHER_DATE)
    }

    /// The calls of a run before live data: those of the edit, if it has one.
    fn planned_calls(&self, run: &RunRef) -> Matched<Vec<RunCall>> {
        if let Some(edits) = self.edits {
            if let Some(edited) = edits.runs().get(&run.run) {
                let mut calls = edited.calls.clone();
                for call in &mut calls {
                    call.scheduled
                        .get_or_insert((call.arrival_s, call.departure_s));
                }
                return Ok(calls);
            }
            if edits.hidden_runs().contains(run.run) {
                return Err(REMOVED);
            }
        }
        let calls = self.lookup().calls(run);
        if calls.len() < 2 {
            return Err(OTHER_DATE);
        }
        Ok(calls)
    }

    fn is_edited(&self, run: &RunRef) -> bool {
        self.edits
            .is_some_and(|edits| edits.runs().contains_key(&run.run))
    }

    /// The call of a stop update: by `stop_sequence`, else by a stop id that
    /// the run has only one time.
    fn place(
        &self,
        update: &StopTimeUpdate,
        run: &RunRef,
        calls: &[RunCall],
        from: usize,
    ) -> Option<Place> {
        let lookup = self.lookup();
        let sequences = lookup.sequences(run.trip);
        let named = update.stop_id.as_deref();
        if let Some(sequence) = update.stop_sequence
            && sequences.len() == calls.len()
            && !self.is_edited(run)
        {
            match sequences.binary_search(&sequence) {
                Ok(call) => {
                    let stop = named.map(|stop_id| lookup.stop(stop_id));
                    // Another platform of the station is still this call.
                    // Another place means that the numbers are not those of
                    // this timetable.
                    if stop.is_none_or(|stop| {
                        stop.is_some_and(|stop| self.same_station(stop, calls[call].stop))
                    }) {
                        return Some(Place::At(call));
                    }
                }
                Err(call) if named.is_none_or(|stop_id| lookup.stop(stop_id).is_none()) => {
                    return Some(Place::Before(call));
                }
                Err(_) => {}
            }
        }
        let stop = lookup.stop(named?)?;
        let mut found = (from..calls.len()).filter(|call| calls[*call].stop == stop);
        match (found.next(), found.next()) {
            (Some(call), None) => Some(Place::At(call)),
            _ => None,
        }
    }

    fn same_station(&self, a: u32, b: u32) -> bool {
        let stops = &self.lookup().details().stops;
        let station = |stop: u32| {
            stops
                .get(stop as usize)
                .map_or(DETAIL_NONE, |detail| detail.station)
        };
        a == b || station(a) != DETAIL_NONE && station(a) == station(b)
    }

    fn apply_scheduled(&mut self, update: &TripUpdate) -> Matched<()> {
        let run = self.find_run(&update.trip, &update.stop_times)?;
        let mut calls = self.planned_calls(&run)?;
        if self.change_calls(&mut calls, update, &run) {
            let status = Some(TransitRunStatus::Live);
            self.change(&run, calls, status);
        }
        Ok(())
    }

    /// Puts new calls on a run, or takes it out when fewer than two are left.
    fn change(&mut self, run: &RunRef, calls: Vec<RunCall>, status: Option<TransitRunStatus>) {
        if calls.len() < 2 {
            if let Ok(planned) = self.planned_calls(run) {
                self.remove(run, &planned, true);
            }
            return;
        }
        let trip = self
            .edits
            .and_then(|edits| edits.runs().get(&run.run))
            .map_or(run.trip, |edited| edited.trip);
        let changed = NewRun {
            trip,
            calls,
            status,
        };
        if let Err(error) = self.builder.replace_run(run.run, changed) {
            debug_assert!(false, "live data made an invalid run: {error}");
        }
    }

    fn remove(&mut self, run: &RunRef, calls: &[RunCall], report: bool) {
        self.builder.remove_run(run.run);
        if report {
            self.report.cancelled += 1;
            for call in &calls[..calls.len() - 1] {
                if call.pickup_allowed {
                    self.cancelled.push(CancelledCall {
                        stop: call.stop,
                        departure_s: call.departure_s,
                        run: run.run,
                        trip: run.trip,
                    });
                }
            }
        }
    }

    /// Applies the stop updates to the planned calls. False when they say
    /// nothing about the times or stops of the run.
    fn change_calls(
        &mut self,
        calls: &mut Vec<RunCall>,
        update: &TripUpdate,
        run: &RunRef,
    ) -> bool {
        let mut updates = vec![None::<&StopTimeUpdate>; calls.len()];
        // Delays that a run has when it comes to its first kept stop, or
        // between two kept stops.
        let mut between = Vec::<(usize, i64)>::new();
        let mut from = 0;
        for stop in &update.stop_times {
            self.report.stop_updates += 1;
            match self.place(stop, run, calls, from) {
                Some(Place::At(call)) => {
                    updates[call] = Some(stop);
                    from = call + 1;
                }
                Some(Place::Before(call)) => {
                    let delay = |event: &Option<StopTimeEvent>| {
                        let event = event.as_ref()?;
                        event
                            .delay
                            .map(i64::from)
                            .or_else(|| Some(event.time? - event.scheduled_time?))
                    };
                    if let Some(delay_s) = delay(&stop.departure).or_else(|| delay(&stop.arrival)) {
                        between.push((call, delay_s));
                    }
                }
                None => self.report.unmatched_stop_updates += 1,
            }
        }
        let first_known = (0..calls.len())
            .find(|call| {
                updates[*call].is_some() || between.iter().any(|(before, _)| before == call)
            })
            .unwrap_or(calls.len());
        let mut delay_s = update.delay.map(i64::from);
        let mut changed = delay_s.is_some();
        // Arrival and departure of each call, `None` where the run does not
        // stop.
        let mut times = Vec::with_capacity(calls.len());
        for (index, call) in calls.iter_mut().enumerate() {
            let planned = (i64::from(call.arrival_s), i64::from(call.departure_s));
            for (_, known_s) in between.iter().filter(|(before, _)| *before == index) {
                delay_s = Some(*known_s);
                changed = true;
            }
            let carried = |planned_s: i64, delay_s: Option<i64>| planned_s + delay_s.unwrap_or(0);
            let Some(stop) = updates[index] else {
                times.push(Some((
                    carried(planned.0, delay_s),
                    carried(planned.1, delay_s),
                )));
                continue;
            };
            match stop.relationship {
                StopRelationship::Skipped => {
                    changed = true;
                    times.push(None);
                    continue;
                }
                StopRelationship::NoData => {
                    delay_s = None;
                    times.push(Some(planned));
                    continue;
                }
                StopRelationship::Scheduled | StopRelationship::Unscheduled => {}
            }
            let expected = |event: &Option<StopTimeEvent>, planned_s: i64| {
                let event = event.as_ref()?;
                event
                    .time
                    .map(|time| self.seconds(time))
                    .or_else(|| event.delay.map(|delay_s| planned_s + i64::from(delay_s)))
            };
            let departure_s = expected(&stop.departure, planned.1);
            let mut arrival_s =
                expected(&stop.arrival, planned.0).unwrap_or(carried(planned.0, delay_s));
            if let Some(departure_s) = departure_s
                && stop.arrival.is_none()
            {
                arrival_s = arrival_s.min(departure_s);
            }
            let departure_s = departure_s.unwrap_or_else(|| {
                // A vehicle that is early at a stop still leaves no earlier
                // than its delay there says.
                planned.1 + (arrival_s - planned.0)
            });
            if stop.arrival.is_some() || stop.departure.is_some() {
                delay_s = Some(departure_s - planned.1);
                changed = true;
            }
            times.push(Some((arrival_s, departure_s)));
            if let Some(stop_id) = stop.assigned_stop_id.as_ref().or(stop.stop_id.as_ref())
                && let Some(platform) = self.matcher.lookup.stop(stop_id)
                && platform != call.stop
            {
                call.stop = platform;
                changed = true;
            }
            for (allowed, kind) in [
                (&mut call.pickup_allowed, stop.pickup_type),
                (&mut call.drop_off_allowed, stop.drop_off_type),
            ] {
                if let Some(kind) = kind {
                    *allowed = kind == 0;
                    changed = true;
                }
            }
        }
        if !changed {
            return false;
        }
        // The vehicle passed the stops before the first update: they cannot
        // be later than what is known.
        if first_known < times.len() {
            let mut limit_s = i64::MAX;
            for (arrival_s, departure_s) in times[..=first_known].iter_mut().rev().flatten() {
                *departure_s = (*departure_s).min(limit_s);
                *arrival_s = (*arrival_s).min(*departure_s);
                limit_s = *arrival_s;
            }
        }
        let mut time_s = 0;
        let mut kept = Vec::with_capacity(calls.len());
        for (call, times) in calls.iter().zip(times) {
            let Some((arrival_s, departure_s)) = times else {
                continue;
            };
            let arrival_s = arrival_s.max(time_s);
            let departure_s = departure_s.max(arrival_s);
            time_s = departure_s;
            let clamp = |time_s: i64| u32::try_from(time_s).unwrap_or(u32::MAX / 2);
            kept.push(RunCall {
                arrival_s: clamp(arrival_s),
                departure_s: clamp(departure_s),
                ..*call
            });
        }
        *calls = kept;
        true
    }

    /// The calls that the updates describe without the timetable. `None` when
    /// a stop or a time is missing.
    fn described_calls(&self, update: &TripUpdate) -> Option<Vec<RunCall>> {
        let mut calls = Vec::new();
        let mut time_s = 0;
        for stop in &update.stop_times {
            if stop.relationship == StopRelationship::Skipped {
                continue;
            }
            let stop_id = stop.assigned_stop_id.as_ref().or(stop.stop_id.as_ref())?;
            let index = self.lookup().stop(stop_id)?;
            let of = |event: &Option<StopTimeEvent>, pick: fn(&StopTimeEvent) -> Option<i64>| {
                event.as_ref().and_then(pick).map(|time| self.seconds(time))
            };
            let expected = |event: &StopTimeEvent| {
                event
                    .time
                    .or_else(|| Some(event.scheduled_time? + i64::from(event.delay.unwrap_or(0))))
            };
            let (arrival_s, departure_s) =
                (of(&stop.arrival, expected), of(&stop.departure, expected));
            let arrival_s = arrival_s.or(departure_s)?.max(time_s);
            let departure_s = departure_s.unwrap_or(arrival_s).max(arrival_s);
            time_s = departure_s;
            let planned = |event: &StopTimeEvent| event.scheduled_time;
            let planned = match (of(&stop.arrival, planned), of(&stop.departure, planned)) {
                (None, None) => None,
                (arrival, departure) => Some((arrival.or(departure)?, departure.or(arrival)?)),
            };
            let seconds = |time_s: i64| u32::try_from(time_s).ok();
            calls.push(RunCall {
                pickup_allowed: stop.pickup_type.unwrap_or(0) == 0,
                drop_off_allowed: stop.drop_off_type.unwrap_or(0) == 0,
                scheduled: planned.and_then(|(arrival, departure)| {
                    Some((seconds(arrival)?, seconds(departure)?))
                }),
                ..RunCall::new(index, seconds(arrival_s)?, seconds(departure_s)?)
            });
        }
        (calls.len() >= 2).then_some(calls)
    }

    /// A run of the timetable that goes another way.
    fn replace(&mut self, update: &TripUpdate) -> Matched<()> {
        let run = self.find_run(&update.trip, &update.stop_times)?;
        let planned = self.planned_calls(&run)?;
        let Some(mut calls) = self.described_calls(update) else {
            return self.apply_scheduled(update);
        };
        // The schedule of the stops that stay, for the result.
        let mut from = 0;
        for call in calls.iter_mut().filter(|call| call.scheduled.is_none()) {
            if let Some(position) =
                (from..planned.len()).find(|position| planned[*position].stop == call.stop)
            {
                call.scheduled = planned[position].scheduled;
                from = position + 1;
            }
        }
        self.change(&run, calls, Some(TransitRunStatus::Replaced));
        Ok(())
    }

    /// A trip that the timetable does not have.
    fn add(&mut self, update: &TripUpdate) -> Matched<()> {
        let calls = self.described_calls(update).ok_or(INVALID)?;
        let bundle = self.lookup().router().bundle();
        let route_id = update.trip.route_id.as_deref().ok_or(UNKNOWN_ROUTE)?;
        let route = bundle
            .routes
            .iter()
            .position(|route| route.route_id == route_id)
            .ok_or(UNKNOWN_ROUTE)? as u32;
        let trip_id = update
            .properties
            .trip_id
            .as_ref()
            .or(update.trip.trip_id.as_ref())
            .cloned()
            .ok_or(INVALID)?;
        let last = calls.last().map(|call| call.stop).ok_or(INVALID)?;
        let headsign = update
            .properties
            .headsign
            .clone()
            .unwrap_or_else(|| bundle.stops[last as usize].name.clone());
        self.add_run(trip_id, route, headsign, None, calls)
    }

    fn add_run(
        &mut self,
        trip_id: String,
        route: u32,
        headsign: String,
        shape: Option<u32>,
        calls: Vec<RunCall>,
    ) -> Matched<()> {
        let start_s = calls.first().map_or(0, |call| call.departure_s);
        // Two sources of a feed can have the same added trip.
        if self.added_trips.contains_key(&(trip_id.clone(), start_s)) {
            return Err(AMBIGUOUS);
        }
        let trip = self
            .builder
            .add_trip(TransitTrip {
                trip_id: trip_id.clone(),
                route_index: route,
                headsign,
                shape_index: shape,
            })
            .map_err(|_| INVALID)?;
        let run = self
            .builder
            .add_run(NewRun {
                trip,
                calls,
                status: Some(TransitRunStatus::Added),
            })
            .map_err(|_| INVALID)?;
        self.added_trips.insert((trip_id, start_s), run);
        self.report.added += 1;
        Ok(())
    }

    /// Another run of a trip of the timetable: a duplicated trip, or an extra
    /// one of a frequency trip.
    fn repeat(&mut self, update: &TripUpdate) -> Matched<()> {
        let lookup = self.lookup();
        let trip_id = update.trip.trip_id.as_deref().ok_or(INVALID)?;
        let trip = lookup.trip(trip_id).ok_or(UNKNOWN_TRIP)?;
        let properties = &update.properties;
        let date = properties
            .start_date
            .as_deref()
            .or(update.trip.start_date.as_deref())
            .ok_or(INVALID)?;
        let time = properties
            .start_time
            .as_deref()
            .or(update.trip.start_time.as_deref())
            .ok_or(INVALID)?;
        let day_s = lookup
            .date(date)
            .and_then(|date| lookup.day_offset_s(date))
            .ok_or(OTHER_DATE)?;
        let start_s = i64::from(day_s) + i64::from(parse_gtfs_time(time).map_err(|_| INVALID)?);
        let pattern = lookup.runs(trip).next().ok_or(OTHER_DATE)?;
        let mut calls = lookup.calls(&pattern);
        let first_s = i64::from(calls.first().ok_or(OTHER_DATE)?.departure_s);
        for call in &mut calls {
            let shift = |time_s: u32| {
                u32::try_from(i64::from(time_s) - first_s + start_s).map_err(|_| OTHER_DATE)
            };
            call.arrival_s = shift(call.arrival_s)?;
            call.departure_s = shift(call.departure_s)?;
            call.scheduled = Some((call.arrival_s, call.departure_s));
        }
        let record = &lookup.router().bundle().trips[trip as usize];
        let (route, headsign, shape) = (
            record.route_index,
            properties
                .headsign
                .clone()
                .unwrap_or_else(|| record.headsign.clone()),
            record.shape_index,
        );
        self.change_calls(&mut calls, update, &pattern);
        if calls.len() < 2 {
            return Ok(());
        }
        let trip_id = properties
            .trip_id
            .clone()
            .unwrap_or_else(|| trip_id.to_owned());
        self.add_run(trip_id, route, headsign, shape, calls)
    }
}
