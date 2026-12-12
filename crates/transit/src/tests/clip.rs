//! The GTFS filter on small feeds: each rule that keeps the tables of a
//! filtered feed consistent has a test here.
//!
//! The corridor feed has stops A to G along latitude 53, 0.01 degrees
//! (~670 m) apart from longitude 6.00. The region of most tests is a box
//! around C, D and E.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::PathBuf;

use super::fixtures::*;
use crate::*;

type Rows = Vec<BTreeMap<String, String>>;

#[derive(Clone)]
struct Feed(BTreeMap<&'static str, String>);

impl Feed {
    fn set(&mut self, name: &'static str, header: &str, rows: &[&str]) -> &mut Self {
        self.0.insert(name, csv(header, rows));
        self
    }

    fn write_dir(&self) -> PathBuf {
        let dir = temp_path("clip-feed");
        std::fs::create_dir_all(&dir).unwrap();
        for (name, text) in &self.0 {
            std::fs::write(dir.join(name), text).unwrap();
        }
        dir
    }
}

const STOPS_HEADER: &str = "stop_id,stop_name,stop_lat,stop_lon";
const CORRIDOR_STOPS: [&str; 7] = [
    "A,A,53.0,6.00",
    "B,B,53.0,6.01",
    "C,C,53.0,6.02",
    "D,D,53.0,6.03",
    "E,E,53.0,6.04",
    "F,F,53.0,6.05",
    "G,G,53.0,6.06",
];
const STOP_TIMES_HEADER: &str = "trip_id,arrival_time,departure_time,stop_id,stop_sequence";

/// Trip `T1` of route `R1` runs A to G, ten minutes a stop from 08:00, with
/// sequence numbers 10, 20, and so on. Trip `T2` of route `R2` (agency `X`)
/// runs F to G only.
fn corridor() -> Feed {
    let mut feed = Feed(BTreeMap::new());
    feed.set(
        "agency.txt",
        "agency_id,agency_name,agency_url,agency_timezone",
        &[
            "A,Fixture,https://example.test,Europe/Amsterdam",
            "X,Other,https://example.test,Europe/Amsterdam",
        ],
    )
    .set("stops.txt", STOPS_HEADER, &CORRIDOR_STOPS)
    .set(
        "routes.txt",
        "route_id,agency_id,route_short_name,route_long_name,route_type",
        &["R1,A,1,Line 1,3", "R2,X,2,Line 2,2"],
    )
    .set(
        "trips.txt",
        "route_id,service_id,trip_id,trip_headsign,block_id",
        &["R1,WEEK,T1,G,BLOCK1", "R2,WEEK,T2,G,"],
    )
    .set(
        "calendar.txt",
        "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date",
        &["WEEK,1,1,1,1,1,1,1,20260501,20260531"],
    )
    .set(
        "stop_times.txt",
        STOP_TIMES_HEADER,
        &[
            "T1,08:00:00,08:00:00,A,10",
            "T1,08:10:00,08:11:00,B,20",
            "T1,08:20:00,08:21:00,C,30",
            "T1,08:30:00,08:31:00,D,40",
            "T1,08:40:00,08:41:00,E,50",
            "T1,08:50:00,08:51:00,F,60",
            "T1,09:00:00,09:00:00,G,70",
            "T2,10:00:00,10:00:00,F,1",
            "T2,10:10:00,10:10:00,G,2",
        ],
    );
    feed
}

/// A box around C, D and E.
fn cde(buffer_m: f64) -> GtfsRegion {
    GtfsRegion::bbox([6.015, 52.99, 6.045, 53.01], buffer_m).unwrap()
}

fn options(trips: GtfsTripPolicy, outside_stops: u32) -> GtfsClipOptions {
    GtfsClipOptions {
        region: Some(cde(0.0)),
        trips,
        outside_stops,
        ..GtfsClipOptions::default()
    }
}

struct Clipped {
    tables: BTreeMap<String, Rows>,
    report: GtfsClipReport,
}

impl Clipped {
    fn rows(&self, file: &str) -> &Rows {
        self.tables
            .get(file)
            .unwrap_or_else(|| panic!("the output has no {file}"))
    }

    fn column(&self, file: &str, column: &str) -> Vec<String> {
        self.rows(file)
            .iter()
            .map(|row| row[column].clone())
            .collect()
    }

    fn has(&self, file: &str) -> bool {
        self.tables.contains_key(file)
    }

    fn counts(&self, file: &str) -> (u64, u64) {
        let table = self.report.table(file).unwrap();
        (table.rows, table.kept)
    }
}

fn read_zip(path: &std::path::Path) -> BTreeMap<String, Rows> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(path).unwrap()).unwrap();
    let mut tables = BTreeMap::new();
    for index in 0..archive.len() {
        let mut file = archive.by_index(index).unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        let mut reader = ::csv::ReaderBuilder::new()
            .flexible(true)
            .from_reader(text.as_bytes());
        let headers = reader.headers().unwrap().clone();
        let rows = reader
            .records()
            .map(|record| {
                headers
                    .iter()
                    .zip(record.unwrap().iter())
                    .map(|(header, value)| (header.to_string(), value.to_string()))
                    .collect()
            })
            .collect();
        tables.insert(file.name().to_string(), rows);
    }
    tables
}

fn try_clip(feed: &Feed, options: &GtfsClipOptions) -> anyhow::Result<Clipped> {
    let dir = feed.write_dir();
    let out = temp_path("clip-out").with_extension("zip");
    let result = clip_gtfs(&dir, &out, options).map(|report| Clipped {
        tables: read_zip(&out),
        report,
    });
    std::fs::remove_dir_all(dir).unwrap();
    let _ = std::fs::remove_file(out);
    result
}

fn clip(feed: &Feed, options: &GtfsClipOptions) -> Clipped {
    try_clip(feed, options).unwrap()
}

fn import_options() -> TransitImportOptions {
    TransitImportOptions {
        name: "fixture".to_string(),
        source_label: "fixture".to_string(),
        service_start_date: SERVICE_START.to_string(),
        service_days: 1,
        realtime_details: false,
    }
}

fn import_full(feed: &Feed) -> TransitBundle {
    let dir = feed.write_dir();
    let bundle = import_gtfs(&dir, import_options()).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    bundle
}

fn import_clipped(feed: &Feed, options: &GtfsClipOptions) -> (TransitBundle, GtfsClipReport) {
    let dir = feed.write_dir();
    let result = import_gtfs_clipped(&dir, import_options(), options).unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    result
}

/// `(trip, from stop, to stop, departure, arrival)` of each connection.
fn connections(bundle: &TransitBundle) -> BTreeSet<(String, String, String, u32, u32)> {
    bundle
        .connections
        .iter()
        .map(|connection| {
            (
                bundle.trips[connection.trip_index as usize].trip_id.clone(),
                bundle.stops[connection.from_stop_index as usize]
                    .stop_id
                    .clone(),
                bundle.stops[connection.to_stop_index as usize]
                    .stop_id
                    .clone(),
                connection.departure_s,
                connection.arrival_s,
            )
        })
        .collect()
}

fn stop_times_of(clipped: &Clipped, trip: &str) -> Vec<(String, String, String, String)> {
    clipped
        .rows("stop_times.txt")
        .iter()
        .filter(|row| row["trip_id"] == trip)
        .map(|row| {
            (
                row["stop_sequence"].clone(),
                row["stop_id"].clone(),
                row["arrival_time"].clone(),
                row["departure_time"].clone(),
            )
        })
        .collect()
}

fn strings(values: &[&str]) -> Vec<String> {
    values.iter().map(|value| value.to_string()).collect()
}

// --- Trip policies -----------------------------------------------------------

#[test]
fn touching_keeps_the_calls_in_the_region_and_one_call_on_each_side() {
    let clipped = clip(&corridor(), &options(GtfsTripPolicy::Touching, 1));
    let row = |sequence: &str, stop: &str, arrival: &str, departure: &str| {
        (
            sequence.to_string(),
            stop.to_string(),
            arrival.to_string(),
            departure.to_string(),
        )
    };
    // B to F, with the sequence numbers and the times of the source.
    assert_eq!(
        stop_times_of(&clipped, "T1"),
        vec![
            row("20", "B", "08:10:00", "08:11:00"),
            row("30", "C", "08:20:00", "08:21:00"),
            row("40", "D", "08:30:00", "08:31:00"),
            row("50", "E", "08:40:00", "08:41:00"),
            row("60", "F", "08:50:00", "08:51:00"),
        ]
    );
    assert_eq!(clipped.report.trips_shortened, 1);
    assert_eq!(clipped.report.stops_in_region, 3);
    assert_eq!(clipped.report.stop_times_passes, 1);
    assert_eq!(clipped.counts("stop_times.txt"), (9, 5));
    // T2 does not call in the region; its route, agency and stop G go.
    assert_eq!(clipped.column("trips.txt", "trip_id"), strings(&["T1"]));
    assert_eq!(clipped.column("routes.txt", "route_id"), strings(&["R1"]));
    assert_eq!(clipped.column("agency.txt", "agency_id"), strings(&["A"]));
    assert_eq!(
        clipped.column("stops.txt", "stop_id"),
        strings(&["B", "C", "D", "E", "F"])
    );
    assert_eq!(clipped.counts("stops.txt"), (7, 5));
    // The block of the trip stays: the vehicle still runs the block in order.
    assert_eq!(
        clipped.column("trips.txt", "block_id"),
        strings(&["BLOCK1"])
    );
}

#[test]
fn outside_stops_sets_the_calls_kept_outside_the_region() {
    let none = clip(&corridor(), &options(GtfsTripPolicy::Touching, 0));
    assert_eq!(
        none.column("stop_times.txt", "stop_id"),
        strings(&["C", "D", "E"])
    );
    let two = clip(&corridor(), &options(GtfsTripPolicy::Touching, 2));
    assert_eq!(
        two.column("stop_times.txt", "stop_id"),
        strings(&["A", "B", "C", "D", "E", "F", "G"])
    );
    // All calls stay, so the rows are the rows of the source.
    assert_eq!(two.report.trips_shortened, 0);
    assert_eq!(
        two.column("stop_times.txt", "stop_sequence"),
        strings(&["10", "20", "30", "40", "50", "60", "70"])
    );
}

#[test]
fn inside_keeps_only_the_calls_in_the_region() {
    let clipped = clip(&corridor(), &options(GtfsTripPolicy::Inside, 1));
    assert_eq!(
        clipped.column("stop_times.txt", "stop_id"),
        strings(&["C", "D", "E"])
    );
    assert_eq!(
        clipped.column("stops.txt", "stop_id"),
        strings(&["C", "D", "E"])
    );
}

#[test]
fn whole_keeps_all_calls_of_a_trip_that_calls_in_the_region() {
    let clipped = clip(&corridor(), &options(GtfsTripPolicy::Whole, 1));
    assert_eq!(clipped.counts("stop_times.txt"), (9, 7));
    assert_eq!(clipped.report.trips_shortened, 0);
    assert_eq!(clipped.column("trips.txt", "trip_id"), strings(&["T1"]));
    assert_eq!(clipped.column("stops.txt", "stop_id").len(), 7);
}

#[test]
fn the_margin_of_the_region_adds_stops() {
    // B and F are 335 m from the box, A and G are 1005 m from it.
    let mut wide = options(GtfsTripPolicy::Inside, 0);
    wide.region = Some(cde(700.0));
    let clipped = clip(&corridor(), &wide);
    assert_eq!(
        clipped.column("stop_times.txt", "stop_id"),
        strings(&["B", "C", "D", "E", "F"])
    );
    assert_eq!(clipped.report.buffer_m, Some(700.0));
    assert_eq!(clipped.report.stops_in_region, 5);
}

/// The trip leaves the region and comes back: A (out), C (in), N (out, to
/// the north), E (in), G (out).
fn twice() -> Feed {
    let mut feed = corridor();
    let mut stops = CORRIDOR_STOPS.to_vec();
    stops.push("N,N,53.2,6.03");
    feed.set("stops.txt", STOPS_HEADER, &stops).set(
        "stop_times.txt",
        STOP_TIMES_HEADER,
        &[
            "T1,08:00:00,08:00:00,A,1",
            "T1,08:20:00,08:21:00,C,2",
            "T1,08:30:00,08:31:00,N,3",
            "T1,08:40:00,08:41:00,E,4",
            "T1,09:00:00,09:00:00,G,5",
        ],
    );
    feed
}

#[test]
fn a_trip_that_crosses_the_boundary_twice_stays_one_trip() {
    // Touching keeps the calls outside the region between the first and the
    // last call in the region.
    let touching = clip(&twice(), &options(GtfsTripPolicy::Touching, 0));
    assert_eq!(
        touching.column("stop_times.txt", "stop_id"),
        strings(&["C", "N", "E"])
    );
    assert_eq!(
        touching.column("stops.txt", "stop_id"),
        strings(&["C", "E", "N"])
    );

    // Inside drops the call at N. The vehicle then runs from C to E with the
    // times of the source.
    let (bundle, report) = import_clipped(&twice(), &options(GtfsTripPolicy::Inside, 0));
    assert_eq!(
        connections(&bundle),
        BTreeSet::from([(
            "T1".to_string(),
            "C".to_string(),
            "E".to_string(),
            hm(8, 21),
            hm(8, 40)
        )])
    );
    assert_eq!(report.trips_shortened, 1);
}

#[test]
fn a_trip_with_one_kept_call_is_dropped() {
    // Only D is in the region, and no call outside the region stays.
    let mut feed = corridor();
    feed.set(
        "stop_times.txt",
        STOP_TIMES_HEADER,
        &[
            "T1,08:00:00,08:00:00,A,1",
            "T1,08:30:00,08:31:00,D,2",
            "T1,09:00:00,09:00:00,G,3",
            "T2,10:00:00,10:00:00,C,1",
            "T2,10:10:00,10:10:00,E,2",
        ],
    );
    let clipped = clip(&feed, &options(GtfsTripPolicy::Inside, 0));
    assert_eq!(clipped.column("trips.txt", "trip_id"), strings(&["T2"]));
    assert_eq!(clipped.column("stops.txt", "stop_id"), strings(&["C", "E"]));
    // With one call outside on each side, T1 stays as A, D, G.
    let clipped = clip(&feed, &options(GtfsTripPolicy::Touching, 1));
    assert_eq!(
        clipped.column("trips.txt", "trip_id"),
        strings(&["T1", "T2"])
    );
}

#[test]
fn the_filter_fails_when_nothing_is_left() {
    let mut nowhere = options(GtfsTripPolicy::Touching, 1);
    nowhere.region = Some(GtfsRegion::bbox([1.0, 1.0, 2.0, 2.0], 0.0).unwrap());
    let error = try_clip(&corridor(), &nowhere).err().unwrap();
    assert!(
        error
            .to_string()
            .contains("no stop of the feed is in the region")
    );

    // The stops are in the region, but no service runs in the window.
    let mut late = options(GtfsTripPolicy::Touching, 1);
    late.service_start_date = Some("2027-01-01".to_string());
    late.service_days = Some(7);
    let error = try_clip(&corridor(), &late).err().unwrap();
    assert!(error.to_string().contains("keeps no trip"), "{error}");
}

// --- The importer sees the same timetable ------------------------------------

#[test]
fn a_clipped_import_has_the_connections_of_the_full_import_in_the_region() {
    let feed = corridor();
    let full = connections(&import_full(&feed));
    let kept = |stops: &[&str]| {
        full.iter()
            .filter(|(trip, from, to, _, _)| {
                trip == "T1" && stops.contains(&from.as_str()) && stops.contains(&to.as_str())
            })
            .cloned()
            .collect::<BTreeSet<_>>()
    };
    let (touching, report) = import_clipped(&feed, &options(GtfsTripPolicy::Touching, 1));
    assert_eq!(connections(&touching), kept(&["B", "C", "D", "E", "F"]));
    assert_eq!(report.table("trips.txt").unwrap().kept, 1);
    assert!(
        touching
            .import_diagnostics
            .iter()
            .any(|note| note.contains("GTFS filter kept 5 of 7 stops"))
    );
    let (inside, _) = import_clipped(&feed, &options(GtfsTripPolicy::Inside, 1));
    assert_eq!(connections(&inside), kept(&["C", "D", "E"]));
    let (whole, _) = import_clipped(&feed, &options(GtfsTripPolicy::Whole, 1));
    assert_eq!(
        connections(&whole),
        kept(&["A", "B", "C", "D", "E", "F", "G"])
    );
}

#[test]
fn a_shortened_trip_keeps_the_times_that_the_importer_interpolates() {
    // Only A and G have times. The importer spreads the other calls evenly
    // by row count, so C is at 08:20, D at 08:30 and E at 08:40.
    let mut feed = corridor();
    feed.set(
        "stop_times.txt",
        "trip_id,arrival_time,departure_time,stop_id,stop_sequence,timepoint",
        &[
            "T1,08:00:00,08:00:00,A,1,1",
            "T1,,,B,2,0",
            "T1,,,C,3,0",
            "T1,,,D,4,0",
            "T1,,,E,5,0",
            "T1,,,F,6,0",
            "T1,09:00:00,09:00:00,G,7,1",
        ],
    );
    let full = connections(&import_full(&feed));
    for policy in [GtfsTripPolicy::Touching, GtfsTripPolicy::Inside] {
        let (bundle, _) = import_clipped(&feed, &options(policy, 0));
        let clipped = connections(&bundle);
        assert_eq!(clipped.len(), 2);
        assert!(clipped.is_subset(&full), "{policy:?}: {clipped:?}");
    }
    let clipped = clip(&feed, &options(GtfsTripPolicy::Touching, 0));
    assert_eq!(
        clipped.column("stop_times.txt", "arrival_time"),
        strings(&["08:20:00", "08:30:00", "08:40:00"])
    );
    assert_eq!(
        clipped.column("stop_times.txt", "timepoint"),
        strings(&["0", "0", "0"])
    );
}

#[test]
fn interleaved_stop_times_give_the_same_result_in_two_reads() {
    let mut feed = corridor();
    let grouped = clip(&feed, &options(GtfsTripPolicy::Touching, 1));
    feed.set(
        "stop_times.txt",
        STOP_TIMES_HEADER,
        &[
            "T1,08:40:00,08:41:00,E,50",
            "T2,10:00:00,10:00:00,F,1",
            "T1,08:00:00,08:00:00,A,10",
            "T1,08:10:00,08:11:00,B,20",
            "T2,10:10:00,10:10:00,G,2",
            "T1,08:30:00,08:31:00,D,40",
            "T1,08:20:00,08:21:00,C,30",
            "T1,09:00:00,09:00:00,G,70",
            "T1,08:50:00,08:51:00,F,60",
        ],
    );
    let interleaved = clip(&feed, &options(GtfsTripPolicy::Touching, 1));
    assert_eq!(interleaved.report.stop_times_passes, 2);
    assert_eq!(interleaved.report.notes.len(), 1);
    let sorted = |clipped: &Clipped| {
        let mut rows = stop_times_of(clipped, "T1");
        rows.sort();
        rows
    };
    assert_eq!(sorted(&interleaved), sorted(&grouped));
    assert_eq!(interleaved.counts("stop_times.txt"), (9, 5));
    assert_eq!(
        interleaved.column("stops.txt", "stop_id"),
        grouped.column("stops.txt", "stop_id")
    );
}

// --- Stations ----------------------------------------------------------------

/// D is platform `D` of station `SD` with an entrance, a walkway node and a
/// boarding area. G is platform `G` of station `SG`, outside the region.
fn stations() -> Feed {
    let mut feed = corridor();
    feed.set(
        "stops.txt",
        "stop_id,stop_name,stop_lat,stop_lon,location_type,parent_station,level_id",
        &[
            "A,A,53.0,6.00,,,",
            "B,B,53.0,6.01,,,",
            "C,C,53.0,6.02,,,",
            "D,D,53.0,6.03,0,SD,L1",
            "D2,D other platform,53.0,6.03,0,SD,L1",
            "E,E,53.0,6.04,,,",
            "F,F,53.0,6.05,,,",
            "G,G,53.0,6.06,0,SG,L9",
            "SD,Station D,53.0,6.03,1,,",
            "SG,Station G,53.0,6.06,1,,",
            "ED,Entrance D,53.0,6.0301,2,SD,L0",
            "ND,Node D,,,3,SD,L0",
            "BD,Boarding D,,,4,D,L1",
            "EG,Entrance G,53.0,6.0601,2,SG,L9",
        ],
    )
    .set(
        "pathways.txt",
        "pathway_id,from_stop_id,to_stop_id,pathway_mode,is_bidirectional",
        &["P1,ED,ND,1,1", "P2,ND,D,2,1", "P3,ND,D2,2,1", "P4,EG,G,1,1"],
    )
    .set(
        "levels.txt",
        "level_id,level_index",
        &["L0,0", "L1,1", "L9,9"],
    );
    feed
}

#[test]
fn stations_entrances_pathways_and_levels_follow_the_kept_platforms() {
    let clipped = clip(&stations(), &options(GtfsTripPolicy::Inside, 0));
    // The platform D, its station, and the entrance, node and boarding area
    // of the station stay. D2 has no kept stop time. Station G goes.
    assert_eq!(
        clipped
            .column("stops.txt", "stop_id")
            .into_iter()
            .collect::<BTreeSet<_>>(),
        strings(&["C", "D", "E", "SD", "ED", "ND", "BD"])
            .into_iter()
            .collect()
    );
    assert_eq!(
        clipped.column("pathways.txt", "pathway_id"),
        strings(&["P1", "P2"])
    );
    assert_eq!(
        clipped.column("levels.txt", "level_id"),
        strings(&["L0", "L1"])
    );

    // The station of a stop outside the region stays with the stop.
    let clipped = clip(&stations(), &options(GtfsTripPolicy::Whole, 0));
    let stops = clipped.column("stops.txt", "stop_id");
    for id in ["G", "SG", "EG"] {
        assert!(stops.contains(&id.to_string()), "{id} of {stops:?}");
    }
    assert_eq!(clipped.column("levels.txt", "level_id").len(), 3);
}

#[test]
fn a_clipped_station_feed_imports_with_its_transfers() {
    let mut feed = stations();
    feed.set(
        "transfers.txt",
        "from_stop_id,to_stop_id,transfer_type,min_transfer_time",
        &["SD,SD,2,120", "SG,SG,2,300", "C,G,2,600"],
    );
    let clipped = clip(&feed, &options(GtfsTripPolicy::Inside, 0));
    assert_eq!(
        clipped.column("transfers.txt", "from_stop_id"),
        strings(&["SD"])
    );
    let (bundle, _) = import_clipped(&feed, &options(GtfsTripPolicy::Inside, 0));
    assert!(!bundle.transfer_rules.is_empty());
    assert_eq!(bundle.stops.len(), 3);
}

#[test]
fn transfers_between_dropped_routes_and_trips_go() {
    let mut feed = corridor();
    feed.set(
        "transfers.txt",
        "from_stop_id,to_stop_id,from_route_id,to_route_id,from_trip_id,to_trip_id,transfer_type",
        &[
            "C,D,,,,,2",
            "C,D,R1,R1,,,1",
            "C,D,R1,R2,,,1",
            "C,D,,,T1,T1,1",
            "C,D,,,T1,T2,1",
            "C,A,,,,,2",
            ",,R1,R1,,,1",
        ],
    );
    let clipped = clip(&feed, &options(GtfsTripPolicy::Inside, 0));
    assert_eq!(clipped.counts("transfers.txt"), (7, 4));
    assert_eq!(
        clipped.column("transfers.txt", "to_route_id"),
        strings(&["", "R1", "", "R1"])
    );
}

// --- Shapes ------------------------------------------------------------------

/// Shape `S1` has a point at each stop and one between two stops, 670 m and
/// 335 m apart. Shape `S2` belongs to trip `T2`.
fn shaped(with_distance: bool) -> Feed {
    let mut feed = corridor();
    feed.set(
        "trips.txt",
        "route_id,service_id,trip_id,trip_headsign,shape_id",
        &["R1,WEEK,T1,G,S1", "R2,WEEK,T2,G,S2"],
    );
    let points = (0..=12)
        .map(|index| {
            let distance = if with_distance {
                (index * 335).to_string()
            } else {
                String::new()
            };
            format!(
                "S1,53.0,{:.3},{index},{distance}",
                6.0 + index as f64 * 0.005
            )
        })
        .chain([
            "S2,53.0,6.05,0,0".to_string(),
            "S2,53.0,6.06,1,670".to_string(),
        ])
        .collect::<Vec<_>>();
    feed.set(
        "shapes.txt",
        "shape_id,shape_pt_lat,shape_pt_lon,shape_pt_sequence,shape_dist_traveled",
        &points.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    let stop_times = [
        ("A", "08:00:00", 0),
        ("B", "08:10:00", 670),
        ("C", "08:20:00", 1340),
        ("D", "08:30:00", 2010),
        ("E", "08:40:00", 2680),
        ("F", "08:50:00", 3350),
        ("G", "09:00:00", 4020),
    ]
    .iter()
    .enumerate()
    .map(|(index, (stop, time, distance))| {
        let distance = if with_distance {
            distance.to_string()
        } else {
            String::new()
        };
        format!("T1,{time},{time},{stop},{},{distance}", index + 1)
    })
    .chain([
        "T2,10:00:00,10:00:00,F,1,".to_string(),
        "T2,10:10:00,10:10:00,G,2,".to_string(),
    ])
    .collect::<Vec<_>>();
    feed.set(
        "stop_times.txt",
        "trip_id,arrival_time,departure_time,stop_id,stop_sequence,shape_dist_traveled",
        &stop_times.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    feed
}

#[test]
fn a_shape_is_cut_to_the_kept_calls_with_one_point_on_each_side() {
    for with_distance in [true, false] {
        let clipped = clip(
            &shaped(with_distance),
            &options(GtfsTripPolicy::Touching, 0),
        );
        // C is point 4 and E is point 8; points 3 and 9 are the margin. The
        // shape of the dropped trip T2 goes.
        assert_eq!(
            clipped.column("shapes.txt", "shape_pt_sequence"),
            strings(&["3", "4", "5", "6", "7", "8", "9"]),
            "with_distance {with_distance}"
        );
        assert_eq!(clipped.report.shapes_shortened, 1);
        assert_eq!(clipped.counts("shapes.txt"), (15, 7));
        assert!(
            clipped
                .column("shapes.txt", "shape_id")
                .iter()
                .all(|id| id == "S1")
        );
    }
}

#[test]
fn a_shape_stays_whole_when_a_trip_uses_all_of_it() {
    let clipped = clip(&shaped(true), &options(GtfsTripPolicy::Whole, 0));
    assert_eq!(clipped.counts("shapes.txt"), (15, 13));
    assert_eq!(clipped.report.shapes_shortened, 0);

    // T3 shares the shape and is cut at C only; T1 is cut on both sides. The
    // shape keeps what the two trips need together: from C to the end.
    let mut feed = shaped(true);
    feed.set(
        "trips.txt",
        "route_id,service_id,trip_id,trip_headsign,shape_id",
        &["R1,WEEK,T1,G,S1", "R1,WEEK,T3,G,S1"],
    );
    let mut region = options(GtfsTripPolicy::Touching, 0);
    region.region = Some(GtfsRegion::bbox([6.015, 52.99, 6.065, 53.01], 0.0).unwrap());
    feed.set(
        "stop_times.txt",
        "trip_id,arrival_time,departure_time,stop_id,stop_sequence,shape_dist_traveled",
        &[
            "T1,08:00:00,08:00:00,A,1,0",
            "T1,08:20:00,08:20:00,C,2,1340",
            "T1,08:40:00,08:40:00,E,3,2680",
            "T3,09:00:00,09:00:00,B,1,670",
            "T3,09:20:00,09:20:00,D,2,2010",
            "T3,09:40:00,09:40:00,G,3,4020",
        ],
    );
    let clipped = clip(&feed, &region);
    assert_eq!(
        clipped.column("shapes.txt", "shape_pt_sequence"),
        strings(&["3", "4", "5", "6", "7", "8", "9", "10", "11", "12"])
    );
}

#[test]
fn a_clipped_shape_gives_the_leg_geometry_of_the_full_shape() {
    let feed = shaped(true);
    let (bundle, _) = import_clipped(&feed, &options(GtfsTripPolicy::Touching, 0));
    assert_eq!(bundle.shapes.len(), 1);
    assert_eq!(bundle.shapes[0].points.len(), 7);
    assert_eq!(bundle.shapes[0].points.get(1), [6.02, 53.0]);
    assert!(bundle.trips.iter().all(|trip| trip.shape_index == Some(0)));
}

// --- Frequencies -------------------------------------------------------------

#[test]
fn a_frequency_moves_with_the_first_kept_call() {
    let mut feed = corridor();
    feed.set(
        "frequencies.txt",
        "trip_id,start_time,end_time,headway_secs",
        &["T1,06:00:00,07:00:00,1800", "T2,06:00:00,07:00:00,600"],
    );
    // The first kept call, at C, departs 21 minutes after the first call.
    let clipped = clip(&feed, &options(GtfsTripPolicy::Inside, 0));
    assert_eq!(clipped.counts("frequencies.txt"), (2, 1));
    assert_eq!(
        clipped.column("frequencies.txt", "start_time"),
        strings(&["06:21:00"])
    );
    assert_eq!(
        clipped.column("frequencies.txt", "end_time"),
        strings(&["07:21:00"])
    );

    // So the vehicles pass C, D and E when they do in the full feed.
    let full = connections(&import_full(&feed));
    let (bundle, _) = import_clipped(&feed, &options(GtfsTripPolicy::Inside, 0));
    let clipped = connections(&bundle);
    assert_eq!(clipped.len(), 4);
    assert!(clipped.is_subset(&full), "{clipped:?}");
    assert!(clipped.contains(&(
        "T1".to_string(),
        "C".to_string(),
        "D".to_string(),
        hm(6, 21),
        hm(6, 30)
    )));
}

// --- Calendars ---------------------------------------------------------------

fn calendars() -> Feed {
    let mut feed = corridor();
    feed.set(
        "trips.txt",
        "route_id,service_id,trip_id,trip_headsign",
        &[
            "R1,WEEK,T1,G",
            "R1,JUNE,T3,G",
            "R1,EXTRA,T4,G",
            "R1,OFF,T5,G",
        ],
    )
    .set(
        "calendar.txt",
        "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date",
        &[
            "WEEK,1,1,1,1,1,1,1,20260501,20260531",
            "JUNE,1,1,1,1,1,1,1,20260601,20260630",
            "OFF,1,0,0,0,0,0,0,20260501,20260531",
        ],
    )
    .set(
        "calendar_dates.txt",
        "service_id,date,exception_type",
        &[
            "EXTRA,20260512,1",
            "EXTRA,20260601,1",
            "OFF,20260511,2",
            "WEEK,20260520,2",
        ],
    )
    .set(
        "feed_info.txt",
        "feed_publisher_name,feed_publisher_url,feed_lang,feed_start_date,feed_end_date",
        &["Fixture,https://example.test,nl,20260101,20261231"],
    );
    let mut rows = Vec::new();
    for trip in ["T1", "T3", "T4", "T5"] {
        rows.push(format!("{trip},08:20:00,08:20:00,C,1"));
        rows.push(format!("{trip},08:40:00,08:40:00,E,2"));
    }
    feed.set(
        "stop_times.txt",
        STOP_TIMES_HEADER,
        &rows.iter().map(String::as_str).collect::<Vec<_>>(),
    );
    feed
}

#[test]
fn the_service_window_keeps_the_services_that_run_in_it() {
    // Monday 11 May to Wednesday 13 May 2026.
    let mut window = options(GtfsTripPolicy::Touching, 1);
    window.service_start_date = Some("2026-05-11".to_string());
    window.service_days = Some(3);
    let clipped = clip(&calendars(), &window);
    // WEEK runs each day. EXTRA runs on the 12th. JUNE starts later. OFF
    // runs on Mondays only, and the Monday of the window is removed.
    assert_eq!(
        clipped.column("trips.txt", "trip_id"),
        strings(&["T1", "T4"])
    );
    assert_eq!(clipped.counts("trips.txt"), (4, 2));
    // The calendars are cut to the window.
    assert_eq!(
        clipped.column("calendar.txt", "service_id"),
        strings(&["WEEK"])
    );
    assert_eq!(
        clipped.column("calendar.txt", "start_date"),
        strings(&["20260511"])
    );
    assert_eq!(
        clipped.column("calendar.txt", "end_date"),
        strings(&["20260513"])
    );
    assert_eq!(
        clipped.rows("calendar_dates.txt"),
        &vec![BTreeMap::from([
            ("service_id".to_string(), "EXTRA".to_string()),
            ("date".to_string(), "20260512".to_string()),
            ("exception_type".to_string(), "1".to_string()),
        ])]
    );
    assert_eq!(
        clipped.column("feed_info.txt", "feed_start_date"),
        strings(&["20260511"])
    );
    assert_eq!(
        clipped.column("feed_info.txt", "feed_end_date"),
        strings(&["20260513"])
    );
}

#[test]
fn without_a_service_window_the_calendars_of_kept_trips_stay_whole() {
    let clipped = clip(&calendars(), &options(GtfsTripPolicy::Touching, 1));
    assert_eq!(clipped.column("trips.txt", "trip_id").len(), 4);
    assert_eq!(clipped.counts("calendar.txt"), (3, 3));
    assert_eq!(clipped.counts("calendar_dates.txt"), (4, 4));
    assert_eq!(
        clipped.column("feed_info.txt", "feed_start_date"),
        strings(&["20260101"])
    );

    // A service without kept trips goes with its calendar rows.
    let mut feed = calendars();
    feed.set(
        "stop_times.txt",
        STOP_TIMES_HEADER,
        &[
            "T1,08:20:00,08:20:00,C,1",
            "T1,08:40:00,08:40:00,E,2",
            "T5,08:20:00,08:20:00,A,1",
            "T5,08:40:00,08:40:00,B,2",
        ],
    );
    let clipped = clip(&feed, &options(GtfsTripPolicy::Touching, 1));
    assert_eq!(
        clipped.column("calendar.txt", "service_id"),
        strings(&["WEEK"])
    );
    assert_eq!(
        clipped.column("calendar_dates.txt", "service_id"),
        strings(&["WEEK"])
    );
}

// --- Agency, route type and route filters ------------------------------------

#[test]
fn agency_route_type_and_route_filters_work_without_a_region() {
    let only = |change: &dyn Fn(&mut GtfsClipOptions)| {
        let mut options = GtfsClipOptions::default();
        change(&mut options);
        clip(&corridor(), &options)
    };
    let by_agency = only(&|options| options.agencies = strings(&["X"]));
    assert_eq!(by_agency.column("trips.txt", "trip_id"), strings(&["T2"]));
    assert_eq!(by_agency.column("agency.txt", "agency_id"), strings(&["X"]));
    assert_eq!(
        by_agency.column("stops.txt", "stop_id"),
        strings(&["F", "G"])
    );
    assert_eq!(by_agency.report.buffer_m, None);

    let by_type = only(&|options| options.route_types = vec![3]);
    assert_eq!(by_type.column("routes.txt", "route_id"), strings(&["R1"]));
    assert_eq!(by_type.counts("stop_times.txt"), (9, 7));

    let by_route = only(&|options| options.routes = strings(&["R2"]));
    assert_eq!(by_route.column("routes.txt", "route_id"), strings(&["R2"]));

    // Filters combine: route R2 is not of type 3.
    let none = GtfsClipOptions {
        routes: strings(&["R2"]),
        route_types: vec![3],
        ..Default::default()
    };
    assert!(try_clip(&corridor(), &none).is_err());

    let unknown = GtfsClipOptions {
        agencies: strings(&["NOPE"]),
        ..Default::default()
    };
    let error = try_clip(&corridor(), &unknown).err().unwrap();
    assert!(error.to_string().contains("no agency_id NOPE"), "{error}");
    let unknown = GtfsClipOptions {
        routes: strings(&["R9"]),
        ..Default::default()
    };
    assert!(try_clip(&corridor(), &unknown).is_err());
}

#[test]
fn agency_names_are_kept_or_dropped_and_unknown_names_are_noted() {
    let named = |keep: &[&str], drop: &[&str]| {
        let options = GtfsClipOptions {
            keep_agency_names: strings(keep),
            drop_agency_names: strings(drop),
            ..GtfsClipOptions::default()
        };
        clip(&corridor(), &options)
    };
    let of_x = named(&["Other"], &[]);
    assert_eq!(of_x.column("trips.txt", "trip_id"), strings(&["T2"]));
    let without_x = named(&[], &["Other", "Closed Ltd"]);
    assert_eq!(
        without_x.column("agency.txt", "agency_name"),
        strings(&["Fixture"])
    );
    assert_eq!(without_x.column("trips.txt", "trip_id"), strings(&["T1"]));
    assert!(without_x.report.notes[0].contains("Closed Ltd"));
}

#[test]
fn shapes_can_be_left_out() {
    let mut options = GtfsClipOptions::default();
    let feed = shaped(true);
    assert!(clip(&feed, &options).has("shapes.txt"));
    options.drop_shapes = true;
    let clipped = clip(&feed, &options);
    assert!(!clipped.has("shapes.txt"));
    assert!(
        clipped
            .column("trips.txt", "shape_id")
            .iter()
            .all(String::is_empty)
    );
}

#[test]
fn a_calendar_is_extended_only_on_request() {
    // After the last date of the calendar, 30 June.
    let mut options = GtfsClipOptions {
        service_start_date: Some("2026-07-06".to_string()),
        service_days: Some(7),
        ..GtfsClipOptions::default()
    };
    assert!(try_clip(&calendars(), &options).is_err());
    options.extend_calendar = true;
    let clipped = clip(&calendars(), &options);
    // WEEK and OFF end earlier than the feed does.
    assert_eq!(clipped.column("trips.txt", "trip_id"), strings(&["T3"]));
    assert_eq!(
        clipped.column("calendar.txt", "end_date"),
        strings(&["20260712"])
    );
    assert!(clipped.report.notes[0].contains("not from the publisher"));
    let dir = calendars().write_dir();
    let (bundle, _) = import_gtfs_clipped(
        &dir,
        TransitImportOptions {
            service_start_date: "2026-07-06".to_string(),
            ..import_options()
        },
        &options,
    )
    .unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    assert_eq!(bundle.trips.len(), 1);
}

#[test]
fn a_region_and_an_agency_filter_work_together() {
    let mut both = options(GtfsTripPolicy::Whole, 0);
    both.agencies = strings(&["X"]);
    // Agency X has no trip in the region.
    assert!(try_clip(&corridor(), &both).is_err());
    both.agencies = strings(&["A"]);
    let clipped = clip(&corridor(), &both);
    assert_eq!(clipped.column("trips.txt", "trip_id"), strings(&["T1"]));
}

// --- Fares -------------------------------------------------------------------

#[test]
fn fares_v1_lose_the_rules_of_dropped_routes_and_zones() {
    let mut feed = corridor();
    feed.set(
        "stops.txt",
        "stop_id,stop_name,stop_lat,stop_lon,zone_id",
        &[
            "A,A,53.0,6.00,ZA",
            "B,B,53.0,6.01,ZA",
            "C,C,53.0,6.02,ZC",
            "D,D,53.0,6.03,ZC",
            "E,E,53.0,6.04,ZC",
            "F,F,53.0,6.05,ZF",
            "G,G,53.0,6.06,ZF",
        ],
    )
    .set(
        "fare_attributes.txt",
        "fare_id,price,currency_type,payment_method,transfers,agency_id",
        &[
            "LOCAL,2.00,EUR,0,0,A",
            "CROSS,4.00,EUR,0,0,A",
            "LINE2,3.00,EUR,0,0,",
            "FLAT,1.00,EUR,0,0,",
            "OTHER,9.00,EUR,0,0,X",
        ],
    )
    .set(
        "fare_rules.txt",
        "fare_id,route_id,origin_id,destination_id,contains_id",
        &[
            "LOCAL,R1,ZC,ZC,",
            "CROSS,R1,ZA,ZC,",
            "CROSS,R1,ZC,ZF,",
            "LINE2,R2,,,",
            "OTHER,,,,",
        ],
    );
    let clipped = clip(&feed, &options(GtfsTripPolicy::Inside, 0));
    // Zones ZA and ZF have no stop left, route R2 and agency X are gone.
    assert_eq!(clipped.counts("fare_rules.txt"), (5, 1));
    assert_eq!(
        clipped.column("fare_rules.txt", "fare_id"),
        strings(&["LOCAL"])
    );
    // FLAT has no rule: it applies to all trips and stays.
    assert_eq!(
        clipped.column("fare_attributes.txt", "fare_id"),
        strings(&["LOCAL", "FLAT"])
    );
    let (bundle, _) = import_clipped(&feed, &options(GtfsTripPolicy::Inside, 0));
    assert!(bundle.fares.is_some());
}

#[test]
fn fares_v2_lose_the_areas_and_networks_that_are_empty() {
    let mut feed = corridor();
    feed.set(
        "stop_areas.txt",
        "area_id,stop_id",
        &["CENTRE,C", "CENTRE,D", "EAST,F", "EAST,G", "WEST,A"],
    )
    .set(
        "areas.txt",
        "area_id,area_name",
        &["CENTRE,Centre", "EAST,East", "WEST,West", "SPARE,Spare"],
    )
    .set(
        "route_networks.txt",
        "network_id,route_id",
        &["BUS,R1", "RAIL,R2"],
    )
    .set(
        "networks.txt",
        "network_id,network_name",
        &["BUS,Bus", "RAIL,Rail"],
    )
    .set(
        "fare_products.txt",
        "fare_product_id,fare_product_name,amount,currency",
        &["P1,Single,2.00,EUR", "P2,Rail single,5.00,EUR"],
    )
    .set(
        "fare_leg_rules.txt",
        "leg_group_id,network_id,from_area_id,to_area_id,fare_product_id",
        &[
            "G_CENTRE,BUS,CENTRE,CENTRE,P1",
            "G_EAST,BUS,CENTRE,EAST,P1",
            "G_RAIL,RAIL,,,P2",
            "G_ANY,,,,P1",
        ],
    )
    .set(
        "fare_transfer_rules.txt",
        "from_leg_group_id,to_leg_group_id,fare_transfer_type,transfer_count",
        &[
            "G_CENTRE,G_CENTRE,0,1",
            "G_CENTRE,G_RAIL,0,",
            "G_EAST,G_CENTRE,0,",
            "G_ANY,G_CENTRE,0,",
        ],
    );
    let clipped = clip(&feed, &options(GtfsTripPolicy::Inside, 0));
    assert_eq!(
        clipped.column("stop_areas.txt", "stop_id"),
        strings(&["C", "D"])
    );
    // SPARE had no stop in the source, so it did not lose its stops.
    assert_eq!(
        clipped.column("areas.txt", "area_id"),
        strings(&["CENTRE", "SPARE"])
    );
    assert_eq!(
        clipped.column("route_networks.txt", "network_id"),
        strings(&["BUS"])
    );
    assert_eq!(
        clipped.column("networks.txt", "network_id"),
        strings(&["BUS"])
    );
    assert_eq!(
        clipped.column("fare_leg_rules.txt", "leg_group_id"),
        strings(&["G_CENTRE", "G_ANY"])
    );
    assert_eq!(
        clipped.column("fare_transfer_rules.txt", "from_leg_group_id"),
        strings(&["G_CENTRE", "G_ANY"])
    );
    // Products are not tied to the region.
    assert_eq!(
        clipped.column("fare_products.txt", "fare_product_id").len(),
        2
    );
    let (bundle, _) = import_clipped(&feed, &options(GtfsTripPolicy::Inside, 0));
    assert!(bundle.fares.is_some());
}

// --- Other files -------------------------------------------------------------

#[test]
fn translations_and_attributions_follow_their_records() {
    let mut feed = corridor();
    feed.set(
        "translations.txt",
        "table_name,field_name,language,translation,record_id,record_sub_id,field_value",
        &[
            "stops,stop_name,en,Stop C,C,,",
            "stops,stop_name,en,Stop A,A,,",
            "routes,route_long_name,en,Line one,R1,,",
            "routes,route_long_name,en,Line two,R2,,",
            "trips,trip_headsign,en,To G,T2,,",
            "stop_times,stop_headsign,en,Via D,T1,40,",
            "stop_times,stop_headsign,en,Via A,T1,10,",
            "agency,agency_name,en,Other,X,,",
            "stops,stop_name,en,By value,,,A",
            "feed_info,feed_publisher_name,en,Fixture,,,",
        ],
    )
    .set(
        "attributions.txt",
        "attribution_id,agency_id,route_id,trip_id,organization_name,is_producer",
        &["1,A,,,Org,1", "2,X,,,Org,1", "3,,R2,,Org,1", "4,,,T1,Org,1"],
    );
    let clipped = clip(&feed, &options(GtfsTripPolicy::Inside, 0));
    assert_eq!(
        clipped.column("translations.txt", "translation"),
        strings(&["Stop C", "Line one", "Via D", "By value", "Fixture"])
    );
    // D keeps the stop_sequence of the source.
    let row = clipped
        .rows("translations.txt")
        .iter()
        .find(|row| row["table_name"] == "stop_times")
        .unwrap();
    assert_eq!(row["record_sub_id"], "40");
    assert_eq!(
        clipped.column("attributions.txt", "attribution_id"),
        strings(&["1", "4"])
    );
}

#[test]
fn unknown_files_are_copied_and_empty_optional_tables_are_left_out() {
    let mut feed = corridor();
    feed.0.insert(
        "licenses.txt",
        "name,url\nCC0,https://example.test\n".to_string(),
    );
    feed.set(
        "frequencies.txt",
        "trip_id,start_time,end_time,headway_secs",
        &["T2,06:00:00,07:00:00,600"],
    );
    let clipped = clip(&feed, &options(GtfsTripPolicy::Inside, 0));
    assert_eq!(clipped.column("licenses.txt", "name"), strings(&["CC0"]));
    assert!(!clipped.has("frequencies.txt"));
    assert_eq!(clipped.counts("frequencies.txt"), (1, 0));
    assert!(clipped.has("calendar.txt"));
}

#[test]
fn a_zip_with_a_byte_order_mark_and_quoted_fields_is_read() {
    let mut feed = corridor();
    feed.0.insert(
        "stops.txt",
        format!(
            "\u{feff}{}",
            csv(
                STOPS_HEADER,
                &[
                    "C,\"C, the \"\"centre\"\"\",53.0,6.02",
                    "D,D,53.0,6.03",
                    "E,E,53.0,6.04",
                    "A,A,53.0,6.00",
                    "B,B,53.0,6.01",
                    "F,F,53.0,6.05",
                    "G,G,53.0,6.06",
                ]
            )
        ),
    );
    let source = temp_path("clip-source").with_extension("zip");
    write_gtfs_zip(&source, &feed.0.clone().into_iter().collect()).unwrap();
    let out = temp_path("clip-out").with_extension("zip");
    let report = clip_gtfs(&source, &out, &options(GtfsTripPolicy::Inside, 0)).unwrap();
    let tables = read_zip(&out);
    assert_eq!(report.table("stops.txt").unwrap().kept, 3);
    assert_eq!(tables["stops.txt"][0]["stop_id"], "C");
    assert_eq!(tables["stops.txt"][0]["stop_name"], "C, the \"centre\"");
    // The clipped zip is a feed that imports.
    let bundle = import_gtfs(&out, import_options()).unwrap();
    assert_eq!(bundle.connections.len(), 2);
    assert!(clip_gtfs(&source, &source, &GtfsClipOptions::default()).is_err());
    assert!(
        source.exists(),
        "the input stays when the output is refused"
    );
    std::fs::remove_file(source).unwrap();
    std::fs::remove_file(out).unwrap();
}
