use std::fs;

use netweevil_query::{MatrixBlock, MatrixResult, PointSetDocument};
use serde_json::json;

use crate::output::{MatrixCsvStream, write_matrix_result};
use crate::test_support::TempFile;

fn points(prefix: &str, count: usize) -> PointSetDocument {
    serde_json::from_value(json!({
        "points": (0..count).map(|index| json!({
            "id": format!("{prefix}{index}"), "lon": 6.0 + index as f64 / 10.0, "lat": 53.0
        })).collect::<Vec<_>>()
    }))
    .unwrap()
}

/// A 2 x 3 matrix: the first origin reaches nothing, the second every
/// destination, with one cost component.
fn matrix() -> MatrixResult {
    let cell = |origin: usize, destination: usize| {
        if origin == 0 {
            json!({
                "origin_id": format!("o{origin}"), "destination_id": format!("d{destination}"),
                "status": "failed", "outcome": "unreachable", "error": "no path, at all"
            })
        } else {
            json!({
                "origin_id": format!("o{origin}"), "destination_id": format!("d{destination}"),
                "status": "succeeded", "total_distance_m": 1000 * (destination + 1),
                "total_travel_time_s": 60.5, "total_generalized_cost": 61.0,
                "components": {"Slope Cost": 0.5 + destination as f64},
                "geometry": [[6.0, 53.0, 1.0], [6.1, 53.0, 2.0]]
            })
        }
    };
    serde_json::from_value(json!({
        "origin_count": 2, "destination_count": 3, "cell_count": 6,
        "succeeded_count": 3, "failed_count": 3,
        "cells": (0..2).flat_map(|origin| (0..3).map(move |destination| (origin, destination)))
            .map(|(origin, destination)| cell(origin, destination)).collect::<Vec<_>>()
    }))
    .unwrap()
}

fn sorted_lines(text: &str) -> Vec<&str> {
    let mut lines = text.lines().skip(1).collect::<Vec<_>>();
    lines.sort_unstable();
    lines
}

#[test]
fn block_wise_matrix_csv_holds_the_rows_of_the_one_piece_file() {
    let (origins, destinations) = (points("o", 2), points("d", 3));
    let result = matrix();
    let whole = TempFile::new("matrix-whole.csv");
    write_matrix_result(&whole, &origins, &destinations, &result).unwrap();
    let whole = fs::read_to_string(&whole).unwrap();

    // Blocks in tile order: the unrouted row first, then columns out of
    // request order.
    let block = |rows: &[usize], columns: &[usize]| MatrixBlock {
        origin_indices: rows.to_vec(),
        destination_indices: columns.to_vec(),
        cells: rows
            .iter()
            .flat_map(|&row| columns.iter().map(move |&column| row * 3 + column))
            .map(|index| result.cells[index].clone())
            .collect(),
    };
    let streamed = TempFile::new("matrix-blocks.csv");
    let mut stream = MatrixCsvStream::create(&streamed, &origins, &destinations).unwrap();
    for (rows, columns) in [
        (&[0][..], &[2, 0][..]),
        (&[0], &[1]),
        (&[1], &[2, 0]),
        (&[1], &[1]),
    ] {
        stream.write_block(block(rows, columns)).unwrap();
    }
    stream.finish().unwrap();
    let streamed = fs::read_to_string(&streamed).unwrap();

    // The header waits for the first routed cell, which names the
    // component column; the rows held until then come first.
    assert_eq!(streamed.lines().next(), whole.lines().next());
    assert!(
        streamed
            .lines()
            .next()
            .unwrap()
            .ends_with(",component_slope_cost")
    );
    assert!(streamed.lines().nth(1).unwrap().starts_with("o0,d2,"));
    assert_eq!(sorted_lines(&streamed), sorted_lines(&whole));
    assert_eq!(streamed.lines().count(), 7);
}

#[test]
fn block_wise_matrix_csv_without_a_routed_cell_has_the_fixed_columns() {
    let (origins, destinations) = (points("o", 1), points("d", 3));
    let result = matrix();
    let only_failed = MatrixResult {
        cells: result.cells[..3].to_vec(),
        ..result
    };
    let whole = TempFile::new("matrix-failed-whole.csv");
    write_matrix_result(&whole, &origins, &destinations, &only_failed).unwrap();
    let streamed = TempFile::new("matrix-failed-blocks.csv");
    let mut stream = MatrixCsvStream::create(&streamed, &origins, &destinations).unwrap();
    stream
        .write_block(MatrixBlock {
            origin_indices: vec![0],
            destination_indices: vec![0, 1, 2],
            cells: only_failed.cells.clone(),
        })
        .unwrap();
    stream.finish().unwrap();
    assert_eq!(
        fs::read_to_string(&streamed).unwrap(),
        fs::read_to_string(&whole).unwrap()
    );

    // A block that names a point outside the request is refused.
    let mut stream =
        MatrixCsvStream::create(TempFile::new("matrix-bad.csv"), &origins, &destinations).unwrap();
    let error = stream
        .write_block(MatrixBlock {
            origin_indices: vec![4],
            destination_indices: vec![0],
            cells: only_failed.cells[..1].to_vec(),
        })
        .unwrap_err();
    assert!(error.to_string().contains("outside the request"));
}
