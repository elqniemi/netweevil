//! Moves that change which jobs are served and which vehicles are used:
//! open a new route, drop an optional client, swap group members, bring
//! in a job that is left out.

use super::*;

impl Search<'_> {
    /// Moves a client to an unused vehicle of each type.
    pub(super) fn try_empty_route(&mut self, u: u32) -> bool {
        let p = self.st.p;
        let ru = self.st.route_of[u as usize];
        let i = self.st.pos_of[u as usize];
        let only = self.st.routes[ru as usize].len() == 3;
        for vt in 0..p.vtypes.len() {
            let Some(target) = self.st.empty_route(vt) else {
                continue;
            };
            if p.act_mask[u as usize] & !p.vtypes[vt].mask != 0
                || (only && self.st.routes[ru as usize].vt as usize == vt)
            {
                continue;
            }
            let mv = Move::two(
                Plan::new(ru)
                    .with(Piece::Pre(i - 1))
                    .with(Piece::Suf(ru, i + 1)),
                Plan::new(target)
                    .with(Piece::Pre(0))
                    .with(Piece::Node(u))
                    .with(Piece::Suf(target, 1)),
            );
            if self.accept(&mv, 0.0) {
                self.touch(u);
                // Reload visits may have gone with the stop, so the
                // positions are not certain to exist.
                let nodes = &self.st.routes[ru as usize].nodes;
                let around = [
                    nodes.get(i as usize - 1).copied(),
                    nodes.get(i as usize).copied(),
                ];
                for node in around.into_iter().flatten() {
                    self.mark_node(node);
                }
                return true;
            }
        }
        false
    }

    /// Drops an optional client when its detour costs more than its prize.
    pub(super) fn try_remove(&mut self, u: u32) -> bool {
        let p = self.st.p;
        let job = &p.jobs[p.act_job[u as usize] as usize];
        if let Some(group) = job.group
            && p.groups[group as usize].required
        {
            return false;
        }
        let r = self.st.route_of[u as usize];
        let i = self.st.pos_of[u as usize];
        let mv = Move::one(
            Plan::new(r)
                .with(Piece::Pre(i - 1))
                .with(Piece::Suf(r, i + 1)),
        );
        if !self.accept(&mv, job.prize) {
            return false;
        }
        let nodes = &self.st.routes[r as usize].nodes;
        let around = [
            nodes.get(i as usize - 1).copied(),
            nodes.get(i as usize).copied(),
        ];
        for node in around.into_iter().flatten() {
            self.mark_node(node);
        }
        true
    }

    /// Swaps a served group member for another member in place.
    pub(super) fn try_replace_group(&mut self, u: u32) -> bool {
        let p = self.st.p;
        let job = &p.jobs[p.act_job[u as usize] as usize];
        let Some(group) = job.group else {
            return false;
        };
        let r = self.st.route_of[u as usize];
        let i = self.st.pos_of[u as usize];
        let mask = self.st.vt(r).mask;
        for other in &p.groups[group as usize].jobs {
            let candidate = &p.jobs[*other as usize];
            if candidate.first == u || candidate.mask & !mask != 0 {
                continue;
            }
            let mv = Move::one(
                Plan::new(r)
                    .with(Piece::Pre(i - 1))
                    .with(Piece::Node(candidate.first))
                    .with(Piece::Suf(r, i + 1)),
            );
            if self.accept(&mv, job.prize - candidate.prize) {
                self.touch(candidate.first);
                return true;
            }
        }
        false
    }

    /// Inserts a job that is not in the solution when that pays off, or
    /// puts an optional client in the place of a served one.
    pub(super) fn improve_unassigned(&mut self, u: u32) {
        let p = self.st.p;
        if p.kind[u as usize] == Kind::Delivery {
            return;
        }
        let index = p.act_job[u as usize];
        let job = &p.jobs[index as usize];
        if !job.assignable || !self.st.group_free(index) {
            return;
        }
        let forced = match job.group {
            Some(group) => p.groups[group as usize].required,
            None => job.required,
        };
        let bound = if forced {
            f64::INFINITY
        } else {
            job.prize - EPS
        };
        if self.insert_job(index, 0.0, bound) {
            return;
        }
        if forced || job.acts != 1 {
            return;
        }
        for slot in 0..p.k {
            let v = p.neighbours_of(u)[slot];
            if v == u || !self.st.assigned(v) || p.kind[v as usize] != Kind::Client {
                continue;
            }
            let other = &p.jobs[p.act_job[v as usize] as usize];
            if other.required || other.group.is_some() {
                continue;
            }
            let r = self.st.route_of[v as usize];
            if job.mask & !self.st.vt(r).mask != 0 {
                continue;
            }
            let i = self.st.pos_of[v as usize];
            let mv = Move::one(
                Plan::new(r)
                    .with(Piece::Pre(i - 1))
                    .with(Piece::Node(u))
                    .with(Piece::Suf(r, i + 1)),
            );
            if self.accept(&mv, other.prize - job.prize) {
                self.touch(u);
                return;
            }
        }
    }
}
