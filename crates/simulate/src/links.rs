//! Simulation links: chains of directed edges between junctions.
//!
//! A dataset keeps an edge for each piece of road between two geometry
//! nodes, so most nodes have two neighbours and nothing can happen there. A
//! link joins the edges of such a run into one queue. Links end at
//! junctions, at dead ends, at traffic signals and where the set of fleets
//! that may use the road changes. The queue engine and the interchange
//! formats (MATSim, SUMO) work on links; results map back to edges.

use crate::network::SimNetwork;

/// Longest chain in edges; positions inside a chain are `u16`.
const MAX_CHAIN_EDGES: usize = 4096;

/// A stretch of a route on one link: the edges at positions `from..=to` of
/// the chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Leg {
    pub link: u32,
    pub from: u16,
    pub to: u16,
}

#[derive(Debug)]
pub struct LinkGraph {
    /// CSR offsets into `link_edges`, one more than the number of links.
    pub link_first: Vec<u32>,
    /// Edge ids in chain order.
    pub link_edges: Vec<u32>,
    /// Link of each edge.
    pub edge_link: Vec<u32>,
    /// Position of each edge in its chain.
    pub edge_pos: Vec<u16>,
    /// Length up to the end of each slot of `link_edges`, from the chain
    /// start.
    pub slot_cum_length_m: Vec<f32>,
    pub link_length_m: Vec<f32>,
    /// Storage in PCU: the sum over the edges.
    pub link_storage_pcu: Vec<f32>,
    /// Outflow in PCU/s: the smallest of the edges.
    pub link_flow_pcu_s: Vec<f32>,
    /// The last edge ends at a traffic signal.
    pub link_signal: Vec<bool>,
}

impl LinkGraph {
    pub fn link_count(&self) -> usize {
        self.link_length_m.len()
    }

    /// Edge ids of a link in travel order.
    pub fn edges(&self, link: u32) -> &[u32] {
        &self.link_edges
            [self.link_first[link as usize] as usize..self.link_first[link as usize + 1] as usize]
    }

    pub fn edge_count_of(&self, link: u32) -> usize {
        (self.link_first[link as usize + 1] - self.link_first[link as usize]) as usize
    }

    /// Slot in `link_edges` of position `pos` of `link`.
    pub fn slot(&self, link: u32, pos: u16) -> usize {
        self.link_first[link as usize] as usize + pos as usize
    }

    pub fn first_edge(&self, link: u32) -> u32 {
        self.link_edges[self.link_first[link as usize] as usize]
    }

    pub fn last_edge(&self, link: u32) -> u32 {
        self.link_edges[self.link_first[link as usize + 1] as usize - 1]
    }

    /// Length of the edges at positions `from..=to` of `link`.
    pub fn leg_length_m(&self, leg: Leg) -> f32 {
        let base = self.link_first[leg.link as usize] as usize;
        let end = self.slot_cum_length_m[base + leg.to as usize];
        if leg.from == 0 {
            end
        } else {
            end - self.slot_cum_length_m[base + leg.from as usize - 1]
        }
    }

    /// True when the leg runs to the end of its chain.
    pub fn reaches_end(&self, leg: Leg) -> bool {
        leg.to as usize + 1 == self.edge_count_of(leg.link)
    }

    /// Splits an edge route into legs. A leg continues while the route
    /// follows the chain; `split_at` (an index into `edges`) forces a leg
    /// boundary, and the returned index is the leg that starts there.
    pub fn legs_of(&self, edges: &[u32], split_at: Option<usize>) -> (Vec<Leg>, Option<u32>) {
        let mut legs: Vec<Leg> = Vec::with_capacity(edges.len() / 4 + 2);
        let mut split_leg = None;
        for (index, &edge) in edges.iter().enumerate() {
            let link = self.edge_link[edge as usize];
            let pos = self.edge_pos[edge as usize];
            let forced = split_at == Some(index);
            if forced {
                split_leg = Some(legs.len() as u32);
            }
            match legs.last_mut() {
                Some(leg) if !forced && leg.link == link && leg.to + 1 == pos => leg.to = pos,
                _ => legs.push(Leg {
                    link,
                    from: pos,
                    to: pos,
                }),
            }
        }
        (legs, split_leg)
    }

    /// The edges of a sequence of legs.
    pub fn edges_of(&self, legs: &[Leg]) -> Vec<u32> {
        let mut edges = Vec::new();
        for leg in legs {
            let base = self.link_first[leg.link as usize] as usize;
            edges.extend_from_slice(
                &self.link_edges[base + leg.from as usize..=base + leg.to as usize],
            );
        }
        edges
    }

    /// Node coordinates along a link: the start node and the end node of
    /// each edge.
    pub fn link_polyline(&self, network: &SimNetwork, link: u32) -> Vec<[f64; 2]> {
        let edges = self.edges(link);
        let mut points = Vec::with_capacity(edges.len() + 1);
        let first = network.edge_from[edges[0] as usize] as usize;
        points.push([network.node_lon[first], network.node_lat[first]]);
        for &edge in edges {
            let to = network.edge_to[edge as usize] as usize;
            points.push([network.node_lon[to], network.node_lat[to]]);
        }
        points
    }

    pub fn from_node(&self, network: &SimNetwork, link: u32) -> u32 {
        network.edge_from[self.first_edge(link) as usize]
    }

    pub fn to_node(&self, network: &SimNetwork, link: u32) -> u32 {
        network.edge_to[self.last_edge(link) as usize]
    }
}

/// Joins the edges of `network` into links.
pub fn build_link_graph(network: &SimNetwork) -> LinkGraph {
    let edge_count = network.edge_count();
    let node_count = network.node_count();

    // Incoming edges of each node (CSR).
    let mut in_first = vec![0u32; node_count + 1];
    for &to in &network.edge_to {
        in_first[to as usize + 1] += 1;
    }
    for index in 1..in_first.len() {
        in_first[index] += in_first[index - 1];
    }
    let mut cursor = in_first.clone();
    let mut in_edges = vec![0u32; edge_count];
    for (edge, &to) in network.edge_to.iter().enumerate() {
        in_edges[cursor[to as usize] as usize] = edge as u32;
        cursor[to as usize] += 1;
    }

    let usable = |edge: usize| -> u32 {
        network
            .fleet_freeflow_mps
            .iter()
            .enumerate()
            .fold(0u32, |mask, (table, speeds)| {
                mask | (u32::from(speeds[edge] > 0.0) << (table % 32))
            })
    };

    const NONE: u32 = u32::MAX;
    let mut chain_next = vec![NONE; edge_count];
    let mut has_prev = vec![false; edge_count];
    for edge in 0..edge_count {
        if network.edge_signal[edge] {
            continue;
        }
        let tail = network.edge_from[edge];
        let node = network.edge_to[edge];
        // The only way on that is not a U-turn.
        let mut onward = NONE;
        let mut onward_count = 0;
        for &next in network.transitions(edge as u32) {
            if network.edge_to[next as usize] != tail {
                onward = next;
                onward_count += 1;
            }
        }
        if onward_count != 1 || onward as usize == edge {
            continue;
        }
        let head = network.edge_to[onward as usize];
        if head == tail || head == node {
            continue;
        }
        // The node joins two neighbours and nothing else: every edge at it
        // connects to `tail` or `head`, with at most one edge each way.
        let outgoing = network.outgoing(node);
        let incoming =
            &in_edges[in_first[node as usize] as usize..in_first[node as usize + 1] as usize];
        let simple = outgoing.len() <= 2
            && incoming.len() <= 2
            && outgoing.iter().all(|out| {
                let to = network.edge_to[*out as usize];
                to == tail || to == head
            })
            && incoming.iter().all(|inc| {
                let from = network.edge_from[*inc as usize];
                from == tail || from == head
            })
            && outgoing
                .iter()
                .filter(|out| network.edge_to[**out as usize] == head)
                .count()
                == 1
            && incoming
                .iter()
                .filter(|inc| network.edge_from[**inc as usize] == tail)
                .count()
                == 1;
        if !simple || usable(edge) != usable(onward as usize) || has_prev[onward as usize] {
            continue;
        }
        chain_next[edge] = onward;
        has_prev[onward as usize] = true;
    }

    let mut edge_link = vec![NONE; edge_count];
    let mut edge_pos = vec![0u16; edge_count];
    let mut link_first = vec![0u32];
    let mut link_edges = Vec::with_capacity(edge_count);
    let walk = |start: usize,
                edge_link: &mut Vec<u32>,
                edge_pos: &mut Vec<u16>,
                link_first: &mut Vec<u32>,
                link_edges: &mut Vec<u32>| {
        let mut edge = start;
        loop {
            let link = (link_first.len() - 1) as u32;
            let mut pos = 0usize;
            loop {
                edge_link[edge] = link;
                edge_pos[edge] = pos as u16;
                link_edges.push(edge as u32);
                pos += 1;
                let next = chain_next[edge];
                if next == NONE || edge_link[next as usize] != NONE {
                    link_first.push(link_edges.len() as u32);
                    return;
                }
                edge = next as usize;
                if pos == MAX_CHAIN_EDGES {
                    break;
                }
            }
            link_first.push(link_edges.len() as u32);
        }
    };
    for (edge, has_prev) in has_prev.iter().enumerate() {
        if !has_prev {
            walk(
                edge,
                &mut edge_link,
                &mut edge_pos,
                &mut link_first,
                &mut link_edges,
            );
        }
    }
    // Closed rings have no start.
    for edge in 0..edge_count {
        if edge_link[edge] == NONE {
            walk(
                edge,
                &mut edge_link,
                &mut edge_pos,
                &mut link_first,
                &mut link_edges,
            );
        }
    }

    let link_count = link_first.len() - 1;
    let mut slot_cum_length_m = vec![0.0f32; edge_count];
    let mut link_length_m = Vec::with_capacity(link_count);
    let mut link_storage_pcu = Vec::with_capacity(link_count);
    let mut link_flow_pcu_s = Vec::with_capacity(link_count);
    let mut link_signal = Vec::with_capacity(link_count);
    for link in 0..link_count {
        let (start, end) = (link_first[link] as usize, link_first[link + 1] as usize);
        let mut length = 0.0f32;
        let mut storage = 0.0f32;
        let mut flow = f32::INFINITY;
        for slot in start..end {
            let edge = link_edges[slot] as usize;
            length += network.edge_length_m[edge];
            storage += network.edge_storage_pcu[edge];
            flow = flow.min(network.edge_flow_pcu_s[edge]);
            slot_cum_length_m[slot] = length;
        }
        link_length_m.push(length);
        link_storage_pcu.push(storage);
        link_flow_pcu_s.push(flow);
        link_signal.push(network.edge_signal[link_edges[end - 1] as usize]);
    }

    LinkGraph {
        link_first,
        link_edges,
        edge_link,
        edge_pos,
        slot_cum_length_m,
        link_length_m,
        link_storage_pcu,
        link_flow_pcu_s,
        link_signal,
    }
}
