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
        table: None,
    })
}

fn table_query(format: &str, table: Option<&str>) -> Query<LocationAllocationQuery> {
    Query(LocationAllocationQuery {
        format: Some(format.to_string()),
        scenario: None,
        max_lines: Some(2),
        table: table.map(str::to_string),
    })
}

async fn csv(state: &ApiState, table: Option<&str>, payload: Value) -> String {
    let payload = serde_json::from_value(payload).expect("payload parses");
    let response = location_allocation_handler(
        State(state.clone()),
        table_query("csv", table),
        Json(payload),
    )
    .await
    .unwrap();
    assert_eq!(
        response.headers()[axum::http::header::CONTENT_TYPE],
        "text/csv; charset=utf-8"
    );
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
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

/// Demand and candidates arrive as GeoJSON and CSV, and each table of the
/// solution leaves as GeoJSON and CSV; an exported point table is accepted
/// as input again.
#[tokio::test]
async fn reads_and_writes_interchange_tables() {
    let state = state();
    let mut request = request();
    request["demand"] = json!({"type": "geojson", "columns": {"weight": "people"}, "geojson": {
        "type": "FeatureCollection",
        "features": [
            {"type": "Feature", "id": "a", "properties": {"people": 3.0},
             "geometry": {"type": "Point", "coordinates": [6.0001, 53.0]}},
            {"type": "Feature", "properties": {"id": "b", "people": 1.0},
             "geometry": {"type": "Point", "coordinates": [6.0010, 53.0]}},
            {"type": "Feature", "properties": {"id": "c", "people": 2.0},
             "geometry": {"type": "Point", "coordinates": [6.0019, 53.0]}}
        ]
    }});
    request["candidates"] = json!({
        "type": "csv",
        "csv": "id,wkt,capacity\nwest,POINT (6.0001 53.0),4\neast,POINT (6.0019 53.0),\n"
    });
    let payload = json!({"request": request});
    let reference = post(&state, None, payload.clone()).await.unwrap();
    assert_eq!(reference["result"]["demand_count"], 3);
    assert_eq!(reference["result"]["candidate_count"], 2);
    assert_eq!(reference["result"]["sites"][0]["id"], "west");

    let table = |name: &'static str| {
        let (state, payload) = (state.clone(), payload.clone());
        async move {
            let payload = serde_json::from_value(payload).unwrap();
            let response = location_allocation_handler(
                State(state),
                table_query("geojson", Some(name)),
                Json(payload),
            )
            .await
            .unwrap();
            body(response).await
        }
    };
    let sites = table("sites").await;
    assert_eq!(sites["name"], "sites");
    assert_eq!(sites["features"].as_array().unwrap().len(), 1);
    assert_eq!(sites["features"][0]["geometry"]["type"], "Point");
    assert_eq!(sites["features"][0]["properties"]["id"], "west");
    assert_eq!(sites["features"][0]["properties"]["weight"], 6.0);
    // The heaviest lines within `max_lines`.
    let lines = table("allocation").await;
    let lines = lines["features"].as_array().unwrap();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["geometry"]["type"], "LineString");
    assert_eq!(lines[0]["properties"]["demand_id"], "a");
    assert_eq!(lines[0]["properties"]["mode"], "car");
    let demand = table("demand").await;
    assert_eq!(demand["features"].as_array().unwrap().len(), 3);
    assert_eq!(demand["features"][1]["properties"]["facility_id"], "west");
    let candidates = table("candidates").await;
    assert_eq!(candidates["features"][0]["properties"]["chosen"], true);
    assert_eq!(candidates["features"][1]["properties"]["chosen"], false);
    assert_eq!(candidates["features"][0]["properties"]["capacity"], 4.0);

    let allocation = csv(&state, None, payload.clone()).await;
    assert!(allocation.starts_with("demand_id,demand_lon,demand_lat,weight,facility_id,"));
    assert_eq!(allocation.lines().count(), 4);
    let demand_csv = csv(&state, Some("demand"), payload.clone()).await;
    assert!(demand_csv.starts_with("id,lon,lat,weight,segment,facility_id,"));
    let candidates_csv = csv(&state, Some("candidates"), payload.clone()).await;
    assert!(candidates_csv.starts_with("id,lon,lat,candidate,role,capacity,"));

    // The exported tables are inputs again and give the same solution.
    let mut again = self::request();
    again["demand"] = json!({"type": "csv", "csv": demand_csv});
    again["candidates"] = json!({"type": "geojson", "geojson": candidates});
    let again = post(&state, None, json!({"request": again})).await.unwrap();
    assert_eq!(
        again["result"]["solution"]["chosen"],
        reference["result"]["solution"]["chosen"]
    );
    assert_eq!(
        again["result"]["solution"]["objective"]["value"],
        reference["result"]["solution"]["objective"]["value"]
    );

    for (format, table, message) in [
        ("geojson", Some("streets"), "unknown table"),
        ("json", Some("sites"), "table needs format"),
    ] {
        let error = location_allocation_handler(
            State(state.clone()),
            table_query(format, table),
            Json(serde_json::from_value(payload.clone()).unwrap()),
        )
        .await
        .unwrap_err();
        assert!(format!("{error:?}").contains(message), "{error:?}");
    }
    let mut job = payload.clone();
    job["async"] = json!(true);
    let error = location_allocation_handler(
        State(state.clone()),
        table_query("csv", None),
        Json(serde_json::from_value(job).unwrap()),
    )
    .await
    .unwrap_err();
    assert!(format!("{error:?}").contains("not available with async"));
}

/// `exports` adds tables of the same solution to the JSON response, so a
/// job result holds the map layers and the CSV tables of one solve.
#[tokio::test]
async fn adds_tables_of_the_solution_as_exports() {
    let state = state();
    let response = post(
        &state,
        None,
        json!({"request": request(), "exports": [
            {"format": "geojson", "max_lines": 2},
            {"format": "csv", "table": "sites"},
            {"format": "csv"}
        ]}),
    )
    .await
    .unwrap();
    assert_eq!(response["result"]["demand_count"], 3);
    let exports = response["exports"].as_array().unwrap();
    assert_eq!(exports.len(), 3);
    assert_eq!(exports[0]["format"], "geojson");
    assert_eq!(exports[0]["content"]["type"], "FeatureCollection");
    assert_eq!(exports[1]["table"], "sites");
    assert!(exports[1]["content"].as_str().unwrap().starts_with("id,"));
    assert!(
        exports[2]["content"]
            .as_str()
            .unwrap()
            .starts_with("demand_id,")
    );

    let plain = post(&state, None, json!({"request": request()}))
        .await
        .unwrap();
    assert!(plain.get("exports").is_none());

    let error = post(
        &state,
        Some("geojson"),
        json!({"request": request(), "exports": [{"format": "csv"}]}),
    )
    .await
    .unwrap_err();
    assert!(format!("{error:?}").contains("exports"), "{error:?}");
    let error = post(
        &state,
        None,
        json!({"request": request(), "exports": [{"format": "gpkg"}]}),
    )
    .await
    .unwrap_err();
    assert!(
        format!("{error:?}").contains("unknown export format"),
        "{error:?}"
    );
}
