//! Lower and upper bounds that narrow the scheduled searches.
//!
//! Each bound is one pass over the connections in timetable order (a
//! connection scan) that ignores the transfer limit and `transfers.txt`
//! rules, so it never rules out a journey the full search would accept.
//!
//! [`earliest_arrival_estimate`] names an arrival time a depart-after journey
//! very likely achieves; [`reachability`] then marks the states that can
//! still arrive by a deadline, and the search drops the rest.
//! [`forward_reach`] is the mirror for arrive-by: the states a rider leaving
//! no earlier than a given time can be in. The searches move the deadline
//! and repeat when an estimate proves wrong, so results never depend on it.

use crate::legs::seconds_for_distance;
use crate::model::{TransitBundle, TransitModeOptions};
use crate::runtime::{StopCandidate, StreetCandidate};

/// Timetable facts the passes need, computed once per feed.
pub(crate) struct TimetableShape {
    /// True when `bundle.connections` is ordered by departure time.
    pub(crate) connections_sorted: bool,
    pub(crate) run_count: usize,
    /// Longest single connection, to turn an arrival floor into a departure
    /// floor.
    pub(crate) max_ride_s: u32,
}

impl TimetableShape {
    pub(crate) fn build(bundle: &TransitBundle) -> Self {
        Self {
            connections_sorted: bundle
                .connections
                .windows(2)
                .all(|pair| pair[0].departure_s <= pair[1].departure_s),
            run_count: bundle
                .connections
                .iter()
                .map(|connection| connection.run_index as usize + 1)
                .max()
                .unwrap_or_default(),
            max_ride_s: bundle
                .connections
                .iter()
                .map(|connection| connection.arrival_s.saturating_sub(connection.departure_s))
                .max()
                .unwrap_or_default(),
        }
    }
}

/// Transfer walks that end at a stop, for searching towards the origin.
pub(crate) enum ReverseWalks<'a> {
    /// Straight-line transfers are symmetric: the forward lists serve.
    Symmetric(&'a [Vec<StopCandidate>]),
    /// Directed tables: `(from_stop, slot)` into the forward lists.
    Directed {
        forward: &'a [Vec<StopCandidate>],
        reverse: &'a [Vec<(u32, u32)>],
    },
}

impl ReverseWalks<'_> {
    fn for_each(
        &self,
        stop_index: u32,
        modes: &TransitModeOptions,
        mut visit: impl FnMut(u32, u32),
    ) {
        let walk_s = |candidate: &StopCandidate| {
            candidate
                .transfer_time_s
                .unwrap_or_else(|| seconds_for_distance(candidate.distance_m, modes.walk_speed_kph))
        };
        match self {
            Self::Symmetric(forward) => {
                for candidate in forward[stop_index as usize]
                    .iter()
                    .take_while(|candidate| candidate.distance_m <= modes.max_transfer_distance_m)
                {
                    if candidate.stop_index != stop_index {
                        visit(candidate.stop_index, walk_s(candidate));
                    }
                }
            }
            Self::Directed { forward, reverse } => {
                for &(from_stop, slot) in &reverse[stop_index as usize] {
                    let candidate = &forward[from_stop as usize][slot as usize];
                    if candidate.distance_m <= modes.max_transfer_distance_m {
                        visit(from_stop, walk_s(candidate));
                    }
                }
            }
        }
    }
}

/// `(from_stop, slot)` lists of the transfers that end at each stop.
pub(crate) fn reverse_transfer_slots(forward: &[Vec<StopCandidate>]) -> Vec<Vec<(u32, u32)>> {
    let mut reverse = vec![Vec::new(); forward.len()];
    for (from_stop, candidates) in forward.iter().enumerate() {
        for (slot, candidate) in candidates.iter().enumerate() {
            if candidate.stop_index as usize != from_stop
                && let Some(incoming) = reverse.get_mut(candidate.stop_index as usize)
            {
                incoming.push((from_stop as u32, slot as u32));
            }
        }
    }
    reverse
}

/// What the timetable pass learned about a depart-after request.
pub(crate) enum ArrivalEstimate {
    /// No journey exists, whatever the transfer limit and transfer rules.
    Unreachable,
    /// The pass found a journey arriving at this time. It ignores the transfer
    /// limit and `transfers.txt` rules, so the search may fail to match it.
    Arrival(u32),
    /// The pass cannot say (unordered timetable or zero boarding slack).
    Unknown,
}

/// One pass over the connections in departure order (a connection scan):
/// boards when the stop was reached a boarding slack earlier, and on every
/// permitted alighting updates the stop, its transfer walks and the egress.
#[allow(clippy::too_many_arguments)]
pub(crate) fn earliest_arrival_estimate(
    bundle: &TransitBundle,
    shape: &TimetableShape,
    allowed_routes: &[bool],
    transfers: &[Vec<StopCandidate>],
    access: &[StreetCandidate],
    egress: &[StreetCandidate],
    modes: &TransitModeOptions,
    departure_s: u32,
    search_end_s: u32,
) -> ArrivalEstimate {
    // With zero boarding slack a zero-length ride can feed a connection that
    // sorts before it, which one pass in departure order would miss.
    if !shape.connections_sorted || modes.board_slack_s == 0 {
        return ArrivalEstimate::Unknown;
    }
    let mut ready = vec![u32::MAX; bundle.stops.len()];
    for candidate in access {
        let slot = &mut ready[candidate.stop_index as usize];
        *slot = (*slot).min(departure_s.saturating_add(candidate.time_s));
    }
    let mut egress_s = vec![u32::MAX; bundle.stops.len()];
    for candidate in egress {
        egress_s[candidate.stop_index as usize] = candidate.time_s;
    }
    // Earliest alighting per stop. Kept apart from `ready`: a stop reached
    // on foot first must still spread the walks of a later alighting.
    let mut alighted = vec![u32::MAX; bundle.stops.len()];
    let mut aboard = vec![false; shape.run_count];
    let mut best = u32::MAX;
    let start = bundle
        .connections
        .partition_point(|connection| connection.departure_s < departure_s);
    for connection in &bundle.connections[start..] {
        if connection.departure_s > search_end_s || connection.departure_s >= best {
            break;
        }
        if !allowed_routes[connection.route_index as usize] {
            continue;
        }
        let run = connection.run_index as usize;
        if !aboard[run] {
            let ready_s = ready[connection.from_stop_index as usize];
            if !connection.pickup_allowed
                || ready_s == u32::MAX
                || ready_s.saturating_add(modes.board_slack_s) > connection.departure_s
            {
                continue;
            }
            aboard[run] = true;
        }
        if !connection.drop_off_allowed {
            continue;
        }
        let stop = connection.to_stop_index as usize;
        if egress_s[stop] != u32::MAX {
            best = best.min(connection.arrival_s.saturating_add(egress_s[stop]));
        }
        let alighted_s = connection.arrival_s.saturating_add(modes.transfer_slack_s);
        if alighted_s < alighted[stop] {
            alighted[stop] = alighted_s;
            ready[stop] = ready[stop].min(alighted_s);
            for transfer in transfers[stop]
                .iter()
                .take_while(|transfer| transfer.distance_m <= modes.max_transfer_distance_m)
            {
                let walk_s = transfer.transfer_time_s.unwrap_or_else(|| {
                    seconds_for_distance(transfer.distance_m, modes.walk_speed_kph)
                });
                let slot = &mut ready[transfer.stop_index as usize];
                *slot = (*slot).min(alighted_s.saturating_add(walk_s));
            }
        }
    }
    if best == u32::MAX {
        ArrivalEstimate::Unreachable
    } else {
        ArrivalEstimate::Arrival(best)
    }
}

#[inline]
fn bit_set(bits: &[u64], first_connection: usize, connection_index: u32) -> bool {
    let Some(bit) = (connection_index as usize).checked_sub(first_connection) else {
        return false;
    };
    bits.get(bit / 64)
        .is_some_and(|word| word & (1 << (bit % 64)) != 0)
}

/// Which timetable states can still reach the destination by a deadline,
/// ignoring the transfer limit and `transfers.txt` rules (so the set errs on
/// the side of keeping states). Built by one pass over the connections in
/// decreasing departure order.
pub(crate) struct Reachability {
    /// First connection index the pass covers; `useful` bits start there.
    first_connection: usize,
    /// Connections worth being aboard: the rider can alight and finish, or
    /// stay aboard to one that qualifies.
    useful: Vec<u64>,
    /// Per stop, the latest time a rider on foot there can still board
    /// something useful, plus one; zero when there is none.
    latest_on_foot: Vec<u32>,
    /// Per stop, the latest departure of a useful connection, plus one.
    latest_departure: Vec<u32>,
    /// Per stop, the latest alighting that still makes the deadline, plus one.
    latest_alight: Vec<u32>,
}

impl Reachability {
    #[inline]
    pub(crate) fn connection_useful(&self, connection_index: u32) -> bool {
        bit_set(&self.useful, self.first_connection, connection_index)
    }

    /// Latest time a rider can stand at `stop_index` and still board
    /// something useful.
    pub(crate) fn latest_on_foot(&self, stop_index: u32) -> Option<u32> {
        self.latest_on_foot[stop_index as usize].checked_sub(1)
    }

    /// Whether a rider who reaches `stop_index` on foot at `time_s` can still
    /// make the deadline.
    #[inline]
    pub(crate) fn on_foot_in_time(&self, stop_index: u32, time_s: u32) -> bool {
        time_s < self.latest_on_foot[stop_index as usize]
    }

    /// Whether a rider who alights at `stop_index` at `time_s` can still make
    /// the deadline.
    #[inline]
    pub(crate) fn alight_in_time(&self, stop_index: u32, time_s: u32) -> bool {
        time_s < self.latest_alight[stop_index as usize]
    }

    /// Whether a connection leaving `stop_index` at `departure_s` can be
    /// useful; later ones cannot either.
    #[inline]
    pub(crate) fn departure_in_time(&self, stop_index: u32, departure_s: u32) -> bool {
        departure_s < self.latest_departure[stop_index as usize]
    }
}

/// Reverse connection scan for journeys that leave at or after `departure_s`,
/// board no later than `search_end_s`, ride no connection that arrives before
/// `min_arrival_s` and arrive by `deadline_s`. `None` when the timetable order
/// or a zero boarding slack rules the single pass out.
#[allow(clippy::too_many_arguments)]
pub(crate) fn reachability(
    bundle: &TransitBundle,
    shape: &TimetableShape,
    allowed_routes: &[bool],
    walks: &ReverseWalks<'_>,
    egress: &[StreetCandidate],
    modes: &TransitModeOptions,
    departure_s: u32,
    search_end_s: u32,
    min_arrival_s: u32,
    deadline_s: u32,
) -> Option<Reachability> {
    if !shape.connections_sorted || modes.board_slack_s == 0 {
        return None;
    }
    let stop_count = bundle.stops.len();
    // Latest alighting time per stop that still makes the deadline, plus one.
    let mut latest_alight = vec![0_u32; stop_count];
    for candidate in egress {
        if let Some(latest_s) = deadline_s.checked_sub(candidate.time_s) {
            let slot = &mut latest_alight[candidate.stop_index as usize];
            *slot = (*slot).max(latest_s.saturating_add(1));
        }
    }
    let last_departure_s = search_end_s.min(deadline_s);
    let first_connection = bundle
        .connections
        .partition_point(|connection| connection.departure_s < departure_s);
    let end_connection = bundle
        .connections
        .partition_point(|connection| connection.departure_s <= last_departure_s)
        .max(first_connection);
    let mut useful = vec![0_u64; (end_connection - first_connection).div_ceil(64)];
    let mut latest_on_foot = vec![0_u32; stop_count];
    let mut latest_departure = vec![0_u32; stop_count];
    let mut run_useful = vec![false; shape.run_count];
    for index in (first_connection..end_connection).rev() {
        let connection = &bundle.connections[index];
        if !allowed_routes[connection.route_index as usize] || connection.arrival_s < min_arrival_s
        {
            continue;
        }
        let run = connection.run_index as usize;
        if !run_useful[run] {
            if !connection.drop_off_allowed
                || connection.arrival_s >= latest_alight[connection.to_stop_index as usize]
            {
                continue;
            }
            run_useful[run] = true;
        }
        let bit = index - first_connection;
        useful[bit / 64] |= 1 << (bit % 64);
        let from = connection.from_stop_index as usize;
        // Departures only decrease from here on, so the first value stands.
        if latest_departure[from] == 0 {
            latest_departure[from] = connection.departure_s.saturating_add(1);
        }
        if connection.pickup_allowed
            && latest_on_foot[from] == 0
            && let Some(on_foot_s) = connection.departure_s.checked_sub(modes.board_slack_s)
        {
            latest_on_foot[from] = on_foot_s.saturating_add(1);
            let Some(alight_s) = on_foot_s.checked_sub(modes.transfer_slack_s) else {
                continue;
            };
            latest_alight[from] = latest_alight[from].max(alight_s.saturating_add(1));
            walks.for_each(connection.from_stop_index, modes, |from_stop, walk_s| {
                if let Some(alight_s) = alight_s.checked_sub(walk_s) {
                    let slot = &mut latest_alight[from_stop as usize];
                    *slot = (*slot).max(alight_s.saturating_add(1));
                }
            });
        }
    }
    Some(Reachability {
        first_connection,
        useful,
        latest_on_foot,
        latest_departure,
        latest_alight,
    })
}

/// Which timetable states a rider who leaves the origin no earlier than a
/// given time can be in, ignoring the transfer limit and `transfers.txt`
/// rules. Built by one pass over the connections in departure order.
pub(crate) struct ForwardReach {
    first_connection: usize,
    /// Connections the rider can be aboard.
    useful: Vec<u64>,
    /// Per stop, the earliest time the rider can stand there ready to board.
    earliest_on_foot: Vec<u32>,
    /// Per stop, the earliest alighting.
    earliest_alight: Vec<u32>,
}

impl ForwardReach {
    #[inline]
    pub(crate) fn connection_useful(&self, connection_index: u32) -> bool {
        bit_set(&self.useful, self.first_connection, connection_index)
    }

    #[inline]
    pub(crate) fn on_foot_by(&self, stop_index: u32, time_s: u32) -> bool {
        self.earliest_on_foot[stop_index as usize] <= time_s
    }

    #[inline]
    pub(crate) fn alighted_by(&self, stop_index: u32, time_s: u32) -> bool {
        self.earliest_alight[stop_index as usize] <= time_s
    }
}

/// Forward connection scan for journeys that leave the origin at or after
/// `earliest_departure_s` and ride no connection that arrives before
/// `min_arrival_s` or departs after `deadline_s`. `None` when the timetable order or a zero boarding slack
/// rules the single pass out.
#[allow(clippy::too_many_arguments)]
pub(crate) fn forward_reach(
    bundle: &TransitBundle,
    shape: &TimetableShape,
    allowed_routes: &[bool],
    transfers: &[Vec<StopCandidate>],
    access: &[StreetCandidate],
    modes: &TransitModeOptions,
    earliest_departure_s: u32,
    min_arrival_s: u32,
    deadline_s: u32,
) -> Option<ForwardReach> {
    if !shape.connections_sorted || modes.board_slack_s == 0 {
        return None;
    }
    let stop_count = bundle.stops.len();
    let mut earliest_on_foot = vec![u32::MAX; stop_count];
    for candidate in access {
        let slot = &mut earliest_on_foot[candidate.stop_index as usize];
        *slot = (*slot).min(earliest_departure_s.saturating_add(candidate.time_s));
    }
    let mut earliest_alight = vec![u32::MAX; stop_count];
    let first_connection = bundle
        .connections
        .partition_point(|connection| connection.departure_s < earliest_departure_s);
    let end_connection = bundle
        .connections
        .partition_point(|connection| connection.departure_s <= deadline_s)
        .max(first_connection);
    let mut useful = vec![0_u64; (end_connection - first_connection).div_ceil(64)];
    let mut aboard = vec![false; shape.run_count];
    for (bit, connection) in bundle.connections[first_connection..end_connection]
        .iter()
        .enumerate()
    {
        if !allowed_routes[connection.route_index as usize] || connection.arrival_s < min_arrival_s
        {
            continue;
        }
        let run = connection.run_index as usize;
        if !aboard[run] {
            let on_foot_s = earliest_on_foot[connection.from_stop_index as usize];
            if !connection.pickup_allowed
                || on_foot_s == u32::MAX
                || on_foot_s.saturating_add(modes.board_slack_s) > connection.departure_s
            {
                continue;
            }
            aboard[run] = true;
        }
        useful[bit / 64] |= 1 << (bit % 64);
        if !connection.drop_off_allowed {
            continue;
        }
        let stop = connection.to_stop_index as usize;
        if connection.arrival_s < earliest_alight[stop] {
            earliest_alight[stop] = connection.arrival_s;
            let ready_s = connection.arrival_s.saturating_add(modes.transfer_slack_s);
            earliest_on_foot[stop] = earliest_on_foot[stop].min(ready_s);
            for transfer in transfers[stop]
                .iter()
                .take_while(|transfer| transfer.distance_m <= modes.max_transfer_distance_m)
            {
                let walk_s = transfer.transfer_time_s.unwrap_or_else(|| {
                    seconds_for_distance(transfer.distance_m, modes.walk_speed_kph)
                });
                let slot = &mut earliest_on_foot[transfer.stop_index as usize];
                *slot = (*slot).min(ready_s.saturating_add(walk_s));
            }
        }
    }
    Some(ForwardReach {
        first_connection,
        useful,
        earliest_on_foot,
        earliest_alight,
    })
}
