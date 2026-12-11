//! Evaluates operations on a [`Draft`]: finds the places they name, checks
//! them, and changes the geometry. Attributes follow with the events.

use std::sync::Arc;

use netweevil_core::{AccessMask, HighwayClass};
use netweevil_ingest::network_edit::{StreetDirection, classify_street, structure_heights};
use rustc_hash::FxHashMap;
use serde::Serialize;

use super::draft::{
    Draft, DraftEdge, Event, Guidance, Made, Name, NewStreet, Point, around, bounds, distance_m,
    project, rounded,
};
use super::ops::*;
use crate::{ModeList, Result, ScenarioError};

/// A grade above this on a new street at ground level gets a warning.
const STEEP_PERMILLE: u16 = 350;
pub(super) const MAX_SNAP_M: f64 = 1000.0;

/// What one operation did, with the final ids of edges and nodes.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct OperationReport {
    /// The change that holds the operation.
    pub change: String,
    /// Position in the list of operations, from 1.
    pub operation: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub op: &'static str,
    /// New nodes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<u32>,
    /// New edges that still exist after all operations.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<u32>,
    /// Edges of the dataset that the operation deleted or split.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub removed_edges: Vec<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub snapped: Vec<Snapped>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// How a position joined the network.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Snapped {
    /// Number of the point in the operation, from 1.
    pub point: usize,
    /// `node` (an existing one), `edge` (a street got a node) or `none`.
    pub to: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<u32>,
    /// The street that was split.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge: Option<u32>,
    pub distance_m: f64,
}

/// A place that a point names: a node, or a position without one.
#[derive(Debug, Clone, Copy)]
enum Place {
    Node(u32),
    Free(Point),
}

fn invalid(message: impl Into<String>) -> ScenarioError {
    ScenarioError::invalid(message)
}

pub(super) fn check_position([lon, lat]: [f64; 2]) -> Result<()> {
    if (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat) {
        Ok(())
    } else {
        Err(invalid(format!(
            "[{lon}, {lat}] is not a WGS84 position [lon, lat]"
        )))
    }
}

/// Evaluates one operation; `draft.change` and `draft.operation` are set.
pub(super) fn evaluate(
    draft: &mut Draft<'_>,
    operation: &Operation,
    origin: &str,
) -> Result<OperationReport> {
    let mut run = Run {
        report: OperationReport {
            change: origin.to_string(),
            operation: draft.operation,
            id: operation.id.clone(),
            op: operation.kind.name(),
            ..Default::default()
        },
        made: Made {
            change: draft.change,
            ..Default::default()
        },
        draft,
    };
    if let Some(id) = &operation.id
        && let Some(known) = run.draft.refs.get(id)
        && known.iter().any(|made| made.change == run.draft.change)
    {
        return Err(invalid(format!("two operations have the id '{id}'")));
    }
    run.operation(&operation.kind)?;
    let Run {
        mut report, made, ..
    } = run;
    report.edges = made.edges.clone();
    if let Some(id) = &operation.id {
        draft.refs.entry(id.clone()).or_default().push(made);
    }
    Ok(report)
}

struct Run<'a, 'b> {
    draft: &'a mut Draft<'b>,
    report: OperationReport,
    made: Made,
}

impl Run<'_, '_> {
    fn operation(&mut self, kind: &OperationKind) -> Result<()> {
        match kind {
            OperationKind::AddNode(op) => self.add_node(op),
            OperationKind::AddEdge(op) => self.add_edge(op),
            OperationKind::SplitEdge(op) => self.split_edge(op),
            OperationKind::MoveNode(op) => self.move_node(op),
            OperationKind::ReshapeEdge(op) => self.reshape_edge(op),
            OperationKind::ReconnectEdge(op) => self.reconnect_edge(op),
            OperationKind::JoinNodes(op) => self.join_nodes(op),
            OperationKind::DeleteEdge(op) => self.delete_edge(op),
            OperationKind::DeleteNode(op) => self.delete_node(op),
            OperationKind::AddReverse(op) => self.add_reverse(op),
            OperationKind::SetEdge(op) => self.set_edge(op),
            OperationKind::SetNode(op) => {
                let node = self.node(&op.node)?;
                self.draft.set_signal(node, op.traffic_signal);
                self.name_node(node);
                Ok(())
            }
            OperationKind::Turn(op) => self.turn(op),
            OperationKind::LinkIndoor(op) => {
                let add = AddEdge {
                    points: vec![
                        PointRef {
                            snap: Some(false),
                            ..PointRef::at(op.at[0], op.at[1])
                        },
                        op.to.clone(),
                    ],
                    street: op.street.clone(),
                    connect: Connect::Ends,
                };
                self.add_edge(&add)
            }
        }
    }

    fn warn(&mut self, message: impl Into<String>) {
        self.report.warnings.push(message.into());
    }

    fn name_node(&mut self, node: u32) {
        let point = self.draft.node_point(node);
        self.made.points.push((Some(node), point));
    }

    /// Edges of the dataset that an operation takes out of the network.
    fn removes(&mut self, edge: u32) {
        let first = self.draft.base_edges();
        let twin = self.draft.twin(edge);
        for edge in [Some(edge), twin].into_iter().flatten() {
            if edge < first && !self.report.removed_edges.contains(&edge) {
                self.report.removed_edges.push(edge);
            }
        }
    }

    // ---- references ----

    /// What an operation with an id made, and the number after `/`.
    fn made(&self, reference: &str) -> Result<(&Made, Option<usize>)> {
        find_made(&self.draft.refs, self.draft.change, reference)
    }

    /// The live edges that a reference stands for.
    fn edges_of(&self, reference: &EdgeRef) -> Result<Vec<u32>> {
        let edges = if let Some(edge) = reference.edge {
            if edge >= self.draft.base_edges() {
                return Err(invalid(format!(
                    "edge {edge} is not in the dataset; name a new edge with the 'ref' of its operation"
                )));
            }
            let edges = self.draft.standing_for(edge);
            if edges.is_empty() {
                return Err(invalid(format!("edge {edge} is deleted")));
            }
            edges
        } else if let Some(name) = &reference.reference {
            let (made, number) = self.made(name)?;
            let chosen = match number {
                Some(number) => vec![*made.edges.get(number - 1).ok_or_else(|| {
                    invalid(format!(
                        "'{name}': the operation made {} edges",
                        made.edges.len()
                    ))
                })?],
                None => made.edges.clone(),
            };
            let mut edges = chosen
                .iter()
                .flat_map(|&edge| self.draft.standing_for(edge))
                .collect::<Vec<_>>();
            edges.sort_unstable();
            edges.dedup();
            if edges.is_empty() {
                return Err(invalid(format!("'{name}' names no edge that still exists")));
            }
            edges
        } else {
            let position = position_of(reference.lon, reference.lat)?;
            return Ok(vec![self.nearest_edge(position, DEFAULT_SNAP_M * 2.0)?]);
        };
        Ok(match (reference.lon, reference.lat) {
            (Some(lon), Some(lat)) => {
                check_position([lon, lat])?;
                let distance = |edge: &u32| project(&self.draft.line(*edge).points, [lon, lat]).2;
                let nearest = edges
                    .iter()
                    .min_by(|a, b| distance(a).total_cmp(&distance(b)));
                nearest.copied().into_iter().collect()
            }
            _ => edges,
        })
    }

    fn nearest_edge(&self, position: [f64; 2], radius_m: f64) -> Result<u32> {
        check_position(position)?;
        self.draft
            .edges_in(around(position, radius_m))
            .into_iter()
            .map(|edge| {
                let (.., distance) = project(&self.draft.line(edge).points, position);
                (distance, edge)
            })
            .filter(|(distance, _)| *distance <= radius_m)
            .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))
            .map(|(_, edge)| edge)
            .ok_or_else(|| {
                invalid(format!(
                    "no street within {radius_m} m of [{}, {}]",
                    position[0], position[1]
                ))
            })
    }

    /// One edge, for an operation on one street.
    fn edge(&self, reference: &EdgeRef) -> Result<u32> {
        let edges = self.edges_of(reference)?;
        let streets = self.streets(&edges);
        match streets.as_slice() {
            [edge] => Ok(*edge),
            _ => Err(invalid(format!(
                "the edge stands for {} pieces now; add 'lon' and 'lat' to choose one",
                streets.len()
            ))),
        }
    }

    /// One edge for each pair of opposite edges.
    fn streets(&self, edges: &[u32]) -> Vec<u32> {
        let mut streets = Vec::<u32>::new();
        for &edge in edges {
            let twin = self.draft.twin(edge);
            if !streets.iter().any(|&known| Some(known) == twin) {
                streets.push(edge);
            }
        }
        streets
    }

    /// A node. A position takes the nearest node, or splits the nearest
    /// street.
    fn node(&mut self, point: &PointRef) -> Result<u32> {
        match self.place(point, true, AccessMask::ALL, 1)? {
            Place::Node(node) => Ok(node),
            Place::Free(_) => Err(invalid(format!(
                "no node or street within {} m of the position",
                point.snap_m.unwrap_or(DEFAULT_SNAP_M)
            ))),
        }
    }

    /// An existing node; unlike [`Self::node`] this splits nothing.
    fn existing_node(&mut self, point: &PointRef) -> Result<u32> {
        let Some(position) = point.position() else {
            return self.node(point);
        };
        check_position(position)?;
        let radius = snap_distance(point)?;
        self.nearest_node(position, radius, AccessMask::ALL)
            .map(|(node, _)| node)
            .ok_or_else(|| invalid(format!("no node within {radius} m of the position")))
    }

    fn nearest_node(&self, position: [f64; 2], radius_m: f64, modes: u16) -> Option<(u32, f64)> {
        let point = (position[0], position[1], 0.0);
        let mut best: Option<(u32, f64)> = None;
        let mut consider = |node: u32, found: Point| {
            let distance = distance_m(point, found);
            let better = best.is_none_or(|(other, least)| {
                distance < least || (distance == least && node < other)
            });
            if distance <= radius_m && better {
                best = Some((node, distance));
            }
        };
        for edge in self.draft.edges_in(around(position, radius_m)) {
            if self.draft.access(edge) & modes == 0 {
                continue;
            }
            let (from, to) = self.draft.ends(edge);
            for node in [from, to] {
                consider(node, self.draft.node_point(node));
            }
        }
        // New nodes without a street yet.
        for (index, node) in self.draft.nodes.iter().enumerate() {
            let id = self.draft.base_nodes() + index as u32;
            if distance_m(point, node.point) <= radius_m && self.draft.edges_at(id).is_empty() {
                consider(id, node.point);
            }
        }
        best
    }

    /// Finds the place of a point. `snap` is the default of its member
    /// `snap`; `modes` are the modes that must be able to go on from there.
    fn place(&mut self, point: &PointRef, snap: bool, modes: u16, number: usize) -> Result<Place> {
        if let Some(node) = point.node {
            if node >= self.draft.base_nodes() {
                return Err(invalid(format!(
                    "node {node} is not in the dataset; name a new node with the 'ref' of its operation"
                )));
            }
            return Ok(Place::Node(node));
        }
        if let Some(name) = &point.reference {
            let (made, number) = self.made(name)?;
            let nodes = made.points.iter().filter_map(|(node, _)| *node);
            let (node, position) = match number {
                Some(number) => *made.points.get(number - 1).ok_or_else(|| {
                    invalid(format!(
                        "'{name}': the operation has {} points",
                        made.points.len()
                    ))
                })?,
                None if made.points.len() == 1 => made.points[0],
                None => {
                    return Err(invalid(format!(
                        "'{name}' has {} nodes; name one as '{name}/1'",
                        nodes.count()
                    )));
                }
            };
            if let Some(node) = node {
                return Ok(Place::Node(node));
            }
            // A bend of a street becomes a junction.
            let edges = made
                .edges
                .iter()
                .flat_map(|&edge| self.draft.standing_for(edge));
            let nearest = edges
                .map(|edge| {
                    let found = project(&self.draft.line(edge).points, [position.0, position.1]);
                    (edge, found)
                })
                .min_by(|a, b| a.1.2.total_cmp(&b.1.2));
            let (edge, (index, share, _)) =
                nearest.ok_or_else(|| invalid(format!("'{name}' no longer exists")))?;
            return Ok(Place::Node(self.split(edge, index, share)?));
        }
        let position = position_of(point.lon, point.lat)?;
        check_position(position)?;
        let position = position.map(rounded);
        let free = Place::Free((position[0], position[1], point.z.unwrap_or(f64::NAN)));
        if !point.snap.unwrap_or(snap) {
            return Ok(free);
        }
        let radius = snap_distance(point)?;
        let snapped = |to: &'static str, node, edge, distance_m: f64| Snapped {
            point: number,
            to,
            node,
            edge,
            distance_m: (distance_m * 100.0).round() / 100.0,
        };
        if let Some((node, distance)) = self.nearest_node(position, radius / 2.0, modes) {
            self.report
                .snapped
                .push(snapped("node", Some(node), None, distance));
            return Ok(Place::Node(node));
        }
        let mut best: Option<(f64, u32, usize, f64)> = None;
        for edge in self.draft.edges_in(around(position, radius)) {
            if self.draft.access(edge) & modes == 0 {
                continue;
            }
            let (index, share, distance) = project(&self.draft.line(edge).points, position);
            let better = best.is_none_or(|(least, other, ..)| {
                distance < least || (distance == least && edge < other)
            });
            if distance <= radius && better {
                best = Some((distance, edge, index, share));
            }
        }
        let Some((distance, edge, index, share)) = best else {
            self.report.snapped.push(snapped("none", None, None, 0.0));
            return Ok(free);
        };
        let street = (edge < self.draft.base_edges()).then_some(edge);
        let node = self.split(edge, index, share)?;
        self.report
            .snapped
            .push(snapped("edge", Some(node), street, distance));
        Ok(Place::Node(node))
    }

    fn split(&mut self, edge: u32, index: usize, share: f64) -> Result<u32> {
        let before = self.draft.nodes.len();
        let twin = self.draft.twin(edge);
        let (node, made) = self.draft.split(edge, index, share)?;
        if !made.is_empty() {
            for edge in [Some(edge), twin].into_iter().flatten() {
                if edge < self.draft.base_edges() {
                    self.report.removed_edges.push(edge);
                }
            }
        }
        if self.draft.nodes.len() > before {
            self.report.nodes.push(node);
        }
        Ok(node)
    }

    fn new_node(&mut self, mut point: Point, like: Option<u32>) -> Result<u32> {
        if point.2.is_nan() {
            point.2 = self.draft.ground(point.0, point.1, like)?;
        }
        let near = match like {
            Some(node) => Some(node),
            None => self.closest_dataset_node(point),
        };
        let node = self.draft.add_node(point, near);
        self.report.nodes.push(node);
        Ok(node)
    }

    /// A node of the dataset in the surroundings, for the area and the time
    /// zone of a new one.
    fn closest_dataset_node(&self, point: Point) -> Option<u32> {
        let index = self.draft.base.spatial_index.as_ref()?;
        let narrow = point.1.to_radians().cos();
        [200.0, 2_000.0, 20_000.0].into_iter().find_map(|radius| {
            index
                .nodes_around(around([point.0, point.1], radius))
                .map(|node| {
                    let there = &self.draft.base.nodes[node as usize];
                    let (x, y) = ((there.lon() - point.0) * narrow, there.lat() - point.1);
                    (x * x + y * y, node)
                })
                .min_by(|a, b| a.0.total_cmp(&b.0))
                .map(|(_, node)| node)
        })
    }

    // ---- operations ----

    fn add_node(&mut self, op: &AddNode) -> Result<()> {
        let node = match self.place(&op.at, true, AccessMask::ALL, 1)? {
            Place::Node(node) => node,
            Place::Free(point) => self.new_node(point, None)?,
        };
        if op.traffic_signal {
            self.draft.set_signal(node, true);
        }
        self.name_node(node);
        Ok(())
    }

    fn add_edge(&mut self, op: &AddEdge) -> Result<()> {
        if op.points.len() < 2 {
            return Err(invalid("a street needs at least 2 'points'"));
        }
        let tags = street_tags(&op.street)?;
        let class = classify_street(&tags).ok_or_else(|| {
            invalid(
                "the attributes make no street: give 'set' with a 'highway' class, or OSM 'tags' \
                 with a 'highway' that can be travelled",
            )
        })?;
        let modes =
            [&class.forward, &class.reverse]
                .into_iter()
                .flatten()
                .fold(0, |bits, direction| {
                    bits | direction.attributes.access_mask.0
                        | direction.attributes.conditional_access.0
                });
        if modes == 0 {
            return Err(invalid("no mode may use the street"));
        }

        // Where the line goes.
        let count = op.points.len();
        let mut places = Vec::with_capacity(count);
        for (index, point) in op.points.iter().enumerate() {
            let end = index == 0 || index + 1 == count;
            let snap = end && op.connect != Connect::None;
            let place = self
                .place(point, snap, modes, index + 1)
                .map_err(|error| error.within(format!("point {}", index + 1)))?;
            places.push(place);
        }
        let of = |draft: &Draft<'_>, place: &Place| match *place {
            Place::Node(node) => draft.node_point(node),
            Place::Free(point) => point,
        };
        for index in 1..count {
            let pair = [&places[index - 1], &places[index]].map(|place| of(self.draft, place));
            if distance_m(pair[0], pair[1]) < 0.01 {
                return Err(invalid(format!(
                    "points {index} and {} are the same place",
                    index + 1
                )));
            }
        }
        let first_point = places
            .iter()
            .map(|place| of(self.draft, place))
            .collect::<Vec<_>>();
        if !class.structure {
            places = self.crossings(places, op.connect == Connect::Crossings, modes)?;
        }

        // Vertices that must be nodes.
        let points = places
            .iter()
            .map(|place| of(self.draft, place))
            .collect::<Vec<_>>();
        let every = matches!(class.highway, HighwayClass::Service | HighwayClass::Ferry);
        let mut is_node = places
            .iter()
            .enumerate()
            .map(|(index, place)| {
                every
                    || index == 0
                    || index + 1 == places.len()
                    || matches!(place, Place::Node(_))
                    || is_hairpin(points[index - 1], points[index], points[index + 1])
            })
            .collect::<Vec<_>>();
        self.keep_turn_vertices(&places, &points, &mut is_node);

        // Heights: the ends first, then what lies between them.
        let anchor = places.iter().find_map(|place| match place {
            Place::Node(node) => Some(*node),
            Place::Free(_) => None,
        });
        let mut points = points;
        let last = points.len() - 1;
        for (index, point) in points.iter_mut().enumerate() {
            let inside = class.structure && index != 0 && index != last;
            if point.2.is_nan() && !inside {
                point.2 = self.draft.ground(point.0, point.1, anchor)?;
            }
        }
        if class.structure {
            let given = points.clone();
            structure_heights(&mut points);
            for ((point, given), place) in points.iter_mut().zip(&given).zip(&places) {
                // A height that the document or a node states stays.
                if given.2.is_finite() || matches!(place, Place::Node(_)) {
                    point.2 = given.2;
                }
            }
        }

        // Nodes and edges.
        let mut nodes = Vec::with_capacity(places.len());
        for ((place, point), keep) in places.iter().zip(&points).zip(&is_node) {
            nodes.push(match place {
                Place::Node(node) => Some(*node),
                Place::Free(_) if *keep => {
                    let near = anchor.or_else(|| self.closest_dataset_node(*point));
                    let node = self.draft.add_node(*point, near);
                    self.report.nodes.push(node);
                    Some(node)
                }
                Place::Free(_) => None,
            });
        }
        let way = self.draft.new_way();
        let name = class.name.as_ref().map(|name| {
            let names = &mut self.draft.names;
            let known = names.iter().position(|known| known == name);
            known.unwrap_or_else(|| {
                names.push(name.clone());
                names.len() - 1
            }) as u32
        });
        let mut lines = Vec::new();
        let mut start = 0;
        for end in 1..points.len() {
            let (Some(from), Some(to)) = (nodes[start], nodes[end]) else {
                continue;
            };
            let line = self
                .draft
                .new_line(points[start..=end].to_vec(), class.structure)?;
            lines.push((from, to, Arc::new(line)));
            start = end;
        }
        let total_m = lines
            .iter()
            .map(|(.., line)| f64::from(line.measures.length_m))
            .sum::<f64>();
        if total_m == 0.0 {
            return Err(invalid("the street is shorter than half a metre"));
        }
        let steepest = lines
            .iter()
            .map(|(.., line)| line.measures.max_grades_permille)
            .fold(0, |most, (up, down)| most.max(up).max(down));
        if steepest > STEEP_PERMILLE {
            self.warn(format!("a grade of {}% on the street", steepest / 10));
        }
        let mut street = NewStreet {
            way,
            tags,
            edges: Vec::new(),
        };
        for (from, to, line) in lines {
            self.warn_about_double(from, to, &line);
            let share = f64::from(line.measures.length_m) / total_m;
            let duration_s = class.duration_s.map(|duration| duration * share);
            let mut pair = [None, None];
            for (slot, direction) in [&class.forward, &class.reverse].into_iter().enumerate() {
                let Some(direction) = direction else { continue };
                let (from, to) = if slot == 0 { (from, to) } else { (to, from) };
                let edge = self.street_edge(direction, from, to, Arc::clone(&line), slot == 1);
                let edge = DraftEdge {
                    way,
                    name: name.map_or(Name::Dataset(None), Name::New),
                    vehicle_restrictions: class.vehicle_restrictions.clone(),
                    attributes: netweevil_core::EdgeProfileAttributes {
                        duration_s,
                        ..edge.attributes
                    },
                    ..edge
                };
                let id = self.draft.add_edge(edge);
                self.draft.event(Event::Create(id));
                self.made.edges.push(id);
                pair[slot] = Some(id);
            }
            if let [Some(a), Some(b)] = pair {
                self.draft.set_twins(a, b);
            }
            match pair {
                [Some(edge), _] => street.edges.push((edge, false)),
                [None, Some(edge)] => street.edges.push((edge, true)),
                _ => {}
            }
        }
        self.draft.streets.push(street);
        if let Some(cost) = &op.street.cost {
            let edges = self.made.edges.clone();
            self.draft.event(Event::Cost {
                edges,
                cost: cost.clone(),
            });
        }
        // `ref/2` is the second point of the operation.
        for point in first_point {
            let at = points
                .iter()
                .position(|other| other.0 == point.0 && other.1 == point.1);
            let at = at.expect("the points of the operation stay in the line");
            self.made.points.push((nodes[at], points[at]));
        }
        let ends = [nodes[0], nodes[nodes.len() - 1]];
        let connected = ends.into_iter().flatten().any(|node| {
            let own = &self.made.edges;
            self.draft
                .edges_at(node)
                .iter()
                .any(|edge| !own.contains(edge))
        });
        if !connected && !places.iter().any(|place| matches!(place, Place::Node(_))) {
            self.warn("the street is not connected to the network");
        }
        Ok(())
    }

    fn street_edge(
        &mut self,
        direction: &StreetDirection,
        from: u32,
        to: u32,
        line: Arc<super::draft::Line>,
        against: bool,
    ) -> DraftEdge {
        let texts = &mut self.draft.guidance;
        let known = texts.iter().position(|text| *text == direction.guidance);
        let text = known.unwrap_or_else(|| {
            texts.push(direction.guidance.clone());
            texts.len() - 1
        });
        DraftEdge {
            from,
            to,
            line,
            against,
            way: 0,
            direction: if against { -1 } else { 1 },
            feature_row: netweevil_core::NO_FEATURE_ROW,
            name: Name::Dataset(None),
            guidance: Guidance::Text(text as u32),
            attributes: direction.attributes,
            flags: direction.flags,
            rules: direction.rules.clone(),
            vehicle_restrictions: Vec::new(),
            twin: None,
            born: 0,
        }
    }

    /// The class of a turn comes from the nodes next to the junction, so a
    /// bend next to one is a node when the straight line points elsewhere.
    fn keep_turn_vertices(&self, places: &[Place], points: &[Point], is_node: &mut [bool]) {
        let last = points.len() - 1;
        let mut start = 0;
        for end in 1..=last {
            if !is_node[end] {
                continue;
            }
            if end - start > 1 {
                let bends = |a: usize, b: usize, c: usize, d: usize| {
                    angle_deg(points[a], points[b], points[c], points[d]) > 1.0
                };
                if bends(start, start + 1, start, end) {
                    is_node[start + 1] = true;
                }
                if bends(end - 1, end, start, end) {
                    is_node[end - 1] = true;
                }
                // A street back to its start, or beside another one, must
                // not look like a U-turn.
                let joined = match (&places[start], &places[end]) {
                    (Place::Node(from), Place::Node(to)) => {
                        from == to
                            || self.draft.edges_at(*from).iter().any(|&edge| {
                                let (a, b) = self.draft.ends(edge);
                                a == *to || b == *to
                            })
                    }
                    _ => false,
                };
                if joined && !is_node[start + 1..end].contains(&true) {
                    is_node[(start + end) / 2] = true;
                }
            }
            start = end;
        }
    }

    fn warn_about_double(&mut self, from: u32, to: u32, line: &super::draft::Line) {
        let same = self.draft.edges_at(from).into_iter().any(|edge| {
            let (a, b) = self.draft.ends(edge);
            let length = self.draft.line(edge).measures.length_m;
            ((a, b) == (from, to) || (a, b) == (to, from))
                && length.abs_diff(line.measures.length_m) <= 1
        });
        if same {
            self.warn("a street with the same ends and length is there already");
        }
    }

    /// Finds the streets that a line crosses at ground level. With
    /// `connect` it makes a junction at each, else it warns.
    fn crossings(&mut self, places: Vec<Place>, connect: bool, modes: u16) -> Result<Vec<Place>> {
        let mut result: Vec<Place> = Vec::with_capacity(places.len());
        let mut crossed = 0;
        let mut pairs = places.windows(2);
        let Some(first) = places.first() else {
            return Ok(places);
        };
        result.push(*first);
        while let Some(&[from, to]) = pairs.next() {
            let point = |draft: &Draft<'_>, place: Place| match place {
                Place::Node(node) => (Some(node), draft.node_point(node)),
                Place::Free(point) => (None, point),
            };
            let ((from_node, a), (to_node, b)) = (point(self.draft, from), point(self.draft, to));
            let mut found = Vec::new();
            let near = self.draft.edges_in(bounds(&[a, b]));
            for edge in self.streets(&near) {
                let (tail, head) = self.draft.ends(edge);
                let line = self.draft.line(edge);
                if line.structure || self.draft.access(edge) & modes == 0 {
                    continue;
                }
                for (index, pair) in line.points.windows(2).enumerate() {
                    let Some((along, share)) = intersection(a, b, pair[0], pair[1]) else {
                        continue;
                    };
                    // Streets that meet the line at its own end nodes.
                    let at_end = |node: Option<u32>, end: f64| {
                        node.is_some_and(|node| node == tail || node == head)
                            && (along - end).abs() * distance_m(a, b) < 1.0
                    };
                    if !at_end(from_node, 0.0) && !at_end(to_node, 1.0) {
                        found.push((along, edge, index, share));
                    }
                }
            }
            found.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
            for (along, edge, index, share) in found {
                if !connect {
                    crossed += 1;
                    continue;
                }
                // An earlier junction can have split the street.
                let at = [a.0 + (b.0 - a.0) * along, a.1 + (b.1 - a.1) * along];
                let node = if self.draft.is_live(edge) {
                    self.split(edge, index, share)?
                } else {
                    let pieces = self.draft.standing_for(edge);
                    let nearest = pieces
                        .into_iter()
                        .map(|piece| (piece, project(&self.draft.line(piece).points, at)))
                        .min_by(|a, b| a.1.2.total_cmp(&b.1.2));
                    let Some((piece, (index, share, _))) = nearest else {
                        continue;
                    };
                    self.split(piece, index, share)?
                };
                let known = |place: &Place| matches!(place, Place::Node(other) if *other == node);
                if !result.last().is_some_and(known) && to_node != Some(node) {
                    result.push(Place::Node(node));
                }
            }
            result.push(to);
        }
        if crossed > 0 {
            self.warn(format!(
                "the line crosses streets at {crossed} places without a junction; \
                 'connect': 'crossings' makes them"
            ));
        }
        Ok(result)
    }

    fn split_edge(&mut self, op: &SplitEdge) -> Result<()> {
        let (edge, index, share) = match (&op.at, op.share) {
            (Some(at), None) => {
                let position = match at.position() {
                    Some(position) => position,
                    None => return Err(invalid("'at' is a position with 'lon' and 'lat'")),
                };
                check_position(position)?;
                let edges = self.edges_of(&op.edge)?;
                let nearest = edges
                    .into_iter()
                    .map(|edge| (edge, project(&self.draft.line(edge).points, position)))
                    .min_by(|a, b| a.1.2.total_cmp(&b.1.2).then(a.0.cmp(&b.0)));
                let (edge, (index, share, distance)) = nearest.expect("a reference names an edge");
                let limit = snap_distance(at)?.max(DEFAULT_SNAP_M);
                if distance > limit {
                    return Err(invalid(format!(
                        "'at' is {distance:.0} m from the edge, more than {limit} m"
                    )));
                }
                (edge, index, share)
            }
            (None, Some(share)) => {
                if !(share > 0.0 && share < 1.0) {
                    return Err(invalid("'share' must be above 0 and below 1"));
                }
                let edge = self.edge(&op.edge)?;
                let line = self.draft.line(edge);
                let index = line.shares[1..].partition_point(|&end| end <= share);
                let index = index.min(line.points.len() - 2);
                let (start, end) = (line.shares[index], line.shares[index + 1]);
                let within = if end > start {
                    (share - start) / (end - start)
                } else {
                    0.0
                };
                (edge, index, within)
            }
            _ => return Err(invalid("a split takes 'at' or 'share'")),
        };
        let before = self.draft.edges.len() as u32 + self.draft.base_edges();
        let node = self.split(edge, index, share)?;
        self.made.edges =
            (before..self.draft.edges.len() as u32 + self.draft.base_edges()).collect();
        if self.made.edges.is_empty() {
            self.warn("the street has a node there already");
        }
        self.name_node(node);
        Ok(())
    }

    fn move_node(&mut self, op: &MoveNode) -> Result<()> {
        let node = self.existing_node(&op.node)?;
        if op.to.position().is_none() || op.to.snap == Some(true) {
            let into = self.node(&op.to)?;
            return self.join(into, &[node]);
        }
        let position = op.to.position().expect("the target is a position");
        check_position(position)?;
        let [lon, lat] = position.map(rounded);
        let point = (lon, lat, op.to.z.unwrap_or(f64::NAN));
        for &edge in &self.draft.edges_at(node) {
            let (from, to) = self.draft.ends(edge);
            let other = if from == node { to } else { from };
            if other != node && distance_m(point, self.draft.node_point(other)) < 0.01 {
                return Err(invalid(
                    "the node would lie on the other end of a street; join the nodes instead",
                ));
            }
        }
        self.draft.move_node(node, point)?;
        self.name_node(node);
        Ok(())
    }

    fn reshape_edge(&mut self, op: &ReshapeEdge) -> Result<()> {
        let edge = self.edge(&op.edge)?;
        let (from, to) = self.draft.ends(edge);
        let line = self.draft.line(edge);
        let mut points = vec![self.draft.node_point(from)];
        for &position in &op.points {
            check_position(position)?;
            let [lon, lat] = position.map(rounded);
            let z = if line.structure {
                f64::NAN
            } else {
                self.draft.ground(lon, lat, Some(from))?
            };
            points.push((lon, lat, z));
        }
        points.push(self.draft.node_point(to));
        if points
            .windows(2)
            .any(|pair| distance_m(pair[0], pair[1]) < 0.01)
        {
            return Err(invalid(
                "two points that follow each other are the same place",
            ));
        }
        if line.structure {
            structure_heights(&mut points);
        }
        // The new line has the length of its points; the old one may stand
        // for a longer source line.
        let fresh = self.draft.new_line(points.clone(), line.structure)?;
        self.draft.reshape_to(edge, fresh);
        self.made.edges = [Some(edge), self.draft.twin(edge)]
            .into_iter()
            .flatten()
            .collect();
        Ok(())
    }

    fn reconnect_edge(&mut self, op: &ReconnectEdge) -> Result<()> {
        let edge = self.edge(&op.edge)?;
        let modes = self.draft.access(edge);
        let node = match self.place(&op.to, true, modes, 1)? {
            Place::Node(node) => node,
            Place::Free(point) => self.new_node(point, Some(self.draft.ends(edge).0))?,
        };
        // The place can have split the street itself.
        if !self.draft.is_live(edge) {
            return Err(invalid("'to' lies on the street itself"));
        }
        let (from, to) = self.draft.ends(edge);
        let at_head = op.end == EdgeEnd::To;
        if node == if at_head { to } else { from } {
            return Err(invalid("the street ends at that node already"));
        }
        self.removes(edge);
        self.made.edges = self.draft.reconnect(edge, at_head, node)?;
        self.name_node(node);
        Ok(())
    }

    fn join_nodes(&mut self, op: &JoinNodes) -> Result<()> {
        let into = self.existing_node(&op.into)?;
        let nodes = op
            .nodes
            .iter()
            .map(|node| self.existing_node(node))
            .collect::<Result<Vec<_>>>()?;
        if nodes.is_empty() {
            return Err(invalid("'nodes' is empty"));
        }
        self.join(into, &nodes)
    }

    /// Connects the streets of `nodes` to `into`.
    fn join(&mut self, into: u32, nodes: &[u32]) -> Result<()> {
        for &node in nodes {
            if node == into {
                return Err(invalid("a node cannot join itself"));
            }
            loop {
                let edges = self.draft.edges_at(node);
                let Some(&edge) = edges.first() else { break };
                let (from, to) = self.draft.ends(edge);
                let other = if from == node { to } else { from };
                self.removes(edge);
                let short = self.draft.line(edge).points.len() < 3;
                if (other == into || other == node) && short {
                    // The street between the two nodes has no length left.
                    let twin = self.draft.twin(edge);
                    for edge in [Some(edge), twin].into_iter().flatten() {
                        self.draft.delete(edge);
                    }
                    continue;
                }
                let made = self.draft.reconnect(edge, to == node, into)?;
                self.made.edges.extend(made);
            }
        }
        self.name_node(into);
        Ok(())
    }

    fn delete_edge(&mut self, op: &DeleteEdge) -> Result<()> {
        for edge in self.edges_of(&op.edge)? {
            let twin = self.draft.twin(edge).filter(|_| !op.one_direction);
            for edge in [Some(edge), twin].into_iter().flatten() {
                if !self.draft.is_live(edge) {
                    continue;
                }
                if edge < self.draft.base_edges() {
                    self.report.removed_edges.push(edge);
                }
                self.draft.delete(edge);
            }
        }
        Ok(())
    }

    fn delete_node(&mut self, op: &DeleteNode) -> Result<()> {
        let node = self.existing_node(&op.node)?;
        let edges = self.draft.edges_at(node);
        if edges.is_empty() {
            return Err(invalid("no street is at the node"));
        }
        self.report
            .removed_edges
            .extend(edges.iter().filter(|&&edge| edge < self.draft.base_edges()));
        if op.keep_street {
            self.made.edges = self.draft.dissolve(node)?;
            return Ok(());
        }
        for edge in edges {
            self.draft.delete(edge);
        }
        Ok(())
    }

    fn add_reverse(&mut self, op: &AddReverse) -> Result<()> {
        let modes = if op.modes.is_empty() {
            AccessMask::VEHICLES
        } else {
            op.modes.bits()
        };
        for edge in self.streets(&self.edges_of(&op.edge)?) {
            // The modes of the present direction that the new one gets.
            let present = self.draft.access(edge);
            let modes = modes & if op.modes.is_empty() { present } else { modes };
            let (reverse, added) = match self.draft.twin(edge) {
                Some(twin) => (twin, false),
                None => (self.draft.add_reverse(edge, false), true),
            };
            let open = |bits: u16, value| {
                mode_names(bits)
                    .into_iter()
                    .map(move |mode| (mode, value))
                    .collect::<Vec<_>>()
            };
            let mut values = op.set.clone();
            let mut access = open(modes, crate::AccessValue::Yes);
            if added {
                // A new direction starts with the access of the other one.
                let rest = present & !modes & !AccessMask::FOOT;
                access.extend(open(rest, crate::AccessValue::No));
            }
            let stated = op.set.access.keys();
            let stated = stated.fold(0, |bits, mode| bits | mode.bits());
            for (mode, value) in access {
                if mode.bits() & stated == 0 {
                    values.access.insert(mode, value);
                }
            }
            self.draft.event(Event::Set {
                edges: vec![reverse],
                values,
            });
            self.made.edges.push(reverse);
        }
        Ok(())
    }

    fn set_edge(&mut self, op: &SetEdge) -> Result<()> {
        let mut edges = self.edges_of(&op.edge)?;
        if !op.one_direction {
            let twins = edges.iter().filter_map(|&edge| self.draft.twin(edge));
            edges.extend(twins.collect::<Vec<_>>());
            edges.sort_unstable();
            edges.dedup();
        }
        if op.set == crate::EdgeValues::default() && op.cost.is_none() {
            return Err(invalid("give 'set' or 'cost'"));
        }
        if let Some(direction) = op.set.direction {
            // The wanted direction gets an edge when there is none.
            for edge in self.streets(&edges) {
                let wanted = match direction {
                    crate::DirectionValue::Both => true,
                    crate::DirectionValue::Forward => self.draft.source_direction(edge) < 0,
                    crate::DirectionValue::Backward => self.draft.source_direction(edge) >= 0,
                };
                if wanted && self.draft.twin(edge).is_none() {
                    let reverse = self.draft.add_reverse(edge, true);
                    edges.push(reverse);
                }
            }
        }
        if op.set != crate::EdgeValues::default() {
            self.draft.event(Event::Set {
                edges: edges.clone(),
                values: op.set.clone(),
            });
        }
        if let Some(cost) = &op.cost {
            self.draft.event(Event::Cost {
                edges: edges.clone(),
                cost: cost.clone(),
            });
        }
        self.made.edges = edges;
        Ok(())
    }

    fn turn(&mut self, op: &Turn) -> Result<()> {
        let via = op
            .via
            .as_ref()
            .map(|via| self.existing_node(via))
            .transpose()?;
        let both = |run: &Self, reference: &EdgeRef| -> Result<Vec<u32>> {
            let mut edges = run.edges_of(reference)?;
            let twins = edges.iter().filter_map(|&edge| run.draft.twin(edge));
            edges.extend(twins.collect::<Vec<_>>());
            edges.sort_unstable();
            edges.dedup();
            Ok(edges)
        };
        let (from, to) = (both(self, &op.from)?, both(self, &op.to)?);
        let mut turns = Vec::new();
        for &first in &from {
            for &second in &to {
                let node = self.draft.ends(first).1;
                if node == self.draft.ends(second).0 && via.is_none_or(|via| via == node) {
                    turns.push((first, second));
                }
            }
        }
        match turns.as_slice() {
            [(from, to)] => {
                self.draft.event(Event::Turn {
                    action: op.action,
                    from: *from,
                    to: *to,
                    modes: op.modes.bits_or(AccessMask::ALL),
                });
                Ok(())
            }
            [] => Err(invalid("no traffic can turn from 'from' onto 'to'")),
            _ => Err(invalid(
                "the streets meet at more than one node; name the junction with 'via'",
            )),
        }
    }
}

pub(crate) fn find_made<'m>(
    refs: &'m FxHashMap<String, Vec<Made>>,
    change: usize,
    reference: &str,
) -> Result<(&'m Made, Option<usize>)> {
    let (id, number) = match reference.split_once('/') {
        Some((id, number)) => (
            id,
            Some(
                number
                    .parse::<usize>()
                    .ok()
                    .filter(|number| *number > 0)
                    .ok_or_else(|| invalid(format!("'{reference}' is not 'id' or 'id/number'")))?,
            ),
        ),
        None => (reference, None),
    };
    let known = refs
        .get(id)
        .filter(|known| !known.is_empty())
        .ok_or_else(|| invalid(format!("no earlier operation has the id '{id}'")))?;
    let own = known.iter().find(|made| made.change == change);
    match (own, known.as_slice()) {
        (Some(made), _) | (None, [made]) => Ok((made, number)),
        _ => Err(invalid(format!(
            "operations of {} changes have the id '{id}'",
            known.len()
        ))),
    }
}

fn mode_names(bits: u16) -> Vec<crate::ModeName> {
    use crate::ModeName::*;
    [Car, Bicycle, Foot, Bus, Hgv, Taxi, Motorcycle, Moped]
        .into_iter()
        .filter(|mode| ModeList(vec![*mode]).bits() & bits != 0)
        .collect()
}

fn position_of(lon: Option<f64>, lat: Option<f64>) -> Result<[f64; 2]> {
    match (lon, lat) {
        (Some(lon), Some(lat)) => Ok([lon, lat]),
        _ => Err(invalid("a position needs 'lon' and 'lat'")),
    }
}

fn snap_distance(point: &PointRef) -> Result<f64> {
    let distance = point.snap_m.unwrap_or(DEFAULT_SNAP_M);
    if distance > 0.0 && distance <= MAX_SNAP_M {
        Ok(distance)
    } else {
        Err(invalid(format!(
            "'snap_m' must be above 0 and at most {MAX_SNAP_M}"
        )))
    }
}

/// Angle between the directions `a -> b` and `c -> d`.
fn angle_deg(a: Point, b: Point, c: Point, d: Point) -> f64 {
    let scale = a.1.to_radians().cos();
    let (ux, uy) = ((b.0 - a.0) * scale, b.1 - a.1);
    let (vx, vy) = ((d.0 - c.0) * scale, d.1 - c.1);
    (ux * vy - uy * vx)
        .atan2(ux * vx + uy * vy)
        .abs()
        .to_degrees()
}

/// A bend so sharp that the importer keeps its node.
fn is_hairpin(a: Point, b: Point, c: Point) -> bool {
    angle_deg(a, b, b, c) >= 150.0
}

/// Where `a -> b` crosses `c -> d`: the share of each.
fn intersection(a: Point, b: Point, c: Point, d: Point) -> Option<(f64, f64)> {
    let scale = a.1.to_radians().cos();
    let (rx, ry) = ((b.0 - a.0) * scale, b.1 - a.1);
    let (sx, sy) = ((d.0 - c.0) * scale, d.1 - c.1);
    let cross = rx * sy - ry * sx;
    if cross == 0.0 {
        return None;
    }
    let (qx, qy) = ((c.0 - a.0) * scale, c.1 - a.1);
    let along = (qx * sy - qy * sx) / cross;
    let share = (qx * ry - qy * rx) / cross;
    ((0.0..=1.0).contains(&along) && (0.0..=1.0).contains(&share)).then_some((along, share))
}
