//! Event-driven queue engine.
//!
//! The tick engine moves every active agent in every time step. This engine
//! does work only when an agent enters or leaves a link:
//!
//! - A link is a chain of edges between junctions ([`crate::links`]).
//! - An agent that enters a link gets its running time from the density of
//!   the link at that moment (the same Greenshields or BPR curve as the
//!   tick engine) and an event at the time it reaches the link end.
//! - At the link end it joins a first-in-first-out queue. The head of the
//!   queue leaves when the signal is green, the outflow headway of the link
//!   has passed and the next link has storage left. A full next link holds
//!   the queue (spillback); the head is released when a vehicle leaves
//!   that link.
//! - Events sit in a calendar of one-second buckets, ordered by time and
//!   then by insertion, so a run depends only on the scenario and its seed.
//!
//! Routing is the only parallel part, and its results are collected in
//! input order. The event loop is single-threaded.

use std::collections::BinaryHeap;

use rustc_hash::FxHashMap;

use super::*;
use crate::emissions::{EmissionModel, EmissionSummary, FleetEmissions};
use crate::fast_dispatch::{DispatchContext, RouteOverrides, RoutedDraft, route_drafts_fast};
use crate::link_stats::{LinkInterval, LinkIntervals, NetworkTotals};
use crate::links::{Leg, LinkGraph};
use crate::wall::{Stopwatch, par_map};

const NONE: u32 = u32::MAX;
const RING_BUCKETS: usize = 4096;
/// Smallest number of drafts that a dispatch tries to route at once.
const MIN_DISPATCH_BATCH: usize = 8192;
/// A closed edge costs this many times its free-flow cost in a search.
const CLOSED_COST_FACTOR: f64 = 1.0e6;
/// A link counts as congested for rerouting above this cost multiplier.
const CONGESTED_MULTIPLIER: f32 = 1.05;
/// A link with this much recent delay per vehicle counts as jammed.
const JAM_DELAY_S: f32 = 60.0;
/// Weight of the last vehicle in the smoothed slowdown of a link.
const SLOWDOWN_WEIGHT: f32 = 0.3;
/// An agent takes a new route when it costs less than this share of the
/// route in use.
const REROUTE_GAIN: f32 = 0.95;
/// An agent in a jam asks for a new route when the rest of its route takes
/// at least this many times its free-flow time.
const REROUTE_MIN_SLOWDOWN: f32 = 1.2;
/// Smallest number of agents for which a rerouting round builds a routing
/// engine with the live link times.
const MIN_REROUTE_JOBS: usize = 8;
/// Link time multipliers within this relative distance of the last
/// rerouting round reuse the routing engine of that round.
const LIVE_TOLERANCE: f32 = 0.1;

const EV_DEPART: u8 = 0;
const EV_LINK_END: u8 = 1;
const EV_SERVE: u8 = 2;

#[derive(Clone, Copy)]
struct Event {
    t: f64,
    seq: u64,
    id: u32,
    kind: u8,
}

impl PartialEq for Event {
    fn eq(&self, other: &Self) -> bool {
        self.seq == other.seq
    }
}

impl Eq for Event {}

impl Ord for Event {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Min-heap: earliest time first, then insertion order.
        other
            .t
            .total_cmp(&self.t)
            .then_with(|| other.seq.cmp(&self.seq))
    }
}

impl PartialOrd for Event {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Calendar queue with one-second buckets. Events of the current second
/// sit in a small heap; later ones wait unsorted in their bucket.
struct EventQueue {
    current: BinaryHeap<Event>,
    current_bucket: i64,
    ring: Vec<Vec<Event>>,
    far: BinaryHeap<Event>,
    next_seq: u64,
    pushed: u64,
}

impl EventQueue {
    fn new() -> Self {
        Self {
            current: BinaryHeap::new(),
            current_bucket: -1,
            ring: (0..RING_BUCKETS).map(|_| Vec::new()).collect(),
            far: BinaryHeap::new(),
            next_seq: 0,
            pushed: 0,
        }
    }

    fn push(&mut self, t: f64, kind: u8, id: u32) {
        let event = Event {
            t,
            seq: self.next_seq,
            id,
            kind,
        };
        self.next_seq += 1;
        self.pushed += 1;
        let bucket = t.floor() as i64;
        if bucket <= self.current_bucket {
            self.current.push(event);
        } else if bucket < self.current_bucket + RING_BUCKETS as i64 {
            self.ring[bucket as usize % RING_BUCKETS].push(event);
        } else {
            self.far.push(event);
        }
    }

    /// Makes `bucket` the current second. The earlier seconds are empty.
    fn advance_to(&mut self, bucket: i64) {
        self.current_bucket = bucket;
        let slot = &mut self.ring[bucket as usize % RING_BUCKETS];
        if !slot.is_empty() {
            let mut events = std::mem::take(slot);
            self.current.extend(events.drain(..));
            // Keep the allocation for the next lap.
            self.ring[bucket as usize % RING_BUCKETS] = events;
        }
        while self
            .far
            .peek()
            .is_some_and(|event| event.t.floor() as i64 <= bucket)
        {
            let event = self.far.pop().expect("peeked");
            self.current.push(event);
        }
    }

    fn pop_current(&mut self) -> Option<Event> {
        self.current.pop()
    }
}

const ST_PENDING: u8 = 0;
const ST_RUNNING: u8 = 1;
const ST_QUEUED: u8 = 2;
const ST_ARRIVED: u8 = 3;
const ST_STRANDED: u8 = 4;

const FLAG_OBEY_SIGNALS: u8 = 1;
const FLAG_NO_COLLISION: u8 = 2;
const FLAG_REROUTE_CANDIDATE: u8 = 4;
const FLAG_FORCE_REROUTE: u8 = 8;
/// The agent departed inside the analysis period.
const FLAG_COUNTED: u8 = 16;

struct QAgent {
    /// Time at which the agent reaches the end of its current leg.
    ready_t: f64,
    enter_t: f64,
    route: Vec<Leg>,
    leg: u32,
    next_in_queue: u32,
    active_slot: u32,
    pcu: f32,
    desired_mult: f32,
    max_speed_mps: f32,
    overtake: f32,
    /// Free-flow time of the current leg, credited when the leg is done.
    leg_freeflow_s: f32,
    fleet: u16,
    flags: u8,
    status: u8,

    depart_s: f64,
    arrive_s: f64,
    last_reroute_s: f64,
    request_s: f64,
    pickup_s: f64,
    origin: [f64; 2],
    destination: [f64; 2],
    reroute_eagerness: f32,
    jam_threshold: f32,
    reroute_cooldown_s: f32,
    freeflow_time_s: f32,
    distance_m: f32,
    reroutes: u16,
    reroute_draws: u16,
    vehicle_type: u16,
    via_leg: u32,
    plan_id: u32,
}

/// Dynamic state of a link.
#[derive(Clone)]
struct LinkDyn {
    last_t: f64,
    next_exit_t: f64,
    serve_at: f64,
    blocked_since: f64,
    occupancy_pcu: f32,
    factor: f32,
    ratio: f32,
    queue_head: u32,
    queue_tail: u32,
    queue_len: u32,
    waiting_on: u32,
    has_waiters: bool,
    /// Recent time on the link over the free-flow time, smoothed over the
    /// vehicles that left it.
    slowdown: f32,
}

/// Capacities of a link under the current zones.
#[derive(Clone, Copy)]
struct LinkCap {
    storage_pcu: f32,
    /// Seconds between two PCU at the link end.
    headway_s_per_pcu: f32,
    background_pcu: f32,
    /// Signal offset in seconds, or NaN without a signal.
    signal_offset_s: f32,
    closed_mask: u16,
}

#[derive(Clone, Copy, Default)]
struct LinkBin {
    occupancy_integral: f64,
    factor_integral: f64,
    occupied_s: f64,
    congested_s: f64,
    travel_time_sum_s: f64,
    co2_g: f64,
    entered: u32,
    exited: u32,
    max_queue: u32,
    touched: bool,
}

#[derive(Clone, Copy)]
struct LogRecord {
    agent: u32,
    link: u32,
    from: u16,
    to: u16,
    t: f32,
}

/// What the run loop does after a command.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CommandEffect {
    None,
    /// The zones changed: rebuild capacities, times and engines.
    Zones,
    /// New drafts wait for routes.
    Dispatch,
}

/// Options of one queue run that are not part of the scenario.
#[derive(Default, Clone)]
pub(crate) struct QueueRunOptions {
    pub(crate) overrides: Option<Arc<RouteOverrides>>,
    /// Keep the plan of each agent for the assignment.
    pub(crate) collect_plans: bool,
    /// Text in front of the status message, such as the iteration.
    pub(crate) message_prefix: String,
    /// No agent asks for a new route under way.
    pub(crate) no_reroute_draws: bool,
}

/// What an agent did in a run, by plan id.
#[derive(Debug, Clone)]
pub(crate) struct AgentPlan {
    pub(crate) plan_id: u32,
    pub(crate) fleet: u16,
    pub(crate) depart_s: f64,
    pub(crate) arrive_s: f64,
    pub(crate) edges: Arc<[u32]>,
}

struct Sim<'a> {
    network: &'a SimNetwork,
    links: &'a LinkGraph,
    traffic: crate::scenario::TrafficModelConfig,
    math: Math,
    seed: u64,
    warmup_s: f64,
    fleet_table: Vec<usize>,
    fleet_mode_bit: Vec<u16>,
    fleet_emission: Vec<Option<EmissionModel>>,
    /// Per speed table and slot: free-flow time to the end of the slot,
    /// from the chain start. `cum_tt` includes the zone speed factors.
    cum_ff: Vec<Vec<f32>>,
    cum_tt: Vec<Vec<f32>>,
    edge_zone_speed: Vec<f32>,
    edge_closed: Vec<u16>,
    has_zone_effects: bool,
    caps: Vec<LinkCap>,
    /// Only for a network with a junction table.
    junctions: Option<JunctionRules>,
    dynamics: Vec<LinkDyn>,
    bins: Vec<LinkBin>,
    bin_touched: Vec<u32>,
    waiters: FxHashMap<u32, Vec<u32>>,
    total_vehicle_s: Vec<f32>,
    total_congested_s: Vec<f32>,
    link_full_traversals: Vec<u32>,
    slot_partial_diff: Vec<i32>,
    agents: Vec<QAgent>,
    active: Vec<u32>,
    events: EventQueue,
    global_speed: f64,
    log: Option<Vec<LogRecord>>,
    candidates: Vec<u32>,
    arrivals: Vec<u32>,
    stranded: u32,
    stuck_releases: u64,
    processed_events: u64,
    link_exits: u64,
    max_active: u32,
    vehicle_m: f64,
    vehicle_s: f64,
    freeflow_s: f64,
    fleet_co2_g: Vec<f64>,
    fleet_fuel_l: Vec<f64>,
    fleet_vehicle_m: Vec<f64>,
}

impl<'a> Sim<'a> {
    fn update_factor(&mut self, link: usize) {
        let cap = &self.caps[link];
        let dynamics = &mut self.dynamics[link];
        let storage = cap.storage_pcu.max(0.1);
        let ratio = ((dynamics.occupancy_pcu + cap.background_pcu) / storage).max(0.0);
        dynamics.ratio = ratio;
        dynamics.factor = congestion_factor(ratio, &self.traffic, self.math);
    }

    fn touch(&mut self, link: usize) {
        if !self.bins[link].touched {
            self.bins[link].touched = true;
            self.bin_touched.push(link as u32);
        }
    }

    /// Adds the time since the last change of the link to its integrals.
    fn integrate(&mut self, link: usize, t: f64) {
        let dynamics = &mut self.dynamics[link];
        let dt = t - dynamics.last_t;
        dynamics.last_t = t;
        if dt <= 0.0 || dynamics.occupancy_pcu <= 0.0 || t <= self.warmup_s {
            return;
        }
        let occupancy = dynamics.occupancy_pcu as f64;
        let factor = dynamics.factor as f64;
        let bin = &mut self.bins[link];
        bin.occupancy_integral += occupancy * dt;
        bin.factor_integral += factor * dt;
        bin.occupied_s += dt;
        if factor < 0.5 {
            bin.congested_s += dt;
        }
        if !bin.touched {
            bin.touched = true;
            self.bin_touched.push(link as u32);
        }
    }

    /// The next green of the signal at the end of `link`; `None` when the
    /// way is free.
    fn signal_red(&self, link: usize, t: f64, fleet: u16) -> Option<f64> {
        let offset = self.caps[link].signal_offset_s;
        if offset.is_nan() {
            return None;
        }
        if let Some(junctions) = &self.junctions {
            let edge = self.links.last_edge(link as u32) as usize;
            let mode_bit = self.fleet_mode_bit[fleet as usize];
            if let Some(red) = junctions.red_for(edge, t, mode_bit) {
                return red.map(|red_s| t + red_s + 1e-6);
            }
        }
        let cycle = self.traffic.signal_cycle_s.max(1.0);
        let phase = (t + offset as f64) % cycle;
        (phase > cycle * self.traffic.signal_green_share).then_some(t + (cycle - phase) + 1e-6)
    }

    fn schedule_serve(&mut self, link: usize, t: f64) {
        let dynamics = &mut self.dynamics[link];
        if t < dynamics.serve_at {
            dynamics.serve_at = t;
            self.events.push(t, EV_SERVE, link as u32);
        }
    }

    fn jam_candidate(&mut self, agent_index: u32, t: f64) {
        let agent = &mut self.agents[agent_index as usize];
        if agent.reroute_eagerness <= 0.0
            || agent.flags & FLAG_REROUTE_CANDIDATE != 0
            || t - agent.last_reroute_s < agent.reroute_cooldown_s as f64
            || agent.leg as usize + 1 >= agent.route.len()
        {
            return;
        }
        agent.reroute_draws = agent.reroute_draws.wrapping_add(1);
        let mut rng = SimRng::derive(
            self.seed ^ 0xE7E27,
            ((agent.plan_id as u64) << 16) ^ agent.reroute_draws as u64,
        );
        if rng.chance(agent.reroute_eagerness as f64) {
            agent.flags |= FLAG_REROUTE_CANDIDATE;
            self.candidates.push(agent_index);
        }
    }

    /// Puts the agent on the leg `agent.leg` at time `t`.
    fn enter_leg(&mut self, agent_index: u32, t: f64) {
        let (leg, fleet, pcu) = {
            let agent = &self.agents[agent_index as usize];
            (agent.route[agent.leg as usize], agent.fleet, agent.pcu)
        };
        let link = leg.link as usize;
        self.integrate(link, t);
        self.dynamics[link].occupancy_pcu += pcu;
        self.update_factor(link);
        let (factor, ratio) = (self.dynamics[link].factor, self.dynamics[link].ratio);

        let table = self.fleet_table[fleet as usize];
        let base = self.links.link_first[link] as usize;
        let (first, last) = (base + leg.from as usize, base + leg.to as usize);
        let span = |cum: &[f32]| cum[last] - if first > base { cum[first - 1] } else { 0.0 };
        let zone_time = span(&self.cum_tt[table]);
        let freeflow = span(&self.cum_ff[table]);
        let length = self.links.leg_length_m(leg);
        let whole_link = leg.from == 0 && last + 1 == self.links.link_first[link + 1] as usize;

        let agent = &mut self.agents[agent_index as usize];
        // Overtaking recovers part of the desired speed while space remains.
        let space = (1.0 - ratio).max(0.0);
        let factor_agent = factor + agent.overtake * (1.0 - factor) * space * space;
        let scale = agent.desired_mult * self.global_speed as f32;
        let running = if agent.max_speed_mps.is_finite() {
            let cum = &self.cum_tt[table];
            let mut total = 0.0f32;
            for slot in first..=last {
                let time = cum[slot] - if slot > base { cum[slot - 1] } else { 0.0 };
                let edge_length = self.network.edge_length_m[self.links.link_edges[slot] as usize];
                let speed = (edge_length / time.max(1e-3) * scale).min(agent.max_speed_mps);
                total += edge_length / (speed * factor_agent).max(SPEED_FLOOR_MPS);
            }
            total
        } else {
            (zone_time / (scale * factor_agent).max(1e-6)).min(length / SPEED_FLOOR_MPS)
        };
        // A junction without a signal holds each vehicle that goes on.
        let held = match &self.junctions {
            Some(junctions)
                if agent.flags & FLAG_OBEY_SIGNALS != 0
                    && last + 1 == self.links.link_first[link + 1] as usize
                    && agent.leg as usize + 1 < agent.route.len() =>
            {
                junctions.hold_s(self.links.link_edges[last] as usize)
            }
            _ => 0.0,
        };
        agent.enter_t = t;
        agent.ready_t = t + running as f64;
        if held > 0.0 {
            agent.ready_t += held as f64;
        }
        agent.leg_freeflow_s = freeflow;
        agent.status = ST_RUNNING;
        if agent.leg == agent.via_leg {
            agent.pickup_s = t;
        }
        let ready_t = agent.ready_t;
        // A jam: slow running traffic, or recent vehicles lost more than
        // a signal wait on the link.
        let slowdown = self.dynamics[link].slowdown;
        let jammed = factor < agent.jam_threshold
            || (slowdown * agent.jam_threshold > 1.0 && (slowdown - 1.0) * freeflow > JAM_DELAY_S);

        if whole_link {
            self.link_full_traversals[link] += 1;
        } else {
            self.slot_partial_diff[first] += 1;
            if last + 1 < self.links.link_first[link + 1] as usize {
                self.slot_partial_diff[last + 1] -= 1;
            }
        }
        self.bins[link].entered += 1;
        self.touch(link);
        if let Some(log) = self.log.as_mut() {
            log.push(LogRecord {
                agent: agent_index,
                link: leg.link,
                from: leg.from,
                to: leg.to,
                t: t as f32,
            });
        }
        self.events.push(ready_t, EV_LINK_END, agent_index);
        if jammed {
            self.jam_candidate(agent_index, t);
        }
    }

    /// Takes the agent off its current link at time `t`.
    fn leave_link(&mut self, agent_index: u32, t: f64) {
        let agent = &mut self.agents[agent_index as usize];
        let leg = agent.route[agent.leg as usize];
        let link = leg.link as usize;
        let length = self.links.leg_length_m(leg);
        let travel_s = (t - agent.enter_t).max(0.0);
        agent.distance_m += length;
        agent.freeflow_time_s += agent.leg_freeflow_s;
        let (pcu, fleet, counted, freeflow) = (
            agent.pcu,
            agent.fleet as usize,
            agent.flags & FLAG_COUNTED != 0,
            agent.leg_freeflow_s,
        );
        self.integrate(link, t);
        let dynamics = &mut self.dynamics[link];
        dynamics.occupancy_pcu = (dynamics.occupancy_pcu - pcu).max(0.0);
        let wake = dynamics.has_waiters;
        if freeflow > 1.0 {
            let observed = (travel_s as f32 / freeflow).clamp(1.0, 100.0);
            dynamics.slowdown += SLOWDOWN_WEIGHT * (observed - dynamics.slowdown);
        }
        self.update_factor(link);
        self.link_exits += 1;
        if counted {
            let bin = &mut self.bins[link];
            bin.exited += 1;
            bin.travel_time_sum_s += travel_s;
            self.vehicle_m += length as f64;
            self.vehicle_s += travel_s;
            self.freeflow_s += freeflow as f64;
            self.fleet_vehicle_m[fleet] += length as f64;
            if let Some(model) = &self.fleet_emission[fleet] {
                let (co2_g, fuel_l) = model.for_traversal(length as f64, travel_s);
                self.fleet_co2_g[fleet] += co2_g;
                self.fleet_fuel_l[fleet] += fuel_l;
                self.bins[link].co2_g += co2_g;
            }
            self.touch(link);
        }
        if wake {
            self.dynamics[link].has_waiters = false;
            if let Some(mut list) = self.waiters.remove(&(link as u32)) {
                for waiter in list.drain(..) {
                    self.dynamics[waiter as usize].waiting_on = NONE;
                    self.schedule_serve(waiter as usize, t);
                }
            }
        }
    }

    fn deactivate(&mut self, agent_index: u32) {
        let slot = self.agents[agent_index as usize].active_slot as usize;
        let moved = *self.active.last().expect("active agent present");
        self.active.swap_remove(slot);
        if moved != agent_index {
            self.agents[moved as usize].active_slot = slot as u32;
        }
        let agent = &mut self.agents[agent_index as usize];
        agent.active_slot = NONE;
        agent.route = Vec::new();
    }

    fn arrive(&mut self, agent_index: u32, t: f64) {
        self.leave_link(agent_index, t);
        let agent = &mut self.agents[agent_index as usize];
        agent.arrive_s = t;
        agent.status = ST_ARRIVED;
        if agent.via_leg != NONE && agent.pickup_s.is_nan() {
            agent.pickup_s = t;
        }
        self.arrivals.push(agent_index);
        self.deactivate(agent_index);
    }

    /// Removes an agent whose way on is closed and has no way around.
    fn strand(&mut self, agent_index: u32, t: f64) {
        self.leave_link(agent_index, t);
        self.agents[agent_index as usize].status = ST_STRANDED;
        self.stranded += 1;
        self.deactivate(agent_index);
    }

    fn next_closed(&self, agent: &QAgent) -> bool {
        let next = agent.route[agent.leg as usize + 1];
        self.caps[next.link as usize].closed_mask & self.fleet_mode_bit[agent.fleet as usize] != 0
    }

    fn on_depart(&mut self, agent_index: u32, t: f64) {
        let agent = &self.agents[agent_index as usize];
        if agent.status != ST_PENDING {
            return;
        }
        let link = agent.route[0].link as usize;
        let cap = &self.caps[link];
        let closed = cap.closed_mask & self.fleet_mode_bit[agent.fleet as usize] != 0;
        let occupancy = self.dynamics[link].occupancy_pcu;
        let full = agent.flags & FLAG_NO_COLLISION != 0
            && occupancy + cap.background_pcu + agent.pcu > cap.storage_pcu
            && occupancy > VACANT_PCU;
        if closed || full {
            // The first link has no room, or is closed: try again.
            self.events.push(t + 1.0, EV_DEPART, agent_index);
            return;
        }
        let agent = &mut self.agents[agent_index as usize];
        agent.leg = 0;
        agent.active_slot = self.active.len() as u32;
        if agent.depart_s >= self.warmup_s {
            agent.flags |= FLAG_COUNTED;
        }
        self.active.push(agent_index);
        self.max_active = self.max_active.max(self.active.len() as u32);
        self.enter_leg(agent_index, t);
    }

    fn on_link_end(&mut self, agent_index: u32, t: f64) {
        let agent = &self.agents[agent_index as usize];
        if agent.status != ST_RUNNING || agent.ready_t != t {
            return;
        }
        let leg = agent.route[agent.leg as usize];
        let link = leg.link as usize;
        if agent.leg as usize + 1 == agent.route.len() {
            self.arrive(agent_index, t);
            return;
        }
        let at_link_end = self.links.reaches_end(leg);
        if at_link_end && agent.flags & FLAG_NO_COLLISION != 0 {
            // Join the queue at the link end.
            self.agents[agent_index as usize].status = ST_QUEUED;
            self.agents[agent_index as usize].next_in_queue = NONE;
            let dynamics = &mut self.dynamics[link];
            let tail = dynamics.queue_tail;
            dynamics.queue_tail = agent_index;
            dynamics.queue_len += 1;
            let queue_len = dynamics.queue_len;
            if tail == NONE {
                dynamics.queue_head = agent_index;
            } else {
                self.agents[tail as usize].next_in_queue = agent_index;
            }
            let bin = &mut self.bins[link];
            bin.max_queue = bin.max_queue.max(queue_len);
            if tail == NONE {
                self.serve(link, t);
            }
            return;
        }
        // Agents that ignore storage, and legs that end inside a chain,
        // move on without the queue.
        if at_link_end
            && agent.flags & FLAG_OBEY_SIGNALS != 0
            && let Some(green_t) = self.signal_red(link, t, agent.fleet)
        {
            self.agents[agent_index as usize].ready_t = green_t;
            self.events.push(green_t, EV_LINK_END, agent_index);
            return;
        }
        if self.next_closed(agent) {
            self.strand(agent_index, t);
            return;
        }
        self.leave_link(agent_index, t);
        self.agents[agent_index as usize].leg += 1;
        self.enter_leg(agent_index, t);
    }

    /// Releases the head of the queue of `link` when it can go.
    fn serve(&mut self, link: usize, t: f64) {
        loop {
            let head = self.dynamics[link].queue_head;
            if head == NONE {
                return;
            }
            let agent = &self.agents[head as usize];
            let mut closed = self.next_closed(agent);
            if !closed {
                if agent.flags & FLAG_OBEY_SIGNALS != 0
                    && let Some(green_t) = self.signal_red(link, t, agent.fleet)
                {
                    self.schedule_serve(link, green_t);
                    return;
                }
                let next_exit_t = self.dynamics[link].next_exit_t;
                if t < next_exit_t - 1e-9 {
                    self.schedule_serve(link, next_exit_t);
                    return;
                }
                let next = agent.route[agent.leg as usize + 1].link as usize;
                let next_cap = &self.caps[next];
                let next_occupancy = self.dynamics[next].occupancy_pcu;
                if next_occupancy + next_cap.background_pcu + agent.pcu > next_cap.storage_pcu
                    && next_occupancy > VACANT_PCU
                {
                    let stuck_time = self.traffic.stuck_time_s;
                    let dynamics = &mut self.dynamics[link];
                    if dynamics.blocked_since.is_nan() {
                        dynamics.blocked_since = t;
                    }
                    let since = dynamics.blocked_since;
                    if stuck_time > 0.0 && t - since >= stuck_time - 1e-6 {
                        self.stuck_releases += 1;
                    } else {
                        if dynamics.waiting_on != next as u32 {
                            dynamics.waiting_on = next as u32;
                            self.dynamics[next].has_waiters = true;
                            self.waiters
                                .entry(next as u32)
                                .or_default()
                                .push(link as u32);
                        }
                        if stuck_time > 0.0 {
                            self.schedule_serve(link, since + stuck_time);
                        }
                        self.jam_candidate(head, t);
                        return;
                    }
                }
                // A zone added after the check may have closed the link.
                closed = self.next_closed(&self.agents[head as usize]);
            }

            // Take the head out of the queue.
            let next_in_queue = self.agents[head as usize].next_in_queue;
            let pcu = self.agents[head as usize].pcu;
            let headway = self.caps[link].headway_s_per_pcu;
            let dynamics = &mut self.dynamics[link];
            dynamics.queue_head = next_in_queue;
            if next_in_queue == NONE {
                dynamics.queue_tail = NONE;
            }
            dynamics.queue_len -= 1;
            dynamics.blocked_since = f64::NAN;
            dynamics.waiting_on = NONE;
            if closed {
                self.strand(head, t);
                continue;
            }
            dynamics.next_exit_t = t.max(dynamics.next_exit_t) + (pcu * headway) as f64;
            let next_exit_t = dynamics.next_exit_t;
            self.leave_link(head, t);
            self.agents[head as usize].leg += 1;
            self.enter_leg(head, t);
            if self.dynamics[link].queue_head == NONE {
                return;
            }
            if next_exit_t > t {
                self.schedule_serve(link, next_exit_t);
                return;
            }
        }
    }

    /// Processes the events of the second that starts at `bucket`.
    fn run_bucket(&mut self, bucket: i64) {
        self.events.advance_to(bucket);
        while let Some(event) = self.events.pop_current() {
            self.processed_events += 1;
            match event.kind {
                EV_DEPART => self.on_depart(event.id, event.t),
                EV_LINK_END => self.on_link_end(event.id, event.t),
                _ => {
                    let link = event.id as usize;
                    if self.dynamics[link].serve_at == event.t {
                        self.dynamics[link].serve_at = f64::INFINITY;
                        self.serve(link, event.t);
                    }
                }
            }
        }
    }

    /// Cost multiplier of each link from its density and queue.
    fn live_multipliers(&self, table: usize, t: f64) -> Vec<f32> {
        let cum = &self.cum_tt[table];
        (0..self.links.link_count())
            .map(|link| {
                let dynamics = &self.dynamics[link];
                if dynamics.occupancy_pcu <= 0.0 && self.caps[link].background_pcu <= 0.0 {
                    return 1.0;
                }
                let freeflow = cum[self.links.link_first[link + 1] as usize - 1].max(0.1);
                let queue_s = dynamics.queue_len as f32 * self.caps[link].headway_s_per_pcu;
                // A head that waits for space ahead has stood for this long.
                let blocked_s = if dynamics.blocked_since.is_nan() {
                    0.0
                } else {
                    (t - dynamics.blocked_since).max(0.0) as f32
                };
                (1.0 / dynamics.factor.max(0.01))
                    .max(1.0 + (queue_s + blocked_s) / freeflow)
                    .max(dynamics.slowdown)
            })
            .collect()
    }

    /// Position of an active agent at `t`: edge, fraction and speed.
    fn position(&self, agent: &QAgent, t: f64) -> (u32, f32, f32) {
        let leg = agent.route[agent.leg as usize];
        let base = self.links.link_first[leg.link as usize] as usize;
        let (first, last) = (base + leg.from as usize, base + leg.to as usize);
        if agent.status == ST_QUEUED || t >= agent.ready_t {
            return (self.links.link_edges[last], 1.0, 0.0);
        }
        let duration = (agent.ready_t - agent.enter_t).max(1e-6);
        let share = ((t - agent.enter_t) / duration).clamp(0.0, 1.0) as f32;
        let cum = &self.links.slot_cum_length_m;
        let start = if first > base { cum[first - 1] } else { 0.0 };
        let length = cum[last] - start;
        let target = start + share * length;
        let slot = first + cum[first..=last].partition_point(|end| *end < target);
        let slot = slot.min(last);
        let edge_start = if slot > base { cum[slot - 1] } else { 0.0 };
        let edge_length = (cum[slot] - edge_start).max(1e-3);
        (
            self.links.link_edges[slot],
            ((target - edge_start) / edge_length).clamp(0.0, 1.0),
            (length as f64 / duration) as f32,
        )
    }
}

/// Edge metrics of `base` scaled by `multiplier(edge)`, as a routing engine.
pub(crate) fn derived_engine(
    base: &PreparedRoutingEngine,
    multiplier: impl Fn(usize) -> f64,
) -> Result<Arc<PreparedRoutingEngine>> {
    let mut metrics = (*base.metrics_arc()).clone();
    metrics.metric_key = netweevil_core::fresh_metric_key();
    // The compiled arc weights belong to the base costs. Without them the
    // engine customizes the hierarchy for the new costs.
    if let Some(acceleration) = metrics.acceleration.as_mut() {
        for weights in [
            &mut acceleration.upward_weight,
            &mut acceleration.downward_weight,
            &mut acceleration.time_upward_weight,
            &mut acceleration.time_downward_weight,
            &mut acceleration.distance_upward_weight,
            &mut acceleration.distance_downward_weight,
        ] {
            *weights = Default::default();
        }
    }
    for (edge, metric) in metrics.edge_metrics.iter_mut().enumerate() {
        let factor = multiplier(edge);
        if factor == 1.0 {
            continue;
        }
        if let Some(time) = metric.travel_time_s() {
            metric.set_travel_time_s(Some(time * factor));
        }
        if let Some(cost) = metric.generalized_cost() {
            metric.set_generalized_cost(Some(cost * factor));
        }
    }
    Ok(Arc::new(base.with_edge_metrics(Arc::new(metrics))?))
}

/// Engines with random cost factors per link, for route variety.
fn perturbed_engines(
    base: &PreparedRoutingEngine,
    links: &LinkGraph,
    count: usize,
    spread: f64,
    seed: u64,
    context: &RunContext,
) -> Result<Vec<Arc<PreparedRoutingEngine>>> {
    // A link has the number of the baseline link that its first edge is on.
    // A link of a new street has one that no link of the baseline has.
    let number = |link: usize| {
        let first_edge = links.first_edge(link as u32) as usize;
        match context.reference.as_ref() {
            Some(reference) => match reference.edge_link.get(first_edge) {
                Some(known) => *known as u64,
                None => 1 << 32 | first_edge as u64,
            },
            None => link as u64,
        }
    };
    let math = context.math;
    (0..count)
        .map(|variant| {
            let factors: Vec<f32> = (0..links.link_count())
                .map(|link| {
                    let mut rng =
                        SimRng::derive(seed ^ 0xA17E_0000, ((variant as u64) << 40) ^ number(link))
                            .with_math(math);
                    math.exp(rng.normal(0.0, spread)) as f32
                })
                .collect();
            derived_engine(base, |edge| factors[links.edge_link[edge] as usize] as f64)
        })
        .collect()
}

impl SimulationRunner {
    pub(super) async fn run_queue(
        &mut self,
        options: &QueueRunOptions,
    ) -> Result<SimulationResult> {
        let wall = Stopwatch::start();
        let seed = self.scenario.scenario.seed;
        let duration_s = self.scenario.time.duration_s;
        let bbox = network_bounds_bbox(&self.network);
        let network = self.network.clone();
        let links = Arc::new(build_link_graph(&network));
        let link_count = links.link_count();
        let prefix = options.message_prefix.clone();

        self.update_status(|status| {
            status.state = SimRunState::Dispatching;
            status.message = format!("{prefix}planning demand");
        });

        // Plan every fleet; routes come later, in departure windows.
        let mut draft_queues: Vec<Vec<AgentDraft>> = Vec::with_capacity(self.fleets.len());
        let mut next_plan_id = self.context.first_free_id();
        for fleet_index in 0..self.fleets.len() {
            let fleet = &self.fleets[fleet_index];
            let slot = self.context.fleet_slot(&fleet.config.fleet_id, fleet_index);
            let span = crate::demand::planned_agent_span(&fleet.config, seed, slot);
            let ids = self
                .context
                .agent_ids(&fleet.config.fleet_id, span, &mut next_plan_id);
            let (mut drafts, ride_plan) = plan_fleet(
                &fleet.config,
                slot,
                &fleet.engine,
                bbox,
                &self.zones,
                seed,
                ids,
                self.context.math,
                0.0,
            )
            .with_context(|| format!("planning fleet '{}'", fleet.config.fleet_id))?;
            self.fleets[fleet_index].ride_plan = ride_plan;
            drafts.sort_by(|a, b| {
                b.depart_s
                    .total_cmp(&a.depart_s)
                    .then(b.agent_id.cmp(&a.agent_id))
            });
            draft_queues.push(drafts);
        }
        let planned_total: usize = draft_queues.iter().map(Vec::len).sum();

        let table_count = network.fleet_freeflow_mps.len();
        let mut sim = Sim {
            network: &network,
            links: &links,
            traffic: self.scenario.traffic.clone(),
            math: self.context.math,
            seed,
            warmup_s: self.scenario.time.warmup_s,
            fleet_table: Vec::new(),
            fleet_mode_bit: Vec::new(),
            fleet_emission: Vec::new(),
            cum_ff: Vec::new(),
            cum_tt: vec![Vec::new(); table_count],
            edge_zone_speed: Vec::new(),
            edge_closed: Vec::new(),
            has_zone_effects: false,
            caps: Vec::new(),
            junctions: JunctionRules::new(
                &network,
                self.context.reference.as_deref(),
                &self.scenario.traffic,
                seed,
            ),
            dynamics: vec![
                LinkDyn {
                    last_t: 0.0,
                    next_exit_t: 0.0,
                    serve_at: f64::INFINITY,
                    blocked_since: f64::NAN,
                    occupancy_pcu: 0.0,
                    factor: 1.0,
                    ratio: 0.0,
                    queue_head: NONE,
                    queue_tail: NONE,
                    queue_len: 0,
                    waiting_on: NONE,
                    has_waiters: false,
                    slowdown: 1.0,
                };
                link_count
            ],
            bins: vec![LinkBin::default(); link_count],
            bin_touched: Vec::new(),
            waiters: FxHashMap::default(),
            total_vehicle_s: vec![0.0; link_count],
            total_congested_s: vec![0.0; link_count],
            link_full_traversals: vec![0; link_count],
            slot_partial_diff: vec![0; network.edge_count() + 1],
            agents: Vec::new(),
            active: Vec::new(),
            events: EventQueue::new(),
            global_speed: 1.0,
            log: self.scenario.output.store_trajectories.then(Vec::new),
            candidates: Vec::new(),
            arrivals: Vec::new(),
            stranded: 0,
            stuck_releases: 0,
            processed_events: 0,
            link_exits: 0,
            max_active: 0,
            vehicle_m: 0.0,
            vehicle_s: 0.0,
            freeflow_s: 0.0,
            fleet_co2_g: Vec::new(),
            fleet_fuel_l: Vec::new(),
            fleet_vehicle_m: Vec::new(),
        };
        // Free-flow times along each chain, without zones. An edge that a
        // fleet cannot use counts no free-flow time.
        for speeds in &network.fleet_freeflow_mps {
            let mut cum = vec![0.0f32; network.edge_count()];
            for link in 0..link_count {
                let mut total = 0.0f32;
                for slot in links.link_first[link] as usize..links.link_first[link + 1] as usize {
                    let edge = links.link_edges[slot] as usize;
                    if speeds[edge] > 0.0 {
                        total += network.edge_length_m[edge] / speeds[edge];
                    }
                    cum[slot] = total;
                }
            }
            sim.cum_ff.push(cum);
        }
        let signal_offsets = signal_offsets(
            &network,
            self.context.reference.as_deref(),
            self.scenario.traffic.signal_cycle_s,
            seed,
        );
        apply_zones_to_links(
            &mut sim,
            &self.zones,
            self.scenario.traffic.background_load,
            &signal_offsets,
        );
        self.sync_fleet_tables(&mut sim);

        // Engines per speed table: with zone effects, with live travel
        // times, and with perturbed costs for alternative routes.
        let mut zone_engines: Vec<Option<Arc<PreparedRoutingEngine>>> = vec![None; table_count];
        let mut live_engines: Vec<Option<Arc<PreparedRoutingEngine>>> = vec![None; table_count];
        let mut live_basis: Vec<Option<Vec<f32>>> = vec![None; table_count];
        let mut alternative_engines: Vec<Option<Vec<Arc<PreparedRoutingEngine>>>> =
            vec![None; table_count];
        let mut zones_dirty = true;

        let mut plans: Vec<AgentPlan> = Vec::new();
        let mut plan_edges: Vec<Option<Arc<[u32]>>> = Vec::new();

        let frame_interval = self.scenario.output.frame_interval_s;
        let store_frames = self.scenario.output.store_frames;
        let bin_interval = self.scenario.output.edge_stats_interval_s;
        let reroute_interval = self.scenario.traffic.reroute_interval_s;
        let reroute_budget = (self.scenario.traffic.reroute_budget_per_s as f64 * reroute_interval)
            .round()
            .max(1.0) as usize;
        let aware_departures = self.scenario.traffic.congestion_aware_departures;
        let mut next_frame_t = 0.0f64;
        let mut bin_start_t = 0.0f64;
        let mut next_reroute_t = reroute_interval;
        let mut next_dispatch_t = 0.0f64;
        let mut link_intervals: Vec<LinkInterval> = Vec::new();
        let mut last_status_ms = 0u64;
        let mut force_reroute_check = false;

        self.update_status(|status| {
            status.state = SimRunState::Running;
            status.agents_total = planned_total as u32;
            status.message = format!("{prefix}running");
        });
        self.publish_queue_fleet_status(&sim);

        let total_seconds = duration_s.ceil() as i64;
        let mut second: i64 = 0;
        let mut cancelled = false;
        while second <= total_seconds {
            let t = second as f64;

            // Control commands; wait here while paused, and hand back to the
            // caller when its slice is used up.
            let mut published = false;
            loop {
                let commands: Vec<SimulationCommand> = {
                    let mut inbox = self.shared.commands.lock().expect("command lock");
                    std::mem::take(&mut *inbox)
                };
                published &= commands.is_empty();
                for command in commands {
                    let effect = self.apply_queue_command(
                        command,
                        t,
                        &mut sim,
                        &mut draft_queues,
                        &mut next_plan_id,
                        bbox,
                        seed,
                    );
                    if effect == CommandEffect::Dispatch {
                        next_dispatch_t = next_dispatch_t.min(t);
                    }
                    if effect == CommandEffect::Zones {
                        apply_zones_to_links(
                            &mut sim,
                            &self.zones,
                            self.scenario.traffic.background_load,
                            &signal_offsets,
                        );
                        self.sync_fleet_tables(&mut sim);
                        zones_dirty = true;
                        force_reroute_check = true;
                        next_dispatch_t = next_dispatch_t.min(t);
                    }
                }
                if self.shared.cancelled.load(Ordering::Relaxed) || !self.holds_at(t) {
                    break;
                }
                if !published {
                    published = true;
                    self.publish_queue_status(&sim, t, draft_queues.iter().map(Vec::len).sum());
                    self.publish_now(self.capture_queue_frame(&sim, t));
                }
                let wall_ms = wall.elapsed_ms();
                self.update_status(|status| status.wall_time_ms = wall_ms);
                turn().await;
            }
            if self.shared.cancelled.load(Ordering::Relaxed) {
                cancelled = true;
                break;
            }

            if zones_dirty {
                zones_dirty = false;
                for table in 0..table_count {
                    zone_engines[table] = None;
                    live_engines[table] = None;
                }
                if sim.has_zone_effects {
                    for (table, profile_id) in self.profile_order.iter().enumerate() {
                        if !self.fleets.iter().any(|fleet| fleet.speed_table == table) {
                            continue;
                        }
                        let mode_bit = self.profiles[profile_id].metrics().mode.access_bit();
                        zone_engines[table] =
                            Some(derived_engine(&self.profiles[profile_id], |edge| {
                                if sim.edge_closed[edge] & mode_bit != 0 {
                                    CLOSED_COST_FACTOR
                                } else {
                                    1.0 / sim.edge_zone_speed[edge].max(0.01) as f64
                                }
                            })?);
                    }
                }
            }

            // A zone change can close the way of agents that are under way.
            if force_reroute_check {
                force_reroute_check = false;
                for slot in 0..sim.active.len() {
                    let agent_index = sim.active[slot];
                    let agent = &sim.agents[agent_index as usize];
                    let mode_bit = sim.fleet_mode_bit[agent.fleet as usize];
                    let blocked = agent.route[agent.leg as usize + 1..]
                        .iter()
                        .any(|leg| sim.caps[leg.link as usize].closed_mask & mode_bit != 0);
                    if blocked && agent.flags & FLAG_FORCE_REROUTE == 0 {
                        let agent = &mut sim.agents[agent_index as usize];
                        let new_candidate = agent.flags & FLAG_REROUTE_CANDIDATE == 0;
                        agent.flags |= FLAG_FORCE_REROUTE | FLAG_REROUTE_CANDIDATE;
                        if new_candidate {
                            sim.candidates.push(agent_index);
                        }
                    }
                }
                next_reroute_t = t;
            }

            // Reroute agents in jams with one snapshot of the link times.
            if t + 1e-9 >= next_reroute_t {
                next_reroute_t = t + reroute_interval;
                let wants_live = aware_departures || !sim.candidates.is_empty();
                if wants_live {
                    self.reroute_round(
                        &mut sim,
                        t,
                        reroute_budget,
                        aware_departures,
                        &zone_engines,
                        &mut live_engines,
                        &mut live_basis,
                    )?;
                }
            }

            // Route the next departure window.
            if t + 1e-9 >= next_dispatch_t && draft_queues.iter().any(|queue| !queue.is_empty()) {
                let mut horizon_s = DISPATCH_HORIZON_S;
                if !aware_departures {
                    for candidate in [600.0, 1200.0, 2400.0, 3600.0] {
                        let ready: usize = draft_queues
                            .iter()
                            .map(|queue| {
                                queue.len()
                                    - queue.partition_point(|draft| draft.depart_s > t + horizon_s)
                            })
                            .sum();
                        if ready >= MIN_DISPATCH_BATCH {
                            break;
                        }
                        horizon_s = candidate;
                    }
                }
                let horizon_end_s = t + horizon_s;
                for fleet_index in 0..draft_queues.len() {
                    if self.shared.cancelled.load(Ordering::Relaxed) {
                        break;
                    }
                    let queue = &mut draft_queues[fleet_index];
                    let split = queue.partition_point(|draft| draft.depart_s > horizon_end_s);
                    if split == queue.len() {
                        continue;
                    }
                    let mut window = queue.split_off(split);
                    let fleet = &self.fleets[fleet_index];
                    let table = fleet.speed_table;
                    let behavior = &fleet.config.behavior;
                    let alternative_count = behavior.max_alternatives.saturating_sub(1).min(4);
                    if behavior.alternative_route_share > 0.0
                        && alternative_count > 0
                        && fleet.config.ride_hailing.is_none()
                        && alternative_engines[table].is_none()
                    {
                        alternative_engines[table] = Some(perturbed_engines(
                            &fleet.engine,
                            &links,
                            alternative_count,
                            self.scenario.traffic.route_perturbation,
                            seed ^ ((table as u64) << 20),
                            &self.context,
                        )?);
                    }
                    let alternatives: &[Arc<PreparedRoutingEngine>] =
                        if behavior.alternative_route_share > 0.0 {
                            alternative_engines[table].as_deref().unwrap_or(&[])
                        } else {
                            &[]
                        };
                    let engine = live_engines[table]
                        .as_ref()
                        .filter(|_| aware_departures)
                        .or(zone_engines[table].as_ref())
                        .unwrap_or(&fleet.engine);
                    let closed: Option<Vec<bool>> = sim.has_zone_effects.then(|| {
                        sim.edge_closed
                            .iter()
                            .map(|mask| mask & fleet.mode_bit != 0)
                            .collect()
                    });
                    let context = DispatchContext {
                        fleet: &fleet.config,
                        engine: engine.as_ref(),
                        alternatives,
                        closed_edges: closed.as_deref().filter(|closed| closed.contains(&true)),
                        links: &links,
                        zones: &self.zones,
                        network_bbox: bbox,
                        overrides: options.overrides.as_deref(),
                        keep_edges: options.collect_plans,
                    };
                    let mut routed = Vec::with_capacity(window.len());
                    let mut report = DispatchReport::default();
                    let mut batches = self.batches();
                    while routed.len() < window.len() {
                        let start = routed.len();
                        let end = batches.end(start, window.len());
                        let (batch, batch_report) =
                            route_drafts_fast(&context, &mut window[start..end]).with_context(
                                || format!("dispatching fleet '{}'", fleet.config.fleet_id),
                            )?;
                        routed.extend(batch);
                        merge_dispatch_report(&mut report, batch_report);
                        batches.done();
                        self.breathe().await;
                        if self.shared.cancelled.load(Ordering::Relaxed) {
                            // The rest of the window was never routed.
                            queue.extend(window.drain(routed.len()..));
                        }
                    }
                    merge_dispatch_report(&mut self.fleets[fleet_index].report, report);
                    let fleet = &self.fleets[fleet_index];
                    // Earliest departure first, so that agent ids rise with
                    // the departure time inside a window.
                    for (draft, routed) in window.into_iter().zip(routed).rev() {
                        let Some(RoutedDraft {
                            legs,
                            via_leg,
                            edges,
                        }) = routed
                        else {
                            continue;
                        };
                        let agent_index = sim.agents.len() as u32;
                        let mut flags = 0u8;
                        if fleet.config.behavior.obey_traffic_signals {
                            flags |= FLAG_OBEY_SIGNALS;
                        }
                        if fleet.config.behavior.no_collision {
                            flags |= FLAG_NO_COLLISION;
                        }
                        let depart_s = draft.depart_s;
                        sim.agents.push(QAgent {
                            ready_t: 0.0,
                            enter_t: 0.0,
                            route: legs,
                            leg: 0,
                            next_in_queue: NONE,
                            active_slot: NONE,
                            pcu: draft.pcu,
                            desired_mult: draft.mult,
                            max_speed_mps: draft.max_speed_mps,
                            overtake: draft.overtake,
                            leg_freeflow_s: 0.0,
                            fleet: fleet_index as u16,
                            flags,
                            status: ST_PENDING,
                            depart_s,
                            arrive_s: f64::NAN,
                            last_reroute_s: f64::NEG_INFINITY,
                            request_s: draft.request_s,
                            pickup_s: f64::NAN,
                            origin: draft.origin,
                            destination: draft.destination,
                            reroute_eagerness: if options.no_reroute_draws {
                                0.0
                            } else {
                                draft.reroute
                            },
                            jam_threshold: draft.jam,
                            reroute_cooldown_s: draft.cooldown,
                            freeflow_time_s: 0.0,
                            distance_m: 0.0,
                            reroutes: 0,
                            reroute_draws: 0,
                            vehicle_type: draft.vehicle_type,
                            via_leg,
                            plan_id: draft.agent_id,
                        });
                        if options.collect_plans {
                            plan_edges.push(edges);
                        }
                        if depart_s <= duration_s {
                            sim.events.push(depart_s.max(t), EV_DEPART, agent_index);
                        }
                    }
                }
                next_dispatch_t = if aware_departures {
                    t + DISPATCH_INTERVAL_S
                } else {
                    (horizon_end_s - DISPATCH_HORIZON_S).max(t + DISPATCH_INTERVAL_S)
                };
            }

            // The events of this second.
            if second < total_seconds {
                sim.run_bucket(second);
            }
            let t_end = ((second + 1) as f64).min(duration_s);
            for agent_index in std::mem::take(&mut sim.arrivals) {
                let agent = &sim.agents[agent_index as usize];
                let fleet = &mut self.fleets[agent.fleet as usize];
                fleet.arrived += 1;
                if agent.flags & FLAG_COUNTED != 0 {
                    let travel_time = agent.arrive_s - agent.depart_s;
                    fleet.travel_time_sum += travel_time;
                    fleet.distance_sum += agent.distance_m as f64;
                    fleet.delay_sum += (travel_time - agent.freeflow_time_s as f64).max(0.0);
                    fleet.counted_arrived += 1;
                }
            }

            // Frames.
            while t + 1e-9 >= next_frame_t {
                if store_frames {
                    let frame = self.capture_queue_frame(&sim, next_frame_t.min(t));
                    let mut live = self.shared.live.write().expect("live store lock");
                    live.frames.push(Arc::new(frame));
                    let frames_available = live.frames.len() as u32;
                    drop(live);
                    self.update_status(|status| status.frames_available = frames_available);
                }
                next_frame_t += frame_interval;
            }

            // Link statistics.
            if t_end + 1e-9 >= bin_start_t + bin_interval && second < total_seconds {
                let (edge_bin, link_interval) = flush_link_bins(
                    &mut sim,
                    bin_start_t,
                    t_end,
                    self.scenario.output.link_intervals,
                );
                if let Some(interval) = link_interval {
                    link_intervals.push(interval);
                }
                let mut live = self.shared.live.write().expect("live store lock");
                live.edge_bins.push(Arc::new(edge_bin));
                let bins_available = live.edge_bins.len() as u32;
                drop(live);
                self.update_status(|status| status.edge_bins_available = bins_available);
                bin_start_t = t_end;
            }

            // Status, about five times a second and at least each hour of
            // simulated time.
            let wall_ms = wall.elapsed_ms();
            if wall_ms >= last_status_ms + 200 || second % 3600 == 0 {
                last_status_ms = wall_ms;
                self.update_status(|status| status.wall_time_ms = wall_ms);
                self.publish_queue_status(&sim, t_end, draft_queues.iter().map(Vec::len).sum());
            }

            let arrived: u32 = self.fleets.iter().map(|fleet| fleet.arrived).sum();
            if self.scenario.time.stop_when_all_arrived
                && sim.active.is_empty()
                && draft_queues.iter().all(Vec::is_empty)
                && arrived + sim.stranded == sim.agents.len() as u32
                && second > 0
            {
                second += 1;
                break;
            }
            second += 1;
        }

        let final_t = (second as f64).min(duration_s);
        if final_t > bin_start_t + 1e-9 {
            let (edge_bin, link_interval) = flush_link_bins(
                &mut sim,
                bin_start_t,
                final_t,
                self.scenario.output.link_intervals,
            );
            if let Some(interval) = link_interval {
                link_intervals.push(interval);
            }
            let mut live = self.shared.live.write().expect("live store lock");
            live.edge_bins.push(Arc::new(edge_bin));
        }

        // Drafts whose departure window never came were never routed.
        let mut unrouted: Vec<(u16, AgentDraft)> = Vec::new();
        for (fleet_index, queue) in draft_queues.into_iter().enumerate() {
            self.fleets[fleet_index].report.requested += queue.len() as u32;
            unrouted.extend(queue.into_iter().map(|draft| (fleet_index as u16, draft)));
        }

        if options.collect_plans {
            for (agent, edges) in sim.agents.iter().zip(&plan_edges) {
                if let Some(edges) = edges {
                    plans.push(AgentPlan {
                        plan_id: agent.plan_id,
                        fleet: agent.fleet,
                        depart_s: agent.depart_s,
                        arrive_s: agent.arrive_s,
                        edges: edges.clone(),
                    });
                }
            }
        }
        self.last_plans = plans;

        // The last report during the run may be older than its end.
        self.publish_queue_fleet_status(&sim);
        if self.context.keep_agents {
            let under_way = sim.agents.iter().filter(|agent| agent.status != ST_PENDING);
            self.store_agents(
                under_way
                    .map(|agent| AgentRecord {
                        plan_id: agent.plan_id,
                        fleet: agent.fleet,
                        depart_s: agent.depart_s,
                        arrive_s: agent.arrive_s.is_finite().then_some(agent.arrive_s),
                        distance_m: agent.distance_m,
                        freeflow_time_s: agent.freeflow_time_s,
                    })
                    .collect(),
            );
        }
        let wall_ms = wall.elapsed_ms();
        let result =
            self.build_queue_result(&sim, unrouted, link_intervals, final_t, wall_ms, cancelled);

        let (frames_available, bins_available) = {
            let live = self.shared.live.read().expect("live store lock");
            (live.frames.len() as u32, live.edge_bins.len() as u32)
        };
        self.update_status(|status| {
            status.state = if cancelled {
                SimRunState::Cancelled
            } else {
                SimRunState::Completed
            };
            status.sim_time_s = final_t;
            status.agents_active = result.summary.agents_unfinished;
            status.agents_arrived = result.summary.agents_arrived;
            status.agents_pending = 0;
            status.frames_available = frames_available;
            status.edge_bins_available = bins_available;
            status.wall_time_ms = result.summary.wall_time_ms;
            status.message = format!(
                "{prefix}{}",
                if cancelled { "cancelled" } else { "completed" }
            );
        });
        Ok(result)
    }

    /// Speed table, mode and emission model of each fleet.
    fn sync_fleet_tables(&self, sim: &mut Sim<'_>) {
        sim.fleet_table = self.fleets.iter().map(|fleet| fleet.speed_table).collect();
        sim.fleet_mode_bit = self.fleets.iter().map(|fleet| fleet.mode_bit).collect();
        let emissions = self.scenario.output.emissions;
        sim.fleet_emission = self
            .fleets
            .iter()
            .map(|fleet| {
                emissions
                    .then(|| EmissionModel::for_mode(fleet.engine.metrics().mode))
                    .flatten()
            })
            .collect();
        sim.fleet_co2_g.resize(self.fleets.len(), 0.0);
        sim.fleet_fuel_l.resize(self.fleets.len(), 0.0);
        sim.fleet_vehicle_m.resize(self.fleets.len(), 0.0);
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_queue_command(
        &mut self,
        command: SimulationCommand,
        t: f64,
        sim: &mut Sim<'_>,
        draft_queues: &mut Vec<Vec<AgentDraft>>,
        next_plan_id: &mut u32,
        bbox: [f64; 4],
        seed: u64,
    ) -> CommandEffect {
        match command {
            SimulationCommand::Pause
            | SimulationCommand::Resume
            | SimulationCommand::Step { .. } => self.steer(&command, t, 1.0),
            SimulationCommand::Cancel => {
                self.shared.cancelled.store(true, Ordering::Relaxed);
            }
            SimulationCommand::SetGlobalSpeedFactor { factor } => {
                sim.global_speed = factor.clamp(0.05, 5.0);
            }
            SimulationCommand::AddZone { zone } => {
                self.zones
                    .retain(|existing| existing.zone_id != zone.zone_id);
                self.zones
                    .extend(prepare_zones(std::slice::from_ref(&zone)));
                self.scenario.zones.retain(|z| z.zone_id != zone.zone_id);
                self.scenario.zones.push(zone);
                return CommandEffect::Zones;
            }
            SimulationCommand::RemoveZone { zone_id } => {
                self.zones.retain(|zone| zone.zone_id != zone_id);
                self.scenario.zones.retain(|zone| zone.zone_id != zone_id);
                return CommandEffect::Zones;
            }
            SimulationCommand::SpawnFleet { fleet } => {
                let planned = make_fleet_runtime(fleet, &self.profiles, &self.profile_order)
                    .and_then(|mut runtime| {
                        let fleet_index = self.fleets.len() as u16;
                        let (mut drafts, ride_plan) = plan_fleet(
                            &runtime.config,
                            fleet_index,
                            &runtime.engine,
                            bbox,
                            &self.zones,
                            seed ^ (*next_plan_id as u64) << 17,
                            (*next_plan_id).into(),
                            self.context.math,
                            t,
                        )?;
                        *next_plan_id =
                            next_plan_id.saturating_add(crate::demand::planned_agent_span(
                                &runtime.config,
                                seed ^ (*next_plan_id as u64) << 17,
                                fleet_index,
                            ));
                        runtime.ride_plan = ride_plan;
                        drafts.sort_by(|a, b| {
                            b.depart_s
                                .total_cmp(&a.depart_s)
                                .then(b.agent_id.cmp(&a.agent_id))
                        });
                        Ok((runtime, drafts))
                    });
                match planned {
                    Ok((runtime, drafts)) => {
                        let added = drafts.len() as u32;
                        self.fleets.push(runtime);
                        draft_queues.push(drafts);
                        self.sync_fleet_tables(sim);
                        self.update_status(|status| status.agents_total += added);
                        return CommandEffect::Dispatch;
                    }
                    Err(error) => {
                        self.update_status(|status| {
                            status.message = format!("spawn_fleet rejected: {error:#}");
                        });
                    }
                }
            }
        }
        CommandEffect::None
    }

    /// Reroutes the candidates with live link costs, and refreshes the
    /// engines for congestion-aware departures.
    #[allow(clippy::too_many_arguments)]
    fn reroute_round(
        &mut self,
        sim: &mut Sim<'_>,
        t: f64,
        budget: usize,
        aware_departures: bool,
        zone_engines: &[Option<Arc<PreparedRoutingEngine>>],
        live_engines: &mut [Option<Arc<PreparedRoutingEngine>>],
        live_basis: &mut [Option<Vec<f32>>],
    ) -> Result<()> {
        struct Job {
            agent: u32,
            from_edge: u32,
            to_edge: u32,
            table: usize,
            mode_bit: u16,
            forced: bool,
            section_end: usize,
        }
        let mut candidates = std::mem::take(&mut sim.candidates);
        let mut jobs: Vec<Job> = Vec::new();
        for agent_index in candidates.drain(..) {
            let agent = &mut sim.agents[agent_index as usize];
            let forced = agent.flags & FLAG_FORCE_REROUTE != 0;
            agent.flags &= !(FLAG_REROUTE_CANDIDATE | FLAG_FORCE_REROUTE);
            if !matches!(agent.status, ST_RUNNING | ST_QUEUED) || jobs.len() >= budget {
                continue;
            }
            // A ride on the way to its pickup keeps the pickup.
            let section_end = if agent.via_leg != NONE && agent.leg < agent.via_leg {
                agent.via_leg as usize
            } else {
                agent.route.len()
            };
            if agent.leg as usize + 1 >= section_end {
                continue;
            }
            let current = agent.route[agent.leg as usize];
            let goal = agent.route[section_end - 1];
            let fleet = agent.fleet as usize;
            jobs.push(Job {
                agent: agent_index,
                from_edge: sim.links.link_edges[sim.links.slot(current.link, current.to)],
                to_edge: sim.links.link_edges[sim.links.slot(goal.link, goal.to)],
                table: sim.fleet_table[fleet],
                mode_bit: sim.fleet_mode_bit[fleet],
                forced,
                section_end,
            });
        }
        sim.candidates = candidates;

        let table_count = sim.cum_tt.len();
        let mut multipliers: Vec<Option<Vec<f32>>> = vec![None; table_count];
        for table in 0..table_count {
            let used = jobs.iter().any(|job| job.table == table)
                || (aware_departures && self.fleets.iter().any(|fleet| fleet.speed_table == table));
            if !used {
                continue;
            }
            let live = sim.live_multipliers(table, t);
            // A route that runs near its free-flow time stays: a search
            // is worth its cost only for a route that is clearly slowed.
            let cum = &sim.cum_tt[table];
            jobs.retain(|job| {
                if job.table != table || job.forced {
                    return true;
                }
                let agent = &sim.agents[job.agent as usize];
                let (mut free_s, mut live_s) = (0.0f32, 0.0f32);
                for leg in &agent.route[agent.leg as usize + 1..job.section_end] {
                    let base = sim.links.link_first[leg.link as usize] as usize;
                    let start = if leg.from > 0 {
                        cum[base + leg.from as usize - 1]
                    } else {
                        0.0
                    };
                    let time = cum[base + leg.to as usize] - start;
                    free_s += time;
                    live_s += time * live[leg.link as usize];
                }
                let keep = live_s > free_s * REROUTE_MIN_SLOWDOWN;
                if !keep {
                    sim.agents[job.agent as usize].last_reroute_s = t;
                }
                keep
            });
            let aware =
                aware_departures && self.fleets.iter().any(|fleet| fleet.speed_table == table);
            if !aware && !jobs.iter().any(|job| job.table == table) {
                continue;
            }
            let congested = live.iter().any(|factor| *factor > CONGESTED_MULTIPLIER);
            let forced = jobs.iter().any(|job| job.table == table && job.forced);
            if !congested && !forced {
                // Free flow everywhere: the routes in use are the best.
                live_engines[table] = None;
                live_basis[table] = None;
                jobs.retain(|job| job.table != table);
                continue;
            }
            // Link times close to those of the last round keep its engine.
            let unchanged = live_engines[table].is_some()
                && live_basis[table].as_ref().is_some_and(|basis| {
                    basis
                        .iter()
                        .zip(&live)
                        .all(|(old, new)| (old - new).abs() <= LIVE_TOLERANCE * old)
                });
            if unchanged {
                multipliers[table] = live_basis[table].clone();
                continue;
            }
            // A new engine costs a customization of the hierarchy. A few
            // agents wait for a round with more of them; each can become a
            // candidate again on its next link.
            let table_jobs = jobs.iter().filter(|job| job.table == table).count();
            if !aware && !forced && table_jobs < MIN_REROUTE_JOBS {
                jobs.retain(|job| job.table != table);
                continue;
            }
            let profile_id = &self.profile_order[table];
            let mode_bit = self.profiles[profile_id].metrics().mode.access_bit();
            live_engines[table] = Some(derived_engine(&self.profiles[profile_id], |edge| {
                if sim.edge_closed[edge] & mode_bit != 0 {
                    CLOSED_COST_FACTOR
                } else {
                    live[sim.links.edge_link[edge] as usize] as f64
                        / sim.edge_zone_speed[edge].max(0.01) as f64
                }
            })?);
            live_basis[table] = Some(live.clone());
            multipliers[table] = Some(live);
        }
        if jobs.is_empty() {
            return Ok(());
        }

        let engines: Vec<Option<&PreparedRoutingEngine>> = (0..table_count)
            .map(|table| {
                live_engines[table]
                    .as_deref()
                    .or(zone_engines[table].as_deref())
            })
            .collect();
        let edge_closed = &sim.edge_closed;
        let new_paths: Vec<Option<Vec<u32>>> = par_map(&jobs, |job| {
            let engine = engines[job.table]?;
            let path = engine
                .edge_path_between_edges(job.from_edge, job.to_edge)
                .ok()
                .flatten()?;
            (!path[1..]
                .iter()
                .any(|edge| edge_closed[*edge as usize] & job.mode_bit != 0))
            .then_some(path)
        });

        for (job, new_path) in jobs.into_iter().zip(new_paths) {
            let agent = &sim.agents[job.agent as usize];
            let position = agent.leg as usize;
            let Some(new_path) = new_path else {
                sim.agents[job.agent as usize].last_reroute_s = t;
                continue;
            };
            let (new_legs, _) = sim.links.legs_of(&new_path[1..], None);
            if new_legs.is_empty() {
                continue;
            }
            if !job.forced {
                // Keep the old route unless the new one is clearly faster.
                let live = multipliers[job.table].as_ref().expect("multipliers built");
                let cum = &sim.cum_tt[job.table];
                let cost = |legs: &[Leg]| -> f32 {
                    legs.iter()
                        .map(|leg| {
                            let base = sim.links.link_first[leg.link as usize] as usize;
                            let start = if leg.from > 0 {
                                cum[base + leg.from as usize - 1]
                            } else {
                                0.0
                            };
                            (cum[base + leg.to as usize] - start) * live[leg.link as usize]
                        })
                        .sum()
                };
                let old_cost = cost(&agent.route[position + 1..job.section_end]);
                if cost(&new_legs) >= old_cost * REROUTE_GAIN {
                    sim.agents[job.agent as usize].last_reroute_s = t;
                    continue;
                }
            }
            let agent = &mut sim.agents[job.agent as usize];
            let tail: Vec<Leg> = agent.route[job.section_end..].to_vec();
            agent.route.truncate(position + 1);
            agent.route.extend_from_slice(&new_legs);
            if !tail.is_empty() {
                agent.via_leg = agent.route.len() as u32;
                agent.route.extend_from_slice(&tail);
            }
            agent.reroutes += 1;
            agent.last_reroute_s = t;
            let fleet = agent.fleet as usize;
            let queued_on = (agent.status == ST_QUEUED).then_some(agent.route[position].link);
            self.fleets[fleet].reroutes += 1;
            if let Some(link) = queued_on
                && sim.dynamics[link as usize].queue_head == job.agent
            {
                // The head of a queue now waits for another link.
                sim.dynamics[link as usize].blocked_since = f64::NAN;
                sim.dynamics[link as usize].waiting_on = NONE;
                sim.schedule_serve(link as usize, t);
            }
        }
        Ok(())
    }

    fn capture_queue_frame(&self, sim: &Sim<'_>, t: f64) -> Frame {
        let cap = self.scenario.output.frame_max_agents.max(1) as usize;
        let stride = sim.active.len().div_ceil(cap).max(1);
        let count = sim.active.len().div_ceil(stride);
        let mut frame = Frame {
            t,
            active_total: sim.active.len() as u32,
            agent_id: Vec::with_capacity(count),
            fleet: Vec::with_capacity(count),
            edge: Vec::with_capacity(count),
            fraction: Vec::with_capacity(count),
            speed_mps: Vec::with_capacity(count),
        };
        for &agent_index in sim.active.iter().step_by(stride) {
            let agent = &sim.agents[agent_index as usize];
            let (edge, fraction, speed) = sim.position(agent, t);
            frame.agent_id.push(agent_index);
            frame.fleet.push(agent.fleet);
            frame.edge.push(edge);
            frame.fraction.push(fraction);
            frame.speed_mps.push(speed);
        }
        frame
    }

    fn publish_queue_status(&self, sim: &Sim<'_>, t: f64, unrouted: usize) {
        let arrived: u32 = self.fleets.iter().map(|fleet| fleet.arrived).sum();
        let active = sim.active.len() as u32;
        let pending = sim.agents.len() as u32 - arrived - active - sim.stranded + unrouted as u32;
        self.update_status(|status| {
            status.sim_time_s = t;
            status.agents_active = active;
            status.agents_pending = pending;
            status.agents_arrived = arrived;
            status.global_speed_factor = sim.global_speed;
        });
        self.publish_queue_fleet_status(sim);
    }

    fn publish_queue_fleet_status(&self, sim: &Sim<'_>) {
        let mut per_fleet_active = vec![0u32; self.fleets.len()];
        for &agent_index in &sim.active {
            per_fleet_active[sim.agents[agent_index as usize].fleet as usize] += 1;
        }
        let fleets: Vec<FleetStatus> = self
            .fleets
            .iter()
            .enumerate()
            .map(|(index, fleet)| FleetStatus {
                fleet_id: fleet.config.fleet_id.clone(),
                mode: fleet.mode_name.clone(),
                profile_id: fleet.config.profile_id.clone(),
                requested: fleet.report.requested,
                dispatched: fleet.report.dispatched,
                dispatch_failed: fleet.report.failed,
                active: per_fleet_active[index],
                arrived: fleet.arrived,
                reroutes: fleet.reroutes,
            })
            .collect();
        self.update_status(|status| status.fleets = fleets);
    }

    #[allow(clippy::too_many_arguments)]
    fn build_queue_result(
        &self,
        sim: &Sim<'_>,
        unrouted: Vec<(u16, AgentDraft)>,
        link_intervals: Vec<LinkInterval>,
        final_t: f64,
        wall_time_ms: u64,
        cancelled: bool,
    ) -> SimulationResult {
        let links = sim.links;
        let network = sim.network;

        // Per-edge usage from the link totals.
        let mut edge_usage = Vec::new();
        for link in 0..links.link_count() {
            let (start, end) = (
                links.link_first[link] as usize,
                links.link_first[link + 1] as usize,
            );
            let full = sim.link_full_traversals[link];
            let length = links.link_length_m[link].max(1e-3);
            let mut partial = 0i32;
            for slot in start..end {
                partial += sim.slot_partial_diff[slot];
                let traversals = full + partial.max(0) as u32;
                let edge = links.link_edges[slot] as usize;
                let share = network.edge_length_m[edge] / length;
                let vehicle_seconds = sim.total_vehicle_s[link] * share;
                if traversals == 0 && vehicle_seconds <= 0.0 {
                    continue;
                }
                edge_usage.push(EdgeUsage {
                    edge: edge as u32,
                    traversals,
                    vehicle_seconds,
                    congested_seconds: sim.total_congested_s[link],
                });
            }
        }
        edge_usage.sort_by_key(|usage| usage.edge);

        let mut fleet_summaries = Vec::with_capacity(self.fleets.len());
        for (fleet_index, fleet) in self.fleets.iter().enumerate() {
            let counted = fleet.counted_arrived as f64;
            let of_fleet = || {
                sim.agents.iter().filter(move |agent| {
                    agent.fleet as usize == fleet_index && agent.status != ST_PENDING
                })
            };
            let vehicle_types = fleet
                .config
                .vehicle_types
                .iter()
                .enumerate()
                .map(|(type_index, vehicle_type)| {
                    let mut summary = VehicleTypeSummary {
                        type_id: vehicle_type.type_id.clone(),
                        dispatched: 0,
                        arrived: 0,
                        mean_travel_time_s: None,
                        mean_distance_m: None,
                    };
                    let (mut time_sum, mut distance_sum) = (0.0, 0.0);
                    for agent in of_fleet().filter(|a| a.vehicle_type as usize == type_index) {
                        summary.dispatched += 1;
                        if agent.status == ST_ARRIVED {
                            summary.arrived += 1;
                            time_sum += agent.arrive_s - agent.depart_s;
                            distance_sum += f64::from(agent.distance_m);
                        }
                    }
                    if summary.arrived > 0 {
                        summary.mean_travel_time_s = Some(time_sum / f64::from(summary.arrived));
                        summary.mean_distance_m = Some(distance_sum / f64::from(summary.arrived));
                    }
                    summary
                })
                .collect();
            let ride_hailing = fleet.ride_plan.as_ref().map(|plan| {
                let served = plan.requests - plan.unserved - plan.priced_out;
                let waits = of_fleet()
                    .filter(|agent| !agent.request_s.is_nan() && !agent.pickup_s.is_nan())
                    .map(|agent| agent.pickup_s - agent.request_s)
                    .collect::<Vec<_>>();
                let mean = |sum: f64, count: usize| (count > 0).then(|| sum / count as f64);
                RideHailingSummary {
                    requests: plan.requests,
                    vehicles: plan.vehicles,
                    served,
                    unserved: plan.unserved,
                    priced_out: plan.priced_out,
                    picked_up: waits.len() as u32,
                    completed: of_fleet()
                        .filter(|agent| agent.status == ST_ARRIVED)
                        .count() as u32,
                    mean_planned_wait_s: mean(plan.planned_wait_sum_s, served as usize),
                    mean_wait_s: mean(waits.iter().sum(), waits.len()),
                    mean_surge_multiplier: mean(plan.surge_sum, served as usize),
                    surge_periods: plan.surge_periods.clone(),
                }
            });
            fleet_summaries.push(FleetSummary {
                fleet_id: fleet.config.fleet_id.clone(),
                profile_id: fleet.config.profile_id.clone(),
                mode: fleet.mode_name.clone(),
                requested: fleet.report.requested,
                dispatched: fleet.report.dispatched,
                dispatch_failed: fleet.report.failed,
                dispatch_errors: fleet.report.sample_errors.clone(),
                arrived: fleet.arrived,
                reroutes: fleet.reroutes,
                mean_travel_time_s: (counted > 0.0).then(|| fleet.travel_time_sum / counted),
                mean_distance_m: (counted > 0.0).then(|| fleet.distance_sum / counted),
                mean_delay_s: (counted > 0.0).then(|| fleet.delay_sum / counted),
                vehicle_types,
                ride_hailing,
            });
        }

        let arrived_total: u32 = self.fleets.iter().map(|fleet| fleet.arrived).sum();
        let dispatch_failed: u32 = self.fleets.iter().map(|fleet| fleet.report.failed).sum();
        let never_departed = sim
            .agents
            .iter()
            .filter(|agent| agent.status == ST_PENDING)
            .count() as u32
            + unrouted.len() as u32;

        let trajectories = sim.log.as_ref().map(|log| {
            // Group the log by agent; it is already in time order.
            let mut first = vec![0u32; sim.agents.len() + 1];
            for record in log {
                first[record.agent as usize + 1] += 1;
            }
            for index in 1..first.len() {
                first[index] += first[index - 1];
            }
            let mut cursor = first.clone();
            let mut sorted = vec![0u32; log.len()];
            for (index, record) in log.iter().enumerate() {
                sorted[cursor[record.agent as usize] as usize] = index as u32;
                cursor[record.agent as usize] += 1;
            }
            let mut trajectories = Vec::new();
            for (agent_index, agent) in sim.agents.iter().enumerate() {
                let records = &sorted[first[agent_index] as usize..first[agent_index + 1] as usize];
                if records.is_empty() {
                    continue;
                }
                let cum = &sim.cum_tt[sim.fleet_table[agent.fleet as usize]];
                let mut edges = Vec::new();
                let mut enter_s = Vec::new();
                for (position, &record_index) in records.iter().enumerate() {
                    let record = &log[record_index as usize];
                    let base = links.link_first[record.link as usize] as usize;
                    let (from, to) = (base + record.from as usize, base + record.to as usize);
                    // Time on the leg: up to the next record, the arrival,
                    // or the end of the run.
                    let end_t = match records.get(position + 1) {
                        Some(&next) => log[next as usize].t as f64,
                        None if agent.arrive_s.is_finite() => agent.arrive_s,
                        None => final_t.max(record.t as f64),
                    };
                    let start = if from > base { cum[from - 1] } else { 0.0 };
                    let span = (cum[to] - start).max(1e-6);
                    let duration = (end_t - record.t as f64).max(0.0) as f32;
                    for slot in from..=to {
                        let before = if slot > base { cum[slot - 1] } else { 0.0 };
                        edges.push(links.link_edges[slot]);
                        enter_s.push(record.t + duration * ((before - start) / span));
                    }
                }
                let fleet = &self.fleets[agent.fleet as usize];
                trajectories.push(AgentTrajectory {
                    agent_id: agent_index as u32,
                    fleet: agent.fleet,
                    fleet_id: fleet.config.fleet_id.clone(),
                    depart_s: agent.depart_s,
                    arrive_s: agent.arrive_s.is_finite().then_some(agent.arrive_s),
                    origin: agent.origin,
                    destination: agent.destination,
                    edges,
                    enter_s,
                    distance_m: agent.distance_m,
                    freeflow_time_s: agent.freeflow_time_s,
                    reroutes: agent.reroutes,
                    vehicle_type: fleet
                        .config
                        .vehicle_types
                        .get(agent.vehicle_type as usize)
                        .map(|vehicle_type| vehicle_type.type_id.clone()),
                    request_s: (!agent.request_s.is_nan()).then_some(agent.request_s),
                    pickup_s: (!agent.request_s.is_nan() && !agent.pickup_s.is_nan())
                        .then_some(agent.pickup_s),
                });
            }
            trajectories
        });

        let (frames, edge_bins) = {
            let live = self.shared.live.read().expect("live store lock");
            (live.frames.clone(), live.edge_bins.clone())
        };
        let total_reroutes: u64 = self.fleets.iter().map(|fleet| fleet.reroutes).sum();
        let unfinished = sim.active.len() as u32 + sim.stranded;
        let emissions = self.scenario.output.emissions.then(|| EmissionSummary {
            model: EmissionModel::NAME.to_string(),
            co2_kg: sim.fleet_co2_g.iter().sum::<f64>() / 1000.0,
            fuel_l: sim.fleet_fuel_l.iter().sum(),
            fleets: self
                .fleets
                .iter()
                .enumerate()
                .map(|(index, fleet)| FleetEmissions {
                    fleet_id: fleet.config.fleet_id.clone(),
                    vehicle_km: sim.fleet_vehicle_m[index] / 1000.0,
                    co2_kg: sim.fleet_co2_g[index] / 1000.0,
                    fuel_l: sim.fleet_fuel_l[index],
                })
                .collect(),
        });
        SimulationResult {
            scenario: self.scenario.clone(),
            summary: SimulationSummary {
                simulated_s: final_t,
                wall_time_ms,
                cancelled,
                agents_total: sim.agents.len() as u32 + unrouted.len() as u32,
                agents_arrived: arrived_total,
                agents_unfinished: unfinished,
                agents_never_departed: never_departed,
                dispatch_failed,
                total_reroutes,
            },
            fleets: fleet_summaries,
            trajectories,
            frames,
            edge_bins,
            edge_usage,
            network: Some(NetworkTotals {
                engine: "queue".to_string(),
                links: links.link_count() as u32,
                vehicle_km: sim.vehicle_m / 1000.0,
                vehicle_hours: sim.vehicle_s / 3600.0,
                delay_hours: (sim.vehicle_s - sim.freeflow_s).max(0.0) / 3600.0,
                mean_speed_kph: if sim.vehicle_s > 0.0 {
                    sim.vehicle_m / sim.vehicle_s * 3.6
                } else {
                    0.0
                },
                link_traversals: sim.link_exits,
                events: sim.processed_events,
                max_active: sim.max_active,
                stuck_releases: sim.stuck_releases,
                stranded: sim.stranded,
            }),
            link_intervals: self
                .scenario
                .output
                .link_intervals
                .then(|| LinkIntervals::new(links, network, link_intervals)),
            emissions,
            assignment: None,
        }
    }
}

/// Zone effects per edge, folded into the capacities of the links and the
/// travel times along the chains.
fn apply_zones_to_links(
    sim: &mut Sim<'_>,
    zones: &[PreparedZone],
    global_background: f64,
    signal_offsets: &[f32],
) {
    let network = sim.network;
    let links = sim.links;
    let edge_count = network.edge_count();
    let mut edge_capacity = vec![1.0f32; edge_count];
    let mut edge_load = vec![global_background.clamp(0.0, 1.0) as f32; edge_count];
    sim.edge_zone_speed = vec![1.0; edge_count];
    sim.edge_closed = vec![0; edge_count];
    sim.has_zone_effects = false;
    let effective = zones.iter().any(|zone| {
        !matches!(
            zone.effect,
            crate::scenario::ZoneEffect::Spawn { .. } | crate::scenario::ZoneEffect::Attract { .. }
        )
    });
    if effective {
        for edge in 0..edge_count {
            let (lon, lat) = network.edge_midpoint(edge);
            let effects = effects_at(zones, lon, lat);
            sim.edge_zone_speed[edge] = effects.speed_factor;
            edge_capacity[edge] = effects.capacity_factor.max(0.01);
            edge_load[edge] =
                (effects.background_load as f64 + global_background).clamp(0.0, 1.0) as f32;
            sim.edge_closed[edge] = effects.closed_mode_mask;
            if effects.speed_factor != 1.0 || effects.closed_mode_mask != 0 {
                sim.has_zone_effects = true;
            }
        }
    }
    sim.caps = (0..links.link_count())
        .map(|link| {
            let mut storage = 0.0f32;
            let mut flow = f32::INFINITY;
            let mut background = 0.0f32;
            let mut closed = 0u16;
            for &edge in links.edges(link as u32) {
                let edge = edge as usize;
                let edge_storage = network.edge_storage_pcu[edge] * edge_capacity[edge];
                storage += edge_storage;
                flow = flow.min(network.edge_flow_pcu_s[edge] * edge_capacity[edge]);
                background += edge_load[edge] * edge_storage;
                closed |= sim.edge_closed[edge];
            }
            let last_edge = links.last_edge(link as u32) as usize;
            LinkCap {
                storage_pcu: storage,
                headway_s_per_pcu: 1.0 / flow.max(1e-3),
                background_pcu: background,
                signal_offset_s: if network.edge_signal[last_edge] {
                    signal_offsets[last_edge]
                } else {
                    f32::NAN
                },
                closed_mask: closed,
            }
        })
        .collect();
    for (table, speeds) in network.fleet_freeflow_mps.iter().enumerate() {
        let mut cum = vec![0.0f32; edge_count];
        for link in 0..links.link_count() {
            let mut total = 0.0f32;
            for slot in links.link_first[link] as usize..links.link_first[link + 1] as usize {
                let edge = links.link_edges[slot] as usize;
                // An edge that the fleet cannot use is crossed at 1 m/s.
                total += if speeds[edge] > 0.0 {
                    network.edge_length_m[edge] / (speeds[edge] * sim.edge_zone_speed[edge])
                } else {
                    network.edge_length_m[edge]
                };
                cum[slot] = total;
            }
        }
        sim.cum_tt[table] = cum;
    }
    for link in 0..links.link_count() {
        if sim.dynamics[link].occupancy_pcu > 0.0 || sim.caps[link].background_pcu > 0.0 {
            sim.update_factor(link);
        }
    }
}

/// Closes the statistics interval `[start_s, end_s)`.
fn flush_link_bins(
    sim: &mut Sim<'_>,
    start_s: f64,
    end_s: f64,
    with_links: bool,
) -> (EdgeBin, Option<LinkInterval>) {
    let links = sim.links;
    let network = sim.network;
    let length_s = (end_s - start_s).max(1e-6);
    let counted = end_s > sim.warmup_s;
    let mut touched = std::mem::take(&mut sim.bin_touched);
    touched.sort_unstable();
    let mut stats: Vec<EdgeBinStat> = Vec::new();
    let mut interval = with_links.then(|| LinkInterval::new(start_s, end_s, touched.len()));
    for &link in &touched {
        let link = link as usize;
        sim.integrate(link, end_s);
        let bin = std::mem::take(&mut sim.bins[link]);
        if sim.dynamics[link].occupancy_pcu > 0.0 {
            sim.bins[link].touched = true;
            sim.bin_touched.push(link as u32);
        }
        if !counted || (bin.entered == 0 && bin.exited == 0 && bin.occupancy_integral <= 0.0) {
            continue;
        }
        sim.total_vehicle_s[link] += bin.occupancy_integral as f32;
        sim.total_congested_s[link] += bin.congested_s as f32;
        let mean_occupancy = (bin.occupancy_integral / length_s) as f32;
        let mean_factor = if bin.occupied_s > 0.0 {
            (bin.factor_integral / bin.occupied_s) as f32
        } else {
            1.0
        };
        let length = links.link_length_m[link].max(1e-3);
        let background = sim.caps[link].background_pcu;
        for &edge in links.edges(link as u32) {
            let share = network.edge_length_m[edge as usize] / length;
            stats.push(EdgeBinStat {
                edge,
                mean_occupancy_pcu: (mean_occupancy + background) * share,
                mean_speed_factor: mean_factor,
                entered: bin.entered,
            });
        }
        if let Some(interval) = interval.as_mut() {
            interval.link.push(link as u32);
            interval.entered.push(bin.entered);
            interval.exited.push(bin.exited);
            interval.mean_occupancy_pcu.push(mean_occupancy);
            interval.mean_travel_time_s.push(if bin.exited > 0 {
                (bin.travel_time_sum_s / bin.exited as f64) as f32
            } else {
                0.0
            });
            interval.max_queue.push(bin.max_queue);
            interval.co2_g.push(bin.co2_g as f32);
        }
    }
    stats.sort_by_key(|stat| stat.edge);
    (
        EdgeBin {
            start_s,
            end_s,
            stats,
        },
        interval,
    )
}
