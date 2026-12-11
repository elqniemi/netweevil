use super::*;

#[test]
fn stops_are_added_removed_moved_and_closed() {
    let select = json!({"route_ids": ["1"]});
    let insert = json!([{
        "op": "insert_stops", "select": select, "after_stop_id": "B", "before_stop_id": "A",
        "stops": [{"stop_id": "X", "name": "Stop X", "lon": 6.005, "lat": 53.0, "travel_s": 70, "dwell_s": 20}],
        "running": {"average_speed_kph": 24.08}
    }]);
    // Written from B to A: the 70 s are from B to X. The bus to D leaves A at
    // 7:00 and is half a minute of driving and the stop later at B.
    let rows = after(insert, "1", MONDAY);
    assert_eq!(
        rows[0],
        "A07:00 X07:00:50-07:01:10 B07:02:20-07:02:50 C07:04:50-07:05:20 D07:07:20"
    );
    assert_eq!(
        rows[1],
        "D07:10 C07:12-07:12:30 B207:14:30-07:15 X07:16:10-07:16:30 A07:17:20"
    );

    let skip = json!([{"op": "skip_stops", "select": select, "stop_ids": ["B"], "saves_s": 15}]);
    let rows = after(skip, "1", MONDAY);
    assert_eq!(rows[0], "A07:00 C07:03:45-07:04:15 D07:06:15");
    assert_eq!(rows[1], "D07:10 C07:12-07:12:30 A07:16:15");

    let close = json!([{"op": "close_stops", "stop_ids": ["D"]}]);
    let rows = after(close.clone(), "1", MONDAY);
    assert_eq!(rows[0], "A07:00 B07:02-07:02:30 C07:04:30");
    assert_eq!(
        starts(&after(close, "2", MONDAY)),
        ["E07:12:30", "E08:14:30"]
    );

    let moved = json!([{"op": "move_stop", "stop_id": "C", "lon": 6.02, "lat": 53.001}]);
    assert_eq!(
        after(moved, "1", MONDAY)[0],
        "A07:00 B07:02-07:02:30 C@e07:04:30-07:05 D07:07"
    );
    let replace =
        json!([{"op": "replace_stop", "select": select, "stop_id": "B2", "with_stop_id": "B"}]);
    assert!(after(replace, "1", MONDAY)[1].contains(" B07:14:30"));
}

#[test]
fn a_line_is_extended_cut_rerouted_split_and_joined() {
    let select = json!({"route_ids": ["1"]});
    let extend = json!([{
        "op": "extend_line", "select": select, "at_stop_id": "D",
        "stops": [{"stop_id": "E", "travel_s": 100, "dwell_s": 10}, {"stop_id": "F", "travel_s": 50}],
        "running": {"default_dwell_s": 20}
    }]);
    let rows = after(extend, "1", MONDAY);
    assert_eq!(
        rows[0],
        "A07:00 B07:02-07:02:30 C07:04:30-07:05 D07:07-07:07:20 E07:09-07:09:10 F07:10"
    );
    assert_eq!(
        rows[1],
        "F07:07 E07:07:50-07:08 D07:09:40-07:10 C07:12-07:12:30 B207:14:30-07:15 A07:17"
    );

    let cut = json!([{"op": "cut_line", "select": select, "from_stop_id": "B", "to_stop_id": "D"}]);
    let rows = after(cut, "1", MONDAY);
    assert_eq!(rows[0], "B07:02:30 C07:04:30-07:05 D07:07");
    assert_eq!(rows[1], "D07:10 C07:12-07:12:30 B207:14:30");

    let reroute = json!([{
        "op": "reroute", "select": select, "from_stop_id": "B", "to_stop_id": "D",
        "stops": [{"stop_id": "E", "travel_s": 60, "dwell_s": 0}], "last_travel_s": 30
    }]);
    let rows = after(reroute, "1", MONDAY);
    assert_eq!(rows[0], "A07:00 B07:02-07:02:30 E07:03:30 D07:04");
    assert_eq!(rows[1], "D07:10 E07:10:30 B207:11:30-07:12 A07:14");

    let split = json!([{
        "op": "split_line", "select": select, "at_stop_id": "C", "toward_stop_id": "D",
        "line_id": "1b", "short_name": "1b"
    }]);
    assert_eq!(
        after(split.clone(), "1", MONDAY)[0],
        "A07:00 B07:02-07:02:30 C07:04:30"
    );
    assert_eq!(
        after(split.clone(), "1", MONDAY)[1],
        "C07:12:30 B207:14:30-07:15 A07:17"
    );
    assert_eq!(
        starts(&after(split, "1b", MONDAY))[..2],
        ["C07:05", "D07:10"]
    );

    let join = json!([{
        "op": "join_lines", "select": select, "with": {"route_ids": ["2"]}, "max_wait_s": 300
    }]);
    // a1 comes to D at 7:07 and the tram leaves at 7:10. No bus comes shortly
    // before 8:12 but a3 at 8:07: both trams are joined.
    let rows = after(join.clone(), "1", MONDAY);
    assert_eq!(
        rows[0],
        "A07:00 B07:02-07:02:30 C07:04:30-07:05 D07:07-07:10 E07:12-07:12:30 F07:14:30"
    );
    assert!(after(join, "2", MONDAY).is_empty());
}

#[test]
fn new_lines_from_stops_geojson_and_a_copy() {
    let line = json!([{
        "op": "add_line", "line_id": "N", "short_name": "N", "mode": "tram",
        "stops": [{"stop_id": "A"}, {"lon": 6.02, "lat": 53.01, "name": "North", "travel_s": 90},
                  {"stop_id": "C", "travel_s": 60}],
        "running": {"default_dwell_s": 15},
        "services": [{"days": "weekdays", "windows": [{"start": "06:00", "end": "06:30", "headway_min": 30}]},
                     {"dates": ["2026-05-17"], "departures": ["25:00"]}]
    }]);
    let rows = after(line.clone(), "N", MONDAY);
    assert_eq!(
        rows,
        [
            "A06:00 N_206:01:30-06:01:45 C06:02:45",
            "C06:00 N_206:01-06:01:15 A06:02:45",
            "A06:30 N_206:31:30-06:31:45 C06:32:45",
            "C06:30 N_206:31-06:31:15 A06:32:45",
        ]
    );
    // 25:00 on Sunday is after the last day.
    let edit = edit(line);
    let mut edited = apply_one(&edit);
    let bundle = built(&mut edited);
    let last = bundle.connections.last().unwrap();
    assert_eq!(last.departure_s, 7 * 86_400 + 3600 + 105);
    assert_eq!(bundle.trips.last().unwrap().headsign, "Stop A");

    let point = |lon: f64, properties: Value| {
        json!({"type": "Feature", "geometry": {"type": "Point", "coordinates": [lon, 53.0]},
               "properties": properties})
    };
    let drawn = json!([{
        "op": "add_line", "line_id": "G", "short_name": "G", "bidirectional": false,
        "geojson": {"type": "FeatureCollection", "features": [
            {"type": "Feature", "properties": {}, "geometry": {"type": "LineString",
             "coordinates": [[6.0, 53.0], [6.01, 53.02], [6.02, 53.0]]}},
            point(6.0001, json!({"name": "Near A"})), point(6.02, json!({"stop_id": "C"}))
        ]},
        "use_stops_within_m": 50, "running": {"average_speed_kph": 36, "default_dwell_s": 0},
        "services": [{"days": "daily", "departures": ["12:00"]}]
    }]);
    // 4646 m along the drawn way at 10 m/s.
    assert_eq!(after(drawn, "G", MONDAY), ["A12:00 C12:07:44"]);

    let copy = json!([{
        "op": "copy_line", "select": {"route_ids": ["1"], "directions": [0], "to_time": "07:30"},
        "line_id": "1X", "short_name": "1X", "skip_stop_ids": ["B", "C"]
    }]);
    assert_eq!(after(copy.clone(), "1X", MONDAY), ["A07:00 D07:06"]);
    assert_eq!(after(copy, "1", MONDAY).len(), 6);
}

#[test]
fn new_lines_have_fares() {
    let line = |fare: Value| {
        let mut line = json!({
            "op": "add_line", "line_id": "N", "short_name": "N",
            "stops": [{"stop_id": "A"}, {"lon": 6.0101, "lat": 53.0, "name": "X"}],
            "services": [{"departures": ["12:00"]}]
        });
        line["fare"] = fare;
        built(&mut apply_one(&edit(json!([line])))).fares.unwrap()
    };
    let like = line(Value::Null);
    let v1 = like.v1.as_ref().unwrap();
    assert_eq!(like.route_agency[2], like.route_agency[0]);
    assert_eq!(like.stop_zone.last(), Some(&like.stop_zone[1]));
    assert_eq!(v1.fares.len(), 1);
    let own = line(json!({"price": 3.5, "currency": "EUR"}));
    let v1 = own.v1.as_ref().unwrap();
    assert_eq!(
        (v1.fares[1].amount, v1.rules.last().unwrap().route),
        (3500, Some(2))
    );
}
