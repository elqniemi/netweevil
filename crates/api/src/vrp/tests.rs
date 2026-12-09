use axum::Json;
use axum::extract::{Query, State};
use netweevil_h3::{CellLayer, PaintOp, cell_at, parse_resolution};
use serde_json::{Value, json};

use super::*;
use crate::traffic::tests::state;

async fn post(
    state: &ApiState,
    format: Option<&str>,
    payload: Value,
) -> Result<Response, ApiError> {
    let query = Query(VrpQuery {
        format: format.map(str::to_string),
    });
    vrp_handler(State(state.clone()), query, Json(payload)).await
}

async fn text(response: Response) -> (String, String) {
    let content_type = response.headers()[header::CONTENT_TYPE]
        .to_str()
        .unwrap()
        .to_string();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (content_type, String::from_utf8(bytes.to_vec()).unwrap())
}

async fn json_of(state: &ApiState, format: Option<&str>, payload: Value) -> Value {
    let (_, body) = text(post(state, format, payload).await.unwrap()).await;
    serde_json::from_str(&body).unwrap()
}

/// The fixture network is one street that runs east only, so routes are
/// open: they end at their last job.
fn request() -> Value {
    json!({
        "analysis_id": "round",
        "fleet": {
            "depots": [{"id": "hub", "lon": 6.0, "lat": 53.0}],
            "vehicle_types": [{"type_id": "van", "depot": "hub", "count": 1, "capacity": [4],
                               "open_end": true, "cost_model": {"per_km": 2.0, "start_fee": 1.0}}]
        },
        "jobs": [
            {"id": "far", "lon": 6.002, "lat": 53.0, "delivery": [1], "service_s": 30},
            {"id": "near", "lon": 6.001, "lat": 53.0, "delivery": [1], "service_s": 30}
        ],
        "snap_max_distance_m": 20,
        "options": {"seed": 1, "threads": 1, "max_iterations": 50},
        "output": {"geometry": true}
    })
}

#[tokio::test]
async fn plans_on_the_loaded_profile_in_every_format() {
    let state = state();
    let response = json_of(&state, None, json!({"request": request()})).await;
    assert_eq!(response["dataset_id"], "test");
    let result = &response["result"];
    assert_eq!(result["feasible"], true, "{result}");
    assert_eq!(result["jobs"], 2);
    assert_eq!(result["matrices"][0]["cost_model"], true);
    let route = &result["routes"][0];
    let ids: Vec<&str> = route["stops"]
        .as_array()
        .unwrap()
        .iter()
        .map(|stop| stop["id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["hub", "near", "far", ""]);
    assert_eq!(route["distance_m"], 300.0);
    // 2 per km over 300 m and the start fee.
    assert!(
        (route["money"].as_f64().unwrap() - 1.6).abs() < 1e-6,
        "{route}"
    );
    assert_eq!(route["geometry"].as_array().unwrap().len(), 3);
    assert!(route["stops"][2]["arrival_s"].as_f64().unwrap() > 30.0);

    let (content_type, body) = text(
        post(&state, Some("geojson"), json!({"request": request()}))
            .await
            .unwrap(),
    )
    .await;
    assert_eq!(content_type, "application/geo+json");
    let collection: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(collection["type"], "FeatureCollection");
    assert_eq!(collection["dataset_id"], "test");
    assert_eq!(collection["features"][0]["geometry"]["type"], "LineString");

    let (content_type, body) = text(
        post(&state, Some("csv"), json!({"request": request()}))
            .await
            .unwrap(),
    )
    .await;
    assert!(content_type.starts_with("text/csv"));
    assert!(body.starts_with("route,vehicle,vehicle_type,sequence,type,id,"));
    assert_eq!(body.lines().count(), 5);

    let (content_type, body) = text(
        post(&state, Some("sol"), json!({"request": request()}))
            .await
            .unwrap(),
    )
    .await;
    assert!(content_type.starts_with("text/plain"));
    assert!(body.starts_with("Route #1: 2 1\n"), "{body}");

    let vroom = json_of(&state, Some("vroom"), json!({"request": request()})).await;
    assert_eq!(vroom["code"], 0);
    assert_eq!(vroom["routes"][0]["steps"][1]["type"], "job");

    let error = post(&state, Some("xml"), json!({"request": request()}))
        .await
        .unwrap_err();
    assert!(format!("{error:?}").contains("unknown format 'xml'"));
}

#[tokio::test]
async fn takes_a_vroom_problem_bare_or_wrapped() {
    let state = state();
    let problem = json!({
        "vehicles": [{"id": 7, "start": [6.0, 53.0], "capacity": [4]}],
        "jobs": [
            {"id": 11, "location": [6.002, 53.0], "delivery": [1], "service": 30},
            {"id": 12, "location": [6.001, 53.0], "delivery": [1], "service": 30}
        ],
        "options": {"g": true}
    });
    // A bare VROOM body is answered as VROOM answers.
    let solution = json_of(&state, None, problem.clone()).await;
    assert_eq!(solution["code"], 0, "{solution}");
    assert_eq!(solution["summary"]["unassigned"], 0);
    let route = &solution["routes"][0];
    assert_eq!(route["vehicle"], 7);
    assert_eq!(route["distance"], 300);
    assert!(route["geometry"].is_string());
    let steps: Vec<Value> = route["steps"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|step| step["type"] == "job")
        .map(|step| step["id"].clone())
        .collect();
    assert_eq!(steps, [json!(12), json!(11)]);

    // Wrapped, it takes the search options and answers in the native form.
    let mut wrapped = problem;
    wrapped.as_object_mut().unwrap().remove("options");
    let response = json_of(
        &state,
        None,
        json!({"vroom": wrapped, "options": {"max_iterations": 20, "threads": 1},
               "snap_max_distance_m": 20}),
    )
    .await;
    assert_eq!(response["result"]["routes"][0]["vehicle"], "7");
    assert_eq!(response["result"]["routes"][0]["distance_m"], 300.0);

    let error = post(
        &state,
        None,
        json!({"request": request(), "vroom": wrapped}),
    )
    .await
    .unwrap_err();
    assert!(format!("{error:?}").contains("one of `request`"));
    let error = post(
        &state,
        None,
        json!({"request": request(), "options": {"seed": 2}}),
    )
    .await
    .unwrap_err();
    assert!(format!("{error:?}").contains("inside `request`"));
}

#[tokio::test]
async fn reads_jobs_from_a_cell_layer_and_stores_the_plan() {
    let state = state();
    let dir = state.workspace.paths.cell_layers_dir.clone();
    std::fs::create_dir_all(&dir).unwrap();
    let mut layer = CellLayer::new("orders").unwrap();
    let resolution = parse_resolution(12).unwrap();
    for (index, lon) in [6.0008, 6.0019].into_iter().enumerate() {
        let cell = cell_at(lon, 53.0, resolution).unwrap();
        layer
            .paint([cell], "parcels", PaintOp::Set, 1.0 + index as f64)
            .unwrap();
    }
    layer.save(&dir).unwrap();
    let mut request = request();
    request["jobs"] = json!([]);
    request["job_layers"] = json!([{"layer_id": "orders", "column": "parcels"}]);
    request["snap_max_distance_m"] = json!(60);
    let payload = json!({"request": request, "store_layer": "plan"});
    let response = json_of(&state, None, payload.clone()).await;
    assert_eq!(response["result"]["jobs"], 2);
    assert_eq!(response["result"]["feasible"], true, "{response}");
    assert_eq!(response["stored_layer"]["layer_id"], "plan");
    let stored = CellLayer::load(&dir, "plan").unwrap();
    assert_eq!(stored.cells.len(), 2);
    assert!(stored.columns.iter().any(|column| column == "served"));
    // A stored layer is not overwritten silently.
    let error = post(&state, None, payload).await.unwrap_err();
    assert!(format!("{error:?}").contains("replace_layer"));
    // Inline jobs have no cells to store.
    let error = post(
        &state,
        None,
        json!({"request": self::request(), "store_layer": "points"}),
    )
    .await
    .unwrap_err();
    assert!(format!("{error:?}").contains("cell"), "{error:?}");
}

#[tokio::test]
async fn uses_traffic_at_the_departure_time_and_runs_as_a_job() {
    let state = state();
    let mut timed = request();
    timed["departure_time"] = json!("2026-10-05T08:00:00Z");
    let response = json_of(&state, None, json!({"request": timed})).await;
    assert_eq!(response["result"]["feasible"], true);
    assert_eq!(response["result"]["departure_time"], "2026-10-05T08:00:00Z");
    // The fixture has no historical set and no live entries.
    assert!(response["result"]["matrices"][0].get("traffic").is_none());

    let mut broken = request();
    broken["fleet"]["vehicle_types"][0]["profile_id"] = json!("bike");
    let error = post(&state, None, json!({"request": broken}))
        .await
        .unwrap_err();
    assert!(format!("{error:?}").contains("unknown profile_id 'bike'"));

    let started = json_of(
        &state,
        Some("csv"),
        json!({"request": request(), "async": true}),
    )
    .await;
    let job_id = started["job_id"].as_str().unwrap().to_string();
    let record = loop {
        let record = state.workspace.jobs.get(&job_id).unwrap();
        if record.state != crate::jobs::JobState::Running {
            break record;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    };
    let record = serde_json::to_value(record).unwrap();
    assert_eq!(record["state"], "done", "{record}");
    assert_eq!(record["result"]["format"], "csv");
    assert!(
        record["result"]["text"]
            .as_str()
            .unwrap()
            .contains(",near,")
    );
}

/// `exports` adds the other formats of the same plan to the JSON
/// response, so a job result holds every format of one search.
#[tokio::test]
async fn adds_other_formats_of_the_plan_as_exports() {
    let state = state();
    let response = json_of(
        &state,
        None,
        json!({"request": request(), "exports": ["geojson", "csv", "vroom", "sol"]}),
    )
    .await;
    assert_eq!(response["result"]["feasible"], true);
    let exports = &response["exports"];
    assert_eq!(exports["geojson"]["type"], "FeatureCollection");
    assert!(exports["csv"].as_str().unwrap().contains(",near,"));
    assert_eq!(exports["vroom"]["code"], 0);
    assert!(exports["sol"].as_str().unwrap().starts_with("Route #1:"));

    let plain = json_of(&state, None, json!({"request": request()})).await;
    assert!(plain.get("exports").is_none());

    for (format, exports) in [(Some("csv"), json!(["sol"])), (None, json!(["xlsx"]))] {
        let error = post(
            &state,
            format,
            json!({"request": request(), "exports": exports}),
        )
        .await
        .unwrap_err();
        assert!(format!("{error:?}").contains("export"), "{error:?}");
    }
}
