//! Changes to one feed on top of its unchanged timetable.
//!
//! A [`FeedOverlay`] holds only what differs from the prepared feed: the runs
//! that are gone, and a small timetable of the runs that are new or changed.
//! Live data and timetable edits are both built with [`OverlayBuilder`]. See
//! `docs/concepts/transit-feeds.md`.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use netweevil_transit::internals::{Csr, parse_iso_date, service_time_basis};
use netweevil_transit::{
    PreparedTransitRouter, TransitBundle, TransitConnection, TransitRoute, TransitRunDetails,
    TransitRunStatus, TransitShape, TransitStop, TransitTrip, TransitTripDetail,
};
use rayon::prelude::*;

/// What to do with a feed that has no run details.
pub fn reimport_message(feed_id: &str) -> String {
    format!(
        "feed '{feed_id}' was imported without the details that live data needs; import the feed again with --realtime"
    )
}

/// "None" among the numbers of this module.
pub const NONE: u32 = u32::MAX;

/// A set of runs of one feed, one bit for each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunSet {
    words: Vec<u64>,
    count: usize,
}

impl RunSet {
    pub fn insert(&mut self, run: u32) -> bool {
        let word = run as usize / 64;
        if self.words.len() <= word {
            self.words.resize(word + 1, 0);
        }
        let bit = 1 << (run % 64);
        let added = self.words[word] & bit == 0;
        self.words[word] |= bit;
        self.count += usize::from(added);
        added
    }

    pub fn remove(&mut self, run: u32) -> bool {
        let Some(word) = self.words.get_mut(run as usize / 64) else {
            return false;
        };
        let bit = 1 << (run % 64);
        let removed = *word & bit != 0;
        *word &= !bit;
        self.count -= usize::from(removed);
        removed
    }

    #[inline]
    pub fn contains(&self, run: u32) -> bool {
        self.words
            .get(run as usize / 64)
            .is_some_and(|word| word & (1 << (run % 64)) != 0)
    }

    pub fn len(&self) -> usize {
        self.count
    }

    pub fn is_empty(&self) -> bool {
        self.count == 0
    }

    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.words.iter().enumerate().flat_map(|(index, word)| {
            let mut word = *word;
            std::iter::from_fn(move || {
                let bit = word.checked_trailing_zeros()?;
                word &= word - 1;
                Some(index as u32 * 64 + bit)
            })
        })
    }

    pub fn union(&self, other: &Self) -> Self {
        let mut union = self.clone();
        for run in other.iter() {
            union.insert(run);
        }
        union
    }

    pub fn bytes(&self) -> usize {
        self.words.len() * 8
    }
}

/// Rows of a timetable, one bit for each.
#[derive(Debug, Clone, Default)]
pub(crate) struct RowSet {
    words: Vec<u64>,
}

impl RowSet {
    /// The rows whose runs are not in `hidden`. Empty when `hidden` is.
    fn visible(rows: &[TransitConnection], hidden: &RunSet) -> Self {
        if hidden.is_empty() {
            return Self::default();
        }
        let word = |rows: &[TransitConnection]| {
            rows.iter().enumerate().fold(0, |word, (bit, row)| {
                word | u64::from(!hidden.contains(row.run_index)) << bit
            })
        };
        Self {
            words: rows.par_chunks(64).with_min_len(1024).map(word).collect(),
        }
    }

    /// The bits of a word that are between `start` and `end`.
    #[inline]
    pub(crate) fn word(&self, word: usize, start: usize, end: usize) -> u64 {
        let first = word * 64;
        let mut bits = self.words[word];
        if start > first {
            bits &= !0 << (start - first);
        }
        if end < first + 64 {
            bits &= !(!0 << (end - first));
        }
        bits
    }
}

trait CheckedTrailingZeros {
    fn checked_trailing_zeros(self) -> Option<u32>;
}

impl CheckedTrailingZeros for u64 {
    fn checked_trailing_zeros(self) -> Option<u32> {
        (self != 0).then(|| self.trailing_zeros())
    }
}

/// One stop of a run, in seconds of the feed's time axis
/// (`TransitBundle::time_origin_unix_s`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunCall {
    pub stop: u32,
    /// The same as `departure_s` at the first call.
    pub arrival_s: u32,
    /// The same as `arrival_s` at the last call.
    pub departure_s: u32,
    pub pickup_allowed: bool,
    pub drop_off_allowed: bool,
    /// Scheduled times, when results must show them beside the new ones.
    pub scheduled: Option<(u32, u32)>,
}

impl RunCall {
    pub fn new(stop: u32, arrival_s: u32, departure_s: u32) -> Self {
        Self {
            stop,
            arrival_s,
            departure_s,
            pickup_allowed: true,
            drop_off_allowed: true,
            scheduled: None,
        }
    }
}

/// One vehicle on one date.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRun {
    /// A trip of the base or an added one.
    pub trip: u32,
    /// The stops in order. Times must not decrease along the run.
    pub calls: Vec<RunCall>,
    /// What results say about the run. Edits use `None`: the edited timetable
    /// is the schedule.
    pub status: Option<TransitRunStatus>,
}

/// Changes to one prepared feed. Immutable; share it with an `Arc`.
///
/// Stops, routes, trips, shapes, runs and connections keep the numbers of the
/// base. Added ones are numbered from the size of the base on.
pub struct FeedOverlay {
    pub(crate) base: Arc<TransitBundle>,
    pub(crate) sizes: Sizes,
    /// Base runs that are removed or replaced.
    pub(crate) hidden: Arc<RunSet>,
    /// Base connections of the other runs. Not set when nothing is hidden.
    pub(crate) visible: RowSet,
    pub(crate) stops: Vec<TransitStop>,
    pub(crate) routes: Vec<TransitRoute>,
    pub(crate) trips: Vec<TransitTrip>,
    pub(crate) shapes: Vec<TransitShape>,
    pub(crate) changed_routes: BTreeMap<u32, TransitRoute>,
    pub(crate) fares: OverlayFares,
    /// Added and replaced runs, by departure.
    pub(crate) connections: Vec<TransitConnection>,
    /// Scheduled `(departure, arrival)` per connection, `NONE` without them.
    pub(crate) scheduled: Vec<(u32, u32)>,
    pub(crate) next: Vec<u32>,
    pub(crate) previous: Vec<u32>,
    /// Positions in `connections` by the stop they leave, in time order.
    departures: Csr<u32>,
    /// The same by the stop where they end, by arrival.
    arrivals: Csr<u32>,
    runs: BTreeMap<u32, NewRun>,
    added_runs: u32,
    pub(crate) max_ride_s: u32,
}

/// Fare data of added routes and stops. Without it they have no agency, zone,
/// network or area, and the fare rules of the feed do not price them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OverlayFares {
    /// Route number to the base route with the same agency and network.
    pub routes_like: BTreeMap<u32, u32>,
    /// Stop number to the base stop with the same zone and areas.
    pub stops_like: BTreeMap<u32, u32>,
    /// Route number to a price of its own for each ride.
    pub route_prices: BTreeMap<u32, RoutePrice>,
}

impl OverlayFares {
    pub fn is_empty(&self) -> bool {
        self.routes_like.is_empty() && self.stops_like.is_empty() && self.route_prices.is_empty()
    }
}

/// The price of one ride.
#[derive(Debug, Clone, PartialEq)]
pub struct RoutePrice {
    pub amount: f64,
    pub currency: String,
}

/// How much the base has.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Sizes {
    pub stops: u32,
    pub routes: u32,
    pub trips: u32,
    pub shapes: u32,
    pub runs: u32,
    pub connections: u32,
}

impl Sizes {
    pub fn of(router: &PreparedTransitRouter) -> Self {
        let bundle = router.bundle();
        Self {
            stops: bundle.stops.len() as u32,
            routes: bundle.routes.len() as u32,
            trips: bundle.trips.len() as u32,
            shapes: bundle.shapes.len() as u32,
            runs: router.timetable_shape().run_count as u32,
            connections: bundle.connections.len() as u32,
        }
    }
}

impl std::fmt::Debug for FeedOverlay {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("FeedOverlay")
            .field("feed_id", &self.base.feed_id)
            .field("hidden_runs", &self.hidden.len())
            .field("runs", &self.runs.len())
            .field("added_stops", &self.stops.len())
            .finish_non_exhaustive()
    }
}

impl FeedOverlay {
    /// The feed this overlay changes.
    pub fn feed_id(&self) -> &str {
        &self.base.feed_id
    }

    /// Whether the overlay was built on this very timetable.
    pub fn is_for(&self, router: &PreparedTransitRouter) -> bool {
        std::ptr::eq(Arc::as_ptr(&self.base), router.bundle())
    }

    pub fn sizes(&self) -> Sizes {
        self.sizes
    }

    /// True when the overlay changes nothing.
    pub fn is_empty(&self) -> bool {
        self.hidden.is_empty()
            && self.runs.is_empty()
            && self.stops.is_empty()
            && self.changed_routes.is_empty()
    }

    /// Base runs that the overlay removes or replaces.
    pub fn hidden_runs(&self) -> &RunSet {
        &self.hidden
    }

    /// The added and replaced runs, by run number.
    pub fn runs(&self) -> &BTreeMap<u32, NewRun> {
        &self.runs
    }

    pub fn added_stops(&self) -> &[TransitStop] {
        &self.stops
    }

    pub fn added_run_count(&self) -> u32 {
        self.added_runs
    }

    pub fn added_routes(&self) -> &[TransitRoute] {
        &self.routes
    }

    pub fn added_trips(&self) -> &[TransitTrip] {
        &self.trips
    }

    /// Base routes with another mode or other names.
    pub fn changed_routes(&self) -> &BTreeMap<u32, TransitRoute> {
        &self.changed_routes
    }

    /// Fare data of the added routes and stops.
    pub fn fares(&self) -> &OverlayFares {
        &self.fares
    }

    pub fn stop(&self, stop: u32) -> &TransitStop {
        match stop.checked_sub(self.sizes.stops) {
            None => &self.base.stops[stop as usize],
            Some(added) => &self.stops[added as usize],
        }
    }

    pub fn route(&self, route: u32) -> &TransitRoute {
        if let Some(changed) = self.changed_routes.get(&route) {
            return changed;
        }
        match route.checked_sub(self.sizes.routes) {
            None => &self.base.routes[route as usize],
            Some(added) => &self.routes[added as usize],
        }
    }

    pub fn trip(&self, trip: u32) -> &TransitTrip {
        match trip.checked_sub(self.sizes.trips) {
            None => &self.base.trips[trip as usize],
            Some(added) => &self.trips[added as usize],
        }
    }

    pub fn shape(&self, shape: u32) -> Option<&TransitShape> {
        match shape.checked_sub(self.sizes.shapes) {
            None => self.base.shapes.get(shape as usize),
            Some(added) => self.shapes.get(added as usize),
        }
    }

    /// Connections of the overlay that leave a stop at or after `from_s`, as
    /// positions in `connections`.
    pub(crate) fn departures_from(&self, stop: u32, from_s: u32) -> &[u32] {
        let row = self.departures.get(stop as usize).unwrap_or_default();
        let start =
            row.partition_point(|index| self.connections[*index as usize].departure_s < from_s);
        &row[start..]
    }

    /// Connections of the overlay that end at a stop by `limit_s`, in time
    /// order.
    pub(crate) fn arrivals_until(&self, stop: u32, limit_s: u32) -> &[u32] {
        let row = self.arrivals.get(stop as usize).unwrap_or_default();
        let end =
            row.partition_point(|index| self.connections[*index as usize].arrival_s <= limit_s);
        &row[..end]
    }

    /// Whether a connection of the overlay ends at a stop.
    pub(crate) fn reaches(&self, stop: u32) -> bool {
        self.arrivals
            .get(stop as usize)
            .is_some_and(|row| !row.is_empty())
    }

    /// Whether a connection of the overlay leaves a stop.
    pub(crate) fn touches(&self, stop: u32) -> bool {
        self.departures
            .get(stop as usize)
            .is_some_and(|row| !row.is_empty())
    }

    pub(crate) fn run_status(&self, run: u32) -> Option<TransitRunStatus> {
        self.runs.get(&run)?.status
    }

    /// Memory the overlay holds beside the base, about.
    pub fn bytes(&self) -> usize {
        let calls = self.runs.values().map(|run| run.calls.len()).sum::<usize>();
        self.hidden.bytes()
            + self.visible.words.len() * 8
            + self.connections.len() * (size_of::<TransitConnection>() + 8 + 8)
            + self.departures.bytes()
            + self.arrivals.bytes()
            + self.runs.len() * size_of::<NewRun>()
            + calls * size_of::<RunCall>()
    }
}

/// Builds a [`FeedOverlay`]. Every change names base items by their number in
/// the bundle and added items by the number the builder returned for them.
pub struct OverlayBuilder {
    base: Arc<TransitBundle>,
    sizes: Sizes,
    hidden: RunSet,
    stops: Vec<TransitStop>,
    routes: Vec<TransitRoute>,
    trips: Vec<TransitTrip>,
    shapes: Vec<TransitShape>,
    changed_routes: BTreeMap<u32, TransitRoute>,
    fares: OverlayFares,
    runs: BTreeMap<u32, NewRun>,
    added_runs: u32,
}

impl OverlayBuilder {
    /// An overlay without changes.
    pub fn new(router: &PreparedTransitRouter) -> Self {
        Self {
            base: router.shared_bundle(),
            sizes: Sizes::of(router),
            hidden: RunSet::default(),
            stops: Vec::new(),
            routes: Vec::new(),
            trips: Vec::new(),
            shapes: Vec::new(),
            changed_routes: BTreeMap::new(),
            fares: OverlayFares::default(),
            runs: BTreeMap::new(),
            added_runs: 0,
        }
    }

    /// Starts from the changes of `lower`, for changes on top of an edit.
    pub fn on(router: &PreparedTransitRouter, lower: &FeedOverlay) -> Result<Self> {
        ensure!(
            lower.is_for(router),
            "the overlay of feed '{}' was built on another import of the feed",
            lower.feed_id()
        );
        Ok(Self {
            base: Arc::clone(&lower.base),
            sizes: lower.sizes,
            hidden: (*lower.hidden).clone(),
            stops: lower.stops.clone(),
            routes: lower.routes.clone(),
            trips: lower.trips.clone(),
            shapes: lower.shapes.clone(),
            changed_routes: lower.changed_routes.clone(),
            fares: lower.fares.clone(),
            runs: lower.runs.clone(),
            added_runs: lower.added_runs,
        })
    }

    pub fn add_stop(&mut self, stop: TransitStop) -> u32 {
        self.stops.push(stop);
        self.sizes.stops + self.stops.len() as u32 - 1
    }

    pub fn add_route(&mut self, route: TransitRoute) -> u32 {
        self.routes.push(route);
        self.sizes.routes + self.routes.len() as u32 - 1
    }

    /// Adds a shape for added trips.
    pub fn add_shape(&mut self, shape: TransitShape) -> u32 {
        self.shapes.push(shape);
        self.sizes.shapes + self.shapes.len() as u32 - 1
    }

    /// Adds a trip. Its route and shape are base items or added before.
    pub fn add_trip(&mut self, trip: TransitTrip) -> Result<u32> {
        ensure!(
            trip.route_index < self.sizes.routes + self.routes.len() as u32,
            "trip '{}' names an unknown route",
            trip.trip_id
        );
        self.trips.push(trip);
        Ok(self.sizes.trips + self.trips.len() as u32 - 1)
    }

    /// Changes the mode or the names of a route. The number stays.
    pub fn replace_route(&mut self, route: u32, changed: TransitRoute) -> Result<()> {
        if let Some(added) = route.checked_sub(self.sizes.routes) {
            *self
                .routes
                .get_mut(added as usize)
                .context("unknown route")? = changed;
        } else {
            self.changed_routes.insert(route, changed);
        }
        Ok(())
    }

    /// Sets the fare data of added routes and stops.
    pub fn set_fares(&mut self, fares: OverlayFares) {
        self.fares = fares;
    }

    /// Takes a run out: a base run, or one of this overlay.
    pub fn remove_run(&mut self, run: u32) {
        self.runs.remove(&run);
        if run < self.sizes.runs {
            self.hidden.insert(run);
        }
    }

    /// Gives a run other times or stops. The run keeps its number.
    pub fn replace_run(&mut self, run: u32, changed: NewRun) -> Result<()> {
        ensure!(run < self.sizes.runs + self.added_runs, "unknown run {run}");
        self.check(&changed)?;
        if run < self.sizes.runs {
            self.hidden.insert(run);
        }
        self.runs.insert(run, changed);
        Ok(())
    }

    /// Adds a vehicle run and returns its number.
    pub fn add_run(&mut self, run: NewRun) -> Result<u32> {
        self.check(&run)?;
        let number = self.sizes.runs + self.added_runs;
        self.added_runs += 1;
        self.runs.insert(number, run);
        Ok(number)
    }

    /// The run as this overlay has it, when it has it.
    pub fn run(&self, run: u32) -> Option<&NewRun> {
        self.runs.get(&run)
    }

    pub fn is_removed(&self, run: u32) -> bool {
        self.hidden.contains(run) && !self.runs.contains_key(&run)
    }

    fn check(&self, run: &NewRun) -> Result<()> {
        ensure!(
            run.trip < self.sizes.trips + self.trips.len() as u32,
            "a run names an unknown trip"
        );
        ensure!(run.calls.len() >= 2, "a run needs at least two calls");
        let stops = self.sizes.stops + self.stops.len() as u32;
        let mut time_s = 0;
        for (index, call) in run.calls.iter().enumerate() {
            ensure!(call.stop < stops, "a run names an unknown stop");
            let arrival_s = if index == 0 {
                call.departure_s
            } else {
                call.arrival_s
            };
            if arrival_s < time_s || call.departure_s < arrival_s && index + 1 < run.calls.len() {
                bail!("the times of a run decrease");
            }
            time_s = call.departure_s.max(arrival_s);
        }
        Ok(())
    }

    pub fn finish(self) -> Arc<FeedOverlay> {
        let route_of = |trip: u32| match trip.checked_sub(self.sizes.trips) {
            None => self.base.trips[trip as usize].route_index,
            Some(added) => self.trips[added as usize].route_index,
        };
        // (connection, scheduled times, position in the run)
        let mut rows = Vec::new();
        for (&run_index, run) in &self.runs {
            let route_index = route_of(run.trip);
            for (position, pair) in run.calls.windows(2).enumerate() {
                let (from, to) = (&pair[0], &pair[1]);
                rows.push((
                    TransitConnection {
                        trip_index: run.trip,
                        run_index,
                        pickup_allowed: from.pickup_allowed,
                        drop_off_allowed: to.drop_off_allowed,
                        route_index,
                        from_stop_index: from.stop,
                        to_stop_index: to.stop,
                        departure_s: from.departure_s,
                        arrival_s: to.arrival_s,
                    },
                    (
                        from.scheduled.map_or(NONE, |times| times.1),
                        to.scheduled.map_or(NONE, |times| times.0),
                    ),
                    position,
                ));
            }
        }
        rows.sort_by_key(|(connection, _, position)| {
            (connection.departure_s, connection.run_index, *position)
        });
        let mut next = vec![NONE; rows.len()];
        let mut previous = vec![NONE; rows.len()];
        let mut last_of_run = HashMap::<u32, u32>::with_capacity(self.runs.len());
        for (index, (connection, _, _)) in rows.iter().enumerate() {
            if let Some(last) = last_of_run.insert(connection.run_index, index as u32) {
                next[last as usize] = index as u32;
                previous[index] = last;
            }
        }
        let connections = rows.iter().map(|row| row.0).collect::<Vec<_>>();
        let stops = self.sizes.stops as usize + self.stops.len();
        let by_stop = |key: fn(&TransitConnection) -> u32| {
            Csr::group(
                stops,
                connections
                    .iter()
                    .enumerate()
                    .map(|(index, connection)| (key(connection), index as u32)),
            )
        };
        // The connections are in order of departure, and so is each row.
        let departures = by_stop(|connection| connection.from_stop_index);
        let mut arrivals = by_stop(|connection| connection.to_stop_index);
        arrivals.for_each_row_mut(|row| {
            row.sort_by_key(|index| connections[*index as usize].arrival_s);
        });
        Arc::new(FeedOverlay {
            departures,
            arrivals,
            visible: RowSet::visible(&self.base.connections, &self.hidden),
            max_ride_s: connections
                .iter()
                .map(|connection| connection.arrival_s.saturating_sub(connection.departure_s))
                .max()
                .unwrap_or_default(),
            scheduled: rows.iter().map(|row| row.1).collect(),
            connections,
            next,
            previous,
            base: self.base,
            sizes: self.sizes,
            hidden: Arc::new(self.hidden),
            stops: self.stops,
            routes: self.routes,
            trips: self.trips,
            shapes: self.shapes,
            changed_routes: self.changed_routes,
            fares: self.fares,
            runs: self.runs,
            added_runs: self.added_runs,
        })
    }
}

/// Finds the runs of a trip and their calls in a bundle with run details.
/// It stays valid as long as the feed is loaded.
pub struct RunLookup {
    router: Arc<PreparedTransitRouter>,
    details: Arc<TransitRunDetails>,
    day_offsets_s: Vec<u32>,
    /// Trips in order of their ids.
    trips_by_id: Vec<u32>,
    /// Stops in order of their ids.
    stops_by_id: Vec<u32>,
}

/// One run of a trip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RunRef {
    pub trip: u32,
    pub run: u32,
    /// Position in the bundle's `service_dates`.
    pub date: u32,
    /// First departure on the feed's time axis.
    pub start_s: u32,
    /// For a trip in `frequencies.txt`: its start in seconds of the service
    /// day, and the headway.
    pub frequency_start: Option<(u32, u32)>,
}

fn sorted_by_id<T>(items: &[T], id: impl Fn(&T) -> &str) -> Vec<u32> {
    let mut order = (0..items.len() as u32).collect::<Vec<_>>();
    order.sort_by(|a, b| id(&items[*a as usize]).cmp(id(&items[*b as usize])));
    order
}

impl RunLookup {
    /// Fails for a bundle that was imported without the details.
    pub fn new(router: Arc<PreparedTransitRouter>) -> Result<Self> {
        let bundle = router.bundle();
        let Some(details) = bundle.details.clone() else {
            bail!(reimport_message(&bundle.feed_id));
        };
        let dates = bundle
            .service_dates
            .iter()
            .map(|date| parse_iso_date(date))
            .collect::<Result<Vec<_>>>()?;
        let (_, day_offsets_s) = service_time_basis(&bundle.agency_timezone, &dates)?;
        Ok(Self {
            details,
            day_offsets_s,
            trips_by_id: sorted_by_id(&bundle.trips, |trip| &trip.trip_id),
            stops_by_id: sorted_by_id(&bundle.stops, |stop| &stop.stop_id),
            router,
        })
    }

    pub fn router(&self) -> &Arc<PreparedTransitRouter> {
        &self.router
    }

    pub fn details(&self) -> &TransitRunDetails {
        &self.details
    }

    pub fn trip(&self, trip_id: &str) -> Option<u32> {
        let trips = &self.router.bundle().trips;
        let position = self
            .trips_by_id
            .binary_search_by(|trip| trips[*trip as usize].trip_id.as_str().cmp(trip_id))
            .ok()?;
        Some(self.trips_by_id[position])
    }

    pub fn stop(&self, stop_id: &str) -> Option<u32> {
        let stops = &self.router.bundle().stops;
        let position = self
            .stops_by_id
            .binary_search_by(|stop| stops[*stop as usize].stop_id.as_str().cmp(stop_id))
            .ok()?;
        Some(self.stops_by_id[position])
    }

    /// Start of a service date on the feed's time axis.
    pub fn day_offset_s(&self, date: u32) -> Option<u32> {
        self.day_offsets_s.get(date as usize).copied()
    }

    /// Position of a `YYYYMMDD` date in the service window.
    pub fn date(&self, gtfs_date: &str) -> Option<u32> {
        let dates = &self.router.bundle().service_dates;
        (gtfs_date.len() == 8 && gtfs_date.is_ascii()).then_some(())?;
        dates
            .iter()
            .position(|date| {
                let mut digits = date.bytes().filter(|byte| *byte != b'-');
                gtfs_date.bytes().all(|byte| digits.next() == Some(byte))
            })
            .map(|index| index as u32)
    }

    pub fn detail(&self, trip: u32) -> &TransitTripDetail {
        &self.details.trips[trip as usize]
    }

    /// `stop_sequence` of each call of a trip.
    pub fn sequences(&self, trip: u32) -> &[u32] {
        &self.details.sequences[self.detail(trip).sequence as usize]
    }

    /// Whether the departures of a frequency trip are a schedule.
    pub fn exact_times(&self, trip: u32) -> bool {
        self.details
            .starts
            .get(self.detail(trip).starts as usize)
            .is_none_or(|starts| starts.exact)
    }

    /// The runs of a trip in the service window, in order.
    pub fn runs(&self, trip: u32) -> impl Iterator<Item = RunRef> + '_ {
        let detail = *self.detail(trip);
        let starts = self.details.starts.get(detail.starts as usize);
        let per_date = starts.map_or(1, |starts| starts.departures.len() as u32);
        let calls = self.sequences(trip).len();
        let dates = &self.details.date_sets[detail.dates as usize];
        let dates = if calls == 0 { &[] } else { dates.as_slice() };
        dates.iter().enumerate().flat_map(move |(position, &date)| {
            let day_s = self.day_offsets_s[date as usize];
            (0..per_date).map(move |slot| {
                let frequency_start = starts.map(|starts| starts.departures[slot as usize]);
                let departure_s =
                    frequency_start.map_or(detail.first_departure_s, |(start_s, _)| start_s);
                RunRef {
                    trip,
                    run: detail.first_run + position as u32 * per_date + slot,
                    date,
                    start_s: day_s.saturating_add(departure_s),
                    frequency_start,
                }
            })
        })
    }

    /// The scheduled calls of a run, read from the timetable.
    pub fn calls(&self, run: &RunRef) -> Vec<RunCall> {
        let bundle = self.router.bundle();
        let departures = self.router.departure_index();
        let first_stop = self.detail(run.trip).first_stop;
        let row = departures
            .by_stop
            .get(first_stop as usize)
            .unwrap_or_default();
        let start = row
            .partition_point(|index| bundle.connections[*index as usize].departure_s < run.start_s);
        // A run that comes back to its first stop leaves it again later.
        let first = row[start..]
            .iter()
            .copied()
            .take_while(|index| bundle.connections[*index as usize].departure_s == run.start_s)
            .find(|index| bundle.connections[*index as usize].run_index == run.run);
        calls_from(&self.router, first.unwrap_or(NONE))
    }
}

/// The scheduled calls of a run from one of its connections on.
pub fn calls_from(router: &PreparedTransitRouter, connection: u32) -> Vec<RunCall> {
    let connections = &router.bundle().connections;
    let next = &router.departure_index().next_connection;
    let mut calls = Vec::<RunCall>::new();
    let mut cursor = connection;
    while let Some(connection) = connections.get(cursor as usize) {
        if let Some(last) = calls.last_mut() {
            last.departure_s = connection.departure_s;
            last.pickup_allowed = connection.pickup_allowed;
        } else {
            calls.push(RunCall {
                pickup_allowed: connection.pickup_allowed,
                drop_off_allowed: false,
                ..RunCall::new(
                    connection.from_stop_index,
                    connection.departure_s,
                    connection.departure_s,
                )
            });
        }
        calls.push(RunCall {
            pickup_allowed: false,
            drop_off_allowed: connection.drop_off_allowed,
            ..RunCall::new(
                connection.to_stop_index,
                connection.arrival_s,
                connection.arrival_s,
            )
        });
        cursor = next[cursor as usize];
    }
    for call in &mut calls {
        call.scheduled = Some((call.arrival_s, call.departure_s));
    }
    calls
}
