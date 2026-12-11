//! Filters a GTFS feed to a region, a service window, agencies, route types
//! and routes, and keeps the tables of the feed consistent.
//!
//! The filter reads each table as a stream and holds ids in memory, not rows.
//! `stop_times.txt` is read one time when the rows of each trip are adjacent,
//! which is the usual layout. The result goes to a GTFS zip
//! ([`clip_gtfs`]) or straight into the importer ([`import_gtfs_clipped`]).

use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufWriter, Read, Write};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail, ensure};
use csv::{ByteRecord, StringRecord};
use serde::{Deserialize, Serialize};
use time::Date;

use crate::feed::{GtfsFeed, GtfsFiles};
use crate::gtfs::{
    FilteredStopTimes, FilteredTables, ShapeColumns, ShapeRows, StopTimeRow, build_bundle,
    interpolate_stop_times, parse_gtfs_date, parse_iso_date,
};
use crate::model::{TransitBundle, TransitImportOptions};
use crate::region::GtfsRegion;

/// Which stop times of a trip stay when the trip calls in the region.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GtfsTripPolicy {
    /// From the first call in the region to the last call in the region, with
    /// the calls outside the region that lie between them, and
    /// `outside_stops` more calls on each side.
    #[default]
    Touching,
    /// Only the calls in the region.
    Inside,
    /// All calls of the trip.
    Whole,
}

impl GtfsTripPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Touching => "touching",
            Self::Inside => "inside",
            Self::Whole => "whole",
        }
    }
}

/// The margin around a region when the caller gives none, in metres.
pub const DEFAULT_CLIP_BUFFER_M: f64 = 2000.0;
/// The calls kept outside the region on each side of a `touching` trip.
pub const DEFAULT_CLIP_OUTSIDE_STOPS: u32 = 1;

#[derive(Debug, Clone)]
pub struct GtfsClipOptions {
    /// Keep the trips that call in this region. `None` keeps all trips that
    /// pass the other filters.
    pub region: Option<GtfsRegion>,
    pub trips: GtfsTripPolicy,
    /// Calls kept outside the region on each side; `touching` only.
    pub outside_stops: u32,
    /// First day of the service window, `YYYY-MM-DD`. With `service_days`,
    /// only services that run in the window stay and the calendars are cut
    /// to the window.
    pub service_start_date: Option<String>,
    pub service_days: Option<u32>,
    /// `agency_id` values to keep; empty keeps all.
    pub agencies: Vec<String>,
    /// GTFS `route_type` values to keep; empty keeps all.
    pub route_types: Vec<u32>,
    /// `route_id` values to keep; empty keeps all.
    pub routes: Vec<String>,
    /// `agency_name` values to keep; empty keeps all. A name that the feed
    /// does not have gives a note and not an error, here and below: a feed
    /// catalogue names agencies of an earlier edition.
    pub keep_agency_names: Vec<String>,
    /// `agency_name` values to leave out.
    pub drop_agency_names: Vec<String>,
    /// Leaves out `shapes.txt` and the references to it.
    pub drop_shapes: bool,
    /// Continues the services that run until the last date of `calendar.txt`
    /// to the end of the service window. This makes up service days that the
    /// publisher does not give.
    pub extend_calendar: bool,
}

impl Default for GtfsClipOptions {
    fn default() -> Self {
        Self {
            region: None,
            trips: GtfsTripPolicy::default(),
            outside_stops: DEFAULT_CLIP_OUTSIDE_STOPS,
            service_start_date: None,
            service_days: None,
            agencies: Vec::new(),
            route_types: Vec::new(),
            routes: Vec::new(),
            keep_agency_names: Vec::new(),
            drop_agency_names: Vec::new(),
            drop_shapes: false,
            extend_calendar: false,
        }
    }
}

/// Rows read and rows kept of one GTFS file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GtfsClipTable {
    pub file: String,
    pub rows: u64,
    pub kept: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct GtfsClipReport {
    pub trips: GtfsTripPolicy,
    pub outside_stops: u32,
    /// Margin of the region in metres; absent without a region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub buffer_m: Option<f64>,
    /// Stops and platforms (`location_type` 0) in the region.
    pub stops_in_region: u64,
    /// Kept trips that lost one or more stop times.
    pub trips_shortened: u64,
    /// Kept shapes that lost points.
    pub shapes_shortened: u64,
    /// How many times the filter read `stop_times.txt`.
    pub stop_times_passes: u32,
    pub tables: Vec<GtfsClipTable>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<String>,
}

impl GtfsClipReport {
    pub fn table(&self, file: &str) -> Option<&GtfsClipTable> {
        self.tables.iter().find(|table| table.file == file)
    }
}

/// Writes the filtered feed to a GTFS zip file.
pub fn clip_gtfs(
    source: impl AsRef<Path>,
    target: impl AsRef<Path>,
    options: &GtfsClipOptions,
) -> Result<GtfsClipReport> {
    let (source, target) = (source.as_ref(), target.as_ref());
    if let (Ok(a), Ok(b)) = (fs::canonicalize(source), fs::canonicalize(target)) {
        ensure!(a != b, "the output file is the input file");
    }
    if let Some(parent) = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating directory {}", parent.display()))?;
    }
    let file = File::create(target).with_context(|| format!("creating {}", target.display()))?;
    let mut sink = ZipSink {
        writer: Some(zip::ZipWriter::new(BufWriter::with_capacity(1 << 20, file))),
        table: None,
    };
    let result = run(source, options, &mut sink).and_then(|report| {
        let mut writer = sink
            .writer
            .take()
            .context("a table of the GTFS zip is still open")?
            .finish()
            .context("finishing the GTFS zip")?;
        writer.flush()?;
        Ok(report)
    });
    if result.is_err() {
        let _ = fs::remove_file(target);
    }
    result
}

/// Imports the filtered feed. The service window of the import is also the
/// service window of the filter.
pub fn import_gtfs_clipped(
    path: impl AsRef<Path>,
    options: TransitImportOptions,
    clip: &GtfsClipOptions,
) -> Result<(TransitBundle, GtfsClipReport)> {
    let mut clip = clip.clone();
    clip.service_start_date = Some(options.service_start_date.clone());
    clip.service_days = Some(options.service_days);
    let mut sink = ImportSink::default();
    let report = run(path.as_ref(), &clip, &mut sink)?;
    let mut bundle = build_bundle(GtfsFeed::Memory(sink.files), sink.filtered, options)?;
    bundle.import_diagnostics.push(report.summary());
    Ok((bundle, report))
}

impl GtfsClipReport {
    /// One line for the import notes of a feed.
    pub fn summary(&self) -> String {
        let count = |file: &str| {
            self.table(file)
                .map_or((0, 0), |table| (table.kept, table.rows))
        };
        let (stops, all_stops) = count("stops.txt");
        let (trips, all_trips) = count("trips.txt");
        let (stop_times, all_stop_times) = count("stop_times.txt");
        let mut text = format!(
            "GTFS filter kept {stops} of {all_stops} stops, {trips} of {all_trips} trips and \
             {stop_times} of {all_stop_times} stop times"
        );
        if let Some(buffer_m) = self.buffer_m {
            text.push_str(&format!(
                " (trips {}, margin {buffer_m:.0} m, {} trips shortened)",
                self.trips.as_str(),
                self.trips_shortened
            ));
        }
        text
    }
}

// --- Input and output --------------------------------------------------------

const REQUIRED: [&str; 5] = [
    "agency.txt",
    "stops.txt",
    "routes.txt",
    "trips.txt",
    "stop_times.txt",
];

/// A file of this size gets a zip64 entry. The output of the filter is at
/// most a little larger than its input.
const LARGE_FILE_BYTES: u64 = 1 << 30;

trait Sink {
    /// False when nothing reads the file later, so the filter can skip it.
    fn wants(&self, name: &str) -> bool;
    /// Starts a table. `large` is true for a file that can pass the 4 GiB
    /// limit of a plain zip entry.
    fn begin(&mut self, name: &str, header: &ByteRecord, large: bool) -> Result<()>;
    fn row(&mut self, record: &ByteRecord) -> Result<()>;
    fn end(&mut self) -> Result<()>;
    /// Drops the table that `begin` started.
    fn abort(&mut self) -> Result<()>;
    /// Takes over a whole file as it is.
    fn copy(&mut self, name: &str, read: &mut dyn Read, large: bool) -> Result<()>;
}

type ZipOut = zip::ZipWriter<BufWriter<File>>;

struct ZipSink {
    /// The archive between two files; inside `table` while one is open.
    writer: Option<ZipOut>,
    table: Option<csv::Writer<ZipOut>>,
}

impl ZipSink {
    fn between_files(&mut self) -> Result<&mut ZipOut> {
        self.writer
            .as_mut()
            .context("a table of the GTFS zip is still open")
    }

    fn start_file(&mut self, name: &str, large: bool) -> Result<()> {
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(large);
        self.between_files()?
            .start_file(name, options)
            .with_context(|| format!("adding {name} to the GTFS zip"))
    }

    fn open_table(&mut self) -> Result<&mut csv::Writer<ZipOut>> {
        self.table
            .as_mut()
            .context("no table of the GTFS zip is open")
    }
}

impl Sink for ZipSink {
    fn wants(&self, _name: &str) -> bool {
        true
    }

    fn begin(&mut self, name: &str, header: &ByteRecord, large: bool) -> Result<()> {
        self.start_file(name, large)?;
        self.table = self
            .writer
            .take()
            .map(|writer| csv::WriterBuilder::new().flexible(true).from_writer(writer));
        self.row(header)
    }

    fn row(&mut self, record: &ByteRecord) -> Result<()> {
        Ok(self.open_table()?.write_byte_record(record)?)
    }

    fn end(&mut self) -> Result<()> {
        self.open_table()?.flush()?;
        self.writer = self
            .table
            .take()
            .map(|table| table.into_inner().map_err(|error| error.into_error()))
            .transpose()?;
        Ok(())
    }

    fn abort(&mut self) -> Result<()> {
        self.end()?;
        self.between_files()?
            .abort_file()
            .context("dropping a GTFS zip entry")
    }

    fn copy(&mut self, name: &str, read: &mut dyn Read, large: bool) -> Result<()> {
        self.start_file(name, large)?;
        std::io::copy(read, self.between_files()?)?;
        Ok(())
    }
}

/// Keeps the files that the importer reads: the two tables that grow with the
/// feed in the form the importer needs, and the others as text.
#[derive(Default)]
struct ImportSink {
    files: GtfsFiles,
    filtered: FilteredTables,
    open: Option<OpenTable>,
    /// The current row as text.
    record: StringRecord,
}

struct OpenTable {
    name: &'static str,
    columns: usize,
    rows: OpenRows,
}

enum OpenRows {
    StopTimes(crate::gtfs::StopTimeColumns, FilteredStopTimes),
    Shapes(ShapeColumns, ShapeRows),
    Text(csv::Writer<Vec<u8>>),
}

fn imported_name(name: &str) -> Result<&'static str> {
    GtfsFiles::names()
        .into_iter()
        .find(|candidate| *candidate == name)
        .ok_or_else(|| anyhow!("the importer does not read {name}"))
}

fn utf8_table(name: &str, bytes: Vec<u8>) -> Result<String> {
    String::from_utf8(bytes).with_context(|| format!("{name} is not UTF-8"))
}

impl Sink for ImportSink {
    fn wants(&self, name: &str) -> bool {
        GtfsFiles::names().contains(&name)
    }

    fn begin(&mut self, name: &str, header: &ByteRecord, _large: bool) -> Result<()> {
        let name = imported_name(name)?;
        let text_header = || {
            StringRecord::from_byte_record(header.clone())
                .map_err(|_| anyhow!("{name} is not UTF-8"))
        };
        let rows = match name {
            "stop_times.txt" => OpenRows::StopTimes(
                crate::gtfs::StopTimeColumns::find(&text_header()?)?,
                FilteredStopTimes::default(),
            ),
            "shapes.txt" => {
                OpenRows::Shapes(ShapeColumns::find(&text_header()?)?, ShapeRows::default())
            }
            _ => {
                let mut writer = csv::WriterBuilder::new()
                    .flexible(true)
                    .from_writer(Vec::new());
                writer.write_byte_record(header)?;
                OpenRows::Text(writer)
            }
        };
        self.open = Some(OpenTable {
            name,
            columns: header.len(),
            rows,
        });
        Ok(())
    }

    fn row(&mut self, record: &ByteRecord) -> Result<()> {
        let table = self.open.as_mut().context("no table is open")?;
        if let OpenRows::Text(writer) = &mut table.rows {
            return Ok(writer.write_byte_record(record)?);
        }
        ensure!(
            record.len() == table.columns,
            "{} has a row with {} fields, but the header has {}",
            table.name,
            record.len(),
            table.columns
        );
        self.record.clear();
        for field in record {
            self.record.push_field(
                std::str::from_utf8(field)
                    .with_context(|| format!("{} is not UTF-8", table.name))?,
            );
        }
        match &mut table.rows {
            OpenRows::StopTimes(columns, rows) => rows.push(columns, &self.record),
            OpenRows::Shapes(columns, rows) => rows.push(columns, &self.record),
            OpenRows::Text(_) => Ok(()),
        }
    }

    fn end(&mut self) -> Result<()> {
        let table = self.open.take().context("no table is open")?;
        match table.rows {
            OpenRows::StopTimes(_, rows) => self.filtered.stop_times = Some(rows),
            OpenRows::Shapes(_, rows) => self.filtered.shapes = Some(rows),
            OpenRows::Text(writer) => {
                let bytes = writer.into_inner().map_err(|error| error.into_error())?;
                self.files
                    .insert(table.name, utf8_table(table.name, bytes)?);
            }
        }
        Ok(())
    }

    fn abort(&mut self) -> Result<()> {
        self.open = None;
        Ok(())
    }

    fn copy(&mut self, name: &str, read: &mut dyn Read, _large: bool) -> Result<()> {
        let mut bytes = Vec::new();
        read.read_to_end(&mut bytes)?;
        self.files
            .insert(imported_name(name)?, utf8_table(name, bytes)?);
        Ok(())
    }
}

/// A GTFS table read as a stream. Columns are found by name; a missing
/// column, or a short row, reads as an empty field.
struct Table<'a> {
    reader: csv::Reader<Box<dyn Read + 'a>>,
    names: Vec<Vec<u8>>,
    name: String,
}

impl<'a> Table<'a> {
    fn open(source: &'a mut GtfsFeed, name: &str) -> Result<Option<Self>> {
        let Some(read) = source.read(name)? else {
            return Ok(None);
        };
        let mut reader = csv::ReaderBuilder::new()
            .flexible(true)
            .buffer_capacity(1 << 20)
            .from_reader(read);
        let names = reader
            .byte_headers()
            .with_context(|| format!("reading the header of {name}"))?
            .iter()
            .enumerate()
            .map(|(index, header)| {
                let header = if index == 0 {
                    header.strip_prefix(b"\xef\xbb\xbf").unwrap_or(header)
                } else {
                    header
                };
                header.trim_ascii().to_vec()
            })
            .collect();
        Ok(Some(Self {
            reader,
            names,
            name: name.to_string(),
        }))
    }

    fn col(&self, name: &str) -> Option<usize> {
        self.names
            .iter()
            .position(|candidate| candidate == name.as_bytes())
    }

    fn need(&self, name: &str) -> Result<usize> {
        self.col(name)
            .ok_or_else(|| anyhow!("{} has no column '{name}'", self.name))
    }

    fn header(&self) -> ByteRecord {
        self.names.iter().collect()
    }

    fn next(&mut self, record: &mut ByteRecord) -> Result<bool> {
        self.reader
            .read_byte_record(record)
            .with_context(|| format!("reading {}", self.name))
    }
}

fn field(record: &ByteRecord, column: Option<usize>) -> &[u8] {
    column
        .and_then(|index| record.get(index))
        .unwrap_or_default()
}

/// The record with some fields replaced.
fn replaced(record: &ByteRecord, changes: &[(Option<usize>, &[u8])]) -> ByteRecord {
    let mut out = ByteRecord::with_capacity(record.as_slice().len() + 16, record.len());
    for (index, value) in record.iter().enumerate() {
        let change = changes
            .iter()
            .find(|(column, _)| *column == Some(index))
            .map(|(_, value)| *value);
        out.push_field(change.unwrap_or(value));
    }
    out
}

struct Io<'a> {
    source: GtfsFeed,
    sink: &'a mut dyn Sink,
    report: GtfsClipReport,
    handled: HashSet<String>,
}

impl Io<'_> {
    fn large(&mut self, name: &str) -> bool {
        self.source.size(name) >= LARGE_FILE_BYTES
    }

    fn count(&mut self, file: &str, rows: u64, kept: u64) {
        self.report.tables.push(GtfsClipTable {
            file: file.to_string(),
            rows,
            kept,
        });
    }

    /// Reads a table without writing it. `row` sees each record.
    fn scan(&mut self, name: &str, row: impl FnOnce(&mut Table<'_>) -> Result<()>) -> Result<()> {
        match Table::open(&mut self.source, name)? {
            Some(mut table) => row(&mut table),
            None => Ok(()),
        }
    }

    /// Copies the rows of a table for which `keep` returns true. `keep` can
    /// change the record. `setup` finds the columns. A table that keeps no
    /// row is left out, unless GTFS requires the file.
    fn rewrite<C>(
        &mut self,
        name: &str,
        setup: impl FnOnce(&Table<'_>) -> Result<C>,
        mut keep: impl FnMut(&C, &mut ByteRecord) -> Result<bool>,
    ) -> Result<()> {
        self.handled.insert(name.to_string());
        if !self.sink.wants(name) {
            return Ok(());
        }
        let large = self.large(name);
        let Some(mut table) = Table::open(&mut self.source, name)? else {
            return Ok(());
        };
        let columns = setup(&table)?;
        self.sink.begin(name, &table.header(), large)?;
        let (mut rows, mut kept) = (0_u64, 0_u64);
        let mut record = ByteRecord::new();
        while table.next(&mut record)? {
            rows += 1;
            if keep(&columns, &mut record)? {
                self.sink.row(&record)?;
                kept += 1;
            }
        }
        drop(table);
        if kept == 0 && !REQUIRED.contains(&name) {
            self.sink.abort()?;
        } else {
            self.sink.end()?;
        }
        self.count(name, rows, kept);
        Ok(())
    }
}

// --- Ids and feed state ------------------------------------------------------

type Id = Box<[u8]>;
const NONE: u32 = u32::MAX;

/// Dense indexes for ids, in first-seen order.
#[derive(Default)]
struct Interner {
    by_id: HashMap<Id, u32>,
}

impl Interner {
    fn intern(&mut self, id: &[u8]) -> u32 {
        if let Some(index) = self.by_id.get(id) {
            return *index;
        }
        let index = self.by_id.len() as u32;
        self.by_id.insert(id.into(), index);
        index
    }

    fn get(&self, id: &[u8]) -> Option<u32> {
        self.by_id.get(id).copied()
    }

    fn len(&self) -> usize {
        self.by_id.len()
    }
}

#[derive(Default)]
struct Stops {
    ids: Interner,
    in_region: Vec<bool>,
    /// `location_type` 0 or blank: the rows that stop times can use.
    platform: Vec<bool>,
    location_type: Vec<u8>,
    parent: Vec<u32>,
    position: Vec<[f64; 2]>,
    /// A kept stop time calls here.
    used: Vec<bool>,
    kept: Vec<bool>,
}

impl Stops {
    fn is_kept(&self, id: &[u8]) -> bool {
        self.ids
            .get(id)
            .is_some_and(|index| self.kept[index as usize])
    }
}

const SEEN: u8 = 1;
const KEPT: u8 = 2;
const MODIFIED: u8 = 4;
const HAS_FREQUENCY: u8 = 8;
const WANT_SEQUENCE_MAP: u8 = 16;

struct TripState {
    route: u32,
    service: u32,
    shape: u32,
    flags: u8,
}

#[derive(Default)]
struct Trips {
    by_id: HashMap<Id, TripState>,
    routes: Interner,
    services: Interner,
    shapes: Interner,
}

impl Trips {
    fn is_kept(&self, id: &[u8]) -> bool {
        self.by_id
            .get(id)
            .is_some_and(|trip| trip.flags & KEPT != 0)
    }
}

/// The part of a shape that the kept trips use.
#[derive(Default, Clone)]
struct ShapeNeed {
    used: bool,
    whole: bool,
    /// False when a shortened trip has no `shape_dist_traveled`.
    no_distance: bool,
    distance: Option<(f64, f64)>,
    /// First and last kept stop of the shortened trips, and whether the trip
    /// lost calls before the first or after the last.
    spans: Vec<(u32, u32, bool, bool)>,
}

struct Window {
    start: Date,
    end: Date,
    days: u32,
}

impl Window {
    fn offset(&self, date: Date) -> Option<usize> {
        (date >= self.start && date <= self.end).then(|| (date - self.start).whole_days() as usize)
    }
}

fn gtfs_date(raw: &[u8]) -> Option<Date> {
    std::str::from_utf8(raw)
        .ok()
        .and_then(|text| parse_gtfs_date(text.trim()).ok())
}

fn format_gtfs_date(date: Date) -> String {
    format!(
        "{:04}{:02}{:02}",
        date.year(),
        u8::from(date.month()),
        date.day()
    )
}

/// `Ok(None)` for a blank field, `Err` for a field that is not a time.
fn gtfs_time(raw: &[u8]) -> std::result::Result<Option<u32>, ()> {
    let raw = raw.trim_ascii();
    if raw.is_empty() {
        return Ok(None);
    }
    let mut parts = raw.split(|byte| *byte == b':').map(|part| {
        std::str::from_utf8(part)
            .ok()
            .and_then(|text| text.parse::<u32>().ok())
    });
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some(Some(hours)), Some(Some(minutes)), Some(Some(seconds)), None)
            if minutes < 60 && seconds < 60 =>
        {
            hours
                .checked_mul(3600)
                .and_then(|value| value.checked_add(minutes * 60 + seconds))
                .map(Some)
                .ok_or(())
        }
        _ => Err(()),
    }
}

fn format_gtfs_time(seconds: u32) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

fn number(raw: &[u8]) -> Option<f64> {
    std::str::from_utf8(raw)
        .ok()
        .and_then(|text| text.trim().parse::<f64>().ok())
        .filter(|value| value.is_finite())
}

fn sequence(raw: &[u8]) -> u32 {
    std::str::from_utf8(raw)
        .ok()
        .and_then(|text| text.parse::<u32>().ok())
        .unwrap_or_default()
}

fn text(raw: &[u8]) -> String {
    String::from_utf8_lossy(raw).into_owned()
}

// --- The filter --------------------------------------------------------------

fn run(path: &Path, options: &GtfsClipOptions, sink: &mut dyn Sink) -> Result<GtfsClipReport> {
    let mut io = Io {
        source: GtfsFeed::open(path)?,
        sink,
        report: GtfsClipReport {
            trips: options.trips,
            outside_stops: options.outside_stops,
            buffer_m: options.region.as_ref().map(GtfsRegion::buffer_m),
            ..GtfsClipReport::default()
        },
        handled: HashSet::new(),
    };
    for name in REQUIRED {
        io.source.require(name)?;
    }
    let window = service_window(options)?;
    let mut stops = read_stops(&mut io, options.region.as_ref())?;
    let route_filter = read_route_filter(&mut io, options)?;
    let extended = match &window {
        Some(window) if options.extend_calendar => extended_calendar(&mut io, window)?,
        _ => None,
    };
    let active = match &window {
        Some(window) => Some(active_services(&mut io, window, extended)?),
        None => None,
    };
    let mut trips = read_trips(
        &mut io,
        route_filter.as_ref(),
        active.as_ref(),
        options.drop_shapes,
    )?;
    mark_trip_references(&mut io, &mut trips)?;

    let outcome = clip_stop_times(&mut io, options, &mut stops, &mut trips)?;
    let kept_trips = trips
        .by_id
        .values()
        .filter(|trip| trip.flags & KEPT != 0)
        .count();
    if kept_trips == 0 {
        bail!(
            "the filter keeps no trip: no trip of the feed{} passes the filters{}",
            if window.is_some() {
                " that runs in the service window"
            } else {
                ""
            },
            if options.region.is_some() {
                " and calls in the region"
            } else {
                ""
            }
        );
    }

    let mut route_kept = vec![false; trips.routes.len()];
    let mut service_kept = vec![false; trips.services.len()];
    for trip in trips.by_id.values().filter(|trip| trip.flags & KEPT != 0) {
        route_kept[trip.route as usize] = true;
        service_kept[trip.service as usize] = true;
    }
    keep_stop_structure(&mut stops);

    let stop_fields = write_stops(&mut io, &stops)?;
    write_trips(&mut io, &trips, options.drop_shapes)?;
    let route_fields = write_routes(&mut io, &trips, &route_kept)?;
    write_agencies(&mut io, &route_fields)?;
    write_calendars(&mut io, &trips, &service_kept, window.as_ref(), extended)?;
    if options.drop_shapes {
        io.handled.insert("shapes.txt".to_string());
    } else {
        write_shapes(&mut io, &trips, &stops, &outcome.shape_needs)?;
    }
    write_frequencies(&mut io, &trips, &outcome)?;
    write_transfers(&mut io, &trips, &stops, &route_kept)?;
    write_stations(&mut io, &stops, &stop_fields)?;
    write_fares(
        &mut io,
        &trips,
        &stops,
        &route_kept,
        &stop_fields,
        &route_fields,
    )?;
    write_texts(
        &mut io,
        &trips,
        &stops,
        &route_kept,
        &route_fields,
        &outcome,
        window.as_ref(),
    )?;
    copy_other_files(&mut io)?;
    io.report.trips_shortened = outcome.shortened;
    io.report.tables.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(io.report)
}

fn service_window(options: &GtfsClipOptions) -> Result<Option<Window>> {
    match (&options.service_start_date, options.service_days) {
        (None, None) => Ok(None),
        (Some(start), days) => {
            let days = days.unwrap_or(7);
            ensure!(days > 0, "service_days must be greater than zero");
            let start = parse_iso_date(start)?;
            Ok(Some(Window {
                start,
                end: start + time::Duration::days(i64::from(days) - 1),
                days,
            }))
        }
        (None, Some(_)) => bail!("service_days needs a service start date"),
    }
}

fn read_stops(io: &mut Io<'_>, region: Option<&GtfsRegion>) -> Result<Stops> {
    let mut stops = Stops::default();
    let mut parents = Vec::<Id>::new();
    io.scan("stops.txt", |table| {
        let id = table.need("stop_id")?;
        let (lat, lon) = (table.col("stop_lat"), table.col("stop_lon"));
        let location_type = table.col("location_type");
        let parent = table.col("parent_station");
        let mut record = ByteRecord::new();
        while table.next(&mut record)? {
            let stop_id = field(&record, Some(id));
            if stop_id.is_empty() || stops.ids.get(stop_id).is_some() {
                continue;
            }
            stops.ids.intern(stop_id);
            let kind = match field(&record, location_type).trim_ascii() {
                b"" | b"0" => 0,
                b"1" => 1,
                b"2" => 2,
                b"3" => 3,
                b"4" => 4,
                _ => u8::MAX,
            };
            let position = match (number(field(&record, lon)), number(field(&record, lat))) {
                (Some(lon), Some(lat)) => [lon, lat],
                _ => [f64::NAN; 2],
            };
            stops.platform.push(kind == 0);
            stops.location_type.push(kind);
            stops
                .in_region
                .push(region.is_none_or(|region| region.contains(position[0], position[1])));
            stops.position.push(position);
            parents.push(field(&record, parent).into());
        }
        Ok(())
    })?;
    stops.parent = parents
        .iter()
        .map(|parent| stops.ids.get(parent).unwrap_or(NONE))
        .collect();
    // A row without coordinates is where its parent is.
    for _ in 0..3 {
        for index in 0..stops.parent.len() {
            let parent = stops.parent[index];
            if parent != NONE && stops.position[index][0].is_nan() {
                stops.in_region[index] = stops.in_region[parent as usize];
            }
        }
    }
    stops.used = vec![false; stops.parent.len()];
    io.report.stops_in_region = stops
        .in_region
        .iter()
        .zip(&stops.platform)
        .filter(|(inside, platform)| **inside && **platform)
        .count() as u64;
    if region.is_some() && io.report.stops_in_region == 0 {
        bail!("no stop of the feed is in the region");
    }
    Ok(stops)
}

/// The routes that pass the agency, route type and route filters; `None`
/// when there is no such filter.
fn read_route_filter(io: &mut Io<'_>, options: &GtfsClipOptions) -> Result<Option<HashSet<Id>>> {
    if options.agencies.is_empty()
        && options.route_types.is_empty()
        && options.routes.is_empty()
        && options.keep_agency_names.is_empty()
        && options.drop_agency_names.is_empty()
    {
        return Ok(None);
    }
    let mut agencies = Vec::<Id>::new();
    let mut names = Vec::<String>::new();
    io.scan("agency.txt", |table| {
        let (id, name) = (table.col("agency_id"), table.col("agency_name"));
        let mut record = ByteRecord::new();
        while table.next(&mut record)? {
            agencies.push(field(&record, id).into());
            names.push(text(field(&record, name).trim_ascii()));
        }
        Ok(())
    })?;
    for (option, wanted) in [
        ("keep", &options.keep_agency_names),
        ("drop", &options.drop_agency_names),
    ] {
        let unknown = wanted
            .iter()
            .filter(|wanted| !names.iter().any(|name| name == wanted.trim()))
            .map(String::as_str)
            .collect::<Vec<_>>();
        if !unknown.is_empty() {
            io.report.notes.push(format!(
                "agency names to {option} that the feed does not have: {}",
                unknown.join(", ")
            ));
        }
    }
    let ids_of = |wanted: &[String]| {
        agencies
            .iter()
            .zip(&names)
            .filter(|(_, name)| wanted.iter().any(|wanted| wanted.trim() == *name))
            .map(|(id, _)| id.clone())
            .collect::<HashSet<_>>()
    };
    let keep_names = ids_of(&options.keep_agency_names);
    let drop_names = ids_of(&options.drop_agency_names);
    let unknown = options
        .agencies
        .iter()
        .filter(|wanted| !agencies.iter().any(|id| **id == *wanted.as_bytes()))
        .cloned()
        .collect::<Vec<_>>();
    if !unknown.is_empty() {
        bail!(
            "agency.txt has no agency_id {}; the feed has {}",
            unknown.join(", "),
            agencies
                .iter()
                .map(|id| text(id))
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    // A route without agency_id belongs to the only agency of the feed.
    let only_agency = (agencies.len() == 1).then(|| agencies[0].clone());
    let mut kept = HashSet::new();
    let mut seen = HashSet::<Id>::new();
    io.scan("routes.txt", |table| {
        let id = table.need("route_id")?;
        let agency = table.col("agency_id");
        let route_type = table.col("route_type");
        let mut record = ByteRecord::new();
        while table.next(&mut record)? {
            let route_id = field(&record, Some(id));
            seen.insert(route_id.into());
            if !options.routes.is_empty()
                && !options
                    .routes
                    .iter()
                    .any(|wanted| wanted.as_bytes() == route_id)
            {
                continue;
            }
            if !options.route_types.is_empty() {
                let value = number(field(&record, route_type));
                if !options
                    .route_types
                    .iter()
                    .any(|wanted| value == Some(f64::from(*wanted)))
                {
                    continue;
                }
            }
            let mut agency_id = field(&record, agency);
            if agency_id.is_empty()
                && let Some(only) = only_agency.as_deref()
            {
                agency_id = only;
            }
            if !options.agencies.is_empty()
                && !options
                    .agencies
                    .iter()
                    .any(|wanted| wanted.as_bytes() == agency_id)
            {
                continue;
            }
            if drop_names.contains(agency_id)
                || !options.keep_agency_names.is_empty() && !keep_names.contains(agency_id)
            {
                continue;
            }
            kept.insert(route_id.into());
        }
        Ok(())
    })?;
    let unknown = options
        .routes
        .iter()
        .filter(|wanted| !seen.contains(wanted.as_bytes()))
        .cloned()
        .collect::<Vec<_>>();
    if !unknown.is_empty() {
        bail!("routes.txt has no route_id {}", unknown.join(", "));
    }
    Ok(Some(kept))
}

/// The last date of `calendar.txt`, when it lies before the end of the
/// window: the services that end on it continue.
fn extended_calendar(io: &mut Io<'_>, window: &Window) -> Result<Option<Date>> {
    let mut last = None::<Date>;
    io.scan("calendar.txt", |table| {
        let end = table.need("end_date")?;
        let mut record = ByteRecord::new();
        while table.next(&mut record)? {
            last = last.max(gtfs_date(field(&record, Some(end))));
        }
        Ok(())
    })?;
    let note = match last {
        None => "the calendar was not extended: the feed has no calendar.txt".to_string(),
        Some(last) if last >= window.end => return Ok(None),
        Some(last) => format!(
            "service days after {last} are not from the publisher: the weekly calendar was extended to {}",
            window.end
        ),
    };
    io.report.notes.push(note);
    Ok(last)
}

/// The end of a service, with the calendar extended.
fn service_end(end: Date, window: &Window, extended: Option<Date>) -> Date {
    if extended == Some(end) {
        window.end
    } else {
        end
    }
}

/// The services that run on one or more days of the window.
fn active_services(
    io: &mut Io<'_>,
    window: &Window,
    extended: Option<Date>,
) -> Result<HashSet<Id>> {
    let words = (window.days as usize).div_ceil(64);
    let mut days = HashMap::<Id, Vec<u64>>::new();
    io.scan("calendar.txt", |table| {
        let id = table.need("service_id")?;
        let weekdays = [
            table.need("monday")?,
            table.need("tuesday")?,
            table.need("wednesday")?,
            table.need("thursday")?,
            table.need("friday")?,
            table.need("saturday")?,
            table.need("sunday")?,
        ];
        let (start, end) = (table.need("start_date")?, table.need("end_date")?);
        let mut record = ByteRecord::new();
        while table.next(&mut record)? {
            let (Some(from), Some(to)) = (
                gtfs_date(field(&record, Some(start))),
                gtfs_date(field(&record, Some(end))),
            ) else {
                continue;
            };
            let to = service_end(to, window, extended);
            let (from, to) = (from.max(window.start), to.min(window.end));
            let mut date = from;
            while date <= to {
                let weekday = date.weekday().number_days_from_monday() as usize;
                if field(&record, Some(weekdays[weekday])) == b"1" {
                    let offset = window.offset(date).unwrap_or_default();
                    let bits = days
                        .entry(field(&record, Some(id)).into())
                        .or_insert_with(|| vec![0; words]);
                    bits[offset / 64] |= 1 << (offset % 64);
                }
                let Some(next) = date.next_day() else { break };
                date = next;
            }
        }
        Ok(())
    })?;
    io.scan("calendar_dates.txt", |table| {
        let id = table.need("service_id")?;
        let date = table.need("date")?;
        let exception = table.need("exception_type")?;
        let mut record = ByteRecord::new();
        while table.next(&mut record)? {
            let Some(offset) =
                gtfs_date(field(&record, Some(date))).and_then(|date| window.offset(date))
            else {
                continue;
            };
            let service = field(&record, Some(id));
            match field(&record, Some(exception)) {
                b"1" => {
                    let bits = days.entry(service.into()).or_insert_with(|| vec![0; words]);
                    bits[offset / 64] |= 1 << (offset % 64);
                }
                b"2" => {
                    if let Some(bits) = days.get_mut(service) {
                        bits[offset / 64] &= !(1 << (offset % 64));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    })?;
    Ok(days
        .into_iter()
        .filter(|(_, bits)| bits.iter().any(|word| *word != 0))
        .map(|(id, _)| id)
        .collect())
}

/// The trips that pass the route and service filters.
fn read_trips(
    io: &mut Io<'_>,
    route_filter: Option<&HashSet<Id>>,
    active: Option<&HashSet<Id>>,
    drop_shapes: bool,
) -> Result<Trips> {
    let mut trips = Trips::default();
    io.scan("trips.txt", |table| {
        let route = table.need("route_id")?;
        let service = table.need("service_id")?;
        let id = table.need("trip_id")?;
        let shape = table.col("shape_id").filter(|_| !drop_shapes);
        let mut record = ByteRecord::new();
        while table.next(&mut record)? {
            let route_id = field(&record, Some(route));
            let service_id = field(&record, Some(service));
            let trip_id = field(&record, Some(id));
            if trip_id.is_empty()
                || route_filter.is_some_and(|kept| !kept.contains(route_id))
                || active.is_some_and(|active| !active.contains(service_id))
            {
                continue;
            }
            let shape_id = field(&record, shape);
            let state = TripState {
                route: trips.routes.intern(route_id),
                service: trips.services.intern(service_id),
                shape: if shape_id.is_empty() {
                    NONE
                } else {
                    trips.shapes.intern(shape_id)
                },
                flags: 0,
            };
            trips.by_id.insert(trip_id.into(), state);
        }
        Ok(())
    })?;
    Ok(trips)
}

/// Marks the trips that `frequencies.txt` and the stop time rows of
/// `translations.txt` refer to. Those trips need more bookkeeping when they
/// lose stop times.
fn mark_trip_references(io: &mut Io<'_>, trips: &mut Trips) -> Result<()> {
    io.scan("frequencies.txt", |table| {
        let id = table.need("trip_id")?;
        let mut record = ByteRecord::new();
        while table.next(&mut record)? {
            if let Some(trip) = trips.by_id.get_mut(field(&record, Some(id))) {
                trip.flags |= HAS_FREQUENCY;
            }
        }
        Ok(())
    })?;
    if !io.sink.wants("translations.txt") {
        return Ok(());
    }
    io.scan("translations.txt", |table| {
        let (table_name, id) = (table.col("table_name"), table.col("record_id"));
        let mut record = ByteRecord::new();
        while table.next(&mut record)? {
            if field(&record, table_name) == b"stop_times"
                && let Some(trip) = trips.by_id.get_mut(field(&record, id))
            {
                trip.flags |= WANT_SEQUENCE_MAP;
            }
        }
        Ok(())
    })
}

// --- stop_times.txt ----------------------------------------------------------

#[derive(Default)]
struct StopTimesOutcome {
    shape_needs: Vec<ShapeNeed>,
    /// Seconds from the first departure of the source trip to the first
    /// departure of the shortened trip, for trips with frequencies.
    frequency_shift: HashMap<Id, u32>,
    /// Old to new `stop_sequence` of shortened trips that translations use.
    sequence_maps: HashMap<Id, Vec<(u32, u32)>>,
    shortened: u64,
}

struct StopTimeColumns {
    trip: usize,
    stop: Option<usize>,
    sequence: Option<usize>,
    arrival: Option<usize>,
    departure: Option<usize>,
    timepoint: Option<usize>,
    distance: Option<usize>,
}

impl StopTimeColumns {
    fn find(table: &Table<'_>) -> Result<Self> {
        Ok(Self {
            trip: table.need("trip_id")?,
            stop: table.col("stop_id"),
            sequence: table.col("stop_sequence"),
            arrival: table.col("arrival_time"),
            departure: table.col("departure_time"),
            timepoint: table.col("timepoint"),
            distance: table.col("shape_dist_traveled"),
        })
    }
}

/// One stop time, reduced to what the decision needs.
#[derive(Clone, Copy)]
struct RowInfo {
    /// Position in the group, or row number in the file.
    tag: u64,
    sequence: u32,
    stop: u32,
    inside: bool,
    arrival: Option<u32>,
    departure: Option<u32>,
    bad_time: bool,
    distance: f64,
}

/// One kept stop time of a shortened trip.
#[derive(Clone, Copy)]
struct KeptRow {
    tag: u64,
    sequence: u32,
    /// Times to write where the source row has none.
    arrival: Option<u32>,
    departure: Option<u32>,
    interpolated: bool,
}

enum Verdict {
    Drop,
    Unchanged,
    Shortened,
}

struct Decider<'a> {
    policy: GtfsTripPolicy,
    outside_stops: usize,
    has_region: bool,
    stops: &'a mut Stops,
    outcome: StopTimesOutcome,
}

impl Decider<'_> {
    fn row_info(&self, columns: &StopTimeColumns, record: &ByteRecord, tag: u64) -> RowInfo {
        let stop = self
            .stops
            .ids
            .get(field(record, columns.stop))
            .unwrap_or(NONE);
        let arrival = gtfs_time(field(record, columns.arrival));
        let departure = gtfs_time(field(record, columns.departure));
        RowInfo {
            tag,
            sequence: sequence(field(record, columns.sequence)),
            stop,
            inside: self.inside(stop),
            arrival: arrival.unwrap_or_default(),
            departure: departure.unwrap_or_default(),
            bad_time: arrival.is_err() || departure.is_err(),
            distance: number(field(record, columns.distance)).unwrap_or(f64::NAN),
        }
    }

    fn inside(&self, stop: u32) -> bool {
        !self.has_region || (stop != NONE && self.stops.in_region[stop as usize])
    }

    /// Decides which rows of one trip stay. `rows` is sorted by
    /// `stop_sequence` on return; `kept` lists the kept rows of a shortened
    /// trip in that order.
    fn decide(
        &mut self,
        trip_id: &[u8],
        trip: &mut TripState,
        rows: &mut [RowInfo],
        kept: &mut Vec<KeptRow>,
    ) -> Verdict {
        kept.clear();
        rows.sort_by_key(|row| row.sequence);
        let count = rows.len();
        let Some(first) = rows.iter().position(|row| row.inside) else {
            return Verdict::Drop;
        };
        let last = rows.iter().rposition(|row| row.inside).unwrap_or(first);
        let (policy, outside_stops) = (self.policy, self.outside_stops);
        let rows = &*rows;
        let keeps = |index: usize| match policy {
            GtfsTripPolicy::Whole => true,
            GtfsTripPolicy::Touching => {
                index + outside_stops >= first && index <= last + outside_stops
            }
            GtfsTripPolicy::Inside => rows[index].inside,
        };
        let kept_count = (0..count).filter(|index| keeps(*index)).count();
        if kept_count == count {
            for row in rows.iter().filter(|row| row.stop != NONE) {
                self.stops.used[row.stop as usize] = true;
            }
            if trip.shape != NONE {
                let need = self.shape_need(trip.shape);
                need.used = true;
                need.whole = true;
            }
            trip.flags |= KEPT;
            return Verdict::Unchanged;
        }
        if kept_count < 2 {
            return Verdict::Drop;
        }

        // The importer reads the rows at stops and platforms, and gives a row
        // without times a time between its neighbours by row count. A
        // shortened trip must keep those times, so they are written out.
        let importable = (0..count)
            .filter(|index| {
                let stop = rows[*index].stop;
                stop != NONE && self.stops.platform[stop as usize]
            })
            .collect::<Vec<_>>();
        let mut times = importable
            .iter()
            .map(|index| StopTimeRow {
                stop_index: 0,
                sequence: rows[*index].sequence,
                arrival_s: rows[*index].arrival,
                departure_s: rows[*index].departure,
                pickup_allowed: true,
                drop_off_allowed: true,
            })
            .collect::<Vec<_>>();
        let has_blank = times
            .iter()
            .any(|row| row.arrival_s.is_none() || row.departure_s.is_none());
        let interpolated = has_blank
            && !rows.iter().any(|row| row.bad_time)
            && interpolate_stop_times("", &mut times).is_ok();
        let mut filled = vec![(None, None); count];
        if interpolated {
            for (row, index) in times.iter().zip(&importable) {
                filled[*index] = (row.arrival_s, row.departure_s);
            }
        }
        let departure = |index: usize| filled[index].1.or(rows[index].departure);

        // Live data names the calls of a trip by the `stop_sequence` of the
        // source, so a shortened trip keeps it where it can.
        let increasing = (0..count)
            .filter(|index| keeps(*index))
            .map(|index| rows[index].sequence)
            .is_sorted_by(|left, right| left < right);
        let mut next_sequence = 0;
        let (mut first_kept, mut last_kept) = (usize::MAX, 0);
        for index in (0..count).filter(|index| keeps(*index)) {
            next_sequence += 1;
            first_kept = first_kept.min(index);
            last_kept = index;
            let row = &rows[index];
            if row.stop != NONE {
                self.stops.used[row.stop as usize] = true;
            }
            kept.push(KeptRow {
                tag: row.tag,
                sequence: if increasing {
                    row.sequence
                } else {
                    next_sequence
                },
                arrival: filled[index].0.filter(|_| row.arrival.is_none()),
                departure: filled[index].1.filter(|_| row.departure.is_none()),
                interpolated: row.arrival.is_none()
                    && row.departure.is_none()
                    && filled[index].0.is_some(),
            });
        }

        if trip.flags & HAS_FREQUENCY != 0 {
            let old_anchor = importable.first().and_then(|index| departure(*index));
            let new_anchor = importable
                .iter()
                .find(|index| keeps(**index))
                .and_then(|index| departure(*index));
            if let (Some(old), Some(new)) = (old_anchor, new_anchor)
                && new > old
            {
                self.outcome
                    .frequency_shift
                    .insert(trip_id.into(), new - old);
            }
        }
        if trip.flags & WANT_SEQUENCE_MAP != 0 {
            self.outcome.sequence_maps.insert(
                trip_id.into(),
                kept.iter()
                    .zip((0..count).filter(|index| keeps(*index)))
                    .map(|(row, index)| (rows[index].sequence, row.sequence))
                    .collect(),
            );
        }
        if trip.shape != NONE {
            let (cut_start, cut_end) = (first_kept > 0, last_kept + 1 < count);
            let (from, to) = (rows[first_kept], rows[last_kept]);
            let need = self.shape_need(trip.shape);
            need.used = true;
            if !cut_start && !cut_end {
                need.whole = true;
            } else if from.stop == NONE || to.stop == NONE {
                need.whole = true;
            } else {
                if from.distance.is_finite() && to.distance.is_finite() {
                    let (low, high) = need.distance.unwrap_or((f64::INFINITY, f64::NEG_INFINITY));
                    need.distance = Some((
                        if cut_start {
                            low.min(from.distance)
                        } else {
                            f64::NEG_INFINITY
                        },
                        if cut_end {
                            high.max(to.distance)
                        } else {
                            f64::INFINITY
                        },
                    ));
                } else {
                    need.no_distance = true;
                }
                let span = (from.stop, to.stop, cut_start, cut_end);
                if !need.spans.contains(&span) {
                    need.spans.push(span);
                }
            }
        }
        trip.flags |= KEPT | MODIFIED;
        self.outcome.shortened += 1;
        Verdict::Shortened
    }

    fn shape_need(&mut self, shape: u32) -> &mut ShapeNeed {
        let needs = &mut self.outcome.shape_needs;
        if needs.len() <= shape as usize {
            needs.resize(shape as usize + 1, ShapeNeed::default());
        }
        &mut needs[shape as usize]
    }
}

/// The source record of a kept row of a shortened trip, with its new
/// `stop_sequence` and the times that the row needs.
fn shortened_record(record: &ByteRecord, columns: &StopTimeColumns, row: &KeptRow) -> ByteRecord {
    let sequence = row.sequence.to_string();
    let arrival = row.arrival.map(format_gtfs_time);
    let departure = row.departure.map(format_gtfs_time);
    let mut changes: Vec<(Option<usize>, &[u8])> = vec![(columns.sequence, sequence.as_bytes())];
    if let Some(arrival) = &arrival {
        changes.push((columns.arrival, arrival.as_bytes()));
    }
    if let Some(departure) = &departure {
        changes.push((columns.departure, departure.as_bytes()));
    }
    if row.interpolated {
        changes.push((columns.timepoint, b"0"));
    }
    replaced(record, &changes)
}

fn clip_stop_times(
    io: &mut Io<'_>,
    options: &GtfsClipOptions,
    stops: &mut Stops,
    trips: &mut Trips,
) -> Result<StopTimesOutcome> {
    let name = "stop_times.txt";
    io.handled.insert(name.to_string());
    let mut decider = Decider {
        policy: if options.region.is_some() {
            options.trips
        } else {
            GtfsTripPolicy::Whole
        },
        outside_stops: options.outside_stops as usize,
        has_region: options.region.is_some(),
        stops,
        outcome: StopTimesOutcome::default(),
    };
    let counts = match stop_times_grouped(io, &mut decider, trips)? {
        Some(counts) => {
            io.report.stop_times_passes = 1;
            counts
        }
        None => {
            // A trip came back after another trip: decide from a first read
            // of all rows, then write in a second read.
            io.sink.abort()?;
            decider.outcome = StopTimesOutcome::default();
            decider.stops.used.fill(false);
            for trip in trips.by_id.values_mut() {
                trip.flags &= !(SEEN | KEPT | MODIFIED);
            }
            io.report.stop_times_passes = 2;
            io.report.notes.push(
                "stop_times.txt does not keep the rows of each trip together; the filter read it two times"
                    .to_string(),
            );
            stop_times_ungrouped(io, &mut decider, trips)?
        }
    };
    io.sink.end()?;
    io.count(name, counts.0, counts.1);
    Ok(decider.outcome)
}

#[derive(Default)]
struct Slot {
    record: ByteRecord,
    inside: bool,
}

/// One read of `stop_times.txt` for a file that keeps the rows of each trip
/// together. Returns `None` when the file does not.
fn stop_times_grouped(
    io: &mut Io<'_>,
    decider: &mut Decider<'_>,
    trips: &mut Trips,
) -> Result<Option<(u64, u64)>> {
    let large = io.large("stop_times.txt");
    let Some(mut table) = Table::open(&mut io.source, "stop_times.txt")? else {
        bail!("GTFS feed is missing required stop_times.txt");
    };
    let columns = StopTimeColumns::find(&table)?;
    io.sink.begin("stop_times.txt", &table.header(), large)?;

    let (mut rows, mut kept_rows) = (0_u64, 0_u64);
    let mut slots = vec![Slot::default()];
    let mut len = 0_usize;
    let mut current = Vec::<u8>::new();
    let mut candidate = false;
    let mut infos = Vec::<RowInfo>::new();
    let mut kept = Vec::<KeptRow>::new();
    loop {
        if slots.len() == len {
            slots.push(Slot::default());
        }
        let more = table.next(&mut slots[len].record)?;
        if more {
            rows += 1;
            if field(&slots[len].record, Some(columns.trip)) == current.as_slice() {
                if candidate {
                    let stop = decider
                        .stops
                        .ids
                        .get(field(&slots[len].record, columns.stop))
                        .unwrap_or(NONE);
                    slots[len].inside = decider.inside(stop);
                    len += 1;
                }
                continue;
            }
        }
        if candidate && slots[..len].iter().any(|slot| slot.inside) {
            let trip = trips
                .by_id
                .get_mut(current.as_slice())
                .ok_or_else(|| anyhow!("lost a trip of stop_times.txt"))?;
            infos.clear();
            infos.extend(
                slots[..len]
                    .iter()
                    .enumerate()
                    .map(|(index, slot)| decider.row_info(&columns, &slot.record, index as u64)),
            );
            match decider.decide(&current, trip, &mut infos, &mut kept) {
                Verdict::Drop => {}
                Verdict::Unchanged => {
                    for slot in &slots[..len] {
                        io.sink.row(&slot.record)?;
                    }
                    kept_rows += len as u64;
                }
                Verdict::Shortened => {
                    for row in &kept {
                        let record = &slots[row.tag as usize].record;
                        io.sink.row(&shortened_record(record, &columns, row))?;
                    }
                    kept_rows += kept.len() as u64;
                }
            }
        }
        if !more {
            break;
        }
        slots.swap(0, len);
        len = 0;
        current.clear();
        current.extend_from_slice(field(&slots[0].record, Some(columns.trip)));
        candidate = match trips.by_id.get_mut(current.as_slice()) {
            None => false,
            Some(trip) if trip.flags & SEEN != 0 => return Ok(None),
            Some(trip) => {
                trip.flags |= SEEN;
                let stop = decider
                    .stops
                    .ids
                    .get(field(&slots[0].record, columns.stop))
                    .unwrap_or(NONE);
                slots[0].inside = decider.inside(stop);
                len = 1;
                true
            }
        };
    }
    Ok(Some((rows, kept_rows)))
}

/// Two reads of `stop_times.txt` for a file whose trips are interleaved. The
/// first read holds a small record for each row of the candidate trips.
fn stop_times_ungrouped(
    io: &mut Io<'_>,
    decider: &mut Decider<'_>,
    trips: &mut Trips,
) -> Result<(u64, u64)> {
    let mut by_trip = HashMap::<Id, Vec<RowInfo>>::new();
    {
        let Some(mut table) = Table::open(&mut io.source, "stop_times.txt")? else {
            bail!("GTFS feed is missing required stop_times.txt");
        };
        let columns = StopTimeColumns::find(&table)?;
        let mut record = ByteRecord::new();
        let mut row = 0_u64;
        while table.next(&mut record)? {
            let trip_id = field(&record, Some(columns.trip));
            if trips.by_id.contains_key(trip_id) {
                let info = decider.row_info(&columns, &record, row);
                match by_trip.get_mut(trip_id) {
                    Some(rows) => rows.push(info),
                    None => {
                        by_trip.insert(trip_id.into(), vec![info]);
                    }
                }
            }
            row += 1;
        }
    }
    let mut patches = HashMap::<u64, KeptRow>::new();
    let mut kept = Vec::new();
    for (trip_id, mut rows) in by_trip {
        let trip = trips
            .by_id
            .get_mut(&trip_id)
            .ok_or_else(|| anyhow!("lost a trip of stop_times.txt"))?;
        if let Verdict::Shortened = decider.decide(&trip_id, trip, &mut rows, &mut kept) {
            patches.extend(kept.iter().map(|row| (row.tag, *row)));
        }
    }

    let large = io.large("stop_times.txt");
    let Some(mut table) = Table::open(&mut io.source, "stop_times.txt")? else {
        bail!("GTFS feed is missing required stop_times.txt");
    };
    let columns = StopTimeColumns::find(&table)?;
    io.sink.begin("stop_times.txt", &table.header(), large)?;
    let (mut rows, mut kept_rows) = (0_u64, 0_u64);
    let mut record = ByteRecord::new();
    while table.next(&mut record)? {
        let row = rows;
        rows += 1;
        let Some(trip) = trips.by_id.get(field(&record, Some(columns.trip))) else {
            continue;
        };
        if trip.flags & KEPT == 0 {
            continue;
        }
        if trip.flags & MODIFIED == 0 {
            io.sink.row(&record)?;
        } else if let Some(patch) = patches.get(&row) {
            io.sink.row(&shortened_record(&record, &columns, patch))?;
        } else {
            continue;
        }
        kept_rows += 1;
    }
    Ok((rows, kept_rows))
}

// --- The other tables --------------------------------------------------------

/// Keeps the stops that kept stop times use, their stations, and the
/// entrances, nodes and boarding areas of kept stations and platforms.
fn keep_stop_structure(stops: &mut Stops) {
    stops.kept = stops.used.clone();
    loop {
        let mut changed = false;
        for index in 0..stops.kept.len() {
            let parent = stops.parent[index];
            if parent == NONE {
                continue;
            }
            let parent = parent as usize;
            if stops.kept[index] && !stops.kept[parent] {
                stops.kept[parent] = true;
                changed = true;
            }
            if !stops.kept[index]
                && stops.kept[parent]
                && matches!(stops.location_type[index], 2..=4)
            {
                stops.kept[index] = true;
                changed = true;
            }
        }
        if !changed {
            break;
        }
    }
}

#[derive(Default)]
struct StopFields {
    zones: HashSet<Id>,
    levels: HashSet<Id>,
}

fn write_stops(io: &mut Io<'_>, stops: &Stops) -> Result<StopFields> {
    let mut fields = StopFields::default();
    let mut written = HashSet::<u32>::new();
    io.rewrite(
        "stops.txt",
        |table| {
            Ok((
                table.need("stop_id")?,
                table.col("zone_id"),
                table.col("level_id"),
            ))
        },
        |(id, zone, level), record| {
            let Some(index) = stops.ids.get(field(record, Some(*id))) else {
                return Ok(false);
            };
            // A repeated stop_id stays one time.
            if !stops.kept[index as usize] || !written.insert(index) {
                return Ok(false);
            }
            for (column, set) in [(zone, &mut fields.zones), (level, &mut fields.levels)] {
                let value = field(record, *column);
                if !value.is_empty() && !set.contains(value) {
                    set.insert(value.into());
                }
            }
            Ok(true)
        },
    )?;
    Ok(fields)
}

fn write_trips(io: &mut Io<'_>, trips: &Trips, drop_shapes: bool) -> Result<()> {
    io.rewrite(
        "trips.txt",
        |table| {
            let shape = table.col("shape_id").filter(|_| drop_shapes);
            Ok((table.need("trip_id")?, shape))
        },
        |(id, dropped_shape), record| {
            let kept = trips.is_kept(field(record, Some(*id)));
            if kept && dropped_shape.is_some() {
                *record = replaced(record, &[(*dropped_shape, b"")]);
            }
            Ok(kept)
        },
    )
}

#[derive(Default)]
struct RouteFields {
    agencies: HashSet<Id>,
    /// A kept route has no `agency_id`, so all agencies stay.
    blank_agency: bool,
    networks: HashSet<Id>,
    all_networks: HashSet<Id>,
}

impl RouteFields {
    fn agency_kept(&self, id: &[u8]) -> bool {
        self.blank_agency || id.is_empty() || self.agencies.contains(id)
    }
}

fn route_is_kept(trips: &Trips, route_kept: &[bool], id: &[u8]) -> bool {
    trips
        .routes
        .get(id)
        .is_some_and(|index| route_kept[index as usize])
}

fn write_routes(io: &mut Io<'_>, trips: &Trips, route_kept: &[bool]) -> Result<RouteFields> {
    let mut fields = RouteFields::default();
    io.rewrite(
        "routes.txt",
        |table| {
            Ok((
                table.need("route_id")?,
                table.col("agency_id"),
                table.col("network_id"),
            ))
        },
        |(id, agency, network), record| {
            let network = field(record, *network);
            if !network.is_empty() && !fields.all_networks.contains(network) {
                fields.all_networks.insert(network.into());
            }
            if !route_is_kept(trips, route_kept, field(record, Some(*id))) {
                return Ok(false);
            }
            let agency = field(record, *agency);
            if agency.is_empty() {
                fields.blank_agency = true;
            } else if !fields.agencies.contains(agency) {
                fields.agencies.insert(agency.into());
            }
            if !network.is_empty() {
                fields.networks.insert(network.into());
            }
            Ok(true)
        },
    )?;
    Ok(fields)
}

fn write_agencies(io: &mut Io<'_>, routes: &RouteFields) -> Result<()> {
    io.rewrite(
        "agency.txt",
        |table| Ok(table.col("agency_id")),
        |id, record| Ok(routes.agency_kept(field(record, *id))),
    )
}

fn write_calendars(
    io: &mut Io<'_>,
    trips: &Trips,
    service_kept: &[bool],
    window: Option<&Window>,
    extended: Option<Date>,
) -> Result<()> {
    // Fare timeframes name services too.
    let mut timeframe_services = HashSet::<Id>::new();
    io.scan("timeframes.txt", |table| {
        let id = table.col("service_id");
        let mut record = ByteRecord::new();
        while table.next(&mut record)? {
            timeframe_services.insert(field(&record, id).into());
        }
        Ok(())
    })?;
    let kept = |id: &[u8]| {
        trips
            .services
            .get(id)
            .is_some_and(|index| service_kept[index as usize])
            || timeframe_services.contains(id)
    };
    io.rewrite(
        "calendar.txt",
        |table| {
            Ok((
                table.need("service_id")?,
                table.col("start_date"),
                table.col("end_date"),
            ))
        },
        |(id, start, end), record| {
            if !kept(field(record, Some(*id))) {
                return Ok(false);
            }
            let Some(window) = window else {
                return Ok(true);
            };
            let (Some(from), Some(to)) = (
                gtfs_date(field(record, *start)),
                gtfs_date(field(record, *end)),
            ) else {
                return Ok(true);
            };
            let to = service_end(to, window, extended);
            let (from, to) = (from.max(window.start), to.min(window.end));
            if from > to {
                return Ok(false);
            }
            let (from, to) = (format_gtfs_date(from), format_gtfs_date(to));
            *record = replaced(record, &[(*start, from.as_bytes()), (*end, to.as_bytes())]);
            Ok(true)
        },
    )?;
    io.rewrite(
        "calendar_dates.txt",
        |table| Ok((table.need("service_id")?, table.col("date"))),
        |(id, date), record| {
            Ok(kept(field(record, Some(*id)))
                && window.is_none_or(|window| {
                    gtfs_date(field(record, *date)).is_none_or(|date| window.offset(date).is_some())
                }))
        },
    )
}

/// Shape points within this distance of the closest point to a stop count as
/// at the stop, so a shape that passes a stop two times keeps both passes.
const SHAPE_STOP_TOLERANCE_M: f64 = 30.0;

fn write_shapes(io: &mut Io<'_>, trips: &Trips, stops: &Stops, needs: &[ShapeNeed]) -> Result<()> {
    let need_of = |id: &[u8]| {
        trips
            .shapes
            .get(id)
            .and_then(|index| needs.get(index as usize))
            .filter(|need| need.used)
    };
    let name = "shapes.txt";
    io.handled.insert(name.to_string());
    if !io.sink.wants(name) {
        return Ok(());
    }
    let large = io.large(name);
    let Some(mut table) = Table::open(&mut io.source, name)? else {
        return Ok(());
    };
    let id = table.need("shape_id")?;
    let sequence_column = table.col("shape_pt_sequence");
    let (lat, lon) = (table.col("shape_pt_lat"), table.col("shape_pt_lon"));
    let distance = table.col("shape_dist_traveled");
    io.sink.begin(name, &table.header(), large)?;
    let (mut rows, mut kept) = (0_u64, 0_u64);
    let mut shortened = 0_u64;
    {
        // Points of the shapes to shorten; the other shapes pass through.
        let mut held = HashMap::<u32, Vec<ByteRecord>>::new();
        let mut record = ByteRecord::new();
        while table.next(&mut record)? {
            rows += 1;
            let shape_id = field(&record, Some(id));
            let Some(need) = need_of(shape_id) else {
                continue;
            };
            if need.whole {
                io.sink.row(&record)?;
                kept += 1;
            } else if let Some(index) = trips.shapes.get(shape_id) {
                held.entry(index).or_default().push(record.clone());
            }
        }
        let mut held = held.into_iter().collect::<Vec<_>>();
        held.sort_by_key(|(index, _)| *index);
        for (index, mut points) in held {
            points.sort_by_key(|point| sequence(field(point, sequence_column)));
            let need = &needs[index as usize];
            let range = shape_range(need, &points, stops, lon, lat, distance);
            if range.0 > 0 || range.1 + 1 < points.len() {
                shortened += 1;
            }
            for point in &points[range.0..=range.1] {
                io.sink.row(point)?;
                kept += 1;
            }
        }
    }
    drop(table);
    if kept == 0 {
        io.sink.abort()?;
    } else {
        io.sink.end()?;
    }
    io.report.shapes_shortened = shortened;
    io.count(name, rows, kept);
    Ok(())
}

/// First and last point of a shape to keep, with one more point on each
/// side of the part that the kept stop times use.
fn shape_range(
    need: &ShapeNeed,
    points: &[ByteRecord],
    stops: &Stops,
    lon: Option<usize>,
    lat: Option<usize>,
    distance: Option<usize>,
) -> (usize, usize) {
    let last = points.len().saturating_sub(1);
    if points.len() < 3 {
        return (0, last);
    }
    let distances = points
        .iter()
        .map(|point| number(field(point, distance)))
        .collect::<Option<Vec<_>>>();
    let (mut low, mut high) = (last, 0);
    match (need.distance, distances) {
        (Some((from, to)), Some(distances)) if !need.no_distance => {
            low = distances
                .iter()
                .rposition(|value| *value <= from)
                .unwrap_or(0);
            high = distances
                .iter()
                .position(|value| *value >= to)
                .unwrap_or(last);
        }
        _ => {
            let positions = points
                .iter()
                .map(|point| Some([number(field(point, lon))?, number(field(point, lat))?]))
                .collect::<Option<Vec<_>>>();
            let Some(positions) = positions else {
                return (0, last);
            };
            for (from, to, cut_start, cut_end) in &need.spans {
                let (from, to) = (stops.position[*from as usize], stops.position[*to as usize]);
                if from[0].is_nan() || to[0].is_nan() {
                    return (0, last);
                }
                let start = if *cut_start {
                    near_points(&positions, from).next().unwrap_or(0)
                } else {
                    0
                };
                let end = if *cut_end {
                    near_points(&positions, to).last().unwrap_or(last)
                } else {
                    last
                };
                low = low.min(start);
                high = high.max(end);
            }
        }
    }
    if low > high {
        return (0, last);
    }
    (low.saturating_sub(1), (high + 1).min(last))
}

/// Indexes of the shape points that are about as close to the stop as the
/// closest shape point.
fn near_points(points: &[[f64; 2]], stop: [f64; 2]) -> impl Iterator<Item = usize> + '_ {
    let scale = stop[1].to_radians().cos().max(0.01) * 111_320.0;
    let metres = move |point: &[f64; 2]| {
        let (dx, dy) = (
            (point[0] - stop[0]) * scale,
            (point[1] - stop[1]) * 110_540.0,
        );
        (dx * dx + dy * dy).sqrt()
    };
    let closest = points.iter().map(metres).fold(f64::INFINITY, f64::min);
    points
        .iter()
        .enumerate()
        .filter(move |(_, point)| metres(point) <= closest + SHAPE_STOP_TOLERANCE_M)
        .map(|(index, _)| index)
}

fn write_frequencies(io: &mut Io<'_>, trips: &Trips, outcome: &StopTimesOutcome) -> Result<()> {
    io.rewrite(
        "frequencies.txt",
        |table| {
            Ok((
                table.need("trip_id")?,
                table.col("start_time"),
                table.col("end_time"),
            ))
        },
        |(id, start, end), record| {
            let trip_id = field(record, Some(*id));
            if !trips.is_kept(trip_id) {
                return Ok(false);
            }
            // The times of a frequency are the departures at the first stop
            // of the trip, and the shortened trip has a later first stop.
            if let Some(shift) = outcome.frequency_shift.get(trip_id)
                && let (Ok(Some(from)), Ok(Some(to))) = (
                    gtfs_time(field(record, *start)),
                    gtfs_time(field(record, *end)),
                )
            {
                let (from, to) = (format_gtfs_time(from + shift), format_gtfs_time(to + shift));
                *record = replaced(record, &[(*start, from.as_bytes()), (*end, to.as_bytes())]);
            }
            Ok(true)
        },
    )
}

fn write_transfers(
    io: &mut Io<'_>,
    trips: &Trips,
    stops: &Stops,
    route_kept: &[bool],
) -> Result<()> {
    io.rewrite(
        "transfers.txt",
        |table| {
            Ok((
                [table.col("from_stop_id"), table.col("to_stop_id")],
                [table.col("from_route_id"), table.col("to_route_id")],
                [table.col("from_trip_id"), table.col("to_trip_id")],
            ))
        },
        |(stop_columns, route_columns, trip_columns), record| {
            let present = |column: &Option<usize>| {
                let value = field(record, *column);
                (!value.is_empty()).then_some(value)
            };
            Ok(stop_columns
                .iter()
                .filter_map(present)
                .all(|id| stops.is_kept(id))
                && route_columns
                    .iter()
                    .filter_map(present)
                    .all(|id| route_is_kept(trips, route_kept, id))
                && trip_columns
                    .iter()
                    .filter_map(present)
                    .all(|id| trips.is_kept(id)))
        },
    )
}

fn write_stations(io: &mut Io<'_>, stops: &Stops, stop_fields: &StopFields) -> Result<()> {
    io.rewrite(
        "pathways.txt",
        |table| Ok((table.col("from_stop_id"), table.col("to_stop_id"))),
        |(from, to), record| {
            Ok(stops.is_kept(field(record, *from)) && stops.is_kept(field(record, *to)))
        },
    )?;
    io.rewrite(
        "levels.txt",
        |table| Ok(table.col("level_id")),
        |id, record| Ok(stop_fields.levels.contains(field(record, *id))),
    )
}

fn write_fares(
    io: &mut Io<'_>,
    trips: &Trips,
    stops: &Stops,
    route_kept: &[bool],
    stop_fields: &StopFields,
    routes: &RouteFields,
) -> Result<()> {
    // Fares V1. A fare of a dropped agency goes with its rules. A fare whose
    // rules all name dropped routes or zones goes too; a fare without rules
    // applies to all trips and stays.
    let mut agency_dropped = HashSet::<Id>::new();
    io.scan("fare_attributes.txt", |table| {
        let (id, agency) = (table.col("fare_id"), table.col("agency_id"));
        let mut record = ByteRecord::new();
        while table.next(&mut record)? {
            if !routes.agency_kept(field(&record, agency)) {
                agency_dropped.insert(field(&record, id).into());
            }
        }
        Ok(())
    })?;
    let mut with_rules = HashSet::<Id>::new();
    let mut with_kept_rules = HashSet::<Id>::new();
    let fare_rules = |record: &ByteRecord,
                      id: Option<usize>,
                      route: Option<usize>,
                      zones: &[Option<usize>; 3]|
     -> bool {
        let route = field(record, route);
        !agency_dropped.contains(field(record, id))
            && (route.is_empty() || route_is_kept(trips, route_kept, route))
            && zones.iter().all(|column| {
                let zone = field(record, *column);
                zone.is_empty() || stop_fields.zones.contains(zone)
            })
    };
    io.rewrite(
        "fare_rules.txt",
        |table| {
            Ok((
                table.col("fare_id"),
                table.col("route_id"),
                [
                    table.col("origin_id"),
                    table.col("destination_id"),
                    table.col("contains_id"),
                ],
            ))
        },
        |(id, route, zones), record| {
            let fare = field(record, *id);
            if !with_rules.contains(fare) {
                with_rules.insert(fare.into());
            }
            let keep = fare_rules(record, *id, *route, zones);
            if keep && !with_kept_rules.contains(fare) {
                with_kept_rules.insert(fare.into());
            }
            Ok(keep)
        },
    )?;
    io.rewrite(
        "fare_attributes.txt",
        |table| Ok(table.col("fare_id")),
        |id, record| {
            let fare = field(record, *id);
            Ok(!agency_dropped.contains(fare)
                && (!with_rules.contains(fare) || with_kept_rules.contains(fare)))
        },
    )?;

    // Fares V2. An area that loses all its stops, and a network that loses
    // all its routes, go with the leg rules that name them.
    let mut areas_with_stops = HashSet::<Id>::new();
    let mut kept_areas = HashSet::<Id>::new();
    io.rewrite(
        "stop_areas.txt",
        |table| Ok((table.col("area_id"), table.col("stop_id"))),
        |(area, stop), record| {
            let area = field(record, *area);
            if !areas_with_stops.contains(area) {
                areas_with_stops.insert(area.into());
            }
            let keep = stops.is_kept(field(record, *stop));
            if keep && !kept_areas.contains(area) {
                kept_areas.insert(area.into());
            }
            Ok(keep)
        },
    )?;
    let mut networks_with_routes = routes.all_networks.clone();
    let mut kept_networks = routes.networks.clone();
    io.rewrite(
        "route_networks.txt",
        |table| Ok((table.col("network_id"), table.col("route_id"))),
        |(network, route), record| {
            let network = field(record, *network);
            if !networks_with_routes.contains(network) {
                networks_with_routes.insert(network.into());
            }
            let keep = route_is_kept(trips, route_kept, field(record, *route));
            if keep && !kept_networks.contains(network) {
                kept_networks.insert(network.into());
            }
            Ok(keep)
        },
    )?;
    let lost_area = |id: &[u8]| areas_with_stops.contains(id) && !kept_areas.contains(id);
    let lost_network = |id: &[u8]| networks_with_routes.contains(id) && !kept_networks.contains(id);
    io.rewrite(
        "areas.txt",
        |table| Ok(table.col("area_id")),
        |id, record| Ok(!lost_area(field(record, *id))),
    )?;
    io.rewrite(
        "networks.txt",
        |table| Ok(table.col("network_id")),
        |id, record| Ok(!lost_network(field(record, *id))),
    )?;
    let mut leg_groups = HashSet::<Id>::new();
    let mut kept_leg_groups = HashSet::<Id>::new();
    io.rewrite(
        "fare_leg_rules.txt",
        |table| {
            Ok((
                table.col("leg_group_id"),
                table.col("network_id"),
                table.col("from_area_id"),
                table.col("to_area_id"),
            ))
        },
        |(group, network, from, to), record| {
            let group = field(record, *group);
            if !group.is_empty() && !leg_groups.contains(group) {
                leg_groups.insert(group.into());
            }
            let keep = !lost_network(field(record, *network))
                && !lost_area(field(record, *from))
                && !lost_area(field(record, *to));
            if keep && !group.is_empty() && !kept_leg_groups.contains(group) {
                kept_leg_groups.insert(group.into());
            }
            Ok(keep)
        },
    )?;
    io.rewrite(
        "fare_transfer_rules.txt",
        |table| Ok([table.col("from_leg_group_id"), table.col("to_leg_group_id")]),
        |groups, record| {
            Ok(groups.iter().all(|column| {
                let group = field(record, *column);
                !leg_groups.contains(group) || kept_leg_groups.contains(group)
            }))
        },
    )
}

fn write_texts(
    io: &mut Io<'_>,
    trips: &Trips,
    stops: &Stops,
    route_kept: &[bool],
    routes: &RouteFields,
    outcome: &StopTimesOutcome,
    window: Option<&Window>,
) -> Result<()> {
    io.rewrite(
        "translations.txt",
        |table| {
            Ok((
                table.col("table_name"),
                table.col("record_id"),
                table.col("record_sub_id"),
            ))
        },
        |(table_name, id, sub_id), record| {
            let id = field(record, *id);
            if id.is_empty() {
                // The row translates a value, not a record.
                return Ok(true);
            }
            Ok(match field(record, *table_name) {
                b"agency" => routes.agency_kept(id),
                b"stops" => stops.is_kept(id),
                b"routes" => route_is_kept(trips, route_kept, id),
                b"trips" => trips.is_kept(id),
                b"stop_times" => {
                    if !trips.is_kept(id) {
                        return Ok(false);
                    }
                    let Some(map) = outcome.sequence_maps.get(id) else {
                        return Ok(true);
                    };
                    let old = sequence(field(record, *sub_id));
                    let Some((_, new)) = map.iter().find(|(from, _)| *from == old) else {
                        return Ok(false);
                    };
                    let new = new.to_string();
                    *record = replaced(record, &[(*sub_id, new.as_bytes())]);
                    true
                }
                _ => true,
            })
        },
    )?;
    io.rewrite(
        "attributions.txt",
        |table| {
            Ok((
                table.col("agency_id"),
                table.col("route_id"),
                table.col("trip_id"),
            ))
        },
        |(agency, route, trip), record| {
            let (route, trip) = (field(record, *route), field(record, *trip));
            Ok(routes.agency_kept(field(record, *agency))
                && (route.is_empty() || route_is_kept(trips, route_kept, route))
                && (trip.is_empty() || trips.is_kept(trip)))
        },
    )?;
    io.rewrite(
        "feed_info.txt",
        |table| Ok((table.col("feed_start_date"), table.col("feed_end_date"))),
        |(start, end), record| {
            if let Some(window) = window {
                let from = gtfs_date(field(record, *start))
                    .map(|date| format_gtfs_date(date.max(window.start).min(window.end)));
                let to = gtfs_date(field(record, *end))
                    .map(|date| format_gtfs_date(date.min(window.end).max(window.start)));
                let mut changes: Vec<(Option<usize>, &[u8])> = Vec::new();
                if let Some(from) = &from {
                    changes.push((*start, from.as_bytes()));
                }
                if let Some(to) = &to {
                    changes.push((*end, to.as_bytes()));
                }
                *record = replaced(record, &changes);
            }
            Ok(true)
        },
    )
}

/// Files that the filter does not know go to the output unchanged.
fn copy_other_files(io: &mut Io<'_>) -> Result<()> {
    for name in io.source.names()? {
        if io.handled.contains(&name) || !io.sink.wants(&name) {
            continue;
        }
        let large = io.large(&name);
        if let Some(mut read) = io.source.read(&name)? {
            io.sink
                .copy(&name, &mut read, large)
                .with_context(|| format!("copying {name}"))?;
        }
    }
    Ok(())
}
