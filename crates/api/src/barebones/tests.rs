use axum::Json;
use axum::extract::{Query, State};
use axum::response::IntoResponse;
use serde_json::{Value, json};

use super::*;
use crate::dto::ResponseFormatQuery;
use crate::traffic::tests::{body, state};

async fn full_route(state: &ApiState, destination_lon: f64) -> Value {
    let payload = serde_json::from_value(json!({"request": {
        "route_id": "full",
        "origin": {"id": "o", "lon": 6.0, "lat": 53.0},
        "destination": {"id": "d", "lon": destination_lon, "lat": 53.0},
        "snap": {"max_distance_m": 10},
        "returns": {"geometry": "full"}
    }}))
    .unwrap();
    let response = crate::handlers::route_handler(
        State(state.clone()),
        Query(ResponseFormatQuery { format: None }),
        Json(payload),
    )
    .await
    .unwrap();
    body(response).await
}

async fn barebones(state: &ApiState, payload: Value) -> Value {
    let response = barebones_route_handler(
        State(state.clone()),
        Json(serde_json::from_value(payload).unwrap()),
    )
    .await
    .unwrap();
    body(response.into_response()).await
}

/// The barebones totals equal the summary of `/v1/route`; a static route
/// on a profile with live traffic loaded uses the static engine in both.
#[tokio::test]
async fn barebones_route_equals_the_full_route_summary() {
    let state = state();
    for destination_lon in [6.002, 6.0015] {
        let full = full_route(&state, destination_lon).await;
        let summary = &full["result"]["summary"];
        let lean = barebones(
            &state,
            json!({"request": {
                "origin": [6.0, 53.0],
                "destination": [destination_lon, 53.0],
                "snap_max_distance_m": 10,
                "geometry": "polyline6"
            }}),
        )
        .await;
        assert_eq!(lean["status"], "ok");
        assert_eq!(lean["travel_time_s"], summary["total_travel_time_s"]);
        assert_eq!(lean["distance_m"], summary["total_distance_m"]);
        assert_eq!(lean["generalized_cost"], summary["total_generalized_cost"]);
        let points = full["result"]["geometry"]
            .as_array()
            .unwrap()
            .iter()
            .map(|point| [point[0].as_f64().unwrap(), point[1].as_f64().unwrap()]);
        assert_eq!(
            lean["geometry"],
            netweevil_query::encode_polyline(points, 6).as_str()
        );
    }
}

#[tokio::test]
async fn barebones_batch_reports_statuses_in_pair_order() {
    let state = state();
    let response = barebones_batch_handler(
        State(state.clone()),
        Json(
            serde_json::from_value(json!({"request": {
                "pairs": [[6.0, 53.0, 6.002, 53.0], [6.0, 53.0, 6.5, 53.0], [6.0, 53.0, 6.002, 53.0]],
                "snap_max_distance_m": 10
            }}))
            .unwrap(),
        ),
    )
    .await
    .unwrap();
    let batch = body(response.into_response()).await;
    let single = barebones(
        &state,
        json!({"request": {"origin": [6.0, 53.0], "destination": [6.002, 53.0], "snap_max_distance_m": 10}}),
    )
    .await;
    assert_eq!(batch["status"], json!(["ok", "no_snap", "ok"]));
    assert_eq!(batch["travel_time_s"][0], single["travel_time_s"]);
    assert_eq!(batch["travel_time_s"][1], Value::Null);
    assert_eq!(batch["distance_m"][2], single["distance_m"]);
    assert_eq!(batch["generalized_cost"][2], single["generalized_cost"]);
    assert!(batch.get("geometry").is_none());

    let invalid = barebones_batch_handler(
        State(state),
        Json(
            serde_json::from_value(json!({"request": {"pairs": [[6.0, 91.0, 6.0, 53.0]]}}))
                .unwrap(),
        ),
    )
    .await;
    assert!(invalid.is_err());
}

#[test]
fn barebones_requests_reject_route_request_fields() {
    let parsed = serde_json::from_value::<BarebonesRouteExecutionRequest>(json!({
        "request": {"origin": [6.0, 53.0], "destination": [6.002, 53.0], "departure_time": "2026-10-05T08:00:00Z"}
    }));
    assert!(parsed.is_err());
}
