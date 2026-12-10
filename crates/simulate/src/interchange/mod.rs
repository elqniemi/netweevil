//! Exchange of networks, demand and results with MATSim, SUMO and tables.
//!
//! Every function works on text or on a reader or writer that the caller
//! opens. Link and edge ids in the files are the directed edge ids of the
//! dataset, so a file that this module wrote can be read back against the
//! same dataset.

mod matsim;
mod sumo;
mod tables;
mod utm;
mod xml;

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::network::SimNetwork;
use crate::output::AgentTrajectory;
use crate::scenario::TripSpec;

pub use matsim::{
    MatsimLink, MatsimNetwork, MatsimNode, matsim_network_xml, matsim_plans_xml,
    parse_matsim_events, parse_matsim_network, parse_matsim_plans, write_matsim_events,
};
pub use sumo::{
    parse_sumo_demand, parse_sumo_edge_data, sumo_edge_data_xml, sumo_edges_xml, sumo_fcd_xml,
    sumo_nodes_xml, sumo_routes_xml, sumo_trips_xml,
};
pub use tables::{
    link_counts_to_csv, od_matrix_from_csv, od_matrix_to_csv, parse_link_counts_csv,
    parse_trips_csv, trajectories_to_csv, trips_to_csv,
};
pub use utm::{CoordSystem, Utm};

/// A trip read from events or routes of another tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ObservedTrip {
    pub id: String,
    pub depart_s: f64,
    pub arrive_s: Option<f64>,
    /// Directed edge ids in travel order.
    pub edges: Vec<u32>,
    /// Entry time of each edge.
    pub enter_s: Vec<f64>,
}

/// Vehicles that passed a directed edge in a period.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct LinkCount {
    pub edge: u32,
    pub start_s: f64,
    pub end_s: f64,
    pub count: f64,
}

/// The trips of a run as demand for another run: departure, endpoints and
/// the route that each agent drove.
pub fn trips_from_trajectories(
    trajectories: &[AgentTrajectory],
    with_routes: bool,
) -> Vec<TripSpec> {
    trajectories
        .iter()
        .map(|trajectory| TripSpec {
            id: Some(trajectory.agent_id.to_string()),
            depart_s: trajectory.depart_s,
            origin: trajectory.origin,
            destination: trajectory.destination,
            route: if with_routes {
                trajectory.edges.clone()
            } else {
                Vec::new()
            },
        })
        .collect()
}

/// Counts of the vehicles that entered each edge, per period of
/// `interval_s`, from edge entry times.
pub fn link_counts_from_entries<'a>(
    entries: impl Iterator<Item = (&'a [u32], Vec<f64>)>,
    interval_s: f64,
) -> Vec<LinkCount> {
    let interval_s = if interval_s > 0.0 { interval_s } else { 3600.0 };
    let mut counts: BTreeMap<(u64, u32), u32> = BTreeMap::new();
    for (edges, enter_s) in entries {
        for (edge, time) in edges.iter().zip(enter_s) {
            let bin = (time.max(0.0) / interval_s).floor() as u64;
            *counts.entry((bin, *edge)).or_default() += 1;
        }
    }
    counts
        .into_iter()
        .map(|((bin, edge), count)| LinkCount {
            edge,
            start_s: bin as f64 * interval_s,
            end_s: (bin + 1) as f64 * interval_s,
            count: count as f64,
        })
        .collect()
}

/// [`link_counts_from_entries`] for the trajectories of a run.
pub fn link_counts_from_trajectories(
    trajectories: &[AgentTrajectory],
    interval_s: f64,
) -> Vec<LinkCount> {
    link_counts_from_entries(
        trajectories.iter().map(|trajectory| {
            (
                trajectory.edges.as_slice(),
                trajectory.enter_s.iter().map(|time| *time as f64).collect(),
            )
        }),
        interval_s,
    )
}

/// [`link_counts_from_entries`] for imported trips.
pub fn link_counts_from_trips(trips: &[ObservedTrip], interval_s: f64) -> Vec<LinkCount> {
    link_counts_from_entries(
        trips
            .iter()
            .map(|trip| (trip.edges.as_slice(), trip.enter_s.clone())),
        interval_s,
    )
}

/// The speed table that a network export describes: the free-flow speeds
/// of one fleet. Edges that the fleet cannot use stay out of the export.
pub(crate) fn usable_edges(
    network: &SimNetwork,
    speed_table: usize,
) -> impl Iterator<Item = usize> {
    let speeds = &network.fleet_freeflow_mps[speed_table];
    (0..network.edge_count()).filter(move |edge| speeds[*edge] > 0.0)
}

/// End of edge `index` of a trajectory: the entry of the next edge, or the
/// arrival.
pub(crate) fn exit_time(trajectory: &AgentTrajectory, index: usize) -> Option<f64> {
    match trajectory.enter_s.get(index + 1) {
        Some(time) => Some(*time as f64),
        None => trajectory.arrive_s,
    }
}
