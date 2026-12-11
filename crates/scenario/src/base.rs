//! The link of a document to the dataset it was made on: anchors for edge
//! ids, a check against another build, and migration.

use std::collections::BTreeMap;

use netweevil_core::TopologyBundle;
use netweevil_query::{distance_to_segment_m, select_edges};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use serde_json::Value;

use crate::bundle::StoredDocument;
use crate::edits::around;
use crate::edits::log::EditEntry;
use crate::params::{parameter_values, substitute, used_parameters};
use crate::store::DocumentKind;
use crate::street::select;
use crate::{
    BaseInfo, Change, ChangeKind, EdgeAnchor, JunctionNode, NodeAnchor, ParameterValues, Part,
    Result, Scenario, ScenarioError, Selector,
};

/// An end of an edge may move this far between two builds.
const ANCHOR_TOLERANCE_M: f64 = 10.0;

/// The loaded dataset, for anchors and checks.
#[derive(Clone, Copy)]
pub struct Base<'a> {
    pub dataset_id: &'a str,
    /// Id of the topology bundle.
    pub topology_id: &'a str,
    pub topology: &'a TopologyBundle,
    pub names: Option<&'a [String]>,
}

/// A place in a document that holds ids of the dataset.
enum Ids<'a> {
    Edges(&'a mut Vec<Value>),
    /// The id of an edge or a node in an operation of a network edit.
    Edge(&'a mut Value),
    Node(&'a mut Value),
}

/// Calls `visit` for each edge and node id in the operations of a network
/// edit.
fn visit_operation(value: &mut Value, visit: &mut dyn FnMut(Ids<'_>)) {
    match value {
        Value::Array(items) => items
            .iter_mut()
            .for_each(|item| visit_operation(item, visit)),
        Value::Object(object) => {
            for (name, item) in object.iter_mut() {
                match name.as_str() {
                    "edge" | "from" | "to" if item.is_number() => visit(Ids::Edge(item)),
                    "node" if item.is_number() => visit(Ids::Node(item)),
                    "set" | "set_backward" | "tags" | "cost" => {}
                    _ => visit_operation(item, visit),
                }
            }
        }
        _ => {}
    }
}

/// Calls `visit` for each list of edge ids in a document, for the node ids
/// of `signals` changes, and for the ids in network edits.
fn visit_ids(value: &mut Value, visit: &mut dyn FnMut(Ids<'_>)) {
    match value {
        Value::Array(items) => {
            for item in items {
                visit_ids(item, visit);
            }
        }
        Value::Object(object) => {
            for (name, item) in object.iter_mut() {
                match item {
                    // The analyses of a plan hold requests, not selectors.
                    _ if name == "base" || name == "analyses" => {}
                    Value::Array(edges) if name == "edges" => visit(Ids::Edges(edges)),
                    // Names of nodes that an operation made have no anchor.
                    Value::Array(nodes) if name == "nodes" => {
                        for node in nodes.iter_mut().filter(|node| node.is_number()) {
                            visit(Ids::Node(node));
                        }
                    }
                    item if name == "operations" => visit_operation(item, visit),
                    item => visit_ids(item, visit),
                }
            }
        }
        _ => {}
    }
}

fn anchor(topology: &TopologyBundle, edge: u32) -> EdgeAnchor {
    let [from, to] = edge_ends(topology, edge);
    EdgeAnchor {
        edge,
        feature: topology.edge_source_way_id(edge as usize),
        direction: if topology.edge_source_direction(edge as usize) < 0 {
            -1
        } else {
            1
        },
        from,
        to,
    }
}

fn edge_ends(topology: &TopologyBundle, edge: u32) -> [[f64; 2]; 2] {
    let routing = topology.routing_edge(edge as usize);
    [routing.from, routing.to].map(|node| {
        let node = &topology.nodes[node.0 as usize];
        [node.lon(), node.lat()]
    })
}

/// Writes the base of a document: the dataset and an anchor for each edge
/// and node id.
pub fn stamp(document: &mut Value, base: Base<'_>) -> Result<()> {
    let (mut edges, mut nodes) = (Vec::new(), Vec::new());
    visit_ids(document, &mut |ids| match ids {
        Ids::Edges(list) => edges.extend(list.iter().filter_map(Value::as_u64)),
        Ids::Edge(edge) => edges.extend(edge.as_u64()),
        Ids::Node(node) => nodes.extend(node.as_u64()),
    });
    for ids in [&mut edges, &mut nodes] {
        ids.sort_unstable();
        ids.dedup();
    }
    if let Some(unknown) = nodes
        .iter()
        .find(|node| **node >= base.topology.nodes.len() as u64)
    {
        return Err(ScenarioError::invalid(format!(
            "node {unknown} is not in the dataset"
        )));
    }
    if let Some(unknown) = edges
        .iter()
        .find(|edge| **edge >= base.topology.edge_count() as u64)
    {
        return Err(ScenarioError::invalid(format!(
            "edge {unknown} is not in the dataset"
        )));
    }
    let info = BaseInfo {
        dataset_id: base.dataset_id.to_string(),
        topology: base.topology_id.to_string(),
        anchors: edges
            .iter()
            .map(|&edge| anchor(base.topology, edge as u32))
            .collect(),
        nodes: nodes
            .iter()
            .map(|&node| {
                let point = &base.topology.nodes[node as usize];
                NodeAnchor {
                    node: node as u32,
                    at: [point.lon(), point.lat()],
                }
            })
            .collect(),
    };
    document["base"] = serde_json::to_value(info).map_err(ScenarioError::internal)?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    /// The change means the same as before.
    Ok,
    /// Edge ids moved; `migrate` corrects them.
    Moved,
    /// A parameter has no value, so the change was not checked.
    Unchecked,
    /// The change is for an engine that has no check yet.
    NotSupportedYet,
    /// Features or edges are gone, or the change matches nothing.
    Broken,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChangeCheck {
    pub change: String,
    pub kind: String,
    pub status: CheckStatus,
    /// Edges that the change chooses in the loaded dataset.
    pub edges: usize,
    /// Old edge ids and the ids that stand for them now.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub moved_edges: BTreeMap<u32, Vec<u32>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing_edges: Vec<u32>,
    /// Old node ids of network edits and the ids that stand for them now.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub moved_nodes: BTreeMap<u32, u32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing_nodes: Vec<u32>,
    /// An operation names an edge that no single edge stands for now.
    #[serde(skip)]
    lost_edge: bool,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing_features: Vec<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct DocumentCheck {
    pub kind: DocumentKind,
    pub id: String,
    pub version: u32,
    /// The dataset the document was made on; `None` when it does not say.
    pub dataset_id: Option<String>,
    pub topology: Option<String>,
    pub same_base: bool,
    pub changes: Vec<ChangeCheck>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CheckReport {
    /// The worst status of all changes.
    pub status: CheckStatus,
    pub dataset_id: String,
    pub topology: String,
    pub documents: Vec<DocumentCheck>,
    /// With `migrate`, the documents whose edge ids changed.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub migrated: Vec<Value>,
}

/// Compares documents with the loaded dataset. `documents` holds a document
/// and the ones it refers to ([`crate::bundle::closure`]).
pub fn check(documents: &[StoredDocument], base: Base<'_>, migrate: bool) -> Result<CheckReport> {
    let mut report = CheckReport {
        status: CheckStatus::Ok,
        dataset_id: base.dataset_id.to_string(),
        topology: base.topology_id.to_string(),
        documents: Vec::new(),
        migrated: Vec::new(),
    };
    for document in documents {
        let (checked, migrated) = check_document(document, base)?;
        for change in &checked.changes {
            report.status = report.status.max(change.status);
        }
        report.documents.push(checked);
        report.migrated.extend(migrated.filter(|_| migrate));
    }
    Ok(report)
}

fn check_document(
    document: &StoredDocument,
    base: Base<'_>,
) -> Result<(DocumentCheck, Option<Value>)> {
    let (info, changes, values) = match document.kind {
        DocumentKind::Part => {
            let part = Part::from_value(&document.value)?;
            let values = parameter_values(&part.parameters, [])?;
            let mut changes = part.changes;
            changes.extend(
                part.variants
                    .into_values()
                    .filter_map(|variant| variant.changes)
                    .flatten(),
            );
            (part.info, changes, values)
        }
        DocumentKind::Scenario => {
            let scenario = Scenario::from_value(&document.value)?;
            let mut changes = scenario.changes;
            for entry in &scenario.parts {
                // Stored parts are documents of their own in the list.
                if let crate::PartEntry::Use(entry) = entry
                    && entry.part.is_object()
                {
                    changes.extend(Part::from_value(&entry.part)?.changes);
                }
            }
            (scenario.info, changes, scenario.parameters)
        }
        DocumentKind::Plan => {
            let plan = crate::Plan::from_value(&document.value)?;
            (plan.info, Vec::new(), ParameterValues::new())
        }
        DocumentKind::Edits => {
            let entry = EditEntry::from_value(&document.value)?;
            let edit = serde_json::json!({
                "id": entry.info.id, "kind": "network_edit", "operations": entry.operations,
            });
            (entry.info, vec![edit], ParameterValues::new())
        }
    };
    let made_on = info.base.unwrap_or_default();
    let same_base = made_on.topology == base.topology_id;
    let found = if same_base {
        Found::default()
    } else {
        Found {
            edges: find_anchors(base.topology, &made_on.anchors),
            nodes: find_nodes(base.topology, &made_on.nodes),
        }
    };
    let checks = changes
        .iter()
        .enumerate()
        .map(|(index, change)| check_change(index, change, &values, same_base, &found, base))
        .collect::<Vec<_>>();

    let moves = checks
        .iter()
        .flat_map(|check| check.moved_edges.clone())
        .collect::<FxHashMap<u32, Vec<u32>>>();
    let node_moves = checks
        .iter()
        .flat_map(|check| check.moved_nodes.clone())
        .collect::<FxHashMap<u32, u32>>();
    let one = |edge: &Value| match moves.get(&(edge.as_u64()? as u32))?.as_slice() {
        [now] => Some(*now),
        _ => None,
    };
    // An operation without its edge or node would change another one.
    let lost = checks
        .iter()
        .any(|check| !check.missing_nodes.is_empty() || check.lost_edge);
    // An edit log has no other build in it, also when it names no ids.
    let moves_base =
        document.kind == DocumentKind::Edits || !(found.edges.is_empty() && found.nodes.is_empty());
    let migrated = if !same_base && !lost && moves_base {
        let mut value = document.value.clone();
        visit_ids(&mut value, &mut |ids| {
            let list = match ids {
                Ids::Edges(list) => list,
                Ids::Edge(edge) => {
                    if let Some(now) = one(edge) {
                        *edge = now.into();
                    }
                    return;
                }
                Ids::Node(node) => {
                    let known = node.as_u64().and_then(|id| node_moves.get(&(id as u32)));
                    if let Some(now) = known {
                        *node = (*now).into();
                    }
                    return;
                }
            };
            let mut edges = Vec::new();
            for edge in list.iter() {
                let known = edge.as_u64().and_then(|edge| moves.get(&(edge as u32)));
                match known {
                    Some(now) => edges.extend(now.iter().map(|edge| Value::from(*edge))),
                    None => edges.push(edge.clone()),
                }
            }
            *list = edges;
        });
        // Anchors of edges that are gone stay out; the report names them.
        let anchored = stamp(&mut value, base);
        anchored.is_ok().then_some(value)
    } else {
        None
    };
    Ok((
        DocumentCheck {
            kind: document.kind,
            id: info.id,
            version: info.version,
            dataset_id: (!made_on.dataset_id.is_empty()).then_some(made_on.dataset_id),
            topology: (!made_on.topology.is_empty()).then_some(made_on.topology),
            same_base,
            changes: checks,
        },
        migrated,
    ))
}

/// What stands for the ids of a document in the loaded dataset.
#[derive(Default)]
struct Found {
    edges: FxHashMap<u32, Vec<u32>>,
    nodes: FxHashMap<u32, u32>,
}

/// The nearest node to each anchor, when one is near.
fn find_nodes(topology: &TopologyBundle, anchors: &[NodeAnchor]) -> FxHashMap<u32, u32> {
    let Some(index) = &topology.spatial_index else {
        return FxHashMap::default();
    };
    let distance = |node: u32, at: [f64; 2]| {
        let node = &topology.nodes[node as usize];
        let node = [node.lon(), node.lat()];
        distance_to_segment_m(at, node, node)
    };
    anchors
        .iter()
        .filter_map(|anchor| {
            let reach = around(anchor.at, ANCHOR_TOLERANCE_M);
            let nearest = index
                .nodes_around(reach)
                .map(|node| (distance(node, anchor.at), node))
                .min_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)))?;
            (nearest.0 <= ANCHOR_TOLERANCE_M).then_some((anchor.node, nearest.1))
        })
        .collect()
}

/// The edges that stand for each anchor now; an edge may have been split.
fn find_anchors(topology: &TopologyBundle, anchors: &[EdgeAnchor]) -> FxHashMap<u32, Vec<u32>> {
    let features = anchors
        .iter()
        .map(|anchor| anchor.feature)
        .collect::<FxHashSet<_>>();
    if features.is_empty() {
        return FxHashMap::default();
    }
    let mut by_feature = FxHashMap::<i64, Vec<u32>>::default();
    for edge in select_edges(topology, |edge| {
        features.contains(&topology.edge_source_way_id(edge))
    }) {
        by_feature
            .entry(topology.edge_source_way_id(edge as usize))
            .or_default()
            .push(edge);
    }
    let near = |a: [f64; 2], b: [f64; 2]| distance_to_segment_m(a, b, b) <= ANCHOR_TOLERANCE_M;
    anchors
        .iter()
        .map(|anchor| {
            let candidates = by_feature
                .get(&anchor.feature)
                .into_iter()
                .flatten()
                .copied()
                .filter(|&edge| {
                    (topology.edge_source_direction(edge as usize) < 0) == (anchor.direction < 0)
                })
                .collect::<Vec<_>>();
            let same = candidates.iter().copied().filter(|&edge| {
                let [from, to] = edge_ends(topology, edge);
                near(from, anchor.from) && near(to, anchor.to)
            });
            let mut edges = same.collect::<Vec<_>>();
            if edges.is_empty() {
                // The edge has new junctions: its pieces lie on the old line.
                edges = candidates
                    .into_iter()
                    .filter(|&edge| {
                        let [from, to] = edge_ends(topology, edge);
                        !near(from, to)
                            && [from, to].into_iter().all(|end| {
                                distance_to_segment_m(end, anchor.from, anchor.to)
                                    <= ANCHOR_TOLERANCE_M
                            })
                    })
                    .collect();
            }
            (anchor.edge, edges)
        })
        .collect()
}

fn selectors(kind: &ChangeKind) -> Option<Vec<&Selector>> {
    Some(match kind {
        ChangeKind::Close(change) => vec![&change.selector],
        ChangeKind::SetEdges(change) => vec![&change.selector],
        ChangeKind::Adjust(change) => vec![&change.selector],
        ChangeKind::Schedule(change) => vec![&change.selector],
        ChangeKind::Turns(change) => change.from.iter().chain(&change.to).collect(),
        ChangeKind::Profile(_) => Vec::new(),
        ChangeKind::Signals(change) => {
            let phases = change.plan.iter().flat_map(|plan| &plan.phases);
            // These choose among the approaches of a junction, so they are
            // checked only where they name something.
            let among = phases
                .filter_map(|phase| phase.approaches.as_ref())
                .chain(&change.approaches)
                .chain(&change.major)
                .filter(|selector| !selector.edges.is_empty() || !selector.features.is_empty());
            change.junctions.edges.iter().chain(among).collect()
        }
        _ => return None,
    })
}

/// Checks the ids that the operations of a network edit name.
fn check_network_edit(
    check: &mut ChangeCheck,
    raw: &Value,
    same_base: bool,
    found: &Found,
    base: Base<'_>,
) {
    let (mut edges, mut nodes) = (FxHashSet::default(), FxHashSet::default());
    visit_ids(&mut raw.clone(), &mut |ids| match ids {
        Ids::Edges(_) => {}
        Ids::Edge(edge) => edges.extend(edge.as_u64().map(|edge| edge as u32)),
        Ids::Node(node) => nodes.extend(node.as_u64().map(|node| node as u32)),
    });
    check.edges = edges.len();
    let mut split = false;
    for edge in edges {
        let now = match same_base {
            true => ((edge as usize) < base.topology.edge_count()).then(|| vec![edge]),
            false => found.edges.get(&edge).cloned(),
        };
        match now.as_deref() {
            Some([now]) if *now == edge => {}
            Some([now]) => drop(check.moved_edges.insert(edge, vec![*now])),
            now => {
                split |= now.is_some_and(|now| now.len() > 1);
                check.missing_edges.push(edge);
            }
        }
    }
    check_nodes(check, nodes, same_base, found, base);
    check.lost_edge = !check.missing_edges.is_empty();
    check.missing_edges.sort_unstable();
    if split {
        check.message = Some("a missing edge has several pieces now".into());
    }
    check.status = if !check.missing_edges.is_empty() || !check.missing_nodes.is_empty() {
        CheckStatus::Broken
    } else if !check.moved_edges.is_empty() || !check.moved_nodes.is_empty() {
        CheckStatus::Moved
    } else {
        CheckStatus::Ok
    };
}

fn check_nodes(
    check: &mut ChangeCheck,
    nodes: FxHashSet<u32>,
    same_base: bool,
    found: &Found,
    base: Base<'_>,
) {
    for node in nodes {
        let now = match same_base {
            true => ((node as usize) < base.topology.nodes.len()).then_some(node),
            false => found.nodes.get(&node).copied(),
        };
        match now {
            Some(now) if now == node => {}
            Some(now) => drop(check.moved_nodes.insert(node, now)),
            None => check.missing_nodes.push(node),
        }
    }
    check.missing_nodes.sort_unstable();
}

fn check_change(
    index: usize,
    raw: &Value,
    values: &ParameterValues,
    same_base: bool,
    found: &Found,
    base: Base<'_>,
) -> ChangeCheck {
    let text = |name: &str| raw.get(name).and_then(Value::as_str).map(str::to_string);
    let mut check = ChangeCheck {
        change: text("id").unwrap_or_else(|| (index + 1).to_string()),
        kind: text("kind").unwrap_or_default(),
        status: CheckStatus::Ok,
        edges: 0,
        moved_edges: BTreeMap::new(),
        missing_edges: Vec::new(),
        moved_nodes: BTreeMap::new(),
        missing_nodes: Vec::new(),
        lost_edge: false,
        missing_features: Vec::new(),
        message: None,
    };
    let mut names = Default::default();
    used_parameters(raw, &mut names);
    if let Some(name) = names.iter().find(|name| !values.contains_key(*name)) {
        check.status = CheckStatus::Unchecked;
        check.message = Some(format!("parameter '{name}' has no default"));
        return check;
    }
    let change = substitute(raw, values).and_then(|value| Change::from_value(&value));
    let change = match change {
        Ok(change) => change,
        Err(error) => {
            check.status = CheckStatus::Broken;
            check.message = Some(error.to_string());
            return check;
        }
    };
    if matches!(change.kind, ChangeKind::NetworkEdit(_)) {
        check_network_edit(&mut check, raw, same_base, found, base);
        return check;
    }
    let Some(selectors) = selectors(&change.kind) else {
        check.status = CheckStatus::NotSupportedYet;
        return check;
    };
    for selector in selectors {
        let mut selector = selector.clone();
        if !same_base && !selector.edges.is_empty() {
            let mut edges = Vec::new();
            for &edge in &selector.edges {
                match found.edges.get(&edge) {
                    Some(now) if now.is_empty() => check.missing_edges.push(edge),
                    Some(now) => {
                        if *now != [edge] {
                            check.moved_edges.insert(edge, now.clone());
                        }
                        edges.extend(now);
                    }
                    None => {
                        check.missing_edges.push(edge);
                        check.message = Some("the document has no anchor for this edge".into());
                    }
                }
            }
            if edges.is_empty() {
                continue;
            }
            selector.edges = edges;
        }
        if !selector.features.is_empty() {
            let wanted = selector.features.iter().copied().collect::<FxHashSet<_>>();
            let present = select_edges(base.topology, |edge| {
                wanted.contains(&base.topology.edge_source_way_id(edge))
            })
            .into_iter()
            .map(|edge| base.topology.edge_source_way_id(edge as usize))
            .collect::<FxHashSet<_>>();
            let mut missing = wanted.difference(&present).copied().collect::<Vec<_>>();
            missing.sort_unstable();
            check.missing_features.extend(missing);
        }
        match select(base.topology, base.names, &selector) {
            Ok(edges) => check.edges += edges.len(),
            Err(error) => check.message = Some(error.to_string()),
        }
    }
    let mut named_nodes = false;
    if let ChangeKind::Signals(change) = &change.kind {
        named_nodes = !change.junctions.nodes.is_empty();
        let ids = change.junctions.nodes.iter().filter_map(|node| match node {
            JunctionNode::Dataset(node) => Some(*node),
            JunctionNode::Ref(_) => None,
        });
        check_nodes(&mut check, ids.collect(), same_base, found, base);
    }
    let matches_nothing =
        check.edges == 0 && !named_nodes && !matches!(change.kind, ChangeKind::Profile(_));
    let missing = !check.missing_edges.is_empty()
        || !check.missing_nodes.is_empty()
        || !check.missing_features.is_empty();
    check.status = if matches_nothing || missing {
        CheckStatus::Broken
    } else if !check.moved_edges.is_empty() || !check.moved_nodes.is_empty() {
        CheckStatus::Moved
    } else {
        CheckStatus::Ok
    };
    check
}
