//! Cost models together with `departure_time`, scenarios, traffic and
//! `approximation`.

use std::sync::Arc;

use netweevil_core::{
    TRAFFIC_BUNDLE_SCHEMA_VERSION, TRAFFIC_SPEED_UNITS_PER_KPH, TrafficSpeedBundle,
};
use serde_json::json;

use crate::{
    CostModel, MONEY_COMPONENT, PreparedRoutingEngine, RouteRequest, RouteResult, TrafficMode,
    TrafficService,
};

use super::approximation::{
    N, cost, grid, pairs, profile_metrics, roadworks, timed_request, with_epsilon,
};
use super::fixtures::*;

fn model(value: serde_json::Value) -> CostModel {
    serde_json::from_value(value).expect("cost model parses")
}

/// A zone over the middle of the grid, in degrees.
fn middle() -> serde_json::Value {
    json!([[
        [6.0050, 53.0030],
        [6.0110, 53.0030],
        [6.0110, 53.0070],
        [6.0050, 53.0070]
    ]])
}

fn models() -> Vec<(&'static str, CostModel)> {
    vec![
        (
            "fastest",
            model(json!({"start_fee": 2.0, "per_km": 1.5, "per_minute": 0.4})),
        ),
        (
            "cheapest",
            model(json!({
                "optimize": "cheapest", "per_km": 1.5, "per_minute": 0.2,
                "zones": [{"id": "middle", "polygon": middle(), "per_km": 4.0,
                           "entry_charge": 0.8}],
            })),
        ),
        (
            "generalized",
            model(json!({
                "optimize": "generalized", "start_fee": 1.0, "per_km": 0.9,
                "value_of_time_per_hour": 20.0,
                "zones": [{"id": "middle", "polygon": middle(), "cost_factor": 0.4,
                           "fare_factor": 2.0}],
            })),
        ),
    ]
}

fn priced(request: &RouteRequest, model: &CostModel) -> RouteRequest {
    let mut request = request.clone();
    request.temporal.cost_model = Some(model.clone());
    request
}

fn money(route: &RouteResult) -> f64 {
    route.summary.components[MONEY_COMPONENT]
}

fn engine() -> (PreparedRoutingEngine, Vec<(f64, f64)>) {
    let (topology, nodes) = grid();
    let metrics = profile_metrics(&topology);
    (cch_engine(topology, &metrics), nodes)
}

fn assert_close(label: &str, actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= 1e-4 * expected.abs().max(1.0),
        "{label}: {actual} != {expected}"
    );
}

/// Without time-dependent data a timed request finds what the static one
/// finds: the same objective and the same money.
#[test]
fn timed_requests_price_like_static_ones_on_a_static_network() {
    let (engine, nodes) = engine();
    for (label, model) in models() {
        for (origin, destination) in pairs().into_iter().take(16) {
            let timed = priced(&timed_request(&nodes, origin, destination), &model);
            let mut fixed = timed.clone();
            fixed.temporal.departure_time = None;
            let timed = engine.execute_route(&timed).expect("timed route");
            let fixed = engine.execute_route(&fixed).expect("static route");
            let pair = format!("{label} {origin}->{destination}");
            assert_close(&pair, cost(&timed), cost(&fixed));
            assert_close(&pair, money(&timed), money(&fixed));
            assert_close(
                &pair,
                timed.summary.total_travel_time_s,
                fixed.summary.total_travel_time_s,
            );
            assert!(timed.summary.departure_time.is_some());
            assert!(!timed.summary.components.contains_key("money_edges"));
        }
    }
}

/// The money of a `fastest` model follows the route the timed search finds:
/// distance money on its length, time money on its travel time.
#[test]
fn scenario_routes_report_the_money_of_the_route_they_take() {
    let (engine, nodes) = engine();
    let rates = model(json!({"start_fee": 2.0, "per_km": 1.5, "per_minute": 0.4}));
    let mut changed = 0;
    for (origin, destination) in pairs() {
        let mut request = timed_request(&nodes, origin, destination);
        let open = engine.execute_route(&request).expect("route");
        request.temporal.scenario = Some(roadworks());
        let plain = engine.execute_route(&request).expect("scenario route");
        let result = engine
            .execute_route(&priced(&request, &rates))
            .expect("priced scenario route");
        let pair = format!("{origin}->{destination}");
        // The model reports money and leaves the route alone.
        assert_close(&pair, cost(&result), cost(&plain));
        assert_close(
            &pair,
            result.summary.total_travel_time_s,
            plain.summary.total_travel_time_s,
        );
        assert_eq!(
            result.summary.total_distance_m,
            plain.summary.total_distance_m
        );
        assert_eq!(result.summary.scenario_id.as_deref(), Some("roadworks"));
        let expected = 2.0
            + 1.5 * result.summary.total_distance_m as f64 / 1000.0
            + 0.4 * result.summary.total_travel_time_s / 60.0;
        assert!(
            (money(&result) - expected).abs() < 5e-3,
            "{pair}: money {} != {expected}",
            money(&result)
        );
        if (cost(&plain) - cost(&open)).abs() > 1e-6 {
            changed += 1;
        }
    }
    assert!(changed > 5, "the scenario should change routes");
}

/// A scenario closure holds under every objective.
#[test]
fn scenario_closures_hold_under_every_objective() {
    let (topology, nodes) = grid();
    let metrics = profile_metrics(&topology);
    let closed_ways = roadworks()
        .features
        .iter()
        .filter(|feature| feature.force_closed)
        .map(|feature| feature.source_feature_id)
        .collect::<Vec<_>>();
    let engine = cch_engine(topology.clone(), &metrics);
    for (label, model) in models() {
        let mut detours = 0;
        for (origin, destination) in pairs() {
            let mut request = priced(&timed_request(&nodes, origin, destination), &model);
            request.returns = full_geometry();
            let open = engine.execute_route(&request).expect("route");
            request.temporal.scenario = Some(roadworks());
            let result = engine.execute_route(&request).expect("scenario route");
            for &edge in &result.edge_path {
                let way = topology.edge_source_way_id(edge as usize);
                assert!(
                    !closed_ways.contains(&way),
                    "{label} {origin}->{destination} uses closed way {way}"
                );
            }
            assert!(money(&result).is_finite() && money(&result) > 0.0);
            // A closure never makes the best route better.
            assert!(cost(&result) >= cost(&open) - 1e-6);
            if result.edge_path != open.edge_path {
                detours += 1;
            }
        }
        assert!(detours > 0, "{label}: the closures should force detours");
    }
}

/// `approximation` keeps its bound on the objective of the model.
#[test]
fn approximate_routes_keep_the_bound_under_a_cost_model() {
    let (engine, nodes) = engine();
    for (label, model) in models() {
        for scenario in [None, Some(roadworks())] {
            for (origin, destination) in pairs() {
                let mut request = priced(&timed_request(&nodes, origin, destination), &model);
                request.temporal.scenario = scenario.clone();
                let exact = engine.execute_route(&request).expect("exact route");
                assert!(exact.approximation.is_none());
                for epsilon in [0.0, 0.05, 0.5] {
                    let approximate = engine
                        .execute_route(&with_epsilon(&request, epsilon))
                        .expect("approximate route");
                    let pair = format!(
                        "{label} scenario {} {origin}->{destination} epsilon {epsilon}",
                        scenario.is_some()
                    );
                    let report = approximate
                        .approximation
                        .as_ref()
                        .unwrap_or_else(|| panic!("{pair}: no approximation report"));
                    // On roads whose conditions change while the route is under
                    // way the bound is not claimed, and the report says why.
                    if !report.applied {
                        assert!(scenario.is_some(), "{pair}: {:?}", report.reason);
                        assert!(report.reason.is_some(), "{pair}: no reason");
                        assert!(money(&approximate).is_finite());
                        continue;
                    }
                    let (exact_cost, approximate_cost) = (cost(&exact), cost(&approximate));
                    assert!(
                        approximate_cost >= exact_cost - 1e-6 * exact_cost.max(1.0),
                        "{pair}: {approximate_cost} beats the exact {exact_cost}"
                    );
                    assert!(
                        approximate_cost
                            <= (1.0 + epsilon) * exact_cost + 1e-6 * exact_cost.max(1.0),
                        "{pair}: {approximate_cost} breaks the bound on {exact_cost}"
                    );
                    assert!(money(&approximate).is_finite());
                    if epsilon == 0.0 {
                        assert_close(&pair, money(&approximate), money(&exact));
                    }
                }
            }
        }
    }
}

fn traffic_service() -> (TrafficService, Vec<(f64, f64)>) {
    let (topology, nodes) = grid();
    let metrics = profile_metrics(&topology);
    let day = |hours: &[(usize, f64)]| {
        let mut day = [36.0; 24];
        for &(hour, kph) in hours {
            day[hour] = kph;
        }
        day
    };
    let days = [
        day(&[(8, 6.0), (9, 14.0)]),
        day(&[(8, 60.0), (9, 50.0)]),
        day(&[(8, 20.0), (9, 30.0)]),
    ];
    let mut assignments = Vec::new();
    for node in 0..(N * N) as i64 {
        assignments.push((100 + node, 1, (node % 3) as u32));
        assignments.push((100 + node, -1, ((node + 1) % 3) as u32));
        if node % 2 == 0 {
            assignments.push((300 + node, 1, ((node / 2) % 3) as u32));
        }
    }
    assignments.sort_unstable();
    let bundle = TrafficSpeedBundle {
        schema_version: TRAFFIC_BUNDLE_SCHEMA_VERSION,
        traffic_id: "cost_traffic".into(),
        timezone: "UTC".into(),
        bucket_minutes: 60,
        pattern_speeds: days
            .iter()
            .flat_map(|day| {
                (0..7).flat_map(move |_| {
                    day.iter()
                        .map(|kph| (kph * TRAFFIC_SPEED_UNITS_PER_KPH).round() as u16)
                })
            })
            .collect(),
        feature_ids: assignments.iter().map(|a| a.0).collect(),
        directions: assignments.iter().map(|a| a.1).collect(),
        feature_patterns: assignments.iter().map(|a| a.2).collect(),
    };
    let base = Arc::new(cch_engine(topology.clone(), &metrics));
    let service = TrafficService::new(
        Arc::new(topology),
        Some(&bundle),
        [("car".to_string(), base)],
        4,
    )
    .unwrap();
    (service, nodes)
}

/// Traffic requests with a `fastest` model take the traffic route and
/// price it at the traffic travel time, on the departure-bucket hierarchy
/// and in the time-dependent search.
#[test]
fn traffic_routes_report_money_at_traffic_travel_times() {
    let (service, nodes) = traffic_service();
    let router = service.router("car").unwrap();
    let rates = model(json!({"start_fee": 2.0, "per_km": 1.5, "per_minute": 0.4}));
    for mode in [
        TrafficMode::Auto,
        TrafficMode::Historical,
        TrafficMode::TimeDependent,
    ] {
        let mut slower = 0;
        for (origin, destination) in pairs() {
            let mut request = timed_request(&nodes, origin, destination);
            request.temporal.traffic = mode;
            let (plain, _) = router
                .execute_route(&request, None)
                .expect("route")
                .expect("traffic applies");
            let (result, selection) = router
                .execute_route(&priced(&request, &rates), None)
                .expect("priced route")
                .expect("traffic applies to a priced request");
            let pair = format!("{mode:?} {origin}->{destination}");
            assert_close(
                &pair,
                result.summary.total_travel_time_s,
                plain.summary.total_travel_time_s,
            );
            assert_eq!(
                result.summary.total_distance_m,
                plain.summary.total_distance_m
            );
            let expected = 2.0
                + 1.5 * result.summary.total_distance_m as f64 / 1000.0
                + 0.4 * result.summary.total_travel_time_s / 60.0;
            assert!(
                (money(&result) - expected).abs() < 5e-3,
                "{pair}: money {} != {expected} ({})",
                money(&result),
                selection.engine
            );
            let free_flow = result.summary.total_distance_m as f64 / 10.0;
            if result.summary.total_travel_time_s > free_flow * 1.2 {
                slower += 1;
            }
        }
        assert!(slower > 0, "{mode:?}: traffic should slow some routes");
    }
}

/// Under traffic a `cheapest` model with a time rate pays for congestion,
/// so its money is never above that of the fastest route.
#[test]
fn traffic_routes_minimize_the_objective_of_the_model() {
    let (service, nodes) = traffic_service();
    let router = service.router("car").unwrap();
    let cheapest = model(json!({"optimize": "cheapest", "per_km": 1.5, "per_minute": 0.4}));
    let fastest = model(json!({"per_km": 1.5, "per_minute": 0.4}));
    for mode in [TrafficMode::Auto, TrafficMode::TimeDependent] {
        let mut cheaper = 0;
        for (origin, destination) in pairs() {
            let mut request = timed_request(&nodes, origin, destination);
            request.temporal.traffic = mode;
            let route = |model: &CostModel| {
                router
                    .execute_route(&priced(&request, model), None)
                    .expect("route")
                    .expect("traffic applies")
                    .0
            };
            let (cheap, fast) = (route(&cheapest), route(&fastest));
            let pair = format!("{mode:?} {origin}->{destination}");
            assert!(
                money(&cheap) <= money(&fast) + 2e-3,
                "{pair}: cheapest pays {} and fastest {}",
                money(&cheap),
                money(&fast)
            );
            assert!(
                fast.summary.total_travel_time_s <= cheap.summary.total_travel_time_s + 1e-6,
                "{pair}: fastest takes longer than cheapest"
            );
            if money(&cheap) < money(&fast) - 1e-3 {
                cheaper += 1;
            }
        }
        assert!(cheaper > 0, "{mode:?}: some cheapest routes should differ");
    }
}

/// `approximation` with time-dependent traffic and a cost model.
#[test]
fn approximate_traffic_routes_keep_the_bound_under_a_cost_model() {
    let (service, nodes) = traffic_service();
    let router = service.router("car").unwrap();
    for (label, model) in models() {
        for (origin, destination) in pairs() {
            let mut request = priced(&timed_request(&nodes, origin, destination), &model);
            request.temporal.traffic = TrafficMode::TimeDependent;
            let route = |request: &RouteRequest| {
                router
                    .execute_route(request, None)
                    .expect("route")
                    .expect("traffic applies")
                    .0
            };
            let exact = route(&request);
            for epsilon in [0.0, 0.2] {
                let approximate = route(&with_epsilon(&request, epsilon));
                let pair = format!("{label} {origin}->{destination} epsilon {epsilon}");
                let report = approximate
                    .approximation
                    .as_ref()
                    .unwrap_or_else(|| panic!("{pair}: no approximation report"));
                assert!(report.applied, "{pair}: {:?}", report.reason);
                let (exact_cost, approximate_cost) = (cost(&exact), cost(&approximate));
                assert!(
                    approximate_cost >= exact_cost - 1e-6 * exact_cost.max(1.0),
                    "{pair}: {approximate_cost} beats the exact {exact_cost}"
                );
                assert!(
                    approximate_cost <= (1.0 + epsilon) * exact_cost + 1e-6 * exact_cost.max(1.0),
                    "{pair}: {approximate_cost} breaks the bound on {exact_cost}"
                );
            }
        }
    }
}
