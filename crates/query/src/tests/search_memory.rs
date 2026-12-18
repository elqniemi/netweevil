//! Sparse search memory (paged labels, cached unpacking witnesses) must give
//! the results of the dense arrays, value for value.

use serde_json::json;

use netweevil_core::TopologyBundle;

use super::fixtures::*;
use crate::engine::with_search_memory;
use crate::{
    PreparedRoutingEngine, RouteRequest, SearchMemory, ServiceAreaRequest, ServiceAreaThreshold,
    ServiceAreaThresholdMetric,
};

const GRID: u32 = 12;
const STEP_DEG: f64 = 0.001;

fn grid_point(id: &str, x: u32, y: u32) -> crate::LabeledPoint {
    point(
        id,
        6.0 + f64::from(x) * STEP_DEG,
        53.0 + f64::from(y) * STEP_DEG,
    )
}

/// A `GRID` x `GRID` street grid with two directed edges per block and
/// uneven lengths and costs, so that routes have turns and unique optima.
fn grid() -> (TopologyBundle, Vec<f64>) {
    let nodes = (0..GRID * GRID)
        .map(|id| {
            (
                6.0 + f64::from(id % GRID) * STEP_DEG,
                53.0 + f64::from(id / GRID) * STEP_DEG,
            )
        })
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    let mut costs = Vec::new();
    let mut block = 0_u32;
    for id in 0..GRID * GRID {
        let neighbours = [
            (id % GRID + 1 < GRID).then_some(id + 1),
            (id / GRID + 1 < GRID).then_some(id + GRID),
        ];
        for neighbour in neighbours.into_iter().flatten() {
            for (from, to) in [(id, neighbour), (neighbour, id)] {
                let edge_id = edges.len() as u32;
                edges.push(edge(
                    edge_id,
                    from,
                    to,
                    100 + i64::from(block),
                    60 + block * 37 % 91,
                ));
                costs.push(5.0 + f64::from((block * 53 + edge_id * 7) % 29));
            }
            block += 1;
        }
    }
    (topology("search-memory-grid", &nodes, &edges), costs)
}

/// Routes with geometry, an OD list, a matrix and a service area on
/// `engine`, as one JSON document.
fn results(engine: &PreparedRoutingEngine) -> serde_json::Value {
    let corners = [(0, 0), (11, 11), (0, 11), (11, 0), (5, 6), (3, 9), (8, 2)];
    let mut routes = Vec::new();
    for (index, &(from_x, from_y)) in corners.iter().enumerate() {
        for &(to_x, to_y) in &corners[index + 1..] {
            let request = RouteRequest {
                returns: full_geometry(),
                ..route_request(
                    "route",
                    grid_point("from", from_x, from_y),
                    grid_point("to", to_x, to_y),
                )
            };
            let route = engine.execute_route(&request).expect("route");
            assert!(route.summary.total_distance_m > 0);
            routes.push(route);
        }
    }
    let points = |name: &str, list: &[(u32, u32)]| {
        point_set(
            list.iter()
                .enumerate()
                .map(|(index, &(x, y))| grid_point(&format!("{name}{index}"), x, y))
                .collect(),
        )
    };
    let matrix = engine
        .execute_matrix(
            &points("o", &corners[..4]),
            &points("d", &[(1, 1), (10, 3), (6, 6), (2, 10), (9, 9)]),
        )
        .expect("matrix");
    assert_eq!(matrix.succeeded_count, 20);
    let od = engine
        .execute_od(&od_pairs(vec![
            od_pair("a", grid_point("a0", 1, 2), grid_point("a1", 10, 9)),
            od_pair("b", grid_point("b0", 7, 7), grid_point("b1", 0, 4)),
        ]))
        .expect("od");
    let mut area: ServiceAreaRequest = serde_json::from_value(json!({
        "analysis_id": "area",
        "returns": {"segments": true},
    }))
    .expect("service area request");
    area.origins = vec![grid_point("origin", 4, 4)];
    area.thresholds = [40.0, 120.0]
        .into_iter()
        .map(|limit| ServiceAreaThreshold {
            id: None,
            limit,
            metric: ServiceAreaThresholdMetric::TravelTimeS,
        })
        .collect();
    let area = engine.execute_service_area(&area).expect("service area");
    assert!(!area.segments.is_empty());
    json!({"routes": routes, "matrix": matrix, "od": od, "area": area})
}

#[test]
fn sparse_search_memory_gives_the_results_of_dense() {
    let (topology, costs) = grid();
    let metrics = metrics(&costs);
    let build = |mode| {
        with_search_memory(mode, || {
            (
                cch_engine(topology.clone(), &metrics),
                exact_engine(topology.clone(), metrics.clone()),
            )
        })
    };
    let (dense, dense_exact) = build(SearchMemory::Dense);
    let (sparse, sparse_exact) = build(SearchMemory::Sparse);

    let expected = with_search_memory(SearchMemory::Dense, || results(&dense));
    let expected_exact = with_search_memory(SearchMemory::Dense, || results(&dense_exact));
    with_search_memory(SearchMemory::Sparse, || {
        assert_eq!(results(&sparse), expected);
        assert_eq!(results(&sparse_exact), expected_exact);
        // An engine built with the dense unpack table, searched with paged
        // labels, and the other way round.
        assert_eq!(results(&dense), expected);
    });
    with_search_memory(SearchMemory::Dense, || {
        assert_eq!(results(&sparse), expected);
    });
    // The pooled scratch moved to pages and back; the default setting still
    // gives the same results.
    with_search_memory(SearchMemory::Auto, || {
        assert_eq!(results(&dense), expected);
        assert_eq!(results(&sparse), expected);
    });
}
