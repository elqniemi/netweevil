//! The kept rows of `stop_times.txt` in compact form, and the connections
//! they produce.
//!
//! Rows take 16 bytes each and sit in fixed blocks, so collecting them never
//! copies what is already there. A table that keeps the rows of each trip
//! together gives one segment for each trip. Rows of a trip that comes back
//! later go in another segment and are joined at the end.

use std::collections::HashMap;

use anyhow::{Context, Result, bail, ensure};

use crate::expand::{RunHead, RunSource, RunStep, expand_runs};
use crate::gtfs::{StopTimeRow, interpolate_stop_times};
use crate::model::{TransitConnection, TransitTrip};
use crate::run_details::{RunDetailsBuilder, TransitFrequencyStarts};

/// Marks a trip or a stop that the import does not have.
pub(crate) const UNKNOWN: u32 = u32::MAX;

const BLOCK_ROWS: usize = 1 << 16;

const HAS_ARRIVAL: u32 = 1 << 28;
const HAS_DEPARTURE: u32 = 1 << 29;
const PICKUP: u32 = 1 << 30;
const DROP_OFF: u32 = 1 << 31;
const STOP_MASK: u32 = HAS_ARRIVAL - 1;

#[derive(Clone, Copy)]
struct PackedRow {
    /// Stop index, and the flags in the top four bits.
    stop: u32,
    sequence: u32,
    arrival_s: u32,
    departure_s: u32,
}

impl PackedRow {
    fn pack(row: &StopTimeRow) -> Self {
        let flag = |set: bool, bit: u32| if set { bit } else { 0 };
        Self {
            stop: row.stop_index
                | flag(row.arrival_s.is_some(), HAS_ARRIVAL)
                | flag(row.departure_s.is_some(), HAS_DEPARTURE)
                | flag(row.pickup_allowed, PICKUP)
                | flag(row.drop_off_allowed, DROP_OFF),
            sequence: row.sequence,
            arrival_s: row.arrival_s.unwrap_or_default(),
            departure_s: row.departure_s.unwrap_or_default(),
        }
    }

    fn unpack(self) -> StopTimeRow {
        StopTimeRow {
            stop_index: self.stop & STOP_MASK,
            sequence: self.sequence,
            arrival_s: (self.stop & HAS_ARRIVAL != 0).then_some(self.arrival_s),
            departure_s: (self.stop & HAS_DEPARTURE != 0).then_some(self.departure_s),
            pickup_allowed: self.stop & PICKUP != 0,
            drop_off_allowed: self.stop & DROP_OFF != 0,
        }
    }
}

/// Adjacent rows of one trip.
#[derive(Clone, Copy, Default)]
struct Segment {
    trip: u32,
    block: u32,
    start: u32,
    length: u32,
}

/// Rows by trip, in file order.
#[derive(Default)]
pub(crate) struct StopTimes {
    blocks: Vec<Vec<PackedRow>>,
    segments: Vec<Segment>,
}

impl StopTimes {
    /// Adds a row of trip `trip`. `row.stop_index` must be below 2^28.
    pub(crate) fn push(&mut self, trip: u32, row: &StopTimeRow) -> Result<()> {
        ensure!(
            row.stop_index <= STOP_MASK,
            "GTFS feed has too many stops for the importer"
        );
        self.push_packed(trip, PackedRow::pack(row));
        Ok(())
    }

    fn push_packed(&mut self, trip: u32, row: PackedRow) {
        let full = self
            .blocks
            .last()
            .is_none_or(|block| block.len() == block.capacity());
        if full {
            self.blocks.push(Vec::with_capacity(BLOCK_ROWS));
        }
        let block_index = self.blocks.len() as u32 - 1;
        let block = &mut self.blocks[block_index as usize];
        match self.segments.last_mut() {
            Some(segment) if !full && segment.trip == trip => segment.length += 1,
            _ => self.segments.push(Segment {
                trip,
                block: block_index,
                start: block.len() as u32,
                length: 1,
            }),
        }
        block.push(row);
    }

    /// Replaces the trip and stop numbers the rows were collected with.
    /// Rows of an `UNKNOWN` trip or stop are dropped.
    pub(crate) fn renumber(self, trips: &[u32], stops: &[u32]) -> Result<Self> {
        ensure!(
            stops
                .iter()
                .all(|stop| *stop == UNKNOWN || *stop <= STOP_MASK),
            "GTFS feed has too many stops for the importer"
        );
        let Self {
            mut blocks,
            mut segments,
        } = self;
        segments.retain_mut(|segment| {
            let trip = trips[segment.trip as usize];
            if trip == UNKNOWN {
                return false;
            }
            segment.trip = trip;
            let rows = &mut blocks[segment.block as usize][segment.start as usize..]
                [..segment.length as usize];
            let mut kept = 0;
            for index in 0..rows.len() {
                let mut row = rows[index];
                let stop = stops[(row.stop & STOP_MASK) as usize];
                if stop != UNKNOWN {
                    row.stop = (row.stop & !STOP_MASK) | stop;
                    rows[kept] = row;
                    kept += 1;
                }
            }
            segment.length = kept as u32;
            kept > 0
        });
        Ok(Self { blocks, segments })
    }

    fn rows(&self, segment: Segment) -> &[PackedRow] {
        &self.blocks[segment.block as usize][segment.start as usize..][..segment.length as usize]
    }

    /// Joins the rows of each trip, sorts them by `stop_sequence` and fills
    /// blank times. `runs_on_dates` is false for a trip without any run.
    fn into_schedule(
        mut self,
        trips: &[TransitTrip],
        runs_on_dates: impl Fn(u32) -> bool,
    ) -> Result<Schedule> {
        let mut first = vec![Segment::default(); trips.len()];
        let mut later = HashMap::<u32, Vec<Segment>>::new();
        for segment in std::mem::take(&mut self.segments) {
            let slot = &mut first[segment.trip as usize];
            if slot.length == 0 {
                *slot = segment;
            } else {
                later.entry(segment.trip).or_default().push(segment);
            }
        }
        let mut rows = Vec::<StopTimeRow>::new();
        let mut spans = vec![0_u32; trips.len()];
        for (trip_index, trip) in trips.iter().enumerate() {
            let segment = first[trip_index];
            if segment.length == 0 {
                continue;
            }
            rows.clear();
            rows.extend(self.rows(segment).iter().map(|row| row.unpack()));
            let joined = later.remove(&(trip_index as u32));
            for segment in joined.iter().flatten() {
                rows.extend(self.rows(*segment).iter().map(|row| row.unpack()));
            }
            rows.sort_by_key(|row| row.sequence);
            interpolate_stop_times(&trip.trip_id, &mut rows)?;
            let anchor_s = rows[0].departure_s.unwrap_or_default();
            for pair in rows.windows(2) {
                let departure_s = pair[0].departure_s.unwrap_or_default();
                if pair[1].arrival_s.unwrap_or_default() < departure_s
                    && runs_on_dates(trip_index as u32)
                {
                    bail!("GTFS trip '{}' has decreasing stop times", trip.trip_id);
                }
                let span = &mut spans[trip_index];
                *span = (*span).max(departure_s.saturating_sub(anchor_s));
            }
            if joined.is_some() {
                first[trip_index] = self.store_joined(trip_index as u32, &rows);
            } else {
                let stored = &mut self.blocks[segment.block as usize][segment.start as usize..]
                    [..segment.length as usize];
                for (stored, row) in stored.iter_mut().zip(&rows) {
                    *stored = PackedRow::pack(row);
                }
            }
        }
        Ok(Schedule {
            blocks: self.blocks,
            trips: first,
            spans,
        })
    }

    /// Stores the joined rows of a trip in one piece.
    fn store_joined(&mut self, trip: u32, rows: &[StopTimeRow]) -> Segment {
        let fits = self
            .blocks
            .last()
            .is_some_and(|block| block.capacity() - block.len() >= rows.len());
        if !fits {
            self.blocks
                .push(Vec::with_capacity(rows.len().max(BLOCK_ROWS)));
        }
        let block_index = self.blocks.len() - 1;
        let block = &mut self.blocks[block_index];
        let start = block.len() as u32;
        block.extend(rows.iter().map(PackedRow::pack));
        Segment {
            trip,
            block: block_index as u32,
            start,
            length: rows.len() as u32,
        }
    }
}

/// The rows of each trip in visiting order, with all times filled.
struct Schedule {
    blocks: Vec<Vec<PackedRow>>,
    trips: Vec<Segment>,
    /// The largest departure of each trip, from its first departure.
    spans: Vec<u32>,
}

impl Schedule {
    fn rows(&self, trip: u32) -> &[PackedRow] {
        let segment = self.trips[trip as usize];
        if segment.length == 0 {
            return &[];
        }
        &self.blocks[segment.block as usize][segment.start as usize..][..segment.length as usize]
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct FrequencyWindow {
    pub(crate) start_s: u32,
    pub(crate) end_s: u32,
    pub(crate) headway_s: u32,
    /// `exact_times=1`: the departures are a schedule.
    pub(crate) exact: bool,
}

/// The vehicle runs of the import window: `(trip, first departure)`, numbered
/// by trip, then service date, then departure.
struct TripRuns<'a> {
    schedule: &'a Schedule,
    trips: &'a [TransitTrip],
    runs: Vec<(u32, u32)>,
}

impl RunSource for TripRuns<'_> {
    fn run_count(&self) -> usize {
        self.runs.len()
    }

    #[inline]
    fn head(&self, run: usize) -> RunHead {
        let (trip_index, base_s) = self.runs[run];
        RunHead {
            run_index: run as u32,
            trip_index,
            route_index: self.trips[trip_index as usize].route_index,
            base_s,
            span_s: self.schedule.spans[trip_index as usize],
        }
    }

    #[inline]
    fn steps(&self, run: usize) -> impl Iterator<Item = RunStep> {
        let rows = self.schedule.rows(self.runs[run].0);
        let anchor_s = rows.first().map_or(0, |row| row.departure_s);
        rows.windows(2).map(move |pair| RunStep {
            from_stop_index: pair[0].stop & STOP_MASK,
            to_stop_index: pair[1].stop & STOP_MASK,
            pickup_allowed: pair[0].stop & PICKUP != 0,
            drop_off_allowed: pair[1].stop & DROP_OFF != 0,
            departure_offset_s: pair[0].departure_s.saturating_sub(anchor_s),
            arrival_offset_s: pair[1].arrival_s.saturating_sub(anchor_s),
        })
    }
}

/// Records the dates, calls and starts of each trip, numbering the runs as
/// [`build_connections`] does.
fn collect_details(
    schedule: &Schedule,
    trip_dates: &[&[u32]],
    frequency_windows: &HashMap<u32, Vec<FrequencyWindow>>,
    details: &mut RunDetailsBuilder,
) {
    let mut first_run = 0_u32;
    let mut calls = Vec::new();
    for (trip, dates) in trip_dates.iter().enumerate() {
        let rows = schedule.rows(trip as u32);
        calls.clear();
        calls.extend(rows.iter().map(|row| row.sequence));
        let starts = frequency_windows.get(&(trip as u32)).map(|windows| {
            let departures = windows.iter().flat_map(|window| {
                (window.start_s..window.end_s)
                    .step_by(window.headway_s as usize)
                    .map(|start_s| (start_s, window.headway_s))
            });
            TransitFrequencyStarts {
                departures: departures.collect(),
                exact: windows.iter().all(|window| window.exact),
            }
        });
        let run_count = if rows.is_empty() {
            0
        } else {
            dates.len() * starts.as_ref().map_or(1, |starts| starts.departures.len())
        };
        let (first_stop, first_departure_s) = rows
            .first()
            .map_or((0, 0), |row| (row.stop & STOP_MASK, row.departure_s));
        details.push(
            first_run,
            dates,
            &calls,
            first_stop,
            first_departure_s,
            starts,
        );
        first_run += run_count as u32;
    }
}

/// The connections of every run in the import window, in bundle order.
/// `trip_dates` has the offsets of the service dates of each trip.
pub(crate) fn build_connections(
    stop_times: StopTimes,
    trips: &[TransitTrip],
    trip_dates: &[&[u32]],
    frequency_windows: &HashMap<u32, Vec<FrequencyWindow>>,
    service_day_offsets_s: &[u32],
    details: Option<&mut RunDetailsBuilder>,
) -> Result<Vec<TransitConnection>> {
    let schedule = stop_times.into_schedule(trips, |trip| !trip_dates[trip as usize].is_empty())?;
    let starts_of = |trip: u32, anchor_s: u32| {
        let windows = frequency_windows.get(&trip);
        let repeated = windows
            .into_iter()
            .flatten()
            .flat_map(|window| (window.start_s..window.end_s).step_by(window.headway_s as usize));
        repeated.chain(windows.is_none().then_some(anchor_s))
    };

    let (mut run_count, mut connection_count) = (0_usize, 0_usize);
    for (trip, dates) in trip_dates.iter().enumerate() {
        let rows = schedule.rows(trip as u32);
        if rows.is_empty() {
            continue;
        }
        let runs = dates.len() * starts_of(trip as u32, 0).count();
        run_count += runs;
        connection_count += runs * (rows.len() - 1);
    }
    u32::try_from(run_count).context("GTFS has too many vehicle runs")?;

    if let Some(details) = details {
        collect_details(&schedule, trip_dates, frequency_windows, details);
    }
    let mut runs = Vec::with_capacity(run_count);
    for (trip, dates) in trip_dates.iter().enumerate() {
        let trip = trip as u32;
        let Some(first) = schedule.rows(trip).first() else {
            continue;
        };
        for &date in *dates {
            let day_s = service_day_offsets_s[date as usize];
            runs.extend(
                starts_of(trip, first.departure_s)
                    .map(|start_s| (trip, day_s.saturating_add(start_s))),
            );
        }
    }
    Ok(expand_runs(
        &TripRuns {
            schedule: &schedule,
            trips,
            runs,
        },
        connection_count,
    ))
}
