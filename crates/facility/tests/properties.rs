//! Invariants: bounds bracket the optimum without the exact search,
//! sparse equals dense, results do not depend on threads, curves are
//! monotone, and the request format round-trips.

mod common;

use common::*;
use netweevil_facility::*;

fn heuristic() -> SolveOptions {
    SolveOptions {
        exact: false,
        ..SolveOptions::default()
    }
}

fn strip(mut solution: Solution) -> Solution {
    solution.search.solve_ms = 0.0;
    solution
}

fn json(solution: &Solution) -> String {
    serde_json::to_string(&strip(solution.clone())).unwrap()
}

/// Objectives of the min-sum family and their reference values.
fn family_cases() -> Vec<(Objective, Box<dyn Fn(Option<f64>, f64) -> f64>)> {
    let decay = Decay::Exponential {
        rate: 0.004,
        cutoff: Some(700.0),
    };
    vec![
        (
            Objective::MinimizeImpedance {
                transform: ImpedanceTransform::Linear,
                unserved_impedance: None,
            },
            Box::new(|time, unserved| time.unwrap_or(unserved)),
        ),
        (
            Objective::MaximizeCoverage {
                coverage: CoverageRule::Impedance { max: 220.0 },
                levels: None,
            },
            Box::new(|time, _| -f64::from(u8::from(time.is_some_and(|time| time <= 220.0)))),
        ),
        (
            Objective::MaximizeAttendance { decay },
            Box::new(move |time, _| -time.map_or(0.0, |time| decay.apply(time))),
        ),
    ]
}

#[test]
fn heuristics_and_bounds_bracket_the_optimum() {
    let mut worst_gap: f64 = 0.0;
    let mut worst_miss: f64 = 0.0;
    for seed in 1..7u64 {
        let mut rng = Lcg(seed * 31);
        let (n, m, p) = (70, 15, 4);
        let cutoff = (seed % 2 == 0).then_some(500.0);
        let times = random_times(&mut rng, n, m, 1.0, cutoff);
        let demand = weights(&mut rng, n);
        let unserved = 2.0 * max_time(&times);
        let sets = subsets(m, p);
        for (objective, value) in family_cases() {
            let (best, _) = brute(&sets, |set| {
                demand
                    .iter()
                    .zip(&times)
                    .map(|(point, row)| {
                        let nearest = set
                            .iter()
                            .map(|&site| value(row[site as usize].map(f64::from), unserved))
                            .fold(value(None, unserved), f64::min);
                        point.weight * nearest
                    })
                    .sum()
            });
            let mut request = request(
                demand.clone(),
                sites(m),
                vec![sparse_layer("car", &times)],
                Problem::with_facilities(objective, p),
            );
            request.options = heuristic();
            let solution = solve(&request).unwrap().solution;
            let objective = &solution.objective;
            let (found, optimum) = match objective.sense {
                Sense::Minimize => (objective.value, best),
                Sense::Maximize => (-objective.value, best),
            };
            let slack = 1e-5 * optimum.abs().max(1.0);
            assert!(
                found >= optimum - slack,
                "{found} beats the optimum {optimum}"
            );
            let bound = match objective.sense {
                Sense::Minimize => objective.bound.unwrap(),
                Sense::Maximize => -objective.bound.unwrap(),
            };
            assert!(
                bound <= optimum + slack,
                "bound {bound} above optimum {optimum}"
            );
            worst_miss = worst_miss.max((found - optimum) / optimum.abs());
            worst_gap = worst_gap.max(objective.gap.unwrap());
            assert_eq!(solution.search.exact_nodes, 0);
        }
    }
    // The local search with restarts should find these optima and the
    // Lagrangian bound should be close.
    assert!(worst_miss < 1e-6, "missed an optimum by {worst_miss}");
    assert!(worst_gap < 0.03, "gap {worst_gap}");
}

#[test]
fn other_engines_bracket_the_optimum() {
    for seed in 1..6u64 {
        let mut rng = Lcg(seed * 17);
        let (n, m, p) = (60, 14, 4);
        let times = random_times(&mut rng, n, m, 1.0, None);
        let demand = weights(&mut rng, n);
        let sets = subsets(m, p);
        let run = |problem: Problem, candidates: Vec<CandidateSite>| {
            let mut request = request(
                demand.clone(),
                candidates,
                vec![dense_layer("car", &times)],
                problem,
            );
            request.options = heuristic();
            solve(&request).unwrap().solution
        };

        // p-center.
        let (best, _) = brute(&sets, |set| {
            times
                .iter()
                .map(|row| nearest(row, set, f64::INFINITY, |time| time))
                .fold(0.0, f64::max)
        });
        let center = run(
            Problem::with_facilities(Objective::MinimizeMaxImpedance { weighted: false }, p),
            sites(m),
        );
        assert!(center.objective.value >= best - 1e-6);
        assert!(center.objective.bound.unwrap() <= best + 1e-6);
        assert!(center.objective.value <= 1.35 * best, "seed {seed}");

        // Market share.
        let decay = Decay::Exponential {
            rate: 0.006,
            cutoff: None,
        };
        let mut candidates = sites(m);
        candidates[m - 1].role = SiteRole::Competitor;
        candidates[m - 2].role = SiteRole::Competitor;
        let (best, _) = brute(&subsets(m - 2, p), |set| {
            -demand
                .iter()
                .zip(&times)
                .map(|(point, row)| {
                    let utility =
                        |site: usize| decay.apply(row[site].unwrap() as f64) as f32 as f64;
                    let own: f64 = set.iter().map(|&site| utility(site as usize)).sum();
                    point.weight * own / (own + utility(m - 1) + utility(m - 2))
                })
                .sum::<f64>()
        });
        let share = run(
            Problem::with_facilities(
                Objective::MaximizeMarketShare {
                    decay,
                    outside_utility: 0.0,
                },
                p,
            ),
            candidates,
        );
        assert!(share.objective.value <= -best * (1.0 + 1e-6));
        assert!(share.objective.bound.unwrap() >= -best * (1.0 - 1e-6));
        assert!(share.objective.value >= -best * 0.99, "seed {seed}");

        // Capacitated p-median: bound and value around the optimum are
        // checked against the uncapacitated optimum, a lower bound.
        let total: f64 = demand.iter().map(|point| point.weight).sum();
        let mut candidates = sites(m);
        for site in candidates.iter_mut() {
            site.capacity = Some((total / 3.0).round());
        }
        let unserved = 2.0 * max_time(&times);
        let (relaxed, _) = brute(&sets, |set| {
            demand
                .iter()
                .zip(&times)
                .map(|(point, row)| point.weight * nearest(row, set, unserved, |time| time))
                .sum()
        });
        let mut problem = p_median(p);
        problem.capacitated = true;
        let capacitated = run(problem, candidates);
        assert!(capacitated.objective.value >= relaxed - 1e-6);
        assert_bound(&capacitated.objective);
        for site in &capacitated.facilities {
            assert!(site.weight <= site.capacity.unwrap() + 1e-6);
        }
    }
}

#[test]
fn sparse_equals_dense() {
    let mut rng = Lcg(5);
    let (n, m) = (80, 20);
    let car = random_times(&mut rng, n, m, 3.0, Some(250.0));
    let walk = random_times(&mut rng, n, m, 1.0, Some(400.0));
    let demand = weights(&mut rng, n);
    let problems = [
        p_median(5),
        Problem::with_facilities(
            Objective::MaximizeCoverage {
                coverage: CoverageRule::Modes {
                    require: Require::Any,
                    thresholds: vec![
                        ModeThreshold::time("car", 120.0),
                        ModeThreshold::time("walk", 200.0),
                    ],
                },
                levels: None,
            },
            4,
        ),
        Problem::with_facilities(Objective::MinimizeMaxImpedance { weighted: false }, 6),
    ];
    for problem in problems {
        let dense = solve(&request(
            demand.clone(),
            sites(m),
            vec![dense_layer("car", &car), dense_layer("walk", &walk)],
            problem.clone(),
        ))
        .unwrap();
        let sparse = solve(&request(
            demand.clone(),
            sites(m),
            vec![sparse_layer("car", &car), sparse_layer("walk", &walk)],
            problem,
        ))
        .unwrap();
        assert_eq!(json(&dense.solution), json(&sparse.solution));
    }
}

#[test]
fn unsorted_sparse_rows_are_accepted() {
    let sorted = CostMatrix::Sparse {
        offsets: vec![0, 2, 4],
        candidates: vec![0, 2, 1, 2],
        time_s: vec![5.0, 9.0, 4.0, 7.0],
        distance_m: None,
    };
    // Reversed rows, and a slower duplicate of one pair.
    let messy = CostMatrix::Sparse {
        offsets: vec![0, 3, 5],
        candidates: vec![2, 0, 2, 2, 1],
        time_s: vec![9.0, 5.0, 30.0, 7.0, 4.0],
        distance_m: None,
    };
    let run = |costs: CostMatrix| {
        solve(&request(
            vec![DemandPoint::default(); 2],
            sites(3),
            vec![ModeLayer {
                mode: "walk".into(),
                costs,
            }],
            p_median(1),
        ))
        .unwrap()
    };
    let (a, b) = (run(sorted), run(messy));
    assert_eq!(a.solution.chosen, vec![2]);
    assert_eq!(json(&a.solution), json(&b.solution));
}

fn medium(seed: u64) -> LocationAllocationRequest {
    let mut rng = Lcg(seed);
    let (n, m) = (600, 90);
    let times = random_times(&mut rng, n, m, 1.0, Some(450.0));
    let demand = weights(&mut rng, n);
    let mut request = request(
        demand,
        sites(m),
        vec![sparse_layer("car", &times)],
        p_median(12),
    );
    request.options = heuristic();
    request
}

#[test]
fn results_do_not_depend_on_threads() {
    let mut request = medium(11);
    request.problem.curve = Some(FacilityRange { min: 10, max: 14 });
    request.scenarios = vec![Scenario {
        name: "center".into(),
        weights: None,
        problem: Some(Problem::with_facilities(
            Objective::MinimizeMaxImpedance { weighted: false },
            12,
        )),
    }];
    let mut outputs = Vec::new();
    for threads in [1, 2, 7] {
        request.options.threads = Some(threads);
        let result = solve(&request).unwrap();
        outputs.push((json(&result.solution), json(&result.scenarios[0].solution)));
    }
    assert_eq!(outputs[0], outputs[1]);
    assert_eq!(outputs[0], outputs[2]);
    // And repeatable for the seed.
    request.options.threads = None;
    request.options.seed = 99;
    let a = solve(&request).unwrap();
    let b = solve(&request).unwrap();
    assert_eq!(json(&a.solution), json(&b.solution));
}

#[test]
fn medium_instances_have_small_gaps() {
    for seed in [3, 4, 5] {
        let request = medium(seed);
        let solution = solve(&request).unwrap().solution;
        assert_bound(&solution.objective);
        let gap = solution.objective.gap.unwrap();
        assert!(gap < 0.02, "seed {seed}: gap {gap}");
        assert_eq!(solution.chosen.len(), 12);
    }
}

#[test]
fn curves_are_monotone_and_consistent() {
    let mut rng = Lcg(21);
    let (n, m) = (30, 10);
    let times = random_times(&mut rng, n, m, 1.0, None);
    let demand = weights(&mut rng, n);
    let unserved = 2.0 * max_time(&times);
    let mut problem = p_median(3);
    problem.curve = Some(FacilityRange { min: 1, max: 6 });
    let result = solve(&request(
        demand.clone(),
        sites(m),
        vec![dense_layer("car", &times)],
        problem,
    ))
    .unwrap();
    let curve = &result.solution.curve;
    assert_eq!(curve.len(), 6);
    for (at, point) in curve.iter().enumerate() {
        assert_eq!(point.facilities, at + 1);
        assert_eq!(point.chosen.len(), at + 1);
        let (best, _) = brute(&subsets(m, at + 1), |set| {
            demand
                .iter()
                .zip(&times)
                .map(|(point, row)| point.weight * nearest(row, set, unserved, |time| time))
                .sum()
        });
        assert!(point.objective >= best - 1e-6);
        assert!(point.bound.unwrap() <= best + 1e-6 * best);
        // Small enough that the local search finds each optimum.
        assert!(point.objective <= best * 1.02, "p = {}", at + 1);
        if at > 0 {
            assert!(point.objective <= curve[at - 1].objective);
        }
    }
    assert_close(curve[2].objective, result.solution.objective.value);
    assert_eq!(curve[2].chosen, result.solution.chosen);

    // Coverage and center curves.
    for objective in [
        Objective::MaximizeCoverage {
            coverage: CoverageRule::Impedance { max: 200.0 },
            levels: None,
        },
        Objective::MaximizeMarketShare {
            decay: Decay::Exponential {
                rate: 0.01,
                cutoff: None,
            },
            outside_utility: 0.2,
        },
        Objective::MinimizeMaxImpedance { weighted: false },
    ] {
        let mut problem = Problem::with_facilities(objective, 2);
        problem.curve = Some(FacilityRange { min: 1, max: 5 });
        let solution = solve(&request(
            demand.clone(),
            sites(m),
            vec![dense_layer("car", &times)],
            problem,
        ))
        .unwrap()
        .solution;
        assert_eq!(solution.curve.len(), 5);
        for pair in solution.curve.windows(2) {
            match solution.objective.sense {
                Sense::Maximize => assert!(pair[1].objective >= pair[0].objective - 1e-9),
                Sense::Minimize => assert!(pair[1].objective <= pair[0].objective + 1e-9),
            }
        }
        assert_close(solution.curve[1].objective, solution.objective.value);
    }
}

#[test]
fn summary_statistics_add_up() {
    let mut rng = Lcg(8);
    let times = random_times(&mut rng, 50, 12, 1.0, Some(400.0));
    let demand = weights(&mut rng, 50);
    let mut request = request(
        demand.clone(),
        sites(12),
        vec![sparse_layer("car", &times)],
        p_median(3),
    );
    request.options.coverage_breaks = vec![100.0, 200.0, 400.0];
    let solution = solve(&request).unwrap().solution;
    let summary = &solution.summary;
    let total: f64 = demand.iter().map(|point| point.weight).sum();
    assert_close(summary.total_weight, total);
    assert_close(summary.served_weight + summary.unserved_weight, total);
    let by_site: f64 = solution.facilities.iter().map(|site| site.weight).sum();
    assert_close(by_site, summary.served_weight);
    assert_eq!(summary.coverage_curve.len(), 3);
    assert_close(
        summary.coverage_curve[2].share,
        summary.served_weight / total,
    );
    let within: f64 = solution
        .allocation
        .iter()
        .filter(|entry| entry.impedance.is_some_and(|impedance| impedance <= 200.0))
        .map(|entry| entry.weight)
        .sum();
    assert_close(summary.coverage_curve[1].share, within / total);
    assert!(
        summary
            .percentiles
            .windows(2)
            .all(|pair| pair[0].impedance <= pair[1].impedance)
    );
    assert_eq!(summary.percentiles.len(), 5);
    assert!((0.0..1.0).contains(&summary.gini.unwrap()));
    assert_close(summary.mode_split[0].share, 1.0);
    for entry in &solution.allocation {
        if let Some(site) = entry.facility {
            assert!(solution.chosen.contains(&site));
            assert_eq!(
                entry.time_s.map(|time| time as f32),
                times[entry.demand as usize][site as usize]
            );
        }
    }
    request.options.include_allocation = false;
    assert!(solve(&request).unwrap().solution.allocation.is_empty());
}

#[test]
fn requests_round_trip_and_reject_unknown_fields() {
    let text = r#"{
        "demand": [{"weight": 3}, {"id": "b", "segment": "no_car"}],
        "candidates": [{}, {"role": "required", "capacity": 10}, {"role": "competitor"}],
        "layers": [
            {"mode": "car", "costs": {"format": "dense", "time_s": [1, 2, 3, 4, null, 6]}},
            {"mode": "walk", "costs": {"format": "sparse", "offsets": [0, 1, 2],
                "candidates": [0, 1], "time_s": [9, 2]}}
        ],
        "combine": {
            "rule": {"type": "logsum", "scale": 0.1},
            "modes": [{"mode": "car", "penalty_s": 2, "excluded_segments": ["no_car"]}]
        },
        "problem": {
            "objective": {"type": "maximize_coverage", "coverage": {"type": "modes",
                "require": {"type": "any"},
                "thresholds": [{"mode": "walk", "max_time_s": 5}]}},
            "facilities": 2,
            "require_coverage": [{"type": "impedance", "max": 50}],
            "curve": {"min": 1, "max": 2}
        },
        "scenarios": [{"name": "median", "problem": {
            "objective": {"type": "minimize_impedance"}, "facilities": 1}}],
        "options": {"seed": 4, "threads": 2}
    }"#;
    let request: LocationAllocationRequest = serde_json::from_str(text).unwrap();
    let again: LocationAllocationRequest =
        serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();
    let result = solve(&again).unwrap();
    assert_eq!(result.solution.chosen, vec![0, 1]);
    assert_eq!(result.scenarios[0].solution.chosen, vec![1]);
    let value = serde_json::to_value(&result).unwrap();
    assert_eq!(value["solution"]["objective"]["name"], "covered_weight");
    assert_eq!(value["solution"]["status"], "optimal");
    let _: LocationAllocationResult = serde_json::from_value(value).unwrap();

    for broken in [
        text.replace("\"seed\": 4", "\"sede\": 4"),
        text.replace("\"facilities\": 2", "\"facilities\": 2, \"p\": 3"),
        text.replace("\"scale\": 0.1", "\"scale\": 0.1, \"theta\": 1"),
        text.replace("\"weight\": 3", "\"wieght\": 3"),
    ] {
        assert!(serde_json::from_str::<LocationAllocationRequest>(&broken).is_err());
    }
}
