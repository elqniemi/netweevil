//! Granular local search over a work queue of promising stops.
//!
//! Each queued stop is tried against its neighbour list with segment
//! relocations and exchanges of up to two stops, tail swaps between
//! routes (2-opt*) and reversals within a route (2-opt). The first
//! improving move is applied and the stops around it are queued again.

use crate::problem::{Kind, MAX_DIMS};
use crate::rng::Rng;
use crate::search::state::{EPS, Move, NONE, Piece, Plan, State};

mod bounds;
mod optional;
mod reload;

pub(crate) struct Search<'a> {
    pub st: State<'a>,
    pub rng: Rng,
    queue: Vec<u32>,
    in_queue: Vec<bool>,
    /// Scratch for precedence checks: last epoch a job's pickup was seen.
    seen: Vec<u32>,
    epoch: u32,
    order: Vec<u32>,
    pub(crate) removed: Vec<u32>,
    pub(crate) is_removed: Vec<bool>,
    pub(crate) ruined: Vec<u32>,
    /// Optional jobs the next recreate step brings in regardless of cost.
    pub(crate) invited: Vec<u32>,
    pub(crate) has_optional: bool,
    pub(crate) sort_keys: Vec<[f64; 4]>,
}

impl<'a> Search<'a> {
    pub(crate) fn new(st: State<'a>, rng: Rng) -> Self {
        let p = st.p;
        let n = p.n_act;
        let mut sort_keys = Vec::with_capacity(n);
        let vt = &p.vtypes[0];
        let data = &p.profiles[vt.profile];
        for act in 0..n {
            let mut demand = 0.0;
            for (dim, single) in p.load_single(act as u32).iter().enumerate() {
                demand += single.d.max(single.s.abs()) / p.avg_demand[dim];
            }
            let far = data.dist[vt.start as usize * p.n_nodes + act];
            let window = &p.single_t[act];
            sort_keys.push([demand, far, window.late, window.early]);
        }
        Self {
            st,
            rng,
            queue: Vec::new(),
            in_queue: vec![false; n],
            seen: vec![0; p.jobs.len()],
            epoch: 0,
            order: Vec::new(),
            removed: Vec::new(),
            is_removed: vec![false; n],
            ruined: Vec::new(),
            invited: Vec::new(),
            has_optional: p.jobs.iter().any(|job| !job.required && job.assignable),
            sort_keys,
        }
    }

    #[inline]
    pub(crate) fn mark(&mut self, act: u32) {
        if !self.in_queue[act as usize] {
            self.in_queue[act as usize] = true;
            self.queue.push(act);
        }
    }

    #[inline]
    pub(crate) fn mark_node(&mut self, node: u32) {
        if self.st.p.is_act(node) {
            self.mark(node);
        }
    }

    /// Queues a stop and the stops next to it on its route.
    pub(crate) fn touch(&mut self, act: u32) {
        self.mark(act);
        let route = self.st.route_of[act as usize];
        if route != NONE {
            let pos = self.st.pos_of[act as usize] as usize;
            let nodes = &self.st.routes[route as usize].nodes;
            let (before, after) = (nodes[pos - 1], nodes[pos + 1]);
            self.mark_node(before);
            self.mark_node(after);
        }
    }

    pub(crate) fn mark_all(&mut self) {
        self.order.clear();
        self.order.extend(0..self.st.p.n_act as u32);
        let mut order = std::mem::take(&mut self.order);
        self.rng.shuffle(&mut order);
        for act in &order {
            self.mark(*act);
        }
        self.order = order;
    }

    /// Runs until no queued stop has an improving move.
    pub(crate) fn local_search(&mut self) {
        // Reload moves queue the stops they touch; a few passes settle.
        for _ in 0..4 {
            while let Some(u) = self.queue.pop() {
                self.in_queue[u as usize] = false;
                if !self.st.assigned(u) {
                    self.improve_unassigned(u);
                    continue;
                }
                let mut rounds = 0;
                while self.improve(u) && self.st.assigned(u) && rounds < 8 {
                    rounds += 1;
                }
            }
            if !self.st.p.has_reloads {
                break;
            }
            self.improve_reloads();
            if self.queue.is_empty() {
                break;
            }
        }
    }

    /// Applies a move when it lowers the cost.
    #[inline]
    fn accept(&mut self, mv: &Move, extra: f64) -> bool {
        let Some(delta) = self.st.eval(mv, -EPS - extra) else {
            return false;
        };
        if self.st.p.has_shipments && mv.plans().len() == 1 && !self.keeps_order(mv) {
            return false;
        }
        let before = self.st.cost();
        self.st.apply(mv);
        debug_assert!(
            (self.st.cost() - before - delta - extra).abs() < 1e-6 * (1.0 + before.abs()),
            "move predicted {delta} but changed the cost by {}: {mv:?}",
            self.st.cost() - before - extra
        );
        true
    }

    /// Whether every delivery of a reordered route still follows its
    /// pickup.
    fn keeps_order(&mut self, mv: &Move) -> bool {
        let p = self.st.p;
        let plan = &mv.plans()[0];
        self.epoch += 1;
        let epoch = self.epoch;
        let mut ok = true;
        let mut visit = |node: u32, seen: &mut [u32]| {
            if !p.is_act(node) {
                return;
            }
            let job = p.act_job[node as usize] as usize;
            match p.kind[node as usize] {
                Kind::Pickup => seen[job] = epoch,
                Kind::Delivery => ok &= seen[job] == epoch,
                Kind::Client => {}
            }
        };
        let own = &self.st.routes[plan.route as usize];
        for piece in plan.pieces() {
            match *piece {
                Piece::Pre(pos) => {
                    for node in &own.nodes[..=pos as usize] {
                        visit(*node, &mut self.seen);
                    }
                }
                Piece::Node(node) => visit(node, &mut self.seen),
                Piece::Range(r, a, b) => {
                    for node in &self.st.routes[r as usize].nodes[a as usize..=b as usize] {
                        visit(*node, &mut self.seen);
                    }
                }
                Piece::Rev(r, a, b) => {
                    for node in self.st.routes[r as usize].nodes[a as usize..=b as usize]
                        .iter()
                        .rev()
                    {
                        visit(*node, &mut self.seen);
                    }
                }
                Piece::Suf(r, pos) => {
                    for node in &self.st.routes[r as usize].nodes[pos as usize..] {
                        visit(*node, &mut self.seen);
                    }
                }
            }
        }
        ok
    }

    /// Number of consecutive stops from `pos` (at most `most`) that may
    /// move. Between routes only plain clients the target can serve move.
    #[inline]
    fn movable(&self, route: u32, pos: u32, most: u32, target_mask: Option<u64>) -> u32 {
        let p = self.st.p;
        let nodes = &self.st.routes[route as usize].nodes;
        let mut count = 0;
        while count < most {
            let Some(node) = nodes.get((pos + count) as usize).copied() else {
                break;
            };
            if !p.is_act(node) {
                break;
            }
            if let Some(mask) = target_mask
                && (p.kind[node as usize] != Kind::Client || p.act_mask[node as usize] & !mask != 0)
            {
                break;
            }
            count += 1;
        }
        count
    }

    /// Tries every move between `u` and its neighbour `v`.
    fn improve(&mut self, u: u32) -> bool {
        let p = self.st.p;
        let job = &p.jobs[p.act_job[u as usize] as usize];
        if p.kind[u as usize] == Kind::Client {
            if !job.required && self.try_remove(u) {
                return true;
            }
            if job.group.is_some() && self.try_replace_group(u) {
                return true;
            }
        } else if self.improve_shipment(u) {
            return true;
        }
        for index in 0..p.k {
            let v = p.neighbours_of(u)[index];
            if v == u || !self.st.assigned(v) {
                continue;
            }
            let (ru, rv) = (self.st.route_of[u as usize], self.st.route_of[v as usize]);
            let applied = if ru == rv {
                self.intra(ru, u, v)
            } else {
                self.inter(u, v)
            };
            if applied {
                return true;
            }
        }
        if p.kind[u as usize] == Kind::Client && self.try_empty_route(u) {
            return true;
        }
        p.vtypes.len() > 1 && self.improve_fleet(u)
    }

    fn inter(&mut self, u: u32, v: u32) -> bool {
        let p = self.st.p;
        let (ru, rv) = (self.st.route_of[u as usize], self.st.route_of[v as usize]);
        let (i, j) = (self.st.pos_of[u as usize], self.st.pos_of[v as usize]);
        let (mask_u, mask_v) = (self.st.vt(ru).mask, self.st.vt(rv).mask);
        let a_max = self.movable(ru, i, 2, Some(mask_v));
        let b_max = self.movable(rv, j, 2, Some(mask_u));
        let exchange = |a: u32, at: u32, b: u32| {
            Move::two(
                Plan::new(ru)
                    .with(Piece::Pre(i - 1))
                    .range(rv, at, at + b - 1)
                    .with(Piece::Suf(ru, i + a)),
                Plan::new(rv)
                    .with(Piece::Pre(at - 1))
                    .range(ru, i, i + a - 1)
                    .with(Piece::Suf(rv, at + b)),
            )
        };
        let lower = self.pair_bounds(ru, i, rv, j, a_max, b_max);
        let mut found = None;
        'search: {
            for a in 1..=a_max {
                for (side, at) in [j + 1, j].into_iter().enumerate() {
                    if lower[(a as usize - 1) * 2 + side] >= -EPS {
                        continue;
                    }
                    let mv = exchange(a, at, 0);
                    if self.accept(&mv, 0.0) {
                        found = Some(mv);
                        break 'search;
                    }
                }
                for b in 1..=b_max {
                    if lower[3 + a as usize + 2 * (b as usize - 1)] >= -EPS {
                        continue;
                    }
                    let mv = exchange(a, j, b);
                    if self.accept(&mv, 0.0) {
                        found = Some(mv);
                        break 'search;
                    }
                }
            }
            // Swapped tails carry their reload visits along.
            if p.has_reloads && !self.tails_within_reloads(ru, i, rv, j) {
                break 'search;
            }
            let (route_u, route_v) = (&self.st.routes[ru as usize], &self.st.routes[rv as usize]);
            // u followed by v's tail.
            let mut first = true;
            let mut second = true;
            if p.has_skills {
                first = route_v.suf_mask[j as usize] & !mask_u == 0
                    && route_u.suf_mask[i as usize + 1] & !mask_v == 0;
                second = route_u.suf_mask[i as usize] & !mask_v == 0
                    && route_v.suf_mask[j as usize + 1] & !mask_u == 0;
            }
            if p.has_shipments {
                first &= route_u.open[i as usize] == 0 && route_v.open[j as usize - 1] == 0;
                second &= route_v.open[j as usize] == 0 && route_u.open[i as usize - 1] == 0;
            }
            if first && lower[8] < -EPS {
                let mv = Move::two(
                    Plan::new(ru).with(Piece::Pre(i)).with(Piece::Suf(rv, j)),
                    Plan::new(rv)
                        .with(Piece::Pre(j - 1))
                        .with(Piece::Suf(ru, i + 1)),
                );
                if self.accept(&mv, 0.0) {
                    found = Some(mv);
                    break 'search;
                }
            }
            if second && lower[9] < -EPS {
                let mv = Move::two(
                    Plan::new(rv).with(Piece::Pre(j)).with(Piece::Suf(ru, i)),
                    Plan::new(ru)
                        .with(Piece::Pre(i - 1))
                        .with(Piece::Suf(rv, j + 1)),
                );
                if self.accept(&mv, 0.0) {
                    found = Some(mv);
                    break 'search;
                }
            }
        }
        if found.is_none() {
            return false;
        }
        self.touch(u);
        self.touch(v);
        // Stops left behind where a segment was cut out.
        for (route, pos) in [(ru, i), (rv, j)] {
            let nodes = &self.st.routes[route as usize].nodes;
            let around = [
                nodes.get(pos as usize - 1).copied(),
                nodes.get(pos as usize).copied(),
            ];
            for node in around.into_iter().flatten() {
                self.mark_node(node);
            }
        }
        true
    }

    /// The route with its positions rearranged into `parts`, each an
    /// inclusive range that may be empty (`a > b`) or reversed.
    fn reorder(route: u32, parts: &[(u32, u32, bool)]) -> Plan {
        let mut plan = Plan::new(route);
        let last = parts.len() - 1;
        for (index, (a, b, reversed)) in parts.iter().copied().enumerate() {
            if index == 0 {
                plan = plan.with(Piece::Pre(b));
            } else if index == last {
                plan = plan.with(Piece::Suf(route, a));
            } else if a > b {
                continue;
            } else if reversed {
                plan = plan.with(Piece::Rev(route, a, b));
            } else {
                plan = plan.with(Piece::Range(route, a, b));
            }
        }
        plan
    }

    pub(crate) fn intra(&mut self, r: u32, u: u32, v: u32) -> bool {
        let (i, j) = (self.st.pos_of[u as usize], self.st.pos_of[v as usize]);
        let last = self.st.routes[r as usize].len() - 1;
        let a_max = self.movable(r, i, 2, None);
        let b_max = self.movable(r, j, 2, None);
        // The closed-form bounds assume the two segments share no edge.
        let lower = if i.abs_diff(j) >= 4 {
            self.pair_bounds(r, i, r, j, a_max, b_max)
        } else {
            [f64::NEG_INFINITY; 11]
        };
        let mut applied = false;
        'search: {
            for a in 1..=a_max {
                let end = i + a - 1;
                // Relocate the segment to just after `at`.
                for (side, at) in [j, j - 1].into_iter().enumerate() {
                    if lower[(a as usize - 1) * 2 + side] >= -EPS {
                        continue;
                    }
                    let plan = if at > end {
                        Self::reorder(
                            r,
                            &[
                                (0, i - 1, false),
                                (end + 1, at, false),
                                (i, end, false),
                                (at + 1, last, false),
                            ],
                        )
                    } else if at + 1 < i {
                        Self::reorder(
                            r,
                            &[
                                (0, at, false),
                                (i, end, false),
                                (at + 1, i - 1, false),
                                (end + 1, last, false),
                            ],
                        )
                    } else {
                        continue;
                    };
                    if self.accept(&Move::one(plan), 0.0) {
                        applied = true;
                        break 'search;
                    }
                }
                for b in 1..=b_max {
                    if lower[3 + a as usize + 2 * (b as usize - 1)] >= -EPS {
                        continue;
                    }
                    let other_end = j + b - 1;
                    let plan = if end < j {
                        Self::reorder(
                            r,
                            &[
                                (0, i - 1, false),
                                (j, other_end, false),
                                (end + 1, j - 1, false),
                                (i, end, false),
                                (other_end + 1, last, false),
                            ],
                        )
                    } else if other_end < i {
                        Self::reorder(
                            r,
                            &[
                                (0, j - 1, false),
                                (i, end, false),
                                (other_end + 1, i - 1, false),
                                (j, other_end, false),
                                (end + 1, last, false),
                            ],
                        )
                    } else {
                        continue;
                    };
                    if self.accept(&Move::one(plan), 0.0) {
                        applied = true;
                        break 'search;
                    }
                }
            }
            let (low, high) = (i.min(j), i.max(j));
            if high - low >= 2 && lower[10] < -EPS {
                let plan = Self::reorder(
                    r,
                    &[
                        (0, low, false),
                        (low + 1, high, true),
                        (high + 1, last, false),
                    ],
                );
                if self.accept(&Move::one(plan), 0.0) {
                    applied = true;
                    break 'search;
                }
            }
        }
        if !applied {
            return false;
        }
        self.touch(u);
        self.touch(v);
        let nodes = &self.st.routes[r as usize].nodes;
        let around = [
            nodes.get(i as usize).copied(),
            nodes.get(j as usize).copied(),
            nodes.get(i as usize + 1).copied(),
            nodes.get(j as usize + 1).copied(),
        ];
        for node in around.into_iter().flatten() {
            self.mark_node(node);
        }
        true
    }
}
