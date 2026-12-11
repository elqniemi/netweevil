use netweevil_core::{CompiledEdgeMetric, CompiledProfileBundle, TopologyBundle};
use netweevil_profile::{ReturnConfig, ReturnGeometry};

use super::fixtures::{
    cch_engine, disconnected_metrics, disconnected_topology, edge, exact_engine, full_geometry,
    metrics, multi_edge_restricted_topology, point, restricted_metrics, route_request, snap_within,
    topology, turn_penalty_metrics, turn_penalty_topology,
};
use crate::{
    BarebonesBatchRequest, BarebonesGeometry, BarebonesRoute, BarebonesRouteRequest,
    BarebonesStatus, EngineMode, PreparedRoutingEngine, RouteRequest, encode_polyline,
};

const STEP: f64 = 0.001;

/// A two-way 5 x 4 grid with direction-dependent travel times, generalized
/// costs that differ from the times, uneven edge lengths and turn costs
/// charged to the generalized cost.
fn grid() -> (TopologyBundle, CompiledProfileBundle) {
    let (width, height) = (5, 4);
    let nodes = (0..height)
        .flat_map(|y| (0..width).map(move |x| (6.0 + x as f64 * STEP, 53.0 + y as f64 * STEP)))
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    let mut edge_metrics = Vec::new();
    let mut connect = |from: usize, to: usize, way: i64, time: f64, cost: f64| {
        let length = 70 + (edges.len() as u32 * 37) % 90;
        edges.push(edge(
            edges.len() as u32,
            from as u32,
            to as u32,
            way,
            length,
        ));
        edge_metrics.push(CompiledEdgeMetric::new(Some(time), Some(cost)));
    };
    for y in 0..height {
        for x in 0..width {
            let here = y * width + x;
            let jitter = ((here * 7) % 5) as f64 * 0.37;
            if x + 1 < width {
                connect(here, here + 1, here as i64, 9.1 + jitter, 10.3 + y as f64);
                connect(here + 1, here, here as i64, 13.7, 14.1 + jitter);
            }
            if y + 1 < height {
                let way = (1_000 + here) as i64;
                connect(here, here + width, way, 11.9 + jitter, 12.2);
                connect(here + width, here, way, 8.3, 9.6 + jitter);
            }
        }
    }
    let topology = topology("barebones-grid", &nodes, &edges);
    let mut metrics = metrics(&vec![0.0; edges.len()]);
    metrics.edge_metrics = edge_metrics.into();
    metrics.turn_costs.cost_time_weight = 1.0;
    metrics.turn_costs.left_penalty_s = 7.3;
    metrics.turn_costs.right_penalty_s = 2.9;
    (topology, metrics)
}

/// Points on edges and nodes across the grid, including off-node points
/// that snap inside an edge.
fn grid_points() -> Vec<[f64; 2]> {
    let mut points = Vec::new();
    for index in 0..12 {
        let x = (index * 3 % 9) as f64 * 0.5 * STEP;
        let y = (index * 5 % 7) as f64 * 0.5 * STEP;
        points.push([6.0 + x + 0.000_013 * index as f64, 53.0 + y]);
    }
    points
}

fn full_request(origin: [f64; 2], destination: [f64; 2], returns: ReturnConfig) -> RouteRequest {
    let mut request = route_request(
        "full",
        point("o", origin[0], origin[1]),
        point("d", destination[0], destination[1]),
    );
    request.returns = returns;
    request
}

fn barebones(
    origin: [f64; 2],
    destination: [f64; 2],
    geometry: BarebonesGeometry,
) -> BarebonesRouteRequest {
    BarebonesRouteRequest {
        origin,
        destination,
        snap_max_distance_m: 500.0,
        geometry,
    }
}

/// Barebones values equal the full route summary bit for bit, the polyline
/// encodes the full geometry, and a full-route failure is a status.
fn assert_matches_full_route(
    engine: &PreparedRoutingEngine,
    mode: EngineMode,
    origin: [f64; 2],
    destination: [f64; 2],
) -> BarebonesRoute {
    let full =
        engine.execute_route_with_mode(&full_request(origin, destination, full_geometry()), mode);
    let lean = engine
        .execute_barebones_route(
            &barebones(origin, destination, BarebonesGeometry::Polyline6),
            mode,
        )
        .expect("barebones route runs");
    let Ok(full) = full else {
        assert_ne!(
            lean.status,
            BarebonesStatus::Ok,
            "{origin:?} -> {destination:?}"
        );
        assert_eq!(lean.travel_time_s, None);
        return lean;
    };
    let summary = &full.summary;
    assert_eq!(lean.status, BarebonesStatus::Ok);
    assert_eq!(
        lean.travel_time_s.map(f64::to_bits),
        Some(summary.total_travel_time_s.to_bits()),
        "{origin:?} -> {destination:?}"
    );
    assert_eq!(lean.distance_m, Some(summary.total_distance_m));
    assert_eq!(
        lean.generalized_cost.map(f64::to_bits),
        Some(summary.total_generalized_cost.to_bits()),
        "{origin:?} -> {destination:?}"
    );
    let geometry = full.geometry.as_ref().expect("full geometry");
    assert_eq!(
        lean.geometry.as_deref(),
        Some(encode_polyline(geometry.iter().map(|p| [p[0], p[1]]), 6).as_str())
    );

    // A summary-only full route selects the same path.
    let summary_only = engine
        .execute_route_with_mode(
            &full_request(origin, destination, ReturnConfig::default()),
            mode,
        )
        .expect("summary-only route");
    assert_eq!(
        summary_only.summary.total_travel_time_s.to_bits(),
        summary.total_travel_time_s.to_bits()
    );
    lean
}

#[test]
fn barebones_values_equal_full_route_on_exact_and_accelerated_grids() {
    let (topology, metrics) = grid();
    let points = grid_points();
    let engines = [
        exact_engine(topology.clone(), metrics.clone()),
        cch_engine(topology, &metrics),
    ];
    for engine in &engines {
        let mut routed = 0;
        for &origin in &points {
            for &destination in &points {
                let lean = assert_matches_full_route(engine, EngineMode::Auto, origin, destination);
                routed += usize::from(lean.status == BarebonesStatus::Ok);
            }
        }
        assert!(routed > points.len() * points.len() / 2);
    }
}

#[test]
fn barebones_values_include_turn_penalties() {
    let topology = turn_penalty_topology();
    let mut metrics = turn_penalty_metrics();
    metrics.turn_costs.left_penalty_s = 10.0;
    metrics.turn_costs.right_penalty_s = 5.0;
    let engine = cch_engine(topology, &metrics);
    let lean = assert_matches_full_route(&engine, EngineMode::Auto, [6.0, 53.0], [6.002, 53.001]);
    assert_eq!(lean.status, BarebonesStatus::Ok);
    // Edge costs alone sum to 15 (zigzag) or 20 (detour).
    let cost = lean.generalized_cost.expect("cost");
    assert!(
        cost != 15.0 && cost != 20.0,
        "turn costs are included: {cost}"
    );
}

#[test]
fn barebones_routes_follow_the_engine_mode_under_multi_edge_restrictions() {
    let engine = cch_engine(multi_edge_restricted_topology(), &restricted_metrics());
    let (origin, destination) = ([6.0, 53.0], [6.003, 53.0]);
    let strict = assert_matches_full_route(&engine, EngineMode::Auto, origin, destination);
    let ignoring = assert_matches_full_route(
        &engine,
        EngineMode::IgnoreMultiEdgeRestrictions,
        origin,
        destination,
    );
    assert_eq!(strict.status, BarebonesStatus::Ok);
    assert_eq!(ignoring.status, BarebonesStatus::Ok);
}

#[test]
fn unreachable_and_unsnapped_pairs_are_statuses() {
    let engine = cch_engine(disconnected_topology(), &disconnected_metrics());
    let disconnected = engine
        .execute_barebones_route(
            &barebones([6.0, 53.0], [6.011, 53.0], BarebonesGeometry::Polyline5),
            EngineMode::Auto,
        )
        .expect("runs");
    assert_eq!(
        disconnected,
        BarebonesRoute {
            status: BarebonesStatus::NoRoute,
            travel_time_s: None,
            distance_m: None,
            generalized_cost: None,
            geometry: None,
        }
    );
    let far = engine
        .execute_barebones_route(
            &barebones([6.0, 53.0], [7.0, 53.0], BarebonesGeometry::None),
            EngineMode::Auto,
        )
        .expect("runs");
    assert_eq!(far.status, BarebonesStatus::NoSnap);
    assert_eq!(
        serde_json::to_value(&far).unwrap(),
        serde_json::json!({"status": "no_snap"})
    );
}

#[test]
fn invalid_input_is_an_error() {
    let engine = cch_engine(disconnected_topology(), &disconnected_metrics());
    for request in [
        barebones([f64::NAN, 53.0], [6.0, 53.0], BarebonesGeometry::None),
        barebones([6.0, 95.0], [6.0, 53.0], BarebonesGeometry::None),
        BarebonesRouteRequest {
            snap_max_distance_m: -1.0,
            ..barebones([6.0, 53.0], [6.001, 53.0], BarebonesGeometry::None)
        },
    ] {
        assert!(
            engine
                .execute_barebones_route(&request, EngineMode::Auto)
                .is_err()
        );
    }
    let batch = BarebonesBatchRequest {
        pairs: vec![[6.0, 53.0, 6.001, 53.0], [6.0, 53.0, 181.0, 53.0]],
        snap_max_distance_m: 500.0,
        geometry: BarebonesGeometry::None,
    };
    let error = engine
        .execute_barebones_batch(&batch, EngineMode::Auto)
        .expect_err("out-of-range destination");
    assert!(
        error.to_string().contains("pairs[1] destination"),
        "{error}"
    );
}

#[test]
fn batch_entries_equal_single_routes_in_pair_order() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let points = grid_points();
    let mut pairs = Vec::new();
    for (index, &origin) in points.iter().enumerate() {
        let destination = points[(index * 5 + 3) % points.len()];
        pairs.push([origin[0], origin[1], destination[0], destination[1]]);
    }
    // Repeated coordinates, an unsnapped point and an identical pair.
    pairs.push(pairs[0]);
    pairs.push([6.0, 53.0, 8.0, 53.0]);
    for geometry in [BarebonesGeometry::None, BarebonesGeometry::Polyline5] {
        let batch = engine
            .execute_barebones_batch(
                &BarebonesBatchRequest {
                    pairs: pairs.clone(),
                    snap_max_distance_m: 500.0,
                    geometry,
                },
                EngineMode::Auto,
            )
            .expect("batch runs");
        assert_eq!(batch.status.len(), pairs.len());
        assert_eq!(
            batch.geometry.is_some(),
            geometry != BarebonesGeometry::None
        );
        for (index, pair) in pairs.iter().enumerate() {
            let single = engine
                .execute_barebones_route(
                    &barebones([pair[0], pair[1]], [pair[2], pair[3]], geometry),
                    EngineMode::Auto,
                )
                .expect("single route");
            assert_eq!(batch.status[index], single.status);
            assert_eq!(
                batch.travel_time_s[index].map(f64::to_bits),
                single.travel_time_s.map(f64::to_bits)
            );
            assert_eq!(batch.distance_m[index], single.distance_m);
            assert_eq!(
                batch.generalized_cost[index].map(f64::to_bits),
                single.generalized_cost.map(f64::to_bits)
            );
            if let Some(geometry) = &batch.geometry {
                assert_eq!(geometry[index], single.geometry);
            }
        }
        assert_eq!(batch.status.last(), Some(&BarebonesStatus::NoSnap));
    }
}

#[test]
fn polyline_encoding_matches_the_reference_example() {
    let points = [[-120.2, 38.5], [-120.95, 40.7], [-126.453, 43.252]];
    assert_eq!(encode_polyline(points, 5), "_p~iF~ps|U_ulLnnqC_mqNvxq`@");
    assert_eq!(encode_polyline([], 6), "");
}

#[test]
fn route_requests_convert_only_when_static() {
    let mut request = full_request([6.0, 53.0], [6.001, 53.0], full_geometry());
    request.snap = snap_within(250.0);
    request.temporal.traffic = crate::TrafficMode::Off;
    assert_eq!(
        BarebonesRouteRequest::from_route_request(&request).expect("static request converts"),
        BarebonesRouteRequest {
            origin: [6.0, 53.0],
            destination: [6.001, 53.0],
            snap_max_distance_m: 250.0,
            geometry: BarebonesGeometry::Polyline6,
        }
    );

    let mut timed = request.clone();
    timed.temporal.departure_time = Some("2026-10-05T08:00:00+02:00".into());
    let mut alternatives = request.clone();
    alternatives.alternatives.max_routes = 3;
    let mut segments = request.clone();
    segments.returns = ReturnConfig {
        geometry: ReturnGeometry::None,
        segment_rows: true,
        ..Default::default()
    };
    let mut fallback = request.clone();
    fallback.fallback.allow_illegal_turn = true;
    for (unsupported, expected) in [
        (timed, "departure_time"),
        (alternatives, "alternatives"),
        (segments, "returns other than geometry"),
        (fallback, "fallback"),
    ] {
        let error = BarebonesRouteRequest::from_route_request(&unsupported)
            .expect_err("unsupported option is rejected");
        assert!(error.to_string().contains(expected), "{error}");
    }
}

#[test]
fn requests_reject_unknown_fields() {
    let parsed: BarebonesRouteRequest =
        serde_json::from_str(r#"{"origin": [6.0, 53.0], "destination": [6.1, 53.1]}"#)
            .expect("minimal request parses");
    assert_eq!(parsed.snap_max_distance_m, 500.0);
    assert_eq!(parsed.geometry, BarebonesGeometry::None);
    assert!(
        serde_json::from_str::<BarebonesRouteRequest>(
            r#"{"origin": [6.0, 53.0], "destination": [6.1, 53.1], "departure_time": "x"}"#
        )
        .is_err()
    );
    assert!(
        serde_json::from_str::<BarebonesBatchRequest>(r#"{"pairs": [[6.0, 53.0, 6.1]]}"#).is_err()
    );
}
