//! Writes a feed with its edits as a GTFS archive, or only what the edits
//! change.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{Seek, Write};

use anyhow::{Context, Result};
use netweevil_transit::internals::from_milli;
use netweevil_transit::{FARE_NONE, TransitTransferType};
use serde::{Deserialize, Serialize};
use time::Date;
use zip::write::SimpleFileOptions;

use crate::apply::EditedFeeds;
use crate::days::Dates;
use crate::document::TransitEdit;
use crate::work::{FeedWork, Picked, Source, WorkTrip, free_name};

/// The document inside an archive with changes only.
pub const EDIT_FILE: &str = "netweevil_edit.json";
/// The base trips that the edits take out or replace, in such an archive.
pub const REMOVED_TRIPS_FILE: &str = "removed_trips.txt";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportContent {
    /// The whole feed with the edits.
    #[default]
    Full,
    /// New and changed trips with their stops and routes, the list of removed
    /// trips, and the edit documents.
    Changes,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ExportSummary {
    pub feed_id: String,
    pub stop_count: usize,
    pub route_count: usize,
    pub trip_count: usize,
    pub stop_time_count: usize,
    /// What the feed has and the archive does not.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub left_out: Vec<String>,
}

/// A trip of the archive.
struct OutTrip {
    trip_id: String,
    service: u32,
    picked: Picked,
    /// The trip starts before its service day: its times are a day later and
    /// its dates a day earlier.
    day_before: bool,
    shape: Option<u32>,
}

#[derive(Default)]
struct Services {
    by_dates: HashMap<(Dates, bool), u32>,
    list: Vec<(Dates, bool)>,
}

impl Services {
    fn of(&mut self, dates: &Dates, day_before: bool) -> u32 {
        let key = (dates.clone(), day_before);
        *self.by_dates.entry(key).or_insert_with_key(|key| {
            self.list.push(key.clone());
            self.list.len() as u32
        })
    }
}

fn cell(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_owned()
    }
}

fn row(out: &mut impl Write, cells: &[&str]) -> std::io::Result<()> {
    for (index, value) in cells.iter().enumerate() {
        if index > 0 {
            out.write_all(b",")?;
        }
        if value.contains([',', '"', '\n', '\r']) {
            out.write_all(cell(value).as_bytes())?;
        } else {
            out.write_all(value.as_bytes())?;
        }
    }
    out.write_all(b"\n")
}

fn time(seconds: i64) -> String {
    crate::days::clock(u32::try_from(seconds).unwrap_or_default())
}

fn gtfs_date(date: Date) -> String {
    date.to_string().replace('-', "")
}

fn flag(allowed: bool) -> &'static str {
    if allowed { "0" } else { "1" }
}

impl EditedFeeds {
    /// Writes one feed of the request. `edits` go into an archive with changes
    /// only.
    pub fn write_gtfs<W: Write + Seek>(
        &self,
        feed_id: &str,
        content: ExportContent,
        edits: &[&TransitEdit],
        out: W,
    ) -> Result<ExportSummary> {
        let work = self
            .feeds
            .iter()
            .find(|feed| feed.feed_id() == feed_id)
            .with_context(|| format!("the request has no feed '{feed_id}'"))?;
        write_feed(work, content, edits, out)
            .with_context(|| format!("writing the GTFS of feed '{feed_id}'"))
    }
}

fn write_feed<W: Write + Seek>(
    work: &FeedWork,
    content: ExportContent,
    edits: &[&TransitEdit],
    out: W,
) -> Result<ExportSummary> {
    let full = content == ExportContent::Full;
    let bundle = work.index.bundle();
    let mut services = Services::default();
    let mut taken = HashSet::new();
    let mut trips = Vec::new();
    let mut new_shapes = Vec::<Vec<[f64; 2]>>::new();
    let mut shapes = crate::work::Shapes::default();
    if full {
        for (trip, number) in bundle.trips.iter().zip(0_u32..) {
            let slots = work.index.slots(number);
            let many = slots.len() > 1;
            for slot in slots {
                let dates = work.left(number, &slot);
                if dates.is_empty() {
                    continue;
                }
                let name = if many {
                    format!("{}#{}", trip.trip_id, time(i64::from(slot.start_s)))
                } else {
                    trip.trip_id.clone()
                };
                let trip_id = free_name(&name, &taken);
                taken.insert(trip_id.clone());
                trips.push(OutTrip {
                    trip_id,
                    service: services.of(&dates, false),
                    day_before: false,
                    shape: trip.shape_index,
                    picked: Picked {
                        start_s: i64::from(slot.start_s),
                        dates,
                        source: Source::Base(number, slot),
                    },
                });
            }
        }
    }
    for route in 0..work.route_count() {
        for (number, trip) in work.work_trips_of(route) {
            let trip_id = free_name(&trip.trip_id, &taken);
            taken.insert(trip_id.clone());
            let day_before = trip.start_s() < 0;
            let shape = work.shape_of(trip, &mut shapes, |points, _| {
                new_shapes.push(points.to_vec());
                (bundle.shapes.len() + new_shapes.len()) as u32 - 1
            });
            trips.push(OutTrip {
                trip_id,
                service: services.of(&trip.dates, day_before),
                day_before,
                shape,
                picked: Picked {
                    source: Source::Work(number),
                    dates: trip.dates.clone(),
                    start_s: trip.start_s(),
                },
            });
        }
    }
    let mut routes = BTreeSet::new();
    let mut stops = BTreeSet::new();
    if full {
        // A route that lost all its trips is not in the result.
        let ridden = |route: &u32| {
            !work.removed_routes.contains_key(route)
                || work.work_trips_of(*route).next().is_some()
                || trips.iter().any(|trip| match trip.picked.source {
                    Source::Base(number, _) => bundle.trips[number as usize].route_index == *route,
                    Source::Work(_) => false,
                })
        };
        routes.extend((0..work.route_count()).filter(ridden));
        stops.extend(0..(bundle.stops.len() + work.stops.len()) as u32);
    } else {
        for trip in work.work_trips() {
            routes.insert(trip.route);
            stops.extend(trip.calls.iter().map(|call| call.stop));
        }
        routes.extend(work.changed_routes.keys());
        stops.extend((0..work.stops.len()).map(|index| (bundle.stops.len() + index) as u32));
    }

    let mut summary = ExportSummary {
        feed_id: work.feed_id().to_owned(),
        stop_count: stops.len(),
        route_count: routes.len(),
        trip_count: trips.len(),
        ..ExportSummary::default()
    };
    let fares = bundle.fares.as_ref();
    let mut zip = zip::ZipWriter::new(out);
    let options = SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(true);
    let start = |zip: &mut zip::ZipWriter<W>, name: &str, header: &str| -> Result<()> {
        zip.start_file(name, options)
            .with_context(|| format!("adding {name}"))?;
        writeln!(zip, "{header}")?;
        Ok(())
    };
    let mut lines = Vec::with_capacity(1 << 16);
    // Rows are collected before they go into the archive.
    macro_rules! flush {
        ($limit:expr) => {
            if lines.len() > $limit {
                zip.write_all(&lines)?;
                lines.clear();
            }
        };
    }

    start(
        &mut zip,
        "agency.txt",
        "agency_id,agency_name,agency_url,agency_timezone",
    )?;
    // A bundle keeps the ids of the agencies, not their names.
    const NO_AGENCY: &str = "agency";
    let agency_id = |agency: &str| {
        if agency.is_empty() {
            NO_AGENCY.to_owned()
        } else {
            agency.to_owned()
        }
    };
    let used = routes
        .iter()
        .map(|route| work.agency_of(*route).unwrap_or_default());
    let used = used.map(agency_id).collect::<BTreeSet<_>>();
    for agency in &used {
        row(
            &mut lines,
            &[
                agency,
                agency,
                "https://example.invalid",
                &bundle.agency_timezone,
            ],
        )?;
    }
    flush!(0);

    start(
        &mut zip,
        "stops.txt",
        "stop_id,stop_name,stop_lat,stop_lon,zone_id,location_type,parent_station",
    )?;
    let details = bundle.details.as_deref();
    let station_of = |stop: u32| {
        let own = details?.stops.get(stop as usize)?.station;
        Some((own, details?.stations.get(own as usize)?))
    };
    let zone_of = |stop: u32| {
        let like = work.fares.stops_like.get(&stop).copied().unwrap_or(stop);
        let fares = fares?;
        let zone = *fares.stop_zone.get(like as usize)?;
        fares.zones.get(zone as usize).map(String::as_str)
    };
    let mut stations = BTreeMap::<u32, (f64, f64, f64)>::new();
    for &stop in &stops {
        let record = work.stop(stop);
        let station = station_of(stop);
        if let Some((number, _)) = station {
            let sum = stations.entry(number).or_default();
            *sum = (sum.0 + record.lon, sum.1 + record.lat, sum.2 + 1.0);
        }
        row(
            &mut lines,
            &[
                &record.stop_id,
                &record.name,
                &format!("{:.7}", record.lat),
                &format!("{:.7}", record.lon),
                zone_of(stop).unwrap_or_default(),
                "0",
                station.map_or("", |(_, station)| &station.stop_id),
            ],
        )?;
        flush!(1 << 16);
    }
    for (number, (lon, lat, count)) in &stations {
        let Some(details) = details else { continue };
        let station = &details.stations[*number as usize];
        row(
            &mut lines,
            &[
                &station.stop_id,
                &station.name,
                &format!("{:.7}", lat / count),
                &format!("{:.7}", lon / count),
                "",
                "1",
                "",
            ],
        )?;
    }
    flush!(0);

    start(
        &mut zip,
        "routes.txt",
        "route_id,agency_id,route_short_name,route_long_name,route_type,route_color",
    )?;
    for &route in &routes {
        let record = work.route(route);
        row(
            &mut lines,
            &[
                &record.route_id,
                &agency_id(work.agency_of(route).unwrap_or_default()),
                &record.short_name,
                &record.long_name,
                &record.mode.gtfs_route_type().to_string(),
                work.colors.get(&route).map_or("", String::as_str),
            ],
        )?;
    }
    flush!(0);

    start(
        &mut zip,
        "calendar_dates.txt",
        "service_id,date,exception_type",
    )?;
    for ((dates, day_before), number) in services.list.iter().zip(1..) {
        let service = format!("s{number}");
        for date in dates.iter() {
            let mut date = work.index.dates[date as usize];
            if *day_before {
                date = date.previous_day().context("a date is out of range")?;
            }
            row(&mut lines, &[&service, &gtfs_date(date), "1"])?;
        }
        flush!(1 << 16);
    }
    flush!(0);

    let shape_id = |shape: u32| match shape.checked_sub(bundle.shapes.len() as u32) {
        None => bundle.shapes[shape as usize].shape_id.clone(),
        Some(new) => format!("edit-shape-{}", new + 1),
    };
    start(
        &mut zip,
        "trips.txt",
        "route_id,service_id,trip_id,trip_headsign,direction_id,shape_id",
    )?;
    for trip in &trips {
        let (route, headsign, direction) = match &trip.picked.source {
            Source::Base(number, _) => {
                let record = &bundle.trips[*number as usize];
                (
                    record.route_index,
                    record.headsign.clone(),
                    work.index.direction(*number),
                )
            }
            Source::Work(_) => {
                let own = work.look(&trip.picked);
                (own.route, own.headsign.clone(), own.direction)
            }
        };
        row(
            &mut lines,
            &[
                &work.route(route).route_id,
                &format!("s{}", trip.service),
                &trip.trip_id,
                &headsign,
                &direction.map_or(String::new(), |direction| direction.to_string()),
                &trip.shape.map_or(String::new(), shape_id),
            ],
        )?;
        flush!(1 << 16);
    }
    flush!(0);

    start(
        &mut zip,
        "stop_times.txt",
        "trip_id,arrival_time,departure_time,stop_id,stop_sequence,pickup_type,drop_off_type",
    )?;
    for trip in &trips {
        let add_s = if trip.day_before { 86_400 } else { 0 };
        let own: WorkTrip;
        let calls = match &trip.picked.source {
            Source::Base(number, slot) => &work.index.calls(*number, slot),
            Source::Work(_) => {
                own = work.look(&trip.picked).into_owned();
                &own.calls
            }
        };
        summary.stop_time_count += calls.len();
        for (number, call) in calls.iter().enumerate() {
            // The first call of a trip has no arrival of its own.
            let arrival_s = if number == 0 {
                call.departure_s
            } else {
                call.arrival_s
            };
            let departure_s = call.departure_s.max(arrival_s);
            row(
                &mut lines,
                &[
                    &trip.trip_id,
                    &time(arrival_s + add_s),
                    &time(departure_s + add_s),
                    &work.stop(call.stop).stop_id,
                    &(number + 1).to_string(),
                    flag(call.pickup || number + 1 == calls.len()),
                    flag(call.drop_off || number == 0),
                ],
            )?;
        }
        flush!(1 << 16);
    }
    flush!(0);

    let used = trips
        .iter()
        .filter_map(|trip| trip.shape)
        .collect::<BTreeSet<_>>();
    if !used.is_empty() {
        start(
            &mut zip,
            "shapes.txt",
            "shape_id,shape_pt_lat,shape_pt_lon,shape_pt_sequence",
        )?;
        for shape in used {
            let points: Vec<[f64; 2]> = match shape.checked_sub(bundle.shapes.len() as u32) {
                None => bundle.shapes[shape as usize].points.iter().collect(),
                Some(new) => new_shapes[new as usize].clone(),
            };
            let id = cell(&shape_id(shape));
            for ([lon, lat], sequence) in points.iter().zip(1..) {
                writeln!(lines, "{id},{lat:.7},{lon:.7},{sequence}")?;
            }
            flush!(1 << 16);
        }
        flush!(0);
    }

    if full {
        write_rules(work, &mut zip, options, &mut summary)?;
    } else {
        start(&mut zip, REMOVED_TRIPS_FILE, "trip_id,start_time,date")?;
        for (trip, slot, dates) in work.gone_trips() {
            let trip_id = &bundle.trips[trip as usize].trip_id;
            for date in dates.iter() {
                let date = gtfs_date(work.index.dates[date as usize]);
                row(
                    &mut lines,
                    &[trip_id, &time(i64::from(slot.start_s)), &date],
                )?;
            }
            flush!(1 << 16);
        }
        flush!(0);
        zip.start_file(EDIT_FILE, options)?;
        match edits {
            [edit] => serde_json::to_writer_pretty(&mut zip, edit)?,
            edits => serde_json::to_writer_pretty(&mut zip, edits)?,
        }
    }
    zip.finish().context("finishing the archive")?;
    Ok(summary)
}

/// Transfers and the fare files of the first kind, as the feed has them.
fn write_rules<W: Write + Seek>(
    work: &FeedWork,
    zip: &mut zip::ZipWriter<W>,
    options: SimpleFileOptions,
    summary: &mut ExportSummary,
) -> Result<()> {
    let bundle = work.index.bundle();
    let mut lines = Vec::new();
    if !bundle.transfer_rules.is_empty() {
        zip.start_file("transfers.txt", options)?;
        writeln!(
            lines,
            "from_stop_id,to_stop_id,from_route_id,to_route_id,from_trip_id,to_trip_id,transfer_type,min_transfer_time"
        )?;
        let stop = |index: u32| bundle.stops[index as usize].stop_id.as_str();
        let route = |index: Option<u32>| {
            index.map_or("", |index| bundle.routes[index as usize].route_id.as_str())
        };
        let trip = |index: Option<u32>| {
            index.map_or("", |index| bundle.trips[index as usize].trip_id.as_str())
        };
        for rule in &bundle.transfer_rules {
            let (kind, seconds) = match rule.rule_type {
                TransitTransferType::Recommended => ("0", String::new()),
                TransitTransferType::Timed => ("1", String::new()),
                TransitTransferType::MinimumTime => ("2", rule.min_transfer_time_s.to_string()),
                TransitTransferType::Forbidden => ("3", String::new()),
            };
            row(
                &mut lines,
                &[
                    stop(rule.from_stop_index),
                    stop(rule.to_stop_index),
                    route(rule.from_route_index),
                    route(rule.to_route_index),
                    trip(rule.from_trip_index),
                    trip(rule.to_trip_index),
                    kind,
                    &seconds,
                ],
            )?;
            if lines.len() > 1 << 16 {
                zip.write_all(&lines)?;
                lines.clear();
            }
        }
        zip.write_all(&lines)?;
    }
    let Some(fares) = &bundle.fares else {
        return Ok(());
    };
    if fares.v2.is_some() {
        summary.left_out.push("the Fares v2 files".into());
    }
    if !work.fares.route_prices.is_empty() {
        summary.left_out.push("the prices of new lines".into());
    }
    if let Some(v1) = &fares.v1 {
        zip.start_file("fare_attributes.txt", options)?;
        writeln!(
            zip,
            "fare_id,price,currency_type,payment_method,transfers,agency_id,transfer_duration"
        )?;
        let text = |value: Option<String>| value.unwrap_or_default();
        for fare in &v1.fares {
            let agency = fare.agency.filter(|agency| *agency != FARE_NONE);
            row(
                zip,
                &[
                    &fare.fare_id,
                    &from_milli(fare.amount).to_string(),
                    &fare.currency,
                    &fare.payment_method.to_string(),
                    &text(fare.transfers.map(|count| count.to_string())),
                    &text(agency.map(|agency| fares.agencies[agency as usize].clone())),
                    &text(fare.transfer_duration_s.map(|seconds| seconds.to_string())),
                ],
            )?;
        }
        zip.start_file("fare_rules.txt", options)?;
        writeln!(zip, "fare_id,route_id,origin_id,destination_id,contains_id")?;
        let zone = |zone: Option<u32>| zone.map_or("", |zone| fares.zones[zone as usize].as_str());
        // A new line has the rules of the route that it is like.
        let mut like = BTreeMap::<u32, Vec<u32>>::new();
        for (route, of) in &work.fares.routes_like {
            like.entry(*of).or_default().push(*route);
        }
        for rule in &v1.rules {
            let alike = rule
                .route
                .and_then(|route| like.get(&route))
                .into_iter()
                .flatten();
            for route in std::iter::once(rule.route).chain(alike.map(|route| Some(*route))) {
                row(
                    zip,
                    &[
                        &v1.fares[rule.fare as usize].fare_id,
                        route.map_or("", |route| &work.route(route).route_id),
                        zone(rule.origin_zone),
                        zone(rule.destination_zone),
                        zone(rule.contains_zone),
                    ],
                )?;
            }
        }
    }
    Ok(())
}
