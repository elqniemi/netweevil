//! Reference evaluation of one route by simulating it stop by stop.
//!
//! This is the definition of a route's schedule and cost. It handles what
//! the O(1) segments cannot: several time windows per stop, soft
//! deadlines, breaks, time-dependent travel and reloads. The search uses
//! it to verify moves on instances with such features, and every reported
//! route is built from it.

use crate::problem::{Kind, MAX_DIMS, Problem, UNREACHABLE, VType};
use crate::search::state::{FEAS_EPS, Penalties, RouteEval, VIOL_DIST, VIOL_LOAD, VIOL_TIME};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum StopKind {
    Start,
    Visit,
    Reload,
    Break(usize),
    End,
}

/// One entry of a route's timetable.
#[derive(Debug, Clone)]
pub(crate) struct WalkStop {
    pub kind: StopKind,
    pub node: u32,
    pub arrival: f64,
    pub start: f64,
    pub departure: f64,
    pub distance: f64,
    /// Load on board when leaving, per dimension.
    pub load: [f64; MAX_DIMS],
}

#[derive(Debug, Clone, Default)]
pub(crate) struct WalkOut {
    pub dist: f64,
    pub dur: f64,
    pub start_time: f64,
    pub end_time: f64,
    pub warp: f64,
    pub wait: f64,
    /// Overtime within the allowance.
    pub overtime: f64,
    pub lateness_cost: f64,
    pub load_excess: [f64; MAX_DIMS],
    pub dist_excess: f64,
    pub unreachable: bool,
    pub acts: usize,
}

impl WalkOut {
    /// Cost without penalties.
    pub(crate) fn cost(&self, vt: &VType) -> f64 {
        if self.acts == 0 {
            return 0.0;
        }
        vt.fixed
            + vt.unit_dist * self.dist
            + vt.unit_dur * self.dur
            + vt.unit_over * self.overtime
            + self.lateness_cost
    }

    pub(crate) fn flags(&self) -> u8 {
        let mut flags = 0;
        if self.load_excess.iter().any(|excess| *excess > FEAS_EPS) {
            flags |= VIOL_LOAD;
        }
        if self.warp > FEAS_EPS {
            flags |= VIOL_TIME;
        }
        if self.dist_excess > FEAS_EPS || self.unreachable {
            flags |= VIOL_DIST;
        }
        flags
    }
}

struct Sim {
    start: f64,
    end: f64,
    warp: f64,
    wait: f64,
    /// Largest delay of the start that moves no stop out of its window.
    slack: f64,
    lateness_cost: f64,
}

/// Service start at an activity arriving at `arrival`, and the end of the
/// window it falls in. A late arrival is warped back to the last window.
#[inline]
fn service_start(windows: &[(f64, f64)], arrival: f64) -> (f64, f64) {
    for window in windows {
        if arrival <= window.1 {
            return (arrival.max(window.0), window.1);
        }
    }
    let last = windows[windows.len() - 1].1;
    (last, last)
}

/// Latest release time of the trip that starts after position `from`.
fn trip_release(p: &Problem, nodes: &[u32], from: usize) -> f64 {
    let mut release = 0.0f64;
    for node in &nodes[from + 1..] {
        if !p.is_act(*node) {
            break;
        }
        release = release.max(p.release[*node as usize]);
    }
    release
}

fn simulate(
    p: &Problem,
    vt: &VType,
    nodes: &[u32],
    desired_start: f64,
    mut record: Option<&mut Vec<WalkStop>>,
) -> Sim {
    let last = nodes.len() - 1;
    let n = p.n_nodes;
    let data = &p.profiles[vt.profile];
    let timed = !data.slices.is_empty();
    let mut warp = (desired_start - vt.start_seg.late).max(0.0);
    let start = desired_start.min(vt.start_seg.late);
    let mut slack = vt.start_seg.late - start;
    let mut wait_total = 0.0;
    let mut lateness_cost = 0.0;
    let mut time = start + vt.start_seg.dur;
    let mut distance = 0.0;
    if let Some(stops) = record.as_deref_mut() {
        stops.push(WalkStop {
            kind: StopKind::Start,
            node: nodes[0],
            arrival: start,
            start,
            departure: time,
            distance: 0.0,
            load: [0.0; MAX_DIMS],
        });
    }
    // Breaks that close before the route starts do not apply to it.
    let mut pending = vt
        .breaks
        .iter()
        .take_while(|item| item.latest < start)
        .count();
    // Least time from leaving each position's predecessor to the route's
    // end, to tell early that a break cannot be avoided.
    let mut remaining = Vec::new();
    if !vt.breaks.is_empty() {
        remaining.resize(last + 2, 0.0);
        for pos in (1..=last).rev() {
            let leg = nodes[pos - 1] as usize * n + nodes[pos] as usize;
            let service = if pos == last {
                0.0
            } else {
                p.service[nodes[pos] as usize]
            };
            remaining[pos] = remaining[pos + 1] + data.dur[leg] + service;
        }
    }
    for pos in 1..=last {
        let node = nodes[pos];
        let previous = nodes[pos - 1];
        let leg = previous as usize * n + node as usize;
        loop {
            let travel = if timed {
                p.travel(vt.profile, previous, node, time)
            } else {
                data.dur[leg]
            };
            let arrival = time + travel;
            let (begin, close, service) = if pos == last {
                let begin = arrival.max(vt.end_seg.early);
                (begin.min(vt.end_seg.late), vt.end_seg.late, 0.0)
            } else if p.is_act(node) {
                let (begin, close) = service_start(&p.windows[node as usize], arrival);
                (begin, close, p.service[node as usize])
            } else {
                let terminal = &p.terminals[node as usize - p.n_act];
                let ready = arrival.max(terminal.early).max(trip_release(p, nodes, pos));
                (ready.min(terminal.late), terminal.late, terminal.service)
            };
            if let Some(item) = vt.breaks.get(pending) {
                let due = begin + service > item.latest;
                let certain = time >= item.earliest && time + remaining[pos] > item.latest;
                if certain || due {
                    let begin_break = time.max(item.earliest);
                    if begin_break > item.latest {
                        warp += begin_break - item.latest;
                    }
                    let begin_break = begin_break.min(item.latest).max(time);
                    wait_total += begin_break - time;
                    slack = slack.min(wait_total + (item.latest - begin_break).max(0.0));
                    if let Some(stops) = record.as_deref_mut() {
                        stops.push(WalkStop {
                            kind: StopKind::Break(pending),
                            node: previous,
                            arrival: time,
                            start: begin_break,
                            departure: begin_break + item.duration,
                            distance,
                            load: [0.0; MAX_DIMS],
                        });
                    }
                    time = begin_break + item.duration;
                    pending += 1;
                    continue;
                }
            }
            distance += data.dist[leg];
            // `begin` is already clamped to the window; what it lost is warp.
            let unclamped = if pos == last {
                arrival.max(vt.end_seg.early)
            } else if p.is_act(node) {
                arrival.max(begin)
            } else {
                let terminal = &p.terminals[node as usize - p.n_act];
                arrival.max(terminal.early).max(trip_release(p, nodes, pos))
            };
            if unclamped > close {
                warp += unclamped - close;
            }
            let waited = (begin - arrival).max(0.0);
            wait_total += waited;
            let mut limit = close;
            if pos < last && p.is_act(node) {
                let soft = p.soft_latest[node as usize];
                if begin > soft {
                    lateness_cost += p.lateness_cost[node as usize] * (begin - soft);
                }
                limit = limit.min(soft);
            }
            slack = slack.min(wait_total + (limit - begin).max(0.0));
            time = begin + service;
            if let Some(stops) = record.as_deref_mut() {
                stops.push(WalkStop {
                    kind: if pos == last {
                        StopKind::End
                    } else if p.is_act(node) {
                        StopKind::Visit
                    } else {
                        StopKind::Reload
                    },
                    node,
                    arrival: arrival.min(begin),
                    start: begin,
                    departure: time,
                    distance,
                    load: [0.0; MAX_DIMS],
                });
            }
            break;
        }
    }
    Sim {
        start,
        end: time,
        warp,
        wait: wait_total,
        slack,
        lateness_cost,
    }
}

/// Load excess per dimension, summed over trips. Optionally records the
/// load on board when leaving each position.
fn loads(
    p: &Problem,
    vt: &VType,
    nodes: &[u32],
    mut per_position: Option<&mut Vec<[f64; MAX_DIMS]>>,
) -> [f64; MAX_DIMS] {
    let mut excess = [0.0; MAX_DIMS];
    if !p.has_load {
        if let Some(rows) = per_position {
            rows.resize(nodes.len(), [0.0; MAX_DIMS]);
        }
        return excess;
    }
    let last = nodes.len() - 1;
    let dims = p.dims;
    let mut load = [0.0f64; MAX_DIMS];
    let mut peak = [0.0f64; MAX_DIMS];
    // Shipments on board: they stay on the vehicle through a reload.
    let mut transit = [0.0f64; MAX_DIMS];
    for pos in 0..=last {
        let node = nodes[pos];
        if p.is_act(node) {
            let single = p.load_single(node);
            let shipment = p.kind[node as usize] != Kind::Client;
            for dim in 0..dims {
                load[dim] += single[dim].s;
                peak[dim] = peak[dim].max(load[dim]);
                if shipment && Some(dim) != p.stops_dim {
                    transit[dim] += single[dim].s;
                }
            }
        } else {
            // Close the trip that ends here and open the next one.
            if pos > 0 {
                for dim in 0..dims {
                    if Some(dim) != p.stops_dim {
                        excess[dim] += (peak[dim] - vt.capacity[dim]).max(0.0);
                    }
                }
            }
            if pos < last {
                for dim in 0..dims {
                    load[dim] = if pos == 0 {
                        vt.initial[dim]
                    } else {
                        transit[dim]
                    };
                }
                for inner in &nodes[pos + 1..] {
                    if !p.is_act(*inner) {
                        break;
                    }
                    let single = p.load_single(*inner);
                    for dim in 0..dims {
                        load[dim] += single[dim].d;
                    }
                }
                peak = load;
            }
        }
        if let Some(rows) = per_position.as_deref_mut() {
            rows.push(load);
        }
    }
    if let Some(dim) = p.stops_dim {
        let acts = nodes.iter().filter(|node| p.is_act(**node)).count();
        excess[dim] = (acts as f64 - vt.capacity[dim]).max(0.0);
    }
    excess
}

/// Simulates a route. `nodes` starts and ends with terminals.
pub(crate) fn walk(
    p: &Problem,
    vt: &VType,
    nodes: &[u32],
    mut record: Option<&mut Vec<WalkStop>>,
) -> WalkOut {
    let mut out = WalkOut {
        acts: nodes.iter().filter(|node| p.is_act(**node)).count(),
        ..WalkOut::default()
    };
    if out.acts == 0 {
        return out;
    }
    let n = p.n_nodes;
    let data = &p.profiles[vt.profile];
    for pair in nodes.windows(2) {
        let leg = pair[0] as usize * n + pair[1] as usize;
        out.dist += data.dist[leg];
        if data.dist[leg] >= UNREACHABLE * 0.5 || data.dur[leg] >= UNREACHABLE * 0.5 {
            out.unreachable = true;
        }
    }
    out.dist_excess = (out.dist - vt.max_dist).max(0.0);

    let earliest = vt.start_seg.early.max(trip_release(p, nodes, 0));
    let first = simulate(p, vt, nodes, earliest, None);
    let start_warp = (earliest - vt.start_seg.late).max(0.0);
    let price = |sim: &Sim| -> (f64, f64, f64) {
        let dur = sim.end - sim.start + (sim.warp - start_warp);
        let over = (dur - vt.shift_dur).max(0.0);
        let paid = over.min(vt.max_over);
        let warp = sim.warp + over - paid;
        let cost = vt.unit_dur * dur + vt.unit_over * paid + sim.lateness_cost;
        (warp, cost, dur)
    };
    let mut chosen_start = earliest;
    let mut best = first;
    // Starting later trades waiting for a shorter route.
    let delay = best.slack.min(best.wait);
    if delay > FEAS_EPS && delay.is_finite() {
        let second = simulate(p, vt, nodes, earliest + delay, None);
        let (warp_a, cost_a, _) = price(&best);
        let (warp_b, cost_b, dur_b) = price(&second);
        let (_, _, dur_a) = price(&best);
        if warp_b <= warp_a + FEAS_EPS && (cost_b < cost_a || (cost_b <= cost_a && dur_b < dur_a)) {
            best = second;
            chosen_start = earliest + delay;
        }
    }
    if let Some(stops) = record.as_deref_mut() {
        stops.clear();
        best = simulate(p, vt, nodes, chosen_start, Some(stops));
    }
    let (warp, _, dur) = price(&best);
    out.start_time = best.start;
    out.end_time = best.end;
    out.wait = best.wait;
    out.lateness_cost = best.lateness_cost;
    out.dur = dur;
    out.warp = warp;
    out.overtime = (dur - vt.shift_dur).max(0.0).min(vt.max_over);
    match record {
        Some(stops) => {
            let mut rows = Vec::with_capacity(nodes.len());
            out.load_excess = loads(p, vt, nodes, Some(&mut rows));
            let mut pos = 0;
            for stop in stops.iter_mut() {
                if matches!(stop.kind, StopKind::Break(_)) {
                    stop.load = rows[pos - 1];
                } else {
                    stop.load = rows[pos];
                    pos += 1;
                }
            }
        }
        None => out.load_excess = loads(p, vt, nodes, None),
    }
    out
}

/// Penalised cost of a route for the search.
pub(crate) fn evaluate(p: &Problem, pen: &Penalties, vt: &VType, nodes: &[u32]) -> RouteEval {
    let out = walk(p, vt, nodes, None);
    if out.acts == 0 {
        return RouteEval::default();
    }
    let mut cost = out.cost(vt);
    let mut load_pen = 0.0;
    for dim in 0..p.dims {
        load_pen += pen.load[dim] * out.load_excess[dim];
    }
    cost += load_pen;
    cost += pen.time * out.warp + pen.dist * out.dist_excess;
    if out.unreachable {
        cost += pen.dist * out.dist;
    }
    RouteEval {
        cost,
        dur: out.dur,
        load_pen,
        flags: out.flags(),
    }
}
