//! Objectives of the form `Σ weight · G(Σ over open utilities)`: Huff
//! market share (`G(u) = u / (u + rivals)`) and backup coverage
//! (`G` = credit for the number of covering facilities).
//!
//! When `G` is concave the objective is monotone submodular: the greedy is
//! lazy and the marginal gains of any solution bound the optimum.

use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::sync::Arc;

use rayon::prelude::*;

use crate::build::Sites;
use crate::sparse::{Csr, Total, par_sum};

#[derive(Debug, Clone)]
pub(crate) enum Value {
    /// Captured share against the per-row utility of rivals and of staying
    /// away.
    Huff { rivals: Vec<f64> },
    /// `credit[k]` for `k` covering facilities, capped at the last entry.
    Levels { credit: Vec<f64> },
}

#[derive(Debug, Clone)]
pub(crate) struct Additive {
    /// Candidate → (row, utility).
    pub cols: Arc<Csr>,
    pub weight: Vec<f64>,
    pub value: Value,
    pub sites: Sites,
    pub concave: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct Open {
    pub open: Vec<bool>,
    pub list: Vec<u32>,
    /// Summed utility of open facilities per row.
    pub utility: Vec<f64>,
    pub spent: f64,
}

pub(crate) struct AdditiveOutcome {
    pub set: Vec<u32>,
    pub value: f64,
    /// Upper bound on the optimum.
    pub bound: Option<f64>,
    pub optimal: bool,
    pub moves: usize,
    pub nodes: u64,
}

impl Additive {
    pub fn rows(&self) -> usize {
        self.weight.len()
    }

    #[inline]
    pub fn share(&self, row: usize, utility: f64) -> f64 {
        match &self.value {
            Value::Huff { rivals } => {
                if utility <= 0.0 {
                    0.0
                } else {
                    utility / (utility + rivals[row])
                }
            }
            Value::Levels { credit } => {
                credit[(utility.round().max(0.0) as usize).min(credit.len() - 1)]
            }
        }
    }

    pub fn start(&self) -> Open {
        let mut state = Open {
            open: vec![false; self.sites.selectable.len()],
            list: Vec::new(),
            utility: vec![0.0; self.rows()],
            spent: 0.0,
        };
        for &site in &self.sites.required {
            self.add(&mut state, site);
        }
        state
    }

    pub fn with_set(&self, set: &[u32]) -> Open {
        let mut state = self.start();
        for &site in set {
            if !state.open[site as usize] {
                self.add(&mut state, site);
            }
        }
        state
    }

    pub fn add(&self, state: &mut Open, site: u32) {
        state.open[site as usize] = true;
        state.list.push(site);
        state.spent += self.sites.site_cost[site as usize];
        for (row, utility) in self.cols.iter(site as usize) {
            state.utility[row as usize] += utility as f64;
        }
    }

    pub fn remove(&self, state: &mut Open, site: u32) {
        state.open[site as usize] = false;
        state.list.retain(|&other| other != site);
        state.spent -= self.sites.site_cost[site as usize];
        for (row, utility) in self.cols.iter(site as usize) {
            state.utility[row as usize] -= utility as f64;
        }
    }

    pub fn total(&self, utility: &[f64]) -> f64 {
        par_sum(self.rows(), |row| {
            self.weight[row] * self.share(row, utility[row])
        })
    }

    /// Value gained by opening `site`.
    pub fn gain(&self, utility: &[f64], site: u32) -> f64 {
        let mut gain = 0.0;
        for (row, add) in self.cols.iter(site as usize) {
            let row = row as usize;
            let before = utility[row];
            gain +=
                self.weight[row] * (self.share(row, before + add as f64) - self.share(row, before));
        }
        gain
    }

    fn key(&self, state: &Open, site: u32) -> Total {
        let gain = self.gain(&state.utility, site);
        Total(match self.sites.budget {
            Some(_) => gain / self.sites.site_cost[site as usize].max(1e-30),
            None => gain,
        })
    }

    /// Greedy additions up to `limit` open facilities. Lazy when concave,
    /// otherwise every candidate is re-priced each step.
    pub fn greedy(&self, state: &mut Open, limit: usize, mut each: impl FnMut(&Open) -> bool) {
        let limit = limit.min(self.sites.max_count);
        let mut heap: BinaryHeap<(Total, Reverse<u32>, u32)> = BinaryHeap::new();
        let mut seeded = false;
        while state.list.len() < limit {
            let stamp = state.list.len() as u32;
            if !self.concave || !seeded {
                let current: &Open = state;
                let entries: Vec<(Total, Reverse<u32>, u32)> = self
                    .sites
                    .free
                    .par_iter()
                    .filter(|&&site| !current.open[site as usize])
                    .map(|&site| (self.key(current, site), Reverse(site), stamp))
                    .collect();
                heap = BinaryHeap::from(entries);
                seeded = true;
            }
            let mut chosen = None;
            while let Some(top) = heap.pop() {
                let site = top.1.0;
                if !self
                    .sites
                    .fits_budget(state.spent + self.sites.site_cost[site as usize])
                {
                    continue;
                }
                if top.2 == stamp {
                    chosen = Some(site);
                    break;
                }
                heap.push((self.key(state, site), Reverse(site), stamp));
            }
            let Some(site) = chosen else { break };
            self.add(state, site);
            if !each(state) {
                break;
            }
        }
    }

    /// Swap local search: for each open facility in turn, close it and
    /// price every replacement in parallel; take the best when it
    /// improves. Stops after a pass without improvement.
    pub fn local_search(&self, state: &mut Open, max_passes: usize) -> usize {
        let mut moves = 0;
        let mut value = self.total(&state.utility);
        for _ in 0..max_passes {
            let mut improved = false;
            let mut order = state.list.clone();
            order.sort_unstable();
            for leaving in order {
                if self.sites.required.contains(&leaving) || !state.open[leaving as usize] {
                    continue;
                }
                self.remove(state, leaving);
                let current: &Open = state;
                let best = self
                    .sites
                    .free
                    .par_iter()
                    .filter(|&&site| {
                        !current.open[site as usize]
                            && self
                                .sites
                                .fits_budget(current.spent + self.sites.site_cost[site as usize])
                    })
                    .map(|&site| (Total(self.gain(&current.utility, site)), Reverse(site)))
                    .max();
                let entering = match best {
                    Some((_, Reverse(site))) => site,
                    None => leaving,
                };
                self.add(state, entering);
                if entering == leaving {
                    continue;
                }
                let next = self.total(&state.utility);
                if next > value + 1e-10 * value.abs().max(1.0) {
                    value = next;
                    moves += 1;
                    improved = true;
                } else {
                    self.remove(state, entering);
                    self.add(state, leaving);
                }
            }
            if !improved {
                break;
            }
        }
        // Removals and re-additions leave rounding residue; rebuild.
        let mut set = state.list.clone();
        set.sort_unstable();
        *state = self.with_set(&set);
        moves
    }

    /// Upper bound from the marginal gains of `state`: the optimum adds at
    /// most the best gains that fit the free slots (or, fractionally, the
    /// budget). Valid for concave values only.
    pub fn online_bound(&self, state: &Open) -> Option<f64> {
        if !self.concave {
            return None;
        }
        let mut gains: Vec<(f64, u32)> = self
            .sites
            .free
            .par_iter()
            .filter(|&&site| !state.open[site as usize])
            .map(|&site| (self.gain(&state.utility, site), site))
            .collect();
        let by_count = {
            gains.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
            gains
                .iter()
                .take(self.sites.free_slots())
                .map(|entry| entry.0)
                .sum::<f64>()
        };
        let extra = match self.sites.budget {
            None => by_count,
            Some(budget) => {
                let ratio = |entry: &(f64, u32)| {
                    entry.0 / self.sites.site_cost[entry.1 as usize].max(1e-30)
                };
                gains.sort_unstable_by(|a, b| ratio(b).total_cmp(&ratio(a)).then(a.1.cmp(&b.1)));
                let mut left = budget;
                let mut total = 0.0;
                for entry in &gains {
                    let cost = self.sites.site_cost[entry.1 as usize];
                    if cost <= left {
                        total += entry.0;
                        left -= cost;
                    } else {
                        total += entry.0 * left / cost;
                        break;
                    }
                }
                by_count.min(total)
            }
        };
        Some(self.total(&state.utility) + extra)
    }

    /// Number of subsets the enumeration would visit, when small enough.
    fn subsets(&self) -> Option<u64> {
        let (n, k) = (self.sites.free.len() as u64, self.sites.free_slots() as u64);
        let mut total = 1u64;
        let mut term = 1u64;
        for size in 1..=k {
            term = term.checked_mul(n - size + 1)? / size;
            total = total.checked_add(term)?;
            if total > 50_000_000 {
                return None;
            }
        }
        Some(total)
    }

    /// Exhaustive search over the free candidates when the subset count
    /// times the mean column length stays small.
    fn enumerate(&self, incumbent: f64) -> Option<(Option<Vec<u32>>, u64)> {
        let subsets = self.subsets()?;
        let column = (self.cols.nnz() / self.sites.selectable.len().max(1)).max(1) as u64;
        if subsets.saturating_mul(column) > 200_000_000 {
            return None;
        }
        struct Walk<'a> {
            problem: &'a Additive,
            state: Open,
            best: f64,
            best_set: Option<Vec<u32>>,
            nodes: u64,
        }
        impl Walk<'_> {
            fn visit(&mut self, from: usize, value: f64, slots: usize) {
                self.nodes += 1;
                if value > self.best + 1e-12 * self.best.abs().max(1.0) {
                    self.best = value;
                    self.best_set = Some(self.state.list.clone());
                }
                if slots == 0 {
                    return;
                }
                let problem = self.problem;
                for at in from..problem.sites.free.len() {
                    let site = problem.sites.free[at];
                    let cost = problem.sites.site_cost[site as usize];
                    if !problem.sites.fits_budget(self.state.spent + cost) {
                        continue;
                    }
                    let gain = problem.gain(&self.state.utility, site);
                    problem.add(&mut self.state, site);
                    self.visit(at + 1, value + gain, slots - 1);
                    problem.remove(&mut self.state, site);
                }
            }
        }
        let state = self.start();
        let value = self.total(&state.utility);
        let mut walk = Walk {
            problem: self,
            state,
            best: incumbent,
            best_set: None,
            nodes: 0,
        };
        walk.visit(0, value, self.sites.free_slots());
        Some((walk.best_set, walk.nodes))
    }

    /// Greedy, local search, the gain bound and, for small instances,
    /// enumeration.
    pub fn solve(&self, warm: Option<&[u32]>, exact: bool, bounds: bool) -> AdditiveOutcome {
        let mut state = match warm {
            Some(set) => self.with_set(set),
            None => self.start(),
        };
        self.greedy(&mut state, self.sites.max_count, |_| true);
        let passes = if self.cols.nnz() > 2_000_000 { 2 } else { 8 };
        let moves = self.local_search(&mut state, passes);
        let mut value = self.total(&state.utility);
        let mut set = state.list.clone();
        set.sort_unstable();
        let mut bound = if bounds {
            self.online_bound(&state)
        } else {
            None
        };
        let mut optimal = self.sites.free_slots() <= 1;
        let mut nodes = 0;
        if !optimal
            && exact
            && let Some((found, visited)) = self.enumerate(value)
        {
            nodes = visited;
            if let Some(found) = found {
                let mut found = found;
                found.sort_unstable();
                let found_value = self.total(&self.with_set(&found).utility);
                if found_value > value {
                    value = found_value;
                    set = found;
                }
            }
            optimal = true;
        }
        if optimal {
            bound = Some(value);
        }
        AdditiveOutcome {
            set,
            value,
            bound: bound.map(|bound| bound.max(value)),
            optimal,
            moves,
            nodes,
        }
    }
}
