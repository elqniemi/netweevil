//! Capacitated allocation of demand to a fixed set of open facilities.
//!
//! A transport problem with splittable demand and an uncapacitated
//! "unserved" sink at each row's default cost. It starts from the
//! unconstrained optimum (every row at its cheapest open facility) and
//! pushes the excess of overloaded facilities along cheapest augmenting
//! paths. Paths run on a graph of facilities only: an arc `a → b` is the
//! cheapest row at `a` to move to `b`, kept in lazy heaps, so the work
//! grows with the displaced demand rather than with all rows.

use std::cmp::Reverse;
use std::collections::BinaryHeap;

use rustc_hash::FxHashMap;

use crate::minsum::MinSum;
use crate::sparse::{NONE, Total};

#[derive(Debug, Clone)]
pub(crate) struct Transport {
    /// Assignment cost (no fixed charges).
    pub cost: f64,
    /// `(row, facility or NONE, amount)`, when requested.
    pub flows: Vec<(u32, u32, f64)>,
    /// Mean cost per weight of every row, defaults for unserved parts.
    pub unit_cost: Vec<f32>,
    /// False when the augmentation cap was hit; the allocation is then
    /// feasible but possibly not cheapest.
    pub exact: bool,
}

type ArcHeap = BinaryHeap<Reverse<(Total, u32)>>;

struct Network<'a> {
    inst: &'a MinSum,
    /// Open facilities; node `set.len()` is the unserved sink.
    set: &'a [u32],
    slot: Vec<u32>,
    /// Per row: `(node, amount)`.
    at: Vec<Vec<(u32, f64)>>,
    arcs: FxHashMap<(u32, u32), ArcHeap>,
    out: Vec<Vec<u32>>,
    load: Vec<f64>,
    room: Vec<f64>,
}

impl Network<'_> {
    fn sink(&self) -> u32 {
        self.set.len() as u32
    }

    fn cost_at(&self, row: usize, node: u32) -> f32 {
        if node == self.sink() {
            return self.inst.default[row];
        }
        self.inst
            .rows
            .get(row, self.set[node as usize])
            .unwrap_or(self.inst.default[row])
    }

    fn amount(&self, row: u32, node: u32) -> f64 {
        self.at[row as usize]
            .iter()
            .find(|entry| entry.0 == node)
            .map_or(0.0, |entry| entry.1)
    }

    /// Registers the moves of `row` out of `node`, where it just arrived.
    fn offer(&mut self, row: u32, node: u32) {
        let here = self.cost_at(row as usize, node);
        let sink = self.sink();
        let push = |this: &mut Self, to: u32, there: f32| {
            if !this.arcs.contains_key(&(node, to)) {
                this.out[node as usize].push(to);
            }
            this.arcs
                .entry((node, to))
                .or_default()
                .push(Reverse((Total((there - here) as f64), row)));
        };
        for at in self.inst.rows.off[row as usize]..self.inst.rows.off[row as usize + 1] {
            let to = self.slot[self.inst.rows.idx[at] as usize];
            if to != NONE && to != node {
                let there = self.inst.rows.val[at];
                push(self, to, there);
            }
        }
        if node != sink {
            let there = self.inst.default[row as usize];
            push(self, sink, there);
        }
    }

    /// Cheapest live move `from → to`.
    fn arc(&mut self, from: u32, to: u32) -> Option<(f64, u32)> {
        loop {
            let &Reverse((cost, row)) = self.arcs.get(&(from, to))?.peek()?;
            if self.amount(row, from) > 0.0 {
                return Some((cost.0, row));
            }
            self.arcs.get_mut(&(from, to))?.pop();
        }
    }

    fn shift(&mut self, row: u32, from: u32, to: u32, amount: f64) {
        let entries = &mut self.at[row as usize];
        let source = entries.iter().position(|entry| entry.0 == from).unwrap();
        entries[source].1 -= amount;
        if entries[source].1 <= 1e-12 * self.inst.weight[row as usize] {
            entries.swap_remove(source);
        }
        let arrived = match self.at[row as usize].iter_mut().find(|entry| entry.0 == to) {
            Some(entry) => {
                entry.1 += amount;
                false
            }
            None => {
                self.at[row as usize].push((to, amount));
                true
            }
        };
        self.load[from as usize] -= amount;
        self.load[to as usize] += amount;
        if arrived {
            self.offer(row, to);
        }
    }
}

/// Cheapest allocation of every row's weight to the open `set` under
/// `capacity`, or to the unserved sink.
pub(crate) fn transport(
    inst: &MinSum,
    capacity: &[f64],
    set: &[u32],
    want_flows: bool,
) -> Transport {
    let rows = inst.n_rows();
    let nodes = set.len() + 1;
    let sink = set.len() as u32;
    let mut slot = vec![NONE; inst.n_cand()];
    for (index, &site) in set.iter().enumerate() {
        slot[site as usize] = index as u32;
    }
    let mut room: Vec<f64> = set.iter().map(|&site| capacity[site as usize]).collect();
    room.push(f64::INFINITY);
    let mut net = Network {
        inst,
        set,
        slot,
        at: vec![Vec::new(); rows],
        arcs: FxHashMap::default(),
        out: vec![Vec::new(); nodes],
        load: vec![0.0; nodes],
        room,
    };
    for row in 0..rows {
        let weight = inst.weight[row];
        if weight <= 0.0 {
            continue;
        }
        let mut best = (inst.default[row], sink);
        for (site, cost) in inst.rows.iter(row) {
            let node = net.slot[site as usize];
            if node != NONE && cost < best.0 {
                best = (cost, node);
            }
        }
        net.at[row].push((best.1, weight));
        net.load[best.1 as usize] += weight;
    }
    let overloaded = |net: &Network, node: usize| {
        net.load[node] - net.room[node] > 1e-9 * net.room[node].max(1.0)
    };
    let has_room = |net: &Network, node: usize| {
        net.room[node] - net.load[node] > 1e-9 * net.room[node].clamp(1.0, 1e300)
    };
    // Only rows at facilities that can be displaced need arcs up front;
    // every row at an overloaded facility, and later arrivals anywhere.
    let mut offered = vec![false; nodes];
    let mut potential = vec![0.0f64; nodes];
    let mut dist = vec![0.0f64; nodes];
    let mut via: Vec<(u32, u32)> = vec![(NONE, NONE); nodes];
    let mut done = vec![false; nodes];
    let mut exact = true;
    let mut budget = 20 * rows + 1000;
    'outer: for source in 0..set.len() {
        while overloaded(&net, source) {
            if budget == 0 {
                exact = false;
                break 'outer;
            }
            budget -= 1;
            // Dijkstra over facilities with reduced costs.
            dist.fill(f64::INFINITY);
            done.fill(false);
            dist[source] = 0.0;
            let mut heap = BinaryHeap::new();
            heap.push(Reverse((Total(0.0), source as u32)));
            let mut target = NONE;
            while let Some(Reverse((Total(d), node))) = heap.pop() {
                if done[node as usize] {
                    continue;
                }
                done[node as usize] = true;
                if node as usize != source && has_room(&net, node as usize) {
                    target = node;
                    break;
                }
                if !offered[node as usize] {
                    offered[node as usize] = true;
                    for row in 0..rows as u32 {
                        if net.amount(row, node) > 0.0 {
                            net.offer(row, node);
                        }
                    }
                }
                for index in 0..net.out[node as usize].len() {
                    let to = net.out[node as usize][index];
                    if done[to as usize] {
                        continue;
                    }
                    let Some((cost, row)) = net.arc(node, to) else {
                        continue;
                    };
                    let reduced =
                        (cost + potential[node as usize] - potential[to as usize]).max(0.0);
                    if d + reduced < dist[to as usize] {
                        dist[to as usize] = d + reduced;
                        via[to as usize] = (node, row);
                        heap.push(Reverse((Total(d + reduced), to)));
                    }
                }
            }
            if target == NONE {
                // Cannot happen: the sink always has room.
                exact = false;
                break 'outer;
            }
            let reach = dist[target as usize];
            for node in 0..nodes {
                potential[node] += if done[node] {
                    dist[node].min(reach)
                } else {
                    reach
                };
            }
            let mut amount = (net.load[source] - net.room[source])
                .min(net.room[target as usize] - net.load[target as usize]);
            let mut node = target;
            while node as usize != source {
                let (from, row) = via[node as usize];
                amount = amount.min(net.amount(row, from));
                node = from;
            }
            let mut node = target;
            while node as usize != source {
                let (from, row) = via[node as usize];
                net.shift(row, from, node, amount);
                node = from;
            }
        }
    }
    let mut cost = 0.0;
    let mut flows = Vec::new();
    let mut unit_cost = inst.default.clone();
    for row in 0..rows {
        let mut row_cost = 0.0;
        for &(node, amount) in &net.at[row] {
            row_cost += amount * net.cost_at(row, node) as f64;
            if want_flows {
                let site = if node == sink {
                    NONE
                } else {
                    set[node as usize]
                };
                flows.push((row as u32, site, amount));
            }
        }
        cost += row_cost;
        if inst.weight[row] > 0.0 {
            unit_cost[row] = (row_cost / inst.weight[row]) as f32;
        }
    }
    Transport {
        cost,
        flows,
        unit_cost,
        exact,
    }
}
