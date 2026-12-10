//! Scale benchmark on a synthetic city: 100 000 demand points, 2 000
//! candidate sites, three sparse mode layers. Run with
//!
//! ```text
//! cargo test -p netweevil-facility --release --test scale -- --ignored --nocapture
//! ```
//!
//! `FACILITY_BENCH_DEMAND`, `FACILITY_BENCH_SITES` and
//! `FACILITY_BENCH_THREADS` change the size and the thread count;
//! `FACILITY_BENCH_BOUNDS=0` skips the bounds and
//! `FACILITY_BENCH_BOUND_ITERATIONS` sets their iteration count.

mod common;

use std::time::Instant;

use common::Lcg;
use netweevil_facility::*;

fn env(name: &str, default: usize) -> usize {
    std::env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}

/// CPU seconds this process has used (Linux; 0 elsewhere). On a loaded
/// machine the wall clock says little, the CPU time still does.
fn cpu_seconds() -> f64 {
    std::fs::read_to_string("/proc/self/stat")
        .ok()
        .and_then(|stat| {
            let fields: Vec<&str> = stat.rsplit(')').next()?.split_whitespace().collect();
            let ticks: f64 =
                fields.get(11)?.parse::<f64>().ok()? + fields.get(12)?.parse::<f64>().ok()?;
            Some(ticks / 100.0)
        })
        .unwrap_or(0.0)
}

struct City {
    demand: Vec<DemandPoint>,
    candidates: Vec<CandidateSite>,
    layers: Vec<ModeLayer>,
}

/// Demand clustered around a few centres of a 30 km square; candidates
/// spread uniformly. Each mode reaches the candidates within its cutoff.
fn city(n: usize, m: usize) -> City {
    let mut rng = Lcg(2026);
    let side = 30_000.0;
    let centres: Vec<(f64, f64, f64)> = (0..12)
        .map(|_| {
            (
                rng.unit() * side,
                rng.unit() * side,
                1_000.0 + rng.unit() * 4_000.0,
            )
        })
        .collect();
    let gauss = |rng: &mut Lcg| (0..6).map(|_| rng.unit()).sum::<f64>() - 3.0;
    let points: Vec<(f64, f64)> = (0..n)
        .map(|_| {
            if rng.below(5) == 0 {
                return (rng.unit() * side, rng.unit() * side);
            }
            let centre = centres[rng.below(centres.len())];
            (
                (centre.0 + gauss(&mut rng) * centre.2).clamp(0.0, side),
                (centre.1 + gauss(&mut rng) * centre.2).clamp(0.0, side),
            )
        })
        .collect();
    let sites: Vec<(f64, f64)> = (0..m)
        .map(|_| (rng.unit() * side, rng.unit() * side))
        .collect();
    // Bucket the candidates for range queries.
    let cell = 1_000.0;
    let cells = (side / cell) as usize + 1;
    let mut grid: Vec<Vec<u32>> = vec![Vec::new(); cells * cells];
    for (index, site) in sites.iter().enumerate() {
        grid[(site.1 / cell) as usize * cells + (site.0 / cell) as usize].push(index as u32);
    }
    // (mode, speed m/s, detour, fixed seconds, cutoff seconds)
    let modes = [
        ("car", 9.0, 1.4, 120.0, 900.0),
        ("transit", 5.0, 1.5, 420.0, 1_500.0),
        ("bicycle", 4.2, 1.3, 30.0, 900.0),
        ("walk", 1.3, 1.3, 0.0, 1_200.0),
    ];
    let layers = modes
        .iter()
        .map(|&(mode, speed, detour, fixed, cutoff)| {
            let reach: f64 = (cutoff - fixed) * speed / detour;
            let span = (reach / cell).ceil() as isize;
            let mut builder = SparseCosts::with_distance();
            let mut row: Vec<(u32, f32, f32)> = Vec::new();
            for point in &points {
                row.clear();
                let (cx, cy) = ((point.0 / cell) as isize, (point.1 / cell) as isize);
                for y in (cy - span).max(0)..=(cy + span).min(cells as isize - 1) {
                    for x in (cx - span).max(0)..=(cx + span).min(cells as isize - 1) {
                        for &site in &grid[y as usize * cells + x as usize] {
                            let other = sites[site as usize];
                            let metres =
                                ((point.0 - other.0).powi(2) + (point.1 - other.1).powi(2)).sqrt()
                                    * detour;
                            let time = fixed + metres / speed;
                            if time <= cutoff {
                                row.push((site, time as f32, metres as f32));
                            }
                        }
                    }
                }
                row.sort_unstable_by_key(|entry| entry.0);
                builder.push_row_with_distance(row.iter().copied());
            }
            ModeLayer {
                mode: mode.into(),
                costs: builder.finish(),
            }
        })
        .collect();
    let demand = (0..n)
        .map(|index| DemandPoint {
            weight: 1.0 + rng.below(40) as f64,
            segment: Some(if index % 4 == 0 { "no_car" } else { "car" }.into()),
            ..DemandPoint::default()
        })
        .collect();
    let total = n as f64 * 20.5;
    let candidates = (0..m)
        .map(|index| CandidateSite {
            capacity: Some(total / 40.0),
            fixed_cost: 1.0 + (index % 5) as f64,
            role: if index % 97 == 0 {
                SiteRole::Competitor
            } else {
                SiteRole::Candidate
            },
            ..CandidateSite::default()
        })
        .collect();
    City {
        demand,
        candidates,
        layers,
    }
}

#[test]
#[ignore = "benchmark; run in release with --ignored --nocapture"]
fn scale_benchmark() {
    let n = env("FACILITY_BENCH_DEMAND", 100_000);
    let m = env("FACILITY_BENCH_SITES", 2_000);
    let threads = env("FACILITY_BENCH_THREADS", 0);
    let pool = rayon::ThreadPoolBuilder::new()
        .num_threads(threads)
        .build()
        .unwrap();
    pool.install(|| run(n, m));
}

fn run(n: usize, m: usize) {
    let started = Instant::now();
    let city = city(n, m);
    eprintln!(
        "generated {n} × {m} in {:.1} s, {} threads",
        started.elapsed().as_secs_f64(),
        rayon::current_num_threads()
    );
    let combine = ModeCombination {
        rule: CombineRule::Best,
        modes: vec![
            ModeSpec {
                penalty_s: 180.0,
                excluded_segments: vec!["no_car".into()],
                ..ModeSpec::new("car")
            },
            ModeSpec {
                time_weight: 1.2,
                ..ModeSpec::new("walk")
            },
        ],
    };
    let started = Instant::now();
    let prepared = Prepared::new(&city.demand, &city.candidates, &city.layers, &combine).unwrap();
    let entries: usize = city
        .layers
        .iter()
        .map(|layer| match &layer.costs {
            CostMatrix::Sparse { candidates, .. } => candidates.len(),
            CostMatrix::Dense { time_s, .. } => time_s.len(),
        })
        .sum();
    eprintln!(
        "fused {entries} layer entries into {} pairs in {:.0} ms",
        prepared.pairs(),
        started.elapsed().as_secs_f64() * 1000.0
    );
    let options = SolveOptions {
        include_allocation: false,
        bounds: std::env::var("FACILITY_BENCH_BOUNDS").map_or(true, |value| value != "0"),
        bound_iterations: std::env::var("FACILITY_BENCH_BOUND_ITERATIONS")
            .ok()
            .and_then(|value| value.parse().ok()),
        ..SolveOptions::default()
    };
    let clinic = CoverageRule::Modes {
        require: Require::Any,
        thresholds: vec![
            ModeThreshold::time("transit", 900.0),
            ModeThreshold::time("walk", 600.0),
            ModeThreshold::time("bicycle", 600.0),
        ],
    };
    let p_median = Objective::MinimizeImpedance {
        transform: ImpedanceTransform::Linear,
        unserved_impedance: None,
    };
    let decay = Decay::Exponential {
        rate: 0.003,
        cutoff: None,
    };
    let mut cases: Vec<(&str, Problem)> = vec![
        (
            "p-median p=50",
            Problem::with_facilities(p_median.clone(), 50),
        ),
        (
            "p-median p=200",
            Problem::with_facilities(p_median.clone(), 200),
        ),
        (
            "max coverage (transit|walk|bike) p=50",
            Problem::with_facilities(
                Objective::MaximizeCoverage {
                    coverage: clinic.clone(),
                    levels: None,
                },
                50,
            ),
        ),
        (
            "attendance p=50",
            Problem::with_facilities(Objective::MaximizeAttendance { decay }, 50),
        ),
        (
            "fewest facilities, 90 % covered",
            Problem::new(Objective::MinimizeFacilities {
                target: Target::Coverage {
                    coverage: clinic.clone(),
                    share: 0.9,
                },
            }),
        ),
        (
            "p-center p=150",
            Problem::with_facilities(Objective::MinimizeMaxImpedance { weighted: false }, 150),
        ),
        (
            "market share p=30",
            Problem::with_facilities(
                Objective::MaximizeMarketShare {
                    decay,
                    outside_utility: 0.05,
                },
                30,
            ),
        ),
        (
            "fixed charge",
            Problem::new(Objective::MinimizeCost {
                impedance_cost: 0.000_002,
                transform: ImpedanceTransform::Linear,
                unserved_impedance: None,
            }),
        ),
    ];
    let mut curve = Problem::with_facilities(p_median.clone(), 50);
    curve.curve = Some(FacilityRange { min: 30, max: 70 });
    cases.push(("p-median p=50 with curve 30..=70", curve));
    let mut fair = Problem::with_facilities(p_median.clone(), 50);
    fair.equity = Some(Equity {
        groups: EquityGroups::Segment,
        blend: 1.0,
    });
    cases.push(("equity p-median p=50", fair));
    let mut limited = Problem::with_facilities(
        Objective::MaximizeCoverage {
            coverage: clinic.clone(),
            levels: None,
        },
        50,
    );
    limited.require_coverage = vec![CoverageRule::Modes {
        require: Require::Any,
        thresholds: vec![
            ModeThreshold::time("car", 900.0),
            ModeThreshold::time("transit", 1500.0),
        ],
    }];
    cases.push(("coverage p=50 + required coverage", limited));
    let mut capacitated = Problem::with_facilities(p_median, 50);
    capacitated.capacitated = true;
    cases.push(("capacitated p-median p=50", capacitated));

    eprintln!(
        "{:<40} {:>9} {:>7} {:>14} {:>14} {:>8} {:>10}",
        "problem", "wall ms", "cpu s", "objective", "bound", "gap %", "status"
    );
    for (name, problem) in &cases {
        let started = Instant::now();
        let cpu = cpu_seconds();
        let solution = prepared.solve(problem, None, &options).unwrap();
        let ms = started.elapsed().as_secs_f64() * 1000.0;
        eprintln!(
            "{:<40} {:>9.0} {:>7.1} {:>14.6e} {:>14} {:>8} {:>10}",
            name,
            ms,
            cpu_seconds() - cpu,
            solution.objective.value,
            solution
                .objective
                .bound
                .map_or("-".into(), |bound| format!("{bound:.6e}")),
            solution
                .objective
                .gap
                .map_or("-".into(), |gap| format!("{:.3}", gap * 100.0)),
            format!("{:?}", solution.status).to_lowercase(),
        );
        eprintln!(
            "    chosen {}, served {:.1} %, covered {}, mean {:.0} s, starts {}, moves {}, bound iterations {}",
            solution.chosen.len(),
            100.0 * solution.summary.served_weight / solution.summary.total_weight,
            solution
                .summary
                .covered_weight
                .map_or("-".into(), |covered| format!(
                    "{:.1} %",
                    100.0 * covered / solution.summary.total_weight
                )),
            solution.summary.mean_impedance.unwrap_or(0.0),
            solution.search.starts,
            solution.search.moves,
            solution.search.bound_iterations,
        );
    }
}
