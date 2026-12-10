//! Cached route data: prefix and suffix segments, route cost and the
//! running totals of the solution.

use super::*;

impl State<'_> {
    /// Rebuilds the cached segments and cost of a route.
    pub(super) fn refresh(&mut self, index: usize) {
        let p = self.p;
        let old = self.routes[index].eval;
        let route = &mut self.routes[index];
        let vt = &p.vtypes[route.vt as usize];
        let data = &p.profiles[vt.profile];
        let n = p.n_nodes;
        let len = route.nodes.len();
        let dims = p.dims;
        route.cum_dist.clear();
        route.cum_dist.push(0.0);
        for pos in 1..len {
            let leg = route.nodes[pos - 1] as usize * n + route.nodes[pos] as usize;
            route
                .cum_dist
                .push(route.cum_dist[pos - 1] + data.dist[leg]);
        }
        if p.has_time {
            route.pre_t.clear();
            route.pre_t.push(vt.start_seg);
            for pos in 1..len {
                let leg = route.nodes[pos - 1] as usize * n + route.nodes[pos] as usize;
                let single = if pos == len - 1 {
                    &vt.end_seg
                } else {
                    &p.single_t[route.nodes[pos] as usize]
                };
                let merged = route.pre_t[pos - 1].merge(single, data.dur[leg]);
                route.pre_t.push(merged);
            }
            route.suf_t.clear();
            route.suf_t.resize(len, vt.end_seg);
            for pos in (0..len - 1).rev() {
                let leg = route.nodes[pos] as usize * n + route.nodes[pos + 1] as usize;
                let single = if pos == 0 {
                    &vt.start_seg
                } else {
                    &p.single_t[route.nodes[pos] as usize]
                };
                route.suf_t[pos] = single.merge(&route.suf_t[pos + 1], data.dur[leg]);
            }
        }
        if p.has_load {
            route.pre_l.clear();
            route.pre_l.resize(len * dims, LoadSeg::default());
            route.suf_l.clear();
            route.suf_l.resize(len * dims, LoadSeg::default());
            for pos in 1..len - 1 {
                let single = p.load_single(route.nodes[pos]);
                for dim in 0..dims {
                    route.pre_l[pos * dims + dim] =
                        route.pre_l[(pos - 1) * dims + dim].merge(&single[dim]);
                }
            }
            for dim in 0..dims {
                route.pre_l[(len - 1) * dims + dim] = route.pre_l[(len - 2) * dims + dim];
            }
            for pos in (1..len - 1).rev() {
                let single = p.load_single(route.nodes[pos]);
                for dim in 0..dims {
                    route.suf_l[pos * dims + dim] =
                        single[dim].merge(&route.suf_l[(pos + 1) * dims + dim]);
                }
            }
            for dim in 0..dims {
                route.suf_l[dim] = route.suf_l[dims + dim];
            }
        }
        if p.has_skills {
            route.suf_mask.clear();
            route.suf_mask.resize(len, 0);
            for pos in (1..len - 1).rev() {
                let node = route.nodes[pos];
                let own = if p.is_act(node) {
                    p.act_mask[node as usize]
                } else {
                    0
                };
                route.suf_mask[pos] = route.suf_mask[pos + 1] | own;
            }
        }
        if p.has_shipments {
            route.open.clear();
            route.open.push(0);
            for pos in 1..len {
                let node = route.nodes[pos];
                let mut open = route.open[pos - 1];
                if p.is_act(node) {
                    match p.kind[node as usize] {
                        Kind::Pickup => open += 1,
                        Kind::Delivery => open = open.saturating_sub(1),
                        Kind::Client => {}
                    }
                }
                route.open.push(open);
            }
        }
        let eval = if len <= 2 {
            RouteEval::default()
        } else if p.exact {
            walk::evaluate(p, &self.pen, vt, &route.nodes)
        } else {
            let last = len - 1;
            let time = if p.has_time {
                route.pre_t[last]
            } else {
                TimeSeg::EMPTY
            };
            let load: &[LoadSeg] = if p.has_load {
                &route.pre_l[last * dims..(last + 1) * dims]
            } else {
                &[]
            };
            finish(
                p,
                &self.pen,
                vt,
                route.cum_dist[last],
                &time,
                load,
                (len - 2) as u32,
            )
        };
        route.eval = eval;
        route.slack = if len <= 2 {
            0.0
        } else {
            (eval.cost - vt.fixed - vt.unit_dist * route.cum_dist[len - 1]).max(0.0)
        };
        self.cost_routes += eval.cost - old.cost;
        for (bit, slot) in self.viol.iter_mut().enumerate() {
            *slot += i64::from(eval.flags >> bit & 1) - i64::from(old.flags >> bit & 1);
        }
        if p.makespan_cost > 0.0 {
            self.refresh_top();
        }
    }

    fn refresh_top(&mut self) {
        let mut top = [(0.0, NONE); 3];
        for (index, route) in self.routes.iter().enumerate() {
            if route.is_empty() {
                continue;
            }
            let mut entry = (route.eval.dur, index as u32);
            for slot in &mut top {
                if slot.1 == NONE || entry.0 > slot.0 {
                    std::mem::swap(slot, &mut entry);
                    if entry.1 == NONE {
                        break;
                    }
                }
            }
        }
        self.top = top;
    }

    /// Reprices every route, after a penalty change or to shed rounding
    /// drift of the running totals.
    pub(crate) fn reprice(&mut self) {
        self.cost_routes = 0.0;
        self.viol = [0; 3];
        for route in &mut self.routes {
            route.eval = RouteEval::default();
        }
        for index in 0..self.routes.len() {
            if !self.routes[index].is_empty() {
                self.refresh(index);
            }
        }
        let mut prize = 0.0;
        for (index, job) in self.p.jobs.iter().enumerate() {
            if !self.assigned(job.first) {
                prize += job_prize(self.p, index);
            }
        }
        self.unassigned_prize = prize;
    }
}
