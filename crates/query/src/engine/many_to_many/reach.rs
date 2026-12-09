//! Which cells of a many-to-many problem can be within a cost limit.
//!
//! [`sparse_many_to_many_totals`] answers with the totals of every cell:
//! it keeps parents, resolves hierarchy arcs, unpacks them into time and
//! distance, compares candidate pairs and routes the awkward cells one by
//! one. A pass that only has to rule cells out needs none of that. Here a
//! cell is listed when any snap candidate of its row joins any snap
//! candidate of its column within the limit on the hierarchy, or when the
//! two sit on one edge or node. The hierarchy cost of the cheapest pair is
//! at most the cost of the path the totals kernel reports for the cell
//! (which is one of the pairs, routed with every restriction applied), so
//! the list holds every cell whose reported cost is within the limit.
//!
//! The work per row is one pruned upward search per candidate and a scan
//! of column buckets that are sorted by cost, so the scan of a bucket stops
//! at the first entry beyond the limit.

use super::*;

static REACH_SCRATCH: ScratchPool<SingleSourceEdgeSearchScratch> = ScratchPool::new();

pub(crate) struct ReachRequest<'a> {
    pub(crate) routing_graph: &'a RoutingGraph,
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
pub(crate) fn cells_within(request: &ReachRequest<'_>) -> Option<Vec<Vec<u32>>> {
    let graph = request.routing_graph;
    graph.acceleration.as_ref()?;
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
    // Hierarchy weights are rounded to 1/1024 per base arc.
    let join_limit = request.max_cost * 1.03 + 2.0;
    let forward_limit = join_limit + destination_slack;
    let (row_limit, column_limit) = if rows_forward {
        (forward_limit, join_limit)
    } else {
        (join_limit, forward_limit)
    };

    // One search per distinct column candidate.
    let mut keys = FxHashMap::default();
    let mut id_points = Vec::<&SnappedPoint>::new();
    let mut id_set_pairs = Vec::<(u32, u32)>::new();
    let mut by_site = FxHashMap::<u64, Vec<u32>>::default();
    for (set_index, set) in request.column_sets.iter().enumerate() {
        for point in set {
            let id = *keys.entry(snap_cache_key(point)).or_insert_with(|| {
                id_points.push(point);
                id_points.len() as u32 - 1
            });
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

    let spaces = id_points
        .par_iter()
        .map(|point| {
            let mut space = Vec::<(u32, f32)>::new();
            bounded_reach(
                graph,
                &seeds_of(point, !rows_forward),
                !rows_forward,
                column_limit,
                // Rounded down, so a join never looks costlier than it is.
                |state, cost| space.push((state, (cost as f32).next_down())),
            );
            space
        })
        .collect::<Vec<_>>();

    // Buckets per state, each ascending by cost.
    let mut state_bucket = vec![0_u32; graph.edge_costs.len()];
    let mut counts = Vec::<u32>::new();
    for space in &spaces {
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
    for (id, space) in spaces.iter().enumerate() {
        for &(state, cost) in space {
            let bucket = state_bucket[state as usize] as usize - 1;
            entries[write[bucket] as usize] = (cost, id as u32);
            write[bucket] += 1;
        }
    }
    drop(spaces);
    {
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
    }

    struct Worker {
        /// Row number plus one of the last row that reached the bucket id.
        seen: Vec<u32>,
        /// Row number plus one of the last row that listed the column set.
        listed: Vec<u32>,
    }
    let id_count = id_points.len();
    let set_count = request.column_sets.len();
    let join_limit = join_limit as f32;
    Some(
        request
            .row_sets
            .par_iter()
            .enumerate()
            .map_init(
                || Worker {
                    seen: vec![0; id_count],
                    listed: vec![0; set_count],
                },
                |worker, (row, set)| {
                    let mark = row as u32 + 1;
                    let mut cells = Vec::<u32>::new();
                    for point in set {
                        bounded_reach(
                            graph,
                            &seeds_of(point, rows_forward),
                            rows_forward,
                            row_limit,
                            |state, cost| {
                                let bucket = state_bucket[state as usize];
                                if bucket == 0 {
                                    return;
                                }
                                let bucket = bucket as usize - 1;
                                let room = join_limit - (cost as f32).next_down();
                                for &(other, id) in
                                    &entries[first[bucket] as usize..first[bucket + 1] as usize]
                                {
                                    if other > room {
                                        break;
                                    }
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
                        // A path may stay within one edge, which no
                        // hierarchy join describes.
                        for &column in by_site.get(&site_key(point)).into_iter().flatten() {
                            if worker.listed[column as usize] != mark {
                                worker.listed[column as usize] = mark;
                                cells.push(column);
                            }
                        }
                    }
                    cells.sort_unstable();
                    cells
                },
            )
            .collect(),
    )
}
