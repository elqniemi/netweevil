//! One search thread: ruin and recreate with local search, simulated
//! annealing acceptance and self-adjusting penalties.

use std::time::Instant;

use crate::problem::{Kind, MAX_DIMS, Problem};
use crate::rng::Rng;
use crate::search::local::Search;
use crate::search::state::{EPS, Move, Penalties, Piece, Plan, State};

/// Annealing temperatures at the start and end of the budget, in units
/// of the typical cost of a leg between neighbouring stops.
const START_HEAT: f64 = 10.0;
const END_HEAT: f64 = 0.03;
/// Starting penalties: a unit of excess load costs this many typical
/// legs per typical demand, a unit of lateness or excess distance this
/// many times what travelling it costs.
const START_PENALTY: f64 = 30.0;
/// Iterations between penalty updates.
const PENALTY_WINDOW: u32 = 100;
const TARGET_FEASIBLE: f64 = 0.5;
const PENALTY_UP: f64 = 1.25;
const PENALTY_DOWN: f64 = 0.85;
/// Iterations without a new best before the island restarts from its best.
const RESTART_AFTER: u64 = 50_000;

/// Where the search stands in its budget.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Horizon {
    pub deadline: Option<Instant>,
    pub time_limit_s: Option<f64>,
    /// Share of the iteration budget used when the round starts.
    pub progress: f64,
    pub progress_per_iteration: f64,
}

pub(crate) struct Island<'a> {
    pub search: Search<'a>,
    pub best_routes: Vec<Vec<u32>>,
    /// Cost of the best feasible solution, infinite before the first.
    pub best_cost: f64,
    pub best_iteration: u64,
    pub best_elapsed_s: f64,
    pub iterations: u64,
    pub since_best: u64,
    current_cost: f64,
    /// Start and end temperature of the annealing schedule.
    heat: (f64, f64),
    temperature: f64,
    base: Penalties,
    window: u32,
    feasible_counts: [u32; 3],
    ever_feasible: bool,
}

fn initial_penalties(p: &Problem) -> Penalties {
    let mut load = [0.0; MAX_DIMS];
    for (dim, slot) in load.iter_mut().enumerate().take(p.dims) {
        *slot = START_PENALTY * p.avg_leg_cost / p.avg_demand[dim];
    }
    Penalties {
        load,
        time: START_PENALTY * p.time_value,
        dist: START_PENALTY * p.dist_value,
    }
}

impl<'a> Island<'a> {
    pub(crate) fn new(p: &'a Problem, seed: u64, stream: u64) -> Self {
        let base = initial_penalties(p);
        let state = State::new(p, base.clone());
        let search = Search::new(state, Rng::new(seed, stream));
        Self {
            best_routes: search.st.export(),
            search,
            best_cost: f64::INFINITY,
            best_iteration: 0,
            best_elapsed_s: 0.0,
            iterations: 0,
            since_best: 0,
            current_cost: f64::INFINITY,
            heat: (START_HEAT * p.avg_leg_cost, END_HEAT * p.avg_leg_cost),
            temperature: 0.0,
            base,
            window: 0,
            feasible_counts: [0; 3],
            ever_feasible: false,
        }
    }

    /// Builds the starting solution: the given routes, then every job
    /// still missing at its cheapest position, then a full local search.
    pub(crate) fn construct(&mut self, warm: Option<&[Vec<u32>]>, started: Instant) {
        let p = self.search.st.p;
        if let Some(routes) = warm {
            self.search.st.load(routes);
        }
        let mut jobs: Vec<u32> = (0..p.jobs.len() as u32).collect();
        self.search.rng.shuffle(&mut jobs);
        for job in jobs {
            self.search.reinsert(job, 0.0, true);
        }
        self.search.mark_all();
        self.search.local_search();
        self.search.st.commit();
        self.current_cost = self.search.st.cost();
        self.record_best(started);
    }

    fn record_best(&mut self, started: Instant) -> bool {
        let st = &self.search.st;
        if !st.feasible() || st.cost() >= self.best_cost - EPS {
            return false;
        }
        self.best_cost = st.cost();
        for (slot, route) in self.best_routes.iter_mut().zip(&st.routes) {
            slot.clone_from(&route.nodes);
        }
        self.best_iteration = self.iterations;
        self.best_elapsed_s = started.elapsed().as_secs_f64();
        self.since_best = 0;
        true
    }

    /// Continues from the given complete solution.
    pub(crate) fn adopt(&mut self, routes: &[Vec<u32>], started: Instant) {
        self.search.st.load(routes);
        self.current_cost = self.search.st.cost();
        self.record_best(started);
        self.since_best = 0;
    }

    fn update_penalties(&mut self) {
        let window = f64::from(self.window);
        // Until something complete is found, push harder towards it.
        let up = if self.ever_feasible { PENALTY_UP } else { 1.6 };
        let p = self.search.st.p;
        let (target, tolerance) = (TARGET_FEASIBLE, 0.05);
        let pen = &mut self.search.st.pen;
        let adjust = |value: &mut f64, base: f64, feasible: u32| {
            let share = f64::from(feasible) / window;
            let factor = if share < target - tolerance {
                up
            } else if share > target + tolerance {
                PENALTY_DOWN
            } else {
                return;
            };
            *value = (*value * factor).clamp(base * 0.01, base * 1e5);
        };
        for dim in 0..p.dims {
            adjust(
                &mut pen.load[dim],
                self.base.load[dim],
                self.feasible_counts[0],
            );
        }
        adjust(&mut pen.time, self.base.time, self.feasible_counts[1]);
        adjust(&mut pen.dist, self.base.dist, self.feasible_counts[2]);
        self.feasible_counts = [0; 3];
        self.window = 0;
        // Repricing also sheds the rounding drift of the running totals.
        self.search.st.reprice();
        self.current_cost = self.search.st.cost();
    }

    /// Runs up to `iterations` iterations, stopping early at `deadline`.
    pub(crate) fn run(&mut self, iterations: u64, horizon: &Horizon, started: Instant) {
        for step in 0..iterations {
            if step % 16 == 0 {
                if let Some(deadline) = horizon.deadline
                    && Instant::now() >= deadline
                {
                    break;
                }
                let mut progress = horizon.progress + horizon.progress_per_iteration * step as f64;
                if let Some(limit) = horizon.time_limit_s {
                    progress = progress.max(started.elapsed().as_secs_f64() / limit.max(1e-9));
                }
                let progress = progress.clamp(0.0, 1.0);
                self.temperature = self.heat.0 * (self.heat.1 / self.heat.0).powf(progress);
            }
            self.iterate(started);
        }
    }

    fn iterate(&mut self, started: Instant) {
        self.iterations += 1;
        self.since_best += 1;
        if self.since_best == RESTART_AFTER && self.best_cost.is_finite() {
            let routes = std::mem::take(&mut self.best_routes);
            self.search.st.load(&routes);
            self.best_routes = routes;
            self.current_cost = self.search.st.cost();
        }
        self.search.ruin();
        self.search.recreate();
        self.search.local_search();

        let st = &self.search.st;
        let candidate = st.cost();
        let violations = st.violation_counts();
        for (kind, count) in self.feasible_counts.iter_mut().enumerate() {
            *count += u32::from(violations[kind] == 0);
        }
        self.record_best(started);

        // Simulated annealing: a worse candidate is kept with a chance
        // that shrinks with the loss and with the temperature.
        let threshold = self.current_cost - self.temperature * self.search.rng.unit().ln();
        if candidate < threshold {
            self.search.st.commit();
            self.current_cost = candidate;
        } else {
            self.search.st.revert();
        }

        #[cfg(test)]
        self.search.st.check();
        self.window += 1;
        self.ever_feasible |= self.best_cost.is_finite();
        let window = if self.ever_feasible {
            PENALTY_WINDOW
        } else {
            PENALTY_WINDOW / 4
        };
        if self.window >= window {
            self.update_penalties();
        }
    }

    /// Last resort when no complete solution was found: drops stops from
    /// routes that break a limit until none does. Returns the dropped
    /// jobs with the violations of the route they were on.
    pub(crate) fn repair(&mut self) -> Vec<(u32, u8)> {
        let p = self.search.st.p;
        let pen = &mut self.search.st.pen;
        for value in pen.load.iter_mut() {
            *value *= 1e3;
        }
        pen.time *= 1e3;
        pen.dist *= 1e3;
        self.search.st.reprice();
        let mut dropped = Vec::new();
        loop {
            let st = &mut self.search.st;
            let Some(r) = st.routes.iter().position(|route| route.eval.flags != 0) else {
                break;
            };
            let flags = st.routes[r].eval.flags;
            let r = r as u32;
            let mut best = f64::INFINITY;
            let mut choice = None;
            for pos in 1..st.routes[r as usize].len() - 1 {
                let node = st.routes[r as usize].nodes[pos as usize];
                if !p.is_act(node) || p.kind[node as usize] == Kind::Delivery {
                    continue;
                }
                let plan = Plan::new(r).with(Piece::Pre(pos - 1));
                let plan = if p.kind[node as usize] == Kind::Pickup {
                    let mate = st.pos_of[node as usize + 1];
                    plan.range(r, pos + 1, mate - 1)
                        .with(Piece::Suf(r, mate + 1))
                } else {
                    plan.with(Piece::Suf(r, pos + 1))
                };
                let mv = Move::one(plan);
                if let Some(delta) = st.eval(&mv, best) {
                    best = delta;
                    choice = Some((mv, p.act_job[node as usize]));
                }
            }
            let Some((mv, job)) = choice else {
                break;
            };
            st.apply(&mv);
            dropped.push((job, flags));
        }
        self.search.st.commit();
        dropped
    }
}
