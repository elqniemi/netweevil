use axum::Json;
use axum::extract::{Query, State};
use netweevil_h3::{CellLayer, PaintOp, cell_at, parse_resolution};
use serde_json::{Value, json};

use super::*;
use crate::traffic::tests::{body, state};

fn query(format: Option<&str>) -> Query<LocationAllocationQuery> {
    Query(LocationAllocationQuery {
        format: format.map(str::to_string),
        scenario: None,
        max_lines: None,
    })
}

async fn post(state: &ApiState, format: Option<&str>, payload: Value) -> Result<Value, ApiError> {
    let payload = serde_json::from_value(payload).expect("payload parses");
    let response =
        location_allocation_handler(State(state.clone()), query(format), Json(payload)).await?;
    Ok(body(response).await)
}

fn request() -> Value {
    json!({
        "analysis_id": "depot",
        "demand": {"type": "points", "points": [
            {"id": "a", "lon": 6.0001, "lat": 53.0, "weight": 3.0},
            {"id": "b", "lon": 6.0010, "lat": 53.0, "weight": 1.0},
            {"id": "c", "lon": 6.0019, "lat": 53.0, "weight": 2.0}
        ]},
        "candidates": {"type": "demand"},
        "modes": [{"type": "street", "name": "car", "cutoff_s": 600.0}],
        "problem": {"objective": {"type": "minimize_impedance"}, "facilities": 1}
    })
}

#[tokio::test]
async fn solves_on_the_loaded_profile_as_json_and_geojson() {
    let state = state();
    let response = post(&state, None, json!({"request": request()}))
        .await
        .unwrap();
    assert_eq!(response["dataset_id"], "test");
    let result = &response["result"];
    assert_eq!(result["demand_count"], 3);
    assert_eq!(result["candidate_count"], 3);
    assert_eq!(result["modes"][0]["network"], "street");
    assert!(result["modes"][0]["pairs"].as_u64().unwrap() >= 7);
    assert_eq!(result["sites"].as_array().unwrap().len(), 1);
    assert_eq!(
        result["solution"]["allocation"].as_array().unwrap().len(),
        3
    );
    assert!(response.get("stored_layer").is_none());

    let geojson = post(&state, Some("geojson"), json!({"request": request()}))
        .await
        .unwrap();
    assert_eq!(geojson["type"], "FeatureCollection");
    let features = geojson["features"].as_array().unwrap();
    assert_eq!(features.len(), 4);
    assert_eq!(features[0]["properties"]["kind"], "facility");
    assert_eq!(features[0]["geometry"]["type"], "Point");
    assert_eq!(features[1]["geometry"]["type"], "LineString");
}

#[tokio::test]
async fn reads_and_stores_cell_layers() {
    let state = state();
    let dir = state.workspace.paths.cell_layers_dir.clone();
    std::fs::create_dir_all(&dir).unwrap();
    let mut layer = CellLayer::new("people").unwrap();
    let resolution = parse_resolution(12).unwrap();
    for (index, lon) in [6.0002, 6.0008, 6.0014, 6.0019].into_iter().enumerate() {
        let cell = cell_at(lon, 53.0, resolution).unwrap();
        layer
            .paint([cell], "population", PaintOp::Set, 1.0 + index as f64)
            .unwrap();
    }
    layer.save(&dir).unwrap();
    let mut request = request();
    request["demand"] = json!({"type": "layer", "layer_id": "people", "column": "population"});
    let payload = json!({"request": request, "store_layer": "served"});
    let response = post(&state, None, payload.clone()).await.unwrap();
    assert_eq!(response["result"]["demand_count"], 4);
    assert_eq!(response["stored_layer"]["layer_id"], "served");
    let stored = CellLayer::load(&dir, "served").unwrap();
    assert_eq!(stored.cells.len(), 4);
    assert!(stored.columns.iter().any(|column| column == "facility"));
    // A stored layer is not overwritten silently.
    let error = post(&state, None, payload).await.unwrap_err();
    assert!(format!("{error:?}").contains("replace_layer"));

    // Inline points have no cells to store.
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
async fn rejects_unknown_modes_and_runs_as_a_job() {
    let state = state();
    let mut broken = request();
    broken["modes"] = json!([{"type": "street", "name": "bike", "profile_id": "bike"}]);
    let error = post(&state, None, json!({"request": broken}))
        .await
        .unwrap_err();
    assert!(format!("{error:?}").contains("unknown profile_id 'bike'"));
    let mut broken = request();
    broken["modes"] = json!([{"type": "transit", "name": "bus", "feed_id": "gone",
                              "datetime": "2026-05-11T08:00:00"}]);
    let error = post(&state, None, json!({"request": broken}))
        .await
        .unwrap_err();
    assert!(format!("{error:?}").contains("transit feed 'gone' is not loaded"));

    let started = post(&state, None, json!({"request": request(), "async": true}))
        .await
        .unwrap();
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
    assert_eq!(record["result"]["result"]["demand_count"], 3);
}
