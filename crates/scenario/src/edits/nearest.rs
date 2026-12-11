//! The nodes and streets near a position, for the cursor of an editor.

use netweevil_core::EDGE_FLAG_DELETED;
use serde::Serialize;

use super::draft::{around, distance_m, project};
use super::evaluate::{MAX_SNAP_M, check_position};
use crate::{Result, ScenarioError, StreetState};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NearNode {
    /// A node of the dataset, for the `node` of a place.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<u32>,
    /// The operation that made the node.
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    pub at: [f64; 2],
    pub distance_m: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NearEdge {
    /// An edge of the dataset, for the `edge` of an operation.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge: Option<u32>,
    /// The operation that made the edge. Give it with the position `at`.
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub opposite: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub highway: serde_json::Value,
    /// The nearest point of the street and its share of the length.
    pub at: [f64; 2],
    pub share: f64,
    pub distance_m: f64,
    pub line: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Nearest {
    pub nodes: Vec<NearNode>,
    pub edges: Vec<NearEdge>,
}

/// Items that an answer lists.
const LIMIT: usize = 10;

/// The nodes and streets within `radius_m`, the nearest first.
pub fn nearest(
    state: &StreetState,
    names: &[String],
    at: [f64; 2],
    radius_m: f64,
) -> Result<Nearest> {
    check_position(at)?;
    if !(radius_m > 0.0 && radius_m <= MAX_SNAP_M) {
        return Err(ScenarioError::invalid(format!(
            "'radius_m' must be above 0 and at most {MAX_SNAP_M}"
        )));
    }
    let topology = state.topology();
    let point = (at[0], at[1], 0.0);
    let rounded = |distance: f64| (distance * 100.0).round() / 100.0;
    let base_nodes = state.patch.base().nodes.len() as u32;
    let first_new = state.patch.first_new_edge();
    let made_edge = |edge: u32| {
        let by = |report: &&super::OperationReport| report.edges.contains(&edge);
        state.operations.iter().rev().find(by)?.id.clone()
    };
    let made_node = |node: u32| {
        let by = |report: &&super::OperationReport| report.nodes.contains(&node);
        let report = state.operations.iter().find(by)?;
        let id = report.id.as_ref()?;
        Some(match state.edited.point_number(id, node) {
            Some(number) => format!("{id}/{number}"),
            None => id.clone(),
        })
    };
    let (mut nodes, mut edges) = (Vec::new(), Vec::new());
    let mut seen = std::collections::BTreeSet::new();
    let mut streets = std::collections::BTreeSet::new();
    for edge in netweevil_query::edges_in_box(topology, around(at, radius_m)) {
        let routing = topology.routing_edge(edge as usize);
        if routing.flags & EDGE_FLAG_DELETED != 0 {
            continue;
        }
        for node in [routing.from.0, routing.to.0] {
            if !seen.insert(node) {
                continue;
            }
            let found = &topology.nodes[node as usize];
            let position = [found.lon(), found.lat()];
            let distance = distance_m(point, (position[0], position[1], 0.0));
            if distance <= radius_m {
                nodes.push(NearNode {
                    node: (node < base_nodes).then_some(node),
                    reference: (node >= base_nodes).then(|| made_node(node)).flatten(),
                    at: position,
                    distance_m: rounded(distance),
                });
            }
        }
        let opposite = topology.opposite_edge(edge);
        if opposite.is_some_and(|twin| streets.contains(&twin)) {
            continue;
        }
        let points = topology.edge_points(edge as usize);
        let line = points.map(|p| (p.lon, p.lat, 0.0)).collect::<Vec<_>>();
        let (index, share, distance) = project(&line, at);
        if distance > radius_m {
            continue;
        }
        streets.insert(edge);
        let (a, b) = (line[index], line[index + 1]);
        let lengths = line.windows(2).map(|pair| distance_m(pair[0], pair[1]));
        let lengths = lengths.collect::<Vec<_>>();
        let total = lengths.iter().sum::<f64>().max(f64::MIN_POSITIVE);
        let before = lengths[..index].iter().sum::<f64>() + lengths[index] * share;
        let name = topology.edge_name_index(edge as usize).and_then(|index| {
            let own = (index as usize).checked_sub(names.len());
            match own {
                Some(own) => state.edited.names.get(own).cloned(),
                None => Some(names[index as usize].clone()),
            }
        });
        let highway = topology.edge_profile(edge as usize).highway;
        edges.push(NearEdge {
            edge: (edge < first_new).then_some(edge),
            reference: (edge >= first_new).then(|| made_edge(edge)).flatten(),
            opposite: opposite.filter(|&twin| twin < first_new),
            name,
            highway: serde_json::to_value(highway).unwrap_or_default(),
            at: [a.0 + (b.0 - a.0) * share, a.1 + (b.1 - a.1) * share],
            share: before / total,
            distance_m: rounded(distance),
            line: line.iter().map(|point| [point.0, point.1]).collect(),
        });
    }
    nodes.sort_by(|a, b| a.distance_m.total_cmp(&b.distance_m));
    edges.sort_by(|a, b| a.distance_m.total_cmp(&b.distance_m));
    nodes.truncate(LIMIT);
    edges.truncate(LIMIT);
    Ok(Nearest { nodes, edges })
}
