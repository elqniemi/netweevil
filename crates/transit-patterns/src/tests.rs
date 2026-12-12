//! The pattern engine against the connection engine on the same feeds.

use std::path::PathBuf;
use std::sync::Arc;

use crate::fixtures::*;
use crate::*;

/// A feed written as a GTFS directory, removed when dropped.
struct FeedDir(PathBuf);

impl FeedDir {
    fn new(files: &GtfsFiles) -> Self {
        let dir = temp_path("patterns").with_extension("gtfs");
        std::fs::create_dir_all(&dir).unwrap();
        for name in GtfsFiles::names() {
            if let Some(text) = files.get(name) {
                std::fs::write(dir.join(name), text).unwrap();
            }
        }
        Self(dir)
    }

    fn import(
        &self,
        start_date: Option<&str>,
        days: Option<u32>,
    ) -> anyhow::Result<PatternTimetable> {
        let options = PatternImportOptions {
            name: "fixture".to_string(),
            source_label: "fixture".to_string(),
            service_start_date: start_date.map(str::to_string),
            service_days: days,
            clip: None,
        };
        Ok(import_gtfs_patterns(&self.0, &self.0, &options)?.0)
    }
}

impl Drop for FeedDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The timetable as a query sees it: from a file.
fn through_file(timetable: PatternTimetable) -> PatternTimetable {
    let path = temp_path("timetable");
    timetable.write(&path).unwrap();
    let timetable = PatternTimetable::open(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    timetable
}

struct Engines {
    connections: PreparedTransitRouter,
    patterns: PatternTransitRouter,
}

impl Engines {
    fn new(files: GtfsFiles, start_date: &str, days: u32) -> Self {
        let timetable = FeedDir::new(&files)
            .import(Some(start_date), Some(days))
            .unwrap();
        Self {
            connections: router(try_import(files, start_date, days).unwrap()),
            patterns: PatternTransitRouter::new(Arc::new(through_file(timetable))),
        }
    }

    /// Both engines return the same result, legs and geometry included.
    fn assert_equal(&self, request: &TransitRouteRequest) -> TransitRouteResult {
        let strip = |mut result: TransitRouteResult| {
            for leg in &mut result.legs {
                // A run number only tells the runs of one feed apart.
                leg.run_index = leg.run_index.map(|_| 0);
            }
            result
        };
        let old = strip(self.connections.execute_route(request).unwrap());
        let new = strip(self.patterns.execute_route(request).unwrap());
        assert_eq!(
            serde_json::to_value(&old).unwrap(),
            serde_json::to_value(&new).unwrap()
        );
        new
    }

    /// Both engines find the best time with the fewest transfers.
    fn assert_optimal(&self, request: &TransitRouteRequest) -> bool {
        let time = |result: &TransitRouteResult| {
            let summary = &result.summary;
            (result.outcome == TransitOutcome::Scheduled).then(|| {
                if request.time.arrive_by {
                    summary.departure_s
                } else {
                    summary.arrival_s.unwrap()
                }
            })
        };
        let old = self.connections.execute_route(request).unwrap();
        let new = self.patterns.execute_route(request).unwrap();
        let context = || serde_json::to_string(request).unwrap();
        assert_eq!(time(&old), time(&new), "{}", context());
        if time(&old).is_none() {
            return false;
        }
        let boardings = new.summary.boarding_count;
        assert_eq!(boardings, old.summary.boarding_count, "{}", context());
        let with_transfers = |max_transfers| {
            let mut request = request.clone();
            request.modes.max_transfers = max_transfers;
            time(&self.connections.execute_route(&request).unwrap())
        };
        assert_eq!(with_transfers(boardings - 1), time(&new), "{}", context());
        if boardings > 1 {
            assert_ne!(with_transfers(boardings - 2), time(&new), "{}", context());
        }
        self.assert_legs_connect(request, &new);
        true
    }

    /// The legs follow each other in place and time.
    fn assert_legs_connect(&self, request: &TransitRouteRequest, result: &TransitRouteResult) {
        let slack_s = request.modes.board_slack_s;
        for pair in result.legs.windows(2) {
            assert_eq!(pair[0].to_id, pair[1].from_id);
            let boards = pair[1].leg_type == TransitLegType::Transit;
            assert!(pair[0].arrival_s + if boards { slack_s } else { 0 } <= pair[1].departure_s);
        }
        let boarded = legs_of(result, TransitLegType::Transit).len();
        assert_eq!(boarded, usize::from(result.summary.boarding_count));
    }

    fn assert_same_area(&self, request: &TransitServiceAreaRequest) {
        let mut request = request.clone();
        request.returns.include_stop_segments = false;
        let old = self.connections.execute_service_area(&request).unwrap();
        let new = self.patterns.execute_service_area(&request).unwrap();
        assert_eq!(
            serde_json::to_value(&old).unwrap(),
            serde_json::to_value(&new).unwrap()
        );
    }
}

#[test]
fn fixture_journeys_are_the_same_in_both_engines() {
    for (files, day, depart_s, deadline_s) in [
        (line_feed(), 11, hm(8, 0), hm(8, 30)),
        (shaped_feed(), 11, hm(8, 0), hm(8, 30)),
        (frequency_feed(), 11, hm(8, 5), hm(8, 45)),
        (two_line_feed(), 11, hm(8, 0), hm(8, 45)),
        // A trip of 12 May that leaves at 25:00.
        (hardened_feed(), 13, hm(0, 50), hm(2, 0)),
    ] {
        let engines = Engines::new(files, SERVICE_START, 3);
        for arrive_by in [false, true] {
            let base_s = if arrive_by { deadline_s } else { depart_s };
            for shift_s in (0..7200).step_by(600) {
                let seconds = base_s + shift_s;
                let datetime = format!(
                    "2026-05-{day}T{:02}:{:02}:00",
                    seconds / 3600,
                    seconds % 3600 / 60
                );
                let mut request = route_request(&datetime, arrive_by);
                request.returns = full_returns();
                let result = engines.assert_equal(&request);
                if shift_s == 0 {
                    let expected = TransitOutcome::Scheduled;
                    assert_eq!(result.outcome, expected, "{datetime} {arrive_by}");
                }
                engines.assert_same_area(&area_for(&request));
            }
        }
    }
}

struct Random(u64);

impl Random {
    fn below(&mut self, count: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % u64::from(count)) as u32
    }
}

/// Lines over a small grid of stops with irregular times, overtaking trips,
/// calls without pickup or drop-off, overnight trips, frequencies, three
/// service calendars and transfer rules of every kind.
fn random_feed(random: &mut Random, rules: bool) -> GtfsFiles {
    let clock = |seconds: u32| {
        format!(
            "{:02}:{:02}:{:02}",
            seconds / 3600,
            seconds % 3600 / 60,
            seconds % 60
        )
    };
    let stops = (0..24)
        .map(|stop| {
            let (row, column) = (stop / 6, stop % 6);
            let lat = 53.0 + f64::from(row) * 0.004 + f64::from(random.below(30)) * 1e-5;
            let lon = 6.0 + f64::from(column) * 0.006 + f64::from(random.below(30)) * 1e-5;
            format!("S{stop},Stop {stop},{lat:.6},{lon:.6}")
        })
        .collect::<Vec<_>>();
    let (mut routes, mut trips, mut rows) = (Vec::new(), Vec::new(), Vec::new());
    let mut frequencies = Vec::new();
    for route in 0..10 {
        routes.push(format!(
            "R{route},{route},Line {route},{}",
            [3, 1, 0][route % 3]
        ));
        let length = 3 + random.below(5);
        let line = (0..length).map(|_| random.below(24)).collect::<Vec<_>>();
        for trip in 0..8 {
            let id = format!("T{route}_{trip}");
            let service = ["WEEK", "ODD", "LATE"][random.below(3) as usize];
            trips.push(format!("R{route},{service},{id},Line {route}"));
            let mut time_s = match trip {
                0 => 23 * 3600 + random.below(3600),
                1 => 25 * 3600 + random.below(3600),
                _ => 7 * 3600 + random.below(3 * 3600),
            };
            for (sequence, stop) in line.iter().enumerate() {
                let arrival_s = time_s + 60 + random.below(400);
                let departure_s = arrival_s + [0, 0, 30, 200][random.below(4) as usize];
                time_s = departure_s;
                rows.push(format!(
                    "{id},{},{},S{stop},{sequence},{},{}",
                    clock(arrival_s),
                    clock(departure_s),
                    [0, 0, 0, 1][random.below(4) as usize],
                    [0, 0, 0, 1][random.below(4) as usize],
                ));
            }
            if trip == 7 && route < 3 {
                frequencies.push(format!("{id},08:00:00,09:10:00,{}", 420 + route * 60));
            }
        }
    }
    fn refs(rows: &[String]) -> Vec<&str> {
        rows.iter().map(String::as_str).collect()
    }
    let mut files = feed(&refs(&stops), &refs(&routes), &refs(&trips), &[]);
    files.insert(
        "stop_times.txt",
        csv(
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence,pickup_type,drop_off_type",
            &refs(&rows),
        ),
    );
    files.insert(
        "calendar.txt",
        csv(
            "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date",
            &[
                "WEEK,1,1,1,1,1,1,1,20260101,20261231",
                "ODD,1,0,1,0,1,0,1,20260101,20261231",
                "LATE,0,0,0,0,0,0,0,20260101,20261231",
            ],
        ),
    );
    files.insert(
        "calendar_dates.txt",
        csv(
            "service_id,date,exception_type",
            &[
                "LATE,20261024,1",
                "LATE,20261025,1",
                "LATE,20261026,1",
                "WEEK,20261026,2",
            ],
        ),
    );
    files.insert(
        "frequencies.txt",
        csv(
            "trip_id,start_time,end_time,headway_secs",
            &refs(&frequencies),
        ),
    );
    if rules {
        let mut seen = std::collections::HashSet::new();
        let mut transfers = Vec::new();
        for _ in 0..60 {
            let (from, to) = (random.below(24), random.below(24));
            // One rule per specificity and stop pair, so none are ambiguous.
            let kind = [0, 1, 3, 4, 6][random.below(5) as usize];
            if !seen.insert((from, to, kind)) {
                continue;
            }
            let mut pick = |selects: bool, prefix: &str| {
                if !selects {
                    return String::new();
                }
                let route = random.below(10);
                match prefix {
                    "R" => format!("R{route}"),
                    _ => format!("T{route}_{}", random.below(8)),
                }
            };
            let selectors = [
                pick(kind == 1 || kind == 3, "R"),
                pick(kind == 3, "R"),
                pick(kind == 4 || kind == 6, "T"),
                pick(kind == 6, "T"),
            ];
            let rule = ["3,", "2,300", "2,30", "0,"][random.below(4) as usize];
            transfers.push(format!("S{from},S{to},{},{rule}", selectors.join(",")));
        }
        files.insert(
            "transfers.txt",
            csv(
                "from_stop_id,to_stop_id,from_route_id,to_route_id,from_trip_id,to_trip_id,transfer_type,min_transfer_time",
                &refs(&transfers),
            ),
        );
    }
    files
}

#[test]
fn random_journeys_and_areas_are_optimal_in_both_engines() {
    let mut random = Random(0x2545_F491_4F6C_DD1D);
    let mut scheduled = 0;
    for round in 0..8 {
        // The window covers the end of daylight saving time on 25 October.
        let files = random_feed(&mut random, round % 2 == 1);
        let engines = Engines::new(files, "2026-10-23", 5);
        for index in 0..150 {
            let arrive_by = index % 2 == 1;
            let hour = [0, 1, 4, 7, 8, 9, 10, 22, 23][random.below(9) as usize];
            let datetime = format!(
                "2026-10-{}T{hour:02}:{:02}:00",
                23 + random.below(5),
                random.below(60)
            );
            let mut request = route_request(&datetime, arrive_by);
            for point in [&mut request.origin, &mut request.destination] {
                point.lon = 6.0 + f64::from(random.below(3000)) * 1e-5;
                point.lat = 53.0 + f64::from(random.below(1200)) * 1e-5;
            }
            request.time.search_window_s = 1800 + random.below(3) * 5400;
            request.modes = TransitModeOptions {
                max_access_distance_m: 400.0,
                max_egress_distance_m: 400.0,
                max_transfers: random.below(5) as u8,
                max_transfer_distance_m: [0.0, 300.0, 500.0, 900.0][random.below(4) as usize],
                ..TransitModeOptions::default()
            };
            if random.below(4) == 0 {
                request.modes.transit = vec![TransitMode::Bus, TransitMode::Tram];
            }
            scheduled += usize::from(engines.assert_optimal(&request));
            if index % 5 == 0 {
                engines.assert_same_area(&area_for(&request));
            }
        }
    }
    assert!(scheduled > 300, "only {scheduled} journeys");
}

#[test]
fn rows_of_a_trip_may_be_anywhere_in_stop_times() {
    let mut random = Random(99);
    let files = random_feed(&mut random, true);
    let grouped = FeedDir::new(&files);
    let text = files.get("stop_times.txt").unwrap();
    let (header, rows) = text.trim_end().split_once('\n').unwrap();
    let mut rows = rows.lines().collect::<Vec<_>>();
    for index in (1..rows.len()).rev() {
        rows.swap(index, random.below(index as u32 + 1) as usize);
    }
    let mut files = files_copy(&files);
    files.insert("stop_times.txt", csv(header, &rows));
    let shuffled = FeedDir::new(&files);

    let journeys = |dir: &FeedDir| {
        let timetable = dir.import(Some("2026-10-23"), Some(3)).unwrap();
        let rides = timetable.summary().connection_count;
        let router = PatternTransitRouter::new(Arc::new(timetable));
        let journeys = (0..24)
            .map(|hour| {
                let mut request = route_request(&format!("2026-10-23T{hour:02}:00:00"), false);
                request.modes.max_access_distance_m = 600.0;
                request.modes.max_egress_distance_m = 600.0;
                let mut result = router.execute_route(&request).unwrap();
                for leg in &mut result.legs {
                    leg.run_index = None;
                }
                serde_json::to_string(&result).unwrap()
            })
            .collect::<Vec<_>>();
        (rides, journeys)
    };
    assert_eq!(journeys(&grouped), journeys(&shuffled));
}

fn files_copy(files: &GtfsFiles) -> GtfsFiles {
    let mut copy = GtfsFiles::default();
    for name in GtfsFiles::names() {
        if let Some(text) = files.get(name) {
            copy.insert(name, text.to_string());
        }
    }
    copy
}

#[test]
fn the_whole_calendar_is_imported_without_a_window() {
    let dir = FeedDir::new(&line_feed());
    let timetable = dir.import(None, None).unwrap();
    assert_eq!(timetable.service_dates().len(), 31);
    assert_eq!(timetable.service_dates()[0], "2026-05-01");
    // One trip, whatever the number of dates.
    assert_eq!(timetable.pattern_trip_count(), 1);
    let router = PatternTransitRouter::new(Arc::new(timetable));
    for day in [1, 15, 31] {
        let request = route_request(&format!("2026-05-{day:02}T08:00:00"), false);
        let result = router.execute_route(&request).unwrap();
        assert_eq!(result.outcome, TransitOutcome::Scheduled);
    }

    let error = FeedDir::new(&hardened_feed())
        .import(None, None)
        .unwrap_err();
    assert!(format!("{error:#}").contains("service"), "{error:#}");
}

#[test]
fn trips_longer_than_a_16_bit_time_keep_exact_seconds() {
    let mut files = line_feed();
    files.insert(
        "stop_times.txt",
        stop_times(&[
            "T1,08:10:00,08:10:30,A,1",
            "T1,29:15:01,29:15:31,B,2",
            "T1,29:20:07,29:20:07,C,3",
        ]),
    );
    let engines = Engines::new(files, SERVICE_START, 1);
    let mut request = depart_at(hm(8, 0));
    request.time.search_window_s = 24 * 3600;
    let result = engines.assert_equal(&request);
    let ride = first_leg(&result, TransitLegType::Transit);
    assert_eq!(ride.arrival_s - ride.departure_s, 21 * 3600 + 9 * 60 + 37);
}

#[test]
fn features_of_the_other_layout_are_refused_by_name() {
    let dir = FeedDir::new(&line_feed());
    let router = PatternTransitRouter::new(Arc::new(dir.import(None, None).unwrap()));
    let refused = |error: anyhow::Error, feature: &str| {
        let message = error.to_string();
        assert!(message.contains(feature), "{message}");
        assert!(message.contains("default timetable"), "{message}");
    };
    let mut request = depart_at(hm(8, 0));
    request.alternatives.max_routes = 3;
    refused(router.execute_route(&request).unwrap_err(), "alternatives");
    let mut request = depart_at(hm(8, 0));
    request.fares = Some(serde_json::from_str("{}").unwrap());
    refused(router.execute_route(&request).unwrap_err(), "fares");
    let mut request = depart_at(hm(8, 0));
    request.modes.min_transit_leg_duration_s = 60;
    refused(
        router.execute_route(&request).unwrap_err(),
        "minimum transit leg",
    );
    let mut area = area_for(&depart_at(hm(8, 0)));
    area.returns.include_stop_segments = true;
    refused(
        router.execute_service_area(&area).unwrap_err(),
        "include_stop_segments",
    );
}

#[test]
fn damaged_timetable_files_are_rejected() {
    let path = temp_path("damaged");
    let timetable = FeedDir::new(&line_feed()).import(None, None).unwrap();
    timetable.write(&path).unwrap();
    let bytes = std::fs::read(&path).unwrap();
    for length in [0, 7, 30, 200, bytes.len() / 2] {
        std::fs::write(&path, &bytes[..length]).unwrap();
        assert!(PatternTimetable::open(&path).is_err(), "{length} bytes");
    }
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn same_bus_prefers_the_shorter_walk_at_equal_door_to_door_times() {
    // At 4.8 km/h the walk to A2 or from C2 takes exactly one minute.
    let files = feed(
        &[
            "A,A,53.0,6.0",
            "A2,A2,53.000715,6.0",
            "C2,C2,53.000715,6.02",
            "C,C,53.0,6.02",
        ],
        &["R,1,Line 1,3"],
        &["R,WEEK,T1,C"],
        &[
            "T1,08:10:00,08:10:00,A,1",
            "T1,08:11:00,08:11:00,A2,2",
            "T1,08:29:00,08:29:00,C2,3",
            "T1,08:30:00,08:30:00,C,4",
        ],
    );
    let engines = Engines::new(files, SERVICE_START, 1);
    for reverse in [false, true] {
        let request = timed_request(reverse, hm(8, 0), hm(8, 35));
        for result in [
            engines.connections.execute_route(&request).unwrap(),
            engines.patterns.execute_route(&request).unwrap(),
        ] {
            let ride = first_leg(&result, TransitLegType::Transit);
            if reverse {
                assert_eq!(ride.from_id, "A");
            } else {
                assert_eq!(ride.to_id, "C");
            }
        }
    }
}
