//! Move pricing: the cost of a plan from the cached segments of the
//! routes it draws on, and from the reference walk when the instance
//! needs it.

use super::*;

/// Relative rounding error allowed for in a cost difference.
const ROUNDING: f64 = 1e-10;

impl State<'_> {
    #[inline]
    fn start_fold(&self, plan: &Plan, pos: u32) -> Fold {
        let p = self.p;
        let route = &self.routes[plan.route as usize];
        let pos = pos as usize;
        let mut fold = Fold {
            last: route.nodes[pos],
            acts: pos as u32,
            dist: route.cum_dist[pos],
            time: TimeSeg::EMPTY,
            load: [LoadSeg::default(); MAX_DIMS],
        };
        if p.has_time {
            fold.time = route.pre_t[pos];
        }
        if p.has_load {
            let dims = p.dims;
            fold.load[..dims].copy_from_slice(&route.pre_l[pos * dims..(pos + 1) * dims]);
        }
        fold
    }

    #[inline]
    fn push(&self, fold: &mut Fold, vt: &VType, node: u32) {
        let p = self.p;
        let data = &p.profiles[vt.profile];
        let index = fold.last as usize * p.n_nodes + node as usize;
        fold.dist += data.dist[index];
        if p.has_time {
            fold.time = fold.time.merge(&p.single_t[node as usize], data.dur[index]);
        }
        if p.has_load {
            let single = p.load_single(node);
            for dim in 0..p.dims {
                fold.load[dim] = fold.load[dim].merge(&single[dim]);
            }
        }
        fold.acts += u32::from(p.is_act(node));
        fold.last = node;
    }

    #[inline]
    fn push_end(&self, fold: &mut Fold, vt: &VType) {
        let p = self.p;
        let data = &p.profiles[vt.profile];
        let index = fold.last as usize * p.n_nodes + vt.end as usize;
        fold.dist += data.dist[index];
        if p.has_time {
            fold.time = fold.time.merge(&vt.end_seg, data.dur[index]);
        }
        fold.last = vt.end;
    }

    /// Whether a stretch of `route` can be priced from its cumulative
    /// arrays under vehicle type `vt`.
    #[inline]
    fn range_is_flat(&self, route: &Route, vt: &VType) -> bool {
        let p = self.p;
        !p.has_time
            && (p.simple_loads || !p.has_load)
            && p.vtypes[route.vt as usize].profile == vt.profile
    }

    fn plan_eval(&self, plan: &Plan) -> RouteEval {
        let p = self.p;
        let vt = self.vt(plan.route);
        let data = &p.profiles[vt.profile];
        let n = p.n_nodes;
        let dims = p.dims;
        let pieces = plan.pieces();
        let Piece::Pre(first) = pieces[0] else {
            unreachable!("a plan starts with a prefix of its own route");
        };
        let mut fold = self.start_fold(plan, first);
        for piece in &pieces[1..] {
            match *piece {
                Piece::Pre(_) => unreachable!("prefix in the middle of a plan"),
                Piece::Node(node) => self.push(&mut fold, vt, node),
                Piece::Range(r, a, b) => {
                    let route = &self.routes[r as usize];
                    let (a, b) = (a as usize, b as usize);
                    if self.range_is_flat(route, vt) {
                        let index = fold.last as usize * n + route.nodes[a] as usize;
                        fold.dist += data.dist[index] + route.cum_dist[b] - route.cum_dist[a];
                        if p.has_load {
                            for dim in 0..dims {
                                let amount = route.pre_l[b * dims + dim].d
                                    - route.pre_l[(a - 1) * dims + dim].d;
                                fold.load[dim].d += amount;
                                fold.load[dim].s -= amount;
                            }
                        }
                        fold.acts += (b - a + 1) as u32;
                        fold.last = route.nodes[b];
                    } else {
                        for node in &route.nodes[a..=b] {
                            self.push(&mut fold, vt, *node);
                        }
                    }
                }
                Piece::Rev(r, a, b) => {
                    let route = &self.routes[r as usize];
                    let (a, b) = (a as usize, b as usize);
                    if p.symmetric && self.range_is_flat(route, vt) {
                        let index = fold.last as usize * n + route.nodes[b] as usize;
                        fold.dist += data.dist[index] + route.cum_dist[b] - route.cum_dist[a];
                        if p.has_load {
                            for dim in 0..dims {
                                let amount = route.pre_l[b * dims + dim].d
                                    - route.pre_l[(a - 1) * dims + dim].d;
                                fold.load[dim].d += amount;
                                fold.load[dim].s -= amount;
                            }
                        }
                        fold.acts += (b - a + 1) as u32;
                        fold.last = route.nodes[a];
                    } else {
                        for node in route.nodes[a..=b].iter().rev() {
                            self.push(&mut fold, vt, *node);
                        }
                    }
                }
                Piece::Suf(r, pos) => {
                    let route = &self.routes[r as usize];
                    let pos = pos as usize;
                    let last = route.nodes.len() - 1;
                    if p.vtypes[route.vt as usize].tail_class == vt.tail_class {
                        let index = fold.last as usize * n + route.nodes[pos] as usize;
                        fold.dist += data.dist[index] + route.cum_dist[last] - route.cum_dist[pos];
                        if p.has_time {
                            fold.time = fold.time.merge(&route.suf_t[pos], data.dur[index]);
                        }
                        if p.has_load {
                            for dim in 0..dims {
                                fold.load[dim] =
                                    fold.load[dim].merge(&route.suf_l[pos * dims + dim]);
                            }
                        }
                        fold.acts += (last - pos) as u32;
                    } else {
                        for node in &route.nodes[pos..last] {
                            self.push(&mut fold, vt, *node);
                        }
                        self.push_end(&mut fold, vt);
                    }
                }
            }
        }
        finish(
            p, &self.pen, vt, fold.dist, &fold.time, &fold.load, fold.acts,
        )
    }

    /// Distance and stop count of a plan, without schedule or load.
    fn plan_dist(&self, plan: &Plan) -> (f64, u32) {
        let p = self.p;
        let vt = self.vt(plan.route);
        let data = &p.profiles[vt.profile];
        let n = p.n_nodes;
        let own = &self.routes[plan.route as usize];
        let mut last = 0u32;
        let mut dist = 0.0;
        let mut acts = 0u32;
        let walk = |last: &mut u32, dist: &mut f64, nodes: &mut dyn Iterator<Item = u32>| {
            for node in nodes {
                *dist += data.dist[*last as usize * n + node as usize];
                *last = node;
            }
        };
        for piece in plan.pieces() {
            match *piece {
                Piece::Pre(pos) => {
                    last = own.nodes[pos as usize];
                    dist = own.cum_dist[pos as usize];
                    acts = pos;
                }
                Piece::Node(node) => {
                    dist += data.dist[last as usize * n + node as usize];
                    last = node;
                    acts += u32::from(p.is_act(node));
                }
                Piece::Range(r, a, b) => {
                    let route = &self.routes[r as usize];
                    let (a, b) = (a as usize, b as usize);
                    if p.vtypes[route.vt as usize].profile == vt.profile {
                        dist += data.dist[last as usize * n + route.nodes[a] as usize]
                            + route.cum_dist[b]
                            - route.cum_dist[a];
                        last = route.nodes[b];
                    } else {
                        walk(
                            &mut last,
                            &mut dist,
                            &mut route.nodes[a..=b].iter().copied(),
                        );
                    }
                    acts += (b - a + 1) as u32;
                }
                Piece::Rev(r, a, b) => {
                    let route = &self.routes[r as usize];
                    let (a, b) = (a as usize, b as usize);
                    if p.symmetric && p.vtypes[route.vt as usize].profile == vt.profile {
                        dist += data.dist[last as usize * n + route.nodes[b] as usize]
                            + route.cum_dist[b]
                            - route.cum_dist[a];
                        last = route.nodes[a];
                    } else {
                        walk(
                            &mut last,
                            &mut dist,
                            &mut route.nodes[a..=b].iter().rev().copied(),
                        );
                    }
                    acts += (b - a + 1) as u32;
                }
                Piece::Suf(r, pos) => {
                    let route = &self.routes[r as usize];
                    let pos = pos as usize;
                    let end = route.nodes.len() - 1;
                    if p.vtypes[route.vt as usize].tail_class == vt.tail_class {
                        dist += data.dist[last as usize * n + route.nodes[pos] as usize]
                            + route.cum_dist[end]
                            - route.cum_dist[pos];
                    } else {
                        walk(
                            &mut last,
                            &mut dist,
                            &mut route.nodes[pos..end].iter().copied(),
                        );
                        dist += data.dist[last as usize * n + vt.end as usize];
                    }
                    acts += (end - pos) as u32;
                }
            }
        }
        (dist, acts)
    }

    /// Writes the stop order a plan describes.
    pub(super) fn materialise(&self, plan: &Plan, out: &mut Vec<u32>) {
        out.clear();
        let own = &self.routes[plan.route as usize];
        for piece in plan.pieces() {
            match *piece {
                Piece::Pre(pos) => out.extend_from_slice(&own.nodes[..=pos as usize]),
                Piece::Node(node) => out.push(node),
                Piece::Range(r, a, b) => {
                    out.extend_from_slice(&self.routes[r as usize].nodes[a as usize..=b as usize]);
                }
                Piece::Rev(r, a, b) => out.extend(
                    self.routes[r as usize].nodes[a as usize..=b as usize]
                        .iter()
                        .rev(),
                ),
                Piece::Suf(r, pos) => {
                    let nodes = &self.routes[r as usize].nodes;
                    out.extend_from_slice(&nodes[pos as usize..nodes.len() - 1]);
                    out.push(own.nodes[own.nodes.len() - 1]);
                }
            }
        }
    }

    fn makespan_delta(&self, mv: &Move, durs: &[f64; 2]) -> f64 {
        let plans = mv.plans();
        let mut longest = 0.0f64;
        for (plan, dur) in plans.iter().zip(durs) {
            let _ = plan;
            longest = longest.max(*dur);
        }
        for (dur, route) in &self.top {
            if *route == NONE {
                break;
            }
            if plans.iter().all(|plan| plan.route != *route) {
                longest = longest.max(*dur);
                break;
            }
        }
        self.p.makespan_cost * (longest - self.top[0].0)
    }

    /// Cost change of a move, or `None` when it is not below `bound`.
    pub(crate) fn eval(&mut self, mv: &Move, bound: f64) -> Option<f64> {
        let p = self.p;
        let plans = mv.plans();
        let mut old = 0.0;
        for plan in plans {
            old += self.routes[plan.route as usize].eval.cost;
        }
        let balanced = p.makespan_cost > 0.0;
        if !balanced {
            let mut lower = -old;
            for plan in plans {
                let (dist, acts) = self.plan_dist(plan);
                if acts > 0 {
                    let vt = self.vt(plan.route);
                    lower += vt.fixed + vt.unit_dist * dist;
                }
            }
            if lower >= bound {
                return None;
            }
        }
        let mut delta = -old;
        let mut durs = [0.0; 2];
        for (index, plan) in plans.iter().enumerate() {
            let eval = self.plan_eval(plan);
            delta += eval.cost;
            durs[index] = eval.dur;
        }
        if p.exact {
            if !balanced && delta >= bound {
                return None;
            }
            delta = -old;
            let mut scratch = std::mem::take(&mut self.scratch[0]);
            for (index, plan) in plans.iter().enumerate() {
                self.materialise(plan, &mut scratch);
                if p.has_reloads {
                    strip_reloads(p, &mut scratch);
                }
                let eval = walk::evaluate(p, &self.pen, self.vt(plan.route), &scratch);
                delta += eval.cost;
                durs[index] = eval.dur;
            }
            self.scratch[0] = scratch;
        }
        if balanced {
            delta += self.makespan_delta(mv, &durs);
        }
        // A gain within the rounding error of the route costs is none:
        // with large penalties such phantom gains would never end.
        (delta < bound - ROUNDING * old.abs()).then_some(delta)
    }
}
