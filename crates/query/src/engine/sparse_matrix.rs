//! Sparse many-to-many travel costs within a cutoff, for optimizers whose
//! problems are far larger than they are dense: a hundred thousand demand
//! points against a few thousand sites, of which each point can use the
//! handful within reach.

use anyhow::Result;
use rayon::prelude::*;

use crate::*;

/// Costs between every row and column point whose best path is within the
/// limits.
#[derive(Debug, Clone)]
pub struct SparseCostRequest<'a> {
    /// The streamed side; any size.
    pub rows: &'a [LabeledPoint],
    /// The indexed side; work and memory grow with it, so it should be
    /// the smaller one.
    pub columns: &'a [LabeledPoint],
    /// Paths run from rows to columns when set, from columns to rows
    /// otherwise.
    pub rows_are_origins: bool,
    pub snap: SnapOptions,
    /// Without a model the profile's generalized cost is optimized and no
    /// money is reported.
    pub cost_model: Option<&'a CostModel>,
    /// Keep pairs whose optimized cost is at most this.
    pub max_cost: Option<f64>,
    /// Keep pairs whose best path takes at most this long.
    pub max_time_s: Option<f64>,
    /// Keep pairs whose best path is at most this long.
    pub max_distance_m: Option<f64>,
}

/// Compressed rows: the columns of row `i` are
/// `column[offsets[i]..offsets[i + 1]]`, ascending, with parallel values of
/// the best path of each pair. The path minimizes `cost`, exactly as
/// [`PreparedRoutingEngine::cost_matrix`] does; pairs without a path or
/// beyond a limit are absent.
#[derive(Debug, Clone, PartialEq)]
pub struct SparseCostMatrix {
    pub rows: usize,
    pub columns: usize,
    pub offsets: Vec<usize>,
    pub column: Vec<u32>,
    /// The optimized objective: the profile's generalized cost, or the
    /// objective of the cost model.
    pub cost: Vec<f32>,
    /// Travel time in seconds, turn and signal delays included.
    pub time_s: Vec<f32>,
    pub distance_m: Vec<f32>,
    /// Money of the path, start fee included; `None` without a cost model.
    pub money: Option<Vec<f32>>,
    /// Points with no network position within the snap distance.
    pub unsnapped_rows: Vec<u32>,
    pub unsnapped_columns: Vec<u32>,
    pub stats: SparseMatrixStats,
}

impl SparseCostMatrix {
    pub fn row(&self, row: usize) -> std::ops::Range<usize> {
        self.offsets[row]..self.offsets[row + 1]
    }

    pub fn len(&self) -> usize {
        self.column.len()
    }

    pub fn is_empty(&self) -> bool {
        self.column.is_empty()
    }
}

struct Entry {
    column: u32,
    cost: f32,
    time_s: f32,
    distance_m: f32,
    money: f32,
}

impl PreparedRoutingEngine {
    /// Cost, time, distance and money of every row and column pair within
    /// the request's limits.
    ///
    /// Searches are pruned at a bound on the optimized cost that the
    /// limits imply, so the work follows the size of the answer rather
    /// than `rows x columns`; `stats.search_bound` reports it. Values equal
    /// [`Self::cost_matrix`] for the same pairs.
    pub fn sparse_cost_matrix(&self, request: &SparseCostRequest<'_>) -> Result<SparseCostMatrix> {
        for (name, limit) in [
            ("max_cost", request.max_cost),
            ("max_time_s", request.max_time_s),
            ("max_distance_m", request.max_distance_m),
        ] {
            anyhow::ensure!(
                limit.is_none_or(|limit| limit >= 0.0),
                "{name} must be non-negative"
            );
        }
        anyhow::ensure!(
            request.columns.len() < u32::MAX as usize && request.rows.len() < u32::MAX as usize,
            "too many points"
        );
        // Only total money is reported, so models that differ in
        // `breakdown` alone share one engine.
        let engine = match request.cost_model {
            Some(model) if self.cost_model().is_none() && model.breakdown => {
                let mut model = model.clone();
                model.breakdown = false;
                Some(self.cost_model_engine(&model)?)
            }
            Some(model) if self.cost_model().is_none() => Some(self.cost_model_engine(model)?),
            _ => None,
        };
        let engine = engine.as_deref().unwrap_or(self);
        engine.sparse_cost_matrix_here(request)
    }

    fn sparse_cost_matrix_here(&self, request: &SparseCostRequest<'_>) -> Result<SparseCostMatrix> {
        let cost_model = self.cost_model();
        let limits = SparseLimits {
            max_cost: request.max_cost.unwrap_or(f64::INFINITY),
            max_time_s: request.max_time_s.unwrap_or(f64::INFINITY),
            max_distance_m: request.max_distance_m.unwrap_or(f64::INFINITY),
        };
        let topology = self.topology.as_ref();
        let metrics = self.metrics.as_ref();
        let graph = &self.default_routing_graph;
        if graph.acceleration.is_none() || cost_model.is_some_and(|cost| cost.model().breakdown) {
            return self.sparse_from_dense(request, &limits);
        }
        let component = match cost_model {
            Some(_) => Some(
                metrics
                    .components
                    .iter()
                    .position(|component| component.name == MONEY_EDGES_COMPONENT)
                    .ok_or_else(|| anyhow::anyhow!("the cost model metric carries no money"))?,
            ),
            None => None,
        };
        let started = std::time::Instant::now();
        let snap = |points: &[LabeledPoint], is_origin: bool| {
            intern_candidate_sets(
                points
                    .par_iter()
                    .map(|point| {
                        snap_candidates_with_options(
                            topology,
                            graph,
                            point,
                            &request.snap,
                            is_origin,
                        )
                        .map_err(|_| route_snap_failure(point, request.snap.max_distance_m))
                    })
                    .collect(),
            )
        };
        let (row_refs, row_sets) = snap(request.rows, request.rows_are_origins);
        let (column_refs, column_sets) = snap(request.columns, !request.rows_are_origins);
        let snap_ms = started.elapsed().as_secs_f64() * 1000.0;
        let unsnapped = |refs: &[std::result::Result<usize, AnalysisFailure>]| {
            refs.iter()
                .enumerate()
                .filter(|(_, set)| set.is_err())
                .map(|(index, _)| index as u32)
                .collect::<Vec<_>>()
        };
        let Some(mut totals) = sparse_many_to_many_totals(&SparseTotalsRequest {
            topology,
            metrics,
            routing_graph: graph,
            snap_max_distance_m: request.snap.max_distance_m,
            row_sets: &row_sets,
            column_sets: &column_sets,
            rows_are_origins: request.rows_are_origins,
            component,
            limits,
        }) else {
            return self.sparse_from_dense(request, &limits);
        };
        totals.stats.snap_ms = snap_ms;

        // Columns of each column set, ascending.
        let mut set_columns = vec![Vec::<u32>::new(); column_sets.len()];
        for (column, set) in column_refs.iter().enumerate() {
            if let Ok(set) = set {
                set_columns[*set].push(column as u32);
            }
        }
        let start_fee = |point: &LabeledPoint| {
            cost_model.map_or(0.0, |cost| cost.start_fee_at(point.lon, point.lat))
        };
        let column_fees = if request.rows_are_origins {
            Vec::new()
        } else {
            request.columns.iter().map(start_fee).collect::<Vec<_>>()
        };
        let rows = request
            .rows
            .par_iter()
            .zip(&row_refs)
            .map(|(point, set)| {
                let Ok(set) = set else {
                    return Vec::new();
                };
                let row_fee = if request.rows_are_origins {
                    start_fee(point)
                } else {
                    0.0
                };
                let mut entries = Vec::new();
                for (column_set, path) in &totals.rows[*set] {
                    for &column in &set_columns[*column_set as usize] {
                        let fee = if request.rows_are_origins {
                            row_fee
                        } else {
                            column_fees[column as usize]
                        };
                        entries.push(Entry {
                            column,
                            cost: path.cost as f32,
                            time_s: path.time_s as f32,
                            distance_m: path.distance_m as f32,
                            money: cost_model.map_or(0.0, |cost| {
                                cost.money_of_edges(path.component, path.time_s, fee) as f32
                            }),
                        });
                    }
                }
                entries.sort_unstable_by_key(|entry| entry.column);
                entries
            })
            .collect::<Vec<_>>();
        let mut matrix = assemble(
            request.rows.len(),
            request.columns.len(),
            rows,
            cost_model.is_some(),
        );
        matrix.unsnapped_rows = unsnapped(&row_refs);
        matrix.unsnapped_columns = unsnapped(&column_refs);
        matrix.stats = totals.stats;
        matrix.stats.cells = matrix.len();
        Ok(matrix)
    }

    /// The dense matrix filtered by the limits, for engines without a
    /// hierarchy. Rows are processed in blocks to bound memory.
    fn sparse_from_dense(
        &self,
        request: &SparseCostRequest<'_>,
        limits: &SparseLimits,
    ) -> Result<SparseCostMatrix> {
        const BLOCK_CELLS: usize = 1 << 20;
        let block = (BLOCK_CELLS / request.columns.len().max(1)).max(1);
        let mut rows = Vec::with_capacity(request.rows.len());
        let mut has_money = false;
        for chunk in request.rows.chunks(block) {
            let (origins, destinations) = if request.rows_are_origins {
                (chunk, request.columns)
            } else {
                (request.columns, chunk)
            };
            let dense = self.cost_matrix(&CostMatrixRequest {
                origins,
                destinations,
                snap: request.snap.clone(),
                cost_model: request.cost_model,
            })?;
            has_money = dense.money.is_some();
            for row in 0..chunk.len() {
                let mut entries = Vec::new();
                for column in 0..request.columns.len() {
                    let index = if request.rows_are_origins {
                        dense.index(row, column)
                    } else {
                        dense.index(column, row)
                    };
                    let (cost, time_s, distance_m) = (
                        dense.cost[index],
                        dense.time_s[index],
                        dense.distance_m[index],
                    );
                    if !cost.is_finite()
                        || cost > limits.max_cost
                        || time_s > limits.max_time_s
                        || distance_m > limits.max_distance_m
                    {
                        continue;
                    }
                    entries.push(Entry {
                        column: column as u32,
                        cost: cost as f32,
                        time_s: time_s as f32,
                        distance_m: distance_m as f32,
                        money: dense
                            .money
                            .as_ref()
                            .map_or(0.0, |money| money[index] as f32),
                    });
                }
                rows.push(entries);
            }
        }
        Ok(assemble(
            request.rows.len(),
            request.columns.len(),
            rows,
            has_money,
        ))
    }
}

fn assemble(
    rows: usize,
    columns: usize,
    entries: Vec<Vec<Entry>>,
    with_money: bool,
) -> SparseCostMatrix {
    let cells = entries.iter().map(Vec::len).sum();
    let mut matrix = SparseCostMatrix {
        rows,
        columns,
        offsets: Vec::with_capacity(rows + 1),
        column: Vec::with_capacity(cells),
        cost: Vec::with_capacity(cells),
        time_s: Vec::with_capacity(cells),
        distance_m: Vec::with_capacity(cells),
        money: with_money.then(|| Vec::with_capacity(cells)),
        unsnapped_rows: Vec::new(),
        unsnapped_columns: Vec::new(),
        stats: SparseMatrixStats {
            cells,
            ..Default::default()
        },
    };
    matrix.offsets.push(0);
    for row in entries {
        for entry in row {
            matrix.column.push(entry.column);
            matrix.cost.push(entry.cost);
            matrix.time_s.push(entry.time_s);
            matrix.distance_m.push(entry.distance_m);
            if let Some(money) = matrix.money.as_mut() {
                money.push(entry.money);
            }
        }
        matrix.offsets.push(matrix.column.len());
    }
    matrix
}
