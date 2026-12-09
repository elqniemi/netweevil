//! Granular neighbourhoods and the cost scales derived with them.

use rayon::prelude::*;

use super::{Problem, UNREACHABLE};

/// Granular neighbourhoods: for each activity the `k` closest others by
/// travel cost plus the waiting and lateness a direct leg would force.
pub(super) fn compute_neighbours(problem: &mut Problem, requested: usize) {
    const WAIT_WEIGHT: f64 = 0.2;
    const WARP_WEIGHT: f64 = 1.0;
    let n = problem.n_act;
    let k = requested.max(1).min(n.saturating_sub(1));
    problem.k = k;
    if n == 0 {
        return;
    }
    // Distinct (profile, unit costs) combinations.
    let mut classes: Vec<(usize, f64, f64)> = Vec::new();
    for vehicle in &problem.vtypes {
        let class = (vehicle.profile, vehicle.unit_dist, vehicle.unit_dur);
        if !classes.contains(&class) {
            classes.push(class);
        }
    }
    let p = &*problem;
    let n_nodes = p.n_nodes;
    let travel = |from: usize, to: usize| -> f64 {
        let index = from * n_nodes + to;
        let mut best = f64::INFINITY;
        for (profile, unit_dist, unit_dur) in &classes {
            let data = &p.profiles[*profile];
            let cost = unit_dist * data.dist[index] + unit_dur * data.dur[index];
            best = best.min(cost);
        }
        best
    };
    // Sampled over a spread of stop pairs.
    let (mut cost_sum, mut dur_sum, mut dist_sum) = (0.0, 0.0, 0.0);
    let data = &p.profiles[classes[0].0];
    for from in 0..n {
        for step in [1, 7] {
            let to = (from + step) % n;
            let cost = travel(from, to);
            if cost < UNREACHABLE {
                cost_sum += cost;
                dur_sum += data.dur[from * n_nodes + to];
                dist_sum += data.dist[from * n_nodes + to];
            }
        }
    }
    let value = |sum: f64| {
        if cost_sum > 0.0 && sum > 0.0 {
            cost_sum / sum
        } else {
            1.0
        }
    };
    let (time_value, dist_value) = (value(dur_sum), value(dist_sum));
    let leg = |from: usize, to: usize| -> f64 {
        let index = from * n_nodes + to;
        let mut best = travel(from, to);
        if p.has_time {
            let duration = p.profiles[classes[0].0].dur[index];
            let a = &p.single_t[from];
            let b = &p.single_t[to];
            let wait = (b.early - duration - a.dur - a.late).max(0.0);
            let warp = (a.early + a.dur + duration - b.late).max(0.0);
            best += time_value * (WAIT_WEIGHT * wait + WARP_WEIGHT * warp);
        }
        best
    };
    let rows: Vec<(Vec<u32>, f64)> = (0..n)
        .into_par_iter()
        .map(|from| {
            let group = p.jobs[p.act_job[from] as usize].group;
            let mut candidates: Vec<(f64, u32)> = (0..n)
                .filter(|to| {
                    *to != from
                        && (group.is_none() || p.jobs[p.act_job[*to] as usize].group != group)
                })
                .map(|to| (leg(from, to).min(leg(to, from)), to as u32))
                .collect();
            let take = k.min(candidates.len());
            if take < candidates.len() {
                candidates
                    .select_nth_unstable_by(take, |a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
                candidates.truncate(take);
            }
            candidates.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            let nearest = candidates
                .iter()
                .map(|(_, to)| travel(from, *to as usize).min(travel(*to as usize, from)))
                .fold(f64::INFINITY, f64::min);
            let nearest = if nearest.is_finite() { nearest } else { 0.0 };
            let mut row: Vec<u32> = candidates.into_iter().map(|(_, to)| to).collect();
            // Pad short rows (tiny or heavily grouped instances) by repeating.
            while row.len() < k {
                let filler = row.first().copied().unwrap_or(from as u32);
                row.push(filler);
            }
            (row, nearest)
        })
        .collect();
    let mut neighbours = Vec::with_capacity(n * k);
    let mut total = 0.0;
    for (row, nearest) in rows {
        neighbours.extend(row);
        total += nearest.min(UNREACHABLE);
    }
    problem.neighbours = neighbours;
    problem.avg_leg_cost = (total / n as f64).max(1e-6);
    problem.time_value = time_value;
    problem.dist_value = dist_value;
}
