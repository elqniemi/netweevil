//! What a run takes over from outside its scenario document: the baseline
//! that it is compared with, and what it keeps about its agents.

use std::collections::BTreeMap;
use std::sync::Arc;

use crate::math::Math;

/// Identities of a baseline run. A run on a changed network numbers its links
/// in another way, and a run with another fleet numbers its agents in another
/// way. With the reference of the baseline, the same link and the same agent
/// draw the same random numbers in both runs, so that a difference between
/// the results comes from the change and not from the draws.
#[derive(Debug, Clone, Default)]
pub struct SimulationReference {
    /// Link of each edge. Empty for the tick engine, which has no links.
    pub(crate) edge_link: Vec<u32>,
    pub(crate) edge_signal: Vec<bool>,
    /// First agent id, number of agents and position of each fleet.
    pub(crate) fleets: BTreeMap<String, (u32, u32, u16)>,
    /// Ids below this one belong to the baseline.
    pub(crate) agents: u32,
}

/// One agent of a run, for matching runs by agent.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AgentRecord {
    /// Id in the demand plan: equal in all runs of the same demand.
    pub plan_id: u32,
    /// Position of the fleet in the scenario.
    pub fleet: u16,
    pub depart_s: f64,
    /// `None` when the agent was under way at the end of the run.
    pub arrive_s: Option<f64>,
    pub distance_m: f32,
    pub freeflow_time_s: f32,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct RunContext {
    pub(crate) reference: Option<Arc<SimulationReference>>,
    pub(crate) keep_agents: bool,
    pub(crate) math: Math,
}

/// Ids of the agents of one fleet: `first` and the ids after it, and from
/// agent number `split` on `rest` and the ids after it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct AgentIds {
    pub(crate) first: u32,
    split: u32,
    rest: u32,
}

impl From<u32> for AgentIds {
    fn from(first: u32) -> Self {
        Self {
            first,
            split: u32::MAX,
            rest: 0,
        }
    }
}

impl AgentIds {
    pub(crate) fn id(self, index: u32) -> u32 {
        if index < self.split {
            self.first + index
        } else {
            self.rest + (index - self.split)
        }
    }
}

impl RunContext {
    pub(crate) fn first_free_id(&self) -> u32 {
        self.reference
            .as_ref()
            .map_or(0, |reference| reference.agents)
    }

    /// The number that the draws of a fleet depend on: its position in the
    /// scenario, or the one that it has in the baseline.
    pub(crate) fn fleet_slot(&self, fleet_id: &str, index: usize) -> u16 {
        let Some(reference) = &self.reference else {
            return index as u16;
        };
        match reference.fleets.get(fleet_id) {
            Some(&(_, _, slot)) => slot,
            None => {
                let known = reference.fleets.values().map(|fleet| fleet.2 + 1);
                known.max().unwrap_or(0) + index as u16
            }
        }
    }

    /// The ids for `span` agents of a fleet. `next` is the next free id.
    pub(crate) fn agent_ids(&self, fleet_id: &str, span: u32, next: &mut u32) -> AgentIds {
        let known = self
            .reference
            .as_ref()
            .and_then(|reference| reference.fleets.get(fleet_id));
        match known {
            Some(&(first, count, _)) => {
                let ids = AgentIds {
                    first,
                    split: count,
                    rest: *next,
                };
                *next = next.saturating_add(span.saturating_sub(count));
                ids
            }
            None => {
                let first = *next;
                *next = next.saturating_add(span);
                first.into()
            }
        }
    }
}
