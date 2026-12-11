//! The MCP tools against the real REST router. `crates/mcp` tests the
//! protocol on a stand-in router; these tests catch a tool whose request or
//! reading of the response does not fit the handlers.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use netweevil_core::*;
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;
use crate::state::test_support::test_runtime;

/// A two-way street of four nodes with about 100 m between them, under the
/// points of `examples/requests/vrp_fixture.json`.
fn street() -> ApiState {
    let edge = |id: u32, from: u32, to: u32| DirectedEdge {
        edge_id: EdgeId(id),
        from: NodeId(from),
        to: NodeId(to),
        source_way_id: i64::from(from.min(to)) + 1,
        length_m: 100,
        ascent_m: 0.0,
        descent_m: 0.0,
        feature_row: NO_FEATURE_ROW,
        source_direction: if from < to { 1 } else { -1 },
        temporal_rule_id: None,
        duration_s: None,
        road_class: RoadClass::Residential,
        surface: SurfaceClass::Asphalt,
        smoothness: Default::default(),
        access_mask: AccessMask::new(AccessMask::CAR),
        is_toll: false,
        max_speed_kph: None,
        lanes: None,
        name_index: None,
        flags: 0,
    };
    let edges = [
        edge(0, 0, 1),
        edge(1, 1, 0),
        edge(2, 1, 2),
        edge(3, 2, 1),
        edge(4, 2, 3),
        edge(5, 3, 2),
    ];
    let topology = TopologyBundle {
        schema_version: 1,
        source_path: "fixture".into(),
        nodes: (0..4)
            .map(|id| TopologyNode::new(6.5 + f64::from(id) * 0.0015, 53.2, 0.0))
            .collect(),
        edge_layers: TopologyEdgeLayers::from_directed_edges(&edges),
        edge_based_topology: EdgeBasedTopology {
            node_first_out: vec![0, 1, 3, 5, 6].into(),
            node_edge_order: vec![0, 1, 2, 3, 4, 5].into(),
            // Straight on, and a U-turn at both ends.
            edge_transition_first_out: vec![0, 1, 2, 3, 4, 5, 6].into(),
            edge_transition_edges: vec![2, 0, 4, 1, 5, 3].into(),
            rows: Default::default(),
        },
        turn_restrictions: vec![],
        names: vec![],
        spatial_index: None,
        node_component_ids: vec![0; 4].into(),
        edge_component_ids: vec![0; 6].into(),
        feature_attributes: Default::default(),
        temporal_rule_sets: vec![],
        elevation: Default::default(),
        regions: Default::default(),
    };
    let mut document = netweevil_profile::load_profile(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../examples/profiles/car_research_v1.yml"
    ))
    .unwrap();
    // A `generalized_cost` limit is not available with this penalty.
    document.preferences.destination_only_penalty_s = 0.0;
    ApiState::for_test(Arc::new(test_runtime(topology, document)))
}

struct Client {
    server: McpServer,
    state: ApiState,
}

impl Client {
    fn new(allow_write: bool) -> Self {
        let state = street();
        let config = McpConfig {
            allow_write,
            ..McpConfig::default()
        };
        let rest = crate::router(state.clone(), None);
        let server = McpServer::new(rest, state.workspace.paths.clone(), config);
        Self { server, state }
    }

    /// Calls a tool over `/mcp` and returns the whole result.
    async fn call(&self, name: &str, arguments: Value) -> Value {
        let message = json!({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": name, "arguments": arguments},
        });
        let request = Request::post(netweevil_mcp::MCP_HTTP_PATH)
            .header(header::HOST, "localhost")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(Body::from(message.to_string()))
            .unwrap();
        let response = netweevil_mcp::http_router(self.server.clone())
            .oneshot(request)
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        crate::traffic::tests::body(response).await["result"].take()
    }

    /// Calls a tool that must succeed. The result must fit the output
    /// schema of the tool.
    async fn ok(&self, name: &str, arguments: Value) -> Value {
        let mut result = self.call(name, arguments).await;
        assert_eq!(result["isError"], false, "{name}: {result}");
        let out = result["structuredContent"].take();
        assert_eq!(
            self.server.output_problems(name, &out),
            Vec::<String>::new(),
            "{name}: {out}"
        );
        out
    }

    /// Calls a tool that must fail, and returns the message.
    async fn error(&self, name: &str, arguments: Value) -> String {
        let result = self.call(name, arguments).await;
        assert_eq!(result["isError"], true, "{name}: {result}");
        result["content"][0]["text"].as_str().unwrap().to_string()
    }
}

/// The content of result file `index`.
fn file(out: &Value, index: usize) -> Value {
    let path = out["files"][index]["path"].as_str().expect("a result file");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../../examples/requests/vrp_fixture.json"
    ))
    .unwrap()
}

#[tokio::test]
async fn solve_vrp_returns_routes_totals_and_the_full_plan() {
    let client = Client::new(false);
    let out = client
        .ok(
            "solve_vrp",
            json!({"problem": fixture(), "include_geometry": true, "detail": "detailed"}),
        )
        .await;
    // 4 units of demand and 3 in each van.
    assert_eq!(out["vehicles_used"], 2, "{out}");
    assert_eq!(out["vehicles_available"], 2);
    assert_eq!(out["feasible"], true);
    assert_eq!(out["unassigned_count"], 0);
    let routes = out["routes"].as_array().unwrap();
    let mut stops = routes
        .iter()
        .flat_map(|route| route["stops"].as_array().unwrap())
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    stops.sort_unstable();
    assert_eq!(stops, ["far", "mid", "near"]);
    let driven = |key: &str| {
        routes
            .iter()
            .map(|route| route[key].as_f64().unwrap())
            .sum::<f64>()
    };
    assert!(driven("distance_m") > 0.0);
    assert!((out["totals"]["distance_m"].as_f64().unwrap() - driven("distance_m")).abs() < 1.0);
    assert!(routes[0]["timetable"].as_array().unwrap().len() >= 3);

    let plan = file(&out, 0);
    assert_eq!(plan["result"]["routes"].as_array().unwrap().len(), 2);
    let map = file(&out, 1);
    let kinds = map["features"]
        .as_array()
        .unwrap()
        .iter()
        .map(|feature| feature["geometry"]["type"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        kinds.iter().filter(|kind| **kind == "LineString").count(),
        2
    );
}

#[tokio::test]
async fn solve_vrp_names_the_reason_of_an_unassigned_job() {
    let client = Client::new(false);
    let mut problem = fixture();
    problem["jobs"][2]["delivery"] = json!([9]);
    let out = client.ok("solve_vrp", json!({"problem": problem})).await;
    assert_eq!(out["unassigned_count"], 1);
    assert_eq!(out["unassigned"][0]["id"], "far");
    let reason = out["unassigned"][0]["reason"].as_str().unwrap();
    assert!(
        out["summary"].as_str().unwrap().contains(reason),
        "{}",
        out["summary"]
    );

    problem["jobs"][0]["deliverey"] = json!([1]);
    let error = client.error("solve_vrp", json!({"problem": problem})).await;
    assert!(
        error.contains("deliverey") && error.contains("VrpRequest"),
        "{error}"
    );
}

#[tokio::test]
async fn solve_vrp_runs_as_a_job_and_reads_a_file_and_vroom() {
    let client = Client::new(false);
    let path = client.state.workspace.paths.root.join("problem.json");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, fixture().to_string()).unwrap();
    let out = client
        .ok(
            "solve_vrp",
            json!({"problem_file": "problem.json", "wait_seconds": 60}),
        )
        .await;
    assert_eq!(out["vehicles_used"], 2, "{out}");

    // Without waiting the job id comes back; `job_status` has the plan.
    let out = client
        .ok(
            "solve_vrp",
            json!({"problem_file": "problem.json", "wait_seconds": 0}),
        )
        .await;
    let jobs = client.ok("job_status", json!({})).await;
    assert_eq!(jobs["jobs"].as_array().unwrap().len(), 2, "{out}");
    let job_id = jobs["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .find_map(|job| job["job_id"].as_str())
        .unwrap();
    let job = client
        .ok("job_status", json!({"job_id": job_id, "wait_seconds": 60}))
        .await;
    assert_eq!(job["state"], "done");
    assert_eq!(job["result"]["vehicles_used"], 2, "{job}");
    assert!(job["files"][0]["path"].is_string());

    let vroom = json!({
        "vehicles": [{"id": 1, "start": [6.5, 53.2], "end": [6.5, 53.2], "capacity": [4]}],
        "jobs": [
            {"id": 1, "location": [6.5015, 53.2], "delivery": [1]},
            {"id": 2, "location": [6.5045, 53.2], "delivery": [2]}
        ]
    });
    let out = client.ok("solve_vrp", json!({"problem": vroom})).await;
    assert_eq!(out["vehicles_used"], 1, "{out}");
    assert_eq!(out["routes"][0]["stops"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn location_allocation_solves_each_objective() {
    let client = Client::new(false);
    let request = |extra: Value| {
        let mut request = json!({
            "demand": [
                {"lon": 6.5, "lat": 53.2, "id": "west", "weight": 5},
                {"lon": 6.5015, "lat": 53.2, "id": "mid", "weight": 1},
                {"lon": 6.5045, "lat": 53.2, "id": "east", "weight": 2}
            ],
            "candidates": [
                {"lon": 6.5, "lat": 53.2, "id": "a"},
                {"lon": 6.503, "lat": 53.2, "id": "b"},
                {"lon": 6.5045, "lat": 53.2, "id": "c"}
            ]
        });
        request
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        request
    };
    let out = client
        .ok(
            "location_allocation",
            request(
                json!({"objective": "minimize_travel_time", "facilities": 2, "detail": "detailed"}),
            ),
        )
        .await;
    assert_eq!(out["status"], "optimal");
    assert_eq!(out["total_weight"], 8.0);
    assert_eq!(out["sites"][0]["id"], "a", "{out}");
    assert_eq!(out["gap"], 0.0);
    // The file relates each demand point to its site.
    let full = file(&out, 0);
    assert_eq!(full["result"]["demand"][0]["id"], "west", "{full}");
    assert_eq!(
        full["result"]["solution"]["allocation"]
            .as_array()
            .unwrap()
            .len(),
        3
    );

    let out = client
        .ok(
            "location_allocation",
            request(
                json!({"objective": "maximize_coverage", "facilities": 1, "within_minutes": 1}),
            ),
        )
        .await;
    assert!(out["covered_share"].as_f64().unwrap() > 0.6, "{out}");
    client
        .ok(
            "location_allocation",
            request(json!({"objective": "minimize_worst_case", "facilities": 1})),
        )
        .await;
    let out = client
        .ok(
            "location_allocation",
            request(json!({
                "objective": "minimize_facilities", "within_minutes": 10, "coverage_share": 1,
                "existing": [{"lon": 6.5015, "lat": 53.2, "id": "open"}]
            })),
        )
        .await;
    assert_eq!(out["sites"].as_array().unwrap().len(), 1, "{out}");
    assert_eq!(out["sites"][0]["existing"], true);
}

#[tokio::test]
async fn distributed_demand_feeds_location_allocation() {
    let client = Client::new(true);
    let districts = json!({"type": "FeatureCollection", "features": [
        {"type": "Feature", "properties": {"people": 900}, "geometry": {"type": "Polygon", "coordinates": [[[6.499, 53.199], [6.502, 53.199], [6.502, 53.201], [6.499, 53.201], [6.499, 53.199]]]}},
        {"type": "Feature", "properties": {"people": 100}, "geometry": {"type": "Polygon", "coordinates": [[[6.502, 53.199], [6.505, 53.199], [6.505, 53.201], [6.502, 53.201], [6.502, 53.199]]]}}
    ]});
    let csv = client.state.workspace.paths.root.join("buildings.csv");
    std::fs::create_dir_all(csv.parent().unwrap()).unwrap();
    std::fs::write(
        &csv,
        "id,lon,lat,weight\nflat,6.5,53.2,3\nhouse,6.5015,53.2,1\nfarm,6.5045,53.2,1\n",
    )
    .unwrap();
    let out = client
        .ok(
            "distribute_demand",
            json!({"features": districts, "value": "people", "targets_file": "buildings.csv"}),
        )
        .await;
    assert_eq!(out["source_total"], 1000.0);
    assert_eq!(out["output_total"], 1000.0);
    assert_eq!(out["point_count"], 3);
    assert_eq!(out["largest"][0]["id"], "flat", "{out}");
    assert_eq!(out["largest"][0]["weight"], 675.0);

    let chosen = client
        .ok(
            "location_allocation",
            json!({
                "demand_file": out["files"][0]["path"],
                "candidates": [[6.5, 53.2], [6.5045, 53.2]],
                "objective": "minimize_travel_time", "facilities": 1
            }),
        )
        .await;
    assert_eq!(chosen["total_weight"], 1000.0);
    assert_eq!(chosen["sites"][0]["id"], "c1");

    // The same values as a stored cell layer.
    let out = client
        .ok(
            "distribute_demand",
            json!({"features": districts, "value": "people", "resolution": 11,
                   "store_layer": {"layer_id": "people"}}),
        )
        .await;
    assert!(out["cell_count"].as_u64().unwrap() > 1);
    assert_eq!(out["layer_id"], "people");
    let chosen = client
        .ok(
            "location_allocation",
            json!({
                "demand_layer": {"layer_id": "people", "column": "people"},
                "candidate_grid_m": 100, "objective": "minimize_travel_time", "facilities": 1
            }),
        )
        .await;
    assert!(
        (chosen["total_weight"].as_f64().unwrap() - 1000.0).abs() < 1e-6,
        "{chosen}"
    );

    let error = client
        .error(
            "distribute_demand",
            json!({"features": districts, "value": "inhabitants"}),
        )
        .await;
    assert!(error.contains("inhabitants"), "{error}");
}

#[tokio::test]
async fn cost_models_reach_the_route_trip_reach_and_count_tools() {
    let client = Client::new(false);
    let (west, mid, east) = ([6.5, 53.2], [6.5015, 53.2], [6.5045, 53.2]);
    let cost = json!({"optimize": "cheapest", "per_km": 10, "start_fee": 2, "currency": "EUR"});
    let close = |value: &Value, expected: f64| {
        let value = value.as_f64().unwrap_or(f64::NAN);
        assert!((value - expected).abs() < 0.05, "{value} is not {expected}");
    };

    // 300 m at 10 per km and the start fee.
    let direct = client
        .ok(
            "route",
            json!({"origin": west, "destination": east, "cost": cost}),
        )
        .await;
    close(&direct["money"]["total"], 5.0);
    let via = client
        .ok(
            "route",
            json!({"origin": west, "via": [mid], "destination": east, "cost": cost}),
        )
        .await;
    close(&via["money"]["total"], 5.0);
    assert_eq!(via["legs"].as_array().unwrap().len(), 2);

    let trip = client
        .ok(
            "optimize_trip",
            json!({"stops": [west, east, mid], "cost": cost, "detail": "detailed"}),
        )
        .await;
    close(&trip["money"]["total"], 8.0);
    assert_eq!(trip["money"]["currency"], "EUR");
    assert!(trip.get("saved_s").is_none(), "not in seconds: {trip}");
    let plain = client
        .ok(
            "optimize_trip",
            json!({"stops": [west, east, mid], "mode": "fixed_start"}),
        )
        .await;
    assert!(plain.get("money").is_none());
    assert!(plain["saved_s"].is_number());

    let reach = client
        .ok(
            "service_area",
            json!({"origins": [west], "within_money": [1.5, 2.5], "cost": cost}),
        )
        .await;
    assert_eq!(reach["metric"], "money");
    assert_eq!(reach["areas"].as_array().unwrap().len(), 2, "{reach}");
    let reach = client
        .ok(
            "service_area",
            json!({"origins": [west], "within_generalized_cost": [1000]}),
        )
        .await;
    assert_eq!(reach["metric"], "generalized_cost");
    let count = client
        .ok(
            "accessibility",
            json!({"origins": [west], "destinations": [mid, east], "within_generalized_cost": [1000]}),
        )
        .await;
    assert_eq!(count["metric"], "generalized_cost");
    assert_eq!(count["rows"][0]["counts"], json!([2]), "{count}");
    client
        .ok(
            "service_area",
            json!({"origins": [west], "within_meters": [150]}),
        )
        .await;

    let count = client
        .ok(
            "accessibility",
            json!({"origins": [west], "destinations": [mid, east], "within_money": [1.5, 3.5], "cost": cost, "max_snap_distance_m": 20}),
        )
        .await;
    assert_eq!(count["metric"], "money");
    assert_eq!(count["rows"][0]["counts"], json!([1, 2]), "{count}");
    close(&count["rows"][0]["nearest_cost"], 1.0);
    let count = client
        .ok(
            "accessibility",
            json!({"origins": [west], "destinations": [mid, east], "within_minutes": [0.625, 5]}),
        )
        .await;
    // 0.625 minutes is 37.5 s, a limit that is not a whole number.
    assert_ne!(count["rows"][0]["counts"][0], 0, "{count}");
    assert_eq!(count["rows"][0]["counts"][1], 2, "{count}");
    assert!(count["rows"][0]["nearest_duration_s"].is_number());

    for (arguments, words) in [
        (json!({"origins": [west], "within_money": [1]}), "`cost`"),
        (json!({"origins": [west]}), "exactly one"),
        (
            json!({"origins": [west], "within_minutes": [1], "cost": cost}),
            "within_money",
        ),
    ] {
        let error = client.error("service_area", arguments).await;
        assert!(error.contains(words), "{error}");
    }
}

#[tokio::test]
async fn a_read_only_server_does_not_store_a_plan_layer() {
    let client = Client::new(false);
    let body = json!({"request": fixture(), "store_layer": "plan"});
    let error = client.error("solve_vrp", json!({"problem": body})).await;
    assert!(error.contains("store_layer"), "{error}");
    let error = client
        .error(
            "call_api",
            json!({"method": "POST", "path": "/v1/vrp", "body": body}),
        )
        .await;
    assert!(error.contains("--allow-write"), "{error}");
    let layers = client
        .ok("h3_cells", json!({"action": "list_layers"}))
        .await;
    assert_eq!(layers["layers"], json!([]));
}
