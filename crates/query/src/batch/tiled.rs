//! Matrices and OD batches in the low-memory mode.
//!
//! The default mode keeps a route record for every cell until all cells
//! are routed, and then a result row next to each record. Here the cells
//! are routed in blocks between one tile of origins and one tile of
//! destinations. A block's route records are dropped when its rows are
//! built, and the rows go to the caller's sink when there is one.
//!
//! Every block runs the kernel of the default mode on its cells, so each
//! cell has the result the default mode gives it.

use super::*;
use crate::low_memory::{BudgetPlan, MemoryBudget, release_search_scratch, tile_keys, tile_order};

/// Bytes one cell without geometry holds while its block is computed: the
/// route record of the kernel and the result row built from it. A
/// 2,000 x 2,000 matrix of Zuid-Holland held 6.1 GB of route records and
/// 3.9 GB of rows, 2.5 kB a cell.
const CELL_BYTES: u64 = 2_560;

/// Bytes of one geometry point of a cell: its coordinates in the route
/// record and in the row, and the record's path lists.
const GEOMETRY_POINT_BYTES: f64 = 64.0;

/// Geometry points of a route per metre between its ends as the crow
/// flies, assumed until the routes of the request tell.
const PRIOR_POINTS_PER_METRE: f64 = 0.1;

/// Crow-fly metres of routes with geometry that a run must have seen
/// before their points per metre replace the prior.
const POINTS_PER_METRE_SAMPLE_M: f64 = 100_000.0;

/// Margin on the points per metre seen so far. The first blocks pair
/// neighbouring tiles, whose short routes are not those of later blocks.
const POINTS_PER_METRE_MARGIN: f64 = 1.5;

/// What one worker thread keeps for its searches and their caches.
const WORKER_BYTES: u64 = 48 << 20;

/// Bytes the kernel holds per origin and per destination of a block for
/// their searches of the hierarchy, on a network of `edge_count` directed
/// edges. Fitted to two measurements: 0.3 MB on Zuid-Holland (3.8 million
/// edges) and 1.4 MB on the Netherlands (27.6 million).
fn endpoint_bytes(edge_count: usize) -> u64 {
    (3.6 * (edge_count as f64).powf(0.75)) as u64
}

/// What the cells and endpoints of a block cost.
#[derive(Debug, Clone, Copy)]
struct BlockCost {
    cell: u64,
    endpoint: u64,
}

impl BlockCost {
    fn bytes(self, cells: usize, endpoints: usize) -> u64 {
        (cells as u64)
            .saturating_mul(self.cell)
            .saturating_add((endpoints as u64).saturating_mul(self.endpoint))
    }
}

/// The cells between some origins and some destinations of a matrix,
/// handed over as soon as they are computed.
#[derive(Debug, Clone)]
pub struct MatrixBlock {
    /// Index of each row's origin in the request.
    pub origin_indices: Vec<usize>,
    /// Index of each column's destination in the request.
    pub destination_indices: Vec<usize>,
    /// Row-major cells: `cells[row * destination_indices.len() + column]`.
    pub cells: Vec<MatrixCellResult>,
}

/// Some pairs of an OD batch, handed over as soon as they are computed.
#[derive(Debug, Clone)]
pub struct OdBlock {
    /// Index of each pair in the request.
    pub pair_indices: Vec<usize>,
    /// The results of those pairs, in the same order.
    pub pairs: Vec<OdPairResult>,
}

/// Receives the blocks of a block-wise matrix. An error ends the run.
pub type MatrixSink<'a> = dyn FnMut(MatrixBlock) -> Result<()> + Send + 'a;

/// Receives the blocks of a block-wise OD batch. An error ends the run.
pub type OdSink<'a> = dyn FnMut(OdBlock) -> Result<()> + Send + 'a;

/// Result rows of a block-wise run, in request order, and their counts.
/// The rows are empty when a sink took them.
pub(super) struct TiledRows<T> {
    pub(super) rows: Vec<T>,
    pub(super) succeeded: usize,
    pub(super) ignored: usize,
}

/// Counts the statuses of the rows of blocks and learns from the routes of
/// earlier blocks how much geometry later ones hold.
struct BlockTally {
    succeeded: usize,
    ignored: usize,
    /// Geometry points of the routes seen so far, and the metres between
    /// the ends of those routes as the crow flies.
    geometry_points: u64,
    crow_fly_m: f64,
}

impl BlockTally {
    fn new() -> Self {
        Self {
            succeeded: 0,
            ignored: 0,
            geometry_points: 0,
            crow_fly_m: 0.0,
        }
    }

    /// Counts one row. `ends` are its origin and destination, given when
    /// the request returns geometry.
    fn add(
        &mut self,
        status: BatchItemStatus,
        geometry: Option<&Vec<[f64; 3]>>,
        ends: Option<(&LabeledPoint, &LabeledPoint)>,
    ) {
        match status {
            BatchItemStatus::Succeeded => self.succeeded += 1,
            BatchItemStatus::Ignored => self.ignored += 1,
            BatchItemStatus::Failed => {}
        }
        if let (Some(geometry), Some((origin, destination))) = (geometry, ends) {
            self.geometry_points += geometry.len() as u64;
            self.crow_fly_m += crow_fly_m(origin, destination);
        }
    }

    /// Bytes of geometry that a route holds per metre between its ends.
    /// A long route has about as many points per metre as a short one, so
    /// the distance tells the size of a route before it is searched.
    fn geometry_bytes_per_metre(&self) -> f64 {
        let points = if self.crow_fly_m < POINTS_PER_METRE_SAMPLE_M {
            PRIOR_POINTS_PER_METRE
        } else {
            self.geometry_points as f64 / self.crow_fly_m * POINTS_PER_METRE_MARGIN
        };
        GEOMETRY_POINT_BYTES * points
    }

    /// What a block costs whose routes with geometry span `reach_m` as the
    /// crow flies; `None` for a request without geometry.
    fn cost(&self, plan: &BudgetPlan, edge_count: usize, reach_m: Option<f64>) -> BlockCost {
        let geometry = reach_m.map_or(0.0, |reach_m| self.geometry_bytes_per_metre() * reach_m);
        BlockCost {
            cell: CELL_BYTES.saturating_add(geometry as u64),
            endpoint: if plan.test_sized {
                0
            } else {
                endpoint_bytes(edge_count)
            },
        }
    }
}

fn crow_fly_m(origin: &LabeledPoint, destination: &LabeledPoint) -> f64 {
    let metres = haversine_meters(origin.lon, origin.lat, destination.lon, destination.lat);
    if metres.is_finite() { metres } else { 0.0 }
}

/// The longest distance between two of `points` cannot exceed the diagonal
/// of their bounding box, in metres.
fn span_m<'a>(points: impl IntoIterator<Item = &'a LabeledPoint>) -> f64 {
    let mut min = (f64::INFINITY, f64::INFINITY);
    let mut max = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for point in points {
        if point.lon.is_finite() && point.lat.is_finite() {
            min = (min.0.min(point.lon), min.1.min(point.lat));
            max = (max.0.max(point.lon), max.1.max(point.lat));
        }
    }
    if min.0 > max.0 {
        return 0.0;
    }
    haversine_meters(min.0, min.1, max.0, max.1)
}

/// Rows and columns of a block of a `rows x columns` matrix that costs at
/// most `bytes`. Every block repeats the endpoint searches of its rows and
/// columns, so a block takes a whole side when that side is short, and is
/// square when neither is: that shape needs the fewest searches.
fn block_shape(rows: usize, columns: usize, bytes: u64, cost: BlockCost) -> (usize, usize) {
    let (bytes, cell, endpoint) = (bytes as f64, cost.cell.max(1) as f64, cost.endpoint as f64);
    // The side `n` of a square block: cell * n^2 + 2 * endpoint * n = bytes.
    let side = (((endpoint * endpoint + cell * bytes).sqrt() - endpoint) / cell).max(1.0) as usize;
    // The long side of a block that takes the other side, `short`, whole.
    let fit = |short: usize| {
        let short = short.max(1) as f64;
        ((bytes - short * endpoint) / (short * cell + endpoint)).max(1.0) as usize
    };
    if columns <= side {
        (fit(columns).clamp(1, rows.max(1)), columns)
    } else if rows <= side {
        (rows, fit(rows).clamp(1, columns))
    } else {
        (side, side)
    }
}

fn coordinates(points: &[LabeledPoint]) -> Vec<(f64, f64)> {
    points.iter().map(|point| (point.lon, point.lat)).collect()
}

/// Routes the matrix block by block under `budget`.
pub(super) fn matrix(
    context: &BatchRouteContext<'_>,
    origins: &PointSetDocument,
    destinations: &PointSetDocument,
    origin_refs: &[SnapRef],
    destination_refs: &[SnapRef],
    budget: MemoryBudget,
    mut sink: Option<&mut MatrixSink<'_>>,
) -> Result<TiledRows<MatrixCellResult>> {
    let (rows, columns) = (origins.points.len(), destinations.points.len());
    let plan = BudgetPlan::new(budget, WORKER_BYTES);
    let row_order = tile_order(&coordinates(&origins.points));
    let column_order = tile_order(&coordinates(&destinations.points));
    let geometry = !matches!(
        context.returns.geometry,
        netweevil_profile::ReturnGeometry::None
    );
    // A block may pair the two tiles that lie farthest apart, so every
    // block is sized for routes that span the whole request.
    let reach_m = geometry.then(|| span_m(origins.points.iter().chain(&destinations.points)));
    plan.run(|| {
        let stage = progress::stage(context.unit, (rows * columns) as u64);
        let mut collected = sink
            .is_none()
            .then(|| (0..rows * columns).map(|_| None).collect::<Vec<_>>());
        let mut tally = BlockTally::new();
        let mut next_row = 0;
        while next_row < rows {
            let (block_rows, block_columns) = block_shape(
                rows,
                columns,
                plan.block_bytes,
                tally.cost(&plan, context.topology.edge_count(), reach_m),
            );
            let block_rows = block_rows.min(rows - next_row);
            let row_block = &row_order[next_row..next_row + block_rows];
            for column_block in column_order.chunks(block_columns.max(1)) {
                stage.check()?;
                let width = column_block.len();
                let origin_of = |index: usize| row_block[index / width] as usize;
                let destination_of = |index: usize| column_block[index % width] as usize;
                let cells = resolve_batch_routes(
                    context,
                    row_block.len() * width,
                    |index| {
                        (
                            &origin_refs[origin_of(index)],
                            &destination_refs[destination_of(index)],
                        )
                    },
                    |index, route| {
                        matrix_cell_result(
                            &origins.points[origin_of(index)].id,
                            &destinations.points[destination_of(index)].id,
                            route,
                        )
                    },
                )?;
                for (index, cell) in cells.iter().enumerate() {
                    let ends = geometry.then(|| {
                        (
                            &origins.points[origin_of(index)],
                            &destinations.points[destination_of(index)],
                        )
                    });
                    tally.add(cell.status, cell.geometry.as_ref(), ends);
                }
                stage.advance(cells.len() as u64);
                match (&mut sink, &mut collected) {
                    (Some(sink), _) => sink(MatrixBlock {
                        origin_indices: row_block.iter().map(|&row| row as usize).collect(),
                        destination_indices: column_block
                            .iter()
                            .map(|&column| column as usize)
                            .collect(),
                        cells,
                    })?,
                    (None, Some(collected)) => {
                        for (index, cell) in cells.into_iter().enumerate() {
                            collected[origin_of(index) * columns + destination_of(index)] =
                                Some(cell);
                        }
                    }
                    (None, None) => unreachable!("rows are collected without a sink"),
                }
                release_search_scratch(context.topology.edge_count());
            }
            next_row += block_rows;
        }
        Ok(TiledRows {
            rows: collected
                .unwrap_or_default()
                .into_iter()
                .map(|cell| cell.expect("every cell is in one block"))
                .collect(),
            succeeded: tally.succeeded,
            ignored: tally.ignored,
        })
    })?
}

/// Routes the pairs block by block under `budget`. The pairs are taken in
/// the tile order of their origins, and of their destinations within one
/// origin tile, so a block's pairs share their endpoint searches.
pub(super) fn od_pairs(
    context: &BatchRouteContext<'_>,
    document: &OdPairsDocument,
    origin_refs: &[SnapRef],
    destination_refs: &[SnapRef],
    budget: MemoryBudget,
    mut sink: Option<&mut OdSink<'_>>,
) -> Result<TiledRows<OdPairResult>> {
    let count = document.pairs.len();
    let plan = BudgetPlan::new(budget, WORKER_BYTES);
    let origin_keys = tile_keys(
        &document
            .pairs
            .iter()
            .map(|pair| (pair.origin.lon, pair.origin.lat))
            .collect::<Vec<_>>(),
    );
    let destination_keys = tile_keys(
        &document
            .pairs
            .iter()
            .map(|pair| (pair.destination.lon, pair.destination.lat))
            .collect::<Vec<_>>(),
    );
    let mut order = (0..count).collect::<Vec<_>>();
    order.sort_by_key(|&index| (origin_keys[index], destination_keys[index], index));
    let geometry = !matches!(
        context.returns.geometry,
        netweevil_profile::ReturnGeometry::None
    );
    plan.run(|| {
        let stage = progress::stage(context.unit, count as u64);
        let mut collected = sink
            .is_none()
            .then(|| (0..count).map(|_| None).collect::<Vec<_>>());
        let mut tally = BlockTally::new();
        let mut next = 0;
        while next < count {
            stage.check()?;
            // The block grows while its pairs, their distinct endpoints and
            // the geometry of their routes fit; it always takes one pair.
            let cost = tally.cost(&plan, context.topology.edge_count(), None);
            let geometry_per_metre = if geometry {
                tally.geometry_bytes_per_metre()
            } else {
                0.0
            };
            let mut geometry_bytes = 0.0;
            let mut seen_origins = std::collections::HashSet::<usize>::new();
            let mut seen_destinations = std::collections::HashSet::<usize>::new();
            let mut size = 0;
            while next + size < count {
                let index = order[next + size];
                let origin = origin_refs[index].as_ref().ok();
                let destination = destination_refs[index].as_ref().ok();
                let new_endpoints =
                    usize::from(origin.is_some_and(|id| !seen_origins.contains(id)))
                        + usize::from(
                            destination.is_some_and(|id| !seen_destinations.contains(id)),
                        );
                let endpoints = seen_origins.len() + seen_destinations.len() + new_endpoints;
                let pair = &document.pairs[index];
                let pair_geometry =
                    geometry_per_metre * crow_fly_m(&pair.origin, &pair.destination);
                let bytes = cost
                    .bytes(size + 1, endpoints)
                    .saturating_add((geometry_bytes + pair_geometry) as u64);
                if size > 0 && bytes > plan.block_bytes {
                    break;
                }
                geometry_bytes += pair_geometry;
                seen_origins.extend(origin.copied());
                seen_destinations.extend(destination.copied());
                size += 1;
            }
            let block = &order[next..next + size];
            let pairs = resolve_batch_routes(
                context,
                block.len(),
                |index| (&origin_refs[block[index]], &destination_refs[block[index]]),
                |index, route| od_pair_result(&document.pairs[block[index]], route),
            )?;
            for (&index, pair) in block.iter().zip(&pairs) {
                let request = &document.pairs[index];
                let ends = geometry.then_some((&request.origin, &request.destination));
                tally.add(pair.status, pair.geometry.as_ref(), ends);
            }
            stage.advance(pairs.len() as u64);
            match (&mut sink, &mut collected) {
                (Some(sink), _) => sink(OdBlock {
                    pair_indices: block.to_vec(),
                    pairs,
                })?,
                (None, Some(collected)) => {
                    for (&index, pair) in block.iter().zip(pairs) {
                        collected[index] = Some(pair);
                    }
                }
                (None, None) => unreachable!("rows are collected without a sink"),
            }
            release_search_scratch(context.topology.edge_count());
            next += size;
        }
        Ok(TiledRows {
            rows: collected
                .unwrap_or_default()
                .into_iter()
                .map(|pair| pair.expect("every pair is in one block"))
                .collect(),
            succeeded: tally.succeeded,
            ignored: tally.ignored,
        })
    })?
}

#[cfg(test)]
mod tests {
    use super::{
        BlockCost, BlockTally, CELL_BYTES, GEOMETRY_POINT_BYTES, POINTS_PER_METRE_MARGIN,
        PRIOR_POINTS_PER_METRE, WORKER_BYTES, block_shape, span_m,
    };
    use crate::low_memory::BudgetPlan;
    use crate::{BatchItemStatus, LabeledPoint};

    fn point(lon: f64, lat: f64) -> LabeledPoint {
        LabeledPoint {
            id: "p".to_string(),
            lon,
            lat,
            z: None,
        }
    }

    #[test]
    fn blocks_with_geometry_are_sized_by_the_distance_their_routes_span() {
        let plan = BudgetPlan::new("1GB".parse().unwrap(), WORKER_BYTES);
        let mut tally = BlockTally::new();
        // Without geometry a cell costs its record and row.
        assert_eq!(tally.cost(&plan, 1_000, None).cell, CELL_BYTES);
        // Before any route is seen the prior sizes a 100 km route.
        let prior = (GEOMETRY_POINT_BYTES * PRIOR_POINTS_PER_METRE * 100_000.0) as u64;
        assert_eq!(
            tally.cost(&plan, 1_000, Some(100_000.0)).cell,
            CELL_BYTES + prior
        );

        // One degree of latitude is 111 km, more than the sample the prior
        // waits for: 500 points on it become the measure, with the margin.
        let (origin, destination) = (point(5.0, 52.0), point(5.0, 53.0));
        let route = vec![[0.0; 3]; 500];
        tally.add(
            BatchItemStatus::Succeeded,
            Some(&route),
            Some((&origin, &destination)),
        );
        let metres = span_m([&origin, &destination]);
        assert!((metres - 111_195.0).abs() < 100.0, "{metres}");
        let learned = GEOMETRY_POINT_BYTES * 500.0 / metres * POINTS_PER_METRE_MARGIN;
        assert_eq!(tally.geometry_bytes_per_metre(), learned);
        assert_eq!(
            tally.cost(&plan, 1_000, Some(200_000.0)).cell,
            CELL_BYTES + (learned * 200_000.0) as u64
        );
        // A row without geometry counts its status only.
        tally.add(
            BatchItemStatus::Ignored,
            None,
            Some((&origin, &destination)),
        );
        assert_eq!(tally.geometry_bytes_per_metre(), learned);
        assert_eq!((tally.succeeded, tally.ignored), (1, 1));
    }

    #[test]
    fn the_span_of_a_request_is_the_diagonal_of_its_points() {
        assert_eq!(span_m(std::iter::empty()), 0.0);
        assert_eq!(span_m([&point(5.0, 52.0)]), 0.0);
        // Points that are not finite do not widen the box.
        let points = [point(5.0, 52.0), point(f64::NAN, 80.0), point(5.0, 53.0)];
        assert!((span_m(&points) - 111_195.0).abs() < 100.0);
    }

    fn cells(rows: usize, columns: usize, cells: u64) -> (usize, usize) {
        let cost = BlockCost {
            cell: 1,
            endpoint: 0,
        };
        block_shape(rows, columns, cells, cost)
    }

    #[test]
    fn blocks_take_a_whole_short_side_and_are_square_otherwise() {
        // Few columns: whole rows.
        assert_eq!(cells(1_000, 10, 400), (40, 10));
        // Few rows: every row, columns in tiles.
        assert_eq!(cells(10, 1_000, 400), (10, 40));
        // Neither side fits: square blocks.
        assert_eq!(cells(1_000, 1_000, 400), (20, 20));
        // A block never exceeds the matrix and always holds a cell.
        assert_eq!(cells(3, 4, 1_000_000), (3, 4));
        assert_eq!(cells(5, 7, 0), (1, 1));
        assert_eq!(cells(2, 100, 50), (2, 25));
    }

    #[test]
    fn blocks_leave_room_for_their_endpoint_searches() {
        let cost = BlockCost {
            cell: 10,
            endpoint: 1_000,
        };
        // 10 n^2 + 2,000 n = 120,000 has the root n = 48.
        let (rows, columns) = block_shape(1_000, 1_000, 120_000, cost);
        assert_eq!((rows, columns), (48, 48));
        assert!(cost.bytes(rows * columns, rows + columns) <= 120_000);
        // Ten whole columns: rows of 100 bytes and one endpoint each.
        let (rows, columns) = block_shape(1_000, 10, 120_000, cost);
        assert_eq!((rows, columns), (100, 10));
        assert!(cost.bytes(rows * columns, rows + columns) <= 120_000);
    }
}
