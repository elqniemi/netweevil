//! The bounding passes of `netweevil_transit` over several timetables.
//!
//! Each feed and each overlay has its connections in departure order. A pass
//! takes them in slices of time no longer than the boarding slack: nobody can
//! alight from one connection and board another one of the same slice, so the
//! order of the timetables inside a slice has no effect. The connections of
//! one run are all in one timetable.

use netweevil_transit::internals::{
    ArrivalEstimate, ReachableStates, ReachedStates, SearchNetwork, StreetCandidate,
};
use netweevil_transit::{TransitConnection, TransitModeOptions};

use crate::network::{NetworkConnection, NetworkRuntime, TransitNetwork};
use crate::overlay::RunSet;

/// One array of connections in departure order.
struct Stream<'a> {
    feed: usize,
    rows: &'a [TransitConnection],
    /// Number of the first row in the feed.
    first: u32,
    hidden: Option<&'a RunSet>,
    shift_s: u32,
}

impl<'a> Stream<'a> {
    /// Two for each feed: its base, then its overlay.
    fn all(network: &'a TransitNetwork) -> Vec<Self> {
        (0..network.feed_count())
            .flat_map(|feed| {
                let layer = &network.layers[feed];
                let base = &network.bundle(feed).connections[..];
                let added = layer
                    .overlay
                    .as_deref()
                    .map_or(&[][..], |overlay| &overlay.connections);
                let shift_s = network.shift_s(feed);
                [
                    Self {
                        feed,
                        rows: base,
                        first: 0,
                        hidden: layer.hidden(),
                        shift_s,
                    },
                    Self {
                        feed,
                        rows: added,
                        first: base.len() as u32,
                        hidden: None,
                        shift_s,
                    },
                ]
            })
            .collect()
    }

    fn departure_s(&self, position: usize) -> Option<u32> {
        Some(
            self.rows
                .get(position)?
                .departure_s
                .saturating_add(self.shift_s),
        )
    }

    /// First position that leaves at or after `time_s`.
    fn position_at(&self, time_s: u32) -> usize {
        self.rows
            .partition_point(|row| row.departure_s.saturating_add(self.shift_s) < time_s)
    }

    /// The connection at a position, unless its run is hidden or its route
    /// not allowed.
    #[inline]
    fn get(&self, runtime: &NetworkRuntime<'_>, position: usize) -> Option<NetworkConnection> {
        let row = &self.rows[position];
        if self
            .hidden
            .is_some_and(|hidden| hidden.contains(row.run_index))
        {
            return None;
        }
        let connection = if self.first == 0 {
            runtime.network.start(self.feed).adopt(row)
        } else {
            runtime.network.adopt(self.feed, row)
        };
        runtime
            .route_allowed(connection.route_index)
            .then_some(connection)
    }
}

/// The connections of each stream that a pass marked.
struct Marks<'a> {
    network: &'a TransitNetwork,
    /// Per stream: number of its first covered row in the feed, and the bits.
    streams: Vec<(u32, Vec<u64>)>,
}

impl<'a> Marks<'a> {
    fn new(network: &'a TransitNetwork, streams: &[Stream<'a>], ranges: &[(usize, usize)]) -> Self {
        Self {
            network,
            streams: streams
                .iter()
                .zip(ranges)
                .map(|(stream, (start, end))| {
                    (
                        stream.first + *start as u32,
                        vec![0; (end - start).div_ceil(64)],
                    )
                })
                .collect(),
        }
    }

    #[inline]
    fn set(&mut self, stream: usize, bit: usize) {
        self.streams[stream].1[bit / 64] |= 1 << (bit % 64);
    }

    #[inline]
    fn contains(&self, connection_index: u32) -> bool {
        if connection_index == u32::MAX {
            return false;
        }
        let (feed, local) = self.network.local_connection(connection_index);
        let added = local >= self.network.base_connection_count(feed);
        let (first, bits) = &self.streams[feed * 2 + usize::from(added)];
        let Some(bit) = local.checked_sub(*first) else {
            return false;
        };
        bits.get(bit as usize / 64)
            .is_some_and(|word| word & (1 << (bit % 64)) != 0)
    }
}

/// Visits the rows of `ranges` in slices of rising departure times.
/// `visit(stream, position)` returns false to leave the rest of the stream.
fn in_order(
    streams: &[Stream<'_>],
    ranges: &[(usize, usize)],
    slack_s: u32,
    mut visit: impl FnMut(usize, usize) -> bool,
) {
    let mut open = (0..streams.len())
        .filter(|stream| ranges[*stream].0 < ranges[*stream].1)
        .map(|stream| (stream, ranges[stream].0, ranges[stream].1))
        .collect::<Vec<_>>();
    while let Some(start_s) = open
        .iter()
        .filter_map(|(stream, position, _)| streams[*stream].departure_s(*position))
        .min()
    {
        // The last open stream needs no slices.
        let end_s = if open.len() == 1 {
            u32::MAX
        } else {
            start_s.saturating_add(slack_s)
        };
        open.retain_mut(|(stream, position, end)| {
            while *position < *end
                && (end_s == u32::MAX
                    || streams[*stream]
                        .departure_s(*position)
                        .is_some_and(|departure_s| departure_s < end_s))
            {
                if !visit(*stream, *position) {
                    return false;
                }
                *position += 1;
            }
            *position < *end
        });
    }
}

/// The same from the latest departure back.
fn in_reverse(
    streams: &[Stream<'_>],
    ranges: &[(usize, usize)],
    slack_s: u32,
    mut visit: impl FnMut(usize, usize),
) {
    let mut open = (0..streams.len())
        .filter(|stream| ranges[*stream].0 < ranges[*stream].1)
        .map(|stream| (stream, ranges[stream].0, ranges[stream].1))
        .collect::<Vec<_>>();
    while let Some(last_s) = open
        .iter()
        .filter_map(|(stream, _, end)| streams[*stream].departure_s(*end - 1))
        .max()
    {
        let alone = open.len() == 1;
        let after_s = last_s.saturating_sub(slack_s);
        open.retain_mut(|(stream, start, end)| {
            while *start < *end
                && (alone
                    || streams[*stream]
                        .departure_s(*end - 1)
                        .is_some_and(|departure_s| departure_s > after_s))
            {
                *end -= 1;
                visit(*stream, *end);
            }
            *start < *end
        });
    }
}

fn earliest(slot: &mut u32, time_s: u32) {
    *slot = (*slot).min(time_s);
}

pub(crate) fn earliest_arrival_estimate(
    runtime: &NetworkRuntime<'_>,
    access: &[StreetCandidate],
    egress: &[StreetCandidate],
    modes: &TransitModeOptions,
    departure_s: u32,
    search_end_s: u32,
) -> ArrivalEstimate {
    if modes.board_slack_s == 0 {
        return ArrivalEstimate::Unknown;
    }
    let stops = runtime.stop_count();
    let mut ready = vec![u32::MAX; stops];
    for candidate in access {
        earliest(
            &mut ready[candidate.stop_index as usize],
            departure_s.saturating_add(candidate.time_s),
        );
    }
    let mut egress_s = vec![u32::MAX; stops];
    for candidate in egress {
        egress_s[candidate.stop_index as usize] = candidate.time_s;
    }
    let mut alighted = vec![u32::MAX; stops];
    let mut aboard = vec![false; runtime.network.run_count()];
    let mut best = u32::MAX;
    let streams = Stream::all(runtime.network);
    let ranges = streams
        .iter()
        .map(|stream| {
            (
                stream.position_at(departure_s),
                stream.position_at(search_end_s.saturating_add(1)),
            )
        })
        .collect::<Vec<_>>();
    in_order(
        &streams,
        &ranges,
        modes.board_slack_s,
        |stream, position| {
            if streams[stream]
                .departure_s(position)
                .is_none_or(|departure_s| departure_s >= best)
            {
                return false;
            }
            let Some(connection) = streams[stream].get(runtime, position) else {
                return true;
            };
            let run = connection.run_index as usize;
            if !aboard[run] {
                let ready_s = ready[connection.from_stop_index as usize];
                if !connection.pickup_allowed
                    || ready_s == u32::MAX
                    || ready_s.saturating_add(modes.board_slack_s) > connection.departure_s
                {
                    return true;
                }
                aboard[run] = true;
            }
            if !connection.drop_off_allowed {
                return true;
            }
            let stop = connection.to_stop_index as usize;
            if egress_s[stop] != u32::MAX {
                best = best.min(connection.arrival_s.saturating_add(egress_s[stop]));
            }
            let alighted_s = connection.arrival_s.saturating_add(modes.transfer_slack_s);
            if alighted_s < alighted[stop] {
                alighted[stop] = alighted_s;
                earliest(&mut ready[stop], alighted_s);
                runtime.walks_from(connection.to_stop_index, modes, |to_stop, walk_s| {
                    earliest(
                        &mut ready[to_stop as usize],
                        alighted_s.saturating_add(walk_s),
                    );
                });
            }
            true
        },
    );
    if best == u32::MAX {
        ArrivalEstimate::Unreachable
    } else {
        ArrivalEstimate::Arrival(best)
    }
}

/// States that can still arrive by a deadline. Times are plus one; zero is
/// "none".
pub struct NetworkReach<'a> {
    useful: Marks<'a>,
    latest_on_foot: Vec<u32>,
    latest_departure: Vec<u32>,
    latest_alight: Vec<u32>,
}

impl ReachableStates for NetworkReach<'_> {
    #[inline]
    fn connection_useful(&self, connection_index: u32, _connection: &TransitConnection) -> bool {
        self.useful.contains(connection_index)
    }

    fn latest_on_foot(&self, stop_index: u32) -> Option<u32> {
        self.latest_on_foot[stop_index as usize].checked_sub(1)
    }

    #[inline]
    fn on_foot_in_time(&self, stop_index: u32, time_s: u32) -> bool {
        time_s < self.latest_on_foot[stop_index as usize]
    }

    #[inline]
    fn alight_in_time(&self, stop_index: u32, time_s: u32) -> bool {
        time_s < self.latest_alight[stop_index as usize]
    }

    #[inline]
    fn departure_in_time(&self, stop_index: u32, departure_s: u32) -> bool {
        departure_s < self.latest_departure[stop_index as usize]
    }
}

fn latest(slot: &mut u32, time_s: u32) {
    *slot = (*slot).max(time_s.saturating_add(1));
}

pub(crate) fn reachability<'a>(
    runtime: &NetworkRuntime<'a>,
    egress: &[StreetCandidate],
    modes: &TransitModeOptions,
    (departure_s, search_end_s): (u32, u32),
    min_arrival_s: u32,
    deadline_s: u32,
) -> Option<NetworkReach<'a>> {
    if modes.board_slack_s == 0 {
        return None;
    }
    let stops = runtime.stop_count();
    let mut latest_alight = vec![0_u32; stops];
    for candidate in egress {
        if let Some(latest_s) = deadline_s.checked_sub(candidate.time_s) {
            latest(&mut latest_alight[candidate.stop_index as usize], latest_s);
        }
    }
    let mut latest_on_foot = vec![0_u32; stops];
    let mut latest_departure = vec![0_u32; stops];
    let mut run_useful = vec![false; runtime.network.run_count()];
    let last_departure_s = search_end_s.min(deadline_s);
    let streams = Stream::all(runtime.network);
    let ranges = windows(&streams, departure_s, last_departure_s);
    let mut useful = Marks::new(runtime.network, &streams, &ranges);
    in_reverse(
        &streams,
        &ranges,
        modes.board_slack_s,
        |stream, position| {
            let Some(connection) = streams[stream].get(runtime, position) else {
                return;
            };
            if connection.arrival_s < min_arrival_s {
                return;
            }
            let run = connection.run_index as usize;
            if !run_useful[run] {
                if !connection.drop_off_allowed
                    || connection.arrival_s >= latest_alight[connection.to_stop_index as usize]
                {
                    return;
                }
                run_useful[run] = true;
            }
            useful.set(stream, position - ranges[stream].0);
            let from = connection.from_stop_index as usize;
            latest(&mut latest_departure[from], connection.departure_s);
            // Inside one slice of time a later departure can come second.
            if connection.pickup_allowed
                && let Some(on_foot_s) = connection.departure_s.checked_sub(modes.board_slack_s)
                && on_foot_s >= latest_on_foot[from]
            {
                latest(&mut latest_on_foot[from], on_foot_s);
                let Some(alight_s) = on_foot_s.checked_sub(modes.transfer_slack_s) else {
                    return;
                };
                latest(&mut latest_alight[from], alight_s);
                runtime.walks_to(connection.from_stop_index, modes, |from_stop, walk_s| {
                    if let Some(alight_s) = alight_s.checked_sub(walk_s) {
                        latest(&mut latest_alight[from_stop as usize], alight_s);
                    }
                });
            }
        },
    );
    Some(NetworkReach {
        useful,
        latest_on_foot,
        latest_departure,
        latest_alight,
    })
}

fn windows(streams: &[Stream<'_>], from_s: u32, to_s: u32) -> Vec<(usize, usize)> {
    streams
        .iter()
        .map(|stream| {
            let start = stream.position_at(from_s);
            (start, stream.position_at(to_s.saturating_add(1)).max(start))
        })
        .collect()
}

/// States a rider who leaves the origin at a given time can be in.
pub struct NetworkReached<'a> {
    useful: Marks<'a>,
    earliest_on_foot: Vec<u32>,
    earliest_alight: Vec<u32>,
}

impl ReachedStates for NetworkReached<'_> {
    #[inline]
    fn connection_useful(&self, connection_index: u32, _connection: &TransitConnection) -> bool {
        self.useful.contains(connection_index)
    }

    #[inline]
    fn on_foot_by(&self, stop_index: u32, time_s: u32) -> bool {
        self.earliest_on_foot[stop_index as usize] <= time_s
    }

    #[inline]
    fn alighted_by(&self, stop_index: u32, time_s: u32) -> bool {
        self.earliest_alight[stop_index as usize] <= time_s
    }
}

pub(crate) fn forward_reach<'a>(
    runtime: &NetworkRuntime<'a>,
    access: &[StreetCandidate],
    modes: &TransitModeOptions,
    earliest_departure_s: u32,
    min_arrival_s: u32,
    deadline_s: u32,
) -> Option<NetworkReached<'a>> {
    if modes.board_slack_s == 0 {
        return None;
    }
    let stops = runtime.stop_count();
    let mut earliest_on_foot = vec![u32::MAX; stops];
    for candidate in access {
        earliest(
            &mut earliest_on_foot[candidate.stop_index as usize],
            earliest_departure_s.saturating_add(candidate.time_s),
        );
    }
    let mut earliest_alight = vec![u32::MAX; stops];
    let mut aboard = vec![false; runtime.network.run_count()];
    let streams = Stream::all(runtime.network);
    let ranges = windows(&streams, earliest_departure_s, deadline_s);
    let mut useful = Marks::new(runtime.network, &streams, &ranges);
    in_order(
        &streams,
        &ranges,
        modes.board_slack_s,
        |stream, position| {
            let Some(connection) = streams[stream].get(runtime, position) else {
                return true;
            };
            if connection.arrival_s < min_arrival_s {
                return true;
            }
            let run = connection.run_index as usize;
            if !aboard[run] {
                let on_foot_s = earliest_on_foot[connection.from_stop_index as usize];
                if !connection.pickup_allowed
                    || on_foot_s == u32::MAX
                    || on_foot_s.saturating_add(modes.board_slack_s) > connection.departure_s
                {
                    return true;
                }
                aboard[run] = true;
            }
            useful.set(stream, position - ranges[stream].0);
            if !connection.drop_off_allowed {
                return true;
            }
            let stop = connection.to_stop_index as usize;
            if connection.arrival_s < earliest_alight[stop] {
                earliest_alight[stop] = connection.arrival_s;
                let ready_s = connection.arrival_s.saturating_add(modes.transfer_slack_s);
                earliest(&mut earliest_on_foot[stop], ready_s);
                runtime.walks_from(connection.to_stop_index, modes, |to_stop, walk_s| {
                    earliest(
                        &mut earliest_on_foot[to_stop as usize],
                        ready_s.saturating_add(walk_s),
                    );
                });
            }
            true
        },
    );
    Some(NetworkReached {
        useful,
        earliest_on_foot,
        earliest_alight,
    })
}
