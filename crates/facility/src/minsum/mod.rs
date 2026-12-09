//! The min-sum engine behind most problem types.
//!
//! An instance is a sparse matrix of row costs `d(row, candidate)` with a
//! default cost per row for candidates without an entry (always above the
//! entries). The objective is `Σ weight · min over open d + Σ fixed`, which
//! covers p-median (transformed impedance, default = unserved penalty),
//! maximal covering (0 when covered, default 1), attendance (1 − decay)
//! and fixed-charge location. Savings against the default are monotone
//! submodular, which the lazy greedy and the Lagrangian bound rely on.

pub(crate) mod bound;
pub(crate) mod exact;
pub(crate) mod greedy;
pub(crate) mod search;
pub(crate) mod swap;

use std::sync::Arc;

use crate::sparse::{Csr, NONE, par_sum};

#[derive(Debug, Clone)]
pub(crate) struct MinSum {
    /// Row → (candidate, cost).
    pub rows: Arc<Csr>,
    /// Candidate → (row, cost).
    pub cols: Arc<Csr>,
    pub weight: Vec<f64>,
    pub default: Vec<f32>,
    /// Candidates that may be open: free and required ones.
    pub selectable: Vec<bool>,
    pub required: Vec<u32>,
    /// Free candidates, ascending.
    pub free: Vec<u32>,
    /// Objective charge of opening each candidate.
    pub fixed: Vec<f64>,
    /// Budget use of each candidate.
    pub site_cost: Vec<f64>,
    /// Most open facilities, required ones included.
    pub max_count: usize,
    pub budget: Option<f64>,
    pub has_fixed: bool,
}

impl MinSum {
    /// An instance over `rows` in which every candidate is free and
    /// uncharged; the caller sets roles, charges and limits.
    pub fn new(rows: Csr, candidates: usize, weight: Vec<f64>, default: Vec<f32>) -> Self {
        let cols = Arc::new(rows.transpose(candidates));
        Self {
            rows: Arc::new(rows),
            cols,
            weight,
            default,
            selectable: vec![true; candidates],
            required: Vec::new(),
            free: (0..candidates as u32).collect(),
            fixed: vec![0.0; candidates],
            site_cost: vec![0.0; candidates],
            max_count: candidates,
            budget: None,
            has_fixed: false,
        }
    }

    pub fn n_rows(&self) -> usize {
        self.weight.len()
    }

    pub fn n_cand(&self) -> usize {
        self.selectable.len()
    }

    /// Free facilities a solution may hold.
    pub fn free_slots(&self) -> usize {
        self.max_count
            .saturating_sub(self.required.len())
            .min(self.free.len())
    }

    /// Cost when nothing is open.
    pub fn empty_cost(&self) -> f64 {
        par_sum(self.n_rows(), |row| {
            self.weight[row] * self.default[row] as f64
        })
    }

    pub fn fits_budget(&self, spent: f64) -> bool {
        self.budget
            .is_none_or(|budget| spent <= budget * (1.0 + 1e-12) + 1e-12)
    }
}

/// A set of open facilities with each row's best and second-best cost.
#[derive(Debug, Clone)]
pub(crate) struct State {
    pub open: Vec<bool>,
    pub list: Vec<u32>,
    pub d1: Vec<f32>,
    pub d2: Vec<f32>,
    /// Facility giving `d1`, or [`NONE`].
    pub p1: Vec<u32>,
    pub spent: f64,
    pub fixed: f64,
}

impl State {
    /// The required facilities only.
    pub fn new(inst: &MinSum) -> Self {
        let mut state = Self {
            open: vec![false; inst.n_cand()],
            list: Vec::new(),
            d1: inst.default.clone(),
            d2: inst.default.clone(),
            p1: vec![NONE; inst.n_rows()],
            spent: 0.0,
            fixed: 0.0,
        };
        for &site in &inst.required {
            state.add(inst, site);
        }
        state
    }

    /// The required facilities plus the free members of `set`.
    pub fn from_set(inst: &MinSum, set: &[u32]) -> Self {
        let mut state = Self::new(inst);
        for &site in set {
            if !state.open[site as usize] && inst.selectable[site as usize] {
                state.add(inst, site);
            }
        }
        state
    }

    pub fn add(&mut self, inst: &MinSum, site: u32) {
        debug_assert!(!self.open[site as usize]);
        self.open[site as usize] = true;
        self.list.push(site);
        self.spent += inst.site_cost[site as usize];
        self.fixed += inst.fixed[site as usize];
        for (row, cost) in inst.cols.iter(site as usize) {
            let row = row as usize;
            if cost < self.d1[row] {
                self.d2[row] = self.d1[row];
                self.d1[row] = cost;
                self.p1[row] = site;
            } else if cost < self.d2[row] {
                self.d2[row] = cost;
            }
        }
    }

    pub fn remove(&mut self, inst: &MinSum, site: u32) {
        debug_assert!(self.open[site as usize]);
        self.open[site as usize] = false;
        self.list.retain(|&other| other != site);
        self.spent -= inst.site_cost[site as usize];
        self.fixed -= inst.fixed[site as usize];
        for (row, cost) in inst.cols.iter(site as usize) {
            let row = row as usize;
            if cost > self.d2[row] {
                continue;
            }
            let (mut d1, mut d2, mut p1) = (inst.default[row], inst.default[row], NONE);
            for (other, cost) in inst.rows.iter(row) {
                if !self.open[other as usize] {
                    continue;
                }
                if cost < d1 {
                    d2 = d1;
                    d1 = cost;
                    p1 = other;
                } else if cost < d2 {
                    d2 = cost;
                }
            }
            self.d1[row] = d1;
            self.d2[row] = d2;
            self.p1[row] = p1;
        }
    }

    /// Weighted cost of rows `range`.
    pub fn row_cost(&self, inst: &MinSum, range: std::ops::Range<usize>) -> f64 {
        let start = range.start;
        par_sum(range.len(), |at| {
            inst.weight[start + at] * self.d1[start + at] as f64
        })
    }

    /// Full objective: assignment plus fixed charges.
    pub fn cost(&self, inst: &MinSum) -> f64 {
        self.row_cost(inst, 0..inst.n_rows()) + self.fixed
    }

    /// Open facilities, ascending.
    pub fn sorted(&self) -> Vec<u32> {
        let mut set = self.list.clone();
        set.sort_unstable();
        set
    }
}
