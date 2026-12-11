//! Reads an osmChange file as operations of a network edit.
//!
//! Streets are compared piece by piece between junction nodes of the
//! dataset, so a file that only splits a way or gives it another id makes no
//! operation for the pieces that stay.

use std::collections::{BTreeMap, BTreeSet};

use netweevil_core::TopologyBundle;
use netweevil_ingest::network_edit::{
    ChangedObject, Member, MemberKind, ObjectAction, ObjectData, SourceNetwork, StreetClass,
    TagMap, classify_street,
};
use serde_json::{Value, json};

use super::ops::SINGLE_MODES;
use super::osm_export::{State, differences};
use crate::{ModeList, ModeName, Result, ScenarioError};

/// Operations of a change file, and what the file holds beside them.
#[derive(Debug, Clone, Default)]
pub struct OsmImport {
    pub operations: Vec<Value>,
    /// Objects that count for streets and that no operation can say.
    pub not_imported: Vec<String>,
    /// Objects that are not part of the street network.
    pub ignored: usize,
}

/// A way between two junction nodes of the dataset, or its free ends.
#[derive(Clone)]
struct Piece {
    nodes: Vec<i64>,
    place: Placed,
}

#[derive(Clone)]
enum Placed {
    /// Edges of the dataset in the direction of `nodes` and against it.
    Kept([Option<u32>; 2]),
    /// The operation that makes the piece.
    Made(String),
}

struct Importer<'a> {
    source: &'a SourceNetwork,
    topology: &'a TopologyBundle,
    prefix: &'a str,
    /// Positions of the nodes of the file.
    positions: BTreeMap<i64, [f64; 2]>,
    /// New nodes that have an operation of their own.
    named: BTreeSet<i64>,
    pieces: BTreeMap<i64, Vec<Piece>>,
    /// Edges that got a new edge in their place.
    replaced: BTreeSet<u32>,
    result: OsmImport,
}

/// `prefix` starts the ids of the operations, which must be new in the list
/// that they join.
pub fn from_osm_changes(
    source: &SourceNetwork,
    topology: &TopologyBundle,
    objects: &[ChangedObject],
    prefix: &str,
) -> Result<OsmImport> {
    let mut importer = Importer {
        source,
        topology,
        prefix,
        positions: BTreeMap::new(),
        named: BTreeSet::new(),
        pieces: BTreeMap::new(),
        replaced: BTreeSet::new(),
        result: OsmImport::default(),
    };
    importer.nodes(objects)?;
    importer.ways(objects)?;
    importer.relations(objects)?;
    Ok(importer.result)
}

fn read_error(error: impl std::fmt::Display) -> ScenarioError {
    ScenarioError::invalid(format!("{error:#}"))
}

fn is_signal(tags: &TagMap) -> bool {
    tags.get("highway").is_some_and(|v| v == "traffic_signals")
}

/// The nodes of a piece in the order that both of its directions share.
fn key(nodes: &[i64]) -> (Vec<i64>, bool) {
    let mut back = nodes.to_vec();
    back.reverse();
    if back.as_slice() < nodes {
        (back, true)
    } else {
        (nodes.to_vec(), false)
    }
}

impl Importer<'_> {
    fn push(&mut self, operation: Value) {
        self.result.operations.push(operation);
    }

    fn skip(&mut self, message: String) {
        self.result.not_imported.push(message);
    }

    fn position(&self, node: i64) -> Option<[f64; 2]> {
        let own = self.positions.get(&node).copied();
        own.or_else(|| self.source.position(node))
    }

    fn nodes(&mut self, objects: &[ChangedObject]) -> Result<()> {
        let mut uses = BTreeMap::<i64, usize>::new();
        for object in objects {
            if let ObjectData::Way { nodes } = &object.data
                && classify_street(&object.tags).is_some()
            {
                for &node in nodes {
                    *uses.entry(node).or_default() += 1;
                }
            }
        }
        let known = objects.iter().filter_map(|object| match object.data {
            ObjectData::Node { .. } => self.source.topology_node(object.id).map(|_| object.id),
            _ => None,
        });
        let before = self
            .source
            .read(&known.collect::<Vec<_>>(), &[], &[])
            .map_err(read_error)?;
        for object in objects {
            let ObjectData::Node { lon, lat } = object.data else {
                continue;
            };
            if object.action == ObjectAction::Delete {
                // The ways that had the node are in the file too.
                continue;
            }
            let (id, at) = (object.id, [lon, lat]);
            self.positions.insert(id, at);
            let signal = is_signal(&object.tags);
            if let Some(node) = self.source.topology_node(id) {
                if self.source.position(id) != Some(at) {
                    self.push(json!({"op": "move_node", "node": {"node": node}, "to": at}));
                }
                let before = before
                    .nodes
                    .get(&id)
                    .is_some_and(|old| is_signal(&old.tags));
                if signal != before {
                    self.push(json!({
                        "op": "set_node", "node": {"node": node}, "traffic_signal": signal,
                    }));
                }
            } else if self.source.position(id).is_some_and(|old| old != at) {
                self.skip(format!(
                    "node {id}: the dataset was compacted and does not have it as a node"
                ));
            } else if signal || uses.get(&id).is_some_and(|count| *count > 1) {
                self.named.insert(id);
                self.push(json!({
                    "id": format!("{}node{id}", self.prefix), "op": "add_node",
                    "at": {"lon": lon, "lat": lat, "snap": false}, "traffic_signal": signal,
                }));
            } else if !uses.contains_key(&id) {
                self.result.ignored += 1;
            }
        }
        Ok(())
    }

    /// Cuts a way at the nodes that the dataset has.
    fn cut(&self, nodes: &[i64]) -> Vec<Vec<i64>> {
        let mut pieces = Vec::new();
        let mut piece = Vec::new();
        for &node in nodes {
            piece.push(node);
            if piece.len() > 1 && self.source.topology_node(node).is_some() {
                pieces.push(std::mem::replace(&mut piece, vec![node]));
            }
        }
        if piece.len() > 1 {
            pieces.push(piece);
        }
        pieces
    }

    /// The edges of a piece of a way of the dataset, along its nodes and
    /// against them.
    fn edges(&self, way: i64, piece: &[i64]) -> [Option<u32>; 2] {
        let ends = [piece[0], piece[piece.len() - 1]].map(|id| self.source.topology_node(id));
        let [Some(from), Some(to)] = ends else {
            return [None, None];
        };
        let find = |from: u32, to: u32, backward: bool| {
            self.topology
                .edges_from(from)
                .iter()
                .copied()
                .find(|&edge| {
                    self.topology.routing_edge(edge as usize).to.0 == to
                        && self.topology.edge_source_way_id(edge as usize) == way
                        && (self.topology.edge_source_direction(edge as usize) < 0) == backward
                })
        };
        [find(from, to, false), find(to, from, true)]
    }

    fn ways(&mut self, objects: &[ChangedObject]) -> Result<()> {
        let ways = objects
            .iter()
            .filter_map(|object| match &object.data {
                ObjectData::Way { nodes } => Some((object, nodes)),
                _ => None,
            })
            .collect::<Vec<_>>();
        let known = ways.iter().map(|(way, _)| way.id);
        let known = known
            .filter(|&id| self.source.way_nodes(id).is_some())
            .collect::<Vec<_>>();
        let before = self.source.read(&[], &known, &[]).map_err(read_error)?;

        // Pieces of the old ways, with the class of their way.
        struct Old {
            edges: [Option<u32>; 2],
            class: usize,
            flipped: bool,
            used: bool,
        }
        let mut classes = Vec::<(StreetClass, State)>::new();
        let mut old = BTreeMap::<Vec<i64>, Old>::new();
        for &id in &known {
            let Some(class) = classify_street(&before.ways[&id].tags) else {
                continue;
            };
            let state = State::of_class(&class);
            classes.push((class, state));
            let nodes = self.source.way_nodes(id).unwrap_or_default().to_vec();
            for piece in self.cut(&nodes) {
                let edges = self.edges(id, &piece);
                let (nodes, flipped) = key(&piece);
                let piece = Old {
                    edges,
                    class: classes.len() - 1,
                    flipped,
                    used: false,
                };
                old.entry(nodes).or_insert(piece);
            }
        }

        let mut operations = Vec::new();
        for (way, nodes) in ways {
            let id = way.id;
            let class = match way.action {
                ObjectAction::Delete => None,
                _ => classify_street(&way.tags),
            };
            let Some(class) = class else {
                if known.contains(&id) {
                    self.pieces.insert(id, Vec::new());
                } else {
                    self.result.ignored += 1;
                }
                continue;
            };
            if let Some(unknown) = nodes.iter().find(|&&node| self.position(node).is_none()) {
                self.skip(format!(
                    "way {id}: node {unknown} is not in the file and not in the dataset"
                ));
                // The pieces of the old way stay as they are.
                for piece in self.cut(self.source.way_nodes(id).unwrap_or_default()) {
                    if let Some(old) = old.get_mut(&key(&piece).0) {
                        old.used = true;
                    }
                }
                continue;
            }
            let state = State::of_class(&class);
            let mut pieces = Vec::new();
            // Consecutive new pieces make one street.
            let mut run = Vec::<i64>::new();
            let mut runs = 0;
            let mut flush = |importer: &mut Self, run: &mut Vec<i64>| -> String {
                runs += 1;
                let suffix = if runs > 1 {
                    format!(".{runs}")
                } else {
                    String::new()
                };
                let name = format!("{}way{id}{suffix}", importer.prefix);
                if !run.is_empty() {
                    let points = run.iter().map(|&node| importer.point(node));
                    operations.push(json!({
                        "id": name, "op": "add_edge", "connect": "none",
                        "points": points.collect::<Vec<_>>(), "tags": way.tags,
                    }));
                    run.clear();
                }
                name
            };
            for piece in self.cut(nodes) {
                let (nodes, flipped) = key(&piece);
                let found = old.get_mut(&nodes).filter(|old| !old.used);
                let kept = found.and_then(|old| {
                    old.used = true;
                    let (before, old_state) = &classes[old.class];
                    let turned = old.flipped != flipped;
                    let now = if turned {
                        state.flipped()
                    } else {
                        state.clone()
                    };
                    let same_text = before.name == class.name
                        && before.vehicle_restrictions == class.vehicle_restrictions
                        && before.duration_s == class.duration_s;
                    let sets = differences(old_state, &now).filter(|_| same_text && !turned);
                    let same = same_text && old_state.same(&now);
                    if !same && sets.is_none() {
                        self.replaced.extend(old.edges.iter().flatten());
                        return None;
                    }
                    for (edge, set) in old.edges.iter().zip(sets.into_iter().flatten()) {
                        if let (Some(edge), false) = (edge, same || set == Default::default()) {
                            self.result.operations.push(json!({
                                "op": "set_edge", "edge": edge, "one_direction": true, "set": set,
                            }));
                        }
                    }
                    let [a, b] = old.edges;
                    Some(if turned { [b, a] } else { [a, b] })
                });
                match kept {
                    Some(edges) => {
                        if !run.is_empty() {
                            flush(self, &mut run);
                        }
                        pieces.push(Piece {
                            nodes: piece,
                            place: Placed::Kept(edges),
                        });
                    }
                    None => {
                        let start = if run.is_empty() { 0 } else { 1 };
                        run.extend_from_slice(&piece[start..]);
                        pieces.push(Piece {
                            nodes: piece,
                            place: Placed::Made(String::new()),
                        });
                    }
                }
            }
            if !run.is_empty() {
                flush(self, &mut run);
            }
            // The pieces of a run have the name of its operation.
            let mut number = 0;
            let mut inside = false;
            for piece in &mut pieces {
                match &mut piece.place {
                    Placed::Kept(_) => inside = false,
                    Placed::Made(name) => {
                        number += usize::from(!inside);
                        inside = true;
                        let suffix = if number > 1 {
                            format!(".{number}")
                        } else {
                            String::new()
                        };
                        *name = format!("{}way{id}{suffix}", self.prefix);
                    }
                }
            }
            self.pieces.insert(id, pieces);
        }
        // Old pieces that no way has any more, and those that were replaced.
        for piece in old.values() {
            let [a, b] = piece.edges;
            let replaced = piece
                .edges
                .iter()
                .flatten()
                .any(|edge| self.replaced.contains(edge));
            if (!piece.used || replaced)
                && let Some(edge) = a.or(b)
            {
                self.result
                    .operations
                    .push(json!({"op": "delete_edge", "edge": edge}));
            }
        }
        self.result.operations.append(&mut operations);
        Ok(())
    }

    fn point(&self, node: i64) -> Value {
        if let Some(node) = self.source.topology_node(node) {
            return json!({"node": node});
        }
        if self.named.contains(&node) {
            return json!({"ref": format!("{}node{node}", self.prefix)});
        }
        let [lon, lat] = self.position(node).unwrap_or_default();
        if self.source.position(node).is_some() && !self.positions.contains_key(&node) {
            // A bend that compaction took out of the dataset.
            return json!({"lon": lon, "lat": lat, "snap": true, "snap_m": 1.0});
        }
        json!({"lon": lon, "lat": lat, "snap": false})
    }

    fn relations(&mut self, objects: &[ChangedObject]) -> Result<()> {
        let mut changed = BTreeMap::new();
        for object in objects {
            if let ObjectData::Relation { members } = &object.data {
                let kind = object.tags.get("type").map(String::as_str);
                let counts = object.action == ObjectAction::Delete || kind == Some("restriction");
                if counts {
                    changed.insert(object.id, (object, members.clone()));
                } else {
                    self.result.ignored += 1;
                }
            }
        }
        let mut lifted = BTreeMap::<i64, Vec<Vec<u32>>>::new();
        let mut lost = BTreeSet::new();
        for restriction in self.topology.turn_restrictions.iter() {
            let path = restriction.edge_path.iter().map(|edge| edge.0);
            let path = path.collect::<Vec<_>>();
            if changed.contains_key(&restriction.relation_id) {
                lifted
                    .entry(restriction.relation_id)
                    .or_default()
                    .push(path);
            } else if path.iter().any(|edge| self.replaced.contains(edge)) {
                // It goes with the edge that was replaced; the new one needs
                // it again.
                lost.insert(restriction.relation_id);
            }
        }
        for (id, (object, _)) in &changed {
            let known = lifted.get(id);
            if object.action == ObjectAction::Delete && known.is_none() {
                self.result.ignored += 1;
            }
            for path in known.into_iter().flatten() {
                if path.iter().any(|edge| self.replaced.contains(edge)) {
                    continue;
                }
                match path.as_slice() {
                    [from, to] => {
                        let deleted = [from, to].into_iter().any(|edge| self.is_deleted(*edge));
                        if !deleted {
                            self.push(
                                json!({"op": "turn", "action": "allow", "from": from, "to": to}),
                            );
                        }
                    }
                    _ => self.skip(format!(
                        "turn restriction {id}: it runs over more than two streets"
                    )),
                }
            }
        }
        for (id, (object, members)) in &changed {
            if object.action != ObjectAction::Delete {
                self.restriction(*id, &object.tags, members)?;
            }
        }
        lost.remove(&0);
        let lost = lost.into_iter().collect::<Vec<_>>();
        let found = self.source.read(&[], &[], &lost).map_err(read_error)?;
        for id in lost {
            match found
                .relations
                .get(&id)
                .map(|relation| (&relation.tags, &relation.data))
            {
                Some((tags, ObjectData::Relation { members })) => {
                    self.restriction(id, tags, members)?;
                }
                _ => self.skip(format!("turn restriction {id}: it is not in the extract")),
            }
        }
        Ok(())
    }

    fn is_deleted(&self, edge: u32) -> bool {
        self.result.operations.iter().any(|operation| {
            let gone = operation["op"] == "delete_edge";
            let twin = self.topology.opposite_edge(edge);
            gone && (operation["edge"] == edge
                || twin.is_some_and(|twin| operation["edge"] == twin))
        })
    }

    /// The piece of a way at a node.
    fn piece_at(&self, way: i64, node: i64) -> Option<Piece> {
        let at = |piece: &Piece| piece.nodes.contains(&node);
        if let Some(pieces) = self.pieces.get(&way) {
            return pieces.iter().find(|piece| at(piece)).cloned();
        }
        let pieces = self.cut(self.source.way_nodes(way)?);
        let pieces = pieces.into_iter().map(|nodes| Piece {
            place: Placed::Kept(self.edges(way, &nodes)),
            nodes,
        });
        pieces.into_iter().find(at)
    }

    /// The edge of a piece, for a turn at `node`.
    fn edge_at(&self, piece: &Piece, node: i64) -> Option<Value> {
        match &piece.place {
            Placed::Kept([a, b]) => Some(json!(a.or(*b)?)),
            Placed::Made(name) => {
                let index = piece.nodes.iter().position(|&other| other == node)?;
                let other = match index {
                    0 => piece.nodes[1],
                    _ => piece.nodes[index - 1],
                };
                let ([a, b], [c, d]) = (self.position(node)?, self.position(other)?);
                Some(json!({"ref": name, "lon": (a + c) / 2.0, "lat": (b + d) / 2.0}))
            }
        }
    }

    fn restriction(&mut self, id: i64, tags: &TagMap, members: &[Member]) -> Result<()> {
        let skip = |why: &str| format!("turn restriction {id}: {why}");
        if tags.keys().any(|key| key.contains("conditional")) {
            self.skip(skip("it has time limits"));
            return Ok(());
        }
        let of = |role: &'static str| members.iter().filter(move |member| member.role == role);
        let vias = of("via").collect::<Vec<_>>();
        let [via] = vias.as_slice() else {
            self.skip(skip("it has not exactly one via node"));
            return Ok(());
        };
        if via.kind != MemberKind::Node {
            self.skip(skip("it runs over more than two streets"));
            return Ok(());
        }
        let mut rules = Vec::new();
        let except = tags.get("except").map_or("", String::as_str);
        for (key, value) in tags {
            let mode = match key.strip_prefix("restriction") {
                Some("") => ModeName::MotorVehicle,
                Some(suffix) => match suffix.strip_prefix(':').and_then(mode_of) {
                    Some(mode) => mode,
                    None => continue,
                },
                None => continue,
            };
            let action = match value.split_once('_') {
                Some(("no", _)) => "ban",
                Some(("only", _)) => "only",
                _ => continue,
            };
            let mut bits = mode.bits();
            for mode in except.split(';').filter_map(|mode| mode_of(mode.trim())) {
                bits &= !mode.bits();
            }
            let modes = SINGLE_MODES
                .into_iter()
                .filter(|mode| bits & mode.bits() != 0);
            let modes = ModeList(modes.collect());
            if !modes.is_empty() {
                rules.push((action, modes));
            }
        }
        for from in of("from") {
            for to in of("to") {
                let edges = [from, to].map(|member| {
                    let piece = self.piece_at(member.id, via.id)?;
                    self.edge_at(&piece, via.id)
                });
                let [Some(from), Some(to)] = edges else {
                    self.skip(skip("its streets do not meet at the via node"));
                    continue;
                };
                for (action, modes) in &rules {
                    let via = self.point(via.id);
                    self.push(json!({
                        "op": "turn", "action": action, "from": from, "to": to,
                        "via": via, "modes": modes,
                    }));
                }
            }
        }
        Ok(())
    }
}

fn mode_of(key: &str) -> Option<ModeName> {
    Some(match key {
        "vehicle" => ModeName::Vehicle,
        "motor_vehicle" => ModeName::MotorVehicle,
        "motorcar" => ModeName::Car,
        "bicycle" => ModeName::Bicycle,
        "foot" => ModeName::Foot,
        "bus" | "psv" => ModeName::Bus,
        "hgv" => ModeName::Hgv,
        "taxi" => ModeName::Taxi,
        "motorcycle" => ModeName::Motorcycle,
        "moped" => ModeName::Moped,
        _ => return None,
    })
}
