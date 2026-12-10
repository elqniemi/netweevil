//! Cost models on trips, waypoint routes, matched traces, service areas and
//! accessibility, and together with timed, scenario and approximate
//! requests.

use serde_json::json;

use crate::{
    AccessibilityCategoryRequest, AccessibilityImpedance, AccessibilityRequest, CostModel,
    LabeledPoint, MONEY_COMPONENT, PointSetDocument, PreparedRoutingEngine, ServiceAreaRequest,
    ServiceAreaResult, ServiceAreaThreshold, ServiceAreaThresholdMetric, TripMode, TripRequest,
    TripStop, Waypoint, WaypointKind, WaypointRequest,
};

use super::cost_model::{grid, grid_point, model, money, rectangle};
use super::fixtures::*;

fn assert_close(label: &str, actual: f64, expected: f64) {
    assert!(
        (actual - expected).abs() <= 1e-4 * expected.abs().max(1.0),
        "{label}: {actual} != {expected}"
    );
}

fn engines() -> Vec<(&'static str, PreparedRoutingEngine)> {
    let (topology, metrics) = grid();
    vec![
        ("cch", cch_engine(topology.clone(), &metrics)),
        ("exact", exact_engine(topology, metrics)),
    ]
}

fn zone_model(optimize: &str, breakdown: bool) -> CostModel {
    model(json!({
        "optimize": optimize,
        "start_fee": 2.5,
        "per_km": 1.4,
        "per_minute": 0.3,
        "toll_per_km": 0.8,
        "value_of_time_per_hour": 18.0,
        "breakdown": breakdown,
        "zones": [{
            "id": "center",
            "polygon": rectangle(1.5, 1.5, 3.5, 3.5),
            "entry_charge": 0.4,
            "per_km": 0.5,
            "fare_factor": 1.5,
        }],
    }))
}

/// Money of the route between two points under `model`, start fee excluded.
fn leg_money(
    engine: &PreparedRoutingEngine,
    model: &CostModel,
    from: &LabeledPoint,
    to: &LabeledPoint,
) -> f64 {
    let mut request = route_request("leg", from.clone(), to.clone());
    request.snap = snap_within(150.0);
    request.temporal.cost_model = Some(CostModel {
        start_fee: 0.0,
        ..model.clone()
    });
    money(&engine.execute_route(&request).expect("leg routes"))
}

fn trip(stops: &[(f64, f64)], cost_model: Option<CostModel>) -> TripRequest {
    TripRequest {
        trip_id: "trip".into(),
        stops: stops
            .iter()
            .enumerate()
            .map(|(index, &(x, y))| TripStop {
                point: grid_point(&format!("s{index}"), x, y),
                service_s: 0.0,
                time_window: None,
            })
            .collect(),
        mode: TripMode::Roundtrip,
        departure_s: 0.0,
        allow_late: false,
        snap: snap_within(150.0),
        returns: Default::default(),
        optimizer: Default::default(),
        vehicle: None,
        cost_model,
    }
}

const STOPS: [(f64, f64); 5] = [(0.0, 0.0), (5.0, 5.0), (0.0, 5.0), (3.0, 2.0), (5.0, 0.0)];

#[test]
fn trips_report_money_per_leg_and_once_the_start_fee() {
    for (label, engine) in engines() {
        for optimize in ["fastest", "cheapest", "generalized"] {
            for breakdown in [false, true] {
                let model = zone_model(optimize, breakdown);
                let request = trip(&STOPS, Some(model.clone()));
                let result = engine.execute_trip(&request).expect("trip");
                let start = &request.stops[result.stop_order[0]].point;
                let fee = engine
                    .cost_model_engine(&model)
                    .unwrap()
                    .cost_model()
                    .unwrap()
                    .start_fee_at(start.lon, start.lat);
                assert_close(label, result.money_start_fee.unwrap(), fee);
                let mut total = fee;
                for (leg, pair) in result.legs.iter().zip(result.stop_order.windows(2)) {
                    let expected = leg_money(
                        &engine,
                        &model,
                        &request.stops[pair[0]].point,
                        &request.stops[pair[1]].point,
                    );
                    assert_close(&format!("{label} {optimize} leg"), money(leg), expected);
                    assert!(!leg.summary.components.contains_key("money_start_fee"));
                    assert!(!leg.summary.components.contains_key("money_edges"));
                    assert_eq!(
                        leg.summary.components.contains_key("money_distance"),
                        breakdown
                    );
                    total += money(leg);
                }
                assert_close(label, result.total_money.unwrap(), total);
            }
        }
    }
}

#[test]
fn trip_orders_minimize_the_objective_of_the_model() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    // A cheap corridor along the south and east sides makes the cheapest
    // order differ from what any other order pays.
    let model = model(json!({
        "optimize": "cheapest",
        "per_km": 2.0,
        "zones": [{"id": "discount", "polygon": rectangle(-0.5, -0.5, 5.5, 0.5),
                   "fare_factor": 0.1}],
    }));
    let request = trip(&STOPS, Some(model.clone()));
    let result = engine.execute_trip(&request).expect("trip");
    assert!(result.optimization.proven_optimal);
    let chosen = result.total_money.unwrap();
    // Every other order of the free stops pays at least as much.
    let free = [1_usize, 2, 3, 4];
    let mut orders = Vec::new();
    permutations(&free, &mut Vec::new(), &mut orders);
    let cheapest = orders
        .iter()
        .map(|order| {
            let visit = std::iter::once(0)
                .chain(order.iter().copied())
                .chain([0])
                .collect::<Vec<_>>();
            visit
                .windows(2)
                .map(|pair| {
                    leg_money(
                        &engine,
                        &model,
                        &request.stops[pair[0]].point,
                        &request.stops[pair[1]].point,
                    )
                })
                .sum::<f64>()
        })
        .fold(f64::INFINITY, f64::min);
    assert_close("cheapest order", chosen, cheapest);
}

fn permutations(rest: &[usize], prefix: &mut Vec<usize>, out: &mut Vec<Vec<usize>>) {
    if rest.is_empty() {
        out.push(prefix.clone());
        return;
    }
    for (index, &item) in rest.iter().enumerate() {
        let mut remaining = rest.to_vec();
        remaining.remove(index);
        prefix.push(item);
        permutations(&remaining, prefix, out);
        prefix.pop();
    }
}

#[test]
fn trips_without_a_model_are_unchanged() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let result = engine.execute_trip(&trip(&STOPS, None)).expect("trip");
    assert!(result.total_money.is_none() && result.money_start_fee.is_none());
    let value = serde_json::to_value(&result).unwrap();
    assert!(value.get("total_money").is_none());
    assert!(value.get("money_start_fee").is_none());
    let request = serde_json::to_value(trip(&STOPS, None)).unwrap();
    assert!(request.get("cost_model").is_none());
}

fn waypoints(
    points: &[(f64, f64, WaypointKind)],
    cost_model: Option<CostModel>,
) -> WaypointRequest {
    let mut request = WaypointRequest {
        route_id: "waypoints".into(),
        waypoints: points
            .iter()
            .enumerate()
            .map(|(index, &(x, y, kind))| Waypoint {
                point: grid_point(&format!("w{index}"), x, y),
                kind,
            })
            .collect(),
        snap: snap_within(150.0),
        returns: netweevil_profile::ReturnConfig {
            segment_rows: true,
            ..full_geometry()
        },
        optimize_order: false,
        temporal: Default::default(),
    };
    request.temporal.cost_model = cost_model;
    request
}

#[test]
fn waypoint_routes_report_money() {
    use WaypointKind::Break;
    for (label, engine) in engines() {
        for optimize in ["fastest", "cheapest", "generalized"] {
            let model = zone_model(optimize, false);
            let points = [(0.0, 0.0, Break), (4.0, 3.0, Break), (1.0, 5.0, Break)];
            let request = waypoints(&points, Some(model.clone()));
            let result = engine.execute_waypoints(&request).expect("waypoints");
            assert_eq!(result.legs.len(), 2);
            let mut total = result.money_start_fee.unwrap();
            assert_close(label, total, 2.5);
            for (leg, pair) in result.legs.iter().zip(request.waypoints.windows(2)) {
                let expected = leg_money(&engine, &model, &pair[0].point, &pair[1].point);
                assert_close(&format!("{label} {optimize} leg"), money(leg), expected);
                // Segment rows carry the money of each segment.
                let segments = leg.segments.as_ref().expect("segment rows");
                let by_segment = segments
                    .iter()
                    .map(|segment| segment.components[MONEY_COMPONENT])
                    .sum::<f64>();
                // The leg also pays the per-minute rate on turn delays.
                assert!(by_segment <= money(leg) + 1e-6);
                total += money(leg);
            }
            assert_close(label, result.total_money.unwrap(), total);
            // The objective decides the path: the result costs what the
            // route engine reports for the same legs.
            let plain = engine
                .execute_waypoints(&waypoints(&points, None))
                .expect("waypoints");
            assert!(plain.total_money.is_none());
            if optimize == "fastest" {
                assert_eq!(
                    plain.legs[0].edge_path, result.legs[0].edge_path,
                    "fastest keeps the path"
                );
            }
        }
    }
}

#[test]
fn waypoint_stop_ordering_uses_the_model() {
    use WaypointKind::Break;
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let model = zone_model("cheapest", false);
    let points = [
        (0.0, 0.0, Break),
        (5.0, 5.0, Break),
        (0.0, 4.0, Break),
        (4.0, 1.0, Break),
        (5.0, 0.0, Break),
    ];
    let mut request = waypoints(&points, Some(model.clone()));
    request.optimize_order = true;
    let ordered = engine.execute_waypoints(&request).expect("ordered");
    request.optimize_order = false;
    let input = engine.execute_waypoints(&request).expect("input order");
    assert!(ordered.total_money.unwrap() <= input.total_money.unwrap() + 1e-6);
    assert_eq!(ordered.waypoint_order.first(), Some(&0));
    assert_eq!(ordered.waypoint_order.last(), Some(&4));
}

#[test]
fn matched_traces_report_the_money_of_the_matched_path() {
    let (topology, metrics) = grid();
    let engine = exact_engine(topology, metrics);
    let observations = [(0.1, 0.0), (1.2, 0.0), (2.4, 0.0), (3.1, 0.0)]
        .iter()
        .enumerate()
        .map(|(index, &(x, y))| {
            let point = grid_point(&index.to_string(), x, y);
            json!({"point": {"id": point.id, "lon": point.lon, "lat": point.lat}})
        })
        .collect::<Vec<_>>();
    let request = |cost_model: serde_json::Value| -> crate::TraceMatchRequest {
        serde_json::from_value(json!({
            "trace_id": "trace",
            "snap": {"max_distance_m": 40},
            "max_transition_distance_m": 2000,
            "observations": observations,
            "cost_model": cost_model,
        }))
        .unwrap()
    };
    let plain = engine
        .execute_trace_match(&request(serde_json::Value::Null))
        .expect("match");
    assert_eq!(plain.matchings.len(), 1);
    assert!(plain.matchings[0].components.is_empty());
    assert!(
        serde_json::to_value(&plain.matchings[0])
            .unwrap()
            .get("components")
            .is_none()
    );
    // Distance money follows the matched distance.
    let priced = engine
        .execute_trace_match(&request(json!({"start_fee": 2.0, "per_km": 1.5})))
        .expect("match");
    assert_eq!(priced.matchings[0].edge_path, plain.matchings[0].edge_path);
    assert_eq!(priced.matchings[0].score, plain.matchings[0].score);
    let distance_km = priced.matchings[0].total_distance_m / 1000.0;
    assert!(distance_km > 0.2);
    let money = priced.matchings[0].components[MONEY_COMPONENT];
    assert!(
        (money - (2.0 + 1.5 * distance_km)).abs() < 0.01,
        "{money} for {distance_km} km"
    );
    // The objective does not change the match, and the parts sum.
    let parts = engine
        .execute_trace_match(&request(json!({
            "optimize": "cheapest", "start_fee": 2.0, "per_km": 1.5,
            "per_minute": 0.6, "breakdown": true,
        })))
        .expect("match");
    assert_eq!(parts.matchings[0].edge_path, plain.matchings[0].edge_path);
    let components = &parts.matchings[0].components;
    assert_close(
        "parts",
        components["money_start_fee"] + components["money_distance"] + components["money_time"],
        components[MONEY_COMPONENT],
    );
    assert!(components["money_time"] > 0.0);
}

fn area(
    origin: (f64, f64),
    metric: ServiceAreaThresholdMetric,
    limits: &[f64],
    cost_model: Option<CostModel>,
) -> ServiceAreaRequest {
    let mut request: ServiceAreaRequest = serde_json::from_value(json!({
        "analysis_id": "area",
        "returns": {"segments": true},
    }))
    .unwrap();
    request.origins = vec![grid_point("origin", origin.0, origin.1)];
    request.thresholds = limits
        .iter()
        .map(|&limit| ServiceAreaThreshold {
            id: None,
            limit,
            metric,
        })
        .collect();
    request.snap = snap_within(150.0);
    request.temporal.cost_model = cost_model;
    request
}

/// `(edge, start, end, start cost, end cost)` of every segment, costs
/// multiplied by `factor`.
fn segments(result: &ServiceAreaResult, factor: f64) -> Vec<(u32, f64, f64, f64, f64)> {
    let mut segments = result
        .segments
        .iter()
        .map(|segment| {
            (
                segment.edge_index,
                segment.start_fraction,
                segment.end_fraction,
                segment.start_cost * factor,
                segment.end_cost * factor,
            )
        })
        .collect::<Vec<_>>();
    segments.sort_by(|left, right| left.partial_cmp(right).unwrap());
    segments
}

fn assert_same_segments(
    label: &str,
    left: &ServiceAreaResult,
    left_factor: f64,
    right: &ServiceAreaResult,
) {
    let (left, right) = (segments(left, left_factor), segments(right, 1.0));
    assert!(!left.is_empty(), "{label}: no segments");
    assert_eq!(left.len(), right.len(), "{label}: segment count");
    for (a, b) in left.iter().zip(&right) {
        assert_eq!(a.0, b.0, "{label}: edge");
        for (x, y) in [(a.1, b.1), (a.2, b.2)] {
            assert!(
                (x - y).abs() < 1e-3,
                "{label}: fraction {x} != {y} on edge {}",
                a.0
            );
        }
        for (x, y) in [(a.3, b.3), (a.4, b.4)] {
            assert!(
                (x - y).abs() < 1e-2,
                "{label}: cost {x} != {y} on edge {}",
                a.0
            );
        }
    }
}

#[test]
fn money_bounds_equal_the_distance_and_time_bounds_they_imply() {
    use ServiceAreaThresholdMetric::{DistanceM, Money, TravelTimeS};
    for (label, engine) in engines() {
        for origin in [(0.0, 0.0), (2.4, 3.0)] {
            // 1.5 per km: 0.45 buys 300 m.
            let by_distance = engine
                .execute_service_area(&area(origin, DistanceM, &[300.0], None))
                .unwrap();
            let by_money = engine
                .execute_service_area(&area(
                    origin,
                    Money,
                    &[0.45],
                    Some(model(json!({"per_km": 1.5, "start_fee": 9.0}))),
                ))
                .unwrap();
            assert_same_segments(
                &format!("{label} distance"),
                &by_money,
                1000.0 / 1.5,
                &by_distance,
            );
            assert_eq!(by_money.segments[0].threshold_metric, Money);
            assert_eq!(by_money.segments[0].threshold_limit, 0.45);
            // 0.6 per minute: 0.4 buys 40 s, turn delays included.
            let by_time = engine
                .execute_service_area(&area(origin, TravelTimeS, &[40.0], None))
                .unwrap();
            let by_money = engine
                .execute_service_area(&area(
                    origin,
                    Money,
                    &[0.4],
                    Some(model(json!({"per_minute": 0.6, "optimize": "cheapest"}))),
                ))
                .unwrap();
            assert_same_segments(&format!("{label} time"), &by_money, 100.0, &by_time);
            // Segments report real travel times.
            for (money, time) in by_money.segments.iter().zip(&by_time.segments) {
                assert_eq!(money.edge_index, time.edge_index);
                assert_close(
                    "segment time",
                    money.segment_travel_time_s.unwrap(),
                    time.segment_travel_time_s.unwrap(),
                );
            }
        }
    }
}

#[test]
fn generalized_cost_bounds_equal_time_bounds_when_cost_is_time() {
    use ServiceAreaThresholdMetric::{GeneralizedCost, TravelTimeS};
    // The grid profile's generalized cost is its travel time, turns included.
    for (label, engine) in engines() {
        let by_time = engine
            .execute_service_area(&area((1.0, 2.0), TravelTimeS, &[30.0, 55.0], None))
            .unwrap();
        let by_cost = engine
            .execute_service_area(&area((1.0, 2.0), GeneralizedCost, &[30.0, 55.0], None))
            .unwrap();
        assert_same_segments(label, &by_cost, 1.0, &by_time);
        // With a model: time cost plus money at the value of time.
        let model = model(json!({
            "optimize": "generalized", "per_minute": 0.6, "value_of_time_per_hour": 36.0,
        }));
        // 0.6 per minute at 36 per hour doubles every second.
        let doubled = engine
            .execute_service_area(&area(
                (1.0, 2.0),
                GeneralizedCost,
                &[60.0, 110.0],
                Some(model),
            ))
            .unwrap();
        assert_same_segments(label, &doubled, 0.5, &by_time);
    }
}

fn accessibility(
    origin: (f64, f64),
    destinations: &[(f64, f64)],
    thresholds: &[f64],
    max: f64,
    impedance: AccessibilityImpedance,
    cost_model: Option<CostModel>,
) -> AccessibilityRequest {
    // A radius below the block length: reach takes the nearest candidate
    // of a destination, and a wider radius reaches into the next street.
    let mut origins = PointSetDocument {
        snap: snap_within(20.0),
        ..point_set(vec![grid_point("origin", origin.0, origin.1)])
    };
    origins.temporal.cost_model = cost_model;
    AccessibilityRequest {
        origins,
        categories: vec![AccessibilityCategoryRequest {
            category_id: "shops".into(),
            destinations: PointSetDocument {
                snap: snap_within(20.0),
                ..point_set(
                    destinations
                        .iter()
                        .enumerate()
                        .map(|(index, &(x, y))| grid_point(&format!("d{index}"), x, y))
                        .collect(),
                )
            },
        }],
        thresholds_s: thresholds.to_vec(),
        max_travel_time_s: max,
        impedance,
    }
}

#[test]
fn money_reach_matches_the_cheapest_routes() {
    let destinations = [
        (5.0, 5.0),
        (2.0, 2.0),
        (3.0, 0.0),
        (0.0, 4.0),
        (4.0, 3.0),
        (1.0, 1.0),
        (5.0, 1.0),
    ];
    for (label, engine) in engines() {
        let model = zone_model("cheapest", false);
        let origin = grid_point("origin", 0.0, 0.0);
        let cheapest = destinations
            .iter()
            .map(|&(x, y)| leg_money(&engine, &model, &origin, &grid_point("d", x, y)))
            .collect::<Vec<_>>();
        let thresholds = [0.6, 1.25, 2.0];
        let request = accessibility(
            (0.0, 0.0),
            &destinations,
            &thresholds,
            5.0,
            AccessibilityImpedance::Money,
            Some(zone_model("fastest", true)),
        );
        let result = engine
            .execute_accessibility(&request)
            .expect("accessibility");
        assert_eq!(result.impedance, AccessibilityImpedance::Money);
        assert_eq!(result.thresholds_s, thresholds);
        assert_eq!(result.max_travel_time_s, 5.0);
        let row = &result.rows[0];
        let nearest = cheapest.iter().copied().fold(f64::INFINITY, f64::min);
        assert!(
            (row.nearest_travel_time_s.unwrap() - nearest).abs() < 2e-3,
            "{label}: nearest {:?} != {nearest}",
            row.nearest_travel_time_s
        );
        for (threshold, key) in thresholds.iter().zip(["0.6", "1.25", "2"]) {
            // Skip destinations that sit on the bound within rounding.
            if cheapest
                .iter()
                .any(|money| (money - threshold).abs() < 2e-3)
            {
                continue;
            }
            let expected = cheapest.iter().filter(|money| *money <= threshold).count();
            assert_eq!(
                row.counts_within_threshold_s[key], expected,
                "{label}: within {threshold}: {cheapest:?}"
            );
        }
        // Out of reach, the error names the money limit, not derived seconds.
        let near = cheapest.iter().copied().fold(f64::INFINITY, f64::min) / 2.0;
        let request = accessibility(
            (0.0, 0.0),
            &destinations,
            &[],
            near,
            AccessibilityImpedance::Money,
            Some(zone_model("fastest", true)),
        );
        let result = engine
            .execute_accessibility(&request)
            .expect("accessibility");
        assert_eq!(
            result.rows[0].error.as_deref(),
            Some(format!("No 'shops' destination was reachable within {near} of money.").as_str()),
            "{label}"
        );
        // A service area with the same bound ends where money runs out.
        let mut request = area(
            (0.0, 0.0),
            ServiceAreaThresholdMetric::Money,
            &[1.25],
            Some(zone_model("generalized", false)),
        );
        request.boundary_mode = crate::ServiceAreaBoundaryMode::CutAtBoundary;
        let area = engine.execute_service_area(&request).unwrap();
        for segment in &area.segments {
            assert!(
                segment.end_cost <= 1.25 + 1e-6 && segment.start_cost >= -1e-9,
                "{label}: {segment:?}"
            );
        }
        assert!(area.segments.iter().any(|segment| segment.end_cost > 1.2));
    }
}

#[test]
fn travel_time_accessibility_is_unchanged() {
    let (topology, metrics) = grid();
    let engine = cch_engine(topology, &metrics);
    let request = accessibility(
        (0.0, 0.0),
        &[(2.0, 2.0)],
        &[30.0, 60.0],
        90.0,
        AccessibilityImpedance::TravelTime,
        None,
    );
    let result = engine.execute_accessibility(&request).unwrap();
    let value = serde_json::to_value(&result).unwrap();
    assert!(value.get("impedance").is_none());
    assert!(
        serde_json::to_value(&request)
            .unwrap()
            .get("impedance")
            .is_none()
    );
}

#[test]
fn undefined_combinations_are_rejected_with_a_reason() {
    use ServiceAreaThresholdMetric::{DistanceM, GeneralizedCost, Money, TravelTimeS};
    let (topology, metrics) = grid();
    let engine = cch_engine(topology.clone(), &metrics);
    let priced = || Some(model(json!({"per_km": 1.0})));
    let expect = |error: anyhow::Error, text: &str| {
        assert!(
            error.to_string().contains(text),
            "unexpected error: {error:#}"
        );
    };
    // A cost model does not change a time or distance bound.
    expect(
        engine
            .execute_service_area(&area((0.0, 0.0), TravelTimeS, &[30.0], priced()))
            .unwrap_err(),
        "money or generalized_cost thresholds",
    );
    // Money needs a model.
    expect(
        engine
            .execute_service_area(&area((0.0, 0.0), Money, &[1.0], None))
            .unwrap_err(),
        "needs a cost_model",
    );
    // A model that charges nothing bounds nothing.
    expect(
        engine
            .execute_service_area(&area(
                (0.0, 0.0),
                Money,
                &[1.0],
                Some(model(json!({"start_fee": 3.0}))),
            ))
            .unwrap_err(),
        "charges the network",
    );
    // One metric per request.
    let mut mixed = area((0.0, 0.0), Money, &[1.0], priced());
    mixed.thresholds.push(ServiceAreaThreshold {
        id: None,
        limit: 100.0,
        metric: DistanceM,
    });
    expect(
        engine.execute_service_area(&mixed).unwrap_err(),
        "one request per metric",
    );
    // Static only.
    let mut timed = area((0.0, 0.0), Money, &[1.0], priced());
    timed.temporal.departure_time = Some("2026-07-10T10:00:00Z".into());
    expect(engine.execute_service_area(&timed).unwrap_err(), "static");
    // A destination-only entry penalty is not a time.
    let mut penalized = metrics.clone();
    penalized.turn_costs.destination_only_penalty_s = 300.0;
    let penalized = cch_engine(topology, &penalized);
    expect(
        penalized
            .execute_service_area(&area((0.0, 0.0), GeneralizedCost, &[30.0], None))
            .unwrap_err(),
        "destination_only_penalty_s",
    );
    assert!(
        penalized
            .execute_service_area(&area((0.0, 0.0), Money, &[1.0], priced()))
            .is_ok()
    );
    // Accessibility by travel time has no use for a model.
    expect(
        engine
            .execute_accessibility(&accessibility(
                (0.0, 0.0),
                &[(1.0, 1.0)],
                &[30.0],
                60.0,
                AccessibilityImpedance::TravelTime,
                priced(),
            ))
            .unwrap_err(),
        "set impedance to money or generalized_cost",
    );
    expect(
        engine
            .execute_accessibility(&accessibility(
                (0.0, 0.0),
                &[(1.0, 1.0)],
                &[1.0],
                2.0,
                AccessibilityImpedance::Money,
                None,
            ))
            .unwrap_err(),
        "needs a cost_model",
    );
    let sequence: crate::ServiceAreaSequenceRequest = serde_json::from_value(json!({
        "sequence_id": "sequence",
        "departure_times": ["2026-07-10T10:00:00Z"],
        "request": serde_json::to_value(area((0.0, 0.0), TravelTimeS, &[30.0], priced())).unwrap(),
    }))
    .unwrap();
    expect(
        engine.execute_service_area_sequence(&sequence).unwrap_err(),
        "not supported by service area sequences",
    );
}
