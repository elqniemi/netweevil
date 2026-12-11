//! Scenarios with timetable changes. The proof is the request with the same
//! `edits`, on the dataset with the street change built in.

use netweevil_transit::{TransitImportOptions, import_gtfs};

use super::*;

const ROUTE: &str = "/v1/transit-route";

/// The grid with a pedestrian profile and the feed `line`: stop A at node 2
/// and stop B at node 5 of the first row, trips at 08:05 and 08:20.
fn transit_api(edges: &[DirectedEdge]) -> ApiState {
    let runtime = Arc::new(fresh_runtime_with(
        edges,
        Vec::new(),
        "pedestrian_research_v1.yml",
    ));
    let state = ApiState::for_test(Arc::clone(&runtime));
    let paths = &state.workspace.paths;
    let dir = paths.state_dir.join("gtfs-line");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in [
        (
            "agency.txt",
            "agency_id,agency_name,agency_url,agency_timezone\na,A,https://a.test,Europe/Amsterdam\n",
        ),
        (
            "stops.txt",
            "stop_id,stop_name,stop_lat,stop_lon\nA,A,53.2,6.502\nB,B,53.2,6.505\n",
        ),
        (
            "routes.txt",
            "route_id,agency_id,route_short_name,route_long_name,route_type\nr,a,1,Line,3\n",
        ),
        ("trips.txt", "route_id,service_id,trip_id\nr,s,t1\nr,s,t2\n"),
        (
            "calendar.txt",
            "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\ns,1,1,1,1,1,1,1,20261201,20261231\n",
        ),
        (
            "stop_times.txt",
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence\nt1,08:05:00,08:05:00,A,1\nt1,08:10:00,08:10:00,B,2\nt2,08:20:00,08:20:00,A,1\nt2,08:25:00,08:25:00,B,2\n",
        ),
    ] {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let options = TransitImportOptions {
        name: "line".into(),
        source_label: "line".into(),
        service_start_date: "2026-12-14".into(),
        service_days: 1,
        realtime_details: false,
    };
    let bundle = import_gtfs(&dir, options).unwrap();
    crate::workspace::write_transit_feed(paths, bundle, "line", &dir.display().to_string())
        .unwrap();
    let feed = crate::state::load_transit_feed(paths, "test", &runtime.profiles, "line", None);
    runtime.insert_transit_feed(feed.unwrap());
    state.workspace.transit_feeds_changed();
    state
}

/// From node 0 to stop B, with walks on the streets.
fn journey() -> Value {
    json!({"feed_id": "line", "request": {
        "route_id": "j",
        "origin": {"id": "o", "lon": 6.5, "lat": 53.2},
        "destination": {"id": "d", "lon": 6.505, "lat": 53.2},
        "time": {"datetime": "2026-12-14T08:00:00"},
        "modes": {
            "street_access": "network",
            "max_access_distance_m": 600.0,
            "max_egress_distance_m": 100.0
        }
    }})
}

/// Trips two minutes earlier.
fn earlier() -> Value {
    json!({
        "base": {"feed_ids": ["line"]},
        "changes": [{"id": "early", "op": "shift_trips", "select": {"route_ids": ["r"]}, "by_s": -120}]
    })
}

/// Both directions of the street between nodes 1 and 2.
fn closed(edge: &DirectedEdge) -> bool {
    edge.source_way_id == 100 && edge.from.0.min(edge.to.0) == 1
}

fn without_scenario(found: &Answer) -> Value {
    let mut found = found.json();
    let info = found.as_object_mut().unwrap().remove("scenario");
    assert!(info.is_some(), "{found}");
    found
}

fn cleanup(state: &ApiState) {
    std::fs::remove_dir_all(&state.workspace.paths.root).ok();
}

#[tokio::test]
async fn an_empty_plan_gives_the_bytes_of_the_transit_baseline() {
    let state = transit_api(&grid());
    let request = journey();
    let plain = call(&state, "POST", ROUTE, &request).await;
    let text = String::from_utf8(plain.body.clone()).unwrap();
    assert_eq!(plain.status, StatusCode::OK, "{text}");
    assert_eq!(plain.json()["result"]["outcome"], "scheduled", "{text}");

    let plan = json!({"id": "p", "scenarios": [{"id": "empty"}]});
    let planned = call(&state, "POST", ROUTE, &with(&request, "plan", plan)).await;
    let planned = String::from_utf8(planned.body).unwrap();
    assert_eq!(planned.matches(&text).count(), 2, "{planned}");

    let one = call(
        &state,
        "POST",
        ROUTE,
        &with(&request, "scenario", json!({"id": "e"})),
    )
    .await;
    let one = String::from_utf8(one.body).unwrap();
    assert!(one.ends_with(&text[1..]), "{one}");
    cleanup(&state);
}

#[tokio::test]
async fn a_timetable_change_equals_the_request_with_the_edit() {
    let state = transit_api(&grid());
    let edited = with(&journey(), "edits", json!([{"edit": earlier()}]));
    let expected = call(&state, "POST", ROUTE, &edited).await;
    assert_eq!(expected.status, StatusCode::OK);
    let change = json!({"kind": "transit", "edits": [{"edit": earlier()}]});
    let scenario = json!({"id": "early", "changes": [change]});
    let found = call(
        &state,
        "POST",
        ROUTE,
        &with(&journey(), "scenario", scenario.clone()),
    )
    .await;
    assert_eq!(found.status, StatusCode::OK);
    assert_eq!(without_scenario(&found), expected.json());
    let plain = call(&state, "POST", ROUTE, &journey()).await;
    assert_ne!(
        plain.json(),
        expected.json(),
        "the edit changes the journey"
    );

    // A plan compares them, with the vehicles that the edit needs.
    let plan = json!({"id": "p", "scenarios": [scenario]});
    let planned = call(&state, "POST", ROUTE, &with(&journey(), "plan", plan)).await;
    let planned = planned.json();
    assert_eq!(planned["scenarios"][0]["response"], expected.json());
    let names = planned["indicators"]
        .as_array()
        .unwrap()
        .iter()
        .map(|indicator| indicator["name"].as_str().unwrap())
        .collect::<Vec<_>>();
    for name in ["mean_travel_time_s", "vehicles_needed", "service_km"] {
        assert!(names.contains(&name), "{name}: {names:?}");
    }
    cleanup(&state);
}

#[tokio::test]
async fn an_edit_and_a_closed_street_equal_a_rebuilt_dataset_with_the_edit() {
    let ids = grid()
        .iter()
        .filter(|edge| closed(edge))
        .map(|edge| edge.edge_id.0)
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 2);
    let mut edges = grid();
    for edge in edges.iter_mut().filter(|edge| closed(edge)) {
        edge.access_mask = AccessMask::new(0);
    }
    let base = transit_api(&grid());
    let rebuilt = transit_api(&edges);
    let edited = with(&journey(), "edits", json!([{"edit": earlier()}]));
    let expected = call(&rebuilt, "POST", ROUTE, &edited).await;
    assert_eq!(expected.status, StatusCode::OK);
    let scenario = json!({"id": "both", "changes": [
        {"kind": "transit", "edits": [{"edit": earlier()}]},
        {"kind": "close", "where": {"edges": ids}}
    ]});
    let found = call(
        &base,
        "POST",
        ROUTE,
        &with(&journey(), "scenario", scenario),
    )
    .await;
    assert_eq!(found.status, StatusCode::OK);
    assert_eq!(without_scenario(&found), expected.json());
    let only_edit = call(&base, "POST", ROUTE, &edited).await;
    assert_ne!(
        only_edit.json(),
        expected.json(),
        "the closure is on the walk"
    );
    cleanup(&base);
    cleanup(&rebuilt);
}
