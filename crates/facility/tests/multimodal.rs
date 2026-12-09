//! Mode fusion rules, availability, mode-specific coverage and required
//! coverage.

mod common;

use std::collections::BTreeMap;

use common::*;
use netweevil_facility::*;

/// Four demand points and three sites with hand-set times per mode.
fn layers() -> Vec<ModeLayer> {
    let grid = |values: [f32; 12]| -> Times {
        values
            .chunks(3)
            .map(|row| {
                row.iter()
                    .map(|&value| (value >= 0.0).then_some(value))
                    .collect()
            })
            .collect()
    };
    vec![
        dense_layer(
            "car",
            &grid([
                300.0, 600.0, 900.0, //
                600.0, 240.0, 700.0, //
                900.0, 500.0, 200.0, //
                400.0, 450.0, 480.0,
            ]),
        ),
        sparse_layer(
            "walk",
            &grid([
                500.0, -1.0, -1.0, //
                -1.0, 900.0, -1.0, //
                -1.0, -1.0, 250.0, //
                1500.0, 350.0, -1.0,
            ]),
        ),
    ]
}

fn base(problem: Problem) -> LocationAllocationRequest {
    request(
        vec![DemandPoint::weighted(10.0); 4],
        sites(3),
        layers(),
        problem,
    )
}

fn by_demand(solution: &Solution, demand: u32) -> Vec<&Allocation> {
    solution
        .allocation
        .iter()
        .filter(|entry| entry.demand == demand)
        .collect()
}

#[test]
fn best_takes_the_cheapest_mode() {
    let mut request = base(p_median(1));
    // Driving carries a parking penalty and counts 1.5 times.
    request.combine.modes = vec![ModeSpec {
        time_weight: 1.5,
        penalty_s: 120.0,
        ..ModeSpec::new("car")
    }];
    let result = solve(&request).unwrap();
    let solution = &result.solution;
    // Site 1: car 1020, car 480 (walk 900), car 870, walk 350.
    assert_eq!(solution.chosen, vec![1]);
    assert_close(
        solution.objective.value,
        10.0 * (1020.0 + 480.0 + 870.0 + 350.0),
    );
    let last = by_demand(solution, 3)[0];
    assert_eq!(result.modes[last.mode.unwrap() as usize], "walk");
    assert_eq!(last.time_s, Some(350.0));
    assert_eq!(last.impedance, Some(350.0));
    let first = by_demand(solution, 0)[0];
    assert_eq!(result.modes[first.mode.unwrap() as usize], "car");
    assert_eq!(first.time_s, Some(600.0));
    assert_eq!(first.impedance, Some(1020.0));
    let walk = &solution.summary.mode_split[1];
    assert_close(walk.share, 0.25);
    assert_eq!(walk.mean_time_s, Some(350.0));
}

#[test]
fn segments_without_a_mode_do_not_use_it() {
    let mut request = base(p_median(1));
    request.demand[0].segment = Some("no_car".into());
    request.demand[1].segment = Some("no_car".into());
    request.combine.modes = vec![ModeSpec {
        excluded_segments: vec!["no_car".into()],
        ..ModeSpec::new("car")
    }];
    request.problem = Problem::with_facilities(
        Objective::MinimizeImpedance {
            transform: ImpedanceTransform::Linear,
            unserved_impedance: Some(2000.0),
        },
        1,
    );
    let result = solve(&request).unwrap();
    // Site 0: 500 + 2000 + 900 + 400; site 1: 2000 + 900 + 500 + 350;
    // site 2: 2000 + 2000 + 200 + 480.
    assert_eq!(result.solution.chosen, vec![1]);
    assert_close(result.solution.objective.value, 10.0 * 3750.0);
    assert!(by_demand(&result.solution, 0)[0].facility.is_none());
    assert_eq!(by_demand(&result.solution, 1)[0].mode, Some(1));
    let no_car = result
        .solution
        .summary
        .segments
        .iter()
        .find(|segment| segment.segment.as_deref() == Some("no_car"))
        .unwrap();
    assert_close(no_car.served_weight, 10.0);
    assert_close(no_car.weight, 20.0);
}

#[test]
fn mode_cutoffs_drop_long_trips() {
    let mut request = base(p_median(3));
    request.combine.modes = vec![
        ModeSpec {
            cutoff_s: Some(250.0),
            ..ModeSpec::new("car")
        },
        ModeSpec {
            cutoff_s: Some(400.0),
            ..ModeSpec::new("walk")
        },
    ];
    let result = solve(&request).unwrap();
    // Demand 0 has no usable trip: car 300 and walk 500 both exceed.
    assert!(by_demand(&result.solution, 0)[0].facility.is_none());
    assert_close(result.solution.summary.unreachable_weight, 10.0);
    assert_eq!(by_demand(&result.solution, 1)[0].impedance, Some(240.0));
    assert_eq!(by_demand(&result.solution, 3)[0].impedance, Some(350.0));
}

#[test]
fn logsum_rewards_having_options() {
    let scale = 0.005f64;
    let mut request = base(p_median(1));
    request.combine.rule = CombineRule::Logsum { scale };
    let result = solve(&request).unwrap();
    let logsum = |costs: &[f64]| {
        -costs
            .iter()
            .map(|cost| (-scale * cost).exp())
            .sum::<f64>()
            .ln()
            / scale
    };
    let site: [f64; 3] = [
        logsum(&[300.0, 500.0]) + 600.0 + 900.0 + logsum(&[400.0, 1500.0]),
        600.0 + logsum(&[240.0, 900.0]) + 500.0 + logsum(&[450.0, 350.0]),
        900.0 + 700.0 + logsum(&[200.0, 250.0]) + 480.0,
    ];
    let best = (0..3).min_by(|&a, &b| site[a].total_cmp(&site[b])).unwrap();
    assert_eq!(result.solution.chosen, vec![best as u32]);
    let relative =
        (result.solution.objective.value - 10.0 * site[best]).abs() / (10.0 * site[best]);
    assert!(relative < 1e-5, "{relative}");
    // The mode split follows the logit probabilities.
    let walk_share: f64 = [(240.0, 900.0), (450.0, 350.0)]
        .iter()
        .map(|&(car, walk): &(f64, f64)| {
            let (car, walk) = ((-scale * car).exp(), (-scale * walk).exp());
            10.0 * walk / (car + walk)
        })
        .sum::<f64>();
    assert_eq!(best, 1);
    assert!((result.solution.summary.mode_split[1].weight - walk_share).abs() < 1e-4);
}

#[test]
fn shares_allocate_each_mode_class_on_its_own() {
    let mut request = base(p_median(2));
    request.combine.rule = CombineRule::Shares {
        shares: BTreeMap::from([("car".into(), 0.7), ("walk".into(), 0.3)]),
        segment_shares: BTreeMap::from([("no_car".into(), BTreeMap::from([("walk".into(), 1.0)]))]),
    };
    request.demand[3].segment = Some("no_car".into());
    request.demand[2].mode_shares = Some(BTreeMap::from([("car".into(), 1.0)]));
    request.problem = Problem::with_facilities(
        Objective::MinimizeImpedance {
            transform: ImpedanceTransform::Linear,
            unserved_impedance: Some(3000.0),
        },
        2,
    );
    let car = [
        [300.0, 600.0, 900.0],
        [600.0, 240.0, 700.0],
        [900.0, 500.0, 200.0],
        [400.0, 450.0, 480.0],
    ];
    let walk = [
        [500.0, 3000.0, 3000.0],
        [3000.0, 900.0, 3000.0],
        [3000.0, 3000.0, 250.0],
        [1500.0, 350.0, 3000.0],
    ];
    let shares = [(0.7, 0.3), (0.7, 0.3), (1.0, 0.0), (0.0, 1.0)];
    let (best, set) = brute(&subsets(3, 2), |set| {
        (0..4)
            .map(|row| {
                let near = |costs: &[f64; 3]| {
                    set.iter()
                        .map(|&site| costs[site as usize])
                        .fold(3000.0, f64::min)
                };
                10.0 * (shares[row].0 * near(&car[row]) + shares[row].1 * near(&walk[row]))
            })
            .sum()
    });
    let result = solve(&request).unwrap();
    let solution = &result.solution;
    assert_eq!(solution.chosen, set);
    assert_close(solution.objective.value, best);
    // Demand 0 has a car class and a walk class; demand 2 and 3 one each.
    assert_eq!(by_demand(solution, 0).len(), 2);
    assert_eq!(by_demand(solution, 2).len(), 1);
    assert_eq!(by_demand(solution, 3).len(), 1);
    assert_eq!(by_demand(solution, 3)[0].mode, Some(1));
    let walkers = by_demand(solution, 0)
        .into_iter()
        .find(|entry| entry.mode == Some(1))
        .unwrap();
    assert_close(walkers.weight, 3.0);
    assert_close(solution.summary.total_weight, 40.0);

    // Equity across the mode classes.
    request.problem.equity = Some(Equity {
        groups: EquityGroups::Mode,
        blend: 1.0,
    });
    let fair = solve(&request).unwrap();
    let (fair_best, _) = brute(&subsets(3, 2), |set| {
        let near = |costs: &[f64; 3]| {
            set.iter()
                .map(|&site| costs[site as usize])
                .fold(3000.0, f64::min)
        };
        let car_mean = (0..4)
            .map(|row| shares[row].0 * near(&car[row]))
            .sum::<f64>()
            / 2.4;
        let walk_mean = (0..4)
            .map(|row| shares[row].1 * near(&walk[row]))
            .sum::<f64>()
            / 1.6;
        car_mean.max(walk_mean)
    });
    assert_close(fair.solution.objective.value, fair_best);
}

fn clinic_rule(require: Require) -> CoverageRule {
    CoverageRule::Modes {
        require,
        thresholds: vec![
            ModeThreshold::time("car", 450.0),
            ModeThreshold::time("walk", 400.0),
        ],
    }
}

#[test]
fn coverage_by_any_or_all_modes() {
    // Covered pairs. any: car ≤ 450 or walk ≤ 400; all: both.
    // any:  d0 {0}, d1 {1}, d2 {2}, d3 {0, 1}
    // all:  d0 {},  d1 {},  d2 {2}, d3 {1}
    let cover = |require: Require, p: usize| {
        let problem = Problem::with_facilities(
            Objective::MaximizeCoverage {
                coverage: clinic_rule(require),
                levels: None,
            },
            p,
        );
        solve(&base(problem)).unwrap().solution
    };
    let any = cover(Require::Any, 2);
    assert_close(any.objective.value, 30.0);
    let all = cover(Require::All, 2);
    assert_eq!(all.chosen, vec![1, 2]);
    assert_close(all.objective.value, 20.0);
    assert_eq!(by_demand(&all, 3)[0].covered, Some(true));
    assert_eq!(by_demand(&all, 0)[0].covered, Some(false));
    let two = cover(Require::AtLeast { count: 2 }, 1);
    assert_close(two.objective.value, 10.0);

    // A segment without a car is covered by `all` through walking alone.
    let mut request = base(Problem::with_facilities(
        Objective::MaximizeCoverage {
            coverage: clinic_rule(Require::All),
            levels: None,
        },
        1,
    ));
    request.demand[3].segment = Some("no_car".into());
    request.combine.modes = vec![ModeSpec {
        excluded_segments: vec!["no_car".into()],
        ..ModeSpec::new("car")
    }];
    let result = solve(&request).unwrap();
    assert_close(result.solution.objective.value, 10.0);
    assert_eq!(result.solution.summary.covered_weight, Some(10.0));
}

#[test]
fn shares_cover_each_class_by_its_own_mode() {
    let mut request = base(Problem::with_facilities(
        Objective::MaximizeCoverage {
            coverage: clinic_rule(Require::Any),
            levels: None,
        },
        1,
    ));
    request.combine.rule = CombineRule::Shares {
        shares: BTreeMap::from([("car".into(), 0.6), ("walk".into(), 0.4)]),
        segment_shares: BTreeMap::new(),
    };
    // Car ≤ 450: site 0 {d0, d3}, site 1 {d1, d3}, site 2 {d2}.
    // Walk ≤ 400: site 0 {}, site 1 {d3}, site 2 {d2}.
    let solution = solve(&request).unwrap().solution;
    assert_eq!(solution.chosen, vec![1]);
    assert_close(solution.objective.value, 6.0 + 6.0 + 4.0);
    let walkers = by_demand(&solution, 3)
        .into_iter()
        .find(|entry| entry.mode == Some(1))
        .unwrap();
    assert_eq!(walkers.covered, Some(true));
    let far = by_demand(&solution, 1)
        .into_iter()
        .find(|entry| entry.mode == Some(1))
        .unwrap();
    assert_eq!(far.covered, Some(false));
    assert_eq!(far.time_s, Some(900.0));
}

#[test]
fn required_coverage_comes_first() {
    // Maximize walking coverage, but nobody may drive more than 500 s.
    let walk = CoverageRule::Modes {
        require: Require::Any,
        thresholds: vec![ModeThreshold::time("walk", 500.0)],
    };
    let drive = CoverageRule::Modes {
        require: Require::Any,
        thresholds: vec![ModeThreshold::time("car", 500.0)],
    };
    let mut problem = Problem::with_facilities(
        Objective::MaximizeCoverage {
            coverage: walk,
            levels: None,
        },
        2,
    );
    // Walk coverage: site 0 {d0}, site 1 {d3}, site 2 {d2}.
    // Car ≤ 500: site 0 {d0, d3}, site 1 {d1, d2, d3}, site 2 {d2, d3}.
    // Only {0, 1} drives everyone within 500 s.
    let free = solve(&base(problem.clone())).unwrap().solution;
    assert_close(free.objective.value, 20.0);
    problem.require_coverage = vec![drive.clone()];
    let bound = solve(&base(problem.clone())).unwrap().solution;
    assert_eq!(bound.chosen, vec![0, 1]);
    assert_eq!(bound.status, SolveStatus::Optimal);
    assert_close(bound.objective.value, 20.0);
    assert_eq!(bound.summary.required_coverage_violations, vec![0.0]);
    assert_bound(&bound.objective);

    // With one facility the requirement cannot hold.
    problem.facilities = Some(1);
    let short = solve(&base(problem)).unwrap().solution;
    assert_eq!(short.status, SolveStatus::Infeasible);
    assert_eq!(short.chosen, vec![1]);
    assert_close(short.summary.required_coverage_violations[0], 10.0);
}

#[test]
fn required_coverage_matches_brute_force() {
    for seed in 1..7u64 {
        let mut rng = Lcg(seed);
        let (n, m) = (20, 9);
        let demand_at: Vec<(f64, f64)> = (0..n).map(|_| (rng.unit(), rng.unit())).collect();
        let sites_at: Vec<(f64, f64)> = (0..m).map(|_| (rng.unit(), rng.unit())).collect();
        let car = times_between(&demand_at, &sites_at, 4.0, None);
        let walk = times_between(&demand_at, &sites_at, 1.0, Some(600.0));
        let demand = weights(&mut rng, n);
        let (walk_limit, car_limit) = (300.0, 160.0);
        let sets = subsets(m, 4);
        let drives = |set: &[u32]| {
            car.iter()
                .all(|row| nearest(row, set, f64::INFINITY, |time| time) <= car_limit)
        };
        let walkers = |set: &[u32]| -> f64 {
            demand
                .iter()
                .zip(&walk)
                .filter(|(_, row)| nearest(row, set, f64::INFINITY, |time| time) <= walk_limit)
                .map(|(point, _)| point.weight)
                .sum()
        };
        let feasible = sets.iter().any(|set| drives(set));
        let (best, _) = brute(&sets, |set| {
            if feasible && !drives(set) {
                f64::INFINITY
            } else {
                -walkers(set)
            }
        });
        let mut problem = Problem::with_facilities(
            Objective::MaximizeCoverage {
                coverage: CoverageRule::Modes {
                    require: Require::Any,
                    thresholds: vec![ModeThreshold::time("walk", walk_limit)],
                },
                levels: None,
            },
            4,
        );
        problem.require_coverage = vec![CoverageRule::Modes {
            require: Require::Any,
            thresholds: vec![ModeThreshold::time("car", car_limit)],
        }];
        let result = solve(&request(
            demand.clone(),
            sites(m),
            vec![dense_layer("car", &car), sparse_layer("walk", &walk)],
            problem,
        ))
        .unwrap();
        if feasible {
            assert_eq!(result.solution.status, SolveStatus::Optimal, "seed {seed}");
            assert_close(result.solution.objective.value, -best);
            assert!(drives(&result.solution.chosen));
        } else {
            assert_eq!(result.solution.status, SolveStatus::Infeasible);
        }
    }
}

#[test]
fn distance_weights_and_limits() {
    let mut walk = SparseCosts::with_distance();
    walk.push_row_with_distance([(0, 100.0, 150.0), (1, 200.0, 900.0)]);
    walk.push_row_with_distance([(0, 300.0, 400.0), (1, 100.0, 120.0)]);
    let mut request = request(
        vec![DemandPoint::default(); 2],
        sites(2),
        vec![ModeLayer {
            mode: "walk".into(),
            costs: walk.finish(),
        }],
        p_median(1),
    );
    request.combine.modes = vec![ModeSpec {
        distance_weight: 0.5,
        max_distance_m: Some(500.0),
        ..ModeSpec::new("walk")
    }];
    let result = solve(&request).unwrap();
    // Site 0: 100 + 75 and 300 + 200; site 1 is too far for demand 0.
    assert_eq!(result.solution.chosen, vec![0]);
    assert_close(result.solution.objective.value, 675.0);
    assert_eq!(result.solution.allocation[1].distance_m, Some(400.0));
}

#[test]
fn invalid_requests_are_rejected() {
    let mut bad = base(p_median(1));
    bad.combine.modes = vec![ModeSpec::new("bicycle")];
    assert!(solve(&bad).is_err());
    let mut bad = base(p_median(1));
    bad.demand[0].weight = -1.0;
    assert!(solve(&bad).is_err());
    let mut bad = base(p_median(1));
    bad.problem.facilities = None;
    assert!(solve(&bad).is_err());
    let mut bad = base(p_median(1));
    bad.candidates[0].role = SiteRole::Required;
    bad.candidates[1].role = SiteRole::Required;
    assert!(solve(&bad).is_err());
    let mut bad = base(p_median(1));
    bad.layers
        .push(dense_layer("car", &vec![vec![Some(1.0); 3]; 4]));
    assert!(solve(&bad).is_err());
    let mut bad = base(p_median(1));
    bad.combine.modes = vec![ModeSpec {
        distance_weight: 1.0,
        ..ModeSpec::new("car")
    }];
    assert!(solve(&bad).is_err());
}
