use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::Result;

use crate::backward::{BackwardIndex, BackwardTimetable, execute_transit_route_arrive_by};
use crate::bounds::{ArrivalEstimate, ReverseWalks, TimetableShape, reverse_transfer_slots};
use crate::csr::Csr;
use crate::fare_engine::FareEngine;
use crate::fare_model::{TransitFareOptions, TransitJourneyFare};
use crate::fare_search::{
    FareContext, FareIndex, annotate_result, journey_fare_of_legs, optimize_route,
};
use crate::fusion::index_transit_transfer_table;
use crate::legs::{
    build_transit_route_stop_segments, build_transit_route_stops, coalesce_transit_legs,
    reconstruct_legs, summarize_legs, transit_leg_minimums_enabled, transit_legs_satisfy_minimums,
};
use crate::model::{
    AccessMode, TransitBundle, TransitLeg, TransitModeOptions, TransitOutcome,
    TransitRouteAlternative, TransitRouteRequest, TransitRouteResult, TransitRouteSummary,
    TransitServiceAreaRequest, TransitServiceAreaResult, TransitStreetPath, TransitTransferTable,
};
use crate::network::{ReachableStates, SearchNetwork};
use crate::runtime::{
    DepartureIndex, PrevStep, SearchBounds, StateKey, StateMap, StopCandidate, StopSpatialIndex,
    StreetCandidate, StreetTimeEstimator, TransitRuntime, arriving_connection,
    best_street_candidates, boarding_slack_s, build_departures_by_stop, build_transfer_candidates,
    can_finish_with_egress, relax_state,
};
use crate::service_area::execute_service_area_on;
use crate::settled::Settled;
use crate::transfer_pack::PackedTransitTransferTable;

/// Completed journey candidate: a transit state plus the egress leg that
/// finishes it at the requested destination.
#[derive(Debug, Clone)]
struct FinalCandidate {
    arrival_s: u32,
    state: StateKey,
    egress_time_s: u32,
    egress_mode: AccessMode,
    egress_network_path: Option<TransitStreetPath>,
}

impl FinalCandidate {
    // At equal door-to-door times, avoid unnecessary changes, then prefer
    // staying aboard to a stop with a shorter final street leg.
    fn rank(&self) -> (u32, u8, u32) {
        (self.arrival_s, self.state.boardings, self.egress_time_s)
    }
}

/// A loaded network transfer table: the routing adjacency plus the packed
/// paths its candidates reference.
struct NetworkTransfers {
    candidates: Csr<StopCandidate>,
    table: PackedTransitTransferTable,
    /// Transfers by target stop, built on the first request that bounds its
    /// search with them.
    reverse: OnceLock<Csr<(u32, u32)>>,
}

/// Transfer adjacency selected for one request.
enum TransferSet {
    Geometric(Arc<Csr<StopCandidate>>),
    Network(Arc<NetworkTransfers>),
}

impl TransferSet {
    fn candidates(&self) -> &Csr<StopCandidate> {
        match self {
            Self::Geometric(candidates) => candidates,
            Self::Network(transfers) => &transfers.candidates,
        }
    }

    fn runtime<'a>(&'a self, runtime: TransitRuntime<'a>) -> TransitRuntime<'a> {
        match self {
            Self::Geometric(_) => runtime,
            Self::Network(transfers) => runtime.with_transfer_paths(&transfers.table),
        }
    }

    fn reverse_walks(&self) -> ReverseWalks<'_> {
        match self {
            Self::Geometric(candidates) => ReverseWalks::Symmetric(candidates),
            Self::Network(transfers) => ReverseWalks::Directed {
                forward: &transfers.candidates,
                reverse: transfers
                    .reverse
                    .get_or_init(|| reverse_transfer_slots(&transfers.candidates)),
            },
        }
    }
}

/// Values for the transfer radii in recent use. The latest one always stays;
/// others stay while there are few of them and they are small together, so
/// requests that alternate between radii do not rebuild them and arbitrary
/// radii do not fill the memory.
struct RadiusCache<T> {
    /// `(radius bits, bytes, value)`, the latest used last.
    entries: Vec<(u64, usize, T)>,
}

impl<T> Default for RadiusCache<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

impl<T: Clone> RadiusCache<T> {
    const MAX_ENTRIES: usize = 4;
    const MAX_BYTES: usize = 64 << 20;

    fn get(&mut self, radius: u64) -> Option<T> {
        let position = self.entries.iter().position(|entry| entry.0 == radius)?;
        self.entries[position..].rotate_left(1);
        self.entries.last().map(|entry| entry.2.clone())
    }

    fn insert(&mut self, radius: u64, value: T, bytes: usize) {
        self.entries.retain(|entry| entry.0 != radius);
        self.entries.push((radius, bytes, value));
        while self.entries.len() > 1
            && (self.entries.len() > Self::MAX_ENTRIES
                || self.entries.iter().map(|entry| entry.1).sum::<usize>() > Self::MAX_BYTES)
        {
            self.entries.remove(0);
        }
    }
}

/// What one request takes from a prepared feed beside the timetable.
#[doc(hidden)]
pub struct SearchParts {
    transfers: TransferSet,
    backward: Option<Arc<BackwardIndex>>,
}

pub struct PreparedTransitRouter {
    bundle: Arc<TransitBundle>,
    departures_by_stop: DepartureIndex,
    stop_index: StopSpatialIndex,
    /// Straight-line transfers of the radii in recent use. Active requests
    /// keep their Arc.
    transfer_candidates: Mutex<RadiusCache<Arc<Csr<StopCandidate>>>>,
    network_transfers: HashMap<String, Arc<NetworkTransfers>>,
    /// Reverse transfers of the straight-line radii in recent use, built on
    /// the first arrive-by request that needs them.
    backward_indexes: Mutex<RadiusCache<Arc<BackwardIndex>>>,
    /// The same for each transfer profile; kept for every later request.
    network_backward_indexes: Mutex<HashMap<String, Arc<BackwardIndex>>>,
    /// Timetable half of the reverse indexes, shared across transfer profiles.
    backward_timetable: OnceLock<Arc<BackwardTimetable>>,
    /// Built on the first route request.
    timetable_shape: OnceLock<TimetableShape>,
    /// Built on the first request on joined feeds.
    arrival_stops: OnceLock<Vec<bool>>,
    /// Built on the first request with fares.
    fare_index: OnceLock<FareIndex>,
    /// Fare rules compiled for the latest fare options seen.
    fare_engine: Mutex<Option<(String, Arc<FareEngine>)>>,
}

impl SearchParts {
    /// The walks between the stops of the feed.
    pub fn walks(&self) -> &Csr<StopCandidate> {
        self.transfers.candidates()
    }
}

impl PreparedTransitRouter {
    pub fn new(bundle: Arc<TransitBundle>) -> Self {
        let departures_by_stop = build_departures_by_stop(&bundle);
        let stop_index = StopSpatialIndex::new(&bundle.stops);
        Self {
            bundle,
            departures_by_stop,
            stop_index,
            transfer_candidates: Mutex::new(RadiusCache::default()),
            network_transfers: HashMap::new(),
            backward_indexes: Mutex::new(RadiusCache::default()),
            network_backward_indexes: Mutex::new(HashMap::new()),
            backward_timetable: OnceLock::new(),
            timetable_shape: OnceLock::new(),
            arrival_stops: OnceLock::new(),
            fare_index: OnceLock::new(),
            fare_engine: Mutex::new(None),
        }
    }

    /// Prepares a router with one or more directed, profile-specific network
    /// transfer tables. Requests select a table through
    /// `modes.transfer_profile_id`.
    pub fn new_with_transfer_tables(
        bundle: Arc<TransitBundle>,
        tables: Vec<TransitTransferTable>,
    ) -> Result<Self> {
        let tables = tables
            .iter()
            .map(PackedTransitTransferTable::from_table)
            .collect::<Result<Vec<_>>>()?;
        Self::new_with_packed_transfer_tables(bundle, tables)
    }

    /// Like [`Self::new_with_transfer_tables`] for tables read with
    /// `read_packed_transit_transfer_table`; paths stay packed in memory.
    pub fn new_with_packed_transfer_tables(
        bundle: Arc<TransitBundle>,
        tables: Vec<PackedTransitTransferTable>,
    ) -> Result<Self> {
        let departures_by_stop = build_departures_by_stop(&bundle);
        let stop_index = StopSpatialIndex::new(&bundle.stops);
        let mut network_transfers = HashMap::new();
        for table in tables {
            let profile_id = table.profile_id.clone();
            let candidates = index_transit_transfer_table(&bundle, &table)?;
            if network_transfers
                .insert(
                    profile_id.clone(),
                    Arc::new(NetworkTransfers {
                        candidates,
                        table,
                        reverse: OnceLock::new(),
                    }),
                )
                .is_some()
            {
                anyhow::bail!("duplicate transit transfer table profile_id '{profile_id}'");
            }
        }
        Ok(Self {
            bundle,
            departures_by_stop,
            stop_index,
            transfer_candidates: Mutex::new(RadiusCache::default()),
            network_transfers,
            backward_indexes: Mutex::new(RadiusCache::default()),
            network_backward_indexes: Mutex::new(HashMap::new()),
            backward_timetable: OnceLock::new(),
            timetable_shape: OnceLock::new(),
            arrival_stops: OnceLock::new(),
            fare_index: OnceLock::new(),
            fare_engine: Mutex::new(None),
        })
    }

    /// The routed transfer table of a profile.
    pub fn transfer_table(&self, profile_id: &str) -> Option<&PackedTransitTransferTable> {
        self.network_transfers
            .get(profile_id)
            .map(|transfers| &transfers.table)
    }

    pub fn transfer_profile_ids(&self) -> Vec<&str> {
        let mut ids = self
            .network_transfers
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids
    }

    /// Cached reverse timetable/transfer index for the request's transfer
    /// profile. Only arrive-by requests need one.
    fn backward_index_for(
        &self,
        modes: &TransitModeOptions,
        transfers: &Csr<StopCandidate>,
    ) -> Result<Arc<BackwardIndex>> {
        let radius = modes.max_transfer_distance_m.to_bits();
        let known = match &modes.transfer_profile_id {
            Some(profile_id) => self
                .network_backward_indexes
                .lock()
                .expect("transit backward index cache is poisoned")
                .get(profile_id)
                .cloned(),
            None => self
                .backward_indexes
                .lock()
                .expect("transit backward index cache is poisoned")
                .get(radius),
        };
        if let Some(index) = known {
            return Ok(index);
        }
        let timetable = self.backward_timetable.get_or_init(|| {
            Arc::new(BackwardTimetable::build(
                self.bundle.as_ref(),
                &self.departures_by_stop,
            ))
        });
        let index = Arc::new(BackwardIndex::with_timetable(
            Arc::clone(timetable),
            transfers,
        ));
        match &modes.transfer_profile_id {
            Some(profile_id) => {
                self.network_backward_indexes
                    .lock()
                    .expect("transit backward index cache is poisoned")
                    .insert(profile_id.clone(), Arc::clone(&index));
            }
            None => self
                .backward_indexes
                .lock()
                .expect("transit backward index cache is poisoned")
                .insert(radius, Arc::clone(&index), index.transfer_bytes()),
        }
        Ok(index)
    }

    fn transfer_candidates_for(&self, modes: &TransitModeOptions) -> Result<TransferSet> {
        if !modes.max_transfer_distance_m.is_finite() || modes.max_transfer_distance_m < 0.0 {
            anyhow::bail!("max_transfer_distance_m must be finite and nonnegative");
        }
        let Some(profile_id) = modes.transfer_profile_id.as_deref() else {
            let key = modes.max_transfer_distance_m.to_bits();
            let mut cache = self
                .transfer_candidates
                .lock()
                .expect("transit transfer cache is poisoned");
            if let Some(candidates) = cache.get(key) {
                return Ok(TransferSet::Geometric(candidates));
            }
            let candidates = Arc::new(build_transfer_candidates(
                &self.bundle,
                &self.stop_index,
                modes.max_transfer_distance_m,
            ));
            let bytes = candidates.bytes();
            cache.insert(key, Arc::clone(&candidates), bytes);
            return Ok(TransferSet::Geometric(candidates));
        };
        self.network_transfers
            .get(profile_id)
            .map(|transfers| TransferSet::Network(Arc::clone(transfers)))
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "transit transfer profile '{}' is not loaded; available profiles: {:?}",
                    profile_id,
                    self.transfer_profile_ids()
                )
            })
    }

    pub fn bundle(&self) -> &TransitBundle {
        self.bundle.as_ref()
    }

    /// The bundle itself, for another router on the same feed.
    pub fn shared_bundle(&self) -> Arc<TransitBundle> {
        Arc::clone(&self.bundle)
    }

    /// Fare rules compiled for `options`. The search options in `optimize`
    /// do not change them.
    fn fare_engine_for(&self, options: &TransitFareOptions) -> Result<Arc<FareEngine>> {
        let key = serde_json::to_string(&TransitFareOptions {
            optimize: None,
            ..options.clone()
        })?;
        let mut cache = self
            .fare_engine
            .lock()
            .expect("transit fare engine cache is poisoned");
        if let Some((known, engine)) = cache.as_ref()
            && *known == key
        {
            return Ok(Arc::clone(engine));
        }
        let engine = Arc::new(FareEngine::compile(self.bundle.as_ref(), options)?);
        *cache = Some((key, Arc::clone(&engine)));
        Ok(engine)
    }

    #[doc(hidden)]
    pub fn fare_index(&self) -> &FareIndex {
        self.fare_index
            .get_or_init(|| FareIndex::build(self.bundle.as_ref(), &self.departures_by_stop))
    }

    /// The fare of a journey this router returned, given as its `legs`.
    /// `modes` are the mode options of the request that produced them. Route
    /// requests with `fares` already carry this in `summary.fare`.
    pub fn journey_fare(
        &self,
        legs: &[TransitLeg],
        modes: &TransitModeOptions,
        options: &TransitFareOptions,
    ) -> Result<TransitJourneyFare> {
        let engine = self.fare_engine_for(options)?;
        Ok(journey_fare_of_legs(
            self.bundle.as_ref(),
            &self.departures_by_stop,
            &FareContext {
                engine: &engine,
                index: self.fare_index(),
                bundle: self.bundle.as_ref(),
                departures: &self.departures_by_stop,
            },
            modes,
            legs,
        ))
    }

    /// The transfers and reverse indexes of a request.
    #[doc(hidden)]
    pub fn search_parts(&self, modes: &TransitModeOptions, arrive_by: bool) -> Result<SearchParts> {
        let transfers = self.transfer_candidates_for(modes)?;
        let backward = arrive_by
            .then(|| self.backward_index_for(modes, transfers.candidates()))
            .transpose()?;
        Ok(SearchParts {
            transfers,
            backward,
        })
    }

    /// This feed as a search sees it.
    #[doc(hidden)]
    pub fn runtime<'a>(
        &'a self,
        parts: &'a SearchParts,
        modes: &TransitModeOptions,
        street_estimator: Option<&'a dyn StreetTimeEstimator>,
    ) -> TransitRuntime<'a> {
        let runtime = parts.transfers.runtime(TransitRuntime::new(
            self.bundle.as_ref(),
            &self.departures_by_stop,
            &self.stop_index,
            parts.transfers.candidates(),
            modes,
            street_estimator,
        ));
        match parts.backward.as_deref() {
            Some(index) => runtime.with_backward_index(index),
            None => runtime,
        }
    }

    /// Adds what bounds a route search.
    #[doc(hidden)]
    pub fn bounded<'a>(
        &'a self,
        parts: &'a SearchParts,
        runtime: TransitRuntime<'a>,
    ) -> TransitRuntime<'a> {
        runtime.with_search_bounds(SearchBounds {
            shape: self.timetable_shape(),
            walks: parts.transfers.reverse_walks(),
        })
    }

    #[doc(hidden)]
    pub fn timetable_shape(&self) -> &TimetableShape {
        self.timetable_shape
            .get_or_init(|| TimetableShape::build(self.bundle.as_ref()))
    }

    /// Per stop, whether a vehicle arrives there.
    #[doc(hidden)]
    pub fn arrival_stops(&self) -> &[bool] {
        self.arrival_stops.get_or_init(|| {
            let mut stops = vec![false; self.bundle.stops.len()];
            for connection in &self.bundle.connections {
                if let Some(stop) = stops.get_mut(connection.to_stop_index as usize) {
                    *stop = true;
                }
            }
            stops
        })
    }

    #[doc(hidden)]
    pub fn departure_index(&self) -> &DepartureIndex {
        &self.departures_by_stop
    }

    #[doc(hidden)]
    pub fn stop_spatial_index(&self) -> &StopSpatialIndex {
        &self.stop_index
    }

    pub fn execute_route(&self, request: &TransitRouteRequest) -> Result<TransitRouteResult> {
        self.execute_route_with_street_estimator(request, None)
    }

    /// Route with an optional network street-time oracle for access/egress
    /// legs; it is consulted only when the request opts into
    /// `modes.street_access = "network"`. Missing estimates make candidates
    /// unreachable rather than falling back to straight-line time.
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
                anyhow::bail!("transit {side} '{}' needs lon and lat", point.id);
            }
        }
        let parts = self.search_parts(&request.modes, request.time.arrive_by)?;
        let runtime = self.bounded(
            &parts,
            self.runtime(&parts, &request.modes, street_estimator),
        );
        let fare_engine = request
            .fares
            .as_ref()
            .map(|options| self.fare_engine_for(options))
            .transpose()?;
        let runtime = runtime.with_fares(fare_engine.as_deref().map(|engine| FareContext {
            engine,
            index: self.fare_index(),
            bundle: self.bundle.as_ref(),
            departures: &self.departures_by_stop,
        }));
        execute_route_on(&runtime, request)
    }

    pub fn execute_service_area(
        &self,
        request: &TransitServiceAreaRequest,
    ) -> Result<TransitServiceAreaResult> {
        self.execute_service_area_with_street_estimator(request, None)
    }

    /// Service area with an optional network street-time oracle for access
    /// legs; consulted only when the request opts into
    /// `modes.street_access = "network"`. Missing estimates make candidates
    /// unreachable rather than falling back to straight-line time.
    pub fn execute_service_area_with_street_estimator(
        &self,
        request: &TransitServiceAreaRequest,
        street_estimator: Option<&dyn StreetTimeEstimator>,
    ) -> Result<TransitServiceAreaResult> {
        let parts = self.search_parts(&request.modes, request.time.arrive_by)?;
        let runtime = self.runtime(&parts, &request.modes, street_estimator);
        execute_service_area_on(&runtime, request)
    }

    /// Travel time, boardings and fare between each point and every stop
    /// within reach; see [`crate::TransitStopCostRequest`].
    pub fn stop_costs(
        &self,
        request: &crate::TransitStopCostRequest<'_>,
    ) -> Result<crate::TransitStopCosts> {
        if request.modes.street_access != crate::TransitStreetAccessModel::StraightLine {
            anyhow::bail!("stop costs use straight-line street access");
        }
        let parts = self.search_parts(request.modes, request.time.arrive_by)?;
        let runtime = self.runtime(&parts, request.modes, None);
        let engine = request
            .fares
            .map(|options| self.fare_engine_for(options))
            .transpose()?;
        crate::stop_costs::stop_costs_on(&runtime, engine.as_deref(), request)
    }
}

pub fn execute_transit_route(
    bundle: &TransitBundle,
    request: &TransitRouteRequest,
) -> Result<TransitRouteResult> {
    if let Some(profile_id) = request.modes.transfer_profile_id.as_deref() {
        anyhow::bail!(
            "transit transfer profile '{}' requires PreparedTransitRouter::new_with_transfer_tables",
            profile_id
        );
    }
    let departures_by_stop = build_departures_by_stop(bundle);
    let stop_index = StopSpatialIndex::new(&bundle.stops);
    let transfer_candidates =
        build_transfer_candidates(bundle, &stop_index, request.modes.max_transfer_distance_m);
    let backward_index = request
        .time
        .arrive_by
        .then(|| BackwardIndex::build(bundle, &departures_by_stop, &transfer_candidates));
    let runtime = TransitRuntime::new(
        bundle,
        &departures_by_stop,
        &stop_index,
        &transfer_candidates,
        &request.modes,
        None,
    );
    let runtime = match backward_index.as_ref() {
        Some(index) => runtime.with_backward_index(index),
        None => runtime,
    };
    let fares = request
        .fares
        .as_ref()
        .map(|options| -> Result<_> {
            Ok((
                FareEngine::compile(bundle, options)?,
                FareIndex::build(bundle, &departures_by_stop),
            ))
        })
        .transpose()?;
    let runtime = runtime.with_fares(fares.as_ref().map(|(engine, index)| FareContext {
        engine,
        index,
        bundle,
        departures: &departures_by_stop,
    }));
    execute_route_on(&runtime, request)
}

pub fn execute_route_on<N: SearchNetwork>(
    network: &N,
    request: &TransitRouteRequest,
) -> Result<TransitRouteResult> {
    let mut result = search_transit_route_with_runtime(network, request)?;
    if let Some(fares) = network.fares() {
        match request
            .fares
            .as_ref()
            .and_then(|options| options.optimize.as_ref())
        {
            Some(optimize) => result = optimize_route(network, request, fares, optimize, result)?,
            None => annotate_result(fares, request, &mut result),
        }
    }
    result.diagnostics.extend(network.diagnostics());
    Ok(result)
}

fn search_transit_route_with_runtime<N: SearchNetwork>(
    network: &N,
    request: &TransitRouteRequest,
) -> Result<TransitRouteResult> {
    if request.time.arrive_by {
        return execute_transit_route_arrive_by(network, request);
    }
    let access_modes = request.modes.validated_access_modes()?;
    let egress_modes = request.modes.validated_egress_modes()?;

    let departure_s = network.request_time_seconds(&request.time.datetime)?;
    let search_end_s = departure_s.saturating_add(request.time.search_window_s);
    let access = best_street_candidates(
        network,
        &request.origin,
        &access_modes,
        &request.modes,
        false,
    );
    let egress = best_street_candidates(
        network,
        &request.destination,
        &egress_modes,
        &request.modes,
        true,
    );
    if access.is_empty() || egress.is_empty() {
        return Ok(unreachable_transit_route(
            network,
            request,
            departure_s,
            format!(
                "no stop found within access/egress limits (access candidates {}, egress candidates {})",
                access.len(),
                egress.len()
            ),
        ));
    }

    // Bounded scans: the timetable pass names an arrival time, and the scan
    // drops every state that cannot arrive by it. A scan stands only when it
    // arrives by its bound; otherwise the bound moves later and the scan
    // repeats, so a wrong estimate costs time, never correctness.
    // Alternatives widen the bound by their own arrival limit, which only
    // grows with the best arrival.
    let collect_alternatives = request.alternatives.max_routes > 1;
    if network.is_bounded()
        && !transit_leg_minimums_enabled(&request.modes)
        && (!collect_alternatives || request.alternatives.max_time_ratio >= 1.0)
    {
        let estimate = network.earliest_arrival_estimate(
            &access,
            &egress,
            &request.modes,
            departure_s,
            search_end_s,
        );
        let mut bound_s = match estimate {
            ArrivalEstimate::Unreachable => {
                return Ok(unreachable_transit_route(
                    network,
                    request,
                    departure_s,
                    unreachable_transit_route_diagnostic(request, false),
                ));
            }
            ArrivalEstimate::Arrival(arrival_s) => Some(arrival_s),
            ArrivalEstimate::Unknown => None,
        };
        // Seconds added to a bound that proved too early; grows each time.
        let mut widen_s = 10 * 60;
        while let Some(arrival_s) = bound_s {
            let limit_s = if collect_alternatives {
                transit_alternative_arrival_limit(departure_s, arrival_s, request).max(arrival_s)
            } else {
                arrival_s
            };
            let Some(reachable) = network.reachability(
                &egress,
                &request.modes,
                departure_s,
                search_end_s,
                0,
                limit_s,
            ) else {
                break;
            };
            let search = forward_search(
                network,
                request,
                departure_s,
                search_end_s,
                &access,
                &egress,
                Some(&reachable),
            )?;
            match search.best_final.as_ref().map(|found| found.arrival_s) {
                Some(found_s) if found_s <= arrival_s => {
                    return finish_forward_search(network, request, departure_s, search);
                }
                // A real journey that arrives later than the bound: its
                // arrival is a bound the next scan is sure to meet.
                Some(found_s) => bound_s = Some(found_s),
                // Without a deadline the scan kept every state that reaches
                // the destination at all, so there is no journey.
                None if arrival_s == u32::MAX => {
                    return finish_forward_search(network, request, departure_s, search);
                }
                None => {
                    bound_s = Some(if widen_s > 3 * 60 * 60 {
                        u32::MAX
                    } else {
                        arrival_s.saturating_add(widen_s)
                    });
                    widen_s *= 3;
                }
            }
        }
    }
    let search = forward_search(
        network,
        request,
        departure_s,
        search_end_s,
        &access,
        &egress,
        None,
    )?;
    finish_forward_search(network, request, departure_s, search)
}

fn unreachable_transit_route<N: SearchNetwork>(
    network: &N,
    request: &TransitRouteRequest,
    departure_s: u32,
    diagnostic: String,
) -> TransitRouteResult {
    TransitRouteResult {
        route_id: request.route_id.clone(),
        time_context: network.time_context(),
        outcome: TransitOutcome::Unreachable,
        summary: TransitRouteSummary {
            departure_s,
            ..TransitRouteSummary::default()
        },
        legs: Vec::new(),
        stops: Vec::new(),
        stop_segments: Vec::new(),
        diagnostics: vec![diagnostic],
        alternatives: Vec::new(),
        feeds: Vec::new(),
        realtime: None,
    }
}

/// What one earliest-arrival scan settled.
struct ForwardSearch {
    prev: StateMap<StateKey, PrevStep>,
    best_final: Option<FinalCandidate>,
    final_candidates: Vec<FinalCandidate>,
}

/// Earliest-arrival scan. With `reachable`, states that cannot reach the
/// destination by its deadline are never queued; every state on a journey that
/// does arrive by the deadline is kept, in the order an unbounded scan settles
/// them, so the bounded scan picks the same journey.
fn forward_search<N: SearchNetwork>(
    network: &N,
    request: &TransitRouteRequest,
    departure_s: u32,
    search_end_s: u32,
    access: &[StreetCandidate],
    egress: &[StreetCandidate],
    reachable: Option<&N::Reachable>,
) -> Result<ForwardSearch> {
    let on_foot_in_time = |stop_index: u32, time_s: u32| {
        reachable.is_none_or(|reachable| reachable.on_foot_in_time(stop_index, time_s))
    };
    let mut heap = BinaryHeap::new();
    let mut best = StateMap::<StateKey, u32>::default();
    let mut prev = StateMap::<StateKey, PrevStep>::default();
    let mut settled = Settled::default();
    for candidate in access {
        let state = StateKey {
            stop_index: candidate.stop_index,
            boardings: 0,
            connection_index: u32::MAX,
            can_alight: false,
            transfer_from_connection: u32::MAX,
        };
        let arrival_s = departure_s.saturating_add(candidate.time_s);
        if !on_foot_in_time(candidate.stop_index, arrival_s) {
            continue;
        }
        relax_state(
            &mut heap,
            &mut best,
            &mut prev,
            state,
            arrival_s,
            PrevStep::Access {
                from_id: request.origin.id.clone(),
                from_name: request.origin.id.clone(),
                from_lon: request.origin.lon,
                from_lat: request.origin.lat,
                departure_s,
                time_s: candidate.time_s,
                mode: candidate.mode,
                network_path: candidate.network_path.clone(),
            },
        );
    }

    let egress_by_stop = egress
        .iter()
        .map(|candidate| (candidate.stop_index, candidate))
        .collect::<StateMap<_, _>>();
    let mut best_final: Option<FinalCandidate> = None;
    let mut final_candidates = Vec::<FinalCandidate>::new();
    let collect_alternatives = request.alternatives.max_routes > 1;
    let collect_final_candidates =
        collect_alternatives || transit_leg_minimums_enabled(&request.modes);

    while let Some(entry) = heap.pop() {
        if best
            .get(&entry.state)
            .is_some_and(|known| *known < entry.time_s)
        {
            continue;
        }
        if !transit_leg_minimums_enabled(&request.modes) && !collect_alternatives {
            if let Some(found) = best_final.as_ref()
                && entry.time_s > found.arrival_s
            {
                continue;
            }
        } else if !transit_leg_minimums_enabled(&request.modes)
            && let Some(found) = best_final.as_ref()
        {
            let max_arrival_s =
                transit_alternative_arrival_limit(departure_s, found.arrival_s, request);
            if entry.time_s > max_arrival_s {
                continue;
            }
        }
        if entry.time_s > search_end_s.saturating_add(6 * 60 * 60) {
            continue;
        }

        if can_finish_with_egress(entry.state)
            && let Some(egress) = egress_by_stop.get(&entry.state.stop_index)
        {
            let arrival_s = entry.time_s.saturating_add(egress.time_s);
            let candidate = FinalCandidate {
                arrival_s,
                state: entry.state,
                egress_time_s: egress.time_s,
                egress_mode: egress.mode,
                egress_network_path: egress.network_path.clone(),
            };
            if collect_final_candidates {
                final_candidates.push(candidate.clone());
            }
            if best_final
                .as_ref()
                .is_none_or(|found| candidate.rank() < found.rank())
            {
                best_final = Some(candidate);
            }
        }

        let todo = settled.plan(network, entry.state, entry.time_s, &request.modes);
        if todo.walks {
            let transfer_departure_s = entry.time_s.saturating_add(request.modes.transfer_slack_s);
            for transfer in network.transfers_from(
                entry.state.stop_index,
                request.modes.max_transfer_distance_m,
            ) {
                if transfer.stop_index == entry.state.stop_index {
                    continue;
                }
                let walk_s = transfer.walk_s(request.modes.walk_speed_kph);
                let arrival_s = transfer_departure_s.saturating_add(walk_s);
                if !on_foot_in_time(transfer.stop_index, arrival_s) {
                    continue;
                }
                let next_state = StateKey {
                    stop_index: transfer.stop_index,
                    boardings: entry.state.boardings,
                    connection_index: u32::MAX,
                    can_alight: false,
                    transfer_from_connection: todo.walk_context,
                };
                relax_state(
                    &mut heap,
                    &mut best,
                    &mut prev,
                    next_state,
                    arrival_s,
                    PrevStep::Transfer {
                        previous: entry.state,
                        departure_s: transfer_departure_s,
                        travel_time_s: walk_s,
                        network_transfer: transfer.network_transfer(),
                    },
                );
            }
        }

        {
            let next_index = todo.next_connection;
            let arrived_on = arriving_connection(entry.state);
            for (index, connection) in todo.departures(network, entry.state, entry.time_s) {
                if connection.departure_s > search_end_s
                    || reachable.is_some_and(|reachable| {
                        !reachable.departure_in_time(entry.state.stop_index, connection.departure_s)
                    })
                {
                    break;
                }
                if !network.route_allowed(connection.route_index) {
                    continue;
                }
                if reachable
                    .is_some_and(|reachable| !reachable.connection_useful(index, &connection))
                {
                    continue;
                }
                let same_run = next_index == index;
                if connection.departure_s
                    < entry.time_s.saturating_add(boarding_slack_s(
                        entry.state,
                        same_run,
                        &request.modes,
                    ))
                {
                    continue;
                }
                if !same_run
                    && (!connection.pickup_allowed
                        || (entry.state.connection_index != u32::MAX && !entry.state.can_alight))
                {
                    continue;
                }
                if !same_run && !network.transfer_allowed(arrived_on, index)? {
                    continue;
                }
                let next_boardings = if same_run {
                    entry.state.boardings
                } else {
                    entry.state.boardings.saturating_add(1)
                };
                if next_boardings > request.modes.max_transfers.saturating_add(1) {
                    continue;
                }
                let next_state = StateKey {
                    stop_index: connection.to_stop_index,
                    boardings: next_boardings,
                    connection_index: index,
                    can_alight: connection.drop_off_allowed,
                    transfer_from_connection: u32::MAX,
                };
                relax_state(
                    &mut heap,
                    &mut best,
                    &mut prev,
                    next_state,
                    connection.arrival_s,
                    PrevStep::Transit {
                        previous: entry.state,
                        connection: *connection,
                    },
                );
            }
        }
    }
    Ok(ForwardSearch {
        prev,
        best_final,
        final_candidates,
    })
}

fn finish_forward_search<N: SearchNetwork>(
    network: &N,
    request: &TransitRouteRequest,
    departure_s: u32,
    search: ForwardSearch,
) -> Result<TransitRouteResult> {
    let ForwardSearch {
        prev,
        best_final,
        mut final_candidates,
    } = search;
    let found_final_candidate = best_final.is_some();
    let Some((arrival_s, mut legs)) =
        select_transit_final_candidate(network, request, &prev, best_final, &mut final_candidates)?
    else {
        return Ok(unreachable_transit_route(
            network,
            request,
            departure_s,
            unreachable_transit_route_diagnostic(request, found_final_candidate),
        ));
    };
    let stops = if request.returns.include_stops {
        build_transit_route_stops(&legs)
    } else {
        Default::default()
    };
    let stop_segments = if request.returns.include_stop_segments {
        build_transit_route_stop_segments(&legs)
    } else {
        Default::default()
    };
    coalesce_transit_legs(&mut legs);
    let summary = summarize_legs(departure_s, arrival_s, &legs);
    let alternatives = build_transit_alternatives(
        network,
        request,
        &prev,
        departure_s,
        &summary,
        &legs,
        final_candidates,
    )?;
    Ok(TransitRouteResult {
        route_id: request.route_id.clone(),
        time_context: network.time_context(),
        outcome: TransitOutcome::Scheduled,
        summary,
        legs,
        stops,
        stop_segments,
        diagnostics: Vec::new(),
        alternatives,
        feeds: Vec::new(),
        realtime: None,
    })
}

fn transit_alternative_arrival_limit(
    departure_s: u32,
    best_arrival_s: u32,
    request: &TransitRouteRequest,
) -> u32 {
    let best_duration = best_arrival_s.saturating_sub(departure_s).max(1);
    let ratio_limit = departure_s
        .saturating_add((best_duration as f64 * request.alternatives.max_time_ratio) as u32);
    let extra_limit = request
        .alternatives
        .max_extra_time_s
        .map(|extra| best_arrival_s.saturating_add(extra))
        .unwrap_or(u32::MAX);
    ratio_limit.min(extra_limit)
}

fn select_transit_final_candidate<N: SearchNetwork>(
    network: &N,
    request: &TransitRouteRequest,
    prev: &StateMap<StateKey, PrevStep>,
    best_final: Option<FinalCandidate>,
    final_candidates: &mut [FinalCandidate],
) -> Result<Option<(u32, Vec<TransitLeg>)>> {
    if !transit_leg_minimums_enabled(&request.modes) {
        let Some(candidate) = best_final else {
            return Ok(None);
        };
        let legs = reconstruct_legs(
            network,
            request,
            prev,
            candidate.state,
            candidate.arrival_s,
            candidate.egress_time_s,
            candidate.egress_mode,
            candidate.egress_network_path,
        )?;
        return Ok(Some((candidate.arrival_s, legs)));
    }

    final_candidates.sort_by_key(FinalCandidate::rank);
    for candidate in final_candidates.iter() {
        let legs = reconstruct_legs(
            network,
            request,
            prev,
            candidate.state,
            candidate.arrival_s,
            candidate.egress_time_s,
            candidate.egress_mode,
            candidate.egress_network_path.clone(),
        )?;
        let mut coalesced = legs.clone();
        coalesce_transit_legs(&mut coalesced);
        if transit_legs_satisfy_minimums(network, &coalesced, &request.modes) {
            return Ok(Some((candidate.arrival_s, legs)));
        }
    }

    Ok(None)
}

pub fn unreachable_transit_route_diagnostic(
    request: &TransitRouteRequest,
    found_candidate: bool,
) -> String {
    if found_candidate && transit_leg_minimums_enabled(&request.modes) {
        return format!(
            "no scheduled journey found that satisfies minimum transit leg constraints (min duration {} s, min distance {:.0} m)",
            request.modes.min_transit_leg_duration_s, request.modes.min_transit_leg_distance_m
        );
    }
    "no scheduled journey found inside the search window".to_string()
}

fn build_transit_alternatives<N: SearchNetwork>(
    network: &N,
    request: &TransitRouteRequest,
    prev: &StateMap<StateKey, PrevStep>,
    departure_s: u32,
    best_summary: &TransitRouteSummary,
    best_legs: &[TransitLeg],
    mut final_candidates: Vec<FinalCandidate>,
) -> Result<Vec<TransitRouteAlternative>> {
    if request.alternatives.max_routes <= 1 {
        return Ok(Vec::new());
    }
    final_candidates.sort_by_key(FinalCandidate::rank);
    let mut alternatives = Vec::new();
    let mut signatures = HashSet::new();
    signatures.insert(transit_leg_signature(best_legs));
    let best_arrival_s = best_summary.arrival_s.unwrap_or(departure_s);
    let arrival_limit = transit_alternative_arrival_limit(departure_s, best_arrival_s, request);

    for candidate in final_candidates {
        if alternatives.len() + 1 >= request.alternatives.max_routes {
            break;
        }
        let arrival_s = candidate.arrival_s;
        if arrival_s > arrival_limit {
            continue;
        }
        let mut legs = reconstruct_legs(
            network,
            request,
            prev,
            candidate.state,
            arrival_s,
            candidate.egress_time_s,
            candidate.egress_mode,
            candidate.egress_network_path,
        )?;
        coalesce_transit_legs(&mut legs);
        if !transit_legs_satisfy_minimums(network, &legs, &request.modes) {
            continue;
        }
        let signature = transit_leg_signature(&legs);
        if !signatures.insert(signature) {
            continue;
        }
        let summary = summarize_legs(departure_s, arrival_s, &legs);
        let stops = if request.returns.include_stops {
            build_transit_route_stops(&legs)
        } else {
            Default::default()
        };
        let stop_segments = if request.returns.include_stop_segments {
            build_transit_route_stop_segments(&legs)
        } else {
            Default::default()
        };
        let rank = alternatives.len() as u32 + 1;
        alternatives.push(TransitRouteAlternative {
            alternative_index: rank,
            rank,
            summary,
            legs,
            stops,
            stop_segments,
        });
    }

    Ok(alternatives)
}

pub(crate) fn transit_leg_signature(legs: &[TransitLeg]) -> String {
    legs.iter()
        .map(|leg| {
            format!(
                "{:?}:{}:{}:{}:{}",
                leg.leg_type,
                leg.from_id,
                leg.to_id,
                leg.route_id.as_deref().unwrap_or(""),
                leg.trip_id.as_deref().unwrap_or("")
            )
        })
        .collect::<Vec<_>>()
        .join("|")
}

#[cfg(test)]
mod tests {
    use super::RadiusCache;

    #[test]
    fn radius_cache_keeps_recent_small_entries_and_always_the_latest() {
        let mut cache = RadiusCache::default();
        for radius in 0..5_u64 {
            cache.insert(radius, radius, 1);
        }
        assert_eq!(cache.get(0), None);
        assert_eq!(cache.get(1), Some(1));
        cache.insert(5, 5, 1);
        assert_eq!((cache.get(2), cache.get(1)), (None, Some(1)));

        cache.insert(6, 6, RadiusCache::<u64>::MAX_BYTES + 1);
        assert_eq!((cache.get(1), cache.get(6)), (None, Some(6)));
        cache.insert(7, 7, 1);
        assert_eq!((cache.get(6), cache.get(7)), (None, Some(7)));
    }
}
