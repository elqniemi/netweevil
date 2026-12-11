use netweevil_core::{
    AccessMask, EdgeId, NodeId, RoutingEdge, TemporalEffect, TemporalRule, TemporalRuleSet,
    TurnRestriction, TurnRestrictionCondition, TurnRestrictionKind,
};
use osmpbfreader::{OsmId, Relation, Tags};
use std::collections::{BTreeSet, HashMap, HashSet};

use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use crate::classify::tag;
use crate::conditional::parse_conditional;
use crate::pbf::IdIndex;
use crate::scan::{PendingWay, RuleSetInterner};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) enum RestrictionKind {
    NoTurn,
    OnlyTurn,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct TurnRestrictionCandidate {
    pub(crate) relation_id: i64,
    pub(crate) from_way_id: i64,
    pub(crate) via: ViaSpec,
    pub(crate) to_way_id: i64,
    pub(crate) kind: RestrictionKind,
    pub(crate) mode_mask: AccessMask,
    /// Time condition, with its rule set already interned into the scan's
    /// temporal rule sets.
    pub(crate) condition: Option<TurnRestrictionCondition>,
}

type RestrictionKey = (Vec<u32>, u16, Option<TurnRestrictionCondition>);

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) enum ViaSpec {
    Node(i64),
    Ways(Vec<i64>),
}

/// The ways turn restrictions refer to: the only ones whose edges have to
/// be looked up.
pub(crate) struct RestrictionWays {
    /// Every way a candidate names.
    ids: FxHashSet<i64>,
    /// Nodes of the ways of candidates with a way as their via member.
    nodes: FxHashMap<i64, WayNodes>,
}

struct WayNodes {
    id: i64,
    node_ids: Vec<i64>,
}

impl RestrictionWays {
    /// Looks up the ways of `candidates` in `ways`, listing only their nodes
    /// that `keeps_node` accepts.
    pub(crate) fn new(
        candidates: &[TurnRestrictionCandidate],
        ways: &[PendingWay],
        keeps_node: impl Fn(i64) -> bool,
    ) -> Self {
        let mut ids = FxHashSet::default();
        let mut with_nodes = FxHashSet::default();
        for candidate in candidates {
            ids.extend([candidate.from_way_id, candidate.to_way_id]);
            if let ViaSpec::Ways(via) = &candidate.via {
                ids.extend(via);
                with_nodes.extend(via);
                with_nodes.extend([candidate.from_way_id, candidate.to_way_id]);
            }
        }
        let nodes = ways
            .iter()
            .filter(|way| with_nodes.contains(&way.osm_way_id))
            .map(|way| {
                let node_ids = way
                    .node_ids
                    .iter()
                    .copied()
                    .filter(|id| keeps_node(*id))
                    .collect();
                let id = way.osm_way_id;
                (id, WayNodes { id, node_ids })
            })
            .collect();
        Self { ids, nodes }
    }
}

/// The topology's edges as restrictions look them up.
pub(crate) struct RestrictionEdges<'a> {
    pub(crate) routing: &'a [RoutingEdge],
    pub(crate) source_way_ids: &'a [i64],
    /// Edges leaving each node, in index order.
    pub(crate) node_first_out: &'a [u32],
    pub(crate) node_edge_order: &'a [u32],
}

impl RestrictionEdges<'_> {
    fn leaving(&self, node: NodeId) -> impl Iterator<Item = EdgeId> + '_ {
        let node = node.0 as usize;
        self.node_edge_order
            [self.node_first_out[node] as usize..self.node_first_out[node + 1] as usize]
            .iter()
            .map(|&edge| EdgeId(edge))
    }
}

pub(crate) fn build_turn_restrictions(
    candidates: &[TurnRestrictionCandidate],
    ways: &RestrictionWays,
    node_ids: &IdIndex,
    edges: &RestrictionEdges<'_>,
) -> Vec<TurnRestriction> {
    let mut incoming_by_way_and_node: HashMap<(i64, NodeId), Vec<EdgeId>> = HashMap::new();
    let mut outgoing_by_way_and_node: HashMap<(i64, NodeId), Vec<EdgeId>> = HashMap::new();
    let mut edge_by_way_and_nodes: HashMap<(i64, NodeId, NodeId), EdgeId> = HashMap::new();
    // Edges of one way follow each other, so the membership of a way is
    // looked up once per run.
    let mut run = None;
    for (index, (edge, &way_id)) in edges.routing.iter().zip(edges.source_way_ids).enumerate() {
        let listed = match run {
            Some((id, listed)) if id == way_id => listed,
            _ => ways.ids.contains(&way_id),
        };
        run = Some((way_id, listed));
        if !listed {
            continue;
        }
        let edge_id = EdgeId(index as u32);
        incoming_by_way_and_node
            .entry((way_id, edge.to))
            .or_default()
            .push(edge_id);
        outgoing_by_way_and_node
            .entry((way_id, edge.from))
            .or_default()
            .push(edge_id);
        edge_by_way_and_nodes.insert((way_id, edge.from, edge.to), edge_id);
    }

    let way_lookup = &ways.nodes;
    let mut restrictions = Vec::new();
    let mut seen = HashSet::new();
    for candidate in candidates {
        match &candidate.via {
            ViaSpec::Node(via_node_id) => {
                let Some(via_node) = topology_node(node_ids, *via_node_id) else {
                    continue;
                };
                let Some(incoming_edges) =
                    incoming_by_way_and_node.get(&(candidate.from_way_id, via_node))
                else {
                    continue;
                };
                let Some(allowed_to_edges) =
                    outgoing_by_way_and_node.get(&(candidate.to_way_id, via_node))
                else {
                    continue;
                };
                expand_terminal_restrictions(
                    &mut restrictions,
                    &mut seen,
                    candidate,
                    incoming_edges,
                    &[],
                    via_node,
                    allowed_to_edges,
                    edges,
                );
            }
            ViaSpec::Ways(via_way_ids) => {
                if via_way_ids.is_empty() {
                    continue;
                }
                let Some(from_way) = way_lookup.get(&candidate.from_way_id) else {
                    continue;
                };
                let Some(to_way) = way_lookup.get(&candidate.to_way_id) else {
                    continue;
                };
                let Some(via_ways) = via_way_ids
                    .iter()
                    .map(|way_id| way_lookup.get(way_id))
                    .collect::<Option<Vec<_>>>()
                else {
                    continue;
                };
                let Some(shared_nodes) = via_shared_nodes(from_way, &via_ways, to_way) else {
                    continue;
                };
                let Some(entry_node) = topology_node(node_ids, shared_nodes[0]) else {
                    continue;
                };
                let Some(exit_node) = topology_node(node_ids, *shared_nodes.last().unwrap()) else {
                    continue;
                };
                let Some(incoming_edges) =
                    incoming_by_way_and_node.get(&(candidate.from_way_id, entry_node))
                else {
                    continue;
                };
                let Some(allowed_to_edges) =
                    outgoing_by_way_and_node.get(&(candidate.to_way_id, exit_node))
                else {
                    continue;
                };

                let mut via_edges = Vec::new();
                let mut valid = true;
                for (way, pair) in via_ways.iter().zip(shared_nodes.windows(2)) {
                    let Some(segment_edges) = way_edge_sequence_between(
                        way,
                        pair[0],
                        pair[1],
                        node_ids,
                        &edge_by_way_and_nodes,
                    ) else {
                        valid = false;
                        break;
                    };
                    via_edges.extend(segment_edges);
                }
                if !valid || via_edges.is_empty() {
                    continue;
                }

                expand_terminal_restrictions(
                    &mut restrictions,
                    &mut seen,
                    candidate,
                    incoming_edges,
                    &via_edges,
                    exit_node,
                    allowed_to_edges,
                    edges,
                );
                if candidate.kind == RestrictionKind::OnlyTurn {
                    expand_intermediate_only_turns(
                        &mut restrictions,
                        &mut seen,
                        candidate,
                        incoming_edges,
                        &via_edges,
                        entry_node,
                        edges,
                    );
                }
            }
        }
    }

    restrictions.sort_by_key(|restriction| {
        (
            restriction
                .edge_path
                .first()
                .map(|edge| edge.0)
                .unwrap_or_default(),
            restriction.edge_path.len(),
            restriction
                .edge_path
                .last()
                .map(|edge| edge.0)
                .unwrap_or_default(),
            restriction.mode_mask.0,
            restriction.relation_id,
        )
    });
    restrictions
}

fn expand_terminal_restrictions(
    restrictions: &mut Vec<TurnRestriction>,
    seen: &mut HashSet<RestrictionKey>,
    candidate: &TurnRestrictionCandidate,
    incoming_edges: &[EdgeId],
    via_edges: &[EdgeId],
    terminal_node: NodeId,
    allowed_to_edges: &[EdgeId],
    edges: &RestrictionEdges<'_>,
) {
    match candidate.kind {
        RestrictionKind::NoTurn => {
            for &from_edge in incoming_edges {
                for &to_edge in allowed_to_edges {
                    let mut edge_path = Vec::with_capacity(via_edges.len() + 2);
                    edge_path.push(from_edge);
                    edge_path.extend_from_slice(via_edges);
                    edge_path.push(to_edge);
                    push_restriction(restrictions, seen, candidate, edge_path);
                }
            }
        }
        RestrictionKind::OnlyTurn => {
            for &from_edge in incoming_edges {
                let mut prefix = Vec::with_capacity(via_edges.len() + 2);
                prefix.push(from_edge);
                prefix.extend_from_slice(via_edges);
                for to_edge in edges.leaving(terminal_node) {
                    if allowed_to_edges.contains(&to_edge) {
                        continue;
                    }
                    let mut edge_path = prefix.clone();
                    edge_path.push(to_edge);
                    push_restriction(restrictions, seen, candidate, edge_path);
                }
            }
        }
    }
}

fn expand_intermediate_only_turns(
    restrictions: &mut Vec<TurnRestriction>,
    seen: &mut HashSet<RestrictionKey>,
    candidate: &TurnRestrictionCandidate,
    incoming_edges: &[EdgeId],
    via_edges: &[EdgeId],
    entry_node: NodeId,
    edges: &RestrictionEdges<'_>,
) {
    for &from_edge in incoming_edges {
        let mut prefix = vec![from_edge];
        let mut current_node = entry_node;
        for &required_edge in via_edges {
            for other_edge in edges.leaving(current_node) {
                if other_edge == required_edge {
                    continue;
                }
                let mut edge_path = prefix.clone();
                edge_path.push(other_edge);
                push_restriction(restrictions, seen, candidate, edge_path);
            }
            prefix.push(required_edge);
            current_node = edges.routing[required_edge.0 as usize].to;
        }
    }
}

fn push_restriction(
    restrictions: &mut Vec<TurnRestriction>,
    seen: &mut HashSet<RestrictionKey>,
    candidate: &TurnRestrictionCandidate,
    edge_path: Vec<EdgeId>,
) {
    if edge_path.len() < 2 {
        return;
    }
    let key = (
        edge_path.iter().map(|edge| edge.0).collect::<Vec<_>>(),
        candidate.mode_mask.0,
        candidate.condition,
    );
    if seen.insert(key) {
        restrictions.push(TurnRestriction {
            relation_id: candidate.relation_id,
            kind: match candidate.kind {
                RestrictionKind::NoTurn => TurnRestrictionKind::NoTurn,
                RestrictionKind::OnlyTurn => TurnRestrictionKind::OnlyTurn,
            },
            edge_path,
            mode_mask: candidate.mode_mask,
            condition: candidate.condition,
        });
    }
}

fn via_shared_nodes(
    from_way: &WayNodes,
    via_ways: &[&WayNodes],
    to_way: &WayNodes,
) -> Option<Vec<i64>> {
    let mut shared = Vec::with_capacity(via_ways.len() + 1);
    let mut previous = from_way;
    for way in via_ways {
        shared.push(unique_shared_node(previous, way)?);
        previous = way;
    }
    shared.push(unique_shared_node(previous, to_way)?);
    Some(shared)
}

fn unique_shared_node(left: &WayNodes, right: &WayNodes) -> Option<i64> {
    let right_nodes = right.node_ids.iter().copied().collect::<HashSet<_>>();
    let shared = left
        .node_ids
        .iter()
        .copied()
        .filter(|node_id| right_nodes.contains(node_id))
        .collect::<BTreeSet<_>>();
    if shared.len() == 1 {
        shared.into_iter().next()
    } else {
        None
    }
}

/// The topology node of source node `id`; `node_ids` are the topology's
/// source node ids in node order.
fn topology_node(node_ids: &IdIndex, id: i64) -> Option<NodeId> {
    node_ids
        .position(id)
        .map(|position| NodeId(position as u32))
}

fn way_edge_sequence_between(
    way: &WayNodes,
    start_osm_node_id: i64,
    end_osm_node_id: i64,
    node_ids: &IdIndex,
    edge_by_way_and_nodes: &HashMap<(i64, NodeId, NodeId), EdgeId>,
) -> Option<Vec<EdgeId>> {
    if start_osm_node_id == end_osm_node_id {
        return None;
    }

    let start_indexes = way
        .node_ids
        .iter()
        .enumerate()
        .filter_map(|(index, node_id)| (*node_id == start_osm_node_id).then_some(index))
        .collect::<Vec<_>>();
    let end_indexes = way
        .node_ids
        .iter()
        .enumerate()
        .filter_map(|(index, node_id)| (*node_id == end_osm_node_id).then_some(index))
        .collect::<Vec<_>>();

    let mut best: Option<Vec<EdgeId>> = None;
    for start_index in &start_indexes {
        for end_index in &end_indexes {
            if start_index == end_index {
                continue;
            }
            let step: isize = if start_index < end_index { 1 } else { -1 };
            let mut cursor = *start_index as isize;
            let end = *end_index as isize;
            let mut edge_path = Vec::new();
            let mut valid = true;
            while cursor != end {
                let next = cursor + step;
                let from_osm = way.node_ids[cursor as usize];
                let to_osm = way.node_ids[next as usize];
                let Some(from_node) = topology_node(node_ids, from_osm) else {
                    valid = false;
                    break;
                };
                let Some(to_node) = topology_node(node_ids, to_osm) else {
                    valid = false;
                    break;
                };
                let Some(&edge_id) = edge_by_way_and_nodes.get(&(way.id, from_node, to_node))
                else {
                    valid = false;
                    break;
                };
                edge_path.push(edge_id);
                cursor = next;
            }

            if valid
                && !edge_path.is_empty()
                && best
                    .as_ref()
                    .is_none_or(|current| edge_path.len() < current.len())
            {
                best = Some(edge_path);
            }
        }
    }

    best
}

/// Parses a `type=restriction` relation into one candidate per distinct
/// (kind, modes, condition): the unconditional restriction, the modes for
/// which `restriction[:mode]:conditional=none @ (...)` lifts it, and
/// restrictions that only hold under `restriction[:mode]:conditional`.
/// Condition rule sets are interned into `rule_sets`.
pub(crate) fn parse_turn_restriction_relation(
    relation: &Relation,
    rule_sets: &mut RuleSetInterner,
) -> Vec<TurnRestrictionCandidate> {
    if tag(&relation.tags, "type") != Some("restriction") {
        return Vec::new();
    }
    let rules = parse_restriction_rules(&relation.tags);
    if rules.is_empty() {
        return Vec::new();
    }
    let Some((from_way_id, via, to_way_id)) = restriction_members(relation) else {
        return Vec::new();
    };
    rules
        .into_iter()
        .map(|rule| TurnRestrictionCandidate {
            relation_id: relation.id.0,
            from_way_id,
            via: via.clone(),
            to_way_id,
            kind: rule.kind,
            mode_mask: AccessMask::new(rule.modes),
            condition: rule
                .condition
                .map(|(rules, applies_statically)| TurnRestrictionCondition {
                    rule_set_id: rule_sets.intern(TemporalRuleSet { rules }),
                    applies_statically,
                }),
        })
        .collect()
}

fn restriction_members(relation: &Relation) -> Option<(i64, ViaSpec, i64)> {
    let mut from_way = None;
    let mut via_node = None;
    let mut via_ways = Vec::new();
    let mut to_way = None;
    for reference in &relation.refs {
        match (reference.role.as_str(), reference.member) {
            ("from", OsmId::Way(way_id)) => assign_unique(&mut from_way, way_id.0)?,
            ("via", OsmId::Node(node_id)) => assign_unique(&mut via_node, node_id.0)?,
            ("via", OsmId::Way(way_id)) => via_ways.push(way_id.0),
            ("to", OsmId::Way(way_id)) => assign_unique(&mut to_way, way_id.0)?,
            _ => {}
        }
    }
    let via = match (via_node, via_ways.is_empty()) {
        (Some(node_id), true) => ViaSpec::Node(node_id),
        (None, false) => ViaSpec::Ways(via_ways),
        _ => return None,
    };
    Some((from_way?, via, to_way?))
}

/// Restriction keys and the modes they bind.
const RESTRICTION_KEYS: [(&str, u16); 13] = [
    ("restriction", AccessMask::MOTOR_VEHICLES),
    ("restriction:motor_vehicle", AccessMask::MOTOR_VEHICLES),
    ("restriction:vehicle", AccessMask::VEHICLES),
    ("restriction:motorcar", AccessMask::CAR),
    ("restriction:motorcycle", AccessMask::MOTORCYCLE),
    ("restriction:moped", AccessMask::MOPED),
    ("restriction:hgv", AccessMask::HGV),
    ("restriction:goods", AccessMask::HGV),
    ("restriction:bus", AccessMask::BUS),
    ("restriction:psv", AccessMask::BUS | AccessMask::TAXI),
    ("restriction:taxi", AccessMask::TAXI),
    ("restriction:bicycle", AccessMask::BICYCLE),
    ("restriction:foot", AccessMask::FOOT),
];

#[derive(Debug, Clone, PartialEq)]
struct RestrictionRule {
    kind: RestrictionKind,
    modes: u16,
    /// Time rules and whether static routing applies the restriction.
    condition: Option<(Vec<TemporalRule>, bool)>,
}

fn parse_restriction_rules(tags: &Tags) -> Vec<RestrictionRule> {
    let except = parse_except_modes(tag(tags, "except"));
    let mut static_kind = None;
    let mut static_modes = 0_u16;
    for (key, modes) in RESTRICTION_KEYS {
        let Some(value) = tag(tags, key) else {
            continue;
        };
        let Some(kind) = parse_restriction_kind(value) else {
            return Vec::new();
        };
        if static_kind.is_some_and(|existing| existing != kind) {
            return Vec::new();
        }
        static_kind = Some(kind);
        static_modes |= modes;
    }
    static_modes &= !except;
    let static_kind = static_kind.filter(|_| static_modes != 0);

    // (modes, kind or `None` for a lift, time rules)
    let mut conditionals = Vec::<(u16, Option<RestrictionKind>, Vec<TemporalRule>)>::new();
    for (key, modes) in RESTRICTION_KEYS {
        let Some(entries) = tag(tags, &format!("{key}:conditional")).and_then(parse_conditional)
        else {
            continue;
        };
        let modes = modes & !except;
        for entry in entries {
            let kind = if entry.value == "none" {
                None
            } else if let Some(kind) = parse_restriction_kind(entry.value) {
                Some(kind)
            } else {
                continue;
            };
            let effect = if kind.is_some() {
                TemporalEffect::Closed
            } else {
                TemporalEffect::OpenOnly
            };
            let Some(rules) = entry.condition.time_rules(effect, 0) else {
                continue;
            };
            match conditionals
                .iter_mut()
                .find(|(existing_modes, existing_kind, _)| {
                    *existing_modes == modes && *existing_kind == kind
                }) {
                Some((_, _, existing)) => existing.extend(rules),
                None => conditionals.push((modes, kind, rules)),
            }
        }
    }

    let mut result = Vec::new();
    let mut unlifted = static_modes;
    for (modes, kind, rules) in conditionals {
        match (kind, static_kind) {
            (None, Some(static_kind)) => {
                let lifted = modes & unlifted;
                if lifted != 0 {
                    unlifted &= !lifted;
                    result.push(RestrictionRule {
                        kind: static_kind,
                        modes: lifted,
                        condition: Some((rules, true)),
                    });
                }
            }
            (Some(kind), _) => {
                // Modes already restricted the same way unconditionally gain
                // nothing from the condition.
                let modes = if static_kind == Some(kind) {
                    modes & !static_modes
                } else {
                    modes
                };
                if modes != 0 {
                    result.push(RestrictionRule {
                        kind,
                        modes,
                        condition: Some((rules, false)),
                    });
                }
            }
            (None, None) => {}
        }
    }
    if let Some(kind) = static_kind
        && unlifted != 0
    {
        result.insert(
            0,
            RestrictionRule {
                kind,
                modes: unlifted,
                condition: None,
            },
        );
    }
    result
}

fn parse_restriction_kind(value: &str) -> Option<RestrictionKind> {
    let value = value.trim();
    if value.starts_with("no_") {
        Some(RestrictionKind::NoTurn)
    } else if value.starts_with("only_") {
        Some(RestrictionKind::OnlyTurn)
    } else {
        None
    }
}

fn parse_except_modes(except: Option<&str>) -> u16 {
    except
        .into_iter()
        .flat_map(|except| except.split([';', ',']))
        .map(str::trim)
        .fold(0, |bits, mode| bits | restriction_mode_bits(mode))
}

fn restriction_mode_bits(mode: &str) -> u16 {
    match mode {
        "motorcar" => AccessMask::CAR,
        "motor_vehicle" => AccessMask::MOTOR_VEHICLES,
        "motorcycle" => AccessMask::MOTORCYCLE,
        "moped" => AccessMask::MOPED,
        "vehicle" => AccessMask::VEHICLES,
        "hgv" | "goods" => AccessMask::HGV,
        "bus" => AccessMask::BUS,
        "psv" => AccessMask::BUS | AccessMask::TAXI,
        "taxi" => AccessMask::TAXI,
        "bicycle" => AccessMask::BICYCLE,
        "foot" | "pedestrian" => AccessMask::FOOT,
        _ => 0,
    }
}

fn assign_unique(slot: &mut Option<i64>, value: i64) -> Option<()> {
    match slot {
        Some(existing) if *existing != value => None,
        Some(_) => Some(()),
        None => {
            *slot = Some(value);
            Some(())
        }
    }
}

#[cfg(test)]
mod tests;
