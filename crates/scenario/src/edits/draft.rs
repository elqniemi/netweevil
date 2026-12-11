//! The network while operations change it: nodes and edges that the dataset
//! does not have, other lines for edges that it has, and the list of events
//! that the attribute changes of a scenario follow.
//!
//! Ids continue those of the dataset. The draft costs memory and time for
//! the changes; the dataset is only read near them.

use std::collections::BTreeMap;
use std::sync::Arc;

use netweevil_core::{
    AddedEdge, AddedNode, EDGE_FLAG_TARGET_TRAFFIC_SIGNAL, EdgeMeasures, EdgeProfileAttributes,
    EdgeShapeEdits, NodeId, RoutingEdge, ShapePoint, TemporalRule, TopologyBundle,
    TopologyExtension, TopologyNode, VehicleRestriction,
};
use netweevil_ingest::network_edit::{GroundHeights, GuidanceText, measure_line};
use netweevil_query::{distance_to_segment_m, edges_in_box};
use rustc_hash::{FxHashMap, FxHashSet};

use super::ops::{CostValues, TurnRule};
use crate::{EdgeValues, Result, ScenarioError};

/// `(lon, lat, z)`; `z` is `NaN` when unknown.
pub(crate) type Point = (f64, f64, f64);

/// Way ids of new streets count down from here, away from those that an
/// editor gives new objects in a change file.
const FIRST_NEW_WAY: i64 = -(1 << 40);

/// A line from node to node with its length and heights. The two edges of a
/// street share it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Line {
    pub(crate) points: Vec<Point>,
    /// Share of the length before each point.
    pub(crate) shares: Vec<f64>,
    /// In the direction of the points.
    pub(crate) measures: EdgeMeasures,
    pub(crate) structure: bool,
}

fn reversed(measures: EdgeMeasures) -> EdgeMeasures {
    EdgeMeasures {
        length_m: measures.length_m,
        ascent_m: measures.descent_m,
        descent_m: measures.ascent_m,
        max_grades_permille: (
            measures.max_grades_permille.1,
            measures.max_grades_permille.0,
        ),
    }
}

impl Line {
    fn turned(&self) -> Self {
        Self {
            points: self.points.iter().rev().copied().collect(),
            shares: self.shares.iter().rev().map(|share| 1.0 - share).collect(),
            measures: reversed(self.measures),
            structure: self.structure,
        }
    }
}

#[derive(Debug, Clone)]
pub(crate) struct DraftNode {
    pub(crate) point: Point,
    near: Option<u32>,
}

/// Where the guidance record of a new edge comes from.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Guidance {
    /// An edge of the dataset.
    Edge(u32),
    /// An entry of [`Draft::guidance`].
    Text(u32),
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Name {
    Dataset(Option<u32>),
    /// An entry of [`Draft::names`].
    New(u32),
}

#[derive(Debug, Clone)]
pub(crate) struct DraftEdge {
    pub(crate) from: u32,
    pub(crate) to: u32,
    pub(crate) line: Arc<Line>,
    /// The edge runs against the line.
    pub(crate) against: bool,
    pub(crate) way: i64,
    pub(crate) direction: i8,
    pub(crate) feature_row: u32,
    pub(crate) name: Name,
    pub(crate) guidance: Guidance,
    pub(crate) attributes: EdgeProfileAttributes,
    pub(crate) flags: u32,
    pub(crate) rules: Vec<TemporalRule>,
    pub(crate) vehicle_restrictions: Vec<VehicleRestriction>,
    pub(crate) twin: Option<u32>,
    /// The change that made the edge.
    pub(crate) born: usize,
}

/// A part of a street that took the place of an edge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Piece {
    pub(crate) edge: u32,
    /// Share of the length of the old edge.
    pub(crate) share: f64,
    /// The piece ends where the old edge ended.
    pub(crate) last: bool,
}

/// What an operation does to attributes, turns and the life of edges, in
/// the order in which it happens.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Event {
    /// An edge with the attributes that the draft holds for it.
    Create(u32),
    /// An edge with the present attributes of another one, which stays. A
    /// closed one starts without access.
    Copy {
        source: u32,
        edge: u32,
        closed: bool,
    },
    /// Pieces take over the attributes and the turns of an edge.
    Replace {
        old: u32,
        pieces: Vec<Piece>,
    },
    /// One edge takes the place of two that followed each other.
    Join {
        old: [u32; 2],
        edge: u32,
    },
    Delete(u32),
    Set {
        edges: Vec<u32>,
        values: EdgeValues,
    },
    Cost {
        edges: Vec<u32>,
        cost: CostValues,
    },
    Signal {
        edges: Vec<u32>,
        on: bool,
    },
    Turn {
        action: TurnRule,
        from: u32,
        to: u32,
        modes: u16,
    },
}

/// What an operation made, for `ref`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Made {
    pub(crate) change: usize,
    /// Points of a street; those without a node only shape it.
    pub(crate) points: Vec<(Option<u32>, Point)>,
    pub(crate) edges: Vec<u32>,
}

/// A street that an operation added.
pub(crate) struct NewStreet {
    pub(crate) way: i64,
    pub(crate) tags: BTreeMap<String, String>,
    /// One edge for each piece of the line, and whether it runs against it.
    pub(crate) edges: Vec<(u32, bool)>,
}

pub(crate) struct Draft<'a> {
    pub(crate) streets: Vec<NewStreet>,
    pub(crate) base: &'a Arc<TopologyBundle>,
    pub(crate) heights: Option<GroundHeights<'a>>,
    pub(crate) nodes: Vec<DraftNode>,
    pub(crate) edges: Vec<DraftEdge>,
    moved: BTreeMap<u32, Point>,
    /// New lines of edges of the dataset.
    lines: BTreeMap<u32, (Arc<Line>, bool)>,
    /// Twins that edges of the dataset got or lost.
    twins: FxHashMap<u32, u32>,
    /// Deleted edges and the change that deleted them.
    dead: FxHashMap<u32, usize>,
    pub(crate) pieces: FxHashMap<u32, Vec<u32>>,
    /// New edges at each node, also deleted ones.
    incident: FxHashMap<u32, Vec<u32>>,
    /// New and reshaped edges by cells of [`CELL_DEG`] degrees.
    grid: FxHashMap<(i32, i32), Vec<u32>>,
    signals: FxHashMap<u32, bool>,
    /// Number of street names of the dataset; new names follow.
    dataset_names: u32,
    pub(crate) names: Vec<String>,
    pub(crate) guidance: Vec<GuidanceText>,
    pub(crate) refs: FxHashMap<String, Vec<Made>>,
    /// Per change, the number of the operation and the event.
    pub(crate) events: Vec<Vec<(usize, Event)>>,
    next_way: i64,
    /// The change and the operation being evaluated.
    pub(crate) change: usize,
    pub(crate) operation: usize,
}

const CELL_DEG: f64 = 0.01;

fn cell_range([west, south, east, north]: [f64; 4]) -> impl Iterator<Item = (i32, i32)> {
    let cell = |value: f64| (value / CELL_DEG).floor() as i32;
    let (rows, columns) = (cell(south)..=cell(north), cell(west)..=cell(east));
    rows.flat_map(move |row| columns.clone().map(move |column| (row, column)))
}

pub(crate) fn bounds(points: &[Point]) -> [f64; 4] {
    points.iter().fold(
        [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ],
        |[west, south, east, north], point| {
            [
                west.min(point.0),
                south.min(point.1),
                east.max(point.0),
                north.max(point.1),
            ]
        },
    )
}

/// The box around a position that holds every place within `radius_m`.
pub(crate) fn around([lon, lat]: [f64; 2], radius_m: f64) -> [f64; 4] {
    let lat_reach = radius_m / 110_000.0;
    let lon_reach = lat_reach / lat.to_radians().cos().abs().max(0.01);
    [
        lon - lon_reach,
        lat - lat_reach,
        lon + lon_reach,
        lat + lat_reach,
    ]
}

/// Positions have the resolution of OSM files.
pub(crate) fn rounded(degrees: f64) -> f64 {
    (degrees * 1e7).round() * 1e-7
}

/// The nearest place on a line: the piece, the share of that piece, and the
/// distance in metres.
pub(crate) fn project(points: &[Point], [lon, lat]: [f64; 2]) -> (usize, f64, f64) {
    let scale = lat.to_radians().cos();
    let mut best = (0, 0.0, f64::INFINITY);
    for (index, pair) in points.windows(2).enumerate() {
        let (a, b) = (pair[0], pair[1]);
        let (dx, dy) = ((b.0 - a.0) * scale, b.1 - a.1);
        let (px, py) = ((lon - a.0) * scale, lat - a.1);
        let square = dx * dx + dy * dy;
        let share = if square > 0.0 {
            ((px * dx + py * dy) / square).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let distance = distance_to_segment_m([lon, lat], [a.0, a.1], [b.0, b.1]);
        if distance < best.2 {
            best = (index, share, distance);
        }
    }
    best
}

pub(crate) fn distance_m(a: Point, b: Point) -> f64 {
    netweevil_core::geo::haversine_meters(a.0, a.1, b.0, b.1)
}

impl<'a> Draft<'a> {
    pub(crate) fn new(
        base: &'a Arc<TopologyBundle>,
        heights: Option<GroundHeights<'a>>,
        dataset_names: u32,
    ) -> Self {
        Self {
            streets: Vec::new(),
            base,
            heights,
            nodes: Vec::new(),
            edges: Vec::new(),
            moved: BTreeMap::new(),
            lines: BTreeMap::new(),
            twins: FxHashMap::default(),
            dead: FxHashMap::default(),
            pieces: FxHashMap::default(),
            incident: FxHashMap::default(),
            grid: FxHashMap::default(),
            signals: FxHashMap::default(),
            dataset_names,
            names: Vec::new(),
            guidance: Vec::new(),
            refs: FxHashMap::default(),
            events: Vec::new(),
            next_way: FIRST_NEW_WAY,
            change: 0,
            operation: 0,
        }
    }

    pub(crate) fn base_edges(&self) -> u32 {
        self.base.edge_count() as u32
    }

    pub(crate) fn base_nodes(&self) -> u32 {
        self.base.nodes.len() as u32
    }

    pub(crate) fn new_way(&mut self) -> i64 {
        self.next_way -= 1;
        self.next_way
    }

    pub(crate) fn event(&mut self, event: Event) {
        while self.events.len() <= self.change {
            self.events.push(Vec::new());
        }
        self.events[self.change].push((self.operation, event));
    }

    pub(crate) fn is_live(&self, edge: u32) -> bool {
        edge < self.base_edges() + self.edges.len() as u32
            && !self.dead.contains_key(&edge)
            && (edge >= self.base_edges() || !self.base.edge_is_deleted(edge as usize))
    }

    /// The edges that stand for `edge` now: itself, or the pieces it became.
    pub(crate) fn standing_for(&self, edge: u32) -> Vec<u32> {
        match self.pieces.get(&edge) {
            Some(pieces) => pieces
                .iter()
                .flat_map(|&piece| self.standing_for(piece))
                .collect(),
            None if self.is_live(edge) => vec![edge],
            None => Vec::new(),
        }
    }

    pub(crate) fn added(&self, edge: u32) -> Option<&DraftEdge> {
        edge.checked_sub(self.base_edges())
            .and_then(|index| self.edges.get(index as usize))
    }

    pub(crate) fn ends(&self, edge: u32) -> (u32, u32) {
        match self.added(edge) {
            Some(edge) => (edge.from, edge.to),
            None => {
                let routing = self.base.routing_edge(edge as usize);
                (routing.from.0, routing.to.0)
            }
        }
    }

    pub(crate) fn node_point(&self, node: u32) -> Point {
        if let Some(added) = node.checked_sub(self.base_nodes()) {
            return self.nodes[added as usize].point;
        }
        self.moved.get(&node).copied().unwrap_or_else(|| {
            let node = &self.base.nodes[node as usize];
            (node.lon(), node.lat(), node.z())
        })
    }

    pub(crate) fn source_direction(&self, edge: u32) -> i8 {
        match self.added(edge) {
            Some(edge) => edge.direction,
            None => self.base.edge_source_direction(edge as usize),
        }
    }

    pub(crate) fn access(&self, edge: u32) -> u16 {
        let attributes = match self.added(edge) {
            Some(edge) => edge.attributes,
            None => self.base.edge_profile(edge as usize),
        };
        attributes.access_mask.0 | attributes.conditional_access.0
    }

    /// The line of an edge in its direction of travel.
    pub(crate) fn line(&self, edge: u32) -> Line {
        let stored = match self.added(edge) {
            Some(edge) => Some((&edge.line, edge.against)),
            None => self
                .lines
                .get(&edge)
                .map(|(line, against)| (line, *against)),
        };
        match stored {
            Some((line, true)) => line.turned(),
            Some((line, false)) => Line::clone(line),
            None => {
                let points = self.base.edge_points(edge as usize);
                let (points, shares) = points
                    .map(|point| ((point.lon, point.lat, point.z), point.share))
                    .unzip();
                let elevation = &self.base.elevation;
                let grade = |column: &[u16]| column.get(edge as usize).copied().unwrap_or(0);
                let measures = EdgeMeasures {
                    length_m: self.base.routing_edge(edge as usize).length_m,
                    ascent_m: self.base.edge_ascent_m(edge as usize),
                    descent_m: self.base.edge_descent_m(edge as usize),
                    max_grades_permille: (
                        grade(&elevation.edge_max_uphill_permille),
                        grade(&elevation.edge_max_downhill_permille),
                    ),
                };
                let mut line = Line {
                    points,
                    shares,
                    measures,
                    structure: false,
                };
                // The dataset does not say which edges are bridges and
                // tunnels; the heights it has for them do.
                line.structure = self.heights.is_some()
                    && !self.measures_agree(&line, false)
                    && self.measures_agree(&line, true);
                line
            }
        }
    }

    fn measures_agree(&self, line: &Line, structure: bool) -> bool {
        self.measured(&line.points, structure)
            .is_ok_and(|(measures, _)| same_heights(measures, line.measures))
    }

    fn measured(&self, points: &[Point], structure: bool) -> Result<(EdgeMeasures, Vec<f64>)> {
        measure_line(points, self.heights.as_ref(), structure).map_err(ScenarioError::internal)
    }

    /// A line with the measures that an import gives it.
    pub(crate) fn new_line(&self, points: Vec<Point>, structure: bool) -> Result<Line> {
        let (measures, shares) = self.measured(&points, structure)?;
        Ok(Line {
            points,
            shares,
            measures,
            structure,
        })
    }

    /// A line made from one or a part of `old`. An old line can stand for a
    /// source line with more points, so that its length differs from the one
    /// measured on its points; the new line then keeps the proportion.
    fn derived_line(&self, old: &Line, points: Vec<Point>) -> Result<Line> {
        let mut line = self.new_line(points, old.structure)?;
        let (measured, _) = self.measured(&old.points, old.structure)?;
        if measured == old.measures {
            return Ok(line);
        }
        let scale = |part: f64, measured: f64, stored: f64| {
            if measured > 0.0 {
                part * stored / measured
            } else {
                part
            }
        };
        let measures = &mut line.measures;
        let share = f64::from(measures.length_m) / f64::from(measured.length_m.max(1));
        measures.length_m = scale(
            f64::from(measures.length_m),
            f64::from(measured.length_m),
            f64::from(old.measures.length_m),
        )
        .round() as u32;
        let height = |part: f32, measured: f32, stored: f32| {
            let value = if measured > 0.0 {
                scale(part.into(), measured.into(), stored.into())
            } else {
                f64::from(stored) * share
            };
            ((value * 10.0).round() / 10.0) as f32
        };
        measures.ascent_m = height(measures.ascent_m, measured.ascent_m, old.measures.ascent_m);
        measures.descent_m = height(
            measures.descent_m,
            measured.descent_m,
            old.measures.descent_m,
        );
        Ok(line)
    }

    /// The live edge of the opposite direction on the same street.
    pub(crate) fn twin(&self, edge: u32) -> Option<u32> {
        let twin = match (self.added(edge), self.twins.get(&edge)) {
            (Some(added), _) => added.twin,
            (None, Some(twin)) => Some(*twin),
            (None, None) => self.base.opposite_edge(edge),
        };
        twin.filter(|&twin| self.is_live(twin))
    }

    pub(crate) fn set_twins(&mut self, a: u32, b: u32) {
        let first = self.base_edges();
        for (edge, twin) in [(a, b), (b, a)] {
            match edge.checked_sub(first) {
                Some(index) => self.edges[index as usize].twin = Some(twin),
                None => drop(self.twins.insert(edge, twin)),
            }
        }
    }

    pub(crate) fn signals(&self) -> &FxHashMap<u32, bool> {
        &self.signals
    }

    /// Twins that edges of the dataset got.
    pub(crate) fn twins(&self) -> &FxHashMap<u32, u32> {
        &self.twins
    }

    /// Live edges that leave or reach a node.
    pub(crate) fn edges_at(&self, node: u32) -> Vec<u32> {
        let mut edges = Vec::new();
        if node < self.base_nodes() {
            edges.extend_from_slice(self.base.edges_from(node));
            edges.extend_from_slice(self.base.edges_into(node));
        }
        edges.extend(self.incident.get(&node).into_iter().flatten());
        edges.sort_unstable();
        edges.dedup();
        edges.retain(|&edge| self.is_live(edge));
        edges
    }

    /// Live edges whose bounds touch a box.
    pub(crate) fn edges_in(&self, area: [f64; 4]) -> Vec<u32> {
        let mut edges = edges_in_box(self.base, area);
        edges.retain(|edge| self.is_live(*edge) && !self.lines.contains_key(edge));
        let mut changed = cell_range(area)
            .filter_map(|cell| self.grid.get(&cell))
            .flatten()
            .copied()
            .collect::<Vec<_>>();
        changed.sort_unstable();
        changed.dedup();
        changed.retain(|&edge| {
            let [west, south, east, north] = bounds(&self.line(edge).points);
            self.is_live(edge)
                && west <= area[2]
                && area[0] <= east
                && south <= area[3]
                && area[1] <= north
        });
        edges.extend(changed);
        edges
    }

    fn index(&mut self, edge: u32, points: &[Point]) {
        for cell in cell_range(bounds(points)) {
            let cell = self.grid.entry(cell).or_default();
            if !cell.contains(&edge) {
                cell.push(edge);
            }
        }
    }

    pub(crate) fn has_signal(&self, node: u32) -> bool {
        if let Some(on) = self.signals.get(&node) {
            return *on;
        }
        let flag = EDGE_FLAG_TARGET_TRAFFIC_SIGNAL;
        node < self.base_nodes()
            && self
                .base
                .edges_into(node)
                .iter()
                .any(|&edge| self.base.routing_edge(edge as usize).flags & flag != 0)
    }

    pub(crate) fn set_signal(&mut self, node: u32, on: bool) {
        self.signals.insert(node, on);
        let edges = self.edges_at(node);
        let edges = edges.into_iter().filter(|&edge| self.ends(edge).1 == node);
        let edges = edges.collect::<Vec<_>>();
        for &edge in &edges {
            if let Some(index) = edge.checked_sub(self.base_edges()) {
                let flags = &mut self.edges[index as usize].flags;
                *flags &= !EDGE_FLAG_TARGET_TRAFFIC_SIGNAL;
                *flags |= if on {
                    EDGE_FLAG_TARGET_TRAFFIC_SIGNAL
                } else {
                    0
                };
            }
        }
        if !edges.is_empty() {
            self.event(Event::Signal { edges, on });
        }
    }

    /// Height of a new node at ground level. `like` is a node whose height
    /// serves when the dataset has no ground heights.
    pub(crate) fn ground(&self, lon: f64, lat: f64, like: Option<u32>) -> Result<f64> {
        match &self.heights {
            Some(heights) => heights.node(lon, lat).map_err(ScenarioError::internal),
            None => Ok(like.map_or_else(
                || self.base.nodes.first().map_or(0.0, |node| node.z() * 0.0),
                |node| self.node_point(node).2,
            )),
        }
    }

    pub(crate) fn add_node(&mut self, point: Point, near: Option<u32>) -> u32 {
        // Regions come from a node of the dataset.
        let near = near.and_then(|node| match node.checked_sub(self.base_nodes()) {
            Some(added) => self.nodes[added as usize].near,
            None => Some(node),
        });
        self.nodes.push(DraftNode { point, near });
        self.base_nodes() + self.nodes.len() as u32 - 1
    }

    /// Adds an edge; its event is for the caller.
    pub(crate) fn add_edge(&mut self, mut edge: DraftEdge) -> u32 {
        let id = self.base_edges() + self.edges.len() as u32;
        edge.born = self.change;
        edge.flags &= !EDGE_FLAG_TARGET_TRAFFIC_SIGNAL;
        if self.has_signal(edge.to) {
            edge.flags |= EDGE_FLAG_TARGET_TRAFFIC_SIGNAL;
        }
        for node in [edge.from, edge.to] {
            self.incident.entry(node).or_default().push(id);
        }
        let line = Arc::clone(&edge.line);
        self.index(id, &line.points);
        self.edges.push(edge);
        id
    }

    /// The edge `like` from `from` to `to` on another line.
    fn like(&self, like: u32, from: u32, to: u32, line: Arc<Line>, against: bool) -> DraftEdge {
        let mut edge = match self.added(like) {
            Some(edge) => edge.clone(),
            None => {
                let base = self.base;
                let index = like as usize;
                let routing = base.routing_edge(index);
                DraftEdge {
                    from,
                    to,
                    line: Arc::clone(&line),
                    against,
                    way: base.edge_source_way_id(index),
                    direction: base.edge_source_direction(index),
                    feature_row: base.edge_feature_row(index),
                    name: Name::Dataset(base.edge_name_index(index)),
                    guidance: Guidance::Edge(like),
                    attributes: base.edge_profile(index),
                    flags: routing.flags,
                    rules: Vec::new(),
                    vehicle_restrictions: base
                        .edge_layers
                        .vehicle_restrictions
                        .for_edge(index)
                        .cloned()
                        .collect(),
                    twin: None,
                    born: 0,
                }
            }
        };
        (edge.from, edge.to, edge.line, edge.against) = (from, to, line, against);
        edge.twin = None;
        edge
    }

    pub(crate) fn kill(&mut self, edge: u32) {
        self.dead.insert(edge, self.change);
    }

    /// Deletes an edge and the turns over it.
    pub(crate) fn delete(&mut self, edge: u32) {
        self.kill(edge);
        self.event(Event::Delete(edge));
    }

    /// Puts other edges in the place of a street. Each entry of `parts` is a
    /// line in the direction of `edge` with its end nodes. The backward
    /// direction changes with it. Returns the new edges in both directions.
    fn replace(&mut self, edge: u32, parts: Vec<(u32, u32, Line)>) -> Vec<u32> {
        let twin = self.twin(edge);
        let total = parts
            .iter()
            .map(|(_, _, line)| f64::from(line.measures.length_m))
            .sum::<f64>();
        let count = parts.len();
        let mut made = Vec::new();
        let (mut forward, mut backward) = (Vec::new(), Vec::new());
        for (index, (from, to, line)) in parts.into_iter().enumerate() {
            let share = if total > 0.0 {
                f64::from(line.measures.length_m) / total
            } else {
                1.0 / count as f64
            };
            let line = Arc::new(line);
            let one = self.like(edge, from, to, Arc::clone(&line), false);
            let one = self.add_edge(one);
            made.push(one);
            forward.push(Piece {
                edge: one,
                share,
                last: index + 1 == count,
            });
            if let Some(twin) = twin {
                let other = self.like(twin, to, from, line, true);
                let other = self.add_edge(other);
                self.set_twins(one, other);
                made.push(other);
                backward.push(Piece {
                    edge: other,
                    share,
                    last: index == 0,
                });
            }
        }
        backward.reverse();
        for (old, pieces) in [(Some(edge), forward), (twin, backward)] {
            let Some(old) = old else { continue };
            self.kill(old);
            let edges = pieces.iter().map(|piece| piece.edge).collect();
            self.pieces.insert(old, edges);
            self.event(Event::Replace { old, pieces });
        }
        made
    }

    /// Makes a node on an edge, at `share` of piece `index` of its line. A
    /// place within a metre of an end gives the node there. Returns the node
    /// and the new edges.
    pub(crate) fn split(&mut self, edge: u32, index: usize, share: f64) -> Result<(u32, Vec<u32>)> {
        let line = self.line(edge);
        let (from, to) = self.ends(edge);
        let (a, b) = (line.points[index], line.points[index + 1]);
        let between = |x: f64, y: f64| x + (y - x) * share;
        let mut point = (rounded(between(a.0, b.0)), rounded(between(a.1, b.1)), 0.0);
        for (end, node) in [
            (line.points[0], from),
            (line.points[line.points.len() - 1], to),
        ] {
            if distance_m(point, end) < 1.0 {
                return Ok((node, Vec::new()));
            }
        }
        point.2 = if line.structure || self.heights.is_none() {
            let height = between(a.2, b.2);
            (height * 10.0).round() / 10.0
        } else {
            self.ground(point.0, point.1, None)?
        };
        let node = self.add_node(point, Some(from));
        let mut first = line.points[..=index].to_vec();
        let mut second = line.points[index + 1..].to_vec();
        if first.len() > 1 && distance_m(first[first.len() - 1], point) < 0.05 {
            first.pop();
        }
        if second.len() > 1 && distance_m(second[0], point) < 0.05 {
            second.remove(0);
        }
        first.push(point);
        second.insert(0, point);
        let (first, mut second) = (
            self.derived_line(&line, first)?,
            self.derived_line(&line, second)?,
        );
        let total = line.measures.length_m;
        let (measured, _) = self.measured(&line.points, line.structure)?;
        if measured != line.measures {
            // The pieces of a street with a length of its own add up to it.
            second.measures.length_m = total.saturating_sub(first.measures.length_m);
        }
        let made = self.replace(edge, vec![(from, node, first), (node, to, second)]);
        Ok((node, made))
    }

    /// Gives an edge and its twin another line between the same nodes, in
    /// place.
    pub(crate) fn reshape(&mut self, edge: u32, points: Vec<Point>) -> Result<()> {
        let old = self.line(edge);
        let line = self.derived_line(&old, points)?;
        self.reshape_to(edge, line);
        Ok(())
    }

    /// Gives an edge and its twin the line `line`.
    pub(crate) fn reshape_to(&mut self, edge: u32, line: Line) {
        let line = Arc::new(line);
        let twin = self.twin(edge);
        for (edge, against) in [(Some(edge), false), (twin, true)] {
            let Some(edge) = edge else { continue };
            self.index(edge, &line.points);
            match edge.checked_sub(self.base_edges()) {
                Some(index) => {
                    let edge = &mut self.edges[index as usize];
                    (edge.line, edge.against) = (Arc::clone(&line), against);
                }
                None => drop(self.lines.insert(edge, (Arc::clone(&line), against))),
            }
        }
    }

    /// Moves a node; the streets at it follow.
    pub(crate) fn move_node(&mut self, node: u32, mut point: Point) -> Result<()> {
        let edges = self.edges_at(node);
        // A node of bridges and tunnels only keeps its height.
        let structure = !edges.is_empty() && edges.iter().all(|&edge| self.line(edge).structure);
        if point.2.is_nan() {
            point.2 = match structure || self.heights.is_none() {
                true => self.node_point(node).2,
                false => self.ground(point.0, point.1, Some(node))?,
            };
        }
        match node.checked_sub(self.base_nodes()) {
            Some(added) => self.nodes[added as usize].point = point,
            None => drop(self.moved.insert(node, point)),
        }
        let mut done = FxHashSet::default();
        for edge in edges {
            if !done.insert(edge) {
                continue;
            }
            done.extend(self.twin(edge));
            let (from, to) = self.ends(edge);
            let mut points = self.line(edge).points;
            let last = points.len() - 1;
            if from == node {
                points[0] = point;
            }
            if to == node {
                points[last] = point;
            }
            self.reshape(edge, points)?;
        }
        Ok(())
    }

    /// Lets an end of a street go to another node.
    pub(crate) fn reconnect(&mut self, edge: u32, at_head: bool, node: u32) -> Result<Vec<u32>> {
        let (from, to) = self.ends(edge);
        let old = self.line(edge);
        let mut points = old.points.clone();
        let last = points.len() - 1;
        points[if at_head { last } else { 0 }] = self.node_point(node);
        let (from, to) = if at_head { (from, node) } else { (node, to) };
        if from == to && points.len() < 3 {
            return Err(ScenarioError::invalid(
                "both ends of the street would be the same node",
            ));
        }
        let line = self.derived_line(&old, points)?;
        Ok(self.replace(edge, vec![(from, to, line)]))
    }

    /// Adds the missing opposite direction of an edge.
    pub(crate) fn add_reverse(&mut self, edge: u32, closed: bool) -> u32 {
        let (from, to) = self.ends(edge);
        let line = match self.added(edge) {
            Some(edge) => Arc::clone(&edge.line),
            None => {
                let line = Arc::new(self.line(edge));
                if line.points.len() > 2 {
                    // Both edges refer to one polyline.
                    self.index(edge, &line.points);
                    self.lines.insert(edge, (Arc::clone(&line), false));
                }
                line
            }
        };
        let against = self.added(edge).is_none_or(|edge| !edge.against);
        let mut reverse = self.like(edge, to, from, line, against);
        reverse.direction = -reverse.direction;
        let reverse = self.add_edge(reverse);
        self.set_twins(edge, reverse);
        self.event(Event::Copy {
            source: edge,
            edge: reverse,
            closed,
        });
        reverse
    }

    /// Makes one street of two that meet at `node`.
    pub(crate) fn dissolve(&mut self, node: u32) -> Result<Vec<u32>> {
        let wrong =
            |why: &str| ScenarioError::invalid(format!("the streets cannot be joined: {why}"));
        let edges = self.edges_at(node);
        let into = edges
            .iter()
            .copied()
            .filter(|&edge| self.ends(edge).1 == node);
        let into = into.collect::<Vec<_>>();
        let from = edges
            .iter()
            .copied()
            .filter(|&edge| self.ends(edge).0 == node);
        let from = from.collect::<Vec<_>>();
        // `first` arrives and `second` leaves, on different streets.
        let pair = into.iter().find_map(|&first| {
            let second = from
                .iter()
                .copied()
                .find(|&second| self.twin(first) != Some(second) && first != second)?;
            Some((first, second))
        });
        let streets = edges
            .iter()
            .filter(|&&edge| self.twin(edge).is_none_or(|twin| twin > edge))
            .count();
        if streets != 2 {
            return Err(wrong(&format!("{streets} streets meet at the node, not 2")));
        }
        let (first, second) = pair.ok_or_else(|| wrong("no traffic passes the node"))?;
        let (back_first, back_second) = (self.twin(first), self.twin(second));
        if back_first.is_some() != back_second.is_some() {
            return Err(wrong("one is one-way and the other is not"));
        }
        let (a, b) = (self.line(first), self.line(second));
        let mut points = a.points.clone();
        points.extend_from_slice(&b.points[1..]);
        let mut line = self.new_line(points, a.structure && b.structure)?;
        line.measures = EdgeMeasures {
            length_m: a.measures.length_m + b.measures.length_m,
            ascent_m: a.measures.ascent_m + b.measures.ascent_m,
            descent_m: a.measures.descent_m + b.measures.descent_m,
            max_grades_permille: (
                a.measures
                    .max_grades_permille
                    .0
                    .max(b.measures.max_grades_permille.0),
                a.measures
                    .max_grades_permille
                    .1
                    .max(b.measures.max_grades_permille.1),
            ),
        };
        let line = Arc::new(line);
        let (start, end) = (self.ends(first).0, self.ends(second).1);
        let forward = self.like(first, start, end, Arc::clone(&line), false);
        let forward = self.add_edge(forward);
        let mut made = vec![forward];
        let mut joins = vec![([first, second], forward)];
        if let (Some(back_first), Some(back_second)) = (back_first, back_second) {
            let backward = self.like(back_first, end, start, line, true);
            let backward = self.add_edge(backward);
            self.set_twins(forward, backward);
            made.push(backward);
            joins.push(([back_second, back_first], backward));
        }
        for (old, edge) in joins {
            for old in old {
                self.kill(old);
                self.pieces.insert(old, vec![edge]);
            }
            self.event(Event::Join { old, edge });
        }
        Ok(made)
    }

    /// The topology change of all operations, and the final id of each edge
    /// of the draft. Edges that lived within one change have no final id.
    pub(crate) fn finish(&self) -> (TopologyExtension, Vec<Option<u32>>) {
        let first = self.base_edges();
        let mut next = first;
        let ids = self
            .edges
            .iter()
            .enumerate()
            .map(|(index, edge)| {
                let dead = self.dead.get(&(first + index as u32));
                (dead != Some(&edge.born)).then(|| {
                    next += 1;
                    next - 1
                })
            })
            .collect::<Vec<_>>();
        let mut extension = TopologyExtension {
            nodes: self
                .nodes
                .iter()
                .map(|node| AddedNode {
                    node: TopologyNode::new(node.point.0, node.point.1, node.point.2),
                    near: node.near,
                })
                .collect(),
            moved_nodes: self
                .moved
                .iter()
                .map(|(&node, point)| (node, TopologyNode::new(point.0, point.1, point.2)))
                .collect(),
            ..Default::default()
        };
        let mut rows = FxHashMap::default();
        let mut shape = |shapes: &mut EdgeShapeEdits, line: &Arc<Line>, against: bool| {
            let points = line.points.len();
            (points > 2).then(|| {
                let row = *rows.entry(Arc::as_ptr(line)).or_insert_with(|| {
                    let inside = line.points[1..points - 1].iter().zip(&line.shares[1..]);
                    shapes.rows.push(
                        inside
                            .map(|(&(lon, lat, z), &share)| ShapePoint { lon, lat, z, share })
                            .collect(),
                    );
                    shapes.rows.len() as u32 - 1
                });
                (row, against)
            })
        };
        for (&edge, (line, against)) in &self.lines {
            let measures = if *against {
                reversed(line.measures)
            } else {
                line.measures
            };
            extension.remeasured.push((edge, measures));
            let shape = shape(&mut extension.shapes, line, *against);
            extension.shapes.edges.push((edge, shape));
        }
        for (edge, id) in self.edges.iter().zip(&ids) {
            let Some(id) = *id else { continue };
            let measures = if edge.against {
                reversed(edge.line.measures)
            } else {
                edge.line.measures
            };
            extension.edges.push(AddedEdge {
                routing: RoutingEdge::new(
                    NodeId(edge.from),
                    NodeId(edge.to),
                    measures.length_m,
                    None,
                    edge.flags,
                ),
                measures,
                attributes: edge.attributes,
                source_way_id: edge.way,
                source_direction: edge.direction,
                feature_row: edge.feature_row,
                name_index: match edge.name {
                    Name::Dataset(name) => name,
                    Name::New(name) => Some(self.dataset_names + name),
                },
                vehicle_restrictions: edge.vehicle_restrictions.clone(),
            });
            if let Some(shape) = shape(&mut extension.shapes, &edge.line, edge.against) {
                extension.shapes.edges.push((id, Some(shape)));
            }
        }
        (extension, ids)
    }
}

fn same_heights(a: EdgeMeasures, b: EdgeMeasures) -> bool {
    (a.ascent_m, a.descent_m, a.max_grades_permille)
        == (b.ascent_m, b.descent_m, b.max_grades_permille)
}
