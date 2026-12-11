//! The bounding passes of `netweevil_transit` over several timetables.
//!
//! Each feed and each overlay has its connections in departure order. A pass
//! takes them in slices of time no longer than the slack of a change of
//! vehicle: nobody can alight from one connection and board another one of the
//! same slice, so the order of the timetables inside a slice has no effect.
//! The connections of one run are all in one timetable.
//!
//! A pass reads the rows as the feed has them. Most rows fail the first test,
//! the time at which somebody can be at their stop; only then does it matter
//! whether the run is hidden and the route allowed. Both hold for a run as a
//! whole, so the test is made once, when the run is boarded. The rows of
//! hidden runs are passed over without a look at them.

use netweevil_transit::internals::{
    ArrivalEstimate, ReachableStates, ReachedStates, SearchNetwork, StreetCandidate,
};
use netweevil_transit::{TransitConnection, TransitModeOptions};

use crate::network::{NetworkRuntime, TransitNetwork};
use crate::numbers::ItemNumbers;
use crate::overlay::RowSet;

/// One array of connections in departure order.
struct Stream<'a> {
    rows: &'a [TransitConnection],
    /// The rows whose runs are not hidden, when some are.
    visible: Option<&'a RowSet>,
    shift_s: u32,
    stops: ItemNumbers,
    routes: ItemNumbers,
    /// Where the runs of this stream start among the runs of a pass. A run
    /// that an overlay replaces has a place in both streams of its feed.
    first_run: usize,
}

impl<'a> Stream<'a> {
    /// Two for each feed: its base, then its overlay. And the number of runs.
    fn all(network: &'a TransitNetwork) -> (Vec<Self>, usize) {
        let mut runs = 0;
        let mut streams = Vec::with_capacity(network.feed_count() * 2);
        for feed in 0..network.feed_count() {
            let layer = &network.layers[feed];
            let base_runs = network.base.routers[feed].timetable_shape().run_count;
            let overlay = layer.overlay.as_deref();
            let added = overlay.map_or(&[][..], |overlay| &overlay.connections);
            for (rows, visible, run_count) in [
                (
                    &network.bundle(feed).connections[..],
                    layer.visible(),
                    base_runs,
                ),
                (
                    added,
                    None,
                    overlay
                        .filter(|_| !added.is_empty())
                        .map_or(0, |overlay| base_runs + overlay.added_run_count() as usize),
                ),
            ] {
                streams.push(Self {
                    rows,
                    visible,
                    shift_s: network.shift_s(feed),
                    stops: network.stop_numbers(feed),
                    routes: network.route_numbers(feed),
                    first_run: runs,
                });
                runs += run_count;
            }
        }
        (streams, runs)
    }

    fn departure_s(&self, position: usize) -> u32 {
        self.rows[position].departure_s.saturating_add(self.shift_s)
    }

    /// First position that leaves at or after `time_s`.
    fn position_at(&self, time_s: u32) -> usize {
        self.rows
            .partition_point(|row| row.departure_s.saturating_add(self.shift_s) < time_s)
    }

    /// Positions that leave from `from_s` to `to_s`.
    fn window(&self, from_s: u32, to_s: u32) -> (usize, usize) {
        let start = self.position_at(from_s);
        (start, self.position_at(to_s.saturating_add(1)).max(start))
    }

    /// Calls `step` for the rows from `start` to `end` that leave before
    /// `until_s`, a time of the feed. Returns where it stopped, or `None` when
    /// `step` returned false. `MASKED` tells that rows can be hidden; with it,
    /// there is one place that calls `step`, and the compiler puts it inline.
    #[inline(always)]
    fn forward<const MASKED: bool>(
        &self,
        (start, end): (usize, usize),
        until_s: u32,
        mut step: impl FnMut(usize, &TransitConnection) -> bool,
    ) -> Option<usize> {
        if MASKED {
            let visible = self.visible.expect("some rows are hidden");
            for word in start / 64..end.div_ceil(64) {
                let mut bits = visible.word(word, start, end);
                // Most rows are visible: take them in groups that touch.
                while bits != 0 {
                    let first = bits.trailing_zeros();
                    let last = first + (!(bits >> first)).trailing_zeros();
                    bits &= (!0_u64).checked_shl(last).unwrap_or(0);
                    let first = word * 64 + first as usize;
                    let rows = &self.rows[first..word * 64 + last as usize];
                    for (offset, row) in rows.iter().enumerate() {
                        if row.departure_s >= until_s {
                            return Some(first + offset);
                        }
                        if !step(first + offset, row) {
                            return None;
                        }
                    }
                }
            }
        } else {
            for (offset, row) in self.rows[start..end].iter().enumerate() {
                if row.departure_s >= until_s {
                    return Some(start + offset);
                }
                if !step(start + offset, row) {
                    return None;
                }
            }
        }
        Some(end)
    }

    /// Calls `step` for the rows before `end` that leave at or after `from_s`,
    /// a time of the feed, the last first. Returns the end of the rest.
    #[inline(always)]
    fn backward<const MASKED: bool>(
        &self,
        (start, end): (usize, usize),
        from_s: u32,
        mut step: impl FnMut(usize, &TransitConnection),
    ) -> usize {
        if MASKED {
            let visible = self.visible.expect("some rows are hidden");
            for word in (start / 64..end.div_ceil(64)).rev() {
                let mut bits = visible.word(word, start, end);
                while bits != 0 {
                    let last = 64 - bits.leading_zeros();
                    let first = last - (!(bits << (64 - last))).leading_zeros();
                    bits &= !((!0_u64) << first);
                    let first = word * 64 + first as usize;
                    let rows = &self.rows[first..word * 64 + last as usize];
                    for (offset, row) in rows.iter().enumerate().rev() {
                        if row.departure_s < from_s {
                            return first + offset + 1;
                        }
                        step(first + offset, row);
                    }
                }
            }
        } else {
            for (offset, row) in self.rows[start..end].iter().enumerate().rev() {
                if row.departure_s < from_s {
                    return start + offset + 1;
                }
                step(start + offset, row);
            }
        }
        start
    }
}

/// The connections of each stream that a pass marked.
struct Marks<'a> {
    network: &'a TransitNetwork,
    /// Per stream: its first covered row, and the bits from there on.
    streams: Vec<(u32, Vec<u64>)>,
}

impl<'a> Marks<'a> {
    fn new(network: &'a TransitNetwork, ranges: &[(usize, usize)]) -> Self {
        Self {
            network,
            streams: ranges
                .iter()
                .map(|(start, end)| (*start as u32, vec![0; (end - start).div_ceil(64)]))
                .collect(),
        }
    }

    #[inline]
    fn contains(&self, connection_index: u32, connection: &TransitConnection) -> bool {
        if connection_index == u32::MAX {
            return false;
        }
        let feed = self.network.stop_feed(connection.from_stop_index);
        let (added, row) = self.network.feed_row(feed, connection_index);
        let (first, bits) = &self.streams[feed * 2 + usize::from(added)];
        let Some(bit) = row.checked_sub(*first) else {
            return false;
        };
        bits.get(bit as usize / 64)
            .is_some_and(|word| word & (1 << (bit % 64)) != 0)
    }
}

/// Least time between two departures of one rider in different vehicles.
fn change_s(modes: &TransitModeOptions) -> u32 {
    modes.board_slack_s.saturating_add(modes.transfer_slack_s)
}

/// Visits the rows of `ranges` in slices of rising departure times.
/// `scan(stream, (start, end), until_s)` reads rows like [`Stream::forward`].
fn in_order(
    streams: &[Stream<'_>],
    ranges: &[(usize, usize)],
    slack_s: u32,
    mut scan: impl FnMut(usize, (usize, usize), u32) -> Option<usize>,
) {
    let mut open = open_streams(ranges);
    while let Some(start_s) = open
        .iter()
        .map(|(stream, position, _)| streams[*stream].departure_s(*position))
        .min()
    {
        // The last open stream needs no slices.
        let alone = open.len() == 1;
        open.retain_mut(|(stream, position, end)| {
            let until_s = if alone {
                u32::MAX
            } else {
                start_s
                    .saturating_add(slack_s)
                    .saturating_sub(streams[*stream].shift_s)
            };
            match scan(*stream, (*position, *end), until_s) {
                Some(next) => {
                    *position = next;
                    next < *end
                }
                None => false,
            }
        });
    }
}

/// The same from the latest departure back, with [`Stream::backward`].
fn in_reverse(
    streams: &[Stream<'_>],
    ranges: &[(usize, usize)],
    slack_s: u32,
    mut scan: impl FnMut(usize, (usize, usize), u32) -> usize,
) {
    let mut open = open_streams(ranges);
    while let Some(last_s) = open
        .iter()
        .map(|(stream, _, end)| streams[*stream].departure_s(*end - 1))
        .max()
    {
        let alone = open.len() == 1;
        open.retain_mut(|(stream, start, end)| {
            let from_s = if alone {
                0
            } else {
                last_s.checked_sub(slack_s).map_or(0, |after_s| {
                    (after_s + 1).saturating_sub(streams[*stream].shift_s)
                })
            };
            *end = scan(*stream, (*start, *end), from_s);
            *start < *end
        });
    }
}

/// `(stream, start, end)` of the streams that have rows to read.
fn open_streams(ranges: &[(usize, usize)]) -> Vec<(usize, usize, usize)> {
    ranges
        .iter()
        .enumerate()
        .filter(|(_, (start, end))| start < end)
        .map(|(stream, (start, end))| (stream, *start, *end))
        .collect()
}

#[inline]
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
    let (streams, runs) = Stream::all(runtime.network);
    let mut aboard = vec![false; runs];
    let mut best = u32::MAX;
    let ranges = streams
        .iter()
        .map(|stream| stream.window(departure_s, search_end_s))
        .collect::<Vec<_>>();
    in_order(
        &streams,
        &ranges,
        change_s(modes),
        |stream, rows, until_s| {
            let scan = if streams[stream].visible.is_some() {
                scan_estimate::<true>
            } else {
                scan_estimate::<false>
            };
            scan(
                runtime,
                modes,
                &streams[stream],
                rows,
                until_s,
                [&mut ready, &mut alighted],
                &egress_s,
                &mut aboard,
                &mut best,
            )
        },
    );
    if best == u32::MAX {
        ArrivalEstimate::Unreachable
    } else {
        ArrivalEstimate::Arrival(best)
    }
}

// The scans are functions of their own, so that the compiler keeps what they
// read for each row in registers.

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn scan_estimate<const MASKED: bool>(
    runtime: &NetworkRuntime<'_>,
    modes: &TransitModeOptions,
    stream: &Stream<'_>,
    rows: (usize, usize),
    until_s: u32,
    [ready, alighted]: [&mut [u32]; 2],
    egress_s: &[u32],
    aboard: &mut [bool],
    earliest_s: &mut u32,
) -> Option<usize> {
    let mut best = *earliest_s;
    let (shift_s, stops) = (stream.shift_s, stream.stops);
    let aboard = &mut aboard[stream.first_run..];
    let next = stream.forward::<MASKED>(rows, until_s, |_, row| {
        let departure_s = row.departure_s.saturating_add(shift_s);
        if departure_s >= best {
            return false;
        }
        let run = row.run_index as usize;
        if !aboard[run] {
            let ready_s = ready[stops.global(row.from_stop_index) as usize];
            if ready_s.saturating_add(modes.board_slack_s) > departure_s
                || ready_s == u32::MAX
                || !row.pickup_allowed
                || !runtime.route_allowed(stream.routes.global(row.route_index))
            {
                return true;
            }
            aboard[run] = true;
        }
        if !row.drop_off_allowed {
            return true;
        }
        let stop = stops.global(row.to_stop_index);
        let arrival_s = row.arrival_s.saturating_add(shift_s);
        let egress_s = egress_s[stop as usize];
        if egress_s != u32::MAX {
            best = best.min(arrival_s.saturating_add(egress_s));
        }
        let alighted_s = arrival_s.saturating_add(modes.transfer_slack_s);
        if alighted_s < alighted[stop as usize] {
            alighted[stop as usize] = alighted_s;
            earliest(&mut ready[stop as usize], alighted_s);
            runtime.walks_from(stop, modes, |to_stop, walk_s| {
                earliest(
                    &mut ready[to_stop as usize],
                    alighted_s.saturating_add(walk_s),
                );
            });
        }
        true
    });
    *earliest_s = best;
    next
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
    fn connection_useful(&self, connection_index: u32, connection: &TransitConnection) -> bool {
        self.useful.contains(connection_index, connection)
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

#[inline]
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
    let (streams, runs) = Stream::all(runtime.network);
    let mut run_useful = vec![false; runs];
    let last_departure_s = search_end_s.min(deadline_s);
    let ranges = streams
        .iter()
        .map(|stream| stream.window(departure_s, last_departure_s))
        .collect::<Vec<_>>();
    let mut useful = Marks::new(runtime.network, &ranges);
    in_reverse(
        &streams,
        &ranges,
        change_s(modes),
        |stream, rows, from_s| {
            let (first, bits) = &mut useful.streams[stream];
            let scan = if streams[stream].visible.is_some() {
                scan_reach::<true>
            } else {
                scan_reach::<false>
            };
            scan(
                runtime,
                modes,
                &streams[stream],
                rows,
                from_s,
                min_arrival_s,
                [
                    &mut latest_alight,
                    &mut latest_on_foot,
                    &mut latest_departure,
                ],
                &mut run_useful,
                (*first as usize, bits),
            )
        },
    );
    Some(NetworkReach {
        useful,
        latest_on_foot,
        latest_departure,
        latest_alight,
    })
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn scan_reach<const MASKED: bool>(
    runtime: &NetworkRuntime<'_>,
    modes: &TransitModeOptions,
    stream: &Stream<'_>,
    rows: (usize, usize),
    from_s: u32,
    min_arrival_s: u32,
    [latest_alight, latest_on_foot, latest_departure]: [&mut [u32]; 3],
    run_useful: &mut [bool],
    (first, useful): (usize, &mut [u64]),
) -> usize {
    let (shift_s, stops) = (stream.shift_s, stream.stops);
    let run_useful = &mut run_useful[stream.first_run..];
    stream.backward::<MASKED>(rows, from_s, |position, row| {
        let arrival_s = row.arrival_s.saturating_add(shift_s);
        if arrival_s < min_arrival_s {
            return;
        }
        let run = row.run_index as usize;
        if !run_useful[run] {
            if arrival_s >= latest_alight[stops.global(row.to_stop_index) as usize]
                || !row.drop_off_allowed
                || !runtime.route_allowed(stream.routes.global(row.route_index))
            {
                return;
            }
            run_useful[run] = true;
        }
        let bit = position - first;
        useful[bit / 64] |= 1 << (bit % 64);
        let from_stop = stops.global(row.from_stop_index);
        let from = from_stop as usize;
        let departure_s = row.departure_s.saturating_add(shift_s);
        latest(&mut latest_departure[from], departure_s);
        // Inside one slice of time a later departure can come second.
        if row.pickup_allowed
            && let Some(on_foot_s) = departure_s.checked_sub(modes.board_slack_s)
            && on_foot_s >= latest_on_foot[from]
        {
            latest(&mut latest_on_foot[from], on_foot_s);
            let Some(alight_s) = on_foot_s.checked_sub(modes.transfer_slack_s) else {
                return;
            };
            latest(&mut latest_alight[from], alight_s);
            runtime.walks_to(from_stop, modes, |from_stop, walk_s| {
                if let Some(alight_s) = alight_s.checked_sub(walk_s) {
                    latest(&mut latest_alight[from_stop as usize], alight_s);
                }
            });
        }
    })
}

/// States a rider who leaves the origin at a given time can be in.
pub struct NetworkReached<'a> {
    useful: Marks<'a>,
    earliest_on_foot: Vec<u32>,
    earliest_alight: Vec<u32>,
}

impl ReachedStates for NetworkReached<'_> {
    #[inline]
    fn connection_useful(&self, connection_index: u32, connection: &TransitConnection) -> bool {
        self.useful.contains(connection_index, connection)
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
    let (streams, runs) = Stream::all(runtime.network);
    let mut aboard = vec![false; runs];
    let ranges = streams
        .iter()
        .map(|stream| stream.window(earliest_departure_s, deadline_s))
        .collect::<Vec<_>>();
    let mut useful = Marks::new(runtime.network, &ranges);
    in_order(
        &streams,
        &ranges,
        change_s(modes),
        |stream, rows, until_s| {
            let (first, bits) = &mut useful.streams[stream];
            let scan = if streams[stream].visible.is_some() {
                scan_reached::<true>
            } else {
                scan_reached::<false>
            };
            scan(
                runtime,
                modes,
                &streams[stream],
                rows,
                until_s,
                min_arrival_s,
                [&mut earliest_on_foot, &mut earliest_alight],
                &mut aboard,
                (*first as usize, bits),
            )
        },
    );
    Some(NetworkReached {
        useful,
        earliest_on_foot,
        earliest_alight,
    })
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn scan_reached<const MASKED: bool>(
    runtime: &NetworkRuntime<'_>,
    modes: &TransitModeOptions,
    stream: &Stream<'_>,
    rows: (usize, usize),
    until_s: u32,
    min_arrival_s: u32,
    [earliest_on_foot, earliest_alight]: [&mut [u32]; 2],
    aboard: &mut [bool],
    (first, useful): (usize, &mut [u64]),
) -> Option<usize> {
    let (shift_s, stops) = (stream.shift_s, stream.stops);
    let aboard = &mut aboard[stream.first_run..];
    stream.forward::<MASKED>(rows, until_s, |position, row| {
        let arrival_s = row.arrival_s.saturating_add(shift_s);
        if arrival_s < min_arrival_s {
            return true;
        }
        let run = row.run_index as usize;
        if !aboard[run] {
            let on_foot_s = earliest_on_foot[stops.global(row.from_stop_index) as usize];
            if on_foot_s.saturating_add(modes.board_slack_s)
                > row.departure_s.saturating_add(shift_s)
                || on_foot_s == u32::MAX
                || !row.pickup_allowed
                || !runtime.route_allowed(stream.routes.global(row.route_index))
            {
                return true;
            }
            aboard[run] = true;
        }
        let bit = position - first;
        useful[bit / 64] |= 1 << (bit % 64);
        if !row.drop_off_allowed {
            return true;
        }
        let stop = stops.global(row.to_stop_index);
        if arrival_s < earliest_alight[stop as usize] {
            earliest_alight[stop as usize] = arrival_s;
            let ready_s = arrival_s.saturating_add(modes.transfer_slack_s);
            earliest(&mut earliest_on_foot[stop as usize], ready_s);
            runtime.walks_from(stop, modes, |to_stop, walk_s| {
                earliest(
                    &mut earliest_on_foot[to_stop as usize],
                    ready_s.saturating_add(walk_s),
                );
            });
        }
        true
    })
}
