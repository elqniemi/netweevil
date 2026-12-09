//! The mutable solution of one search thread.
//!
//! Routes are node arrays with cached prefix and suffix segments, so a
//! candidate move is priced by concatenating a handful of pieces. A move
//! is described once, as [`Plan`]s of pieces of existing routes, and the
//! same description is used to price it, to verify it against the
//! reference walk when the instance needs it, and to apply it.

use crate::problem::{Kind, MAX_DIMS, Problem, UNREACHABLE, VType};
use crate::search::segment::{LoadSeg, TimeSeg};
use crate::search::walk;

mod moves;
mod pricing;
mod refresh;

pub(crate) use moves::{Move, Piece, Plan};

pub(crate) const NONE: u32 = u32::MAX;
/// Smallest cost change that counts as an improvement.
pub(crate) const EPS: f64 = 1e-7;
/// Violations below this are rounding noise.
pub(crate) const FEAS_EPS: f64 = 1e-6;

pub(crate) const VIOL_LOAD: u8 = 1;
pub(crate) const VIOL_TIME: u8 = 2;
pub(crate) const VIOL_DIST: u8 = 4;

/// Weights of constraint violations in the search objective.
#[derive(Debug, Clone)]
pub(crate) struct Penalties {
    pub load: [f64; MAX_DIMS],
    pub time: f64,
    pub dist: f64,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct RouteEval {
    pub cost: f64,
    pub dur: f64,
    /// Part of `cost` that is load penalty.
    pub load_pen: f64,
    pub flags: u8,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Route {
    pub vt: u32,
    pub nodes: Vec<u32>,
    pub cum_dist: Vec<f64>,
    pub pre_t: Vec<TimeSeg>,
    pub suf_t: Vec<TimeSeg>,
    pub pre_l: Vec<LoadSeg>,
    pub suf_l: Vec<LoadSeg>,
    /// Union of the skill masks of positions `pos..`.
    pub suf_mask: Vec<u64>,
    /// Shipments picked up but not yet delivered after each position.
    pub open: Vec<u16>,
    pub eval: RouteEval,
    /// Cost beyond the fixed and distance cost: penalties, duration.
    pub slack: f64,
}

impl Route {
    #[inline]
    pub(crate) fn len(&self) -> u32 {
        self.nodes.len() as u32
    }

    #[inline]
    pub(crate) fn is_empty(&self) -> bool {
        self.nodes.len() <= 2
    }
}

struct Fold {
    last: u32,
    acts: u32,
    dist: f64,
    time: TimeSeg,
    load: [LoadSeg; MAX_DIMS],
}

pub(crate) struct State<'a> {
    pub p: &'a Problem,
    pub pen: Penalties,
    pub routes: Vec<Route>,
    pub route_of: Vec<u32>,
    pub pos_of: Vec<u32>,
    /// Assigned job of each group, or `NONE`.
    pub group_member: Vec<u32>,
    cost_routes: f64,
    unassigned_prize: f64,
    /// Required jobs and groups that could be served but are not.
    pub missing: i64,
    viol: [i64; 3],
    dirty: Vec<u32>,
    is_dirty: Vec<bool>,
    snapshot: Vec<Vec<u32>>,
    /// Empty routes per vehicle type, and each route's slot in that list.
    empties: Vec<Vec<u32>>,
    empty_slot: Vec<u32>,
    /// Longest route durations, for the makespan term.
    top: [(f64, u32); 3],
    scratch: [Vec<u32>; 2],
}

#[inline]
fn job_prize(p: &Problem, job: usize) -> f64 {
    if p.jobs[job].required {
        0.0
    } else {
        p.jobs[job].prize
    }
}

/// Prices a route from its summary.
#[inline]
fn finish(
    p: &Problem,
    pen: &Penalties,
    vt: &VType,
    dist: f64,
    time: &TimeSeg,
    load: &[LoadSeg],
    acts: u32,
) -> RouteEval {
    if acts == 0 {
        return RouteEval::default();
    }
    let mut cost = vt.fixed + vt.unit_dist * dist;
    let mut flags = 0;
    if dist > vt.max_dist + FEAS_EPS {
        cost += pen.dist * (dist - vt.max_dist);
        flags |= VIOL_DIST;
    } else if dist >= UNREACHABLE * 0.5 {
        cost += pen.dist * dist;
        flags |= VIOL_DIST;
    }
    let mut load_pen = 0.0;
    if p.has_load && vt.reloads.is_empty() {
        for dim in 0..p.dims {
            let excess = vt.initial[dim] + load[dim].peak() - vt.capacity[dim];
            if excess > FEAS_EPS {
                load_pen += pen.load[dim] * excess;
                flags |= VIOL_LOAD;
            }
        }
        cost += load_pen;
    }
    let mut dur = 0.0;
    if p.has_time {
        let mut warp = time.total_warp();
        dur = time.dur;
        let over = dur - vt.shift_dur;
        if over > 0.0 {
            let paid = over.min(vt.max_over);
            cost += vt.unit_over * paid;
            warp += over - paid;
        }
        cost += vt.unit_dur * dur;
        if warp > FEAS_EPS {
            cost += pen.time * warp;
            flags |= VIOL_TIME;
        }
    }
    RouteEval {
        cost,
        dur,
        load_pen,
        flags,
    }
}

impl<'a> State<'a> {
    pub(crate) fn new(p: &'a Problem, pen: Penalties) -> Self {
        let mut routes = Vec::with_capacity(p.vehicles.len());
        let mut empties = vec![Vec::new(); p.vtypes.len()];
        let mut empty_slot = Vec::with_capacity(p.vehicles.len());
        for (index, vt) in p.vehicles.iter().enumerate() {
            let vehicle = &p.vtypes[*vt as usize];
            routes.push(Route {
                vt: *vt,
                nodes: vec![vehicle.start, vehicle.end],
                ..Route::default()
            });
            empty_slot.push(empties[*vt as usize].len() as u32);
            empties[*vt as usize].push(index as u32);
        }
        // Prefer low vehicle indices: the list is used as a stack.
        for (list, _) in empties.iter_mut().zip(0..) {
            list.reverse();
        }
        for list in &empties {
            for (slot, route) in list.iter().enumerate() {
                empty_slot[*route as usize] = slot as u32;
            }
        }
        let mut missing = 0;
        let mut unassigned_prize = 0.0;
        for (index, job) in p.jobs.iter().enumerate() {
            if job.required && job.assignable {
                missing += 1;
            }
            unassigned_prize += job_prize(p, index);
        }
        for group in &p.groups {
            let servable = group
                .jobs
                .iter()
                .any(|job| p.jobs[*job as usize].assignable);
            if group.required && servable {
                missing += 1;
            }
        }
        let n_routes = routes.len();
        let mut state = Self {
            p,
            pen,
            snapshot: routes.iter().map(|route| route.nodes.clone()).collect(),
            routes,
            route_of: vec![NONE; p.n_act],
            pos_of: vec![0; p.n_act],
            group_member: vec![NONE; p.groups.len()],
            cost_routes: 0.0,
            unassigned_prize,
            missing,
            viol: [0; 3],
            dirty: Vec::new(),
            is_dirty: vec![false; n_routes],
            empties,
            empty_slot,
            top: [(0.0, NONE); 3],
            scratch: [Vec::new(), Vec::new()],
        };
        for route in 0..n_routes {
            state.refresh(route);
        }
        state
    }

    /// Search objective: route costs with penalties, uncollected prizes
    /// and the makespan term.
    #[inline]
    pub(crate) fn cost(&self) -> f64 {
        self.cost_routes + self.unassigned_prize + self.p.makespan_cost * self.top[0].0
    }

    /// Whether every constraint holds and nothing servable is left out.
    #[inline]
    pub(crate) fn feasible(&self) -> bool {
        self.viol == [0; 3] && self.missing == 0
    }

    /// Number of routes breaking each kind of limit.
    #[inline]
    pub(crate) fn violation_counts(&self) -> [i64; 3] {
        self.viol
    }

    #[inline]
    pub(crate) fn vt(&self, route: u32) -> &'a VType {
        &self.p.vtypes[self.routes[route as usize].vt as usize]
    }

    #[inline]
    pub(crate) fn assigned(&self, act: u32) -> bool {
        self.route_of[act as usize] != NONE
    }

    /// An unused vehicle of the given type.
    #[inline]
    pub(crate) fn empty_route(&self, vt: usize) -> Option<u32> {
        self.empties[vt].last().copied()
    }

    /// Whether a job may join the solution as far as its group goes.
    #[inline]
    pub(crate) fn group_free(&self, job: u32) -> bool {
        match self.p.jobs[job as usize].group {
            Some(group) => self.group_member[group as usize] == NONE,
            None => true,
        }
    }

    pub(crate) fn apply(&mut self, mv: &Move) {
        let plans = mv.plans();
        let mut first = std::mem::take(&mut self.scratch[0]);
        let mut second = std::mem::take(&mut self.scratch[1]);
        self.materialise(&plans[0], &mut first);
        if let Some(plan) = plans.get(1) {
            self.materialise(plan, &mut second);
        }
        first = self.set_route(plans[0].route, first);
        if let Some(plan) = plans.get(1) {
            second = self.set_route(plan.route, second);
        }
        self.scratch = [first, second];
    }

    fn on_assign(&mut self, act: u32) {
        let p = self.p;
        if p.kind[act as usize] == Kind::Delivery {
            return;
        }
        let index = p.act_job[act as usize];
        let job = &p.jobs[index as usize];
        if let Some(group) = job.group {
            // While several routes are being restored a group may hold
            // two members for a moment; the later one is the one kept.
            self.group_member[group as usize] = index;
            if p.groups[group as usize].required {
                self.missing -= 1;
            }
        } else if job.required && job.assignable {
            self.missing -= 1;
        }
        self.unassigned_prize -= job_prize(p, index as usize);
    }

    fn on_unassign(&mut self, act: u32) {
        let p = self.p;
        if p.kind[act as usize] == Kind::Delivery {
            return;
        }
        let index = p.act_job[act as usize];
        let job = &p.jobs[index as usize];
        if let Some(group) = job.group {
            if self.group_member[group as usize] == index {
                self.group_member[group as usize] = NONE;
            }
            if p.groups[group as usize].required {
                self.missing += 1;
            }
        } else if job.required && job.assignable {
            self.missing += 1;
        }
        self.unassigned_prize += job_prize(p, index as usize);
    }

    /// Replaces the stops of a route and returns the old buffer.
    pub(crate) fn set_route(&mut self, r: u32, mut nodes: Vec<u32>) -> Vec<u32> {
        let p = self.p;
        let index = r as usize;
        if p.has_reloads {
            strip_reloads(p, &mut nodes);
        }
        let was_empty = self.routes[index].is_empty();
        std::mem::swap(&mut self.routes[index].nodes, &mut nodes);
        let old = nodes;
        let len = self.routes[index].nodes.len();
        for pos in 1..len - 1 {
            let node = self.routes[index].nodes[pos];
            if p.is_act(node) {
                self.pos_of[node as usize] = pos as u32;
            }
        }
        // Unassign before assigning so a group never has two members. A
        // stop of the old route stays when the new route holds it at its
        // freshly written position.
        for node in &old[1..old.len() - 1] {
            let node = *node;
            if !p.is_act(node) || self.route_of[node as usize] != r {
                continue;
            }
            let pos = self.pos_of[node as usize] as usize;
            if self.routes[index].nodes.get(pos) != Some(&node) {
                self.route_of[node as usize] = NONE;
                self.on_unassign(node);
            }
        }
        for pos in 1..len - 1 {
            let node = self.routes[index].nodes[pos];
            if !p.is_act(node) {
                continue;
            }
            let previous = self.route_of[node as usize];
            if previous != r {
                self.route_of[node as usize] = r;
                if previous == NONE {
                    self.on_assign(node);
                }
            }
        }
        let is_empty = self.routes[index].is_empty();
        if was_empty != is_empty {
            let vt = self.routes[index].vt as usize;
            if is_empty {
                self.empty_slot[index] = self.empties[vt].len() as u32;
                self.empties[vt].push(r);
            } else {
                let slot = self.empty_slot[index] as usize;
                self.empties[vt].swap_remove(slot);
                if let Some(moved) = self.empties[vt].get(slot) {
                    self.empty_slot[*moved as usize] = slot as u32;
                }
            }
        }
        if !self.is_dirty[index] {
            self.is_dirty[index] = true;
            self.dirty.push(r);
        }
        self.refresh(index);
        old
    }

    /// Accepts the working solution as the current one.
    pub(crate) fn commit(&mut self) {
        for route in self.dirty.drain(..) {
            self.is_dirty[route as usize] = false;
            self.snapshot[route as usize].clone_from(&self.routes[route as usize].nodes);
        }
    }

    /// Returns to the last committed solution.
    pub(crate) fn revert(&mut self) {
        let dirty = std::mem::take(&mut self.dirty);
        for route in &dirty {
            let nodes = self.snapshot[*route as usize].clone();
            self.set_route(*route, nodes);
        }
        for route in &dirty {
            self.is_dirty[*route as usize] = false;
        }
        self.dirty = dirty;
        self.dirty.clear();
    }

    /// Recounts every incremental quantity and compares.
    #[cfg(test)]
    pub(crate) fn check(&self) {
        let p = self.p;
        let mut seen = vec![false; p.n_act];
        for (index, route) in self.routes.iter().enumerate() {
            for (pos, node) in route.nodes.iter().enumerate() {
                if pos == 0 || pos == route.nodes.len() - 1 || !p.is_act(*node) {
                    continue;
                }
                assert!(!seen[*node as usize], "stop {node} appears twice");
                seen[*node as usize] = true;
                assert_eq!(self.route_of[*node as usize], index as u32);
                assert_eq!(self.pos_of[*node as usize], pos as u32);
            }
        }
        let mut missing = 0;
        for (index, job) in p.jobs.iter().enumerate() {
            let inside = seen[job.first as usize];
            assert_eq!(
                inside,
                self.route_of[job.first as usize] != NONE,
                "job {index}"
            );
            if job.acts == 2 {
                assert_eq!(inside, seen[job.first as usize + 1]);
            }
            if job.required && job.assignable && !inside {
                missing += 1;
            }
        }
        for (index, group) in p.groups.iter().enumerate() {
            let members: Vec<u32> = group
                .jobs
                .iter()
                .copied()
                .filter(|job| seen[p.jobs[*job as usize].first as usize])
                .collect();
            assert!(members.len() <= 1, "group {index} has several members");
            assert_eq!(
                self.group_member[index],
                members.first().copied().unwrap_or(NONE)
            );
            let servable = group
                .jobs
                .iter()
                .any(|job| p.jobs[*job as usize].assignable);
            if group.required && servable && members.is_empty() {
                missing += 1;
            }
        }
        assert_eq!(missing, self.missing, "missing count drifted");
        let total: f64 = self.routes.iter().map(|route| route.eval.cost).sum();
        assert!((total - self.cost_routes).abs() < 1e-6 * (1.0 + total.abs()));
    }

    /// Routes touched since the last commit.
    pub(crate) fn dirty_routes(&self) -> &[u32] {
        &self.dirty
    }

    pub(crate) fn export(&self) -> Vec<Vec<u32>> {
        self.routes
            .iter()
            .map(|route| route.nodes.clone())
            .collect()
    }

    /// Replaces the whole solution and commits it.
    pub(crate) fn load(&mut self, routes: &[Vec<u32>]) {
        // Empty everything first so no stop is ever in two routes.
        for index in 0..self.routes.len() {
            if self.routes[index].nodes != routes[index] && !self.routes[index].is_empty() {
                let vt = self.vt(index as u32);
                self.set_route(index as u32, vec![vt.start, vt.end]);
            }
        }
        for (index, nodes) in routes.iter().enumerate() {
            if self.routes[index].nodes != *nodes {
                self.set_route(index as u32, nodes.clone());
            }
        }
        self.commit();
    }
}

/// Drops reload visits that sit next to a depot or another reload.
fn strip_reloads(p: &Problem, nodes: &mut Vec<u32>) {
    let len = nodes.len();
    if len <= 2 {
        return;
    }
    let mut write = 1;
    for read in 1..len - 1 {
        let node = nodes[read];
        if !p.is_act(node) && (!p.is_act(nodes[write - 1]) || !p.is_act(nodes[read + 1])) {
            continue;
        }
        nodes[write] = node;
        write += 1;
    }
    nodes[write] = nodes[len - 1];
    nodes.truncate(write + 1);
}
