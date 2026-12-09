use std::sync::Arc;

use arrow_array::cast::AsArray;
use arrow_array::types::{Float64Type, Int8Type, UInt64Type};
use arrow_array::{Array, RecordBatch};
use netweevil_query::testing::{accelerated_engine, edge, metrics, topology};
use netweevil_query::{
    BarebonesBatchRequest, BarebonesGeometry, BatchItemStatus, EngineMode, LabeledPoint, OdPair,
    OdPairsDocument, PointSetDocument, PreparedRoutingEngine, ServiceAreaRequest,
};
use serde_json::json;

use crate::*;

const GRID: u32 = 7;
const STEP: f64 = 0.001;

/// A 7x7 street grid. The western column runs north only and the eastern
/// one south only, so direction matters.
fn grid_engine() -> Arc<PreparedRoutingEngine> {
    let nodes = (0..GRID * GRID)
        .map(|id| {
            (
                6.0 + f64::from(id % GRID) * STEP,
                53.0 + f64::from(id / GRID) * STEP,
            )
        })
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    let mut costs = Vec::new();
    let mut way = 100;
    for id in 0..GRID * GRID {
        let column = id % GRID;
        if column + 1 < GRID {
            for (from, to) in [(id, id + 1), (id + 1, id)] {
                edges.push(edge(edges.len() as u32, from, to, way, 70));
                costs.push(20.0 + f64::from(id % 3));
            }
            way += 1;
        }
        if id / GRID + 1 < GRID {
            let north = id + GRID;
            if column != GRID - 1 {
                edges.push(edge(edges.len() as u32, id, north, way, 110));
                costs.push(30.0);
            }
            if column != 0 {
                edges.push(edge(edges.len() as u32, north, id, way, 110));
                costs.push(31.0);
            }
            way += 1;
        }
    }
    Arc::new(accelerated_engine(
        topology(&nodes, &edges),
        &metrics(&costs),
    ))
}

fn node(id: u32) -> [f64; 2] {
    [
        6.0 + f64::from(id % GRID) * STEP,
        53.0 + f64::from(id / GRID) * STEP,
    ]
}

/// A point more than the snap distance away from the grid.
const FAR: [f64; 2] = [7.5, 54.5];

fn point_set(prefix: &str, points: &[[f64; 2]], snap_max_distance_m: f64) -> PointSetDocument {
    serde_json::from_value(json!({
        "points": points.iter().enumerate().map(|(index, point)| json!({
            "id": format!("{prefix}{index}"), "lon": point[0], "lat": point[1]
        })).collect::<Vec<_>>(),
        "snap": {"max_distance_m": snap_max_distance_m},
    }))
    .unwrap()
}

fn close(left: f64, right: f64) -> bool {
    left == right || (left - right).abs() <= 1e-9 * left.abs().max(right.abs())
}

fn request() -> MatrixTableRequest {
    let origins = vec![
        node(0),
        node(8),
        node(24),
        FAR,
        node(48),
        node(13),
        node(30),
    ];
    let destinations = vec![node(48), node(3), FAR, node(21), node(0)];
    MatrixTableRequest {
        snap_max_distance_m: 50.0,
        ..MatrixTableRequest::new(origins, destinations)
    }
}

#[test]
fn matrix_equals_the_json_matrix_and_blocks_do_not_change_it() {
    let engine = grid_engine();
    let request = request();
    // In one piece (the pairwise kernel serves a matrix this small).
    let single = MatrixPlan::new(Arc::clone(&engine), &request, usize::MAX)
        .unwrap()
        .collect()
        .unwrap();
    assert_eq!((single.rows, single.columns), (7, 5));
    // In blocks of two origin rows from the many-to-many kernel.
    let whole = MatrixPlan::new(Arc::clone(&engine), &request, 10)
        .unwrap()
        .collect()
        .unwrap();
    for ((metric, left), (_, right)) in single.values.iter().zip(&whole.values) {
        for (left, right) in left.iter().zip(right) {
            assert!(close(*left, *right), "{} {left} {right}", metric.name());
        }
    }

    // Two origin rows per block.
    let mut plan = MatrixPlan::new(Arc::clone(&engine), &request, 10).unwrap();
    let schema = plan.schema();
    let mut blocks = Vec::new();
    while let Some(block) = plan.next_block() {
        blocks.push(block.unwrap().into_batch(&schema).unwrap());
    }
    assert_eq!(blocks.len(), 4);
    assert_eq!(plan.completed_rows(), 7);

    // The blocks survive an IPC stream and rebuild the whole matrix.
    let bytes = encode_ipc_stream(&schema, &blocks).unwrap();
    let (decoded_schema, decoded) = decode_ipc_stream(bytes.as_slice()).unwrap();
    let mut rebuilt = MatrixTable::for_schema(&decoded_schema).unwrap();
    for batch in &decoded {
        rebuilt.set_batch(batch).unwrap();
    }
    assert_eq!(rebuilt, whole);

    // Same paths as the JSON matrix; a pair without a path is infinite here
    // and a failed cell without totals there.
    let json = engine
        .execute_matrix(
            &point_set("o", &request.origins, 50.0),
            &point_set("d", &request.destinations, 50.0),
        )
        .unwrap();
    let time = whole.values(MatrixMetric::TravelTimeS).unwrap();
    let distance = whole.values(MatrixMetric::DistanceM).unwrap();
    let cost = whole.values(MatrixMetric::GeneralizedCost).unwrap();
    let mut reachable = 0;
    for (index, cell) in json.cells.iter().enumerate() {
        match cell.status {
            BatchItemStatus::Succeeded => {
                reachable += 1;
                assert!(close(time[index], cell.total_travel_time_s.unwrap()));
                assert_eq!(distance[index], cell.total_distance_m.unwrap() as f64);
                assert!(close(cost[index], cell.total_generalized_cost.unwrap()));
            }
            _ => {
                assert!(time[index].is_infinite());
                assert!(distance[index].is_infinite());
                assert!(cost[index].is_infinite());
            }
        }
    }
    assert_eq!(reachable, 6 * 4);
    assert!(whole.values(MatrixMetric::Money).is_none());
}

#[test]
fn matrix_long_layout_and_exports() {
    let engine = grid_engine();
    let mut request = request();
    request.metrics = vec![MatrixMetric::TravelTimeS];
    let table = MatrixPlan::new(engine, &request, 10)
        .unwrap()
        .collect()
        .unwrap();
    let (schema, batches) = table.long_batches(3).unwrap();
    assert_eq!(batches.len(), 3);
    assert_eq!(batches.iter().map(RecordBatch::num_rows).sum::<usize>(), 35);
    let first = &batches[1];
    assert_eq!(
        first
            .column(0)
            .as_primitive::<arrow_array::types::UInt32Type>()
            .value(0),
        3
    );
    assert_eq!(
        first.column(2).as_primitive::<Float64Type>().value(1),
        table.values(MatrixMetric::TravelTimeS).unwrap()[3 * 5 + 1]
    );

    let mut csv = Vec::new();
    write_csv(&mut csv, &batches).unwrap();
    let csv = String::from_utf8(csv).unwrap();
    assert!(csv.starts_with("origin_index,destination_index,travel_time_s\n"));
    assert_eq!(csv.lines().count(), 36);
    assert!(csv.contains("inf"));

    let mut parquet = Vec::new();
    write_parquet(&mut parquet, &schema, &batches).unwrap();
    assert_eq!(&parquet[..4], b"PAR1");

    // The dense layout has no CSV form.
    let (_, dense) = table.batches(100).unwrap();
    assert!(write_csv(Vec::new(), &dense).is_err());
}

#[test]
fn matrix_requests_are_validated() {
    let engine = grid_engine();
    let plan = |request: &MatrixTableRequest| {
        MatrixPlan::new(Arc::clone(&engine), request, 100)
            .err()
            .map(|error| error.to_string())
    };
    let mut bad = request();
    bad.origins[1] = [181.0, 0.0];
    assert!(plan(&bad).unwrap().contains("origins[1]"));
    let mut bad = request();
    bad.metrics.push(MatrixMetric::Money);
    assert!(plan(&bad).unwrap().contains("cost_model"));
    let mut bad = request();
    bad.destinations.clear();
    assert!(plan(&bad).unwrap().contains("destinations"));
    let parsed: MatrixTableRequest =
        serde_json::from_value(json!({"origins": [[6.0, 53.0]], "destinations": [[6.0, 53.0]]}))
            .unwrap();
    assert_eq!(parsed.metrics.len(), 3);
    assert_eq!(parsed.snap_max_distance_m, 500.0);
    assert!(
        serde_json::from_value::<MatrixTableRequest>(
            json!({"origins": [], "destinations": [], "unknown": 1})
        )
        .is_err()
    );
}

fn pairs() -> Vec<[f64; 4]> {
    let pair = |from: u32, to: u32| {
        let (from, to) = (node(from), node(to));
        [from[0], from[1], to[0], to[1]]
    };
    vec![
        pair(0, 48),
        pair(8, 3),
        [node(0)[0], node(0)[1], FAR[0], FAR[1]],
        pair(24, 24),
        pair(48, 0),
    ]
}

#[test]
fn route_table_equals_the_barebones_batch() {
    let engine = grid_engine();
    let request = BarebonesBatchRequest {
        pairs: pairs(),
        snap_max_distance_m: 50.0,
        geometry: BarebonesGeometry::Polyline6,
    };
    let expected = engine
        .execute_barebones_batch(&request, EngineMode::Auto)
        .unwrap();

    // Two pairs per block, sent through an Arrow pair table first.
    let mut received = Vec::new();
    append_pairs(&pairs_batch(&request.pairs).unwrap(), &mut received).unwrap();
    assert_eq!(received, request.pairs);
    let plan = RoutesPlan::new(
        Arc::clone(&engine),
        EngineMode::Auto,
        BarebonesBatchRequest {
            pairs: received,
            ..request.clone()
        },
        RouteTableGeometry::Polyline6,
        2,
    );
    assert_eq!(plan.schema().metadata()[META_TOTAL_ROWS], "5");
    let (schema, batches) = plan.collect().unwrap();
    assert_eq!(batches.len(), 3);
    let bytes = encode_ipc_stream(&schema, &batches).unwrap();
    let (_, batches) = decode_ipc_stream(bytes.as_slice()).unwrap();

    let mut row = 0;
    for batch in &batches {
        let status = batch.column(0).as_dictionary::<Int8Type>();
        let labels = status.values().as_string::<i32>();
        let time = batch.column(1).as_primitive::<Float64Type>();
        let distance = batch.column(2).as_primitive::<UInt64Type>();
        let cost = batch.column(3).as_primitive::<Float64Type>();
        let geometry = batch.column(4).as_string::<i32>();
        for index in 0..batch.num_rows() {
            let label = labels.value(status.keys().value(index) as usize);
            assert_eq!(
                json!(label),
                serde_json::to_value(expected.status[row]).unwrap()
            );
            let option = |valid: bool, value: f64| valid.then_some(value);
            assert_eq!(
                option(time.is_valid(index), time.value(index)),
                expected.travel_time_s[row]
            );
            assert_eq!(
                distance.is_valid(index).then(|| distance.value(index)),
                expected.distance_m[row]
            );
            assert_eq!(
                option(cost.is_valid(index), cost.value(index)),
                expected.generalized_cost[row]
            );
            assert_eq!(
                geometry
                    .is_valid(index)
                    .then(|| geometry.value(index).to_string()),
                expected.geometry.as_ref().unwrap()[row]
            );
            row += 1;
        }
    }
    assert_eq!(row, 5);
    assert_eq!(
        expected
            .status
            .iter()
            .filter(|status| **status == netweevil_query::BarebonesStatus::Ok)
            .count(),
        4
    );
}

#[test]
fn route_table_geometry_as_wkb_and_parquet() {
    let engine = grid_engine();
    let request = BarebonesBatchRequest {
        pairs: pairs(),
        snap_max_distance_m: 50.0,
        geometry: BarebonesGeometry::None,
    };
    let (schema, batches) = RoutesPlan::new(
        Arc::clone(&engine),
        EngineMode::Auto,
        request.clone(),
        RouteTableGeometry::Wkb,
        100,
    )
    .collect()
    .unwrap();
    assert!(is_geometry_field(
        schema.field_with_name("geometry").unwrap()
    ));
    let geometry = batches[0].column(4).as_binary::<i32>();
    assert!(geometry.is_null(2));
    let wkb = geometry.value(0);
    let points = u32::from_le_bytes(wkb[5..9].try_into().unwrap()) as usize;
    assert!(points >= 2);
    assert_eq!(wkb.len(), 9 + points * 16);
    let first_lon = f64::from_le_bytes(wkb[9..17].try_into().unwrap());
    assert!((first_lon - node(0)[0]).abs() < 1e-6);

    let mut parquet = Vec::new();
    write_parquet(&mut parquet, &schema, &batches).unwrap();
    let text = String::from_utf8_lossy(&parquet);
    assert!(text.contains("primary_column"));

    let mut csv = Vec::new();
    write_csv(&mut csv, &batches).unwrap();
    let csv = String::from_utf8(csv).unwrap();
    assert!(csv.lines().nth(1).unwrap().starts_with("ok,"));
    assert!(csv.lines().nth(1).unwrap().contains(",0102000000"));
    assert!(csv.lines().nth(3).unwrap().starts_with("no_snap,"));

    // An empty request is one empty batch.
    let (_, empty) = RoutesPlan::new(
        engine,
        EngineMode::Auto,
        BarebonesBatchRequest {
            pairs: Vec::new(),
            ..request
        },
        RouteTableGeometry::None,
        100,
    )
    .collect()
    .unwrap();
    assert_eq!(empty.len(), 1);
    assert_eq!(empty[0].num_rows(), 0);
}

#[test]
fn od_table_projects_the_od_result() {
    let engine = grid_engine();
    let labeled = |id: &str, point: [f64; 2]| LabeledPoint {
        id: id.to_string(),
        lon: point[0],
        lat: point[1],
        z: None,
    };
    let mut document: OdPairsDocument = serde_json::from_value(json!({
        "snap": {"max_distance_m": 50},
        "returns": {"geometry": "full"},
        "connectivity": {"disconnected": "ignore_unreachable"}
    }))
    .unwrap();
    document.pairs = vec![
        OdPair {
            pair_id: "a".into(),
            origin: labeled("o0", node(0)),
            destination: labeled("d0", node(48)),
        },
        OdPair {
            pair_id: "b".into(),
            origin: labeled("o1", node(8)),
            destination: labeled("d1", FAR),
        },
    ];
    let result = engine.execute_od(&document).unwrap();
    let batch = od_batch(&result, true).unwrap();
    assert_eq!(batch.num_rows(), 2);
    assert_eq!(batch.column(0).as_string::<i32>().value(1), "b");
    let time = batch
        .column_by_name("total_travel_time_s")
        .unwrap()
        .as_primitive::<Float64Type>();
    assert_eq!(Some(time.value(0)), result.pairs[0].total_travel_time_s);
    assert!(time.is_null(1));
    let status = batch
        .column_by_name("status")
        .unwrap()
        .as_dictionary::<Int8Type>();
    assert_eq!(status.keys().value(0), 0);
    assert_ne!(status.keys().value(1), 0);
    let geometry = batch.column_by_name("geometry").unwrap().as_binary::<i32>();
    let wkb = geometry.value(0);
    assert_eq!(u32::from_le_bytes(wkb[1..5].try_into().unwrap()), 1002);
    assert_eq!(
        u32::from_le_bytes(wkb[5..9].try_into().unwrap()) as usize,
        result.pairs[0].geometry.as_ref().unwrap().len()
    );
    assert!(geometry.is_null(1));
    assert_eq!(od_batch(&result, false).unwrap().num_columns(), 13);
}

#[test]
fn service_area_and_snap_tables() {
    let engine = grid_engine();
    let request: ServiceAreaRequest = serde_json::from_value(json!({
        "analysis_id": "sa",
        "origins": [{"id": "a", "lon": node(24)[0], "lat": node(24)[1]}],
        "thresholds": [{"limit": 60, "metric": "travel_time_s"}, {"limit": 120, "metric": "travel_time_s"}],
        "snap": {"max_distance_m": 50},
        "output_mode": "polygon"
    }))
    .unwrap();
    let result = engine.execute_service_area(&request).unwrap();
    let batch = service_area_batch(&result).unwrap();
    assert_eq!(batch.num_rows(), result.features.len());
    assert!(batch.num_rows() >= 2);
    let geometry = batch.column_by_name("geometry").unwrap().as_binary::<i32>();
    for (index, feature) in result.features.iter().enumerate() {
        assert_eq!(geometry.is_valid(index), feature.geometry.is_some());
        if let Some(value) = &feature.geometry {
            assert_eq!(
                geometry.value(index),
                wkb::geojson_geometry_wkb(value).unwrap()
            );
        }
    }
    let limits = batch
        .column_by_name("threshold_limit")
        .unwrap()
        .as_primitive::<Float64Type>();
    assert_eq!(limits.value(0), result.features[0].threshold_limit);

    let snapped = snap_batch(&engine, &[node(10), FAR], 50.0, true).unwrap();
    let flags = snapped.column(0).as_boolean();
    assert!(flags.value(0) && !flags.value(1));
    let lon = snapped.column(1).as_primitive::<Float64Type>();
    assert!((lon.value(0) - node(10)[0]).abs() < 1e-9);
    assert!(lon.is_null(1));
    assert!(snap_batch(&engine, &[[0.0, 91.0]], 50.0, true).is_err());
}
