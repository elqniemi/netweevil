//! Cheapest insertion of jobs, shipment moves and reload placement.

use crate::problem::Kind;
use crate::search::local::Search;
use crate::search::state::{EPS, Move, NONE, Piece, Plan, VIOL_LOAD};

/// Longest stretch between the two stops of a shipment that insertion
/// considers.
const PAIR_WINDOW: u32 = 30;
/// Routes near a shipment that insertion considers.
const PAIR_ROUTES: usize = 8;

impl Search<'_> {
    /// Inserts a job at its cheapest position if that costs less than
    /// `bound`. `blink` is the chance of skipping each position.
    pub(crate) fn insert_job(&mut self, job: u32, blink: f64, bound: f64) -> bool {
        let p = self.st.p;
        let first = p.jobs[job as usize].first;
        let single = p.jobs[job as usize].acts == 1;
        let mut found = if single {
            self.best_client(first, blink, bound)
        } else {
            self.best_pair(job, blink, bound, NONE)
        };
        if found.is_none() && blink > 0.0 && bound == f64::INFINITY {
            found = if single {
                self.best_client(first, 0.0, bound)
            } else {
                self.best_pair(job, 0.0, bound, NONE)
            };
        }
        let Some(mv) = found else {
            return false;
        };
        self.st.apply(&mv);
        self.touch(first);
        if !single {
            self.touch(first + 1);
        }
        true
    }

    fn best_client(&mut self, u: u32, blink: f64, bound: f64) -> Option<Move> {
        let p = self.st.p;
        let mask = p.act_mask[u as usize];
        let mut best = bound;
        let mut best_mv = None;
        let mut near = false;
        let insert = |route: u32, pos: u32| {
            Move::one(
                Plan::new(route)
                    .with(Piece::Pre(pos))
                    .with(Piece::Node(u))
                    .with(Piece::Suf(route, pos + 1)),
            )
        };
        for slot in 0..p.k {
            let v = p.neighbours_of(u)[slot];
            if v == u || !self.st.assigned(v) {
                continue;
            }
            let route = self.st.route_of[v as usize];
            if mask & !self.st.vt(route).mask != 0 {
                continue;
            }
            near = true;
            let pos = self.st.pos_of[v as usize];
            for at in [pos - 1, pos] {
                if blink > 0.0 && self.rng.unit() < blink {
                    continue;
                }
                let mv = insert(route, at);
                if let Some(delta) = self.st.eval(&mv, best) {
                    best = delta;
                    best_mv = Some(mv);
                }
                if p.has_reloads {
                    self.best_with_reload(u, route, at, &mut best, &mut best_mv);
                }
            }
        }
        for (vt, details) in p.vtypes.iter().enumerate() {
            if mask & !details.mask != 0 {
                continue;
            }
            if let Some(route) = self.st.empty_route(vt) {
                let mv = insert(route, 0);
                if let Some(delta) = self.st.eval(&mv, best) {
                    best = delta;
                    best_mv = Some(mv);
                }
            }
        }
        if !near {
            for route in 0..self.st.routes.len() as u32 {
                if self.st.routes[route as usize].is_empty() || mask & !self.st.vt(route).mask != 0
                {
                    continue;
                }
                for at in 0..self.st.routes[route as usize].len() - 1 {
                    let mv = insert(route, at);
                    if let Some(delta) = self.st.eval(&mv, best) {
                        best = delta;
                        best_mv = Some(mv);
                    }
                }
            }
        }
        best_mv
    }

    /// Insertion of a client after position `at` as the last stop of a
    /// trip or the first of a new one, with a depot visit beside it.
    fn best_with_reload(
        &mut self,
        u: u32,
        route: u32,
        at: u32,
        best: &mut f64,
        best_mv: &mut Option<Move>,
    ) {
        let p = self.st.p;
        let vt = self.st.vt(route);
        if vt.reloads.is_empty() {
            return;
        }
        let nodes = &self.st.routes[route as usize].nodes;
        let reloads = nodes[1..nodes.len() - 1]
            .iter()
            .filter(|node| !p.is_act(**node))
            .count();
        if reloads >= vt.max_reloads {
            return;
        }
        let (before, after) = (
            p.is_act(nodes[at as usize]),
            p.is_act(nodes[at as usize + 1]),
        );
        for depot in &vt.reloads {
            let head = Plan::new(route).with(Piece::Pre(at));
            let tail = Piece::Suf(route, at + 1);
            let options = [
                (before, [Piece::Node(*depot), Piece::Node(u)]),
                (after, [Piece::Node(u), Piece::Node(*depot)]),
            ];
            for (sensible, [first, second]) in options {
                if !sensible {
                    continue;
                }
                let mv = Move::one(head.with(first).with(second).with(tail));
                if let Some(delta) = self.st.eval(&mv, *best) {
                    *best = delta;
                    *best_mv = Some(mv);
                }
            }
        }
    }

    /// Cheapest positions for both stops of a shipment on one route.
    fn best_pair(&mut self, job: u32, blink: f64, bound: f64, exclude: u32) -> Option<Move> {
        let p = self.st.p;
        let pickup = p.jobs[job as usize].first;
        let delivery = pickup + 1;
        let mask = p.jobs[job as usize].mask;
        let mut routes: Vec<u32> = Vec::with_capacity(PAIR_ROUTES + p.vtypes.len());
        for act in [pickup, delivery] {
            for slot in 0..p.k {
                let v = p.neighbours_of(act)[slot];
                if !self.st.assigned(v) || p.act_job[v as usize] == job {
                    continue;
                }
                let route = self.st.route_of[v as usize];
                if routes.len() < PAIR_ROUTES && !routes.contains(&route) {
                    routes.push(route);
                }
            }
        }
        if routes.is_empty() {
            routes.extend(
                (0..self.st.routes.len() as u32)
                    .filter(|route| !self.st.routes[*route as usize].is_empty()),
            );
        }
        for vt in 0..p.vtypes.len() {
            if let Some(route) = self.st.empty_route(vt) {
                routes.push(route);
            }
        }
        let mut best = bound;
        let mut best_mv = None;
        for route in routes {
            if route == exclude || mask & !self.st.vt(route).mask != 0 {
                continue;
            }
            let last = self.st.routes[route as usize].len() - 1;
            // Detours priced straight from the matrix rule most positions
            // out before a move is built. The cost of a route is never
            // below its fixed and distance cost, so a detour that alone
            // outweighs the slack of the route cannot win.
            let vt = self.st.vt(route);
            let dist = &p.profiles[vt.profile].dist;
            let leg = |a: u32, b: u32| dist[a as usize * p.n_nodes + b as usize];
            let gate = p.makespan_cost == 0.0;
            let slack = self.st.routes[route as usize].slack;
            for i in 0..last {
                if blink > 0.0 && self.rng.unit() < blink {
                    continue;
                }
                let nodes = &self.st.routes[route as usize].nodes;
                let (a, b) = (nodes[i as usize], nodes[i as usize + 1]);
                let apart = leg(a, pickup) + leg(pickup, b) - leg(a, b);
                let together =
                    leg(a, pickup) + leg(pickup, delivery) + leg(delivery, b) - leg(a, b);
                let far = gate && vt.unit_dist * apart - slack >= best;
                for j in i..last.min(i + PAIR_WINDOW + 1) {
                    if gate {
                        let detour = if j == i {
                            together
                        } else if far {
                            break;
                        } else {
                            let nodes = &self.st.routes[route as usize].nodes;
                            let (c, d) = (nodes[j as usize], nodes[j as usize + 1]);
                            apart + leg(c, delivery) + leg(delivery, d) - leg(c, d)
                        };
                        if vt.unit_dist * detour - slack >= best {
                            continue;
                        }
                    }
                    let mv = Move::one(
                        Plan::new(route)
                            .with(Piece::Pre(i))
                            .with(Piece::Node(pickup))
                            .range(route, i + 1, j)
                            .with(Piece::Node(delivery))
                            .with(Piece::Suf(route, j + 1)),
                    );
                    if let Some(delta) = self.st.eval(&mv, best) {
                        best = delta;
                        best_mv = Some(mv);
                    }
                }
            }
        }
        best_mv
    }

    /// Moves for a shipment stop: reposition it on its route, or carry
    /// the whole shipment to another route.
    pub(crate) fn improve_shipment(&mut self, u: u32) -> bool {
        let p = self.st.p;
        let job = p.act_job[u as usize];
        let r = self.st.route_of[u as usize];
        for slot in 0..p.k {
            let v = p.neighbours_of(u)[slot];
            if v == u || self.st.route_of[v as usize] != r {
                continue;
            }
            if self.intra(r, u, v) {
                return true;
            }
        }
        let details = &p.jobs[job as usize];
        if !details.required && self.remove_pair(job, details.prize, true) {
            return true;
        }
        if p.kind[u as usize] != Kind::Pickup {
            return false;
        }
        // Carry the shipment elsewhere when removal plus reinsertion pays.
        // Stepping back below relies on positions that reload visits
        // may shift.
        if p.makespan_cost > 0.0 && p.has_reloads {
            return false;
        }
        let Some(saving) = self.removal_delta(job) else {
            return false;
        };
        let Some(insertion) = self.best_pair(job, 0.0, -EPS - saving, r) else {
            return false;
        };
        let before = self.st.cost();
        let (i, j) = (self.st.pos_of[u as usize], self.st.pos_of[u as usize + 1]);
        let nodes = &self.st.routes[r as usize].nodes;
        let (a, b) = (i as usize, j as usize);
        let around = [nodes[a - 1], nodes[a + 1], nodes[b - 1], nodes[b + 1]];
        let away = self.pair_removal(job);
        self.st.apply(&away);
        self.st.apply(&insertion);
        // With a makespan term the two steps do not add up; check the
        // outcome and step back when it is no gain.
        if p.makespan_cost > 0.0 && self.st.cost() >= before - EPS {
            let away = self.pair_removal(job);
            self.st.apply(&away);
            let back = Move::one(
                Plan::new(r)
                    .with(Piece::Pre(i - 1))
                    .with(Piece::Node(u))
                    .range(r, i, j - 2)
                    .with(Piece::Node(u + 1))
                    .with(Piece::Suf(r, j - 1)),
            );
            self.st.apply(&back);
            return false;
        }
        for node in around {
            if node != u && node != u + 1 {
                self.mark_node(node);
            }
        }
        self.touch(u);
        self.touch(u + 1);
        true
    }

    fn pair_removal(&self, job: u32) -> Move {
        let pickup = self.st.p.jobs[job as usize].first;
        let r = self.st.route_of[pickup as usize];
        let (i, j) = (
            self.st.pos_of[pickup as usize],
            self.st.pos_of[pickup as usize + 1],
        );
        Move::one(
            Plan::new(r)
                .with(Piece::Pre(i - 1))
                .range(r, i + 1, j - 1)
                .with(Piece::Suf(r, j + 1)),
        )
    }

    fn removal_delta(&mut self, job: u32) -> Option<f64> {
        let mv = self.pair_removal(job);
        self.st.eval(&mv, f64::INFINITY)
    }

    /// Takes a shipment out. With `only_if_better` the removal must save
    /// more than `prize`.
    fn remove_pair(&mut self, job: u32, prize: f64, only_if_better: bool) -> bool {
        let mv = self.pair_removal(job);
        if only_if_better && self.st.eval(&mv, -EPS - prize).is_none() {
            return false;
        }
        let pickup = self.st.p.jobs[job as usize].first;
        let r = self.st.route_of[pickup as usize];
        let (i, j) = (
            self.st.pos_of[pickup as usize],
            self.st.pos_of[pickup as usize + 1],
        );
        self.st.apply(&mv);
        let nodes = &self.st.routes[r as usize].nodes;
        let around = [
            nodes.get(i as usize - 1).copied(),
            nodes.get(i as usize).copied(),
            nodes.get(j as usize - 2).copied(),
            nodes.get(j as usize - 1).copied(),
        ];
        for node in around.into_iter().flatten() {
            if self.st.p.is_act(node) {
                self.mark(node);
            }
        }
        true
    }

    /// Adds depot visits to overloaded routes and drops visits that no
    /// longer pay for their detour.
    pub(crate) fn improve_reloads(&mut self) {
        let p = self.st.p;
        let dirty: Vec<u32> = self.st.dirty_routes().to_vec();
        for r in dirty {
            let vt = self.st.vt(r);
            if vt.reloads.is_empty() {
                continue;
            }
            for _ in 0..64 {
                let len = self.st.routes[r as usize].len();
                if len <= 2 {
                    break;
                }
                let mut changed = false;
                let mut reloads = 0;
                for pos in 1..len - 1 {
                    if p.is_act(self.st.routes[r as usize].nodes[pos as usize]) {
                        continue;
                    }
                    reloads += 1;
                    let mv = Move::one(
                        Plan::new(r)
                            .with(Piece::Pre(pos - 1))
                            .with(Piece::Suf(r, pos + 1)),
                    );
                    if self.st.eval(&mv, -EPS).is_some() {
                        self.st.apply(&mv);
                        changed = true;
                        break;
                    }
                }
                if changed {
                    continue;
                }
                if self.st.routes[r as usize].eval.flags & VIOL_LOAD == 0
                    || reloads >= vt.max_reloads
                {
                    break;
                }
                let mut best = -EPS;
                let mut best_mv = None;
                for pos in 1..len - 2 {
                    for depot in &vt.reloads {
                        let mv = Move::one(
                            Plan::new(r)
                                .with(Piece::Pre(pos))
                                .with(Piece::Node(*depot))
                                .with(Piece::Suf(r, pos + 1)),
                        );
                        if let Some(delta) = self.st.eval(&mv, best) {
                            best = delta;
                            best_mv = Some(mv);
                        }
                    }
                }
                match best_mv {
                    Some(mv) => self.st.apply(&mv),
                    None => break,
                }
            }
        }
    }
}
