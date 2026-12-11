//! One feed while edits are applied to it: which base departures are gone, and
//! the trips that are new or changed, each with its dates.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use netweevil_transit::internals::{
    nearest_shape_point_indexes, shape_geometry_between_stops, shape_visit,
};
use netweevil_transit::{TransitRoute, TransitShape, TransitStop, TransitTrip};
use netweevil_transit_network::{FeedOverlay, NewRun, OverlayBuilder, OverlayFares, RunCall};

use crate::days::Dates;
use crate::index::{BaseSlot, Call, FeedIndex};
use crate::running::{Way, distance_m, length_m};

/// The geometry of a trip.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Course {
    /// The shape of the base trip, when it has one.
    Base(Option<u32>),
    /// The way to each call after the first one. `None` is a straight line.
    Ways(Vec<Option<Way>>),
}

/// A trip that edits made or changed.
#[derive(Debug, Clone)]
pub(crate) struct WorkTrip {
    pub(crate) trip_id: String,
    pub(crate) route: u32,
    pub(crate) headsign: String,
    pub(crate) direction: Option<u32>,
    pub(crate) dates: Dates,
    pub(crate) calls: Vec<Call>,
    pub(crate) course: Course,
    /// The base trip that it comes from.
    pub(crate) base: Option<u32>,
    /// The edit that changed it last, as its place in the stack.
    pub(crate) edit: usize,
}

impl WorkTrip {
    pub(crate) fn start_s(&self) -> i64 {
        self.calls.first().map_or(0, |call| call.departure_s)
    }

    pub(crate) fn end_s(&self) -> i64 {
        self.calls.last().map_or(0, |call| call.arrival_s)
    }

    /// Moves all times.
    pub(crate) fn shift(&mut self, by_s: i64) {
        for call in &mut self.calls {
            call.arrival_s += by_s;
            call.departure_s += by_s;
        }
    }
}

/// A trip of a selection, with the dates that the selection holds.
#[derive(Debug, Clone)]
pub(crate) struct Picked {
    pub(crate) source: Source,
    pub(crate) dates: Dates,
    pub(crate) start_s: i64,
}

#[derive(Debug, Clone)]
pub(crate) enum Source {
    Base(u32, BaseSlot),
    Work(usize),
}

/// Runs that a change touched, for its report.
#[derive(Debug, Default)]
pub(crate) struct Effect {
    pub(crate) changed_runs: u64,
    pub(crate) added_runs: u64,
    pub(crate) removed_runs: u64,
    pub(crate) routes: BTreeSet<u32>,
    /// Runs that a lower edit had changed: `(edit, route)` to their number.
    pub(crate) shared: BTreeMap<(usize, u32), u64>,
}

pub(crate) struct FeedWork {
    pub(crate) index: FeedIndex,
    /// Dates on which a base departure, as `(trip, slot)`, is gone, with the
    /// edit that took it last.
    gone: HashMap<(u32, u32), (Dates, usize)>,
    /// Routes with an entry in `gone`.
    pub(crate) touched_routes: BTreeSet<u32>,
    trips: Vec<Option<WorkTrip>>,
    trips_of_route: BTreeMap<u32, Vec<usize>>,
    pub(crate) stops: Vec<TransitStop>,
    stops_by_id: HashMap<String, u32>,
    pub(crate) routes: Vec<TransitRoute>,
    route_edits: Vec<usize>,
    routes_by_id: HashMap<String, u32>,
    pub(crate) changed_routes: BTreeMap<u32, TransitRoute>,
    /// Routes without trips, with the edit that removed them.
    pub(crate) removed_routes: BTreeMap<u32, usize>,
    /// Closed stops, with the edit that closed them.
    pub(crate) closed_stops: BTreeMap<u32, usize>,
    pub(crate) fares: OverlayFares,
    /// GTFS colours of added routes.
    pub(crate) colors: BTreeMap<u32, String>,
    pub(crate) edit: usize,
    pub(crate) effect: Effect,
}

impl FeedWork {
    pub(crate) fn new(index: FeedIndex) -> Self {
        Self {
            index,
            gone: HashMap::new(),
            touched_routes: BTreeSet::new(),
            trips: Vec::new(),
            trips_of_route: BTreeMap::new(),
            stops: Vec::new(),
            stops_by_id: HashMap::new(),
            routes: Vec::new(),
            route_edits: Vec::new(),
            routes_by_id: HashMap::new(),
            changed_routes: BTreeMap::new(),
            removed_routes: BTreeMap::new(),
            closed_stops: BTreeMap::new(),
            fares: OverlayFares::default(),
            colors: BTreeMap::new(),
            edit: 0,
            effect: Effect::default(),
        }
    }

    pub(crate) fn feed_id(&self) -> &str {
        &self.index.bundle().feed_id
    }

    pub(crate) fn is_unchanged(&self) -> bool {
        self.gone.is_empty()
            && self.trips.is_empty()
            && self.stops.is_empty()
            && self.routes.is_empty()
            && self.changed_routes.is_empty()
    }

    fn base_stops(&self) -> u32 {
        self.index.bundle().stops.len() as u32
    }

    fn base_routes(&self) -> u32 {
        self.index.bundle().routes.len() as u32
    }

    pub(crate) fn stop(&self, stop: u32) -> &TransitStop {
        match stop.checked_sub(self.base_stops()) {
            None => &self.index.bundle().stops[stop as usize],
            Some(added) => &self.stops[added as usize],
        }
    }

    pub(crate) fn place(&self, stop: u32) -> [f64; 2] {
        let stop = self.stop(stop);
        [stop.lon, stop.lat]
    }

    pub(crate) fn added_stop(&self, stop_id: &str) -> Option<u32> {
        self.stops_by_id.get(stop_id).copied()
    }

    /// Adds a stop. The id must be new in the feed.
    pub(crate) fn add_stop(&mut self, stop: TransitStop) -> u32 {
        let number = self.base_stops() + self.stops.len() as u32;
        self.stops_by_id.insert(stop.stop_id.clone(), number);
        self.stops.push(stop);
        number
    }

    pub(crate) fn has_stop(&self, stop_id: &str) -> bool {
        self.stops_by_id.contains_key(stop_id) || self.index.stop(stop_id).is_some()
    }

    pub(crate) fn route(&self, route: u32) -> &TransitRoute {
        if let Some(changed) = self.changed_routes.get(&route) {
            return changed;
        }
        match route.checked_sub(self.base_routes()) {
            None => &self.index.bundle().routes[route as usize],
            Some(added) => &self.routes[added as usize],
        }
    }

    pub(crate) fn route_count(&self) -> u32 {
        self.base_routes() + self.routes.len() as u32
    }

    pub(crate) fn is_base_route(&self, route: u32) -> bool {
        route < self.base_routes()
    }

    pub(crate) fn find_route(&self, route_id: &str) -> Option<u32> {
        let added = self.routes_by_id.get(route_id).copied();
        added.or_else(|| self.index.route(route_id))
    }

    /// Adds a route. `line_id` is what its edit calls it: the later edit of two
    /// with one name means its own line.
    pub(crate) fn add_route(&mut self, line_id: &str, route: TransitRoute) -> u32 {
        let number = self.route_count();
        self.routes_by_id.insert(route.route_id.clone(), number);
        self.routes_by_id.insert(line_id.to_owned(), number);
        self.routes.push(route);
        self.route_edits.push(self.edit);
        number
    }

    /// The edit that added a route.
    pub(crate) fn edit_of_route(&self, route: u32) -> usize {
        let added = route.checked_sub(self.base_routes());
        added.map_or(0, |added| self.route_edits[added as usize])
    }

    pub(crate) fn change_route(&mut self, route: u32, changed: TransitRoute) {
        match route.checked_sub(self.base_routes()) {
            None => {
                self.changed_routes.insert(route, changed);
            }
            Some(added) => self.routes[added as usize] = changed,
        }
        self.effect.routes.insert(route);
    }

    /// The agency of a route: its own, or that of the base route it is like.
    pub(crate) fn agency_of(&self, route: u32) -> Option<&str> {
        let like = self.fares.routes_like.get(&route).copied();
        self.index.agency_of(like.unwrap_or(route))
    }

    /// The dates on which a base departure still runs.
    pub(crate) fn left(&self, trip: u32, slot: &BaseSlot) -> Dates {
        let dates = Dates::new(slot.runs.iter().map(|run| run.0).collect());
        match self.gone.get(&(trip, slot.slot)) {
            Some((gone, _)) => dates.minus(gone),
            None => dates,
        }
    }

    /// The trips of edits on a route, in the order in which they were made.
    pub(crate) fn work_trips_of(&self, route: u32) -> impl Iterator<Item = (usize, &WorkTrip)> {
        let trips = self.trips_of_route.get(&route);
        trips.into_iter().flatten().filter_map(move |index| {
            let trip = self.trips[*index].as_ref()?;
            (trip.route == route).then_some((*index, trip))
        })
    }

    pub(crate) fn work_trips(&self) -> impl Iterator<Item = &WorkTrip> {
        self.trips.iter().flatten()
    }

    /// The whole trip behind a selection, with the dates of the selection.
    pub(crate) fn look(&self, picked: &Picked) -> Cow<'_, WorkTrip> {
        match &picked.source {
            Source::Work(index) => {
                let trip = self.trips[*index].as_ref().expect("a picked trip is there");
                if trip.dates == picked.dates {
                    Cow::Borrowed(trip)
                } else {
                    Cow::Owned(WorkTrip {
                        dates: picked.dates.clone(),
                        ..trip.clone()
                    })
                }
            }
            Source::Base(trip, slot) => {
                Cow::Owned(self.base_trip(*trip, slot, picked.dates.clone()))
            }
        }
    }

    pub(crate) fn base_trip(&self, trip: u32, slot: &BaseSlot, dates: Dates) -> WorkTrip {
        let record = &self.index.bundle().trips[trip as usize];
        WorkTrip {
            trip_id: record.trip_id.clone(),
            route: record.route_index,
            headsign: record.headsign.clone(),
            direction: self.index.direction(trip),
            dates,
            calls: self.index.calls(trip, slot),
            course: Course::Base(record.shape_index),
            base: Some(trip),
            edit: self.edit,
        }
    }

    fn route_of(&self, source: &Source) -> u32 {
        match source {
            Source::Base(trip, _) => self.index.bundle().trips[*trip as usize].route_index,
            Source::Work(index) => self.trips[*index].as_ref().map_or(0, |trip| trip.route),
        }
    }

    /// Takes the selected dates off a trip.
    fn take(&mut self, picked: &Picked) {
        let route = self.route_of(&picked.source);
        self.effect.routes.insert(route);
        let runs = picked.dates.len() as u64;
        match &picked.source {
            Source::Work(index) => {
                let slot = &mut self.trips[*index];
                let trip = slot.as_mut().expect("a picked trip is there");
                if trip.edit != self.edit {
                    *self.effect.shared.entry((trip.edit, route)).or_default() += runs;
                }
                trip.dates = trip.dates.minus(&picked.dates);
                if trip.dates.is_empty() {
                    *slot = None;
                }
            }
            Source::Base(trip, slot) => {
                self.touched_routes.insert(route);
                let entry = self.gone.entry((*trip, slot.slot)).or_default();
                entry.0 = entry.0.or(&picked.dates);
                entry.1 = self.edit;
            }
        }
    }

    pub(crate) fn remove(&mut self, picked: &Picked) {
        self.effect.removed_runs += picked.dates.len() as u64;
        self.take(picked);
    }

    pub(crate) fn add(&mut self, trip: WorkTrip) {
        if trip.dates.is_empty() || trip.calls.len() < 2 {
            return;
        }
        self.effect.added_runs += trip.dates.len() as u64;
        self.put(trip);
    }

    fn put(&mut self, mut trip: WorkTrip) {
        trip.edit = self.edit;
        self.effect.routes.insert(trip.route);
        self.trips_of_route
            .entry(trip.route)
            .or_default()
            .push(self.trips.len());
        self.trips.push(Some(trip));
    }

    /// Puts `changed` in the place of the selected trip.
    pub(crate) fn replace(&mut self, picked: &Picked, changed: Vec<WorkTrip>) {
        let runs = picked.dates.len() as u64;
        self.take(picked);
        let mut first = true;
        let mut left = false;
        for trip in changed {
            if trip.calls.len() < 2 || trip.dates.is_empty() {
                continue;
            }
            left = true;
            if std::mem::take(&mut first) {
                self.effect.changed_runs += trip.dates.len() as u64;
            } else {
                self.effect.added_runs += trip.dates.len() as u64;
            }
            self.put(trip);
        }
        if !left {
            self.effect.removed_runs += runs;
        }
    }

    /// The way to each call after the first one.
    pub(crate) fn ways(&self, trip: &WorkTrip) -> Vec<Option<Way>> {
        match &trip.course {
            Course::Ways(ways) => ways.clone(),
            Course::Base(None) => vec![None; trip.calls.len().saturating_sub(1)],
            Course::Base(Some(shape)) => {
                let shape = &self.index.bundle().shapes[*shape as usize];
                let visits = trip
                    .calls
                    .iter()
                    .map(|call| nearest_shape_point_indexes(&shape.points, self.place(call.stop)))
                    .collect::<Vec<_>>();
                let pairs = trip.calls.windows(2).zip(visits.windows(2));
                pairs
                    .map(|(calls, visits)| {
                        let (from, to) = shape_visit(&visits[0], &visits[1]);
                        let ends = [self.place(calls[0].stop), self.place(calls[1].stop)];
                        let way = shape_geometry_between_stops(shape, ends[0], ends[1], from, to);
                        Some(Way::from(way))
                    })
                    .collect()
            }
        }
    }

    /// The length of each part of a trip, along its way.
    pub(crate) fn lengths(&self, calls: &[Call], ways: &[Option<Way>]) -> Vec<f64> {
        calls
            .windows(2)
            .zip(ways)
            .map(|(pair, way)| match way {
                Some(way) => length_m(way),
                None => distance_m(self.place(pair[0].stop), self.place(pair[1].stop)),
            })
            .collect()
    }

    /// The changes as an overlay of the feed. Runs before the first day of the
    /// service window are left out; their number comes with it.
    pub(crate) fn overlay(&self) -> Result<(Arc<FeedOverlay>, u64)> {
        let mut builder = OverlayBuilder::new(&self.index.router);
        for stop in &self.stops {
            builder.add_stop(stop.clone());
        }
        for route in &self.routes {
            builder.add_route(route.clone());
        }
        for (route, changed) in &self.changed_routes {
            builder.replace_route(*route, changed.clone())?;
        }
        builder.set_fares(self.fares.clone());
        for (trip, slot) in self.gone_slots() {
            let gone = &self.gone[&(trip, slot.slot)].0;
            for (date, run) in slot.runs {
                if gone.contains(date) {
                    builder.remove_run(run);
                }
            }
        }
        let mut shapes = Shapes::default();
        let mut trips = HashMap::new();
        let mut left_out = 0;
        for trip in self.work_trips() {
            let shape = self.shape_of(trip, &mut shapes, |points, number| {
                builder.add_shape(TransitShape {
                    shape_id: format!("edit-shape-{number}"),
                    points: points.iter().copied().collect(),
                })
            });
            let record = TransitTrip {
                trip_id: trip.trip_id.clone(),
                route_index: trip.route,
                headsign: trip.headsign.clone(),
                shape_index: shape,
            };
            // A trip with other times only is still the trip of the base.
            let same = trip.base.filter(|base| {
                let base = &self.index.bundle().trips[*base as usize];
                base.trip_id == record.trip_id
                    && base.route_index == record.route_index
                    && base.headsign == record.headsign
                    && base.shape_index == record.shape_index
            });
            let number = match same {
                Some(base) => base,
                None => {
                    let key = (
                        record.trip_id.clone(),
                        record.route_index,
                        record.headsign.clone(),
                        record.shape_index,
                    );
                    match trips.get(&key) {
                        Some(known) => *known,
                        None => {
                            let number = builder.add_trip(record)?;
                            trips.insert(key, number);
                            number
                        }
                    }
                }
            };
            for date in trip.dates.iter() {
                let day_s = i64::from(self.index.day_offsets_s[date as usize]);
                let calls = trip
                    .calls
                    .iter()
                    .map(|call| {
                        Some(RunCall {
                            pickup_allowed: call.pickup,
                            drop_off_allowed: call.drop_off,
                            ..RunCall::new(
                                call.stop,
                                u32::try_from(day_s + call.arrival_s).ok()?,
                                u32::try_from(day_s + call.departure_s).ok()?,
                            )
                        })
                    })
                    .collect::<Option<Vec<_>>>();
                let Some(calls) = calls else {
                    left_out += 1;
                    continue;
                };
                let run = NewRun {
                    trip: number,
                    calls,
                    status: None,
                };
                builder
                    .add_run(run)
                    .with_context(|| format!("trip '{}'", trip.trip_id))?;
            }
        }
        Ok((builder.finish(), left_out))
    }

    /// The base departures that are gone, each with its dates.
    pub(crate) fn gone_trips(&self) -> Vec<(u32, BaseSlot, Dates)> {
        let slots = self.gone_slots().into_iter();
        slots
            .map(|(trip, slot)| {
                let dates = self.gone[&(trip, slot.slot)].0.clone();
                (trip, slot, dates)
            })
            .collect()
    }

    /// The base departures with a date that is gone, in order.
    fn gone_slots(&self) -> Vec<(u32, BaseSlot)> {
        let trips = self.gone.keys().map(|key| key.0).collect::<BTreeSet<_>>();
        let slots = trips.into_iter().flat_map(|trip| {
            self.index
                .slots(trip)
                .into_iter()
                .map(move |slot| (trip, slot))
        });
        slots
            .filter(|(trip, slot)| self.gone.contains_key(&(*trip, slot.slot)))
            .collect()
    }

    /// The shape number of a trip. `add` gets the points of each new shape
    /// once, with a number that counts from 1.
    pub(crate) fn shape_of(
        &self,
        trip: &WorkTrip,
        shapes: &mut Shapes,
        add: impl FnOnce(&[[f64; 2]], usize) -> u32,
    ) -> Option<u32> {
        let ways = match &trip.course {
            Course::Base(shape) => return *shape,
            Course::Ways(ways) => ways,
        };
        if ways.iter().all(Option::is_none) {
            return None;
        }
        let mut points = Vec::<[f64; 2]>::new();
        for (pair, way) in trip.calls.windows(2).zip(ways) {
            let straight = [self.place(pair[0].stop), self.place(pair[1].stop)];
            let way = way.as_deref().unwrap_or(&straight);
            let skip = usize::from(points.last() == way.first());
            points.extend_from_slice(&way[skip..]);
        }
        let key = points
            .iter()
            .flatten()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>();
        let count = shapes.0.len();
        Some(
            *shapes
                .0
                .entry(key)
                .or_insert_with(|| add(&points, count + 1)),
        )
    }
}

/// The shapes that were made already, by their points.
#[derive(Default)]
pub(crate) struct Shapes(HashMap<Vec<u64>, u32>);

/// Checks that the times of a trip do not go back, and gives what is wrong.
pub(crate) fn check_times(trip: &WorkTrip) -> Result<()> {
    let mut last_s = i64::MIN;
    for call in &trip.calls {
        ensure!(
            call.arrival_s >= last_s && call.departure_s >= call.arrival_s,
            "the times of trip '{}' go back",
            trip.trip_id
        );
        last_s = call.departure_s;
    }
    Ok(())
}

/// A name that is not in `taken`: `name`, or `name` with a number.
pub(crate) fn free_name(name: &str, taken: &HashSet<String>) -> String {
    if !taken.contains(name) {
        return name.to_owned();
    }
    (2..)
        .map(|number| format!("{name}~{number}"))
        .find(|name| !taken.contains(name))
        .expect("a number is free")
}
