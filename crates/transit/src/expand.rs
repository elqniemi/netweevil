//! Writes vehicle runs out as the connection array of a bundle.
//!
//! A bundle lists its connections by `(departure_s, run_index)`, and ties of
//! one run stay in run order. That is the order of a stable sort by departure
//! over the runs expanded one after another. Counting the departures of each
//! second gives every connection its place up front, so the array is written
//! once, in order, with no second buffer and no sort.

use bytemuck::Zeroable;
use rayon::prelude::*;

use crate::model::TransitConnection;

// SAFETY: every field is a `u32` or a `bool`, and all-zero bytes are a valid
// value of both.
unsafe impl Zeroable for TransitConnection {}

/// One connection of a run, with times relative to the base of the run.
#[derive(Clone, Copy)]
pub(crate) struct RunStep {
    pub(crate) from_stop_index: u32,
    pub(crate) to_stop_index: u32,
    pub(crate) pickup_allowed: bool,
    pub(crate) drop_off_allowed: bool,
    pub(crate) departure_offset_s: u32,
    pub(crate) arrival_offset_s: u32,
}

/// What the connections of one run share.
#[derive(Clone, Copy)]
pub(crate) struct RunHead {
    pub(crate) run_index: u32,
    pub(crate) trip_index: u32,
    pub(crate) route_index: u32,
    /// Added to the offsets of the steps.
    pub(crate) base_s: u32,
    /// The largest departure offset of the run.
    pub(crate) span_s: u32,
}

/// Runs in run order.
pub(crate) trait RunSource: Sync {
    fn run_count(&self) -> usize;
    fn head(&self, run: usize) -> RunHead;
    fn steps(&self, run: usize) -> impl Iterator<Item = RunStep>;
}

fn connection(head: &RunHead, step: &RunStep) -> TransitConnection {
    TransitConnection {
        trip_index: head.trip_index,
        run_index: head.run_index,
        pickup_allowed: step.pickup_allowed,
        drop_off_allowed: step.drop_off_allowed,
        route_index: head.route_index,
        from_stop_index: step.from_stop_index,
        to_stop_index: step.to_stop_index,
        departure_s: head.base_s.saturating_add(step.departure_offset_s),
        arrival_s: head.base_s.saturating_add(step.arrival_offset_s),
    }
}

/// A zeroed array. Memory that runs out ends the program as any other failed
/// allocation does; the browser app tells the user about memory by that message.
fn zeroed_connections(count: usize) -> Vec<TransitConnection> {
    bytemuck::allocation::try_zeroed_vec(count).unwrap_or_else(
        |()| match std::alloc::Layout::array::<TransitConnection>(count) {
            Ok(layout) => std::alloc::handle_alloc_error(layout),
            Err(_) => panic!("capacity overflow"),
        },
    )
}

/// The connections of all runs, in bundle order. `connection_count` is the
/// number of steps of all runs together.
pub(crate) fn expand_runs(
    source: &impl RunSource,
    connection_count: usize,
) -> Vec<TransitConnection> {
    if connection_count == 0 {
        return Vec::new();
    }
    let seconds = (0..source.run_count())
        .map(|run| {
            let head = source.head(run);
            head.base_s.saturating_add(head.span_s) as usize + 1
        })
        .max()
        .unwrap_or_default();
    // The table of places has one entry for each second. Times far outside
    // any real service window would make it larger than the connections.
    if seconds > connection_count.saturating_mul(8).max(1 << 24)
        || u32::try_from(connection_count).is_err()
    {
        return sort_runs(source, connection_count);
    }

    let mut places = vec![0_u32; seconds];
    for run in 0..source.run_count() {
        let head = source.head(run);
        for step in source.steps(run) {
            places[head.base_s.saturating_add(step.departure_offset_s) as usize] += 1;
        }
    }

    // Cut the time axis into spans with about the same number of connections.
    // Each span writes its own part of the array, small enough to stay in the
    // cache while the runs scatter into it.
    let span_count = (rayon::current_num_threads() * 4)
        .min(connection_count.div_ceil(1 << 14))
        .max(1);
    let target = connection_count.div_ceil(span_count);
    let mut connections: Vec<TransitConnection> = zeroed_connections(connection_count);
    let mut spans = Vec::with_capacity(span_count + 1);
    {
        let (mut places_left, mut output_left) =
            (places.as_mut_slice(), connections.as_mut_slice());
        let mut first_second = 0_usize;
        while !output_left.is_empty() {
            let (mut length, mut filled) = (0, 0_usize);
            while filled < target && length < places_left.len() {
                let count = std::mem::replace(&mut places_left[length], filled as u32);
                filled += count as usize;
                length += 1;
            }
            let (span_places, rest) = places_left.split_at_mut(length);
            let (span_output, output_rest) = output_left.split_at_mut(filled);
            spans.push((first_second, span_places, span_output));
            first_second += length;
            (places_left, output_left) = (rest, output_rest);
        }
    }
    spans
        .into_par_iter()
        .for_each(|(first_second, places, output)| {
            let seconds = first_second..first_second + places.len();
            for run in 0..source.run_count() {
                let head = source.head(run);
                if head.base_s as usize >= seconds.end
                    || (head.base_s.saturating_add(head.span_s) as usize) < seconds.start
                {
                    continue;
                }
                for step in source.steps(run) {
                    let second = head.base_s.saturating_add(step.departure_offset_s) as usize;
                    if seconds.contains(&second) {
                        let place = &mut places[second - seconds.start];
                        output[*place as usize] = connection(&head, &step);
                        *place += 1;
                    }
                }
            }
        });
    connections
}

fn sort_runs(source: &impl RunSource, connection_count: usize) -> Vec<TransitConnection> {
    let mut connections = Vec::with_capacity(connection_count);
    for run in 0..source.run_count() {
        let head = source.head(run);
        connections.extend(source.steps(run).map(|step| connection(&head, &step)));
    }
    connections.sort_by_key(|connection| connection.departure_s);
    connections
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Runs of `(base, steps)`, with steps as `(departure, arrival)` offsets.
    struct Runs(Vec<(u32, Vec<(u32, u32)>)>);

    impl RunSource for Runs {
        fn run_count(&self) -> usize {
            self.0.len()
        }

        fn head(&self, run: usize) -> RunHead {
            let (base_s, steps) = &self.0[run];
            RunHead {
                run_index: run as u32,
                trip_index: run as u32 / 3,
                route_index: run as u32 % 5,
                base_s: *base_s,
                span_s: steps.iter().map(|step| step.0).max().unwrap_or_default(),
            }
        }

        fn steps(&self, run: usize) -> impl Iterator<Item = RunStep> {
            self.0[run]
                .1
                .iter()
                .enumerate()
                .map(|(index, (departure, arrival))| RunStep {
                    from_stop_index: index as u32,
                    to_stop_index: index as u32 + 1,
                    pickup_allowed: index % 2 == 0,
                    drop_off_allowed: index % 3 != 0,
                    departure_offset_s: *departure,
                    arrival_offset_s: *arrival,
                })
        }
    }

    fn assert_matches_sort(runs: &Runs) {
        let count = runs.0.iter().map(|run| run.1.len()).sum();
        assert_eq!(
            bincode::serialize(&expand_runs(runs, count)).unwrap(),
            bincode::serialize(&sort_runs(runs, count)).unwrap()
        );
    }

    #[test]
    fn places_match_a_stable_sort_by_departure() {
        let mut seed = 7_u64;
        let mut next = |limit: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed % limit) as u32
        };
        // Many ties between runs and inside runs, empty runs, and departures
        // that go back in time inside a run.
        let runs = (0..20_000)
            .map(|_| {
                let length = next(9) as usize;
                let mut at = 0;
                let steps = (0..length)
                    .map(|_| {
                        at += next(3) * 60;
                        let step = (at, at + next(2) * 30);
                        at = at.saturating_sub(next(2) * 10);
                        step
                    })
                    .collect();
                (next(400) * 30, steps)
            })
            .collect();
        assert_matches_sort(&Runs(runs));
    }

    #[test]
    fn times_far_outside_a_service_window_still_sort() {
        assert_matches_sort(&Runs(vec![
            (u32::MAX - 5, vec![(0, 1), (10, 20)]),
            (4, vec![(0, 1), (10, 20)]),
            (u32::MAX - 5, vec![(0, 1)]),
        ]));
        assert_matches_sort(&Runs(vec![(5, Vec::new())]));
    }
}
