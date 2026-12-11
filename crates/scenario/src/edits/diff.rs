//! What differs between two states of the street network.

use std::collections::{BTreeMap, BTreeSet};

use netweevil_core::{EDGE_FLAG_DELETED, TopologyBundle, TurnRestriction, TurnRestrictionKind};
use rustc_hash::FxHashMap;
use serde::Serialize;
use serde_json::{Value, json};

use crate::StreetState;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    Added,
    Removed,
    Changed,
}

/// An edge that only one of the states has, or that differs. An edge is one
/// direction of a street.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EdgeDifference {
    pub state: ItemState,
    /// Id of an edge of the dataset. A new edge has none, because its number
    /// depends on the other edits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub highway: Value,
    pub length_m: f64,
    /// Old and new value of each property that differs.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub changes: BTreeMap<&'static str, [Value; 2]>,
    /// `[lon, lat]` in the direction of the edge, in the state that has it.
    pub line: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NodeDifference {
    pub state: ItemState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<u32>,
    /// Old and new position or traffic signal.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub changes: BTreeMap<&'static str, [Value; 2]>,
    pub at: [f64; 2],
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TurnDifference {
    pub state: ItemState,
    /// `ban` or `only`.
    pub rule: &'static str,
    /// The junction, or the first one of a restriction over several edges.
    pub at: [f64; 2],
    /// OSM relation of a restriction of the dataset.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relation: Option<i64>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Counts {
    pub added: usize,
    pub removed: usize,
    pub changed: usize,
}

impl Counts {
    fn add(&mut self, state: ItemState) {
        match state {
            ItemState::Added => self.added += 1,
            ItemState::Removed => self.removed += 1,
            ItemState::Changed => self.changed += 1,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct StateDifference {
    pub edges: Counts,
    pub nodes: Counts,
    pub turns: Counts,
    pub edge_items: Vec<EdgeDifference>,
    pub node_items: Vec<NodeDifference>,
    pub turn_items: Vec<TurnDifference>,
    /// The lists are cut at the limit; the counts are complete.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
}

/// One side of a comparison.
struct Side<'a> {
    state: &'a StreetState,
    topology: &'a TopologyBundle,
    names: &'a [String],
}

impl Side<'_> {
    fn exists(&self, edge: u32) -> bool {
        self.topology.routing_edge(edge as usize).flags & EDGE_FLAG_DELETED == 0
    }

    fn name(&self, edge: u32) -> Option<String> {
        let index = self.topology.edge_name_index(edge as usize)? as usize;
        let own = index.checked_sub(self.names.len());
        match own {
            Some(own) => self.state.edited.names.get(own).cloned(),
            None => Some(self.names[index].clone()),
        }
    }

    fn line(&self, edge: u32) -> Vec<[f64; 2]> {
        let points = self.topology.edge_points(edge as usize);
        points.map(|point| [point.lon, point.lat]).collect()
    }

    fn properties(&self, edge: u32) -> BTreeMap<&'static str, Value> {
        let topology = self.topology;
        let profile = topology.edge_profile(edge as usize);
        let routing = topology.routing_edge(edge as usize);
        let rules = routing
            .temporal_rule_id()
            .and_then(|id| topology.temporal_rule_sets.get(id as usize))
            .map_or(0, |set| set.rules.len());
        let mut costs = self.state.patch.adjustments().iter();
        BTreeMap::from([
            ("name", json!(self.name(edge))),
            ("highway", json!(profile.highway)),
            ("surface", json!(profile.surface)),
            ("smoothness", json!(profile.smoothness)),
            ("access", json!(modes(profile.access_mask.0))),
            ("destination_only", json!(modes(profile.destination_only.0))),
            ("time_rules", json!(rules)),
            ("toll", json!(profile.is_toll)),
            ("max_speed_kph", json!(profile.max_speed_kph)),
            ("lanes", json!(profile.lanes)),
            ("cost", json!(costs.any(|cost| cost.edge == edge))),
        ])
    }

    fn item(&self, edge: u32, state: ItemState) -> EdgeDifference {
        EdgeDifference {
            state,
            edge: (edge < self.state.patch.first_new_edge()).then_some(edge),
            name: self.name(edge),
            highway: json!(self.topology.edge_profile(edge as usize).highway),
            length_m: f64::from(self.topology.routing_edge(edge as usize).length_m),
            changes: BTreeMap::new(),
            line: self.line(edge),
        }
    }

    fn node(&self, node: u32) -> [f64; 2] {
        let node = &self.topology.nodes[node as usize];
        [node.lon(), node.lat()]
    }

    /// New edges by their line.
    fn new_edges(&self) -> FxHashMap<Vec<[u64; 2]>, Vec<u32>> {
        let mut edges = FxHashMap::<Vec<[u64; 2]>, Vec<u32>>::default();
        let first = self.state.patch.first_new_edge();
        for edge in first..self.topology.edge_count() as u32 {
            if self.exists(edge) {
                let line = self.line(edge);
                let key = line.iter().map(|point| point.map(f64::to_bits)).collect();
                edges.entry(key).or_default().push(edge);
            }
        }
        edges
    }
}

fn modes(bits: u16) -> Vec<&'static str> {
    [
        "car",
        "bicycle",
        "foot",
        "bus",
        "hgv",
        "taxi",
        "motorcycle",
        "moped",
    ]
    .into_iter()
    .enumerate()
    .filter(|(bit, _)| bits & 1 << bit != 0)
    .map(|(_, name)| name)
    .collect()
}

/// What `new` has that `old` does not, both states of one dataset. `names`
/// are the street names of the dataset. Each list holds at most `limit`
/// items.
pub fn difference(
    old: &StreetState,
    new: &StreetState,
    names: &[String],
    limit: usize,
) -> StateDifference {
    let side = |state| Side {
        state,
        topology: StreetState::topology(state),
        names,
    };
    let (old, new) = (side(old), side(new));
    let mut result = StateDifference::default();
    let first_new = old.state.patch.first_new_edge();

    let mut edges = Vec::new();
    let compare = |a: u32, b: u32| {
        let mut changes = BTreeMap::new();
        let (before, mut after) = (old.properties(a), new.properties(b));
        for (name, value) in before {
            let now = after.remove(name).unwrap_or_default();
            if now != value {
                changes.insert(name, [value, now]);
            }
        }
        if old.line(a) != new.line(b) {
            changes.insert("line", [json!(old.line(a)), json!(new.line(b))]);
        }
        (!changes.is_empty()).then(|| EdgeDifference {
            changes,
            ..new.item(b, ItemState::Changed)
        })
    };
    let touched = [&old, &new]
        .into_iter()
        .flat_map(|side| side.state.patch.edges())
        .copied()
        .filter(|&edge| edge < first_new)
        .collect::<BTreeSet<_>>();
    for edge in touched {
        match (old.exists(edge), new.exists(edge)) {
            (true, true) => edges.extend(compare(edge, edge)),
            (true, false) => edges.push(old.item(edge, ItemState::Removed)),
            (false, true) => edges.push(new.item(edge, ItemState::Added)),
            (false, false) => {}
        }
    }
    let (mut before, after) = (old.new_edges(), new.new_edges());
    let mut made = after.into_iter().collect::<Vec<_>>();
    made.sort_by_key(|(_, edges)| edges[0]);
    for (line, now) in made {
        let mut known = before.remove(&line).unwrap_or_default().into_iter();
        for edge in now {
            match known.next() {
                Some(a) => edges.extend(compare(a, edge)),
                None => edges.push(new.item(edge, ItemState::Added)),
            }
        }
        edges.extend(known.map(|edge| old.item(edge, ItemState::Removed)));
    }
    let mut gone = before.into_values().flatten().collect::<Vec<_>>();
    gone.sort_unstable();
    edges.extend(
        gone.into_iter()
            .map(|edge| old.item(edge, ItemState::Removed)),
    );
    for item in &edges {
        result.edges.add(item.state);
    }

    let base_nodes = old.state.patch.base().nodes.len() as u32;
    let mut nodes = Vec::new();
    let touched = [&old, &new]
        .into_iter()
        .flat_map(|side| {
            let edited = &side.state.edited;
            edited.moved.iter().chain(edited.signals.keys())
        })
        .copied()
        .filter(|&node| node < base_nodes)
        .collect::<BTreeSet<_>>();
    for node in touched {
        let mut changes = BTreeMap::new();
        let (a, b) = (old.node(node), new.node(node));
        if a != b {
            changes.insert("position", [json!(a), json!(b)]);
        }
        let signal = |side: &Side<'_>| side.state.edited.signals.get(&node).copied();
        if signal(&old) != signal(&new) {
            changes.insert("traffic_signal", [json!(signal(&old)), json!(signal(&new))]);
        }
        if !changes.is_empty() {
            nodes.push(NodeDifference {
                state: ItemState::Changed,
                node: Some(node),
                changes,
                at: b,
            });
        }
    }
    let new_nodes = |side: &Side<'_>| {
        let ids = base_nodes..side.topology.nodes.len() as u32;
        ids.map(|node| side.node(node).map(f64::to_bits))
            .collect::<BTreeSet<_>>()
    };
    let (before, after) = (new_nodes(&old), new_nodes(&new));
    for (state, nodes_of) in [
        (ItemState::Added, after.difference(&before)),
        (ItemState::Removed, before.difference(&after)),
    ] {
        nodes.extend(nodes_of.map(|at| NodeDifference {
            state,
            node: None,
            changes: BTreeMap::new(),
            at: at.map(f64::from_bits),
        }));
    }
    for item in &nodes {
        result.nodes.add(item.state);
    }

    let turns = |side: &Side<'_>| {
        let mut turns = BTreeMap::new();
        for restriction in side.topology.turn_restrictions.iter() {
            turns.insert(turn_key(side, restriction), restriction.clone());
        }
        turns
    };
    let mut turn_items = Vec::new();
    // A scenario without changes of turns shares the list of the dataset.
    if old.topology.turn_restrictions != new.topology.turn_restrictions {
        let (before, after) = (turns(&old), turns(&new));
        let mut collect = |state, side: &Side<'_>, own: &BTreeMap<_, _>, other: &BTreeMap<_, _>| {
            for (key, restriction) in own {
                if !other.contains_key(key) {
                    turn_items.push(turn_item(state, side, restriction));
                }
            }
        };
        collect(ItemState::Added, &new, &after, &before);
        collect(ItemState::Removed, &old, &before, &after);
    }
    for item in &turn_items {
        result.turns.add(item.state);
    }

    result.truncated = [edges.len(), nodes.len(), turn_items.len()]
        .into_iter()
        .any(|count| count > limit);
    edges.truncate(limit);
    nodes.truncate(limit);
    turn_items.truncate(limit);
    result.edge_items = edges;
    result.node_items = nodes;
    result.turn_items = turn_items;
    result
}

/// A restriction by the places of its edges, which both states share.
type TurnKey = (bool, u16, i64, Vec<[u64; 4]>);

fn turn_key(side: &Side<'_>, restriction: &TurnRestriction) -> TurnKey {
    let path = restriction
        .edge_path
        .iter()
        .map(|edge| {
            let routing = side.topology.routing_edge(edge.0 as usize);
            let [a, b] = side.node(routing.from.0).map(f64::to_bits);
            let [c, d] = side.node(routing.to.0).map(f64::to_bits);
            [a, b, c, d]
        })
        .collect();
    (
        restriction.kind == TurnRestrictionKind::OnlyTurn,
        restriction.mode_mask.0,
        restriction.relation_id,
        path,
    )
}

fn turn_item(state: ItemState, side: &Side<'_>, restriction: &TurnRestriction) -> TurnDifference {
    let first = side
        .topology
        .routing_edge(restriction.edge_path[0].0 as usize);
    TurnDifference {
        state,
        rule: match restriction.kind {
            TurnRestrictionKind::NoTurn => "ban",
            TurnRestrictionKind::OnlyTurn => "only",
        },
        at: side.node(first.to.0),
        relation: (restriction.relation_id != 0).then_some(restriction.relation_id),
    }
}

impl StateDifference {
    /// The items as features: lines for edges, points for nodes and turns.
    pub fn to_geojson(&self) -> Value {
        let mut features = Vec::new();
        let mut push = |what: &str, item: Value, geometry: Value| {
            let mut properties = item;
            if let Some(members) = properties.as_object_mut() {
                members.remove("line");
                members.remove("at");
                members.insert("what".into(), what.into());
            }
            features.push(json!({
                "type": "Feature", "geometry": geometry, "properties": properties,
            }));
        };
        for edge in &self.edge_items {
            let line = json!({"type": "LineString", "coordinates": edge.line});
            push("edge", json!(edge), line);
        }
        for node in &self.node_items {
            let point = json!({"type": "Point", "coordinates": node.at});
            push("node", json!(node), point);
        }
        for turn in &self.turn_items {
            let point = json!({"type": "Point", "coordinates": turn.at});
            push("turn", json!(turn), point);
        }
        json!({"type": "FeatureCollection", "features": features})
    }
}
