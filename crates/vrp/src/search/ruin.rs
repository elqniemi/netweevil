//! Perturbation: remove strings of stops from neighbouring routes and
//! reinsert them greedily with blinks, after Christiaens and Vanden
//! Berghe (2020), "Slack induction by string removals".

use crate::problem::Kind;
use crate::search::local::Search;
use crate::search::state::{EPS, NONE};

/// Average number of stops removed per perturbation.
const AVG_REMOVED: f64 = 10.0;
/// Longest string removed from one route.
const MAX_STRING: f64 = 10.0;
/// Chance of preserving a stretch inside a removed string.
const SPLIT_RATE: f64 = 0.5;
const SPLIT_DEPTH: f64 = 0.01;
/// Chance of skipping an insertion position.
const BLINK_RATE: f64 = 0.01;
/// Chance per perturbation of bringing in optional jobs left out near
/// the removed strings, and the most brought in at once.
const INVITE_RATE: f64 = 0.5;
const MAX_INVITED: usize = 10;

impl Search<'_> {
    /// Removes strings around a random stop. The removed jobs are left
    /// in `self.removed`.
    pub(crate) fn ruin(&mut self) {
        let p = self.st.p;
        self.removed.clear();
        self.invited.clear();
        self.ruined.clear();
        if p.n_act == 0 {
            return;
        }
        let used = self
            .st
            .routes
            .iter()
            .filter(|route| !route.is_empty())
            .count();
        if used == 0 {
            return;
        }
        let average = p.n_act as f64 / used as f64;
        let string_max = MAX_STRING.min(average).max(1.0);
        let routes_max = 4.0 * AVG_REMOVED / (1.0 + string_max) - 1.0;
        let routes = (1.0 + self.rng.unit() * routes_max.max(0.0)).floor() as usize;
        let draw = |search: &mut Self| search.rng.below(p.n_act) as u32;
        let mut seed = draw(self);
        if self.has_optional && self.rng.unit() < INVITE_RATE {
            self.invite(seed);
        }
        for _ in 0..8 {
            if self.st.assigned(seed) {
                break;
            }
            seed = draw(self);
        }
        for slot in 0..=p.k {
            if self.ruined.len() >= routes {
                break;
            }
            let c = if slot == 0 {
                seed
            } else {
                p.neighbours_of(seed)[slot - 1]
            };
            if !self.st.assigned(c) || self.is_removed[c as usize] {
                continue;
            }
            let r = self.st.route_of[c as usize];
            if self.ruined.contains(&r) {
                continue;
            }
            let pos = self.st.pos_of[c as usize] as usize;
            let cardinality = self.st.routes[r as usize].nodes.len() - 2;
            let limit = (cardinality as f64).min(string_max);
            let length = (1.0 + self.rng.unit() * limit).floor().min(limit) as usize;
            // Optionally keep `kept` stops in the middle of a longer string.
            let mut kept = 0;
            if length > 1 && length < cardinality && self.rng.unit() < SPLIT_RATE {
                kept = 1;
                while length + kept < cardinality && self.rng.unit() > SPLIT_DEPTH {
                    kept += 1;
                }
            }
            let span = length + kept;
            let low = pos.saturating_sub(span - 1).max(1);
            let high = pos.min(cardinality + 1 - span);
            let start = self.rng.range(low, high);
            let keep_from = if kept > 0 {
                start + self.rng.range(1, length - 1)
            } else {
                usize::MAX
            };
            for at in start..start + span {
                if kept > 0 && at >= keep_from && at < keep_from + kept {
                    continue;
                }
                let node = self.st.routes[r as usize].nodes[at];
                if p.is_act(node) {
                    self.remove(node);
                }
            }
            self.ruined.push(r);
        }
        // Rebuild every route that lost a stop, including routes that
        // only lost the other end of a shipment.
        let mut touched = std::mem::take(&mut self.ruined);
        for index in 0..self.removed.len() {
            let job = &p.jobs[self.removed[index] as usize];
            for act in job.first..job.first + job.acts {
                let r = self.st.route_of[act as usize];
                if r != NONE && !touched.contains(&r) {
                    touched.push(r);
                }
            }
        }
        for r in &touched {
            let nodes: Vec<u32> = self.st.routes[*r as usize]
                .nodes
                .iter()
                .copied()
                .filter(|node| !p.is_act(*node) || !self.is_removed[*node as usize])
                .collect();
            let old = self.st.set_route(*r, nodes);
            // Queue the stops on either side of each gap.
            let mut previous_kept = true;
            let mut last_kept = NONE;
            for node in &old[1..] {
                let kept = !p.is_act(*node) || !self.is_removed[*node as usize];
                if kept != previous_kept {
                    if kept && p.is_act(*node) {
                        self.mark(*node);
                    } else if !kept && last_kept != NONE && p.is_act(last_kept) {
                        self.mark(last_kept);
                    }
                }
                if kept {
                    last_kept = *node;
                }
                previous_kept = kept;
            }
        }
        self.ruined = touched;
        for index in 0..self.removed.len() {
            let job = &p.jobs[self.removed[index] as usize];
            for act in job.first..job.first + job.acts {
                self.is_removed[act as usize] = false;
            }
        }
    }

    /// Picks optional jobs that are left out around a stop. Serving one
    /// alone rarely pays; a few neighbours together may.
    fn invite(&mut self, seed: u32) {
        let p = self.st.p;
        let most = 1 + self.rng.below(MAX_INVITED);
        for slot in 0..=p.k {
            if self.invited.len() >= most {
                break;
            }
            let act = if slot == 0 {
                seed
            } else {
                p.neighbours_of(seed)[slot - 1]
            };
            let job = p.act_job[act as usize];
            let details = &p.jobs[job as usize];
            if !self.st.assigned(details.first)
                && details.assignable
                && !details.required
                && !self.invited.contains(&job)
            {
                self.invited.push(job);
            }
        }
    }

    fn remove(&mut self, act: u32) {
        let p = self.st.p;
        if self.is_removed[act as usize] {
            return;
        }
        let job = p.act_job[act as usize];
        let details = &p.jobs[job as usize];
        for other in details.first..details.first + details.acts {
            self.is_removed[other as usize] = true;
        }
        self.removed.push(job);
    }

    /// Reinserts the removed jobs, each at its cheapest position.
    pub(crate) fn recreate(&mut self) {
        let p = self.st.p;
        let mut jobs = std::mem::take(&mut self.removed);
        self.rng.shuffle(&mut jobs);
        // Random, by demand, far first, near first, and by deadline or
        // opening time when the instance is scheduled.
        let weights: &[u32] = if p.has_time {
            &[4, 4, 2, 1, 2, 2]
        } else {
            &[4, 4, 2, 1]
        };
        let total: u32 = weights.iter().sum();
        let mut pick = self.rng.below(total as usize) as u32;
        let mut order = 0;
        for (index, weight) in weights.iter().enumerate() {
            if pick < *weight {
                order = index;
                break;
            }
            pick -= weight;
        }
        let keys = &self.sort_keys;
        let key = |job: &u32, column: usize| keys[p.jobs[*job as usize].first as usize][column];
        match order {
            1 => jobs.sort_by(|a, b| key(b, 0).total_cmp(&key(a, 0))),
            2 => jobs.sort_by(|a, b| key(b, 1).total_cmp(&key(a, 1))),
            3 => jobs.sort_by(|a, b| key(a, 1).total_cmp(&key(b, 1))),
            4 => jobs.sort_by(|a, b| key(a, 2).total_cmp(&key(b, 2))),
            5 => jobs.sort_by(|a, b| key(a, 3).total_cmp(&key(b, 3))),
            _ => {}
        }
        for job in &jobs {
            self.reinsert(*job, BLINK_RATE, false);
        }
        jobs.clear();
        self.removed = jobs;
        for index in 0..self.invited.len() {
            self.reinsert(self.invited[index], BLINK_RATE, true);
        }
    }

    /// Puts a job back: always when it must be served or `force` is set,
    /// otherwise only when its prize covers the detour.
    pub(crate) fn reinsert(&mut self, job: u32, blink: f64, force: bool) -> bool {
        let p = self.st.p;
        let details = &p.jobs[job as usize];
        if !details.assignable || !self.st.group_free(job) || self.st.assigned(details.first) {
            return false;
        }
        let forced = force
            || match details.group {
                Some(group) => p.groups[group as usize].required,
                None => details.required,
            };
        let bound = if forced {
            f64::INFINITY
        } else {
            details.prize - EPS
        };
        let done = self.insert_job(job, blink, bound);
        if !done && p.kind[details.first as usize] != Kind::Delivery {
            // Left out: look at it again once the routes have settled.
            self.mark(details.first);
        }
        done
    }
}
