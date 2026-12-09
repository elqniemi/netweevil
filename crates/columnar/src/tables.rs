//! OD results, service area features, accessibility rows and snapped points
//! as Arrow record batches. Each table is a projection of the result model
//! that the JSON endpoint returns for the same request.

use std::sync::Arc;

use anyhow::{Result, ensure};
use arrow_array::builder::{BinaryBuilder, StringBuilder};
use arrow_array::{ArrayRef, BooleanArray, Float64Array, RecordBatch, UInt32Array, UInt64Array};
use arrow_schema::{DataType, Field, Schema, SchemaRef};
use netweevil_query::{
    AccessibilityResult, AnalysisOutcome, BatchItemStatus, LabeledPoint, OdResult,
    PreparedRoutingEngine, ServiceAreaGeometryType, ServiceAreaResult, ServiceAreaThresholdMetric,
};
use rayon::prelude::*;

use crate::wkb::{geojson_geometry_wkb, linestring_z_wkb};
use crate::{
    META_TABLE, META_TOTAL_ROWS, dictionary_field, geometry_field, status_array,
    validate_coordinate,
};

/// Status labels of OD and accessibility tables, in dictionary order.
pub const BATCH_STATUS_LABELS: [&str; 3] = ["succeeded", "ignored", "failed"];
/// Outcome labels, in dictionary order.
pub const OUTCOME_LABELS: [&str; 4] = ["legal", "degraded", "partial", "unreachable"];
pub const THRESHOLD_METRIC_LABELS: [&str; 4] =
    ["distance_m", "travel_time_s", "money", "generalized_cost"];
pub const SERVICE_AREA_GEOMETRY_LABELS: [&str; 3] = ["network", "polygon", "segment"];

fn batch_status_code(status: BatchItemStatus) -> i8 {
    match status {
        BatchItemStatus::Succeeded => 0,
        BatchItemStatus::Ignored => 1,
        BatchItemStatus::Failed => 2,
    }
}

fn outcome_code(outcome: AnalysisOutcome) -> i8 {
    match outcome {
        AnalysisOutcome::Legal => 0,
        AnalysisOutcome::Degraded => 1,
        AnalysisOutcome::Partial => 2,
        AnalysisOutcome::Unreachable => 3,
    }
}

fn strings<'a>(values: impl Iterator<Item = Option<&'a str>>) -> ArrayRef {
    let mut builder = StringBuilder::new();
    for value in values {
        builder.append_option(value);
    }
    Arc::new(builder.finish())
}

fn table_schema(table: &str, total_rows: usize, fields: Vec<Field>) -> SchemaRef {
    Arc::new(Schema::new_with_metadata(
        fields,
        [
            (META_TABLE.to_string(), table.to_string()),
            (META_TOTAL_ROWS.to_string(), total_rows.to_string()),
        ]
        .into(),
    ))
}

fn nullable(name: &str, data_type: DataType) -> Field {
    Field::new(name, data_type, true)
}

fn required(name: &str, data_type: DataType) -> Field {
    Field::new(name, data_type, false)
}

/// One row per OD pair, in request order. `with_geometry` adds a WKB
/// LineString Z column (longitude, latitude, elevation) for pairs that carry
/// geometry.
pub fn od_batch(result: &OdResult, with_geometry: bool) -> Result<RecordBatch> {
    let pairs = &result.pairs;
    let mut fields = vec![
        required("pair_id", DataType::Utf8),
        required("origin_id", DataType::Utf8),
        required("destination_id", DataType::Utf8),
        dictionary_field("status"),
        dictionary_field("outcome"),
        required("fallback_used", DataType::Boolean),
        nullable("total_travel_time_s", DataType::Float64),
        nullable("total_distance_m", DataType::UInt64),
        nullable("total_generalized_cost", DataType::Float64),
        nullable("origin_snap_distance_m", DataType::Float64),
        nullable("destination_snap_distance_m", DataType::Float64),
        required("violation_count", DataType::UInt32),
        nullable("error", DataType::Utf8),
    ];
    let mut columns: Vec<ArrayRef> = vec![
        strings(pairs.iter().map(|pair| Some(pair.pair_id.as_str()))),
        strings(pairs.iter().map(|pair| Some(pair.origin_id.as_str()))),
        strings(pairs.iter().map(|pair| Some(pair.destination_id.as_str()))),
        status_array(
            pairs.iter().map(|pair| batch_status_code(pair.status)),
            &BATCH_STATUS_LABELS,
        )?,
        status_array(
            pairs.iter().map(|pair| outcome_code(pair.outcome)),
            &OUTCOME_LABELS,
        )?,
        Arc::new(BooleanArray::from_iter(
            pairs.iter().map(|pair| Some(pair.fallback_used)),
        )),
        Arc::new(Float64Array::from_iter(
            pairs.iter().map(|pair| pair.total_travel_time_s),
        )),
        Arc::new(UInt64Array::from_iter(
            pairs.iter().map(|pair| pair.total_distance_m),
        )),
        Arc::new(Float64Array::from_iter(
            pairs.iter().map(|pair| pair.total_generalized_cost),
        )),
        Arc::new(Float64Array::from_iter(
            pairs.iter().map(|pair| pair.origin_snap_distance_m),
        )),
        Arc::new(Float64Array::from_iter(
            pairs.iter().map(|pair| pair.destination_snap_distance_m),
        )),
        Arc::new(UInt32Array::from_iter_values(
            pairs.iter().map(|pair| pair.violation_count as u32),
        )),
        strings(pairs.iter().map(|pair| pair.error.as_deref())),
    ];
    if with_geometry {
        fields.push(geometry_field("geometry"));
        let mut builder = BinaryBuilder::new();
        for pair in pairs {
            match &pair.geometry {
                Some(points) => builder.append_value(linestring_z_wkb(points)),
                None => builder.append_null(),
            }
        }
        columns.push(Arc::new(builder.finish()));
    }
    Ok(RecordBatch::try_new(
        table_schema("od", pairs.len(), fields),
        columns,
    )?)
}

/// One row per service area feature (network, polygon or segment), with the
/// feature geometry as WKB when the result carries geometry.
pub fn service_area_batch(result: &ServiceAreaResult) -> Result<RecordBatch> {
    let features = &result.features;
    let fields = vec![
        nullable("origin_id", DataType::Utf8),
        nullable("threshold_id", DataType::Utf8),
        required("threshold_limit", DataType::Float64),
        dictionary_field("threshold_metric"),
        nullable("band_start_limit", DataType::Float64),
        dictionary_field("geometry_type"),
        required("fallback_used", DataType::Boolean),
        nullable("reachable_network_length_m", DataType::Float64),
        nullable("reachable_edge_count", DataType::UInt64),
        nullable("edge_id", DataType::UInt32),
        nullable("start_cost", DataType::Float64),
        nullable("end_cost", DataType::Float64),
        geometry_field("geometry"),
    ];
    let mut geometry = BinaryBuilder::new();
    for feature in features {
        match &feature.geometry {
            Some(value) if !value.is_null() => {
                geometry.append_value(geojson_geometry_wkb(value)?);
            }
            _ => geometry.append_null(),
        }
    }
    let columns: Vec<ArrayRef> = vec![
        strings(features.iter().map(|feature| feature.origin_id.as_deref())),
        strings(
            features
                .iter()
                .map(|feature| feature.threshold_id.as_deref()),
        ),
        Arc::new(Float64Array::from_iter_values(
            features.iter().map(|feature| feature.threshold_limit),
        )),
        status_array(
            features
                .iter()
                .map(|feature| match feature.threshold_metric {
                    ServiceAreaThresholdMetric::DistanceM => 0,
                    ServiceAreaThresholdMetric::TravelTimeS => 1,
                    ServiceAreaThresholdMetric::Money => 2,
                    ServiceAreaThresholdMetric::GeneralizedCost => 3,
                }),
            &THRESHOLD_METRIC_LABELS,
        )?,
        Arc::new(Float64Array::from_iter(
            features.iter().map(|feature| feature.band_start_limit),
        )),
        status_array(
            features.iter().map(|feature| match feature.geometry_type {
                ServiceAreaGeometryType::Network => 0,
                ServiceAreaGeometryType::Polygon => 1,
                ServiceAreaGeometryType::Segment => 2,
            }),
            &SERVICE_AREA_GEOMETRY_LABELS,
        )?,
        Arc::new(BooleanArray::from_iter(
            features.iter().map(|feature| Some(feature.fallback_used)),
        )),
        Arc::new(Float64Array::from_iter(
            features
                .iter()
                .map(|feature| feature.reachable_network_length_m),
        )),
        Arc::new(UInt64Array::from_iter(
            features.iter().map(|feature| feature.reachable_edge_count),
        )),
        Arc::new(UInt32Array::from_iter(
            features.iter().map(|feature| feature.edge_id),
        )),
        Arc::new(Float64Array::from_iter(
            features.iter().map(|feature| feature.start_cost),
        )),
        Arc::new(Float64Array::from_iter(
            features.iter().map(|feature| feature.end_cost),
        )),
        Arc::new(geometry.finish()),
    ];
    Ok(RecordBatch::try_new(
        table_schema("service_area", features.len(), fields),
        columns,
    )?)
}

/// Column name of an accessibility threshold count.
pub fn accessibility_count_column(threshold_key: &str) -> String {
    format!("count_within_{threshold_key}_s")
}

/// One row per origin and category, with one count column per threshold.
pub fn accessibility_batch(result: &AccessibilityResult) -> Result<RecordBatch> {
    let rows = &result.rows;
    let mut thresholds = rows
        .iter()
        .flat_map(|row| row.counts_within_threshold_s.keys())
        .collect::<Vec<_>>();
    thresholds.sort_unstable();
    thresholds.dedup();
    let mut fields = vec![
        required("origin_id", DataType::Utf8),
        required("category_id", DataType::Utf8),
        dictionary_field("status"),
        required("destination_count", DataType::UInt64),
        required("snapped_destination_count", DataType::UInt64),
        nullable("nearest_destination_id", DataType::Utf8),
        nullable("nearest_travel_time_s", DataType::Float64),
        nullable("origin_snap_distance_m", DataType::Float64),
        nullable("error", DataType::Utf8),
    ];
    let mut columns: Vec<ArrayRef> = vec![
        strings(rows.iter().map(|row| Some(row.origin_id.as_str()))),
        strings(rows.iter().map(|row| Some(row.category_id.as_str()))),
        status_array(
            rows.iter().map(|row| batch_status_code(row.status)),
            &BATCH_STATUS_LABELS,
        )?,
        Arc::new(UInt64Array::from_iter_values(
            rows.iter().map(|row| row.destination_count as u64),
        )),
        Arc::new(UInt64Array::from_iter_values(
            rows.iter().map(|row| row.snapped_destination_count as u64),
        )),
        strings(rows.iter().map(|row| row.nearest_destination_id.as_deref())),
        Arc::new(Float64Array::from_iter(
            rows.iter().map(|row| row.nearest_travel_time_s),
        )),
        Arc::new(Float64Array::from_iter(
            rows.iter().map(|row| row.origin_snap_distance_m),
        )),
        strings(rows.iter().map(|row| row.error.as_deref())),
    ];
    for threshold in thresholds {
        fields.push(nullable(
            &accessibility_count_column(threshold),
            DataType::UInt64,
        ));
        columns.push(Arc::new(UInt64Array::from_iter(rows.iter().map(|row| {
            row.counts_within_threshold_s
                .get(threshold)
                .map(|count| *count as u64)
        }))));
    }
    Ok(RecordBatch::try_new(
        table_schema("accessibility", rows.len(), fields),
        columns,
    )?)
}

/// Snaps `[lon, lat]` points as a route from (`is_origin`) or to them would,
/// in parallel. One row per point: the first snap candidate, or nulls with
/// `snapped = false` when nothing routable lies within `max_distance_m`.
pub fn snap_batch(
    engine: &PreparedRoutingEngine,
    points: &[[f64; 2]],
    max_distance_m: f64,
    is_origin: bool,
) -> Result<RecordBatch> {
    ensure!(
        max_distance_m.is_finite() && max_distance_m >= 0.0,
        "snap_max_distance_m must be a finite non-negative value"
    );
    for (index, &point) in points.iter().enumerate() {
        validate_coordinate(|| format!("points[{index}]"), point)?;
    }
    let snapped = points
        .par_iter()
        .map(|point| {
            engine
                .snap_route_candidates(
                    &LabeledPoint {
                        id: String::new(),
                        lon: point[0],
                        lat: point[1],
                        z: None,
                    },
                    max_distance_m,
                    is_origin,
                )
                .ok()
                .and_then(|candidates| candidates.into_iter().next())
        })
        .collect::<Vec<_>>();
    let fields = vec![
        required("snapped", DataType::Boolean),
        nullable("snapped_lon", DataType::Float64),
        nullable("snapped_lat", DataType::Float64),
        nullable("snap_distance_m", DataType::Float64),
        nullable("node_id", DataType::UInt32),
        nullable("edge_id", DataType::UInt32),
        nullable("edge_fraction", DataType::Float64),
        nullable("component_id", DataType::UInt32),
    ];
    let float = |value: fn(&netweevil_query::SnappedPoint) -> Option<f64>| -> ArrayRef {
        Arc::new(Float64Array::from_iter(
            snapped.iter().map(|point| point.as_ref().and_then(value)),
        ))
    };
    let integer = |value: fn(&netweevil_query::SnappedPoint) -> Option<u32>| -> ArrayRef {
        Arc::new(UInt32Array::from_iter(
            snapped.iter().map(|point| point.as_ref().and_then(value)),
        ))
    };
    let columns: Vec<ArrayRef> = vec![
        Arc::new(BooleanArray::from_iter(
            snapped.iter().map(|point| Some(point.is_some())),
        )),
        float(|point| Some(point.snapped_lon)),
        float(|point| Some(point.snapped_lat)),
        float(|point| Some(point.snap_distance_m)),
        integer(|point| Some(point.snapped_node_id)),
        integer(|point| point.snapped_edge_id),
        float(|point| point.snapped_edge_fraction),
        integer(|point| point.component_id),
    ];
    Ok(RecordBatch::try_new(
        table_schema("snap", points.len(), fields),
        columns,
    )?)
}
