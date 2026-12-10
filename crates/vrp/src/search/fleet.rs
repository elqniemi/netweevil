//! Vehicle choice: move a whole route to an unused vehicle of another
//! type, alone or merged with a neighbouring route.

use crate::search::local::Search;
use crate::search::state::{EPS, Move, Piece, Plan};

/// Neighbouring routes tried as merge partners.
const PARTNERS: usize = 3;

impl Search<'_> {
    /// Whether every stop of a route may ride a vehicle with `mask` and
    /// the route makes no reload stop.
    fn portable(&self, route: u32, mask: u64) -> bool {
        let p = self.st.p;
        let details = &self.st.routes[route as usize];
        let inner = &details.nodes[1..details.nodes.len() - 1];
        !inner.is_empty()
            && (!p.has_skills || details.suf_mask[1] & !mask == 0)
            && inner.iter().all(|node| p.is_act(*node))
    }

    fn mark_route(&mut self, route: u32) {
        for index in 1..self.st.routes[route as usize].nodes.len() - 1 {
            let node = self.st.routes[route as usize].nodes[index];
            self.mark_node(node);
        }
    }

    /// Tried for the first stop of a route only, so once per route.
    pub(crate) fn improve_fleet(&mut self, u: u32) -> bool {
        let p = self.st.p;
        let ru = self.st.route_of[u as usize];
        if self.st.pos_of[u as usize] != 1 {
            return false;
        }
        let own = self.st.routes[ru as usize].vt as usize;
        let last = self.st.routes[ru as usize].len() - 1;
        for vt in 0..p.vtypes.len() {
            if vt == own || !self.portable(ru, p.vtypes[vt].mask) {
                continue;
            }
            let Some(target) = self.st.empty_route(vt) else {
                continue;
            };
            let shift = Move::two(
                Plan::new(ru).with(Piece::Pre(0)).with(Piece::Suf(ru, last)),
                Plan::new(target)
                    .with(Piece::Pre(0))
                    .range(ru, 1, last - 1)
                    .with(Piece::Suf(target, 1)),
            );
            if self.st.eval(&shift, -EPS).is_some() {
                self.st.apply(&shift);
                self.mark_route(target);
                return true;
            }
            let Some(delta) = self.st.eval(&shift, f64::INFINITY) else {
                continue;
            };
            if p.vtypes[vt].capacity == p.vtypes[own].capacity {
                continue;
            }
            // A larger vehicle may pay off once it also takes a
            // neighbouring route.
            let mut partners = [ru; PARTNERS];
            let mut count = 0;
            for slot in 0..p.k {
                let v = p.neighbours_of(u)[slot];
                if count == PARTNERS || !self.st.assigned(v) {
                    continue;
                }
                let rv = self.st.route_of[v as usize];
                if !partners[..count].contains(&rv)
                    && rv != ru
                    && self.portable(rv, p.vtypes[vt].mask)
                {
                    partners[count] = rv;
                    count += 1;
                }
            }
            if count == 0 {
                continue;
            }
            self.st.apply(&shift);
            let stops = last - 1;
            for rv in &partners[..count] {
                let rv = *rv;
                let end = self.st.routes[rv as usize].len() - 1;
                let leave = Plan::new(rv).with(Piece::Pre(0)).with(Piece::Suf(rv, end));
                let merges = [
                    Plan::new(target)
                        .with(Piece::Pre(stops))
                        .range(rv, 1, end - 1)
                        .with(Piece::Suf(target, stops + 1)),
                    Plan::new(target)
                        .with(Piece::Pre(0))
                        .range(rv, 1, end - 1)
                        .with(Piece::Suf(target, 1)),
                ];
                for merge in merges {
                    let mv = Move::two(leave, merge);
                    if self.st.eval(&mv, -delta - EPS).is_some() {
                        self.st.apply(&mv);
                        self.mark_route(target);
                        return true;
                    }
                }
            }
            let back = Move::two(
                Plan::new(target)
                    .with(Piece::Pre(0))
                    .with(Piece::Suf(target, stops + 1)),
                Plan::new(ru)
                    .with(Piece::Pre(0))
                    .range(target, 1, stops)
                    .with(Piece::Suf(ru, 1)),
            );
            self.st.apply(&back);
        }
        false
    }
}
