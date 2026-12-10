//! Distance bounds on the moves between two stops, read straight from
//! the matrix, that rule most candidates out before they are priced.

use super::*;

impl Search<'_> {
    /// Lower bounds on the cost change of each move between the stop at
    /// `(ru, i)` and the stop at `(rv, j)`, from distances alone: the
    /// travelled distance changes by a closed form and penalties can at
    /// best vanish. Entries: relocations of one and two stops after and
    /// before `v` (0..4), exchanges 1-1, 2-1, 1-2, 2-2 (4..8), the two
    /// tail swaps (8, 9) and the reversal (10). An entry is negative
    /// infinity where no bound is known.
    #[inline]
    pub(super) fn pair_bounds(
        &self,
        ru: u32,
        i: u32,
        rv: u32,
        j: u32,
        a_max: u32,
        b_max: u32,
    ) -> [f64; 11] {
        let p = self.st.p;
        let mut lower = [f64::NEG_INFINITY; 11];
        let (vt_u, vt_v) = (self.st.vt(ru), self.st.vt(rv));
        if vt_u.profile != vt_v.profile || p.makespan_cost > 0.0 {
            return lower;
        }
        let (route_u, route_v) = (&self.st.routes[ru as usize], &self.st.routes[rv as usize]);
        let (nu, nv) = (&route_u.nodes, &route_v.nodes);
        let (i, j) = (i as usize, j as usize);
        let data = &p.profiles[vt_u.profile];
        let n = p.n_nodes;
        let d = |a: u32, b: u32| data.dist[a as usize * n + b as usize];
        let (pu, u, x) = (nu[i - 1], nu[i], nu[i + 1]);
        let (pv, v, y) = (nv[j - 1], nv[j], nv[j + 1]);
        let (wu, wv) = (vt_u.unit_dist, vt_v.unit_dist);
        let same = ru == rv;
        // What the current costs hold beyond distance, which a move can
        // shed at best; a route that empties also sheds its fixed cost.
        // With depot deliveries only, the load penalty after each move is
        // known exactly instead.
        let exact_load = p.simple_loads && p.has_load && !p.has_reloads;
        let mut base = -route_u.slack;
        if exact_load {
            base += route_u.eval.load_pen;
        }
        if !same {
            base -= route_v.slack;
            if exact_load {
                base += route_v.eval.load_pen;
            }
            if nu.len() <= 4 {
                base -= vt_u.fixed.max(0.0);
            }
            if nv.len() <= 4 {
                base -= vt_v.fixed.max(0.0);
            }
        }
        let dims = p.dims;
        let transfer = exact_load && !same;
        let old_pen = route_u.eval.load_pen + route_v.eval.load_pen;
        let (last_u, last_v) = (nu.len() - 1, nv.len() - 1);
        // Load penalty change when route u ends up with `load_u` and
        // route v with `load_v`.
        let pen = &self.st.pen;
        let priced = |load_u: &[f64; MAX_DIMS], load_v: &[f64; MAX_DIMS]| -> f64 {
            let mut total = -old_pen;
            for dim in 0..dims {
                total += pen.load[dim]
                    * ((vt_u.initial[dim] + load_u[dim] - vt_u.capacity[dim]).max(0.0)
                        + (vt_v.initial[dim] + load_v[dim] - vt_v.capacity[dim]).max(0.0));
            }
            total
        };
        let mut total_u = [0.0; MAX_DIMS];
        let mut total_v = [0.0; MAX_DIMS];
        let mut demand = [[0.0; MAX_DIMS]; 4];
        if transfer {
            for dim in 0..dims {
                total_u[dim] = route_u.pre_l[last_u * dims + dim].d;
                total_v[dim] = route_v.pre_l[last_v * dims + dim].d;
                demand[0][dim] = p.load_single(u)[dim].d;
                demand[2][dim] = p.load_single(v)[dim].d;
                demand[1][dim] = demand[0][dim];
                demand[3][dim] = demand[2][dim];
                if a_max >= 2 {
                    demand[1][dim] += p.load_single(x)[dim].d;
                }
                if b_max >= 2 {
                    demand[3][dim] += p.load_single(y)[dim].d;
                }
            }
        }
        // Penalty change when `out` leaves route u for v and `back`
        // returns; indices into `demand`, 4 for nothing.
        let exchange = |out: usize, back: usize| -> f64 {
            if !transfer {
                return 0.0;
            }
            let mut load_u = total_u;
            let mut load_v = total_v;
            for dim in 0..dims {
                let moved = demand[out][dim] - if back < 4 { demand[back][dim] } else { 0.0 };
                load_u[dim] -= moved;
                load_v[dim] += moved;
            }
            priced(&load_u, &load_v)
        };
        let (d_pu_u, d_u_x, d_pv_v, d_v_y) = (d(pu, u), d(u, x), d(pv, v), d(v, y));
        let (d_v_u, d_u_v) = (d(v, u), d(u, v));
        let (d_pv_u, d_u_y) = (d(pv, u), d(u, y));
        let out_1 = d(pu, x) - d_pu_u - d_u_x;
        let move_1 = base + exchange(0, 4);
        lower[0] = move_1 + wu * out_1 + wv * (d_v_u + d_u_y - d_v_y);
        lower[1] = move_1 + wu * out_1 + wv * (d_pv_u + d_u_v - d_pv_v);
        let in_v_1 = d(pu, v) + d(v, x) - d_pu_u - d_u_x;
        lower[4] = base + exchange(0, 2) + wu * in_v_1 + wv * (d_pv_u + d_u_y - d_pv_v - d_v_y);
        let mut x2 = 0;
        let mut d_x_x2 = 0.0;
        if a_max >= 2 {
            x2 = nu[i + 2];
            d_x_x2 = d(x, x2);
            let out_2 = d(pu, x2) - d_pu_u - d_u_x - d_x_x2;
            let move_2 = base + exchange(1, 4);
            lower[2] = move_2 + wu * out_2 + wv * (d_v_u + d_u_x + d(x, y) - d_v_y);
            lower[3] = move_2 + wu * out_2 + wv * (d_pv_u + d_u_x + d(x, v) - d_pv_v);
            lower[5] = base
                + exchange(1, 2)
                + wu * (d(pu, v) + d(v, x2) - d_pu_u - d_u_x - d_x_x2)
                + wv * (d_pv_u + d_u_x + d(x, y) - d_pv_v - d_v_y);
        }
        if b_max >= 2 {
            let y2 = nv[j + 2];
            let d_y_y2 = d(y, y2);
            lower[6] = base
                + exchange(0, 3)
                + wu * (d(pu, v) + d_v_y + d(y, x) - d_pu_u - d_u_x)
                + wv * (d_pv_u + d(u, y2) - d_pv_v - d_v_y - d_y_y2);
            if a_max >= 2 {
                lower[7] = base
                    + exchange(1, 3)
                    + wu * (d(pu, v) + d_v_y + d(y, x2) - d_pu_u - d_u_x - d_x_x2)
                    + wv * (d_pv_u + d_u_x + d(x, y2) - d_pv_v - d_v_y - d_y_y2);
            }
        }
        if same {
            if p.symmetric {
                let (low, high) = (i.min(j), i.max(j));
                let (a, b, c, e) = (nu[low], nu[low + 1], nu[high], nu[high + 1]);
                lower[10] = base + wu * (d(a, c) + d(b, e) - d(a, b) - d(c, e));
            }
        } else if vt_u.tail_class == vt_v.tail_class && wu == wv {
            let mut tails = base - vt_u.fixed.max(0.0) - vt_v.fixed.max(0.0);
            let mut first = 0.0;
            let mut second = 0.0;
            if transfer {
                // u keeps its head up to i and takes v's tail from j.
                let mut load_u = [0.0; MAX_DIMS];
                let mut load_v = [0.0; MAX_DIMS];
                for dim in 0..dims {
                    let head_u = route_u.pre_l[i * dims + dim].d;
                    let head_v = route_v.pre_l[(j - 1) * dims + dim].d;
                    load_u[dim] = head_u + total_v[dim] - head_v;
                    load_v[dim] = head_v + total_u[dim] - head_u;
                }
                first = priced(&load_u, &load_v);
                for dim in 0..dims {
                    let head_u = route_u.pre_l[(i - 1) * dims + dim].d;
                    let head_v = route_v.pre_l[j * dims + dim].d;
                    load_u[dim] = head_u + total_v[dim] - head_v;
                    load_v[dim] = head_v + total_u[dim] - head_u;
                }
                second = priced(&load_u, &load_v);
            } else if exact_load {
                // Different load models per route: fall back to shedding all.
                tails -= old_pen;
            }
            lower[8] = tails + first + wu * (d_u_v + d(pv, x) - d_u_x - d_pv_v);
            lower[9] = tails + second + wu * (d_v_u + d(pu, y) - d_pu_u - d_v_y);
        }
        lower
    }
}
