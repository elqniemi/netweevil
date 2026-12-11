//! `traffic`, `demand`, `places` and `indoor` changes. The proof is the same
//! request with the change made by hand.

use netweevil_h3::CellLayer;
use netweevil_query::TrafficService;

use super::*;
use crate::traffic::TrafficRuntime;

fn scenario(changes: Value) -> Value {
    json!({"id": "s", "changes": changes})
}

async fn result(state: &ApiState, path: &str, request: &Value) -> Value {
    let answer = call(state, "POST", path, request).await;
    let mut body = answer.json();
    assert_eq!(answer.status, StatusCode::OK, "{path}: {body}");
    body.as_object_mut().unwrap().remove("scenario");
    body
}

fn with_traffic() -> ApiState {
    let state = api(&grid(), Vec::new());
    let runtime = state.runtime().unwrap();
    let profiles = runtime.profiles.iter();
    let service = TrafficService::new(
        Arc::clone(&runtime.topology),
        None,
        profiles.map(|(id, profile)| (id.clone(), Arc::clone(&profile.engine))),
        2,
    )
    .unwrap();
    let mut runtime = fresh_runtime(&grid(), Vec::new());
    runtime.traffic = Some(Arc::new(TrafficRuntime::new(service)));
    ApiState::for_test(Arc::new(runtime))
}

#[tokio::test]
async fn traffic_changes_reach_both_ways_to_route_with_traffic() {
    let state = with_traffic();
    let (path, request) = requests().swap_remove(0);
    let at = |time: &str| {
        let mut request = request.clone();
        request["request"]["departure_time"] = time.into();
        request
    };
    let time = |body: &Value| {
        body["result"]["summary"]["total_travel_time_s"]
            .as_f64()
            .unwrap()
    };
    let (rush, noon) = (
        at("2026-12-14T08:00:00+01:00"),
        at("2026-12-14T12:00:00+01:00"),
    );
    let plain = result(&state, path, &rush).await;

    // A closure with hours is the same as `close` with them.
    let hours = json!({"days": ["weekdays"], "hours": ["07:00-09:00"]});
    let street = json!({"features": [102]});
    let incident =
        scenario(json!([{"kind": "traffic", "where": street, "closed": true, "when": hours}]));
    let closure = scenario(json!([{"kind": "close", "where": street, "when": hours}]));
    for (request, differs) in [(&rush, true), (&noon, false)] {
        let found = result(&state, path, &with(request, "scenario", incident.clone())).await;
        let expected = result(&state, path, &with(request, "scenario", closure.clone())).await;
        assert_eq!(time(&found), time(&expected));
        assert_eq!(time(&found) > time(&plain), differs, "{found}");
    }

    // Half the speed everywhere is twice the time, with and without a
    // departure, and only in its hours.
    let slow = scenario(json!([{"kind": "traffic", "factor": 0.5}]));
    let free = result(&state, path, &request).await;
    for (asked, before) in [(&request, &free), (&rush, &plain)] {
        let found = result(&state, path, &with(asked, "scenario", slow.clone())).await;
        let ratio = time(&found) / time(before);
        assert!((ratio - 2.0).abs() < 0.02, "{ratio}");
    }
    let rush_hour = scenario(json!([{"kind": "traffic", "factor": [
        {"hours": ["07:00-09:00"], "value": 0.5}
    ]}]));
    let found = result(&state, path, &with(&rush, "scenario", rush_hour.clone())).await;
    assert!((time(&found) / time(&plain) - 2.0).abs() < 0.02);
    let found = result(&state, path, &with(&noon, "scenario", rush_hour)).await;
    assert_eq!(time(&found), time(&plain));

    // The live updates of the server count unless the scenario ignores them.
    let departure = (time::OffsetDateTime::now_utc() + time::Duration::minutes(5))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let now = at(&departure);
    let before = result(&state, path, &now).await;
    let live = json!({"updates": [{"feature_id": 102, "closed": true}]});
    let sent = call(&state, "POST", "/v1/traffic/live?wait=true", &live).await;
    assert_eq!(sent.status, StatusCode::OK, "{}", sent.json());
    let with_live = result(&state, path, &now).await;
    assert!(time(&with_live) > time(&before));
    let empty = scenario(json!([{"kind": "traffic", "live": "keep"}]));
    let ignored = scenario(json!([{"kind": "traffic", "live": "ignore"}]));
    let kept = result(&state, path, &with(&now, "scenario", empty)).await;
    assert_eq!(time(&kept), time(&with_live));
    let ignored = result(&state, path, &with(&now, "scenario", ignored)).await;
    assert_eq!(time(&ignored), time(&before));
}

/// A live speed on a street that the scenario slows down or speeds up.
#[tokio::test]
async fn a_lower_limit_holds_for_measured_speeds_and_a_higher_one_does_not() {
    let state = with_traffic();
    let (path, mut request) = requests().swap_remove(0);
    let departure = (time::OffsetDateTime::now_utc() + time::Duration::minutes(5))
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let limit = |speed: f64| {
        scenario(
            json!([{"kind": "set_edges", "where": {"features": (100..110).chain(200..210).collect::<Vec<_>>()},
                        "set": {"max_speed_kph": speed}}]),
        )
    };
    let time = |body: &Value| {
        body["result"]["summary"]["total_travel_time_s"]
            .as_f64()
            .unwrap()
    };
    let without_traffic = result(&state, path, &with(&request, "scenario", limit(10.0))).await;
    request["request"]["departure_time"] = departure.into();
    let updates = (100..110)
        .chain(200..210)
        .filter(|id| *id < 105 || *id >= 200 && *id < 206);
    let updates = updates
        .map(|id| json!({"feature_id": id, "speed_kph": 30.0}))
        .collect::<Vec<_>>();
    let sent = call(
        &state,
        "POST",
        "/v1/traffic/live?wait=true",
        &json!({"updates": updates}),
    )
    .await;
    assert_eq!(sent.status, StatusCode::OK, "{}", sent.json());
    let measured = result(&state, path, &request).await;
    let lower = result(&state, path, &with(&request, "scenario", limit(10.0))).await;
    assert!((time(&lower) / time(&without_traffic) - 1.0).abs() < 0.02);
    let higher = result(&state, path, &with(&request, "scenario", limit(80.0))).await;
    assert_eq!(time(&higher), time(&measured));
}

#[tokio::test]
async fn changes_with_limits_conflict_where_their_times_meet() {
    let state = api(&grid(), Vec::new());
    let (path, mut request) = requests().swap_remove(0);
    request["request"]["departure_time"] = "2026-12-14T08:00:00+01:00".into();
    let limit = |hours: &str, speed: u32| {
        json!({"kind": "set_edges", "where": {"features": [102]},
               "set": {"max_speed_kph": speed}, "when": {"hours": [hours]}})
    };
    let apart = scenario(json!([limit("07:00-09:00", 20), limit("09:00-11:00", 30)]));
    let answer = call(&state, "POST", path, &with(&request, "scenario", apart)).await;
    assert_eq!(answer.status, StatusCode::OK, "{}", answer.json());
    let meet = scenario(json!([limit("07:00-09:00", 20), limit("08:00-11:00", 30)]));
    let answer = call(&state, "POST", path, &with(&request, "scenario", meet)).await;
    assert_eq!(
        answer.json()["code"],
        "conflicting_changes",
        "{}",
        answer.json()
    );
}

#[tokio::test]
async fn demand_and_places_equal_a_changed_request() {
    let state = api(&grid(), Vec::new());
    let new = json!({"id": "new", "lon": 6.5031, "lat": 53.2021, "weight": 7});
    let all = requests();
    let request = |path: &str| {
        all.iter()
            .find(|(other, _)| *other == path)
            .unwrap()
            .1
            .clone()
    };

    let changes = scenario(json!([
        {"kind": "demand", "where": {"ids": ["o0"]}, "factor": 3},
        {"kind": "demand", "remove": ["o1"]},
        {"kind": "places", "add": [new], "remove": ["d2"]},
        {"kind": "places", "set": [{"id": "d0", "lat": 53.2}]}
    ]));
    let edit = |origins: &mut Value, destinations: &mut Value| {
        origins["points"][0]["weight"] = json!(3.0);
        origins["points"].as_array_mut().unwrap().remove(1);
        let destinations = destinations["points"].as_array_mut().unwrap();
        destinations.remove(2);
        destinations.push(new.clone());
        destinations[0]["lat"] = json!(53.2);
    };
    let matrix = request("/v1/matrix");
    let mut expected = matrix.clone();
    let mut sides = expected["request"].take();
    let mut destinations = sides["destinations"].take();
    edit(&mut sides["origins"], &mut destinations);
    sides["destinations"] = destinations;
    expected["request"] = sides;
    let found = result(
        &state,
        "/v1/matrix",
        &with(&matrix, "scenario", changes.clone()),
    )
    .await;
    assert_eq!(found, result(&state, "/v1/matrix", &expected).await);

    let access = request("/v1/accessibility");
    let mut expected = access.clone();
    let mut inner = expected["request"].take();
    let mut destinations = inner["categories"][0]["destinations"].take();
    edit(&mut inner["origins"], &mut destinations);
    inner["categories"][0]["destinations"] = destinations;
    expected["request"] = inner;
    let found = result(
        &state,
        "/v1/accessibility",
        &with(&access, "scenario", changes.clone()),
    )
    .await;
    assert_eq!(found, result(&state, "/v1/accessibility", &expected).await);

    // Arrow takes the reference from the query; the scenario is stored.
    let saved = call(
        &state,
        "POST",
        "/v1/planner/scenarios",
        &json!({"document": changes}),
    )
    .await;
    assert_eq!(saved.status, StatusCode::CREATED, "{}", saved.json());
    let arrow = "/v1/arrow/accessibility";
    let found = call(&state, "POST", &format!("{arrow}?scenario=s"), &access).await;
    let expected = call(&state, "POST", arrow, &expected).await;
    assert_eq!(found.status, StatusCode::OK, "{}", found.json());
    assert!(found.headers.contains_key(SCENARIO_HEADER));
    assert_eq!(found.body, expected.body);

    // A change for data that the request does not have is named.
    let (path, route) = requests().swap_remove(0);
    let answer = call(&state, "POST", path, &with(&route, "scenario", changes)).await;
    assert_eq!(
        answer.json()["scenario"]["not_applicable"]
            .as_array()
            .unwrap()
            .len(),
        4
    );
}

fn siting() -> Value {
    json!({"request": {
        "demand": {"type": "csv", "csv": "id,lon,lat,weight\na,6.5,53.2,10\nb,6.505,53.204,4\n,6.502,53.202,1\n"},
        "candidates": {"type": "points", "points": [
            {"id": "west", "lon": 6.5, "lat": 53.201}, {"id": "east", "lon": 6.505, "lat": 53.203}
        ]},
        "modes": [{"type": "street", "name": "car"}],
        "problem": {"objective": {"type": "minimize_impedance"}, "facilities": 1},
        "snap_max_distance_m": 60
    }})
}

#[tokio::test]
async fn location_allocation_takes_changes_of_streets_demand_and_candidates() {
    let state = api(&grid(), Vec::new());
    let path = "/v1/location-allocation";
    let before = result(&state, path, &siting()).await;
    let chosen = |body: &Value| body["result"]["solution"]["facilities"][0]["id"].clone();
    assert_eq!(chosen(&before), "west");

    let demand = json!({"kind": "demand", "where": {"near": {"lon": 6.505, "lat": 53.204, "radius_m": 40}}, "factor": 10});
    let moved = result(
        &state,
        path,
        &with(&siting(), "scenario", scenario(json!([demand]))),
    )
    .await;
    assert_eq!(chosen(&moved), "east");
    let site = json!({"kind": "places", "layer": "candidates", "add": [{"id": "best", "lon": 6.5, "lat": 53.2}]});
    let added = result(
        &state,
        path,
        &with(&siting(), "scenario", scenario(json!([site]))),
    )
    .await;
    assert_eq!(chosen(&added), "best");
    // Both sides at once: the west end is cut off from the rest.
    let cut = json!({"kind": "close", "where": {"features": [100, 101, 102, 103, 104]}});
    let both = scenario(json!([cut, demand]));
    let cut_off = result(&state, path, &with(&siting(), "scenario", both)).await;
    assert_eq!(chosen(&cut_off), "east");
    let unserved = |body: &Value| {
        body["result"]["solution"]["summary"]["unserved_weight"]
            .as_f64()
            .unwrap()
    };
    assert_eq!(
        (unserved(&before), unserved(&cut_off)),
        (0.0, 11.0),
        "{cut_off}"
    );
}

#[tokio::test]
async fn stored_layers_change_for_the_scenario_only() {
    let state = api(&grid(), Vec::new());
    let directory = state.workspace.paths.cell_layers_dir.clone();
    let cell = |lon, lat| {
        netweevil_h3::cell_at(lon, lat, netweevil_h3::parse_resolution(10).unwrap()).unwrap()
    };
    let mut layer = CellLayer::new("people").unwrap();
    layer.ensure_column("count").unwrap();
    layer.cells.insert(cell(6.5, 53.2), vec![Some(10.0)]);
    layer.cells.insert(cell(6.505, 53.204), vec![Some(4.0)]);
    std::fs::create_dir_all(&directory).unwrap();
    layer.save(&directory).unwrap();

    let path = "/v1/h3/surge";
    let request = json!({
        "demand": {"layer_id": "people", "column": "count"},
        "supply": {"cells": [{"cell": cell(6.5, 53.2).to_string(), "weight": 5.0}]},
        "config": {"resolution": 10, "smoothing_rings": 0}
    });
    let changes = scenario(json!([
        {"kind": "demand", "layer": "people", "factor": 2},
        {"kind": "places", "add": [{"cell": cell(6.505, 53.204).to_string(), "weight": 3.0}]}
    ]));
    let before = result(&state, path, &request).await;
    let found = result(&state, path, &with(&request, "scenario", changes)).await;
    let sums = |body: &Value, name: &str| {
        let cells = body["cells"].as_array().unwrap().iter();
        cells.map(|cell| cell[name].as_f64().unwrap()).sum::<f64>()
    };
    assert_eq!(
        (sums(&before, "demand"), sums(&before, "supply")),
        (14.0, 5.0)
    );
    assert_eq!(
        (sums(&found, "demand"), sums(&found, "supply")),
        (28.0, 8.0)
    );
    assert_eq!(before, result(&state, path, &request).await);
}

#[tokio::test]
async fn a_closed_lift_changes_indoor_routes() {
    let state = api(&grid(), Vec::new());
    let input = include_str!("../../../../../examples/indoor/demo_site.json");
    let frame = netweevil_core::LocalFrame {
        lon: 6.5,
        lat: 53.2,
        rotation_deg: 0.0,
        elevation_m: 0.0,
    };
    let source = netweevil_persist::indoor::IndoorSiteSource {
        path: "demo_site.json".into(),
        format: "input_json".into(),
        crs: None,
        bbox: None,
    };
    let input = netweevil_site::netweevil_indoor::parse_input(input).unwrap();
    netweevil_site::build_site(&state.workspace.paths, "demo", None, input, frame, source).unwrap();

    let path = "/v1/indoor/route";
    let request = json!({"route_id": "r", "site_id": "demo",
        "origin": {"poi": "Workshop"}, "destination": {"poi": "1.14"}});
    let lift = |operation: Value| {
        scenario(json!([{"kind": "indoor", "site_id": "demo", "operations": [operation]}]))
    };
    let wheelchair = with(&request, "profile", json!("wheelchair"));
    let before = result(&state, path, &wheelchair).await;
    let seconds = |body: &Value| body["summary"]["duration_s"].as_f64().unwrap();
    let wait = lift(json!({"elements": ["lift_east"], "wait_s": 100}));
    let slower = result(&state, path, &with(&wheelchair, "scenario", wait)).await;
    assert!((seconds(&slower) - seconds(&before) - 100.0).abs() < 0.1);
    let closed = lift(json!({"elements": ["lift_east", "nothing"]}));
    let answer = call(
        &state,
        "POST",
        path,
        &with(&wheelchair, "scenario", closed.clone()),
    )
    .await;
    assert_ne!(answer.status, StatusCode::OK, "no step-free way is left");
    let walk = call(&state, "POST", path, &with(&request, "scenario", closed))
        .await
        .json();
    assert!(walk["summary"]["duration_s"].is_number(), "{walk}");
    assert!(
        walk["scenario"]["warnings"][0]
            .as_str()
            .unwrap()
            .contains("nothing")
    );
    assert_eq!(before, result(&state, path, &wheelchair).await);
}

/// A result without the fields that tell how long the work took.
fn untimed(mut body: Value) -> Value {
    fn strip(value: &mut Value) {
        match value {
            Value::Array(items) => items.iter_mut().for_each(strip),
            Value::Object(object) => {
                object.retain(|name, _| {
                    !name.ends_with("_ms")
                        && !["elapsed_s", "best_found_at_s"].contains(&name.as_str())
                });
                object.values_mut().for_each(strip);
            }
            _ => {}
        }
    }
    strip(&mut body);
    body
}

/// Streets, traffic, demand and places in one scenario, in a plan whose
/// baseline is the plain response.
#[tokio::test]
async fn one_scenario_combines_the_kinds_and_the_baseline_stays_plain() {
    let state = with_traffic();
    let all = requests();
    let request = |path: &str| {
        let found = all.iter().find(|(other, _)| *other == path);
        found.unwrap().1.clone()
    };
    let mut access = request("/v1/accessibility");
    access["request"]["max_travel_time_s"] = 300.0.into();
    for (index, weight) in [(0, 10.0), (1, 5.0)] {
        access["request"]["origins"]["points"][index]["weight"] = weight.into();
    }
    let combined = json!({"id": "combined", "at": "2026-12-14T08:00:00+01:00", "changes": [
        {"kind": "close", "where": {"features": [102]}},
        {"kind": "traffic", "factor": [{"hours": ["07:00-09:00"], "value": 0.5}]},
        {"kind": "demand", "where": {"ids": ["o0"]}, "factor": 2},
        {"kind": "places", "remove": ["d0"]}
    ]});
    let plan = json!({"id": "p", "scenarios": [combined]});
    let path = "/v1/accessibility";
    let compared = result(&state, path, &with(&access, "plan", plan.clone())).await;
    let scenario = &compared["scenarios"][0];
    assert_eq!(scenario["scenario"]["changes"].as_array().unwrap().len(), 4);
    assert_eq!(scenario["scenario"].get("not_applicable"), None);
    let indicator = |name: &str| {
        let found = compared["indicators"].as_array().unwrap().iter();
        let mut found = found.filter(|found| found["name"] == name);
        found
            .next()
            .unwrap_or_else(|| panic!("{name}: {compared}"))
            .clone()
    };
    let time = indicator("people_mean_travel_time_s");
    assert!(
        time["values"][0]["change"].as_f64().unwrap() > 0.0,
        "{time}"
    );

    let place = |id: &str, column: f64, row: f64| json!({"id": id, "lon": 6.5 + column * 0.001, "lat": 53.2 + row * 0.001});
    let stops = [(0.2, 2.0), (3.0, 3.6), (4.7, 2.0), (2.0, 4.0)];
    let stops = stops.iter().enumerate();
    let stops = stops.map(|(index, (column, row))| place(&format!("s{index}"), *column, *row));
    let stops = stops.collect::<Vec<_>>();
    let visits = stops.iter().map(|stop| json!({"point": stop}));
    let trip = json!({"request": {"trip_id": "t", "stops": visits.collect::<Vec<_>>()}});
    let vrp = json!({"request": {
        "fleet": {
            "depots": [place("depot", 0.0, 0.0)],
            "vehicle_types": [{"type_id": "van", "depot": "depot", "count": 2}]
        },
        "jobs": stops
    }});
    for (path, request) in [
        (path, &access),
        ("/v1/trip", &trip),
        ("/v1/vrp", &vrp),
        ("/v1/location-allocation", &siting()),
    ] {
        let plain = untimed(result(&state, path, request).await);
        let compared = result(&state, path, &with(request, "plan", plan.clone())).await;
        assert_eq!(
            untimed(compared["baseline"]["response"].clone()),
            plain,
            "{path}"
        );
    }
}

/// Traffic on a network with a new road, a removed street and a signal at
/// the end of the new road. With no historical speeds a departure changes
/// nothing, so the route with a departure equals the one without.
#[tokio::test]
async fn traffic_changes_hold_on_an_edited_network_with_signals() {
    let state = with_traffic();
    let (path, mut request) = requests().swap_remove(0);
    // Past the junction at the end of the new road.
    request["request"]["destination"]["lat"] = (53.2 + 2.5 * 0.001).into();
    request["request"]["destination"]["lon"] = (6.5 + 5.0 * 0.001).into();
    let mut rush = request.clone();
    rush["request"]["departure_time"] = "2026-12-14T08:00:00+01:00".into();
    let first_new = grid().len() as u64;
    let along = (0..grid().len()).filter(|&edge| grid()[edge].source_way_id == 102);
    // A deleted edge takes its opposite with it.
    let removed = along
        .step_by(2)
        .map(|edge| json!({"op": "delete_edge", "edge": edge}));
    let mut operations = vec![json!({
        "id": "road", "op": "add_edge", "points": [{"node": 12}, {"node": 17}],
        "set": {"highway": "primary", "max_speed_kph": 70}
    })];
    operations.extend(removed);
    let edit = json!({"kind": "network_edit", "operations": operations});
    let signal = json!({"kind": "signals", "where": {"nodes": [17]}, "control": "signals",
                        "plan": {"cycle_s": 120, "green_share": 0.5}});
    let slow = json!({"kind": "traffic", "factor": 0.5});
    let time = |body: &Value| {
        body["result"]["summary"]["total_travel_time_s"]
            .as_f64()
            .unwrap_or_else(|| panic!("{body}"))
    };
    let uses_road = |body: &Value| {
        let path = body["result"]["edge_path"].as_array().unwrap();
        path.contains(&json!(first_new))
    };
    let routed = async |changes: Value, asked: &Value| {
        let scenario = scenario(changes);
        result(&state, path, &with(asked, "scenario", scenario)).await
    };

    let plain = time(&result(&state, path, &rush).await);
    let edited = routed(json!([edit]), &rush).await;
    assert!(uses_road(&edited), "{edited}");
    let signalled = routed(json!([edit, signal]), &rush).await;
    assert_ne!(time(&edited), plain);
    assert!(time(&signalled) > time(&edited), "{signalled}");
    let without = routed(json!([edit, signal]), &request).await;
    assert_eq!(time(&signalled), time(&without));

    let slowed = routed(json!([edit, signal, slow]), &rush).await;
    let slowed_without = routed(json!([edit, signal, slow]), &request).await;
    assert_eq!(time(&slowed), time(&slowed_without));
    assert!(time(&slowed) > time(&signalled) * 1.5, "{slowed}");
    // A closure of the new road in the rush hour sends the route elsewhere.
    let closed = json!({"kind": "traffic", "where": {"refs": ["road"]}, "closed": true,
                        "when": {"hours": ["07:00-09:00"]}});
    let detour = routed(json!([edit, signal, closed]), &rush).await;
    assert!(time(&detour) > time(&signalled), "{detour}");
    assert!(!uses_road(&detour), "{detour}");
}

/// A candidate on a new street, with more demand: location-allocation sees
/// the new street, the candidate and the demand of one scenario.
#[tokio::test]
async fn location_allocation_takes_a_new_street_with_demand_and_places() {
    let state = api(&grid(), Vec::new());
    let path = "/v1/location-allocation";
    let street = json!({"kind": "network_edit", "operations": [{
        "op": "add_edge", "points": [{"node": 29}, [6.508, 53.206]],
        "set": {"highway": "residential"}
    }]});
    let site = json!({"kind": "places", "layer": "candidates", "remove": ["west", "east"],
                      "add": [{"id": "suburb", "lon": 6.508, "lat": 53.206}]});
    let demand = json!({"kind": "demand", "where": {"near": {"lon": 6.505, "lat": 53.204, "radius_m": 40}}, "factor": 10});
    let summary = |body: &Value| body["result"]["solution"]["summary"].clone();
    let planned = async |changes: Value| {
        let request = with(&siting(), "scenario", scenario(changes));
        call(&state, "POST", path, &request).await
    };

    let built = planned(json!([street, site])).await;
    let built = built.json();
    assert_eq!(
        built["result"]["solution"]["facilities"][0]["id"], "suburb",
        "{built}"
    );
    assert_eq!(summary(&built)["unserved_weight"], 0.0, "{built}");
    let more = planned(json!([street, site, demand])).await.json();
    let served = |body: &Value| summary(body)["served_weight"].as_f64().unwrap();
    assert_eq!(served(&more), served(&built) + 36.0, "{more}");
    // Without the street the candidate is off the network.
    let unbuilt = planned(json!([site, demand])).await;
    let unbuilt = unbuilt.json();
    assert!(summary(&unbuilt)["unserved_weight"] != 0.0, "{unbuilt}");
}
