//! Moves on the depot visits of multi-trip routes: add a visit to an
//! overloaded route, drop one that does not pay, slide one along its
//! route (which hands the stops it passes to the neighbouring trip),
//! change its depot, and move or swap whole trips between and within
//! routes.

use super::*;
use crate::search::state::VIOL_LOAD;

/// How far a reload visit slides in either direction.
const SHIFT: u32 = 6;
/// Routes near a trip that are tried as its new home.
const TRIP_ROUTES: usize = 4;
/// Trips of one route that the trip moves look at.
const MAX_TRIPS: usize = 12;

impl Search<'_> {
    fn reload_count(&self, r: u32) -> usize {
        let p = self.st.p;
        let nodes = &self.st.routes[r as usize].nodes;
        nodes[1..nodes.len() - 1]
            .iter()
            .filter(|node| !p.is_act(**node))
            .count()
    }

    /// Whether the routes that a tail swap at `(ru, i)` and `(rv, j)`
    /// can produce stay within the reload limits of both vehicles, and
    /// both vehicles may visit the depots the tails reload at.
    pub(super) fn tails_within_reloads(&self, ru: u32, i: u32, rv: u32, j: u32) -> bool {
        let p = self.st.p;
        let (vt_u, vt_v) = (self.st.vt(ru), self.st.vt(rv));
        let (nu, nv) = (
            &self.st.routes[ru as usize].nodes,
            &self.st.routes[rv as usize].nodes,
        );
        let reloads = |nodes: &[u32]| nodes.iter().filter(|node| !p.is_act(**node)).count();
        let (total_u, total_v) = (reloads(&nu[1..nu.len() - 1]), reloads(&nv[1..nv.len() - 1]));
        if total_u == 0 && total_v == 0 {
            return true;
        }
        if vt_u.reloads != vt_v.reloads {
            return false;
        }
        // Both cuts sit at stops, so either variant of the swap splits
        // the reload visits the same way.
        let (head_u, head_v) = (reloads(&nu[1..i as usize]), reloads(&nv[1..j as usize]));
        head_u + total_v - head_v <= vt_u.max_reloads
            && head_v + total_u - head_u <= vt_v.max_reloads
    }

    /// Reload moves on the routes touched since the last commit. Stops
    /// around an applied slide or trip move are queued again.
    pub(crate) fn improve_reloads(&mut self) {
        let dirty: Vec<u32> = self.st.dirty_routes().to_vec();
        for r in dirty {
            if self.st.vt(r).reloads.is_empty() {
                continue;
            }
            self.place_reloads(r);
            for _ in 0..16 {
                if !self.shift_reloads(r) {
                    break;
                }
            }
            for _ in 0..8 {
                if !self.move_trips(r) {
                    break;
                }
            }
        }
    }

    /// Adds depot visits to an overloaded route and drops visits that no
    /// longer pay for their detour.
    fn place_reloads(&mut self, r: u32) {
        let p = self.st.p;
        let vt = self.st.vt(r);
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
            if self.st.routes[r as usize].eval.flags & VIOL_LOAD == 0 || reloads >= vt.max_reloads {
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

    /// Slides each reload visit of a route to the best gap within
    /// [`SHIFT`] stops, at the best depot. Sliding a visit past a stop
    /// moves that stop to the trip on the other side.
    fn shift_reloads(&mut self, r: u32) -> bool {
        let p = self.st.p;
        let vt = self.st.vt(r);
        let len = self.st.routes[r as usize].len();
        if len <= 4 {
            return false;
        }
        for pos in 1..len - 1 {
            let current = self.st.routes[r as usize].nodes[pos as usize];
            if p.is_act(current) {
                continue;
            }
            let mut best = -EPS;
            let mut best_mv = None;
            let mut best_at = pos;
            let mut candidates: Vec<(Move, u32)> = Vec::new();
            for depot in &vt.reloads {
                if *depot != current {
                    let mv = Move::one(
                        Plan::new(r)
                            .with(Piece::Pre(pos - 1))
                            .with(Piece::Node(*depot))
                            .with(Piece::Suf(r, pos + 1)),
                    );
                    if let Some(delta) = self.st.eval(&mv, best) {
                        best = delta;
                        best_mv = Some(mv);
                        best_at = pos;
                    }
                }
                let nodes = &self.st.routes[r as usize].nodes;
                let stop = |at: u32| at >= 1 && at + 1 < len && p.is_act(nodes[at as usize]);
                // To the left: the visit lands after position `at`.
                let mut at = pos - 1;
                for _ in 0..SHIFT {
                    if !stop(at) || !stop(at - 1) {
                        break;
                    }
                    at -= 1;
                    let mv = Move::one(
                        Plan::new(r)
                            .with(Piece::Pre(at))
                            .with(Piece::Node(*depot))
                            .range(r, at + 1, pos - 1)
                            .with(Piece::Suf(r, pos + 1)),
                    );
                    candidates.push((mv, at + 1));
                }
                // To the right: the visit lands after position `at`.
                let mut at = pos;
                for _ in 0..SHIFT {
                    if !stop(at + 1) || !stop(at + 2) {
                        break;
                    }
                    at += 1;
                    let mv = Move::one(
                        Plan::new(r)
                            .with(Piece::Pre(pos - 1))
                            .range(r, pos + 1, at)
                            .with(Piece::Node(*depot))
                            .with(Piece::Suf(r, at + 1)),
                    );
                    candidates.push((mv, at));
                }
            }
            for (mv, at) in candidates.drain(..) {
                if let Some(delta) = self.st.eval(&mv, best) {
                    best = delta;
                    best_mv = Some(mv);
                    best_at = at;
                }
            }
            if let Some(mv) = best_mv {
                self.st.apply(&mv);
                let nodes = &self.st.routes[r as usize].nodes;
                let around: Vec<u32> = [pos, pos + 1, best_at, best_at + 1]
                    .into_iter()
                    .flat_map(|at| [at.saturating_sub(1), at])
                    .filter_map(|at| nodes.get(at as usize).copied())
                    .collect();
                for node in around {
                    self.mark_node(node);
                }
                return true;
            }
        }
        false
    }

    /// The trips of a route as inclusive position ranges of its stops.
    fn trips(&self, r: u32, out: &mut Vec<(u32, u32)>) {
        let p = self.st.p;
        out.clear();
        let nodes = &self.st.routes[r as usize].nodes;
        let mut first = 1;
        for pos in 1..nodes.len() as u32 {
            let boundary = pos as usize == nodes.len() - 1 || !p.is_act(nodes[pos as usize]);
            if boundary {
                if pos > first && out.len() < MAX_TRIPS {
                    out.push((first, pos - 1));
                }
                first = pos + 1;
            }
        }
    }

    /// Whether positions `a..=b` of `r` are plain clients that a vehicle
    /// with `mask` may serve.
    fn trip_fits(&self, r: u32, a: u32, b: u32, mask: u64) -> bool {
        let p = self.st.p;
        self.st.routes[r as usize].nodes[a as usize..=b as usize]
            .iter()
            .all(|node| {
                p.kind[*node as usize] == Kind::Client && p.act_mask[*node as usize] & !mask == 0
            })
    }

    fn mark_trip_ends(&mut self, r: u32) {
        let p = self.st.p;
        let nodes = &self.st.routes[r as usize].nodes;
        let mut marks = Vec::new();
        for pos in 1..nodes.len() - 1 {
            if p.is_act(nodes[pos]) && (!p.is_act(nodes[pos - 1]) || !p.is_act(nodes[pos + 1])) {
                marks.push(nodes[pos]);
            }
        }
        for node in marks {
            self.mark(node);
        }
    }

    /// Moves a whole trip of `r` to another route or another place in
    /// its own route, or swaps it with a trip there.
    fn move_trips(&mut self, r: u32) -> bool {
        let p = self.st.p;
        let mut own = Vec::new();
        self.trips(r, &mut own);
        if own.is_empty() {
            return false;
        }
        let mut other = Vec::new();
        for (index, &(a, b)) in own.iter().enumerate() {
            // Within the route: swap with a later trip.
            for &(c, d) in &own[index + 1..] {
                let last = self.st.routes[r as usize].len() - 1;
                let plan = Self::reorder(
                    r,
                    &[
                        (0, a - 1, false),
                        (c, d, false),
                        (b + 1, c - 1, false),
                        (a, b, false),
                        (d + 1, last, false),
                    ],
                );
                if self.accept(&Move::one(plan), 0.0) {
                    self.mark_trip_ends(r);
                    return true;
                }
            }
            // Routes near the ends of the trip.
            let mut routes = [NONE; TRIP_ROUTES];
            let mut count = 0;
            for end in [a, b] {
                let u = self.st.routes[r as usize].nodes[end as usize];
                for slot in 0..p.k {
                    if count == TRIP_ROUTES {
                        break;
                    }
                    let v = p.neighbours_of(u)[slot];
                    if !self.st.assigned(v) {
                        continue;
                    }
                    let rv = self.st.route_of[v as usize];
                    if rv != r && !routes[..count].contains(&rv) {
                        routes[count] = rv;
                        count += 1;
                    }
                }
            }
            for rv in routes.into_iter().take(count) {
                let vt = self.st.vt(rv);
                if !self.trip_fits(r, a, b, vt.mask) {
                    continue;
                }
                let leave = Plan::new(r)
                    .with(Piece::Pre(a - 1))
                    .with(Piece::Suf(r, b + 1));
                self.trips(rv, &mut other);
                let last = self.st.routes[rv as usize].len() - 1;
                if !vt.reloads.is_empty() && self.reload_count(rv) < vt.max_reloads {
                    for depot in &vt.reloads {
                        // As a new trip before or after each trip of `rv`.
                        let mut gaps = vec![0];
                        gaps.extend(other.iter().map(|&(_, d)| d));
                        for gap in gaps {
                            let mut plan = Plan::new(rv).with(Piece::Pre(gap));
                            let at_end = gap + 1 == last;
                            if gap > 0 && p.is_act(self.st.routes[rv as usize].nodes[gap as usize])
                            {
                                plan = plan.with(Piece::Node(*depot));
                            }
                            plan = plan.range(r, a, b);
                            if !at_end
                                && p.is_act(self.st.routes[rv as usize].nodes[gap as usize + 1])
                            {
                                plan = plan.with(Piece::Node(*depot));
                            }
                            let mv = Move::two(leave, plan.with(Piece::Suf(rv, gap + 1)));
                            if self.accept(&mv, 0.0) {
                                self.mark_trip_ends(r);
                                self.mark_trip_ends(rv);
                                return true;
                            }
                        }
                    }
                }
                let mask = self.st.vt(r).mask;
                for &(c, d) in &other {
                    if !self.trip_fits(rv, c, d, mask) {
                        continue;
                    }
                    let mv = Move::two(
                        Plan::new(r)
                            .with(Piece::Pre(a - 1))
                            .range(rv, c, d)
                            .with(Piece::Suf(r, b + 1)),
                        Plan::new(rv)
                            .with(Piece::Pre(c - 1))
                            .range(r, a, b)
                            .with(Piece::Suf(rv, d + 1)),
                    );
                    if self.accept(&mv, 0.0) {
                        self.mark_trip_ends(r);
                        self.mark_trip_ends(rv);
                        return true;
                    }
                }
            }
        }
        false
    }
}
