//! p-center: minimize the largest impedance to the nearest facility.
//!
//! The optimum is one of the impedance values, and a radius is feasible
//! exactly when `p` facilities cover every row within it. A greedy cover
//! finds feasible radii, an independent set of rows (no candidate covers
//! two of them) proves radii infeasible, and a depth-first cover search
//! settles the radii in between on small instances.

use std::sync::Arc;

use rayon::prelude::*;

use crate::build::Sites;
use crate::minsum::bound::lagrangian;
use crate::minsum::greedy::greedy;
use crate::minsum::search::{bound_iterations, max_moves};
use crate::minsum::swap::local_search;
use crate::minsum::{MinSum, State};
use crate::model::SolveOptions;
use crate::sparse::Csr;

/// Radii the covering local search may examine.
const COVER_CHECKS: usize = 12;

pub(crate) struct Center<'a> {
    /// Row → (candidate, impedance).
    pub rows: &'a Csr,
    /// Candidate → (row, impedance).
    pub cols: Arc<Csr>,
    /// Factor on each row's impedance (1, or the weight).
    pub scale: Vec<f32>,
    /// Rows that take part: reachable by some selectable candidate.
    pub active: Vec<bool>,
    pub sites: &'a Sites,
    /// Free candidates as a mask.
    free: Vec<bool>,
}

pub(crate) struct CenterOutcome {
    pub set: Vec<u32>,
    /// Smallest radius found.
    pub radius: f64,
    /// Proven lower bound on the optimal radius.
    pub bound: f64,
    pub optimal: bool,
    pub nodes: u64,
}

enum Cover {
    Found(Vec<u32>),
    Impossible,
    Unknown,
}

impl<'a> Center<'a> {
    pub fn new(rows: &'a Csr, cols: Arc<Csr>, scale: Vec<f32>, sites: &'a Sites) -> Self {
        let active = (0..rows.rows())
            .into_par_iter()
            .map(|row| {
                scale[row] > 0.0
                    && rows
                        .row(row)
                        .0
                        .iter()
                        .any(|&site| sites.selectable[site as usize])
            })
            .collect();
        let mut free = vec![false; sites.selectable.len()];
        for &site in &sites.free {
            free[site as usize] = true;
        }
        Self {
            rows,
            cols,
            scale,
            active,
            sites,
            free,
        }
    }

    #[inline]
    fn scaled(&self, row: usize, impedance: f32) -> f32 {
        impedance * self.scale[row]
    }

    /// Rows the required facilities already cover within `radius`.
    fn covered_by_required(&self, radius: f32) -> Vec<bool> {
        let mut covered = vec![false; self.rows.rows()];
        for &site in &self.sites.required {
            for (row, impedance) in self.cols.iter(site as usize) {
                if self.scaled(row as usize, impedance) <= radius {
                    covered[row as usize] = true;
                }
            }
        }
        covered
    }

    /// Greedy set cover within `radius`; the free sites used when at most
    /// the free slots suffice.
    fn greedy_cover(&self, radius: f32) -> Option<Vec<u32>> {
        let mut covered = self.covered_by_required(radius);
        let mut left = (0..covered.len())
            .filter(|&row| self.active[row] && !covered[row])
            .count();
        let covered_ref = &covered;
        let counts: Vec<u32> = (0..self.sites.selectable.len())
            .into_par_iter()
            .map(|site| {
                self.cols
                    .iter(site)
                    .filter(|&(row, impedance)| {
                        self.active[row as usize]
                            && !covered_ref[row as usize]
                            && self.scaled(row as usize, impedance) <= radius
                    })
                    .count() as u32
            })
            .collect();
        let mut counts = counts;
        let mut chosen = Vec::new();
        while left > 0 {
            if chosen.len() == self.sites.free_slots() {
                return None;
            }
            let site = *self
                .sites
                .free
                .iter()
                .max_by_key(|&&site| (counts[site as usize], std::cmp::Reverse(site)))?;
            if counts[site as usize] == 0 {
                return None;
            }
            chosen.push(site);
            for (row, impedance) in self.cols.iter(site as usize) {
                let row = row as usize;
                if !self.active[row] || covered[row] || self.scaled(row, impedance) > radius {
                    continue;
                }
                covered[row] = true;
                left -= 1;
                for (other, impedance) in self.rows.iter(row) {
                    if self.scaled(row, impedance) <= radius {
                        counts[other as usize] -= 1;
                    }
                }
            }
        }
        Some(chosen)
    }

    /// Uncovered rows with their free coverers within `radius`, fewest
    /// coverers first.
    fn open_rows(&self, radius: f32) -> Vec<(u32, u32)> {
        let covered = self.covered_by_required(radius);
        let mut rows: Vec<(u32, u32)> = (0..self.rows.rows())
            .into_par_iter()
            .filter(|&row| self.active[row] && !covered[row])
            .map(|row| {
                let coverers = self
                    .rows
                    .iter(row)
                    .filter(|&(site, impedance)| {
                        self.is_free(site) && self.scaled(row, impedance) <= radius
                    })
                    .count() as u32;
                (coverers, row as u32)
            })
            .collect();
        rows.sort_unstable();
        rows
    }

    fn is_free(&self, site: u32) -> bool {
        self.free[site as usize]
    }

    /// Whether more pairwise independent rows exist than free slots, which
    /// proves `radius` infeasible.
    fn proves_infeasible(&self, radius: f32) -> bool {
        let rows = self.open_rows(radius);
        let slots = self.sites.free_slots();
        let mut blocked = vec![false; self.sites.selectable.len()];
        let mut independent = 0;
        for &(coverers, row) in &rows {
            if coverers == 0 {
                return true;
            }
            let row = row as usize;
            let within = |(site, impedance): (u32, f32)| {
                (self.is_free(site) && self.scaled(row, impedance) <= radius).then_some(site)
            };
            if self
                .rows
                .iter(row)
                .filter_map(within)
                .any(|site| blocked[site as usize])
            {
                continue;
            }
            independent += 1;
            if independent > slots {
                return true;
            }
            for site in self.rows.iter(row).filter_map(within) {
                blocked[site as usize] = true;
            }
        }
        false
    }

    /// Exact cover search within `radius`: branch on the coverers of the
    /// uncovered row with the fewest of them.
    fn exact_cover(&self, radius: f32, node_limit: u64, nodes: &mut u64) -> Cover {
        let rows = self.open_rows(radius);
        if rows.first().is_some_and(|row| row.0 == 0) {
            return Cover::Impossible;
        }
        struct Dfs<'c, 'a> {
            center: &'c Center<'a>,
            radius: f32,
            rows: Vec<(u32, u32)>,
            hits: Vec<u32>,
            chosen: Vec<u32>,
            nodes: u64,
            limit: u64,
        }
        impl Dfs<'_, '_> {
            /// `Some(true)` covered, `Some(false)` impossible, `None` out
            /// of nodes.
            fn run(&mut self, from: usize, slots: usize) -> Option<bool> {
                let mut at = from;
                while at < self.rows.len() && self.hits[self.rows[at].1 as usize] > 0 {
                    at += 1;
                }
                if at == self.rows.len() {
                    return Some(true);
                }
                if slots == 0 {
                    return Some(false);
                }
                self.nodes += 1;
                if self.nodes > self.limit {
                    return None;
                }
                let center = self.center;
                let row = self.rows[at].1 as usize;
                let mut options: Vec<(usize, u32)> = center
                    .rows
                    .iter(row)
                    .filter(|&(site, impedance)| {
                        center.is_free(site) && center.scaled(row, impedance) <= self.radius
                    })
                    .map(|(site, _)| {
                        let fresh = center
                            .cols
                            .iter(site as usize)
                            .filter(|&(other, impedance)| {
                                self.hits[other as usize] == 0
                                    && center.active[other as usize]
                                    && center.scaled(other as usize, impedance) <= self.radius
                            })
                            .count();
                        (fresh, site)
                    })
                    .collect();
                options.sort_unstable_by(|a, b| b.0.cmp(&a.0).then(a.1.cmp(&b.1)));
                for (_, site) in options {
                    self.mark(site, true);
                    self.chosen.push(site);
                    match self.run(at + 1, slots - 1) {
                        Some(false) => {}
                        other => return other,
                    }
                    self.chosen.pop();
                    self.mark(site, false);
                }
                Some(false)
            }

            fn mark(&mut self, site: u32, on: bool) {
                let center = self.center;
                for (row, impedance) in center.cols.iter(site as usize) {
                    if center.scaled(row as usize, impedance) <= self.radius {
                        if on {
                            self.hits[row as usize] += 1;
                        } else {
                            self.hits[row as usize] -= 1;
                        }
                    }
                }
            }
        }
        let mut dfs = Dfs {
            center: self,
            radius,
            rows,
            hits: vec![0; self.rows.rows()],
            chosen: Vec::new(),
            nodes: 0,
            limit: node_limit,
        };
        let result = dfs.run(0, self.sites.free_slots());
        *nodes += dfs.nodes;
        match result {
            Some(true) => Cover::Found(dfs.chosen),
            Some(false) => Cover::Impossible,
            None => Cover::Unknown,
        }
    }

    /// Cover search within `radius` as a maximal covering problem: greedy
    /// plus swaps look for a set covering every row, and the Lagrangian
    /// bound proves the radius infeasible when even the relaxation leaves a
    /// row out.
    fn swap_cover(&self, radius: f32, options: &SolveOptions) -> Cover {
        let rows = Csr::build(self.rows.rows(), |row, out| {
            if self.active[row] {
                for (site, impedance) in self.rows.iter(row) {
                    if self.scaled(row, impedance) <= radius {
                        out.push((site, 0.0));
                    }
                }
            }
        });
        let weight = self
            .active
            .iter()
            .map(|&active| if active { 1.0 } else { 0.0 })
            .collect();
        let mut inst = MinSum::new(
            rows,
            self.sites.selectable.len(),
            weight,
            vec![1.0; self.rows.rows()],
        );
        inst.selectable = self.sites.selectable.clone();
        inst.required = self.sites.required.clone();
        inst.free = self.sites.free.clone();
        inst.max_count = self.sites.max_count;
        let mut state = State::new(&inst);
        greedy(&inst, &mut state, inst.max_count, None, |_| true);
        local_search(&inst, &mut state, max_moves(&inst));
        let missed = state.cost(&inst);
        if missed < 0.5 {
            return Cover::Found(
                state
                    .sorted()
                    .into_iter()
                    .filter(|&site| self.free[site as usize])
                    .collect(),
            );
        }
        if !options.bounds {
            return Cover::Unknown;
        }
        // Any positive bound on the uncovered rows settles it.
        let iterations = bound_iterations(&inst, options).div_ceil(2);
        let bound = lagrangian(&inst, &state, missed, None, iterations, Some(1e-3));
        if let Some((set, _)) = bound.improved {
            let mut other = State::from_set(&inst, &set);
            local_search(&inst, &mut other, max_moves(&inst));
            if other.cost(&inst) < 0.5 {
                return Cover::Found(
                    other
                        .sorted()
                        .into_iter()
                        .filter(|&site| self.free[site as usize])
                        .collect(),
                );
            }
        }
        if bound.value > 1e-3 {
            Cover::Impossible
        } else {
            Cover::Unknown
        }
    }

    /// Largest scaled impedance to the nearest member of `set` over active
    /// rows it reaches, and the number of active rows it does not reach.
    pub fn radius_of(&self, set: &[u32]) -> (f64, usize) {
        let mut open = vec![false; self.sites.selectable.len()];
        for &site in set {
            open[site as usize] = true;
        }
        let nearest: Vec<f32> = (0..self.rows.rows())
            .into_par_iter()
            .map(|row| {
                if !self.active[row] {
                    return 0.0;
                }
                self.rows
                    .iter(row)
                    .filter(|&(site, _)| open[site as usize])
                    .map(|(_, impedance)| self.scaled(row, impedance))
                    .fold(f32::INFINITY, f32::min)
            })
            .collect();
        let missed = nearest.iter().filter(|value| value.is_infinite()).count();
        let radius = nearest
            .iter()
            .filter(|value| value.is_finite())
            .fold(0f32, |a, &b| a.max(b));
        (radius as f64, missed)
    }

    /// Searches the sorted radii. `None` when no set within the facility
    /// count reaches every active row.
    pub fn solve(&self, options: &SolveOptions) -> Option<CenterOutcome> {
        let exact = options.exact;
        // Each node scans the columns of one row's coverers.
        let node_cost = (self.rows.nnz() / self.rows.rows().max(1)).max(1)
            * (self.rows.nnz() / self.sites.selectable.len().max(1)).max(1);
        let node_limit = options
            .exact_node_limit
            .unwrap_or((30_000_000 / node_cost as u64).clamp(64, 200_000));
        let mut radii: Vec<f32> = (0..self.rows.rows())
            .into_par_iter()
            .filter(|&row| self.active[row])
            .flat_map_iter(|row| {
                self.rows
                    .iter(row)
                    .filter(|&(site, _)| self.sites.selectable[site as usize])
                    .map(move |(_, impedance)| self.scaled(row, impedance))
            })
            .collect();
        radii.par_sort_unstable_by(f32::total_cmp);
        radii.dedup();
        let mut nodes = 0;
        if radii.is_empty() {
            return Some(CenterOutcome {
                set: self.sites.required.clone(),
                radius: 0.0,
                bound: 0.0,
                optimal: true,
                nodes,
            });
        }
        let last = radii.len() - 1;
        // `hi`: smallest index with a known cover.
        let mut best = match self.greedy_cover(radii[last]) {
            Some(cover) => cover,
            None => {
                if self.proves_infeasible(radii[last]) || !exact {
                    return None;
                }
                match self.exact_cover(radii[last], node_limit, &mut nodes) {
                    Cover::Found(cover) => cover,
                    _ => return None,
                }
            }
        };
        let mut hi = last;
        let (mut low, mut high) = (0, last);
        while low < high {
            let mid = (low + high) / 2;
            match self.greedy_cover(radii[mid]) {
                Some(cover) => {
                    best = cover;
                    hi = mid;
                    high = mid;
                }
                None => low = mid + 1,
            }
        }
        // `lo`: one past the largest index proven infeasible.
        let (mut low, mut high) = (0, hi);
        while low < high {
            let mid = (low + high) / 2;
            if self.proves_infeasible(radii[mid]) {
                low = mid + 1;
            } else {
                high = mid;
            }
        }
        let mut lo = low;
        // Tighten both ends with the covering search.
        let (mut low, mut high) = (lo, hi);
        for _ in 0..COVER_CHECKS {
            if low >= high {
                break;
            }
            let mid = (low + high) / 2;
            match self.swap_cover(radii[mid], options) {
                Cover::Found(cover) => {
                    best = cover;
                    hi = mid;
                    high = mid;
                }
                Cover::Impossible => {
                    lo = lo.max(mid + 1);
                    low = mid + 1;
                }
                Cover::Unknown => low = mid + 1,
            }
        }
        if exact {
            while lo < hi {
                let mid = (lo + hi) / 2;
                match self.exact_cover(radii[mid], node_limit, &mut nodes) {
                    Cover::Found(cover) => {
                        best = cover;
                        hi = mid;
                    }
                    Cover::Impossible => lo = mid + 1,
                    Cover::Unknown => break,
                }
            }
        }
        let mut set = self.sites.required.clone();
        set.extend(best);
        set.sort_unstable();
        Some(CenterOutcome {
            set,
            radius: radii[hi] as f64,
            bound: radii[lo] as f64,
            optimal: lo == hi,
            nodes,
        })
    }
}
