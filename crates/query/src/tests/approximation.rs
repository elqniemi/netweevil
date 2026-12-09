//! The goal-directed time-dependent label search against the exhaustive
//! label search on the same requests: exact by default, and
//! bounded-suboptimal with the `approximation` request option.

use std::sync::Arc;

use netweevil_core::{
    CompiledProfileBundle, DirectedEdge, EVERY_DAY, MinuteInterval, TRAFFIC_BUNDLE_SCHEMA_VERSION,
    TRAFFIC_SPEED_UNITS_PER_KPH, TemporalEffect, TemporalRule, TemporalRuleSet, TopologyBundle,
    TrafficSpeedBundle,
};

use crate::temporal::with_exhaustive_label_search;
use crate::{
    ApproximationOptions, LiveTrafficDirection, LiveTrafficUpdate, PreparedRoutingEngine,
    RouteRequest, RouteResult, ScenarioFeatureOverride, ScenarioOverlay, TrafficMode,
    TrafficService,
};

use super::fixtures::*;

pub(super) const N: usize = 9;
pub(super) const DEPARTURE: &str = "2026-10-05T08:30:00Z";

/// A 9 x 9 grid of two-way streets, one source way for each block side, with
/// uneven lengths and 10 m/s profile speeds. Way `100 + node` runs east from
/// `node`; way `300 + node` runs north.
pub(super) fn grid() -> (TopologyBundle, Vec<(f64, f64)>) {
    let nodes = (0..N * N)
        .map(|index| {
            (
                6.0 + (index % N) as f64 * 0.002,
                53.0 + (index / N) as f64 * 0.0012,
            )
        })
        .collect::<Vec<_>>();
    let mut edges = Vec::<DirectedEdge>::new();
    let mut add_way = |way: i64, from: usize, to: usize, length: u32| {
        for (from, to, direction) in [(from, to, 1_i8), (to, from, -1)] {
            let id = edges.len() as u32;
            edges.push(DirectedEdge {
                source_direction: direction,
                ..edge(id, from as u32, to as u32, way, length)
            });
        }
    };
    for node in 0..N * N {
        if node % N + 1 < N {
            add_way(
                100 + node as i64,
                node,
                node + 1,
                120 + (node as u32 * 37) % 60,
            );
        }
        if node / N + 1 < N {
            add_way(
                300 + node as i64,
                node,
                node + N,
                110 + (node as u32 * 23) % 70,
            );
        }
    }
    (topology("approximation-grid", &nodes, &edges), nodes)
}

pub(super) fn profile_metrics(topology: &TopologyBundle) -> CompiledProfileBundle {
    let times = (0..topology.edge_count())
        .map(|edge| f64::from(topology.routing_edge(edge).length_m) / 10.0)
        .collect::<Vec<_>>();
    turn_weighted_metrics(&times)
}

pub(super) fn pairs() -> Vec<(usize, usize)> {
    let mut pairs = vec![(0, N * N - 1), (N - 1, N * (N - 1)), (N * N - 1, 0)];
    // A deterministic spread of other pairs.
    let mut state = 0x9e37_79b9_u32;
    let mut next = || {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        (state >> 8) as usize % (N * N)
    };
    while pairs.len() < 40 {
        let (origin, destination) = (next(), next());
        if origin != destination {
            pairs.push((origin, destination));
        }
    }
    pairs
}

pub(super) fn timed_request(
    nodes: &[(f64, f64)],
    origin: usize,
    destination: usize,
) -> RouteRequest {
    let mut request = route_request(
        "approximation",
        point("o", nodes[origin].0, nodes[origin].1),
        point("d", nodes[destination].0, nodes[destination].1),
    );
    request.snap = snap_within(50.0);
    request.temporal.departure_time = Some(DEPARTURE.to_string());
    request
}

fn feature(source_feature_id: i64) -> ScenarioFeatureOverride {
    ScenarioFeatureOverride {
        source_feature_id,
        force_closed: false,
        force_open: false,
        replace_rules: false,
        rules: Vec::new(),
        speed_factor: None,
    }
}

/// Closures across the middle of the grid, slow streets, and one street that
/// opens a few minutes after the departure.
pub(super) fn roadworks() -> ScenarioOverlay {
    let mut features = Vec::new();
    for column in 1..N - 2 {
        features.push(ScenarioFeatureOverride {
            force_closed: true,
            ..feature(300 + (3 * N + column) as i64)
        });
    }
    for node in [2, 11, 20, 40, 41, 58, 66] {
        features.push(ScenarioFeatureOverride {
            speed_factor: Some(0.35),
            ..feature(100 + node)
        });
    }
    features.push(ScenarioFeatureOverride {
        rules: vec![TemporalRule::new(
            EVERY_DAY,
            vec![MinuteInterval {
                start_minute: 8 * 60 + 33,
                end_minute: 20 * 60,
            }],
            TemporalEffect::OpenOnly,
        )],
        ..feature(300 + (3 * N) as i64)
    });
    ScenarioOverlay {
        id: Some("roadworks".to_string()),
        features,
    }
}

/// [`roadworks`] without the street that opens after the departure:
/// nothing in it changes with time.
fn lasting_roadworks() -> ScenarioOverlay {
    let mut scenario = roadworks();
    scenario.features.retain(|feature| feature.rules.is_empty());
    scenario
}

pub(super) fn with_epsilon(request: &RouteRequest, epsilon: f64) -> RouteRequest {
    let mut request = request.clone();
    request.temporal.approximation = Some(ApproximationOptions { epsilon });
    request
}

pub(super) fn cost(route: &RouteResult) -> f64 {
    route.summary.total_generalized_cost
}

/// What [`assert_bound`] saw over its pairs.
#[derive(Debug, Default)]
struct BoundCounts {
    /// Default routes from the goal-directed search.
    goal_directed: usize,
    /// Default routes from the exhaustive search, because the network
    /// changed within the time window of the route.
    exhaustive: usize,
    /// Approximate routes with a proven bound that cost more than the
    /// exact route.
    suboptimal: usize,
    /// Approximate routes whose bound is not proven for the same reason.
    unproven: usize,
}

const VARIATION: &str = "changes while the route is under way";

/// Runs every pair on the exhaustive search, by default and with each
/// epsilon. The default route and the route with epsilon 0 must cost what
/// the exhaustive search finds; a route with a larger epsilon must keep its
/// bound whenever the result reports one.
fn assert_bound(
    nodes: &[(f64, f64)],
    prepare: impl Fn(&mut RouteRequest),
    route: impl Fn(&RouteRequest) -> RouteResult,
) -> BoundCounts {
    let mut counts = BoundCounts::default();
    for (origin, destination) in pairs() {
        let mut request = timed_request(nodes, origin, destination);
        prepare(&mut request);
        let exact = with_exhaustive_label_search(|| route(&request));
        assert!(exact.approximation.is_none());
        assert!(
            exact
                .warnings
                .iter()
                .any(|warning| warning.contains("exact multi-label edge search")),
            "{:?}",
            exact.warnings
        );
        // Without the option the goal-directed search runs with epsilon 0,
        // or the exhaustive search when the network changes under way:
        // the optimal cost, and no approximation report.
        let default = route(&request);
        assert!(default.approximation.is_none());
        let goal_directed = default
            .warnings
            .iter()
            .any(|warning| warning.contains("exact goal-directed multi-label edge search"));
        assert!(
            goal_directed
                || default
                    .warnings
                    .iter()
                    .any(|warning| warning.contains("exact multi-label edge search")),
            "{:?}",
            default.warnings
        );
        counts.goal_directed += usize::from(goal_directed);
        counts.exhaustive += usize::from(!goal_directed);
        assert_eq!(
            cost(&default),
            cost(&exact),
            "{origin}->{destination}: the default route must cost what the exhaustive search finds"
        );
        for epsilon in [0.0, 0.02, 0.2, 1.0] {
            let approximate = route(&with_epsilon(&request, epsilon));
            let report = approximate
                .approximation
                .as_ref()
                .expect("a request with approximation reports on it");
            assert_eq!(report.epsilon, epsilon);
            let (exact_cost, approximate_cost) = (cost(&exact), cost(&approximate));
            if epsilon == 0.0 {
                // Epsilon 0 promises the exact cost, like the default.
                assert_eq!(report.applied, goal_directed, "{:?}", report.reason);
                assert_eq!(report.max_cost_ratio, Some(1.0));
                assert_eq!(
                    report
                        .reason
                        .as_deref()
                        .is_some_and(|reason| reason.contains(VARIATION)),
                    !goal_directed
                );
                assert_eq!(approximate_cost, exact_cost);
                continue;
            }
            assert!(report.applied, "{:?}", report.reason);
            if report.max_cost_ratio.is_none() {
                // A looser search can reach changing roads that the exact
                // one never touches, and the other way round.
                assert!(report.reason.as_deref().unwrap().contains(VARIATION));
                counts.unproven += 1;
                continue;
            }
            assert_eq!(report.max_cost_ratio, Some(1.0 + epsilon));
            assert!(
                approximate_cost >= exact_cost - 1e-6,
                "{origin}->{destination} epsilon {epsilon}: {approximate_cost} beats the exact {exact_cost}"
            );
            assert!(
                approximate_cost <= (1.0 + epsilon) * exact_cost + 1e-6,
                "{origin}->{destination} epsilon {epsilon}: {approximate_cost} breaks the bound on {exact_cost}"
            );
            if approximate_cost > exact_cost + 1e-6 {
                counts.suboptimal += 1;
            }
        }
    }
    counts
}

#[test]
fn approximate_time_dependent_routes_keep_the_bound() {
    let (topology, nodes) = grid();
    let metrics = profile_metrics(&topology);
    let engine = cch_engine(topology, &metrics);
    // Nothing depends on time: every route comes from the goal-directed
    // search.
    let counts = assert_bound(
        &nodes,
        |_| {},
        |request| engine.execute_route(request).expect("route"),
    );
    assert_eq!((counts.exhaustive, counts.unproven), (0, 0), "{counts:?}");
    // Closed and slow streets for the whole day do not depend on time
    // either.
    let counts = assert_bound(
        &nodes,
        |request| request.temporal.scenario = Some(lasting_roadworks()),
        |request| engine.execute_route(request).expect("route"),
    );
    assert_eq!((counts.exhaustive, counts.unproven), (0, 0), "{counts:?}");
    // A street that opens three minutes after the departure does: routes
    // whose search reaches it within their time window go to the
    // exhaustive search, the others stay.
    let counts = assert_bound(
        &nodes,
        |request| request.temporal.scenario = Some(roadworks()),
        |request| engine.execute_route(request).expect("route"),
    );
    assert!(
        counts.goal_directed > 0 && counts.exhaustive > 0,
        "{counts:?}"
    );
    assert!(counts.unproven > 0, "{counts:?}");
    // Long after the opening the scenario no longer changes.
    let counts = assert_bound(
        &nodes,
        |request| {
            request.temporal.scenario = Some(roadworks());
            request.temporal.departure_time = Some("2026-10-05T09:15:00Z".to_string());
        },
        |request| engine.execute_route(request).expect("route"),
    );
    assert_eq!((counts.exhaustive, counts.unproven), (0, 0), "{counts:?}");
}

#[test]
fn goal_directed_routes_match_the_exhaustive_search_when_waiting_is_allowed() {
    let (topology, nodes) = grid();
    let mut metrics = profile_metrics(&topology);
    // Waiting for the street that opens at 08:33 competes with the detour.
    metrics.temporal.allow_wait = true;
    metrics.temporal.max_wait_s = 600.0;
    let engine = cch_engine(topology, &metrics);
    for departure in [DEPARTURE, "2026-10-05T08:27:10Z", "2026-10-05T08:32:40Z"] {
        assert_bound(
            &nodes,
            |request| {
                request.temporal.scenario = Some(roadworks());
                request.temporal.departure_time = Some(departure.to_string());
            },
            |request| engine.execute_route(request).expect("route"),
        );
    }
}

/// Both ends on one street: the time-dependent searches must not take the
/// start of the destination edge for the origin, and must stop where a
/// destination on a node ends the origin edge.
#[test]
fn timed_routes_between_points_on_one_street_cost_what_the_static_route_costs() {
    let (topology, nodes) = grid();
    let metrics = profile_metrics(&topology);
    let engine = cch_engine(topology, &metrics);
    // The street from node 30 east to node 31.
    let along = |id: &str, t: f64| {
        let (from, to) = (nodes[30], nodes[31]);
        point(
            id,
            from.0 + (to.0 - from.0) * t,
            from.1 + (to.1 - from.1) * t,
        )
    };
    for (origin_at, destination_at) in [
        (0.8, 0.2),
        (0.2, 0.8),
        (0.6, 1.0),
        (0.9, 0.0),
        (0.0, 0.4),
        (1.0, 0.3),
        (0.5, 0.45),
    ] {
        let mut request = route_request(
            "one-street",
            along("o", origin_at),
            along("d", destination_at),
        );
        request.snap = snap_within(2.0);
        let static_route = engine.execute_route(&request).unwrap();
        request.temporal.departure_time = Some(DEPARTURE.to_string());
        let timed = engine.execute_route(&request).unwrap();
        let exhaustive = with_exhaustive_label_search(|| engine.execute_route(&request).unwrap());
        let mut arriving = request.clone();
        arriving.temporal.departure_time = None;
        arriving.temporal.arrive_by = Some("2026-10-05T09:30:00Z".to_string());
        arriving.temporal.arrive_by_lookback_s = 600.0;
        let arriving = engine.execute_route(&arriving).unwrap();
        for (name, route) in [
            ("goal-directed", &timed),
            ("exhaustive", &exhaustive),
            ("arrive-by", &arriving),
        ] {
            assert!(
                (cost(route) - cost(&static_route)).abs() < 1e-6,
                "{origin_at} -> {destination_at}: the {name} route costs {}, the static route {}",
                cost(route),
                cost(&static_route)
            );
            assert!(
                (route.summary.total_travel_time_s - static_route.summary.total_travel_time_s)
                    .abs()
                    < 1e-6
            );
        }
    }
}

#[test]
fn approximate_routes_keep_the_bound_with_dataset_speed_factors_above_one() {
    let (mut topology, nodes) = grid();
    // A third of the streets are 80% faster in the morning, as with a
    // conditional speed limit; the lower bound must allow for it.
    topology.temporal_rule_sets = vec![TemporalRuleSet {
        rules: vec![TemporalRule::new(
            EVERY_DAY,
            vec![MinuteInterval {
                start_minute: 6 * 60,
                end_minute: 8 * 60 + 40,
            }],
            TemporalEffect::SpeedFactor(1.8),
        )],
    }];
    for edge in 0..topology.edge_count() {
        if topology.edge_source_way_id(edge) % 3 == 0 {
            topology.edge_layers.routing[edge].set_temporal_rule_id(Some(0));
        }
    }
    let metrics = profile_metrics(&topology);
    let engine = cch_engine(topology, &metrics);
    for scenario in [None, Some(roadworks())] {
        // The faster regime ends ten minutes after the departure.
        assert_bound(
            &nodes,
            |request| request.temporal.scenario = scenario.clone(),
            |request| engine.execute_route(request).expect("route"),
        );
    }
    // Well inside the faster regime nothing changes under way, and the
    // lower bound that allows for the speed factor serves every route.
    let counts = assert_bound(
        &nodes,
        |request| request.temporal.departure_time = Some("2026-10-05T07:00:00Z".to_string()),
        |request| engine.execute_route(request).expect("route"),
    );
    assert_eq!((counts.exhaustive, counts.unproven), (0, 0), "{counts:?}");
}

#[test]
fn approximate_routes_keep_the_bound_with_traffic_above_the_profile_speed() {
    let (topology, nodes) = grid();
    let metrics = profile_metrics(&topology);
    // Profile speed is 36 km/h. Some streets jam at the departure hour and
    // others run at up to 90 km/h.
    let day = |hours: &[(usize, f64)]| {
        let mut day = [36.0; 24];
        for &(hour, kph) in hours {
            day[hour] = kph;
        }
        day
    };
    // The night speeds are far above the morning ones, so the bound of the
    // whole week is loose and the bound of the departure window matters.
    let days = [
        day(&[(3, 140.0), (8, 6.0), (9, 14.0)]),
        day(&[(3, 150.0), (8, 90.0), (9, 70.0)]),
        day(&[(3, 120.0), (8, 20.0), (9, 55.0)]),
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
        traffic_id: "approximation_traffic".into(),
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
    let router = service.router("car").unwrap();
    let route = |request: &RouteRequest| {
        router
            .execute_route(request, None)
            .expect("route")
            .expect("traffic applies")
            .0
    };
    let time_dependent = |request: &mut RouteRequest| {
        request.temporal.traffic = TrafficMode::TimeDependent;
    };
    let counts = assert_bound(&nodes, time_dependent, route);
    assert!(
        counts.suboptimal > 0,
        "the fixture should make a large epsilon return some costlier routes: {counts:?}"
    );
    // Routes that end before the speeds change at 09:00 keep the
    // goal-directed search; the others meet the change under way.
    assert!(counts.goal_directed > 0, "{counts:?}");
    // Routes that leave just before a bucket boundary meet the speeds of
    // the next bucket.
    assert_bound(
        &nodes,
        |request| {
            time_dependent(request);
            request.temporal.departure_time = Some("2026-10-05T08:58:30Z".to_string());
        },
        route,
    );

    // A live speed within the historical bound keeps the bound in force.
    let live = |feature_id, speed_kph| LiveTrafficUpdate {
        feature_id,
        direction: LiveTrafficDirection::Both,
        speed_kph: Some(speed_kph),
        closed: false,
        clear: false,
        expires_at: None,
        ttl_s: Some(86_400.0),
    };
    let now = time::OffsetDateTime::parse(
        "2026-10-05T08:00:00Z",
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    service.apply_live(&[live(101, 30.0)], false, now).unwrap();
    assert_bound(&nodes, time_dependent, route);

    // A live speed above every bound makes the request exact again.
    service.apply_live(&[live(103, 250.0)], false, now).unwrap();
    let mut request = timed_request(&nodes, 0, N * N - 1);
    time_dependent(&mut request);
    let exact = route(&request);
    let reported = route(&with_epsilon(&request, 0.5));
    let report = reported.approximation.as_ref().unwrap();
    assert!(!report.applied);
    assert_eq!(report.max_cost_ratio, Some(1.0));
    assert!(report.reason.as_deref().unwrap().contains("live traffic"));
    assert_eq!(reported.edge_path, exact.edge_path);
    assert_eq!(cost(&reported), cost(&exact));

    // Traffic mode `auto` keeps its answer and claims no bound for it.
    let request = timed_request(&nodes, 0, N * N - 1);
    let auto = route(&request);
    let reported = route(&with_epsilon(&request, 0.5));
    let report = reported.approximation.as_ref().unwrap();
    assert!(!report.applied);
    assert_eq!(report.max_cost_ratio, None);
    assert_eq!(report.method, "traffic_departure_bucket");
    assert_eq!(reported.edge_path, auto.edge_path);
    assert_eq!(cost(&reported), cost(&auto));
}

#[test]
fn requests_without_approximation_are_unchanged() {
    let (topology, nodes) = grid();
    let metrics = profile_metrics(&topology);
    let engine = cch_engine(topology, &metrics);
    let mut request = timed_request(&nodes, 3, N * N - 4);
    request.temporal.scenario = Some(lasting_roadworks());
    request.returns.segment_rows = true;
    let exact = engine.execute_route(&request).unwrap();
    assert!(exact.approximation.is_none());
    assert!(
        exact
            .warnings
            .iter()
            .any(|warning| warning.contains("exact goal-directed multi-label edge search"))
    );
    let exhaustive = with_exhaustive_label_search(|| engine.execute_route(&request).unwrap());
    assert_eq!(cost(&exact), cost(&exhaustive));
    assert_eq!(exact.summary.arrival_time, exhaustive.summary.arrival_time);
    let json = serde_json::to_value(&exact).unwrap();
    assert!(json.get("approximation").is_none());
    let request_json = serde_json::to_value(&request).unwrap();
    assert!(request_json.get("approximation").is_none());

    // Epsilon 0 keeps the optimal cost and says which search ran.
    let goal_directed = engine.execute_route(&with_epsilon(&request, 0.0)).unwrap();
    assert!((cost(&goal_directed) - cost(&exact)).abs() < 1e-6);
    assert_eq!(
        goal_directed.summary.arrival_time,
        exact.summary.arrival_time
    );
    let report = goal_directed.approximation.as_ref().unwrap();
    assert!(report.applied);
    assert_eq!(report.max_cost_ratio, Some(1.0));
    assert_eq!(report.method, "time_dependent_weighted_astar_ch_potentials");
    assert!(
        goal_directed
            .warnings
            .iter()
            .any(|warning| warning.contains("bounded-suboptimal"))
    );
}

#[test]
fn approximation_stays_exact_where_the_bound_does_not_hold() {
    let (topology, nodes) = grid();
    let metrics = profile_metrics(&topology);
    let engine = cch_engine(topology.clone(), &metrics);
    let options = ApproximationOptions { epsilon: 0.5 };
    let exact_report = |request: &RouteRequest| {
        let mut plain = request.clone();
        plain.temporal.approximation = None;
        let exact = engine.execute_route(&plain).unwrap();
        let reported = engine.execute_route(request).unwrap();
        assert_eq!(reported.edge_path, exact.edge_path);
        assert_eq!(cost(&reported), cost(&exact));
        let report = reported.approximation.expect("report");
        assert!(!report.applied);
        assert_eq!(report.epsilon, 0.5);
        assert_eq!(report.max_cost_ratio, Some(1.0));
        report
    };

    // A static route is exact on the hierarchy.
    let mut request = timed_request(&nodes, 0, N * N - 1);
    request.temporal.departure_time = None;
    request.temporal.approximation = Some(options);
    assert_eq!(exact_report(&request).method, "exact");

    // `arrive_by` uses the exact reverse search.
    let mut request = timed_request(&nodes, 0, 2);
    request.temporal.departure_time = None;
    request.temporal.arrive_by = Some("2026-10-05T10:00:00Z".to_string());
    request.temporal.max_labels_per_state = 4096;
    request.temporal.approximation = Some(options);
    let report = exact_report(&request);
    assert_eq!(report.method, "time_dependent_nondominated_label_setting");
    assert!(report.reason.unwrap().contains("departure_time"));

    // A scenario that makes a street faster than the profile breaks the
    // lower bound.
    let mut request = timed_request(&nodes, 0, N * N - 1);
    request.temporal.scenario = Some(ScenarioOverlay {
        id: None,
        features: vec![ScenarioFeatureOverride {
            speed_factor: Some(3.0),
            ..feature(100)
        }],
    });
    request.temporal.approximation = Some(options);
    assert!(
        exact_report(&request)
            .reason
            .unwrap()
            .contains("scenario raises a speed")
    );

    // Without a hierarchy there are no potentials.
    let plain_engine = exact_engine(topology, metrics);
    let mut request = timed_request(&nodes, 0, N * N - 1);
    request.temporal.approximation = Some(options);
    let reported = plain_engine.execute_route(&request).unwrap();
    let report = reported.approximation.unwrap();
    assert!(!report.applied);
    assert!(report.reason.unwrap().contains("no hierarchy"));
}

#[test]
fn approximation_reaches_time_dependent_od_pairs_and_rejects_bad_epsilon() {
    let (topology, nodes) = grid();
    let metrics = profile_metrics(&topology);
    let engine: PreparedRoutingEngine = cch_engine(topology, &metrics);
    let pair = |id: &str, origin: usize, destination: usize| {
        od_pair(
            id,
            point("o", nodes[origin].0, nodes[origin].1),
            point("d", nodes[destination].0, nodes[destination].1),
        )
    };
    let mut document = od_pairs(vec![pair("a", 0, N * N - 1), pair("b", N - 1, N * (N - 1))]);
    document.snap = snap_within(50.0);
    document.temporal.departure_time = Some(DEPARTURE.to_string());
    document.temporal.scenario = Some(roadworks());
    let exact = engine.execute_od(&document).unwrap();
    document.temporal.approximation = Some(ApproximationOptions { epsilon: 0.1 });
    let approximate = engine.execute_od(&document).unwrap();
    for (exact, approximate) in exact.pairs.iter().zip(&approximate.pairs) {
        let (exact, approximate) = (
            exact.total_generalized_cost.unwrap(),
            approximate.total_generalized_cost.unwrap(),
        );
        assert!(approximate >= exact - 1e-6 && approximate <= 1.1 * exact + 1e-6);
    }
    let used_bounded_search = |warnings: &[String], count: usize| {
        warnings.iter().any(|warning| {
            warning.starts_with(&format!(
                "{count} routes used the bounded-suboptimal time-dependent search"
            ))
        })
    };
    assert!(!used_bounded_search(&exact.warnings, 2));
    assert!(
        used_bounded_search(&approximate.warnings, 2),
        "{:?}",
        approximate.warnings
    );

    let corner = |id: &str, node: usize| point(id, nodes[node].0, nodes[node].1);
    let mut origins = point_set(vec![corner("o1", 0), corner("o2", N - 1)]);
    let mut destinations = point_set(vec![corner("d1", N * N - 1), corner("d2", N * (N - 1))]);
    for set in [&mut origins, &mut destinations] {
        set.snap = snap_within(50.0);
        set.temporal.departure_time = Some(DEPARTURE.to_string());
    }
    let exact = engine.execute_matrix(&origins, &destinations).unwrap();
    for set in [&mut origins, &mut destinations] {
        set.temporal.approximation = Some(ApproximationOptions { epsilon: 0.1 });
    }
    let approximate = engine.execute_matrix(&origins, &destinations).unwrap();
    assert_eq!(exact.cells.len(), 4);
    for (exact, approximate) in exact.cells.iter().zip(&approximate.cells) {
        let (exact, approximate) = (
            exact.total_generalized_cost.unwrap(),
            approximate.total_generalized_cost.unwrap(),
        );
        assert!(approximate >= exact - 1e-6 && approximate <= 1.1 * exact + 1e-6);
    }
    assert!(
        used_bounded_search(&approximate.warnings, 4),
        "{:?}",
        approximate.warnings
    );

    for epsilon in [-0.1, f64::NAN, f64::INFINITY, 1.5] {
        let request = with_epsilon(&timed_request(&nodes, 0, N * N - 1), epsilon);
        let error = engine.execute_route(&request).expect_err("bad epsilon");
        assert!(
            error.to_string().contains("approximation.epsilon"),
            "{error}"
        );
        let mut static_request = request.clone();
        static_request.temporal.departure_time = None;
        assert!(engine.execute_route(&static_request).is_err());
    }
    let parsed: RouteRequest = serde_json::from_value(serde_json::json!({
        "route_id": "r",
        "origin": {"id": "o", "lon": 6.0, "lat": 53.0},
        "destination": {"id": "d", "lon": 6.01, "lat": 53.0},
        "approximation": {"epsilon": 0.05}
    }))
    .unwrap();
    assert_eq!(
        parsed.temporal.approximation,
        Some(ApproximationOptions { epsilon: 0.05 })
    );
}
