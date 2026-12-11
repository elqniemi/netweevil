//! Streaming GTFS import into the pattern layout.
//!
//! No table is held as text and no per-date record is created. The peak
//! memory is the timetable itself, the id tables, and the points of the
//! shapes in use.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use csv::{ByteRecord, Reader};
use rayon::prelude::*;
use time::Date;
use zip::ZipArchive;

use super::build::{Call, PatternBuilder};
use super::file::{Strings, temporary_sibling};
use super::intern::{Interner, NONE};
use super::router::stop_grid;
use super::{
    Header, LONG_SHAPE, MODES, PatternTimetable, RULE_DESTINATION, RULE_ORIGIN, SCHEMA_VERSION,
    STOP_MASK, StoredRule,
};
use netweevil_transit::TransitTimetableLayout;
use netweevil_transit::internals::{
    StopTimeRow, interpolate_stop_times, parse_gtfs_date, parse_gtfs_time, parse_iso_date,
    parse_pickup_drop_off,
};
use netweevil_transit::{GtfsClipOptions, GtfsClipReport, clip_gtfs};
use netweevil_transit::{TransitFeedManifest, TransitMode};

/// Longest calendar that is imported without an explicit service window.
pub const MAX_AUTOMATIC_SERVICE_DAYS: u32 = 1100;

/// Stop times held at once when `stop_times.txt` is not grouped by trip.
const UNGROUPED_ROWS_PER_PASS: u64 = 8_000_000;

/// What to import. Without a service window the whole calendar of the feed is
/// imported.
#[derive(Debug, Clone, Default)]
pub struct PatternImportOptions {
    pub name: String,
    pub source_label: String,
    /// First service date (`YYYY-MM-DD`); default: the first of the calendar.
    pub service_start_date: Option<String>,
    /// Service days from the first one; default: up to the end of the
    /// calendar.
    pub service_days: Option<u32>,
    /// Keep only a part of the feed.
    pub clip: Option<GtfsClipOptions>,
}

#[derive(Debug, Clone)]
pub struct PatternImportSummary {
    pub service_start_date: String,
    pub service_days: u32,
    pub agency_timezone: String,
    pub time_origin_unix_s: i64,
    pub stop_count: usize,
    pub route_count: usize,
    /// GTFS trips that run on at least one imported date.
    pub trip_count: usize,
    pub pattern_count: usize,
    /// Rides between two successive calls, counted once per trip and not per
    /// service date.
    pub connection_count: u64,
    /// Transfer rules of the feed, expanded to stop pairs.
    pub transfer_rule_count: u64,
    pub bound_stop_count: usize,
    pub diagnostics: Vec<String>,
}

impl PatternImportSummary {
    /// The manifest of the feed, without transfer tables.
    pub fn manifest(
        &self,
        feed_id: &str,
        source_path: &str,
        imported_at: String,
        bundle_path: &Path,
    ) -> TransitFeedManifest {
        TransitFeedManifest {
            feed_id: feed_id.to_string(),
            label: format!("GTFS transit feed {feed_id}"),
            source_path: source_path.to_string(),
            imported_at,
            service_start_date: self.service_start_date.clone(),
            service_days: self.service_days,
            agency_timezone: self.agency_timezone.clone(),
            time_origin_unix_s: self.time_origin_unix_s,
            stop_count: self.stop_count as u64,
            route_count: self.route_count as u64,
            trip_count: self.trip_count as u64,
            connection_count: self.connection_count,
            timetable: TransitTimetableLayout::Patterns,
            bundle_path: bundle_path.display().to_string(),
            stop_binding_source_path: None,
            bound_stop_count: self.bound_stop_count as u64,
            transfer_tables: Vec::new(),
            origin: None,
        }
    }
}

impl PatternTimetable {
    pub fn summary(&self) -> PatternImportSummary {
        PatternImportSummary {
            service_start_date: self.header.service_dates[0].clone(),
            service_days: self.header.service_dates.len() as u32,
            agency_timezone: self.header.agency_timezone.clone(),
            time_origin_unix_s: self.header.time_origin_unix_s,
            stop_count: self.stop_count(),
            route_count: self.route_ids.len(),
            trip_count: self.trip_ids.len(),
            pattern_count: self.pattern_count(),
            connection_count: self.header.connection_count,
            transfer_rule_count: self.header.transfer_rule_count,
            bound_stop_count: self.header.bindings.len(),
            diagnostics: self.header.import_diagnostics.clone(),
        }
    }
}

/// Imports a GTFS zip or directory. `work_path` names a file next to which
/// the filtered copy of the feed is written while `options.clip` is applied;
/// use the path of the bundle to come.
pub fn import_gtfs_patterns(
    source: impl AsRef<Path>,
    work_path: impl AsRef<Path>,
    options: &PatternImportOptions,
) -> Result<(PatternTimetable, Option<GtfsClipReport>)> {
    let source = source.as_ref();
    let Some(clip) = &options.clip else {
        return Ok((import(source, options)?, None));
    };
    let clipped = temporary_sibling(work_path.as_ref(), "clip");
    let mut clip = clip.clone();
    // The filter needs a first day to have a window at all.
    clip.service_start_date = options.service_start_date.clone();
    clip.service_days = options
        .service_start_date
        .as_ref()
        .map(|_| options.service_days.unwrap_or(MAX_AUTOMATIC_SERVICE_DAYS));
    let result = clip_gtfs(source, &clipped, &clip).and_then(|report| {
        let mut timetable = import(&clipped, options)?;
        timetable.header.import_diagnostics.push(report.summary());
        Ok((timetable, Some(report)))
    });
    let _ = std::fs::remove_file(&clipped);
    result
}

fn import(source: &Path, options: &PatternImportOptions) -> Result<PatternTimetable> {
    let mut feed = Feed::open(source)?;
    let timezone = read_timezone(&mut feed)?;
    let mut calendar = read_calendar(&mut feed, options)?;
    let (time_origin_unix_s, day_offsets_s) =
        netweevil_transit::internals::service_time_basis(&timezone, &calendar.dates)?;

    let mut timetable = PatternTimetable {
        header: Header {
            schema_version: SCHEMA_VERSION,
            feed_id: options.name.clone(),
            source_label: options.source_label.clone(),
            agency_timezone: timezone,
            time_origin_unix_s,
            service_dates: calendar.dates.iter().map(Date::to_string).collect(),
            day_offsets_s,
            day_words: calendar.words as u32,
            ..Header::default()
        },
        ..PatternTimetable::default()
    };
    let stops = read_stops(&mut feed)?;
    let routes = read_routes(&mut feed)?;
    let mut trips = read_trips(&mut feed, &routes, &calendar)?;
    read_shapes(&mut feed, &mut trips, &mut timetable)?;
    let rules = read_rules(&mut feed, &stops, &routes, &trips)?;
    let frequencies = read_frequencies(&mut feed, &trips)?;

    let mut builder = PatternBuilder::default();
    let mut add = TripAdder::new(&trips, &rules, &frequencies);
    let grouped = read_grouped_stop_times(&mut feed, &stops, &trips, &mut |trip, rows| {
        add.add(trip, rows, &mut builder)
    })?;
    if !grouped {
        builder = PatternBuilder::default();
        read_ungrouped_stop_times(
            &mut feed,
            &stops,
            &trips,
            &mut |trip, rows| add.add(trip, rows, &mut builder),
            UNGROUPED_ROWS_PER_PASS,
        )?;
    }
    drop(feed);

    timetable.header.transfer_rule_count = rules.count;
    if rules.timed {
        timetable
            .header
            .import_diagnostics
            .push(netweevil_transit::internals::TIMED_TRANSFER_DIAGNOSTIC.to_string());
    }
    let mut stop_flags = vec![0_u8; stops.points.len()];
    for rule in &rules.restrictive {
        stop_flags[rule.from_stop as usize] |= RULE_ORIGIN;
        stop_flags[rule.to_stop as usize] |= RULE_DESTINATION;
    }
    timetable.stop_flags = stop_flags.into();
    timetable.rules = rules.restrictive.into();

    // GTFS trips: only those that run in the window have a record.
    let retained = |trip: &&u32| trips.record[**trip as usize] != NONE;
    let order = (0..trips.ids.len() as u32).collect::<Vec<_>>();
    timetable.trip_ids = Strings::collect(
        order
            .iter()
            .filter(retained)
            .map(|trip| std::str::from_utf8(trips.ids.get(*trip)).unwrap_or_default()),
    )?;
    let column = |values: &[u32]| {
        order
            .iter()
            .filter(retained)
            .map(|trip| values[*trip as usize])
            .collect::<Vec<_>>()
    };
    timetable.trip_headsigns = column(&trips.headsign).into();
    timetable.trip_shapes = column(&trips.shape).into();
    timetable.headsigns = trips.headsigns.into_strings()?;

    timetable.route_ids = routes.ids.into_strings()?;
    timetable.route_short_names = Strings::collect(routes.short_names.iter().map(String::as_str))?;
    timetable.route_long_names = Strings::collect(routes.long_names.iter().map(String::as_str))?;
    timetable.route_modes = routes
        .modes
        .iter()
        .map(|mode| {
            MODES
                .iter()
                .position(|known| known == mode)
                .expect("every mode has a number") as u8
        })
        .collect();

    let mut stops_by_id = (0..stops.points.len() as u32).collect::<Vec<_>>();
    stops_by_id.par_sort_unstable_by_key(|stop| stops.ids.get(*stop));
    timetable.stops_by_id = stops_by_id.into();
    timetable.stop_ids = stops.ids.into_strings()?;
    timetable.stop_names = Strings::collect(stops.names.iter().map(String::as_str))?;
    timetable.stop_points = stops.points.into();
    let (cells, offsets, grid_stops) = stop_grid(&timetable.stop_points);
    timetable.grid_cells = cells.into();
    timetable.grid_offsets = offsets.into();
    timetable.grid_stops = grid_stops.into();
    let walks = timetable.compute_walks(super::STORED_WALK_RADIUS_M)?;
    timetable.walk_offsets = walks.offsets;
    timetable.walk_stops = walks.stops;
    timetable.walk_distances_m = walks.distances_m;

    builder.finish(&mut timetable, &mut calendar.sets)?;
    timetable.day_sets = calendar.sets.values().to_vec().into();
    timetable.check()?;
    Ok(timetable)
}

// --- Input -------------------------------------------------------------------

/// The tables of a GTFS zip or directory, read one at a time.
enum Feed {
    Dir(PathBuf),
    Zip(Box<ZipArchive<BufReader<File>>>),
}

impl Feed {
    fn open(path: &Path) -> Result<Self> {
        if path.is_dir() {
            return Ok(Self::Dir(path.to_path_buf()));
        }
        let file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
        let archive = ZipArchive::new(BufReader::new(file)).context("opening GTFS zip")?;
        Ok(Self::Zip(Box::new(archive)))
    }

    /// Reads a table; `None` when the feed has no such file.
    fn table<R>(
        &mut self,
        name: &str,
        read: impl FnOnce(&mut Table<'_>) -> Result<R>,
    ) -> Result<Option<R>> {
        let source = match self {
            Self::Dir(dir) => {
                let path = dir.join(name);
                if !path.exists() {
                    return Ok(None);
                }
                Source::File(
                    File::open(&path).with_context(|| format!("opening {}", path.display()))?,
                )
            }
            Self::Zip(archive) => {
                if archive.index_for_name(name).is_none() {
                    return Ok(None);
                }
                Source::Entry(archive, name)
            }
        };
        read_ahead(source, |input| {
            let mut reader = csv::ReaderBuilder::new()
                .buffer_capacity(1 << 18)
                .from_reader(input);
            let headers = reader
                .byte_headers()?
                .iter()
                .map(|header| {
                    String::from_utf8_lossy(header)
                        .trim_start_matches('\u{feff}')
                        .to_string()
                })
                .collect();
            read(&mut Table { reader, headers })
        })
        .with_context(|| format!("reading {name}"))
        .map(Some)
    }

    fn required<R>(
        &mut self,
        name: &str,
        read: impl FnOnce(&mut Table<'_>) -> Result<R>,
    ) -> Result<R> {
        self.table(name, read)?
            .with_context(|| format!("GTFS feed is missing required {name}"))
    }
}

/// The bytes of one table.
enum Source<'a> {
    File(File),
    Entry(&'a mut ZipArchive<BufReader<File>>, &'a str),
}

impl Source<'_> {
    fn open<R>(self, read: impl FnOnce(&mut dyn Read) -> R) -> Result<R> {
        Ok(match self {
            Self::File(mut file) => read(&mut file),
            Self::Entry(archive, name) => read(
                &mut archive
                    .by_name(name)
                    .context("opening the table in the GTFS zip")?,
            ),
        })
    }
}

/// Runs `read` on `source` while another thread inflates the next blocks.
#[cfg(not(target_family = "wasm"))]
fn read_ahead<R>(
    source: Source<'_>,
    read: impl FnOnce(Box<dyn Read + '_>) -> Result<R>,
) -> Result<R> {
    use std::sync::mpsc::{Receiver, sync_channel};

    const BLOCK: usize = 1 << 18;

    struct Blocks {
        blocks: Receiver<std::io::Result<Vec<u8>>>,
        block: Vec<u8>,
        position: usize,
    }
    impl Read for Blocks {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            while self.position == self.block.len() {
                match self.blocks.recv() {
                    Ok(block) => self.block = block?,
                    Err(_) => return Ok(0),
                }
                self.position = 0;
            }
            let count = out.len().min(self.block.len() - self.position);
            out[..count].copy_from_slice(&self.block[self.position..self.position + count]);
            self.position += count;
            Ok(count)
        }
    }

    std::thread::scope(|scope| {
        let (send, blocks) = sync_channel(8);
        scope.spawn(move || {
            let opened = source.open(|input| {
                loop {
                    let mut block = Vec::with_capacity(BLOCK);
                    let result = input.take(BLOCK as u64).read_to_end(&mut block);
                    let message = match result {
                        Ok(0) => return,
                        Ok(_) => Ok(block),
                        Err(error) => Err(error),
                    };
                    let failed = message.is_err();
                    // The reader hangs up when it stops early.
                    if send.send(message).is_err() || failed {
                        return;
                    }
                }
            });
            if let Err(error) = opened {
                send.send(Err(std::io::Error::other(error))).ok();
            }
        });
        read(Box::new(Blocks {
            blocks,
            block: Vec::new(),
            position: 0,
        }))
    })
}

#[cfg(target_family = "wasm")]
fn read_ahead<R>(
    source: Source<'_>,
    read: impl FnOnce(Box<dyn Read + '_>) -> Result<R>,
) -> Result<R> {
    source.open(|input| read(Box::new(input)))?
}

struct Table<'a> {
    reader: Reader<Box<dyn Read + 'a>>,
    headers: Vec<String>,
}

impl Table<'_> {
    fn optional(&self, name: &str) -> Option<usize> {
        self.headers.iter().position(|header| header == name)
    }

    fn column(&self, name: &str) -> Result<usize> {
        self.optional(name)
            .with_context(|| format!("missing required GTFS column '{name}'"))
    }

    fn rows(&mut self, mut visit: impl FnMut(&ByteRecord) -> Result<()>) -> Result<()> {
        let mut record = ByteRecord::new();
        while self.reader.read_byte_record(&mut record)? {
            visit(&record)?;
        }
        Ok(())
    }
}

fn bytes(record: &ByteRecord, column: usize) -> &[u8] {
    record.get(column).unwrap_or_default()
}

fn text(record: &ByteRecord, column: usize) -> Result<&str> {
    std::str::from_utf8(bytes(record, column)).context("a value is not UTF-8")
}

/// A trimmed value that is not empty.
fn value(record: &ByteRecord, column: Option<usize>) -> Result<Option<&str>> {
    let Some(column) = column else {
        return Ok(None);
    };
    Ok(Some(text(record, column)?.trim()).filter(|value| !value.is_empty()))
}

// --- Calendar ----------------------------------------------------------------

struct Calendar {
    dates: Vec<Date>,
    words: usize,
    /// Distinct service-day bitsets.
    sets: Interner<u64>,
    services: Interner<u8>,
    /// Bitset of each service, or [`NONE`] when it has no day in the window.
    service_set: Vec<u32>,
}

fn read_timezone(feed: &mut Feed) -> Result<String> {
    feed.required("agency.txt", |table| {
        let column = table.column("agency_timezone")?;
        let mut timezone = None::<String>;
        table.rows(|record| {
            let name = text(record, column)?.trim();
            let parsed: chrono_tz::Tz = name
                .parse()
                .with_context(|| format!("invalid agency_timezone '{name}'"))?;
            if timezone
                .as_deref()
                .is_some_and(|known| known != parsed.name())
            {
                bail!("all agencies in one GTFS feed must use the same agency_timezone");
            }
            timezone = Some(parsed.name().to_string());
            Ok(())
        })?;
        timezone.context("GTFS agency.txt has no agency rows")
    })
}

const WEEKDAYS: [&str; 7] = [
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
    "sunday",
];

/// Visits `(service, weekdays, first date, last date)` of `calendar.txt`.
fn weekly_services(
    feed: &mut Feed,
    mut visit: impl FnMut(&[u8], [bool; 7], Date, Date) -> Result<()>,
) -> Result<()> {
    feed.table("calendar.txt", |table| {
        let service = table.column("service_id")?;
        let mut days = [0; 7];
        for (day, name) in days.iter_mut().zip(WEEKDAYS) {
            *day = table.column(name)?;
        }
        let (start, end) = (table.column("start_date")?, table.column("end_date")?);
        table.rows(|record| {
            visit(
                bytes(record, service),
                days.map(|day| bytes(record, day) == b"1"),
                parse_gtfs_date(text(record, start)?)?,
                parse_gtfs_date(text(record, end)?)?,
            )
        })
    })?;
    Ok(())
}

/// Visits `(service, date, exception type)` of `calendar_dates.txt`.
fn service_exceptions(
    feed: &mut Feed,
    mut visit: impl FnMut(&[u8], Date, &[u8]) -> Result<()>,
) -> Result<()> {
    feed.table("calendar_dates.txt", |table| {
        let service = table.column("service_id")?;
        let date = table.column("date")?;
        let exception = table.column("exception_type")?;
        let mut known = None::<(Vec<u8>, Date)>;
        table.rows(|record| {
            let raw = bytes(record, date);
            let parsed = match &known {
                Some((text, date)) if text == raw => *date,
                _ => parse_gtfs_date(text(record, date)?)?,
            };
            known = Some((raw.to_vec(), parsed));
            visit(bytes(record, service), parsed, bytes(record, exception))
        })
    })?;
    Ok(())
}

/// First and last date on which any service may run.
fn calendar_span(feed: &mut Feed) -> Result<(Date, Date)> {
    let mut span = None::<(Date, Date)>;
    let mut include = |first: Date, last: Date| {
        span = Some(span.map_or((first, last), |(start, end)| {
            (start.min(first), end.max(last))
        }));
    };
    weekly_services(feed, |_, days, start, end| {
        if start <= end && days.contains(&true) {
            include(start, end);
        }
        Ok(())
    })?;
    service_exceptions(feed, |_, date, exception| {
        if exception == b"1" {
            include(date, date);
        }
        Ok(())
    })?;
    span.context("the GTFS calendar has no service day")
}

fn read_calendar(feed: &mut Feed, options: &PatternImportOptions) -> Result<Calendar> {
    let start = options
        .service_start_date
        .as_deref()
        .map(parse_iso_date)
        .transpose()?;
    ensure!(
        options.service_days != Some(0),
        "service_days must be greater than zero"
    );
    let (start, days) = match (start, options.service_days) {
        (Some(start), Some(days)) => (start, days),
        (start, days) => {
            let (first, last) = calendar_span(feed)?;
            let start = start.unwrap_or(first);
            let left = u32::try_from((last - start).whole_days() + 1)
                .ok()
                .filter(|days| *days > 0)
                .with_context(|| {
                    format!("the GTFS calendar runs from {first} to {last}; it ends before {start}")
                })?;
            let days = days.map_or(left, |days| days.min(left));
            ensure!(
                days <= MAX_AUTOMATIC_SERVICE_DAYS,
                "the GTFS calendar runs from {first} to {last}, {days} days; the limit without a service window is {MAX_AUTOMATIC_SERVICE_DAYS} days; set the first service date and the number of service days"
            );
            (start, days)
        }
    };
    let dates = (0..days)
        .map(|day| {
            start
                .checked_add(time::Duration::days(i64::from(day)))
                .context("the service window is out of range")
        })
        .collect::<Result<Vec<_>>>()?;
    let day_of = |date: Date| {
        usize::try_from((date - start).whole_days())
            .ok()
            .filter(|day| *day < dates.len())
    };

    let words = dates.len().div_ceil(64);
    let mut services = Interner::<u8>::default();
    let mut active = Vec::<u64>::new();
    let mut row = |id: &[u8]| -> Result<usize> {
        let (service, added) = services.intern(id)?;
        if added {
            active.resize(active.len() + words, 0);
        }
        Ok(service as usize * words)
    };
    // Each visit needs both tables; keep the borrow of `active` inside.
    let mut changes = Vec::<(usize, usize, bool)>::new();
    let mut weekly = Vec::<(usize, [bool; 7], Date, Date)>::new();
    weekly_services(feed, |id, days, first, last| {
        weekly.push((row(id)?, days, first, last));
        Ok(())
    })?;
    service_exceptions(feed, |id, date, exception| {
        let Some(day) = day_of(date) else {
            return Ok(());
        };
        let row = row(id)?;
        match exception {
            b"1" => changes.push((row, day, true)),
            b"2" => changes.push((row, day, false)),
            _ => {}
        }
        Ok(())
    })?;
    for (row, days, first, last) in weekly {
        let from = day_of(first).unwrap_or(if first < start { 0 } else { dates.len() });
        for (day, date) in dates.iter().enumerate().skip(from) {
            if *date > last {
                break;
            }
            if days[date.weekday().number_days_from_monday() as usize] {
                active[row + day / 64] |= 1 << (day % 64);
            }
        }
    }
    for (row, day, runs) in changes {
        let word = &mut active[row + day / 64];
        if runs {
            *word |= 1 << (day % 64);
        } else {
            *word &= !(1 << (day % 64));
        }
    }

    let mut sets = Interner::<u64>::default();
    let service_set = active
        .chunks_exact(words)
        .map(|set| {
            if set.iter().all(|word| *word == 0) {
                Ok(NONE)
            } else {
                Ok(sets.intern(set)?.0)
            }
        })
        .collect::<Result<Vec<_>>>()?;
    Ok(Calendar {
        dates,
        words,
        sets,
        services,
        service_set,
    })
}

// --- Stops, routes, trips, shapes ---------------------------------------------

struct Stops {
    ids: Interner<u8>,
    names: Vec<String>,
    points: Vec<[f64; 2]>,
    /// Stations and their stops, for transfer rules between stations.
    stations: HashMap<Vec<u8>, Vec<u32>>,
}

fn read_stops(feed: &mut Feed) -> Result<Stops> {
    feed.required("stops.txt", |table| {
        let id = table.column("stop_id")?;
        let (lat, lon) = (table.column("stop_lat")?, table.column("stop_lon")?);
        let name = table.optional("stop_name");
        let location_type = table.optional("location_type");
        let parent = table.optional("parent_station");
        let mut stops = Stops {
            ids: Interner::default(),
            names: Vec::new(),
            points: Vec::new(),
            stations: HashMap::new(),
        };
        let mut parents = Vec::<(Vec<u8>, u32)>::new();
        table.rows(|record| {
            let stop_id = bytes(record, id);
            let kind = location_type.map_or(&[][..], |column| bytes(record, column));
            if kind.trim_ascii() == b"1" {
                stops.stations.entry(stop_id.to_vec()).or_default();
            }
            if (!kind.is_empty() && kind != b"0") || stop_id.is_empty() {
                return Ok(());
            }
            text(record, id)?;
            let number = |column| -> Result<f64> {
                let raw = text(record, column)?;
                raw.parse()
                    .with_context(|| format!("invalid coordinate '{raw}'"))
            };
            let point = [number(lon)?, number(lat)?];
            let label = text(record, name.unwrap_or(id))?.to_string();
            let (stop, added) = stops.ids.intern(stop_id)?;
            if added {
                stops.names.push(label);
                stops.points.push(point);
            } else {
                stops.names[stop as usize] = label;
                stops.points[stop as usize] = point;
            }
            if let Some(parent) = value(record, parent)? {
                parents.push((parent.as_bytes().to_vec(), stop));
            }
            Ok(())
        })?;
        ensure!(
            stops.points.len() <= STOP_MASK as usize,
            "the GTFS feed has too many stops"
        );
        for (parent, stop) in parents {
            if let Some(children) = stops.stations.get_mut(&parent) {
                children.push(stop);
            } else if let Some(own) = stops.ids.find(&parent) {
                // A stop that is named as a parent without being a station.
                stops.stations.insert(parent, vec![own, stop]);
            }
        }
        Ok(stops)
    })
}

impl Stops {
    /// The stops that a transfer rule names: a stop, or a station's stops.
    fn group(&self, id: &str) -> Option<Vec<u32>> {
        if let Some(children) = self.stations.get(id.as_bytes()) {
            return Some(children.clone());
        }
        self.ids.find(id.as_bytes()).map(|stop| vec![stop])
    }
}

#[derive(Default)]
struct Routes {
    ids: Interner<u8>,
    short_names: Vec<String>,
    long_names: Vec<String>,
    modes: Vec<TransitMode>,
}

fn read_routes(feed: &mut Feed) -> Result<Routes> {
    feed.required("routes.txt", |table| {
        let id = table.column("route_id")?;
        let kind = table.column("route_type")?;
        let short_name = table.optional("route_short_name");
        let long_name = table.optional("route_long_name");
        let mut routes = Routes::default();
        table.rows(|record| {
            if text(record, id)?.is_empty() {
                return Ok(());
            }
            let name = |column: Option<usize>| -> Result<String> {
                Ok(column
                    .map(|column| text(record, column))
                    .transpose()?
                    .unwrap_or_default()
                    .to_string())
            };
            let (short_name, long_name) = (name(short_name)?, name(long_name)?);
            let mode = TransitMode::from_gtfs_route_type(text(record, kind)?);
            let (route, added) = routes.ids.intern(bytes(record, id))?;
            if added {
                routes.short_names.push(short_name);
                routes.long_names.push(long_name);
                routes.modes.push(mode);
            } else {
                let route = route as usize;
                routes.short_names[route] = short_name;
                routes.long_names[route] = long_name;
                routes.modes[route] = mode;
            }
            Ok(())
        })?;
        Ok(routes)
    })
}

/// All trips of `trips.txt`, by order of first appearance.
#[derive(Default)]
struct Trips {
    ids: Interner<u8>,
    route: Vec<u32>,
    /// Service-day bitset, or [`NONE`] for a trip that never runs in the
    /// window or has no known route.
    days: Vec<u32>,
    headsign: Vec<u32>,
    /// Number of the trip among those that run, or [`NONE`].
    record: Vec<u32>,
    /// Shape id entry while reading; then the index of the stored shape.
    shape: Vec<u32>,
    headsigns: Interner<u8>,
    shape_ids: Interner<u8>,
}

fn read_trips(feed: &mut Feed, routes: &Routes, calendar: &Calendar) -> Result<Trips> {
    feed.required("trips.txt", |table| {
        let (id, route, service) = (
            table.column("trip_id")?,
            table.column("route_id")?,
            table.column("service_id")?,
        );
        let headsign = table.optional("trip_headsign");
        let shape = table.optional("shape_id");
        let mut trips = Trips::default();
        table.rows(|record| {
            let trip_id = text(record, id)?;
            if trip_id.is_empty() {
                return Ok(());
            }
            let route = routes.ids.find(bytes(record, route)).unwrap_or(NONE);
            let days = calendar
                .services
                .find(bytes(record, service))
                .map_or(NONE, |service| calendar.service_set[service as usize]);
            let days = if route == NONE { NONE } else { days };
            let sign = headsign.map_or(Ok(""), |column| text(record, column))?;
            let (trip, added) = trips.ids.intern(trip_id.as_bytes())?;
            let trip = trip as usize;
            if added {
                for column in [
                    &mut trips.route,
                    &mut trips.days,
                    &mut trips.headsign,
                    &mut trips.shape,
                ] {
                    column.push(NONE);
                }
            }
            trips.route[trip] = route;
            trips.days[trip] = days;
            if days != NONE {
                trips.headsign[trip] = trips.headsigns.intern(sign.as_bytes())?.0;
                trips.shape[trip] = match shape.map(|column| bytes(record, column)) {
                    Some(shape) if !shape.is_empty() => trips.shape_ids.intern(shape)?.0,
                    _ => NONE,
                };
            }
            Ok(())
        })?;
        let mut records = 0;
        trips.record = trips
            .days
            .iter()
            .map(|days| {
                if *days == NONE {
                    return NONE;
                }
                records += 1;
                records - 1
            })
            .collect();
        Ok(trips)
    })
}

/// The rows of `shapes.txt` that trips use. A coordinate with at most seven
/// decimals is exact as an integer of 1e-7 degrees; rows with a longer one
/// are also kept as `f64`.
#[derive(Default)]
struct ShapePoints {
    e7: Vec<[i32; 2]>,
    /// By row, ascending.
    long: Vec<(u32, [f64; 2])>,
}

impl ShapePoints {
    fn push(&mut self, point: [f64; 2]) {
        let scaled = point.map(|value| (value * 1e7).round());
        let exact = (0..2).all(|axis| {
            scaled[axis].abs() <= f64::from(i32::MAX) && scaled[axis] / 1e7 == point[axis]
        });
        if !exact {
            self.long.push((self.e7.len() as u32, point));
        }
        self.e7.push(scaled.map(|value| value as i32));
    }

    fn long(&self, row: u32) -> Option<[f64; 2]> {
        self.long
            .binary_search_by_key(&row, |(row, _)| *row)
            .ok()
            .map(|index| self.long[index].1)
    }

    fn get(&self, row: u32) -> [f64; 2] {
        self.long(row)
            .unwrap_or_else(|| self.e7[row as usize].map(|value| f64::from(value) / 1e7))
    }
}

fn read_shapes(feed: &mut Feed, trips: &mut Trips, timetable: &mut PatternTimetable) -> Result<()> {
    let mut points = ShapePoints::default();
    let mut sequences = Vec::<u32>::new();
    // Successive rows of one shape: (shape id entry, first row).
    let mut runs = Vec::<(u32, usize)>::new();
    feed.table("shapes.txt", |table| {
        let id = table.column("shape_id")?;
        let (lat, lon) = (table.column("shape_pt_lat")?, table.column("shape_pt_lon")?);
        let sequence = table.column("shape_pt_sequence")?;
        let mut current = (Vec::<u8>::new(), None);
        table.rows(|record| {
            let shape_id = bytes(record, id);
            if shape_id != current.0 {
                current = (shape_id.to_vec(), trips.shape_ids.find(shape_id));
                if let Some(shape) = current.1 {
                    runs.push((shape, sequences.len()));
                }
            }
            if current.1.is_none() {
                return Ok(());
            }
            points.push([text(record, lon)?.parse()?, text(record, lat)?.parse()?]);
            sequences.push(text(record, sequence)?.parse().unwrap_or_default());
            Ok(())
        })
    })?;

    // Rows of each shape in sequence order.
    let mut rows_of = runs
        .iter()
        .enumerate()
        .map(|(run, (shape, start))| {
            let end = runs
                .get(run + 1)
                .map_or(sequences.len(), |(_, start)| *start);
            (*shape, *start..end)
        })
        .collect::<Vec<_>>();
    rows_of.sort_by_key(|(shape, _)| *shape);
    let mut order = Vec::<u32>::new();
    let mut ranges = Vec::<[u64; 2]>::new();
    let mut short = Vec::<[i32; 2]>::with_capacity(sequences.len());
    let mut long = Vec::<[f64; 2]>::new();
    let mut index_of = vec![NONE; trips.shape_ids.len()];
    for group in rows_of.chunk_by(|left, right| left.0 == right.0) {
        order.clear();
        for (_, rows) in group {
            order.extend(rows.clone().map(|row| row as u32));
        }
        // Shapes with fewer than two points are no line.
        if order.len() < 2 {
            continue;
        }
        order.sort_by_key(|row| sequences[*row as usize]);
        index_of[group[0].0 as usize] = ranges.len() as u32;
        if order.iter().any(|row| points.long(*row).is_some()) {
            let start = long.len() as u64;
            long.extend(order.iter().map(|row| points.get(*row)));
            ranges.push([start | LONG_SHAPE, long.len() as u64]);
        } else {
            let start = short.len() as u64;
            short.extend(order.iter().map(|row| points.e7[*row as usize]));
            ranges.push([start, short.len() as u64]);
        }
    }
    timetable.shape_ranges = ranges.into();
    timetable.shape_points_e7 = short.into();
    timetable.shape_points = long.into();
    for shape in &mut trips.shape {
        if *shape != NONE {
            *shape = index_of[*shape as usize];
        }
    }
    trips.shape_ids = Interner::default();
    Ok(())
}

// --- Transfer rules and frequencies --------------------------------------------

#[derive(Default)]
struct Rules {
    /// Rules of the stop pairs on which at least one rule forbids or delays a
    /// transfer. On other pairs the rules change nothing.
    restrictive: Vec<StoredRule>,
    /// Trips (of `trips.txt`) that a restrictive rule names.
    named_trips: HashSet<u32>,
    count: u64,
    timed: bool,
}

fn read_rules(feed: &mut Feed, stops: &Stops, routes: &Routes, trips: &Trips) -> Result<Rules> {
    let mut rules = Rules::default();
    let mut all = Vec::<StoredRule>::new();
    feed.table("transfers.txt", |table| {
        let kind = table.column("transfer_type")?;
        let minimum = table.optional("min_transfer_time");
        let stop_columns = ["from_stop_id", "to_stop_id"].map(|name| (name, table.optional(name)));
        let route_columns =
            ["from_route_id", "to_route_id"].map(|name| (name, table.optional(name)));
        let trip_columns = ["from_trip_id", "to_trip_id"].map(|name| (name, table.optional(name)));
        table.rows(|record| {
            let kind = text(record, kind)?.trim();
            match kind {
                "" | "0" | "1" | "2" | "3" => {}
                "4" | "5" => bail!(
                    "GTFS in-seat transfer types 4 and 5 are not supported; linked vehicle trips require explicit continuation modelling"
                ),
                _ => bail!("invalid GTFS transfer_type '{kind}'"),
            }
            let mut stop_groups = Vec::with_capacity(2);
            let mut route_selectors = [NONE; 2];
            let mut trip_selectors = [NONE; 2];
            let mut inactive = false;
            for side in 0..2 {
                let (name, column) = stop_columns[side];
                let id = value(record, column)?.with_context(|| {
                    format!("transfers.txt requires {name} for transfer types 0–3")
                })?;
                stop_groups.push(
                    stops
                        .group(id)
                        .with_context(|| format!("transfers.txt references unknown {name}"))?,
                );
                let (route_name, route_column) = route_columns[side];
                if let Some(id) = value(record, route_column)? {
                    route_selectors[side] = routes
                        .ids
                        .find(id.as_bytes())
                        .with_context(|| format!("unknown transfer {route_name} '{id}'"))?;
                }
                let (trip_name, trip_column) = trip_columns[side];
                if let Some(id) = value(record, trip_column)? {
                    let trip = trips
                        .ids
                        .find(id.as_bytes())
                        .with_context(|| format!("unknown transfer {trip_name} '{id}'"))?;
                    if route_selectors[side] != NONE
                        && route_selectors[side] != trips.route[trip as usize]
                    {
                        bail!(
                            "transfer {trip_name} '{id}' does not belong to its specified {route_name}"
                        );
                    }
                    if trips.days[trip as usize] == NONE {
                        inactive = true;
                        continue;
                    }
                    trip_selectors[side] = trip;
                    // A trip selector takes precedence over its route selector.
                    route_selectors[side] = NONE;
                }
            }
            let minimum = value(record, minimum)?;
            if kind == "2" && minimum.is_none() {
                bail!("GTFS transfer_type 2 requires min_transfer_time");
            }
            let min_transfer_time_s = minimum
                .map(str::parse::<u32>)
                .transpose()
                .context("invalid min_transfer_time")?
                .unwrap_or_default();
            if inactive {
                return Ok(());
            }
            rules.timed |= kind == "1";
            for &from_stop in &stop_groups[0] {
                for &to_stop in &stop_groups[1] {
                    all.push(StoredRule {
                        from_stop,
                        to_stop,
                        from_route: route_selectors[0],
                        to_route: route_selectors[1],
                        from_trip: trip_selectors[0],
                        to_trip: trip_selectors[1],
                        forbidden: u32::from(kind == "3"),
                        min_transfer_time_s,
                    });
                }
            }
            Ok(())
        })
    })?;
    rules.count = all.len() as u64;
    all.sort_by_key(|rule| {
        (
            rule.from_stop,
            rule.to_stop,
            std::cmp::Reverse(rule.specificity()),
            rule.selectors(),
        )
    });
    for pair in all.chunk_by(|a, b| (a.from_stop, a.to_stop) == (b.from_stop, b.to_stop)) {
        if pair
            .windows(2)
            .any(|rules| rules[0].selectors() == rules[1].selectors())
        {
            bail!("duplicate or ambiguous GTFS transfer rule scope");
        }
        if pair
            .iter()
            .any(|rule| rule.forbidden != 0 || rule.min_transfer_time_s > 0)
        {
            for rule in pair {
                rules.named_trips.extend(
                    [rule.from_trip, rule.to_trip]
                        .iter()
                        .filter(|t| **t != NONE),
                );
                // Stored rules name the trips by their stored number.
                let record = |trip: u32| trips.record.get(trip as usize).copied().unwrap_or(NONE);
                rules.restrictive.push(StoredRule {
                    from_trip: record(rule.from_trip),
                    to_trip: record(rule.to_trip),
                    ..*rule
                });
            }
        }
    }
    Ok(rules)
}

struct FrequencyWindow {
    start_s: u32,
    end_s: u32,
    headway_s: u32,
}

fn read_frequencies(feed: &mut Feed, trips: &Trips) -> Result<HashMap<u32, Vec<FrequencyWindow>>> {
    let windows = feed.table("frequencies.txt", |table| {
        let trip = table.column("trip_id")?;
        let (start, end) = (table.column("start_time")?, table.column("end_time")?);
        let headway = table.column("headway_secs")?;
        let mut windows = HashMap::<u32, Vec<FrequencyWindow>>::new();
        table.rows(|record| {
            let Some(trip) = trips.running(bytes(record, trip)) else {
                return Ok(());
            };
            let headway_s = text(record, headway)?.parse::<u32>().unwrap_or_default();
            if headway_s == 0 {
                return Ok(());
            }
            let start_s = parse_gtfs_time(text(record, start)?)?;
            let end_s = parse_gtfs_time(text(record, end)?)?;
            if end_s > start_s {
                windows.entry(trip).or_default().push(FrequencyWindow {
                    start_s,
                    end_s,
                    headway_s,
                });
            }
            Ok(())
        })?;
        Ok(windows)
    })?;
    Ok(windows.unwrap_or_default())
}

impl Trips {
    /// A trip that runs on at least one imported date.
    fn running(&self, id: &[u8]) -> Option<u32> {
        self.ids
            .find(id)
            .filter(|trip| self.days[*trip as usize] != NONE)
    }
}

// --- Stop times ----------------------------------------------------------------

type TripSink<'a> = &'a mut dyn FnMut(u32, &mut Vec<StopTimeRow>) -> Result<()>;

/// Hands every trip with its rows in sequence order to `sink`, in one pass
/// that holds one trip. Returns false, after some trips, when the rows of a
/// trip are not all together.
fn read_grouped_stop_times(
    feed: &mut Feed,
    stops: &Stops,
    trips: &Trips,
    sink: TripSink<'_>,
) -> Result<bool> {
    let mut seen = vec![false; trips.ids.len()];
    let mut grouped = true;
    let mut current = NONE;
    let mut rows = Vec::new();
    feed.required("stop_times.txt", |table| {
        scan_stop_times(table, stops, trips, |trip, row| {
            if trip != current {
                if current != NONE {
                    finish_trip(current, &mut rows, sink)?;
                }
                grouped = !std::mem::replace(&mut seen[trip as usize], true);
                current = trip;
            }
            rows.push(row);
            Ok(grouped)
        })
    })?;
    if grouped && current != NONE {
        finish_trip(current, &mut rows, sink)?;
    }
    Ok(grouped)
}

/// The same for a table in any order: passes over ranges of trips that have
/// at most [`UNGROUPED_ROWS_PER_PASS`] rows together.
fn read_ungrouped_stop_times(
    feed: &mut Feed,
    stops: &Stops,
    trips: &Trips,
    sink: TripSink<'_>,
    rows_per_pass: u64,
) -> Result<()> {
    let mut rows_of = vec![0_u32; trips.ids.len()];
    feed.required("stop_times.txt", |table| {
        scan_stop_times(table, stops, trips, |trip, _| {
            rows_of[trip as usize] += 1;
            Ok(true)
        })
    })?;
    let mut from = 0_usize;
    while from < rows_of.len() {
        let mut to = from;
        let mut count = 0_u64;
        while to < rows_of.len() && (to == from || count + u64::from(rows_of[to]) <= rows_per_pass)
        {
            count += u64::from(rows_of[to]);
            to += 1;
        }
        if count > 0 {
            let mut rows = Vec::<(u32, StopTimeRow)>::with_capacity(count as usize);
            feed.required("stop_times.txt", |table| {
                scan_stop_times(table, stops, trips, |trip, row| {
                    if (from..to).contains(&(trip as usize)) {
                        rows.push((trip, row));
                    }
                    Ok(true)
                })
            })?;
            rows.sort_by_key(|(trip, _)| *trip);
            let mut calls = Vec::new();
            for group in rows.chunk_by(|left, right| left.0 == right.0) {
                calls.extend(group.iter().map(|(_, row)| *row));
                finish_trip(group[0].0, &mut calls, sink)?;
            }
        }
        from = to;
    }
    Ok(())
}

fn finish_trip(trip: u32, rows: &mut Vec<StopTimeRow>, sink: TripSink<'_>) -> Result<()> {
    if !rows.is_sorted_by_key(|row| row.sequence) {
        rows.sort_by_key(|row| row.sequence);
    }
    sink(trip, rows)?;
    rows.clear();
    Ok(())
}

/// Visits the rows of the trips that run, at known stops, until `visit`
/// returns false.
fn scan_stop_times(
    table: &mut Table<'_>,
    stops: &Stops,
    trips: &Trips,
    mut visit: impl FnMut(u32, StopTimeRow) -> Result<bool>,
) -> Result<()> {
    let trip = table.column("trip_id")?;
    let arrival = table.column("arrival_time")?;
    let departure = table.column("departure_time")?;
    let stop = table.column("stop_id")?;
    let sequence = table.column("stop_sequence")?;
    let pickup = table.optional("pickup_type");
    let drop_off = table.optional("drop_off_type");
    let mut known = (Vec::<u8>::new(), None::<u32>);
    let mut record = ByteRecord::new();
    while table.reader.read_byte_record(&mut record)? {
        let trip_id = bytes(&record, trip);
        if trip_id != known.0 {
            known.0.clear();
            known.0.extend_from_slice(trip_id);
            known.1 = trips.running(trip_id);
        }
        let Some(trip) = known.1 else {
            continue;
        };
        let Some(stop_index) = stops.ids.find(bytes(&record, stop)) else {
            continue;
        };
        let call_type = |column: Option<usize>| match column.map(|column| bytes(&record, column)) {
            None | Some(b"" | b"0") => Ok(true),
            Some(b"1" | b"2" | b"3") => Ok(false),
            Some(_) => {
                parse_pickup_drop_off(column.map(|column| text(&record, column)).transpose()?)
            }
        };
        let row = StopTimeRow {
            stop_index,
            sequence: text(&record, sequence)?.parse().unwrap_or_default(),
            arrival_s: call_time(&record, arrival)?,
            departure_s: call_time(&record, departure)?,
            pickup_allowed: call_type(pickup)?,
            drop_off_allowed: call_type(drop_off)?,
        };
        if !visit(trip, row)? {
            return Ok(());
        }
    }
    Ok(())
}

fn call_time(record: &ByteRecord, column: usize) -> Result<Option<u32>> {
    let raw = bytes(record, column);
    // HH:MM:SS, the form of nearly every row.
    if let [h1, h2, b':', m1, m2, b':', s1, s2] = *raw {
        let digits = [h1, h2, m1, m2, s1, s2];
        if digits.iter().all(u8::is_ascii_digit) && m1 < b'6' && s1 < b'6' {
            let [h1, h2, m1, m2, s1, s2] = digits.map(|digit| u32::from(digit - b'0'));
            return Ok(Some(
                (h1 * 10 + h2) * 3600 + (m1 * 10 + m2) * 60 + s1 * 10 + s2,
            ));
        }
    }
    let raw = text(record, column)?.trim();
    if raw.is_empty() {
        return Ok(None);
    }
    parse_gtfs_time(raw).map(Some)
}

/// Turns the rows of a trip into vehicle runs.
struct TripAdder<'a> {
    trips: &'a Trips,
    rules: &'a Rules,
    frequencies: &'a HashMap<u32, Vec<FrequencyWindow>>,
    calls: Vec<Call>,
    starts: Vec<u32>,
    scratch: (Vec<u32>, Vec<u32>),
}

impl<'a> TripAdder<'a> {
    fn new(
        trips: &'a Trips,
        rules: &'a Rules,
        frequencies: &'a HashMap<u32, Vec<FrequencyWindow>>,
    ) -> Self {
        Self {
            trips,
            rules,
            frequencies,
            calls: Vec::new(),
            starts: Vec::new(),
            scratch: Default::default(),
        }
    }

    fn add(
        &mut self,
        trip: u32,
        rows: &mut [StopTimeRow],
        builder: &mut PatternBuilder,
    ) -> Result<()> {
        let trip_id = || String::from_utf8_lossy(self.trips.ids.get(trip));
        if rows
            .iter()
            .any(|row| row.arrival_s.is_none() || row.departure_s.is_none())
        {
            interpolate_stop_times(&trip_id(), rows)?;
        }
        self.calls.clear();
        self.calls.extend(rows.iter().map(|row| Call {
            stop: row.stop_index,
            pickup: row.pickup_allowed,
            drop_off: row.drop_off_allowed,
            arrival_s: row.arrival_s.unwrap_or_default(),
            departure_s: row.departure_s.unwrap_or_default(),
        }));
        let Some(first) = self.calls.first() else {
            return Ok(());
        };
        self.starts.clear();
        match self.frequencies.get(&trip) {
            Some(windows) => self.starts.extend(windows.iter().flat_map(|window| {
                (window.start_s..window.end_s).step_by(window.headway_s as usize)
            })),
            None => self.starts.push(first.departure_s),
        }
        if self.starts.is_empty() {
            return Ok(());
        }
        if self
            .calls
            .windows(2)
            .any(|pair| pair[1].arrival_s < pair[0].departure_s)
        {
            bail!("GTFS trip '{}' has decreasing stop times", trip_id());
        }
        let index = trip as usize;
        let record = self.trips.record[index];
        let rule_trip = if self.rules.named_trips.contains(&trip) {
            record
        } else {
            NONE
        };
        builder.add(
            self.trips.route[index],
            rule_trip,
            record,
            self.trips.days[index],
            &self.calls,
            &self.starts,
            &mut self.scratch,
        )
    }
}
