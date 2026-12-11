//! Latest-departure ("arrive by") transit search.
//!
//! The forward scan settles states by earliest arrival; this module mirrors it
//! in reverse, settling states by the latest clock time at which a traveller
//! can still be at a stop and reach the requested target by the deadline. The
//! two scans share the same connection arrays, transfer candidates, street
//! access estimator, and slack rules, so an arrive-by journey obeys exactly
//! the transfer and boarding constraints a depart-after journey does.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::hash::BuildHasher;
use std::sync::Arc;

use anyhow::Result;

use crate::bounds::{ForwardReach, forward_reach, reachability};
use crate::csr::Csr;
use crate::legs::{
    build_transit_route_stop_segments, build_transit_route_stops, coalesce_transit_legs,
    reconstruct_arrive_by_legs, summarize_legs, transit_leg_minimums_enabled,
    transit_legs_satisfy_minimums,
};
use crate::model::{
    AccessMode, TransitBundle, TransitConnection, TransitLeg, TransitOutcome,
    TransitRouteAlternative, TransitRouteRequest, TransitRouteResult, TransitRouteSummary,
    TransitStreetPath,
};
use crate::router::{transit_leg_signature, unreachable_transit_route_diagnostic};
use crate::runtime::{
    DepartureIndex, StateMap, StopCandidate, StreetCandidate, TransitRuntime,
    best_street_candidates, previous_connections,
};

/// Egress, transfer, and access legs may sit outside the connection search
/// window; the scan keeps expanding states this far below the window floor,
/// mirroring the forward scan's tail allowance above its window ceiling.
const BACKWARD_WINDOW_TAIL_S: u32 = 6 * 60 * 60;

/// Timetable and transfer indexes the latest-departure scan needs. Connections
/// are referenced by index into `TransitBundle::connections`, so the forward
/// scan's arrays and the bundle itself are never duplicated.
pub(crate) struct BackwardIndex {
    timetable: Arc<BackwardTimetable>,
    /// Per stop, the transfers that end there. Transfer tables are directed,
    /// so the reverse scan cannot read the forward adjacency.
    reverse_transfers: Csr<ReverseTransfer>,
}

/// The transfer-independent half of [`BackwardIndex`], shared by the indexes
/// of every transfer profile.
pub(crate) struct BackwardTimetable {
    /// Per stop, connections ending there, ordered by arrival time.
    arrivals_by_stop: Csr<u32>,
    /// Previous connection on the same vehicle, or u32::MAX at its first stop.
    previous_connection: Vec<u32>,
}

#[derive(Debug, Clone, Copy, Default)]
struct ReverseTransfer {
    from_stop_index: u32,
    /// Slot inside `transfer_candidates[from_stop_index]`, so the walk time
    /// and the network path are read from the forward table without copying.
    slot: u32,
    distance_m: f64,
}

impl BackwardTimetable {
    pub(crate) fn build(bundle: &TransitBundle, departures: &DepartureIndex) -> Self {
        let stops = bundle.stops.len() as u32;
        let mut arrivals_by_stop = Csr::group(
            bundle.stops.len(),
            bundle
                .connections
                .iter()
                .enumerate()
                .filter(move |(_, connection)| connection.to_stop_index < stops)
                .map(|(index, connection)| (connection.to_stop_index, index as u32)),
        );
        arrivals_by_stop.for_each_row_mut(|arrivals| {
            arrivals.sort_unstable_by_key(|index| bundle.connections[*index as usize].arrival_s);
        });
        Self {
            arrivals_by_stop,
            previous_connection: previous_connections(&departures.next_connection),
        }
    }
}

impl BackwardIndex {
    /// Bytes this index holds beside the shared timetable half.
    pub(crate) fn transfer_bytes(&self) -> usize {
        self.reverse_transfers.bytes()
    }

    pub(crate) fn build(
        bundle: &TransitBundle,
        departures: &DepartureIndex,
        transfer_candidates: &Csr<StopCandidate>,
    ) -> Self {
        Self::with_timetable(
            Arc::new(BackwardTimetable::build(bundle, departures)),
            transfer_candidates,
        )
    }

    pub(crate) fn with_timetable(
        timetable: Arc<BackwardTimetable>,
        transfer_candidates: &Csr<StopCandidate>,
    ) -> Self {
        Self {
            timetable,
            reverse_transfers: build_reverse_transfers(transfer_candidates),
        }
    }
}

fn build_reverse_transfers(transfer_candidates: &Csr<StopCandidate>) -> Csr<ReverseTransfer> {
    let stops = transfer_candidates.len() as u32;
    let mut reverse = Csr::group(
        transfer_candidates.len(),
        transfer_candidates
            .entries()
            .filter(move |(from_stop_index, _, candidate)| {
                candidate.stop_index != *from_stop_index && candidate.stop_index < stops
            })
            .map(|(from_stop_index, slot, candidate)| {
                (
                    candidate.stop_index,
                    ReverseTransfer {
                        from_stop_index,
                        slot,
                        distance_m: candidate.distance_m,
                    },
                )
            }),
    );
    reverse.for_each_row_mut(|incoming| {
        incoming.sort_by(|left, right| left.distance_m.total_cmp(&right.distance_m));
    });
    reverse
}

/// How the traveller occupies a stop at the state's clock time. The three
/// stances mirror the forward scan's state kinds: a foot arrival may only
/// board, a vehicle arrival may transfer or finish, and an on-board state
/// carries its run so staying aboard stays free of boarding slack.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) enum BackwardStance {
    /// Arrived on foot (access or transfer walk); the only continuation is
    /// boarding a vehicle here.
    OnFoot,
    /// Alighted from a vehicle; may transfer on foot or finish with egress.
    Alighted,
    /// Aboard the indexed connection. Distinguishes repeated visits to a stop.
    Aboard(u32),
}

/// `boardings` counts the vehicle boardings between this state and the target,
/// the mirror of the forward scan's boardings-since-origin counter.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct BackwardStateKey {
    pub(crate) stop_index: u32,
    pub(crate) boardings: u8,
    pub(crate) stance: BackwardStance,
    /// Departing vehicle retained while searching backward across a walk.
    pub(crate) transfer_to_connection: u32,
}

/// The step that carries a state onward to the target. Chains are stored in
/// target-ward order, so leg reconstruction walks them chronologically.
#[derive(Debug, Clone)]
pub(crate) enum BackwardStep {
    /// The traveller waits at this stop and boards `next`.
    Board { next: BackwardStateKey },
    Ride {
        connection: TransitConnection,
        next: BackwardStateKey,
    },
    Transfer {
        next: BackwardStateKey,
        travel_time_s: u32,
        network_transfer: Option<u32>,
    },
    Egress {
        time_s: u32,
        mode: AccessMode,
        network_path: Option<TransitStreetPath>,
    },
}

/// Priority queue entry ordered so the latest clock time is settled first.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) struct BackwardQueueEntry {
    pub(crate) time_s: u32,
    pub(crate) state: BackwardStateKey,
}

impl Ord for BackwardQueueEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.time_s
            .cmp(&other.time_s)
            .then_with(|| other.state.cmp(&self.state))
    }
}

impl PartialOrd for BackwardQueueEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

pub(crate) fn relax_backward_state<S: BuildHasher>(
    heap: &mut BinaryHeap<BackwardQueueEntry>,
    best: &mut HashMap<BackwardStateKey, u32, S>,
    next: &mut HashMap<BackwardStateKey, BackwardStep, S>,
    state: BackwardStateKey,
    time_s: u32,
    step: BackwardStep,
) {
    if best.get(&state).is_none_or(|known| time_s > *known) {
        best.insert(state, time_s);
        next.insert(state, step);
        heap.push(BackwardQueueEntry { time_s, state });
    }
}

/// Connections ending at `stop_index` no later than `limit_s`, latest first.
pub(crate) fn arrivals_at_or_before<'a>(
    index: &'a BackwardIndex,
    bundle: &'a TransitBundle,
    stop_index: u32,
    limit_s: u32,
) -> impl Iterator<Item = (u32, &'a TransitConnection)> {
    let arrivals = index
        .timetable
        .arrivals_by_stop
        .get(stop_index as usize)
        .unwrap_or_default();
    let end =
        arrivals.partition_point(|index| bundle.connections[*index as usize].arrival_s <= limit_s);
    arrivals[..end]
        .iter()
        .rev()
        .map(move |index| (*index, &bundle.connections[*index as usize]))
}

/// The adjacent connection on the vehicle, independent of repeated stop IDs.
pub(crate) fn previous_run_connection<'a>(
    index: &BackwardIndex,
    bundle: &'a TransitBundle,
    connection_index: u32,
) -> Option<(u32, &'a TransitConnection)> {
    let previous = *index
        .timetable
        .previous_connection
        .get(connection_index as usize)?;
    bundle
        .connections
        .get(previous as usize)
        .map(|connection| (previous, connection))
}

pub(crate) struct ReverseTransferWalk {
    pub(crate) from_stop_index: u32,
    pub(crate) travel_time_s: u32,
    pub(crate) network_transfer: Option<u32>,
}

/// Transfer walks that end at `stop_index`, nearest first.
pub(crate) fn reverse_transfer_walks<'a>(
    index: &'a BackwardIndex,
    transfer_candidates: &'a Csr<StopCandidate>,
    stop_index: u32,
    max_transfer_distance_m: f64,
    walk_speed_kph: f64,
) -> impl Iterator<Item = ReverseTransferWalk> + 'a {
    index
        .reverse_transfers
        .get(stop_index as usize)
        .unwrap_or_default()
        .iter()
        .take_while(move |transfer| transfer.distance_m <= max_transfer_distance_m)
        .map(move |transfer| {
            let candidate =
                &transfer_candidates[transfer.from_stop_index as usize][transfer.slot as usize];
            ReverseTransferWalk {
                from_stop_index: transfer.from_stop_index,
                travel_time_s: candidate.walk_s(walk_speed_kph),
                network_transfer: candidate.network_transfer(),
            }
        })
}

/// Completed journey candidate: the foot state where the traveller boards
/// first, plus the access leg that reaches it from the origin.
#[derive(Debug, Clone)]
struct BackwardFinalCandidate {
    departure_s: u32,
    state: BackwardStateKey,
    access_time_s: u32,
    access_mode: AccessMode,
    access_network_path: Option<TransitStreetPath>,
}

pub(crate) fn execute_transit_route_arrive_by(
    runtime: &TransitRuntime<'_>,
    request: &TransitRouteRequest,
) -> Result<TransitRouteResult> {
    let bundle = runtime.bundle;
    let access_modes = request.modes.validated_access_modes()?;
    let egress_modes = request.modes.validated_egress_modes()?;

    let deadline_s = runtime.request_time_seconds(&request.time.datetime)?;
    let search_start_s = deadline_s.saturating_sub(request.time.search_window_s);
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
        return Ok(TransitRouteResult {
            route_id: request.route_id.clone(),
            time_context: bundle.time_context(),
            outcome: TransitOutcome::Unreachable,
            summary: TransitRouteSummary::default(),
            legs: Vec::new(),
            stops: Vec::new(),
            stop_segments: Vec::new(),
            diagnostics: vec![format!(
                "no stop found within access/egress limits (access candidates {}, egress candidates {})",
                access.len(),
                egress.len()
            )],
            alternatives: Vec::new(),
        });
    }

    // Bounded scans, the mirror of the depart-after ones: a reverse timetable
    // pass names a departure time, a forward pass marks the states a rider
    // leaving no earlier can be in, and the scan drops the rest. A scan
    // stands only when it leaves by its bound; otherwise the bound moves
    // earlier and the scan repeats.
    let collect_alternatives = request.alternatives.max_routes > 1;
    if let Some(bounds) = runtime.search_bounds.as_ref()
        && !transit_leg_minimums_enabled(&request.modes)
        && (!collect_alternatives || request.alternatives.max_time_ratio >= 1.0)
        && let Some(reachable) = reachability(
            bundle,
            bounds.shape,
            &runtime.allowed_routes,
            &bounds.walks,
            &egress,
            &request.modes,
            search_start_s.saturating_sub(bounds.shape.max_ride_s),
            deadline_s,
            search_start_s,
            deadline_s,
        )
    {
        let estimate = access
            .iter()
            .filter_map(|candidate| {
                reachable
                    .latest_on_foot(candidate.stop_index)?
                    .checked_sub(candidate.time_s)
            })
            .max();
        let Some(mut bound_s) = estimate else {
            return Ok(unreachable_arrive_by_route(
                bundle,
                request,
                unreachable_transit_route_diagnostic(request, false),
            ));
        };
        let mut widen_s = 10 * 60;
        loop {
            let limit_s = if collect_alternatives {
                transit_alternative_departure_limit(deadline_s, bound_s, request).min(bound_s)
            } else {
                bound_s
            };
            let Some(reach) = forward_reach(
                bundle,
                bounds.shape,
                &runtime.allowed_routes,
                runtime.all_transfer_candidates(),
                &access,
                &request.modes,
                limit_s,
                search_start_s,
                deadline_s,
            ) else {
                break;
            };
            let search = backward_search(
                runtime,
                request,
                deadline_s,
                search_start_s,
                &access,
                &egress,
                Some(&reach),
            )?;
            match search.best_final.as_ref().map(|found| found.departure_s) {
                Some(found_s) if found_s >= bound_s => {
                    return finish_backward_search(runtime, request, deadline_s, search);
                }
                Some(found_s) => bound_s = found_s,
                None if bound_s == 0 => {
                    return finish_backward_search(runtime, request, deadline_s, search);
                }
                None => {
                    bound_s = if widen_s > 3 * 60 * 60 {
                        0
                    } else {
                        bound_s.saturating_sub(widen_s)
                    };
                    widen_s *= 3;
                }
            }
        }
    }
    let search = backward_search(
        runtime,
        request,
        deadline_s,
        search_start_s,
        &access,
        &egress,
        None,
    )?;
    finish_backward_search(runtime, request, deadline_s, search)
}

fn unreachable_arrive_by_route(
    bundle: &TransitBundle,
    request: &TransitRouteRequest,
    diagnostic: String,
) -> TransitRouteResult {
    TransitRouteResult {
        route_id: request.route_id.clone(),
        time_context: bundle.time_context(),
        outcome: TransitOutcome::Unreachable,
        summary: TransitRouteSummary::default(),
        legs: Vec::new(),
        stops: Vec::new(),
        stop_segments: Vec::new(),
        diagnostics: vec![diagnostic],
        alternatives: Vec::new(),
    }
}

/// What one latest-departure scan settled.
struct BackwardSearch {
    next: StateMap<BackwardStateKey, BackwardStep>,
    best_final: Option<BackwardFinalCandidate>,
    final_candidates: Vec<BackwardFinalCandidate>,
}

/// Latest-departure scan. With `reach`, states no rider leaving by its
/// departure floor can be in are never queued; every state on a journey that
/// leaves at or after the floor is kept, in the order an unbounded scan
/// settles them, so the bounded scan picks the same journey.
fn backward_search(
    runtime: &TransitRuntime<'_>,
    request: &TransitRouteRequest,
    deadline_s: u32,
    search_start_s: u32,
    access: &[StreetCandidate],
    egress: &[StreetCandidate],
    reach: Option<&ForwardReach>,
) -> Result<BackwardSearch> {
    let bundle = runtime.bundle;
    let alighted_by = |stop_index: u32, time_s: u32| {
        reach.is_none_or(|reach| reach.alighted_by(stop_index, time_s))
    };
    let connection_useful =
        |connection_index: u32| reach.is_none_or(|reach| reach.connection_useful(connection_index));
    let owned_index;
    let index = match runtime.backward_index {
        Some(index) => index,
        None => {
            owned_index = BackwardIndex::build(
                bundle,
                runtime.departures_by_stop,
                runtime.all_transfer_candidates(),
            );
            &owned_index
        }
    };

    let mut heap = BinaryHeap::new();
    let mut best = StateMap::<BackwardStateKey, u32>::default();
    let mut next = StateMap::<BackwardStateKey, BackwardStep>::default();
    for candidate in egress {
        let Some(time_s) = deadline_s.checked_sub(candidate.time_s) else {
            continue;
        };
        if !alighted_by(candidate.stop_index, time_s) {
            continue;
        }
        relax_backward_state(
            &mut heap,
            &mut best,
            &mut next,
            BackwardStateKey {
                stop_index: candidate.stop_index,
                boardings: 0,
                stance: BackwardStance::Alighted,
                transfer_to_connection: u32::MAX,
            },
            time_s,
            BackwardStep::Egress {
                time_s: candidate.time_s,
                mode: candidate.mode,
                network_path: candidate.network_path.clone(),
            },
        );
    }

    let access_by_stop = access
        .iter()
        .map(|candidate| (candidate.stop_index, candidate))
        .collect::<HashMap<_, _>>();
    let mut best_final: Option<BackwardFinalCandidate> = None;
    let mut final_candidates = Vec::<BackwardFinalCandidate>::new();
    let collect_alternatives = request.alternatives.max_routes > 1;
    let collect_final_candidates =
        collect_alternatives || transit_leg_minimums_enabled(&request.modes);

    while let Some(entry) = heap.pop() {
        if best
            .get(&entry.state)
            .is_some_and(|known| *known > entry.time_s)
        {
            continue;
        }
        if !transit_leg_minimums_enabled(&request.modes) && !collect_alternatives {
            if let Some(found) = best_final.as_ref()
                && entry.time_s <= found.departure_s
            {
                continue;
            }
        } else if !transit_leg_minimums_enabled(&request.modes)
            && let Some(found) = best_final.as_ref()
        {
            let min_departure_s =
                transit_alternative_departure_limit(deadline_s, found.departure_s, request);
            if entry.time_s < min_departure_s {
                continue;
            }
        }
        if entry.time_s.saturating_add(BACKWARD_WINDOW_TAIL_S) < search_start_s {
            continue;
        }

        match entry.state.stance {
            BackwardStance::OnFoot => {
                for walk in reverse_transfer_walks(
                    index,
                    runtime.all_transfer_candidates(),
                    entry.state.stop_index,
                    request.modes.max_transfer_distance_m,
                    request.modes.walk_speed_kph,
                ) {
                    if walk.from_stop_index == entry.state.stop_index {
                        continue;
                    }
                    let Some(arrival_limit_s) = entry
                        .time_s
                        .checked_sub(walk.travel_time_s)
                        .and_then(|time_s| time_s.checked_sub(request.modes.transfer_slack_s))
                    else {
                        continue;
                    };
                    if !alighted_by(walk.from_stop_index, arrival_limit_s) {
                        continue;
                    }
                    relax_backward_state(
                        &mut heap,
                        &mut best,
                        &mut next,
                        BackwardStateKey {
                            stop_index: walk.from_stop_index,
                            boardings: entry.state.boardings,
                            stance: BackwardStance::Alighted,
                            transfer_to_connection: entry.state.transfer_to_connection,
                        },
                        arrival_limit_s,
                        BackwardStep::Transfer {
                            next: entry.state,
                            travel_time_s: walk.travel_time_s,
                            network_transfer: walk.network_transfer,
                        },
                    );
                }
            }
            BackwardStance::Alighted => {
                let boardings = entry.state.boardings.saturating_add(1);
                if boardings > request.modes.max_transfers.saturating_add(1) {
                    continue;
                }
                for (connection_index, connection) in
                    arrivals_at_or_before(index, bundle, entry.state.stop_index, entry.time_s)
                {
                    // Nothing alights here before the stop's earliest alighting.
                    if connection.arrival_s < search_start_s
                        || !alighted_by(entry.state.stop_index, connection.arrival_s)
                    {
                        break;
                    }
                    if !connection_useful(connection_index) {
                        continue;
                    }
                    if !runtime
                        .backward_transfer_allowed(connection, entry.state.transfer_to_connection)?
                    {
                        continue;
                    }
                    if !connection.drop_off_allowed
                        || !runtime.allowed_routes[connection.route_index as usize]
                    {
                        continue;
                    }
                    relax_backward_state(
                        &mut heap,
                        &mut best,
                        &mut next,
                        BackwardStateKey {
                            stop_index: connection.from_stop_index,
                            boardings,
                            stance: BackwardStance::Aboard(connection_index),
                            transfer_to_connection: u32::MAX,
                        },
                        connection.departure_s,
                        BackwardStep::Ride {
                            connection: *connection,
                            next: entry.state,
                        },
                    );
                }
            }
            BackwardStance::Aboard(connection_index) => {
                let pickup_allowed = matches!(next.get(&entry.state), Some(BackwardStep::Ride { connection, .. }) if connection.pickup_allowed);
                if pickup_allowed
                    && let Some(board_time_s) =
                        entry.time_s.checked_sub(request.modes.board_slack_s)
                {
                    // Preserve each trip's access candidate before the on-foot
                    // label merges later departures at the same stop.
                    if let Some(access) = access_by_stop.get(&entry.state.stop_index)
                        && let Some(departure_s) = board_time_s.checked_sub(access.time_s)
                    {
                        let candidate = BackwardFinalCandidate {
                            departure_s,
                            state: entry.state,
                            access_time_s: access.time_s,
                            access_mode: access.mode,
                            access_network_path: access.network_path.clone(),
                        };
                        if collect_final_candidates {
                            final_candidates.push(candidate.clone());
                        }
                        if best_final
                            .as_ref()
                            .is_none_or(|found| departure_s > found.departure_s)
                        {
                            best_final = Some(candidate);
                        }
                    }

                    for stance in [BackwardStance::OnFoot, BackwardStance::Alighted] {
                        let slack_s = if stance == BackwardStance::Alighted {
                            request.modes.transfer_slack_s
                        } else {
                            0
                        };
                        let Some(ready_time_s) = board_time_s.checked_sub(slack_s) else {
                            continue;
                        };
                        if reach.is_some_and(|reach| {
                            let stop_index = entry.state.stop_index;
                            if stance == BackwardStance::Alighted {
                                !reach.alighted_by(stop_index, ready_time_s)
                            } else {
                                !reach.on_foot_by(stop_index, ready_time_s)
                            }
                        }) {
                            continue;
                        }
                        relax_backward_state(
                            &mut heap,
                            &mut best,
                            &mut next,
                            BackwardStateKey {
                                stop_index: entry.state.stop_index,
                                boardings: entry.state.boardings,
                                stance,
                                transfer_to_connection: runtime
                                    .backward_transfer_context(connection_index),
                            },
                            ready_time_s,
                            BackwardStep::Board { next: entry.state },
                        );
                    }
                }
                if let Some((previous_index, connection)) =
                    previous_run_connection(index, bundle, connection_index)
                    && connection.arrival_s >= search_start_s
                    && connection_useful(previous_index)
                {
                    relax_backward_state(
                        &mut heap,
                        &mut best,
                        &mut next,
                        BackwardStateKey {
                            stop_index: connection.from_stop_index,
                            boardings: entry.state.boardings,
                            stance: BackwardStance::Aboard(previous_index),
                            transfer_to_connection: u32::MAX,
                        },
                        connection.departure_s,
                        BackwardStep::Ride {
                            connection: *connection,
                            next: entry.state,
                        },
                    );
                }
            }
        }
    }

    Ok(BackwardSearch {
        next,
        best_final,
        final_candidates,
    })
}

fn finish_backward_search(
    runtime: &TransitRuntime<'_>,
    request: &TransitRouteRequest,
    deadline_s: u32,
    search: BackwardSearch,
) -> Result<TransitRouteResult> {
    let bundle = runtime.bundle;
    let BackwardSearch {
        next,
        best_final,
        mut final_candidates,
    } = search;
    let found_final_candidate = best_final.is_some();
    let Some((departure_s, arrival_s, mut legs)) = select_arrive_by_final_candidate(
        runtime,
        request,
        &next,
        best_final,
        &mut final_candidates,
    )?
    else {
        return Ok(TransitRouteResult {
            route_id: request.route_id.clone(),
            time_context: bundle.time_context(),
            outcome: TransitOutcome::Unreachable,
            summary: TransitRouteSummary::default(),
            legs: Vec::new(),
            stops: Vec::new(),
            stop_segments: Vec::new(),
            diagnostics: vec![unreachable_transit_route_diagnostic(
                request,
                found_final_candidate,
            )],
            alternatives: Vec::new(),
        });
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
    let alternatives = build_arrive_by_alternatives(
        runtime,
        request,
        &next,
        deadline_s,
        departure_s,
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

/// Earliest departure an alternative may use, mirroring the depart-after
/// arrival ceiling around the requested deadline.
fn transit_alternative_departure_limit(
    deadline_s: u32,
    best_departure_s: u32,
    request: &TransitRouteRequest,
) -> u32 {
    let best_duration = deadline_s.saturating_sub(best_departure_s).max(1);
    let ratio_limit = deadline_s
        .saturating_sub((best_duration as f64 * request.alternatives.max_time_ratio) as u32);
    let extra_limit = request
        .alternatives
        .max_extra_time_s
        .map(|extra| best_departure_s.saturating_sub(extra))
        .unwrap_or(0);
    ratio_limit.max(extra_limit)
}

fn select_arrive_by_final_candidate(
    runtime: &TransitRuntime<'_>,
    request: &TransitRouteRequest,
    next: &StateMap<BackwardStateKey, BackwardStep>,
    best_final: Option<BackwardFinalCandidate>,
    final_candidates: &mut [BackwardFinalCandidate],
) -> Result<Option<(u32, u32, Vec<TransitLeg>)>> {
    let bundle = runtime.bundle;
    if !transit_leg_minimums_enabled(&request.modes) {
        let Some(candidate) = best_final else {
            return Ok(None);
        };
        let (arrival_s, legs) = reconstruct_arrive_by_legs(
            runtime,
            request,
            next,
            candidate.state,
            candidate.departure_s,
            candidate.access_time_s,
            candidate.access_mode,
            candidate.access_network_path,
        )?;
        return Ok(Some((candidate.departure_s, arrival_s, legs)));
    }

    sort_arrive_by_candidates(final_candidates);
    for candidate in final_candidates.iter() {
        let (arrival_s, legs) = reconstruct_arrive_by_legs(
            runtime,
            request,
            next,
            candidate.state,
            candidate.departure_s,
            candidate.access_time_s,
            candidate.access_mode,
            candidate.access_network_path.clone(),
        )?;
        let mut coalesced = legs.clone();
        coalesce_transit_legs(&mut coalesced);
        if transit_legs_satisfy_minimums(bundle, &coalesced, &request.modes) {
            return Ok(Some((candidate.departure_s, arrival_s, legs)));
        }
    }

    Ok(None)
}

fn sort_arrive_by_candidates(candidates: &mut [BackwardFinalCandidate]) {
    candidates.sort_by_key(|candidate| {
        (
            std::cmp::Reverse(candidate.departure_s),
            candidate.state.boardings,
        )
    });
}

fn build_arrive_by_alternatives(
    runtime: &TransitRuntime<'_>,
    request: &TransitRouteRequest,
    next: &StateMap<BackwardStateKey, BackwardStep>,
    deadline_s: u32,
    best_departure_s: u32,
    best_legs: &[TransitLeg],
    mut final_candidates: Vec<BackwardFinalCandidate>,
) -> Result<Vec<TransitRouteAlternative>> {
    let bundle = runtime.bundle;
    if request.alternatives.max_routes <= 1 {
        return Ok(Vec::new());
    }
    sort_arrive_by_candidates(&mut final_candidates);
    let mut alternatives = Vec::new();
    let mut signatures = HashSet::new();
    signatures.insert(transit_leg_signature(best_legs));
    let departure_limit =
        transit_alternative_departure_limit(deadline_s, best_departure_s, request);

    for candidate in final_candidates {
        if alternatives.len() + 1 >= request.alternatives.max_routes {
            break;
        }
        if candidate.departure_s < departure_limit {
            continue;
        }
        let (arrival_s, mut legs) = reconstruct_arrive_by_legs(
            runtime,
            request,
            next,
            candidate.state,
            candidate.departure_s,
            candidate.access_time_s,
            candidate.access_mode,
            candidate.access_network_path,
        )?;
        coalesce_transit_legs(&mut legs);
        if !transit_legs_satisfy_minimums(bundle, &legs, &request.modes) {
            continue;
        }
        let signature = transit_leg_signature(&legs);
        if !signatures.insert(signature) {
            continue;
        }
        let summary = summarize_legs(candidate.departure_s, arrival_s, &legs);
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
