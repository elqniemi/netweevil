//! Equity objectives: the worst-off group's mean instead of the total.
//!
//! `F(S) = (1 − blend) · overall mean + blend · max over groups of the
//! group mean`. For any group multipliers on the simplex the weighted
//! mean is a min-sum problem below `F`, so each round solves one (warm
//! from the previous set), keeps the set with the best `F`, and its
//! Lagrangian bound is a valid bound on the optimal `F`. Multipliers move
//! towards the groups that came out worst (multiplicative weights).

use crate::minsum::search::{self, Effort, Outcome, node_limit, proven};
use crate::minsum::{MinSum, State, exact};
use crate::model::SolveOptions;
use crate::result::SearchStats;
use crate::sparse::NONE;

const ROUNDS: usize = 8;

pub(crate) struct Groups {
    /// Group of every row, or [`NONE`].
    pub of: Vec<u32>,
    /// Base weight of every row.
    pub weight: Vec<f64>,
    pub totals: Vec<f64>,
    pub total: f64,
    pub blend: f64,
}

impl Groups {
    pub fn new(of: Vec<u32>, weight: Vec<f64>, count: usize, blend: f64) -> Self {
        let mut totals = vec![0.0; count];
        let mut total = 0.0;
        for (row, &group) in of.iter().enumerate() {
            total += weight[row];
            if group != NONE {
                totals[group as usize] += weight[row];
            }
        }
        Self {
            of,
            weight,
            totals,
            total,
            blend,
        }
    }

    /// Per-group means and `F` of the element-wise smaller costs.
    pub fn score(&self, a: &[f32], b: &[f32]) -> (f64, Vec<f64>) {
        let mut sums = vec![0.0; self.totals.len()];
        let mut all = 0.0;
        for row in 0..a.len() {
            let cost = self.weight[row] * a[row].min(b[row]) as f64;
            all += cost;
            if self.of[row] != NONE {
                sums[self.of[row] as usize] += cost;
            }
        }
        let mut worst: f64 = 0.0;
        for (sum, &total) in sums.iter_mut().zip(&self.totals) {
            *sum = if total > 0.0 { *sum / total } else { 0.0 };
            worst = worst.max(*sum);
        }
        let mean = if self.total > 0.0 {
            all / self.total
        } else {
            0.0
        };
        ((1.0 - self.blend) * mean + self.blend * worst, sums)
    }

    /// Row weights whose min-sum objective is the multiplier-weighted `F`.
    fn weights(&self, multipliers: &[f64]) -> Vec<f64> {
        (0..self.of.len())
            .map(|row| {
                let mut factor = (1.0 - self.blend) / self.total.max(f64::MIN_POSITIVE);
                let group = self.of[row];
                if group != NONE && self.totals[group as usize] > 0.0 {
                    factor +=
                        self.blend * multipliers[group as usize] / self.totals[group as usize];
                }
                self.weight[row] * factor
            })
            .collect()
    }
}

/// Minimizes `F` over `inst` (whose weights are overwritten). The outcome's
/// cost and bound are in units of `F`.
pub(crate) fn solve(inst: &mut MinSum, groups: &Groups, opts: &SolveOptions) -> Outcome {
    let count = groups.totals.len();
    let mut multipliers: Vec<f64> = groups
        .totals
        .iter()
        .map(|&total| total / groups.total.max(f64::MIN_POSITIVE))
        .collect();
    let mut stats = SearchStats::default();
    let mut best: Option<(f64, Vec<u32>)> = None;
    let mut bound = f64::NEG_INFINITY;
    let mut warm: Option<Vec<u32>> = None;
    for round in 0..ROUNDS {
        inst.weight = groups.weights(&multipliers);
        let effort = if round == 0 {
            Effort::Full
        } else {
            Effort::Quick
        };
        // Bounds cost more than the search: take them for the plain
        // objective and for the last, most settled multipliers.
        let quiet = SolveOptions {
            bounds: opts.bounds && (round == 0 || round + 2 >= ROUNDS),
            ..opts.clone()
        };
        let outcome = search::solve(inst, &quiet, warm.as_deref(), effort);
        stats.starts += outcome.stats.starts;
        stats.moves += outcome.stats.moves;
        stats.bound_iterations += outcome.stats.bound_iterations;
        if let Some(value) = outcome.bound {
            bound = bound.max(value);
        }
        let state = State::from_set(inst, &outcome.set);
        let (value, means) = groups.score(&state.d1, &state.d1);
        if best.as_ref().is_none_or(|best| value < best.0) {
            best = Some((value, outcome.set.clone()));
        }
        if best
            .as_ref()
            .is_some_and(|best| bound.is_finite() && proven(best.0, bound))
        {
            break;
        }
        let worst = means.iter().copied().fold(0.0, f64::max);
        if worst <= 0.0 || count < 2 {
            break;
        }
        let rate = 4.0 / (1.0 + round as f64).sqrt();
        let mut sum = 0.0;
        for group in 0..count {
            if groups.totals[group] > 0.0 {
                multipliers[group] =
                    multipliers[group].max(1e-9) * (rate * (means[group] / worst - 1.0)).exp();
                sum += multipliers[group];
            } else {
                multipliers[group] = 0.0;
            }
        }
        multipliers.iter_mut().for_each(|value| *value /= sum);
        warm = Some(outcome.set);
    }
    let (mut cost, mut set) = best.expect("at least one round ran");
    let mut optimal = bound.is_finite() && proven(cost, bound);
    if !optimal && opts.exact && exact::fits(inst) && !inst.has_fixed {
        let score = |a: &[f32], b: &[f32]| groups.score(a, b).0;
        let result = exact::branch_and_bound(inst, cost, node_limit(inst, opts), &score);
        stats.exact_nodes = result.nodes;
        if let Some((found, found_cost)) = result.improved {
            cost = found_cost;
            set = found;
        }
        optimal = result.complete;
    }
    let bound = if optimal {
        Some(cost)
    } else if bound.is_finite() && opts.bounds {
        Some(bound.min(cost))
    } else {
        None
    };
    Outcome {
        set,
        cost,
        bound,
        optimal,
        stats,
        profile: None,
    }
}
