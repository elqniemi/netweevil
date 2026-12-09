//! Optimality on tiny instances, determinism, stop criteria, warm
//! starts, serialisation and input checks.

mod common;

use common::{close, euclid, line, options, problem, scatter, solve_checked};
use netweevil_vrp::{
    Activity, InitialRoute, SolveOptions, Stop, StopReason, TimeWindow, VrpProblem, VrpSolution,
    solve, solve_with_progress, validate,
};

/// Cheapest feasible order of the clients in `set` on one vehicle, by
/// trying every permutation.
fn best_route(p: &VrpProblem, set: u32, capacity: f64) -> Option<f64> {
    let members: Vec<usize> = (0..p.clients.len()).filter(|c| set >> c & 1 == 1).collect();
    let demand: f64 = members.iter().map(|c| p.clients[*c].delivery[0]).sum();
    if demand > capacity {
        return None;
    }
    let matrix = &p.profiles[0].distances;
    let mut best: Option<f64> = None;
    let mut order = members.clone();
    permute(&mut order, 0, &mut |order| {
        let (mut at, mut time, mut distance) = (0, 0.0f64, 0.0);
        for client in order {
            let details = &p.clients[*client];
            distance += matrix.get(at, details.location);
            time += matrix.get(at, details.location);
            if let Some(window) = details.time_windows.first() {
                time = time.max(window.earliest);
                if time > window.latest.unwrap() + 1e-9 {
                    return;
                }
            }
            time += details.service_duration;
            at = details.location;
        }
        distance += matrix.get(at, 0);
        if best.is_none_or(|known| distance < known) {
            best = Some(distance);
        }
    });
    best
}

fn permute(items: &mut Vec<usize>, from: usize, visit: &mut impl FnMut(&[usize])) {
    if from == items.len() {
        visit(items);
        return;
    }
    for index in from..items.len() {
        items.swap(from, index);
        permute(items, from + 1, visit);
        items.swap(from, index);
    }
}

/// Optimal cost by dynamic programming over client subsets.
fn brute_force(p: &VrpProblem) -> f64 {
    let n = p.clients.len();
    let capacity = p.vehicle_types[0].capacity[0];
    let full = (1u32 << n) - 1;
    let single: Vec<Option<f64>> = (0..=full).map(|set| best_route(p, set, capacity)).collect();
    let mut best = vec![f64::INFINITY; full as usize + 1];
    best[0] = 0.0;
    for set in 1..=full {
        // Every partition is found through the part holding the lowest
        // client.
        let low = set & set.wrapping_neg();
        let mut part = set;
        while part > 0 {
            if part & low != 0
                && let Some(cost) = single[part as usize]
            {
                let rest = best[(set ^ part) as usize];
                best[set as usize] = best[set as usize].min(rest + cost);
            }
            part = (part - 1) & set;
        }
    }
    best[full as usize]
}

fn small(seed: u64, windows: bool) -> VrpProblem {
    let points = scatter(seed, 8);
    let mut p = problem(&points, 7);
    p.vehicle_types[0].capacity = vec![10.0];
    for (index, client) in p.clients.iter_mut().enumerate() {
        client.delivery = vec![1.0 + ((seed as usize + index * 3) % 5) as f64];
        if windows {
            let start = ((seed as usize * 7 + index * 37) % 120) as f64;
            client.time_windows = vec![TimeWindow::new(start, start + 90.0)];
            client.service_duration = 5.0;
        }
    }
    p
}

#[test]
fn matches_the_optimum_on_small_capacitated_instances() {
    for seed in 1..=6 {
        let p = small(seed, false);
        let s = solve_checked(&p, &options(1500));
        let optimum = brute_force(&p);
        assert!(s.feasible);
        assert!(
            close(s.cost, optimum),
            "seed {seed}: {} vs {optimum}",
            s.cost
        );
    }
}

#[test]
fn matches_the_optimum_on_small_instances_with_time_windows() {
    for seed in 1..=6 {
        let p = small(seed, true);
        let optimum = brute_force(&p);
        if !optimum.is_finite() {
            continue;
        }
        let s = solve_checked(&p, &options(1500));
        assert!(s.feasible, "seed {seed}");
        assert!(
            close(s.cost, optimum),
            "seed {seed}: {} vs {optimum}",
            s.cost
        );
    }
}

fn medium() -> VrpProblem {
    let points = scatter(11, 41);
    let mut p = problem(&points, 10);
    p.vehicle_types[0].capacity = vec![12.0];
    for (index, client) in p.clients.iter_mut().enumerate() {
        client.delivery = vec![1.0 + (index % 4) as f64];
    }
    p
}

fn fingerprint(s: &VrpSolution) -> (u64, Vec<Vec<Activity>>) {
    let routes = s
        .routes
        .iter()
        .map(|route| route.visits.iter().map(|visit| visit.activity).collect())
        .collect();
    (s.cost.to_bits(), routes)
}

#[test]
fn same_seed_same_result() {
    let p = medium();
    for threads in [1, 3] {
        let options = SolveOptions {
            threads: Some(threads),
            seed: 5,
            ..options(600)
        };
        let first = solve_checked(&p, &options);
        let second = solve_checked(&p, &options);
        assert!(first.stats.deterministic);
        assert_eq!(first.stats.threads, threads);
        assert_eq!(fingerprint(&first), fingerprint(&second));
    }
}

#[test]
fn stops_at_the_iteration_limit() {
    let s = solve_checked(
        &medium(),
        &SolveOptions {
            threads: Some(2),
            ..options(150)
        },
    );
    assert_eq!(s.stats.stop_reason, StopReason::MaxIterations);
    assert_eq!(s.stats.iterations, 300);
}

#[test]
fn stops_at_the_time_limit() {
    let options = SolveOptions {
        threads: Some(1),
        time_limit_s: Some(0.3),
        ..SolveOptions::default()
    };
    let s = solve_checked(&medium(), &options);
    assert_eq!(s.stats.stop_reason, StopReason::TimeLimit);
    assert!(!s.stats.deterministic);
    assert!(s.stats.elapsed_s >= 0.3 && s.stats.elapsed_s < 5.0);
}

#[test]
fn stops_without_improvement() {
    let options = SolveOptions {
        threads: Some(1),
        max_iterations_without_improvement: Some(200),
        ..SolveOptions::default()
    };
    let s = solve_checked(&line(&[10.0, 20.0], 1), &options);
    assert_eq!(s.stats.stop_reason, StopReason::NoImprovement);
    assert!(close(s.cost, 40.0));
}

#[test]
fn stops_at_the_target_cost() {
    let options = SolveOptions {
        target_cost: Some(1e9),
        ..options(100_000)
    };
    let s = solve_checked(&medium(), &options);
    assert_eq!(s.stats.stop_reason, StopReason::TargetCost);
    assert_eq!(s.stats.iterations, 0);
}

#[test]
fn progress_callback_can_cancel() {
    let p = medium();
    let mut calls = 0;
    let mut last = f64::INFINITY;
    let s = solve_with_progress(&p, &options(1_000_000), |progress| {
        calls += 1;
        if let Some(cost) = progress.best_cost {
            assert!(cost <= last + 1e-9);
            last = cost;
        }
        calls < 3
    })
    .unwrap();
    assert_eq!(calls, 3);
    assert_eq!(s.stats.stop_reason, StopReason::Cancelled);
    assert!(validate(&p, &s).is_empty());
    assert!(close(s.cost, last));
}

#[test]
fn warm_start_is_kept_when_nothing_better_is_searched() {
    let p = line(&[10.0, 20.0, -10.0, -20.0], 2);
    let options = SolveOptions {
        initial_routes: vec![
            InitialRoute {
                vehicle_type: 0,
                stops: vec![Stop::Client(0), Stop::Client(2)],
            },
            // The repeated and the unknown stop are ignored.
            InitialRoute {
                vehicle_type: 0,
                stops: vec![Stop::Client(0), Stop::Client(3), Stop::Client(9)],
            },
        ],
        ..options(300)
    };
    let s = solve_checked(&p, &options);
    assert!(s.feasible);
    assert!(close(s.cost, 80.0));
    assert!(
        solve(
            &p,
            &SolveOptions {
                initial_routes: vec![InitialRoute {
                    vehicle_type: 4,
                    stops: Vec::new()
                }],
                ..options
            }
        )
        .is_err()
    );
}

#[test]
fn warm_start_from_a_previous_solution_is_no_worse() {
    let p = medium();
    let first = solve_checked(&p, &options(300));
    let initial_routes = first
        .routes
        .iter()
        .map(|route| InitialRoute {
            vehicle_type: route.vehicle_type,
            stops: route
                .visits
                .iter()
                .filter_map(|visit| match visit.activity {
                    Activity::Client { client } => Some(Stop::Client(client)),
                    _ => None,
                })
                .collect(),
        })
        .collect();
    let second = solve_checked(
        &p,
        &SolveOptions {
            initial_routes,
            ..options(50)
        },
    );
    assert!(second.cost <= first.cost + 1e-6);
}

#[test]
fn empty_problems_solve() {
    let mut p = line(&[10.0], 1);
    p.clients.clear();
    let s = solve_checked(&p, &options(10));
    assert!(s.feasible && s.routes.is_empty() && s.cost == 0.0);
}

#[test]
fn requests_and_results_round_trip_through_json() {
    let p = medium();
    let text = serde_json::to_string(&p).unwrap();
    let back: VrpProblem = serde_json::from_str(&text).unwrap();
    let s = solve_checked(&back, &options(100));
    let again: VrpSolution = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
    assert_eq!(s, again);
    assert!(validate(&p, &again).is_empty());
    let text = serde_json::to_string(&s).unwrap();
    assert!(
        text.contains("\"type\":\"client\"") && text.contains("\"stop_reason\":\"max_iterations\"")
    );
}

#[test]
fn minimal_json_request_uses_defaults() {
    let text = r#"{
        "profiles": [{"distances": {"size": 2, "values": [0, 5, 5, 0]},
                      "durations": {"size": 2, "values": [0, 5, 5, 0]}}],
        "depots": [{"location": 0}],
        "vehicle_types": [{}],
        "clients": [{"location": 1, "time_windows": [{"earliest": 7}]}]
    }"#;
    let p: VrpProblem = serde_json::from_str(text).unwrap();
    let s = solve_checked(&p, &options(10));
    assert!(close(s.cost, 10.0));
    let options: SolveOptions =
        serde_json::from_str(r#"{"seed": 3, "max_iterations": 5}"#).unwrap();
    assert_eq!(options.neighbours, SolveOptions::default().neighbours);
    assert!(serde_json::from_str::<VrpProblem>(&text.replace("\"depots\"", "\"depos\"")).is_err());
    assert!(serde_json::from_str::<SolveOptions>(r#"{"sead": 3}"#).is_err());
}

#[test]
fn bad_input_is_rejected() {
    let base = line(&[10.0, 20.0], 1);
    let cases: Vec<(&str, Box<dyn Fn(&mut VrpProblem)>)> = vec![
        ("location", Box::new(|p| p.clients[0].location = 9)),
        (
            "matrix",
            Box::new(|p| p.profiles[0].durations = euclid(&[(0.0, 0.0)])),
        ),
        (
            "depot",
            Box::new(|p| p.vehicle_types[0].start_depot = Some(3)),
        ),
        ("profile", Box::new(|p| p.vehicle_types[0].profile = 2)),
        (
            "window",
            Box::new(|p| p.clients[0].time_windows = vec![TimeWindow::new(5.0, 1.0)]),
        ),
        ("group", Box::new(|p| p.clients[0].group = Some(0))),
        ("no profile", Box::new(|p| p.profiles.clear())),
        ("demand", Box::new(|p| p.clients[0].delivery = vec![-1.0])),
    ];
    for (name, change) in cases {
        let mut p = base.clone();
        change(&mut p);
        assert!(solve(&p, &options(10)).is_err(), "{name} was accepted");
    }
    let limit = SolveOptions {
        time_limit_s: Some(f64::NAN),
        ..options(10)
    };
    assert!(solve(&base, &limit).is_err());
}

#[test]
fn validator_catches_tampering() {
    let mut p = line(&[10.0, 20.0, 30.0], 2);
    p.vehicle_types[0].capacity = vec![2.0];
    for client in &mut p.clients {
        client.delivery = vec![1.0];
        client.time_windows = vec![TimeWindow::new(0.0, 500.0)];
    }
    let s = solve_checked(&p, &options(200));
    let mut wrong = s.clone();
    wrong.cost -= 1.0;
    assert!(!validate(&p, &wrong).is_empty());
    let mut wrong = s.clone();
    wrong.routes[0].visits[1].start += 3.0;
    assert!(!validate(&p, &wrong).is_empty());
    let mut wrong = s.clone();
    wrong.routes[0].visits.remove(1);
    assert!(!validate(&p, &wrong).is_empty());
    let mut tight = p.clone();
    tight.vehicle_types[0].capacity = vec![1.0];
    assert!(!validate(&tight, &s).is_empty());
    let mut tight = p.clone();
    tight.clients[2].time_windows = vec![TimeWindow::new(0.0, 5.0)];
    assert!(!validate(&tight, &s).is_empty());
}
