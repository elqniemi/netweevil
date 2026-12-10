//! Every problem type against exhaustive search on small random instances.

mod common;

use common::*;
use netweevil_facility::*;

const SEEDS: std::ops::Range<u64> = 1..9;

fn instance(seed: u64, cutoff: Option<f32>) -> (Lcg, usize, usize, Times, Vec<DemandPoint>) {
    let mut rng = Lcg(seed);
    let n = 12 + rng.below(14);
    let m = 7 + rng.below(4);
    let times = random_times(&mut rng, n, m, 1.0, cutoff);
    let demand = weights(&mut rng, n);
    (rng, n, m, times, demand)
}

fn layer(seed: u64, times: &Times) -> ModeLayer {
    if seed.is_multiple_of(2) {
        sparse_layer("car", times)
    } else {
        dense_layer("car", times)
    }
}

#[test]
fn p_median_is_optimal() {
    for seed in SEEDS {
        let cutoff = (seed % 3 == 0).then_some(450.0);
        let (mut rng, _, m, times, demand) = instance(seed, cutoff);
        let p = 2 + rng.below(3);
        let mut candidates = sites(m);
        let required = (seed % 4 == 1).then(|| rng.below(m) as u32);
        if let Some(site) = required {
            candidates[site as usize].role = SiteRole::Required;
        }
        let unserved = 2.0 * max_time(&times);
        let (best, _) = brute(&subsets(m, p), |set| {
            if required.is_some_and(|site| !set.contains(&site)) {
                return f64::INFINITY;
            }
            demand
                .iter()
                .zip(&times)
                .map(|(point, row)| point.weight * nearest(row, set, unserved, |time| time))
                .sum()
        });
        let result = solve(&request(
            demand.clone(),
            candidates,
            vec![layer(seed, &times)],
            p_median(p),
        ))
        .unwrap();
        let solution = &result.solution;
        assert_close(solution.objective.value, best);
        assert_eq!(solution.status, SolveStatus::Optimal, "seed {seed}");
        assert_close(solution.objective.bound.unwrap(), best);
        assert_eq!(solution.chosen.len(), p);
        if let Some(site) = required {
            assert!(solution.chosen.contains(&site));
        }
        // The allocation adds up to the objective.
        let total: f64 = solution
            .allocation
            .iter()
            .map(|entry| entry.weight * entry.impedance.unwrap_or(unserved))
            .sum();
        assert_close(total, best);
    }
}

#[test]
fn transformed_p_median_is_optimal() {
    for seed in SEEDS {
        let (_, _, m, times, demand) = instance(seed, None);
        let unserved = 2.0 * max_time(&times);
        for transform in [
            ImpedanceTransform::Power { exponent: 2.0 },
            ImpedanceTransform::Exponential { rate: 0.002 },
        ] {
            let (best, _) = brute(&subsets(m, 3), |set| {
                demand
                    .iter()
                    .zip(&times)
                    .map(|(point, row)| {
                        point.weight
                            * nearest(row, set, transform.apply(unserved), |time| {
                                transform.apply(time)
                            })
                    })
                    .sum()
            });
            let problem = Problem::with_facilities(
                Objective::MinimizeImpedance {
                    transform,
                    unserved_impedance: None,
                },
                3,
            );
            let result = solve(&request(
                demand.clone(),
                sites(m),
                vec![layer(seed, &times)],
                problem,
            ))
            .unwrap();
            let relative = (result.solution.objective.value - best).abs() / best;
            assert!(relative < 1e-5, "seed {seed}: {relative}");
            assert_eq!(result.solution.status, SolveStatus::Optimal);
        }
    }
}

#[test]
fn max_coverage_is_optimal() {
    for seed in SEEDS {
        let (mut rng, _, m, times, demand) = instance(seed, None);
        let p = 2 + rng.below(2);
        let limit = 250.0;
        let (best, _) = brute(&subsets(m, p), |set| {
            -demand
                .iter()
                .zip(&times)
                .filter(|(_, row)| nearest(row, set, f64::INFINITY, |time| time) <= limit)
                .map(|(point, _)| point.weight)
                .sum::<f64>()
        });
        let problem = Problem::with_facilities(
            Objective::MaximizeCoverage {
                coverage: CoverageRule::Impedance { max: limit },
                levels: None,
            },
            p,
        );
        let result = solve(&request(
            demand.clone(),
            sites(m),
            vec![layer(seed, &times)],
            problem,
        ))
        .unwrap();
        let solution = &result.solution;
        assert_close(solution.objective.value, -best);
        assert_eq!(solution.status, SolveStatus::Optimal);
        assert_close(solution.summary.covered_weight.unwrap(), -best);
        assert_bound(&solution.objective);
    }
}

#[test]
fn backup_coverage_is_optimal() {
    for seed in SEEDS {
        let (_, _, m, times, demand) = instance(seed, None);
        let limit = 350.0;
        for levels in [vec![0.7, 0.3], vec![0.0, 1.0]] {
            let (best, _) = brute(&subsets(m, 3), |set| {
                -demand
                    .iter()
                    .zip(&times)
                    .map(|(point, row)| {
                        let count = set
                            .iter()
                            .filter(|&&site| {
                                row[site as usize].is_some_and(|time| time as f64 <= limit)
                            })
                            .count();
                        point.weight * levels.iter().take(count).sum::<f64>()
                    })
                    .sum::<f64>()
            });
            let problem = Problem::with_facilities(
                Objective::MaximizeCoverage {
                    coverage: CoverageRule::Impedance { max: limit },
                    levels: Some(levels.clone()),
                },
                3,
            );
            let result = solve(&request(
                demand.clone(),
                sites(m),
                vec![layer(seed, &times)],
                problem,
            ))
            .unwrap();
            assert_close(result.solution.objective.value, -best);
            assert_eq!(result.solution.status, SolveStatus::Optimal);
            assert_bound(&result.solution.objective);
        }
    }
}

#[test]
fn attendance_is_optimal() {
    for seed in SEEDS {
        let (_, _, m, times, demand) = instance(seed, None);
        for decay in [
            Decay::Linear { cutoff: 500.0 },
            Decay::Exponential {
                rate: 0.005,
                cutoff: None,
            },
            Decay::Power {
                exponent: 1.5,
                min_impedance: 60.0,
                cutoff: Some(600.0),
            },
            Decay::Gaussian {
                sigma: 200.0,
                cutoff: None,
            },
        ] {
            let (best, _) = brute(&subsets(m, 3), |set| {
                -demand
                    .iter()
                    .zip(&times)
                    .map(|(point, row)| {
                        point.weight
                            * set
                                .iter()
                                .filter_map(|&site| row[site as usize])
                                .map(|time| decay.apply(time as f64))
                                .fold(0.0, f64::max)
                    })
                    .sum::<f64>()
            });
            let problem = Problem::with_facilities(Objective::MaximizeAttendance { decay }, 3);
            let result = solve(&request(
                demand.clone(),
                sites(m),
                vec![layer(seed, &times)],
                problem,
            ))
            .unwrap();
            let relative = (result.solution.objective.value + best).abs() / -best;
            assert!(relative < 1e-5, "seed {seed} {decay:?}: {relative}");
            assert_eq!(result.solution.status, SolveStatus::Optimal);
        }
    }
}

#[test]
fn p_center_is_optimal() {
    for seed in SEEDS {
        let (mut rng, _, m, times, demand) = instance(seed, None);
        let p = 2 + rng.below(3);
        for weighted in [false, true] {
            let (best, _) = brute(&subsets(m, p), |set| {
                demand
                    .iter()
                    .zip(&times)
                    .map(|(point, row)| {
                        let scale = if weighted { point.weight } else { 1.0 };
                        scale * nearest(row, set, f64::INFINITY, |time| time)
                    })
                    .fold(0.0, f64::max)
            });
            let problem = Problem::with_facilities(Objective::MinimizeMaxImpedance { weighted }, p);
            let result = solve(&request(
                demand.clone(),
                sites(m),
                vec![layer(seed, &times)],
                problem,
            ))
            .unwrap();
            let solution = &result.solution;
            assert_close(solution.objective.value, best);
            assert_eq!(solution.status, SolveStatus::Optimal, "seed {seed}");
            assert_eq!(solution.chosen.len(), p);
            if !weighted {
                assert_close(solution.summary.max_impedance.unwrap(), best);
            }
        }
    }
}

fn huff_value(
    demand: &[DemandPoint],
    times: &Times,
    candidates: &[CandidateSite],
    decay: &Decay,
    outside: f64,
    set: &[u32],
) -> f64 {
    demand
        .iter()
        .zip(times)
        .map(|(point, row)| {
            let utility = |site: usize| {
                row[site].map_or(0.0, |time| {
                    (candidates[site].attractiveness * decay.apply(time as f64)) as f32 as f64
                })
            };
            let own: f64 = set.iter().map(|&site| utility(site as usize)).sum();
            let rivals: f64 = (0..candidates.len())
                .filter(|&site| candidates[site].role == SiteRole::Competitor)
                .map(utility)
                .sum();
            if own > 0.0 {
                point.weight * own / (own + rivals + outside)
            } else {
                0.0
            }
        })
        .sum()
}

fn huff_sites(rng: &mut Lcg, m: usize) -> (Vec<CandidateSite>, Vec<u32>) {
    let mut candidates = sites(m);
    for site in candidates.iter_mut() {
        site.attractiveness = 1.0 + rng.below(4) as f64;
    }
    candidates[0].role = SiteRole::Competitor;
    candidates[1].role = SiteRole::Competitor;
    (candidates, (2..m as u32).collect())
}

#[test]
fn market_share_is_optimal() {
    let decay = Decay::Power {
        exponent: 2.0,
        min_impedance: 30.0,
        cutoff: None,
    };
    for seed in SEEDS {
        let (mut rng, _, m, times, demand) = instance(seed, None);
        let (candidates, free) = huff_sites(&mut rng, m);
        let choices: Vec<Vec<u32>> = subsets(free.len(), 3)
            .into_iter()
            .map(|set| set.iter().map(|&at| free[at as usize]).collect())
            .collect();
        let (best, _) = brute(&choices, |set| {
            -huff_value(&demand, &times, &candidates, &decay, 0.01, set)
        });
        let problem = Problem::with_facilities(
            Objective::MaximizeMarketShare {
                decay,
                outside_utility: 0.01,
            },
            3,
        );
        let result = solve(&request(
            demand.clone(),
            candidates,
            vec![layer(seed, &times)],
            problem,
        ))
        .unwrap();
        let solution = &result.solution;
        let relative = (solution.objective.value + best).abs() / -best;
        assert!(relative < 1e-5, "seed {seed}: {relative}");
        assert_eq!(solution.status, SolveStatus::Optimal);
        // Facility shares add up to the captured weight.
        let by_site: f64 = solution.facilities.iter().map(|site| site.weight).sum();
        assert!((by_site - solution.objective.value).abs() < 1e-6 * by_site);
        assert!(
            (solution.summary.captured_weight.unwrap() - solution.objective.value).abs()
                < 1e-6 * by_site
        );
    }
}

#[test]
fn target_market_share_is_minimal() {
    let decay = Decay::Exponential {
        rate: 0.004,
        cutoff: None,
    };
    for seed in SEEDS {
        let (mut rng, _, m, times, demand) = instance(seed, None);
        let (candidates, free) = huff_sites(&mut rng, m);
        let total: f64 = demand.iter().map(|point| point.weight).sum();
        let share = 0.45;
        let needed = (1..=free.len()).find(|&size| {
            subsets(free.len(), size).into_iter().any(|set| {
                let set: Vec<u32> = set.iter().map(|&at| free[at as usize]).collect();
                huff_value(&demand, &times, &candidates, &decay, 0.0, &set)
                    >= share * total * (1.0 - 1e-6)
            })
        });
        let problem = Problem::new(Objective::MinimizeFacilities {
            target: Target::MarketShare {
                share,
                decay,
                outside_utility: 0.0,
            },
        });
        let result = solve(&request(
            demand.clone(),
            candidates,
            vec![layer(seed, &times)],
            problem,
        ))
        .unwrap();
        let solution = &result.solution;
        match needed {
            Some(needed) => {
                assert_eq!(solution.objective.value, needed as f64, "seed {seed}");
                assert_eq!(solution.chosen.len(), needed);
                assert!(solution.summary.captured_weight.unwrap() >= share * total * 0.9999);
                assert!(solution.objective.bound.unwrap() <= needed as f64);
            }
            None => assert_eq!(solution.status, SolveStatus::Infeasible),
        }
    }
}

#[test]
fn fixed_charge_location_is_optimal() {
    for seed in SEEDS {
        let (mut rng, _, m, times, demand) = instance(seed, None);
        let mut candidates = sites(m);
        for site in candidates.iter_mut() {
            site.fixed_cost = 2000.0 + 500.0 * rng.below(8) as f64;
        }
        let unserved = 2.0 * max_time(&times);
        let rate = 1.5;
        let (best, best_set) = brute(&subsets_up_to(m, m), |set| {
            set.iter()
                .map(|&site| candidates[site as usize].fixed_cost)
                .sum::<f64>()
                + rate
                    * demand
                        .iter()
                        .zip(&times)
                        .map(|(point, row)| point.weight * nearest(row, set, unserved, |time| time))
                        .sum::<f64>()
        });
        let problem = Problem::new(Objective::MinimizeCost {
            impedance_cost: rate,
            transform: ImpedanceTransform::Linear,
            unserved_impedance: None,
        });
        let result = solve(&request(
            demand.clone(),
            candidates,
            vec![layer(seed, &times)],
            problem,
        ))
        .unwrap();
        assert_close(result.solution.objective.value, best);
        assert_eq!(result.solution.chosen.len(), best_set.len());
        assert_eq!(result.solution.status, SolveStatus::Optimal);
    }
}

#[test]
fn budget_limits_the_choice() {
    for seed in SEEDS {
        let (mut rng, _, m, times, demand) = instance(seed, None);
        let mut candidates = sites(m);
        for site in candidates.iter_mut() {
            site.fixed_cost = 1.0 + rng.below(5) as f64;
        }
        let budget = 7.0;
        let unserved = 2.0 * max_time(&times);
        let (best, _) = brute(&subsets_up_to(m, m), |set| {
            let spent: f64 = set
                .iter()
                .map(|&site| candidates[site as usize].fixed_cost)
                .sum();
            if spent > budget {
                return f64::INFINITY;
            }
            demand
                .iter()
                .zip(&times)
                .map(|(point, row)| point.weight * nearest(row, set, unserved, |time| time))
                .sum()
        });
        let mut problem = Problem::new(Objective::MinimizeImpedance {
            transform: ImpedanceTransform::Linear,
            unserved_impedance: None,
        });
        problem.budget = Some(budget);
        let result = solve(&request(
            demand.clone(),
            candidates.clone(),
            vec![layer(seed, &times)],
            problem,
        ))
        .unwrap();
        let solution = &result.solution;
        assert_close(solution.objective.value, best);
        assert_eq!(solution.status, SolveStatus::Optimal);
        let spent: f64 = solution
            .chosen
            .iter()
            .map(|&site| candidates[site as usize].fixed_cost)
            .sum();
        assert!(spent <= budget);
    }
}

/// Cheapest splittable allocation by successive shortest paths
/// (Bellman-Ford) on the explicit bipartite network.
fn reference_transport(
    demand: &[DemandPoint],
    times: &Times,
    capacity: &[f64],
    set: &[u32],
    unserved: f64,
) -> f64 {
    let n = demand.len();
    let nodes = n + set.len() + 2;
    let (source, sink) = (nodes - 2, nodes - 1);
    // (from, to, capacity, cost); reverse arcs follow at index ^ 1.
    let mut arcs: Vec<(usize, usize, f64, f64)> = Vec::new();
    let mut add = |from: usize, to: usize, room: f64, cost: f64| {
        arcs.push((from, to, room, cost));
        arcs.push((to, from, 0.0, -cost));
    };
    for (row, point) in demand.iter().enumerate() {
        add(source, row, point.weight, 0.0);
        add(row, sink, f64::INFINITY, unserved);
        for (slot, &site) in set.iter().enumerate() {
            if let Some(time) = times[row][site as usize] {
                add(row, n + slot, f64::INFINITY, time as f64);
            }
        }
    }
    for (slot, &site) in set.iter().enumerate() {
        add(n + slot, sink, capacity[site as usize], 0.0);
    }
    let mut total = 0.0;
    loop {
        let mut dist = vec![f64::INFINITY; nodes];
        let mut via = vec![usize::MAX; nodes];
        dist[source] = 0.0;
        for _ in 0..nodes {
            let mut changed = false;
            for (index, &(from, to, room, cost)) in arcs.iter().enumerate() {
                if room > 1e-9 && dist[from] + cost < dist[to] - 1e-9 {
                    dist[to] = dist[from] + cost;
                    via[to] = index;
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        if dist[sink].is_infinite() {
            return total;
        }
        let mut amount = f64::INFINITY;
        let mut node = sink;
        while node != source {
            amount = amount.min(arcs[via[node]].2);
            node = arcs[via[node]].0;
        }
        let mut node = sink;
        while node != source {
            let index = via[node];
            arcs[index].2 -= amount;
            arcs[index ^ 1].2 += amount;
            node = arcs[index].0;
        }
        total += amount * dist[sink];
    }
}

#[test]
fn capacitated_p_median_is_optimal() {
    for seed in SEEDS {
        let cutoff = (seed % 2 == 0).then_some(600.0);
        let (mut rng, _, m, times, demand) = instance(seed, cutoff);
        let total: f64 = demand.iter().map(|point| point.weight).sum();
        let p = 3;
        let mut candidates = sites(m);
        for site in candidates.iter_mut() {
            // Tight: three average sites hold a little over the demand,
            // on some seeds less than all of it.
            site.capacity = Some((total * (0.25 + 0.2 * rng.unit())).round());
        }
        let capacity: Vec<f64> = candidates
            .iter()
            .map(|site| site.capacity.unwrap())
            .collect();
        let unserved = 2.0 * max_time(&times);
        let (best, _) = brute(&subsets(m, p), |set| {
            reference_transport(&demand, &times, &capacity, set, unserved)
        });
        let mut problem = p_median(p);
        problem.capacitated = true;
        let result = solve(&request(
            demand.clone(),
            candidates,
            vec![layer(seed, &times)],
            problem,
        ))
        .unwrap();
        let solution = &result.solution;
        assert_close(solution.objective.value, best);
        assert_eq!(solution.status, SolveStatus::Optimal, "seed {seed}");
        assert_bound(&solution.objective);
        // Loads respect capacities and every demand point is accounted for.
        for site in &solution.facilities {
            assert!(site.weight <= site.capacity.unwrap() + 1e-6, "{site:?}");
        }
        let mut allocated = vec![0.0; demand.len()];
        for entry in &solution.allocation {
            allocated[entry.demand as usize] += entry.weight;
        }
        for (point, got) in demand.iter().zip(&allocated) {
            assert_close(point.weight, *got);
        }
        // The chosen set's allocation is itself the cheapest one.
        let cheapest = reference_transport(&demand, &times, &capacity, &solution.chosen, unserved);
        assert_close(solution.objective.value, cheapest);
    }
}

#[test]
fn capacitated_fixed_charge_location_is_optimal() {
    for seed in SEEDS {
        let (mut rng, _, m, times, demand) = instance(seed, None);
        let total: f64 = demand.iter().map(|point| point.weight).sum();
        let mut candidates = sites(m);
        for site in candidates.iter_mut() {
            site.fixed_cost = 20.0 + 5.0 * rng.below(8) as f64;
            site.capacity = Some((total * (0.25 + 0.2 * rng.unit())).round());
        }
        let capacity: Vec<f64> = candidates
            .iter()
            .map(|site| site.capacity.unwrap())
            .collect();
        let unserved = 2.0 * max_time(&times);
        // Far from 1, so weights in the wrong unit would show.
        let rate = 0.01;
        let cost_of = |set: &[u32]| {
            set.iter()
                .map(|&site| candidates[site as usize].fixed_cost)
                .sum::<f64>()
                + rate * reference_transport(&demand, &times, &capacity, set, unserved)
        };
        let (best, _) = brute(&subsets_up_to(m, m), cost_of);
        let mut problem = Problem::new(Objective::MinimizeCost {
            impedance_cost: rate,
            transform: ImpedanceTransform::Linear,
            unserved_impedance: None,
        });
        problem.capacitated = true;
        let result = solve(&request(
            demand.clone(),
            candidates.clone(),
            vec![layer(seed, &times)],
            problem,
        ))
        .unwrap();
        let solution = &result.solution;
        assert_close(solution.objective.value, best);
        assert_close(solution.objective.value, cost_of(&solution.chosen));
        // Loads are in demand weight: within capacity, and every demand
        // point is accounted for.
        for site in &solution.facilities {
            assert!(site.weight <= site.capacity.unwrap() + 1e-6, "{site:?}");
        }
        let mut allocated = vec![0.0; demand.len()];
        for entry in &solution.allocation {
            allocated[entry.demand as usize] += entry.weight;
        }
        for (point, got) in demand.iter().zip(&allocated) {
            assert_close(point.weight, *got);
        }
    }
}

#[test]
fn capacitated_coverage_is_optimal() {
    for seed in SEEDS {
        let (mut rng, _, m, times, demand) = instance(seed, None);
        let total: f64 = demand.iter().map(|point| point.weight).sum();
        let mut candidates = sites(m);
        for site in candidates.iter_mut() {
            site.capacity = Some((total * (0.1 + 0.2 * rng.unit())).round());
        }
        let capacity: Vec<f64> = candidates
            .iter()
            .map(|site| site.capacity.unwrap())
            .collect();
        let limit = 300.0f32;
        // Coverage as a transport: covered pairs cost 0, unserved costs 1.
        let covered: Times = times
            .iter()
            .map(|row| {
                row.iter()
                    .map(|time| time.filter(|time| *time <= limit).map(|_| 0.0))
                    .collect()
            })
            .collect();
        let (best, _) = brute(&subsets(m, 3), |set| {
            reference_transport(&demand, &covered, &capacity, set, 1.0)
        });
        let mut problem = Problem::with_facilities(
            Objective::MaximizeCoverage {
                coverage: CoverageRule::Impedance { max: limit as f64 },
                levels: None,
            },
            3,
        );
        problem.capacitated = true;
        let result = solve(&request(
            demand.clone(),
            candidates,
            vec![layer(seed, &times)],
            problem,
        ))
        .unwrap();
        assert_close(result.solution.objective.value, total - best);
        assert_eq!(result.solution.status, SolveStatus::Optimal);
        assert_close(
            result.solution.summary.covered_weight.unwrap(),
            total - best,
        );
    }
}

#[test]
fn fewest_facilities_for_coverage() {
    for seed in SEEDS {
        let (_, _, m, times, demand) = instance(seed, None);
        let total: f64 = demand.iter().map(|point| point.weight).sum();
        let limit = 300.0;
        for share in [1.0, 0.8] {
            let needed = (1..=m).find(|&size| {
                subsets(m, size).iter().any(|set| {
                    let covered: f64 = demand
                        .iter()
                        .zip(&times)
                        .filter(|(_, row)| nearest(row, set, f64::INFINITY, |time| time) <= limit)
                        .map(|(point, _)| point.weight)
                        .sum();
                    covered >= share * total - 1e-9
                })
            });
            let problem = Problem::new(Objective::MinimizeFacilities {
                target: Target::Coverage {
                    coverage: CoverageRule::Impedance { max: limit },
                    share,
                },
            });
            let result = solve(&request(
                demand.clone(),
                sites(m),
                vec![layer(seed, &times)],
                problem,
            ))
            .unwrap();
            let solution = &result.solution;
            match needed {
                Some(needed) => {
                    assert_eq!(solution.objective.value, needed as f64, "seed {seed}");
                    assert_eq!(solution.chosen.len(), needed);
                    assert_eq!(solution.status, SolveStatus::Optimal);
                    assert!(solution.summary.covered_weight.unwrap() >= share * total - 1e-6);
                }
                None => assert_eq!(solution.status, SolveStatus::Infeasible),
            }
        }
    }
}

#[test]
fn fewest_facilities_for_mean_impedance() {
    for seed in SEEDS {
        let (_, _, m, times, demand) = instance(seed, None);
        let total: f64 = demand.iter().map(|point| point.weight).sum();
        let unserved = 2.0 * max_time(&times);
        let max = 260.0;
        let needed = (1..=m).find(|&size| {
            subsets(m, size).iter().any(|set| {
                demand
                    .iter()
                    .zip(&times)
                    .map(|(point, row)| point.weight * nearest(row, set, unserved, |time| time))
                    .sum::<f64>()
                    <= max * total
            })
        });
        let problem = Problem::new(Objective::MinimizeFacilities {
            target: Target::MeanImpedance {
                max,
                unserved_impedance: None,
            },
        });
        let result = solve(&request(
            demand.clone(),
            sites(m),
            vec![layer(seed, &times)],
            problem,
        ))
        .unwrap();
        let solution = &result.solution;
        match needed {
            Some(needed) => {
                assert_eq!(solution.objective.value, needed as f64);
                assert!(solution.summary.mean_impedance.unwrap() <= max + 1e-6);
                assert_eq!(solution.status, SolveStatus::Optimal);
            }
            None => assert_eq!(solution.status, SolveStatus::Infeasible),
        }
    }
}

#[test]
fn equity_minimizes_the_worst_segment() {
    for seed in SEEDS {
        let (mut rng, _, m, times, mut demand) = instance(seed, None);
        for point in demand.iter_mut() {
            point.segment = Some(["north", "south", "east"][rng.below(3)].to_owned());
        }
        let unserved = 2.0 * max_time(&times);
        for blend in [1.0, 0.5] {
            let (best, _) = brute(&subsets(m, 3), |set| {
                let mut sums = std::collections::BTreeMap::new();
                let (mut all, mut all_weight) = (0.0, 0.0);
                for (point, row) in demand.iter().zip(&times) {
                    let cost = point.weight * nearest(row, set, unserved, |time| time);
                    let entry = sums.entry(point.segment.clone()).or_insert((0.0, 0.0));
                    entry.0 += cost;
                    entry.1 += point.weight;
                    all += cost;
                    all_weight += point.weight;
                }
                let worst = sums
                    .values()
                    .map(|(cost, weight)| cost / weight)
                    .fold(0.0, f64::max);
                (1.0 - blend) * all / all_weight + blend * worst
            });
            let mut problem = p_median(3);
            problem.equity = Some(Equity {
                groups: EquityGroups::Segment,
                blend,
            });
            let result = solve(&request(
                demand.clone(),
                sites(m),
                vec![layer(seed, &times)],
                problem,
            ))
            .unwrap();
            let solution = &result.solution;
            assert_close(solution.objective.value, best);
            assert_eq!(solution.status, SolveStatus::Optimal, "seed {seed}");
            assert_bound(&solution.objective);
            let worst = solution
                .summary
                .segments
                .iter()
                .filter_map(|segment| segment.mean_impedance)
                .fold(0.0, f64::max);
            if blend == 1.0 {
                assert_close(worst, best);
            }
        }
    }
}

#[test]
fn single_center_under_each_criterion() {
    let mut rng = Lcg(77);
    let times = random_times(&mut rng, 40, 25, 1.0, None);
    let demand = weights(&mut rng, 40);
    let sum = |site: usize, power: i32| -> f64 {
        demand
            .iter()
            .zip(&times)
            .map(|(point, row)| point.weight * (row[site].unwrap() as f64).powi(power))
            .sum()
    };
    let argmin = |value: &dyn Fn(usize) -> f64| {
        (0..25)
            .min_by(|&a, &b| value(a).total_cmp(&value(b)))
            .unwrap() as u32
    };
    let median = argmin(&|site| sum(site, 1));
    let centroid = argmin(&|site| sum(site, 2));
    let center = argmin(&|site| {
        times
            .iter()
            .map(|row| row[site].unwrap())
            .fold(0f32, f32::max) as f64
    });
    let mut base = request(
        demand,
        sites(25),
        vec![dense_layer("walk", &times)],
        p_median(1),
    );
    base.scenarios = vec![
        Scenario {
            name: "centroid".into(),
            weights: None,
            problem: Some(Problem::with_facilities(
                Objective::MinimizeImpedance {
                    transform: ImpedanceTransform::Power { exponent: 2.0 },
                    unserved_impedance: None,
                },
                1,
            )),
        },
        Scenario {
            name: "center".into(),
            weights: None,
            problem: Some(Problem::with_facilities(
                Objective::MinimizeMaxImpedance { weighted: false },
                1,
            )),
        },
        Scenario {
            name: "uniform".into(),
            weights: Some(vec![1.0; 40]),
            problem: None,
        },
    ];
    let result = solve(&base).unwrap();
    assert_eq!(result.solution.chosen, vec![median]);
    assert_eq!(result.scenarios[0].solution.chosen, vec![centroid]);
    assert_eq!(result.scenarios[1].solution.chosen, vec![center]);
    for scenario in &result.scenarios {
        assert_eq!(scenario.solution.status, SolveStatus::Optimal);
    }
    let uniform = argmin(&|site| {
        times
            .iter()
            .map(|row| row[site].unwrap() as f64)
            .sum::<f64>()
    });
    assert_eq!(result.scenarios[2].solution.chosen, vec![uniform]);
    assert_eq!(result.scenarios[2].solution.summary.total_weight, 40.0);
}
