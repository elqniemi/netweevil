use std::collections::{BinaryHeap, HashMap, HashSet};
use std::sync::{Arc, Mutex, OnceLock};

use anyhow::Result;

use crate::backward::{BackwardIndex, BackwardTimetable, execute_transit_route_arrive_by};
use crate::bounds::{
    ArrivalEstimate, Reachability, ReverseWalks, TimetableShape, earliest_arrival_estimate,
    reachability, reverse_transfer_slots,
};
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
use crate::runtime::{
    DepartureIndex, PrevStep, SearchBounds, StateKey, StateMap, StopCandidate, StopSpatialIndex,
    StreetCandidate, StreetTimeEstimator, TransitRuntime, best_street_candidates, boarding_slack_s,
    build_departures_by_stop, build_transfer_candidates, can_finish_with_egress,
    can_start_transfer_walk, relax_state,
};
use crate::service_area::execute_transit_service_area_with_runtime;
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
    /// Built on the first request with fares.
    fare_index: OnceLock<FareIndex>,
    /// Fare rules compiled for the latest fare options seen.
    fare_engine: Mutex<Option<(String, Arc<FareEngine>)>>,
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
            fare_index: OnceLock::new(),
            fare_engine: Mutex::new(None),
        })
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

    fn fare_index(&self) -> &FareIndex {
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
            },
            modes,
            legs,
        ))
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
        let transfers = self.transfer_candidates_for(&request.modes)?;
        let backward_index = request
            .time
            .arrive_by
            .then(|| self.backward_index_for(&request.modes, transfers.candidates()))
            .transpose()?;
        let runtime = transfers.runtime(TransitRuntime::new(
            self.bundle.as_ref(),
            &self.departures_by_stop,
            &self.stop_index,
            transfers.candidates(),
            &request.modes,
            street_estimator,
        ));
        let runtime = runtime.with_search_bounds(SearchBounds {
            shape: self
                .timetable_shape
                .get_or_init(|| TimetableShape::build(self.bundle.as_ref())),
            walks: transfers.reverse_walks(),
        });
        let runtime = match backward_index.as_deref() {
            Some(index) => runtime.with_backward_index(index),
            None => runtime,
        };
        let fare_engine = request
            .fares
            .as_ref()
            .map(|options| self.fare_engine_for(options))
            .transpose()?;
        let runtime = runtime.with_fares(fare_engine.as_deref().map(|engine| FareContext {
            engine,
            index: self.fare_index(),
        }));
        execute_transit_route_with_runtime(&runtime, request)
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
        let transfers = self.transfer_candidates_for(&request.modes)?;
        let backward_index = request
            .time
            .arrive_by
            .then(|| self.backward_index_for(&request.modes, transfers.candidates()))
            .transpose()?;
        let runtime = transfers.runtime(TransitRuntime::new(
            self.bundle.as_ref(),
            &self.departures_by_stop,
            &self.stop_index,
            transfers.candidates(),
            &request.modes,
            street_estimator,
        ));
        let runtime = match backward_index.as_deref() {
            Some(index) => runtime.with_backward_index(index),
            None => runtime,
        };
        execute_transit_service_area_with_runtime(&runtime, request)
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
        let transfers = self.transfer_candidates_for(request.modes)?;
        let backward_index = request
            .time
            .arrive_by
            .then(|| self.backward_index_for(request.modes, transfers.candidates()))
            .transpose()?;
        let runtime = transfers.runtime(TransitRuntime::new(
            self.bundle.as_ref(),
            &self.departures_by_stop,
            &self.stop_index,
            transfers.candidates(),
            request.modes,
            None,
        ));
        let runtime = match backward_index.as_deref() {
            Some(index) => runtime.with_backward_index(index),
            None => runtime,
        };
        let engine = request
            .fares
            .map(|options| self.fare_engine_for(options))
            .transpose()?;
        crate::stop_costs::stop_costs(&runtime, engine.as_deref(), request)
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
    let runtime = TransitRuntime::new(
        bundle,
        &departures_by_stop,
        &stop_index,
        &transfer_candidates,
        &request.modes,
        None,
    );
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
    let runtime = runtime.with_fares(
        fares
            .as_ref()
            .map(|(engine, index)| FareContext { engine, index }),
    );
    execute_transit_route_with_runtime(&runtime, request)
}

fn execute_transit_route_with_runtime(
    runtime: &TransitRuntime<'_>,
    request: &TransitRouteRequest,
) -> Result<TransitRouteResult> {
    let mut result = search_transit_route_with_runtime(runtime, request)?;
    if let Some(fares) = runtime.fares.as_ref() {
        match request
            .fares
            .as_ref()
            .and_then(|options| options.optimize.as_ref())
        {
            Some(optimize) => result = optimize_route(runtime, request, fares, optimize, result)?,
            None => annotate_result(runtime, fares, request, &mut result),
        }
    }
    result
        .diagnostics
        .extend(runtime.bundle.import_diagnostics.iter().cloned());
    Ok(result)
}

fn search_transit_route_with_runtime(
    runtime: &TransitRuntime<'_>,
    request: &TransitRouteRequest,
) -> Result<TransitRouteResult> {
    let bundle = runtime.bundle;
    if request.time.arrive_by {
        return execute_transit_route_arrive_by(runtime, request);
    }
    let access_modes = request.modes.validated_access_modes()?;
    let egress_modes = request.modes.validated_egress_modes()?;

    let departure_s = runtime.request_time_seconds(&request.time.datetime)?;
    let search_end_s = departure_s.saturating_add(request.time.search_window_s);
    let access = best_street_candidates(
        runtime,
        &request.origin,
        &access_modes,
        &request.modes,
        false,
    );
    let egress = best_street_candidates(
        runtime,
        &request.destination,
        &egress_modes,
        &request.modes,
        true,
    );
    if access.is_empty() || egress.is_empty() {
        return Ok(unreachable_transit_route(
            bundle,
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
    if let Some(bounds) = runtime.search_bounds.as_ref()
        && !transit_leg_minimums_enabled(&request.modes)
        && (!collect_alternatives || request.alternatives.max_time_ratio >= 1.0)
    {
        let estimate = earliest_arrival_estimate(
            bundle,
            bounds.shape,
            &runtime.allowed_routes,
            runtime.all_transfer_candidates(),
            &access,
            &egress,
            &request.modes,
            departure_s,
            search_end_s,
        );
        let mut bound_s = match estimate {
            ArrivalEstimate::Unreachable => {
                return Ok(unreachable_transit_route(
                    bundle,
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
            let Some(reachable) = reachability(
                bundle,
                bounds.shape,
                &runtime.allowed_routes,
                &bounds.walks,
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
                runtime,
                request,
                departure_s,
                search_end_s,
                &access,
                &egress,
                Some(&reachable),
            )?;
            match search.best_final.as_ref().map(|found| found.arrival_s) {
                Some(found_s) if found_s <= arrival_s => {
                    return finish_forward_search(runtime, request, departure_s, search);
                }
                // A real journey that arrives later than the bound: its
                // arrival is a bound the next scan is sure to meet.
                Some(found_s) => bound_s = Some(found_s),
                // Without a deadline the scan kept every state that reaches
                // the destination at all, so there is no journey.
                None if arrival_s == u32::MAX => {
                    return finish_forward_search(runtime, request, departure_s, search);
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
        runtime,
        request,
        departure_s,
        search_end_s,
        &access,
        &egress,
        None,
    )?;
    finish_forward_search(runtime, request, departure_s, search)
}

fn unreachable_transit_route(
    bundle: &TransitBundle,
    request: &TransitRouteRequest,
    departure_s: u32,
    diagnostic: String,
) -> TransitRouteResult {
    TransitRouteResult {
        route_id: request.route_id.clone(),
        time_context: bundle.time_context(),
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
fn forward_search(
    runtime: &TransitRuntime<'_>,
    request: &TransitRouteRequest,
    departure_s: u32,
    search_end_s: u32,
    access: &[StreetCandidate],
    egress: &[StreetCandidate],
    reachable: Option<&Reachability>,
) -> Result<ForwardSearch> {
    let on_foot_in_time = |stop_index: u32, time_s: u32| {
        reachable.is_none_or(|reachable| reachable.on_foot_in_time(stop_index, time_s))
    };
    let mut heap = BinaryHeap::new();
    let mut best = StateMap::<StateKey, u32>::default();
    let mut prev = StateMap::<StateKey, PrevStep>::default();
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
        .collect::<HashMap<_, _>>();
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
                && entry.time_s >= found.arrival_s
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
                .is_none_or(|found| arrival_s < found.arrival_s)
            {
                best_final = Some(candidate);
            }
        }

        if can_start_transfer_walk(entry.state) {
            let transfer_departure_s = entry.time_s.saturating_add(request.modes.transfer_slack_s);
            for transfer in runtime
                .transfer_candidates(entry.state.stop_index)
                .iter()
                .take_while(|transfer| transfer.distance_m <= request.modes.max_transfer_distance_m)
            {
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
                    transfer_from_connection: runtime
                        .transfer_walk_context(entry.state.connection_index),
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

        if let Some(departures) = runtime
            .departures_by_stop
            .by_stop
            .get(entry.state.stop_index as usize)
        {
            // The binary-search predicate must be monotone in departure
            // time. Trip-specific slack is checked after locating the range.
            let start = departures.partition_point(|index| {
                runtime.bundle.connections[*index as usize].departure_s < entry.time_s
            });
            for index in &departures[start..] {
                let connection = &runtime.bundle.connections[*index as usize];
                if connection.departure_s > search_end_s
                    || reachable.is_some_and(|reachable| {
                        !reachable.departure_in_time(entry.state.stop_index, connection.departure_s)
                    })
                {
                    break;
                }
                if !runtime.allowed_routes[connection.route_index as usize] {
                    continue;
                }
                if reachable.is_some_and(|reachable| !reachable.connection_useful(*index)) {
                    continue;
                }
                let same_run = runtime
                    .departures_by_stop
                    .next_connection
                    .get(entry.state.connection_index as usize)
                    .is_some_and(|next| *next == *index);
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
                if !same_run && !runtime.forward_transfer_allowed(entry.state, connection)? {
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
                    connection_index: *index,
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

fn finish_forward_search(
    runtime: &TransitRuntime<'_>,
    request: &TransitRouteRequest,
    departure_s: u32,
    search: ForwardSearch,
) -> Result<TransitRouteResult> {
    let bundle = runtime.bundle;
    let ForwardSearch {
        prev,
        best_final,
        mut final_candidates,
    } = search;
    let found_final_candidate = best_final.is_some();
    let Some((arrival_s, mut legs)) = select_transit_final_candidate(
        bundle,
        runtime,
        request,
        &prev,
        best_final,
        &mut final_candidates,
    )?
    else {
        return Ok(unreachable_transit_route(
            bundle,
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
        bundle,
        runtime,
        request,
        &prev,
        departure_s,
        &summary,
        &legs,
        final_candidates,
    )?;
    Ok(TransitRouteResult {
        route_id: request.route_id.clone(),
        time_context: bundle.time_context(),
        outcome: TransitOutcome::Scheduled,
        summary,
        legs,
        stops,
        stop_segments,
        diagnostics: Vec::new(),
        alternatives,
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

fn select_transit_final_candidate(
    bundle: &TransitBundle,
    runtime: &TransitRuntime<'_>,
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
            bundle,
            runtime,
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

    final_candidates.sort_by_key(|candidate| (candidate.arrival_s, candidate.state.boardings));
    for candidate in final_candidates.iter() {
        let legs = reconstruct_legs(
            bundle,
            runtime,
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
        if transit_legs_satisfy_minimums(bundle, &coalesced, &request.modes) {
            return Ok(Some((candidate.arrival_s, legs)));
        }
    }

    Ok(None)
}

pub(crate) fn unreachable_transit_route_diagnostic(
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

fn build_transit_alternatives(
    bundle: &TransitBundle,
    runtime: &TransitRuntime<'_>,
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
    final_candidates.sort_by_key(|candidate| (candidate.arrival_s, candidate.state.boardings));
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
            bundle,
            runtime,
            request,
            prev,
            candidate.state,
            arrival_s,
            candidate.egress_time_s,
            candidate.egress_mode,
            candidate.egress_network_path,
        )?;
        coalesce_transit_legs(&mut legs);
        if !transit_legs_satisfy_minimums(bundle, &legs, &request.modes) {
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
