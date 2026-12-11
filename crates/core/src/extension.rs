//! Networks with nodes and edges added to an imported one.
//!
//! A [`TopologyExtension`] lists new nodes and edges, nodes that moved, and
//! edges with another shape. [`TopologyBundle::extended`] gives the changed
//! network. Every node and edge keeps its index; new ones follow at the end
//! of each array, and a deleted edge stays in place, closed and marked with
//! [`EDGE_FLAG_DELETED`](crate::EDGE_FLAG_DELETED). Arrays in mapped files
//! share every memory page that does not change, so the changed network
//! costs time and memory for the change and not for the dataset.

use std::sync::{Arc, OnceLock};

use bytemuck::Pod;

use crate::graph::NO_NAME;
use crate::{
    Column, EdgeBasedTopology, EdgeProfileAttributes, EdgeShapeEdits, NO_ADMIN_AREA,
    NO_FEATURE_ROW, NO_TIMEZONE, RoutingEdge, TopologyBundle, TopologyNode, VehicleRestriction,
};

/// Length above which [`TopologyBundle::long_edges`] lists an edge.
pub const LONG_EDGE_M: u32 = 400;

/// A node that the imported network does not have.
#[derive(Debug, Clone, Copy)]
pub struct AddedNode {
    pub node: TopologyNode,
    /// A node of the imported network close by, whose administrative area
    /// and time zone the new one takes.
    pub near: Option<u32>,
}

/// Length, heights and shape of an edge.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdgeMeasures {
    pub length_m: u32,
    pub ascent_m: f32,
    pub descent_m: f32,
    /// Steepest uphill and downhill grade in permille.
    pub max_grades_permille: (u16, u16),
}

/// An edge that the imported network does not have.
#[derive(Debug, Clone)]
pub struct AddedEdge {
    /// Endpoints, length, flags and time rule.
    pub routing: RoutingEdge,
    pub measures: EdgeMeasures,
    pub attributes: EdgeProfileAttributes,
    pub source_way_id: i64,
    pub source_direction: i8,
    pub feature_row: u32,
    pub name_index: Option<u32>,
    pub vehicle_restrictions: Vec<VehicleRestriction>,
}

/// What a changed network has more than, or places elsewhere than, the
/// imported one.
#[derive(Debug, Clone, Default)]
pub struct TopologyExtension {
    pub nodes: Vec<AddedNode>,
    pub edges: Vec<AddedEdge>,
    /// New positions of nodes of the imported network.
    pub moved_nodes: Vec<(u32, TopologyNode)>,
    /// New measures of edges of the imported network.
    pub remeasured: Vec<(u32, EdgeMeasures)>,
    /// New polylines of imported and added edges.
    pub shapes: EdgeShapeEdits,
}

impl TopologyExtension {
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
            && self.edges.is_empty()
            && self.moved_nodes.is_empty()
            && self.remeasured.is_empty()
            && self.shapes.edges.is_empty()
    }
}

/// Rows of an adjacency that differ from the arrays of an
/// [`EdgeBasedTopology`], and indexes that are built from the arrays on
/// first use.
#[derive(Debug, Clone, Default)]
pub struct AdjacencyRows {
    changed: Option<Arc<ChangedRows>>,
    /// Edges by head node, of the edges that the arrays cover.
    incoming: Arc<OnceLock<IncomingEdges>>,
    contiguous: Arc<OnceLock<Box<EdgeBasedTopology>>>,
    long_edges: Arc<OnceLock<Vec<u32>>>,
}

impl PartialEq for AdjacencyRows {
    fn eq(&self, other: &Self) -> bool {
        self.changed == other.changed
    }
}

impl Eq for AdjacencyRows {}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct ChangedRows {
    /// `(node, its outgoing edges)`, sorted by node.
    outgoing: Vec<(u32, Vec<u32>)>,
    /// `(node, its incoming edges)`, sorted by node.
    incoming: Vec<(u32, Vec<u32>)>,
}

impl ChangedRows {
    fn row(rows: &[(u32, Vec<u32>)], node: u32) -> Option<&[u32]> {
        let position = rows.binary_search_by_key(&node, |row| row.0).ok()?;
        Some(&rows[position].1)
    }
}

#[derive(Debug)]
struct IncomingEdges {
    first: Vec<u32>,
    edges: Vec<u32>,
}

/// The row of `node` in the array pair `(first, items)`; empty for a node
/// that the arrays do not cover.
fn row<'a>(first: &[u32], items: &'a [u32], node: usize) -> &'a [u32] {
    match (first.get(node), first.get(node + 1)) {
        (Some(&start), Some(&end)) => &items[start as usize..end as usize],
        _ => &[],
    }
}

impl TopologyBundle {
    /// The edges that leave `node`, in ascending order.
    #[inline]
    pub fn edges_from(&self, node: u32) -> &[u32] {
        let adjacency = &self.edge_based_topology;
        if let Some(changed) = &adjacency.rows.changed
            && let Some(row) = ChangedRows::row(&changed.outgoing, node)
        {
            return row;
        }
        row(
            &adjacency.node_first_out,
            &adjacency.node_edge_order,
            node as usize,
        )
    }

    /// The edges that a route can take after `edge`: those that leave its
    /// head node, the way back included.
    #[inline]
    pub fn edges_after(&self, edge: usize) -> &[u32] {
        let adjacency = &self.edge_based_topology;
        if adjacency.rows.changed.is_some() {
            return self.edges_from(self.edge_layers.routing[edge].to.0);
        }
        row(
            &adjacency.edge_transition_first_out,
            &adjacency.edge_transition_edges,
            edge,
        )
    }

    /// The edges that arrive at `node`, in ascending order. The first call
    /// for a dataset reads every edge once.
    pub fn edges_into(&self, node: u32) -> &[u32] {
        let adjacency = &self.edge_based_topology;
        if let Some(changed) = &adjacency.rows.changed
            && let Some(row) = ChangedRows::row(&changed.incoming, node)
        {
            return row;
        }
        let incoming = adjacency.rows.incoming.get_or_init(|| {
            let edges = adjacency.node_edge_order.len();
            let nodes = adjacency.node_first_out.len().saturating_sub(1);
            let heads = || {
                self.edge_layers.routing[..edges]
                    .iter()
                    .map(|edge| edge.to.0)
            };
            let mut first = vec![0_u32; nodes + 1];
            for head in heads() {
                first[head as usize + 1] += 1;
            }
            for node in 0..nodes {
                first[node + 1] += first[node];
            }
            let mut next = first.clone();
            let mut items = vec![0_u32; edges];
            for (edge, head) in heads().enumerate() {
                let slot = &mut next[head as usize];
                items[*slot as usize] = edge as u32;
                *slot += 1;
            }
            IncomingEdges {
                first,
                edges: items,
            }
        });
        row(&incoming.first, &incoming.edges, node as usize)
    }

    /// The edge of the opposite direction: from the head of `edge` to its
    /// tail, on the same source way and polyline if there are several.
    /// Deleted edges do not count.
    pub fn opposite_edge(&self, edge: u32) -> Option<u32> {
        let this = self.routing_edge(edge as usize);
        let way = self.edge_source_way_id(edge as usize);
        let shape = self.edge_shape_row(edge as usize);
        self.edges_from(this.to.0)
            .iter()
            .copied()
            .filter(|&other| {
                let opposite = self.routing_edge(other as usize);
                other != edge
                    && opposite.to == this.from
                    && opposite.flags & crate::EDGE_FLAG_DELETED == 0
                    && self.edge_source_way_id(other as usize) == way
                    && self.edge_shape_row(other as usize) == shape
            })
            .min_by_key(|&other| {
                self.routing_edge(other as usize)
                    .length_m
                    .abs_diff(this.length_m)
            })
    }

    /// The edges of more than [`LONG_EDGE_M`] metres, ascending. A search by
    /// the nodes around a place misses them. The first call for a dataset
    /// reads every edge once.
    pub fn long_edges(&self) -> &[u32] {
        self.edge_based_topology.rows.long_edges.get_or_init(|| {
            let edges = self.edge_layers.routing.iter().enumerate();
            edges
                .filter(|(_, edge)| edge.length_m > LONG_EDGE_M)
                .map(|(edge, _)| edge as u32)
                .collect()
        })
    }

    /// Whether an edge was deleted after the import.
    #[inline]
    pub fn edge_is_deleted(&self, edge: usize) -> bool {
        self.edge_layers.routing[edge].flags & crate::EDGE_FLAG_DELETED != 0
    }

    /// The adjacency with every row in the arrays, for code that reads them
    /// as a whole. Arrays of the size of the dataset are built once for a
    /// topology with added edges.
    pub fn contiguous_adjacency(&self) -> &EdgeBasedTopology {
        let adjacency = &self.edge_based_topology;
        if adjacency.rows.changed.is_none() {
            return adjacency;
        }
        adjacency.rows.contiguous.get_or_init(|| {
            let routing = &self.edge_layers.routing;
            Box::new(EdgeBasedTopology::build(
                self.nodes.len(),
                routing.len(),
                |edge| (routing[edge].from.0, routing[edge].to.0),
            ))
        })
    }

    /// This network with the nodes and edges of `extension`.
    pub fn extended(&self, extension: &TopologyExtension) -> Self {
        let mut topology = self.clone();
        if extension.is_empty() {
            return topology;
        }
        let base_nodes = self.nodes.len();
        let added = extension.nodes.len();
        topology.nodes = {
            let mut nodes = self.nodes.private_copy_with_room(added);
            for &(node, position) in &extension.moved_nodes {
                nodes[node as usize] = position;
            }
            for added in &extension.nodes {
                nodes.push(added.node);
            }
            nodes.freeze()
        };
        let of_near = |values: &Column<u32>, none: u32| {
            if values.is_empty() {
                return values.clone();
            }
            append(
                values,
                extension.nodes.iter().map(|added| {
                    added
                        .near
                        .and_then(|node| values.get(node as usize).copied())
                        .unwrap_or(none)
                }),
            )
        };
        topology.regions.node_admin_area = of_near(&self.regions.node_admin_area, NO_ADMIN_AREA);
        topology.regions.node_timezone = of_near(&self.regions.node_timezone, NO_TIMEZONE);
        self.extend_node_index(&mut topology, extension);
        self.extend_edges(&mut topology, extension);
        topology.edge_based_topology.rows.long_edges = Arc::default();
        self.extend_adjacency(&mut topology, extension);
        topology.connect_components(extension, base_nodes, self);
        topology
    }

    fn extend_node_index(&self, topology: &mut Self, extension: &TopologyExtension) {
        let Some(index) = &self.spatial_index else {
            return;
        };
        let mut cells = index.cells.private_copy();
        let mut node_ids = index
            .node_ids
            .private_copy_with_room((extension.nodes.len() + extension.moved_nodes.len()) * 64);
        // A cell that gets a node moves behind the others with its list.
        let mut add = |node: u32, position: &TopologyNode| {
            let cell = index.cell_at(position.lon(), position.lat());
            let Some(entry) = cells.get_mut(cell) else {
                return;
            };
            let range = entry.node_start as usize..(entry.node_start + entry.node_len) as usize;
            let mut nodes = node_ids[range].to_vec();
            let position = nodes.partition_point(|&other| other < node);
            if nodes.get(position) == Some(&node) {
                return;
            }
            nodes.insert(position, node);
            entry.node_start = node_ids.len() as u32;
            entry.node_len = nodes.len() as u32;
            node_ids.extend_from_slice(&nodes);
        };
        for (offset, added) in extension.nodes.iter().enumerate() {
            add((self.nodes.len() + offset) as u32, &added.node);
        }
        for (node, position) in &extension.moved_nodes {
            add(*node, position);
        }
        for (node, _) in &extension.moved_nodes {
            let old = &self.nodes[*node as usize];
            let new = &topology.nodes[*node as usize];
            let cell = index.cell_at(old.lon(), old.lat());
            if cell == index.cell_at(new.lon(), new.lat()) {
                continue;
            }
            let Some(entry) = cells.get_mut(cell) else {
                continue;
            };
            let range = entry.node_start as usize..(entry.node_start + entry.node_len) as usize;
            if let Some(position) = node_ids[range.clone()].iter().position(|id| id == node) {
                node_ids.copy_within(
                    range.start + position + 1..range.end,
                    range.start + position,
                );
                entry.node_len -= 1;
            }
        }
        let index = topology.spatial_index.as_mut().expect("has an index");
        index.cells = cells.freeze();
        index.node_ids = node_ids.freeze();
    }

    fn extend_edges(&self, topology: &mut Self, extension: &TopologyExtension) {
        let base = &self.edge_layers;
        let edges = &extension.edges;
        let layers = &mut topology.edge_layers;
        layers.routing = {
            let mut routing = base.routing.private_copy_with_room(edges.len());
            for (edge, measures) in &extension.remeasured {
                routing[*edge as usize].length_m = measures.length_m;
            }
            for edge in edges {
                let mut entry = edge.routing;
                entry.length_m = edge.measures.length_m;
                routing.push(entry);
            }
            routing.freeze()
        };
        // Columns are empty when no edge of the dataset has a value.
        fn filled<T: Pod + Send + Sync>(
            column: &Column<T>,
            rows: usize,
            none: T,
            needed: bool,
        ) -> Option<Column<T>> {
            if column.len() == rows {
                Some(column.clone())
            } else {
                needed.then(|| Column::share(vec![none; rows]))
            }
        }
        let count = base.routing.len();
        let measures = || {
            extension
                .remeasured
                .iter()
                .map(|(_, measures)| measures)
                .chain(edges.iter().map(|edge| &edge.measures))
        };
        let climbs = measures().any(|one| one.ascent_m != 0.0 || one.descent_m != 0.0);
        if let (Some(ascent), Some(descent)) = (
            filled(&base.ascent_m, count, 0.0, climbs),
            filled(&base.descent_m, count, 0.0, climbs),
        ) {
            let write = |column: &Column<f32>, value: fn(&EdgeMeasures) -> f32| {
                let mut column = column.private_copy_with_room(edges.len());
                for (edge, measures) in &extension.remeasured {
                    column[*edge as usize] = value(measures);
                }
                for edge in edges {
                    column.push(value(&edge.measures));
                }
                column.freeze()
            };
            layers.ascent_m = write(&ascent, |measures| measures.ascent_m);
            layers.descent_m = write(&descent, |measures| measures.descent_m);
        }
        let grades = &self.elevation;
        if grades.edge_max_uphill_permille.len() == count && count > 0 {
            let write = |column: &Column<u16>, value: fn(&EdgeMeasures) -> u16| {
                let mut column = column.private_copy_with_room(edges.len());
                for (edge, measures) in &extension.remeasured {
                    column[*edge as usize] = value(measures);
                }
                for edge in edges {
                    column.push(value(&edge.measures));
                }
                column.freeze()
            };
            topology.elevation.edge_max_uphill_permille =
                write(&grades.edge_max_uphill_permille, |one| {
                    one.max_grades_permille.0
                });
            topology.elevation.edge_max_downhill_permille =
                write(&grades.edge_max_downhill_permille, |one| {
                    one.max_grades_permille.1
                });
        }
        let has_rows = edges.iter().any(|edge| edge.feature_row != NO_FEATURE_ROW);
        if let Some(rows) = filled(&base.feature_rows, count, NO_FEATURE_ROW, has_rows) {
            layers.feature_rows = append(&rows, edges.iter().map(|edge| edge.feature_row));
        }
        layers.source_way_ids = append(
            &base.source_way_ids,
            edges.iter().map(|edge| edge.source_way_id),
        );
        layers.source_directions = append(
            &base.source_directions,
            edges.iter().map(|edge| edge.source_direction),
        );
        layers.name_indexes = append(
            &base.name_indexes,
            edges.iter().map(|edge| edge.name_index.unwrap_or(NO_NAME)),
        );
        let rows = edges
            .iter()
            .map(|edge| layers.intern_profile(edge.attributes))
            .collect::<Vec<_>>();
        layers.profile_row_index = append(&base.profile_row_index, rows.into_iter());
        for (offset, edge) in edges.iter().enumerate() {
            let table = &mut layers.vehicle_restrictions;
            for restriction in &edge.vehicle_restrictions {
                let known = table.restrictions.iter().position(|one| one == restriction);
                let id = known.unwrap_or_else(|| {
                    table.restrictions.push(*restriction);
                    table.restrictions.len() - 1
                });
                table.edges.push((count + offset) as u32);
                table.edge_restrictions.push(id as u32);
            }
        }
        layers.shapes = base.shapes.changed(&extension.shapes);
    }

    fn extend_adjacency(&self, topology: &mut Self, extension: &TopologyExtension) {
        if extension.edges.is_empty() {
            return;
        }
        let known = self.edge_based_topology.rows.changed.as_deref();
        let mut changed = known.cloned().unwrap_or_default();
        let first = self.edge_count() as u32;
        let add = |rows: &mut Vec<(u32, Vec<u32>)>, node: u32, edge: u32, base: &[u32]| {
            let position = rows
                .binary_search_by_key(&node, |row| row.0)
                .unwrap_or_else(|position| {
                    rows.insert(position, (node, base.to_vec()));
                    position
                });
            rows[position].1.push(edge);
        };
        for (edge, added) in (first..).zip(&extension.edges) {
            let (from, to) = (added.routing.from.0, added.routing.to.0);
            add(&mut changed.outgoing, from, edge, self.edges_from(from));
            add(&mut changed.incoming, to, edge, self.edges_into(to));
        }
        topology.edge_based_topology.rows = AdjacencyRows {
            changed: Some(Arc::new(changed)),
            incoming: self.edge_based_topology.rows.incoming.clone(),
            ..Default::default()
        };
    }

    /// Gives new nodes a component and joins the components that new edges
    /// connect. The smaller one of two takes the number of the other.
    fn connect_components(
        &mut self,
        extension: &TopologyExtension,
        base_nodes: usize,
        base: &TopologyBundle,
    ) {
        if base.node_component_ids.len() != base_nodes || base_nodes == 0 {
            return;
        }
        // New nodes start with numbers of their own, from the top down, where
        // no import numbers a component.
        let mut ids = base
            .node_component_ids
            .private_copy_with_room(extension.nodes.len());
        for offset in 0..extension.nodes.len() as u32 {
            ids.push(u32::MAX - 1 - offset);
        }
        for edge in &extension.edges {
            let (from, to) = (edge.routing.from.0, edge.routing.to.0);
            let (left, right) = (ids[from as usize], ids[to as usize]);
            if left == right {
                continue;
            }
            let (nodes, is_from) = self.smaller_component(&ids, from, to);
            for node in nodes {
                ids[node as usize] = if is_from { right } else { left };
            }
        }
        self.node_component_ids = ids.freeze();
        if !base.edge_component_ids.is_empty() {
            let ids = (0..self.edge_count())
                .map(|edge| self.node_component_ids[self.edge_layers.routing[edge].from.0 as usize])
                .collect::<Vec<_>>();
            self.edge_component_ids = Column::share(ids);
        }
    }

    /// The nodes of this topology that share the component number of
    /// `from` or of `to` and hang together with it, whichever are fewer,
    /// and whether they are those of `from`.
    fn smaller_component(&self, ids: &[u32], from: u32, to: u32) -> (Vec<u32>, bool) {
        let mut sides = [from, to].map(|node| {
            (
                vec![node],
                std::collections::HashSet::from([node]),
                0_usize,
                ids[node as usize],
            )
        });
        loop {
            for (side, (nodes, seen, done, id)) in sides.iter_mut().enumerate() {
                let Some(&node) = nodes.get(*done) else {
                    return (std::mem::take(nodes), side == 0);
                };
                *done += 1;
                let neighbours = self
                    .edges_from(node)
                    .iter()
                    .map(|&edge| self.edge_layers.routing[edge as usize].to.0)
                    .chain(
                        self.edges_into(node)
                            .iter()
                            .map(|&edge| self.edge_layers.routing[edge as usize].from.0),
                    );
                for other in neighbours {
                    if ids[other as usize] == *id && seen.insert(other) {
                        nodes.push(other);
                    }
                }
            }
        }
    }
}

/// `column` with `values` behind it.
fn append<T: Pod + Send + Sync>(
    column: &Column<T>,
    values: impl ExactSizeIterator<Item = T>,
) -> Column<T> {
    if values.len() == 0 {
        return column.clone();
    }
    let mut copy = column.private_copy_with_room(values.len());
    for value in values {
        copy.push(value);
    }
    copy.freeze()
}

#[cfg(test)]
mod tests;
