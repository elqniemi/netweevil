//! Scenarios and plans through the router, on a small grid of streets. The
//! proof is a second dataset: the same grid built with the change in it.

mod kinds;
mod transit;

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use netweevil_core::{AccessMask, EdgeId, TemporalRule, TemporalRuleSet};
use netweevil_query::testing::{DirectedEdge, acceleration, edge, topology};
use serde_json::{Value, json};
use tower::ServiceExt;

mod simulation;

use super::SCENARIO_HEADER;
use crate::dynamic_profiles::compile_engine;
use crate::state::test_support::test_runtime;
use crate::state::{ApiState, ServiceRuntime};

const COLUMNS: u32 = 6;
const ROWS: u32 = 5;

/// Two-way streets. Row `r` is way `100 + r`, column `c` is way `200 + c`.
fn grid() -> Vec<DirectedEdge> {
    let mut edges = Vec::new();
    let mut street = |a: u32, b: u32, way: i64, length: u32| {
        for (from, to, direction) in [(a, b, 1), (b, a, -1)] {
            let mut edge = edge(edges.len() as u32, from, to, way, length);
            edge.source_direction = direction;
            edge.access_mask =
                AccessMask::new(AccessMask::CAR | AccessMask::BICYCLE | AccessMask::FOOT);
            edges.push(edge);
        }
    };
    for row in 0..ROWS {
        for column in 0..COLUMNS {
            let node = row * COLUMNS + column;
            if column + 1 < COLUMNS {
                street(node, node + 1, 100 + i64::from(row), 70 + 3 * row);
            }
            if row + 1 < ROWS {
                street(node, node + COLUMNS, 200 + i64::from(column), 111);
            }
        }
    }
    edges
}

fn api(edges: &[DirectedEdge], rules: Vec<TemporalRuleSet>) -> ApiState {
    ApiState::for_test(Arc::new(fresh_runtime(edges, rules)))
}

fn fresh_runtime(edges: &[DirectedEdge], rules: Vec<TemporalRuleSet>) -> ServiceRuntime {
    fresh_runtime_with(edges, rules, "car_research_v1.yml")
}

/// The grid with one profile of `examples/profiles`.
fn fresh_runtime_with(
    edges: &[DirectedEdge],
    rules: Vec<TemporalRuleSet>,
    profile: &str,
) -> ServiceRuntime {
    let nodes = (0..COLUMNS * ROWS)
        .map(|id| {
            let (row, column) = (id / COLUMNS, id % COLUMNS);
            (
                6.5 + f64::from(column) * 0.001,
                53.2 + f64::from(row) * 0.001,
            )
        })
        .collect::<Vec<_>>();
    let mut topology = topology(&nodes, edges);
    topology.temporal_rule_sets = rules;
    let document = netweevil_profile::load_profile(format!(
        "{}/../../examples/profiles/{profile}",
        env!("CARGO_MANIFEST_DIR")
    ))
    .unwrap();
    let mut hierarchy = acceleration(&topology);
    Arc::make_mut(&mut hierarchy).source_topology_bundle_id =
        netweevil_core::CacheBundleId::new("test-topology");
    let mut runtime = test_runtime(topology, document.clone());
    runtime.dataset_manifest.acceleration_bundle = Some(netweevil_persist::manifest::BundleRef {
        bundle_id: netweevil_core::CacheBundleId::new("test-cch"),
        path: "unused".into(),
    });
    let profile_id = runtime.default_profile_id.clone();
    runtime
        .profiles
        .get_mut(&profile_id)
        .unwrap()
        .dataset_acceleration = Some(hierarchy);
    let engine = Arc::new(compile_engine(&runtime, &document).unwrap());
    runtime.profiles.get_mut(&profile_id).unwrap().engine = engine.into();
    let names = netweevil_core::EdgeNameBundle::default();
    assert!(runtime.edge_names.set(Arc::new(names)).is_ok());
    runtime
}

struct Answer {
    status: StatusCode,
    headers: axum::http::HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&self.body)))
    }
}

async fn call(state: &ApiState, method: &str, path: &str, body: &Value) -> Answer {
    let request = Request::builder()
        .method(method)
        .uri(path)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(if body.is_null() {
            String::new()
        } else {
            body.to_string()
        }))
        .unwrap();
    let response = crate::router(state.clone(), None)
        .oneshot(request)
        .await
        .unwrap();
    let (parts, body) = response.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX).await.unwrap();
    Answer {
        status: parts.status,
        headers: parts.headers,
        body: body.to_vec(),
    }
}

fn with(request: &Value, member: &str, value: Value) -> Value {
    let mut request = request.clone();
    request[member] = value;
    request
}

/// One request for each kind of street search.
fn requests() -> Vec<(&'static str, Value)> {
    let point = |id: &str, column: f64, row: f64| json!({"id": id, "lon": 6.5 + column * 0.001, "lat": 53.2 + row * 0.001});
    let points = |prefix: &str, places: &[(f64, f64)]| {
        let points = places.iter().enumerate();
        json!({"points": points
            .map(|(index, (column, row))| point(&format!("{prefix}{index}"), *column, *row))
            .collect::<Vec<_>>()})
    };
    let origins = points("o", &[(0.2, 2.0), (1.0, 0.3), (3.0, 3.6)]);
    let destinations = points("d", &[(4.7, 2.0), (5.0, 0.0), (2.0, 4.0)]);
    let snap = json!({"max_distance_m": 30});
    let route = json!({"request": {
        "route_id": "r", "origin": point("a", 0.2, 2.0), "destination": point("b", 4.7, 2.0),
        "snap": snap, "returns": {"geometry": "full", "segments": true}
    }});
    vec![
        ("/v1/route", route.clone()),
        ("/v1/directions", route),
        (
            "/v1/matrix",
            json!({"request": {"origins": origins, "destinations": destinations}}),
        ),
        (
            "/v1/service-area",
            json!({"request": {
                "analysis_id": "s", "origins": [point("a", 2.0, 2.0)], "snap": snap,
                "thresholds": [{"limit": 20.0, "metric": "travel_time_s"}]
            }}),
        ),
        (
            "/v1/accessibility",
            json!({"request": {
                "origins": origins, "thresholds_s": [30.0], "max_travel_time_s": 60.0,
                "categories": [{"category_id": "c", "destinations": destinations}]
            }}),
        ),
    ]
}

#[tokio::test]
async fn an_empty_scenario_gives_the_bytes_of_the_baseline() {
    let state = api(&grid(), Vec::new());
    for (path, request) in requests() {
        let plain = call(&state, "POST", path, &request).await;
        let text = String::from_utf8_lossy(&plain.body).into_owned();
        assert_eq!(plain.status, StatusCode::OK, "{path}: {text}");
        assert!(!plain.headers.contains_key(SCENARIO_HEADER));

        let plan = json!({"id": "p", "scenarios": [{"id": "empty"}]});
        let planned = call(&state, "POST", path, &with(&request, "plan", plan)).await;
        let status = planned.status;
        let planned = String::from_utf8(planned.body).unwrap();
        assert_eq!(status, StatusCode::OK, "{path}: {planned}");
        assert_eq!(planned.matches(&text).count(), 2, "{path}: {planned}");

        let scenario = json!({"id": "empty"});
        let one = call(&state, "POST", path, &with(&request, "scenario", scenario)).await;
        let one = String::from_utf8(one.body).unwrap();
        assert!(one.ends_with(&text[1..]), "{path}");
    }
}

/// The result on the scenario is the result on a dataset with the change.
#[tokio::test]
async fn changes_give_the_result_of_a_rebuilt_dataset() {
    let modify = |change: &dyn Fn(&mut DirectedEdge)| {
        let mut edges = grid();
        edges.iter_mut().for_each(change);
        edges
    };
    // The middle of the street of row 2, both directions.
    let closed =
        |edge: &DirectedEdge| edge.source_way_id == 102 && edge.from.0.min(edge.to.0) == 14;
    let ids = grid()
        .iter()
        .filter(|edge| closed(edge))
        .map(|edge| edge.edge_id.0)
        .collect::<Vec<_>>();
    assert_eq!(ids.len(), 2);
    let cases = [
        (
            json!([{"kind": "close", "where": {"edges": ids}}]),
            modify(&|edge| {
                if closed(edge) {
                    edge.access_mask = AccessMask::new(0);
                }
            }),
        ),
        (
            json!([{"kind": "set_edges", "where": {"features": [102, 201]},
                    "set": {"max_speed_kph": 10}}]),
            modify(&|edge| {
                if [102, 201].contains(&edge.source_way_id) {
                    edge.max_speed_kph = Some(10.0);
                }
            }),
        ),
        (
            json!([{"kind": "signals", "where": {"nodes": [13, 14, 15]}, "control": "signals"}]),
            modify(&|edge| {
                if [13, 14, 15].contains(&edge.to.0) {
                    edge.flags |= netweevil_core::EDGE_FLAG_TARGET_TRAFFIC_SIGNAL;
                }
            }),
        ),
    ];
    let base = api(&grid(), Vec::new());
    for (changes, edges) in cases {
        let rebuilt = api(&edges, Vec::new());
        let scenario = json!({"id": "changed", "changes": changes});
        for (path, request) in requests() {
            let before = call(&base, "POST", path, &request).await;
            let expected = call(&rebuilt, "POST", path, &request).await;
            let found = call(
                &base,
                "POST",
                path,
                &with(&request, "scenario", scenario.clone()),
            )
            .await;
            assert_eq!(found.status, StatusCode::OK, "{path}");
            let mut found = found.json();
            let info = found.as_object_mut().unwrap().remove("scenario").unwrap();
            assert_eq!(info["id"], "changed");
            assert!(info["changed_edges"].as_u64().unwrap() > 0, "{info}");
            assert_eq!(found, expected.json(), "{path} {changes}");
            assert_ne!(found, before.json(), "{path} shows the change");
        }
    }
}

/// A closure with hours is a rule on the edge, as an import makes it from
/// the tags: it binds requests with a time inside the hours.
#[tokio::test]
async fn a_timed_closure_equals_a_rule_in_the_dataset() {
    let mut edges = grid();
    let mut ids = Vec::new();
    for edge in &mut edges {
        if edge.source_way_id == 102 {
            edge.temporal_rule_id = Some(0);
            ids.push(edge.edge_id);
        }
    }
    let rule = serde_json::from_value::<TemporalRule>(json!({
        "day_mask": 0b1_1111, "intervals": [{"start_minute": 420, "end_minute": 540}],
        "effect": "closed"
    }))
    .unwrap();
    let rebuilt = api(&edges, vec![TemporalRuleSet { rules: vec![rule] }]);
    let base = api(&grid(), Vec::new());
    let when = json!({"days": ["weekdays"], "hours": ["07:00-09:00"]});
    let scenario = json!({"id": "school", "changes": [
        {"kind": "close", "where": {"edges": ids.iter().map(|id: &EdgeId| id.0).collect::<Vec<_>>()},
         "when": when}
    ]});
    let (path, request) = requests().swap_remove(0);
    for (time, differs) in [
        ("2026-12-14T08:00:00+01:00", true),
        ("2026-12-14T12:00:00+01:00", false),
    ] {
        let mut request = request.clone();
        request["request"]["departure_time"] = time.into();
        let plain = call(&base, "POST", path, &request).await.json();
        let expected = call(&rebuilt, "POST", path, &request).await.json();
        let asked = with(&request, "scenario", scenario.clone());
        let found = call(&base, "POST", path, &asked).await.json();
        assert!(plain["result"].is_object(), "{plain}");
        assert_eq!(found["result"], expected["result"], "{time}");
        assert_eq!(found["result"] != plain["result"], differs, "{time}");
    }
}

fn job_path(started: &Value) -> String {
    let id = started["job_id"].as_str().expect("a started job");
    format!("/v1/workspace/jobs/{id}")
}

async fn finished(state: &ApiState, started: &Value) -> Value {
    loop {
        let job = call(state, "GET", &job_path(started), &Value::Null)
            .await
            .json();
        if job["state"] != "running" {
            return job;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn stored_plans_run_as_jobs_and_report_differences() {
    let state = api(&grid(), Vec::new());
    let closure = json!({"document": {"id": "bridge", "changes": [
        {"kind": "close", "where": {"features": [102]}, "except_modes": ["foot"]}
    ]}, "expected_version": 0});
    let saved = call(&state, "POST", "/v1/planner/parts", &closure).await;
    assert_eq!(saved.status, StatusCode::CREATED, "{}", saved.json());
    let again = call(&state, "POST", "/v1/planner/parts", &closure).await;
    assert_eq!(again.status, StatusCode::CONFLICT);
    assert_eq!(again.json()["code"], "version_conflict");

    let scenario = json!({"document": {"id": "closed", "parts": ["bridge"]}});
    let saved = call(&state, "POST", "/v1/planner/scenarios", &scenario).await;
    assert_eq!(saved.status, StatusCode::CREATED, "{}", saved.json());
    let matrix = requests().swap_remove(2).1;
    let plan = json!({"document": {
        "id": "works", "scenarios": ["closed", {"id": "same", "parts": ["bridge"]}],
        "analyses": [{"id": "times", "analysis": "matrix", "request": matrix}]
    }});
    let saved = call(&state, "POST", "/v1/planner/plans", &plan).await;
    assert_eq!(saved.status, StatusCode::CREATED, "{}", saved.json());
    let used = call(&state, "DELETE", "/v1/planner/parts/bridge", &Value::Null).await;
    assert_eq!(used.status, StatusCode::CONFLICT);

    let started = call(&state, "POST", "/v1/plans/run", &json!({"plan": "works"})).await;
    assert_eq!(started.status, StatusCode::OK, "{}", started.json());
    let path = job_path(&started.json());
    let job = finished(&state, &started.json()).await;
    assert_eq!(job["state"], "done", "{job}");
    let late = call(&state, "DELETE", &path, &Value::Null).await;
    assert_eq!(late.status, StatusCode::CONFLICT);

    let url = job["result"]["analyses"][0]["url"].as_str().unwrap();
    let stored = call(&state, "GET", url, &Value::Null).await.json();
    let direct = call(
        &state,
        "POST",
        "/v1/matrix",
        &with(
            &with(&matrix, "plan", json!("works")),
            "plan_options",
            json!({"geometry": true}),
        ),
    )
    .await;
    assert_eq!(stored, direct.json());

    // The body in the result gives the same result again.
    let mut rerun = stored["rerun"].clone();
    rerun.as_object_mut().unwrap().remove("base");
    let rerun = call(&state, "POST", "/v1/plans/run", &rerun).await;
    let job = finished(&state, &rerun.json()).await;
    let url = job["result"]["analyses"][0]["url"].as_str().unwrap();
    let again = call(&state, "GET", url, &Value::Null).await.json();
    assert_eq!(again["indicators"], stored["indicators"]);
    assert_eq!(
        again["scenarios"][0]["response"],
        stored["scenarios"][0]["response"]
    );

    let run = job["result"]["run_id"].as_str().unwrap();
    let list = call(
        &state,
        "GET",
        &format!("/v1/plans/runs/{run}"),
        &Value::Null,
    )
    .await;
    assert_eq!(list.json()["analyses"][0]["url"], url);
    for (query, start) in [
        (
            format!("/v1/plans/runs/{run}?format=html"),
            &b"<!DOCTYPE html>"[..],
        ),
        (format!("{url}?format=gpkg"), b"SQLite format 3"),
        (
            format!("{url}?format=csv&table=indicators"),
            b"indicator,category",
        ),
        (format!("{url}?format=parquet"), b"PAR1"),
    ] {
        let found = call(&state, "GET", &query, &Value::Null).await;
        assert_eq!(found.status, StatusCode::OK, "{query}");
        assert!(found.body.starts_with(start), "{query}");
    }
    let wrong = call(&state, "GET", &format!("{url}?format=xls"), &Value::Null).await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
    let scenarios = stored["scenarios"].as_array().unwrap();
    assert_eq!(scenarios.len(), 2);
    assert_eq!(scenarios[0]["response"], scenarios[1]["response"]);
    assert!(scenarios[0]["difference"]["changed"].as_u64().unwrap() > 0);
    assert_eq!(stored["indicators"][1]["name"], "mean_travel_time_s");
}

#[tokio::test]
async fn timetable_changes_reach_transit_requests_only() {
    let state = api(&grid(), Vec::new());
    // A transit route takes a scenario: here the feed is not loaded.
    let unknown = call(
        &state,
        "POST",
        "/v1/transit-route",
        &json!({"feed_id": "f", "request": {}, "scenario": {"id": "x"}}),
    )
    .await;
    assert_ne!(unknown.status, StatusCode::NOT_IMPLEMENTED);
    assert!(!String::from_utf8_lossy(&unknown.body).contains("not_supported_yet"));

    // A street analysis and a door-to-door route leave a timetable change
    // out.
    let timetable = json!({"kind": "transit", "edits": ["e"]});
    let edit = json!({"id": "x", "changes": [timetable]});
    let (path, request) = requests().swap_remove(0);
    let answer = call(
        &state,
        "POST",
        path,
        &with(&request, "scenario", edit.clone()),
    )
    .await;
    assert_eq!(
        answer.status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&answer.body)
    );
    let door = call(
        &state,
        "POST",
        "/v1/door-to-door/route",
        &json!({"origin": {"lon": 6.5, "lat": 53.2}, "destination": {"lon": 6.505, "lat": 53.204}, "scenario": edit}),
    )
    .await;
    assert_ne!(door.status, StatusCode::NOT_IMPLEMENTED, "{}", door.json());
}

/// What a map editor does: edits one by one, undo, names, comparison, and
/// an analysis on the log at once.
#[tokio::test]
async fn an_edit_log_serves_a_map_editor() {
    let state = api(&grid(), Vec::new());
    let url = |action: &str| format!("/v1/planner/edits/work-{}/{action}", std::process::id());
    let id = format!("work-{}", std::process::id());
    let route = json!({"request": {
        "route_id": "r",
        "origin": {"id": "o", "lon": 6.5, "lat": 53.2},
        "destination": {"id": "d", "lon": 6.505, "lat": 53.204},
        "returns": {"segment_rows": true}
    }});
    let base = call(&state, "POST", "/v1/route", &route).await;

    // A fast diagonal road over the grid.
    let add = json!({"expected_version": 0, "author": "ann", "operations": [{
        "op": "add_edge", "name": "Diagonal", "points": [[6.5, 53.2], [6.505, 53.204]],
        "set": {"highway": "primary", "max_speed_kph": 100}
    }]});
    let dry = with(&add, "dry_run", true.into());
    let dry = call(&state, "POST", &url("changes"), &dry).await.json();
    assert_eq!(
        (&dry["stored"], &dry["version"]),
        (&json!(false), &json!(0)),
        "{dry}"
    );
    let made = call(&state, "POST", &url("changes"), &add).await.json();
    assert_eq!(made["version"], 1, "{made}");
    assert_eq!(made["operation_ids"], json!(["e1-1"]));
    assert_eq!(made["difference"]["edges"]["added"], 2);
    assert_eq!(made["operations"][0]["snapped"][0]["to"], "node");
    let stale = call(&state, "POST", &url("changes"), &add).await;
    assert_eq!(stale.status, StatusCode::CONFLICT);

    let change = json!({"kind": "network_edit", "edits": id});
    let edited = json!({"id": "s", "changes": [change]});
    let edited = with(&route, "scenario", edited);
    let fast = call(&state, "POST", "/v1/route", &edited).await.json();
    let time = |answer: &Value| answer["result"]["summary"]["total_travel_time_s"].as_f64();
    assert!(time(&fast).unwrap() < time(&base.json()).unwrap(), "{fast}");
    assert!(fast.to_string().contains("Diagonal"), "{fast}");

    let near = json!({"lon": 6.5025, "lat": 53.2020});
    let near = call(&state, "POST", &url("snap"), &near).await.json();
    let street = near["edges"].as_array().unwrap().iter();
    let street = street.filter(|edge| edge["ref"] == "e1-1").count();
    assert_eq!(street, 1, "{near}");

    let wrong =
        json!({"operations": [{"op": "delete_edge", "edge": 0}, {"op": "delete_edge", "edge": 0}]});
    let wrong = call(&state, "POST", &url("changes"), &wrong).await;
    assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
    assert_eq!(wrong.json()["operation"], 3, "its place in the whole state");

    let named = call(&state, "POST", &url("names"), &json!({"name": "road"})).await;
    assert_eq!(named.status, StatusCode::OK);
    let undone = call(&state, "POST", &url("undo"), &json!({})).await.json();
    assert_eq!(undone["difference"]["edges"]["removed"], 2, "{undone}");
    let again = call(&state, "POST", "/v1/route", &edited).await.json();
    assert_eq!(
        again["result"],
        base.json()["result"],
        "undone edits cost nothing"
    );
    let compare = format!("{}?to=road&format=geojson", url("compare"));
    let compare = call(&state, "GET", &compare, &Value::Null).await.json();
    assert_eq!(compare["features"].as_array().unwrap().len(), 2);
    let file = format!("{}?state=road&format=geojson", url("file"));
    let file = call(&state, "GET", &file, &Value::Null).await.json();
    let read = json!({"format": "geojson", "document": file});
    let read = call(&state, "POST", &url("file"), &read).await.json();
    assert_eq!(read["difference"]["edges"]["added"], 2, "{read}");
    let history = call(&state, "GET", &url("history"), &Value::Null)
        .await
        .json();
    assert_eq!(history["entries"].as_array().unwrap().len(), 4, "{history}");

    let path = format!("/v1/planner/edits/{id}");
    let deleted = call(&state, "DELETE", &path, &Value::Null).await;
    assert_eq!(deleted.status, StatusCode::NO_CONTENT);
}

/// A document from another build of the dataset: refused where it names
/// edges by id, applied with a warning where it names none.
#[tokio::test]
async fn documents_of_another_build_are_refused_or_named() {
    let state = api(&grid(), Vec::new());
    let (path, request) = requests().swap_remove(0);
    let anchor = json!({"edge": 0, "feature": 100, "direction": 1,
                        "from": [6.5, 53.2], "to": [6.501, 53.2]});
    let by_id = json!({"id": "old", "base": {"dataset_id": "test", "topology": "older", "anchors": [anchor]},
                       "changes": [{"kind": "close", "where": {"edges": [0]}}]});
    let by_feature = json!({"id": "old", "base": {"dataset_id": "test", "topology": "older"},
                            "changes": [{"kind": "close", "where": {"features": [102]}}]});

    let refused = call(
        &state,
        "POST",
        path,
        &with(&request, "scenario", by_id.clone()),
    )
    .await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.json());
    assert!(
        refused.json()["error"]
            .as_str()
            .unwrap()
            .contains("another build")
    );
    let plan = json!({"id": "p", "scenarios": [by_id]});
    let refused = call(&state, "POST", path, &with(&request, "plan", plan)).await;
    assert_eq!(refused.status, StatusCode::CONFLICT, "{}", refused.json());

    let applied = call(
        &state,
        "POST",
        path,
        &with(&request, "scenario", by_feature),
    )
    .await;
    assert_eq!(applied.status, StatusCode::OK, "{}", applied.json());
    let warnings = applied.json()["scenario"]["warnings"].to_string();
    assert!(warnings.contains("another build"), "{warnings}");
}
