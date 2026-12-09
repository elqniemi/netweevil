//! Fewest facilities that reach a target: coverage share (set covering),
//! mean impedance or market share.
//!
//! The greedy runs until the target holds, local search then tries each
//! smaller count, and a bound on the best value of a count proves smaller
//! counts insufficient.

use anyhow::{Result, ensure};

use crate::additive::Additive;
use crate::fuse::Prepared;
use crate::minsum::State;
use crate::minsum::bound::lagrangian;
use crate::minsum::greedy::greedy;
use crate::minsum::search::{self, Effort, bound_iterations};
use crate::model::*;
use crate::result::*;
use crate::solve::{Family, Picked, merge};

impl Prepared<'_> {
    pub(crate) fn solve_target(
        &self,
        problem: &Problem,
        target: &Target,
        weights: &[f64],
        row_weight: &[f64],
        options: &SolveOptions,
    ) -> Result<Picked> {
        let all: f64 = weights.iter().sum();
        let share_ok = |share: f64| share.is_finite() && (0.0..=1.0).contains(&share);
        match target {
            Target::MarketShare {
                share,
                decay,
                outside_utility,
            } => {
                ensure!(share_ok(*share), "the target share must be within 0..=1");
                let additive = self.huff(
                    decay,
                    *outside_utility,
                    row_weight,
                    self.sites(problem, None)?,
                )?;
                self.target_additive(additive, share * all, options)
            }
            Target::Coverage { coverage, share } => {
                ensure!(share_ok(*share), "the target share must be within 0..=1");
                let mut inner = problem.clone();
                inner.objective = Objective::MaximizeCoverage {
                    coverage: coverage.clone(),
                    levels: None,
                };
                let family = self.family(&inner, row_weight, Some(self.candidates.len()))?;
                // Covered ≥ share · all  ⇔  uncovered rows ≤ rows − share · all.
                let limit = family.weight - share * all;
                self.target_family(problem, family, limit, row_weight, options)
            }
            Target::MeanImpedance {
                max,
                unserved_impedance,
            } => {
                ensure!(
                    max.is_finite() && *max >= 0.0,
                    "the target mean impedance must be non-negative"
                );
                let mut inner = problem.clone();
                inner.objective = Objective::MinimizeImpedance {
                    transform: ImpedanceTransform::Linear,
                    unserved_impedance: *unserved_impedance,
                };
                let family = self.family(&inner, row_weight, Some(self.candidates.len()))?;
                let limit = max * family.weight;
                self.target_family(problem, family, limit, row_weight, options)
            }
        }
    }

    /// Fewest facilities whose min-sum cost is at most `limit`.
    fn target_family(
        &self,
        problem: &Problem,
        family: Family,
        limit: f64,
        row_weight: &[f64],
        options: &SolveOptions,
    ) -> Result<Picked> {
        let floor = family.inst.required.len();
        let cap = problem
            .facilities
            .unwrap_or(usize::MAX)
            .min(floor + family.inst.free.len());
        ensure!(
            cap >= floor,
            "{floor} required facilities exceed the facility limit {cap}"
        );
        let limit = limit + 1e-9 * limit.abs().max(1.0);
        let mut stats = SearchStats::default();
        let mut wide = family.inst.clone();
        wide.max_count = cap;
        // Greedy until the target holds.
        let mut state = State::new(&wide);
        let mut prefixes: Vec<Vec<u32>> = vec![state.sorted()];
        let mut reached = state.cost(&wide) <= limit;
        if !reached {
            let mut costs = Vec::new();
            greedy(&wide, &mut state, cap, None, |state| {
                prefixes.push(state.sorted());
                costs.push(state.cost(&wide));
                *costs.last().unwrap() > limit
            });
            if let Some(first) = costs.iter().position(|&cost| cost <= limit) {
                prefixes.truncate(first + 2);
                reached = true;
            }
        }
        let at = |count: usize| {
            let mut inst = family.inst.clone();
            inst.max_count = count;
            inst
        };
        let prefix = |count: usize| prefixes[(count - floor).min(prefixes.len() - 1)].clone();
        let mut count = floor + prefixes.len() - 1;
        let mut set = prefixes.last().unwrap().clone();
        let mut proven_minimal = false;
        if !reached {
            // The greedy fell short; a full solve at the cap may still do.
            let outcome = search::solve(&at(cap), options, Some(&set), Effort::Full);
            merge(&mut stats, &outcome.stats);
            count = cap;
            reached = outcome.cost <= limit;
            set = outcome.set;
        }
        if !reached {
            let state = State::from_set(&family.inst, &set);
            let (_, violations) = family.split(&state, row_weight);
            return Ok(Picked {
                set,
                name: "facilities",
                sense: Sense::Minimize,
                value: count as f64,
                bound: None,
                status: SolveStatus::Infeasible,
                coverage: family.coverage.clone(),
                captured: None,
                captured_by_site: None,
                flows: None,
                violations,
                curve: Vec::new(),
                stats,
                profile: None,
            });
        }
        // Try to do with fewer. Bounds wait until the count has settled.
        let quiet = SolveOptions {
            bounds: false,
            ..options.clone()
        };
        while count > floor && count > 1 {
            let inst = at(count - 1);
            let mut outcome = search::solve(&inst, &quiet, Some(&prefix(count - 1)), Effort::Quick);
            merge(&mut stats, &outcome.stats);
            if outcome.cost > limit {
                // Undecided by one local search: spend the restarts.
                outcome = search::solve(&inst, &quiet, Some(&outcome.set), Effort::Full);
                merge(&mut stats, &outcome.stats);
            }
            if outcome.cost <= limit {
                count -= 1;
                set = outcome.set;
                continue;
            }
            proven_minimal = outcome.optimal;
            break;
        }
        if count <= floor.max(1) {
            proven_minimal = true;
        }
        let mut lower = count;
        if !proven_minimal && options.bounds {
            // Smallest count the bound cannot rule out.
            let (mut low, mut high) = (floor.max(1), count);
            while low < high {
                let mid = (low + high) / 2;
                let inst = at(mid);
                let start = State::from_set(&inst, &prefix(mid));
                let result = lagrangian(
                    &inst,
                    &start,
                    start.cost(&inst),
                    None,
                    bound_iterations(&inst, options),
                    Some(limit),
                );
                stats.bound_iterations += result.iterations;
                if result.value > limit {
                    low = mid + 1;
                } else {
                    high = mid;
                }
            }
            lower = low;
        }
        Ok(Picked {
            set,
            name: "facilities",
            sense: Sense::Minimize,
            value: count as f64,
            bound: (proven_minimal || options.bounds).then_some(if proven_minimal {
                count as f64
            } else {
                lower as f64
            }),
            status: if proven_minimal || lower == count {
                SolveStatus::Optimal
            } else {
                SolveStatus::Feasible
            },
            coverage: family.coverage.clone(),
            captured: None,
            captured_by_site: None,
            flows: None,
            violations: Vec::new(),
            curve: Vec::new(),
            stats,
            profile: None,
        })
    }

    /// Fewest facilities capturing at least `target` weight.
    fn target_additive(
        &self,
        mut additive: Additive,
        target: f64,
        options: &SolveOptions,
    ) -> Result<Picked> {
        let floor = additive.sites.required.len();
        let cap = additive.sites.max_count;
        let target = target - 1e-9 * target.abs().max(1.0);
        additive.sites.max_count = cap;
        let mut state = additive.start();
        let mut prefixes: Vec<Vec<u32>> = vec![state.list.clone()];
        let mut values = vec![additive.total(&state.utility)];
        if values[0] < target {
            additive.greedy(&mut state, cap, |state| {
                prefixes.push(state.list.clone());
                values.push(additive.total(&state.utility));
                *values.last().unwrap() < target
            });
        }
        let mut count = floor + prefixes.len() - 1;
        let mut set = prefixes.last().unwrap().clone();
        set.sort_unstable();
        let mut value = *values.last().unwrap();
        let mut nodes = 0;
        if value < target {
            additive.sites.max_count = cap;
            let outcome = additive.solve(Some(&set), options.exact, false);
            nodes += outcome.nodes;
            if outcome.value < target {
                let mut picked = self.picked_additive(
                    &additive,
                    outcome.set,
                    outcome.value,
                    None,
                    false,
                    "facilities",
                );
                picked.sense = Sense::Minimize;
                picked.value = count as f64;
                picked.status = SolveStatus::Infeasible;
                return Ok(picked);
            }
            set = outcome.set;
            value = outcome.value;
            count = set.len();
        }
        let mut proven_minimal = count <= floor.max(1);
        let mut lower = floor.max(1).min(count);
        while count > floor && count > 1 {
            additive.sites.max_count = count - 1;
            let warm = &prefixes[(count - 1 - floor).min(prefixes.len() - 1)];
            let outcome = additive.solve(Some(warm), options.exact, true);
            nodes += outcome.nodes;
            if outcome.value >= target {
                count -= 1;
                set = outcome.set;
                value = outcome.value;
                proven_minimal = count <= floor.max(1);
                continue;
            }
            if outcome.optimal || outcome.bound.is_some_and(|bound| bound < target) {
                proven_minimal = true;
            }
            break;
        }
        if proven_minimal {
            lower = count;
        } else if options.bounds {
            let (mut low, mut high) = (floor.max(1), count);
            while low < high {
                let mid = (low + high) / 2;
                additive.sites.max_count = mid;
                let start = additive.with_set(&prefixes[(mid - floor).min(prefixes.len() - 1)]);
                if additive
                    .online_bound(&start)
                    .is_some_and(|bound| bound < target)
                {
                    low = mid + 1;
                } else {
                    high = mid;
                }
            }
            lower = low;
        }
        additive.sites.max_count = cap;
        let mut picked =
            self.picked_additive(&additive, set, value, None, lower == count, "facilities");
        picked.sense = Sense::Minimize;
        picked.value = count as f64;
        picked.bound = (proven_minimal || options.bounds).then_some(lower as f64);
        picked.stats.exact_nodes = nodes;
        picked.stats.starts = 1;
        Ok(picked)
    }
}
