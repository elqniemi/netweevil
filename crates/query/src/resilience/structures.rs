//! Bridges and tunnels of a network, found from the edge flags of the
//! import.
//!
//! A structure is a set of bridge edges, or of tunnel edges, that are
//! connected through nodes. The two directions of a two-way road share their
//! nodes, so they are one structure. The two carriageways of a motorway
//! bridge share no node, so each is a structure of its own.

use std::collections::BTreeMap;

use netweevil_core::{
    CompiledProfileBundle, EDGE_FLAG_BRIDGE, EDGE_FLAG_DELETED, EDGE_FLAG_TUNNEL, EdgeNameBundle,
    RoadClass, TopologyBundle, VehicleRestrictionKind,
};
use serde::{Deserialize, Serialize};

/// What a structure is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StructureKind {
    Bridge,
    Tunnel,
}

impl StructureKind {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Bridge => "bridge",
            Self::Tunnel => "tunnel",
        }
    }
}

/// One bridge or tunnel.
#[derive(Debug, Clone)]
pub struct Structure {
    /// `bridge-<way>` or `tunnel-<way>`, where `<way>` is the lowest OSM way
    /// id of the structure. The id is the same for every import of the same
    /// ways and for every profile.
    pub id: String,
    pub kind: StructureKind,
    /// OSM way ids, ascending.
    pub way_ids: Vec<i64>,
    /// Directed edges of both travel directions, ascending.
    pub edges: Vec<u32>,
    /// Length of the structure along the road in metres: the longer of its
    /// two travel directions.
    pub length_m: f64,
    /// The road class of its most important edge.
    pub road_class: RoadClass,
    /// `[west, south, east, north]`.
    pub bounds: [f64; 4],
}

impl Structure {
    /// The middle of the bounds, as `[lon, lat]`.
    pub fn center(&self) -> [f64; 2] {
        [
            (self.bounds[0] + self.bounds[2]) / 2.0,
            (self.bounds[1] + self.bounds[3]) / 2.0,
        ]
    }
}

/// The structures of one topology, and the structure of each edge.
#[derive(Debug, Default)]
pub struct StructureIndex {
    structures: Vec<Structure>,
    /// Position in `structures` of the structure of each flagged edge.
    edge_structure: rustc_hash::FxHashMap<u32, u32>,
    by_id: rustc_hash::FxHashMap<String, u32>,
    /// `(way id, edge)` of every edge, sorted.
    way_edges: Vec<(i64, u32)>,
}

fn find(parent: &mut [u32], mut node: u32) -> u32 {
    while parent[node as usize] != node {
        parent[node as usize] = parent[parent[node as usize] as usize];
        node = parent[node as usize];
    }
    node
}

fn road_class_rank(class: RoadClass) -> u8 {
    match class {
        RoadClass::Motorway => 0,
        RoadClass::Trunk => 1,
        RoadClass::Primary => 2,
        RoadClass::Secondary => 3,
        RoadClass::Tertiary => 4,
        RoadClass::Residential => 5,
        RoadClass::Service => 6,
        RoadClass::Track => 7,
        RoadClass::Ferry => 8,
        RoadClass::Path => 9,
        RoadClass::Unknown => 10,
    }
}

impl StructureIndex {
    /// Finds the structures of `topology`. A dataset from before the bridge
    /// and tunnel flags has none.
    pub fn build(topology: &TopologyBundle) -> Self {
        let edge_count = topology.edge_count();
        let mut way_edges = Vec::with_capacity(edge_count);
        let mut flagged = Vec::new();
        for edge in 0..edge_count {
            let routing = topology.routing_edge(edge);
            if routing.flags & EDGE_FLAG_DELETED != 0 {
                continue;
            }
            way_edges.push((topology.edge_source_way_id(edge), edge as u32));
            if routing.flags & (EDGE_FLAG_BRIDGE | EDGE_FLAG_TUNNEL) != 0 {
                flagged.push(edge as u32);
            }
        }
        way_edges.sort_unstable();

        // Union the flagged edges of one kind that meet in a node. The
        // union-find runs over the flagged edges; a map gives the first
        // flagged edge of each kind at a node.
        let mut parent = (0..flagged.len() as u32).collect::<Vec<_>>();
        let mut at_node = rustc_hash::FxHashMap::<(u32, bool), u32>::default();
        for (position, &edge) in flagged.iter().enumerate() {
            let routing = topology.routing_edge(edge as usize);
            let tunnel = routing.flags & EDGE_FLAG_BRIDGE == 0;
            for node in [routing.from.0, routing.to.0] {
                match at_node.entry((node, tunnel)) {
                    std::collections::hash_map::Entry::Occupied(known) => {
                        let (left, right) = (
                            find(&mut parent, *known.get()),
                            find(&mut parent, position as u32),
                        );
                        if left != right {
                            parent[left.max(right) as usize] = left.min(right);
                        }
                    }
                    std::collections::hash_map::Entry::Vacant(slot) => {
                        slot.insert(position as u32);
                    }
                }
            }
        }
        let mut groups = BTreeMap::<u32, Vec<u32>>::new();
        for position in 0..flagged.len() as u32 {
            let root = find(&mut parent, position);
            groups
                .entry(root)
                .or_default()
                .push(flagged[position as usize]);
        }

        let mut structures = groups
            .into_values()
            .map(|edges| {
                let kind = if topology.routing_edge(edges[0] as usize).flags & EDGE_FLAG_BRIDGE != 0
                {
                    StructureKind::Bridge
                } else {
                    StructureKind::Tunnel
                };
                let mut way_ids = edges
                    .iter()
                    .map(|&edge| topology.edge_source_way_id(edge as usize))
                    .collect::<Vec<_>>();
                way_ids.sort_unstable();
                way_ids.dedup();
                let (mut forward_m, mut reverse_m) = (0.0, 0.0);
                let mut bounds = [
                    f64::INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ];
                let mut road_class = RoadClass::Unknown;
                for &edge in &edges {
                    let edge = edge as usize;
                    let length = f64::from(topology.routing_edge(edge).length_m);
                    if topology.edge_source_direction(edge) < 0 {
                        reverse_m += length;
                    } else {
                        forward_m += length;
                    }
                    let edge_bounds = topology.edge_bounds(edge);
                    bounds[0] = bounds[0].min(edge_bounds[0]);
                    bounds[1] = bounds[1].min(edge_bounds[1]);
                    bounds[2] = bounds[2].max(edge_bounds[2]);
                    bounds[3] = bounds[3].max(edge_bounds[3]);
                    let class = topology.edge_profile(edge).road_class;
                    if road_class_rank(class) < road_class_rank(road_class) {
                        road_class = class;
                    }
                }
                Structure {
                    id: format!("{}-{}", kind.label(), way_ids[0]),
                    kind,
                    way_ids,
                    edges,
                    length_m: f64::max(forward_m, reverse_m),
                    road_class,
                    bounds,
                }
            })
            .collect::<Vec<_>>();
        // A way belongs to one structure, so the ids are unique. Sorting by
        // the lowest way id makes the order the same for every build.
        structures.sort_by_key(|structure| (structure.way_ids[0], structure.kind));
        let mut edge_structure = rustc_hash::FxHashMap::default();
        let mut by_id = rustc_hash::FxHashMap::default();
        for (position, structure) in structures.iter().enumerate() {
            by_id.insert(structure.id.clone(), position as u32);
            for &edge in &structure.edges {
                edge_structure.insert(edge, position as u32);
            }
        }
        Self {
            structures,
            edge_structure,
            by_id,
            way_edges,
        }
    }

    pub fn structures(&self) -> &[Structure] {
        &self.structures
    }

    pub fn len(&self) -> usize {
        self.structures.len()
    }

    pub fn is_empty(&self) -> bool {
        self.structures.is_empty()
    }

    pub fn get(&self, position: u32) -> &Structure {
        &self.structures[position as usize]
    }

    /// The position of the structure with this id.
    pub fn position(&self, id: &str) -> Option<u32> {
        self.by_id.get(id).copied()
    }

    /// The position of the structure that `edge` belongs to.
    pub fn of_edge(&self, edge: usize) -> Option<u32> {
        self.edge_structure.get(&(edge as u32)).copied()
    }

    /// The edges of an OSM way, in both directions.
    pub fn edges_of_way(&self, way_id: i64) -> impl Iterator<Item = u32> + '_ {
        let start = self.way_edges.partition_point(|&(way, _)| way < way_id);
        self.way_edges[start..]
            .iter()
            .take_while(move |&&(way, _)| way == way_id)
            .map(|&(_, edge)| edge)
    }

    /// Every OSM way of the network, ascending.
    pub fn way_ids(&self) -> impl Iterator<Item = i64> + '_ {
        let mut previous = None;
        self.way_edges
            .iter()
            .map(|&(way, _)| way)
            .filter(move |&way| {
                let first = previous != Some(way);
                previous = Some(way);
                first
            })
    }

    /// The structures in path order that `edge_indexes` passes, each once,
    /// with the distance in metres from the start of the path to the first
    /// edge of the structure.
    pub fn on_path(&self, topology: &TopologyBundle, edge_indexes: &[usize]) -> Vec<(u32, f64)> {
        let mut seen = rustc_hash::FxHashSet::default();
        let mut found = Vec::new();
        let mut distance_m = 0.0;
        for &edge in edge_indexes {
            if let Some(position) = self.of_edge(edge)
                && seen.insert(position)
            {
                found.push((position, distance_m));
            }
            distance_m += f64::from(topology.routing_edge(edge).length_m);
        }
        found
    }
}

/// The limits that OSM has on the edges of a structure, for the travel mode
/// of a profile: the lowest value of each kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct StructureLimits {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_height_m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_weight_t: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_width_m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_length_m: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_axle_load_t: Option<f64>,
}

impl StructureLimits {
    pub fn of(
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        structure: &Structure,
    ) -> Self {
        let table = &topology.edge_layers.vehicle_restrictions;
        let mut limits = Self::default();
        if table.is_empty() {
            return limits;
        }
        let mode = metrics.mode.access_bit();
        let lower = |slot: &mut Option<f64>, value: f64| {
            *slot = Some(slot.map_or(value, |known| known.min(value)));
        };
        for &edge in &structure.edges {
            for restriction in table.for_edge(edge as usize) {
                if !restriction.modes.contains(mode) {
                    continue;
                }
                match restriction.kind {
                    VehicleRestrictionKind::MaxHeightCm(value) => {
                        lower(&mut limits.max_height_m, f64::from(value) / 100.0)
                    }
                    VehicleRestrictionKind::MaxWidthCm(value) => {
                        lower(&mut limits.max_width_m, f64::from(value) / 100.0)
                    }
                    VehicleRestrictionKind::MaxLengthCm(value) => {
                        lower(&mut limits.max_length_m, f64::from(value) / 100.0)
                    }
                    VehicleRestrictionKind::MaxWeightKg(value) => {
                        lower(&mut limits.max_weight_t, f64::from(value) / 1000.0)
                    }
                    VehicleRestrictionKind::MaxAxleLoadKg(value) => {
                        lower(&mut limits.max_axle_load_t, f64::from(value) / 1000.0)
                    }
                    _ => {}
                }
            }
        }
        limits
    }
}

/// The name and the route number of a structure: the most frequent of each
/// over its edges. `names` is the edge-name bundle of the dataset; without
/// it the names of the topology are used and there is no route number.
pub fn structure_name_and_ref(
    topology: &TopologyBundle,
    names: Option<&EdgeNameBundle>,
    structure: &Structure,
) -> (Option<String>, Option<String>) {
    let mut name_counts = BTreeMap::<u32, usize>::new();
    let mut ref_counts = BTreeMap::<u32, usize>::new();
    for &edge in &structure.edges {
        if let Some(index) = topology.edge_name_index(edge as usize) {
            *name_counts.entry(index).or_default() += 1;
        }
        if let Some(reference) = names.and_then(|names| names.guidance(edge as usize).reference) {
            *ref_counts.entry(reference).or_default() += 1;
        }
    }
    let most = |counts: &BTreeMap<u32, usize>| {
        counts
            .iter()
            .max_by_key(|&(index, count)| (*count, std::cmp::Reverse(*index)))
            .map(|(&index, _)| index)
    };
    let name_list = names.map_or(topology.names.as_slice(), |names| names.names.as_slice());
    let name = most(&name_counts).and_then(|index| name_list.get(index as usize).cloned());
    let reference = most(&ref_counts)
        .and_then(|index| names.and_then(|names| names.string(Some(index))))
        .map(str::to_string);
    (name, reference)
}

/// The geometry of a structure: one line for each edge of one travel
/// direction (the forward direction of its ways, or the other one for ways
/// that have only that).
pub fn structure_lines(topology: &TopologyBundle, structure: &Structure) -> Vec<Vec<[f64; 2]>> {
    let forward_ways = structure
        .edges
        .iter()
        .filter(|&&edge| topology.edge_source_direction(edge as usize) >= 0)
        .map(|&edge| topology.edge_source_way_id(edge as usize))
        .collect::<rustc_hash::FxHashSet<_>>();
    structure
        .edges
        .iter()
        .filter(|&&edge| {
            topology.edge_source_direction(edge as usize) >= 0
                || !forward_ways.contains(&topology.edge_source_way_id(edge as usize))
        })
        .map(|&edge| {
            topology
                .edge_geometry(edge as usize)
                .into_iter()
                .map(|[lon, lat, _]| [lon, lat])
                .collect()
        })
        .collect()
}
