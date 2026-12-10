//! Lagrangian lower bound by subgradient optimization.

use rayon::prelude::*;

use super::{MinSum, State};
use crate::sparse::par_sum;

/// Share of the previous direction kept in each step.
const DEFLECTION: f64 = 0.8;
/// Initial step scale, halved after [`PATIENCE`] iterations without a
/// better bound.
const FIRST_STEP: f64 = 1.5;
const PATIENCE: usize = 5;
/// Rows per parallel task of the multiplier pass.
const ROW_CHUNK: usize = 4096;

pub(crate) struct Bound {
    /// Proven lower bound on the instance's optimum.
    pub value: f64,
    /// Best solution met on the way, with its cost, when it beats the
    /// upper bound passed in.
    pub improved: Option<(Vec<u32>, f64)>,
    pub iterations: usize,
    /// The relaxation at the best multipliers, which bounds every
    /// facility count at once.
    pub profile: Profile,
}

/// Lagrangian relaxation at fixed multipliers: the bound for any number of
/// free facilities follows from the sorted candidate values.
#[derive(Debug, Clone, Default)]
pub(crate) struct Profile {
    /// Empty cost less the multipliers and the value of required sites.
    base: f64,
    /// Positive values of free candidates, descending.
    values: Vec<f64>,
}

impl Profile {
    /// Lower bound with `slots` free facilities, ignoring any budget.
    pub fn bound(&self, slots: usize) -> f64 {
        (self.base - self.values.iter().take(slots).sum::<f64>()).max(0.0)
    }
}

/// Per row `(weight · default − multiplier, weight)`, so the saving of an
/// entry left after the multiplier is `packed.0 − packed.1 · cost` from a
/// single lookup.
type Packed = [f64; 2];

/// Value of `site` under the multipliers in `packed`: the savings it can
/// collect once each row charges its multiplier. With a finite `room` the
/// rows compete for capacity (a fractional knapsack by saving per weight);
/// `served` then receives each row's served fraction.
fn column_value(
    inst: &MinSum,
    packed: &[Packed],
    site: u32,
    room: f64,
    scratch: &mut Vec<(f64, u32)>,
    mut served: Option<&mut [f32]>,
) -> f64 {
    let mut value = 0.0;
    if room == f64::INFINITY {
        for (row, cost) in inst.cols.iter(site as usize) {
            let [base, weight] = packed[row as usize];
            let saving = base - weight * cost as f64;
            if saving > 0.0 {
                value += saving;
                if let Some(served) = served.as_deref_mut() {
                    served[row as usize] += 1.0;
                }
            }
        }
        return value;
    }
    scratch.clear();
    for (row, cost) in inst.cols.iter(site as usize) {
        let [base, weight] = packed[row as usize];
        let saving = base - weight * cost as f64;
        if saving > 0.0 && weight > 0.0 {
            scratch.push((saving / weight, row));
        }
    }
    scratch.sort_unstable_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut left = room;
    for &(unit, row) in scratch.iter() {
        if left <= 0.0 {
            break;
        }
        let weight = inst.weight[row as usize];
        let take = weight.min(left);
        value += unit * take;
        left -= take;
        if let Some(served) = served.as_deref_mut() {
            served[row as usize] += (take / weight) as f32;
        }
    }
    value
}

/// Relaxes "each row is served at most once" with one multiplier per row.
/// The relaxed problem splits by candidate and is solved by picking the
/// most valuable ones within the count (and a fractional knapsack for a
/// budget), so every iterate is a valid lower bound; the best is returned.
/// `start` seeds the multipliers from its second-best costs and `upper`
/// scales the steps. `capacity` adds per-candidate capacities to the
/// relaxed problem, which bounds the capacitated variant. The search stops
/// early once the bound exceeds `enough`.
pub(crate) fn lagrangian(
    inst: &MinSum,
    start: &State,
    upper: f64,
    capacity: Option<&[f64]>,
    max_iterations: usize,
    enough: Option<f64>,
) -> Bound {
    let rows = inst.n_rows();
    let empty = inst.empty_cost();
    let room = |site: u32| capacity.map_or(f64::INFINITY, |capacity| capacity[site as usize]);
    // Largest useful multiplier: the row's best possible saving.
    let cap: Vec<f64> = (0..rows)
        .into_par_iter()
        .map(|row| {
            let best = inst
                .rows
                .iter(row)
                .filter(|&(site, _)| inst.selectable[site as usize])
                .map(|(_, cost)| cost)
                .fold(inst.default[row], f32::min);
            inst.weight[row] * (inst.default[row] - best) as f64
        })
        .collect();
    let mut lambda: Vec<f64> = (0..rows)
        .map(|row| (inst.weight[row] * (inst.default[row] - start.d2[row]) as f64).min(cap[row]))
        .collect();
    let sites: Vec<u32> = inst
        .required
        .iter()
        .chain(inst.free.iter())
        .copied()
        .collect();
    let n_required = inst.required.len();
    let slots = inst.free_slots();

    let mut best = f64::NEG_INFINITY;
    let mut upper = upper;
    let mut improved: Option<(Vec<u32>, f64)> = None;
    let mut last_set: Vec<u32> = Vec::new();
    let mut stalled = 0;
    let mut profile = Profile::default();
    let mut served = vec![0f32; rows];
    let mut direction = vec![0f64; rows];
    let mut alpha = FIRST_STEP;
    let mut packed: Vec<Packed> = vec![[0.0; 2]; rows];
    let mut scratch = Vec::new();
    let mut order: Vec<usize> = Vec::new();
    let mut iterations = 0;
    while iterations < max_iterations {
        iterations += 1;
        for row in 0..rows {
            packed[row] = [
                inst.weight[row] * inst.default[row] as f64 - lambda[row],
                inst.weight[row],
            ];
        }
        let packed_ref = &packed;
        let values: Vec<f64> = if capacity.is_some() {
            sites
                .par_iter()
                .map_init(Vec::new, |scratch, &site| {
                    column_value(inst, packed_ref, site, room(site), scratch, None)
                        - inst.fixed[site as usize]
                })
                .collect()
        } else {
            // Row by row: the row's terms are read once and its entries
            // in sequence; the scatter into the candidate totals stays in
            // cache. Chunks are fixed and summed in order, so the result
            // does not depend on the thread count.
            let parts: Vec<Vec<f64>> = (0..rows.div_ceil(ROW_CHUNK))
                .into_par_iter()
                .map(|chunk| {
                    let mut totals = vec![0.0f64; inst.n_cand()];
                    let start = chunk * ROW_CHUNK;
                    let end = (start + ROW_CHUNK).min(rows);
                    for (offset, &[base, weight]) in packed_ref[start..end].iter().enumerate() {
                        if base <= 0.0 {
                            continue;
                        }
                        let (idx, val) = inst.rows.row(start + offset);
                        for (&site, &cost) in idx.iter().zip(val) {
                            // Unconditional: the sign is a coin toss
                            // the branch predictor loses.
                            totals[site as usize] += (base - weight * cost as f64).max(0.0);
                        }
                    }
                    totals
                })
                .collect();
            let mut totals = vec![0.0f64; inst.n_cand()];
            for part in &parts {
                for (total, value) in totals.iter_mut().zip(part) {
                    *total += value;
                }
            }
            sites
                .iter()
                .map(|&site| totals[site as usize] - inst.fixed[site as usize])
                .collect()
        };
        let required_value: f64 = values[..n_required].iter().sum();
        order.clear();
        order.extend((n_required..sites.len()).filter(|&at| values[at] > 0.0));
        order.sort_unstable_by(|&a, &b| values[b].total_cmp(&values[a]).then(a.cmp(&b)));
        let by_count: f64 = order.iter().take(slots).map(|&at| values[at]).sum();
        let free_value = match inst.budget {
            None => by_count,
            Some(budget) => {
                let mut by_ratio = order.clone();
                let ratio = |at: usize| values[at] / inst.site_cost[sites[at] as usize].max(1e-30);
                by_ratio.sort_unstable_by(|&a, &b| ratio(b).total_cmp(&ratio(a)).then(a.cmp(&b)));
                let mut left = budget;
                let mut total = 0.0;
                for at in by_ratio {
                    let cost = inst.site_cost[sites[at] as usize];
                    if cost <= left {
                        total += values[at];
                        left -= cost;
                    } else {
                        total += values[at] * left / cost;
                        break;
                    }
                }
                by_count.min(total)
            }
        };
        let lambda_sum = par_sum(rows, |row| lambda[row]);
        let value = empty - lambda_sum - required_value - free_value;
        if value > best {
            profile.base = empty - lambda_sum - required_value;
            profile.values.clear();
            profile.values.extend(order.iter().map(|&at| values[at]));
        }
        if value > best + 1e-12 * best.abs().max(1.0) {
            stalled = 0;
        } else {
            stalled += 1;
            if stalled >= PATIENCE {
                alpha *= 0.5;
                stalled = 0;
            }
        }
        best = best.max(value);

        // The relaxed solution: required sites plus the chosen free ones
        // that fit the budget.
        let mut set: Vec<u32> = sites[..n_required].to_vec();
        let mut spent = 0.0;
        for &at in order.iter().take(slots) {
            let cost = inst.site_cost[sites[at] as usize];
            if inst.fits_budget(spent + cost) {
                spent += cost;
                set.push(sites[at]);
            }
        }
        served.fill(0.0);
        for &site in &set {
            column_value(
                inst,
                &packed,
                site,
                room(site),
                &mut scratch,
                Some(&mut served),
            );
        }
        if capacity.is_none() {
            let mut sorted = set.clone();
            sorted.sort_unstable();
            if sorted != last_set {
                let cost = State::from_set(inst, &sorted).cost(inst);
                if cost < upper {
                    upper = cost;
                    improved = Some((sorted.clone(), cost));
                }
                last_set = sorted;
            }
        }
        if upper - best <= 1e-9 * upper.abs().max(1.0)
            || alpha < 1e-3
            || enough.is_some_and(|enough| best > enough)
        {
            break;
        }
        // Deflected step: the previous direction damps the zigzag of
        // plain subgradients.
        let mut norm = 0.0;
        for row in 0..rows {
            let slope = served[row] as f64 - 1.0;
            let blocked =
                (slope < 0.0 && lambda[row] <= 0.0) || (slope > 0.0 && lambda[row] >= cap[row]);
            direction[row] = if blocked {
                0.0
            } else {
                slope + DEFLECTION * direction[row]
            };
            norm += direction[row] * direction[row];
        }
        if norm <= 0.0 {
            break;
        }
        let step = alpha * (upper - value).max(1e-9 * upper.abs().max(1.0)) / norm;
        for row in 0..rows {
            lambda[row] = (lambda[row] + step * direction[row]).clamp(0.0, cap[row]);
        }
    }
    Bound {
        value: best.min(upper).max(0.0),
        improved,
        iterations,
        profile,
    }
}
