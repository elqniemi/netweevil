use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::hash::{BuildHasher, BuildHasherDefault, Hasher};

use anyhow::Result;

use crate::backward::BackwardIndex;
use crate::csr::Csr;
use crate::legs::{haversine_m, seconds_for_distance};
use crate::model::{
    AccessMode, TransitBundle, TransitConnection, TransitModeOptions, TransitStop,
    TransitStreetPath,
};
use crate::network::SearchNetwork;
use crate::transfer_pack::PackedTransitTransferTable;

pub struct DepartureIndex {
    /// Per stop, connections leaving there, ordered by departure time.
    pub by_stop: Csr<u32>,
    /// Next connection on the same vehicle, or u32::MAX at its last stop.
    pub next_connection: Vec<u32>,
    pub transfer_rules: crate::transfer_rules::TransferRuleIndex,
}

/// Links each connection to the next one of its run, in timetable order.
/// Position matters when a vehicle visits the same stop more than once.
fn build_next_connections(bundle: &TransitBundle) -> Vec<u32> {
    let connections = &bundle.connections;
    let mut next = vec![u32::MAX; connections.len()];
    let run_count = connections
        .iter()
        .map(|connection| connection.run_index as usize + 1)
        .max()
        .unwrap_or_default();
    let mut last_by_run = vec![u32::MAX; run_count];
    let mut link = |index: u32| {
        let connection = &connections[index as usize];
        let last_index = &mut last_by_run[connection.run_index as usize];
        if let Some(last) = connections.get(*last_index as usize)
            && last.to_stop_index == connection.from_stop_index
            && last.arrival_s <= connection.departure_s
        {
            next[*last_index as usize] = index;
        }
        *last_index = index;
    };
    if connections.is_sorted_by_key(|connection| connection.departure_s) {
        (0..connections.len() as u32).for_each(&mut link);
    } else {
        let mut indexes = (0..connections.len() as u32).collect::<Vec<_>>();
        indexes.sort_by_key(|index| connections[*index as usize].departure_s);
        indexes.into_iter().for_each(&mut link);
    }
    next
}

/// The reverse of the links to the next connection.
pub(crate) fn previous_connections(next: &[u32]) -> Vec<u32> {
    let mut previous = vec![u32::MAX; next.len()];
    for (index, next) in next.iter().enumerate() {
        if let Some(slot) = previous.get_mut(*next as usize) {
            *slot = index as u32;
        }
    }
    previous
}

pub(crate) fn build_departures_by_stop(bundle: &TransitBundle) -> DepartureIndex {
    let connections = &bundle.connections;
    let group = || {
        let mut by_stop = Csr::group(
            bundle.stops.len(),
            connections
                .iter()
                .enumerate()
                .map(|(index, connection)| (connection.from_stop_index, index as u32)),
        );
        by_stop.for_each_row_mut(|departures| {
            let departure_s = |index: &u32| connections[*index as usize].departure_s;
            if !departures.is_sorted_by_key(departure_s) {
                departures.sort_by_key(departure_s);
            }
        });
        by_stop
    };
    let (by_stop, next_connection) = rayon::join(group, || build_next_connections(bundle));
    DepartureIndex {
        by_stop,
        next_connection,
        transfer_rules: crate::transfer_rules::TransferRuleIndex::new(bundle),
    }
}

#[derive(Debug)]
pub struct StopSpatialIndex {
    cell_degrees: f64,
    /// Occupied cells as `(column, row)`, sorted.
    cells: Vec<(i32, i32)>,
    /// Stops of each cell.
    stops: Csr<u32>,
}

impl StopSpatialIndex {
    pub fn new(stops: &[TransitStop]) -> Self {
        let cell_degrees = 0.01_f64;
        let keys = stops
            .iter()
            .map(|stop| Self::cell_key(stop.lon, stop.lat, cell_degrees))
            .collect::<Vec<_>>();
        let mut cells = keys.clone();
        cells.sort_unstable();
        cells.dedup();
        cells.shrink_to_fit();
        let stops = Csr::group(
            cells.len(),
            keys.iter().enumerate().map(|(stop, key)| {
                let cell = cells.partition_point(|cell| cell < key);
                (cell as u32, stop as u32)
            }),
        );
        Self {
            cell_degrees,
            cells,
            stops,
        }
    }

    pub fn nearby_stops(
        &self,
        bundle: &TransitBundle,
        lon: f64,
        lat: f64,
        max_distance_m: f64,
    ) -> Vec<StopCandidate> {
        if !max_distance_m.is_finite()
            || max_distance_m <= 0.0
            || !lon.is_finite()
            || !lat.is_finite()
        {
            return Vec::new();
        }
        // Bound the same sphere used by the exact haversine filter. The
        // longitude arc widens near a pole; a wrapped box scans occupied
        // latitude cells and lets the exact distance decide membership.
        let angular_radius = (max_distance_m / 6_371_000.0).min(std::f64::consts::PI);
        let lat_radius = angular_radius.to_degrees();
        let lon_radius = if lat.abs() + lat_radius >= 90.0 {
            180.0
        } else {
            (angular_radius.sin() / lat.to_radians().cos())
                .clamp(-1.0, 1.0)
                .asin()
                .to_degrees()
        };
        let wraps_longitude = lon - lon_radius <= -180.0 || lon + lon_radius >= 180.0;
        let min_col = ((lon - lon_radius) / self.cell_degrees).floor() as i32;
        let max_col = ((lon + lon_radius) / self.cell_degrees).floor() as i32;
        let min_row = (((lat - lat_radius).max(-90.0)) / self.cell_degrees).floor() as i32;
        let max_row = (((lat + lat_radius).min(90.0)) / self.cell_degrees).floor() as i32;
        let (lat_reach, lon_reach) = (lat_radius * 1.000_001, lon_radius * 1.000_001);
        let mut candidates = Vec::new();
        let cell_count = (i64::from(max_col) - i64::from(min_col) + 1)
            .saturating_mul(i64::from(max_row) - i64::from(min_row) + 1);
        let mut visit = |stop_indexes: &[u32]| {
            for &stop_index in stop_indexes {
                let stop = &bundle.stops[stop_index as usize];
                // Most stops of the cells are out of reach. The box, a little
                // wider than the circle, tells so without the trigonometry.
                if (stop.lat - lat).abs() > lat_reach
                    || (!wraps_longitude && (stop.lon - lon).abs() > lon_reach)
                {
                    continue;
                }
                let distance_m = haversine_m(lon, lat, stop.lon, stop.lat);
                if distance_m <= max_distance_m {
                    candidates.push(StopCandidate::straight_line(stop_index, distance_m));
                }
            }
        };
        if wraps_longitude || cell_count > self.cells.len() as i64 {
            for (cell, &(col, row)) in self.cells.iter().enumerate() {
                if (wraps_longitude || (col >= min_col && col <= max_col))
                    && row >= min_row
                    && row <= max_row
                {
                    visit(&self.stops[cell]);
                }
            }
        } else {
            for col in min_col..=max_col {
                let start = self.cells.partition_point(|cell| *cell < (col, min_row));
                for (offset, _) in self.cells[start..]
                    .iter()
                    .take_while(|cell| **cell <= (col, max_row))
                    .enumerate()
                {
                    visit(&self.stops[start + offset]);
                }
            }
        }
        candidates
    }

    fn cell_key(lon: f64, lat: f64, cell_degrees: f64) -> (i32, i32) {
        (
            (lon / cell_degrees).floor() as i32,
            (lat / cell_degrees).floor() as i32,
        )
    }
}

/// Every stop within the requested walking radius, sorted by distance. A
/// nearest-neighbour cap can hide the only usable platform in a busy station.
pub(crate) fn build_transfer_candidates(
    bundle: &TransitBundle,
    stop_index: &StopSpatialIndex,
    max_distance_m: f64,
) -> Csr<StopCandidate> {
    use rayon::prelude::*;

    let parts = bundle
        .stops
        .par_chunks(1024)
        .map(|stops| {
            let mut lengths = Vec::with_capacity(stops.len());
            let mut items = Vec::new();
            for stop in stops {
                let mut candidates =
                    stop_index.nearby_stops(bundle, stop.lon, stop.lat, max_distance_m);
                candidates.sort_by(|left, right| {
                    left.distance_m
                        .total_cmp(&right.distance_m)
                        .then_with(|| left.stop_index.cmp(&right.stop_index))
                });
                lengths.push(candidates.len() as u32);
                items.append(&mut candidates);
            }
            (lengths, items)
        })
        .collect();
    Csr::join(parts)
}

/// Network street-time oracle for access and egress legs. Hosts with street
/// routing engines loaded (the API, the CLI) inject an implementation so the
/// transit crate can price legs with real network times while staying
/// decoupled from the street router.
pub trait StreetTimeEstimator: Send + Sync {
    /// Expand from the origin and legally reachable stops with their elapsed
    /// travel times. Arrive-by requests expand backwards towards the stops.
    fn street_isochrone(
        &self,
        _origin: &crate::TransitPoint,
        _stops: &[(&TransitStop, u32)],
        _request: &crate::TransitServiceAreaRequest,
    ) -> Result<Vec<crate::TransitIsochroneFeature>> {
        anyhow::bail!("street_isochrone requires a street-network service-area engine")
    }

    /// Network travel time in seconds between two points for a street mode,
    /// or `None` when no engine covers the mode or the pair is unreachable.
    /// The default `stop_to_stop_path` prices unbound stop pairs with it.
    fn street_time_s(
        &self,
        mode: AccessMode,
        egress: bool,
        from_lon: f64,
        from_lat: f64,
        to_lon: f64,
        to_lat: f64,
    ) -> Option<u32>;

    /// Rich path from an arbitrary origin point to a transit stop. In network
    /// street-access mode, `None` makes the stop unreachable from the point.
    fn point_to_stop_path(
        &self,
        _mode: AccessMode,
        _from_lon: f64,
        _from_lat: f64,
        _stop: &TransitStop,
    ) -> Option<TransitStreetPath> {
        None
    }

    /// Rich path from a transit stop to an arbitrary destination point.
    fn stop_to_point_path(
        &self,
        _mode: AccessMode,
        _stop: &TransitStop,
        _to_lon: f64,
        _to_lat: f64,
    ) -> Option<TransitStreetPath> {
        None
    }

    /// Three-dimensional endpoint variant. XY-only estimators must not
    /// silently discard a supplied floor/elevation constraint.
    fn point_to_stop_path_3d(
        &self,
        mode: AccessMode,
        from: &crate::TransitPoint,
        stop: &TransitStop,
    ) -> Option<TransitStreetPath> {
        if from.z.is_some() {
            return None;
        }
        self.point_to_stop_path(mode, from.lon, from.lat, stop)
    }

    fn stop_to_point_path_3d(
        &self,
        mode: AccessMode,
        stop: &TransitStop,
        to: &crate::TransitPoint,
    ) -> Option<TransitStreetPath> {
        if to.z.is_some() {
            return None;
        }
        self.stop_to_point_path(mode, stop, to.lon, to.lat)
    }

    fn point_to_stop_path_with_snap_limit(
        &self,
        mode: AccessMode,
        from: &crate::TransitPoint,
        stop: &TransitStop,
        _max_endpoint_snap_distance_m: f64,
    ) -> Option<TransitStreetPath> {
        self.point_to_stop_path_3d(mode, from, stop)
    }

    fn stop_to_point_path_with_snap_limit(
        &self,
        mode: AccessMode,
        stop: &TransitStop,
        to: &crate::TransitPoint,
        _max_endpoint_snap_distance_m: f64,
    ) -> Option<TransitStreetPath> {
        self.stop_to_point_path_3d(mode, stop, to)
    }

    /// Directed path between two transit stops. This is the extension point
    /// used by transfer-table precomputation. Both stops carry any explicit
    /// node/edge/3D-coordinate bindings loaded for the feed. The default
    /// coordinate-only implementation is available only when both stops are
    /// unbound; binding-aware hosts must override it.
    fn stop_to_stop_path(
        &self,
        mode: AccessMode,
        from: &TransitStop,
        to: &TransitStop,
    ) -> Option<TransitStreetPath> {
        if from.binding.is_some() || to.binding.is_some() {
            return None;
        }
        self.street_time_s(mode, false, from.lon, from.lat, to.lon, to.lat)
            .map(TransitStreetPath::time_only)
    }
}

pub struct TransitRuntime<'a> {
    pub bundle: &'a TransitBundle,
    pub departures_by_stop: &'a DepartureIndex,
    pub stop_index: &'a StopSpatialIndex,
    transfer_candidates: &'a Csr<StopCandidate>,
    /// Packed paths behind `StopCandidate::network_transfer` references.
    transfer_paths: Option<&'a PackedTransitTransferTable>,
    pub allowed_routes: Vec<bool>,
    pub street_estimator: Option<&'a dyn StreetTimeEstimator>,
    /// Reverse timetable and transfer indexes for arrive-by searches.
    pub backward_index: Option<&'a BackwardIndex>,
    /// Bound data for route searches; absent on one-off runtimes, which
    /// then search unbounded.
    pub search_bounds: Option<SearchBounds<'a>>,
    /// Fare pricing for requests with `fares`.
    pub fares: Option<crate::fare_search::FareContext<'a>>,
}

/// What a route search needs to bound itself (see `bounds`).
pub struct SearchBounds<'a> {
    pub shape: &'a crate::bounds::TimetableShape,
    pub walks: crate::bounds::ReverseWalks<'a>,
}

impl<'a> TransitRuntime<'a> {
    pub(crate) fn new(
        bundle: &'a TransitBundle,
        departures_by_stop: &'a DepartureIndex,
        stop_index: &'a StopSpatialIndex,
        transfer_candidates: &'a Csr<StopCandidate>,
        modes: &TransitModeOptions,
        street_estimator: Option<&'a dyn StreetTimeEstimator>,
    ) -> Self {
        let allowed_routes = bundle
            .routes
            .iter()
            .map(|route| modes.transit.contains(&route.mode))
            .collect();
        Self {
            bundle,
            departures_by_stop,
            stop_index,
            transfer_candidates,
            transfer_paths: None,
            allowed_routes,
            street_estimator,
            backward_index: None,
            search_bounds: None,
            fares: None,
        }
    }

    pub(crate) fn with_fares(mut self, fares: Option<crate::fare_search::FareContext<'a>>) -> Self {
        self.fares = fares;
        self
    }

    pub(crate) fn with_search_bounds(mut self, bounds: SearchBounds<'a>) -> Self {
        self.search_bounds = Some(bounds);
        self
    }

    pub(crate) fn with_backward_index(mut self, index: &'a BackwardIndex) -> Self {
        self.backward_index = Some(index);
        self
    }

    /// The reverse index, which every arrive-by entry point attaches.
    #[inline]
    pub(crate) fn backward(&self) -> &'a BackwardIndex {
        self.backward_index
            .expect("arrive-by searches have a reverse index")
    }

    /// Connections that end at a stop no later than `limit_s`, in time order.
    #[inline]
    pub fn arrival_row(&self, stop_index: u32, limit_s: u32) -> &'a [u32] {
        let connections = &self.bundle.connections;
        let arrivals = self.backward().arrivals(stop_index);
        let end =
            arrivals.partition_point(|index| connections[*index as usize].arrival_s <= limit_s);
        &arrivals[..end]
    }

    pub(crate) fn with_transfer_paths(mut self, paths: &'a PackedTransitTransferTable) -> Self {
        self.transfer_paths = Some(paths);
        self
    }

    /// Materializes the street path of a precomputed network transfer for a
    /// returned leg. Geometric transfers carry no path.
    pub(crate) fn transfer_path(
        &self,
        network_transfer: Option<u32>,
    ) -> Result<Option<TransitStreetPath>> {
        let Some(transfer) = network_transfer else {
            return Ok(None);
        };
        let paths = self.transfer_paths.ok_or_else(|| {
            anyhow::anyhow!("network transfer {transfer} has no loaded transfer table")
        })?;
        paths.path(transfer).map(Some)
    }

    #[inline]
    pub(crate) fn transfer_walk_context(&self, connection_index: u32) -> u32 {
        let connection = &self.bundle.connections[connection_index as usize];
        if self
            .departures_by_stop
            .transfer_rules
            .has_origin(connection.to_stop_index)
        {
            connection_index
        } else {
            u32::MAX
        }
    }

    #[inline]
    pub(crate) fn backward_transfer_context(&self, connection_index: u32) -> u32 {
        let connection = &self.bundle.connections[connection_index as usize];
        if self
            .departures_by_stop
            .transfer_rules
            .has_destination(connection.from_stop_index)
        {
            connection_index
        } else {
            u32::MAX
        }
    }

    pub(crate) fn nearby_access_stops(
        &self,
        lon: f64,
        lat: f64,
        max_distance_m: f64,
    ) -> Vec<StopCandidate> {
        let mut candidates = self
            .stop_index
            .nearby_stops(self.bundle, lon, lat, max_distance_m);
        candidates.sort_by(|left, right| left.distance_m.total_cmp(&right.distance_m));
        candidates
    }

    /// Precomputed nearest stops for transfer expansion, sorted by distance.
    /// Callers filter with `take_while(distance_m <= max)` to apply the
    /// request's transfer distance limit.
    pub(crate) fn transfer_candidates(&self, stop_index: u32) -> &[StopCandidate] {
        &self.transfer_candidates[stop_index as usize]
    }

    /// Whole transfer table, used to build and read the reverse adjacency an
    /// arrive-by scan walks.
    pub fn all_transfer_candidates(&self) -> &'a Csr<StopCandidate> {
        self.transfer_candidates
    }
}

/// A stop near another place. 24 bytes; a feed has one for each pair of stops
/// within walking distance.
#[derive(Debug, Clone, Copy, Default)]
pub struct StopCandidate {
    pub stop_index: u32,
    /// Index of the precomputed transfer in its packed table, whose path is
    /// materialized only when a returned leg uses it. `u32::MAX` for a
    /// straight line.
    network_transfer: u32,
    /// Walking time of a precomputed transfer.
    network_time_s: u32,
    pub distance_m: f64,
}

impl StopCandidate {
    pub fn straight_line(stop_index: u32, distance_m: f64) -> Self {
        Self {
            stop_index,
            network_transfer: u32::MAX,
            network_time_s: 0,
            distance_m,
        }
    }

    pub fn network(stop_index: u32, distance_m: f64, transfer: u32, time_s: u32) -> Self {
        debug_assert_ne!(transfer, u32::MAX);
        Self {
            stop_index,
            network_transfer: transfer,
            network_time_s: time_s,
            distance_m,
        }
    }

    #[inline]
    pub fn network_transfer(&self) -> Option<u32> {
        (self.network_transfer != u32::MAX).then_some(self.network_transfer)
    }

    /// The precomputed walking time, else the time for the straight line.
    #[inline]
    pub fn walk_s(&self, walk_speed_kph: f64) -> u32 {
        if self.network_transfer == u32::MAX {
            seconds_for_distance(self.distance_m, walk_speed_kph)
        } else {
            self.network_time_s
        }
    }
}

/// Best street-mode connection between a point and a stop, picked across the
/// requested access or egress modes.
#[derive(Debug, Clone)]
pub struct StreetCandidate {
    pub stop_index: u32,
    pub time_s: u32,
    pub mode: AccessMode,
    pub network_path: Option<TransitStreetPath>,
}

pub(crate) fn best_street_candidates<N: SearchNetwork>(
    network: &N,
    point: &crate::TransitPoint,
    street_modes: &[AccessMode],
    options: &TransitModeOptions,
    egress: bool,
) -> Vec<StreetCandidate> {
    best_street_candidates_of(
        |max_distance_m| network.nearby_access_stops(point.lon, point.lat, max_distance_m),
        |stop| std::borrow::Cow::Borrowed(network.stop(stop)),
        network.street_estimator(),
        point,
        street_modes,
        options,
        egress,
    )
}

/// [`best_street_candidates`] for any store of stops: `nearby` lists the
/// stops within a distance of the point, `stop_record` gives one stop.
pub fn best_street_candidates_of<'a>(
    nearby: impl Fn(f64) -> Vec<StopCandidate>,
    stop_record: impl Fn(u32) -> std::borrow::Cow<'a, TransitStop>,
    street_estimator: Option<&dyn StreetTimeEstimator>,
    point: &crate::TransitPoint,
    street_modes: &[AccessMode],
    options: &TransitModeOptions,
    egress: bool,
) -> Vec<StreetCandidate> {
    let use_network = matches!(
        options.street_access,
        crate::model::TransitStreetAccessModel::Network
    );
    let network_estimator = use_network.then_some(street_estimator).flatten();
    let mut best = StateMap::<u32, StreetCandidate>::default();
    for &mode in street_modes {
        let max_distance_m = if egress {
            mode.max_egress_distance_m(options)
        } else {
            mode.max_access_distance_m(options)
        };
        for candidate in nearby(max_distance_m) {
            // Candidates are pre-filtered by straight-line distance (a lower
            // bound on network distance). In network mode, absence of a
            // routed path/time means the pair is unreachable; it must not
            // silently turn into a geometric teleport.
            let (time_s, network_path) = if use_network {
                let Some(estimator) = network_estimator else {
                    continue;
                };
                let stop = stop_record(candidate.stop_index);
                let stop = stop.as_ref();
                let mut network_path = if egress {
                    estimator.stop_to_point_path_with_snap_limit(
                        mode,
                        stop,
                        point,
                        options.max_endpoint_snap_distance_m,
                    )
                } else {
                    estimator.point_to_stop_path_with_snap_limit(
                        mode,
                        point,
                        stop,
                        options.max_endpoint_snap_distance_m,
                    )
                };
                if let Some(path) = network_path.as_mut() {
                    let attachment = if egress {
                        path.geometry.last()
                    } else {
                        path.geometry.first()
                    };
                    if let Some(attachment) = attachment {
                        let gap_m = haversine_m(point.lon, point.lat, attachment[0], attachment[1]);
                        if !gap_m.is_finite() || gap_m > options.max_endpoint_snap_distance_m + 1e-6
                        {
                            continue;
                        }
                        let gap_s = if gap_m > 0.01 {
                            seconds_for_distance(gap_m, mode.speed_kph(options))
                        } else {
                            0
                        };
                        path.travel_time_s = path.travel_time_s.saturating_add(gap_s);
                        if let Some(distance) = path.distance_m.as_mut() {
                            *distance += gap_m;
                        }
                        path.components
                            .insert("off_network_connection_distance_m".into(), gap_m);
                        path.components
                            .insert("off_network_connection_time_s".into(), f64::from(gap_s));
                    }
                }
                let network_time_s = network_path.as_ref().map(|path| path.travel_time_s);
                let Some(network_time_s) = network_time_s else {
                    continue;
                };
                (network_time_s, network_path)
            } else {
                (
                    seconds_for_distance(candidate.distance_m, mode.speed_kph(options)),
                    None,
                )
            };
            let entry = StreetCandidate {
                stop_index: candidate.stop_index,
                time_s,
                mode,
                network_path,
            };
            best.entry(candidate.stop_index)
                .and_modify(|known| {
                    if time_s < known.time_s {
                        *known = entry.clone();
                    }
                })
                .or_insert(entry);
        }
    }
    let mut candidates = best.into_values().collect::<Vec<_>>();
    candidates.sort_by(|left, right| {
        left.time_s
            .cmp(&right.time_s)
            .then_with(|| left.stop_index.cmp(&right.stop_index))
    });
    candidates
}

/// Multiply-rotate hasher for the search state maps. The keys are small
/// integer tuples the searches generate themselves, so the default hasher's
/// flood resistance buys nothing there and costs most of a lookup.
#[derive(Default, Clone, Copy)]
pub struct StateHasher(u64);

impl StateHasher {
    #[inline]
    fn mix(&mut self, value: u64) {
        self.0 = (self.0.rotate_left(5) ^ value).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

impl Hasher for StateHasher {
    #[inline]
    fn finish(&self) -> u64 {
        // The table reads the top and the bottom bits; fold them together.
        self.0 ^ (self.0 >> 29)
    }

    fn write(&mut self, bytes: &[u8]) {
        for chunk in bytes.chunks(8) {
            let mut word = [0_u8; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            self.mix(u64::from_le_bytes(word));
        }
    }

    #[inline]
    fn write_u8(&mut self, value: u8) {
        self.mix(u64::from(value));
    }

    #[inline]
    fn write_u32(&mut self, value: u32) {
        self.mix(u64::from(value));
    }

    #[inline]
    fn write_u64(&mut self, value: u64) {
        self.mix(value);
    }

    #[inline]
    fn write_usize(&mut self, value: usize) {
        self.mix(value as u64);
    }
}

/// Hash map keyed by search states.
pub type StateMap<K, V> = HashMap<K, V, BuildHasherDefault<StateHasher>>;
pub(crate) type StateSet<K> = HashSet<K, BuildHasherDefault<StateHasher>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct StateKey {
    pub(crate) stop_index: u32,
    pub(crate) boardings: u8,
    pub(crate) connection_index: u32,
    /// Arrival context retained after a transfer walk for trip-specific rules.
    pub(crate) transfer_from_connection: u32,
    pub(crate) can_alight: bool,
}

/// Staying aboard has no slack. Changing vehicles at the same stop needs
/// both transfer and boarding slack; a transfer walk already paid its slack.
pub(crate) fn boarding_slack_s(
    state: StateKey,
    continuing_run: bool,
    modes: &TransitModeOptions,
) -> u32 {
    if continuing_run {
        0
    } else if state.boardings > 0 && state.can_alight {
        modes.board_slack_s.saturating_add(modes.transfer_slack_s)
    } else {
        modes.board_slack_s
    }
}

/// The connection a rider arrived on, kept over a transfer walk while a rule
/// can apply to it.
#[inline]
pub(crate) fn arriving_connection(state: StateKey) -> u32 {
    if state.connection_index == u32::MAX {
        state.transfer_from_connection
    } else {
        state.connection_index
    }
}

pub(crate) fn can_finish_with_egress(state: StateKey) -> bool {
    state.boardings > 0 && state.can_alight
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) struct QueueEntry {
    pub(crate) time_s: u32,
    pub(crate) state: StateKey,
}

impl Ord for QueueEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .time_s
            .cmp(&self.time_s)
            .then_with(|| self.state.stop_index.cmp(&other.state.stop_index))
            .then_with(|| self.state.boardings.cmp(&other.state.boardings))
            .then_with(|| {
                self.state
                    .connection_index
                    .cmp(&other.state.connection_index)
            })
            .then_with(|| {
                self.state
                    .transfer_from_connection
                    .cmp(&other.state.transfer_from_connection)
            })
            .then_with(|| self.state.can_alight.cmp(&other.state.can_alight))
    }
}

impl PartialOrd for QueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Clone)]
pub(crate) enum PrevStep {
    Access {
        from_id: String,
        from_name: String,
        from_lon: f64,
        from_lat: f64,
        departure_s: u32,
        /// Access leg travel time as priced by the search (straight-line or
        /// network); leg reconstruction must reuse it, not re-derive it.
        time_s: u32,
        mode: AccessMode,
        network_path: Option<TransitStreetPath>,
    },
    Transfer {
        previous: StateKey,
        departure_s: u32,
        travel_time_s: u32,
        network_transfer: Option<u32>,
    },
    Transit {
        previous: StateKey,
        connection: TransitConnection,
    },
}

pub(crate) fn relax_state<S: BuildHasher>(
    heap: &mut BinaryHeap<QueueEntry>,
    best: &mut HashMap<StateKey, u32, S>,
    prev: &mut HashMap<StateKey, PrevStep, S>,
    state: StateKey,
    time_s: u32,
    previous: PrevStep,
) {
    if best.get(&state).is_none_or(|known| time_s < *known) {
        best.insert(state, time_s);
        prev.insert(state, previous);
        heap.push(QueueEntry { time_s, state });
    }
}
