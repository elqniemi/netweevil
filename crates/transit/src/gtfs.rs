use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use csv::StringRecord;
use serde::{Deserialize, Serialize};
use time::Date;

use crate::feed::{GtfsFeed, GtfsTable};
use crate::model::{
    TRANSIT_BUNDLE_SCHEMA_VERSION, TransitBundle, TransitImportOptions, TransitImportSummary,
    TransitMode, TransitRoute, TransitShape, TransitStop, TransitTransferRule, TransitTrip,
};
use crate::run_details::{RunDetailsBuilder, TransitRunDetails};
use crate::shape_points::TransitShapePoints;
use crate::stop_times::{FrequencyWindow, StopTimes, UNKNOWN, build_connections};
use crate::timetable_pack::{ConnectionBounds, decode_connections, write_connections};

pub use crate::feed::GtfsFiles;

pub fn import_gtfs(path: impl AsRef<Path>, options: TransitImportOptions) -> Result<TransitBundle> {
    build_bundle(
        GtfsFeed::open(path.as_ref())?,
        FilteredTables::default(),
        options,
    )
}

/// Transit bundles start with this magic; files without it are rejected.
const TRANSIT_BUNDLE_MAGIC: &[u8; 8] = b"NWTRBN08";

/// First byte of the optional fare section, which follows the connection
/// section. Bundles without fare data have no such section, so they are
/// byte for byte what earlier versions wrote and read.
const FARE_SECTION_VERSION: u8 = 1;

/// First byte of the optional section with the run details. It follows the
/// fare section, or the connection section when there are no fares.
const DETAIL_SECTION_VERSION: u8 = 2;

/// Everything except the connections, which are packed separately.
#[derive(Serialize)]
struct BundleHeaderRef<'a> {
    schema_version: u32,
    feed_id: &'a str,
    source_label: &'a str,
    service_dates: &'a [String],
    agency_timezone: &'a str,
    time_origin_unix_s: i64,
    stops: &'a [TransitStop],
    routes: &'a [TransitRoute],
    trips: &'a [TransitTrip],
    shapes: &'a [TransitShape],
    transfer_rules: &'a [TransitTransferRule],
    import_diagnostics: &'a [String],
}

#[derive(Deserialize)]
struct BundleHeader {
    schema_version: u32,
    feed_id: String,
    source_label: String,
    service_dates: Vec<String>,
    agency_timezone: String,
    time_origin_unix_s: i64,
    stops: Vec<TransitStop>,
    routes: Vec<TransitRoute>,
    trips: Vec<TransitTrip>,
    shapes: Vec<TransitShape>,
    transfer_rules: Vec<TransitTransferRule>,
    import_diagnostics: Vec<String>,
}

/// Writes the magic, a bincode header section, the packed connection section
/// (see `timetable_pack`) and, when the bundle has fare data, a fare section,
/// each section prefixed by its `u64` length.
pub fn write_transit_bundle(path: impl AsRef<Path>, bundle: &TransitBundle) -> Result<()> {
    let path = path.as_ref();
    if bundle.schema_version != TRANSIT_BUNDLE_SCHEMA_VERSION {
        bail!(
            "cannot write transit bundle schema version {}; expected {}",
            bundle.schema_version,
            TRANSIT_BUNDLE_SCHEMA_VERSION
        );
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating directory {}", parent.display()))?;
    }
    let header = BundleHeaderRef {
        schema_version: bundle.schema_version,
        feed_id: &bundle.feed_id,
        source_label: &bundle.source_label,
        service_dates: &bundle.service_dates,
        agency_timezone: &bundle.agency_timezone,
        time_origin_unix_s: bundle.time_origin_unix_s,
        stops: &bundle.stops,
        routes: &bundle.routes,
        trips: &bundle.trips,
        shapes: &bundle.shapes,
        transfer_rules: &bundle.transfer_rules,
        import_diagnostics: &bundle.import_diagnostics,
    };
    let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut writer = BufWriter::with_capacity(1024 * 1024, file);
    let mut write = || -> Result<()> {
        writer.write_all(TRANSIT_BUNDLE_MAGIC)?;
        write_section(&mut writer, |writer| {
            Ok(bincode::serialize_into(writer, &header)?)
        })?;
        write_section(&mut writer, |writer| {
            write_connections(writer, &bundle.connections)
        })?;
        if let Some(fares) = &bundle.fares {
            write_section(&mut writer, |writer| {
                writer.write_all(&[FARE_SECTION_VERSION])?;
                Ok(bincode::serialize_into(writer, fares)?)
            })?;
        }
        if let Some(details) = &bundle.details {
            write_section(&mut writer, |writer| {
                writer.write_all(&[DETAIL_SECTION_VERSION])?;
                Ok(writer.write_all(&crate::run_details::encode(details)?)?)
            })?;
        }
        Ok(writer.flush()?)
    };
    write().with_context(|| format!("writing transit bundle {}", path.display()))
}

/// Writes a section straight to the file, then its length in front of it.
fn write_section<W: Write + Seek>(
    writer: &mut W,
    write: impl FnOnce(&mut W) -> Result<()>,
) -> Result<()> {
    let start = writer.stream_position()?;
    writer.write_all(&0_u64.to_le_bytes())?;
    write(writer)?;
    let end = writer.stream_position()?;
    writer.seek(SeekFrom::Start(start))?;
    writer.write_all(&(end - start - 8).to_le_bytes())?;
    writer.seek(SeekFrom::Start(end))?;
    Ok(())
}

/// Reads the sections of a bundle one after another, so the bytes of one
/// section are gone before the next one is unpacked.
struct SectionReader {
    file: BufReader<File>,
    remaining: u64,
}

impl SectionReader {
    /// Opens a bundle and checks its magic.
    fn open(path: &Path) -> Result<Self> {
        let file = File::open(path).with_context(|| format!("reading {}", path.display()))?;
        let length = file
            .metadata()
            .with_context(|| format!("reading {}", path.display()))?
            .len();
        let mut file = BufReader::new(file);
        let mut magic = [0_u8; TRANSIT_BUNDLE_MAGIC.len()];
        if length < magic.len() as u64
            || file.read_exact(&mut magic).is_err()
            || magic != *TRANSIT_BUNDLE_MAGIC
        {
            bail!(
                "transit bundle {} uses an unsupported format; re-import the GTFS feed",
                path.display()
            );
        }
        Ok(Self {
            file,
            remaining: length - magic.len() as u64,
        })
    }

    fn section_length(&mut self) -> Result<u64> {
        anyhow::ensure!(self.remaining >= 8, "transit bundle is truncated");
        let mut length = [0_u8; 8];
        self.file.read_exact(&mut length)?;
        self.remaining -= 8;
        let length = u64::from_le_bytes(length);
        anyhow::ensure!(length <= self.remaining, "transit bundle is truncated");
        self.remaining -= length;
        Ok(length)
    }

    fn next(&mut self) -> Result<Vec<u8>> {
        let length = self.section_length()?;
        let length = usize::try_from(length)?;
        let mut section = Vec::with_capacity(length);
        (&mut self.file)
            .take(length as u64)
            .read_to_end(&mut section)?;
        anyhow::ensure!(section.len() == length, "transit bundle is truncated");
        Ok(section)
    }
}

/// The first fields of the header section, up to the stops.
#[derive(Deserialize)]
struct BundleHeaderStart {
    schema_version: u32,
    _feed_id: String,
    _source_label: String,
    _service_dates: Vec<String>,
    _agency_timezone: String,
    _time_origin_unix_s: i64,
    stops: Vec<TransitStop>,
}

/// The stops of a bundle, without reading the rest of the file.
pub fn read_transit_bundle_stops(path: impl AsRef<Path>) -> Result<Vec<TransitStop>> {
    let path = path.as_ref();
    let mut sections = SectionReader::open(path)?;
    let start: BundleHeaderStart = sections
        .section_length()
        .and_then(|length| {
            Ok(bincode::deserialize_from(
                (&mut sections.file).take(length),
            )?)
        })
        .with_context(|| format!("parsing transit bundle {}", path.display()))?;
    check_schema_version(start.schema_version)
        .with_context(|| format!("parsing transit bundle {}", path.display()))?;
    Ok(start.stops)
}

fn check_schema_version(version: u32) -> Result<()> {
    if version != TRANSIT_BUNDLE_SCHEMA_VERSION {
        bail!(
            "transit bundle has schema version {version}; expected {TRANSIT_BUNDLE_SCHEMA_VERSION}; re-import the GTFS feed"
        );
    }
    Ok(())
}

pub fn read_transit_bundle(path: impl AsRef<Path>) -> Result<TransitBundle> {
    let path = path.as_ref();
    let mut sections = SectionReader::open(path)?;
    let mut parse = || -> Result<TransitBundle> {
        let header: BundleHeader = bincode::deserialize(&sections.next()?)?;
        check_schema_version(header.schema_version)?;
        let connections = decode_connections(
            sections.next()?,
            &ConnectionBounds {
                stops: header.stops.len(),
                routes: header.routes.len(),
                trips: header.trips.len(),
            },
        )?;
        // Bundles written before fares existed, and bundles of feeds without
        // fare data or run details, end here. The first byte of the others
        // names what they hold.
        let mut fares = None;
        let mut details = None::<Arc<TransitRunDetails>>;
        while sections.remaining > 0 && details.is_none() {
            let section = sections.next()?;
            if section.first() == Some(&DETAIL_SECTION_VERSION) {
                details = Some(Arc::new(crate::run_details::decode(
                    &section[1..],
                    header.stops.len(),
                    header.trips.len(),
                )?));
            } else {
                anyhow::ensure!(fares.is_none(), "transit bundle has two fare sections");
                fares = Some(decode_fare_section(&section)?);
            }
        }
        anyhow::ensure!(sections.remaining == 0, "transit bundle has trailing bytes");
        Ok(TransitBundle {
            schema_version: header.schema_version,
            feed_id: header.feed_id,
            source_label: header.source_label,
            service_dates: header.service_dates,
            agency_timezone: header.agency_timezone,
            time_origin_unix_s: header.time_origin_unix_s,
            stops: header.stops,
            routes: header.routes,
            trips: header.trips,
            shapes: header.shapes,
            connections,
            transfer_rules: header.transfer_rules,
            import_diagnostics: header.import_diagnostics,
            fares,
            details,
        })
    };
    parse().with_context(|| format!("parsing transit bundle {}", path.display()))
}

fn decode_fare_section(section: &[u8]) -> Result<crate::fare_model::TransitFares> {
    match section.split_first() {
        Some((&FARE_SECTION_VERSION, payload)) => {
            bincode::deserialize(payload).context("decoding the fare section")
        }
        Some((version, _)) => bail!(
            "transit bundle has fare section version {version}; expected {FARE_SECTION_VERSION}; re-import the GTFS feed"
        ),
        None => bail!("transit bundle has an empty fare section"),
    }
}

pub fn transit_import_summary(bundle: &TransitBundle) -> TransitImportSummary {
    TransitImportSummary {
        feed_id: bundle.feed_id.clone(),
        source_label: bundle.source_label.clone(),
        service_start_date: bundle.service_dates.first().cloned().unwrap_or_default(),
        service_days: bundle.service_dates.len() as u32,
        agency_timezone: bundle.agency_timezone.clone(),
        time_origin_unix_s: bundle.time_origin_unix_s,
        stop_count: bundle.stops.len(),
        route_count: bundle.routes.len(),
        trip_count: bundle.trips.len(),
        connection_count: bundle.connections.len(),
        transfer_rule_count: bundle.transfer_rules.len(),
        diagnostics: bundle.import_diagnostics.clone(),
    }
}

/// Tables that a filter reads for the importer while it streams the feed, so
/// that the importer does not need them as text.
#[derive(Default)]
pub(crate) struct FilteredTables {
    pub(crate) stop_times: Option<FilteredStopTimes>,
    pub(crate) shapes: Option<ShapeRows>,
}

pub fn build_bundle_from_files(
    files: GtfsFiles,
    options: TransitImportOptions,
) -> Result<TransitBundle> {
    build_bundle(GtfsFeed::Memory(files), FilteredTables::default(), options)
}

pub(crate) fn build_bundle(
    mut feed: GtfsFeed,
    filtered: FilteredTables,
    options: TransitImportOptions,
) -> Result<TransitBundle> {
    let service_dates = service_date_window(&options.service_start_date, options.service_days)?;
    for name in ["agency.txt", "stops.txt", "routes.txt", "trips.txt"] {
        feed.require(name)?;
    }
    if filtered.stop_times.is_none() {
        feed.require("stop_times.txt")?;
    }
    let agency_timezone = parse_agency_timezone(&mut feed)?;
    let (time_origin_unix_s, service_day_offsets_s) =
        crate::timetable_time::service_time_basis(&agency_timezone, &service_dates)?;
    let active_services = active_services_by_date(&mut feed, &service_dates)?;
    let stops = parse_stops(&mut feed)?;
    let stop_by_id = index_by_id(stops.iter().map(|stop| stop.stop_id.as_str()));
    let routes = parse_routes(&mut feed)?;
    let route_by_id = index_by_id(routes.iter().map(|route| route.route_id.as_str()));
    let shapes = match filtered.shapes {
        Some(rows) => rows.into_shapes(),
        None => parse_shapes(&mut feed)?,
    };
    let shape_by_id = index_by_id(shapes.iter().map(|shape| shape.shape_id.as_str()));
    let referenced_trips = crate::transfer_rules::referenced_trips(&mut feed)?;
    let ParsedTrips {
        trips,
        trip_dates,
        referenced_routes,
    } = parse_trips(
        &mut feed,
        &route_by_id,
        &shape_by_id,
        &active_services,
        &referenced_trips,
    )?;
    drop(shape_by_id);
    // A repeated trip_id stands for its last row.
    let trip_by_id = index_by_id(trips.iter().map(|trip| trip.trip_id.as_str()));
    let stop_times = match filtered.stop_times {
        Some(rows) => rows.into_stop_times(&trip_by_id, &stop_by_id)?,
        None => parse_stop_times(&mut feed, &trip_by_id, &stop_by_id)?,
    };
    let frequency_windows = parse_frequencies(&mut feed, &trip_by_id)?;
    let mut details = if options.realtime_details {
        let directions = crate::run_details::parse_directions(&mut feed, &trips)?;
        Some(RunDetailsBuilder::new(directions))
    } else {
        None
    };
    let connections = build_connections(
        stop_times,
        &trips,
        &trip_dates,
        &frequency_windows,
        &service_day_offsets_s,
        details.as_mut(),
    )?;
    let details = details
        .map(|details| details.finish(&mut feed).map(Arc::new))
        .transpose()?;
    drop(trip_dates);

    let transfer_rules = crate::transfer_rules::parse_transfer_rules(
        &mut feed,
        &referenced_routes,
        &stop_by_id,
        &route_by_id,
        &trip_by_id,
    )?;
    let mut import_diagnostics = if transfer_rules
        .iter()
        .any(|rule| rule.rule_type == crate::model::TransitTransferType::Timed)
    {
        vec![crate::transfer_rules::TIMED_TRANSFER_DIAGNOSTIC.to_string()]
    } else {
        Vec::new()
    };
    let fares = crate::fare_import::import_fares(
        &mut feed,
        &crate::fare_import::FareImportContext {
            stop_by_id: &stop_by_id,
            route_by_id: &route_by_id,
            active_services: &active_services,
            service_day_offsets_s: &service_day_offsets_s,
        },
        &mut import_diagnostics,
    )?;
    drop((stop_by_id, route_by_id, trip_by_id));

    Ok(TransitBundle {
        schema_version: TRANSIT_BUNDLE_SCHEMA_VERSION,
        feed_id: options.name,
        source_label: options.source_label,
        agency_timezone,
        time_origin_unix_s,
        service_dates: service_dates
            .iter()
            .map(|date| date.to_string())
            .collect::<Vec<_>>(),
        stops,
        routes,
        trips,
        shapes,
        connections,
        transfer_rules,
        import_diagnostics,
        fares,
        details,
    })
}

/// Positions by id. The ids stay where they are; the last of two equal ids
/// counts.
fn index_by_id<'a>(ids: impl Iterator<Item = &'a str>) -> HashMap<&'a str, u32> {
    ids.enumerate()
        .map(|(index, id)| (id, index as u32))
        .collect()
}

fn parse_stops(feed: &mut GtfsFeed) -> Result<Vec<TransitStop>> {
    let mut table = feed.required_table("stops.txt")?;
    let id = table.required_column("stop_id")?;
    let name = table.column("stop_name");
    let lat = table.required_column("stop_lat")?;
    let lon = table.required_column("stop_lon")?;
    let location_type = table.column("location_type");
    let mut stops = Vec::new();
    let mut record = StringRecord::new();
    while table.next(&mut record)? {
        if let Some(index) = location_type {
            let value = record.get(index).unwrap_or_default();
            if !value.is_empty() && value != "0" {
                continue;
            }
        }
        let stop_id = record.get(id).unwrap_or_default();
        if stop_id.is_empty() {
            continue;
        }
        let lon = record.get(lon).unwrap_or_default().parse::<f64>()?;
        let lat = record.get(lat).unwrap_or_default().parse::<f64>()?;
        stops.push(TransitStop {
            stop_id: stop_id.to_string(),
            name: name
                .and_then(|index| record.get(index))
                .unwrap_or(stop_id)
                .to_string(),
            lon,
            lat,
            binding: None,
        });
    }
    stops.shrink_to_fit();
    Ok(stops)
}

fn parse_routes(feed: &mut GtfsFeed) -> Result<Vec<TransitRoute>> {
    let mut table = feed.required_table("routes.txt")?;
    let id = table.required_column("route_id")?;
    let short_name = table.column("route_short_name");
    let long_name = table.column("route_long_name");
    let route_type = table.required_column("route_type")?;
    let mut routes = Vec::new();
    let mut record = StringRecord::new();
    while table.next(&mut record)? {
        let route_id = record.get(id).unwrap_or_default();
        if route_id.is_empty() {
            continue;
        }
        routes.push(TransitRoute {
            route_id: route_id.to_string(),
            short_name: short_name
                .and_then(|index| record.get(index))
                .unwrap_or_default()
                .to_string(),
            long_name: long_name
                .and_then(|index| record.get(index))
                .unwrap_or_default()
                .to_string(),
            mode: TransitMode::from_gtfs_route_type(record.get(route_type).unwrap_or_default()),
        });
    }
    Ok(routes)
}

fn parse_shapes(feed: &mut GtfsFeed) -> Result<Vec<TransitShape>> {
    let Some(mut table) = feed.table("shapes.txt")? else {
        return Ok(Vec::new());
    };
    let columns = ShapeColumns::find(&table.headers)?;
    let mut rows = ShapeRows::default();
    let mut record = StringRecord::new();
    while table.next(&mut record)? {
        rows.push(&columns, &record)?;
    }
    Ok(rows.into_shapes())
}

pub(crate) struct ShapeColumns {
    shape_id: usize,
    lat: usize,
    lon: usize,
    sequence: usize,
}

impl ShapeColumns {
    pub(crate) fn find(headers: &StringRecord) -> Result<Self> {
        Ok(Self {
            shape_id: header_index(headers, "shape_id")?,
            lat: header_index(headers, "shape_pt_lat")?,
            lon: header_index(headers, "shape_pt_lon")?,
            sequence: header_index(headers, "shape_pt_sequence")?,
        })
    }
}

/// The points of one shape in file order.
struct ShapePoints {
    points: TransitShapePoints,
    /// `shape_pt_sequence` of the first point.
    first_sequence: u32,
    /// The sequence of each point, kept only when the points are not numbered
    /// one after another.
    sequences: Option<Vec<u32>>,
}

impl ShapePoints {
    fn push(&mut self, sequence: u32, point: [f64; 2]) {
        if self.points.is_empty() {
            self.first_sequence = sequence;
        }
        let length = self.points.len() as u32;
        if self.sequences.is_none()
            && u64::from(sequence) != u64::from(self.first_sequence) + u64::from(length)
        {
            let first = self.first_sequence;
            self.sequences = Some((0..length).map(|offset| first + offset).collect());
        }
        if let Some(sequences) = self.sequences.as_mut() {
            sequences.push(sequence);
        }
        self.points.push(point);
    }

    fn into_sorted(self) -> TransitShapePoints {
        let Some(sequences) = self.sequences.filter(|sequences| !sequences.is_sorted()) else {
            return self.points;
        };
        let mut rows = sequences
            .into_iter()
            .zip(self.points.iter())
            .collect::<Vec<_>>();
        rows.sort_by_key(|(sequence, _)| *sequence);
        rows.into_iter().map(|(_, point)| point).collect()
    }
}

/// Collects the rows of `shapes.txt`.
#[derive(Default)]
pub(crate) struct ShapeRows {
    by_id: HashMap<String, usize>,
    shapes: Vec<ShapePoints>,
    current_id: String,
    current: usize,
}

impl ShapeRows {
    pub(crate) fn push(&mut self, columns: &ShapeColumns, record: &StringRecord) -> Result<()> {
        let id = record.get(columns.shape_id).unwrap_or_default();
        if id.is_empty() {
            return Ok(());
        }
        let lon = record.get(columns.lon).unwrap_or_default().parse::<f64>()?;
        let lat = record.get(columns.lat).unwrap_or_default().parse::<f64>()?;
        let sequence = record
            .get(columns.sequence)
            .unwrap_or_default()
            .parse::<u32>()
            .unwrap_or_default();
        if self.current_id != id {
            if let Some(finished) = self.shapes.get_mut(self.current) {
                finished.points.shrink_to_fit();
            }
            self.current_id.clear();
            self.current_id.push_str(id);
            self.current = match self.by_id.get(id) {
                Some(index) => *index,
                None => {
                    self.by_id.insert(id.to_string(), self.shapes.len());
                    self.shapes.push(ShapePoints {
                        points: TransitShapePoints::default(),
                        first_sequence: 0,
                        sequences: None,
                    });
                    self.shapes.len() - 1
                }
            };
        }
        self.shapes[self.current].push(sequence, [lon, lat]);
        Ok(())
    }

    /// The shapes with two points or more, by id.
    pub(crate) fn into_shapes(self) -> Vec<TransitShape> {
        let mut ids = self.by_id.into_iter().collect::<Vec<_>>();
        ids.sort_unstable();
        let mut rows = self.shapes.into_iter().map(Some).collect::<Vec<_>>();
        ids.into_iter()
            .filter_map(|(shape_id, index)| {
                let mut points = rows[index].take()?.into_sorted();
                points.shrink_to_fit();
                (points.len() >= 2).then_some(TransitShape { shape_id, points })
            })
            .collect()
    }
}

struct ParsedTrips<'a> {
    trips: Vec<TransitTrip>,
    /// Offsets of the service dates of each trip.
    trip_dates: Vec<&'a [u32]>,
    /// `route_id` of the trips that `transfers.txt` names, whether or not
    /// they run in the import window.
    referenced_routes: HashMap<String, String>,
}

fn parse_trips<'a>(
    feed: &mut GtfsFeed,
    route_by_id: &HashMap<&str, u32>,
    shape_by_id: &HashMap<&str, u32>,
    active_services: &'a HashMap<String, Vec<u32>>,
    referenced_trips: &HashSet<String>,
) -> Result<ParsedTrips<'a>> {
    let mut table = feed.required_table("trips.txt")?;
    let route_id = table.required_column("route_id")?;
    let service_id = table.required_column("service_id")?;
    let trip_id = table.required_column("trip_id")?;
    let headsign = table.column("trip_headsign");
    let shape_id = table.column("shape_id");
    let mut trips = Vec::new();
    let mut trip_dates = Vec::new();
    let mut referenced_routes = HashMap::new();
    let mut record = StringRecord::new();
    while table.next(&mut record)? {
        let trip_route_id = record.get(route_id).unwrap_or_default();
        let gtfs_trip_id = record.get(trip_id).unwrap_or_default();
        if !referenced_trips.is_empty() && referenced_trips.contains(gtfs_trip_id) {
            referenced_routes.insert(gtfs_trip_id.to_string(), trip_route_id.to_string());
        }
        let Some(service_dates) = active_services.get(record.get(service_id).unwrap_or_default())
        else {
            continue;
        };
        let Some(route_index) = route_by_id.get(trip_route_id) else {
            continue;
        };
        if gtfs_trip_id.is_empty() {
            continue;
        }
        trips.push(TransitTrip {
            trip_id: gtfs_trip_id.to_string(),
            route_index: *route_index,
            headsign: headsign
                .and_then(|index| record.get(index))
                .unwrap_or_default()
                .to_string(),
            shape_index: shape_id
                .and_then(|index| record.get(index))
                .and_then(|id| shape_by_id.get(id))
                .copied(),
        });
        trip_dates.push(service_dates.as_slice());
    }
    trips.shrink_to_fit();
    Ok(ParsedTrips {
        trips,
        trip_dates,
        referenced_routes,
    })
}

fn parse_agency_timezone(feed: &mut GtfsFeed) -> Result<String> {
    let mut table = feed.required_table("agency.txt")?;
    let timezone_column = table.required_column("agency_timezone")?;
    let mut timezone = None::<String>;
    let mut record = StringRecord::new();
    while table.next(&mut record)? {
        let name = record.get(timezone_column).unwrap_or_default().trim();
        let parsed: chrono_tz::Tz = name
            .parse()
            .with_context(|| format!("invalid agency_timezone '{name}'"))?;
        if let Some(known) = timezone.as_ref()
            && known != parsed.name()
        {
            bail!("all agencies in one GTFS feed must use the same agency_timezone");
        }
        timezone = Some(parsed.name().to_string());
    }
    timezone.context("GTFS agency.txt has no agency rows")
}

pub(crate) struct StopTimeColumns {
    trip_id: usize,
    stop_id: usize,
    sequence: usize,
    arrival: usize,
    departure: usize,
    pickup: Option<usize>,
    drop_off: Option<usize>,
}

impl StopTimeColumns {
    pub(crate) fn find(headers: &StringRecord) -> Result<Self> {
        Ok(Self {
            trip_id: header_index(headers, "trip_id")?,
            arrival: header_index(headers, "arrival_time")?,
            departure: header_index(headers, "departure_time")?,
            stop_id: header_index(headers, "stop_id")?,
            sequence: header_index(headers, "stop_sequence")?,
            pickup: headers.iter().position(|header| header == "pickup_type"),
            drop_off: headers.iter().position(|header| header == "drop_off_type"),
        })
    }

    fn row(&self, record: &StringRecord, stop_index: u32) -> Result<StopTimeRow> {
        Ok(StopTimeRow {
            stop_index,
            sequence: record
                .get(self.sequence)
                .unwrap_or_default()
                .parse::<u32>()
                .unwrap_or_default(),
            arrival_s: parse_optional_gtfs_time(record.get(self.arrival).unwrap_or_default())?,
            departure_s: parse_optional_gtfs_time(record.get(self.departure).unwrap_or_default())?,
            pickup_allowed: parse_pickup_drop_off(self.pickup.and_then(|index| record.get(index)))?,
            drop_off_allowed: parse_pickup_drop_off(
                self.drop_off.and_then(|index| record.get(index)),
            )?,
        })
    }
}

fn parse_stop_times(
    feed: &mut GtfsFeed,
    trip_by_id: &HashMap<&str, u32>,
    stop_by_id: &HashMap<&str, u32>,
) -> Result<StopTimes> {
    let mut table = feed.required_table("stop_times.txt")?;
    let columns = StopTimeColumns::find(&table.headers)?;
    let mut stop_times = StopTimes::default();
    let mut record = StringRecord::new();
    // Rows of one trip are usually adjacent, so its lookup is done once.
    let mut current = (String::new(), trip_by_id.get("").copied());
    while table.next(&mut record)? {
        let trip_id = record.get(columns.trip_id).unwrap_or_default();
        if trip_id != current.0 {
            current.0.clear();
            current.0.push_str(trip_id);
            current.1 = trip_by_id.get(trip_id).copied();
        }
        let Some(trip_index) = current.1 else {
            continue;
        };
        let Some(&stop_index) = stop_by_id.get(record.get(columns.stop_id).unwrap_or_default())
        else {
            continue;
        };
        stop_times.push(trip_index, &columns.row(&record, stop_index)?)?;
    }
    Ok(stop_times)
}

/// Stop times that a filter hands over row by row, before the stops and trips
/// of the filtered feed have their numbers.
#[derive(Default)]
pub(crate) struct FilteredStopTimes {
    rows: StopTimes,
    trips: Vec<String>,
    stops: Vec<String>,
    stop_by_id: HashMap<String, u32>,
    /// Rows that cannot be read, as `(trip, stop, error)`. They count only
    /// when the importer uses their trip and stop.
    errors: Vec<(u32, u32, anyhow::Error)>,
}

impl FilteredStopTimes {
    pub(crate) fn push(&mut self, columns: &StopTimeColumns, record: &StringRecord) -> Result<()> {
        let trip_id = record.get(columns.trip_id).unwrap_or_default();
        if self.trips.last().is_none_or(|last| last != trip_id) {
            self.trips.push(trip_id.to_string());
        }
        let trip = self.trips.len() as u32 - 1;
        let stop_id = record.get(columns.stop_id).unwrap_or_default();
        let stop = match self.stop_by_id.get(stop_id) {
            Some(stop) => *stop,
            None => {
                let stop = self.stops.len() as u32;
                self.stops.push(stop_id.to_string());
                self.stop_by_id.insert(stop_id.to_string(), stop);
                stop
            }
        };
        match columns.row(record, stop) {
            Ok(row) => self.rows.push(trip, &row),
            Err(error) => {
                self.errors.push((trip, stop, error));
                Ok(())
            }
        }
    }

    fn into_stop_times(
        self,
        trip_by_id: &HashMap<&str, u32>,
        stop_by_id: &HashMap<&str, u32>,
    ) -> Result<StopTimes> {
        let renumbered = |ids: &[String], by_id: &HashMap<&str, u32>| {
            ids.iter()
                .map(|id| by_id.get(id.as_str()).copied().unwrap_or(UNKNOWN))
                .collect::<Vec<_>>()
        };
        let trips = renumbered(&self.trips, trip_by_id);
        let stops = renumbered(&self.stops, stop_by_id);
        for (trip, stop, error) in self.errors {
            if trips[trip as usize] != UNKNOWN && stops[stop as usize] != UNKNOWN {
                return Err(error);
            }
        }
        self.rows.renumber(&trips, &stops)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct StopTimeRow {
    pub stop_index: u32,
    pub sequence: u32,
    pub arrival_s: Option<u32>,
    pub departure_s: Option<u32>,
    pub pickup_allowed: bool,
    pub drop_off_allowed: bool,
}

pub fn parse_pickup_drop_off(raw: Option<&str>) -> Result<bool> {
    match raw.unwrap_or_default().trim() {
        "" | "0" => Ok(true),
        // Booking and driver coordination are not represented in requests.
        "1" | "2" | "3" => Ok(false),
        value => bail!("invalid GTFS pickup/drop-off type '{value}'; expected 0, 1, 2 or 3"),
    }
}

/// Fills GTFS non-timepoint rows by linearly interpolating between successive
/// timed rows. The HK feed has explicit first/last stop times and blank
/// interiors; multiple timing points and endpoint dwell times are retained.
pub fn interpolate_stop_times(trip_id: &str, rows: &mut [StopTimeRow]) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    for row in rows.iter_mut() {
        match (row.arrival_s, row.departure_s) {
            (Some(arrival), None) => row.departure_s = Some(arrival),
            (None, Some(departure)) => row.arrival_s = Some(departure),
            _ => {}
        }
    }
    let anchors = rows
        .iter()
        .enumerate()
        .filter_map(|(index, row)| row.arrival_s.zip(row.departure_s).map(|_| index))
        .collect::<Vec<_>>();
    if anchors.first().copied() != Some(0) || anchors.last().copied() != Some(rows.len() - 1) {
        bail!(
            "GTFS trip '{trip_id}' has blank stop times outside timed endpoints; only intermediate blanks can be interpolated"
        );
    }

    for anchors in anchors.windows(2) {
        let from_index = anchors[0];
        let to_index = anchors[1];
        if to_index == from_index + 1 {
            continue;
        }
        let from_s = rows[from_index].departure_s.unwrap_or_default();
        let to_s = rows[to_index].arrival_s.unwrap_or_default();
        if to_s < from_s {
            bail!(
                "GTFS trip '{trip_id}' has decreasing timing points at stop_sequence {} and {}",
                rows[from_index].sequence,
                rows[to_index].sequence
            );
        }
        let steps = (to_index - from_index) as u64;
        let duration = (to_s - from_s) as u64;
        for (relative_index, row) in rows[(from_index + 1)..to_index].iter_mut().enumerate() {
            let step = relative_index as u64 + 1;
            // Round to the nearest second while preserving monotonicity.
            let interpolated = from_s as u64 + (duration * step + steps / 2) / steps;
            let interpolated = u32::try_from(interpolated)
                .with_context(|| format!("interpolating GTFS trip '{trip_id}'"))?;
            row.arrival_s = Some(interpolated);
            row.departure_s = Some(interpolated);
        }
    }
    Ok(())
}

fn parse_frequencies(
    feed: &mut GtfsFeed,
    trip_by_id: &HashMap<&str, u32>,
) -> Result<HashMap<u32, Vec<FrequencyWindow>>> {
    let mut windows = HashMap::<u32, Vec<FrequencyWindow>>::new();
    let Some(mut table) = feed.table("frequencies.txt")? else {
        return Ok(windows);
    };
    let trip_id = table.required_column("trip_id")?;
    let start_time = table.required_column("start_time")?;
    let end_time = table.required_column("end_time")?;
    let headway_secs = table.required_column("headway_secs")?;
    let exact_times = table.column("exact_times");
    let mut record = StringRecord::new();
    while table.next(&mut record)? {
        let Some(&trip_index) = trip_by_id.get(record.get(trip_id).unwrap_or_default()) else {
            continue;
        };
        let headway_s = record
            .get(headway_secs)
            .unwrap_or_default()
            .parse::<u32>()
            .unwrap_or_default();
        if headway_s == 0 {
            continue;
        }
        let start_s = parse_gtfs_time(record.get(start_time).unwrap_or_default())?;
        let end_s = parse_gtfs_time(record.get(end_time).unwrap_or_default())?;
        if end_s <= start_s {
            continue;
        }
        windows
            .entry(trip_index)
            .or_default()
            .push(FrequencyWindow {
                start_s,
                end_s,
                headway_s,
                exact: exact_times
                    .is_some_and(|column| record.get(column).map(str::trim) == Some("1")),
            });
    }
    Ok(windows)
}

fn active_services_by_date(
    feed: &mut GtfsFeed,
    service_dates: &[Date],
) -> Result<HashMap<String, Vec<u32>>> {
    let mut service_dates_by_id = HashMap::<String, Vec<u32>>::new();
    if let Some(table) = feed.table("calendar.txt")? {
        parse_calendar(table, service_dates, &mut service_dates_by_id)?;
    }
    if let Some(table) = feed.table("calendar_dates.txt")? {
        parse_calendar_dates(table, service_dates, &mut service_dates_by_id)?;
    }
    for dates in service_dates_by_id.values_mut() {
        dates.sort_unstable();
        dates.dedup();
    }
    service_dates_by_id.retain(|_, dates| !dates.is_empty());
    Ok(service_dates_by_id)
}

fn parse_calendar(
    mut table: GtfsTable<'_>,
    service_dates: &[Date],
    active: &mut HashMap<String, Vec<u32>>,
) -> Result<()> {
    let service_id = table.required_column("service_id")?;
    let days = [
        table.required_column("monday")?,
        table.required_column("tuesday")?,
        table.required_column("wednesday")?,
        table.required_column("thursday")?,
        table.required_column("friday")?,
        table.required_column("saturday")?,
        table.required_column("sunday")?,
    ];
    let start_date = table.required_column("start_date")?;
    let end_date = table.required_column("end_date")?;
    let mut record = StringRecord::new();
    while table.next(&mut record)? {
        let id = record.get(service_id).unwrap_or_default();
        let start = parse_gtfs_date(record.get(start_date).unwrap_or_default())?;
        let end = parse_gtfs_date(record.get(end_date).unwrap_or_default())?;
        for (offset, date) in service_dates.iter().enumerate() {
            if *date < start || *date > end {
                continue;
            }
            let weekday_index = date.weekday().number_days_from_monday() as usize;
            if record.get(days[weekday_index]).unwrap_or_default() == "1" {
                active
                    .entry(id.to_string())
                    .or_default()
                    .push(offset as u32);
            }
        }
    }
    Ok(())
}

fn parse_calendar_dates(
    mut table: GtfsTable<'_>,
    service_dates: &[Date],
    active: &mut HashMap<String, Vec<u32>>,
) -> Result<()> {
    let date_offsets = service_dates
        .iter()
        .enumerate()
        .map(|(offset, date)| (*date, offset as u32))
        .collect::<BTreeMap<_, _>>();
    let service_id = table.required_column("service_id")?;
    let date = table.required_column("date")?;
    let exception_type = table.required_column("exception_type")?;
    let mut record = StringRecord::new();
    while table.next(&mut record)? {
        let parsed_date = parse_gtfs_date(record.get(date).unwrap_or_default())?;
        let Some(&offset) = date_offsets.get(&parsed_date) else {
            continue;
        };
        let id = record.get(service_id).unwrap_or_default().to_string();
        let entry = active.entry(id).or_default();
        match record.get(exception_type).unwrap_or_default() {
            "1" if !entry.contains(&offset) => {
                entry.push(offset);
                entry.sort_unstable();
            }
            "2" => entry.retain(|candidate| *candidate != offset),
            _ => {}
        }
    }
    Ok(())
}

fn service_date_window(start: &str, days: u32) -> Result<Vec<Date>> {
    if days == 0 {
        bail!("service_days must be greater than zero");
    }
    let start = parse_iso_date(start)?;
    let mut dates = Vec::with_capacity(days as usize);
    for offset in 0..days {
        dates.push(start + time::Duration::days(offset as i64));
    }
    Ok(dates)
}

pub fn parse_iso_date(raw: &str) -> Result<Date> {
    let parts = raw
        .split('-')
        .map(str::parse::<i32>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if parts.len() != 3 {
        bail!("invalid date '{raw}', expected YYYY-MM-DD");
    }
    Date::from_calendar_date(
        parts[0],
        time::Month::try_from(parts[1] as u8)?,
        parts[2] as u8,
    )
    .with_context(|| format!("invalid date '{raw}'"))
}

pub fn parse_gtfs_date(raw: &str) -> Result<Date> {
    if raw.len() != 8 {
        bail!("invalid GTFS date '{raw}', expected YYYYMMDD");
    }
    let year = raw[0..4].parse::<i32>()?;
    let month = raw[4..6].parse::<u8>()?;
    let day = raw[6..8].parse::<u8>()?;
    Date::from_calendar_date(year, time::Month::try_from(month)?, day)
        .with_context(|| format!("invalid GTFS date '{raw}'"))
}

pub fn parse_gtfs_time(raw: &str) -> Result<u32> {
    let raw = raw.trim();
    let parts = raw
        .split(':')
        .map(str::parse::<u32>)
        .collect::<std::result::Result<Vec<_>, _>>()?;
    if parts.len() != 3 || parts[1] >= 60 || parts[2] >= 60 {
        bail!("invalid GTFS time '{raw}', expected HH:MM:SS");
    }
    parts[0]
        .checked_mul(3600)
        .and_then(|hours| hours.checked_add(parts[1] * 60 + parts[2]))
        .ok_or_else(|| anyhow!("GTFS time '{raw}' exceeds the supported range"))
}

/// `HH:MM:SS` or `H:MM:SS` in plain digits, the form nearly all rows have.
fn parse_plain_time(raw: &[u8]) -> Option<u32> {
    let (hours, rest) = match raw.len() {
        7 => raw.split_at(1),
        8 => raw.split_at(2),
        _ => return None,
    };
    let number = |digits: &[u8]| {
        digits.iter().try_fold(0_u32, |value, digit| {
            digit
                .is_ascii_digit()
                .then(|| value * 10 + u32::from(digit - b'0'))
        })
    };
    let [b':', m1, m2, b':', s1, s2] = *rest else {
        return None;
    };
    let (minutes, seconds) = (number(&[m1, m2])?, number(&[s1, s2])?);
    (minutes < 60 && seconds < 60).then_some(number(hours)? * 3600 + minutes * 60 + seconds)
}

fn parse_optional_gtfs_time(raw: &str) -> Result<Option<u32>> {
    if let Some(seconds) = parse_plain_time(raw.as_bytes()) {
        return Ok(Some(seconds));
    }
    if raw.trim().is_empty() {
        Ok(None)
    } else {
        parse_gtfs_time(raw).map(Some)
    }
}

fn header_index(headers: &csv::StringRecord, name: &str) -> Result<usize> {
    headers
        .iter()
        .position(|candidate| candidate == name)
        .ok_or_else(|| anyhow!("missing required GTFS column '{name}'"))
}
