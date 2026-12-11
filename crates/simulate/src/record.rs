//! What a comparison keeps of one run: totals, agents and edges, without
//! trajectories and frames. Equal runs give equal records.

use serde::{Deserialize, Serialize};

use crate::context::AgentRecord;
use crate::emissions::EmissionSummary;
use crate::engine::AssignmentReport;
use crate::link_stats::NetworkTotals;
use crate::network::SimNetwork;
use crate::output::{FleetSummary, SimulationResult};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RunFigures {
    pub simulated_s: f64,
    pub agents_total: u32,
    pub agents_arrived: u32,
    pub agents_unfinished: u32,
    pub agents_never_departed: u32,
    pub dispatch_failed: u32,
    pub total_reroutes: u64,
    pub vehicle_km: f64,
    pub vehicle_hours: f64,
    /// Travel time above free flow: of all traffic with the queue engine, of
    /// the agents that arrived with the tick engine.
    pub delay_hours: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub co2_kg: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fuel_l: Option<f64>,
}

/// One column per value; row `i` of each column belongs to one agent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct AgentColumns {
    pub agent_id: Vec<u32>,
    /// Position in `fleets` of the record.
    pub fleet: Vec<u16>,
    pub depart_s: Vec<f64>,
    /// `null` for an agent that did not arrive.
    pub travel_time_s: Vec<Option<f64>>,
    pub delay_s: Vec<Option<f64>>,
    pub distance_m: Vec<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EdgeColumns {
    pub edge_id: Vec<u32>,
    pub traversals: Vec<u32>,
    pub mean_time_s: Vec<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunRecord {
    pub seed: u64,
    pub figures: RunFigures,
    pub fleets: Vec<FleetSummary>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub network: Option<NetworkTotals>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emissions: Option<EmissionSummary>,
    /// Without the wall times, which differ between equal runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assignment: Option<AssignmentReport>,
    pub agents: AgentColumns,
    pub edges: EdgeColumns,
}

/// Milliseconds and millimetres are enough for a comparison.
fn rounded(value: f64) -> f64 {
    (value * 1000.0).round() / 1000.0
}

impl RunRecord {
    /// `agents` come from [`crate::SimulationHandle::take_agents`].
    pub fn new(result: &SimulationResult, agents: &[AgentRecord], network: &SimNetwork) -> Self {
        let travel_s = |agent: &AgentRecord| agent.arrive_s.map(|arrive| arrive - agent.depart_s);
        let delay_s =
            |agent: &AgentRecord| Some(travel_s(agent)? - f64::from(agent.freeflow_time_s));
        let (vehicle_km, vehicle_hours, delay_hours) = match &result.network {
            Some(totals) => (totals.vehicle_km, totals.vehicle_hours, totals.delay_hours),
            None => {
                let usage = &result.edge_usage;
                let length = |edge: u32| f64::from(network.edge_length_m[edge as usize]);
                let metres = usage
                    .iter()
                    .map(|edge| f64::from(edge.traversals) * length(edge.edge));
                let seconds = usage.iter().map(|edge| f64::from(edge.vehicle_seconds));
                let delay = agents.iter().filter_map(delay_s);
                (
                    metres.sum::<f64>() / 1000.0,
                    seconds.sum::<f64>() / 3600.0,
                    delay.map(|delay| delay.max(0.0)).sum::<f64>() / 3600.0,
                )
            }
        };
        let summary = &result.summary;
        let mut assignment = result.assignment.clone();
        for iteration in assignment.iter_mut().flat_map(|a| &mut a.iterations) {
            iteration.wall_time_ms = 0;
        }
        Self {
            seed: result.scenario.scenario.seed,
            figures: RunFigures {
                simulated_s: summary.simulated_s,
                agents_total: summary.agents_total,
                agents_arrived: summary.agents_arrived,
                agents_unfinished: summary.agents_unfinished,
                agents_never_departed: summary.agents_never_departed,
                dispatch_failed: summary.dispatch_failed,
                total_reroutes: summary.total_reroutes,
                vehicle_km,
                vehicle_hours,
                delay_hours,
                co2_kg: result.emissions.as_ref().map(|found| found.co2_kg),
                fuel_l: result.emissions.as_ref().map(|found| found.fuel_l),
            },
            fleets: result.fleets.clone(),
            network: result.network.clone(),
            emissions: result.emissions.clone(),
            assignment,
            agents: AgentColumns {
                agent_id: agents.iter().map(|agent| agent.plan_id).collect(),
                fleet: agents.iter().map(|agent| agent.fleet).collect(),
                depart_s: agents.iter().map(|a| rounded(a.depart_s)).collect(),
                travel_time_s: agents.iter().map(|a| travel_s(a).map(rounded)).collect(),
                delay_s: agents.iter().map(|a| delay_s(a).map(rounded)).collect(),
                distance_m: agents
                    .iter()
                    .map(|agent| rounded(f64::from(agent.distance_m)))
                    .collect(),
            },
            edges: EdgeColumns {
                edge_id: result.edge_usage.iter().map(|usage| usage.edge).collect(),
                traversals: result.edge_usage.iter().map(|u| u.traversals).collect(),
                mean_time_s: result
                    .edge_usage
                    .iter()
                    .map(|usage| {
                        let count = f64::from(usage.traversals.max(1));
                        rounded(f64::from(usage.vehicle_seconds) / count)
                    })
                    .collect(),
            },
        }
    }
}
