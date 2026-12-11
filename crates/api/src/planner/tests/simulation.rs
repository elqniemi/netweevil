//! Simulations on scenarios, through the router.

use netweevil_core::RoadClass;
use netweevil_core::geo::haversine_meters;

use super::*;

/// Trips along the middle street, with both engines.
fn document(engine: &str) -> Value {
    json!({
        "scenario": {"id": "rush", "seed": 5},
        "time": {"engine": engine, "duration_s": 1800, "stop_when_all_arrived": true},
        "fleets": [{
            "fleet_id": "cars", "profile_id": "car_research_v1", "agent_count": 40,
            "demand": {
                "origins": {"kind": "points", "points": [{"lon": 6.5, "lat": 53.202}]},
                "destinations": {"kind": "points", "points": [{"lon": 6.505, "lat": 53.202}]},
            },
            "departures": {"kind": "uniform", "start_s": 0, "end_s": 300},
        }],
        "output": {"emissions": engine == "queue"},
    })
}

/// The grid with a signal at every inner junction of the middle street.
fn with_signals() -> Vec<DirectedEdge> {
    let mut edges = grid();
    for edge in &mut edges {
        if (13..=16).contains(&edge.to.0) {
            edge.flags |= netweevil_core::EDGE_FLAG_TARGET_TRAFFIC_SIGNAL;
        }
    }
    edges
}

/// Only the middle street. A signal plan of the planner is also in the
/// routing costs, and the settings of a simulation are not, so the two can
/// only be equal where there is one route.
fn one_street(mut edges: Vec<DirectedEdge>) -> Vec<DirectedEdge> {
    edges.retain(|edge| edge.source_way_id == 102);
    for (index, edge) in edges.iter_mut().enumerate() {
        edge.edge_id = EdgeId(index as u32);
    }
    edges
}

const RUN: &str = "/v1/simulation/run";

async fn run(state: &ApiState, request: &Value) -> String {
    let answer = call(state, "POST", RUN, request).await;
    let body = String::from_utf8(answer.body).unwrap();
    assert_eq!(answer.status, StatusCode::OK, "{body}");
    body
}

/// Creates simulations and waits: the trajectories of each.
async fn trajectories(state: &ApiState, request: &Value) -> Vec<String> {
    let created = call(state, "POST", "/v1/simulation", request).await;
    assert_eq!(created.status, StatusCode::OK, "{}", created.json());
    let created = created.json();
    let ids = match created["simulations"].as_array() {
        Some(all) => all.iter().map(|one| one["simulation_id"].clone()).collect(),
        None => vec![created["simulation_id"].clone()],
    };
    let mut result = Vec::new();
    for id in ids {
        let path = format!("/v1/simulation/{}", id.as_str().unwrap());
        while !call(state, "GET", &path, &Value::Null).await.json()["summary"].is_object() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let export = format!("{path}/export?format=trajectories-csv");
        let export = call(state, "GET", &export, &Value::Null).await;
        result.push(String::from_utf8(export.body).unwrap());
    }
    result
}

#[tokio::test(flavor = "multi_thread")]
async fn an_empty_scenario_is_the_baseline_and_equal_seeds_give_equal_bytes() {
    let state = api(&with_signals(), Vec::new());
    for engine in ["tick", "queue"] {
        let request = json!({"simulation": document(engine), "seeds": [5, 6]});
        let plain = run(&state, &request).await;
        assert_eq!(plain, run(&state, &request).await);
        let empty = json!({"id": "empty"});
        let plan = json!({"id": "p", "scenarios": [empty]});
        let planned = run(&state, &with(&request, "plan", plan)).await;
        assert_eq!(planned.matches(&plain).count(), 2, "{engine}");
        let one = run(&state, &with(&request, "scenario", empty.clone())).await;
        assert!(one.ends_with(&plain[1..]), "{engine}");

        // The endpoint with the older body moves every agent the same way.
        let before = trajectories(&state, &json!({"scenario": document(engine)})).await;
        let request = json!({"simulation": document(engine), "scenario": empty});
        assert!(trajectories(&state, &request).await == before, "{engine}");

        // A result holds what makes it again.
        let changes = json!([
            {"id": "c", "kind": "signals", "where": {"nodes": [14]}, "plan": {"cycle_s": 120}},
            {"id": "d", "kind": "simulation", "demand_factor": 0.5},
        ]);
        let changed = json!({"id": "s", "changes": changes});
        let request = json!({"simulation": document(engine), "seeds": 2, "scenario": changed});
        let parse = |text: String| serde_json::from_str::<Value>(&text).unwrap();
        let first = parse(run(&state, &request).await);
        let made = &first["reproduction"];
        let again = json!({
            "simulation": made["simulation"], "seeds": made["seeds"],
            "scenario": {"id": "again", "changes": made["changes"]},
        });
        assert_eq!(parse(run(&state, &again).await)["runs"], first["runs"]);
        assert_ne!(first["runs"], parse(plain)["runs"]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_signal_change_equals_the_settings_and_a_dataset_without_signals() {
    let state = api(&one_street(with_signals()), Vec::new());
    let bare = api(&one_street(grid()), Vec::new());
    let signals = |rest: Value| {
        let mut change = json!({"kind": "signals", "where": {"nodes": [13, 14, 15, 16]}});
        change
            .as_object_mut()
            .unwrap()
            .extend(rest.as_object().unwrap().clone());
        json!({"simulation": null, "scenario": {"id": "s", "changes": [change]}})
    };
    for engine in ["tick", "queue"] {
        let before = trajectories(&state, &json!({"scenario": document(engine)})).await;

        let mut settings = document(engine);
        settings["traffic"] = json!({"signal_cycle_s": 90, "signal_green_share": 0.3});
        let expected = trajectories(&state, &json!({"scenario": settings})).await;
        let plan = signals(json!({"plan": {"cycle_s": 90, "green_share": 0.3}}));
        let found = trajectories(&state, &with(&plan, "simulation", document(engine))).await;
        assert!(found == expected, "{engine}");
        assert!(found != before, "{engine}");
        let change = json!({"kind": "simulation", "traffic": settings["traffic"]});
        let change =
            json!({"simulation": document(engine), "scenario": {"id": "t", "changes": [change]}});
        assert!(trajectories(&state, &change).await == expected, "{engine}");

        let removed = with(
            &signals(json!({"remove": true})),
            "simulation",
            document(engine),
        );
        let expected = trajectories(&bare, &json!({"scenario": document(engine)})).await;
        assert!(trajectories(&state, &removed).await == expected, "{engine}");
    }
}

async fn finished(state: &ApiState, job: &Value) -> Value {
    let path = format!("/v1/workspace/jobs/{}", job["job_id"].as_str().unwrap());
    loop {
        let job = call(state, "GET", &path, &Value::Null).await.json();
        if job["state"] != "running" {
            return job;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
}

/// A stopped job goes on with the runs that it has, to the same result.
#[tokio::test(flavor = "multi_thread")]
async fn a_job_compares_seeds_exports_files_and_resumes() {
    let state = api(&with_signals(), Vec::new());
    let closure = json!({"kind": "close", "where": {"features": [102]}});
    let more = json!({"kind": "simulation", "demand_factor": 2.0});
    let plan = json!({"id": "study", "scenarios": [
        {"id": "closed", "changes": [closure]},
        {"id": "growth", "changes": [more]},
    ]});
    let request = json!({
        "plan": plan, "analysis": "simulation/run",
        "request": {"simulation": document("queue"), "seeds": 12,
                    "exports": ["matsim-plans", "sumo-routes"]},
    });
    let started = call(&state, "POST", "/v1/plans/run", &request).await.json();
    let run_path = format!("/v1/plans/runs/{}", started["run_id"].as_str().unwrap());
    let cancel = format!("/v1/workspace/jobs/{}", started["job_id"].as_str().unwrap());
    call(&state, "DELETE", &cancel, &Value::Null).await;
    assert_eq!(finished(&state, &started).await["state"], "cancelled");
    assert_eq!(
        call(&state, "GET", &format!("{run_path}/analysis"), &Value::Null)
            .await
            .status,
        404
    );

    let resume = json!({"resume": started["run_id"]});
    let resumed = call(&state, "POST", "/v1/plans/run", &resume).await.json();
    let job = finished(&state, &resumed).await;
    assert_eq!(job["state"], "done", "{job}");
    let body = call(&state, "GET", &format!("{run_path}/analysis"), &Value::Null)
        .await
        .body;
    let direct = with(&request["request"], "plan", request["plan"].clone());
    // A job places the items on the map by default.
    let mut direct = with(&direct, "plan_options", json!({"geometry": true}));
    direct.as_object_mut().unwrap().remove("exports");
    // Only `rerun` tells the two apart: it names the files of the job.
    let without_rerun = |text: &str| {
        let mut document: Value = serde_json::from_str(text).unwrap();
        document.as_object_mut().unwrap().remove("rerun");
        document
    };
    assert_eq!(
        without_rerun(&String::from_utf8(body).unwrap()),
        without_rerun(&run(&state, &direct).await)
    );

    let result: Value = serde_json::from_str(&run(&state, &direct).await).unwrap();
    let (closed, growth) = (&result["scenarios"][0], &result["scenarios"][1]);
    assert_eq!(closed["difference"]["compared"], 12 * 40);
    assert!(
        closed["difference"]["changed"].as_u64().unwrap() > 400,
        "{}",
        closed["difference"]
    );
    assert!(closed["edges"]["lost"].as_u64().unwrap() > 0);
    assert!(closed["edges"]["items"][0]["key"]["edge_id"].is_number());
    // The agents of the baseline are the first half of the larger fleet.
    assert_eq!(growth["difference"]["gained"], 12 * 40);
    let spread = result["spread"].as_array().unwrap();
    let find = |name: &str| spread.iter().find(|found| found["name"] == name).unwrap();
    for name in ["mean_travel_time_s", "vehicle_km", "delay_hours", "co2_kg"] {
        assert_eq!(find(name)["seeds"], 12, "{name}");
    }
    let growth = &find("vehicle_km")["values"][1];
    assert_eq!(growth["scenario"], "growth");
    assert_eq!(growth["change"]["significant"], true, "{growth}");

    let overview = call(&state, "GET", &run_path, &Value::Null).await.json();
    let runs = overview["simulations"][0]["runs"].as_array().unwrap();
    assert_eq!(runs.len(), 3 * 12);
    assert!(runs[0]["figures"]["vehicle_km"].is_number());
    let files = runs[0]["files"].as_array().unwrap();
    assert_eq!(files.len(), 3);
    let plans = call(&state, "GET", files[1].as_str().unwrap(), &Value::Null).await;
    assert!(
        String::from_utf8(plans.body)
            .unwrap()
            .contains("<population")
    );
}

#[tokio::test]
async fn mistakes_name_the_scenario_and_documents_convert_to_a_plan() {
    let state = api(&grid(), Vec::new());
    let wrong = json!({"kind": "simulation", "traffic": {"signal_cycle": 90}});
    let request = json!({
        "simulation": document("queue"),
        "plan": {"id": "p", "scenarios": [{"id": "typo", "changes": [wrong]}]},
    });
    let answer = call(&state, "POST", RUN, &request).await.json();
    let error = answer["scenarios"][0]["error"]["error"].as_str().unwrap();
    assert!(
        error.contains("typo") && error.contains("traffic.signal_cycle"),
        "{error}"
    );

    let mut other = document("queue");
    other["scenario"]["id"] = "late".into();
    other["fleets"][0]["departures"]["end_s"] = 900.into();
    let convert = json!({"simulations": [document("queue"), other]});
    let plan = call(&state, "POST", "/v1/planner/convert", &convert)
        .await
        .json();
    assert_eq!(
        plan["scenarios"][0]["changes"],
        json!([{"id": "simulation", "kind": "simulation",
                "fleets": {"cars": {"departures": {"end_s": 900.0}}}}])
    );
    let request = with(&plan["analyses"][0]["request"], "plan", plan.clone());
    let planned: Value = serde_json::from_str(&run(&state, &request).await).unwrap();
    let direct = run(&state, &json!({"simulation": other})).await;
    let direct: Value = serde_json::from_str(&direct).unwrap();
    assert_eq!(planned["scenarios"][0]["response"]["runs"], direct["runs"]);
}

/// A straight fast road over the grid, with the ids that the planner gives
/// its two edges.
fn with_diagonal(mut edges: Vec<DirectedEdge>) -> Vec<DirectedEdge> {
    let (from, to) = (12, 17);
    let length = haversine_meters(6.5, 53.202, 6.505, 53.202).round() as u32;
    for (from, to) in [(from, to), (to, from)] {
        let mut road = edge(edges.len() as u32, from, to, 900, length);
        road.source_direction = if from < to { 1 } else { -1 };
        road.road_class = RoadClass::Primary;
        road.max_speed_kph = Some(70.0);
        edges.push(road);
    }
    edges
}

/// Both engines run on the streets of a scenario: a new one is used, a
/// removed one is not, and the agents move as on a dataset with the change.
#[tokio::test(flavor = "multi_thread")]
async fn simulations_use_new_streets_and_leave_removed_ones() {
    let state = api(&grid(), Vec::new());
    let rebuilt = api(&with_diagonal(grid()), Vec::new());
    let first_new = grid().len() as u64;
    let road = json!({"kind": "network_edit", "operations": [{
        "id": "road", "op": "add_edge", "points": [{"node": 12}, {"node": 17}],
        "structure": "bridge", "set": {"highway": "primary", "max_speed_kph": 70}
    }]});
    let middle = (0..first_new as usize).filter(|&edge| grid()[edge].source_way_id == 102);
    let middle = middle.collect::<Vec<_>>();
    // One direction for each pair of opposite edges.
    let delete = middle.iter().step_by(2);
    let delete = delete.map(|edge| json!({"op": "delete_edge", "edge": edge}));
    let removed = json!({"kind": "network_edit", "operations": delete.collect::<Vec<_>>()});
    // Nobody takes a detour over this one.
    let lane = json!({"kind": "network_edit", "operations": [{
        "op": "add_edge", "points": [{"node": 0}, [6.501, 53.199], {"node": 2}],
        "set": {"highway": "service", "max_speed_kph": 5}
    }]});
    for engine in ["tick", "queue"] {
        let scenario = json!({"id": "road", "changes": [road]});
        let request = json!({"simulation": document(engine), "scenario": scenario});
        let planned = trajectories(&state, &request).await;
        let expected = trajectories(&rebuilt, &json!({"scenario": document(engine)})).await;
        assert!(planned == expected, "{engine}: as on a rebuilt dataset");

        let plan = json!({"id": "p", "scenarios": [
            scenario,
            {"id": "removed", "changes": [removed]},
            {"id": "lane", "changes": [lane]},
        ]});
        let request = json!({"simulation": document(engine), "seeds": 2, "plan": plan});
        let result: Value = serde_json::from_str(&run(&state, &request).await).unwrap();
        let edges = |scenario: usize, state: &str| {
            let items = result["scenarios"][scenario]["edges"]["items"].as_array();
            let items = items.unwrap_or_else(|| panic!("{result}")).iter();
            let items = items.filter(|item| item["state"] == state);
            let ids = items.map(|item| item["key"]["edge_id"].as_u64().unwrap());
            ids.collect::<Vec<_>>()
        };
        // Links have one id on both sides, so only new ones are gained.
        assert_eq!(edges(0, "gained"), [first_new], "{engine}");
        assert!(edges(0, "lost").len() >= 5, "{engine}");
        let lost = edges(1, "lost");
        assert!(!lost.is_empty() && edges(1, "gained").len() > 1, "{engine}");
        assert!(lost.iter().all(|edge| middle.contains(&(*edge as usize))));
        let after = &result["scenarios"][1]["response"]["runs"][0]["edges"]["edge_id"];
        let used = after
            .as_array()
            .unwrap()
            .iter()
            .map(|id| id.as_u64().unwrap() as usize);
        assert_eq!(used.filter(|edge| middle.contains(edge)).count(), 0);
        for figure in ["difference", "edges"] {
            let unused = &result["scenarios"][2][figure];
            assert_eq!(unused["changed"], 0, "{engine}: {unused}");
            assert_eq!((&unused["gained"], &unused["lost"]), (&json!(0), &json!(0)));
        }
    }
}

/// A signal at a junction that an edit makes stops the traffic there.
#[tokio::test(flavor = "multi_thread")]
async fn a_signal_at_a_new_junction_delays_a_simulation() {
    let state = api(&grid(), Vec::new());
    let edge = (0..).find(|&edge| grid()[edge].from.0 == 14 && grid()[edge].to.0 == 15);
    let edit = json!({"kind": "network_edit", "operations": [
        {"id": "cut", "op": "split_edge", "edge": edge, "share": 0.5},
        {"op": "add_edge", "points": [{"ref": "cut"}, {"node": 21}], "set": {"highway": "residential"}},
    ]});
    let signal = json!({"kind": "signals", "where": {"nodes": ["cut"]}, "control": "signals",
                        "plan": {"cycle_s": 120, "green_share": 0.1}});
    for engine in ["tick", "queue"] {
        let plan = json!({"id": "p", "scenarios": [
            {"id": "junction", "changes": [edit]},
            {"id": "signal", "changes": [edit, signal]},
        ]});
        let request = json!({"simulation": document(engine), "plan": plan});
        let result: Value = serde_json::from_str(&run(&state, &request).await).unwrap();
        let travel = result["indicators"].as_array().unwrap().iter();
        let travel = travel
            .clone()
            .find(|one| one["name"] == "mean_travel_time_s");
        let values = &travel.unwrap()["values"];
        let [junction, signal] = [0, 1].map(|index| values[index]["value"].as_f64().unwrap());
        assert!(signal > junction + 2.0, "{engine}: {junction} and {signal}");
    }
}

/// A simulation in a plan gives the report and the exports of the other
/// analyses: its label, the indicators with their spread, and the links on
/// the map, also the links of a new street.
#[tokio::test(flavor = "multi_thread")]
async fn a_simulation_gives_the_report_and_exports_of_a_plan() {
    let edges = with_signals();
    let state = api(&edges, Vec::new());
    let bypass = json!({"kind": "network_edit", "operations": [{
        "id": "bypass", "op": "add_edge", "points": [[6.5, 53.202], [6.5025, 53.2035], [6.505, 53.202]],
        "set": {"highway": "primary", "max_speed_kph": 90}
    }]});
    let closure = json!({"kind": "close", "where": {"features": [102]}});
    let plan = json!({"id": "peak", "scenarios": [
        {"id": "bypass", "label": "New bypass", "changes": [closure, bypass]},
    ], "analyses": [{
        "id": "sim", "label": "Evening peak", "analysis": "simulation/run",
        "request": {"simulation": document("queue"), "seeds": 3},
    }]});
    let started = call(&state, "POST", "/v1/plans/run", &json!({"plan": plan})).await;
    let started = started.json();
    assert_eq!(finished(&state, &started).await["state"], "done");
    let run_path = format!("/v1/plans/runs/{}", started["run_id"].as_str().unwrap());
    let get = |path: String| {
        let state = state.clone();
        async move {
            let answer = call(&state, "GET", &path, &Value::Null).await;
            assert_eq!(answer.status, StatusCode::OK, "{path}");
            answer.body
        }
    };

    let result: Value = serde_json::from_slice(&get(format!("{run_path}/sim")).await).unwrap();
    assert_eq!(result["plan"]["analysis_label"], "Evening peak");
    let indicators = result["indicators"].as_array().unwrap();
    let names = indicators
        .iter()
        .map(|found| found["name"].as_str().unwrap());
    let names = names.collect::<Vec<_>>();
    for (name, _, _) in netweevil_scenario::weighted::reserved::SIMULATION_INDICATORS {
        if ![
            "agents_never_departed",
            "dispatch_failed",
            "total_reroutes",
            "fuel_l",
        ]
        .contains(name)
        {
            assert!(names.contains(name), "{name} in {names:?}");
        }
    }
    let speed = indicators
        .iter()
        .find(|i| i["name"] == "mean_link_speed_kph")
        .unwrap();
    assert!(speed["baseline"].as_f64().unwrap() > 0.0);
    let spread = result["spread"].as_array().unwrap();
    assert!(
        spread
            .iter()
            .any(|found| found["name"] == "mean_link_speed_kph")
    );
    assert_eq!(spread[0]["seeds"], 3);

    let links = &result["scenarios"][0]["edges"];
    let items = links["items"].as_array().unwrap();
    let base_edges = edges.len() as u64;
    let new = items.iter().find(|item| {
        item["state"] == "gained" && item["key"]["edge_id"].as_u64().unwrap() >= base_edges
    });
    let new = new.unwrap_or_else(|| panic!("no new link in {links}"));
    assert_eq!(new["geometry"]["type"], "LineString", "{new}");
    let lost = items.iter().find(|item| item["state"] == "lost").unwrap();
    assert_eq!(lost["geometry"]["type"], "LineString");

    let page = String::from_utf8(get(format!("{run_path}?format=html")).await).unwrap();
    assert!(
        page.contains("Analysis: Evening peak"),
        "the label, not the endpoint"
    );
    assert!(page.contains("Spread over 3 seeds"));
    assert!(page.contains("New bypass, links"));
    let table = get(format!("{run_path}/sim?format=csv&table=indicators")).await;
    let table = String::from_utf8(table).unwrap();
    assert!(
        table
            .lines()
            .next()
            .unwrap()
            .ends_with("p_value,significant"),
        "{table}"
    );
    let table = String::from_utf8(get(format!("{run_path}/sim?format=csv")).await).unwrap();
    assert!(table.starts_with("scenario,state,list,"), "{table}");
    assert!(table.contains(",edges,"));
    let collection = get(format!("{run_path}/sim?format=geojson")).await;
    let collection: Value = serde_json::from_slice(&collection).unwrap();
    assert!(collection["spread"].is_array());
    let features = collection["features"].as_array().unwrap();
    assert!(
        features
            .iter()
            .any(|f| f["properties"]["list"] == "edges" && f["geometry"].is_object())
    );
    for format in ["gpkg", "parquet", "arrow"] {
        assert!(
            !get(format!("{run_path}/sim?format={format}"))
                .await
                .is_empty()
        );
    }
}
