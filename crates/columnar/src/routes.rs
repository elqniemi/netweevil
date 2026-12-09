//! Barebones route batches as Arrow record batches, computed in blocks of
//! pairs with [`PreparedRoutingEngine::execute_barebones_batch`].

use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use arrow_array::builder::{BinaryBuilder, StringBuilder};
use arrow_array::cast::AsArray;
use arrow_array::types::Float64Type;
use arrow_array::{Array, ArrayRef, Float64Array, RecordBatch, UInt64Array};
use arrow_schema::{DataType, Field, Schema, SchemaRef};
use netweevil_query::{
    BarebonesBatchRequest, BarebonesBatchResult, BarebonesGeometry, BarebonesStatus, EngineMode,
    PreparedRoutingEngine,
};
use serde::{Deserialize, Serialize};

use crate::wkb::{decode_polyline, linestring_wkb};
use crate::{META_TABLE, META_TOTAL_ROWS, dictionary_field, geometry_field, status_array};

/// Pairs routed per block unless the caller chooses otherwise.
pub const DEFAULT_ROUTE_BLOCK_PAIRS: usize = 32_768;

/// Status labels of a route table, in dictionary order.
pub const ROUTE_STATUS_LABELS: [&str; 3] = ["ok", "no_route", "no_snap"];

/// Geometry column of a route table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RouteTableGeometry {
    #[default]
    None,
    /// Encoded polyline text, 5 decimal places.
    Polyline5,
    /// Encoded polyline text, 6 decimal places.
    Polyline6,
    /// WKB LineString, GeoArrow `geoarrow.wkb` in longitude and latitude.
    /// The coordinates are those of the 6-digit polyline.
    Wkb,
}

impl RouteTableGeometry {
    pub fn parse(name: &str) -> Result<Self> {
        Ok(match name {
            "none" => Self::None,
            "polyline5" => Self::Polyline5,
            "polyline6" => Self::Polyline6,
            "wkb" => Self::Wkb,
            other => bail!("geometry must be none, polyline5, polyline6 or wkb, not {other:?}"),
        })
    }

    /// The table form of a barebones geometry request.
    pub fn of(geometry: BarebonesGeometry) -> Self {
        match geometry {
            BarebonesGeometry::None => Self::None,
            BarebonesGeometry::Polyline5 => Self::Polyline5,
            BarebonesGeometry::Polyline6 => Self::Polyline6,
        }
    }

    /// What the engine is asked for.
    pub fn engine_geometry(self) -> BarebonesGeometry {
        match self {
            Self::None => BarebonesGeometry::None,
            Self::Polyline5 => BarebonesGeometry::Polyline5,
            Self::Polyline6 | Self::Wkb => BarebonesGeometry::Polyline6,
        }
    }
}

pub fn routes_schema(geometry: RouteTableGeometry, total_rows: usize) -> SchemaRef {
    let mut fields = vec![
        dictionary_field("status"),
        Field::new("travel_time_s", DataType::Float64, true),
        Field::new("distance_m", DataType::UInt64, true),
        Field::new("generalized_cost", DataType::Float64, true),
    ];
    match geometry {
        RouteTableGeometry::None => {}
        RouteTableGeometry::Polyline5 | RouteTableGeometry::Polyline6 => {
            fields.push(Field::new("geometry", DataType::Utf8, true));
        }
        RouteTableGeometry::Wkb => fields.push(geometry_field("geometry")),
    }
    Arc::new(Schema::new_with_metadata(
        fields,
        [
            (META_TABLE.to_string(), "routes".to_string()),
            (META_TOTAL_ROWS.to_string(), total_rows.to_string()),
        ]
        .into(),
    ))
}

fn status_code(status: BarebonesStatus) -> i8 {
    match status {
        BarebonesStatus::Ok => 0,
        BarebonesStatus::NoRoute => 1,
        BarebonesStatus::NoSnap => 2,
    }
}

/// A barebones batch result as one record batch of `schema`.
pub fn routes_batch(
    schema: &SchemaRef,
    result: BarebonesBatchResult,
    geometry: RouteTableGeometry,
) -> Result<RecordBatch> {
    let mut columns: Vec<ArrayRef> = vec![
        status_array(
            result.status.iter().map(|status| status_code(*status)),
            &ROUTE_STATUS_LABELS,
        )?,
        Arc::new(Float64Array::from(result.travel_time_s)),
        Arc::new(UInt64Array::from(result.distance_m)),
        Arc::new(Float64Array::from(result.generalized_cost)),
    ];
    match geometry {
        RouteTableGeometry::None => {}
        RouteTableGeometry::Polyline5 | RouteTableGeometry::Polyline6 => {
            let geometry = result.geometry.context("routes carry no geometry")?;
            let mut builder = StringBuilder::new();
            for value in geometry {
                builder.append_option(value);
            }
            columns.push(Arc::new(builder.finish()));
        }
        RouteTableGeometry::Wkb => {
            let geometry = result.geometry.context("routes carry no geometry")?;
            let mut builder = BinaryBuilder::new();
            for value in geometry {
                match value {
                    Some(polyline) => {
                        builder.append_value(linestring_wkb(&decode_polyline(&polyline, 6)?))
                    }
                    None => builder.append_null(),
                }
            }
            columns.push(Arc::new(builder.finish()));
        }
    }
    Ok(RecordBatch::try_new(Arc::clone(schema), columns)?)
}

/// Names of the columns of an Arrow pair table.
pub const PAIR_COLUMNS: [&str; 4] = [
    "origin_lon",
    "origin_lat",
    "destination_lon",
    "destination_lat",
];

pub fn pairs_schema() -> SchemaRef {
    Arc::new(Schema::new(
        PAIR_COLUMNS
            .iter()
            .map(|name| Field::new(*name, DataType::Float64, false))
            .collect::<Vec<_>>(),
    ))
}

/// Pairs as one record batch of [`pairs_schema`].
pub fn pairs_batch(pairs: &[[f64; 4]]) -> Result<RecordBatch> {
    let columns = (0..4)
        .map(|column| {
            Arc::new(Float64Array::from_iter_values(
                pairs.iter().map(|pair| pair[column]),
            )) as ArrayRef
        })
        .collect();
    Ok(RecordBatch::try_new(pairs_schema(), columns)?)
}

/// Appends the pairs of a record batch with the four [`PAIR_COLUMNS`] as
/// float64 columns without nulls.
pub fn append_pairs(batch: &RecordBatch, pairs: &mut Vec<[f64; 4]>) -> Result<()> {
    let mut columns = Vec::with_capacity(4);
    for name in PAIR_COLUMNS {
        let column = batch
            .column_by_name(name)
            .with_context(|| format!("pair table has no {name} column"))?;
        let values = column
            .as_primitive_opt::<Float64Type>()
            .with_context(|| format!("pair column {name} must be float64"))?;
        ensure!(
            values.null_count() == 0,
            "pair column {name} must not contain nulls"
        );
        columns.push(values.values().clone());
    }
    pairs.reserve(batch.num_rows());
    for row in 0..batch.num_rows() {
        pairs.push([
            columns[0][row],
            columns[1][row],
            columns[2][row],
            columns[3][row],
        ]);
    }
    Ok(())
}

/// A pair batch being routed block by block.
pub struct RoutesPlan {
    engine: Arc<PreparedRoutingEngine>,
    mode: EngineMode,
    pairs: Vec<[f64; 4]>,
    snap_max_distance_m: f64,
    geometry: RouteTableGeometry,
    block_pairs: usize,
    next_pair: usize,
    finished: bool,
    schema: SchemaRef,
}

impl RoutesPlan {
    /// `geometry` replaces the geometry of `request`.
    pub fn new(
        engine: Arc<PreparedRoutingEngine>,
        mode: EngineMode,
        request: BarebonesBatchRequest,
        geometry: RouteTableGeometry,
        block_pairs: usize,
    ) -> Self {
        let schema = routes_schema(geometry, request.pairs.len());
        Self {
            engine,
            mode,
            pairs: request.pairs,
            snap_max_distance_m: request.snap_max_distance_m,
            geometry,
            block_pairs: block_pairs.max(1),
            next_pair: 0,
            finished: false,
            schema,
        }
    }

    pub fn schema(&self) -> SchemaRef {
        Arc::clone(&self.schema)
    }

    pub fn pair_count(&self) -> usize {
        self.pairs.len()
    }

    /// Pairs routed so far.
    pub fn completed_pairs(&self) -> usize {
        self.next_pair
    }

    /// Routes the next block of pairs; `None` after the last one. An empty
    /// request gives one empty batch.
    pub fn next_batch(&mut self) -> Option<Result<RecordBatch>> {
        if self.finished {
            return None;
        }
        let start = self.next_pair;
        let end = (start + self.block_pairs).min(self.pairs.len());
        self.next_pair = end;
        self.finished = end >= self.pairs.len();
        // Coordinate errors name the pair's position in the whole request.
        let result = self
            .engine
            .execute_barebones_batch(
                &BarebonesBatchRequest {
                    pairs: self.pairs[start..end].to_vec(),
                    snap_max_distance_m: self.snap_max_distance_m,
                    geometry: self.geometry.engine_geometry(),
                },
                self.mode,
            )
            .map_err(|error| {
                if start == 0 {
                    error
                } else {
                    error.context(format!("in the pairs from index {start}"))
                }
            });
        Some(result.and_then(|result| routes_batch(&self.schema, result, self.geometry)))
    }

    /// Routes every remaining block.
    pub fn collect(mut self) -> Result<(SchemaRef, Vec<RecordBatch>)> {
        let mut batches = Vec::new();
        while let Some(batch) = self.next_batch() {
            batches.push(batch?);
        }
        Ok((self.schema, batches))
    }
}
