use netweevil_core::{
    AccessMask, CompiledProfileBundle, DirectedEdge, EDGE_FLAG_BRIDGE, EDGE_FLAG_TUNNEL,
    TopologyBundle, VehicleParams, VehicleRestriction, VehicleRestrictionKind,
    VehicleRestrictionTable,
};
use serde_json::json;

use super::*;
use crate::tests::fixtures::*;

const GRID: u32 = 6;
const STEP_DEG: f64 = 0.001;

/// The way of a street block of the grid.
fn way(block: u32) -> i64 {
    100 + i64::from(block)
}

/// A 6x6 two-way street grid with varied costs. Each street block is one way
/// (`100 + block`) in both directions; `flags` gives the edge flags of a
/// block.
fn grid_with(flags: impl Fn(u32) -> u32) -> (TopologyBundle, CompiledProfileBundle) {
    grid_and_pieces(flags, &[])
}

/// The grid of [`grid_with`] and, for each of `pieces`, ten short two-way
/// streets in a row from a point (in grid steps) to the right. A street
/// joins the row to a node of the grid, and the profile cannot use it: the
/// row is part of the network, and cut off for the profile.
fn grid_and_pieces(
    flags: impl Fn(u32) -> u32,
    pieces: &[((f64, f64), u32)],
) -> (TopologyBundle, CompiledProfileBundle) {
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
    let mut block = 0_u32;
    for id in 0..GRID * GRID {
        let neighbours = [
            (id % GRID + 1 < GRID).then_some(id + 1),
            (id / GRID + 1 < GRID).then_some(id + GRID),
        ];
        for neighbour in neighbours.into_iter().flatten() {
            for (from, to) in [(id, neighbour), (neighbour, id)] {
                edges.push(DirectedEdge {
                    flags: flags(block),
                    source_direction: if from < to { 1 } else { -1 },
                    ..edge(edges.len() as u32, from, to, way(block), 80)
                });
                costs.push(f64::from(5 + (block * 7 + from) % 11));
            }
            block += 1;
        }
    }
    let mut closed = Vec::new();
    for (piece, &((x, y), joins)) in pieces.iter().enumerate() {
        let first = nodes.len() as u32;
        nodes.extend((0..=10).map(|step| {
            (
                6.0 + (x + 0.05 * f64::from(step)) * STEP_DEG,
                53.0 + y * STEP_DEG,
            )
        }));
        let streets = (0..10)
            .map(|step| (first + step, first + step + 1, true))
            .chain([(first, joins, false)]);
        for (street, (a, b, open)) in streets.enumerate() {
            for (from, to) in [(a, b), (b, a)] {
                if !open {
                    closed.push(edges.len());
                }
                edges.push(DirectedEdge {
                    source_direction: if from < to { 1 } else { -1 },
                    ..edge(
                        edges.len() as u32,
                        from,
                        to,
                        900 + (piece * 20 + street) as i64,
                        4,
                    )
                });
                costs.push(3.0);
            }
        }
    }
    let mut metrics = metrics(&costs);
    for edge in closed {
        set_edge_cost(&mut metrics, edge, None);
    }
    (topology("resilience-grid", &nodes, &edges), metrics)
}

/// Every fourth block is a bridge and every seventh a tunnel.
fn structure_flags(block: u32) -> u32 {
    if block % 7 == 3 {
        EDGE_FLAG_TUNNEL
    } else if block % 4 == 1 {
        EDGE_FLAG_BRIDGE
    } else {
        0
    }
}

fn grid() -> (TopologyBundle, CompiledProfileBundle) {
    grid_with(structure_flags)
}

fn grid_point(id: &str, x: f64, y: f64) -> LabeledPoint {
    point(id, 6.0 + x * STEP_DEG, 53.0 + y * STEP_DEG)
}

fn route_request(value: serde_json::Value) -> ResilienceRouteRequest {
    let mut request = json!({
        "route_id": "r",
        "origin": {"id": "o", "lon": 6.0, "lat": 53.0},
        "destination": {
            "id": "d",
            "lon": 6.0 + 5.0 * STEP_DEG,
            "lat": 53.0 + 5.0 * STEP_DEG,
        },
        "snap": {"max_distance_m": 150.0},
    });
    for (key, value) in value.as_object().expect("an object") {
        request[key] = value.clone();
    }
    serde_json::from_value(request).expect("route request parses")
}

fn best(result: &ResilienceRouteResult) -> &ResilienceRoute {
    assert_eq!(result.status, ResilienceStatus::Ok);
    &result.routes[0]
}

/// A line of six nodes: a plain way 10, a bridge of the ways 11 and 12, a
/// tunnel 13 and a second bridge 14 that touches the tunnel only. `reverse`
/// stores the edges in the opposite order.
fn line(reverse: bool) -> TopologyBundle {
    let nodes = (0..6)
        .map(|id| (6.0 + f64::from(id) * STEP_DEG, 53.0))
        .collect::<Vec<_>>();
    let flags = [
        0,
        EDGE_FLAG_BRIDGE,
        EDGE_FLAG_BRIDGE,
        EDGE_FLAG_TUNNEL,
        EDGE_FLAG_BRIDGE,
    ];
    let mut blocks = Vec::new();
    for block in 0..5_u32 {
        for (from, to) in [(block, block + 1), (block + 1, block)] {
            blocks.push((from, to, 10 + i64::from(block), flags[block as usize]));
        }
    }
    if reverse {
        blocks.reverse();
    }
    let edges = blocks
        .into_iter()
        .enumerate()
        .map(|(id, (from, to, way_id, flags))| DirectedEdge {
            flags,
            source_direction: if from < to { 1 } else { -1 },
            access_mask: AccessMask::new(AccessMask::CAR | AccessMask::HGV),
            ..edge(id as u32, from, to, way_id, 70)
        })
        .collect::<Vec<_>>();
    topology("resilience-line", &nodes, &edges)
}

fn ids_and_ways(index: &StructureIndex) -> Vec<(String, Vec<i64>, usize)> {
    let mut found = index
        .structures()
        .iter()
        .map(|structure| {
            (
                structure.id.clone(),
                structure.way_ids.clone(),
                structure.edges.len(),
            )
        })
        .collect::<Vec<_>>();
    found.sort();
    found
}

#[test]
fn touching_flagged_edges_of_one_kind_make_one_structure() {
    let index = StructureIndex::build(&line(false));
    assert_eq!(
        ids_and_ways(&index),
        vec![
            ("bridge-11".to_string(), vec![11, 12], 4),
            ("bridge-14".to_string(), vec![14], 2),
            ("tunnel-13".to_string(), vec![13], 2),
        ]
    );
    let bridge = index.get(index.position("bridge-11").expect("the bridge"));
    assert_eq!(bridge.kind, StructureKind::Bridge);
    // Both directions are one structure, and its length is that of one
    // direction.
    assert_eq!(bridge.length_m, 140.0);
    for &edge in &bridge.edges {
        assert_eq!(index.of_edge(edge as usize), index.position("bridge-11"));
    }
}

#[test]
fn structure_ids_do_not_depend_on_the_order_of_the_edges() {
    let forward = StructureIndex::build(&line(false));
    let reversed = StructureIndex::build(&line(true));
    assert_eq!(ids_and_ways(&forward), ids_and_ways(&reversed));
}

#[test]
fn a_structure_is_open_closed_or_not_passable() {
    let mut topology = line(false);
    // The bridge of way 14 is 3.0 m high.
    let mut table = VehicleRestrictionTable {
        restrictions: vec![VehicleRestriction {
            modes: AccessMask::new(AccessMask::VEHICLES),
            kind: VehicleRestrictionKind::MaxHeightCm(300),
        }],
        ..Default::default()
    };
    for edge in 0..topology.edge_count() {
        if topology.edge_source_way_id(edge) == 14 {
            table.edges.push(edge as u32);
            table.edge_restrictions.push(0);
        }
    }
    topology.edge_layers.vehicle_restrictions = table;
    let metrics = compile_truck_profile(&topology, None);
    let engine = cch_engine(topology, &metrics);
    let context = ResilienceContext::new(&engine, None);
    let request: StructuresRequest = serde_json::from_value(json!({
        "closures": {"way_ids": [13]},
        "vehicle": {"height_m": 4.2},
    }))
    .expect("request parses");
    let result = execute_structures(&context, &request).expect("inventory");
    let status = |id: &str| {
        result
            .structures
            .iter()
            .find(|structure| structure.id == id)
            .unwrap_or_else(|| panic!("structure {id}"))
            .status
    };
    assert_eq!(result.total, 3);
    assert_eq!(status("bridge-11"), StructureStatus::Open);
    assert_eq!(status("tunnel-13"), StructureStatus::Closed);
    assert_eq!(status("bridge-14"), StructureStatus::NotPassable);
    let limited = result
        .structures
        .iter()
        .find(|structure| structure.id == "bridge-14")
        .expect("the low bridge");
    assert_eq!(limited.limits.max_height_m, Some(3.0));

    // Without the vehicle the low bridge is open, and a selector by limit
    // finds it.
    let request: StructuresRequest = serde_json::from_value(json!({
        "select": {"height_limit_below_m": 4.2},
    }))
    .expect("request parses");
    let result = execute_structures(&context, &request).expect("inventory");
    assert_eq!(result.matched, 1);
    assert_eq!(result.structures[0].id, "bridge-14");
    assert_eq!(result.structures[0].status, StructureStatus::Open);
}

/// Each row of a sweep is what a route request with that one closure
/// returns, and what an exact search finds on the metric without the edges
/// of the structure.
#[test]
fn sweep_rows_equal_a_full_rerun_with_the_closure() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology.clone(), &metrics);
    let context = ResilienceContext::new(&engine, None);
    let index_graph = crate::build_routing_graph(&topology, &metrics).unwrap();
    let origins = [(0.0, 0.0), (5.0, 0.0), (0.0, 5.0), (5.0, 5.0), (2.0, 3.0)];
    let destinations = [(5.0, 4.0), (1.0, 5.0), (4.0, 0.0), (0.0, 2.0), (3.0, 3.0)];
    let points = |prefix: &str, places: &[(f64, f64)]| {
        places
            .iter()
            .enumerate()
            .map(|(index, &(x, y))| grid_point(&format!("{prefix}{index}"), x, y))
            .collect::<Vec<_>>()
    };
    for candidates in ["best_route", "all_routes", "selection"] {
        let request: BottleneckRequest = serde_json::from_value(json!({
            "analysis_id": "sweep",
            "origins": points("o", &origins),
            "destinations": points("d", &destinations),
            "snap": {"max_distance_m": 150.0},
            "alternatives": {"max_routes": 3},
            "candidates": candidates,
        }))
        .expect("sweep request parses");
        let result = execute_bottlenecks(&context, &request).expect("sweep");
        assert_eq!(result.pairs.len(), 25);
        let (mut detours, mut unaffected) = (0, 0);
        for row in &result.rows {
            let pair = result
                .pairs
                .iter()
                .find(|pair| pair.pair_id == row.pair_id)
                .expect("the pair of the row");
            let origin = request
                .origins
                .iter()
                .find(|point| point.id == pair.origin_id)
                .expect("origin");
            let destination = request
                .destinations
                .iter()
                .find(|point| point.id == pair.destination_id)
                .expect("destination");
            let label = format!("{candidates} {} {}", row.pair_id, row.structure_id);

            let rerun = execute_resilience_route(
                &context,
                &route_request(json!({
                    "origin": origin,
                    "destination": destination,
                    "closures": {"structure_ids": [row.structure_id]},
                })),
            )
            .expect("rerun");
            let avoid: AvoidOptions =
                serde_json::from_value(json!({"source_feature_ids": row.way_ids}))
                    .expect("avoid parses");
            let resolved =
                resolve_avoid(&topology, &metrics, &index_graph.edge_spatial_index, &avoid)
                    .expect("avoid resolves");
            let mut reference_request =
                crate::tests::fixtures::route_request("r", origin.clone(), destination.clone());
            reference_request.snap = snap_within(150.0);
            let reference = exact_engine(topology.clone(), resolved.apply(&metrics))
                .execute_route(&reference_request);

            if row.outcome == BottleneckOutcome::NoRoute {
                assert_eq!(rerun.status, ResilienceStatus::NoRoute, "{label}");
                assert!(reference.is_err(), "{label}");
                assert_eq!(row.travel_time_s, None, "{label}");
                continue;
            }
            let route = best(&rerun);
            let time = row.travel_time_s.expect("a time");
            assert!(
                (time - route.travel_time_s).abs() < 1e-9,
                "{label}: {time} is not the {} of a rerun",
                route.travel_time_s
            );
            assert_eq!(row.distance_m, Some(route.distance_m), "{label}");
            let reference = reference.unwrap_or_else(|error| panic!("{label}: {error}"));
            assert!(
                (route.generalized_cost - reference.summary.total_generalized_cost).abs() < 1e-9,
                "{label}: cost {} differs from the exact {}",
                route.generalized_cost,
                reference.summary.total_generalized_cost
            );
            let base = &pair.routes[0];
            let extra = row.extra_time_s.expect("a difference");
            assert!(
                (extra - (time - base.travel_time_s)).abs() < 1e-9,
                "{label}"
            );
            match row.outcome {
                BottleneckOutcome::Unaffected => {
                    unaffected += 1;
                    assert!(!row.on_routes.contains(&0), "{label}");
                    assert!(extra.abs() < 1e-9, "{label}");
                }
                _ => {
                    detours += 1;
                    assert!(row.on_routes.contains(&0), "{label}");
                    assert!(extra >= -1e-9, "{label}");
                }
            }
        }
        assert!(detours > 0, "{candidates}: no detour was tested");
        match candidates {
            "best_route" => assert_eq!(unaffected, 0),
            // One row for each structure and pair.
            "selection" => {
                assert!(unaffected > 0);
                assert_eq!(result.rows.len(), 25 * context.structures().len());
            }
            _ => {}
        }
        // One row for each structure of a pair.
        let mut keys = result
            .rows
            .iter()
            .map(|row| (row.pair_id.as_str(), row.structure_id.as_str()))
            .collect::<Vec<_>>();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), result.rows.len(), "{candidates}");
    }
}

#[test]
fn a_bridge_without_a_way_around_leaves_no_route() {
    let topology = line(false);
    let metrics = uniform_metrics(topology.edge_count(), 10.0);
    let engine = cch_engine(topology, &metrics);
    let context = ResilienceContext::new(&engine, None);
    let request: BottleneckRequest = serde_json::from_value(json!({
        "analysis_id": "line",
        "origin": {"id": "a", "lon": 6.0, "lat": 53.0},
        "destination": {"id": "b", "lon": 6.0 + 5.0 * STEP_DEG, "lat": 53.0},
        "snap": {"max_distance_m": 30.0},
    }))
    .expect("request parses");
    let result = execute_bottlenecks(&context, &request).expect("sweep");
    assert_eq!(result.rows.len(), 3);
    assert!(
        result
            .rows
            .iter()
            .all(|row| row.outcome == BottleneckOutcome::NoRoute)
    );
    assert_eq!(result.pairs[0].no_route_count, 3);
    let csv = bottlenecks_csv(&result);
    assert_eq!(csv.lines().count(), 4);
    assert!(csv.contains("a-b,bridge-11,bridge,"));
    let geojson = bottlenecks_geojson(&result);
    assert_eq!(geojson["type"], "FeatureCollection");
}

/// A way id, a structure id, a point, a line and an area close the same
/// block and give the same route.
#[test]
fn every_kind_of_closure_closes_the_road() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology.clone(), &metrics);
    let context = ResilienceContext::new(&engine, None);
    let open = execute_resilience_route(&context, &route_request(json!({}))).expect("route");
    let on_route = context
        .structures()
        .on_path(&topology, &route_edges(&context, &json!({})));
    let structure = on_route
        .iter()
        .map(|&(position, _)| context.structures().get(position))
        .find(|structure| structure.way_ids.len() == 1)
        .expect("a structure of one block")
        .clone();
    let [lon, lat] = structure.center();
    let d = STEP_DEG / 10.0;
    let along = structure.bounds[2] - structure.bounds[0] > d;
    let (dx, dy) = if along {
        (2.0 * d, 0.0)
    } else {
        (0.0, 2.0 * d)
    };
    let closures = [
        json!({"way_ids": structure.way_ids}),
        json!({"structure_ids": [structure.id]}),
        json!({"points": [{"lon": lon, "lat": lat, "radius_m": 10.0}]}),
        json!({"lines": [{"points": [[lon - dx, lat - dy], [lon + dx, lat + dy]], "buffer_m": 5.0}]}),
        json!({"polygons": [[[
            [lon - d, lat - d], [lon + d, lat - d], [lon + d, lat + d], [lon - d, lat + d],
            [lon - d, lat - d]
        ]]]}),
        json!({"rules": [{"ids": [structure.id]}]}),
    ];
    let mut costs = Vec::new();
    for closure in closures {
        let result =
            execute_resilience_route(&context, &route_request(json!({"closures": closure})))
                .expect("route");
        assert_eq!(
            result.closures.closed_structure_ids,
            vec![structure.id.clone()],
            "{closure}"
        );
        assert_eq!(result.closures.closed_edge_count, 2, "{closure}");
        costs.push(best(&result).generalized_cost);
    }
    assert!(costs[0] > best(&open).generalized_cost);
    assert!(costs.iter().all(|cost| (cost - costs[0]).abs() < 1e-9));

    let unknown = execute_resilience_route(
        &context,
        &route_request(json!({"closures": {"way_ids": [5], "structure_ids": ["bridge-5"]}})),
    )
    .expect("route");
    assert_eq!(unknown.closures.unmatched.len(), 2);
}

/// The edges of the best route of a request, from its structure list.
fn route_edges(context: &ResilienceContext<'_>, request: &serde_json::Value) -> Vec<usize> {
    let request = route_request(request.clone());
    let overlay = context
        .overlay(&request.closures, None, request.certainty.as_ref())
        .expect("overlay");
    let set = find_routes(
        context,
        &request.origin,
        &request.destination,
        &request.snap,
        &overlay,
        &request.alternatives,
    )
    .expect("search")
    .expect("a route");
    set.routes[0].1.path.edge_indexes.clone()
}

fn route_ways(context: &ResilienceContext<'_>, request: &serde_json::Value) -> Vec<i64> {
    route_edges(context, request)
        .into_iter()
        .map(|edge| context.topology().edge_source_way_id(edge))
        .collect()
}

#[test]
fn equal_scores_give_the_routes_of_a_request_without_scores() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let context = ResilienceContext::new(&engine, None);
    let alternatives = json!({"max_routes": 3, "max_cost_ratio": 2.0});
    let plain = json!({"alternatives": alternatives});
    let scores = (0..60)
        .map(|block| json!({"way_id": way(block), "score": 0.4}))
        .collect::<Vec<_>>();
    let scored = json!({
        "alternatives": alternatives,
        "certainty": {"scores": scores, "default_score": 0.4, "time_per_halving_s": 900.0},
    });
    let without = execute_resilience_route(&context, &route_request(plain)).expect("route");
    let with = execute_resilience_route(&context, &route_request(scored)).expect("route");
    assert!(without.routes.len() > 1);
    assert_eq!(without.routes.len(), with.routes.len());
    for (a, b) in without.routes.iter().zip(&with.routes) {
        assert_eq!(a.geometry, b.geometry);
        assert_eq!(a.travel_time_s, b.travel_time_s);
        assert_eq!(a.generalized_cost, b.generalized_cost);
        assert_eq!(a.certainty, None);
        assert_eq!(b.certainty, Some(1.0));
        assert_eq!(b.lowest_score, Some(0.4));
    }
}

#[test]
fn route_certainty_is_the_product_of_the_relative_scores() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let context = ResilienceContext::new(&engine, None);
    let ways = route_ways(&context, &json!({}));
    assert!(ways.len() >= 10);
    let (first, second) = (ways[2], ways[5]);
    // Two entries for the first way: the lowest applies.
    let scores = json!([
        {"way_id": first, "score": 0.9},
        {"way_id": first, "score": 0.5},
        {"way_id": second, "score": 0.8},
    ]);

    // Without a trade-off the route stays, and reports its certainty.
    let reported = execute_resilience_route(
        &context,
        &route_request(json!({"certainty": {"scores": scores}})),
    )
    .expect("route");
    let route = best(&reported);
    assert!((route.certainty.expect("certainty") - 0.5 * 0.8).abs() < 1e-6);
    assert_eq!(route.lowest_score, Some(0.5));
    let weakest = route.weakest_section.as_ref().expect("weakest section");
    assert_eq!(weakest.way_id, first);
    assert_eq!(weakest.score, 0.5);
    let summary = reported.certainty.as_ref().expect("summary");
    assert_eq!(summary.scored_way_count, 2);
    assert_eq!(summary.reference_score, 1.0);

    // Scores count relative to the best score: with a default of 0.8 the
    // second way is as certain as the rest.
    let relative = execute_resilience_route(
        &context,
        &route_request(json!({"certainty": {"scores": scores, "default_score": 0.8}})),
    )
    .expect("route");
    assert!((best(&relative).certainty.expect("certainty") - 0.5 / 0.8).abs() < 1e-6);

    // With a high price on certainty the route leaves both ways.
    let avoiding = execute_resilience_route(
        &context,
        &route_request(json!({
            "certainty": {"scores": scores, "time_per_halving_s": 100000.0},
        })),
    )
    .expect("route");
    let route = best(&avoiding);
    assert_eq!(route.certainty, Some(1.0));
    assert!(route.travel_time_s > best(&reported).travel_time_s);

    // The trade-off set runs from the fastest to the most certain route.
    let set = execute_resilience_route(
        &context,
        &route_request(json!({
            "certainty": {"scores": scores},
            "alternatives": {"max_routes": 4, "method": "tradeoff"},
        })),
    )
    .expect("route");
    assert!(set.routes.len() >= 2);
    assert_eq!(set.routes[0].role, ResilienceRouteRole::Fastest);
    assert_eq!(
        set.routes.last().expect("a route").role,
        ResilienceRouteRole::MostCertain
    );
    assert_eq!(set.routes[0].travel_time_s, best(&reported).travel_time_s);
    assert_eq!(set.routes.last().expect("a route").certainty, Some(1.0));
    for pair in set.routes.windows(2) {
        assert!(pair[0].travel_time_s < pair[1].travel_time_s);
        assert!(pair[0].certainty < pair[1].certainty);
    }
}

#[test]
fn the_floor_closes_ways_below_it() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let context = ResilienceContext::new(&engine, None);
    let ways = route_ways(&context, &json!({}));
    let low = ways[4];
    let floor = json!({
        "certainty": {"scores": [{"way_id": low, "score": 0.3}], "min_score": 0.5},
    });
    let floored = execute_resilience_route(&context, &route_request(floor.clone())).expect("route");
    let closed = execute_resilience_route(
        &context,
        &route_request(json!({"closures": {"way_ids": [low]}})),
    )
    .expect("route");
    assert!(!route_ways(&context, &floor).contains(&low));
    assert_eq!(best(&floored).travel_time_s, best(&closed).travel_time_s);
    assert_eq!(
        floored
            .certainty
            .as_ref()
            .expect("summary")
            .excluded_way_count,
        1
    );

    for wrong in [
        json!({"scores": [{"way_id": low, "score": 0.0}]}),
        json!({"scores": [{"way_id": low, "score": 1.5}]}),
        json!({"scores": [{"score": 0.5}]}),
        json!({"scores": [], "time_per_halving_s": -1.0}),
    ] {
        assert!(
            execute_resilience_route(&context, &route_request(json!({"certainty": wrong})))
                .is_err(),
            "{wrong} is accepted"
        );
    }
}

#[test]
fn alternatives_differ_by_the_share_that_the_request_allows() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let context = ResilienceContext::new(&engine, None);
    let result = execute_resilience_route(
        &context,
        &route_request(json!({
            "alternatives": {"max_routes": 4, "max_cost_ratio": 2.0, "max_shared_share": 0.4},
        })),
    )
    .expect("route");
    assert!(result.routes.len() >= 3, "{} routes", result.routes.len());
    assert_eq!(result.routes[0].role, ResilienceRouteRole::Best);
    let limit = result.routes[0].generalized_cost * 2.0;
    for pair in result.routes[1..].windows(2) {
        assert!(pair[0].generalized_cost <= pair[1].generalized_cost);
    }
    for route in &result.routes[1..] {
        assert_eq!(route.role, ResilienceRouteRole::Alternative);
        assert!(route.shared_share <= 0.4 + 1e-12);
        assert!(route.generalized_cost <= limit);
        assert!(route.generalized_cost >= result.routes[0].generalized_cost);
    }
    let features = resilience_routes_geojson(&result);
    assert_eq!(
        features["features"].as_array().expect("features").len(),
        result.routes.len()
    );
}

#[test]
fn a_score_file_reads_as_json_or_csv() {
    let csv = write_temp_file(
        "resilience-scores.csv",
        "way_id,structure_id,score\n101,,0.8\n,bridge-105,0.6\n",
    );
    let entries = read_score_entries(&csv).expect("csv reads");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].way_id, Some(101));
    assert_eq!(entries[1].structure_id.as_deref(), Some("bridge-105"));
    assert_eq!(entries[1].score, 0.6);
    // As a spreadsheet writes it: a byte-order mark, quotes, a comma in a
    // name, an empty line and a point.
    let csv = write_temp_file(
        "resilience-scores-quoted.csv",
        "\u{feff}\"Name\",\"lon\",\"lat\",\"radius_m\",\"score\"\r\n\"Brücke, Nord\",,,,0.7\r\n\r\n,6.5,53.25,40,0.9\r\n",
    );
    let entries = read_score_entries(&csv).expect("quoted csv reads");
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name.as_deref(), Some("Brücke, Nord"));
    assert_eq!(entries[0].score, 0.7);
    let point = entries[1].point.as_ref().expect("a point");
    assert_eq!((point.lon, point.lat, point.radius_m), (6.5, 53.25, 40.0));
    let csv = write_temp_file("resilience-scores-bad.csv", "way_id,score\n101,high\n");
    let error = read_score_entries(&csv).expect_err("a score that is no number");
    assert!(format!("{error:#}").contains("row 2"), "{error:#}");
    let json = write_temp_file(
        "resilience-scores.json",
        r#"{"scores": [{"way_id": 101, "score": 0.8}]}"#,
    );
    assert_eq!(read_score_entries(&json).expect("json reads").len(), 1);
}

#[test]
fn a_closure_set_merges_and_removes_entries() {
    let mut set: ClosureSet =
        serde_json::from_value(json!({"way_ids": [1, 2], "structure_ids": ["bridge-3"]}))
            .expect("set parses");
    let more: ClosureSet = serde_json::from_value(json!({"way_ids": [2, 4]})).expect("set parses");
    set.merge(&more);
    assert_eq!(set.way_ids, vec![1, 2, 4]);
    assert_eq!(set.len(), 4);
    assert_eq!(set.remove(&more), 2);
    assert_eq!(set.way_ids, vec![1]);
    assert!(!set.is_empty());
}

#[test]
fn a_vehicle_of_the_request_only_adds_limits() {
    let mut topology = line(false);
    topology.edge_layers.vehicle_restrictions = VehicleRestrictionTable {
        restrictions: vec![VehicleRestriction {
            modes: AccessMask::new(AccessMask::VEHICLES),
            kind: VehicleRestrictionKind::MaxHeightCm(300),
        }],
        edges: vec![0],
        edge_restrictions: vec![0],
    };
    let vehicle = |height_m| VehicleParams {
        height_m: Some(height_m),
        ..Default::default()
    };
    let metrics = compile_truck_profile(&topology, Some(vehicle(4.0)));
    let engine = cch_engine(topology, &metrics);
    let context = ResilienceContext::new(&engine, None);
    assert!(
        context
            .overlay(&ClosureSet::default(), Some(&vehicle(4.2)), None)
            .is_ok()
    );
    assert!(
        context
            .overlay(&ClosureSet::default(), Some(&vehicle(2.5)), None)
            .is_err()
    );
}

/// A result as JSON without its timings.
fn without_timings(result: &impl serde::Serialize) -> serde_json::Value {
    fn strip(value: &mut serde_json::Value) {
        match value {
            serde_json::Value::Object(fields) => {
                fields.remove("timings");
                fields.values_mut().for_each(strip);
            }
            serde_json::Value::Array(items) => items.iter_mut().for_each(strip),
            _ => {}
        }
    }
    let mut value = serde_json::to_value(result).expect("a result is JSON");
    strip(&mut value);
    value
}

#[test]
fn a_search_that_moves_to_the_cells_gives_the_routes_of_the_maps() {
    let (topology, metrics) = grid();
    // No turn 0 -> 1 -> 2 -> 8, so that some states are inside a
    // restriction and stay in the maps.
    let topology = with_no_turn(topology, 1, &[0, 4, 10]);
    let engine = cch_engine(topology, &metrics);
    let context = ResilienceContext::new(&engine, None);
    let scores = json!([
        {"way_id": way(0), "score": 0.5},
        {"way_id": way(7), "score": 0.7},
        {"way_id": way(20), "score": 0.6},
        {"way_id": way(31), "score": 0.9},
    ]);
    let structure = context.structures().structures()[0].id.clone();
    let routes = [
        json!({"alternatives": {"max_routes": 4, "max_shared_share": 0.8}}),
        json!({
            "alternatives": {"max_routes": 4, "max_shared_share": 0.8},
            "closures": {"way_ids": [way(2), way(13)], "structure_ids": [structure]},
        }),
        json!({
            "alternatives": {"max_routes": 3, "max_shared_share": 0.9},
            "certainty": {"scores": scores, "time_per_halving_s": 30.0},
        }),
        json!({
            "alternatives": {"max_routes": 5, "method": "tradeoff"},
            "certainty": {"scores": scores},
        }),
        json!({"certainty": {"scores": scores, "min_score": 0.65}}),
    ];
    let sweep: BottleneckRequest = serde_json::from_value(json!({
        "analysis_id": "sweep",
        "origins": [grid_point("o0", 0.0, 0.0), grid_point("o1", 5.0, 0.0)],
        "destinations": [grid_point("d0", 5.0, 5.0), grid_point("d1", 0.0, 4.0)],
        "snap": {"max_distance_m": 150.0},
        "alternatives": {"max_routes": 2},
        "candidates": "selection",
    }))
    .expect("sweep request parses");
    let run = || {
        let mut results = routes
            .iter()
            .map(|request| {
                let result = execute_resilience_route(&context, &route_request(request.clone()))
                    .expect("routes");
                assert_eq!(result.status, ResilienceStatus::Ok);
                without_timings(&result)
            })
            .collect::<Vec<_>>();
        results.push(without_timings(
            &execute_bottlenecks(&context, &sweep).expect("sweep"),
        ));
        results
    };
    // The grid is far below the number of labels at which a search moves.
    let in_maps = run();
    // At once, after the seeds, and in the middle of a search.
    for labels in [0, 1, 4, 13, 40] {
        let in_cells = crate::engine::with_overlay_map_labels(labels, run);
        for (index, (cells, maps)) in in_cells.iter().zip(&in_maps).enumerate() {
            assert_eq!(cells, maps, "request {index}, moved at {labels} labels");
        }
    }
}

#[test]
fn the_cells_of_a_search_serve_the_next_destination() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let context = ResilienceContext::new(&engine, None);
    let request = |x: f64, y: f64| {
        route_request(json!({
            "destination": grid_point("d", x, y),
            "alternatives": {"max_routes": 3, "max_shared_share": 0.9},
        }))
    };
    let places = [(5.0, 5.0), (0.0, 5.0), (3.0, 2.0), (5.0, 0.0), (5.0, 5.0)];
    let in_maps = places
        .iter()
        .map(|&(x, y)| {
            without_timings(&execute_resilience_route(&context, &request(x, y)).unwrap())
        })
        .collect::<Vec<_>>();
    // One search after the other on this thread: each takes the cells that
    // the one before handed back, with its labels and potentials in them.
    let in_cells = crate::engine::with_overlay_map_labels(2, || {
        places
            .iter()
            .map(|&(x, y)| {
                without_timings(&execute_resilience_route(&context, &request(x, y)).unwrap())
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(in_cells, in_maps);
}

#[test]
fn a_point_next_to_a_cut_off_piece_of_road_snaps_to_the_network() {
    // A row of streets beyond each of two corners of the grid, which the
    // profile cannot leave. A point next to a row has all its nearest roads
    // on the row.
    let pieces = [((5.1, 5.3), GRID * GRID - 1), ((-0.6, -0.3), 0)];
    let (topology, metrics) = grid_and_pieces(structure_flags, &pieces);
    let engine = cch_engine(topology, &metrics);
    let context = ResilienceContext::new(&engine, None);
    let (plain_topology, plain_metrics) = grid();
    let plain_engine = cch_engine(plain_topology, &plain_metrics);
    let plain = ResilienceContext::new(&plain_engine, None);

    let near_far_piece = grid_point("d", 5.35, 5.32);
    let near_near_piece = grid_point("o", -0.35, -0.32);
    for (origin, destination, moved) in [
        (grid_point("o", 0.0, 0.0), near_far_piece.clone(), vec!["d"]),
        (
            near_near_piece.clone(),
            grid_point("d", 5.0, 5.0),
            vec!["o"],
        ),
        (
            near_near_piece.clone(),
            near_far_piece.clone(),
            vec!["o", "d"],
        ),
    ] {
        let request = json!({"origin": origin, "destination": destination});
        let result = execute_resilience_route(&context, &route_request(request)).expect("routes");
        let label = format!("{} to {}", origin.id, destination.id);
        // The route of the grid between the corners that the points are at.
        let expected = execute_resilience_route(&plain, &route_request(json!({}))).unwrap();
        assert_eq!(
            best(&result).travel_time_s,
            best(&expected).travel_time_s,
            "{label}"
        );
        assert_eq!(
            result.warnings.len(),
            moved.len(),
            "{label}: {:?}",
            result.warnings
        );
        for (warning, id) in result.warnings.iter().zip(&moved) {
            assert!(warning.contains(&format!("'{id}'")), "{label}: {warning}");
            assert!(warning.contains("cut off"), "{label}: {warning}");
        }
    }

    // Both points on the same row: that is a route, not a cut-off end.
    let on_piece = execute_resilience_route(
        &context,
        &route_request(json!({
            "origin": grid_point("o", 5.15, 5.31),
            "destination": grid_point("d", 5.45, 5.31),
        })),
    )
    .expect("routes");
    assert_eq!(on_piece.status, ResilienceStatus::Ok);
    assert!(on_piece.warnings.is_empty(), "{:?}", on_piece.warnings);
    assert!(best(&on_piece).distance_m < 30);

    // A sweep gives the warning of a point once for all its pairs.
    let sweep: BottleneckRequest = serde_json::from_value(json!({
        "analysis_id": "sweep",
        "origins": [grid_point("o0", 0.0, 0.0), grid_point("o1", 5.0, 0.0)],
        "destinations": [near_far_piece],
        "snap": {"max_distance_m": 150.0},
    }))
    .expect("sweep request parses");
    let result = execute_bottlenecks(&context, &sweep).expect("sweep");
    assert!(
        result
            .pairs
            .iter()
            .all(|pair| pair.status == ResilienceStatus::Ok)
    );
    assert_eq!(result.warnings.len(), 1, "{:?}", result.warnings);
}

#[test]
fn the_potentials_of_an_overlay_are_the_costs_that_are_left() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let context = ResilienceContext::new(&engine, None);
    let graph = context.graph();
    let edge_count = graph.edge_costs.len();
    let closed = |edge: usize| edge % 5 == 2;
    let extra = |edge: usize| {
        if edge.is_multiple_of(3) {
            2.5 + (edge % 7) as f64
        } else {
            0.0
        }
    };
    // The second seed is a closed edge, which no route ends on.
    let seeds = [(edge_count - 1, -1.5), (7, 0.0), (40, -0.25)];
    assert!(!closed(edge_count - 1) && closed(7) && !closed(40));
    let potentials = overlay_potentials(graph, &seeds, closed, extra).expect("potentials");
    assert_eq!(potentials.len(), edge_count);
    let mut plain = OverlaySearch::new(graph, &seeds, None).expect("a search");
    let mut sharp = OverlaySearch::new(graph, &seeds, Some(potentials.clone())).expect("a search");

    // A search that closes more edges and adds more cost than the
    // potentials know.
    let closed_more = |edge: usize| closed(edge) || edge % 11 == 4;
    let extra_more = |edge: usize| extra(edge) + if edge % 4 == 1 { 1.25 } else { 0.0 };
    let (mut with_a_way, mut cut_off, mut detours) = (0, 0, 0);
    for edge in (0..edge_count).filter(|&edge| !closed(edge)) {
        let start = [(edge, 0.0)];
        let cost = |search: &mut OverlaySearch<'_>, more: bool| {
            let path = if more {
                search.route(&start, closed_more, extra_more, f64::INFINITY)
            } else {
                search.route(&start, closed, extra, f64::INFINITY)
            };
            path.expect("a search")
                .map(|path| path.total_generalized_cost)
        };
        // The cost of a route from the edge has the extra cost of the edge.
        match cost(&mut plain, false) {
            Some(total) => {
                let left = total - extra(edge);
                assert!(
                    potentials[edge] <= left && potentials[edge] > left - 1e-6,
                    "edge {edge}: potential {} with {left} left",
                    potentials[edge]
                );
                with_a_way += 1;
            }
            None => {
                assert!(potentials[edge].is_infinite(), "edge {edge}");
                cut_off += 1;
            }
        }
        assert_eq!(
            cost(&mut sharp, false),
            cost(&mut plain, false),
            "edge {edge}"
        );
        let more = cost(&mut plain, true);
        assert_eq!(cost(&mut sharp, true), more, "edge {edge} with more closed");
        if more != cost(&mut plain, false) {
            detours += 1;
        }
    }
    assert!(
        with_a_way >= 80 && cut_off == 0,
        "{with_a_way} edges with a way, {cut_off} without"
    );
    assert!(detours >= 20, "{detours} edges with another cost");
}

#[test]
fn sweep_rows_under_closures_and_scores_equal_a_full_rerun() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let context = ResilienceContext::new(&engine, None);
    let origins = [(0.0, 0.0), (5.0, 0.0), (0.0, 5.0), (5.0, 5.0), (2.0, 3.0)];
    let destinations = [(5.0, 4.0), (1.0, 5.0), (4.0, 0.0), (0.0, 2.0), (3.0, 3.0)];
    let points = |prefix: &str, places: &[(f64, f64)]| {
        places
            .iter()
            .enumerate()
            .map(|(index, &(x, y))| grid_point(&format!("{prefix}{index}"), x, y))
            .collect::<Vec<_>>()
    };
    // A bridge and a street are closed for every rerun, and every third
    // street has a score.
    let (closed_structure, closed_way) = ("bridge-101", way(12));
    let time_per_halving_s = 20.0;
    let certainty = json!({
        "time_per_halving_s": time_per_halving_s,
        "scores": (0..60)
            .step_by(3)
            .map(|block| json!({"way_id": way(block), "score": 0.55 + 0.05 * f64::from(block % 8)}))
            .collect::<Vec<_>>(),
    });
    // What a search adds up: the time and the cost of the certainty.
    let cost = |time_s: f64, certainty: Option<f64>| {
        time_s - time_per_halving_s * certainty.expect("a certainty").log2()
    };
    for candidates in ["best_route", "selection"] {
        let request: BottleneckRequest = serde_json::from_value(json!({
            "analysis_id": "sweep",
            "origins": points("o", &origins),
            "destinations": points("d", &destinations),
            "snap": {"max_distance_m": 150.0},
            "candidates": candidates,
            "closures": {"structure_ids": [closed_structure], "way_ids": [closed_way]},
            "certainty": certainty,
        }))
        .expect("sweep request parses");
        let result = execute_bottlenecks(&context, &request).expect("sweep");
        assert_eq!(result.pairs.len(), 25);
        let (mut detours, mut longer) = (0, 0);
        for row in &result.rows {
            let pair = result
                .pairs
                .iter()
                .find(|pair| pair.pair_id == row.pair_id)
                .expect("the pair of the row");
            let origin = request
                .origins
                .iter()
                .find(|point| point.id == pair.origin_id)
                .expect("origin");
            let destination = request
                .destinations
                .iter()
                .find(|point| point.id == pair.destination_id)
                .expect("destination");
            let label = format!("{candidates} {} {}", row.pair_id, row.structure_id);
            assert_ne!(row.structure_id, closed_structure, "{label}");
            let rerun = execute_resilience_route(
                &context,
                &route_request(json!({
                    "origin": origin,
                    "destination": destination,
                    "closures": {
                        "structure_ids": [closed_structure, row.structure_id],
                        "way_ids": [closed_way],
                    },
                    "certainty": certainty,
                })),
            )
            .expect("rerun");
            if row.outcome == BottleneckOutcome::NoRoute {
                assert_eq!(rerun.status, ResilienceStatus::NoRoute, "{label}");
                continue;
            }
            // Two routes of the same cost may differ in time, so the cost
            // is what must agree.
            let route = best(&rerun);
            let (row_cost, rerun_cost) = (
                cost(row.travel_time_s.expect("a time"), row.certainty),
                cost(route.travel_time_s, route.certainty),
            );
            assert!(
                (row_cost - rerun_cost).abs() < 1e-6,
                "{label}: cost {row_cost} is not the {rerun_cost} of a rerun"
            );
            if row.outcome == BottleneckOutcome::Detour {
                detours += 1;
                let base = &pair.routes[0];
                let base_cost = cost(base.travel_time_s, base.certainty);
                assert!(row_cost >= base_cost - 1e-6, "{label}");
                if row_cost > base_cost + 1e-6 {
                    longer += 1;
                }
            }
        }
        assert!(detours > 20, "{candidates}: {detours} detours were tested");
        assert!(longer > 10, "{candidates}: {longer} detours cost more");
    }
}
