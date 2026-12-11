//! The pattern timetable: an alternative layout and router for feeds that do
//! not fit in memory as one connection per stop pair and service date.
//!
//! Trips that make the same calls (stops, pickup and drop-off flags) on the
//! same route and never overtake each other form a *pattern*. A trip is
//! stored once for the whole calendar: its start time, the number of its
//! travel-time profile, and the number of its service-day bitset. Profiles
//! and bitsets are shared, so the size grows with the number of trips and not
//! with the number of service dates.
//!
//! Times are `u32` seconds. A long-distance trip lasts longer than the 65,535
//! seconds of a `u16`, and the shared profiles are a small part of the file.
//!
//! Every array a query reads is a raw section of the bundle file and is used
//! in place from the memory map ([`file`]). Nothing is rebuilt at load.
//!
//! The router ([`raptor`]) runs rounds over patterns (RAPTOR; Delling, Pajor
//! and Werneck 2012), one round per boarding, with the boarding, transfer and
//! slack rules of the connection engine, `netweevil_transit`.

mod build;
mod feed;
mod file;
mod import;
mod intern;
mod journey;
mod raptor;
mod router;
mod service_area;

use anyhow::{Result, ensure};
use bytemuck::{Pod, Zeroable};
use netweevil_core::Column;
use serde::{Deserialize, Serialize};

use netweevil_transit::{
    TransitMode, TransitRoute, TransitStop, TransitStopBindingSummary, TransitStopBindingTable,
    TransitStopBindingTarget,
};

pub use feed::{TransitFeedRouter, remove_other_layout_bundle};
pub use import::{
    MAX_AUTOMATIC_SERVICE_DAYS, PatternImportOptions, PatternImportSummary, import_gtfs_patterns,
};
pub use router::PatternTransitRouter;

use file::{Sections, Strings};

/// Version of [`Header`] and of the array order in [`PatternTimetable::sections`].
const SCHEMA_VERSION: u32 = 1;

/// Radius of the stored stop-to-stop walks; the default of
/// `modes.max_transfer_distance_m`. Requests with a longer radius compute
/// theirs.
pub(crate) const STORED_WALK_RADIUS_M: f64 = 500.0;

/// Bits of an entry of `pattern_stops` and of the positions in
/// `stop_patterns`.
const PICKUP: u32 = 1 << 31;
const DROP_OFF: u32 = 1 << 30;
const STOP_MASK: u32 = DROP_OFF - 1;

/// Bit of a shape range: the points are `f64`.
const LONG_SHAPE: u64 = 1 << 63;

/// Bits of an entry of `stop_flags`.
const RULE_ORIGIN: u8 = 1;
const RULE_DESTINATION: u8 = 2;

/// Route modes by stored number.
const MODES: [TransitMode; 11] = [
    TransitMode::Tram,
    TransitMode::Subway,
    TransitMode::Rail,
    TransitMode::Bus,
    TransitMode::Ferry,
    TransitMode::CableCar,
    TransitMode::Gondola,
    TransitMode::Funicular,
    TransitMode::Coach,
    TransitMode::Air,
    TransitMode::Other,
];

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct Header {
    schema_version: u32,
    feed_id: String,
    source_label: String,
    agency_timezone: String,
    time_origin_unix_s: i64,
    service_dates: Vec<String>,
    /// Start of each service day (GTFS zero) in seconds from the time origin.
    /// `day_offsets_s[i]` belongs to `service_dates[i]`.
    day_offsets_s: Vec<u32>,
    /// Words of one service-day bitset.
    day_words: u32,
    /// Largest time of any call relative to the start of its service day.
    max_call_s: u32,
    import_diagnostics: Vec<String>,
    /// Explicit street-network targets of stops, by stop index.
    bindings: Vec<(u32, TransitStopBindingTarget)>,
    connection_count: u64,
    transfer_rule_count: u64,
}

/// One pattern. The calls, trips and times are ranges of the flat arrays.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct Pattern {
    route: u32,
    /// The GTFS trip that transfer rules name, or [`NONE`]. Such a trip has
    /// patterns of its own, so a transfer rule applies to a whole pattern.
    rule_trip: u32,
    /// Bitset of the days on which any trip runs.
    days: u32,
    first_stop: u32,
    stop_count: u32,
    first_trip: u32,
    trip_count: u32,
    profile_count: u32,
    /// First entry in `profiles`. Two columns per call: arrivals, then
    /// departures, one value per profile, in seconds after the trip start.
    first_profile: u64,
}

/// A trip of a pattern: the departure from the first call in seconds of the
/// service day (past 24 h for a late trip), and its travel-time profile.
#[repr(C)]
#[derive(Debug, Clone, Copy)]
struct PatternTrip {
    start_s: u32,
    profile: u32,
}

/// A restrictive `transfers.txt` rule between two stops. Selectors that are
/// not set are [`NONE`].
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct StoredRule {
    from_stop: u32,
    to_stop: u32,
    from_route: u32,
    to_route: u32,
    from_trip: u32,
    to_trip: u32,
    forbidden: u32,
    min_transfer_time_s: u32,
}

// SAFETY: these `repr(C)` structs hold `u32` fields only (`Pattern` has eight
// of them before a `u64`), so they have no padding and every bit pattern is
// valid.
unsafe impl Zeroable for Pattern {}
unsafe impl Pod for Pattern {}
unsafe impl Zeroable for PatternTrip {}
unsafe impl Pod for PatternTrip {}
unsafe impl Zeroable for StoredRule {}
unsafe impl Pod for StoredRule {}
const _: () = assert!(size_of::<Pattern>() == 40 && size_of::<StoredRule>() == 32);

/// A feed in the pattern layout; see the module documentation.
#[derive(Debug, Clone, Default)]
pub struct PatternTimetable {
    header: Header,

    /// `[lon, lat]` per stop.
    stop_points: Column<[f64; 2]>,
    stop_ids: Strings,
    stop_names: Strings,
    stop_flags: Column<u8>,
    /// Stop indexes ordered by stop id.
    stops_by_id: Column<u32>,

    /// Occupied cells of the stop grid, sorted, with their stops.
    grid_cells: Column<[i32; 2]>,
    grid_offsets: Column<u32>,
    grid_stops: Column<u32>,

    /// Straight-line walks within [`STORED_WALK_RADIUS_M`] per stop, nearest
    /// first. They are symmetric, so they serve both search directions.
    walk_offsets: Column<u32>,
    walk_stops: Column<u32>,
    walk_distances_m: Column<f64>,

    /// Sorted by stop pair, most specific rule first.
    rules: Column<StoredRule>,

    route_ids: Strings,
    route_short_names: Strings,
    route_long_names: Strings,
    route_modes: Column<u8>,

    /// GTFS trips.
    trip_ids: Strings,
    trip_headsigns: Column<u32>,
    trip_shapes: Column<u32>,
    headsigns: Strings,

    /// First and last point (exclusive) of each shape. The points are in
    /// `shape_points_e7`, in 1e-7 degrees, or in `shape_points` when the
    /// first has [`LONG_SHAPE`]: some coordinate has more decimals.
    shape_ranges: Column<[u64; 2]>,
    shape_points_e7: Column<[i32; 2]>,
    shape_points: Column<[f64; 2]>,

    /// Distinct service-day bitsets, `header.day_words` words each.
    day_sets: Column<u64>,

    patterns: Column<Pattern>,
    pattern_stops: Column<u32>,
    profiles: Column<u32>,
    pattern_trips: Column<PatternTrip>,
    /// Service-day bitset of each pattern trip.
    pattern_trip_days: Column<u32>,
    /// GTFS trip of each pattern trip. A trip with `frequencies.txt` has one
    /// pattern trip per departure.
    pattern_trip_gtfs: Column<u32>,

    /// `[pattern, position]` of the calls at each stop. The position has the
    /// flags of the call.
    stop_pattern_offsets: Column<u32>,
    stop_patterns: Column<[u32; 2]>,
}

impl PatternTimetable {
    /// The arrays in file order. A change here needs a new
    /// [`SCHEMA_VERSION`].
    fn sections(&mut self, visit: &mut impl Sections) -> Result<()> {
        visit.section(&mut self.stop_points)?;
        visit.strings(&mut self.stop_ids)?;
        visit.strings(&mut self.stop_names)?;
        visit.section(&mut self.stop_flags)?;
        visit.section(&mut self.stops_by_id)?;
        visit.section(&mut self.grid_cells)?;
        visit.section(&mut self.grid_offsets)?;
        visit.section(&mut self.grid_stops)?;
        visit.section(&mut self.walk_offsets)?;
        visit.section(&mut self.walk_stops)?;
        visit.section(&mut self.walk_distances_m)?;
        visit.section(&mut self.rules)?;
        visit.strings(&mut self.route_ids)?;
        visit.strings(&mut self.route_short_names)?;
        visit.strings(&mut self.route_long_names)?;
        visit.section(&mut self.route_modes)?;
        visit.strings(&mut self.trip_ids)?;
        visit.section(&mut self.trip_headsigns)?;
        visit.section(&mut self.trip_shapes)?;
        visit.strings(&mut self.headsigns)?;
        visit.section(&mut self.shape_ranges)?;
        visit.section(&mut self.shape_points_e7)?;
        visit.section(&mut self.shape_points)?;
        visit.section(&mut self.day_sets)?;
        visit.section(&mut self.patterns)?;
        visit.section(&mut self.pattern_stops)?;
        visit.section(&mut self.profiles)?;
        visit.section(&mut self.pattern_trips)?;
        visit.section(&mut self.pattern_trip_days)?;
        visit.section(&mut self.pattern_trip_gtfs)?;
        visit.section(&mut self.stop_pattern_offsets)?;
        visit.section(&mut self.stop_patterns)
    }

    /// Checks that the arrays fit together, without reading them.
    fn check(&self) -> Result<()> {
        ensure!(
            self.header.schema_version == SCHEMA_VERSION,
            "the timetable has schema version {}; expected {SCHEMA_VERSION}; re-import the GTFS feed",
            self.header.schema_version
        );
        let stops = self.stop_points.len();
        let trips = self.pattern_trips.len();
        let offsets = |offsets: &[u32], rows: usize, values: usize| {
            offsets.len() == rows + 1 && offsets.last().is_some_and(|end| *end as usize == values)
        };
        ensure!(
            self.stop_ids.len() == stops
                && self.stop_names.len() == stops
                && self.stop_flags.len() == stops
                && self.stops_by_id.len() == stops
                && self.grid_stops.len() == stops
                && offsets(&self.grid_offsets, self.grid_cells.len(), stops)
                && offsets(&self.walk_offsets, stops, self.walk_stops.len())
                && self.walk_distances_m.len() == self.walk_stops.len()
                && self.route_modes.len() == self.route_ids.len()
                && self.trip_headsigns.len() == self.trip_ids.len()
                && self.trip_shapes.len() == self.trip_ids.len()
                && self.pattern_trip_days.len() == trips
                && self.pattern_trip_gtfs.len() == trips
                && offsets(&self.stop_pattern_offsets, stops, self.stop_patterns.len())
                && self.header.day_offsets_s.len() == self.header.service_dates.len()
                && !self.header.day_offsets_s.is_empty(),
            "the arrays of the timetable do not fit together"
        );
        Ok(())
    }

    pub fn feed_id(&self) -> &str {
        &self.header.feed_id
    }

    pub fn stop_count(&self) -> usize {
        self.stop_points.len()
    }

    pub fn pattern_count(&self) -> usize {
        self.patterns.len()
    }

    /// Trips of all patterns; a frequency-based trip counts once per
    /// departure.
    pub fn pattern_trip_count(&self) -> usize {
        self.pattern_trips.len()
    }

    pub fn service_dates(&self) -> &[String] {
        &self.header.service_dates
    }

    /// A stop as the street estimators take it.
    pub fn stop(&self, stop: u32) -> TransitStop {
        let [lon, lat] = self.stop_points[stop as usize];
        TransitStop {
            stop_id: self.stop_ids.get(stop).to_string(),
            name: self.stop_names.get(stop).to_string(),
            lon,
            lat,
            binding: self
                .header
                .bindings
                .binary_search_by_key(&stop, |(bound, _)| *bound)
                .ok()
                .map(|index| self.header.bindings[index].1.clone()),
        }
    }

    /// Whether any pattern calls at the stop.
    pub fn stop_is_served(&self, stop: u32) -> bool {
        !self.stop_calls(stop).is_empty()
    }

    pub fn stop_index(&self, stop_id: &str) -> Option<u32> {
        let at = self
            .stops_by_id
            .partition_point(|stop| self.stop_ids.get(*stop) < stop_id);
        let stop = *self.stops_by_id.get(at)?;
        (self.stop_ids.get(stop) == stop_id).then_some(stop)
    }

    /// A bundle with every stop of the feed and no timetable: what transfer
    /// table builds and street estimators read of a feed.
    pub fn stops_bundle(&self) -> netweevil_transit::TransitBundle {
        let mut bundle = self.frame();
        bundle.stops = (0..self.stop_count() as u32)
            .map(|stop| self.stop(stop))
            .collect();
        bundle
    }

    /// A bundle with the identity and service window of the feed only.
    fn frame(&self) -> netweevil_transit::TransitBundle {
        netweevil_transit::TransitBundle {
            schema_version: netweevil_transit::TRANSIT_BUNDLE_SCHEMA_VERSION,
            feed_id: self.header.feed_id.clone(),
            source_label: self.header.source_label.clone(),
            service_dates: self.header.service_dates.clone(),
            agency_timezone: self.header.agency_timezone.clone(),
            time_origin_unix_s: self.header.time_origin_unix_s,
            stops: Vec::new(),
            routes: Vec::new(),
            trips: Vec::new(),
            shapes: Vec::new(),
            connections: Vec::new(),
            transfer_rules: Vec::new(),
            import_diagnostics: self.header.import_diagnostics.clone(),
            fares: None,
            details: None,
        }
    }

    /// Replaces the stop bindings. Nothing changes when the table has an
    /// unknown stop or an invalid target.
    pub fn apply_stop_bindings(
        &mut self,
        table: &TransitStopBindingTable,
    ) -> Result<TransitStopBindingSummary> {
        let mut bundle = self.stops_bundle();
        let summary = netweevil_transit::apply_transit_stop_bindings(&mut bundle, table)?;
        self.header.bindings = bundle
            .stops
            .into_iter()
            .enumerate()
            .filter_map(|(stop, record)| Some((stop as u32, record.binding?)))
            .collect();
        Ok(summary)
    }

    fn route(&self, route: u32) -> TransitRoute {
        TransitRoute {
            route_id: self.route_ids.get(route).to_string(),
            short_name: self.route_short_names.get(route).to_string(),
            long_name: self.route_long_names.get(route).to_string(),
            mode: self.route_mode(route),
        }
    }

    /// The routes in feed order and the number of imported trips of each.
    pub fn routes(&self) -> Vec<(TransitRoute, usize)> {
        let mut counts = vec![0; self.route_ids.len()];
        let mut counted = vec![false; self.trip_ids.len()];
        for pattern in self.patterns.iter() {
            let trips =
                pattern.first_trip as usize..(pattern.first_trip + pattern.trip_count) as usize;
            for trip in &self.pattern_trip_gtfs[trips] {
                // A frequency-based trip has many runs.
                if !std::mem::replace(&mut counted[*trip as usize], true) {
                    counts[pattern.route as usize] += 1;
                }
            }
        }
        (0..).map(|route| self.route(route)).zip(counts).collect()
    }

    fn route_mode(&self, route: u32) -> TransitMode {
        MODES
            .get(self.route_modes[route as usize] as usize)
            .copied()
            .unwrap_or(TransitMode::Other)
    }

    #[inline]
    fn calls(&self, pattern: &Pattern) -> &[u32] {
        &self.pattern_stops[pattern.first_stop as usize..][..pattern.stop_count as usize]
    }

    #[inline]
    fn trips(&self, pattern: &Pattern) -> &[PatternTrip] {
        &self.pattern_trips[pattern.first_trip as usize..][..pattern.trip_count as usize]
    }

    /// `[pattern, position and flags]` of the calls at a stop.
    #[inline]
    fn stop_calls(&self, stop: u32) -> &[[u32; 2]] {
        let stop = stop as usize;
        &self.stop_patterns
            [self.stop_pattern_offsets[stop] as usize..self.stop_pattern_offsets[stop + 1] as usize]
    }

    /// Arrival times of a call after the trip start, one per profile.
    #[inline]
    fn arrivals(&self, pattern: &Pattern, position: u32) -> &[u32] {
        self.profile_column(pattern, 2 * position)
    }

    /// Departure times of a call after the trip start, one per profile.
    #[inline]
    fn departures(&self, pattern: &Pattern, position: u32) -> &[u32] {
        self.profile_column(pattern, 2 * position + 1)
    }

    #[inline]
    fn profile_column(&self, pattern: &Pattern, column: u32) -> &[u32] {
        let length = pattern.profile_count as usize;
        &self.profiles[pattern.first_profile as usize + column as usize * length..][..length]
    }

    /// Whether the bitset `set` has `day`.
    #[inline]
    fn runs_on(&self, set: u32, day: u32) -> bool {
        let word = set as usize * self.header.day_words as usize + (day / 64) as usize;
        self.day_sets[word] >> (day % 64) & 1 != 0
    }
}

#[cfg(test)]
use netweevil_transit::*;
/// The fixtures name their feed type by its path in `netweevil-transit`.
#[cfg(test)]
mod gtfs {
    pub(crate) use netweevil_transit::internals::{GtfsFiles, build_bundle_from_files};
}
#[cfg(test)]
#[path = "../../transit/src/tests/fixtures.rs"]
#[allow(dead_code)]
mod fixtures;
#[cfg(test)]
mod tests;
