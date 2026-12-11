//! Writes a changed street network as OSM changes: the ways, nodes and turn
//! restrictions that an import would need to build the same network.

use std::collections::{BTreeMap, BTreeSet};

use netweevil_core::{
    AccessMask, EDGE_FLAG_DELETED, EDGE_FLAG_TARGET_TRAFFIC_SIGNAL, EdgeProfileAttributes,
    TemporalRule, TopologyBundle, TurnRestriction, TurnRestrictionKind,
};
use netweevil_ingest::network_edit::{
    ChangedObject, Member, MemberKind, ObjectAction, ObjectData, SourceNetwork, StreetClass,
    StreetDirection, TagMap, classify_street,
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;

use super::draft::project;
use super::ops::{SINGLE_MODES, values_to_tags};
use crate::{AccessValue, EdgeValues, ModeName, Result, ScenarioError, StreetState};

/// A change file and what it cannot say.
#[derive(Debug, Clone, Serialize)]
pub struct OsmExport {
    #[serde(skip)]
    pub objects: Vec<ChangedObject>,
    pub nodes: usize,
    pub ways: usize,
    pub relations: usize,
    /// Changes that OSM data has no words for. A dataset made from the file
    /// does not have them.
    pub not_exported: Vec<String>,
}

impl OsmExport {
    /// The text of the change file. Comments say what it leaves out.
    pub fn to_xml(&self) -> String {
        let text = netweevil_ingest::network_edit::write_osm_change(&self.objects);
        let notes = self
            .not_exported
            .iter()
            .map(|note| {
                format!(
                    "  <!-- not in this file: {} -->\n",
                    note.replace("--", "- -")
                )
            })
            .collect::<String>();
        match text.find("</osmChange>") {
            Some(end) => format!("{}{notes}{}", &text[..end], &text[end..]),
            None => text,
        }
    }
}

/// Attributes of a street in both directions, without travel time.
#[derive(Clone, Default)]
pub(super) struct State {
    forward: Option<Side>,
    reverse: Option<Side>,
}

#[derive(Clone)]
struct Side {
    attributes: EdgeProfileAttributes,
    flags: u32,
    rules: Vec<TemporalRule>,
}

impl Side {
    fn same(&self, other: &Self) -> bool {
        self.attributes.same_as(&other.attributes)
            && self.flags == other.flags
            && self.rules == other.rules
    }
}

impl State {
    pub(super) fn same(&self, other: &Self) -> bool {
        let same = |a: &Option<Side>, b: &Option<Side>| match (a, b) {
            (Some(a), Some(b)) => a.same(b),
            (None, None) => true,
            _ => false,
        };
        same(&self.forward, &other.forward) && same(&self.reverse, &other.reverse)
    }

    /// The state of the same street drawn in the other direction.
    pub(super) fn flipped(&self) -> Self {
        Self {
            forward: self.reverse.clone(),
            reverse: self.forward.clone(),
        }
    }

    pub(super) fn of_class(class: &StreetClass) -> Self {
        let side = |direction: &Option<StreetDirection>| {
            direction.as_ref().map(|direction| Side {
                attributes: direction.attributes,
                flags: direction.flags,
                rules: direction.rules.clone(),
            })
        };
        Self {
            forward: side(&class.forward),
            reverse: side(&class.reverse),
        }
    }
}

/// A piece of a way between two nodes of the topology.
struct Part {
    nodes: Vec<i64>,
    state: State,
    edges: [Option<u32>; 2],
    length_m: f64,
    duration_s: Option<f64>,
}

/// Parts that become one way.
struct Run {
    parts: Vec<Part>,
}

impl Run {
    fn nodes(&self) -> Vec<i64> {
        let mut nodes = vec![self.parts[0].nodes[0]];
        for part in &self.parts {
            nodes.extend_from_slice(&part.nodes[1..]);
        }
        nodes
    }

    fn length_m(&self) -> f64 {
        self.parts.iter().map(|part| part.length_m).sum()
    }
}

struct Exporter<'a> {
    state: &'a StreetState,
    base: &'a TopologyBundle,
    topology: &'a TopologyBundle,
    source: &'a SourceNetwork,
    next_id: i64,
    /// OSM ids of new topology nodes.
    node_ids: FxHashMap<u32, i64>,
    created: BTreeMap<i64, ([f64; 2], bool)>,
    /// The way that each edge of a written way belongs to.
    way_of: FxHashMap<u32, i64>,
    ways: Vec<ChangedObject>,
    not_exported: Vec<String>,
}

impl StreetState {
    /// The changes of geometry, attributes and turns as OSM objects.
    /// `source` are the source objects of the dataset.
    pub fn to_osm_changes(&self, source: &SourceNetwork) -> Result<OsmExport> {
        Exporter {
            state: self,
            base: self.patch.base(),
            topology: self.patch.topology(),
            source,
            next_id: source.least_id(),
            node_ids: FxHashMap::default(),
            created: BTreeMap::new(),
            way_of: FxHashMap::default(),
            ways: Vec::new(),
            not_exported: Vec::new(),
        }
        .run()
    }
}

impl Exporter<'_> {
    fn new_id(&mut self) -> i64 {
        self.next_id -= 1;
        self.next_id
    }

    fn run(mut self) -> Result<OsmExport> {
        let patch = &self.state.patch;
        if !patch.adjustments().is_empty() {
            self.not_exported.push(format!(
                "factors and amounts on the cost of {} edges",
                patch
                    .adjustments()
                    .iter()
                    .map(|adjustment| adjustment.edge)
                    .collect::<BTreeSet<_>>()
                    .len()
            ));
        }
        if !self.state.profiles.is_empty() {
            self.not_exported.push("changes of profiles".into());
        }
        let first_new = patch.first_new_edge();

        // Ways to write again, each with an edge of it, and nodes where a
        // way must end because a new turn restriction is there.
        let mut base_ways = BTreeMap::<i64, u32>::new();
        let mut breaks = FxHashSet::<u32>::default();
        for &edge in patch.edges().iter().filter(|&&edge| edge < first_new) {
            base_ways
                .entry(self.base.edge_source_way_id(edge as usize))
                .or_insert(edge);
        }
        for restriction in self.new_restrictions() {
            let path = &restriction.edge_path;
            for edge in path {
                let way = self.topology.edge_source_way_id(edge.0 as usize);
                if edge.0 < first_new {
                    base_ways.entry(way).or_insert(edge.0);
                }
            }
            for edge in &path[..path.len() - 1] {
                breaks.insert(self.topology.routing_edge(edge.0 as usize).to.0);
            }
        }

        let way_ids = base_ways.keys().copied().collect::<Vec<_>>();
        let moved = &self.state.edited.moved;
        let signals = &self.state.edited.signals;
        let base_nodes = self.base.nodes.len() as u32;
        let mut changed_nodes = moved
            .iter()
            .chain(signals.keys())
            .copied()
            .collect::<Vec<_>>();
        changed_nodes.retain(|&node| node < base_nodes);
        changed_nodes.sort_unstable();
        changed_nodes.dedup();
        let node_ids = changed_nodes
            .iter()
            .map(|&node| self.source.node_id(node))
            .collect::<Vec<_>>();
        let objects = self
            .source
            .read(&node_ids, &way_ids, &[])
            .map_err(|error| ScenarioError::invalid(format!("{error:#}")))?;

        for (&way, &edge) in &base_ways {
            let tags = &objects.ways[&way].tags;
            let parts = self.parts_of_source_way(way, edge)?;
            self.write_way(Some(way), tags, parts, &breaks);
        }
        self.new_ways(first_new, &breaks);

        let mut result = Vec::new();
        for (&id, &(position, signal)) in &self.created {
            let mut tags = TagMap::new();
            if signal {
                tags.insert("highway".into(), "traffic_signals".into());
            }
            result.push(node(ObjectAction::Create, id, position, tags));
        }
        for (&topology_node, &id) in changed_nodes.iter().zip(&node_ids) {
            let point = &self.topology.nodes[topology_node as usize];
            let found = objects.nodes.get(&id);
            let mut tags = found.map(|node| node.tags.clone()).unwrap_or_default();
            match signals.get(&topology_node) {
                Some(true) => {
                    tags.insert("highway".into(), "traffic_signals".into());
                }
                Some(false) if tags.get("highway").is_some_and(|v| v == "traffic_signals") => {
                    tags.remove("highway");
                }
                _ => {}
            }
            let position = [point.lon(), point.lat()];
            result.push(node(ObjectAction::Modify, id, position, tags));
        }
        result.append(&mut self.ways);
        let relations = self.relations()?;
        result.extend(relations);
        let count = |test: fn(&ObjectData) -> bool| {
            result.iter().filter(|object| test(&object.data)).count()
        };
        Ok(OsmExport {
            nodes: count(|data| matches!(data, ObjectData::Node { .. })),
            ways: count(|data| matches!(data, ObjectData::Way { .. })),
            relations: count(|data| matches!(data, ObjectData::Relation { .. })),
            objects: result,
            not_exported: self.not_exported,
        })
    }

    fn new_restrictions(&self) -> impl Iterator<Item = &TurnRestriction> {
        let known = self
            .base
            .turn_restrictions
            .iter()
            .filter(|restriction| restriction.relation_id == 0)
            .collect::<Vec<_>>();
        self.topology
            .turn_restrictions
            .iter()
            .filter(move |restriction| restriction.relation_id == 0 && !known.contains(restriction))
    }

    /// OSM id of a topology node; a new one is created on first use.
    fn node_id(&mut self, node: u32) -> i64 {
        if (node as usize) < self.base.nodes.len() {
            return self.source.node_id(node);
        }
        if let Some(&id) = self.node_ids.get(&node) {
            return id;
        }
        let id = self.new_id();
        let point = &self.topology.nodes[node as usize];
        let signal = self.state.edited.signals.get(&node) == Some(&true);
        self.created
            .insert(id, ([point.lon(), point.lat()], signal));
        self.node_ids.insert(node, id);
        id
    }

    /// The edges that stand for `edge` after all changes, in its direction.
    fn current(&self, edge: u32) -> Vec<u32> {
        let edited = &self.state.edited;
        let mut result = Vec::new();
        let mut open = vec![edge];
        while let Some(edge) = open.pop() {
            match edited.pieces.get(&edge) {
                Some(pieces) => open.extend(pieces.iter().rev()),
                None if edited.is_stand_in(edge) => {}
                None if self.topology.edge_is_deleted(edge as usize) => {}
                None => result.push(edge),
            }
        }
        result
    }

    fn side(&self, edge: u32) -> Option<Side> {
        let routing = self.topology.routing_edge(edge as usize);
        let mut attributes = self.topology.edge_profile(edge as usize);
        attributes.duration_s = None;
        let open = attributes.access_mask.0 | attributes.conditional_access.0;
        (open != 0).then(|| Side {
            attributes,
            flags: routing.flags & !(EDGE_FLAG_TARGET_TRAFFIC_SIGNAL | EDGE_FLAG_DELETED),
            rules: routing
                .temporal_rule_id()
                .and_then(|id| self.topology.temporal_rule_sets.get(id as usize))
                .map(|set| set.rules.clone())
                .unwrap_or_default(),
        })
    }

    /// The part of a street with `edge` in its forward direction, or with
    /// `backward` against it. `source` are the OSM nodes between the ends of
    /// the edge it came from.
    fn part(&mut self, edge: u32, backward: bool, source: Option<&[i64]>) -> Part {
        let twin = self
            .topology
            .opposite_edge(edge)
            .filter(|&twin| !self.topology.edge_is_deleted(twin as usize));
        let edges = if backward {
            [twin, Some(edge)]
        } else {
            [Some(edge), twin]
        };
        let routing = self.topology.routing_edge(edge as usize);
        let mut points = self
            .topology
            .edge_points(edge as usize)
            .map(|point| [point.lon, point.lat])
            .collect::<Vec<_>>();
        let (mut from, mut to) = (routing.from.0, routing.to.0);
        if backward {
            points.reverse();
            (from, to) = (to, from);
        }
        let mut nodes = vec![self.node_id(from)];
        match source {
            Some(inside) => nodes.extend_from_slice(inside),
            None => {
                for &position in &points[1..points.len() - 1] {
                    let id = self.new_id();
                    self.created.insert(id, (position, false));
                    nodes.push(id);
                }
            }
        }
        nodes.push(self.node_id(to));
        Part {
            nodes,
            state: State {
                forward: edges[0].and_then(|edge| self.side(edge)),
                reverse: edges[1].and_then(|edge| self.side(edge)),
            },
            edges,
            length_m: f64::from(routing.length_m),
            duration_s: self.topology.edge_profile(edge as usize).duration_s,
        }
    }

    /// The present parts of a way of the dataset, in the order of the way.
    fn parts_of_source_way(&mut self, way: i64, edge: u32) -> Result<Vec<Part>> {
        let ways = &self.base.edge_layers.source_way_ids;
        // The importer writes the edges of a way one after the other.
        let mut start = edge as usize;
        while start > 0 && ways[start - 1] == way {
            start -= 1;
        }
        let end = (edge as usize..ways.len())
            .find(|&index| ways[index] != way)
            .unwrap_or(ways.len());
        let mut pairs = Vec::<[Option<u32>; 2]>::new();
        for edge in start as u32..end as u32 {
            let backward = self.base.edge_source_direction(edge as usize) < 0;
            match pairs.last_mut() {
                Some([Some(forward), reverse @ None])
                    if backward && self.base.opposite_edge(*forward) == Some(edge) =>
                {
                    *reverse = Some(edge);
                }
                _ if backward => pairs.push([None, Some(edge)]),
                _ => pairs.push([Some(edge), None]),
            }
        }
        let source = self.source;
        let nodes = source.way_nodes(way).ok_or_else(|| {
            ScenarioError::internal(format!("way {way} is not in the source of the dataset"))
        })?;
        let mut cursor = 0;
        let mut parts = Vec::new();
        for pair in pairs {
            let (edge, backward) = match pair {
                [Some(edge), _] => (edge, false),
                [None, Some(edge)] => (edge, true),
                _ => continue,
            };
            let routing = self.base.routing_edge(edge as usize);
            let (mut from, mut to) = (routing.from.0, routing.to.0);
            if backward {
                (from, to) = (to, from);
            }
            let (from, to) = (source.node_id(from), source.node_id(to));
            // Nodes that the compaction of the dataset left out.
            let at = |id: i64, from: usize| {
                nodes[from..]
                    .iter()
                    .position(|&node| node == id)
                    .map(|p| p + from)
            };
            let first = at(from, cursor).unwrap_or(cursor);
            let last = at(to, first + 1).unwrap_or(first);
            cursor = last;
            let inside = nodes.get(first + 1..last).unwrap_or_default();

            let mut present = Vec::new();
            if let Some(forward) = pair[0] {
                present.extend(self.current(forward).into_iter().map(|edge| (edge, false)));
            }
            if let Some(reverse) = pair[1] {
                let mut edges = self.current(reverse);
                edges.reverse();
                for edge in edges {
                    let twin = self.topology.opposite_edge(edge);
                    if !present.iter().any(|&(other, _)| Some(other) == twin) {
                        present.push((edge, true));
                    }
                }
            }
            let shared = self.share_out(inside, &present);
            for (index, (edge, backward)) in present.into_iter().enumerate() {
                let inside = shared.as_ref().map(|shared| shared[index].as_slice());
                parts.push(self.part(edge, backward, inside));
            }
        }
        Ok(parts)
    }

    /// Divides the source nodes between two nodes of the topology over the
    /// parts that the street has there now. `None` when the street has
    /// another line.
    fn share_out(&self, inside: &[i64], present: &[(u32, bool)]) -> Option<Vec<Vec<i64>>> {
        let first_new = self.state.patch.first_new_edge();
        let tolerance = 2.0;
        let lines = present
            .iter()
            .map(|&(edge, backward)| {
                let points = self.topology.edge_points(edge as usize);
                let mut points = points
                    .map(|point| (point.lon, point.lat, 0.0))
                    .collect::<Vec<_>>();
                if backward {
                    points.reverse();
                }
                points
            })
            .collect::<Vec<_>>();
        let reshaped = |edge: u32| {
            edge < first_new
                && self.topology.edge_points(edge as usize).count()
                    != self.base.edge_points(edge as usize).count()
        };
        if inside.is_empty() && lines.iter().any(|line| line.len() > 2)
            || present.iter().any(|&(edge, _)| reshaped(edge))
        {
            return None;
        }
        let mut shared = vec![Vec::new(); present.len()];
        for &id in inside {
            let Some(position) = self.source.position(id) else {
                continue;
            };
            let nearest = lines
                .iter()
                .enumerate()
                .map(|(index, line)| (project(line, position).2, index))
                .min_by(|a, b| a.0.total_cmp(&b.0))?;
            if nearest.0 > tolerance + self.source_tolerance_m() {
                return None;
            }
            shared[nearest.1].push(id);
        }
        Some(shared)
    }

    /// How far the lines of the dataset may be from their source.
    fn source_tolerance_m(&self) -> f64 {
        self.source.tolerance_m()
    }

    /// Writes the ways of new streets.
    fn new_ways(&mut self, first_new: u32, breaks: &FxHashSet<u32>) {
        let edited = &self.state.edited;
        let mut ways = BTreeMap::<i64, Vec<Part>>::new();
        let mut done = FxHashSet::default();
        let tags = edited.way_tags.clone();
        let edges = edited.way_edges.clone();
        for (way, chain) in edges {
            for (edge, backward) in chain {
                let mut present = self.current(edge);
                if backward {
                    present.reverse();
                }
                for edge in present {
                    let twin = self.topology.opposite_edge(edge);
                    if edge < first_new
                        || done.contains(&edge)
                        || twin.is_some_and(|twin| done.contains(&twin))
                    {
                        continue;
                    }
                    done.insert(edge);
                    let part = self.part(edge, backward, None);
                    ways.entry(way).or_default().push(part);
                }
            }
        }
        // New ways count down, so the first street comes last.
        for (way, parts) in ways.into_iter().rev() {
            self.write_way(None, &tags[&way], parts, breaks);
        }
    }

    /// Writes the parts of one street as ways with equal attributes.
    fn write_way(
        &mut self,
        way: Option<i64>,
        tags: &TagMap,
        parts: Vec<Part>,
        breaks: &FxHashSet<u32>,
    ) {
        let breaks = breaks
            .iter()
            .map(|&node| self.node_id(node))
            .collect::<FxHashSet<_>>();
        let mut runs = Vec::<Run>::new();
        for part in parts {
            let start = part.nodes[0];
            match runs.last_mut() {
                Some(run)
                    if run.parts.last().is_some_and(|last| {
                        last.nodes.last() == Some(&start)
                            && last.state.same(&part.state)
                            && !breaks.contains(&start)
                    }) =>
                {
                    run.parts.push(part);
                }
                _ => runs.push(Run { parts: vec![part] }),
            }
        }
        runs.retain(|run| {
            let state = &run.parts[0].state;
            state.forward.is_some() || state.reverse.is_some()
        });
        let Some(longest) = (0..runs.len()).max_by(|&a, &b| {
            runs[a]
                .length_m()
                .total_cmp(&runs[b].length_m())
                .then(b.cmp(&a))
        }) else {
            if let Some(way) = way {
                self.ways.push(ChangedObject {
                    action: ObjectAction::Delete,
                    id: way,
                    data: ObjectData::Way { nodes: Vec::new() },
                    tags: TagMap::new(),
                });
            }
            return;
        };
        let class = classify_street(tags);
        let count = runs.len();
        for (index, run) in runs.into_iter().enumerate() {
            let keeps = way.filter(|_| index == longest);
            let id = keeps.unwrap_or_else(|| self.new_id());
            for part in &run.parts {
                for edge in part.edges.into_iter().flatten() {
                    self.way_of.insert(edge, id);
                }
            }
            let nodes = run.nodes();
            let state = &run.parts[0].state;
            let (mut new_tags, exact) = tags_for(tags, class.as_ref(), state);
            if !exact {
                self.not_exported.push(format!(
                    "way {id}: OSM tags cannot say its access, speeds or time rules exactly"
                ));
            }
            let timed = class
                .as_ref()
                .is_some_and(|class| class.duration_s.is_some());
            if timed && (count > 1 || keeps.is_none()) {
                let seconds = run
                    .parts
                    .iter()
                    .filter_map(|part| part.duration_s)
                    .sum::<f64>();
                new_tags.insert("duration:seconds".into(), format!("{seconds:.3}"));
            }
            if keeps.is_some()
                && new_tags == *tags
                && self.source.way_nodes(id) == Some(nodes.as_slice())
            {
                continue;
            }
            self.ways.push(ChangedObject {
                action: if keeps.is_some() {
                    ObjectAction::Modify
                } else {
                    ObjectAction::Create
                },
                id,
                data: ObjectData::Way { nodes },
                tags: new_tags,
            });
        }
    }

    fn way_of(&self, edge: u32) -> i64 {
        self.way_of
            .get(&edge)
            .copied()
            .unwrap_or_else(|| self.topology.edge_source_way_id(edge as usize))
    }

    /// Turn restrictions that changed, or whose ways have other ids now.
    fn relations(&mut self) -> Result<Vec<ChangedObject>> {
        let group = |restrictions: &[TurnRestriction]| {
            let mut groups = BTreeMap::<i64, Vec<TurnRestriction>>::new();
            for restriction in restrictions.iter().filter(|r| r.relation_id != 0) {
                groups
                    .entry(restriction.relation_id)
                    .or_default()
                    .push(restriction.clone());
            }
            groups
        };
        let mut result = Vec::new();
        let (old, new) = (
            group(&self.base.turn_restrictions),
            group(&self.topology.turn_restrictions),
        );
        let none = Vec::new();
        let changed = old
            .iter()
            .filter(|(id, old)| {
                let new = new.get(id).unwrap_or(&none);
                let moved = new.iter().flat_map(|r| &r.edge_path).any(|edge| {
                    self.way_of(edge.0) != self.topology.edge_source_way_id(edge.0 as usize)
                });
                moved || *old != new
            })
            .map(|(&id, _)| id)
            .collect::<Vec<_>>();
        let objects = self
            .source
            .read(&[], &[], &changed)
            .map_err(|error| ScenarioError::invalid(format!("{error:#}")))?;
        for id in changed {
            let Some(relation) = objects.relations.get(&id) else {
                self.not_exported
                    .push(format!("turn restriction {id}: it is not in the extract"));
                continue;
            };
            let current = new.get(&id).unwrap_or(&none);
            let Some(first) = current.first() else {
                result.push(ChangedObject {
                    action: ObjectAction::Delete,
                    tags: TagMap::new(),
                    ..relation.clone()
                });
                continue;
            };
            let members = self.members(&first.edge_path.iter().map(|e| e.0).collect::<Vec<_>>());
            let same = current.iter().all(|restriction| {
                let path = restriction
                    .edge_path
                    .iter()
                    .map(|e| e.0)
                    .collect::<Vec<_>>();
                self.members(&path) == members
            });
            if !same {
                self.not_exported.push(format!(
                    "turn restriction {id}: it holds for more than one pair of streets now"
                ));
            }
            let mut tags = relation.tags.clone();
            let modes = |list: &[TurnRestriction]| {
                list.iter()
                    .fold(0, |bits, restriction| bits | restriction.mode_mask.0)
            };
            let lifted = modes(&old[&id]) & !modes(current);
            if lifted != 0 {
                let mut except = tags
                    .get("except")
                    .map(|list| list.split(';').map(str::to_string).collect::<Vec<_>>())
                    .unwrap_or_default();
                except.extend(mode_keys(lifted).map(str::to_string));
                tags.insert("except".into(), except.join(";"));
            }
            result.push(ChangedObject {
                action: ObjectAction::Modify,
                id,
                data: ObjectData::Relation { members },
                tags,
            });
        }
        let added = self.new_restrictions().cloned().collect::<Vec<_>>();
        for restriction in added {
            let path = restriction
                .edge_path
                .iter()
                .map(|e| e.0)
                .collect::<Vec<_>>();
            let value = match restriction.kind {
                TurnRestrictionKind::NoTurn => "no_turn",
                TurnRestrictionKind::OnlyTurn => "only_turn",
            };
            let value = self.turn_name(value, path[path.len() - 2], path[path.len() - 1]);
            let mut tags = TagMap::from([("type".into(), "restriction".into())]);
            let mut modes = restriction.mode_mask.0 & AccessMask::ALL;
            if modes & AccessMask::MOTOR_VEHICLES == AccessMask::MOTOR_VEHICLES {
                tags.insert("restriction".into(), value.clone());
                modes &= !AccessMask::MOTOR_VEHICLES;
            }
            for key in mode_keys(modes) {
                tags.insert(format!("restriction:{key}"), value.clone());
            }
            let members = self.members(&path);
            let id = self.new_id();
            result.push(ChangedObject {
                action: ObjectAction::Create,
                id,
                data: ObjectData::Relation { members },
                tags,
            });
        }
        Ok(result)
    }

    /// `no_turn` as `no_left_turn` and so on.
    fn turn_name(&self, value: &str, from: u32, to: u32) -> String {
        let prefix = value.trim_end_matches("_turn");
        let direction = |edge: u32, last: bool| {
            let points = self.topology.edge_points(edge as usize);
            let points = points.map(|p| [p.lon, p.lat]).collect::<Vec<_>>();
            let pair = if last {
                [points[points.len() - 2], points[points.len() - 1]]
            } else {
                [points[0], points[1]]
            };
            let scale = pair[0][1].to_radians().cos();
            ((pair[1][0] - pair[0][0]) * scale, pair[1][1] - pair[0][1])
        };
        let (a, b) = (direction(from, true), direction(to, false));
        let angle = (a.0 * b.1 - a.1 * b.0)
            .atan2(a.0 * b.0 + a.1 * b.1)
            .to_degrees();
        let turn = match angle {
            angle if angle.abs() < 30.0 => "straight_on",
            angle if angle.abs() > 150.0 => "u_turn",
            angle if angle > 0.0 => "left_turn",
            _ => "right_turn",
        };
        format!("{prefix}_{turn}")
    }

    /// Members of a restriction over a path of edges.
    fn members(&self, path: &[u32]) -> Vec<Member> {
        let way = |edge: u32, role: &str| Member {
            kind: MemberKind::Way,
            id: self.way_of(edge),
            role: role.into(),
        };
        let mut members = vec![way(path[0], "from")];
        if path.len() == 2 {
            let node = self.topology.routing_edge(path[0] as usize).to.0;
            let id = match self.node_ids.get(&node) {
                Some(&id) => id,
                None => self.source.node_id(node),
            };
            members.push(Member {
                kind: MemberKind::Node,
                id,
                role: "via".into(),
            });
        }
        for &edge in &path[1..path.len() - 1] {
            let via = way(edge, "via");
            if members.last() != Some(&via) {
                members.push(via);
            }
        }
        members.push(way(path[path.len() - 1], "to"));
        members
    }
}

fn node(action: ObjectAction, id: i64, [lon, lat]: [f64; 2], tags: TagMap) -> ChangedObject {
    ChangedObject {
        action,
        id,
        data: ObjectData::Node { lon, lat },
        tags,
    }
}

fn mode_keys(modes: u16) -> impl Iterator<Item = &'static str> {
    [
        (AccessMask::CAR, "motorcar"),
        (AccessMask::HGV, "hgv"),
        (AccessMask::BUS, "bus"),
        (AccessMask::TAXI, "taxi"),
        (AccessMask::MOTORCYCLE, "motorcycle"),
        (AccessMask::MOPED, "moped"),
        (AccessMask::BICYCLE, "bicycle"),
        (AccessMask::FOOT, "foot"),
    ]
    .into_iter()
    .filter(move |(mode, _)| modes & mode != 0)
    .map(|(_, key)| key)
}

/// The values that turn the attributes `old` into `new` in each direction.
/// `None` when attributes alone cannot: a direction is new or gone, or the
/// time rules or the kind of the street differ.
pub(super) fn differences(old: &State, new: &State) -> Option<[EdgeValues; 2]> {
    let one = |old: &Option<Side>, new: &Option<Side>| -> Option<EdgeValues> {
        let (old, new) = match (old, new) {
            (None, None) => return Some(EdgeValues::default()),
            (Some(old), Some(new)) => (old, new),
            _ => return None,
        };
        let (a, b) = (&old.attributes, &new.attributes);
        if old.flags != new.flags
            || old.rules != new.rules
            || a.conditional_access != b.conditional_access
            || (a.max_speed_kph != b.max_speed_kph && b.max_speed_kph.is_none())
            || (a.lanes != b.lanes && b.lanes.is_none())
            || a.road_class != b.road_class && a.highway == b.highway
        {
            return None;
        }
        let access = SINGLE_MODES
            .into_iter()
            .filter(|mode| {
                let bits = mode.bits();
                a.access_mask.0 & bits != b.access_mask.0 & bits
                    || a.destination_only.0 & bits != b.destination_only.0 & bits
            })
            .map(|mode| (mode, access_of(b, mode)))
            .collect();
        Some(EdgeValues {
            max_speed_kph: b
                .max_speed_kph
                .filter(|_| a.max_speed_kph != b.max_speed_kph),
            lanes: b.lanes.filter(|_| a.lanes != b.lanes),
            highway: (a.highway != b.highway).then_some(b.highway),
            surface: (a.surface != b.surface).then_some(b.surface),
            smoothness: (a.smoothness != b.smoothness).then_some(b.smoothness),
            toll: (a.is_toll != b.is_toll).then_some(b.is_toll),
            access,
            ..Default::default()
        })
    };
    Some([
        one(&old.forward, &new.forward)?,
        one(&old.reverse, &new.reverse)?,
    ])
}

fn access_of(attributes: &EdgeProfileAttributes, mode: ModeName) -> AccessValue {
    match mode.bits() {
        bits if attributes.destination_only.0 & bits != 0 => AccessValue::Destination,
        bits if attributes.access_mask.0 & bits != 0 => AccessValue::Yes,
        _ => AccessValue::No,
    }
}

/// Changes `tags`, which an import classifies as `class`, so that they say
/// `state`. The flag tells whether they say it exactly.
fn tags_for(tags: &TagMap, class: Option<&StreetClass>, state: &State) -> (TagMap, bool) {
    let says = |tags: &TagMap| {
        classify_street(tags).is_some_and(|class| State::of_class(&class).same(state))
    };
    let present = class.map(State::of_class).unwrap_or_default();
    if present.same(state) {
        return (tags.clone(), true);
    }
    let mut result = tags.clone();
    let mut values = [EdgeValues::default(), EdgeValues::default()];
    let pairs = [
        (&present.forward, &state.forward),
        (&present.reverse, &state.reverse),
    ];
    for (values, (old, new)) in values.iter_mut().zip(pairs) {
        let Some(new) = new.as_ref().map(|side| &side.attributes) else {
            continue;
        };
        let old = old.as_ref().map(|side| side.attributes);
        let differs = |test: fn(&EdgeProfileAttributes, &EdgeProfileAttributes) -> bool| {
            old.as_ref().is_none_or(|old| test(old, new))
        };
        if differs(|a, b| a.highway != b.highway) {
            values.highway = Some(new.highway);
        }
        if differs(|a, b| a.surface != b.surface) {
            values.surface = Some(new.surface);
        }
        if differs(|a, b| a.smoothness != b.smoothness) {
            values.smoothness = Some(new.smoothness);
        }
        if differs(|a, b| a.is_toll != b.is_toll) {
            values.toll = Some(new.is_toll);
        }
        if differs(|a, b| a.max_speed_kph != b.max_speed_kph) {
            values.max_speed_kph = new.max_speed_kph;
        }
        if differs(|a, b| a.lanes != b.lanes) {
            values.lanes = new.lanes;
        }
    }
    if values_to_tags(&values[0], &values[1], &mut result).is_err() {
        return (result, false);
    }
    if says(&result) {
        return (result, true);
    }
    // Directions and access, from the plain forms to one with every mode.
    for (oneway, bicycle) in [
        ("yes", None),
        ("yes", Some("yes")),
        ("yes", Some("no")),
        ("-1", None),
        ("-1", Some("-1")),
        ("-1", Some("no")),
        ("no", None),
    ] {
        let mut tried = result.clone();
        tried.retain(|key, _| !key.starts_with("oneway"));
        tried.insert("oneway".into(), oneway.into());
        if let Some(bicycle) = bicycle {
            tried.insert("oneway:bicycle".into(), bicycle.into());
        }
        if says(&tried) {
            return (tried, true);
        }
    }
    let access = |side: &Option<Side>| EdgeValues {
        access: SINGLE_MODES
            .into_iter()
            .map(|mode| {
                let value = side.as_ref().map(|side| access_of(&side.attributes, mode));
                (mode, value.unwrap_or(AccessValue::No))
            })
            .collect(),
        ..Default::default()
    };
    result.retain(|key, _| !key.starts_with("oneway"));
    result.insert("oneway".into(), "no".into());
    let (forward, reverse) = (access(&state.forward), access(&state.reverse));
    let written = values_to_tags(&forward, &reverse, &mut result).is_ok();
    let exact = written && says(&result);
    (result, exact)
}
