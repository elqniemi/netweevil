use std::collections::BTreeMap;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use arrow_array::{ArrayRef, BinaryArray, Float64Array, StringArray, UInt64Array};
use arrow_schema::{DataType, Field, Schema};
use netweevil_query::{
    LabeledPoint, MatrixBlock, MatrixCellResult, MatrixResult, PointSetDocument,
};
use serde_json::json;

use super::common::*;
use super::gpkg::*;
use super::write_json;

pub(super) fn write_matrix_csv(
    path: &Path,
    origins: &PointSetDocument,
    destinations: &PointSetDocument,
    result: &MatrixResult,
) -> Result<()> {
    let component_columns = component_columns(result.cells.iter().map(|cell| &cell.components));
    let origin_lookup = point_lookup(origins);
    let destination_lookup = point_lookup(destinations);
    let rows = result
        .cells
        .iter()
        .map(|cell| {
            let origin = origin_lookup
                .get(cell.origin_id.as_str())
                .with_context(|| {
                    format!(
                        "matrix result references unknown origin '{}'",
                        cell.origin_id
                    )
                })?;
            let destination = destination_lookup
                .get(cell.destination_id.as_str())
                .with_context(|| {
                    format!(
                        "matrix result references unknown destination '{}'",
                        cell.destination_id
                    )
                })?;
            let mut row = matrix_csv_row(cell, origin, destination);
            row.extend(component_csv_values(&cell.components, &component_columns));
            Ok(row)
        })
        .collect::<Result<Vec<_>>>()?;

    let header = matrix_csv_header(&component_columns);
    write_csv(path, &header, rows)
}

/// The columns of a matrix CSV: the fixed ones, then one per cost component.
fn matrix_csv_header(component_columns: &[ComponentColumn]) -> Vec<String> {
    let mut header = vec![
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
    ]
    .into_iter()
    .map(str::to_string)
    .collect::<Vec<_>>();
    header.extend(
        component_columns
            .iter()
            .map(|column| column.column_name.clone()),
    );
    header
}

/// The fixed columns of one cell.
fn matrix_csv_row(
    cell: &MatrixCellResult,
    origin: &LabeledPoint,
    destination: &LabeledPoint,
) -> Vec<String> {
    let geometry = matrix_cell_coords(cell, origin, destination);
    vec![
        cell.origin_id.clone(),
        cell.destination_id.clone(),
        origin.lon.to_string(),
        origin.lat.to_string(),
        destination.lon.to_string(),
        destination.lat.to_string(),
        batch_status_name(cell.status).to_string(),
        outcome_name(cell.outcome).to_string(),
        cell.fallback_used.to_string(),
        optional_string(cell.origin_component_id),
        optional_string(cell.destination_component_id),
        optional_string(cell.origin_hop_distance_m),
        optional_string(cell.destination_hop_distance_m),
        optional_string(cell.origin_snap_distance_m),
        optional_string(cell.destination_snap_distance_m),
        optional_string(cell.total_distance_m),
        optional_string(cell.total_travel_time_s),
        optional_string(cell.total_generalized_cost),
        optional_string(cell.illegal_movement_penalty_s),
        optional_string(cell.illegal_movement_penalty_cost),
        cell.violation_count.to_string(),
        diagnostics_json(&cell.violation_types),
        cell.error.clone().unwrap_or_default(),
        diagnostics_json(&cell.diagnostics),
        linestring_wkt_z(&geometry),
    ]
}

/// Writes a matrix as CSV block by block, in the columns of the one-piece
/// writer. The rows come in the order of the blocks, not in request order.
///
/// The component columns are those of the first cell that has components;
/// cells before it are held until then. Every routed cell of one request
/// has the same components.
pub struct MatrixCsvStream<'a> {
    path: PathBuf,
    output: BufWriter<File>,
    origins: &'a PointSetDocument,
    destinations: &'a PointSetDocument,
    /// Set once the header is written.
    component_columns: Option<Vec<ComponentColumn>>,
    held: Vec<MatrixBlock>,
}

impl<'a> MatrixCsvStream<'a> {
    pub fn create(
        path: impl AsRef<Path>,
        origins: &'a PointSetDocument,
        destinations: &'a PointSetDocument,
    ) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        ensure_parent_dir(&path)?;
        let output = File::create(&path).with_context(|| format!("writing {}", path.display()))?;
        Ok(Self {
            path,
            output: BufWriter::new(output),
            origins,
            destinations,
            component_columns: None,
            held: Vec::new(),
        })
    }

    /// Appends the cells of one block.
    pub fn write_block(&mut self, block: MatrixBlock) -> Result<()> {
        if self.component_columns.is_none() {
            if block.cells.iter().all(|cell| cell.components.is_empty()) {
                self.held.push(block);
                return Ok(());
            }
            let columns = component_columns(block.cells.iter().map(|cell| &cell.components));
            self.start(columns)?;
        }
        self.write_cells(&block)
    }

    /// Writes what is held and flushes the file.
    pub fn finish(mut self) -> Result<()> {
        if self.component_columns.is_none() {
            self.start(Vec::new())?;
        }
        self.output
            .flush()
            .with_context(|| format!("writing {}", self.path.display()))
    }

    fn start(&mut self, columns: Vec<ComponentColumn>) -> Result<()> {
        let mut line = String::new();
        push_csv_row(&mut line, &matrix_csv_header(&columns));
        self.write(&line)?;
        self.component_columns = Some(columns);
        for block in std::mem::take(&mut self.held) {
            self.write_cells(&block)?;
        }
        Ok(())
    }

    fn write_cells(&mut self, block: &MatrixBlock) -> Result<()> {
        let columns = self
            .component_columns
            .as_deref()
            .context("the matrix CSV has no header yet")?;
        let width = block.destination_indices.len().max(1);
        let mut lines = String::new();
        for (index, cell) in block.cells.iter().enumerate() {
            let origin = block
                .origin_indices
                .get(index / width)
                .and_then(|&origin| self.origins.points.get(origin))
                .context("a matrix block names an origin outside the request")?;
            let destination = block
                .destination_indices
                .get(index % width)
                .and_then(|&destination| self.destinations.points.get(destination))
                .context("a matrix block names a destination outside the request")?;
            if let Some(unknown) = cell
                .components
                .keys()
                .find(|name| !columns.iter().any(|column| &column.component_name == *name))
            {
                bail!(
                    "matrix cell {} -> {} has the cost component '{unknown}', which earlier cells did not have",
                    cell.origin_id,
                    cell.destination_id
                );
            }
            let mut row = matrix_csv_row(cell, origin, destination);
            row.extend(component_csv_values(&cell.components, columns));
            push_csv_row(&mut lines, &row);
        }
        self.write(&lines)
    }

    fn write(&mut self, text: &str) -> Result<()> {
        self.output
            .write_all(text.as_bytes())
            .with_context(|| format!("writing {}", self.path.display()))
    }
}

pub(super) fn write_matrix_geojson(
    path: &Path,
    origins: &PointSetDocument,
    destinations: &PointSetDocument,
    result: &MatrixResult,
) -> Result<()> {
    let origin_lookup = point_lookup(origins);
    let destination_lookup = point_lookup(destinations);
    let features = result
        .cells
        .iter()
        .map(|cell| {
            let origin = origin_lookup
                .get(cell.origin_id.as_str())
                .with_context(|| {
                    format!(
                        "matrix result references unknown origin '{}'",
                        cell.origin_id
                    )
                })?;
            let destination = destination_lookup
                .get(cell.destination_id.as_str())
                .with_context(|| {
                    format!(
                        "matrix result references unknown destination '{}'",
                        cell.destination_id
                    )
                })?;
            let geometry = matrix_cell_coords(cell, origin, destination);
            Ok(json!({
                "type": "Feature",
                "geometry": {
                    "type": "LineString",
                    "coordinates": geometry
                },
                "properties": {
                    "origin_id": cell.origin_id,
                    "destination_id": cell.destination_id,
                    "status": batch_status_name(cell.status),
                    "outcome": outcome_name(cell.outcome),
                    "fallback_used": cell.fallback_used,
                    "origin_component_id": cell.origin_component_id,
                    "destination_component_id": cell.destination_component_id,
                    "origin_hop_distance_m": cell.origin_hop_distance_m,
                    "destination_hop_distance_m": cell.destination_hop_distance_m,
                    "origin_snap_distance_m": cell.origin_snap_distance_m,
                    "destination_snap_distance_m": cell.destination_snap_distance_m,
                    "total_distance_m": cell.total_distance_m,
                    "total_travel_time_s": cell.total_travel_time_s,
                    "total_generalized_cost": cell.total_generalized_cost,
                    "components": cell.components,
                    "illegal_movement_penalty_s": cell.illegal_movement_penalty_s,
                    "illegal_movement_penalty_cost": cell.illegal_movement_penalty_cost,
                    "violation_count": cell.violation_count,
                    "violation_types": cell.violation_types,
                    "error": cell.error,
                    "diagnostics": cell.diagnostics,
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

pub(super) fn write_matrix_gpkg(
    path: &Path,
    origins: &PointSetDocument,
    destinations: &PointSetDocument,
    result: &MatrixResult,
) -> Result<()> {
    let component_columns = component_columns(result.cells.iter().map(|cell| &cell.components));
    let origin_lookup = point_lookup(origins);
    let destination_lookup = point_lookup(destinations);
    let extents = result
        .cells
        .iter()
        .map(|cell| {
            let origin = origin_lookup
                .get(cell.origin_id.as_str())
                .with_context(|| {
                    format!(
                        "matrix result references unknown origin '{}'",
                        cell.origin_id
                    )
                })?;
            let destination = destination_lookup
                .get(cell.destination_id.as_str())
                .with_context(|| {
                    format!(
                        "matrix result references unknown destination '{}'",
                        cell.destination_id
                    )
                })?;
            Ok(matrix_cell_coords(cell, origin, destination))
        })
        .collect::<Result<Vec<_>>>()?;

    let mut gpkg = GeoPackageWriter::create(path)?;
    let mut definitions = vec![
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
        "matrix_cells",
        &definitions,
        "LINESTRING",
        Some(extent_for_features_z(extents.iter().map(Vec::as_slice))),
    )?;

    for cell in &result.cells {
        let origin = origin_lookup
            .get(cell.origin_id.as_str())
            .with_context(|| {
                format!(
                    "matrix result references unknown origin '{}'",
                    cell.origin_id
                )
            })?;
        let destination = destination_lookup
            .get(cell.destination_id.as_str())
            .with_context(|| {
                format!(
                    "matrix result references unknown destination '{}'",
                    cell.destination_id
                )
            })?;
        let geometry = matrix_cell_coords(cell, origin, destination);
        let mut fields = vec![
            ("origin_id", SqlValue::Text(cell.origin_id.clone())),
            (
                "destination_id",
                SqlValue::Text(cell.destination_id.clone()),
            ),
            ("source_lon", SqlValue::Real(origin.lon)),
            ("source_lat", SqlValue::Real(origin.lat)),
            ("target_lon", SqlValue::Real(destination.lon)),
            ("target_lat", SqlValue::Real(destination.lat)),
            (
                "status",
                SqlValue::Text(batch_status_name(cell.status).to_string()),
            ),
            (
                "outcome",
                SqlValue::Text(outcome_name(cell.outcome).to_string()),
            ),
            (
                "fallback_used",
                SqlValue::Integer(if cell.fallback_used { 1 } else { 0 }),
            ),
            (
                "origin_component_id",
                SqlValue::NullableInteger(optional_u32_as_i64(cell.origin_component_id)),
            ),
            (
                "destination_component_id",
                SqlValue::NullableInteger(optional_u32_as_i64(cell.destination_component_id)),
            ),
            (
                "origin_hop_distance_m",
                SqlValue::NullableReal(cell.origin_hop_distance_m),
            ),
            (
                "destination_hop_distance_m",
                SqlValue::NullableReal(cell.destination_hop_distance_m),
            ),
            (
                "origin_snap_distance_m",
                SqlValue::NullableReal(cell.origin_snap_distance_m),
            ),
            (
                "destination_snap_distance_m",
                SqlValue::NullableReal(cell.destination_snap_distance_m),
            ),
            (
                "total_distance_m",
                SqlValue::NullableInteger(cell.total_distance_m.map(|value| value as i64)),
            ),
            (
                "total_travel_time_s",
                SqlValue::NullableReal(cell.total_travel_time_s),
            ),
            (
                "total_generalized_cost",
                SqlValue::NullableReal(cell.total_generalized_cost),
            ),
            (
                "illegal_movement_penalty_s",
                SqlValue::NullableReal(cell.illegal_movement_penalty_s),
            ),
            (
                "illegal_movement_penalty_cost",
                SqlValue::NullableReal(cell.illegal_movement_penalty_cost),
            ),
            (
                "violation_count",
                SqlValue::Integer(cell.violation_count as i64),
            ),
            (
                "violation_types_json",
                SqlValue::Text(diagnostics_json(&cell.violation_types)),
            ),
            ("error", SqlValue::NullableText(cell.error.clone())),
            (
                "diagnostics_json",
                SqlValue::Text(diagnostics_json(&cell.diagnostics)),
            ),
        ];
        fields.extend(component_columns.iter().map(|column| {
            (
                column.column_name.as_str(),
                SqlValue::NullableReal(cell.components.get(&column.component_name).copied()),
            )
        }));
        gpkg.insert_feature_3d("matrix_cells", &fields, &geometry)?;
    }

    Ok(())
}

pub(super) fn write_matrix_parquet(
    path: &Path,
    origins: &PointSetDocument,
    destinations: &PointSetDocument,
    result: &MatrixResult,
) -> Result<()> {
    let origin_lookup = point_lookup(origins);
    let destination_lookup = point_lookup(destinations);
    let rows = result
        .cells
        .iter()
        .map(|cell| {
            let origin = origin_lookup
                .get(cell.origin_id.as_str())
                .with_context(|| {
                    format!(
                        "matrix result references unknown origin '{}'",
                        cell.origin_id
                    )
                })?;
            let destination = destination_lookup
                .get(cell.destination_id.as_str())
                .with_context(|| {
                    format!(
                        "matrix result references unknown destination '{}'",
                        cell.destination_id
                    )
                })?;
            Ok((
                cell,
                *origin,
                *destination,
                linestring_wkt_z(&matrix_cell_coords(cell, origin, destination)),
            ))
        })
        .collect::<Result<Vec<_>>>()?;

    let component_columns = component_columns(result.cells.iter().map(|cell| &cell.components));
    let mut schema_fields = vec![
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

    let mut arrays = vec![
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.origin_id.as_str())
                .collect::<Vec<_>>(),
        )) as ArrayRef,
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.destination_id.as_str())
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(_, origin, _, _)| origin.lon)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(_, origin, _, _)| origin.lat)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(_, _, destination, _)| destination.lon)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(_, _, destination, _)| destination.lat)
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _)| batch_status_name(cell.status))
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _)| outcome_name(cell.outcome))
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _)| if cell.fallback_used { "true" } else { "false" })
                .collect::<Vec<_>>(),
        )),
        Arc::new(UInt64Array::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.origin_component_id.map(u64::from))
                .collect::<Vec<_>>(),
        )),
        Arc::new(UInt64Array::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.destination_component_id.map(u64::from))
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.origin_hop_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.destination_hop_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.origin_snap_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.destination_snap_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(UInt64Array::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.total_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.total_travel_time_s)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.total_generalized_cost)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.illegal_movement_penalty_s)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.illegal_movement_penalty_cost)
                .collect::<Vec<_>>(),
        )),
        Arc::new(UInt64Array::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.violation_count as u64)
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _)| diagnostics_json(&cell.violation_types))
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _)| cell.error.as_deref())
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _)| diagnostics_json(&cell.diagnostics))
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(_, _, _, geometry)| geometry.as_str())
                .collect::<Vec<_>>(),
        )),
    ];
    arrays.extend(component_arrow_arrays(
        result.cells.iter().map(|cell| &cell.components),
        &component_columns,
    ));
    write_parquet_record_batch(path, schema, arrays)
}

pub(super) fn write_matrix_geoparquet(
    path: &Path,
    origins: &PointSetDocument,
    destinations: &PointSetDocument,
    result: &MatrixResult,
) -> Result<()> {
    let origin_lookup = point_lookup(origins);
    let destination_lookup = point_lookup(destinations);
    let rows = result
        .cells
        .iter()
        .map(|cell| {
            let origin = origin_lookup
                .get(cell.origin_id.as_str())
                .with_context(|| {
                    format!(
                        "matrix result references unknown origin '{}'",
                        cell.origin_id
                    )
                })?;
            let destination = destination_lookup
                .get(cell.destination_id.as_str())
                .with_context(|| {
                    format!(
                        "matrix result references unknown destination '{}'",
                        cell.destination_id
                    )
                })?;
            let geometry = matrix_cell_coords(cell, origin, destination);
            Ok((
                cell,
                *origin,
                *destination,
                geometry.clone(),
                wkb_linestring_z(&geometry),
            ))
        })
        .collect::<Result<Vec<_>>>()?;
    let extent = extent_for_features_z(
        rows.iter()
            .map(|(_, _, _, geometry, _)| geometry.as_slice()),
    );
    let component_columns = component_columns(result.cells.iter().map(|cell| &cell.components));
    let mut schema_fields = vec![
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
                .map(|(cell, _, _, _, _)| cell.origin_id.as_str())
                .collect::<Vec<_>>(),
        )) as ArrayRef,
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.destination_id.as_str())
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(_, origin, _, _, _)| origin.lon)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(_, origin, _, _, _)| origin.lat)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(_, _, destination, _, _)| destination.lon)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(_, _, destination, _, _)| destination.lat)
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| batch_status_name(cell.status))
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| outcome_name(cell.outcome))
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| if cell.fallback_used { "true" } else { "false" })
                .collect::<Vec<_>>(),
        )),
        Arc::new(UInt64Array::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.origin_component_id.map(u64::from))
                .collect::<Vec<_>>(),
        )),
        Arc::new(UInt64Array::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.destination_component_id.map(u64::from))
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.origin_hop_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.destination_hop_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.origin_snap_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.destination_snap_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(UInt64Array::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.total_distance_m)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.total_travel_time_s)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.total_generalized_cost)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.illegal_movement_penalty_s)
                .collect::<Vec<_>>(),
        )),
        Arc::new(Float64Array::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.illegal_movement_penalty_cost)
                .collect::<Vec<_>>(),
        )),
        Arc::new(UInt64Array::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.violation_count as u64)
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| diagnostics_json(&cell.violation_types))
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| cell.error.as_deref())
                .collect::<Vec<_>>(),
        )),
        Arc::new(StringArray::from(
            rows.iter()
                .map(|(cell, _, _, _, _)| diagnostics_json(&cell.diagnostics))
                .collect::<Vec<_>>(),
        )),
    ];
    arrays.extend(component_arrow_arrays(
        result.cells.iter().map(|cell| &cell.components),
        &component_columns,
    ));
    arrays.push(Arc::new(BinaryArray::from(
        rows.iter()
            .map(|(_, _, _, _, wkb)| wkb.as_slice())
            .collect::<Vec<_>>(),
    )));
    write_parquet_record_batch(path, schema, arrays)
}

fn matrix_cell_coords(
    cell: &netweevil_query::MatrixCellResult,
    origin: &netweevil_query::LabeledPoint,
    destination: &netweevil_query::LabeledPoint,
) -> Vec<[f64; 3]> {
    coerce_linestring_coords_z(&cell.geometry.clone().unwrap_or_else(|| {
        vec![
            [origin.lon, origin.lat, 0.0],
            [destination.lon, destination.lat, 0.0],
        ]
    }))
}

fn point_lookup(document: &PointSetDocument) -> BTreeMap<&str, &netweevil_query::LabeledPoint> {
    document
        .points
        .iter()
        .map(|point| (point.id.as_str(), point))
        .collect()
}
