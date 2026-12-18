//! Sparse many-to-many travel costs within a cutoff, for optimizers whose
//! problems are far larger than they are dense: a hundred thousand demand
//! points against a few thousand sites, of which each point can use the
//! handful within reach.

use std::sync::Arc;

use anyhow::Result;
use netweevil_core::progress;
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

struct TimeLimitPlan {
    /// Per row set, the column sets that can be within the time limit.
    candidates: Vec<Vec<u32>>,
    search_bound: f64,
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
        let snap_stage = progress::stage(
            SNAP_STAGE,
            (request.rows.len() + request.columns.len()) as u64,
        );
        let snap = |points: &[LabeledPoint], is_origin: bool| {
            presnap_points_parallel(
                topology,
                graph,
                points,
                &request.snap,
                is_origin,
                &snap_stage,
            )
            .map(intern_candidate_sets)
        };
        let (row_refs, row_sets) = snap(request.rows, request.rows_are_origins)?;
        let (column_refs, column_sets) = snap(request.columns, !request.rows_are_origins)?;
        drop(snap_stage);
        let snap_ms = started.elapsed().as_secs_f64() * 1000.0;
        let unsnapped = |refs: &[std::result::Result<usize, AnalysisFailure>]| {
            refs.iter()
                .enumerate()
                .filter(|(_, set)| set.is_err())
                .map(|(index, _)| index as u32)
                .collect::<Vec<_>>()
        };
        let kernel = SparseTotalsRequest {
            topology,
            metrics,
            routing_graph: graph,
            snap_max_distance_m: request.snap.max_distance_m,
            row_sets: &row_sets,
            column_sets: &column_sets,
            rows_are_origins: request.rows_are_origins,
            component,
            limits,
            row_candidates: None,
            search_bound: None,
        };
        let started = std::time::Instant::now();
        let plan = if limits.max_time_s.is_finite() {
            self.time_limit_plan(&kernel)?
        } else {
            None
        };
        let candidate_ms = started.elapsed().as_secs_f64() * 1000.0;
        let totals = match &plan {
            Some(plan) => sparse_many_to_many_totals(&SparseTotalsRequest {
                row_candidates: Some(&plan.candidates),
                search_bound: Some(plan.search_bound),
                ..kernel
            }),
            None => sparse_many_to_many_totals(&kernel),
        }?;
        let Some(mut totals) = totals else {
            return self.sparse_from_dense(request, &limits);
        };
        totals.stats.snap_ms = snap_ms;
        if let Some(plan) = &plan {
            totals.stats.candidate_cells = Some(plan.candidates.iter().map(Vec::len).sum());
            totals.stats.candidate_ms = candidate_ms;
        }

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

    /// This engine with travel time as its objective: edges cost their
    /// travel time, turns their seconds, and nothing else is charged. Its
    /// path costs are the least travel time between two points, a lower
    /// bound on the time of the path any objective prefers.
    fn travel_time_engine(&self) -> Result<Arc<PreparedRoutingEngine>> {
        self.cost_engines
            .get_or_build(("\u{0}travel-time".to_string(), false), || {
                let mut derived = self.metrics.as_ref().clone();
                derived.edge_metrics.par_iter_mut().for_each(|metric| {
                    if metric.generalized_cost().is_some() {
                        metric.set_generalized_cost(Some(
                            metric.travel_time_s().unwrap_or_default().max(0.0),
                        ));
                    }
                });
                derived.turn_costs.cost_time_weight = 1.0;
                derived.turn_costs.destination_only_penalty_s = 0.0;
                if let Some(acceleration) = derived.acceleration.as_mut() {
                    acceleration.upward_weight = Default::default();
                    acceleration.downward_weight = Default::default();
                    acceleration.cost_weights_overflow = None;
                }
                self.derive_engine(Arc::new(derived), false)
            })
    }

    /// How to answer a request with a travel-time limit without searching
    /// the whole network: the cells that can be within the limit, and a
    /// bound on the objective that covers nearly all of them.
    ///
    /// A profile's objective admits no useful bound from a time limit (one
    /// penalized turn costs more than an hour of driving), so the pruning
    /// runs where it is exact: on the travel-time objective, whose path
    /// costs are lower bounds on the time of the paths the profile
    /// prefers. Cells beyond the limit there are beyond it for certain.
    /// The rest are searched on the profile's objective up to a bound
    /// taken from a sample; a candidate cell that costs more is routed on
    /// its own, so the bound is a matter of speed only.
    fn time_limit_plan(&self, kernel: &SparseTotalsRequest<'_>) -> Result<Option<TimeLimitPlan>> {
        /// Row and column sets of the sample that sets the bound.
        const SAMPLE_ROWS: usize = 1024;
        const SAMPLE_COLUMNS: usize = 32;
        let limits = kernel.limits;
        let time_engine = self.travel_time_engine()?;
        let sample = |sets: &[Vec<SnappedPoint>], count: usize| -> Vec<Vec<SnappedPoint>> {
            let step = sets.len().div_ceil(count).max(1);
            sets.iter().step_by(step).cloned().collect()
        };
        let sample_rows = sample(kernel.row_sets, SAMPLE_ROWS);
        let sample_columns = sample(kernel.column_sets, SAMPLE_COLUMNS);
        // Hierarchy weights are rounded per arc.
        let slack = limits.max_time_s * 0.01 + 2.0;
        // The argument needs the objective to be at most the time of its
        // own paths; give up on a metric where a sample shows it is not.
        // A quarter of the sample rows is enough to see that.
        let check_rows = sample(&sample_rows, SAMPLE_ROWS / 4);
        // The two samples are small runs of the kernel. A stage without a
        // total covers each, so the stages of the kernel count nothing.
        let sampling = progress::stage("time limit sample", 0);
        let Some(checked) = sparse_many_to_many_totals(&SparseTotalsRequest {
            metrics: time_engine.metrics.as_ref(),
            routing_graph: &time_engine.default_routing_graph,
            row_sets: &check_rows,
            column_sets: &sample_columns,
            component: None,
            limits: SparseLimits {
                max_cost: limits.max_time_s + slack,
                max_time_s: f64::INFINITY,
                max_distance_m: f64::INFINITY,
            },
            ..*kernel
        })?
        else {
            return Ok(None);
        };
        drop(sampling);
        let is_lower_bound = checked.rows.par_iter().all(|cells| {
            cells
                .iter()
                .all(|(_, totals)| totals.cost <= totals.time_s * 1.001 + 0.5)
        });
        if !is_lower_bound {
            return Ok(None);
        }
        // Only which cells can be within the limit is needed here, not
        // their totals: see `cells_within`.
        let Some(candidates) = cells_within(&ReachRequest {
            routing_graph: &time_engine.default_routing_graph,
            semantics_graph: kernel.routing_graph,
            snap_max_distance_m: kernel.snap_max_distance_m,
            row_sets: kernel.row_sets,
            column_sets: kernel.column_sets,
            rows_are_origins: kernel.rows_are_origins,
            max_cost: limits.max_time_s + slack,
        })?
        else {
            return Ok(None);
        };

        let sampling = progress::stage("time limit sample", 0);
        let sampled = sparse_many_to_many_totals(&SparseTotalsRequest {
            row_sets: &sample_rows,
            column_sets: &sample_columns,
            limits: SparseLimits {
                max_cost: f64::INFINITY,
                max_time_s: f64::INFINITY,
                max_distance_m: f64::INFINITY,
            },
            ..*kernel
        })?;
        drop(sampling);
        let largest = sampled
            .iter()
            .flat_map(|sampled| sampled.rows.iter().flatten())
            .filter(|(_, totals)| {
                totals.time_s <= limits.max_time_s
                    && totals.distance_m as f64 <= limits.max_distance_m
            })
            .map(|(_, totals)| totals.cost)
            .fold(None, |largest: Option<f64>, cost| {
                Some(largest.map_or(cost, |largest| largest.max(cost)))
            });
        let search_bound = largest
            .map_or(f64::INFINITY, |largest| largest * 1.25 + 1.0)
            .min(limits.max_cost);
        Ok(Some(TimeLimitPlan {
            candidates,
            search_bound,
        }))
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
        // The stages of the dense blocks open inside this one and count
        // nothing.
        let stage = progress::stage("matrix rows", request.rows.len() as u64);
        for chunk in request.rows.chunks(block) {
            stage.check()?;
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
            stage.advance(chunk.len() as u64);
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
