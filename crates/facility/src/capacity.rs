//! Capacitated location: which facilities to open when each serves a
//! limited demand weight.
//!
//! A set is priced by the exact transport allocation. The search builds a
//! start with a capacity-aware lazy greedy, then repeatedly prices the
//! most promising swaps (ranked by a cheap capacity-truncated estimate) by
//! transport, in parallel. Small instances are enumerated; the bound is
//! the Lagrangian bound with capacities in the relaxed problem.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rayon::prelude::*;

use crate::minsum::bound::lagrangian;
use crate::minsum::search::{Outcome, bound_iterations, proven};
use crate::minsum::{MinSum, State};
use crate::model::SolveOptions;
use crate::result::SearchStats;
use crate::sparse::{NONE, Total};
use crate::transport::{Transport, transport};

/// Most subgradient iterations of the capacitated bound, unless asked for.
const CAPACITY_BOUND_ITERATIONS: usize = 80;

/// Cost saved by opening `site` when every row currently pays
/// `unit_cost` per weight: the best rows that fit its capacity. With
/// `apply`, the rows taken get their new unit cost.
fn truncated_gain(
    inst: &MinSum,
    unit_cost: &mut [f32],
    site: u32,
    room: f64,
    scratch: &mut Vec<(f32, u32)>,
    apply: bool,
) -> f64 {
    scratch.clear();
    for (row, cost) in inst.cols.iter(site as usize) {
        let saving = unit_cost[row as usize] - cost;
        if saving > 0.0 && inst.weight[row as usize] > 0.0 {
            scratch.push((saving, row));
        }
    }
    scratch.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut left = room;
    let mut gain = 0.0;
    for &(saving, row) in scratch.iter() {
        if left <= 0.0 {
            break;
        }
        let weight = inst.weight[row as usize];
        let take = weight.min(left);
        gain += saving as f64 * take;
        left -= take;
        if apply {
            unit_cost[row as usize] -= saving * (take / weight) as f32;
        }
    }
    gain
}

fn evaluate(inst: &MinSum, capacity: &[f64], set: &[u32]) -> f64 {
    let fixed: f64 = set.iter().map(|&site| inst.fixed[site as usize]).sum();
    transport(inst, capacity, set, false).cost + fixed
}

/// Capacity-aware lazy greedy from the required sites.
fn construct(inst: &MinSum, capacity: &[f64]) -> Vec<u32> {
    let mut set = inst.required.clone();
    let mut unit_cost = inst.default.clone();
    let mut scratch = Vec::new();
    for &site in &inst.required {
        truncated_gain(
            inst,
            &mut unit_cost,
            site,
            capacity[site as usize],
            &mut scratch,
            true,
        );
    }
    let mut spent = 0.0;
    let key = |gain: f64, site: u32| {
        let net = gain - inst.fixed[site as usize];
        Total(match inst.budget {
            Some(_) => net / inst.site_cost[site as usize].max(1e-30),
            None => net,
        })
    };
    let stamp = set.len() as u32;
    let entries: Vec<(Total, Reverse<u32>, u32)> = inst
        .free
        .par_iter()
        .map_init(
            || (unit_cost.clone(), Vec::new()),
            |(unit_cost, scratch), &site| {
                let gain = truncated_gain(
                    inst,
                    unit_cost,
                    site,
                    capacity[site as usize],
                    scratch,
                    false,
                );
                (key(gain, site), Reverse(site), stamp)
            },
        )
        .collect();
    let mut heap = BinaryHeap::from(entries);
    while set.len() < inst.max_count {
        let stamp = set.len() as u32;
        let Some(top) = heap.pop() else { break };
        let site = top.1.0;
        if !inst.fits_budget(spent + inst.site_cost[site as usize]) {
            continue;
        }
        if top.2 != stamp {
            let gain = truncated_gain(
                inst,
                &mut unit_cost,
                site,
                capacity[site as usize],
                &mut scratch,
                false,
            );
            heap.push((key(gain, site), Reverse(site), stamp));
            continue;
        }
        if inst.has_fixed && top.0.0 <= 0.0 {
            break;
        }
        truncated_gain(
            inst,
            &mut unit_cost,
            site,
            capacity[site as usize],
            &mut scratch,
            true,
        );
        spent += inst.site_cost[site as usize];
        set.push(site);
    }
    set.sort_unstable();
    set
}

/// Every feasible set of free sites within the count and budget, when few
/// enough to price them all. Without fixed charges only full-size sets
/// matter, as more capacity never hurts.
fn all_sets(inst: &MinSum) -> Option<Vec<Vec<u32>>> {
    let slots = inst.free_slots();
    let monotone = !inst.has_fixed && inst.budget.is_none();
    let limit = (30_000_000 / inst.n_rows().max(1)).clamp(64, 200_000);
    let mut sets = Vec::new();
    let mut stack: Vec<u32> = Vec::new();
    fn walk(
        inst: &MinSum,
        from: usize,
        slots: usize,
        monotone: bool,
        spent: f64,
        stack: &mut Vec<u32>,
        sets: &mut Vec<Vec<u32>>,
        limit: usize,
    ) -> bool {
        if !monotone || stack.len() == slots {
            if sets.len() >= limit {
                return false;
            }
            sets.push(stack.clone());
        }
        if stack.len() == slots {
            return true;
        }
        for at in from..inst.free.len() {
            if monotone && inst.free.len() - at < slots - stack.len() {
                break;
            }
            let site = inst.free[at];
            let cost = inst.site_cost[site as usize];
            if !inst.fits_budget(spent + cost) {
                continue;
            }
            stack.push(site);
            let fine = walk(
                inst,
                at + 1,
                slots,
                monotone,
                spent + cost,
                stack,
                sets,
                limit,
            );
            stack.pop();
            if !fine {
                return false;
            }
        }
        true
    }
    walk(inst, 0, slots, monotone, 0.0, &mut stack, &mut sets, limit).then_some(sets)
}

/// Solves the capacitated instance. Returns the outcome and the final
/// allocation with flows.
pub(crate) fn solve(
    inst: &MinSum,
    capacity: &[f64],
    opts: &SolveOptions,
    exhaustive: bool,
) -> (Outcome, Transport) {
    let mut stats = SearchStats {
        starts: 1,
        ..SearchStats::default()
    };
    let mut set = construct(inst, capacity);
    let mut cost = evaluate(inst, capacity, &set);
    let mut is_required = vec![false; inst.n_cand()];
    for &site in &inst.required {
        is_required[site as usize] = true;
    }
    let per_round = (250_000 / (inst.n_rows() + 1)).clamp(6, 2048);
    let mut evaluations = (4_000_000 / (inst.n_rows() + 1)).max(24);
    for _ in 0..2 * inst.free_slots() + 10 {
        if evaluations < per_round {
            break;
        }
        evaluations -= per_round;
        let priced = transport(inst, capacity, &set, false);
        let state = State::from_set(inst, &set);
        let mut position = vec![NONE; inst.n_cand()];
        for (index, &site) in set.iter().enumerate() {
            position[site as usize] = index as u32;
        }
        let mut loss = vec![0.0f64; set.len()];
        for row in 0..inst.n_rows() {
            if state.p1[row] != NONE {
                loss[position[state.p1[row] as usize] as usize] +=
                    inst.weight[row] * (state.d2[row] - state.d1[row]) as f64;
            }
        }
        let gains: Vec<(u32, f64)> = inst
            .free
            .par_iter()
            .filter(|&&site| !state.open[site as usize])
            .map_init(
                || (priced.unit_cost.clone(), Vec::new()),
                |(unit_cost, scratch), &site| {
                    let gain = truncated_gain(
                        inst,
                        unit_cost,
                        site,
                        capacity[site as usize],
                        scratch,
                        false,
                    );
                    (site, gain - inst.fixed[site as usize])
                },
            )
            .collect();
        let spent: f64 = set.iter().map(|&site| inst.site_cost[site as usize]).sum();
        // (estimated profit, entering, leaving)
        let mut moves: Vec<(f64, u32, u32)> = Vec::new();
        for &(entering, gain) in &gains {
            let added = spent + inst.site_cost[entering as usize];
            if set.len() < inst.max_count && inst.fits_budget(added) {
                moves.push((gain, entering, NONE));
            }
            for (at, &leaving) in set.iter().enumerate() {
                if !is_required[leaving as usize]
                    && inst.fits_budget(added - inst.site_cost[leaving as usize])
                {
                    moves.push((
                        gain + inst.fixed[leaving as usize] - loss[at],
                        entering,
                        leaving,
                    ));
                }
            }
        }
        if inst.has_fixed {
            for (at, &leaving) in set.iter().enumerate() {
                if !is_required[leaving as usize] {
                    moves.push((inst.fixed[leaving as usize] - loss[at], NONE, leaving));
                }
            }
        }
        moves.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then((a.1, a.2).cmp(&(b.1, b.2))));
        moves.truncate(per_round);
        let apply = |entering: u32, leaving: u32| -> Vec<u32> {
            let mut next: Vec<u32> = set
                .iter()
                .copied()
                .filter(|&site| site != leaving)
                .collect();
            if entering != NONE {
                next.push(entering);
            }
            next.sort_unstable();
            next
        };
        let best = moves
            .par_iter()
            .map(|&(_, entering, leaving)| {
                let next = apply(entering, leaving);
                (Total(evaluate(inst, capacity, &next)), entering, leaving)
            })
            .min();
        match best {
            Some((Total(next_cost), entering, leaving))
                if next_cost < cost - 1e-10 * cost.abs().max(1.0) =>
            {
                set = apply(entering, leaving);
                cost = next_cost;
                stats.moves += 1;
            }
            _ => break,
        }
    }

    let mut bound = None;
    if opts.bounds {
        let state = State::from_set(inst, &set);
        let result = lagrangian(
            inst,
            &state,
            cost,
            Some(capacity),
            // Every iteration sorts each column for its knapsack.
            bound_iterations(inst, opts).min(CAPACITY_BOUND_ITERATIONS),
            None,
        );
        stats.bound_iterations = result.iterations;
        bound = Some(result.value.min(cost));
    }
    let mut optimal = bound.is_some_and(|bound| proven(cost, bound));
    if !optimal
        && exhaustive
        && opts.exact
        && let Some(sets) = all_sets(inst)
    {
        stats.exact_nodes = sets.len() as u64;
        let best = sets
            .par_iter()
            .map(|free| {
                let mut full = inst.required.clone();
                full.extend_from_slice(free);
                full.sort_unstable();
                (Total(evaluate(inst, capacity, &full)), full)
            })
            .min();
        if let Some((Total(found), found_set)) = best {
            if found < cost - 1e-12 * cost.abs().max(1.0) {
                cost = found;
                set = found_set;
            }
            optimal = true;
            bound = Some(cost);
        }
    }
    let allocation = transport(inst, capacity, &set, true);
    optimal &= allocation.exact;
    (
        Outcome {
            set,
            cost,
            bound,
            optimal,
            stats,
            profile: None,
        },
        allocation,
    )
}
