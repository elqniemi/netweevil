use netweevil_core::{CompiledProfileBundle, TopologyBundle};

use crate::{
    CostMatrixRequest, CostModel, LabeledPoint, PreparedRoutingEngine, SparseCostMatrix,
    SparseCostRequest,
};

use super::fixtures::*;

const GRID: u32 = 9;
const STEP_DEG: f64 = 0.001;

pub(super) struct Lcg(pub(super) u64);

impl Lcg {
    pub(super) fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (self.0 >> 11) as f64 / (1u64 << 53) as f64
    }
}

/// A 9x9 street grid with varied travel times and turn penalties, where
/// every fifth block is one-way, plus a one-way spur that can only be left,
/// one that can only be entered, and a two-node island.
pub(super) fn grid() -> (TopologyBundle, CompiledProfileBundle) {
    grid_with_island(2)
}

/// [`grid`] with an island of `island_nodes` nodes in a row, one grid step
/// apart, whose eastern end is one step west of the grid.
fn grid_with_island(island_nodes: u32) -> (TopologyBundle, CompiledProfileBundle) {
    let mut nodes = (0..GRID * GRID)
        .map(|id| {
            (
                6.0 + f64::from(id % GRID) * STEP_DEG,
                53.0 + f64::from(id / GRID) * STEP_DEG,
            )
        })
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    let mut costs = Vec::new();
    let mut block = 0;
    let mut add = |from: u32, to: u32, way: i64, cost: f64| {
        edges.push(edge(edges.len() as u32, from, to, way, 70));
        costs.push(cost);
    };
    for id in 0..GRID * GRID {
        let neighbours = [
            (id % GRID + 1 < GRID).then_some(id + 1),
            (id / GRID + 1 < GRID).then_some(id + GRID),
        ];
        for neighbour in neighbours.into_iter().flatten() {
            let cost = f64::from(6 + (block as u32 * 7 + id) % 11);
            add(id, neighbour, 100 + block, cost);
            if block % 5 != 2 {
                add(neighbour, id, 100 + block, cost + 1.0);
            }
            block += 1;
        }
    }
    // Leave-only spur, enter-only spur and an island, west of the grid.
    let base = nodes.len() as u32;
    nodes.push((6.0 - STEP_DEG, 53.0 + 2.0 * STEP_DEG));
    nodes.push((6.0 - STEP_DEG, 53.0 + 5.0 * STEP_DEG));
    for index in 0..island_nodes {
        nodes.push((
            6.0 - f64::from(island_nodes - index) * STEP_DEG,
            53.0 + 7.0 * STEP_DEG,
        ));
    }
    add(base, 2 * GRID, 900, 9.0);
    add(5 * GRID, base + 1, 901, 9.0);
    for index in 0..island_nodes - 1 {
        let (west, east) = (base + 2 + index, base + 3 + index);
        add(west, east, 902 + i64::from(index), 8.0);
        add(east, west, 902 + i64::from(index), 8.0);
    }
    let mut metrics = turn_weighted_metrics(&costs);
    metrics.turn_costs.left_penalty_s = 3.0;
    metrics.turn_costs.right_penalty_s = 2.0;
    (topology("sparse-grid", &nodes, &edges), metrics)
}

pub(super) fn grid_point(id: &str, x: f64, y: f64) -> LabeledPoint {
    point(id, 6.0 + x * STEP_DEG, 53.0 + y * STEP_DEG)
}

pub(super) fn points(random: &mut Lcg, prefix: &str, count: usize) -> Vec<LabeledPoint> {
    let span = f64::from(GRID - 1);
    let mut points = (0..count)
        .map(|index| {
            grid_point(
                &format!("{prefix}{index}"),
                random.next() * (span + 2.5) - 2.3,
                random.next() * span,
            )
        })
        .collect::<Vec<_>>();
    // Points on the spurs, on the island, a duplicate and one far away.
    points.push(grid_point(&format!("{prefix}-out"), -0.6, 2.0));
    points.push(grid_point(&format!("{prefix}-in"), -0.5, 5.0));
    points.push(grid_point(&format!("{prefix}-island"), -1.4, 7.0));
    points.push(points[0].clone());
    points.push(grid_point(&format!("{prefix}-far"), 40.0, 40.0));
    points
}

/// Every pair of the sparse matrix equals the dense one, and every dense
/// pair within the limits is in the sparse matrix.
fn assert_matches_dense(
    engine: &PreparedRoutingEngine,
    rows: &[LabeledPoint],
    columns: &[LabeledPoint],
    rows_are_origins: bool,
    cost_model: Option<&CostModel>,
    limits: [Option<f64>; 3],
) -> SparseCostMatrix {
    let [max_cost, max_time_s, max_distance_m] = limits;
    let sparse = engine
        .sparse_cost_matrix(&SparseCostRequest {
            rows,
            columns,
            rows_are_origins,
            snap: snap_within(150.0),
            cost_model,
            max_cost,
            max_time_s,
            max_distance_m,
        })
        .unwrap();
    let (origins, destinations) = if rows_are_origins {
        (rows, columns)
    } else {
        (columns, rows)
    };
    let dense = engine
        .cost_matrix(&CostMatrixRequest {
            origins,
            destinations,
            snap: snap_within(150.0),
            cost_model,
        })
        .unwrap();
    assert_eq!(sparse.offsets.len(), rows.len() + 1);
    assert_eq!(sparse.money.is_some(), cost_model.is_some());
    let close = |label: &str, actual: f32, expected: f64, row: usize, column: usize| {
        assert!(
            (f64::from(actual) - expected).abs() <= 1e-4 * expected.abs().max(1.0),
            "{label} of ({row}, {column}): {actual} differs from {expected}"
        );
    };
    let mut cells = 0;
    for row in 0..rows.len() {
        let range = sparse.row(row);
        assert!(sparse.column[range.clone()].is_sorted());
        for column in 0..columns.len() {
            let index = if rows_are_origins {
                dense.index(row, column)
            } else {
                dense.index(column, row)
            };
            let within = dense.cost[index].is_finite()
                && max_cost.is_none_or(|limit| dense.cost[index] <= limit)
                && max_time_s.is_none_or(|limit| dense.time_s[index] <= limit)
                && max_distance_m.is_none_or(|limit| dense.distance_m[index] <= limit);
            let at = sparse.column[range.clone()]
                .binary_search(&(column as u32))
                .ok()
                .map(|at| range.start + at);
            // Values at a limit may fall on either side after rounding.
            let at_limit = [
                (max_cost, dense.cost[index]),
                (max_time_s, dense.time_s[index]),
                (max_distance_m, dense.distance_m[index]),
            ]
            .iter()
            .any(|(limit, value)| limit.is_some_and(|limit| (value - limit).abs() < 1e-6));
            if at_limit {
                continue;
            }
            assert_eq!(
                at.is_some(),
                within,
                "pair ({row}, {column}) with dense cost {} time {} distance {}",
                dense.cost[index],
                dense.time_s[index],
                dense.distance_m[index]
            );
            let Some(at) = at else {
                continue;
            };
            cells += 1;
            close("cost", sparse.cost[at], dense.cost[index], row, column);
            close("time", sparse.time_s[at], dense.time_s[index], row, column);
            close(
                "distance",
                sparse.distance_m[at],
                dense.distance_m[index],
                row,
                column,
            );
            if let (Some(sparse), Some(dense)) = (&sparse.money, &dense.money) {
                close("money", sparse[at], dense[index], row, column);
            }
        }
    }
    assert!(cells > 0 || limits.iter().any(Option::is_some));
    sparse
}

/// Sparse matrices equal the dense matrix within every kind of limit, in
/// both directions, with points off the main network, on shared edges and
/// at the same place.
#[test]
fn sparse_matrix_matches_the_dense_matrix_within_limits() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let mut random = Lcg(11);
    let rows = points(&mut random, "r", 70);
    let mut columns = points(&mut random, "c", 18);
    // A column on the edge of a row, and one at a row's position.
    columns.push(grid_point("c-edge", 3.4, 4.0));
    columns.push(rows[3].clone());
    let mut rows = rows;
    rows.push(grid_point("r-edge", 3.7, 4.0));
    rows.push(grid_point("r-edge-before", 3.1, 4.0));
    for rows_are_origins in [true, false] {
        let mut pruned = 0;
        for limits in [
            [None, None, None],
            [None, Some(45.0), None],
            [None, Some(20.0), None],
            [Some(60.0), None, None],
            [None, None, Some(300.0)],
            [Some(80.0), Some(50.0), Some(400.0)],
            [None, Some(0.0), None],
        ] {
            let sparse =
                assert_matches_dense(&engine, &rows, &columns, rows_are_origins, None, limits);
            assert_eq!(sparse.unsnapped_rows, vec![rows.len() as u32 - 3]);
            assert_eq!(sparse.stats.search_bound.is_some(), limits != [None; 3]);
            pruned += usize::from(sparse.stats.search_bound.is_some());
            assert!(sparse.stats.irregular_rows >= 3);
            // Most cells come from the pruned spaces alone.
            assert!(sparse.stats.irregular_rows * 3 < rows.len());
            assert!(
                sparse.stats.explicit_cells * 2 < rows.len() * columns.len(),
                "{:?}",
                sparse.stats
            );
        }
        assert_eq!(pruned, 6);
    }
}

/// A point at the far end of an island reaches a point beside the grid
/// through that point's farther candidate on the island, although the
/// nearest candidate of that point is on the grid and passes the hub test.
/// The two points share no edge or node. The dense matrix routes the
/// pair; the sparse matrix lost it while it indexed only the nearest
/// attachment of every column that passes the plain hub test.
#[test]
fn sparse_matrix_keeps_pairs_through_farther_candidates_of_hub_points() {
    let (topology, metrics) = grid_with_island(6);
    let engine = cch_engine(topology, &metrics);
    let on_island = |id: &str| grid_point(id, -5.5, 7.0);
    let beside_grid = |id: &str| grid_point(id, -0.4, 7.0);
    let mut random = Lcg(23);
    let mut rows = points(&mut random, "r", 20);
    let mut columns = points(&mut random, "c", 8);
    rows.push(on_island("r-on-island"));
    rows.push(beside_grid("r-beside-grid"));
    columns.push(beside_grid("c-beside-grid"));
    columns.push(on_island("c-on-island"));
    let island_row = rows.len() - 2;
    let beside_column = columns.len() as u32 - 2;
    for rows_are_origins in [true, false] {
        for limits in [
            [None, None, None],
            [None, Some(45.0), None],
            [Some(60.0), None, None],
            [None, None, Some(400.0)],
        ] {
            let sparse =
                assert_matches_dense(&engine, &rows, &columns, rows_are_origins, None, limits);
            // The pair itself: a short trip along the island.
            assert!(
                sparse.column[sparse.row(island_row)].contains(&beside_column),
                "island pair missing with rows_are_origins {rows_are_origins}, limits {limits:?}"
            );
        }
    }
}

/// With a cost model the sparse matrix optimizes its objective and reports
/// money, start fees by origin included.
#[test]
fn sparse_matrix_applies_cost_models() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let mut random = Lcg(5);
    let rows = points(&mut random, "r", 40);
    let columns = points(&mut random, "c", 12);
    for optimize in ["fastest", "cheapest", "generalized"] {
        let model: CostModel = serde_json::from_value(serde_json::json!({
            "optimize": optimize,
            "start_fee": 1.5,
            "per_km": 0.4,
            "per_minute": 0.2,
            "value_of_time_per_hour": 18.0,
            "breakdown": optimize == "cheapest",
            "zones": [{
                "id": "core",
                "polygon": [[
                    [6.002, 53.002], [6.006, 53.002], [6.006, 53.006], [6.002, 53.006]
                ]],
                "cost_factor": 1.6,
                "fare_factor": 2.0,
                "per_km": 0.3
            }]
        }))
        .unwrap();
        for rows_are_origins in [true, false] {
            for limits in [[None, None, None], [None, Some(40.0), None]] {
                assert_matches_dense(
                    &engine,
                    &rows,
                    &columns,
                    rows_are_origins,
                    Some(&model),
                    limits,
                );
            }
        }
    }
}

/// Hierarchy paths over multi-edge restrictions are repaired per cell, as
/// in the dense matrix.
#[test]
fn sparse_matrix_respects_multi_edge_restrictions() {
    let topology = multi_edge_restricted_topology();
    let engine = cch_engine(topology, &restricted_metrics());
    let at = |lon: f64| point(&lon.to_string(), lon, 53.0);
    let rows = [at(6.0), at(6.0005), at(6.0012)];
    let columns = [at(6.0008), at(6.0022), at(6.0024), at(6.0026), at(6.003)];
    for rows_are_origins in [true, false] {
        for max_time_s in [None, Some(30.0), Some(1000.0)] {
            let request = SparseCostRequest {
                rows: &rows,
                columns: &columns,
                rows_are_origins,
                snap: snap_within(10.0),
                cost_model: None,
                max_cost: None,
                max_time_s,
                max_distance_m: None,
            };
            let sparse = engine.sparse_cost_matrix(&request).unwrap();
            let (origins, destinations): (&[_], &[_]) = if rows_are_origins {
                (&rows, &columns)
            } else {
                (&columns, &rows)
            };
            let dense = engine
                .cost_matrix(&CostMatrixRequest {
                    origins,
                    destinations,
                    snap: snap_within(10.0),
                    cost_model: None,
                })
                .unwrap();
            for row in 0..rows.len() {
                for column in 0..columns.len() {
                    let index = if rows_are_origins {
                        dense.index(row, column)
                    } else {
                        dense.index(column, row)
                    };
                    let range = sparse.row(row);
                    let at = sparse.column[range.clone()]
                        .iter()
                        .position(|&listed| listed as usize == column);
                    let within = dense.time_s[index].is_finite()
                        && max_time_s.is_none_or(|limit| dense.time_s[index] <= limit);
                    assert_eq!(at.is_some(), within, "pair ({row}, {column})");
                    if let Some(at) = at {
                        let at = range.start + at;
                        assert!((f64::from(sparse.time_s[at]) - dense.time_s[index]).abs() < 1e-3);
                        assert!(
                            (f64::from(sparse.distance_m[at]) - dense.distance_m[index]).abs()
                                < 1e-3
                        );
                    }
                }
            }
        }
    }
}

/// Without a hierarchy the dense matrix is filtered instead.
#[test]
fn sparse_matrix_without_a_hierarchy_filters_the_dense_matrix() {
    let (topology, metrics) = grid();
    let engine = exact_engine(topology, metrics);
    let mut random = Lcg(3);
    let rows = points(&mut random, "r", 12);
    let columns = points(&mut random, "c", 6);
    for rows_are_origins in [true, false] {
        let sparse = assert_matches_dense(
            &engine,
            &rows,
            &columns,
            rows_are_origins,
            None,
            [None, Some(40.0), None],
        );
        assert_eq!(sparse.stats.search_bound, None);
    }
}

/// Static routes compare the orientations of both snapped points. One
/// orientation query must return, field for field, what one hierarchy
/// search per pair of orientations returns. The uniform grid makes routes
/// of equal cost common, which the orientation query hands back to the
/// pairwise search.
#[test]
fn orientation_query_returns_the_routes_of_separate_searches() {
    use crate::{hierarchy_route_search_count, with_separate_orientation_searches};

    let (varied_topology, varied_metrics) = grid();
    let uniform_metrics = uniform_metrics(varied_topology.edge_count(), 10.0);
    let mut fewer_searches = 0;
    for (name, metrics) in [("varied", varied_metrics), ("uniform", uniform_metrics)] {
        let engine = cch_engine(varied_topology.clone(), &metrics);
        let mut random = Lcg(11);
        let origins = points(&mut random, "o", 40);
        let destinations = points(&mut random, "d", 40);
        let (mut joint_searches, mut separate_searches) = (0, 0);
        for origin in &origins {
            for destination in &destinations {
                let mut request = route_request(name, origin.clone(), destination.clone());
                request.snap = snap_within(400.0);
                request.returns = full_geometry();
                let describe = |result: anyhow::Result<crate::RouteResult>| match result {
                    Ok(result) => serde_json::to_string(&result).unwrap(),
                    Err(error) => format!("{error:#}"),
                };
                let before = hierarchy_route_search_count();
                let joint = describe(engine.execute_route(&request));
                let between = hierarchy_route_search_count();
                let separate = describe(with_separate_orientation_searches(|| {
                    engine.execute_route(&request)
                }));
                joint_searches += between - before;
                separate_searches += hierarchy_route_search_count() - between;
                assert_eq!(
                    joint, separate,
                    "{name}: {} -> {}",
                    origin.id, destination.id
                );
            }
        }
        assert!(separate_searches > 0);
        if name == "varied" {
            assert!(
                2 * joint_searches < separate_searches + origins.len() as u64 * 40,
                "{joint_searches} searches against {separate_searches}"
            );
        }
        fewer_searches += u64::from(joint_searches < separate_searches);
    }
    assert!(fewer_searches > 0);
}
