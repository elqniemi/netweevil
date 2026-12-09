//! Dispatches a problem to the engines and assembles the solution.

use std::ops::Range;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Result, bail, ensure};
use rayon::prelude::*;

use crate::additive::{Additive, Value};
use crate::build::Sites;
use crate::center::Center;
use crate::equity::{self, Groups};
use crate::fuse::{NO_CLASS, Prepared};
use crate::minsum::bound::{Profile, lagrangian};
use crate::minsum::greedy::greedy;
use crate::minsum::search::{self, Effort, Outcome, bound_iterations};
use crate::minsum::{MinSum, State};
use crate::model::*;
use crate::result::*;
use crate::sparse::{Csr, par_sum};
use crate::{capacity, report};

/// What the engines chose, in the terms of the report.
pub(crate) struct Picked {
    pub set: Vec<u32>,
    pub name: &'static str,
    pub sense: Sense,
    pub value: f64,
    pub bound: Option<f64>,
    pub status: SolveStatus,
    /// Pairs meeting the objective's coverage rule, by row.
    pub coverage: Option<Arc<Csr>>,
    /// Captured share of every row, in market share problems.
    pub captured: Option<Vec<f64>>,
    /// Expected captured weight per chosen facility, aligned with `set`.
    pub captured_by_site: Option<Vec<f64>>,
    /// Capacitated flows `(row, facility or NONE, amount)`.
    pub flows: Option<Vec<(u32, u32, f64)>>,
    pub violations: Vec<f64>,
    pub curve: Vec<CurvePoint>,
    pub stats: SearchStats,
    /// Bound relaxation of the min-sum solve, for curve bounds.
    pub profile: Option<Profile>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Impedance,
    Coverage,
    Attendance,
    Cost,
}

/// A min-sum instance with what is needed to read its costs back as the
/// problem's objective.
pub(crate) struct Family {
    pub inst: MinSum,
    kind: Kind,
    /// Rows of the objective; required-coverage rows follow.
    main: usize,
    constraints: Vec<Range<usize>>,
    /// Summed weight of the main rows.
    pub weight: f64,
    pub coverage: Option<Arc<Csr>>,
    /// The factor on the row weights of the instance: the impedance cost
    /// of a fixed-charge problem, else 1. Capacitated flows are in
    /// instance units.
    flow_scale: f64,
}

impl Family {
    fn name(&self) -> &'static str {
        match self.kind {
            Kind::Impedance => "weighted_impedance",
            Kind::Coverage => "covered_weight",
            Kind::Attendance => "attendance",
            Kind::Cost => "total_cost",
        }
    }

    fn sense(&self) -> Sense {
        match self.kind {
            Kind::Coverage | Kind::Attendance => Sense::Maximize,
            _ => Sense::Minimize,
        }
    }

    /// Objective value of an engine cost over the main rows.
    fn value(&self, cost: f64) -> f64 {
        match self.sense() {
            Sense::Maximize => self.weight - cost,
            Sense::Minimize => cost,
        }
    }

    /// Cost of the main rows (with fixed charges) and the weight violating
    /// each required coverage.
    pub fn split(&self, state: &State, row_weight: &[f64]) -> (f64, Vec<f64>) {
        let main = state.row_cost(&self.inst, 0..self.main) + state.fixed;
        let violations = self
            .constraints
            .iter()
            .map(|range| {
                par_sum(range.len(), |at| {
                    if state.d1[range.start + at] > 0.0 {
                        row_weight[at].max(f64::MIN_POSITIVE)
                    } else {
                        0.0
                    }
                })
            })
            .collect();
        (main, violations)
    }
}

pub(crate) fn gap(value: f64, bound: f64) -> f64 {
    let scale = value.abs().max(bound.abs());
    if scale <= 0.0 {
        0.0
    } else {
        ((value - bound).abs() / scale).max(0.0)
    }
}

fn curve_point(facilities: usize, value: f64, bound: Option<f64>, chosen: Vec<u32>) -> CurvePoint {
    CurvePoint {
        facilities,
        objective: value,
        bound,
        gap: bound.map(|bound| gap(value, bound)),
        chosen,
    }
}

pub(crate) fn merge(into: &mut SearchStats, other: &SearchStats) {
    into.starts += other.starts;
    into.moves += other.moves;
    into.bound_iterations += other.bound_iterations;
    into.exact_nodes += other.exact_nodes;
}

impl Prepared<'_> {
    /// Solves `problem` over the prepared costs. `weights` replaces the
    /// demand weights, one per demand point.
    pub fn solve(
        &self,
        problem: &Problem,
        weights: Option<&[f64]>,
        options: &SolveOptions,
    ) -> Result<Solution> {
        let started = Instant::now();
        let own: Vec<f64>;
        let weights = match weights {
            Some(weights) => {
                ensure!(
                    weights.len() == self.demand.len(),
                    "{} weights for {} demand points",
                    weights.len(),
                    self.demand.len()
                );
                ensure!(
                    weights
                        .iter()
                        .all(|weight| weight.is_finite() && *weight >= 0.0),
                    "weights must be non-negative"
                );
                weights
            }
            None => {
                own = self.demand.iter().map(|point| point.weight).collect();
                &own
            }
        };
        if let Some(range) = problem.curve {
            ensure!(
                range.min >= 1 && range.min <= range.max,
                "the curve range must satisfy 1 <= min <= max"
            );
        }
        if let Some(equity) = problem.equity {
            ensure!(
                (0.0..=1.0).contains(&equity.blend),
                "the equity blend must be within 0..=1"
            );
        }
        let row_weight = self.row_weights(weights);
        let picked = match &problem.objective {
            Objective::MinimizeImpedance { .. }
            | Objective::MaximizeAttendance { .. }
            | Objective::MinimizeCost { .. }
            | Objective::MaximizeCoverage { levels: None, .. } => {
                self.solve_family(problem, &row_weight, options)?
            }
            Objective::MaximizeCoverage {
                coverage,
                levels: Some(levels),
            } => {
                self.plain_only(problem, "backup coverage")?;
                ensure!(
                    !levels.is_empty() && levels.iter().all(|level| *level >= 0.0),
                    "coverage levels must be non-negative"
                );
                let rows = Arc::new(self.coverage_rows(coverage)?);
                let mut credit = vec![0.0];
                for level in levels {
                    credit.push(credit.last().unwrap() + level);
                }
                let concave = levels.windows(2).all(|pair| pair[1] <= pair[0]);
                let mut ones = (*rows).clone();
                ones.val.fill(1.0);
                let problem_sites = self.sites(problem, None)?;
                self.need_count(problem)?;
                let additive = Additive {
                    cols: Arc::new(ones.transpose(self.candidates.len())),
                    weight: row_weight.clone(),
                    value: Value::Levels { credit },
                    sites: problem_sites,
                    concave,
                };
                let mut picked =
                    self.solve_additive(&additive, problem, options, "covered_weight")?;
                picked.coverage = Some(rows);
                picked
            }
            Objective::MaximizeMarketShare {
                decay,
                outside_utility,
            } => {
                self.plain_only(problem, "market share")?;
                self.need_count(problem)?;
                let additive = self.huff(
                    decay,
                    *outside_utility,
                    &row_weight,
                    self.sites(problem, None)?,
                )?;
                self.solve_additive(&additive, problem, options, "captured_weight")?
            }
            Objective::MinimizeMaxImpedance { weighted } => {
                self.plain_only(problem, "minimize max impedance")?;
                ensure!(
                    problem.budget.is_none(),
                    "minimize max impedance does not take a budget"
                );
                self.need_count(problem)?;
                self.solve_center(problem, *weighted, &row_weight, options)?
            }
            Objective::MinimizeFacilities { target } => {
                self.plain_only(problem, "minimize facilities")?;
                ensure!(
                    problem.budget.is_none() && problem.curve.is_none(),
                    "minimize facilities takes neither a budget nor a curve"
                );
                self.solve_target(problem, target, weights, &row_weight, options)?
            }
        };
        Ok(report::build(
            self,
            weights,
            &row_weight,
            picked,
            options,
            started,
        ))
    }

    fn plain_only(&self, problem: &Problem, what: &str) -> Result<()> {
        ensure!(
            !problem.capacitated,
            "{what} problems cannot be capacitated"
        );
        ensure!(
            problem.equity.is_none(),
            "{what} problems do not take an equity objective"
        );
        ensure!(
            problem.require_coverage.is_empty(),
            "{what} problems do not take required coverage"
        );
        Ok(())
    }

    fn need_count(&self, problem: &Problem) -> Result<()> {
        ensure!(
            problem.facilities.is_some() || problem.budget.is_some(),
            "the problem needs a facility count or a budget"
        );
        Ok(())
    }

    pub(crate) fn family(
        &self,
        problem: &Problem,
        row_weight: &[f64],
        count: Option<usize>,
    ) -> Result<Family> {
        let sites = self.sites(problem, count)?;
        let rows_n = self.rows.len();
        let mut weight = row_weight.to_vec();
        let mut coverage = None;
        let mut flow_scale = 1.0;
        let (mut rows, default, kind) = match &problem.objective {
            Objective::MinimizeImpedance {
                transform,
                unserved_impedance,
            } => {
                let (rows, default) =
                    self.impedance_rows(transform, self.unserved(*unserved_impedance)?)?;
                (rows, default, Kind::Impedance)
            }
            Objective::MinimizeCost {
                impedance_cost,
                transform,
                unserved_impedance,
            } => {
                ensure!(
                    impedance_cost.is_finite() && *impedance_cost >= 0.0,
                    "the impedance cost must be non-negative"
                );
                let (rows, default) =
                    self.impedance_rows(transform, self.unserved(*unserved_impedance)?)?;
                weight.iter_mut().for_each(|value| *value *= impedance_cost);
                flow_scale = *impedance_cost;
                (rows, default, Kind::Cost)
            }
            Objective::MaximizeCoverage { coverage: rule, .. } => {
                let rows = self.coverage_rows(rule)?;
                coverage = Some(Arc::new(rows.clone()));
                (rows, 1.0, Kind::Coverage)
            }
            Objective::MaximizeAttendance { decay } => {
                (self.attendance_rows(decay)?, 1.0, Kind::Attendance)
            }
            _ => bail!("not a min-sum objective"),
        };
        if kind != Kind::Cost {
            ensure!(
                problem.facilities.is_some() || problem.budget.is_some() || count.is_some(),
                "the problem needs a facility count or a budget"
            );
        }
        let total: f64 = weight.iter().sum();
        let mut default = vec![default; rows_n];
        let mut constraints = Vec::new();
        if !problem.require_coverage.is_empty() {
            ensure!(
                !problem.capacitated && problem.equity.is_none(),
                "required coverage cannot be combined with capacities or equity"
            );
            // Heavier than anything the objective can gain, so required
            // coverage is settled first.
            let mut penalty = 1.0;
            for row in 0..rows_n {
                penalty += weight[row] * default[row] as f64;
            }
            if kind == Kind::Cost {
                penalty += sites
                    .free
                    .iter()
                    .map(|&site| self.candidates[site as usize].fixed_cost)
                    .sum::<f64>();
            }
            for rule in &problem.require_coverage {
                let extra = self.coverage_rows(rule)?;
                let start = rows.rows();
                rows.append(&extra);
                constraints.push(start..start + rows_n);
                weight.extend(std::iter::repeat_n(penalty, rows_n));
                default.extend(std::iter::repeat_n(1.0, rows_n));
            }
        }
        let inst = self.minsum(rows, weight, default, &sites, kind == Kind::Cost);
        Ok(Family {
            inst,
            kind,
            main: rows_n,
            constraints,
            weight: total,
            coverage,
            flow_scale,
        })
    }

    fn capacities(&self) -> Vec<f64> {
        self.candidates
            .iter()
            .map(|site| site.capacity.unwrap_or(f64::INFINITY))
            .collect()
    }

    fn groups(&self, equity: &Equity, row_weight: &[f64]) -> Result<Groups> {
        let (of, count): (Vec<u32>, usize) = match equity.groups {
            EquityGroups::Segment => (
                self.rows
                    .iter()
                    .map(|row| self.segment_of[row.demand as usize] as u32)
                    .collect(),
                self.segments.len(),
            ),
            EquityGroups::Mode => {
                ensure!(
                    self.rows.iter().all(|row| row.class != NO_CLASS),
                    "equity over modes needs the shares combination"
                );
                (
                    self.rows.iter().map(|row| row.class as u32).collect(),
                    self.mode_count(),
                )
            }
        };
        Ok(Groups::new(of, row_weight.to_vec(), count, equity.blend))
    }

    /// One solve of a family instance under the problem's variant.
    /// Returns the outcome in objective terms.
    fn solve_variant(
        &self,
        family: &Family,
        problem: &Problem,
        row_weight: &[f64],
        options: &SolveOptions,
        effort: Effort,
    ) -> Result<Picked> {
        let mut flows = None;
        let (outcome, name, sense, value, bound, violations) = if problem.capacitated {
            ensure!(
                problem.equity.is_none(),
                "equity cannot be combined with capacities"
            );
            // Capacities in the units of the instance weights, and the
            // flows back in demand weight.
            let scale = family.flow_scale;
            let capacities = self
                .capacities()
                .into_iter()
                .map(|capacity| {
                    if capacity.is_finite() {
                        capacity * scale
                    } else {
                        capacity
                    }
                })
                .collect::<Vec<_>>();
            let (outcome, mut allocation) =
                capacity::solve(&family.inst, &capacities, options, effort == Effort::Full);
            if scale > 0.0 && scale != 1.0 {
                for flow in &mut allocation.flows {
                    flow.2 /= scale;
                }
            }
            flows = Some(allocation.flows);
            let value = family.value(outcome.cost);
            let bound = outcome.bound.map(|bound| family.value(bound));
            (outcome, family.name(), family.sense(), value, bound, vec![])
        } else if let Some(spec) = &problem.equity {
            ensure!(
                family.kind != Kind::Cost,
                "equity cannot be combined with minimize cost"
            );
            let groups = self.groups(spec, row_weight)?;
            let mut inst = family.inst.clone();
            let outcome = equity::solve(&mut inst, &groups, options);
            let name = match family.kind {
                Kind::Impedance => "equity_mean_impedance",
                Kind::Coverage => "equity_uncovered_share",
                _ => "equity_lost_attendance_share",
            };
            let (value, bound) = (outcome.cost, outcome.bound);
            (outcome, name, Sense::Minimize, value, bound, vec![])
        } else {
            let constrained = !family.constraints.is_empty();
            let outcome = if constrained {
                // The penalty rows swamp the Lagrangian; bound below.
                let quiet = SolveOptions {
                    bounds: false,
                    ..options.clone()
                };
                search::solve(&family.inst, &quiet, None, effort)
            } else {
                search::solve(&family.inst, options, None, effort)
            };
            let state = State::from_set(&family.inst, &outcome.set);
            let (main, violations) = family.split(&state, row_weight);
            let feasible = violations.iter().all(|weight| *weight <= 0.0);
            let mut bound = outcome.bound;
            if constrained && options.bounds && !outcome.optimal {
                // Dropping the requirement relaxes the problem, so the
                // bound of the free problem holds.
                let mut free = problem.clone();
                free.require_coverage.clear();
                let relaxed = self.family(&free, row_weight, Some(family.inst.max_count))?;
                let start = State::from_set(&relaxed.inst, &outcome.set);
                let result = lagrangian(
                    &relaxed.inst,
                    &start,
                    start.cost(&relaxed.inst),
                    None,
                    bound_iterations(&relaxed.inst, options),
                    None,
                );
                bound = Some(result.value);
            }
            let bound = bound
                .filter(|_| feasible)
                .map(|bound| family.value(bound.min(main)));
            (
                outcome,
                family.name(),
                family.sense(),
                family.value(main),
                bound,
                violations,
            )
        };
        let feasible = violations.iter().all(|weight| *weight <= 0.0);
        let status = if !feasible {
            SolveStatus::Infeasible
        } else if outcome.optimal {
            SolveStatus::Optimal
        } else {
            SolveStatus::Feasible
        };
        Ok(Picked {
            set: outcome.set,
            name,
            sense,
            value,
            bound,
            status,
            coverage: family.coverage.clone(),
            captured: None,
            captured_by_site: None,
            flows,
            violations,
            curve: Vec::new(),
            stats: outcome.stats,
            profile: outcome.profile,
        })
    }

    fn solve_family(
        &self,
        problem: &Problem,
        row_weight: &[f64],
        options: &SolveOptions,
    ) -> Result<Picked> {
        let family = self.family(problem, row_weight, None)?;
        let mut picked = self.solve_variant(&family, problem, row_weight, options, Effort::Full)?;
        let Some(range) = problem.curve else {
            return Ok(picked);
        };
        let plain = !problem.capacitated && problem.equity.is_none();
        let floor = family.inst.required.len().max(1);
        let counts: Vec<usize> = (range.min.max(floor)
            ..=range
                .max
                .min(family.inst.required.len() + family.inst.free.len()))
            .collect();
        let mut points: Vec<CurvePoint> = if plain {
            // One greedy run seeds every count; each is then improved on
            // its own.
            let mut wide = family.inst.clone();
            wide.max_count = counts.last().copied().unwrap_or(floor);
            let mut prefixes: Vec<Vec<u32>> = vec![Vec::new(); wide.max_count + 1];
            let mut state = State::new(&wide);
            prefixes[state.list.len()] = state.sorted();
            greedy(&wide, &mut state, wide.max_count, None, |state| {
                prefixes[state.list.len()] = state.sorted();
                true
            });
            let quiet = SolveOptions {
                bounds: false,
                ..options.clone()
            };
            let mut solved: Vec<(usize, Outcome)> = counts
                .par_iter()
                .map(|&count| {
                    let mut inst = family.inst.clone();
                    inst.max_count = count;
                    let warm = &prefixes[count.min(state.list.len())];
                    (
                        count,
                        search::solve(&inst, &quiet, Some(warm), Effort::Quick),
                    )
                })
                .collect();
            // More facilities can never cost more: carry a better smaller
            // solution forward.
            for at in 1..solved.len() {
                if !family.inst.has_fixed && solved[at].1.cost > solved[at - 1].1.cost {
                    let mut inst = family.inst.clone();
                    inst.max_count = solved[at].0;
                    let warm = solved[at - 1].1.set.clone();
                    solved[at].1 = search::solve(&inst, &quiet, Some(&warm), Effort::Quick);
                }
            }
            // One relaxation bounds every count; the headline solve's
            // multipliers and those of the range ends cover the curve.
            let mut profiles: Vec<Profile> = picked.profile.clone().into_iter().collect();
            if options.bounds && family.constraints.is_empty() {
                let ends = [solved.first(), solved.last()];
                let extra: Vec<Profile> = ends
                    .par_iter()
                    .flatten()
                    .filter(|end| Some(end.0) != problem.facilities)
                    .map(|end| {
                        let mut inst = family.inst.clone();
                        inst.max_count = end.0;
                        let start = State::from_set(&inst, &end.1.set);
                        let iterations = bound_iterations(&inst, options).div_ceil(2);
                        lagrangian(&inst, &start, end.1.cost, None, iterations, None).profile
                    })
                    .collect();
                profiles.extend(extra);
            }
            let required = family.inst.required.len();
            for (count, outcome) in solved.iter_mut() {
                let slots = count.saturating_sub(required).min(family.inst.free.len());
                outcome.bound = if outcome.optimal {
                    Some(outcome.cost)
                } else {
                    profiles
                        .iter()
                        .map(|profile| profile.bound(slots).min(outcome.cost))
                        .reduce(f64::max)
                };
            }
            solved
                .into_iter()
                .map(|(count, outcome)| {
                    let state = State::from_set(&family.inst, &outcome.set);
                    let (main, violations) = family.split(&state, row_weight);
                    let feasible = violations.iter().all(|weight| *weight <= 0.0);
                    let bound = outcome
                        .bound
                        .filter(|_| feasible)
                        .map(|bound| family.value(bound.min(main)));
                    curve_point(count, family.value(main), bound, outcome.set)
                })
                .collect()
        } else {
            counts
                .par_iter()
                .map(|&count| {
                    let family = self.family(problem, row_weight, Some(count))?;
                    let picked =
                        self.solve_variant(&family, problem, row_weight, options, Effort::Quick)?;
                    Ok(curve_point(count, picked.value, picked.bound, picked.set))
                })
                .collect::<Result<_>>()?
        };
        // Keep the headline solution and its curve point in agreement.
        if let Some(point) = points
            .iter_mut()
            .find(|point| Some(point.facilities) == problem.facilities)
        {
            let better = match picked.sense {
                Sense::Minimize => point.objective < picked.value,
                Sense::Maximize => point.objective > picked.value,
            };
            if better && plain && picked.violations.iter().all(|weight| *weight <= 0.0) {
                picked.value = point.objective;
                picked.set = point.chosen.clone();
                if picked.status == SolveStatus::Optimal {
                    picked.status = SolveStatus::Feasible;
                }
            } else {
                *point = curve_point(
                    point.facilities,
                    picked.value,
                    picked.bound,
                    picked.set.clone(),
                );
            }
        }
        picked.curve = points;
        Ok(picked)
    }

    pub(crate) fn huff(
        &self,
        decay: &Decay,
        outside: f64,
        row_weight: &[f64],
        sites: Sites,
    ) -> Result<Additive> {
        ensure!(
            outside.is_finite() && outside >= 0.0,
            "the outside utility must be non-negative"
        );
        let utility = self.utility_rows(decay)?;
        let rivals: Vec<f64> = (0..utility.rows())
            .into_par_iter()
            .map(|row| {
                outside
                    + utility
                        .iter(row)
                        .filter(|&(site, _)| {
                            self.candidates[site as usize].role == SiteRole::Competitor
                        })
                        .map(|(_, value)| value as f64)
                        .sum::<f64>()
            })
            .collect();
        Ok(Additive {
            cols: Arc::new(utility.transpose(self.candidates.len())),
            weight: row_weight.to_vec(),
            value: Value::Huff { rivals },
            sites,
            concave: true,
        })
    }

    pub(crate) fn picked_additive(
        &self,
        additive: &Additive,
        set: Vec<u32>,
        value: f64,
        bound: Option<f64>,
        optimal: bool,
        name: &'static str,
    ) -> Picked {
        let state = additive.with_set(&set);
        let huff = matches!(additive.value, Value::Huff { .. });
        let captured: Vec<f64> = (0..additive.rows())
            .map(|row| additive.share(row, state.utility[row]))
            .collect();
        let by_site = set
            .iter()
            .map(|&site| {
                additive
                    .cols
                    .iter(site as usize)
                    .map(|(row, utility)| {
                        let row = row as usize;
                        additive.weight[row] * captured[row] * utility as f64
                            / state.utility[row].max(f64::MIN_POSITIVE)
                    })
                    .sum()
            })
            .collect();
        Picked {
            set,
            name,
            sense: Sense::Maximize,
            value,
            bound,
            status: if optimal {
                SolveStatus::Optimal
            } else {
                SolveStatus::Feasible
            },
            coverage: None,
            captured: huff.then_some(captured),
            captured_by_site: huff.then_some(by_site),
            flows: None,
            violations: Vec::new(),
            curve: Vec::new(),
            stats: SearchStats::default(),
            profile: None,
        }
    }

    fn solve_additive(
        &self,
        additive: &Additive,
        problem: &Problem,
        options: &SolveOptions,
        name: &'static str,
    ) -> Result<Picked> {
        let outcome = additive.solve(None, options.exact, options.bounds);
        let mut picked = self.picked_additive(
            additive,
            outcome.set,
            outcome.value,
            outcome.bound,
            outcome.optimal,
            name,
        );
        picked.stats.starts = 1;
        picked.stats.moves = outcome.moves;
        picked.stats.exact_nodes = outcome.nodes;
        if let Some(range) = problem.curve {
            let floor = additive.sites.required.len().max(1);
            let top = range
                .max
                .min(additive.sites.required.len() + additive.sites.free.len());
            let mut prefixes: Vec<Vec<u32>> = vec![Vec::new(); top + 1];
            let mut wide = additive.clone();
            wide.sites.max_count = top;
            let mut state = wide.start();
            prefixes[state.list.len().min(top)] = state.list.clone();
            let mut reached = state.list.len();
            wide.greedy(&mut state, top, |state| {
                prefixes[state.list.len()] = state.list.clone();
                reached = state.list.len();
                true
            });
            let counts: Vec<usize> = (range.min.max(floor)..=top).collect();
            picked.curve = counts
                .par_iter()
                .map(|&count| {
                    if Some(count) == problem.facilities {
                        return curve_point(count, picked.value, picked.bound, picked.set.clone());
                    }
                    let mut narrow = additive.clone();
                    narrow.sites.max_count = count;
                    let outcome =
                        narrow.solve(Some(&prefixes[count.min(reached)]), false, options.bounds);
                    curve_point(count, outcome.value, outcome.bound, outcome.set)
                })
                .collect();
        }
        Ok(picked)
    }

    fn solve_center(
        &self,
        problem: &Problem,
        weighted: bool,
        row_weight: &[f64],
        options: &SolveOptions,
    ) -> Result<Picked> {
        let scale: Vec<f32> = if weighted {
            row_weight.iter().map(|&weight| weight as f32).collect()
        } else {
            vec![1.0; self.rows.len()]
        };
        let cols = Arc::new(self.impedance.transpose(self.candidates.len()));
        let (linear, default) =
            self.impedance_rows(&ImpedanceTransform::Linear, self.unserved(None)?)?;
        let linear = Arc::new(linear);
        let solve_count =
            |count: Option<usize>| -> Result<(Vec<u32>, f64, Option<f64>, SolveStatus, u64)> {
                let sites = self.sites(problem, count)?;
                let center = Center::new(&self.impedance, cols.clone(), scale.clone(), &sites);
                // Spare facilities go where they cut the summed impedance most.
                let mut fill = MinSum::new(
                    Csr::default(),
                    self.candidates.len(),
                    row_weight.to_vec(),
                    vec![default; self.rows.len()],
                );
                fill.rows = linear.clone();
                fill.cols = Arc::new(linear.transpose(self.candidates.len()));
                fill.selectable = sites.selectable.clone();
                fill.required = sites.required.clone();
                fill.free = sites.free.clone();
                fill.max_count = sites.max_count;
                match center.solve(options) {
                    Some(outcome) => {
                        let mut state = State::from_set(&fill, &outcome.set);
                        greedy(&fill, &mut state, fill.max_count, None, |_| true);
                        let status = if outcome.optimal {
                            SolveStatus::Optimal
                        } else {
                            SolveStatus::Feasible
                        };
                        let bound = options.bounds.then_some(outcome.bound);
                        Ok((state.sorted(), outcome.radius, bound, status, outcome.nodes))
                    }
                    None => {
                        // Not every reachable point can be served: serve as
                        // many as possible and report the radius over those.
                        let mut reach = self.impedance.clone();
                        reach.val.fill(0.0);
                        let weight = center
                            .active
                            .iter()
                            .map(|&active| if active { 1.0 } else { 0.0 })
                            .collect();
                        let inst =
                            self.minsum(reach, weight, vec![1.0; self.rows.len()], &sites, false);
                        let outcome = search::solve(&inst, options, None, Effort::Quick);
                        let (radius, _) = center.radius_of(&outcome.set);
                        Ok((outcome.set, radius, None, SolveStatus::Infeasible, 0))
                    }
                }
            };
        let (set, radius, bound, status, nodes) = solve_count(None)?;
        let mut curve = Vec::new();
        if let Some(range) = problem.curve {
            let sites = self.sites(problem, None)?;
            let floor = sites.required.len().max(1);
            let counts: Vec<usize> = (range.min.max(floor)
                ..=range.max.min(sites.required.len() + sites.free.len()))
                .collect();
            curve = counts
                .par_iter()
                .map(|&count| {
                    if Some(count) == problem.facilities {
                        return Ok(curve_point(count, radius, bound, set.clone()));
                    }
                    let (set, radius, bound, _, _) = solve_count(Some(count))?;
                    Ok(curve_point(count, radius, bound, set))
                })
                .collect::<Result<_>>()?;
        }
        Ok(Picked {
            set,
            name: if weighted {
                "max_weighted_impedance"
            } else {
                "max_impedance"
            },
            sense: Sense::Minimize,
            value: radius,
            bound,
            status,
            coverage: None,
            captured: None,
            captured_by_site: None,
            flows: None,
            violations: Vec::new(),
            curve,
            stats: SearchStats {
                starts: 1,
                exact_nodes: nodes,
                ..SearchStats::default()
            },
            profile: None,
        })
    }
}
