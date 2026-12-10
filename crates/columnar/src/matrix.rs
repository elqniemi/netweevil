//! Travel cost matrices as flat arrays and Arrow record batches.
//!
//! A matrix is computed in blocks of origin rows with
//! [`PreparedRoutingEngine::cost_matrix`]. Each block becomes one record
//! batch, so a stream of them can be cancelled between blocks and a slow
//! reader holds the producer back.

use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use arrow_array::types::Float64Type;
use arrow_array::{
    Array, ArrayRef, FixedSizeListArray, Float64Array, PrimitiveArray, RecordBatch, UInt32Array,
};
use arrow_schema::{DataType, Field, Schema, SchemaRef};
use netweevil_query::{
    BatchItemStatus, ConnectivityPolicy, CostMatrix, CostMatrixRequest, CostModel,
    DisconnectedNetworkMode, LabeledPoint, PointSetDocument, PreparedRoutingEngine, SnapOptions,
};
use serde::{Deserialize, Serialize};

use crate::{META_DESTINATION_COUNT, META_ORIGIN_COUNT, META_TABLE, validate_coordinate};

/// Cells computed per block unless the caller chooses otherwise. Every
/// block repeats the destination side of the search, so small blocks cost
/// time: on a 2,000 x 2,000 matrix, 4 blocks took about 1.5 times and 16
/// blocks about 3 times as long as one.
pub const DEFAULT_MATRIX_BLOCK_CELLS: usize = 16_000_000;

/// Matrices up to this many cells that fit one block are computed with the
/// pairwise kernel of
/// [`PreparedRoutingEngine::execute_matrix`], which has no fixed cost per
/// call; larger ones with [`PreparedRoutingEngine::cost_matrix`].
const PAIRWISE_KERNEL_MAX_CELLS: usize = 160_000;

/// One value per origin and destination pair.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatrixMetric {
    /// Travel time in seconds, turn and signal delays included.
    TravelTimeS,
    DistanceM,
    /// The optimized objective: the profile's generalized cost, or the
    /// objective of the cost model.
    GeneralizedCost,
    /// Money of the path; needs a cost model.
    Money,
}

impl MatrixMetric {
    pub const ALL: [Self; 4] = [
        Self::TravelTimeS,
        Self::DistanceM,
        Self::GeneralizedCost,
        Self::Money,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::TravelTimeS => "travel_time_s",
            Self::DistanceM => "distance_m",
            Self::GeneralizedCost => "generalized_cost",
            Self::Money => "money",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|metric| metric.name() == name)
    }
}

fn default_metrics() -> Vec<MatrixMetric> {
    vec![
        MatrixMetric::TravelTimeS,
        MatrixMetric::DistanceM,
        MatrixMetric::GeneralizedCost,
    ]
}

fn default_snap_max_distance_m() -> f64 {
    SnapOptions::default().max_distance_m
}

/// A static many-to-many request between `[lon, lat]` points. The path of
/// every pair minimizes the profile's generalized cost, or the objective of
/// `cost_model` when one is given.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MatrixTableRequest {
    pub origins: Vec<[f64; 2]>,
    pub destinations: Vec<[f64; 2]>,
    #[serde(default = "default_snap_max_distance_m")]
    pub snap_max_distance_m: f64,
    #[serde(default = "default_metrics")]
    pub metrics: Vec<MatrixMetric>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_model: Option<CostModel>,
}

impl MatrixTableRequest {
    pub fn new(origins: Vec<[f64; 2]>, destinations: Vec<[f64; 2]>) -> Self {
        Self {
            origins,
            destinations,
            snap_max_distance_m: default_snap_max_distance_m(),
            metrics: default_metrics(),
            cost_model: None,
        }
    }

    fn validate(&self) -> Result<()> {
        ensure!(!self.origins.is_empty(), "origins must not be empty");
        ensure!(
            !self.destinations.is_empty(),
            "destinations must not be empty"
        );
        ensure!(
            i32::try_from(self.destinations.len()).is_ok()
                && u32::try_from(self.origins.len()).is_ok(),
            "too many points"
        );
        ensure!(
            self.snap_max_distance_m.is_finite() && self.snap_max_distance_m >= 0.0,
            "snap_max_distance_m must be a finite non-negative value"
        );
        ensure!(!self.metrics.is_empty(), "metrics must not be empty");
        for (index, metric) in self.metrics.iter().enumerate() {
            ensure!(
                !self.metrics[..index].contains(metric),
                "metric {} is listed twice",
                metric.name()
            );
        }
        ensure!(
            self.cost_model.is_some() || !self.metrics.contains(&MatrixMetric::Money),
            "the money metric needs a cost_model"
        );
        for (index, &point) in self.origins.iter().enumerate() {
            validate_coordinate(|| format!("origins[{index}]"), point)?;
        }
        for (index, &point) in self.destinations.iter().enumerate() {
            validate_coordinate(|| format!("destinations[{index}]"), point)?;
        }
        Ok(())
    }
}

/// Rows per block: the fewest blocks of at most `block_cells` cells, with
/// the rows spread evenly over them.
fn block_rows(rows: usize, columns: usize, block_cells: usize) -> usize {
    let max_rows = (block_cells / columns.max(1)).max(1);
    let blocks = rows.div_ceil(max_rows).max(1);
    rows.div_ceil(blocks).max(1)
}

fn labeled(prefix: &str, points: &[[f64; 2]]) -> Vec<LabeledPoint> {
    points
        .iter()
        .enumerate()
        .map(|(index, point)| LabeledPoint {
            id: format!("{prefix}{index}"),
            lon: point[0],
            lat: point[1],
            z: None,
        })
        .collect()
}

/// Schema of the dense layout: one row per origin, one fixed-size list of
/// `destination_count` values per metric.
pub fn matrix_schema(
    metrics: &[MatrixMetric],
    origin_count: usize,
    destination_count: usize,
) -> SchemaRef {
    let mut fields = vec![Field::new("origin_index", DataType::UInt32, false)];
    for metric in metrics {
        fields.push(Field::new(
            metric.name(),
            DataType::FixedSizeList(value_field(), destination_count as i32),
            false,
        ));
    }
    Arc::new(Schema::new_with_metadata(
        fields,
        [
            (META_TABLE.to_string(), "matrix".to_string()),
            (META_ORIGIN_COUNT.to_string(), origin_count.to_string()),
            (
                META_DESTINATION_COUNT.to_string(),
                destination_count.to_string(),
            ),
        ]
        .into(),
    ))
}

fn value_field() -> Arc<Field> {
    Arc::new(Field::new("item", DataType::Float64, false))
}

/// Schema of the long layout: one row per origin and destination pair.
pub fn matrix_long_schema(metrics: &[MatrixMetric]) -> SchemaRef {
    let mut fields = vec![
        Field::new("origin_index", DataType::UInt32, false),
        Field::new("destination_index", DataType::UInt32, false),
    ];
    for metric in metrics {
        fields.push(Field::new(metric.name(), DataType::Float64, false));
    }
    Arc::new(Schema::new_with_metadata(
        fields,
        [(META_TABLE.to_string(), "matrix_long".to_string())].into(),
    ))
}

/// Rows `row_offset..row_offset + rows` of a matrix: row-major values per
/// requested metric, infinite where a pair has no path.
#[derive(Debug, Clone, PartialEq)]
pub struct MatrixBlock {
    pub row_offset: usize,
    pub rows: usize,
    pub columns: usize,
    pub values: Vec<(MatrixMetric, Vec<f64>)>,
}

impl MatrixBlock {
    fn from_cost_matrix(
        row_offset: usize,
        matrix: CostMatrix,
        metrics: &[MatrixMetric],
    ) -> Result<Self> {
        let CostMatrix {
            rows,
            columns,
            cost,
            time_s,
            distance_m,
            money,
        } = matrix;
        let (mut cost, mut time_s, mut distance_m, mut money) =
            (Some(cost), Some(time_s), Some(distance_m), money);
        let values = metrics
            .iter()
            .map(|&metric| {
                let values = match metric {
                    MatrixMetric::TravelTimeS => time_s.take(),
                    MatrixMetric::DistanceM => distance_m.take(),
                    MatrixMetric::GeneralizedCost => cost.take(),
                    MatrixMetric::Money => money.take(),
                };
                Ok((
                    metric,
                    values.with_context(|| format!("matrix has no {} values", metric.name()))?,
                ))
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(Self {
            row_offset,
            rows,
            columns,
            values,
        })
    }

    /// This block in the dense layout. Takes the values without copying.
    pub fn into_batch(self, schema: &SchemaRef) -> Result<RecordBatch> {
        let mut columns: Vec<ArrayRef> = vec![Arc::new(UInt32Array::from_iter_values(
            (self.row_offset..self.row_offset + self.rows).map(|row| row as u32),
        ))];
        for (_, values) in self.values {
            columns.push(Arc::new(FixedSizeListArray::try_new(
                value_field(),
                self.columns as i32,
                Arc::new(Float64Array::from(values)),
                None,
            )?));
        }
        Ok(RecordBatch::try_new(Arc::clone(schema), columns)?)
    }

    /// This block in the long layout.
    pub fn long_batch(&self, schema: &SchemaRef) -> Result<RecordBatch> {
        let cells = self.rows * self.columns;
        let mut origin = Vec::with_capacity(cells);
        let mut destination = Vec::with_capacity(cells);
        for row in 0..self.rows {
            for column in 0..self.columns {
                origin.push((self.row_offset + row) as u32);
                destination.push(column as u32);
            }
        }
        let mut columns: Vec<ArrayRef> = vec![
            Arc::new(UInt32Array::from(origin)),
            Arc::new(UInt32Array::from(destination)),
        ];
        for (_, values) in &self.values {
            columns.push(Arc::new(Float64Array::from(values.clone())));
        }
        Ok(RecordBatch::try_new(Arc::clone(schema), columns)?)
    }
}

/// A matrix request being computed block by block.
pub struct MatrixPlan {
    engine: Arc<PreparedRoutingEngine>,
    origins: Vec<LabeledPoint>,
    destinations: Vec<LabeledPoint>,
    snap: SnapOptions,
    cost_model: Option<CostModel>,
    metrics: Vec<MatrixMetric>,
    block_rows: usize,
    next_row: usize,
}

impl MatrixPlan {
    /// Validates `request`. `block_cells` bounds the cells of one block; a
    /// block always holds at least one origin row.
    pub fn new(
        engine: Arc<PreparedRoutingEngine>,
        request: &MatrixTableRequest,
        block_cells: usize,
    ) -> Result<Self> {
        request.validate()?;
        Ok(Self {
            engine,
            origins: labeled("o", &request.origins),
            destinations: labeled("d", &request.destinations),
            snap: SnapOptions {
                max_distance_m: request.snap_max_distance_m,
                ..SnapOptions::default()
            },
            cost_model: request.cost_model.clone(),
            metrics: request.metrics.clone(),
            block_rows: block_rows(
                request.origins.len(),
                request.destinations.len(),
                block_cells,
            ),
            next_row: 0,
        })
    }

    /// The whole matrix from the pairwise kernel, as the engine's own
    /// fallback for networks without a hierarchy builds it.
    fn pairwise_matrix(&self) -> Result<CostMatrix> {
        let point_set = |points: &[LabeledPoint]| PointSetDocument {
            points: points.to_vec(),
            snap: self.snap.clone(),
            connectivity: ConnectivityPolicy {
                disconnected: DisconnectedNetworkMode::IgnoreUnreachable,
                ..Default::default()
            },
            fallback: Default::default(),
            returns: Default::default(),
            alternatives: Default::default(),
            temporal: Default::default(),
        };
        let result = self
            .engine
            .execute_matrix(&point_set(&self.origins), &point_set(&self.destinations))?;
        let (rows, columns) = (self.origins.len(), self.destinations.len());
        ensure!(
            result.cells.len() == rows * columns,
            "matrix returned {} cells for {rows} x {columns} points",
            result.cells.len()
        );
        let mut matrix = CostMatrix {
            rows,
            columns,
            cost: vec![f64::INFINITY; rows * columns],
            time_s: vec![f64::INFINITY; rows * columns],
            distance_m: vec![f64::INFINITY; rows * columns],
            money: None,
        };
        for (index, cell) in result.cells.iter().enumerate() {
            if cell.status != BatchItemStatus::Succeeded {
                continue;
            }
            if let (Some(cost), Some(time_s), Some(distance_m)) = (
                cell.total_generalized_cost,
                cell.total_travel_time_s,
                cell.total_distance_m,
            ) {
                matrix.cost[index] = cost;
                matrix.time_s[index] = time_s;
                matrix.distance_m[index] = distance_m as f64;
            }
        }
        Ok(matrix)
    }

    pub fn origin_count(&self) -> usize {
        self.origins.len()
    }

    pub fn destination_count(&self) -> usize {
        self.destinations.len()
    }

    pub fn metrics(&self) -> &[MatrixMetric] {
        &self.metrics
    }

    pub fn schema(&self) -> SchemaRef {
        matrix_schema(&self.metrics, self.origins.len(), self.destinations.len())
    }

    pub fn long_schema(&self) -> SchemaRef {
        matrix_long_schema(&self.metrics)
    }

    /// Rows computed so far.
    pub fn completed_rows(&self) -> usize {
        self.next_row
    }

    /// Computes the next block of origin rows; `None` after the last one.
    pub fn next_block(&mut self) -> Option<Result<MatrixBlock>> {
        if self.next_row >= self.origins.len() {
            return None;
        }
        let start = self.next_row;
        let cells = self.origins.len() * self.destinations.len();
        if start == 0
            && self.block_rows >= self.origins.len()
            && cells <= PAIRWISE_KERNEL_MAX_CELLS
            && self.cost_model.is_none()
        {
            self.next_row = self.origins.len();
            return Some(
                self.pairwise_matrix()
                    .and_then(|matrix| MatrixBlock::from_cost_matrix(0, matrix, &self.metrics)),
            );
        }
        let end = (start + self.block_rows).min(self.origins.len());
        self.next_row = end;
        let matrix = self.engine.cost_matrix(&CostMatrixRequest {
            origins: &self.origins[start..end],
            destinations: &self.destinations,
            snap: self.snap.clone(),
            cost_model: self.cost_model.as_ref(),
        });
        Some(matrix.and_then(|matrix| MatrixBlock::from_cost_matrix(start, matrix, &self.metrics)))
    }

    /// Computes every remaining block into one table.
    pub fn collect(mut self) -> Result<MatrixTable> {
        let mut table = MatrixTable::empty(
            self.origins.len(),
            self.destinations.len(),
            &self.metrics.clone(),
        );
        if self.block_rows >= self.origins.len() && self.next_row == 0 {
            // One block: keep the engine's arrays instead of copying them.
            if let Some(block) = self.next_block() {
                table.values = block?.values;
            }
            return Ok(table);
        }
        while let Some(block) = self.next_block() {
            table.set_block(&block?)?;
        }
        Ok(table)
    }
}

/// A whole matrix: row-major `rows x columns` values per metric, infinite
/// where a pair has no path.
#[derive(Debug, Clone, PartialEq)]
pub struct MatrixTable {
    pub rows: usize,
    pub columns: usize,
    pub values: Vec<(MatrixMetric, Vec<f64>)>,
}

impl MatrixTable {
    /// A table of the given shape with every cell infinite.
    pub fn empty(rows: usize, columns: usize, metrics: &[MatrixMetric]) -> Self {
        Self {
            rows,
            columns,
            values: metrics
                .iter()
                .map(|&metric| (metric, vec![f64::INFINITY; rows * columns]))
                .collect(),
        }
    }

    pub fn metrics(&self) -> Vec<MatrixMetric> {
        self.values.iter().map(|(metric, _)| *metric).collect()
    }

    pub fn values(&self, metric: MatrixMetric) -> Option<&[f64]> {
        self.values
            .iter()
            .find(|(name, _)| *name == metric)
            .map(|(_, values)| values.as_slice())
    }

    pub fn set_block(&mut self, block: &MatrixBlock) -> Result<()> {
        ensure!(
            block.columns == self.columns && block.row_offset + block.rows <= self.rows,
            "matrix block does not fit the table"
        );
        let range = block.row_offset * self.columns..(block.row_offset + block.rows) * self.columns;
        for ((metric, target), (block_metric, source)) in self.values.iter_mut().zip(&block.values)
        {
            ensure!(metric == block_metric, "matrix block has other metrics");
            target[range.clone()].copy_from_slice(source);
        }
        Ok(())
    }

    /// Copies the rows of a dense-layout batch into this table.
    pub fn set_batch(&mut self, batch: &RecordBatch) -> Result<()> {
        let rows = batch
            .column_by_name("origin_index")
            .and_then(|column| column.as_any().downcast_ref::<UInt32Array>())
            .context("matrix batch has no origin_index column")?;
        if rows.is_empty() {
            return Ok(());
        }
        let first = rows.value(0) as usize;
        ensure!(
            first + rows.len() <= self.rows,
            "matrix batch has rows outside the table"
        );
        for (metric, target) in &mut self.values {
            let list = batch
                .column_by_name(metric.name())
                .and_then(|column| column.as_any().downcast_ref::<FixedSizeListArray>())
                .with_context(|| format!("matrix batch has no {} column", metric.name()))?;
            ensure!(
                list.value_length() as usize == self.columns,
                "matrix batch has another destination count"
            );
            let values = list
                .values()
                .as_any()
                .downcast_ref::<PrimitiveArray<Float64Type>>()
                .context("matrix values must be float64")?;
            // The child of a sliced list keeps its full length.
            let offset = list.offset() * self.columns;
            let source = &values.values()[offset..offset + rows.len() * self.columns];
            target[first * self.columns..(first + rows.len()) * self.columns]
                .copy_from_slice(source);
        }
        Ok(())
    }

    /// The table shape and metrics announced by a dense-layout schema.
    pub fn for_schema(schema: &Schema) -> Result<Self> {
        let count = |key: &str| -> Result<usize> {
            schema
                .metadata()
                .get(key)
                .with_context(|| format!("matrix schema has no {key} metadata"))?
                .parse()
                .with_context(|| format!("matrix schema metadata {key} is not a number"))
        };
        let metrics = schema
            .fields()
            .iter()
            .filter_map(|field| MatrixMetric::from_name(field.name()))
            .collect::<Vec<_>>();
        if metrics.is_empty() {
            bail!("matrix schema has no metric columns");
        }
        Ok(Self::empty(
            count(META_ORIGIN_COUNT)?,
            count(META_DESTINATION_COUNT)?,
            &metrics,
        ))
    }

    /// The whole table as dense-layout batches of at most `block_rows` rows.
    /// The values are copied.
    pub fn batches(&self, block_rows: usize) -> Result<(SchemaRef, Vec<RecordBatch>)> {
        let metrics = self.metrics();
        let schema = matrix_schema(&metrics, self.rows, self.columns);
        let batches = self
            .blocks(block_rows)
            .map(|block| block.into_batch(&schema))
            .collect::<Result<Vec<_>>>()?;
        Ok((schema, batches))
    }

    /// The whole table as long-layout batches.
    pub fn long_batches(&self, block_rows: usize) -> Result<(SchemaRef, Vec<RecordBatch>)> {
        let schema = matrix_long_schema(&self.metrics());
        let batches = self
            .blocks(block_rows)
            .map(|block| block.long_batch(&schema))
            .collect::<Result<Vec<_>>>()?;
        Ok((schema, batches))
    }

    fn blocks(&self, block_rows: usize) -> impl Iterator<Item = MatrixBlock> + '_ {
        let block_rows = block_rows.max(1);
        (0..self.rows).step_by(block_rows).map(move |start| {
            let end = (start + block_rows).min(self.rows);
            MatrixBlock {
                row_offset: start,
                rows: end - start,
                columns: self.columns,
                values: self
                    .values
                    .iter()
                    .map(|(metric, values)| {
                        (
                            *metric,
                            values[start * self.columns..end * self.columns].to_vec(),
                        )
                    })
                    .collect(),
            }
        })
    }
}
