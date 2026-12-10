//! Lazy greedy construction.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rayon::prelude::*;

use super::{MinSum, State};
use crate::sparse::{Rng, Total};

/// Candidates a randomized step picks among.
const RESTRICTED_LIST: usize = 3;

/// Assignment cost saved by opening `site`.
pub(crate) fn gain(inst: &MinSum, state: &State, site: u32) -> f64 {
    let mut gain = 0.0;
    for (row, cost) in inst.cols.iter(site as usize) {
        let d1 = state.d1[row as usize];
        if cost < d1 {
            gain += inst.weight[row as usize] * (d1 - cost) as f64;
        }
    }
    gain
}

fn key(inst: &MinSum, state: &State, site: u32) -> Total {
    let net = gain(inst, state, site) - inst.fixed[site as usize];
    Total(match inst.budget {
        Some(_) => net / inst.site_cost[site as usize].max(1e-30),
        None => net,
    })
}

/// Opens facilities one at a time by largest saving (per budget unit when
/// a budget applies) until `limit` are open, the budget is used up or, with
/// fixed charges, nothing pays for itself. Savings only shrink as
/// facilities open, so stale heap keys are upper bounds and most
/// candidates are never re-evaluated. With `rng` each step picks at random
/// among the best few. `each` sees the state after every addition and
/// stops the run by returning false.
pub(crate) fn greedy(
    inst: &MinSum,
    state: &mut State,
    limit: usize,
    mut rng: Option<&mut Rng>,
    mut each: impl FnMut(&State) -> bool,
) {
    let limit = limit.min(inst.max_count);
    if state.list.len() >= limit {
        return;
    }
    let stamp = state.list.len() as u32;
    let entries: Vec<(Total, Reverse<u32>, u32)> = inst
        .free
        .par_iter()
        .filter(|&&site| !state.open[site as usize])
        .map(|&site| (key(inst, state, site), Reverse(site), stamp))
        .collect();
    let mut heap = BinaryHeap::from(entries);
    let want = if rng.is_some() { RESTRICTED_LIST } else { 1 };
    let mut fresh = Vec::with_capacity(want);
    while state.list.len() < limit {
        let stamp = state.list.len() as u32;
        fresh.clear();
        while fresh.len() < want {
            let Some(top) = heap.pop() else { break };
            let site = top.1.0;
            if !inst.fits_budget(state.spent + inst.site_cost[site as usize]) {
                continue;
            }
            if top.2 == stamp {
                fresh.push(top);
            } else {
                heap.push((key(inst, state, site), Reverse(site), stamp));
            }
        }
        if fresh.is_empty() {
            break;
        }
        let pick = match rng.as_deref_mut() {
            Some(rng) => rng.below(fresh.len()),
            None => 0,
        };
        let chosen = fresh.swap_remove(pick);
        heap.extend(fresh.drain(..));
        if inst.has_fixed && chosen.0.0 <= 0.0 {
            break;
        }
        state.add(inst, chosen.1.0);
        if !each(state) {
            break;
        }
    }
}
