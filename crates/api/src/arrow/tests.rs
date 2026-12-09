use std::time::Duration;

use netweevil_client::Client;
use netweevil_columnar::{
    META_DATASET_ID, META_PROFILE_ID, MatrixMetric, MatrixTableRequest, RecordBatch,
    RouteTableGeometry, decode_ipc_stream,
};
use netweevil_query::EngineMode;
use serde_json::{Value, json};

use crate::state::ApiState;
use crate::traffic::tests::state;

/// Serves `state` on a free local port and returns the base URL.
pub(crate) async fn serve(state: ApiState) -> String {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = crate::router(state, None);
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    format!("http://{address}")
}

/// Runs blocking client code next to the test server.
pub(crate) async fn blocking<T: Send + 'static>(job: impl FnOnce() -> T + Send + 'static) -> T {
    tokio::task::spawn_blocking(job).await.unwrap()
}

fn client(url: &str) -> Client {
    Client::new(url, Some(Duration::from_secs(30))).unwrap()
}

fn post_json(client: &Client, path: &str, body: &Value) -> (u16, Vec<u8>) {
    let reply = client
        .request(
            "POST",
            path,
            Some("application/json"),
            &serde_json::to_vec(body).unwrap(),
        )
        .unwrap();
    (reply.status, reply.body)
}

fn json_result(client: &Client, path: &str, body: &Value) -> Value {
    let (status, bytes) = post_json(client, path, body);
    assert_eq!(status, 200, "{}", String::from_utf8_lossy(&bytes));
    serde_json::from_slice(&bytes).unwrap()
}

const NODES: [[f64; 2]; 3] = [[6.0, 53.0], [6.001, 53.0], [6.002, 53.0]];
const FAR: [f64; 2] = [7.0, 54.0];

fn close(left: f64, right: f64) -> bool {
    (left - right).abs() <= 1e-9 * left.abs().max(right.abs()).max(1.0)
}

#[tokio::test(flavor = "multi_thread")]
async fn arrow_matrix_equals_the_json_matrix() {
    let url = serve(state()).await;
    blocking(move || {
        let client = client(&url);
        let origins = vec![NODES[0], NODES[1], FAR, NODES[2]];
        let destinations = vec![NODES[2], NODES[0], NODES[1]];
        let request = MatrixTableRequest {
            snap_max_distance_m: 10.0,
            ..MatrixTableRequest::new(origins.clone(), destinations.clone())
        };
        // One origin row per record batch.
        let mut progress = Vec::new();
        let table = client
            .matrix(None, &request, Some(1), |done, rows| {
                progress.push((done, rows));
                true
            })
            .unwrap();
        assert_eq!(progress, vec![(1, 4), (2, 4), (3, 4), (4, 4)]);
        assert_eq!((table.rows, table.columns), (4, 3));
        let whole = client.matrix(None, &request, None, |_, _| true).unwrap();
        assert_eq!(whole, table);

        let points = |prefix: &str, points: &[[f64; 2]]| {
            json!({
                "points": points.iter().enumerate().map(|(index, point)| json!({
                    "id": format!("{prefix}{index}"), "lon": point[0], "lat": point[1]
                })).collect::<Vec<_>>(),
                "snap": {"max_distance_m": 10},
                "connectivity": {"disconnected": "ignore_unreachable"}
            })
        };
        let json = json_result(
            &client,
            "/v1/matrix",
            &json!({"request": {
                "origins": points("o", &origins),
                "destinations": points("d", &destinations)
            }}),
        );
        let cells = json["result"]["cells"].as_array().unwrap();
        assert_eq!(cells.len(), 12);
        let time = table.values(MatrixMetric::TravelTimeS).unwrap();
        let distance = table.values(MatrixMetric::DistanceM).unwrap();
        let cost = table.values(MatrixMetric::GeneralizedCost).unwrap();
        let mut reachable = 0;
        for (index, cell) in cells.iter().enumerate() {
            if cell["status"] == "succeeded" {
                reachable += 1;
                assert!(close(
                    time[index],
                    cell["total_travel_time_s"].as_f64().unwrap()
                ));
                assert_eq!(distance[index], cell["total_distance_m"].as_f64().unwrap());
                assert!(close(
                    cost[index],
                    cell["total_generalized_cost"].as_f64().unwrap()
                ));
            } else {
                assert!(time[index].is_infinite(), "cell {index}: {cell}");
            }
        }
        assert!(reachable >= 4, "{reachable} reachable cells");

        // Long layout as CSV and Parquet, and the schema metadata.
        let body = json!({"request": {
            "origins": origins, "destinations": destinations,
            "snap_max_distance_m": 10, "metrics": ["travel_time_s"]
        }});
        let (status, csv) = post_json(&client, "/v1/arrow/matrix?format=csv", &body);
        assert_eq!(status, 200);
        let csv = String::from_utf8(csv).unwrap();
        assert!(csv.starts_with("origin_index,destination_index,travel_time_s\n"));
        assert_eq!(csv.lines().count(), 13);
        let (status, parquet) = post_json(&client, "/v1/arrow/matrix?format=parquet", &body);
        assert_eq!((status, &parquet[..4]), (200, &b"PAR1"[..]));
        let (status, arrow) = post_json(&client, "/v1/arrow/matrix?layout=long", &body);
        assert_eq!(status, 200);
        let (schema, batches) = decode_ipc_stream(arrow.as_slice()).unwrap();
        assert_eq!(schema.metadata()[META_DATASET_ID], "test");
        assert_eq!(schema.metadata()[META_PROFILE_ID], "car_research_v1");
        assert_eq!(batches.iter().map(RecordBatch::num_rows).sum::<usize>(), 12);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn arrow_matrix_errors_and_cancellation() {
    let url = serve(state()).await;
    blocking(move || {
        let client = client(&url);
        let request = MatrixTableRequest {
            snap_max_distance_m: 10.0,
            ..MatrixTableRequest::new(vec![NODES[0], NODES[1], NODES[2]], vec![NODES[2]])
        };
        // The reader stops after the first block; the server stays usable.
        let error = client
            .matrix(None, &request, Some(1), |_, _| false)
            .unwrap_err();
        assert_eq!(error.message, "cancelled");
        assert!(client.matrix(None, &request, Some(1), |_, _| true).is_ok());

        let error = client
            .matrix(Some("missing"), &request, None, |_, _| true)
            .unwrap_err();
        assert_eq!(error.status, Some(404));
        assert!(error.message.contains("unknown profile_id"));

        let mut bad = request.clone();
        bad.origins[1] = [200.0, 0.0];
        let error = client.matrix(None, &bad, None, |_, _| true).unwrap_err();
        assert_eq!(error.status, Some(400));
        assert!(error.message.contains("origins[1]"), "{}", error.message);

        let body = json!({"request": {"origins": [NODES[0]], "destinations": [NODES[1]]}});
        for path in [
            "/v1/arrow/matrix?format=xml",
            "/v1/arrow/matrix?format=csv&layout=dense",
            "/v1/arrow/matrix?layout=wide",
        ] {
            let (status, bytes) = post_json(&client, path, &body);
            assert_eq!(status, 400, "{path}");
            let error: Value = serde_json::from_slice(&bytes).unwrap();
            assert!(error["error"].is_string());
        }
        let (status, _) = post_json(&client, "/v1/arrow/matrix", &json!({"request": {"x": 1}}));
        assert_eq!(status, 400);
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn arrow_routes_equal_the_barebones_batch() {
    let url = serve(state()).await;
    blocking(move || {
        let client = client(&url);
        let pair = |from: [f64; 2], to: [f64; 2]| [from[0], from[1], to[0], to[1]];
        let pairs = vec![
            pair(NODES[0], NODES[2]),
            pair(NODES[1], NODES[2]),
            pair(NODES[0], FAR),
            pair(NODES[2], NODES[0]),
        ];
        let json = json_result(
            &client,
            "/v1/route/barebones/batch",
            &json!({"request": {"pairs": pairs, "snap_max_distance_m": 10, "geometry": "polyline6"}}),
        );

        // Pairs sent as an Arrow table, two per block.
        let (schema, batches) = client
            .routes(
                None,
                EngineMode::Auto,
                &pairs,
                10.0,
                RouteTableGeometry::Polyline6,
                Some(2),
                |_, _| true,
            )
            .unwrap();
        assert_eq!(batches.len(), 2);
        assert_eq!(schema.metadata()[META_PROFILE_ID], "car_research_v1");
        let rows = table_rows(&batches);
        assert_eq!(rows.len(), 4);
        for (index, row) in rows.iter().enumerate() {
            for column in ["status", "travel_time_s", "distance_m", "generalized_cost", "geometry"] {
                assert_eq!(row[column], json[column][index], "pair {index} {column}");
            }
        }
        assert_eq!(rows[0]["status"], "ok");
        assert_eq!(rows[2]["status"], "no_snap");

        // The JSON body of the JSON endpoint is accepted as it is.
        let (status, csv) = post_json(
            &client,
            "/v1/arrow/routes?format=csv",
            &json!({"request": {"pairs": pairs, "snap_max_distance_m": 10}}),
        );
        assert_eq!(status, 200);
        let csv = String::from_utf8(csv).unwrap();
        assert!(csv.starts_with("status,travel_time_s,distance_m,generalized_cost\nok,"));
        assert_eq!(csv.lines().count(), 5);

        // WKB geometry, chosen in the query string.
        let (_, batches) = client
            .routes(None, EngineMode::Auto, &pairs, 10.0, RouteTableGeometry::Wkb, None, |_, _| true)
            .unwrap();
        let geometry = batches[0].column_by_name("geometry").unwrap();
        assert_eq!(geometry.null_count(), 2);

        let error = client
            .routes(None, EngineMode::Auto, &[[0.0, 95.0, 0.0, 0.0]], 10.0, RouteTableGeometry::None, None, |_, _| true)
            .unwrap_err();
        assert_eq!(error.status, Some(400));
    })
    .await;
}

/// The rows of record batches as JSON objects.
fn table_rows(batches: &[RecordBatch]) -> Vec<Value> {
    let mut csv = Vec::new();
    netweevil_columnar::write_csv(&mut csv, batches).unwrap();
    let text = String::from_utf8(csv).unwrap();
    let mut lines = text.lines();
    let header = lines.next().unwrap().split(',').collect::<Vec<_>>();
    lines
        .map(|line| {
            let mut row = serde_json::Map::new();
            for (name, value) in header.iter().zip(line.split(',')) {
                let value = if value.is_empty() {
                    Value::Null
                } else if let Ok(number) = value.parse::<u64>() {
                    json!(number)
                } else if let Ok(number) = value.parse::<f64>() {
                    json!(number)
                } else {
                    json!(value)
                };
                row.insert(name.to_string(), value);
            }
            Value::Object(row)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn arrow_od_service_area_accessibility_and_snap() {
    let url = serve(state()).await;
    blocking(move || {
        let client = client(&url);
        let point = |id: &str, point: [f64; 2]| json!({"id": id, "lon": point[0], "lat": point[1]});
        let od = json!({"request": {
            "pairs": [
                {"pair_id": "a", "origin": point("o0", NODES[0]), "destination": point("d0", NODES[2])},
                {"pair_id": "b", "origin": point("o1", NODES[1]), "destination": point("d1", FAR)}
            ],
            "snap": {"max_distance_m": 10},
            "returns": {"geometry": "full"}
        }});
        let json = json_result(&client, "/v1/od", &od);
        let (schema, batches) = client
            .table("/v1/arrow/od", &serde_json::to_vec(&od).unwrap())
            .unwrap();
        assert_eq!(schema.metadata()["netweevil:table"], "od");
        let rows = table_rows(&batches);
        let pairs = json["result"]["pairs"].as_array().unwrap();
        assert_eq!(rows.len(), pairs.len());
        for (row, pair) in rows.iter().zip(pairs) {
            for column in ["pair_id", "status", "total_travel_time_s", "total_distance_m", "total_generalized_cost"] {
                assert_eq!(row[column], pair[column], "{column}");
            }
        }
        assert!(rows[0]["geometry"].as_str().unwrap().starts_with("01ea030000"));
        assert!(rows[1]["geometry"].is_null());

        // A request the traffic engine answers has no Arrow form.
        let mut timed = od.clone();
        timed["request"]["departure_time"] = json!("2030-01-07T08:00:00+01:00");
        let error = client
            .table("/v1/arrow/od", &serde_json::to_vec(&timed).unwrap())
            .unwrap_err();
        assert_eq!(error.status, Some(400));
        assert!(error.message.contains("traffic"), "{}", error.message);

        let area = json!({"request": {
            "analysis_id": "a",
            "origins": [point("o", NODES[0])],
            "thresholds": [{"limit": 300, "metric": "distance_m"}],
            "snap": {"max_distance_m": 10},
            "output_mode": "network"
        }});
        let json = json_result(&client, "/v1/service-area", &area);
        let (_, batches) = client
            .table("/v1/arrow/service-area", &serde_json::to_vec(&area).unwrap())
            .unwrap();
        let features = json["result"]["features"].as_array().unwrap();
        let rows = table_rows(&batches);
        assert_eq!(rows.len(), features.len());
        assert!(!rows.is_empty());
        assert_eq!(rows[0]["threshold_limit"], features[0]["threshold_limit"]);
        assert_eq!(rows[0]["geometry_type"], features[0]["geometry_type"]);
        assert_eq!(rows[0]["geometry"].is_null(), features[0]["geometry"].is_null());
        let (status, parquet) = post_json(&client, "/v1/arrow/service-area?format=parquet", &area);
        assert_eq!((status, &parquet[..4]), (200, &b"PAR1"[..]));

        let accessibility = json!({"request": {
            "origins": {"points": [point("o0", NODES[0]), point("o1", NODES[1])], "snap": {"max_distance_m": 10}},
            "categories": [{"category_id": "shop", "destinations": {
                "points": [point("s", NODES[2])], "snap": {"max_distance_m": 10}
            }}],
            "thresholds_s": [60, 600],
            "max_travel_time_s": 900
        }});
        let json = json_result(&client, "/v1/accessibility", &accessibility);
        let (schema, batches) = client
            .table("/v1/arrow/accessibility", &serde_json::to_vec(&accessibility).unwrap())
            .unwrap();
        let rows = table_rows(&batches);
        let expected = json["result"]["rows"].as_array().unwrap();
        assert_eq!(rows.len(), expected.len());
        for (row, expected) in rows.iter().zip(expected) {
            assert_eq!(row["origin_id"], expected["origin_id"]);
            assert_eq!(row["nearest_travel_time_s"], expected["nearest_travel_time_s"]);
            for (key, count) in expected["counts_within_threshold_s"].as_object().unwrap() {
                let column = netweevil_columnar::accessibility_count_column(key);
                assert!(schema.field_with_name(&column).is_ok(), "{column}");
                assert_eq!(&row[&column], count);
            }
        }

        let (_, batches) = client
            .table(
                "/v1/arrow/snap",
                &serde_json::to_vec(&json!({"request": {
                    "points": [NODES[1], FAR], "snap_max_distance_m": 10, "direction": "destination"
                }}))
                .unwrap(),
            )
            .unwrap();
        let rows = table_rows(&batches);
        assert_eq!(rows[0]["snapped"], "true");
        assert_eq!(rows[1]["snapped"], "false");
        assert!(rows[1]["snapped_lon"].is_null());
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn embedded_service_answers_like_the_server() {
    let service = crate::embed::Service::for_state(state());
    blocking(move || {
        assert!(service.is_ready());
        assert_eq!(service.dataset_id().as_deref(), Some("test"));
        assert_eq!(service.profile_ids(), vec!["car_research_v1".to_string()]);
        let reply = service
            .request(
                "POST",
                "/v1/route/barebones",
                Some("application/json"),
                serde_json::to_vec(&json!({"request": {
                    "origin": NODES[0], "destination": NODES[2], "snap_max_distance_m": 10
                }}))
                .unwrap(),
            )
            .unwrap();
        assert_eq!(reply.status, 200);
        let route: Value = serde_json::from_slice(&reply.body).unwrap();
        assert_eq!(route["status"], "ok");

        let (engine, profile_id) = service.engine(None).unwrap();
        assert_eq!(profile_id, "car_research_v1");
        let direct = engine
            .execute_barebones_route(
                &serde_json::from_value(json!({
                    "origin": NODES[0], "destination": NODES[2], "snap_max_distance_m": 10
                }))
                .unwrap(),
                EngineMode::Auto,
            )
            .unwrap();
        assert_eq!(json!(direct.travel_time_s), route["travel_time_s"]);

        let request = MatrixTableRequest {
            snap_max_distance_m: 10.0,
            ..MatrixTableRequest::new(vec![NODES[0], NODES[1]], vec![NODES[2]])
        };
        let (plan, dense, _) = service.matrix(None, request, None).unwrap();
        assert_eq!(dense.metadata()[META_DATASET_ID], "test");
        let table = plan.collect().unwrap();
        assert!(close(
            table.values(MatrixMetric::TravelTimeS).unwrap()[0],
            direct.travel_time_s.unwrap()
        ));

        let error = service.engine(Some("missing")).err().unwrap();
        assert_eq!(error.status, 404);
        let error = service.od_table(b"{").err().unwrap();
        assert_eq!(error.status, 400);
        let reply = service
            .request("GET", "/healthz", None, Vec::new())
            .unwrap();
        assert_eq!(reply.status, 200);
    })
    .await;
}
