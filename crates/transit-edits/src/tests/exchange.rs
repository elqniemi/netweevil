use std::io::{Cursor, Read};

use netweevil_transit::editor::{GtfsScenario, ScenarioBuildOptions, build_scenario_bundle};
use netweevil_transit::{TransitLegType, TransitRouteRequest, import_gtfs};
use netweevil_transit_network::{LiveFeed, NetworkFeed, NetworkOptions, TransitNetworks};

use super::*;

fn busy_edit() -> TransitEdit {
    edit(json!([
        {"op": "set_headway", "select": {"route_ids": ["1"], "directions": [0]},
         "windows": [{"start": "07:00", "end": "08:00", "headway_min": 12}]},
        {"op": "extend_line", "select": {"route_ids": ["1"]}, "at_stop_id": "D",
         "stops": [{"name": "West", "lon": 6.04, "lat": 53.01}]},
        {"op": "add_line", "line_id": "N", "short_name": "N", "mode": "tram",
         "stops": [{"stop_id": "F"}, {"lon": 6.04, "lat": 53.0101, "name": "Platform"}],
         "services": [{"departures": ["07:20", "07:50", "08:40", "00:00"]}]}
    ]))
}

/// Writes the archive to a file, reads it as a feed, and removes it.
fn exported(edited: &EditedFeeds, name: &str) -> Arc<PreparedTransitRouter> {
    let path = std::env::temp_dir().join(format!("netweevil-{}-{name}.zip", std::process::id()));
    let file = std::fs::File::create(&path).unwrap();
    edited
        .write_gtfs("feed", ExportContent::Full, &[], file)
        .unwrap();
    let bundle = import_gtfs(&path, options("feed")).unwrap();
    std::fs::remove_file(&path).unwrap();
    prepared(bundle)
}

fn timetables(bundle: &TransitBundle) -> Vec<Vec<String>> {
    let routes = bundle.routes.iter().map(|route| &route.route_id);
    let mut rows = routes
        .flat_map(|route| (0..7).map(move |day| timetable(bundle, route, day)))
        .collect::<Vec<_>>();
    rows.sort();
    rows
}

#[test]
fn a_route_through_an_edit_is_the_route_on_the_built_feed() {
    let edit = busy_edit();
    let router = feed();
    let mut edited = apply_one_on(&edit, &router);
    let overlay = edited.overlays().unwrap().remove(0).overlay.unwrap();
    let built = prepared(overlay.merged_bundle("feed"));
    let imported = exported(&edited, "built");

    let networks = TransitNetworks::new();
    let options = NetworkOptions::new(0);
    let view = |router: &Arc<PreparedTransitRouter>, edits| {
        let feed = NetworkFeed {
            router: Arc::clone(router),
            edits,
            live: LiveFeed::Missing(String::new()),
        };
        networks.view(vec![feed], &options).unwrap()
    };
    let views = [
        view(&router, Some(overlay.clone())),
        view(&built, None),
        view(&imported, None),
    ];
    let mut with_transfer = 0;
    for (time, arrive_by) in [
        ("07:01", false),
        ("07:10", false),
        ("07:34", false),
        ("08:00", true),
    ] {
        let mut request = serde_json::from_value::<TransitRouteRequest>(json!({
            "route_id": "r",
            "origin": {"id": "o", "lon": 6.0, "lat": 53.0},
            "destination": {"id": "d", "lon": 6.05, "lat": 53.0},
            "time": {"datetime": format!("2026-05-11T{time}:00"), "arrive_by": arrive_by},
            "modes": {"max_access_distance_m": 200.0, "max_egress_distance_m": 200.0,
                      "max_direct_walk_distance_m": 0.0, "max_transfer_distance_m": 300.0}
        }))
        .unwrap();
        request.returns.include_geometry = false;
        let results = views.iter().map(|view| {
            let result = view.execute_route(&request, None).unwrap();
            let legs = result.legs.iter().map(|leg| {
                (
                    leg.from_name.clone(),
                    leg.to_name.clone(),
                    leg.departure_s,
                    leg.arrival_s,
                    leg.trip_id.clone(),
                )
            });
            let rides = result
                .legs
                .iter()
                .filter(|leg| leg.leg_type == TransitLegType::Transit);
            with_transfer += usize::from(rides.count() > 1);
            legs.collect::<Vec<_>>()
        });
        let results = results.collect::<Vec<_>>();
        assert!(
            !results[0].is_empty(),
            "{:?}",
            views[0].execute_route(&request, None).unwrap()
        );
        assert_eq!(results[0], results[1], "{time}");
        assert_eq!(results[0], results[2], "{time}");
    }
    assert!(with_transfer >= 6);
    assert_eq!(timetables(built.bundle()), timetables(imported.bundle()));
}

fn apply_one_on(edit: &TransitEdit, router: &Arc<PreparedTransitRouter>) -> EditedFeeds {
    let layer = EditLayer {
        edit,
        variant: None,
    };
    apply(&[layer], std::slice::from_ref(router), None).unwrap()
}

#[test]
fn an_archive_with_changes_has_the_edit_and_the_removed_trips() {
    let edit = busy_edit();
    let edited = apply_one(&edit);
    let mut out = Cursor::new(Vec::new());
    let summary = edited
        .write_gtfs("feed", ExportContent::Changes, &[&edit], &mut out)
        .unwrap();
    assert_eq!(summary.route_count, 2);
    let mut zip = zip::ZipArchive::new(out).unwrap();
    let mut text = |name: &str| {
        let mut text = String::new();
        zip.by_name(name)
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        text
    };
    assert_eq!(TransitEdit::parse(&text(EDIT_FILE)).unwrap(), edit);
    // a2 at 7:30 goes on five days, and its place is taken by 7:24 and 7:36.
    assert_eq!(text(REMOVED_TRIPS_FILE).matches("a2,07:30:00").count(), 5);
    assert!(!text("stops.txt").contains("E,Stop E"));
}

#[test]
fn a_second_feed_becomes_an_edit() {
    let base = feed();
    let mut changes = busy_edit();
    changes.changes.extend(
        edit(json!([
            {"op": "remove_routes", "select": {"route_ids": ["2"]}},
            {"op": "move_stop", "stop_id": "C", "lon": 6.0205, "lat": 53.001, "new_stop_id": "C9"}
        ]))
        .changes,
    );
    let second = exported(&apply_one_on(&changes, &base), "second");
    let (edit, summary) = edit_from_feeds(&base, &second, &CompareOptions::default()).unwrap();
    assert_eq!((summary.added_routes, summary.removed_routes), (1, 1));
    assert!(
        summary.same_runs == 0,
        "every trip of route 1 is longer: {summary:?}"
    );
    let mut edited = apply_one_on(&edit, &base);
    assert!(edited.report().is_clean(), "{:?}", edited.report());
    let (ours, theirs) = (built(&mut edited), second.bundle());
    for route in ["1", "2", "N"] {
        for day in 0..7 {
            let expected = timetable(theirs, route, day);
            assert_eq!(
                timetable(&ours, route, day),
                expected,
                "{route} on day {day}"
            );
        }
    }
    let (same, summary) = edit_from_feeds(&base, &feed(), &CompareOptions::default()).unwrap();
    assert!(same.changes.is_empty());
    assert_eq!(summary.same_runs, 8 * 5 + 1);
}

#[test]
fn a_scenario_gives_the_trips_that_it_gave_as_a_feed() {
    let scenario = serde_json::from_value::<GtfsScenario>(json!({
        "scenario_id": "plan", "label": "Plan", "base_feed_id": "feed",
        "stops": [{"stop_id": "NEW", "name": "New stop", "lon": 6.025, "lat": 53.012}],
        "removed_route_ids": ["2"],
        "lines": [
            {"line_id": "L1", "short_name": "L1", "mode": "bus", "average_speed_kph": 27.5,
             "default_dwell_s": 20, "bidirectional": true, "headsign": "To E",
             "stops": [
                {"stop_id": "A"},
                {"stop_id": "NEW", "path": [[6.0, 53.0], [6.01, 53.01], [6.025, 53.012]]},
                {"stop_id": "C", "travel_s": 77, "dwell_s": 5},
                {"stop_id": "E", "path": [[6.0, 53.0], [6.04, 53.0]]}],
             "services": [
                {"days": [true, true, true, true, true, false, false],
                 "windows": [{"start": "06:00", "end": "23:30", "headway_min": 45}], "departures": ["24:15"]},
                {"days": [false, false, false, false, false, false, true], "departures": ["9:05"]}]},
            {"line_id": "L2", "short_name": "L2", "mode": "ferry", "average_speed_kph": 12.0,
             "bidirectional": false, "stops": [{"stop_id": "B"}, {"stop_id": "NEW"}],
             "services": [{"days": [true, true, true, true, true, true, true], "departures": ["8:00", "8:00"]}]}
        ]
    }))
    .unwrap();
    let router = feed();
    let build = ScenarioBuildOptions {
        feed_id: "feed".into(),
        source_label: String::new(),
        service_start_date: String::new(),
        service_days: 1,
    };
    let old = build_scenario_bundle(&scenario, Some(router.bundle()), &build).unwrap();
    let edit = TransitEdit::from_scenario(&scenario, Some(&router)).unwrap();
    let mut edited = apply_one_on(&edit, &router);
    assert!(edited.report().is_clean(), "{:?}", edited.report());
    let new = built(&mut edited);
    let rows = |bundle: &TransitBundle| {
        let mut rows = bundle
            .connections
            .iter()
            .map(|row| {
                let trip = &bundle.trips[row.trip_index as usize];
                format!(
                    "{} {} {} {} {} {} {}",
                    row.departure_s,
                    row.arrival_s,
                    bundle.routes[row.route_index as usize].route_id,
                    trip.trip_id,
                    trip.headsign,
                    bundle.stops[row.from_stop_index as usize].stop_id,
                    bundle.stops[row.to_stop_index as usize].stop_id,
                )
            })
            .collect::<Vec<_>>();
        rows.sort();
        rows
    };
    assert_eq!(rows(&new), rows(&old));
    let shape = |bundle: &TransitBundle| {
        let trip = bundle
            .trips
            .iter()
            .find(|trip| trip.trip_id == "L1_s1_d0_0001")
            .unwrap();
        bundle.shapes[trip.shape_index.unwrap() as usize]
            .points
            .iter()
            .count()
    };
    assert_eq!(shape(&new), shape(&old));
}
