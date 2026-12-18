use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use arrow_array::{ArrayRef, BinaryArray, Float64Array, StringArray, UInt64Array};
use arrow_schema::{DataType, Field, Schema};
use netweevil_query::{BatchItemStatus, OdBlock, OdPair, OdPairResult, OdPairsDocument, OdResult};
use serde_json::json;

use super::common::*;
use super::gpkg::*;
use super::write_json;

/// The fixed columns of an OD CSV; one column per cost component follows.
const OD_CSV_COLUMNS: [&str; 26] = [
    "pair_id",
    "origin_id",
    "destination_id",
    "source_lon",
    "source_lat",
    "target_lon",
    "target_lat",
    "status",
    "outcome",
    "fallback_used",
    "origin_component_id",
    "destination_component_id",
    "origin_hop_distance_m",
    "destination_hop_distance_m",
    "origin_snap_distance_m",
    "destination_snap_distance_m",
    "total_distance_m",
    "total_travel_time_s",
    "total_generalized_cost",
    "illegal_movement_penalty_s",
    "illegal_movement_penalty_cost",
    "violation_count",
    "violation_types_json",
    "error",
    "diagnostics_json",
    "geometry_wkt",
];

/// The fixed columns of one pair.
fn od_csv_row(pair: &OdPairResult, request_pair: &OdPair) -> Vec<String> {
    let geometry = od_pair_coords(pair, request_pair);
    vec![
        pair.pair_id.clone(),
        pair.origin_id.clone(),
        pair.destination_id.clone(),
        request_pair.origin.lon.to_string(),
        request_pair.origin.lat.to_string(),
        request_pair.destination.lon.to_string(),
        request_pair.destination.lat.to_string(),
        batch_status_name(pair.status).to_string(),
        outcome_name(pair.outcome).to_string(),
        pair.fallback_used.to_string(),
        optional_string(pair.origin_component_id),
        optional_string(pair.destination_component_id),
        optional_string(pair.origin_hop_distance_m),
        optional_string(pair.destination_hop_distance_m),
        optional_string(pair.origin_snap_distance_m),
        optional_string(pair.destination_snap_distance_m),
        optional_string(pair.total_distance_m),
        optional_string(pair.total_travel_time_s),
        optional_string(pair.total_generalized_cost),
        optional_string(pair.illegal_movement_penalty_s),
        optional_string(pair.illegal_movement_penalty_cost),
        pair.violation_count.to_string(),
        diagnostics_json(&pair.violation_types),
        pair.error.clone().unwrap_or_default(),
        diagnostics_json(&pair.diagnostics),
        linestring_wkt_z(&geometry),
    ]
}

pub(super) fn write_od_csv(
    path: &Path,
    request: &OdPairsDocument,
    result: &OdResult,
) -> Result<()> {
    let component_columns = component_columns(result.pairs.iter().map(|pair| &pair.components));
    let request_lookup: BTreeMap<_, _> = request
        .pairs
        .iter()
        .map(|pair| (pair.pair_id.as_str(), pair))
        .collect();
    let rows = result
        .pairs
        .iter()
        .map(|pair| {
            let request_pair = request_lookup
                .get(pair.pair_id.as_str())
                .with_context(|| format!("OD result references unknown pair '{}'", pair.pair_id))?;
            let mut row = od_csv_row(pair, request_pair);
            row.extend(component_csv_values(&pair.components, &component_columns));
            Ok(row)
        })
        .collect::<Result<Vec<_>>>()?;

    let mut header = OD_CSV_COLUMNS.map(str::to_string).to_vec();
    header.extend(
        component_columns
            .iter()
            .map(|column| column.column_name.clone()),
    );
    write_csv(path, &header, rows)
}

/// Writes an OD batch as CSV block by block, in the columns of the
/// one-piece writer. The rows come in the order of the blocks, not in
/// request order; every row names its pair.
pub struct OdCsvStream<'a> {
    rows: CsvRowStream,
    request: &'a OdPairsDocument,
}

impl<'a> OdCsvStream<'a> {
    pub fn create(path: impl AsRef<Path>, request: &'a OdPairsDocument) -> Result<Self> {
        Ok(Self {
            rows: CsvRowStream::create(path.as_ref(), &OD_CSV_COLUMNS)?,
            request,
        })
    }

    /// Appends the pairs of one block.
    pub fn write_block(&mut self, block: OdBlock) -> Result<()> {
        if block.pair_indices.len() != block.pairs.len() {
            bail!("an OD block does not name every pair it holds");
        }
        for (&index, pair) in block.pair_indices.iter().zip(&block.pairs) {
            let request_pair = self
                .request
                .pairs
                .get(index)
                .context("an OD block names a pair outside the request")?;
            self.rows.push(
                od_csv_row(pair, request_pair),
                &pair.components,
                matches!(pair.status, BatchItemStatus::Succeeded),
                || format!("OD pair {}", pair.pair_id),
            )?;
        }
        Ok(())
    }

    /// Writes what is held and flushes the file.
    pub fn finish(self) -> Result<()> {
        self.rows.finish()
    }
}

pub(super) fn write_od_geojson(
    path: &Path,
    request: &OdPairsDocument,
    result: &OdResult,
) -> Result<()> {
    let request_lookup: BTreeMap<_, _> = request
        .pairs
        .iter()
        .map(|pair| (pair.pair_id.as_str(), pair))
        .collect();
    let features = result
        .pairs
        .iter()
        .map(|pair| {
            let request_pair = request_lookup
                .get(pair.pair_id.as_str())
                .with_context(|| format!("OD result references unknown pair '{}'", pair.pair_id))?;
            let geometry = od_pair_coords(pair, request_pair);
            Ok(json!({
                "type": "Feature",
                "geometry": {
                    "type": "LineString",
                    "coordinates": geometry
                },
                "properties": {
                    "pair_id": pair.pair_id,
                    "origin_id": pair.origin_id,
                    "destination_id": pair.destination_id,
                    "status": batch_status_name(pair.status),
                    "outcome": outcome_name(pair.outcome),
                    "fallback_used": pair.fallback_used,
                    "origin_component_id": pair.origin_component_id,
                    "destination_component_id": pair.destination_component_id,
                    "origin_hop_distance_m": pair.origin_hop_distance_m,
                    "destination_hop_distance_m": pair.destination_hop_distance_m,
                    "origin_snap_distance_m": pair.origin_snap_distance_m,
                    "destination_snap_distance_m": pair.destination_snap_distance_m,
                    "total_distance_m": pair.total_distance_m,
                    "total_travel_time_s": pair.total_travel_time_s,
                    "total_generalized_cost": pair.total_generalized_cost,
                    "components": pair.components,
                    "illegal_movement_penalty_s": pair.illegal_movement_penalty_s,
                    "illegal_movement_penalty_cost": pair.illegal_movement_penalty_cost,
                    "violation_count": pair.violation_count,
                    "violation_types": pair.violation_types,
                    "error": pair.error,
                    "diagnostics": pair.diagnostics,
                }
            }))
        })
        .collect::<Result<Vec<_>>>()?;

    write_json(
        path,
        &json!({
            "type": "FeatureCollection",
            "features": features,
        }),
    )
}

pub(super) fn write_od_gpkg(
    path: &Path,
    request: &OdPairsDocument,
    result: &OdResult,
) -> Result<()> {
    let component_columns = component_columns(result.pairs.iter().map(|pair| &pair.components));
    let request_lookup: BTreeMap<_, _> = request
        .pairs
        .iter()
        .map(|pair| (pair.pair_id.as_str(), pair))
        .collect();
    let extents = result
        .pairs
        .iter()
        .map(|pair| {
            let request_pair = request_lookup
                .get(pair.pair_id.as_str())
                .with_context(|| format!("OD result references unknown pair '{}'", pair.pair_id))?;
            Ok(od_pair_coords(pair, request_pair))
        })
        .collect::<Result<Vec<_>>>()?;

    let mut gpkg = GeoPackageWriter::create(path)?;
    let mut definitions = vec![
        ("pair_id", "TEXT NOT NULL"),
        ("origin_id", "TEXT NOT NULL"),
        ("destination_id", "TEXT NOT NULL"),
        ("source_lon", "REAL NOT NULL"),
        ("source_lat", "REAL NOT NULL"),
        ("target_lon", "REAL NOT NULL"),
        ("target_lat", "REAL NOT NULL"),
        ("status", "TEXT NOT NULL"),
        ("outcome", "TEXT NOT NULL"),
        ("fallback_used", "INTEGER NOT NULL"),
        ("origin_component_id", "INTEGER"),
        ("destination_component_id", "INTEGER"),
        ("origin_hop_distance_m", "REAL"),
        ("destination_hop_distance_m", "REAL"),
        ("origin_snap_distance_m", "REAL"),
        ("destination_snap_distance_m", "REAL"),
        ("total_distance_m", "INTEGER"),
        ("total_travel_time_s", "REAL"),
        ("total_generalized_cost", "REAL"),
        ("illegal_movement_penalty_s", "REAL"),
        ("illegal_movement_penalty_cost", "REAL"),
        ("violation_count", "INTEGER NOT NULL"),
        ("violation_types_json", "TEXT NOT NULL"),
        ("error", "TEXT"),
        ("diagnostics_json", "TEXT NOT NULL"),
    ];
    definitions.extend(
        component_columns
            .iter()
            .map(|column| (column.column_name.as_str(), "REAL")),
    );
    gpkg.create_feature_table_3d(
        "od_pairs",
        &definitions,
        "LINESTRING",
        Some(extent_for_features_z(extents.iter().map(Vec::as_slice))),
    )?;

    for pair in &result.pairs {
        let request_pair = request_lookup
            .get(pair.pair_id.as_str())
            .with_context(|| format!("OD result references unknown pair '{}'", pair.pair_id))?;
        let geometry = od_pair_coords(pair, request_pair);
        let mut fields = vec![
            ("pair_id", SqlValue::Text(pair.pair_id.clone())),
            ("origin_id", SqlValue::Text(pair.origin_id.clone())),
            (
                "destination_id",
                SqlValue::Text(pair.destination_id.clone()),
            ),
            ("source_lon", SqlValue::Real(request_pair.origin.lon)),
            ("source_lat", SqlValue::Real(request_pair.origin.lat)),
            ("target_lon", SqlValue::Real(request_pair.destination.lon)),
            ("target_lat", SqlValue::Real(request_pair.destination.lat)),
            (
                "status",
                SqlValue::Text(batch_status_name(pair.status).to_string()),
            ),
            (
                "outcome",
                SqlValue::Text(outcome_name(pair.outcome).to_string()),
            ),
            (
                "fallback_used",
                SqlValue::Integer(if pair.fallback_used { 1 } else { 0 }),
            ),
            (
                "origin_component_id",
                SqlValue::NullableInteger(optional_u32_as_i64(pair.origin_component_id)),
            ),
            (
                "destination_component_id",
                SqlValue::NullableInteger(optional_u32_as_i64(pair.destination_component_id)),
            ),
            (
                "origin_hop_distance_m",
                SqlValue::NullableReal(pair.origin_hop_distance_m),
            ),
            (
                "destination_hop_distance_m",
                SqlValue::NullableReal(pair.destination_hop_distance_m),
            ),
            (
                "origin_snap_distance_m",
                SqlValue::NullableReal(pair.origin_snap_distance_m),
            ),
            (
                "destination_snap_distance_m",
                SqlValue::NullableReal(pair.destination_snap_distance_m),
            ),
            (
                "total_distance_m",
                SqlValue::NullableInteger(pair.total_distance_m.map(|value| value as i64)),
            ),
            (
                "total_travel_time_s",
                SqlValue::NullableReal(pair.total_travel_time_s),
            ),
            (
                "total_generalized_cost",
                SqlValue::NullableReal(pair.total_generalized_cost),
            ),
            (
                "illegal_movement_penalty_s",
                SqlValue::NullableReal(pair.illegal_movement_penalty_s),
            ),
            (
                "illegal_movement_penalty_cost",
                SqlValue::NullableReal(pair.illegal_movement_penalty_cost),
            ),
            (
                "violation_count",
                SqlValue::Integer(pair.violation_count as i64),
            ),
            (
                "violation_types_json",
                SqlValue::Text(diagnostics_json(&pair.violation_types)),
            ),
            ("error", SqlValue::NullableText(pair.error.clone())),
            (
                "diagnostics_json",
                SqlValue::Text(diagnostics_json(&pair.diagnostics)),
            ),
        ];
        fields.extend(component_columns.iter().map(|column| {
            (
                column.column_name.as_str(),
                SqlValue::NullableReal(pair.components.get(&column.component_name).copied()),
            )
        }));
        gpkg.insert_feature_3d("od_pairs", &fields, &geometry)?;
    }

    Ok(())
}

pub(super) fn write_od_parquet(
    path: &Path,
    request: &OdPairsDocument,
    result: &OdResult,
) -> Result<()> {
    let request_lookup: BTreeMap<_, _> = request
        .pairs
        .iter()
        .map(|pair| (pair.pair_id.as_str(), pair))
        .collect();
    let rows = result
        .pairs
        .iter()
        .map(|pair| {
            let request_pair = request_lookup
                .get(pair.pair_id.as_str())
                .with_context(|| format!("OD result references unknown pair '{}'", pair.pair_id))?;
            Ok((
                pair,
                request_pair,
                linestring_wkt_z(&od_pair_coords(pair, request_pair)),
            ))
        })
        .collect::<Result<Vec<_>>>()?;

    let component_columns = component_columns(result.pairs.iter().map(|pair| &pair.components));
    let mut schema_fields = vec![
        Field::new("pair_id", DataType::Utf8, false),
        Field::new("origin_id", DataType::Utf8, false),
        Field::new("destination_id", DataType::Utf8, false),
        Field::new("source_lon", DataType::Float64, false),
        Field::new("source_lat", DataType::Float64, false),
        Field::new("target_lon", DataType::Float64, false),
        Field::new("target_lat", DataType::Float64, false),
        Field::new("status", DataType::Utf8, false),
        Field::new("outcome", DataType::Utf8, false),
        Field::new("fallback_used", DataType::Utf8, false),
        Field::new("origin_component_id", DataType::UInt64, true),
        Field::new("destination_component_id", DataType::UInt64, true),
        Field::new("origin_hop_distance_m", DataType::Float64, true),
        Field::new("destination_hop_distance_m", DataType::Float64, true),
        Field::new("origin_snap_distance_m", DataType::Float64, true),
        Field::new("destination_snap_distance_m", DataType::Float64, true),
        Field::new("total_distance_m", DataType::UInt64, true),
        Field::new("total_travel_time_s", DataType::Float64, true),
        Field::new("total_generalized_cost", DataType::Float64, true),
        Field::new("illegal_movement_penalty_s", DataType::Float64, true),
        Field::new("illegal_movement_penalty_cost", DataType::Float64, true),
        Field::new("violation_count", DataType::UInt64, false),
        Field::new("violation_types_json", DataType::Utf8, false),
        Field::new("error", DataType::Utf8, true),
        Field::new("diagnostics_json", DataType::Utf8, false),
        Field::new("geometry_wkt", DataType::Utf8, false),
    ];
    schema_fields.extend(
        component_columns
            .iter()
            .map(|column| Field::new(&column.column_name, DataType::Float64, true)),
    );
    let schema = Schema::new(schema_fields);

    let pair_ids = rows
        .iter()
        .map(|(pair, _, _)| pair.pair_id.as_str())
        .collect::<Vec<_>>();
    let origin_ids = rows
        .iter()
        .map(|(pair, _, _)| pair.origin_id.as_str())
        .collect::<Vec<_>>();
    let destination_ids = rows
        .iter()
        .map(|(pair, _, _)| pair.destination_id.as_str())
        .collect::<Vec<_>>();
    let source_lon = rows
        .iter()
        .map(|(_, request_pair, _)| request_pair.origin.lon)
        .collect::<Vec<_>>();
    let source_lat = rows
        .iter()
        .map(|(_, request_pair, _)| request_pair.origin.lat)
        .collect::<Vec<_>>();
    let target_lon = rows
        .iter()
        .map(|(_, request_pair, _)| request_pair.destination.lon)
        .collect::<Vec<_>>();
    let target_lat = rows
        .iter()
        .map(|(_, request_pair, _)| request_pair.destination.lat)
        .collect::<Vec<_>>();
    let status = rows
        .iter()
        .map(|(pair, _, _)| batch_status_name(pair.status))
        .collect::<Vec<_>>();
    let outcome = rows
        .iter()
        .map(|(pair, _, _)| outcome_name(pair.outcome))
        .collect::<Vec<_>>();
    let fallback_used = rows
        .iter()
        .map(|(pair, _, _)| if pair.fallback_used { "true" } else { "false" })
        .collect::<Vec<_>>();
    let origin_component_id = rows
        .iter()
        .map(|(pair, _, _)| pair.origin_component_id.map(u64::from))
        .collect::<Vec<_>>();
    let destination_component_id = rows
        .iter()
        .map(|(pair, _, _)| pair.destination_component_id.map(u64::from))
        .collect::<Vec<_>>();
    let origin_hop_distance = rows
        .iter()
        .map(|(pair, _, _)| pair.origin_hop_distance_m)
        .collect::<Vec<_>>();
    let destination_hop_distance = rows
        .iter()
        .map(|(pair, _, _)| pair.destination_hop_distance_m)
        .collect::<Vec<_>>();
    let origin_snap = rows
        .iter()
        .map(|(pair, _, _)| pair.origin_snap_distance_m)
        .collect::<Vec<_>>();
    let destination_snap = rows
        .iter()
        .map(|(pair, _, _)| pair.destination_snap_distance_m)
        .collect::<Vec<_>>();
    let total_distance = rows
        .iter()
        .map(|(pair, _, _)| pair.total_distance_m)
        .collect::<Vec<_>>();
    let total_travel_time = rows
        .iter()
        .map(|(pair, _, _)| pair.total_travel_time_s)
        .collect::<Vec<_>>();
    let total_cost = rows
        .iter()
        .map(|(pair, _, _)| pair.total_generalized_cost)
        .collect::<Vec<_>>();
    let illegal_penalty_s = rows
        .iter()
        .map(|(pair, _, _)| pair.illegal_movement_penalty_s)
        .collect::<Vec<_>>();
    let illegal_penalty_cost = rows
        .iter()
        .map(|(pair, _, _)| pair.illegal_movement_penalty_cost)
        .collect::<Vec<_>>();
    let violation_count = rows
        .iter()
        .map(|(pair, _, _)| pair.violation_count as u64)
        .collect::<Vec<_>>();
    let violation_types = rows
        .iter()
        .map(|(pair, _, _)| diagnostics_json(&pair.violation_types))
        .collect::<Vec<_>>();
    let error = rows
        .iter()
        .map(|(pair, _, _)| pair.error.as_deref())
        .collect::<Vec<_>>();
    let diagnostics = rows
        .iter()
        .map(|(pair, _, _)| diagnostics_json(&pair.diagnostics))
        .collect::<Vec<_>>();
    let geometry_wkt = rows
        .iter()
        .map(|(_, _, geometry)| geometry.as_str())
        .collect::<Vec<_>>();

    let mut arrays = vec![
        Arc::new(StringArray::from(pair_ids)) as ArrayRef,
        Arc::new(StringArray::from(origin_ids)),
        Arc::new(StringArray::from(destination_ids)),
        Arc::new(Float64Array::from(source_lon)),
        Arc::new(Float64Array::from(source_lat)),
        Arc::new(Float64Array::from(target_lon)),
        Arc::new(Float64Array::from(target_lat)),
        Arc::new(StringArray::from(status)),
        Arc::new(StringArray::from(outcome)),
        Arc::new(StringArray::from(fallback_used)),
        Arc::new(UInt64Array::from(origin_component_id)),
        Arc::new(UInt64Array::from(destination_component_id)),
        Arc::new(Float64Array::from(origin_hop_distance)),
        Arc::new(Float64Array::from(destination_hop_distance)),
        Arc::new(Float64Array::from(origin_snap)),
        Arc::new(Float64Array::from(destination_snap)),
        Arc::new(UInt64Array::from(total_distance)),
        Arc::new(Float64Array::from(total_travel_time)),
        Arc::new(Float64Array::from(total_cost)),
        Arc::new(Float64Array::from(illegal_penalty_s)),
        Arc::new(Float64Array::from(illegal_penalty_cost)),
        Arc::new(UInt64Array::from(violation_count)),
        Arc::new(StringArray::from(
            violation_types
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(error)),
        Arc::new(StringArray::from(
            diagnostics.iter().map(String::as_str).collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(geometry_wkt)),
    ];
    arrays.extend(component_arrow_arrays(
        result.pairs.iter().map(|pair| &pair.components),
        &component_columns,
    ));
    write_parquet_record_batch(path, schema, arrays)
}

pub(super) fn write_od_geoparquet(
    path: &Path,
    request: &OdPairsDocument,
    result: &OdResult,
) -> Result<()> {
    let request_lookup: BTreeMap<_, _> = request
        .pairs
        .iter()
        .map(|pair| (pair.pair_id.as_str(), pair))
        .collect();
    let rows = result
        .pairs
        .iter()
        .map(|pair| {
            let request_pair = request_lookup
                .get(pair.pair_id.as_str())
                .with_context(|| format!("OD result references unknown pair '{}'", pair.pair_id))?;
            let geometry = od_pair_coords(pair, request_pair);
            let wkb = wkb_linestring_z(&geometry);
            Ok((pair, request_pair, geometry, wkb))
        })
        .collect::<Result<Vec<_>>>()?;
    let extent = extent_for_features_z(rows.iter().map(|(_, _, geometry, _)| geometry.as_slice()));
    let component_columns = component_columns(result.pairs.iter().map(|pair| &pair.components));
    let mut schema_fields = vec![
        Field::new("pair_id", DataType::Utf8, false),
        Field::new("origin_id", DataType::Utf8, false),
        Field::new("destination_id", DataType::Utf8, false),
        Field::new("source_lon", DataType::Float64, false),
        Field::new("source_lat", DataType::Float64, false),
        Field::new("target_lon", DataType::Float64, false),
        Field::new("target_lat", DataType::Float64, false),
        Field::new("status", DataType::Utf8, false),
        Field::new("outcome", DataType::Utf8, false),
        Field::new("fallback_used", DataType::Utf8, false),
        Field::new("origin_component_id", DataType::UInt64, true),
        Field::new("destination_component_id", DataType::UInt64, true),
        Field::new("origin_hop_distance_m", DataType::Float64, true),
        Field::new("destination_hop_distance_m", DataType::Float64, true),
        Field::new("origin_snap_distance_m", DataType::Float64, true),
        Field::new("destination_snap_distance_m", DataType::Float64, true),
        Field::new("total_distance_m", DataType::UInt64, true),
        Field::new("total_travel_time_s", DataType::Float64, true),
        Field::new("total_generalized_cost", DataType::Float64, true),
        Field::new("illegal_movement_penalty_s", DataType::Float64, true),
        Field::new("illegal_movement_penalty_cost", DataType::Float64, true),
        Field::new("violation_count", DataType::UInt64, false),
        Field::new("violation_types_json", DataType::Utf8, false),
        Field::new("error", DataType::Utf8, true),
        Field::new("diagnostics_json", DataType::Utf8, false),
    ];
    schema_fields.extend(
        component_columns
            .iter()
            .map(|column| Field::new(&column.column_name, DataType::Float64, true)),
    );
    schema_fields.push(Field::new("geometry", DataType::Binary, false));
    let schema = geoparquet_schema_z(schema_fields, extent);

    let mut arrays = vec![
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.pair_id.as_str())
                .collect::<Vec<_>>(),
        )) as ArrayRef,
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.origin_id.as_str())
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.destination_id.as_str())
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(_, request_pair, _, _)| request_pair.origin.lon)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(_, request_pair, _, _)| request_pair.origin.lat)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(_, request_pair, _, _)| request_pair.destination.lon)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(_, request_pair, _, _)| request_pair.destination.lat)
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(pair, _, _, _)| batch_status_name(pair.status))
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(pair, _, _, _)| outcome_name(pair.outcome))
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(pair, _, _, _)| if pair.fallback_used { "true" } else { "false" })
                .collect::<Vec<_>>(),
        )),
        Arc::new(UInt64Array::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.origin_component_id.map(u64::from))
                .collect::<Vec<_>>(),
        )),
        Arc::new(UInt64Array::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.destination_component_id.map(u64::from))
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.origin_hop_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.destination_hop_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.origin_snap_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.destination_snap_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(UInt64Array::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.total_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.total_travel_time_s)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.total_generalized_cost)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.illegal_movement_penalty_s)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.illegal_movement_penalty_cost)
                .collect::<Vec<_>>(),
        )),
        Arc::new(UInt64Array::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.violation_count as u64)
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(pair, _, _, _)| diagnostics_json(&pair.violation_types))
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(pair, _, _, _)| pair.error.as_deref())
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(pair, _, _, _)| diagnostics_json(&pair.diagnostics))
                .collect::<Vec<_>>(),
        )),
    ];
    arrays.extend(component_arrow_arrays(
        result.pairs.iter().map(|pair| &pair.components),
        &component_columns,
    ));
    arrays.push(Arc::new(BinaryArray::from(
        rows.iter()
            .map(|(_, _, _, wkb)| wkb.as_slice())
            .collect::<Vec<_>>(),
    )));
    write_parquet_record_batch(path, schema, arrays)
}

fn od_pair_coords(
    pair: &netweevil_query::OdPairResult,
    request_pair: &netweevil_query::OdPair,
) -> Vec<[f64; 3]> {
    coerce_linestring_coords_z(&pair.geometry.clone().unwrap_or_else(|| {
        vec![
            [request_pair.origin.lon, request_pair.origin.lat, 0.0],
            [
                request_pair.destination.lon,
                request_pair.destination.lat,
                0.0,
            ],
        ]
    }))
}

#[cfg(test)]
mod tests;
