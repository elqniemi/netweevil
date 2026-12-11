//! Compact persisted form of a bundle's scheduled connections.
//!
//! A feed's connections repeat a small set of stop patterns: every service
//! date and every frequency departure of a trip produces another vehicle run
//! with the same stops and the same relative times. Large feeds therefore
//! carry millions of connections but only tens of thousands of patterns.
//!
//! The packed section stores each distinct run pattern once (stops, pickup
//! and drop-off flags, and times relative to the run's first departure) and
//! each run as `(run_index, pattern, first departure)`, all varint and delta
//! coded. Loading places the runs by departure in run order (see `expand`),
//! which reproduces the bundle order exactly when that order is
//! `(departure_s, run_index)` with ties kept in run order, the order GTFS
//! import produces. Bundles in any other order, or with runs that change trip
//! or route midway or arrive before they leave, are stored as plain bincode
//! instead.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hash, Hasher};
use std::io::Write;

use anyhow::{Result, anyhow, bail, ensure};

use crate::expand::{RunHead, RunSource, RunStep, expand_runs};
use crate::model::TransitConnection;
use crate::runtime::StateHasher;

const KIND_BINCODE: u8 = 0;
const KIND_PATTERNS: u8 = 1;

/// Writes the connection section.
pub(crate) fn write_connections(
    out: &mut impl Write,
    connections: &[TransitConnection],
) -> Result<()> {
    match PatternIndex::build(connections) {
        Some(patterns) => patterns.write(out),
        None => {
            out.write_all(&[KIND_BINCODE])?;
            Ok(bincode::serialize_into(out, connections)?)
        }
    }
}

/// Bounds used to validate indexes while decoding.
pub(crate) struct ConnectionBounds {
    pub(crate) stops: usize,
    pub(crate) routes: usize,
    pub(crate) trips: usize,
}

/// Unpacks the connection section. The section is dropped before the
/// connections are written out.
pub(crate) fn decode_connections(
    bytes: Vec<u8>,
    bounds: &ConnectionBounds,
) -> Result<Vec<TransitConnection>> {
    let (&kind, payload) = bytes
        .split_first()
        .ok_or_else(|| anyhow!("connection section is empty"))?;
    match kind {
        KIND_BINCODE => {
            let connections: Vec<TransitConnection> = bincode::deserialize(payload)?;
            ensure!(
                connections.iter().all(|connection| {
                    (connection.from_stop_index as usize) < bounds.stops
                        && (connection.to_stop_index as usize) < bounds.stops
                        && (connection.route_index as usize) < bounds.routes
                        && (connection.trip_index as usize) < bounds.trips
                }),
                UNKNOWN_REFERENCE
            );
            Ok(connections)
        }
        KIND_PATTERNS => {
            let runs = PackedRuns::decode(payload, bounds)?;
            drop(bytes);
            Ok(expand_runs(&runs, runs.connection_count))
        }
        other => bail!("unknown connection encoding {other}"),
    }
}

const UNKNOWN_REFERENCE: &str = "connection references an unknown stop, route, or trip";

/// The run patterns of a connection array, as references into it.
struct PatternIndex<'a> {
    connections: &'a [TransitConnection],
    /// Connection indexes, run by run.
    by_run: Vec<u32>,
    /// The first run with each pattern, as a range of `by_run`.
    patterns: Vec<(u32, u32)>,
    /// `(run_index, pattern, first departure)` in run order.
    runs: Vec<(u32, u32, u32)>,
}

impl<'a> PatternIndex<'a> {
    /// `None` when patterns cannot restore the array exactly.
    fn build(connections: &'a [TransitConnection]) -> Option<Self> {
        // Expanding the runs by departure must restore the bundle order.
        if !connections.windows(2).all(|pair| {
            (pair[0].departure_s, pair[0].run_index) <= (pair[1].departure_s, pair[1].run_index)
        }) {
            return None;
        }
        let mut index = Self {
            connections,
            by_run: order_by_run(connections),
            patterns: Vec::new(),
            runs: Vec::new(),
        };
        // Patterns are found by hash; equal hashes are confirmed by comparing
        // the runs. `same_hash` links the patterns that share a hash.
        let mut by_hash = HashMap::<u64, u32, BuildHasherDefault<StateHasher>>::default();
        let mut same_hash = Vec::<Option<u32>>::new();
        let mut start = 0;
        while start < index.by_run.len() {
            let first = connections[index.by_run[start] as usize];
            let length = index.by_run[start..]
                .iter()
                .take_while(|other| connections[**other as usize].run_index == first.run_index)
                .count();
            let run = (start as u32, length as u32);
            start += length;
            if index.run(run).any(|connection| {
                connection.trip_index != first.trip_index
                    || connection.route_index != first.route_index
                    || connection.arrival_s < first.departure_s
            }) {
                return None;
            }
            // The runs of a trip follow each other and share its pattern.
            let previous = index.runs.last().map(|run| run.1);
            let pattern = match previous.filter(|id| index.same_pattern(*id, run)) {
                Some(id) => id,
                None => {
                    let hash = index.hash(run);
                    let mut candidate = by_hash.get(&hash).copied();
                    while let Some(id) = candidate
                        && !index.same_pattern(id, run)
                    {
                        candidate = same_hash[id as usize];
                    }
                    candidate.unwrap_or_else(|| {
                        let id = index.patterns.len() as u32;
                        index.patterns.push(run);
                        same_hash.push(by_hash.insert(hash, id));
                        id
                    })
                }
            };
            index
                .runs
                .push((first.run_index, pattern, first.departure_s));
        }
        Some(index)
    }

    /// The connections of a range of `by_run`.
    fn run(&self, (start, length): (u32, u32)) -> impl Iterator<Item = &'a TransitConnection> {
        let connections = self.connections;
        self.by_run[start as usize..][..length as usize]
            .iter()
            .map(move |index| &connections[*index as usize])
    }

    /// What a run repeats on every date: all but its number and first
    /// departure.
    fn repeated(
        &self,
        run: (u32, u32),
    ) -> impl Iterator<Item = (u32, u32, u32, u32, bool, bool, u32, u32)> {
        let base_s = self.connections[self.by_run[run.0 as usize] as usize].departure_s;
        self.run(run).map(move |connection| {
            (
                connection.trip_index,
                connection.route_index,
                connection.from_stop_index,
                connection.to_stop_index,
                connection.pickup_allowed,
                connection.drop_off_allowed,
                connection.departure_s - base_s,
                connection.arrival_s - base_s,
            )
        })
    }

    fn same_pattern(&self, pattern: u32, run: (u32, u32)) -> bool {
        let known = self.patterns[pattern as usize];
        known.1 == run.1 && self.repeated(known).eq(self.repeated(run))
    }

    fn hash(&self, run: (u32, u32)) -> u64 {
        let mut hasher = StateHasher::default();
        for step in self.repeated(run) {
            step.hash(&mut hasher);
        }
        hasher.finish()
    }

    fn write(&self, file: &mut impl Write) -> Result<()> {
        let mut out = Vec::with_capacity(2 * FLUSH_BYTES);
        out.push(KIND_PATTERNS);
        put_varint(&mut out, self.connections.len() as u64);
        put_varint(&mut out, self.patterns.len() as u64);
        for pattern in &self.patterns {
            let first = self.connections[self.by_run[pattern.0 as usize] as usize];
            put_varint(&mut out, u64::from(first.trip_index));
            put_varint(&mut out, u64::from(first.route_index));
            put_varint(&mut out, u64::from(pattern.1));
            let mut previous_to = None;
            let mut previous_arrival_s = i64::from(first.departure_s);
            for step in self.run(*pattern) {
                let chained = previous_to == Some(step.from_stop_index);
                // Head: target stop delta, then flags for an explicit origin
                // stop (default: the previous step's target), pickup and
                // drop-off.
                put_varint(
                    &mut out,
                    (zigzag(i64::from(step.to_stop_index) - i64::from(step.from_stop_index)) << 3)
                        | (u64::from(!chained) << 2)
                        | (u64::from(step.pickup_allowed) << 1)
                        | u64::from(step.drop_off_allowed),
                );
                if !chained {
                    put_varint(&mut out, u64::from(step.from_stop_index));
                }
                let departure_s = i64::from(step.departure_s);
                let arrival_s = i64::from(step.arrival_s);
                put_varint(&mut out, zigzag(departure_s - previous_arrival_s));
                put_varint(&mut out, zigzag(arrival_s - departure_s));
                previous_to = Some(step.to_stop_index);
                previous_arrival_s = arrival_s;
            }
            flush_full(&mut out, file)?;
        }
        put_varint(&mut out, self.runs.len() as u64);
        let mut previous = (0_i64, 0_i64, 0_i64);
        for &(run_index, pattern, departure_s) in &self.runs {
            let run = (
                i64::from(run_index),
                i64::from(pattern),
                i64::from(departure_s),
            );
            put_varint(&mut out, zigzag(run.0 - previous.0));
            put_varint(&mut out, zigzag(run.1 - previous.1));
            put_varint(&mut out, zigzag(run.2 - previous.2));
            previous = run;
            flush_full(&mut out, file)?;
        }
        Ok(file.write_all(&out)?)
    }
}

const FLUSH_BYTES: usize = 1 << 16;

fn flush_full(out: &mut Vec<u8>, file: &mut impl Write) -> std::io::Result<()> {
    if out.len() >= FLUSH_BYTES {
        file.write_all(out)?;
        out.clear();
    }
    Ok(())
}

/// One step of a decoded pattern; the top bits of the stops are the pickup
/// and the drop-off flag.
#[derive(Clone, Copy)]
struct PackedStep {
    from: u32,
    to: u32,
    departure_offset_s: u32,
    arrival_offset_s: u32,
}

const STEP_FLAG: u32 = 1 << 31;

struct PackedPattern {
    trip_index: u32,
    route_index: u32,
    first_step: u32,
    span_s: u32,
}

/// The decoded patterns and runs of a connection section.
struct PackedRuns {
    connection_count: usize,
    patterns: Vec<PackedPattern>,
    steps: Vec<PackedStep>,
    runs: Vec<(u32, u32, u32)>,
}

impl PackedRuns {
    fn decode(bytes: &[u8], bounds: &ConnectionBounds) -> Result<Self> {
        let mut cursor = Cursor { bytes, offset: 0 };
        let connection_count = usize::try_from(cursor.varint()?)?;
        let pattern_count = cursor.length()?;
        let mut patterns = Vec::with_capacity(pattern_count + 1);
        let mut steps = Vec::<PackedStep>::new();
        let stop_limit = bounds.stops.min(STEP_FLAG as usize);
        let flag = |set: bool| if set { STEP_FLAG } else { 0 };
        // The largest arrival offset of each pattern, to check the runs.
        let mut latest = Vec::with_capacity(pattern_count);
        for _ in 0..pattern_count {
            let trip_index = cursor.u32()?;
            let route_index = cursor.u32()?;
            ensure!(
                (trip_index as usize) < bounds.trips && (route_index as usize) < bounds.routes,
                UNKNOWN_REFERENCE
            );
            let first_step = u32::try_from(steps.len())?;
            let step_count = cursor.length()?;
            let mut previous_to = None;
            let mut previous_arrival_offset = 0_i64;
            let (mut span_s, mut latest_s) = (0_u32, 0_u32);
            for _ in 0..step_count {
                let head = cursor.varint()?;
                let from = if head & 4 == 0 {
                    previous_to.ok_or_else(|| anyhow!("pattern starts with a chained step"))?
                } else {
                    cursor.u32()?
                };
                let to = u32::try_from(i64::from(from) + unzigzag(head >> 3))?;
                ensure!(
                    (from as usize) < stop_limit && (to as usize) < stop_limit,
                    UNKNOWN_REFERENCE
                );
                let departure_offset = previous_arrival_offset + unzigzag(cursor.varint()?);
                let arrival_offset = departure_offset + unzigzag(cursor.varint()?);
                let step = PackedStep {
                    from: from | flag(head & 2 != 0),
                    to: to | flag(head & 1 != 0),
                    departure_offset_s: u32::try_from(departure_offset)?,
                    arrival_offset_s: u32::try_from(arrival_offset)?,
                };
                span_s = span_s.max(step.departure_offset_s);
                latest_s = latest_s.max(step.arrival_offset_s);
                steps.push(step);
                previous_to = Some(to);
                previous_arrival_offset = arrival_offset;
            }
            latest.push(latest_s.max(span_s));
            patterns.push(PackedPattern {
                trip_index,
                route_index,
                first_step,
                span_s,
            });
        }
        // Closes the step range of the last pattern.
        patterns.push(PackedPattern {
            trip_index: 0,
            route_index: 0,
            first_step: u32::try_from(steps.len())?,
            span_s: 0,
        });

        let run_count = cursor.length()?;
        let mut runs = Vec::with_capacity(run_count);
        let mut expanded_count = 0_usize;
        let (mut run_index, mut pattern, mut departure) = (0_i64, 0_i64, 0_i64);
        for _ in 0..run_count {
            run_index += unzigzag(cursor.varint()?);
            pattern += unzigzag(cursor.varint()?);
            departure += unzigzag(cursor.varint()?);
            let id = u32::try_from(pattern)?;
            ensure!(
                (id as usize) < pattern_count,
                "run references an unknown pattern"
            );
            let base_s = u32::try_from(departure)?;
            ensure!(
                base_s.checked_add(latest[id as usize]).is_some(),
                "connection time overflows"
            );
            expanded_count = expanded_count
                .checked_add(
                    (patterns[id as usize + 1].first_step - patterns[id as usize].first_step)
                        as usize,
                )
                .ok_or_else(|| anyhow!("connection count overflows"))?;
            runs.push((u32::try_from(run_index)?, id, base_s));
        }
        ensure!(
            expanded_count == connection_count,
            "connection section expands to {expanded_count} connections; expected {connection_count}"
        );
        ensure!(
            cursor.offset == bytes.len(),
            "connection section has trailing bytes"
        );
        Ok(Self {
            connection_count,
            patterns,
            steps,
            runs,
        })
    }
}

impl RunSource for PackedRuns {
    fn run_count(&self) -> usize {
        self.runs.len()
    }

    #[inline]
    fn head(&self, run: usize) -> RunHead {
        let (run_index, pattern, base_s) = self.runs[run];
        let pattern = &self.patterns[pattern as usize];
        RunHead {
            run_index,
            trip_index: pattern.trip_index,
            route_index: pattern.route_index,
            base_s,
            span_s: pattern.span_s,
        }
    }

    #[inline]
    fn steps(&self, run: usize) -> impl Iterator<Item = RunStep> {
        let pattern = self.runs[run].1 as usize;
        let range = self.patterns[pattern].first_step as usize
            ..self.patterns[pattern + 1].first_step as usize;
        self.steps[range].iter().map(|step| RunStep {
            from_stop_index: step.from & !STEP_FLAG,
            to_stop_index: step.to & !STEP_FLAG,
            pickup_allowed: step.from & STEP_FLAG != 0,
            drop_off_allowed: step.to & STEP_FLAG != 0,
            departure_offset_s: step.departure_offset_s,
            arrival_offset_s: step.arrival_offset_s,
        })
    }
}

/// Connection indexes grouped by run in run order, keeping bundle order
/// inside each run. Dense run numbering uses a counting sort.
fn order_by_run(connections: &[TransitConnection]) -> Vec<u32> {
    let run_count = connections
        .iter()
        .map(|connection| connection.run_index as usize + 1)
        .max()
        .unwrap_or_default();
    if run_count > connections.len().saturating_mul(4).max(1024) {
        let mut order = (0..connections.len() as u32).collect::<Vec<_>>();
        order.sort_by_key(|index| connections[*index as usize].run_index);
        return order;
    }
    let mut next_slot = vec![0_u32; run_count + 1];
    for connection in connections {
        next_slot[connection.run_index as usize + 1] += 1;
    }
    for run in 1..next_slot.len() {
        next_slot[run] += next_slot[run - 1];
    }
    let mut order = vec![0_u32; connections.len()];
    for (index, connection) in connections.iter().enumerate() {
        let slot = &mut next_slot[connection.run_index as usize];
        order[*slot as usize] = index as u32;
        *slot += 1;
    }
    order
}

fn zigzag(value: i64) -> u64 {
    ((value << 1) ^ (value >> 63)) as u64
}

fn unzigzag(value: u64) -> i64 {
    ((value >> 1) as i64) ^ -((value & 1) as i64)
}

fn put_varint(out: &mut Vec<u8>, mut value: u64) {
    while value >= 0x80 {
        out.push((value as u8) | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl Cursor<'_> {
    fn varint(&mut self) -> Result<u64> {
        let mut value = 0_u64;
        for shift in (0..64).step_by(7) {
            let byte = *self
                .bytes
                .get(self.offset)
                .ok_or_else(|| anyhow!("connection section is truncated"))?;
            self.offset += 1;
            value |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(value);
            }
        }
        bail!("connection section has an overlong varint")
    }

    fn u32(&mut self) -> Result<u32> {
        Ok(u32::try_from(self.varint()?)?)
    }

    /// Element counts: each element takes at least one byte, so a count
    /// larger than the section cannot be genuine.
    fn length(&mut self) -> Result<usize> {
        let length = usize::try_from(self.varint()?)?;
        ensure!(
            length <= self.bytes.len(),
            "connection section declares an impossible length"
        );
        Ok(length)
    }
}

#[cfg(test)]
mod tests;
