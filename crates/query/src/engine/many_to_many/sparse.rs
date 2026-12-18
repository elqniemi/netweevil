//! Sparse, cutoff-bounded many-to-many path totals.
//!
//! The dense kernel keeps one complete search space per endpoint, which
//! is the wrong shape for a hundred thousand rows against a few thousand
//! columns of which each row needs the few within a cutoff. Here the
//! columns are the bucket side: their search spaces are built once, pruned
//! at the cutoff, and inverted into per-state buckets. Rows are streamed:
//! each builds its pruned space, scans the buckets, emits the cells within
//! the limits and drops the space again, so memory is bounded by the
//! output.
//!
//! Results equal [`many_to_many_totals`] cell for cell. Snap candidates
//! make that the hard part: a cell uses the first candidate pair that has
//! a path, and a pruned search cannot tell "no path" from "beyond the
//! cutoff". A hub state settles it: an origin whose nearest candidate
//! reaches the hub and a destination whose nearest candidate the hub
//! reaches always connect through those candidates, so their cell is
//! decided from the pruned spaces alone. Cells touching any other point,
//! cells within one edge and cells whose hierarchy path runs over
//! restriction edges are routed by [`CellShared::route_cell`], the
//! per-cell path of the dense kernel.
//!
//! Which candidates are searched follows from the same argument. A set
//! may be reduced to its nearest attachment only when it is *strictly*
//! regular: none of its candidates connects to anything its nearest one
//! does not. The first pair with a path then always uses that attachment,
//! whatever the other set is. A set that only passes the plain test keeps
//! every candidate: against a point off the hub, the first pair with a
//! path can be one of its farther candidates.

use netweevil_core::DatasetAccelerationBundle;

use super::*;

static SPARSE_SPACE_SCRATCH: ScratchPool<SingleSourceEdgeSearchScratch> = ScratchPool::new();

/// Hub states tried before giving up on one that most states connect to.
const HUB_ATTEMPTS: usize = 16;

/// Limits on the cells a sparse request keeps; infinite when unset.
#[derive(Debug, Clone, Copy)]
pub(crate) struct SparseLimits {
    pub(crate) max_cost: f64,
    pub(crate) max_time_s: f64,
    pub(crate) max_distance_m: f64,
}

impl SparseLimits {
    fn admits(&self, totals: &PathTotals) -> bool {
        totals.cost <= self.max_cost
            && totals.time_s <= self.max_time_s
            && totals.distance_m as f64 <= self.max_distance_m
    }
}

pub(crate) struct SparseTotalsRequest<'a> {
    pub(crate) topology: &'a TopologyBundle,
    pub(crate) metrics: &'a CompiledProfileBundle,
    pub(crate) routing_graph: &'a RoutingGraph,
    pub(crate) snap_max_distance_m: f64,
    /// The streamed side.
    pub(crate) row_sets: &'a [Vec<SnappedPoint>],
    /// The bucket side; should be the smaller one.
    pub(crate) column_sets: &'a [Vec<SnappedPoint>],
    /// Paths run from rows to columns, or from columns to rows.
    pub(crate) rows_are_origins: bool,
    pub(crate) component: Option<usize>,
    pub(crate) limits: SparseLimits,
    /// Per row set, the ascending column sets that may be within the
    /// limits; every other cell is known to be outside them. With it the
    /// searches may be pruned at any `search_bound`: a listed cell that
    /// does not join within the bound is routed on its own.
    pub(crate) row_candidates: Option<&'a [Vec<u32>]>,
    /// Bound on the optimized cost to prune at instead of the provable
    /// one. Only exact together with `row_candidates`.
    pub(crate) search_bound: Option<f64>,
}

/// What a sparse request did, for diagnostics and benchmarks.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct SparseMatrixStats {
    /// Bound on the optimized cost the searches were pruned at; `None`
    /// when the limits give no provable bound and the searches ran
    /// complete.
    pub search_bound: Option<f64>,
    /// Cells within the limits.
    pub cells: usize,
    /// Cells routed one by one: within one edge, over restriction edges or
    /// at points off the main network.
    pub explicit_cells: usize,
    /// Row and column points that do not connect through the hub.
    pub irregular_rows: usize,
    pub irregular_columns: usize,
    /// Entries of the column buckets.
    pub bucket_entries: usize,
    /// Cells a travel-time search could not rule out, when a time limit
    /// was answered that way; `search_bound` is then a sampled bound and
    /// candidate cells beyond it are among the explicit ones.
    pub candidate_cells: Option<usize>,
    pub candidate_ms: f64,
    pub snap_ms: f64,
    pub bucket_ms: f64,
    pub scan_ms: f64,
    pub explicit_ms: f64,
}

pub(crate) struct SparseTotals {
    /// Per row set, `(column set, totals)` in ascending column set order.
    pub(crate) rows: Vec<Vec<(u32, PathTotals)>>,
    pub(crate) stats: SparseMatrixStats,
}

/// A bound on the optimized cost of any path within the time and distance
/// limits: `cost <= ratio * limit + largest transition cost`, with `ratio`
/// the largest cost per second (or per metre) of any edge entered over any
/// transition. `None` when some costly step takes no time and no length,
/// so no such bound exists.
fn cost_bound(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    graph: &RoutingGraph,
    limits: &SparseLimits,
) -> Option<f64> {
    if !limits.max_time_s.is_finite() && !limits.max_distance_m.is_finite() {
        return limits.max_cost.is_finite().then_some(limits.max_cost);
    }
    let turn_table = graph.transition_turn_seconds();
    let ratio = |cost: f64, measure: f64| -> f64 {
        if cost <= 0.0 {
            0.0
        } else if measure > 0.0 {
            cost / measure
        } else {
            f64::INFINITY
        }
    };
    let (time_ratio, distance_ratio, max_transition) = (0..graph.edge_costs.len())
        .into_par_iter()
        .map(|edge| {
            let edge_cost = graph.edge_costs[edge];
            if !edge_cost.is_finite() {
                return (0.0_f64, 0.0_f64, 0.0_f64);
            }
            let time = |edge: usize| {
                metrics.edge_metrics[edge]
                    .travel_time_s()
                    .unwrap_or_default()
            };
            let length = |edge: usize| f64::from(topology.routing_edge(edge).length_m);
            let mut time_ratio = ratio(edge_cost, time(edge));
            let mut distance_ratio = ratio(edge_cost, length(edge));
            let mut max_transition = 0.0_f64;
            for transition in graph.transition_range(edge) {
                let next = graph.transition_edges[transition] as usize;
                let cost = graph.transition_costs[transition];
                if !cost.is_finite() || !graph.edge_costs[next].is_finite() {
                    continue;
                }
                let turn_s = match turn_table {
                    Some(table) => table.get(transition),
                    None => turn_penalty_seconds(topology, metrics, edge, next),
                };
                let arc_cost = cost + graph.edge_costs[next];
                time_ratio = time_ratio.max(ratio(arc_cost, time(next) + turn_s));
                distance_ratio = distance_ratio.max(ratio(arc_cost, length(next)));
                max_transition = max_transition.max(cost);
            }
            (time_ratio, distance_ratio, max_transition)
        })
        .reduce(
            || (0.0, 0.0, 0.0),
            |left, right| {
                (
                    left.0.max(right.0),
                    left.1.max(right.1),
                    left.2.max(right.2),
                )
            },
        );
    let bound = (time_ratio * limits.max_time_s)
        .min(distance_ratio * limits.max_distance_m)
        // `0 * inf` is NaN: a free network under an unset limit.
        .max(0.0)
        + max_transition;
    let bound = if bound.is_nan() { f64::INFINITY } else { bound };
    let bound = bound.min(limits.max_cost);
    bound.is_finite().then_some(bound)
}

/// Bit set over edge states.
struct EdgeSet(Vec<u64>);

impl EdgeSet {
    fn new(len: usize) -> Self {
        Self(vec![0; len.div_ceil(64)])
    }

    fn insert(&mut self, edge: usize) -> bool {
        let word = &mut self.0[edge / 64];
        let bit = 1_u64 << (edge % 64);
        let fresh = *word & bit == 0;
        *word |= bit;
        fresh
    }

    fn contains(&self, edge: usize) -> bool {
        self.0
            .get(edge / 64)
            .is_some_and(|word| word & (1 << (edge % 64)) != 0)
    }
}

/// States that reach a hub state and states the hub reaches.
struct HubReach {
    to_hub: EdgeSet,
    from_hub: EdgeSet,
}

/// Reach sets of a hub state that most usable states reach and are reached
/// from. A state that reaches the hub has a path to every state the hub
/// reaches.
fn hub_reach(graph: &RoutingGraph, source: &DatasetAccelerationBundle) -> Option<HubReach> {
    let edge_count = graph.edge_costs.len();
    let usable = graph
        .edge_costs
        .iter()
        .filter(|cost| cost.is_finite())
        .count();
    let reach = |hub: usize, forward: bool| -> (EdgeSet, usize) {
        let mut seen = EdgeSet::new(edge_count);
        seen.insert(hub);
        let mut stack = vec![hub as u32];
        let mut count = 1;
        while let Some(edge) = stack.pop() {
            let edge = edge as usize;
            if forward {
                for transition in graph.transition_range(edge) {
                    let next = graph.transition_edges[transition] as usize;
                    if graph.transition_costs[transition].is_finite()
                        && graph.edge_costs[next].is_finite()
                        && seen.insert(next)
                    {
                        count += 1;
                        stack.push(next as u32);
                    }
                }
            } else {
                for reverse in graph.reverse_transition_range(edge) {
                    let previous = graph.reverse_transition_edges[reverse] as usize;
                    if graph.reverse_transition_cost(reverse).is_finite()
                        && graph.edge_costs[previous].is_finite()
                        && seen.insert(previous)
                    {
                        count += 1;
                        stack.push(previous as u32);
                    }
                }
            }
        }
        (seen, count)
    };
    // Almost every usable state lies in the one large strongly connected
    // part, so a few states spread over the network find it.
    let _ = source;
    let step = (edge_count / HUB_ATTEMPTS).max(1);
    (0..edge_count)
        .skip(step / 2)
        .step_by(step)
        .filter_map(|start| {
            (start..edge_count)
                .chain(0..start)
                .find(|&edge| graph.edge_costs[edge].is_finite())
        })
        .find_map(|hub| {
            let (from_hub, forward_count) = reach(hub, true);
            if forward_count * 2 < usable {
                return None;
            }
            let (to_hub, backward_count) = reach(hub, false);
            (backward_count * 2 >= usable).then_some(HubReach { to_hub, from_hub })
        })
}

/// Whether the nearest candidate of the set connects to the hub on the
/// side its searches start from: an origin reaches the hub, a destination
/// is reached from it. Two such sets always have a path between their
/// nearest candidates, which therefore decide the cell.
///
/// `strict` also asks that no candidate can connect to anything the hub
/// side cannot: every origin candidate is reached from the hub, every
/// destination candidate reaches it. A cell of a strict set and a set
/// whose nearest candidate is off the hub is then still decided by the
/// strict set's nearest attachment.
fn set_is_regular(
    graph: &RoutingGraph,
    hub: &HubReach,
    set: &[SnappedPoint],
    as_origin: bool,
    strict: bool,
    snap_max_distance_m: f64,
) -> bool {
    let seeds = |point: &SnappedPoint| {
        if as_origin {
            origin_edge_seeds(graph, point)
        } else {
            destination_edge_seeds(graph, point)
        }
    };
    let (near, far) = if as_origin {
        (&hub.to_hub, &hub.from_hub)
    } else {
        (&hub.from_hub, &hub.to_hub)
    };
    let Some(first) = set.first() else {
        return false;
    };
    if set
        .iter()
        .any(|point| point.snap_distance_m > snap_max_distance_m)
        || !seeds(first).iter().any(|&(edge, _)| near.contains(edge))
    {
        return false;
    }
    !strict
        || set
            .iter()
            .all(|point| seeds(point).iter().all(|&(edge, _)| far.contains(edge)))
}

/// Indices of the candidates that share the physical attachment of the
/// nearest one.
fn primary_candidates(set: &[SnappedPoint]) -> impl Iterator<Item = usize> + '_ {
    set.iter()
        .enumerate()
        .filter(|(index, point)| *index == 0 || same_physical_attachment(point, &set[0]))
        .map(|(index, _)| index)
}

/// Identity of the edge or node a candidate sits on; two candidates can
/// only have a path within one edge when these agree.
fn site_key(point: &SnappedPoint) -> u64 {
    match point.snapped_edge_id {
        Some(edge) => u64::from(edge),
        None => (1 << 40) | u64::from(point.snapped_node_id),
    }
}

/// The upward search space of `seeds` without states costlier than
/// `bound`. Labels and parents equal those of the complete space: a state
/// within the bound is never improved through one beyond it.
fn bounded_space(
    graph: &RoutingGraph,
    seeds: &[(usize, f64)],
    forward: bool,
    bound: f64,
) -> CchSearchSpace {
    let acceleration = graph
        .acceleration
        .as_ref()
        .expect("sparse totals need a hierarchy");
    let source = acceleration.source.as_ref();
    SPARSE_SPACE_SCRATCH.with(|scratch| {
        scratch.prepare(graph.edge_costs.len());
        for &(edge_index, cost) in seeds {
            if cost <= bound && scratch.update(edge_index, cost, NO_PREVIOUS_ARC) {
                scratch.heap.push(State {
                    edge_index,
                    automaton_state: 0,
                    cost,
                    score: cost,
                });
            }
        }
        while let Some(State {
            edge_index, cost, ..
        }) = scratch.heap.pop()
        {
            if cost > scratch.cost(edge_index) {
                continue;
            }
            let rank = source.edge_rank[edge_index] as usize;
            let relax = |scratch: &mut SingleSourceEdgeSearchScratch, other: u32, weight: u32| {
                let next_cost = cost + netweevil_core::decode_cch_weight(weight);
                if next_cost > bound {
                    return;
                }
                let next_edge = source.edge_order[other as usize] as usize;
                if scratch.update(next_edge, next_cost, edge_index as u32) {
                    scratch.heap.push(State {
                        edge_index: next_edge,
                        automaton_state: 0,
                        cost: next_cost,
                        score: next_cost,
                    });
                }
            };
            if forward {
                for (head, weight) in acceleration.ranked.upward_row(rank) {
                    relax(scratch, head, weight);
                }
            } else {
                for (tail, weight) in acceleration.ranked.downward_row(rank) {
                    relax(scratch, tail, weight);
                }
            }
        }
        let labels = &scratch.labels;
        let mut entries = labels
            .touched
            .iter()
            .map(|&edge_index| CchSpaceEntry {
                edge_index,
                cost: labels.cost.get(edge_index as usize),
                arc: NO_SPACE_ARC,
                parent: labels.link.get(edge_index as usize),
            })
            .collect::<Vec<_>>();
        entries.sort_unstable_by_key(|entry| entry.edge_index);
        for index in 0..entries.len() {
            let neighbour = entries[index].parent;
            if neighbour == NO_PREVIOUS_ARC {
                continue;
            }
            let state = source.edge_rank[entries[index].edge_index as usize];
            let other = source.edge_rank[neighbour as usize];
            entries[index].arc = if forward {
                source.upward_position(other, state)
            } else {
                source.downward_position(state, other)
            }
            .expect("search-space parent is joined by a hierarchy arc")
                as u64;
            entries[index].parent = entries
                .binary_search_by_key(&neighbour, |entry| entry.edge_index)
                .expect("search-space parent is settled")
                as u32;
        }
        CchSearchSpace { entries }
    })
}

/// [`BackwardBuckets::scan`] that keeps joins within `limit` and lists the
/// slots it reached. `best` must hold `(inf, NO_PREVIOUS_ARC)` in every
/// slot not in `touched`.
fn scan_buckets(
    buckets: &BackwardBuckets,
    space: &CchSearchSpace,
    limit: f64,
    best: &mut [(f64, u32)],
    touched: &mut Vec<u32>,
) {
    for entry in &space.entries {
        let bucket = buckets.state_bucket[entry.edge_index as usize];
        if bucket == 0 {
            continue;
        }
        let bucket = bucket as usize - 1;
        for &(other_cost, slot) in
            &buckets.entries[buckets.first[bucket] as usize..buckets.first[bucket + 1] as usize]
        {
            let cost = entry.cost + other_cost;
            if cost > limit {
                continue;
            }
            let known = &mut best[slot as usize];
            if cost < known.0 {
                if known.1 == NO_PREVIOUS_ARC {
                    touched.push(slot);
                }
                *known = (cost, entry.edge_index);
            }
        }
    }
}

/// One candidate of a row set after its scan.
struct RowScan {
    candidate: usize,
    space: CchSearchSpace,
    totals: Option<Vec<EntryTotals>>,
}

struct RowWorker<'a> {
    cache: ArcSummaryCache<'a>,
    /// Scan results per scanned candidate, by bucket id.
    best: Vec<Vec<(f64, u32)>>,
    touched: Vec<Vec<u32>>,
    /// Row number plus one of the last row that listed a column set.
    listed: Vec<u32>,
    /// Row number plus one of the last row the column set was a candidate
    /// of.
    wanted: Vec<u32>,
    cells: Vec<u32>,
}

/// The bucket side: pruned search spaces of the column candidates, their
/// totals and the maps between column sets and bucket ids.
struct Columns<'a> {
    regular: Vec<bool>,
    /// Bucket id per candidate of each set; `u32::MAX` when not bucketed.
    ids: Vec<Vec<u32>>,
    spaces: Vec<CchSearchSpace>,
    totals: Vec<Vec<EntryTotals>>,
    buckets: BackwardBuckets,
    /// Column sets per bucket id, as offsets into `id_sets`.
    id_set_offsets: Vec<u32>,
    id_sets: Vec<u32>,
    /// Column sets per edge or node any of their candidates sits on.
    by_site: FxHashMap<u64, Vec<u32>>,
    sets: &'a [Vec<SnappedPoint>],
}

impl Columns<'_> {
    fn sets_of(&self, id: u32) -> &[u32] {
        &self.id_sets[self.id_set_offsets[id as usize] as usize
            ..self.id_set_offsets[id as usize + 1] as usize]
    }
}

/// Totals of every pair of row and column sets within the limits. `None`
/// without a hierarchy.
pub(crate) fn sparse_many_to_many_totals(
    request: &SparseTotalsRequest<'_>,
) -> std::result::Result<Option<SparseTotals>, Cancelled> {
    let graph = request.routing_graph;
    let Some(context) = SummaryContext::new(request.topology, request.metrics, graph) else {
        return Ok(None);
    };
    let source = context.acceleration.source.as_ref();
    let shared_summaries = SharedArcSummaries::new();
    let mut stats = SparseMatrixStats::default();
    let started = std::time::Instant::now();

    let rows_forward = request.rows_are_origins;
    let seeds_of = |point: &SnappedPoint, forward: bool| {
        if forward {
            origin_edge_seeds(graph, point)
        } else {
            destination_edge_seeds(graph, point)
        }
    };

    // A destination seed holds minus the unused part of its edge, so a
    // forward label can exceed the path cost by that much.
    let destination_sets = if rows_forward {
        request.column_sets
    } else {
        request.row_sets
    };
    let destination_slack = destination_sets
        .par_iter()
        .map(|set| {
            set.iter()
                .flat_map(|point| destination_edge_seeds(graph, point))
                .fold(0.0_f64, |slack, (_, cost)| slack.max(-cost))
        })
        .reduce(|| 0.0, f64::max);
    let bound = match request.search_bound {
        Some(bound) if request.row_candidates.is_some() => Some(bound),
        _ => cost_bound(request.topology, request.metrics, graph, &request.limits),
    };
    stats.search_bound = bound;
    // Hierarchy weights are rounded to 1/1024 per base arc.
    let join_limit = bound.map_or(f64::INFINITY, |bound| bound * 1.03 + 2.0);
    let forward_limit = join_limit + destination_slack;
    let (row_limit, column_limit) = if rows_forward {
        (forward_limit, join_limit)
    } else {
        (join_limit, forward_limit)
    };

    let hub = hub_reach(graph, source);
    // Rows scan only their nearest attachment when regular, so they must
    // be strictly so. Columns are regular on the plain test, which is all
    // a cell with a regular row needs, but bucket only their nearest
    // attachment when strictly regular: a row off the hub can reach a
    // farther candidate of a column without reaching its nearest one, and
    // the dense kernel then routes to that candidate.
    let regular = |sets: &[Vec<SnappedPoint>], as_origin: bool, strict: bool| -> Vec<bool> {
        sets.par_iter()
            .map(|set| {
                hub.as_ref().is_some_and(|hub| {
                    set_is_regular(
                        graph,
                        hub,
                        set,
                        as_origin,
                        strict,
                        request.snap_max_distance_m,
                    )
                })
            })
            .collect()
    };
    let row_regular = regular(request.row_sets, rows_forward, true);
    let column_regular = regular(request.column_sets, !rows_forward, false);
    let column_strict = regular(request.column_sets, !rows_forward, true);
    stats.irregular_rows = row_regular.iter().filter(|regular| !**regular).count();
    stats.irregular_columns = column_regular.iter().filter(|regular| !**regular).count();

    // Bucket ids: the nearest attachment of strictly regular column sets,
    // every candidate of the others.
    let mut keys = FxHashMap::default();
    let mut id_points = Vec::<&SnappedPoint>::new();
    let mut ids = Vec::with_capacity(request.column_sets.len());
    let mut by_site = FxHashMap::<u64, Vec<u32>>::default();
    let mut id_set_pairs = Vec::<(u32, u32)>::new();
    for (set_index, set) in request.column_sets.iter().enumerate() {
        let mut set_ids = vec![u32::MAX; set.len()];
        let mut bucket = |candidate: usize, set_ids: &mut Vec<u32>| {
            let point = &set[candidate];
            let id = *keys.entry(snap_cache_key(point)).or_insert_with(|| {
                id_points.push(point);
                id_points.len() as u32 - 1
            });
            set_ids[candidate] = id;
            id_set_pairs.push((id, set_index as u32));
        };
        if column_strict[set_index] {
            for candidate in primary_candidates(set) {
                bucket(candidate, &mut set_ids);
            }
        } else {
            for candidate in 0..set.len() {
                bucket(candidate, &mut set_ids);
            }
        }
        ids.push(set_ids);
        for point in set {
            let sets = by_site.entry(site_key(point)).or_default();
            if sets.last() != Some(&(set_index as u32)) {
                sets.push(set_index as u32);
            }
        }
    }
    id_set_pairs.sort_unstable();
    id_set_pairs.dedup();
    let mut id_set_offsets = vec![0_u32; id_points.len() + 1];
    for &(id, _) in &id_set_pairs {
        id_set_offsets[id as usize + 1] += 1;
    }
    for id in 0..id_points.len() {
        id_set_offsets[id + 1] += id_set_offsets[id];
    }
    let id_sets = id_set_pairs.iter().map(|&(_, set)| set).collect();

    let columns_stage = progress::stage("matrix columns", id_points.len() as u64);
    let (spaces, totals): (Vec<_>, Vec<_>) = id_points
        .par_iter()
        .map_init(
            || ArcSummaryCache::new(&shared_summaries),
            |cache, point| {
                // A cancelled run drops the columns; this one stays empty.
                if columns_stage.is_cancelled() {
                    return (
                        CchSearchSpace {
                            entries: Vec::new(),
                        },
                        Vec::new(),
                    );
                }
                let space = bounded_space(
                    graph,
                    &seeds_of(point, !rows_forward),
                    !rows_forward,
                    column_limit,
                );
                let totals = space_totals(
                    &context,
                    cache,
                    &space,
                    point,
                    !rows_forward,
                    request.component,
                );
                columns_stage.advance(1);
                (space, totals)
            },
        )
        .unzip();
    columns_stage.check()?;
    drop(columns_stage);
    let buckets = BackwardBuckets::build(
        graph.edge_costs.len(),
        &spaces.iter().enumerate().collect::<Vec<_>>(),
    );
    stats.bucket_entries = buckets.entries.len();
    let columns = Columns {
        regular: column_regular,
        ids,
        spaces,
        totals,
        buckets,
        id_set_offsets,
        id_sets,
        by_site,
        sets: request.column_sets,
    };
    stats.bucket_ms = started.elapsed().as_secs_f64() * 1000.0;
    let started = std::time::Instant::now();

    let bucket_count = columns.spaces.len();
    let rows_stage = progress::stage("matrix rows", request.row_sets.len() as u64);
    let scanned = request
        .row_sets
        .par_iter()
        .enumerate()
        .map_init(
            || {
                (
                    RowWorker {
                        cache: ArcSummaryCache::new(&shared_summaries),
                        best: Vec::new(),
                        touched: Vec::new(),
                        listed: vec![0; columns.sets.len()],
                        wanted: vec![
                            0;
                            if request.row_candidates.is_some() {
                                columns.sets.len()
                            } else {
                                0
                            }
                        ],
                        cells: Vec::new(),
                    },
                    StageTicks::new(&rows_stage),
                )
            },
            |(worker, ticks), (row, set)| {
                // A cancelled run drops the rows; this one stays empty.
                if rows_stage.is_cancelled() {
                    return (Vec::new(), Vec::new());
                }
                let wanted = request.row_candidates.map(|candidates| &candidates[row]);
                if wanted.is_some_and(|wanted| wanted.is_empty()) {
                    ticks.tick();
                    return (Vec::new(), Vec::new());
                }
                let row_is_regular = row_regular[row];
                let mut scans = Vec::<RowScan>::new();
                let candidates: Vec<usize> = if row_is_regular {
                    primary_candidates(set).collect()
                } else {
                    (0..set.len()).collect()
                };
                worker.cells.clear();
                let mark = row as u32 + 1;
                for candidate in candidates {
                    let point = &set[candidate];
                    let space = bounded_space(
                        graph,
                        &seeds_of(point, rows_forward),
                        rows_forward,
                        row_limit,
                    );
                    let slot = scans.len();
                    if worker.best.len() <= slot {
                        worker
                            .best
                            .push(vec![(f64::INFINITY, NO_PREVIOUS_ARC); bucket_count]);
                        worker.touched.push(Vec::new());
                    }
                    scan_buckets(
                        &columns.buckets,
                        &space,
                        join_limit,
                        &mut worker.best[slot],
                        &mut worker.touched[slot],
                    );
                    for &id in &worker.touched[slot] {
                        for &column in columns.sets_of(id) {
                            if worker.listed[column as usize] != mark {
                                worker.listed[column as usize] = mark;
                                worker.cells.push(column);
                            }
                        }
                    }
                    scans.push(RowScan {
                        candidate,
                        space,
                        totals: None,
                    });
                }
                // Columns on an edge or node of this row: a path may stay
                // within the edge, which no hierarchy join describes.
                let mut explicit = Vec::<u32>::new();
                for point in set {
                    for &column in columns.by_site.get(&site_key(point)).into_iter().flatten() {
                        if worker.listed[column as usize] != mark {
                            worker.listed[column as usize] = mark;
                        } else if let Some(at) =
                            worker.cells.iter().position(|&listed| listed == column)
                        {
                            worker.cells.swap_remove(at);
                        } else {
                            continue;
                        }
                        explicit.push(column);
                    }
                }
                let mut cells = Vec::<(u32, PathTotals)>::new();
                let mut listed = std::mem::take(&mut worker.cells);
                if let Some(wanted) = wanted {
                    for &column in wanted {
                        worker.wanted[column as usize] = mark;
                    }
                    listed.retain(|&column| worker.wanted[column as usize] == mark);
                    explicit.retain(|&column| worker.wanted[column as usize] == mark);
                    // Candidates the pruned searches did not join.
                    explicit.extend(
                        wanted
                            .iter()
                            .filter(|&&column| worker.listed[column as usize] != mark),
                    );
                }
                for &column in &listed {
                    if !row_is_regular || !columns.regular[column as usize] {
                        explicit.push(column);
                        continue;
                    }
                    match regular_cell(
                        request,
                        &context,
                        &columns,
                        worker,
                        &mut scans,
                        set,
                        column as usize,
                    ) {
                        RegularCell::Path(totals) => {
                            if request.limits.admits(&totals) {
                                cells.push((column, totals));
                            }
                        }
                        RegularCell::Beyond if wanted.is_some() => explicit.push(column),
                        RegularCell::Beyond => {}
                        RegularCell::Explicit => explicit.push(column),
                    }
                }
                worker.cells = listed;
                for (slot, _) in scans.iter().enumerate() {
                    for &id in &worker.touched[slot] {
                        worker.best[slot][id as usize] = (f64::INFINITY, NO_PREVIOUS_ARC);
                    }
                    worker.touched[slot].clear();
                }
                ticks.tick();
                (cells, explicit)
            },
        )
        .collect::<Vec<_>>();
    rows_stage.check()?;
    drop(rows_stage);
    stats.scan_ms = started.elapsed().as_secs_f64() * 1000.0;
    let started = std::time::Instant::now();

    let mut rows = Vec::with_capacity(scanned.len());
    let mut explicit = Vec::<(u32, u32)>::new();
    for (row, (cells, columns)) in scanned.into_iter().enumerate() {
        rows.push(cells);
        explicit.extend(columns.into_iter().map(|column| (row as u32, column)));
    }
    stats.explicit_cells = explicit.len();
    for ((row, column), totals) in explicit.iter().zip(explicit_cells(
        request,
        &context,
        &shared_summaries,
        &explicit,
    )?) {
        if let Some(totals) = totals.filter(|totals| request.limits.admits(totals)) {
            rows[*row as usize].push((*column, totals));
        }
    }
    rows.par_iter_mut()
        .for_each(|cells| cells.sort_unstable_by_key(|cell| cell.0));
    stats.cells = rows.iter().map(Vec::len).sum();
    stats.explicit_ms = started.elapsed().as_secs_f64() * 1000.0;
    Ok(Some(SparseTotals { rows, stats }))
}

enum RegularCell {
    Path(PathTotals),
    /// No candidate pair joins within the search bound.
    Beyond,
    Explicit,
}

/// [`CellShared::totals_cell`] for a row and a column set on the hub
/// component. Their nearest candidates have a path, so the cell is the
/// cheapest pair among the candidates sharing those attachments; pairs
/// beyond the search bound cannot be the cheapest of a cell within it.
fn regular_cell(
    request: &SparseTotalsRequest<'_>,
    context: &SummaryContext<'_>,
    columns: &Columns<'_>,
    worker: &mut RowWorker<'_>,
    scans: &mut [RowScan],
    row_set: &[SnappedPoint],
    column: usize,
) -> RegularCell {
    let rows_forward = request.rows_are_origins;
    let column_set = &columns.sets[column];
    let column_ids = &columns.ids[column];
    let mut best: Option<PathTotals> = None;
    let scan_count = scans.len();
    let mut pair = |scan_index: usize, column_candidate: usize| -> Option<RegularCell> {
        let id = column_ids[column_candidate];
        if id == u32::MAX {
            return None;
        }
        let (_, meeting) = worker.best[scan_index][id as usize];
        if meeting == NO_PREVIOUS_ARC {
            return None;
        }
        let scan = &mut scans[scan_index];
        let column_space = &columns.spaces[id as usize];
        let (Some(row_at), Some(column_at)) =
            (scan.space.position(meeting), column_space.position(meeting))
        else {
            return Some(RegularCell::Explicit);
        };
        let row_totals = scan.totals.get_or_insert_with(|| {
            space_totals(
                context,
                &mut worker.cache,
                &scan.space,
                &row_set[scan.candidate],
                rows_forward,
                request.component,
            )
        })[row_at];
        let column_totals = columns.totals[id as usize][column_at];
        if row_totals.restricted
            || column_totals.restricted
            || (row_totals.seed && column_totals.seed)
        {
            return Some(RegularCell::Explicit);
        }
        let totals = PathTotals {
            cost: row_totals.cost + column_totals.cost,
            time_s: row_totals.time_s + column_totals.time_s,
            distance_m: (row_totals.distance_m + column_totals.distance_m).max(0) as u64,
            component: row_totals.component + column_totals.component,
        };
        if best.is_none_or(|previous| totals.cost < previous.cost) {
            best = Some(totals);
        }
        None
    };
    // Origins outside, destinations inside, as the dense kernel orders the
    // pairs; ties keep the first.
    let column_candidates = primary_candidates(column_set).collect::<Vec<_>>();
    if rows_forward {
        for scan_index in 0..scan_count {
            for &column_candidate in &column_candidates {
                if let Some(cell) = pair(scan_index, column_candidate) {
                    return cell;
                }
            }
        }
    } else {
        for &column_candidate in &column_candidates {
            for scan_index in 0..scan_count {
                if let Some(cell) = pair(scan_index, column_candidate) {
                    return cell;
                }
            }
        }
    }
    best.map_or(RegularCell::Beyond, RegularCell::Path)
}

/// Routes the listed `(row set, column set)` cells with the per-cell path
/// of the dense kernel, over complete search spaces.
fn explicit_cells(
    request: &SparseTotalsRequest<'_>,
    context: &SummaryContext<'_>,
    shared_summaries: &SharedArcSummaries,
    cells: &[(u32, u32)],
) -> std::result::Result<Vec<Option<PathTotals>>, Cancelled> {
    // Without such cells the rows stay the last stage of the run.
    if cells.is_empty() {
        return Ok(Vec::new());
    }
    let graph = request.routing_graph;
    let (origin_sets, destination_sets) = if request.rows_are_origins {
        (request.row_sets, request.column_sets)
    } else {
        (request.column_sets, request.row_sets)
    };
    let pair = |&(row, column): &(u32, u32)| {
        if request.rows_are_origins {
            (row as usize, column as usize)
        } else {
            (column as usize, row as usize)
        }
    };
    let connectivity = ConnectivityPolicy {
        disconnected: DisconnectedNetworkMode::IgnoreUnreachable,
        ..Default::default()
    };
    let fallback = FallbackPolicy::default();
    let returns = ReturnConfig::default();
    let many = ManyToManyRequest {
        topology: request.topology,
        metrics: request.metrics,
        routing_graph: graph,
        route_id: "",
        snap_max_distance_m: request.snap_max_distance_m,
        connectivity: &connectivity,
        fallback: &fallback,
        returns: &returns,
        origin_sets,
        destination_sets,
    };
    let (forward_table, origin_ids, _) = SpaceTable::new(
        graph,
        origin_sets,
        cells.iter().map(|cell| pair(cell).0),
        true,
    );
    let (backward_table, destination_ids, _) = SpaceTable::new(
        graph,
        destination_sets,
        cells.iter().map(|cell| pair(cell).1),
        false,
    );
    let bucket_slot = vec![u32::MAX; backward_table.seeds.len()];
    let shared = CellShared {
        request: &many,
        forward_table: &forward_table,
        backward_table: &backward_table,
        origin_ids: &origin_ids,
        destination_ids: &destination_ids,
        buckets: None,
        bucket_slot: &bucket_slot,
        bucket_count: 0,
        scans: (0..forward_table.seeds.len())
            .map(|_| OnceLock::new())
            .collect(),
        forward_reach: (0..forward_table.seeds.len())
            .map(|_| OnceLock::new())
            .collect(),
        summaries: Some(context),
    };
    let component_name = request
        .component
        .map(|index| request.metrics.components[index].name.as_str());
    let stage = progress::stage("matrix cells", cells.len() as u64);
    let routed = cells
        .par_iter()
        .map_init(
            || CellWorker::new(shared_summaries, false),
            |worker, cell| {
                stage.check().ok()?;
                let (origin, destination) = pair(cell);
                let route = shared
                    .route_cell(worker, false, origin, destination)
                    .ok()
                    .filter(|route| !matches!(route.outcome, AnalysisOutcome::Partial));
                stage.advance(1);
                let route = route?;
                Some(PathTotals {
                    cost: route.summary.total_generalized_cost,
                    time_s: route.summary.total_travel_time_s,
                    distance_m: route.summary.total_distance_m,
                    component: component_name
                        .and_then(|name| route.summary.components.get(name))
                        .copied()
                        .unwrap_or_default(),
                })
            },
        )
        .collect();
    stage.check()?;
    Ok(routed)
}
