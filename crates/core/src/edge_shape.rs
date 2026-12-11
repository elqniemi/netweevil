//! Interior geometry of edges that run between junctions.
//!
//! In a junction-compacted topology an edge replaces a run of source
//! segments, and the nodes between them are not graph nodes. Their
//! positions are kept here as a polyline per edge, shared by the two
//! directions of a two-way edge. An edge without a row is straight between
//! its two nodes, which is every edge of a topology that was not compacted
//! this way.
//!
//! Each interior point also has a *share*: the part of the edge's length
//! (and so of its travel time and cost) that lies before the point, measured
//! on the source segments. A position part-way along the edge maps to a
//! share by interpolation between the two points around it, so the cost of
//! a partial edge follows the source segments, not the simplified line.
//!
//! [`TopologyBundle::edge_points`] is the one accessor of edge geometry:
//! every reader of the shape of an edge goes through it or through the
//! helpers built on it.

use serde::{Deserialize, Serialize};

use crate::{Column, TopologyBundle};

/// Length at each end of an edge over which its polyline is the source
/// geometry, node for node, in metres along the edge. Junction compaction
/// keeps every source node within this reach of a junction and the first
/// one beyond it; only the stretch between the two ends is simplified.
/// Turn angles are therefore those of the uncompacted network. So are the
/// headings guidance measures at a junction: it looks 20 m along the route
/// from the junction and from any node up to 10 m past it.
pub const EXACT_SHAPE_REACH_M: u32 = 30;

/// Distance along the route over which guidance measures a heading at a
/// node, in metres.
pub const GUIDANCE_HEADING_LOOKAHEAD_M: u32 = 20;

/// Heading change at a node, in degrees, from which guidance says the route
/// turns back. Junction compaction keeps the nodes of such bends as graph
/// nodes, so a hairpin on a path gets its instruction.
pub const GUIDANCE_REVERSE_TURN_DEG: f64 = 160.0;

const NO_SHAPE: u32 = u32::MAX;
/// Interior points are stored in whole units of 1e-7 degrees (about 11 mm),
/// the resolution of OSM coordinates.
const E7: f64 = 1.0e7;

/// One point of an edge's polyline.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdgePoint {
    pub lon: f64,
    pub lat: f64,
    /// Elevation in metres; `NaN` when unknown.
    pub z: f64,
    /// Share of the edge before this point in travel direction, from 0 at
    /// the tail node to 1 at the head node.
    pub share: f64,
}

impl EdgePoint {
    /// The elevation, or zero when it is unknown, as geometry outputs
    /// write it.
    pub fn z_or_zero(&self) -> f64 {
        if self.z.is_finite() { self.z } else { 0.0 }
    }
}

/// An interior point handed to [`EdgeShapesBuilder::push_row`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ShapePoint {
    pub lon: f64,
    pub lat: f64,
    /// Elevation in metres; `NaN` when unknown.
    pub z: f64,
    /// Share of the edge before this point in the row's direction.
    pub share: f64,
}

/// The polylines of the edges of a topology. Empty when every edge is
/// straight.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EdgeShapes {
    /// Per edge `row << 1 | reversed`, or `u32::MAX` for a straight edge.
    /// Shorter than the edge count when the last edges are straight.
    edge_rows: Column<u32>,
    /// Per row, its first point; one more entry closes the last row.
    first_point: Column<u32>,
    lon_e7: Column<i32>,
    lat_e7: Column<i32>,
    share: Column<f32>,
    /// Elevation per point, or empty when no interior point has one.
    z: Column<f32>,
    /// Polylines that a change of the network after the import added.
    #[serde(skip)]
    changes: Option<std::sync::Arc<ShapeChanges>>,
}

/// Polylines apart from the columns of an [`EdgeShapes`]. Rows and points
/// are numbered on from those of the columns.
#[derive(Debug, Clone, Default, PartialEq)]
struct ShapeChanges {
    /// `(edge, raw row)` as in [`EdgeShapes::edge_rows`], sorted by edge.
    edges: Vec<(u32, u32)>,
    first_point: Vec<u32>,
    points: Vec<ShapePoint>,
}

/// New geometry of some edges ([`EdgeShapes::changed`]).
#[derive(Debug, Clone, Default)]
pub struct EdgeShapeEdits {
    /// Interior points of each polyline.
    pub rows: Vec<Vec<ShapePoint>>,
    /// Per edge its polyline in `rows` and whether the edge runs against
    /// it, or `None` for a straight edge.
    pub edges: Vec<(u32, Option<(u32, bool)>)>,
}

impl EdgeShapes {
    /// Whether no edge has interior geometry.
    pub fn is_empty(&self) -> bool {
        self.lon_e7.is_empty() && self.changes.is_none()
    }

    /// The edges that [`Self::changed`] gave a polyline, ascending.
    pub fn changed_edges(&self) -> impl Iterator<Item = u32> + '_ {
        self.changes
            .iter()
            .flat_map(|changes| &changes.edges)
            .filter(|(_, raw)| *raw != NO_SHAPE)
            .map(|(edge, _)| *edge)
    }

    /// This table with other polylines for some edges. The columns stay
    /// shared.
    pub fn changed(&self, edits: &EdgeShapeEdits) -> Self {
        if edits.edges.is_empty() {
            return self.clone();
        }
        let mut changes = self.changes.as_deref().cloned().unwrap_or_default();
        let base_rows = self.first_point.len().saturating_sub(1);
        if changes.first_point.is_empty() {
            changes.first_point.push(self.lon_e7.len() as u32);
        }
        let first_row = (base_rows + changes.first_point.len() - 1) as u32;
        for row in &edits.rows {
            // Stored like the columns, so that a position reads the same
            // after the change is imported.
            changes.points.extend(row.iter().map(|point| ShapePoint {
                lon: (point.lon * E7).round() / E7,
                lat: (point.lat * E7).round() / E7,
                z: f64::from(point.z as f32),
                share: f64::from(point.share.clamp(0.0, 1.0) as f32),
            }));
            changes
                .first_point
                .push((self.lon_e7.len() + changes.points.len()) as u32);
        }
        for &(edge, row) in &edits.edges {
            let raw = row
                .filter(|(row, _)| !edits.rows[*row as usize].is_empty())
                .map_or(NO_SHAPE, |(row, reversed)| {
                    (first_row + row) << 1 | u32::from(reversed)
                });
            match changes.edges.binary_search_by_key(&edge, |entry| entry.0) {
                Ok(position) => changes.edges[position].1 = raw,
                Err(position) => changes.edges.insert(position, (edge, raw)),
            }
        }
        Self {
            changes: Some(std::sync::Arc::new(changes)),
            ..self.clone()
        }
    }

    /// Number of polylines; a two-way edge has one.
    pub fn row_count(&self) -> usize {
        self.first_point.len().saturating_sub(1)
    }

    /// Number of interior points of all polylines.
    pub fn point_count(&self) -> usize {
        self.lon_e7.len()
    }

    /// Bytes the table holds in memory.
    pub fn memory_bytes(&self) -> usize {
        (self.edge_rows.len() + self.first_point.len() + self.share.len() + self.z.len()) * 4
            + (self.lon_e7.len() + self.lat_e7.len()) * 4
    }

    /// The row of an edge and whether the edge runs against it.
    #[inline]
    pub fn edge_row(&self, edge_index: usize) -> Option<(u32, bool)> {
        if let Some(changes) = &self.changes
            && let Ok(position) = changes
                .edges
                .binary_search_by_key(&(edge_index as u32), |entry| entry.0)
        {
            let raw = changes.edges[position].1;
            return (raw != NO_SHAPE).then_some((raw >> 1, raw & 1 == 1));
        }
        match self.edge_rows.get(edge_index) {
            Some(&raw) if raw != NO_SHAPE => Some((raw >> 1, raw & 1 == 1)),
            _ => None,
        }
    }

    #[inline]
    fn row_range(&self, row: u32) -> std::ops::Range<usize> {
        let row = row as usize;
        if let Some(&end) = self.first_point.get(row + 1) {
            return self.first_point[row] as usize..end as usize;
        }
        self.changed_row_range(row)
    }

    #[cold]
    fn changed_row_range(&self, row: usize) -> std::ops::Range<usize> {
        let changes = self.changes.as_ref().expect("edge shape row exists");
        let row = row - self.first_point.len().saturating_sub(1);
        changes.first_point[row] as usize..changes.first_point[row + 1] as usize
    }

    #[inline]
    fn point(&self, index: usize) -> ShapePoint {
        if index >= self.lon_e7.len() {
            let changes = self.changes.as_ref().expect("edge shape point exists");
            return changes.points[index - self.lon_e7.len()];
        }
        ShapePoint {
            lon: f64::from(self.lon_e7[index]) / E7,
            lat: f64::from(self.lat_e7[index]) / E7,
            z: self.z.get(index).map_or(f64::NAN, |z| f64::from(*z)),
            share: f64::from(self.share[index]),
        }
    }

    /// The stored columns, for bundle writers: edge rows, row offsets,
    /// longitudes and latitudes in 1e-7 degrees, shares and elevations.
    #[allow(clippy::type_complexity)]
    pub fn columns(&self) -> (&[u32], &[u32], &[i32], &[i32], &[f32], &[f32]) {
        (
            &self.edge_rows,
            &self.first_point,
            &self.lon_e7,
            &self.lat_e7,
            &self.share,
            &self.z,
        )
    }

    /// The table over stored columns. Their lengths are checked against
    /// each other and the edge count; the values were checked when they
    /// were stored ([`Self::validate`]).
    pub fn from_columns(
        edge_rows: Column<u32>,
        first_point: Column<u32>,
        lon_e7: Column<i32>,
        lat_e7: Column<i32>,
        share: Column<f32>,
        z: Column<f32>,
        edge_count: usize,
    ) -> Result<Self, String> {
        let shapes = Self {
            edge_rows,
            first_point,
            lon_e7,
            lat_e7,
            share,
            z,
            changes: None,
        };
        shapes.validate_lengths(edge_count)?;
        Ok(shapes)
    }

    fn validate_lengths(&self, edge_count: usize) -> Result<(), String> {
        let points = self.lon_e7.len();
        if self.lat_e7.len() != points || self.share.len() != points {
            return Err("edge shape point columns differ in length".to_string());
        }
        if !self.z.is_empty() && self.z.len() != points {
            return Err("edge shape elevations do not match the points".to_string());
        }
        if self.edge_rows.len() > edge_count {
            return Err("edge shapes refer to more edges than the topology has".to_string());
        }
        let consistent = match (self.first_point.first(), self.first_point.last()) {
            (Some(first), Some(last)) => *first == 0 && *last as usize == points,
            _ => points == 0,
        };
        if !consistent {
            return Err("edge shape row offsets are inconsistent".to_string());
        }
        Ok(())
    }

    /// Checks the table against the edge count, reading every column.
    pub fn validate(&self, edge_count: usize) -> Result<(), String> {
        self.validate_lengths(edge_count)?;
        if self.first_point.windows(2).any(|pair| pair[0] > pair[1]) {
            return Err("edge shape row offsets are inconsistent".to_string());
        }
        let rows = self.row_count() as u32;
        if self
            .edge_rows
            .iter()
            .any(|raw| *raw != NO_SHAPE && raw >> 1 >= rows)
        {
            return Err("edge shape row out of range".to_string());
        }
        if self.share.iter().any(|share| !(0.0..=1.0).contains(share)) {
            return Err("edge shape share outside 0..1".to_string());
        }
        Ok(())
    }
}

/// Collects polylines in edge order.
#[derive(Debug, Default)]
pub struct EdgeShapesBuilder {
    shapes: EdgeShapes,
    any_height: bool,
}

impl EdgeShapesBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds the interior points of one polyline, in its own direction, and
    /// returns its row.
    pub fn push_row(&mut self, points: &[ShapePoint]) -> u32 {
        let shapes = &mut self.shapes;
        if shapes.first_point.is_empty() {
            shapes.first_point.push(0);
        }
        for point in points {
            shapes.lon_e7.push((point.lon * E7).round() as i32);
            shapes.lat_e7.push((point.lat * E7).round() as i32);
            shapes.share.push(point.share.clamp(0.0, 1.0) as f32);
            shapes.z.push(point.z as f32);
            self.any_height |= point.z.is_finite();
        }
        shapes.first_point.push(shapes.lon_e7.len() as u32);
        shapes.first_point.len() as u32 - 2
    }

    /// Gives `edge_index` the polyline `row`; `reversed` when the edge
    /// runs against the row's direction.
    pub fn set_edge(&mut self, edge_index: usize, row: u32, reversed: bool) {
        let rows = &mut self.shapes.edge_rows;
        if rows.len() <= edge_index {
            rows.make_mut().resize(edge_index + 1, NO_SHAPE);
        }
        rows[edge_index] = row << 1 | u32::from(reversed);
    }

    pub fn finish(mut self) -> EdgeShapes {
        if !self.any_height {
            self.shapes.z = Column::new();
        }
        self.shapes
    }
}

/// The points of one edge in travel direction, both nodes included.
#[derive(Clone)]
pub struct EdgePoints<'a> {
    topology: &'a TopologyBundle,
    from: u32,
    to: u32,
    /// Interior points in the stored row.
    interior: std::ops::Range<usize>,
    /// Whether travel direction runs against the stored row.
    reversed: bool,
    front: usize,
    back: usize,
}

impl EdgePoints<'_> {
    fn at(&self, position: usize) -> EdgePoint {
        let count = self.interior.len() + 2;
        let node = |node: u32, share: f64| {
            let node = &self.topology.nodes[node as usize];
            EdgePoint {
                lon: node.lon(),
                lat: node.lat(),
                z: node.z(),
                share,
            }
        };
        if position == 0 {
            return node(self.from, 0.0);
        }
        if position + 1 == count {
            return node(self.to, 1.0);
        }
        let shapes = &self.topology.edge_layers.shapes;
        let point = if self.reversed {
            shapes.point(self.interior.end - position)
        } else {
            shapes.point(self.interior.start + position - 1)
        };
        EdgePoint {
            lon: point.lon,
            lat: point.lat,
            z: point.z,
            share: if self.reversed {
                1.0 - point.share
            } else {
                point.share
            },
        }
    }
}

impl Iterator for EdgePoints<'_> {
    type Item = EdgePoint;

    fn next(&mut self) -> Option<EdgePoint> {
        if self.front >= self.back {
            return None;
        }
        self.front += 1;
        Some(self.at(self.front - 1))
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let len = self.back - self.front;
        (len, Some(len))
    }
}

impl DoubleEndedIterator for EdgePoints<'_> {
    fn next_back(&mut self) -> Option<EdgePoint> {
        if self.front >= self.back {
            return None;
        }
        self.back -= 1;
        Some(self.at(self.back))
    }
}

impl ExactSizeIterator for EdgePoints<'_> {}

impl TopologyBundle {
    /// Whether any edge of the topology has interior geometry.
    pub fn has_edge_shapes(&self) -> bool {
        !self.edge_layers.shapes.is_empty()
    }

    /// Whether the edge has points between its two nodes.
    #[inline]
    pub fn edge_has_interior(&self, edge_index: usize) -> bool {
        self.edge_layers.shapes.edge_row(edge_index).is_some()
    }

    /// The polyline row of the edge, which its opposite direction shares.
    /// `None` for a straight edge.
    #[inline]
    pub fn edge_shape_row(&self, edge_index: usize) -> Option<u32> {
        self.edge_layers
            .shapes
            .edge_row(edge_index)
            .map(|(row, _)| row)
    }

    /// The points of the edge in travel direction: its tail node, the
    /// interior points and its head node. A straight edge has two.
    #[inline]
    pub fn edge_points(&self, edge_index: usize) -> EdgePoints<'_> {
        let edge = &self.edge_layers.routing[edge_index];
        let (interior, reversed) = match self.edge_layers.shapes.edge_row(edge_index) {
            Some((row, reversed)) => (self.edge_layers.shapes.row_range(row), reversed),
            None => (0..0, false),
        };
        EdgePoints {
            topology: self,
            from: edge.from.0,
            to: edge.to.0,
            back: interior.len() + 2,
            interior,
            reversed,
            front: 0,
        }
    }

    /// The points of the edge in the direction of its stored polyline, and
    /// whether that is against the travel direction. The two directions of
    /// a two-way edge give the same points, so a computation on them (a
    /// projection, say) gives both directions the same result; a share `s`
    /// on these points is `1 - s` on the edge when the flag is set.
    pub fn edge_points_stored(&self, edge_index: usize) -> (EdgePoints<'_>, bool) {
        match self.edge_layers.shapes.edge_row(edge_index) {
            Some((_, true)) => {
                let edge = &self.edge_layers.routing[edge_index];
                let mut points = self.edge_points(edge_index);
                (points.from, points.to) = (edge.to.0, edge.from.0);
                points.reversed = false;
                (points, true)
            }
            _ => (self.edge_points(edge_index), false),
        }
    }

    /// The first two points of the edge: the direction in which it leaves
    /// its tail node.
    pub fn edge_first_segment(&self, edge_index: usize) -> [EdgePoint; 2] {
        let mut points = self.edge_points(edge_index);
        [
            points.next().expect("an edge has two points"),
            points.next().expect("an edge has two points"),
        ]
    }

    /// The last two points of the edge: the direction in which it arrives
    /// at its head node.
    pub fn edge_last_segment(&self, edge_index: usize) -> [EdgePoint; 2] {
        let mut points = self.edge_points(edge_index);
        let last = points.next_back().expect("an edge has two points");
        let before = points.next_back().expect("an edge has two points");
        [before, last]
    }

    /// The two consecutive points of the edge around `share`: the straight
    /// piece a position at that share lies on.
    pub fn edge_segment_at(&self, edge_index: usize, share: f64) -> [EdgePoint; 2] {
        let share = share.clamp(0.0, 1.0);
        let mut points = self.edge_points(edge_index);
        let mut previous = points.next().expect("an edge has two points");
        let mut next = points.next().expect("an edge has two points");
        for following in points {
            if share <= next.share {
                break;
            }
            previous = next;
            next = following;
        }
        [previous, next]
    }

    /// The point at `share` of the edge, interpolated between the two
    /// points around it. The elevation is interpolated when both have one.
    pub fn edge_point_at(&self, edge_index: usize, share: f64) -> EdgePoint {
        let share = share.clamp(0.0, 1.0);
        let mut points = self.edge_points(edge_index);
        let mut previous = points.next().expect("an edge has two points");
        for next in points {
            if share <= next.share || next.share >= 1.0 {
                return interpolate(previous, next, share);
            }
            previous = next;
        }
        previous
    }

    /// Appends the geometry of the edge between two shares, in travel
    /// direction, as `[lon, lat, z]` with zero for an unknown elevation.
    /// The points at the two shares themselves are appended when
    /// `include_start` and `include_end` are set.
    pub fn push_edge_geometry(
        &self,
        edge_index: usize,
        from_share: f64,
        to_share: f64,
        include_start: bool,
        include_end: bool,
        out: &mut Vec<[f64; 3]>,
    ) {
        let as_array = |point: EdgePoint| [point.lon, point.lat, point.z_or_zero()];
        if !self.edge_has_interior(edge_index) && from_share <= 0.0 && to_share >= 1.0 {
            let [from, to] = self.edge_first_segment(edge_index);
            if include_start {
                out.push(as_array(from));
            }
            if include_end {
                out.push(as_array(to));
            }
            return;
        }
        if include_start {
            out.push(as_array(self.edge_point_at(edge_index, from_share)));
        }
        for point in self.edge_points(edge_index) {
            if point.share > from_share && point.share < to_share {
                out.push(as_array(point));
            }
        }
        if include_end {
            out.push(as_array(self.edge_point_at(edge_index, to_share)));
        }
    }

    /// The whole geometry of the edge as `[lon, lat, z]`.
    pub fn edge_geometry(&self, edge_index: usize) -> Vec<[f64; 3]> {
        self.edge_points(edge_index)
            .map(|point| [point.lon, point.lat, point.z_or_zero()])
            .collect()
    }

    /// Longitude and latitude bounds of the edge: `[west, south, east,
    /// north]`.
    pub fn edge_bounds(&self, edge_index: usize) -> [f64; 4] {
        let mut bounds = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        for point in self.edge_points(edge_index) {
            bounds[0] = bounds[0].min(point.lon);
            bounds[1] = bounds[1].min(point.lat);
            bounds[2] = bounds[2].max(point.lon);
            bounds[3] = bounds[3].max(point.lat);
        }
        bounds
    }
}

fn interpolate(from: EdgePoint, to: EdgePoint, share: f64) -> EdgePoint {
    let span = to.share - from.share;
    let t = if span > 0.0 {
        ((share - from.share) / span).clamp(0.0, 1.0)
    } else {
        0.0
    };
    if t == 0.0 {
        return EdgePoint { share, ..from };
    }
    if t == 1.0 {
        return EdgePoint { share, ..to };
    }
    EdgePoint {
        lon: from.lon + (to.lon - from.lon) * t,
        lat: from.lat + (to.lat - from.lat) * t,
        z: if from.z.is_finite() && to.z.is_finite() {
            from.z + (to.z - from.z) * t
        } else {
            f64::NAN
        },
        share,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DirectedEdge, EdgeId, NodeId, TopologyEdgeLayers, TopologyNode};

    fn edge(id: u32, from: u32, to: u32) -> DirectedEdge {
        DirectedEdge {
            edge_id: EdgeId(id),
            from: NodeId(from),
            to: NodeId(to),
            source_way_id: 1,
            length_m: 100,
            ascent_m: 0.0,
            descent_m: 0.0,
            feature_row: crate::NO_FEATURE_ROW,
            source_direction: 0,
            temporal_rule_id: None,
            duration_s: None,
            road_class: Default::default(),
            surface: Default::default(),
            smoothness: Default::default(),
            access_mask: Default::default(),
            is_toll: false,
            max_speed_kph: None,
            lanes: None,
            name_index: None,
            flags: 0,
        }
    }

    fn fixture() -> TopologyBundle {
        let mut layers =
            TopologyEdgeLayers::from_directed_edges(&[edge(0, 0, 1), edge(1, 1, 0), edge(2, 0, 1)]);
        let mut builder = EdgeShapesBuilder::new();
        let row = builder.push_row(&[
            ShapePoint {
                lon: 6.001,
                lat: 53.001,
                z: f64::NAN,
                share: 0.25,
            },
            ShapePoint {
                lon: 6.002,
                lat: 53.001,
                z: f64::NAN,
                share: 0.75,
            },
        ]);
        builder.set_edge(0, row, false);
        builder.set_edge(1, row, true);
        layers.shapes = builder.finish();
        TopologyBundle {
            schema_version: crate::TOPOLOGY_BUNDLE_SCHEMA_VERSION,
            source_path: String::new(),
            nodes: vec![
                TopologyNode::new(6.0, 53.0, f64::NAN),
                TopologyNode::new(6.003, 53.0, f64::NAN),
            ]
            .into(),
            edge_layers: layers,
            turn_restrictions: Vec::new(),
            names: Vec::new(),
            edge_based_topology: Default::default(),
            spatial_index: None,
            node_component_ids: Vec::new().into(),
            edge_component_ids: Vec::new().into(),
            feature_attributes: Default::default(),
            temporal_rule_sets: Vec::new(),
            regions: Default::default(),
            elevation: Default::default(),
        }
    }

    #[test]
    fn both_directions_read_one_polyline() {
        let topology = fixture();
        topology.edge_layers.shapes.validate(3).unwrap();
        let forward = topology.edge_points(0).collect::<Vec<_>>();
        let reverse = topology.edge_points(1).collect::<Vec<_>>();
        assert_eq!(forward.len(), 4);
        assert_eq!(
            forward.iter().map(|point| point.share).collect::<Vec<_>>(),
            vec![0.0, 0.25, 0.75, 1.0]
        );
        for (forward, reverse) in forward.iter().zip(reverse.iter().rev()) {
            assert_eq!((forward.lon, forward.lat), (reverse.lon, reverse.lat));
            assert_eq!(forward.share, 1.0 - reverse.share);
        }
        assert_eq!(
            topology
                .edge_points(1)
                .rev()
                .map(|p| p.lon)
                .collect::<Vec<_>>(),
            forward.iter().map(|p| p.lon).collect::<Vec<_>>()
        );
        let (stored, reversed) = topology.edge_points_stored(1);
        assert!(reversed);
        assert_eq!(
            stored.map(|p| p.share).collect::<Vec<_>>(),
            [0.0, 0.25, 0.75, 1.0]
        );
        assert_eq!(topology.edge_shape_row(0), topology.edge_shape_row(1));

        // A straight edge has its two nodes.
        assert!(!topology.edge_has_interior(2));
        assert_eq!(topology.edge_points(2).len(), 2);
        assert_eq!(topology.edge_geometry(2).len(), 2);
    }

    #[test]
    fn a_share_maps_to_a_point_between_its_neighbours() {
        let topology = fixture();
        let middle = topology.edge_point_at(0, 0.5);
        assert!((middle.lon - 6.0015).abs() < 1e-12);
        assert_eq!(middle.lat, 53.001);
        assert_eq!(topology.edge_point_at(0, 0.0).lon, 6.0);
        assert_eq!(topology.edge_point_at(0, 1.0).lon, 6.003);
        assert_eq!(topology.edge_point_at(1, 0.25).lon, 6.002);

        let mut part = Vec::new();
        topology.push_edge_geometry(0, 0.5, 1.0, true, true, &mut part);
        assert_eq!(
            part.iter().map(|point| point[0]).collect::<Vec<_>>(),
            vec![middle.lon, 6.002, 6.003]
        );
        let [from, next] = topology.edge_first_segment(1);
        assert_eq!((from.lon, next.lon), (6.003, 6.002));
        let [before, last] = topology.edge_last_segment(1);
        assert_eq!((before.lon, last.lon), (6.001, 6.0));
        assert_eq!(topology.edge_bounds(0), [6.0, 53.0, 6.003, 53.001]);
    }
}
