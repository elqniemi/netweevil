use super::*;

fn stop(stop_id: &str, name: &str, lon: f64, lat: f64) -> ScenarioStop {
    ScenarioStop {
        stop_id: stop_id.into(),
        name: name.into(),
        lon,
        lat,
    }
}

/// A line stop timed from `average_speed_kph` and `default_dwell_s`.
fn line_stop(stop_id: &str) -> ScenarioLineStop {
    ScenarioLineStop {
        stop_id: stop_id.into(),
        travel_s: None,
        dwell_s: None,
        path: None,
    }
}

fn build_options(
    feed_id: &str,
    service_start_date: &str,
    service_days: u32,
) -> ScenarioBuildOptions {
    ScenarioBuildOptions {
        feed_id: feed_id.into(),
        source_label: "scenario".into(),
        service_start_date: service_start_date.into(),
        service_days,
    }
}

/// One bidirectional rail line Groningen - Heerenveen - Lelystad on weekdays:
/// half-hourly 06:00-07:00 plus an explicit 23:30 departure.
fn scenario() -> GtfsScenario {
    GtfsScenario {
        schema_version: GTFS_SCENARIO_SCHEMA_VERSION,
        scenario_id: "lelylijn".to_string(),
        label: "Lelylijn".to_string(),
        base_feed_id: None,
        output_feed_id: None,
        agency: ScenarioAgency::default(),
        service_start_date: Some("2026-05-11".to_string()),
        service_days: Some(7),
        stops: vec![
            stop("gn", "Groningen", 6.5665, 53.2107),
            stop("hv", "Heerenveen", 5.9167, 52.9600),
            stop("ly", "Lelystad", 5.4744, 52.5079),
        ],
        lines: vec![ScenarioLine {
            line_id: "LL".into(),
            short_name: "LL".into(),
            long_name: "Lelylijn".into(),
            mode: TransitMode::Rail,
            color: Some("0E7C86".into()),
            headsign: None,
            stops: vec![
                line_stop("gn"),
                ScenarioLineStop {
                    stop_id: "hv".into(),
                    travel_s: Some(1200),
                    dwell_s: Some(60),
                    path: None,
                },
                line_stop("ly"),
            ],
            average_speed_kph: 160.0,
            default_dwell_s: 30,
            bidirectional: true,
            services: vec![ScenarioService {
                days: [true, true, true, true, true, false, false],
                windows: vec![ScenarioHeadwayWindow {
                    start: "06:00".into(),
                    end: "07:00".into(),
                    headway_min: 30,
                }],
                departures: vec!["23:30".into()],
            }],
        }],
        removed_route_ids: Vec::new(),
        created_at: String::new(),
        updated_at: String::new(),
    }
}

#[test]
fn expands_headways_and_both_directions() {
    let scenario = scenario();
    let files = scenario.gtfs_files(None).unwrap();
    let file = |name: &str| &files.iter().find(|(file, _)| *file == name).unwrap().1;
    // 3 headway departures + 1 explicit, times two directions.
    assert_eq!(file("trips.txt").lines().count() - 1, 8);
    let stop_times = file("stop_times.txt");
    assert!(stop_times.contains("LL_s1_d0_0001,06:00:00,06:00:00,gn,1"));
    assert!(stop_times.contains("LL_s1_d0_0001,06:20:00,06:21:00,hv,2"));
    // Reverse direction reuses the forward segment times in reverse order.
    assert!(stop_times.contains("LL_s1_d1_0002,06:30:00,06:30:00,ly,1"));
    let summary = scenario.summary(None).unwrap();
    assert_eq!(summary.trip_count, 8);
    assert_eq!(summary.stop_count, 3);
}

#[test]
fn builds_a_stand_alone_bundle() {
    let bundle = build_scenario_bundle(
        &scenario(),
        None,
        &build_options("lelylijn", "2026-05-11", 7),
    )
    .unwrap();
    assert_eq!(bundle.stops.len(), 3);
    assert_eq!(bundle.routes.len(), 1);
    assert_eq!(bundle.trips.len(), 8);
    // 5 weekdays x 8 trips x 2 connections.
    assert_eq!(bundle.connections.len(), 80);
    let patterns = route_patterns(&bundle, "LL", 10);
    assert_eq!(patterns.len(), 2);
    assert_eq!(patterns[0].stops.len(), 3);
}

#[test]
fn overlays_on_a_base_feed_and_removes_routes() {
    let base =
        build_scenario_bundle(&scenario(), None, &build_options("base", "2026-05-11", 7)).unwrap();
    let mut overlay = scenario();
    overlay.scenario_id = "express".into();
    overlay.base_feed_id = Some("base".into());
    // Reuses the base feed's gn and ly stops and adds a new one.
    overlay.stops = vec![stop("dr", "Drachten", 6.09, 53.11)];
    overlay.lines[0].line_id = "LLX".into();
    overlay.lines[0].stops = vec![line_stop("gn"), line_stop("dr"), line_stop("ly")];
    overlay.removed_route_ids = vec!["LL".into()];
    // The service window comes from the base feed, so the options leave it empty.
    let merged =
        build_scenario_bundle(&overlay, Some(&base), &build_options("base_express", "", 0))
            .unwrap();

    assert_eq!(merged.stops.len(), 4);
    assert_eq!(merged.routes.len(), 2);
    assert!(
        merged
            .connections
            .iter()
            .all(|connection| connection.route_index == 1)
    );
    assert_eq!(merged.connections.len(), 80);
    let gn = merged
        .stops
        .iter()
        .position(|stop| stop.stop_id == "gn")
        .unwrap() as u32;
    assert!(
        merged
            .connections
            .iter()
            .any(|connection| connection.from_stop_index == gn)
    );
    assert_eq!(merged.time_origin_unix_s, base.time_origin_unix_s);
}

#[test]
fn rejects_unknown_stop_references() {
    let mut scenario = scenario();
    scenario.lines[0].stops[1].stop_id = "missing".into();
    let error = scenario.validate(None).unwrap_err().to_string();
    assert!(error.contains("unknown stop 'missing'"));
}

/// The line of `scenario` with a path from Groningen to Heerenveen over
/// Drachten; the way on to Lelystad has none.
fn scenario_with_path() -> GtfsScenario {
    let mut scenario = scenario();
    let stop = &mut scenario.lines[0].stops[1];
    stop.travel_s = None;
    stop.path = Some(vec![[6.5665, 53.2107], [6.09, 53.11], [5.9167, 52.96]]);
    scenario
}

#[test]
fn a_drawn_path_becomes_the_shape_of_both_directions() {
    let scenario = scenario_with_path();
    let files = scenario.gtfs_files(None).unwrap();
    let file = |name: &str| &files.iter().find(|(file, _)| *file == name).unwrap().1;
    assert_eq!(
        file("shapes.txt").lines().collect::<Vec<_>>(),
        [
            "shape_id,shape_pt_lat,shape_pt_lon,shape_pt_sequence",
            "LL_d0,53.2107000,6.5665000,1",
            "LL_d0,53.1100000,6.0900000,2",
            "LL_d0,52.9600000,5.9167000,3",
            "LL_d0,52.5079000,5.4744000,4",
            "LL_d1,52.5079000,5.4744000,1",
            "LL_d1,52.9600000,5.9167000,2",
            "LL_d1,53.1100000,6.0900000,3",
            "LL_d1,53.2107000,6.5665000,4",
        ]
    );
    let bundle =
        build_scenario_bundle(&scenario, None, &build_options("lelylijn", "2026-05-11", 7))
            .unwrap();
    assert_eq!(bundle.shapes.len(), 2);
    assert!(bundle.trips.iter().all(|trip| trip.shape_index.is_some()));

    // The path is longer than the straight line, and the running time follows it.
    let mut straight = scenario.clone();
    straight.lines[0].stops[1].path = None;
    let arrival = |scenario: &GtfsScenario| {
        let files = scenario.gtfs_files(None).unwrap();
        let times = &files
            .iter()
            .find(|(f, _)| *f == "stop_times.txt")
            .unwrap()
            .1;
        let row = times.lines().nth(2).unwrap();
        parse_clock(row.split(',').nth(1).unwrap()).unwrap()
    };
    assert!(arrival(&scenario) > arrival(&straight));
    // Without a path the feed has no shapes, as before.
    let files = straight.gtfs_files(None).unwrap();
    assert!(files.iter().all(|(name, _)| *name != "shapes.txt"));
}

#[test]
fn a_path_that_misses_its_stops_is_not_used() {
    let mut scenario = scenario_with_path();
    scenario.stops[1].lon += 0.01;
    let files = scenario.gtfs_files(None).unwrap();
    assert!(files.iter().all(|(name, _)| *name != "shapes.txt"));
    scenario.lines[0].stops[1].path = Some(vec![[6.5665, 953.2], [5.9, 52.9]]);
    assert!(scenario.validate(None).is_err());
}

#[test]
fn a_path_survives_the_document() {
    let text = serde_json::to_string(&scenario_with_path()).unwrap();
    let back: GtfsScenario = serde_json::from_str(&text).unwrap();
    assert_eq!(back.lines[0].stops[1].path.as_ref().unwrap().len(), 3);
    // Stops without one do not mention it.
    assert_eq!(text.matches("\"path\"").count(), 1);
}

#[test]
fn a_circular_line_is_drawn_once_per_segment() {
    let mut scenario = scenario();
    let corners = [[6.5665, 53.2107], [5.9167, 52.96], [5.4744, 52.5079]];
    let path = |from: [f64; 2], to: [f64; 2]| {
        Some(vec![from, [(from[0] + to[0]) / 2.0 + 0.1, from[1]], to])
    };
    let line = &mut scenario.lines[0];
    line.stops.push(line_stop("gn"));
    line.stops[1].path = path(corners[0], corners[1]);
    line.stops[2].path = path(corners[1], corners[2]);
    line.stops[3].path = path(corners[2], corners[0]);
    line.bidirectional = false;
    let bundle =
        build_scenario_bundle(&scenario, None, &build_options("ring", "2026-05-11", 7)).unwrap();
    let departures = crate::runtime::build_departures_by_stop(&bundle);
    let stops = crate::runtime::StopSpatialIndex::new(&bundle.stops);
    let transfers = crate::runtime::build_transfer_candidates(&bundle, &stops, 1.0);
    let modes = crate::TransitModeOptions::default();
    let network =
        crate::runtime::TransitRuntime::new(&bundle, &departures, &stops, &transfers, &modes, None);
    for connection in &bundle.connections {
        let geometry = crate::legs::transit_connection_geometry(&network, *connection);
        assert_eq!(geometry.len(), 3, "{geometry:?}");
    }
}
