//! Sparse search memory (paged labels, cached unpacking witnesses) must give
//! the results of the dense arrays, value for value.

use serde_json::json;

use std::sync::Arc;

use netweevil_core::{AccessMask, EdgeId, TopologyBundle, TurnRestriction, TurnRestrictionKind};

use super::fixtures::*;
use crate::engine::with_search_memory;
use crate::{
    EngineMode, PreparedRoutingEngine, RouteRequest, SearchMemory, ServiceAreaRequest,
    ServiceAreaThreshold, ServiceAreaThresholdMetric, compile_lower_bound_weights,
    compile_routing_graph,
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
    let (topology, costs, _) = grid_with_ends();
    (topology, costs)
}

/// [`grid`] with the end nodes of every edge.
fn grid_with_ends() -> (TopologyBundle, Vec<f64>, Vec<(u32, u32)>) {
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
    let mut ends = Vec::new();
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
                ends.push((from, to));
            }
            block += 1;
        }
    }
    (topology("search-memory-grid", &nodes, &edges), costs, ends)
}

/// The grid where nobody drives three blocks straight on to the east or to
/// the north: a restriction over three edges for every such run. Most
/// cheapest paths break one, so their routes need the restricted search.
/// Every edge cost has its own fraction, which leaves one cheapest route.
fn restricted_grid() -> (TopologyBundle, Vec<f64>) {
    let (mut topology, mut costs, ends) = grid_with_ends();
    for (edge, cost) in costs.iter_mut().enumerate() {
        *cost += (edge as f64 * 0.618_033_988).fract() * 0.01;
    }
    let edge_between = |from: u32, to: u32| {
        ends.iter()
            .position(|&ends| ends == (from, to))
            .map(|edge| EdgeId(edge as u32))
    };
    let mut restrictions = Vec::new();
    for node in 0..GRID * GRID {
        for step in [1, GRID] {
            let run =
                [0, 1, 2].map(|block| edge_between(node + block * step, node + (block + 1) * step));
            let in_one_row = step == GRID || node % GRID + 3 < GRID;
            if let ([Some(first), Some(second), Some(third)], true) = (run, in_one_row) {
                restrictions.push(TurnRestriction {
                    relation_id: 1_000 + restrictions.len() as i64,
                    kind: TurnRestrictionKind::NoTurn,
                    edge_path: vec![first, second, third],
                    mode_mask: AccessMask::new(AccessMask::CAR),
                    condition: None,
                });
            }
        }
    }
    assert!(restrictions.len() > 100);
    topology.turn_restrictions = restrictions;
    (topology, costs)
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

/// Without stored lower-bound weights, an engine customizes them as it did
/// before profiles stored them, unless the setting or the memory of the
/// machine says otherwise.
#[test]
fn missing_lower_bounds_are_customized_when_memory_allows() {
    use crate::engine::customizes_lower_bounds;
    const GB: u64 = 1 << 30;
    let large = crate::SPARSE_SEARCH_STATES;
    // A network below the limit customizes whatever the machine has.
    assert!(customizes_lower_bounds(
        SearchMemory::Auto,
        large - 1,
        GB,
        Some(GB)
    ));
    // Germany on a laptop: 3 GB of weights and 16 GB of memory.
    assert!(customizes_lower_bounds(
        SearchMemory::Auto,
        large,
        3 * GB,
        Some(16 * GB)
    ));
    assert!(customizes_lower_bounds(
        SearchMemory::Auto,
        large,
        8 * GB,
        Some(16 * GB)
    ));
    // Europe on a laptop: 20 GB of weights.
    assert!(!customizes_lower_bounds(
        SearchMemory::Auto,
        large,
        20 * GB,
        Some(16 * GB)
    ));
    assert!(customizes_lower_bounds(
        SearchMemory::Auto,
        large,
        20 * GB,
        Some(64 * GB)
    ));
    // A system that reports no memory keeps the customization.
    assert!(customizes_lower_bounds(
        SearchMemory::Auto,
        large,
        20 * GB,
        None
    ));
    // The settings decide for every size.
    assert!(customizes_lower_bounds(
        SearchMemory::Dense,
        large,
        20 * GB,
        Some(GB)
    ));
    assert!(!customizes_lower_bounds(
        SearchMemory::Sparse,
        10,
        1,
        Some(64 * GB)
    ));
}

/// The lower-bound weights that a compile stores are the ones an engine
/// customizes on its first restricted route, and an engine that reads them
/// gives the same routes as one that customizes them or has none.
#[test]
fn stored_lower_bounds_are_the_weights_an_engine_customizes() {
    let (topology, costs) = restricted_grid();
    let (hierarchy, mut compiled) = build_test_cch(&topology, &metrics(&costs));
    compile_routing_graph(&topology, &mut compiled).expect("search arrays");
    let lower_bounds = |metrics: &netweevil_core::CompiledProfileBundle| {
        let acceleration = metrics.acceleration.as_ref().expect("acceleration");
        (
            acceleration.lower_bound_upward_weight.to_vec(),
            acceleration.lower_bound_downward_weight.to_vec(),
        )
    };

    // A network of this size stores none unless the setting asks for it.
    let unchanged = with_search_memory(SearchMemory::Auto, || {
        compile_lower_bound_weights(&topology, compiled.clone(), &hierarchy)
    })
    .expect("compile");
    assert_eq!(lower_bounds(&unchanged), (vec![], vec![]));
    let stored = with_search_memory(SearchMemory::Sparse, || {
        compile_lower_bound_weights(&topology, compiled.clone(), &hierarchy)
    })
    .expect("compile");
    let (stored_upward, stored_downward) = lower_bounds(&stored);
    assert_eq!(stored_upward.len(), hierarchy.upward_head.len());
    assert_eq!(stored_downward.len(), hierarchy.downward_tail.len());

    let engine = |metrics: &netweevil_core::CompiledProfileBundle| {
        PreparedRoutingEngine::new(
            Arc::new(topology.clone()),
            Arc::new(metrics.clone()),
            Some(hierarchy.clone()),
        )
        .expect("accelerated engine builds")
    };
    let bounds_of = |engine: &PreparedRoutingEngine| {
        let (graph, _) = engine.routing_graph_for_mode(EngineMode::Auto);
        assert!(graph.has_restriction_sequences());
        let acceleration = graph.acceleration.as_ref().expect("accelerated graph");
        acceleration.lower_bounds.get().map(|bounds| {
            bounds.as_ref().map(|bounds| {
                let (upward, downward) = bounds.arrays();
                (upward.to_vec(), downward.to_vec())
            })
        })
    };

    // An engine without stored weights customizes them on the first route
    // that needs them.
    let (customizing, expected) = with_search_memory(SearchMemory::Dense, || {
        let engine = engine(&compiled);
        assert_eq!(bounds_of(&engine), None);
        let results = results(&engine);
        (engine, results)
    });
    assert_eq!(
        bounds_of(&customizing),
        Some(Some((stored_upward.clone(), stored_downward.clone())))
    );

    with_search_memory(SearchMemory::Sparse, || {
        // Stored weights are there from the start.
        let reading = engine(&stored);
        assert_eq!(
            bounds_of(&reading),
            Some(Some((stored_upward.clone(), stored_downward.clone())))
        );
        assert_eq!(results(&reading), expected);
        // Without them a large network does not customize: it searches
        // without potentials.
        let searching = engine(&compiled);
        assert_eq!(results(&searching), expected);
        assert_eq!(bounds_of(&searching), Some(None));
    });
    with_search_memory(SearchMemory::Dense, || {
        assert_eq!(results(&engine(&stored)), expected);
    });
}
