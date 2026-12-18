use std::fs;

use netweevil_query::{OdBlock, OdPairsDocument, OdResult};
use serde_json::json;

use crate::output::{OdCsvStream, write_od_result};
use crate::test_support::TempFile;

#[test]
fn block_wise_od_csv_holds_the_rows_of_the_one_piece_file() {
    let pair = |index: usize| {
        json!({
            "pair_id": format!("pair_{index}"),
            "origin": {"id": format!("o{index}"), "lon": 6.0, "lat": 53.0},
            "destination": {"id": format!("d{index}"), "lon": 6.2, "lat": 53.2}
        })
    };
    let request: OdPairsDocument =
        serde_json::from_value(json!({"pairs": (0..4).map(pair).collect::<Vec<_>>()})).unwrap();
    let row = |index: usize| {
        if index == 2 {
            json!({
                "pair_id": "pair_2", "origin_id": "o2", "destination_id": "d2",
                "status": "failed", "outcome": "unreachable", "error": "no path"
            })
        } else {
            json!({
                "pair_id": format!("pair_{index}"), "origin_id": format!("o{index}"),
                "destination_id": format!("d{index}"), "status": "succeeded",
                "total_distance_m": 1000 + index, "total_travel_time_s": 120.0,
                "total_generalized_cost": 120.0, "components": {"Slope Cost": 3.5}
            })
        }
    };
    let result: OdResult = serde_json::from_value(json!({
        "pair_count": 4, "succeeded_count": 3, "failed_count": 1,
        "pairs": (0..4).map(row).collect::<Vec<_>>()
    }))
    .unwrap();
    let whole = TempFile::new("od-whole.csv");
    write_od_result(&whole, &request, &result).unwrap();
    let whole = fs::read_to_string(&whole).unwrap();

    // Blocks out of request order, the unrouted pair first.
    let streamed = TempFile::new("od-blocks.csv");
    let mut stream = OdCsvStream::create(&streamed, &request).unwrap();
    for indices in [vec![2], vec![3, 0], vec![1]] {
        stream
            .write_block(OdBlock {
                pairs: indices
                    .iter()
                    .map(|&index| result.pairs[index].clone())
                    .collect(),
                pair_indices: indices,
            })
            .unwrap();
    }
    stream.finish().unwrap();
    let streamed = fs::read_to_string(&streamed).unwrap();

    let sorted = |text: &str| {
        let mut lines = text.lines().skip(1).map(str::to_string).collect::<Vec<_>>();
        lines.sort_unstable();
        lines
    };
    assert_eq!(streamed.lines().next(), whole.lines().next());
    assert!(streamed.lines().nth(1).unwrap().starts_with("pair_2,"));
    assert_eq!(sorted(&streamed), sorted(&whole));

    // A block that names a pair outside the request is refused.
    let mut stream = OdCsvStream::create(TempFile::new("od-bad.csv"), &request).unwrap();
    let error = stream
        .write_block(OdBlock {
            pair_indices: vec![9],
            pairs: vec![result.pairs[0].clone()],
        })
        .unwrap_err();
    assert!(error.to_string().contains("outside the request"));
}

#[test]
fn writes_od_components_across_tabular_formats() {
    let request: OdPairsDocument = serde_json::from_value(json!({"pairs": [{
        "pair_id": "pair_1",
        "origin": {"id": "origin", "lon": 6.0, "lat": 53.0},
        "destination": {"id": "destination", "lon": 6.2, "lat": 53.2}
    }]}))
    .unwrap();
    let result: OdResult = serde_json::from_value(json!({
        "pair_count": 1, "succeeded_count": 1, "failed_count": 0,
        "pairs": [{
            "pair_id": "pair_1", "origin_id": "origin", "destination_id": "destination",
            "status": "succeeded", "origin_component_id": 0, "destination_component_id": 0,
            "origin_snap_distance_m": 1.0, "destination_snap_distance_m": 2.0,
            "total_distance_m": 1000, "total_travel_time_s": 120.0, "total_generalized_cost": 120.0,
            "components": {"Slope Cost": 3.5},
            "illegal_movement_penalty_s": 0.0, "illegal_movement_penalty_cost": 0.0,
            "geometry": [[6.0, 53.0, 12.0], [6.1, 53.1, 15.0], [6.2, 53.2, 18.0]]
        }]
    }))
    .unwrap();

    let csv = TempFile::new("od.csv");
    write_od_result(&csv, &request, &result).expect("csv written");
    let raw = fs::read_to_string(&csv).expect("csv readable");
    let header = raw.lines().next().unwrap();
    assert!(header.contains("outcome"));
    assert!(header.contains("diagnostics_json"));
    assert!(header.contains("component_slope_cost"));
    let row = raw.lines().nth(1).unwrap();
    assert!(row.ends_with(",3.5"));
    assert!(row.contains("legal"));
    assert!(row.contains("LINESTRING Z(6 53 12, 6.1 53.1 15, 6.2 53.2 18)"));

    for name in [
        "od-components.gpkg",
        "od-components.parquet",
        "od-components.geoparquet",
    ] {
        write_od_result(TempFile::new(name), &request, &result)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }

    let geojson_path = TempFile::new("od-components.geojson");
    write_od_result(&geojson_path, &request, &result).expect("OD GeoJSON written");
    let geojson = fs::read_to_string(&geojson_path).expect("OD GeoJSON readable");
    assert!(geojson.contains("\"components\""));
    assert!(geojson.contains("\"Slope Cost\": 3.5"));
}
