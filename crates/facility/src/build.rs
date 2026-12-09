//! Turns fused costs and a problem into engine instances.

use anyhow::{Result, ensure};

use crate::fuse::{ModeCost, NO_CLASS, Prepared};
use crate::minsum::MinSum;
use crate::model::*;
use crate::sparse::Csr;

/// Which candidates may open and what they cost.
#[derive(Debug, Clone)]
pub(crate) struct Sites {
    pub selectable: Vec<bool>,
    pub required: Vec<u32>,
    pub free: Vec<u32>,
    pub site_cost: Vec<f64>,
    pub max_count: usize,
    pub budget: Option<f64>,
}

impl Sites {
    pub fn free_slots(&self) -> usize {
        self.max_count
            .saturating_sub(self.required.len())
            .min(self.free.len())
    }

    pub fn fits_budget(&self, spent: f64) -> bool {
        self.budget
            .is_none_or(|budget| spent <= budget * (1.0 + 1e-12) + 1e-12)
    }
}

/// Thresholds of a mode coverage rule, resolved to mode indices.
struct ModeRule {
    require: Require,
    listed: [bool; MAX_MODES],
    max_time: [f32; MAX_MODES],
    max_distance: [f32; MAX_MODES],
}

impl ModeRule {
    fn within(&self, mode: usize, cost: &ModeCost) -> bool {
        self.listed[mode]
            && cost.usable()
            && cost.time <= self.max_time[mode]
            && (self.max_distance[mode] == f32::INFINITY || cost.dist <= self.max_distance[mode])
    }
}

impl Prepared<'_> {
    /// Sites of `problem`. `count` overrides the problem's facility count.
    pub(crate) fn sites(&self, problem: &Problem, count: Option<usize>) -> Result<Sites> {
        let selectable: Vec<bool> = self
            .candidates
            .iter()
            .map(|site| site.role != SiteRole::Competitor)
            .collect();
        let pick = |role: SiteRole| -> Vec<u32> {
            (0..self.candidates.len() as u32)
                .filter(|&site| self.candidates[site as usize].role == role)
                .collect()
        };
        let required = pick(SiteRole::Required);
        let free = pick(SiteRole::Candidate);
        let available = required.len() + free.len();
        ensure!(available > 0, "every candidate is a competitor");
        if let Some(budget) = problem.budget {
            ensure!(
                budget.is_finite() && budget >= 0.0,
                "the budget must be non-negative"
            );
        }
        let max_count = match count.or(problem.facilities) {
            Some(count) => {
                ensure!(count >= 1, "at least one facility is needed");
                ensure!(
                    count >= required.len(),
                    "{} required facilities exceed the facility count {count}",
                    required.len()
                );
                count.min(available)
            }
            None => available,
        };
        let site_cost = self
            .candidates
            .iter()
            .map(|site| match (problem.budget, site.role) {
                (Some(_), SiteRole::Candidate) => site.fixed_cost,
                _ => 0.0,
            })
            .collect();
        Ok(Sites {
            selectable,
            required,
            free,
            site_cost,
            max_count,
            budget: problem.budget,
        })
    }

    /// Weight of every row: the demand weight times the row's share.
    pub(crate) fn row_weights(&self, weights: &[f64]) -> Vec<f64> {
        self.rows
            .iter()
            .map(|row| weights[row.demand as usize] * row.share)
            .collect()
    }

    /// Impedance charged to unserved demand before the transform.
    pub(crate) fn unserved(&self, requested: Option<f64>) -> Result<f64> {
        match requested {
            Some(value) => {
                ensure!(
                    value.is_finite() && value >= 0.0,
                    "the unserved impedance must be non-negative"
                );
                Ok(value)
            }
            None => Ok((2.0 * self.max_impedance).max(1.0)),
        }
    }

    /// Transformed impedance rows and their default, the transformed
    /// unserved impedance. Pairs at or above the default are dropped.
    pub(crate) fn impedance_rows(
        &self,
        transform: &ImpedanceTransform,
        unserved: f64,
    ) -> Result<(Csr, f32)> {
        match *transform {
            ImpedanceTransform::Linear => {}
            ImpedanceTransform::Power { exponent } => ensure!(
                exponent.is_finite() && exponent > 0.0,
                "the power exponent must be positive"
            ),
            ImpedanceTransform::Exponential { rate } => ensure!(
                rate.is_finite() && rate > 0.0,
                "the exponential rate must be positive"
            ),
        }
        let default = transform.apply(unserved) as f32;
        ensure!(
            default.is_finite(),
            "the transformed unserved impedance overflows; lower the rate or exponent"
        );
        let rows = Csr::build(self.rows.len(), |row, out| {
            for (site, impedance) in self.impedance.iter(row) {
                let cost = transform.apply(impedance as f64) as f32;
                if cost < default {
                    out.push((site, cost));
                }
            }
        });
        Ok((rows, default))
    }

    /// Lost attendance `1 − decay(impedance)` per pair; the default is 1.
    pub(crate) fn attendance_rows(&self, decay: &Decay) -> Result<Csr> {
        check_decay(decay)?;
        Ok(Csr::build(self.rows.len(), |row, out| {
            for (site, impedance) in self.impedance.iter(row) {
                let lost = (1.0 - decay.apply(impedance as f64)) as f32;
                if lost < 1.0 {
                    out.push((site, lost));
                }
            }
        }))
    }

    /// Decayed utility per pair, zero entries dropped.
    pub(crate) fn utility_rows(&self, decay: &Decay) -> Result<Csr> {
        check_decay(decay)?;
        Ok(Csr::build(self.rows.len(), |row, out| {
            for (site, impedance) in self.impedance.iter(row) {
                let utility = (decay.apply(impedance as f64)
                    * self.candidates[site as usize].attractiveness)
                    as f32;
                if utility > 0.0 {
                    out.push((site, utility));
                }
            }
        }))
    }

    /// The pairs `rule` covers, as zero-cost entries (the default is 1).
    pub(crate) fn coverage_rows(&self, rule: &CoverageRule) -> Result<Csr> {
        match rule {
            CoverageRule::Impedance { max } => {
                ensure!(
                    max.is_finite() && *max >= 0.0,
                    "the coverage impedance must be non-negative"
                );
                let max = *max as f32;
                Ok(Csr::build(self.rows.len(), |row, out| {
                    for (site, impedance) in self.impedance.iter(row) {
                        if impedance <= max {
                            out.push((site, 0.0));
                        }
                    }
                }))
            }
            CoverageRule::Modes {
                require,
                thresholds,
            } => {
                ensure!(!thresholds.is_empty(), "the coverage rule lists no mode");
                let mut rule = ModeRule {
                    require: *require,
                    listed: [false; MAX_MODES],
                    max_time: [f32::INFINITY; MAX_MODES],
                    max_distance: [f32::INFINITY; MAX_MODES],
                };
                for threshold in thresholds {
                    let mode = self.mode_named(&threshold.mode)?;
                    ensure!(
                        !rule.listed[mode],
                        "mode '{}' has two coverage thresholds",
                        threshold.mode
                    );
                    rule.listed[mode] = true;
                    if let Some(limit) = threshold.max_time_s {
                        rule.max_time[mode] = limit as f32;
                    }
                    if let Some(limit) = threshold.max_distance_m {
                        rule.max_distance[mode] = limit as f32;
                    }
                }
                if let Require::AtLeast { count } = require {
                    ensure!(*count >= 1, "at_least needs a positive count");
                }
                let modes = self.mode_count();
                Ok(Csr::build(self.rows.len(), |row, out| {
                    let row = self.rows[row];
                    let demand = row.demand as usize;
                    let segment = self.segment_of[demand] as usize;
                    let owned = (0..modes)
                        .filter(|&mode| rule.listed[mode] && self.available[segment * modes + mode])
                        .count();
                    self.scan(demand, |site, costs| {
                        let covered = if row.class != NO_CLASS {
                            rule.within(row.class as usize, &costs[row.class as usize])
                        } else {
                            let met = (0..modes)
                                .filter(|&mode| rule.within(mode, &costs[mode]))
                                .count();
                            match rule.require {
                                Require::Any => met >= 1,
                                Require::All => owned > 0 && met == owned,
                                Require::AtLeast { count } => met >= count,
                            }
                        };
                        if covered {
                            out.push((site, 0.0));
                        }
                    });
                }))
            }
        }
    }

    /// A min-sum instance over `rows` with the sites of the problem.
    /// `charge` adds the fixed cost of free sites to the objective.
    pub(crate) fn minsum(
        &self,
        rows: Csr,
        weight: Vec<f64>,
        default: Vec<f32>,
        sites: &Sites,
        charge: bool,
    ) -> MinSum {
        let mut inst = MinSum::new(rows, self.candidates.len(), weight, default);
        inst.selectable = sites.selectable.clone();
        inst.required = sites.required.clone();
        inst.free = sites.free.clone();
        inst.site_cost = sites.site_cost.clone();
        inst.max_count = sites.max_count;
        inst.budget = sites.budget;
        if charge {
            for &site in &sites.free {
                inst.fixed[site as usize] = self.candidates[site as usize].fixed_cost;
            }
            inst.has_fixed = true;
        }
        inst
    }
}

fn check_decay(decay: &Decay) -> Result<()> {
    let positive = |value: f64| value.is_finite() && value > 0.0;
    let valid = match *decay {
        Decay::Linear { cutoff } | Decay::Step { cutoff } => positive(cutoff),
        Decay::Exponential { rate, cutoff } => positive(rate) && cutoff.is_none_or(positive),
        Decay::Power {
            exponent,
            min_impedance,
            cutoff,
        } => positive(exponent) && positive(min_impedance) && cutoff.is_none_or(positive),
        Decay::Gaussian { sigma, cutoff } => positive(sigma) && cutoff.is_none_or(positive),
    };
    ensure!(valid, "the decay parameters must be positive");
    Ok(())
}
