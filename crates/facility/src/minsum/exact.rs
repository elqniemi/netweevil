//! Depth-first branch and bound for small instances.

use super::greedy::gain;
use super::{MinSum, State};

/// Largest dense working matrix, `rows × free candidates`.
const MAX_CELLS: usize = 6_000_000;
const MAX_CANDIDATES: usize = 400;

pub(crate) struct Exact {
    /// A solution better than the incumbent, when one exists.
    pub improved: Option<(Vec<u32>, f64)>,
    /// The search finished, so the better of incumbent and `improved` is
    /// optimal.
    pub complete: bool,
    pub nodes: u64,
}

struct Search<'a> {
    inst: &'a MinSum,
    score: &'a dyn Fn(&[f32], &[f32]) -> f64,
    order: Vec<u32>,
    /// `order.len() × rows` costs, defaults filled in.
    dense: Vec<f32>,
    /// `suffix[k]` holds each row's best cost over `order[k..]`.
    suffix: Vec<f32>,
    slots: usize,
    best: f64,
    best_set: Option<Vec<u32>>,
    chosen: Vec<u32>,
    nodes: u64,
    limit: u64,
    aborted: bool,
}

impl Search<'_> {
    fn tolerance(&self) -> f64 {
        1e-9 * self.best.abs().max(1.0)
    }

    fn dfs(&mut self, k: usize, levels: &mut [Vec<f32>], spent: f64, fixed: f64) {
        self.nodes += 1;
        if self.nodes > self.limit {
            self.aborted = true;
            return;
        }
        let rows = self.inst.n_rows();
        if self.chosen.len() == self.slots || k == self.order.len() {
            return;
        }
        let (current, deeper) = levels.split_first_mut().unwrap();
        // Even opening everything still undecided cannot beat this.
        let suffix = &self.suffix[k * rows..(k + 1) * rows];
        let bound = fixed + (self.score)(current, suffix);
        if bound >= self.best - self.tolerance() {
            return;
        }
        let site = self.order[k];
        let site_cost = self.inst.site_cost[site as usize];
        if self.inst.fits_budget(spent + site_cost) {
            let column = &self.dense[k * rows..(k + 1) * rows];
            let next = &mut deeper[0];
            let fixed = fixed + self.inst.fixed[site as usize];
            for row in 0..rows {
                next[row] = current[row].min(column[row]);
            }
            let cost = fixed + (self.score)(next, next);
            self.chosen.push(site);
            if cost < self.best - self.tolerance() {
                self.best = cost;
                self.best_set = Some(self.chosen.clone());
            }
            self.dfs(k + 1, deeper, spent + site_cost, fixed);
            self.chosen.pop();
            if self.aborted {
                return;
            }
        }
        self.dfs(k + 1, levels, spent, fixed);
    }
}

/// Whether the instance is small enough to attempt.
pub(crate) fn fits(inst: &MinSum) -> bool {
    inst.free.len() <= MAX_CANDIDATES && inst.free.len() * inst.n_rows() <= MAX_CELLS
}

/// The plain objective: weighted sum of the element-wise smaller cost.
pub(crate) fn weighted_sum(inst: &MinSum) -> impl Fn(&[f32], &[f32]) -> f64 + '_ {
    |a, b| {
        let mut total = 0.0;
        for row in 0..a.len() {
            total += inst.weight[row] * a[row].min(b[row]) as f64;
        }
        total
    }
}

/// Searches every subset of the free candidates within the count and
/// budget, pruning branches whose relaxation (everything undecided open,
/// free of charge) cannot beat `incumbent`. `score` prices the
/// element-wise minimum of two cost vectors and must not grow when costs
/// shrink.
pub(crate) fn branch_and_bound(
    inst: &MinSum,
    incumbent: f64,
    node_limit: u64,
    score: &dyn Fn(&[f32], &[f32]) -> f64,
) -> Exact {
    let root = State::new(inst);
    let rows = inst.n_rows();
    let mut order: Vec<(f64, u32)> = inst
        .free
        .iter()
        .map(|&site| (gain(inst, &root, site) - inst.fixed[site as usize], site))
        .collect();
    order.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let order: Vec<u32> = order.into_iter().map(|entry| entry.1).collect();
    let mut dense = vec![0f32; order.len() * rows];
    for (k, &site) in order.iter().enumerate() {
        let column = &mut dense[k * rows..(k + 1) * rows];
        column.copy_from_slice(&inst.default);
        for (row, cost) in inst.cols.iter(site as usize) {
            column[row as usize] = cost;
        }
    }
    let mut suffix = vec![0f32; (order.len() + 1) * rows];
    suffix[order.len() * rows..].copy_from_slice(&inst.default);
    for k in (0..order.len()).rev() {
        let (head, tail) = suffix.split_at_mut((k + 1) * rows);
        for row in 0..rows {
            head[k * rows + row] = tail[row].min(dense[k * rows + row]);
        }
    }
    let slots = inst.free_slots();
    let mut levels = vec![root.d1.clone(); slots + 1];
    let mut search = Search {
        inst,
        score,
        order,
        dense,
        suffix,
        slots,
        best: incumbent,
        best_set: None,
        chosen: Vec::new(),
        nodes: 0,
        limit: node_limit,
        aborted: false,
    };
    search.dfs(0, &mut levels, 0.0, 0.0);
    let improved = search.best_set.map(|mut set| {
        set.extend_from_slice(&inst.required);
        set.sort_unstable();
        (set, search.best)
    });
    Exact {
        improved,
        complete: !search.aborted,
        nodes: search.nodes,
    }
}
