//! A prepared edge index for snapping, including the interiors of long edges.

use std::sync::Arc;

use netweevil_core::{Column, EdgeTreeNode, TopologyBundle, geo::EARTH_RADIUS_M};
use rayon::prelude::*;

const LEAF_SIZE: usize = 16;
const METERS_PER_DEGREE: f64 = EARTH_RADIUS_M * std::f64::consts::PI / 180.0;
/// Subtrees over at least this many edges are built in parallel.
const PARALLEL_EDGES: usize = 16 * 1024;

/// The routable edges of one graph over a bounding-box tree. Graphs whose
/// routable edges are a subset of another graph's share that graph's tree
/// and keep a membership mask of their own. Queries return every edge of
/// the matched leaves (a superset of the edges within reach) and callers
/// test each edge exactly, so a larger tree with a mask answers like a tree
/// of the subset.
#[derive(Default)]
pub(crate) struct EdgeSpatialIndex {
    tree: Arc<EdgeTree>,
    /// Routable edges as a bitset; `None` when every indexed edge is.
    routable: Option<Arc<[u64]>>,
    /// Edges that a network patch closes and opens.
    patch: Option<Arc<IndexPatch>>,
}

struct IndexPatch {
    /// Indexed edges that are closed, sorted.
    closed: Vec<u32>,
    /// A tree over the opened edges, which the main tree may or may not
    /// hold.
    opened: EdgeTree,
    /// The opened edges, sorted.
    opened_edges: Vec<u32>,
}

/// A balanced tree, in memory or mapped from a compiled profile.
#[derive(Default)]
struct EdgeTree {
    nodes: Column<EdgeTreeNode>,
    /// Edges by leaf, ascending within each leaf.
    edge_ids: Column<u32>,
}

/// Bitset of the edges with a finite cost.
pub(crate) fn routable_edge_set(edge_costs: &[f64]) -> Vec<u64> {
    let mut words = vec![0_u64; edge_costs.len().div_ceil(64)];
    for (edge, cost) in edge_costs.iter().enumerate() {
        if cost.is_finite() {
            words[edge / 64] |= 1 << (edge % 64);
        }
    }
    words
}

/// Bitset of `edges`.
pub(crate) fn edge_set(edge_count: usize, edges: &[u32]) -> Vec<u64> {
    let mut words = vec![0_u64; edge_count.div_ceil(64)];
    for &edge in edges {
        words[edge as usize / 64] |= 1 << (edge % 64);
    }
    words
}

impl EdgeSpatialIndex {
    pub(crate) fn build(topology: &TopologyBundle, edge_costs: &[f64]) -> Self {
        let (nodes, edge_ids) = build_tree(topology, edge_costs);
        Self::from_tree(nodes.into(), edge_ids.into())
    }

    /// An index over a tree that [`build_tree`] made.
    pub(crate) fn from_tree(nodes: Column<EdgeTreeNode>, edge_ids: Column<u32>) -> Self {
        Self {
            tree: Arc::new(EdgeTree { nodes, edge_ids }),
            routable: None,
            patch: None,
        }
    }

    /// The edges of the tree, in tree order.
    pub(crate) fn indexed_edges(&self) -> &[u32] {
        &self.tree.edge_ids
    }

    /// This index's tree restricted to the edges of `routable`, which must
    /// be a subset of the indexed edges.
    pub(crate) fn restricted_to(&self, routable: Arc<[u64]>) -> Self {
        Self {
            tree: self.tree.clone(),
            routable: Some(routable),
            patch: None,
        }
    }

    /// This index without the edges `closed` and with the edges `opened`
    /// (both sorted). It works on an index that is not patched itself.
    pub(crate) fn patched(
        &self,
        topology: &TopologyBundle,
        closed: Vec<u32>,
        opened: Vec<u32>,
    ) -> Self {
        debug_assert!(self.patch.is_none());
        let (nodes, edge_ids) = build_tree_of(topology, opened.clone());
        Self {
            tree: self.tree.clone(),
            routable: self.routable.clone(),
            patch: Some(Arc::new(IndexPatch {
                closed,
                opened: EdgeTree {
                    nodes: nodes.into(),
                    edge_ids: edge_ids.into(),
                },
                opened_edges: opened,
            })),
        }
    }

    /// Keeps the routable edges of the main tree and adds those that a patch
    /// opened, which `opened` finds in their own tree.
    fn finish(&self, edges: &mut Vec<u32>, opened: impl FnOnce(&EdgeTree) -> Vec<u32>) {
        if self.routable.is_some() {
            edges.retain(|&edge| self.is_routable(edge));
        }
        if let Some(patch) = &self.patch {
            edges.retain(|edge| {
                patch.closed.binary_search(edge).is_err()
                    && patch.opened_edges.binary_search(edge).is_err()
            });
            edges.extend(opened(&patch.opened));
            edges.sort_unstable();
        }
    }

    fn is_routable(&self, edge: u32) -> bool {
        self.routable.as_ref().is_none_or(|words| {
            words
                .get(edge as usize / 64)
                .is_some_and(|word| word & (1 << (edge % 64)) != 0)
        })
    }

    pub(crate) fn candidates(&self, lon: f64, lat: f64, radius_m: f64) -> Vec<u32> {
        let mut edges = self.tree.candidates(lon, lat, radius_m);
        self.finish(&mut edges, |tree| tree.candidates(lon, lat, radius_m));
        edges
    }

    /// Indexed edges whose bounding box intersects `[west, south, east,
    /// north]`, in ascending edge order. The box of an edge covers its
    /// whole polyline, so no edge that enters the area is missed; an edge
    /// that only passes a corner of the area is included too.
    pub(crate) fn edges_in_bbox(&self, topology: &TopologyBundle, bbox: [f64; 4]) -> Vec<u32> {
        let mut edges = self.tree.edges_in_bbox(topology, bbox);
        self.finish(&mut edges, |tree| tree.edges_in_bbox(topology, bbox));
        edges
    }
}

/// An edge while the tree is built.
#[derive(Clone, Copy)]
struct Entry {
    /// The bounds of the whole polyline of the edge, which for a straight
    /// edge are those of its two nodes.
    bounds: [f64; 4],
    edge: u32,
}

const EMPTY_BOUNDS: [f64; 4] = [
    f64::INFINITY,
    f64::INFINITY,
    f64::NEG_INFINITY,
    f64::NEG_INFINITY,
];

fn union(left: [f64; 4], right: [f64; 4]) -> [f64; 4] {
    [
        left[0].min(right[0]),
        left[1].min(right[1]),
        left[2].max(right[2]),
        left[3].max(right[3]),
    ]
}

/// Number of nodes below the root of a tree over `edges` edges and of one
/// over `edges + 1`. The shape of a tree depends on its size only.
fn descendant_counts(edges: usize) -> (usize, usize) {
    let below = |count: usize, children: usize| if count <= LEAF_SIZE { 0 } else { 2 + children };
    if edges < LEAF_SIZE {
        return (0, 0);
    }
    let (half, half_up) = descendant_counts(edges / 2);
    if edges.is_multiple_of(2) {
        (below(edges, 2 * half), below(edges + 1, half + half_up))
    } else {
        (below(edges, half + half_up), below(edges + 1, 2 * half_up))
    }
}

/// The nodes and edge ids of a tree over the edges with a finite cost.
pub(crate) fn build_tree(
    topology: &TopologyBundle,
    edge_costs: &[f64],
) -> (Vec<EdgeTreeNode>, Vec<u32>) {
    let entries = edge_costs
        .par_iter()
        .enumerate()
        .filter(|(_, cost)| cost.is_finite())
        .map(|(edge, _)| tree_entry(topology, edge as u32))
        .collect::<Vec<_>>();
    build_tree_from(entries)
}

/// [`build_tree`] over a list of edges.
fn build_tree_of(topology: &TopologyBundle, edges: Vec<u32>) -> (Vec<EdgeTreeNode>, Vec<u32>) {
    let entries = edges
        .into_iter()
        .map(|edge| tree_entry(topology, edge))
        .collect();
    build_tree_from(entries)
}

fn tree_entry(topology: &TopologyBundle, edge: u32) -> Entry {
    Entry {
        bounds: topology.edge_bounds(edge as usize),
        edge,
    }
}

fn build_tree_from(mut entries: Vec<Entry>) -> (Vec<EdgeTreeNode>, Vec<u32>) {
    if entries.is_empty() {
        return Default::default();
    }
    let mut nodes = vec![EdgeTreeNode::default(); 1 + descendant_counts(entries.len()).0];
    let (root, below) = nodes.split_at_mut(1);
    build_node(&mut root[0], below, 1, &mut entries, 0);
    (nodes, entries.par_iter().map(|entry| entry.edge).collect())
}

/// Builds the subtree over `entries`, which start at `first_entry` of the
/// tree's edges. `below` holds its nodes under `node`, which start at
/// `first_below` of the tree's nodes: the two children, then the nodes below
/// the left one, then those below the right one.
fn build_node(
    node: &mut EdgeTreeNode,
    below: &mut [EdgeTreeNode],
    first_below: usize,
    entries: &mut [Entry],
    first_entry: usize,
) {
    let parallel = entries.len() >= PARALLEL_EDGES;
    let bounds = if parallel {
        entries
            .par_chunks(PARALLEL_EDGES / 4)
            .map(|chunk| {
                chunk
                    .iter()
                    .fold(EMPTY_BOUNDS, |bounds, entry| union(bounds, entry.bounds))
            })
            .reduce(|| EMPTY_BOUNDS, union)
    } else {
        entries
            .iter()
            .fold(EMPTY_BOUNDS, |bounds, entry| union(bounds, entry.bounds))
    };
    // This is no larger than any member edge's projection scale. Thus
    // distance to the box is a lower bound for the snapper's local metric,
    // including long edges spanning different latitudes.
    let longitude_scale = bounds[1]
        .abs()
        .max(bounds[3].abs())
        .to_radians()
        .cos()
        .max(0.0)
        * METERS_PER_DEGREE;
    node.bounds = bounds;
    node.longitude_scale = longitude_scale;
    if entries.len() <= LEAF_SIZE {
        entries.sort_unstable_by_key(|entry| entry.edge);
        node.first = first_entry as u32;
        node.count = entries.len() as u32;
        return;
    }
    let longitude_axis =
        (bounds[2] - bounds[0]) * longitude_scale >= (bounds[3] - bounds[1]) * METERS_PER_DEGREE;
    let axis = usize::from(!longitude_axis);
    let midpoint = entries.len() / 2;
    entries.select_nth_unstable_by(midpoint, |left, right| {
        let center = |entry: &Entry| entry.bounds[axis] + entry.bounds[axis + 2];
        center(left)
            .total_cmp(&center(right))
            .then_with(|| left.edge.cmp(&right.edge))
    });
    node.first = first_below as u32;
    node.count = 0;
    let (children, below) = below.split_at_mut(2);
    let (left, right) = children.split_at_mut(1);
    let (left_entries, right_entries) = entries.split_at_mut(midpoint);
    let left_count = descendant_counts(midpoint).0;
    let (left_below, right_below) = below.split_at_mut(left_count);
    let mut build_left = || {
        build_node(
            &mut left[0],
            left_below,
            first_below + 2,
            left_entries,
            first_entry,
        )
    };
    let mut build_right = || {
        build_node(
            &mut right[0],
            right_below,
            first_below + 2 + left_count,
            right_entries,
            first_entry + midpoint,
        )
    };
    if parallel {
        rayon::join(build_left, build_right);
    } else {
        build_left();
        build_right();
    }
}

impl EdgeTree {
    fn candidates(&self, lon: f64, lat: f64, radius_m: f64) -> Vec<u32> {
        let mut edges = Vec::new();
        if self.nodes.is_empty() {
            return edges;
        }
        // The balanced tree over u32 edge IDs is at most 29 levels deep.
        let mut stack = [0_u32; 64];
        let mut length = 1;
        let radius_squared = radius_m * radius_m;
        // The snapper measures in the frame of the point's latitude, so the
        // lower bound may not use a larger longitude scale than that.
        let point_scale = lat.to_radians().cos().max(0.0) * METERS_PER_DEGREE;
        while length != 0 {
            length -= 1;
            let node = &self.nodes[stack[length] as usize];
            let dx = (lon - lon.clamp(node.bounds[0], node.bounds[2]))
                * node.longitude_scale.min(point_scale);
            let dy = (lat - lat.clamp(node.bounds[1], node.bounds[3])) * METERS_PER_DEGREE;
            if dx * dx + dy * dy > radius_squared {
                continue;
            }
            if node.count != 0 {
                edges.extend_from_slice(
                    &self.edge_ids[node.first as usize..(node.first + node.count) as usize],
                );
            } else {
                stack[length] = node.first;
                stack[length + 1] = node.first + 1;
                length += 2;
            }
        }
        // Candidate order must not change equal-distance snapping tie breaks.
        edges.sort_unstable();
        edges
    }

    fn edges_in_bbox(&self, topology: &TopologyBundle, bbox: [f64; 4]) -> Vec<u32> {
        let [west, south, east, north] = bbox;
        let intersects = |bounds: [f64; 4]| {
            bounds[0] <= east && bounds[2] >= west && bounds[1] <= north && bounds[3] >= south
        };
        let mut edges = Vec::new();
        if self.nodes.is_empty() {
            return edges;
        }
        let mut stack = [0_u32; 64];
        let mut length = 1;
        while length != 0 {
            length -= 1;
            let node = &self.nodes[stack[length] as usize];
            if !intersects(node.bounds) {
                continue;
            }
            if node.count != 0 {
                for &edge_id in
                    &self.edge_ids[node.first as usize..(node.first + node.count) as usize]
                {
                    if intersects(topology.edge_bounds(edge_id as usize)) {
                        edges.push(edge_id);
                    }
                }
            } else {
                stack[length] = node.first;
                stack[length + 1] = node.first + 1;
                length += 2;
            }
        }
        edges.sort_unstable();
        edges
    }
}

#[cfg(test)]
mod tests;
