//! Interchange local search: Whitaker's swap pricing with the cached
//! gains, losses and absorbed losses of Resende and Werneck.

use rayon::prelude::*;

use super::{MinSum, State};
use crate::sparse::NONE;

#[derive(Debug, Clone, Copy)]
struct Move {
    profit: f64,
    add: u32,
    drop: u32,
}

impl Move {
    const NOTHING: Self = Self {
        profit: f64::NEG_INFINITY,
        add: NONE,
        drop: NONE,
    };

    /// The better move; ties go to the smaller indices so the choice does
    /// not depend on how the candidates were split over threads.
    fn best(self, other: Self) -> Self {
        match self.profit.total_cmp(&other.profit) {
            std::cmp::Ordering::Greater => self,
            std::cmp::Ordering::Less => other,
            std::cmp::Ordering::Equal => {
                if (self.add, self.drop) <= (other.add, other.drop) {
                    self
                } else {
                    other
                }
            }
        }
    }
}

/// The same search without the cache, for instances whose
/// `candidates × open` table would not fit: every move re-prices all swaps
/// from the columns, in `O(entries + candidates · open)`.
fn pass_search(inst: &MinSum, state: &mut State, max_moves: usize) -> usize {
    let mut position = vec![NONE; inst.n_cand()];
    let mut is_required = vec![false; inst.n_cand()];
    for &site in &inst.required {
        is_required[site as usize] = true;
    }
    let mut moves = 0;
    let mut cost = state.cost(inst);
    while moves < max_moves {
        let open = state.list.len();
        for (index, &site) in state.list.iter().enumerate() {
            position[site as usize] = index as u32;
        }
        // Loss of closing each facility: its rows fall to their second best.
        let mut loss = vec![0.0f64; open];
        for row in 0..inst.n_rows() {
            let site = state.p1[row];
            if site != NONE {
                loss[position[site as usize] as usize] +=
                    inst.weight[row] * (state.d2[row] - state.d1[row]) as f64;
            }
        }
        let removable: Vec<bool> = state
            .list
            .iter()
            .map(|&site| !is_required[site as usize])
            .collect();
        let can_add = open < inst.max_count;
        let current: &State = state;
        let (position_ref, loss_ref, removable_ref) = (&position, &loss, &removable);
        let mut best = inst
            .free
            .par_iter()
            .filter(|&&site| !current.open[site as usize])
            .map_init(
                || (vec![0.0f64; open], Vec::<u32>::new()),
                |(extra, touched), &site| {
                    let mut gain = 0.0;
                    for (row, cost) in inst.cols.iter(site as usize) {
                        let row = row as usize;
                        let d1 = current.d1[row];
                        let absorbed = if cost < d1 {
                            gain += inst.weight[row] * (d1 - cost) as f64;
                            current.d2[row] - d1
                        } else if cost < current.d2[row] {
                            current.d2[row] - cost
                        } else {
                            continue;
                        };
                        let holder = current.p1[row];
                        if holder != NONE {
                            let at = position_ref[holder as usize];
                            if extra[at as usize] == 0.0 {
                                touched.push(at);
                            }
                            extra[at as usize] += inst.weight[row] * absorbed as f64;
                        }
                    }
                    let net = gain - inst.fixed[site as usize];
                    let added = current.spent + inst.site_cost[site as usize];
                    let mut best = Move::NOTHING;
                    if can_add && inst.fits_budget(added) {
                        best = Move {
                            profit: net,
                            add: site,
                            drop: NONE,
                        };
                    }
                    for (at, &leaving) in current.list.iter().enumerate() {
                        if !removable_ref[at]
                            || !inst.fits_budget(added - inst.site_cost[leaving as usize])
                        {
                            continue;
                        }
                        best = best.best(Move {
                            profit: net + inst.fixed[leaving as usize] + extra[at] - loss_ref[at],
                            add: site,
                            drop: leaving,
                        });
                    }
                    for at in touched.drain(..) {
                        extra[at as usize] = 0.0;
                    }
                    best
                },
            )
            .reduce(|| Move::NOTHING, Move::best);
        if inst.has_fixed {
            for (at, &leaving) in state.list.iter().enumerate() {
                if removable[at] {
                    best = best.best(Move {
                        profit: inst.fixed[leaving as usize] - loss[at],
                        add: NONE,
                        drop: leaving,
                    });
                }
            }
        }
        for &site in &state.list {
            position[site as usize] = NONE;
        }
        if best.profit <= 1e-10 * cost.abs().max(1.0) {
            break;
        }
        if best.add != NONE {
            state.add(inst, best.add);
        }
        if best.drop != NONE {
            state.remove(inst, best.drop);
        }
        // Recomputed rather than decremented so rounding cannot accumulate
        // into a cycle of phantom improvements.
        let next = state.cost(inst);
        moves += 1;
        if next >= cost {
            break;
        }
        cost = next;
    }
    moves
}

/// Moves after which the cache is rebuilt before trusting "no move left".
const TRUSTED_MOVES: usize = 64;
/// Largest `free candidates × slots` table kept in memory.
const MAX_CACHE: usize = 40_000_000;

/// Prices of every move for the current state.
///
/// `gain[c]` is what opening candidate `c` saves, `loss[s]` what closing
/// the facility in slot `s` costs, and `extra[c][s]` the part of that loss
/// candidate `c` would absorb; a swap earns `gain − loss + extra`. Each row
/// contributes to these independently, so a move only re-prices the rows
/// whose best or second-best facility changed.
struct Cache<'a> {
    inst: &'a MinSum,
    slots: usize,
    /// Candidate → index among the free candidates, or [`NONE`].
    index: Vec<u32>,
    gain: Vec<f64>,
    loss: Vec<f64>,
    extra: Vec<f64>,
    slot_of: Vec<u32>,
    site_at: Vec<u32>,
    removable: Vec<bool>,
    marked: Vec<bool>,
    affected: Vec<u32>,
}

impl<'a> Cache<'a> {
    fn new(inst: &'a MinSum, slots: usize) -> Self {
        let mut index = vec![NONE; inst.n_cand()];
        for (at, &site) in inst.free.iter().enumerate() {
            index[site as usize] = at as u32;
        }
        Self {
            inst,
            slots,
            index,
            gain: vec![0.0; inst.free.len()],
            loss: vec![0.0; slots],
            extra: vec![0.0; inst.free.len() * slots],
            slot_of: vec![NONE; inst.n_cand()],
            site_at: vec![NONE; slots],
            removable: vec![false; slots],
            marked: vec![false; inst.n_rows()],
            affected: Vec::new(),
        }
    }

    /// Prices everything from scratch.
    fn rebuild(&mut self, state: &State) {
        let inst = self.inst;
        self.slot_of.fill(NONE);
        self.site_at.fill(NONE);
        self.removable.fill(false);
        for (slot, &site) in state.list.iter().enumerate() {
            self.slot_of[site as usize] = slot as u32;
            self.site_at[slot] = site;
            self.removable[slot] = self.index[site as usize] != NONE;
        }
        self.loss.fill(0.0);
        for row in 0..inst.n_rows() {
            let site = state.p1[row];
            if site != NONE {
                self.loss[self.slot_of[site as usize] as usize] +=
                    inst.weight[row] * (state.d2[row] - state.d1[row]) as f64;
            }
        }
        let slot_of = &self.slot_of;
        self.gain
            .par_iter_mut()
            .zip(self.extra.par_chunks_mut(self.slots.max(1)))
            .zip(inst.free.par_iter())
            .for_each(|((gain, extra), &site)| {
                *gain = 0.0;
                extra.fill(0.0);
                if state.open[site as usize] {
                    return;
                }
                for (row, cost) in inst.cols.iter(site as usize) {
                    let row = row as usize;
                    let d1 = state.d1[row];
                    let absorbed = if cost < d1 {
                        *gain += inst.weight[row] * (d1 - cost) as f64;
                        state.d2[row] - d1
                    } else if cost < state.d2[row] {
                        state.d2[row] - cost
                    } else {
                        continue;
                    };
                    let holder = state.p1[row];
                    if holder != NONE {
                        extra[slot_of[holder as usize] as usize] +=
                            inst.weight[row] * absorbed as f64;
                    }
                }
            });
    }

    /// Adds (`sign` 1) or removes (−1) the contributions of one row.
    fn contribute(&mut self, state: &State, row: usize, sign: f64) {
        let inst = self.inst;
        let (d1, d2, holder) = (state.d1[row], state.d2[row], state.p1[row]);
        let weight = sign * inst.weight[row];
        let slot = if holder != NONE {
            let slot = self.slot_of[holder as usize] as usize;
            self.loss[slot] += weight * (d2 - d1) as f64;
            slot
        } else {
            0
        };
        for (site, cost) in inst.rows.iter(row) {
            let at = self.index[site as usize];
            if at == NONE || state.open[site as usize] || cost >= d2 {
                continue;
            }
            let at = at as usize;
            let absorbed = if cost < d1 {
                self.gain[at] += weight * (d1 - cost) as f64;
                d2 - d1
            } else {
                d2 - cost
            };
            if holder != NONE {
                self.extra[at * self.slots + slot] += weight * absorbed as f64;
            }
        }
    }

    fn best(&self, state: &State) -> Move {
        let inst = self.inst;
        let can_add = state.list.len() < inst.max_count;
        let mut best = inst
            .free
            .par_iter()
            .enumerate()
            .filter(|&(_, &site)| !state.open[site as usize])
            .map(|(at, &site)| {
                let net = self.gain[at] - inst.fixed[site as usize];
                let added = state.spent + inst.site_cost[site as usize];
                let mut best = Move::NOTHING;
                if can_add && inst.fits_budget(added) {
                    best = Move {
                        profit: net,
                        add: site,
                        drop: NONE,
                    };
                }
                let extra = &self.extra[at * self.slots..(at + 1) * self.slots];
                for slot in 0..self.slots {
                    if !self.removable[slot] {
                        continue;
                    }
                    let leaving = self.site_at[slot];
                    if !inst.fits_budget(added - inst.site_cost[leaving as usize]) {
                        continue;
                    }
                    best = best.best(Move {
                        profit: net + inst.fixed[leaving as usize] + extra[slot] - self.loss[slot],
                        add: site,
                        drop: leaving,
                    });
                }
                best
            })
            .reduce(|| Move::NOTHING, Move::best);
        if inst.has_fixed {
            for slot in 0..self.slots {
                if self.removable[slot] {
                    let leaving = self.site_at[slot];
                    best = best.best(Move {
                        profit: inst.fixed[leaving as usize] - self.loss[slot],
                        add: NONE,
                        drop: leaving,
                    });
                }
            }
        }
        best
    }

    fn apply(&mut self, state: &mut State, step: Move) {
        let inst = self.inst;
        self.affected.clear();
        if step.drop != NONE {
            for (row, cost) in inst.cols.iter(step.drop as usize) {
                if cost <= state.d2[row as usize] && !self.marked[row as usize] {
                    self.marked[row as usize] = true;
                    self.affected.push(row);
                }
            }
        }
        if step.add != NONE {
            for (row, cost) in inst.cols.iter(step.add as usize) {
                if cost < state.d2[row as usize] && !self.marked[row as usize] {
                    self.marked[row as usize] = true;
                    self.affected.push(row);
                }
            }
        }
        let affected = std::mem::take(&mut self.affected);
        for &row in &affected {
            self.contribute(state, row as usize, -1.0);
        }
        let slot = if step.drop != NONE {
            let slot = self.slot_of[step.drop as usize];
            self.slot_of[step.drop as usize] = NONE;
            self.site_at[slot as usize] = NONE;
            self.removable[slot as usize] = false;
            // What is left in the vacated slot is rounding residue.
            self.loss[slot as usize] = 0.0;
            for at in 0..inst.free.len() {
                self.extra[at * self.slots + slot as usize] = 0.0;
            }
            slot
        } else {
            self.site_at.iter().position(|&site| site == NONE).unwrap() as u32
        };
        for site in [step.add, step.drop] {
            if site != NONE {
                let at = self.index[site as usize] as usize;
                self.gain[at] = 0.0;
                self.extra[at * self.slots..(at + 1) * self.slots].fill(0.0);
            }
        }
        if step.add != NONE {
            state.add(inst, step.add);
            self.slot_of[step.add as usize] = slot;
            self.site_at[slot as usize] = step.add;
            self.removable[slot as usize] = true;
        }
        if step.drop != NONE {
            state.remove(inst, step.drop);
        }
        for &row in &affected {
            self.contribute(state, row as usize, 1.0);
            self.marked[row as usize] = false;
        }
        self.affected = affected;
    }
}

/// Applies the best add, drop or swap until none improves, at most
/// `max_moves` times. Returns the moves made.
///
/// All moves are priced from a cache that a move updates only for the rows
/// it touches, so a move costs `O(touched entries + candidates · open)`
/// instead of a pass over the matrix. After many moves the cache is
/// rebuilt before the search stops, so accumulated rounding residue cannot
/// hide a move.
pub(crate) fn local_search(inst: &MinSum, state: &mut State, max_moves: usize) -> usize {
    let slots = inst
        .max_count
        .min(inst.required.len() + inst.free.len())
        .max(state.list.len());
    if inst.free.len().saturating_mul(slots) > MAX_CACHE {
        return pass_search(inst, state, max_moves);
    }
    let mut cache = Cache::new(inst, slots);
    cache.rebuild(state);
    let mut since_rebuild = 0;
    let mut cost = state.cost(inst);
    let mut moves = 0;
    while moves < max_moves {
        let step = cache.best(state);
        if step.profit <= 1e-10 * cost.abs().max(1.0) {
            if since_rebuild <= TRUSTED_MOVES {
                break;
            }
            cache.rebuild(state);
            cost = state.cost(inst);
            since_rebuild = 0;
            continue;
        }
        cache.apply(state, step);
        cost -= step.profit;
        since_rebuild += 1;
        moves += 1;
    }
    moves
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::minsum::greedy::greedy;
    use crate::sparse::{Csr, Rng};

    fn instance(seed: u64, fixed: bool) -> MinSum {
        let mut rng = Rng::new(seed, 0);
        let (rows, candidates) = (300, 40);
        let matrix = Csr::build(rows, |row, out| {
            let mut rng = Rng::new(seed, row as u64 + 1);
            for site in 0..candidates as u32 {
                if rng.below(4) == 0 {
                    out.push((site, 1.0 + rng.below(90) as f32));
                }
            }
        });
        let weight = (0..rows).map(|_| 1.0 + rng.below(5) as f64).collect();
        let mut inst = MinSum::new(matrix, candidates, weight, vec![100.0; rows]);
        inst.required = vec![3];
        inst.free.retain(|&site| site != 3 && site != 7);
        inst.selectable[7] = false;
        if fixed {
            inst.has_fixed = true;
            for &site in &inst.free {
                inst.fixed[site as usize] = 200.0 + 40.0 * rng.below(20) as f64;
            }
        } else {
            inst.max_count = 8;
        }
        inst
    }

    /// The cached search and the pass search take the same moves, and
    /// neither leaves an improving swap.
    #[test]
    fn cached_and_pass_search_agree() {
        for seed in 0..12 {
            let inst = instance(seed, seed % 3 == 0);
            let mut rng = Rng::new(seed, 99);
            let mut cached = State::new(&inst);
            greedy(&inst, &mut cached, inst.max_count, Some(&mut rng), |_| true);
            let mut passes = cached.clone();
            let moves = local_search(&inst, &mut cached, 1000);
            assert_eq!(moves, pass_search(&inst, &mut passes, 1000));
            assert_eq!(cached.sorted(), passes.sorted());
            let cost = cached.cost(&inst);
            assert!((cost - passes.cost(&inst)).abs() < 1e-9 * cost);
            // Exhaustive check of the swap neighbourhood.
            if !inst.has_fixed {
                for &leaving in &cached.sorted() {
                    if inst.required.contains(&leaving) {
                        continue;
                    }
                    for &entering in &inst.free {
                        if cached.open[entering as usize] {
                            continue;
                        }
                        let mut other = cached.clone();
                        other.add(&inst, entering);
                        other.remove(&inst, leaving);
                        assert!(other.cost(&inst) >= cost - 1e-9 * cost);
                    }
                }
            }
        }
    }
}
