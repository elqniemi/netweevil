//! Shared fixtures: random instances and brute-force reference solvers.
#![allow(dead_code)]

use netweevil_facility::*;

pub struct Lcg(pub u64);

impl Lcg {
    pub fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        self.0 >> 33
    }

    pub fn unit(&mut self) -> f64 {
        self.next() as f64 / (1u64 << 31) as f64
    }

    pub fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

pub type Times = Vec<Vec<Option<f32>>>;

/// Integer travel times between random points of a square, `None` beyond
/// the cutoff.
pub fn random_times(rng: &mut Lcg, n: usize, m: usize, speed: f64, cutoff: Option<f32>) -> Times {
    let demand: Vec<(f64, f64)> = (0..n).map(|_| (rng.unit(), rng.unit())).collect();
    let sites: Vec<(f64, f64)> = (0..m).map(|_| (rng.unit(), rng.unit())).collect();
    times_between(&demand, &sites, speed, cutoff)
}

pub fn times_between(
    demand: &[(f64, f64)],
    sites: &[(f64, f64)],
    speed: f64,
    cutoff: Option<f32>,
) -> Times {
    demand
        .iter()
        .map(|a| {
            sites
                .iter()
                .map(|b| {
                    let time = (((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt() * 1000.0 / speed)
                        .round() as f32;
                    cutoff.is_none_or(|cutoff| time <= cutoff).then_some(time)
                })
                .collect()
        })
        .collect()
}

pub fn dense_layer(mode: &str, times: &Times) -> ModeLayer {
    ModeLayer {
        mode: mode.into(),
        costs: CostMatrix::Dense {
            time_s: times.iter().flatten().copied().collect(),
            distance_m: None,
        },
    }
}

pub fn sparse_layer(mode: &str, times: &Times) -> ModeLayer {
    let mut builder = SparseCosts::new();
    for row in times {
        builder.push_row(
            row.iter()
                .enumerate()
                .filter_map(|(site, time)| time.map(|time| (site as u32, time))),
        );
    }
    ModeLayer {
        mode: mode.into(),
        costs: builder.finish(),
    }
}

pub fn weights(rng: &mut Lcg, n: usize) -> Vec<DemandPoint> {
    (0..n)
        .map(|_| DemandPoint::weighted(1.0 + rng.below(9) as f64))
        .collect()
}

pub fn sites(m: usize) -> Vec<CandidateSite> {
    vec![CandidateSite::default(); m]
}

pub fn request(
    demand: Vec<DemandPoint>,
    candidates: Vec<CandidateSite>,
    layers: Vec<ModeLayer>,
    problem: Problem,
) -> LocationAllocationRequest {
    LocationAllocationRequest {
        demand,
        candidates,
        layers,
        combine: ModeCombination::default(),
        problem,
        scenarios: Vec::new(),
        options: SolveOptions::default(),
    }
}

pub fn p_median(p: usize) -> Problem {
    Problem::with_facilities(
        Objective::MinimizeImpedance {
            transform: ImpedanceTransform::Linear,
            unserved_impedance: None,
        },
        p,
    )
}

/// Every subset of `0..m` with exactly `k` members.
pub fn subsets(m: usize, k: usize) -> Vec<Vec<u32>> {
    let mut out = Vec::new();
    let mut stack = Vec::new();
    fn walk(from: usize, m: usize, k: usize, stack: &mut Vec<u32>, out: &mut Vec<Vec<u32>>) {
        if stack.len() == k {
            out.push(stack.clone());
            return;
        }
        for at in from..m {
            stack.push(at as u32);
            walk(at + 1, m, k, stack, out);
            stack.pop();
        }
    }
    walk(0, m, k, &mut stack, &mut out);
    out
}

/// Every subset with at most `k` members.
pub fn subsets_up_to(m: usize, k: usize) -> Vec<Vec<u32>> {
    (0..=k).flat_map(|size| subsets(m, size)).collect()
}

/// Largest time of the matrix.
pub fn max_time(times: &Times) -> f64 {
    times
        .iter()
        .flatten()
        .flatten()
        .fold(0f32, |a, &b| a.max(b)) as f64
}

/// Smallest value of `value(time)` over `set`, or `default`.
pub fn nearest(row: &[Option<f32>], set: &[u32], default: f64, value: impl Fn(f64) -> f64) -> f64 {
    set.iter()
        .filter_map(|&site| row[site as usize])
        .map(|time| value(time as f64))
        .fold(default, f64::min)
}

/// Best subset under `cost`, smaller is better.
pub fn brute(sets: &[Vec<u32>], cost: impl Fn(&[u32]) -> f64) -> (f64, Vec<u32>) {
    sets.iter()
        .map(|set| (cost(set), set.clone()))
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .unwrap()
}

pub fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * a.abs().max(b.abs()).max(1.0)
}

#[track_caller]
pub fn assert_close(a: f64, b: f64) {
    assert!(close(a, b), "{a} != {b}");
}

/// Asserts the bound lies on the right side of the value.
#[track_caller]
pub fn assert_bound(objective: &ObjectiveValue) {
    if let Some(bound) = objective.bound {
        let slack = 1e-6 * objective.value.abs().max(1.0);
        match objective.sense {
            Sense::Minimize => assert!(bound <= objective.value + slack, "{objective:?}"),
            Sense::Maximize => assert!(bound >= objective.value - slack, "{objective:?}"),
        }
    }
}
