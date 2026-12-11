use super::*;

#[test]
fn headway_hours_and_days() {
    let ten = json!([{
        "op": "set_headway",
        "select": {"modes": ["bus"], "area": {"bbox": [5.9, 52.9, 6.1, 53.1]}, "directions": [0]},
        "windows": [{"start": "07:00", "end": "08:00", "headway_min": 20}]
    }]);
    // Departures between 7 and 8 are new, 9:00 stays, and the other direction
    // too.
    let rows = after(ten.clone(), "1", MONDAY);
    assert_eq!(
        starts(&rows),
        [
            "A07:00", "D07:10", "A07:20", "A07:40", "A08:00", "D08:10", "A09:00"
        ]
    );
    assert_eq!(rows[2], "A07:20 B07:22-07:22:30 C07:24:30-07:25 D07:27");
    // Sunday has one trip: its stops and times fill the window.
    assert_eq!(
        starts(&after(ten, "1", SUNDAY)),
        ["A07:00", "A07:20", "A07:40", "A08:00", "A10:00"]
    );

    let hours = json!([{
        "op": "set_service_hours",
        "select": {"route_ids": ["1"], "directions": [0]},
        "start": "07:15", "end": "10:00"
    }]);
    // The gaps at both ends of the day go on: 30 minutes and an hour.
    let rows = after(hours, "1", MONDAY);
    assert_eq!(
        starts(&rows),
        ["D07:10", "A07:30", "A08:00", "D08:10", "A09:00", "A10:00"]
    );

    let copy = json!([{
        "op": "copy_service_day", "from_day": "mon", "to_days": ["sun"],
        "select": {"route_ids": ["1"]}
    }]);
    let rows = after(copy, "1", SUNDAY);
    assert_eq!(
        starts(&rows),
        ["A07:00", "D07:10", "A07:30", "A08:00", "D08:10", "A09:00"]
    );
}

#[test]
fn single_trips_routes_and_agencies() {
    let trips = json!([
        {"op": "remove_trips", "select": {"trip_ids": ["a2"], "dates": ["2026-05-11"]}},
        {"op": "add_trips", "select": {"route_ids": ["1"], "directions": [1], "days": ["mon"]},
         "departures": ["23:50", "24:10"]},
        {"op": "shift_trips", "select": {"trip_ids": ["a1"]}, "by_s": -60}
    ]);
    assert_eq!(
        starts(&after(trips.clone(), "1", MONDAY)),
        ["A06:59", "D07:10", "A08:00", "D08:10", "A09:00", "D23:50"]
    );
    assert_eq!(
        starts(&after(trips, "1", MONDAY + 1)),
        [
            "D00:10", "A06:59", "D07:10", "A07:30", "A08:00", "D08:10", "A09:00"
        ]
    );
    let agency = json!([{"op": "remove_routes", "select": {"agency_ids": ["AG"]}}]);
    assert!(after(agency.clone(), "1", MONDAY).is_empty());
    assert_eq!(after(agency, "2", MONDAY).len(), 2);

    let edit = edit(json!([{
        "op": "set_route", "select": {"route_names": ["2"]}, "mode": "subway", "long_name": "Metro"
    }]));
    let bundle = built(&mut apply_one(&edit));
    assert_eq!(
        bundle.routes[1].mode,
        netweevil_transit::TransitMode::Subway
    );
    assert_eq!(
        (&*bundle.routes[1].short_name, &*bundle.routes[1].long_name),
        ("2", "Metro")
    );
}

#[test]
fn running_times_and_dwell_times() {
    let first = |changes: Value| after(changes, "1", MONDAY).swap_remove(0);
    let select = json!({"trip_ids": ["a1"]});
    let half = json!([{"op": "set_running_times", "select": select, "factor": 0.5}]);
    assert_eq!(first(half), "A07:00 B07:01-07:01:30 C07:02:30-07:03 D07:04");
    let part = json!([{
        "op": "set_running_times", "select": select, "add_s": 60, "keep": "arrival",
        "from_stop_id": "C", "to_stop_id": "B"
    }]);
    assert_eq!(first(part), "A06:59 B07:01-07:01:30 C07:04:30-07:05 D07:07");
    let speed = json!([{
        "op": "set_running_times", "select": select, "average_speed_kph": 24.08
    }]);
    // 669.2 m at 6.69 m/s.
    assert_eq!(
        first(speed),
        "A07:00 B07:01:40-07:02:10 C07:03:50-07:04:20 D07:06"
    );
    let dwell =
        json!([{"op": "set_dwell_times", "select": select, "dwell_s": 0, "stop_ids": ["C"]}]);
    assert_eq!(first(dwell), "A07:00 B07:02-07:02:30 C07:04:30 D07:06:30");
}

#[test]
fn a_selection_that_matches_nothing_is_reported() {
    let edit = edit(json!([
        {"id": "x", "op": "remove_routes", "select": {"route_ids": ["99"]}},
        {"id": "y", "op": "skip_stops", "select": {"route_ids": ["2"]}, "stop_ids": ["A"]},
        {"id": "z", "op": "close_stops", "stop_ids": ["nowhere"]}
    ]));
    let edited = apply_one(&edit);
    let report = edited.report();
    let found = report
        .issues
        .iter()
        .map(|issue| (issue.change.as_deref().unwrap(), &*issue.code));
    assert_eq!(
        found.collect::<Vec<_>>(),
        [
            ("x", "unknown_route"),
            ("x", "nothing_selected"),
            ("y", "no_effect"),
            ("z", "unknown_stop"),
            ("z", "nothing_selected"),
            ("z", "no_effect"),
        ]
    );
    assert!(!report.is_clean());
}
