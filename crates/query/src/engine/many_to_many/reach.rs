//! Which cells of a many-to-many problem can be within a cost limit.
//!
//! [`sparse_many_to_many_totals`] answers with the totals of every cell:
//! it keeps parents, resolves hierarchy arcs, unpacks them into time and
//! distance, compares candidate pairs and routes the awkward cells one by
//! one. A pass that only has to rule cells out needs none of that. Here a
//! cell is listed when a snap candidate of its row joins a snap candidate
//! of its column within the limit on the hierarchy, or when the two sit on
//! one edge or node.
//!
//! The list holds every cell whose reported cost is within the limit. The
//! totals kernel reports the path of one candidate pair, routed with every
//! restriction applied, and the hierarchy cost of a pair is at most the
//! cost of that path. So it is enough to join the pairs the kernel can
//! pick. For most points that is the nearest attachment only: when the
//! nearest candidate of a point connects to everything its other
//! candidates connect to, the first candidate with a path is the nearest
//! one. [`decided_by_nearest`] tests that on `semantics_graph`, the graph
//! whose paths the kernel reports. Every other point joins with all its
//! candidates.
//!
//! The work per row is one pruned upward search per joined candidate and a
//! scan of column buckets that are sorted by cost, so the scan of a bucket
//! stops at the first entry beyond the limit.

use super::*;

static REACH_SCRATCH: ScratchPool<SingleSourceEdgeSearchScratch> = ScratchPool::new();

pub(crate) struct ReachRequest<'a> {
    /// The graph the cost limit is on.
    pub(crate) routing_graph: &'a RoutingGraph,
    /// The graph whose candidate pairs decide the cells; it may be
    /// `routing_graph`.
    pub(crate) semantics_graph: &'a RoutingGraph,
    pub(crate) snap_max_distance_m: f64,
    /// The streamed side.
    pub(crate) row_sets: &'a [Vec<SnappedPoint>],
    /// The bucket side; should be the smaller one.
    pub(crate) column_sets: &'a [Vec<SnappedPoint>],
    /// Paths run from rows to columns, or from columns to rows.
    pub(crate) rows_are_origins: bool,
    /// Cells whose cheapest path costs more are left out.
    pub(crate) max_cost: f64,
}

/// Identity of the edge or node a candidate sits on.
fn site_key(point: &SnappedPoint) -> u64 {
    match point.snapped_edge_id {
        Some(edge) => u64::from(edge),
        None => (1 << 40) | u64::from(point.snapped_node_id),
    }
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

/// States that reach a hub state, and states the hub reaches. The hub is a
/// state that at least half of the usable states reach and are reached
/// from; `None` when a few states spread over the network find none.
struct Hub {
    to_hub: EdgeSet,
    from_hub: EdgeSet,
}

impl Hub {
    fn find(graph: &RoutingGraph) -> Option<Self> {
        const ATTEMPTS: usize = 16;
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
        let step = (edge_count / ATTEMPTS).max(1);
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
                (backward_count * 2 >= usable).then_some(Self { to_hub, from_hub })
            })
    }
}

/// Whether the nearest candidate of `set` connects to everything any of its
/// candidates connects to, on the side its paths start from: as an origin
/// it reaches the hub and the hub reaches every candidate, so whatever a
/// candidate reaches the nearest one reaches too; as a destination the
/// mirror image holds. The first candidate pair with a path then uses the
/// nearest attachment of the set.
fn decided_by_nearest(
    graph: &RoutingGraph,
    hub: &Hub,
    set: &[SnappedPoint],
    as_origin: bool,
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
    set.iter()
        .all(|point| point.snap_distance_m <= snap_max_distance_m)
        && seeds(first).iter().any(|&(edge, _)| near.contains(edge))
        && set
            .iter()
            .all(|point| seeds(point).iter().all(|&(edge, _)| far.contains(edge)))
}

/// Whether the candidate shares the physical attachment of the nearest
/// one of its set.
fn is_nearest(set: &[SnappedPoint], candidate: usize) -> bool {
    candidate == 0 || same_physical_attachment(&set[candidate], &set[0])
}

/// Column candidates in per-state buckets, each ascending by cost.
struct Buckets {
    /// Dense map from state to bucket number plus one; zero is no bucket.
    state_bucket: Vec<u32>,
    first: Vec<u32>,
    /// `(cost, column candidate id)`.
    entries: Vec<(f32, u32)>,
}

impl Buckets {
    /// Buckets of the candidate ids `keep` admits.
    fn build(edge_count: usize, spaces: &[Vec<(u32, f32)>], keep: impl Fn(usize) -> bool) -> Self {
        let mut state_bucket = vec![0_u32; edge_count];
        let mut counts = Vec::<u32>::new();
        let kept = || spaces.iter().enumerate().filter(|(id, _)| keep(*id));
        for (_, space) in kept() {
            for &(state, _) in space {
                let bucket = &mut state_bucket[state as usize];
                if *bucket == 0 {
                    counts.push(0);
                    *bucket = counts.len() as u32;
                }
                counts[*bucket as usize - 1] += 1;
            }
        }
        let mut first = Vec::with_capacity(counts.len() + 1);
        first.push(0_u32);
        for count in &counts {
            first.push(first[first.len() - 1] + count);
        }
        let mut write = first[..counts.len()].to_vec();
        let mut entries = vec![(0.0_f32, 0_u32); first[counts.len()] as usize];
        for (id, space) in kept() {
            for &(state, cost) in space {
                let bucket = state_bucket[state as usize] as usize - 1;
                entries[write[bucket] as usize] = (cost, id as u32);
                write[bucket] += 1;
            }
        }
        // Disjoint ranges of `entries`, one per bucket.
        let mut rest = entries.as_mut_slice();
        let mut buckets = Vec::with_capacity(counts.len());
        for &count in &counts {
            let (bucket, tail) = rest.split_at_mut(count as usize);
            buckets.push(bucket);
            rest = tail;
        }
        buckets
            .into_par_iter()
            .for_each(|bucket| bucket.sort_unstable_by(|left, right| left.0.total_cmp(&right.0)));
        Self {
            state_bucket,
            first,
            entries,
        }
    }

    /// The entries a state at `cost` joins within `limit`.
    #[inline]
    fn within(&self, state: u32, cost: f32, limit: f32) -> impl Iterator<Item = u32> + '_ {
        let bucket = self.state_bucket[state as usize] as usize;
        let range = if bucket == 0 {
            0..0
        } else {
            self.first[bucket - 1] as usize..self.first[bucket] as usize
        };
        let room = limit - cost;
        self.entries[range]
            .iter()
            .take_while(move |entry| entry.0 <= room)
            .map(|entry| entry.1)
    }
}

/// Runs the upward search of `seeds` up to `bound` and hands every settled
/// state with its cost to `visit`.
fn bounded_reach(
    graph: &RoutingGraph,
    seeds: &[(usize, f64)],
    forward: bool,
    bound: f64,
    mut visit: impl FnMut(u32, f64),
) {
    let acceleration = graph
        .acceleration
        .as_ref()
        .expect("reach needs a hierarchy");
    let source = acceleration.source.as_ref();
    REACH_SCRATCH.with(|scratch| {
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
                if scratch.update(next_edge, next_cost, NO_PREVIOUS_ARC) {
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
        for &edge_index in &labels.touched {
            visit(edge_index, labels.cost.get(edge_index as usize));
        }
    });
}

/// Per row set, the ascending column sets whose cell can cost at most
/// `max_cost`. `None` without a hierarchy.
pub(crate) fn cells_within(
    request: &ReachRequest<'_>,
) -> std::result::Result<Option<Vec<Vec<u32>>>, Cancelled> {
    let graph = request.routing_graph;
    if graph.acceleration.is_none() {
        return Ok(None);
    }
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
    // The caller's limit already allows for the rounding of hierarchy
    // weights; the costs compared with it below are rounded down.
    let join_limit = request.max_cost;
    let forward_limit = join_limit + destination_slack;
    let (row_limit, column_limit) = if rows_forward {
        (forward_limit, join_limit)
    } else {
        (join_limit, forward_limit)
    };

    let semantics = request.semantics_graph;
    let hub = Hub::find(semantics);
    let nearest_decides = |sets: &[Vec<SnappedPoint>], as_origin: bool| -> Vec<bool> {
        sets.par_iter()
            .map(|set| {
                hub.as_ref().is_some_and(|hub| {
                    decided_by_nearest(semantics, hub, set, as_origin, request.snap_max_distance_m)
                })
            })
            .collect()
    };
    let row_decided = nearest_decides(request.row_sets, rows_forward);
    let column_decided = nearest_decides(request.column_sets, !rows_forward);

    // One search per distinct column candidate. `id_nearest` marks the ids
    // a row that its nearest attachment decides has to join: the nearest
    // attachment of the columns theirs decides, every candidate of the
    // others.
    let mut keys = FxHashMap::default();
    let mut id_points = Vec::<&SnappedPoint>::new();
    let mut id_nearest = Vec::<bool>::new();
    let mut id_set_pairs = Vec::<(u32, u32)>::new();
    let mut by_site = FxHashMap::<u64, Vec<u32>>::default();
    for (set_index, set) in request.column_sets.iter().enumerate() {
        for (candidate, point) in set.iter().enumerate() {
            let id = *keys.entry(snap_cache_key(point)).or_insert_with(|| {
                id_points.push(point);
                id_nearest.push(false);
                id_points.len() as u32 - 1
            });
            if !column_decided[set_index] || is_nearest(set, candidate) {
                id_nearest[id as usize] = true;
            }
            id_set_pairs.push((id, set_index as u32));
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
    let id_sets = id_set_pairs
        .iter()
        .map(|&(_, set)| set)
        .collect::<Vec<u32>>();

    let columns_stage = progress::stage("candidate columns", id_points.len() as u64);
    let spaces = id_points
        .par_iter()
        .map(|point| {
            let mut space = Vec::<(u32, f32)>::new();
            if columns_stage.is_cancelled() {
                return space;
            }
            bounded_reach(
                graph,
                &seeds_of(point, !rows_forward),
                !rows_forward,
                column_limit,
                // Rounded down, so a join never looks costlier than it is.
                |state, cost| space.push((state, (cost as f32).next_down())),
            );
            columns_stage.advance(1);
            space
        })
        .collect::<Vec<_>>();
    columns_stage.check()?;
    drop(columns_stage);
    let edge_count = graph.edge_costs.len();
    let (nearest_buckets, all_buckets) = rayon::join(
        || Buckets::build(edge_count, &spaces, |id| id_nearest[id]),
        || {
            // Only rows their nearest attachment does not decide use them.
            row_decided
                .iter()
                .any(|decided| !decided)
                .then(|| Buckets::build(edge_count, &spaces, |_| true))
        },
    );
    drop(spaces);

    struct Worker {
        /// Row number plus one of the last row that reached the bucket id.
        seen: Vec<u32>,
        /// Row number plus one of the last row that listed the column set.
        listed: Vec<u32>,
    }
    let id_count = id_points.len();
    let set_count = request.column_sets.len();
    let join_limit = (join_limit as f32).next_up();
    let rows_stage = progress::stage("candidate rows", request.row_sets.len() as u64);
    let rows = request
        .row_sets
        .par_iter()
        .enumerate()
        .map_init(
            || {
                (
                    Worker {
                        seen: vec![0; id_count],
                        listed: vec![0; set_count],
                    },
                    StageTicks::new(&rows_stage),
                )
            },
            |(worker, ticks), (row, set)| {
                let mark = row as u32 + 1;
                let mut cells = Vec::<u32>::new();
                if rows_stage.is_cancelled() {
                    return cells;
                }
                let decided = row_decided[row];
                let buckets = if decided {
                    &nearest_buckets
                } else {
                    all_buckets.as_ref().expect("built for such rows")
                };
                for (candidate, point) in set.iter().enumerate() {
                    // A path may stay within one edge, which no
                    // hierarchy join describes.
                    for &column in by_site.get(&site_key(point)).into_iter().flatten() {
                        if worker.listed[column as usize] != mark {
                            worker.listed[column as usize] = mark;
                            cells.push(column);
                        }
                    }
                    if decided && !is_nearest(set, candidate) {
                        continue;
                    }
                    bounded_reach(
                        graph,
                        &seeds_of(point, rows_forward),
                        rows_forward,
                        row_limit,
                        |state, cost| {
                            let cost = (cost as f32).next_down();
                            for id in buckets.within(state, cost, join_limit) {
                                if worker.seen[id as usize] == mark {
                                    continue;
                                }
                                worker.seen[id as usize] = mark;
                                for &column in &id_sets[id_set_offsets[id as usize] as usize
                                    ..id_set_offsets[id as usize + 1] as usize]
                                {
                                    if worker.listed[column as usize] != mark {
                                        worker.listed[column as usize] = mark;
                                        cells.push(column);
                                    }
                                }
                            }
                        },
                    );
                }
                cells.sort_unstable();
                ticks.tick();
                cells
            },
        )
        .collect();
    rows_stage.check()?;
    Ok(Some(rows))
}
