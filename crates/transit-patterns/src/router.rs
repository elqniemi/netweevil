//! Route requests against a pattern timetable.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use netweevil_core::Column;
use rayon::prelude::*;

use super::raptor::{Scratch, Search};
use super::{PatternTimetable, STORED_WALK_RADIUS_M};
use netweevil_transit::internals::index_transit_transfers;
use netweevil_transit::internals::unreachable_transit_route_diagnostic;
use netweevil_transit::internals::{StopCandidate, StreetCandidate, best_street_candidates_of};
use netweevil_transit::internals::{
    haversine_m, seconds_for_distance, transit_leg_minimums_enabled,
};
use netweevil_transit::{
    AccessMode, TransitBundle, TransitModeOptions, TransitOutcome, TransitPoint,
    TransitRouteRequest, TransitRouteResult, TransitRouteSummary, TransitServiceAreaRequest,
    TransitServiceAreaResult, TransitStreetPath,
};
use netweevil_transit::{PackedTransitTransferTable, StreetTimeEstimator};

/// Vehicles may run this far past the end of the search window (before its
/// start for arrive-by), as in the connection engine.
const WINDOW_TAIL_S: u32 = 6 * 60 * 60;

const GRID_CELL_DEGREES: f64 = 0.01;

/// Routes requests over a [`PatternTimetable`]. It answers the same requests
/// as [`netweevil_transit::PreparedTransitRouter`] with the same boarding, transfer and
/// slack rules, except for the features listed in [`Self::unsupported`].
pub struct PatternTransitRouter {
    pub(super) timetable: Arc<PatternTimetable>,
    /// The feed without stops and timetable, for the time helpers.
    pub(super) frame: TransitBundle,
    network_walks: BTreeMap<String, Arc<WalkSet>>,
    stored_walks: Arc<WalkSet>,
    /// Walks of the latest radius above the stored one.
    wide_walks: Mutex<Option<(u64, Arc<WalkSet>)>>,
    scratch: Mutex<Vec<Scratch>>,
}

impl PatternTransitRouter {
    pub fn new(timetable: Arc<PatternTimetable>) -> Self {
        Self {
            frame: timetable.frame(),
            stored_walks: Arc::new(WalkSet::straight(Walks {
                offsets: timetable.walk_offsets.clone(),
                stops: timetable.walk_stops.clone(),
                distances_m: timetable.walk_distances_m.clone(),
                ..Walks::default()
            })),
            timetable,
            network_walks: BTreeMap::new(),
            wide_walks: Mutex::new(None),
            scratch: Mutex::new(Vec::new()),
        }
    }

    /// Adds directed, profile-specific network transfer tables, selected by
    /// `modes.transfer_profile_id`.
    pub fn with_transfer_tables(mut self, tables: Vec<PackedTransitTransferTable>) -> Result<Self> {
        for table in tables {
            let profile_id = table.profile_id.clone();
            let walks = WalkSet::network(&self.timetable, table)?;
            if self
                .network_walks
                .insert(profile_id.clone(), Arc::new(walks))
                .is_some()
            {
                bail!("duplicate transit transfer table profile_id '{profile_id}'");
            }
        }
        Ok(self)
    }

    pub fn timetable(&self) -> &PatternTimetable {
        &self.timetable
    }

    pub fn shared_timetable(&self) -> Arc<PatternTimetable> {
        Arc::clone(&self.timetable)
    }

    pub fn transfer_profile_ids(&self) -> Vec<&str> {
        self.network_walks.keys().map(String::as_str).collect()
    }

    /// The routed transfer table of a profile.
    pub fn transfer_table(&self, profile_id: &str) -> Option<&PackedTransitTransferTable> {
        self.network_walks.get(profile_id)?.table.as_ref()
    }

    /// The error for a feature that needs the connection timetable.
    pub fn unsupported(feed_id: &str, feature: &str) -> anyhow::Error {
        anyhow::anyhow!(
            "{feature} is not supported by the pattern timetable of transit feed '{feed_id}'; import the feed with the default timetable ('connections') to use it"
        )
    }

    pub(super) fn refuse(&self, feature: &str) -> Result<()> {
        Err(Self::unsupported(self.timetable.feed_id(), feature))
    }

    pub fn execute_route(&self, request: &TransitRouteRequest) -> Result<TransitRouteResult> {
        self.execute_route_with_street_estimator(request, None)
    }

    /// See [`netweevil_transit::PreparedTransitRouter::execute_route_with_street_estimator`].
    pub fn execute_route_with_street_estimator(
        &self,
        request: &TransitRouteRequest,
        street_estimator: Option<&dyn StreetTimeEstimator>,
    ) -> Result<TransitRouteResult> {
        for (side, point) in [
            ("origin", &request.origin),
            ("destination", &request.destination),
        ] {
            if !point.lon.is_finite() || !point.lat.is_finite() {
                bail!("transit {side} '{}' needs lon and lat", point.id);
            }
        }
        if request.fares.is_some() {
            self.refuse("'fares'")?;
        }
        if request.alternatives.max_routes > 1 {
            self.refuse("'alternatives.max_routes' above 1")?;
        }
        if transit_leg_minimums_enabled(&request.modes) {
            self.refuse("a minimum transit leg duration or distance")?;
        }
        let walks = self.walks_for(&request.modes)?;
        let access_modes = request.modes.validated_access_modes()?;
        let egress_modes = request.modes.validated_egress_modes()?;
        let time_s = netweevil_transit::internals::request_time_seconds(
            &self.frame,
            &request.time.datetime,
        )?;
        let window_s = request.time.search_window_s;
        let arrive_by = request.time.arrive_by;

        let street = |point, modes: &[AccessMode], egress| {
            self.street_candidates(point, modes, &request.modes, egress, street_estimator)
        };
        let access = street(&request.origin, &access_modes, false);
        let egress = street(&request.destination, &egress_modes, true);
        let unreachable = |diagnostic: String| {
            let mut diagnostics = vec![diagnostic];
            diagnostics.extend(self.frame.import_diagnostics.iter().cloned());
            TransitRouteResult {
                route_id: request.route_id.clone(),
                time_context: self.frame.time_context(),
                outcome: TransitOutcome::Unreachable,
                summary: TransitRouteSummary {
                    departure_s: if arrive_by { 0 } else { time_s },
                    ..TransitRouteSummary::default()
                },
                legs: Vec::new(),
                stops: Vec::new(),
                stop_segments: Vec::new(),
                diagnostics,
                alternatives: Vec::new(),
                feeds: Vec::new(),
                realtime: None,
            }
        };
        if access.is_empty() || egress.is_empty() {
            return Ok(unreachable(format!(
                "no stop found within access/egress limits (access candidates {}, egress candidates {})",
                access.len(),
                egress.len()
            )));
        }
        let times = |candidates: &[StreetCandidate]| {
            candidates
                .iter()
                .map(|candidate| (candidate.stop_index, candidate.time_s))
                .collect::<Vec<_>>()
        };
        let (access_times, egress_times) = (times(&access), times(&egress));
        let found = self.with_scratch(|scratch| {
            if arrive_by {
                let start_s = time_s.saturating_sub(window_s);
                let floor_s = start_s.saturating_sub(WINDOW_TAIL_S);
                Search::new(&self.timetable, &request.modes, &walks, floor_s, time_s)
                    .latest_departure(
                        scratch,
                        &access_times,
                        &egress_times,
                        time_s,
                        start_s,
                        floor_s,
                        None,
                    )
            } else {
                let end_s = time_s.saturating_add(window_s);
                Search::new(&self.timetable, &request.modes, &walks, time_s, end_s)
                    .earliest_arrival(
                        scratch,
                        &access_times,
                        &egress_times,
                        time_s,
                        end_s,
                        end_s.saturating_add(WINDOW_TAIL_S),
                        None,
                    )
            }
        })?;
        let Some(found) = found else {
            return Ok(unreachable(unreachable_transit_route_diagnostic(
                request, false,
            )));
        };
        let departure_s = if arrive_by { found.time_s } else { time_s };
        self.route_result(request, &walks, &access, &egress, departure_s, &found.rides)
    }

    pub fn execute_service_area(
        &self,
        request: &TransitServiceAreaRequest,
    ) -> Result<TransitServiceAreaResult> {
        self.execute_service_area_with_street_estimator(request, None)
    }

    pub(super) fn with_scratch<R>(&self, run: impl FnOnce(&mut Scratch) -> R) -> R {
        let pool = || {
            self.scratch
                .lock()
                .expect("transit scratch pool is poisoned")
        };
        let mut scratch = pool().pop().unwrap_or_default();
        let result = run(&mut scratch);
        pool().push(scratch);
        result
    }

    pub(super) fn street_candidates(
        &self,
        point: &TransitPoint,
        street_modes: &[AccessMode],
        modes: &TransitModeOptions,
        egress: bool,
        street_estimator: Option<&dyn StreetTimeEstimator>,
    ) -> Vec<StreetCandidate> {
        best_street_candidates_of(
            |max_distance_m| {
                self.timetable
                    .nearby_stops(point.lon, point.lat, max_distance_m)
            },
            |stop| Cow::Owned(self.timetable.stop(stop)),
            street_estimator,
            point,
            street_modes,
            modes,
            egress,
        )
    }

    pub(super) fn walks_for(&self, modes: &TransitModeOptions) -> Result<Arc<WalkSet>> {
        let radius_m = modes.max_transfer_distance_m;
        if !radius_m.is_finite() || radius_m < 0.0 {
            bail!("max_transfer_distance_m must be finite and nonnegative");
        }
        if let Some(profile_id) = modes.transfer_profile_id.as_deref() {
            return self.network_walks.get(profile_id).cloned().with_context(|| {
                format!(
                    "transit transfer profile '{profile_id}' is not loaded; available profiles: {:?}",
                    self.transfer_profile_ids()
                )
            });
        }
        if radius_m <= STORED_WALK_RADIUS_M {
            return Ok(Arc::clone(&self.stored_walks));
        }
        let mut cache = self
            .wide_walks
            .lock()
            .expect("transit transfer cache is poisoned");
        if let Some((radius, walks)) = cache.as_ref()
            && *radius == radius_m.to_bits()
        {
            return Ok(Arc::clone(walks));
        }
        let walks = Arc::new(WalkSet::straight(self.timetable.compute_walks(radius_m)?));
        *cache = Some((radius_m.to_bits(), Arc::clone(&walks)));
        Ok(walks)
    }

    /// A bundle with the stops that a result names and nothing else, for
    /// hosts that look them up by id.
    pub fn result_stops(&self, result: &TransitRouteResult) -> TransitBundle {
        let mut stops =
            result
                .legs
                .iter()
                .flat_map(|leg| [leg.from_id.as_str(), leg.to_id.as_str()])
                .chain(result.stops.iter().map(|stop| stop.stop_id.as_str()))
                .chain(result.stop_segments.iter().flat_map(|segment| {
                    [segment.from_stop_id.as_str(), segment.to_stop_id.as_str()]
                }))
                .filter_map(|id| self.timetable.stop_index(id))
                .collect::<Vec<_>>();
        stops.sort_unstable();
        stops.dedup();
        let mut bundle = self.frame.clone();
        bundle.stops = stops
            .into_iter()
            .map(|stop| self.timetable.stop(stop))
            .collect();
        bundle
    }
}

// --- Walks between stops ---------------------------------------------------------

/// Walks from each stop, nearest first.
#[derive(Debug, Clone, Default)]
pub(super) struct Walks {
    pub(super) offsets: Column<u32>,
    pub(super) stops: Column<u32>,
    pub(super) distances_m: Column<f64>,
    /// Walking times of a network table; empty for straight-line walks,
    /// whose time follows from the distance and the requested speed.
    times_s: Vec<u32>,
    /// Number of each walk in its network table.
    transfers: Vec<u32>,
}

impl Walks {
    #[inline]
    fn for_each(&self, stop: u32, modes: &TransitModeOptions, mut visit: impl FnMut(usize, u32)) {
        let range = self.offsets[stop as usize] as usize..self.offsets[stop as usize + 1] as usize;
        for walk in range {
            let distance_m = self.distances_m[walk];
            if distance_m > modes.max_transfer_distance_m {
                break;
            }
            let walk_s = self
                .times_s
                .get(walk)
                .copied()
                .unwrap_or_else(|| seconds_for_distance(distance_m, modes.walk_speed_kph));
            visit(walk, walk_s);
        }
    }

    /// The walks from each stop, in stop order.
    fn from_lists<'a>(lists: impl Iterator<Item = &'a [StopCandidate]> + Clone) -> Result<Self> {
        let mut offsets = vec![0_u32];
        let count = lists.clone().map(<[_]>::len).sum();
        u32::try_from(count).context("the feed has too many transfer walks")?;
        let mut stops = Vec::with_capacity(count);
        let mut distances_m = Vec::with_capacity(count);
        let (mut times_s, mut transfers) = (Vec::new(), Vec::new());
        for list in lists {
            for walk in list {
                stops.push(walk.stop_index);
                distances_m.push(walk.distance_m);
                if let Some(transfer) = walk.network_transfer() {
                    // The time of a precomputed walk, at any speed.
                    times_s.push(walk.walk_s(0.0));
                    transfers.push(transfer);
                }
            }
            offsets.push(stops.len() as u32);
        }
        Ok(Self {
            offsets: offsets.into(),
            stops: stops.into(),
            distances_m: distances_m.into(),
            times_s,
            transfers,
        })
    }
}

/// The transfer walks of a request, in both directions.
pub(super) struct WalkSet {
    outgoing: Walks,
    /// Walks that end at each stop; `None` when walks are symmetric.
    incoming: Option<Walks>,
    table: Option<PackedTransitTransferTable>,
}

impl WalkSet {
    fn straight(outgoing: Walks) -> Self {
        Self {
            outgoing,
            incoming: None,
            table: None,
        }
    }

    fn network(timetable: &PatternTimetable, table: PackedTransitTransferTable) -> Result<Self> {
        let lists = index_transit_transfers(
            timetable.feed_id(),
            timetable.stop_count(),
            |id| timetable.stop_index(id),
            &table,
        )?;
        let mut reverse = vec![Vec::new(); timetable.stop_count()];
        for (from, list) in lists.rows().enumerate() {
            for walk in list {
                let mut back = *walk;
                back.stop_index = from as u32;
                reverse[walk.stop_index as usize].push(back);
            }
        }
        for list in &mut reverse {
            list.sort_by(|left, right| left.distance_m.total_cmp(&right.distance_m));
        }
        Ok(Self {
            outgoing: Walks::from_lists(lists.rows())?,
            incoming: Some(Walks::from_lists(reverse.iter().map(Vec::as_slice))?),
            table: Some(table),
        })
    }

    /// Visits the stops within walking distance of `stop` and the walk times.
    #[inline]
    pub(super) fn leaving(
        &self,
        stop: u32,
        modes: &TransitModeOptions,
        mut visit: impl FnMut(u32, u32),
    ) {
        let walks = &self.outgoing;
        walks.for_each(stop, modes, |walk, walk_s| visit(walks.stops[walk], walk_s));
    }

    /// Visits the stops from which a walk ends at `stop`.
    #[inline]
    pub(super) fn reaching(
        &self,
        stop: u32,
        modes: &TransitModeOptions,
        mut visit: impl FnMut(u32, u32),
    ) {
        let walks = self.incoming.as_ref().unwrap_or(&self.outgoing);
        walks.for_each(stop, modes, |walk, walk_s| visit(walks.stops[walk], walk_s));
    }

    /// Time and network path of the walk between two stops.
    pub(super) fn walk(
        &self,
        from: u32,
        to: u32,
        modes: &TransitModeOptions,
    ) -> Result<(u32, Option<TransitStreetPath>)> {
        let mut found = None;
        self.outgoing.for_each(from, modes, |walk, walk_s| {
            if self.outgoing.stops[walk] == to && found.is_none() {
                found = Some((walk, walk_s));
            }
        });
        let (walk, walk_s) = found.context("a transfer of the journey has no walk")?;
        let path = match (&self.table, self.outgoing.transfers.get(walk)) {
            (Some(table), Some(transfer)) => Some(table.path(*transfer)?),
            _ => None,
        };
        Ok((walk_s, path))
    }
}

// --- Stop grid ----------------------------------------------------------------

fn grid_cell([lon, lat]: [f64; 2]) -> [i32; 2] {
    [
        (lon / GRID_CELL_DEGREES).floor() as i32,
        (lat / GRID_CELL_DEGREES).floor() as i32,
    ]
}

/// Occupied grid cells in order, the stop range of each, and the stops.
pub(super) fn stop_grid(points: &[[f64; 2]]) -> (Vec<[i32; 2]>, Vec<u32>, Vec<u32>) {
    let mut stops = (0..points.len() as u32).collect::<Vec<_>>();
    stops.sort_by_key(|stop| grid_cell(points[*stop as usize]));
    let mut cells = Vec::new();
    let mut offsets = vec![0];
    for group in
        stops.chunk_by(|a, b| grid_cell(points[*a as usize]) == grid_cell(points[*b as usize]))
    {
        cells.push(grid_cell(points[group[0] as usize]));
        offsets.push(offsets[offsets.len() - 1] + group.len() as u32);
    }
    (cells, offsets, stops)
}

impl PatternTimetable {
    /// Stops within a straight-line distance of a place, in no fixed order.
    pub(super) fn nearby_stops(
        &self,
        lon: f64,
        lat: f64,
        max_distance_m: f64,
    ) -> Vec<StopCandidate> {
        let mut found = Vec::new();
        if !max_distance_m.is_finite()
            || max_distance_m <= 0.0
            || !lon.is_finite()
            || !lat.is_finite()
        {
            return found;
        }
        let mut visit = |cells: std::ops::Range<usize>| {
            let stops =
                self.grid_offsets[cells.start] as usize..self.grid_offsets[cells.end] as usize;
            for &stop in &self.grid_stops[stops] {
                let [stop_lon, stop_lat] = self.stop_points[stop as usize];
                let distance_m = haversine_m(lon, lat, stop_lon, stop_lat);
                if distance_m <= max_distance_m {
                    found.push(StopCandidate::straight_line(stop, distance_m));
                }
            }
        };
        // A box around the circle on the sphere; the exact distance decides.
        let radius = (max_distance_m / 6_371_000.0).min(std::f64::consts::PI);
        let lat_radius = radius.to_degrees();
        let lon_radius = if lat.abs() + lat_radius >= 90.0 {
            180.0
        } else {
            (radius.sin() / lat.to_radians().cos())
                .clamp(-1.0, 1.0)
                .asin()
                .to_degrees()
        };
        let [first_column, first_row] = grid_cell([lon - lon_radius, lat - lat_radius]);
        let [last_column, last_row] = grid_cell([lon + lon_radius, lat + lat_radius]);
        let wraps = lon - lon_radius <= -180.0 || lon + lon_radius >= 180.0;
        let columns = i64::from(last_column) - i64::from(first_column) + 1;
        if wraps || columns > self.grid_cells.len() as i64 {
            visit(0..self.grid_cells.len());
            return found;
        }
        for column in first_column..=last_column {
            let start = self
                .grid_cells
                .partition_point(|cell| *cell < [column, first_row]);
            let length = self.grid_cells[start..]
                .iter()
                .take_while(|cell| **cell <= [column, last_row])
                .count();
            visit(start..start + length);
        }
        found
    }

    /// Straight-line walks between stops within a radius, nearest first.
    pub(super) fn compute_walks(&self, max_distance_m: f64) -> Result<Walks> {
        let lists = (0..self.stop_count() as u32)
            .into_par_iter()
            .map(|stop| {
                let [lon, lat] = self.stop_points[stop as usize];
                let mut walks = self.nearby_stops(lon, lat, max_distance_m);
                walks.retain(|walk| walk.stop_index != stop);
                walks.sort_by(|left, right| {
                    left.distance_m
                        .total_cmp(&right.distance_m)
                        .then_with(|| left.stop_index.cmp(&right.stop_index))
                });
                walks
            })
            .collect::<Vec<_>>();
        Walks::from_lists(lists.iter().map(Vec::as_slice))
    }
}
