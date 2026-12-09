//! Orchestrates greedy, local search, restarts, the bound and the exact
//! search for one min-sum instance.

use rayon::prelude::*;

use super::bound::{Profile, lagrangian};
use super::exact;
use super::greedy::greedy;
use super::swap::local_search;
use super::{MinSum, State};
use crate::model::SolveOptions;
use crate::result::SearchStats;
use crate::sparse::Rng;

/// Restarts run per parallel batch. Fixed, so results do not depend on the
/// thread count.
const BATCH: usize = 8;
/// Relative gap below which a solution counts as proven.
pub(crate) const PROVEN_GAP: f64 = 1e-7;

#[derive(Debug, Clone)]
pub(crate) struct Outcome {
    /// Open facilities, ascending.
    pub set: Vec<u32>,
    pub cost: f64,
    pub bound: Option<f64>,
    pub optimal: bool,
    pub stats: SearchStats,
    /// The bound's relaxation, when a bound was computed.
    pub profile: Option<Profile>,
}

/// How much work a solve may spend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Effort {
    /// Local search from one start, plus the bound when enabled.
    Quick,
    /// Restarts and the exact search as well.
    Full,
}

pub(crate) fn max_moves(inst: &MinSum) -> usize {
    4 * inst.free_slots() + 64
}

pub(crate) fn bound_iterations(inst: &MinSum, opts: &SolveOptions) -> usize {
    opts.bound_iterations.unwrap_or(match inst.rows.nnz() {
        0..=200_000 => 300,
        200_001..=2_000_000 => 150,
        _ => 100,
    })
}

fn default_restarts(inst: &MinSum) -> usize {
    match inst.rows.nnz() {
        0..=100_000 => 32,
        100_001..=1_000_000 => 16,
        1_000_001..=5_000_000 => 8,
        _ => 4,
    }
}

pub(crate) fn node_limit(inst: &MinSum, opts: &SolveOptions) -> u64 {
    opts.exact_node_limit
        .unwrap_or((300_000_000 / inst.n_rows().max(1) as u64).clamp(10_000, 5_000_000))
}

pub(crate) fn proven(cost: f64, bound: f64) -> bool {
    cost - bound <= PROVEN_GAP * cost.abs().max(1.0)
}

fn better(cost: f64, set: &[u32], than_cost: f64, than_set: &[u32]) -> bool {
    match cost.total_cmp(&than_cost) {
        std::cmp::Ordering::Less => true,
        std::cmp::Ordering::Greater => false,
        std::cmp::Ordering::Equal => set < than_set,
    }
}

/// One randomized restart from the incumbent: odd streams shake it (close
/// a random part, reopen greedily at random among the best few), even
/// streams rebuild from scratch with the randomized greedy.
fn restart(inst: &MinSum, incumbent: &[u32], seed: u64, stream: u64) -> (Vec<u32>, f64, usize) {
    let mut rng = Rng::new(seed, stream);
    let mut state = if stream % 2 == 1 {
        let mut state = State::from_set(inst, incumbent);
        let mut closable: Vec<u32> = state
            .list
            .iter()
            .copied()
            .filter(|site| !inst.required.contains(site))
            .collect();
        closable.sort_unstable();
        let count = (1 + rng.below((closable.len() / 3).max(1))).min(closable.len());
        for _ in 0..count {
            let site = closable.swap_remove(rng.below(closable.len()));
            state.remove(inst, site);
        }
        state
    } else {
        State::new(inst)
    };
    greedy(inst, &mut state, inst.max_count, Some(&mut rng), |_| true);
    let moves = local_search(inst, &mut state, max_moves(inst));
    let cost = state.cost(inst);
    (state.sorted(), cost, moves)
}

/// Solves `inst`. `warm` replaces the greedy start with a given set.
pub(crate) fn solve(
    inst: &MinSum,
    opts: &SolveOptions,
    warm: Option<&[u32]>,
    effort: Effort,
) -> Outcome {
    let mut stats = SearchStats::default();
    let mut state = match warm {
        Some(set) => State::from_set(inst, set),
        None => State::new(inst),
    };
    greedy(inst, &mut state, inst.max_count, None, |_| true);
    stats.moves += local_search(inst, &mut state, max_moves(inst));
    stats.starts = 1;
    let mut cost = state.cost(inst);
    let mut set = state.sorted();

    // One free slot (or none): the swap neighbourhood is the whole space.
    let trivial = inst.free_slots() <= 1
        || (inst.free.len() <= inst.free_slots() && !inst.has_fixed && inst.budget.is_none());
    if trivial {
        return Outcome {
            set,
            cost,
            bound: Some(cost),
            optimal: true,
            stats,
            profile: None,
        };
    }

    let mut bound = None;
    let mut profile = None;
    if opts.bounds {
        let iterations = match effort {
            Effort::Full => bound_iterations(inst, opts),
            Effort::Quick => bound_iterations(inst, opts).div_ceil(2),
        };
        let result = lagrangian(inst, &state, cost, None, iterations, None);
        stats.bound_iterations = result.iterations;
        if let Some((found, _)) = result.improved {
            let mut other = State::from_set(inst, &found);
            stats.moves += local_search(inst, &mut other, max_moves(inst));
            stats.starts += 1;
            let other_cost = other.cost(inst);
            if other_cost < cost {
                cost = other_cost;
                set = other.sorted();
            }
        }
        bound = Some(result.value.min(cost));
        profile = Some(result.profile);
    }
    let closed = |cost: f64, bound: Option<f64>| bound.is_some_and(|bound| proven(cost, bound));

    if effort == Effort::Full && !closed(cost, bound) {
        let restarts = opts.restarts.unwrap_or_else(|| default_restarts(inst));
        let mut done = 0;
        while done < restarts && !closed(cost, bound) {
            let batch = BATCH.min(restarts - done);
            let results: Vec<(Vec<u32>, f64, usize)> = (0..batch)
                .into_par_iter()
                .map(|at| restart(inst, &set, opts.seed, (done + at) as u64 + 1))
                .collect();
            for (found, found_cost, moves) in results {
                stats.moves += moves;
                stats.starts += 1;
                if better(found_cost, &found, cost, &set) {
                    cost = found_cost;
                    set = found;
                }
            }
            done += batch;
        }
    }

    let mut optimal = closed(cost, bound);
    if effort == Effort::Full && !optimal && opts.exact && exact::fits(inst) {
        let limit = node_limit(inst, opts);
        let result = exact::branch_and_bound(inst, cost, limit, &exact::weighted_sum(inst));
        stats.exact_nodes = result.nodes;
        if let Some((found, found_cost)) = result.improved {
            cost = found_cost;
            set = found;
        }
        if result.complete {
            optimal = true;
            bound = Some(cost);
        }
    }
    if optimal {
        bound = Some(cost);
    }
    Outcome {
        set,
        cost,
        bound,
        optimal,
        stats,
        profile,
    }
}
