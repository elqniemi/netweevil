//! The link of a document to the dataset it was made on: anchors for edge
//! ids, a check against another build, and migration.

use std::collections::BTreeMap;

use netweevil_core::TopologyBundle;
use netweevil_query::{distance_to_segment_m, select_edges};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use serde_json::Value;

use crate::bundle::{StoredDocument, closure};
use crate::edits::around;
use crate::edits::log::EditEntry;
use crate::params::{parameter_values, substitute, used_parameters};
use crate::store::{DocumentKind, PlannerStore, Reference, SaveOptions, save, visit_references};
use crate::street::select;
use crate::{
    BaseInfo, Change, ChangeKind, EdgeAnchor, EditStamp, FeedStamp, IndoorOperation, JunctionNode,
    NodeAnchor, ParameterValues, Part, Result, Scenario, ScenarioError, Selector, TransitBase,
};

/// An end of an edge may move this far between two builds.
const ANCHOR_TOLERANCE_M: f64 = 10.0;

/// Gives the ids of operations that an indoor site does not have.
pub type UnknownElements<'a> = dyn Fn(&str, &[IndoorOperation]) -> Result<Vec<String>> + 'a;

/// The loaded dataset, for anchors and checks.
#[derive(Clone, Copy)]
pub struct Base<'a> {
    pub dataset_id: &'a str,
    /// Id of the topology bundle.
    pub topology_id: &'a str,
    pub topology: &'a TopologyBundle,
    pub names: Option<&'a [String]>,
    /// Without it, `indoor` changes stay unchecked.
    pub unknown_elements: Option<&'a UnknownElements<'a>>,
    /// The loaded feeds and stored timetable edits. Without it, `transit`
    /// and `feeds` changes stay unchecked and keep their stamp.
    pub transit: Option<&'a dyn TransitBaseLookup>,
}

/// The feeds and timetable edits of a host, for stamps and checks of
/// `transit` and `feeds` changes. Edits are in the forms of `edits`.
pub trait TransitBaseLookup {
    /// `imported_at` of a loaded feed; `None` when it is not loaded.
    fn feed_imported_at(&self, feed_id: &str) -> Option<String>;
    /// The feeds of a saved feed set; `None` when there is no such set.
    fn feeds_of_set(&self, set: &str) -> Option<Vec<String>>;
    /// The newest version of a stored edit; `None` when it is not stored.
    fn edit_version(&self, edit_id: &str) -> Option<u32>;
    /// The feeds that an edit was made for.
    fn edit_feeds(&self, edit: &Value) -> Vec<String>;
    /// What does not fit when the edit is applied to the loaded feeds:
    /// errors of its report, and a changed base.
    fn edit_problems(&self, edit: &Value) -> Vec<String>;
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
    let transit = match base.transit {
        Some(lookup) => transit_stamp(document, lookup),
        // Without the feeds, the stamp that the document has stays.
        None => document
            .get("base")
            .and_then(|base| base.get("transit"))
            .and_then(|transit| serde_json::from_value(transit.clone()).ok()),
    };
    let info = BaseInfo {
        transit,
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

/// The feeds and edit versions that the transit changes of a document use
/// now. `None` when it has none.
fn transit_stamp(document: &Value, lookup: &dyn TransitBaseLookup) -> Option<TransitBase> {
    let mut changes = Vec::new();
    transit_changes(document, &mut changes);
    if changes.is_empty() {
        return None;
    }
    let mut feeds = Vec::new();
    let mut edits = Vec::new();
    for kind in &changes {
        match kind {
            ChangeKind::Transit(change) => {
                feeds.extend(change.feed_id.iter().cloned());
                for entry in &change.edits {
                    feeds.extend(lookup.edit_feeds(entry));
                    if let Some((edit_id, version)) = stored_edit(entry) {
                        let version = version.or_else(|| lookup.edit_version(&edit_id));
                        if let Some(version) = version {
                            edits.push(EditStamp { edit_id, version });
                        }
                    }
                }
            }
            ChangeKind::Feeds(change) => {
                feeds.extend(change.add.iter().cloned());
                feeds.extend(change.replace.iter().flatten().cloned());
                let set = change.feed_set.as_deref();
                feeds.extend(
                    set.and_then(|set| lookup.feeds_of_set(set))
                        .into_iter()
                        .flatten(),
                );
            }
            _ => {}
        }
    }
    let mut feeds = feeds
        .into_iter()
        .filter_map(|feed_id| {
            let imported_at = lookup.feed_imported_at(&feed_id)?;
            Some(FeedStamp {
                feed_id,
                imported_at,
            })
        })
        .collect::<Vec<_>>();
    feeds.sort();
    feeds.dedup();
    edits.sort();
    edits.dedup();
    Some(TransitBase { feeds, edits })
}

/// The `transit` and `feeds` changes of a document, with their parameters at
/// their defaults where they have one.
fn transit_changes(document: &Value, found: &mut Vec<ChangeKind>) {
    match document {
        Value::Array(items) => items.iter().for_each(|item| transit_changes(item, found)),
        Value::Object(object) => {
            let kind = object.get("kind").and_then(Value::as_str);
            if matches!(kind, Some("transit" | "feeds")) {
                let empty = ParameterValues::new();
                let change = substitute(document, &empty)
                    .ok()
                    .and_then(|value| Change::from_value(&value).ok());
                found.extend(change.map(|change| change.kind));
                return;
            }
            for (name, item) in object {
                if !matches!(name.as_str(), "analyses" | "base") {
                    transit_changes(item, found);
                }
            }
        }
        _ => {}
    }
}

/// The id and the version of a stored edit in `edits`.
fn stored_edit(entry: &Value) -> Option<(String, Option<u32>)> {
    let entry = serde_json::from_value::<netweevil_transit_network::EditUse>(entry.clone()).ok()?;
    match entry.source {
        netweevil_transit_network::EditSource::Stored { edit_id, version } => {
            Some((edit_id, version))
        }
        netweevil_transit_network::EditSource::Inline(_) => None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckStatus {
    /// The change means the same as before.
    Ok,
    /// Edge ids moved; `migrate` corrects them.
    Moved,
    /// The timetable under a transit change is newer: a feed was imported
    /// again, or a stored edit has a newer version. The change applies, and
    /// results can differ from those before. `transit` lists what changed.
    Changed,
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
    /// Elements that the indoor site does not have.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub missing_elements: Vec<String>,
    /// What differs in the feeds and timetable edits of a transit change.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub transit: Vec<TransitIssue>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// One difference of the transit base of a change.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct TransitIssue {
    /// `feed_missing`, `feed_imported_again`, `feed_set_missing`,
    /// `edit_missing`, `edit_newer` or `edit_problem`.
    pub issue: &'static str,
    /// The feed, feed set or edit.
    pub id: String,
    /// What the document was made for: an import time or a version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub was: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub now: Option<String>,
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

/// The newest version of every stored document with everything it refers to,
/// each after its references.
pub fn stored_documents(store: &dyn PlannerStore) -> Result<Vec<StoredDocument>> {
    let mut all = Vec::<StoredDocument>::new();
    for kind in DocumentKind::ALL {
        for id in store.ids(kind)? {
            let value = store.find(kind, &Reference::parse(&id)?)?;
            // A reference to a deleted document does not stop the check of
            // the others.
            let found = closure(store, kind, value.clone())
                .unwrap_or_else(|_| vec![StoredDocument { kind, value }]);
            for document in found {
                if !all.contains(&document) {
                    all.push(document);
                }
            }
        }
    }
    Ok(all)
}

/// A version that [`save_migrated`] wrote.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SavedVersion {
    pub kind: DocumentKind,
    pub id: String,
    pub version: u32,
}

/// Stores the migrated documents of a report as new versions. References to
/// a migrated version move to the new one. An older version that another
/// document names is not migrated, because the copy would become the newest
/// version of its document.
pub fn save_migrated(
    store: &dyn PlannerStore,
    documents: &[StoredDocument],
    report: &CheckReport,
    options: &SaveOptions,
) -> Result<Vec<SavedVersion>> {
    let mut saved = Vec::new();
    let mut moved = BTreeMap::<(DocumentKind, String), (u32, u32)>::new();
    for document in documents {
        let (kind, id, version) = (document.kind, document.id(), document.version());
        let newest = store.versions(kind, id)?.last().copied();
        if version > 0 && newest.is_some_and(|newest| newest != version) {
            continue;
        }
        let migrated = report.migrated.iter().find(|value| {
            DocumentKind::of(value) == Some(kind)
                && value["id"] == *id
                && value["version"] == document.value["version"]
        });
        let mut changed = migrated.is_some();
        let value = migrated.unwrap_or(&document.value);
        let value = visit_references(kind, value, &mut |kind, raw| {
            let mut reference = Reference::parse(raw)?;
            let Some((from, to)) = moved.get(&(kind, reference.id.clone())) else {
                return Ok(None);
            };
            if reference.version != Some(*from) {
                return Ok(None);
            }
            changed = true;
            reference.version = Some(*to);
            Ok(Some(reference.to_string()))
        })?;
        if !changed {
            continue;
        }
        let stored = save(store, kind, &value, options)?;
        let now = stored["version"].as_u64().unwrap_or(0) as u32;
        moved.insert((kind, id.to_string()), (version, now));
        saved.push(SavedVersion {
            kind,
            id: id.to_string(),
            version: now,
        });
    }
    Ok(saved)
}

/// The changes inside the scenarios of a plan, with the parameters beside
/// them.
fn inline_changes(value: &Value, found: &mut Vec<(Value, ParameterValues)>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| inline_changes(item, found)),
        Value::Object(object) => {
            if let Some(Value::Array(changes)) = object.get("changes") {
                let parameters = object.get("parameters").and_then(Value::as_object);
                let values = parameters
                    .into_iter()
                    .flatten()
                    .filter_map(|(name, value)| {
                        // A part declares a parameter, a scenario gives a value.
                        let value = match value {
                            Value::Object(declared) => declared.get("default")?,
                            value => value,
                        };
                        Some((name.clone(), value.clone()))
                    });
                let values = values.collect::<ParameterValues>();
                found.extend(
                    changes
                        .iter()
                        .map(|change| (change.clone(), values.clone())),
                );
            }
            for (name, item) in object {
                if !matches!(name.as_str(), "analyses" | "base" | "changes") {
                    inline_changes(item, found);
                }
            }
        }
        _ => {}
    }
}

fn check_document(
    document: &StoredDocument,
    base: Base<'_>,
) -> Result<(DocumentCheck, Option<Value>)> {
    let with = |changes: Vec<Value>, values: ParameterValues| {
        let each = changes.into_iter().map(|change| (change, values.clone()));
        each.collect::<Vec<_>>()
    };
    let (info, changes) = match document.kind {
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
            (part.info, with(changes, values))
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
            (scenario.info, with(changes, scenario.parameters))
        }
        DocumentKind::Plan => {
            let plan = crate::Plan::from_value(&document.value)?;
            let mut found = Vec::new();
            inline_changes(&document.value, &mut found);
            (plan.info, found)
        }
        DocumentKind::Edits => {
            let entry = EditEntry::from_value(&document.value)?;
            let edit = serde_json::json!({
                "id": entry.info.id, "kind": "network_edit", "operations": entry.operations,
            });
            (entry.info, with(vec![edit], ParameterValues::new()))
        }
    };
    let made_on = info.base.unwrap_or_default();
    let same_base = made_on.topology == base.topology_id;
    let mut found = if same_base {
        Found::default()
    } else {
        Found {
            edges: find_anchors(base.topology, &made_on.anchors),
            nodes: find_nodes(base.topology, &made_on.nodes),
            transit: None,
        }
    };
    found.transit.clone_from(&made_on.transit);
    let checks = changes
        .iter()
        .enumerate()
        .map(|(index, (change, values))| {
            check_change(index, change, values, same_base, &found, base)
        })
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
    /// The transit stamp of the document.
    transit: Option<TransitBase>,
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
        ChangeKind::Profile(_) | ChangeKind::Demand(_) | ChangeKind::Places(_) => Vec::new(),
        ChangeKind::Traffic(change) => change.selector.iter().collect(),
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

/// Compares the feeds and edits of a transit change with the stamp of its
/// document and with what is loaded and stored now.
fn check_transit(
    check: &mut ChangeCheck,
    kind: &ChangeKind,
    found: &Found,
    lookup: &dyn TransitBaseLookup,
) {
    let stamp = found.transit.clone().unwrap_or_default();
    let mut issues = Vec::new();
    let feed = |feed_id: &str, issues: &mut Vec<TransitIssue>| {
        let was = stamp.feeds.iter().find(|feed| feed.feed_id == feed_id);
        let was = was.map(|feed| feed.imported_at.clone());
        match lookup.feed_imported_at(feed_id) {
            None => issues.push(TransitIssue {
                issue: "feed_missing",
                id: feed_id.to_string(),
                was,
                now: None,
                message: Some(format!("feed '{feed_id}' is not loaded")),
            }),
            Some(now) if was.as_ref().is_some_and(|was| *was != now) => {
                issues.push(TransitIssue {
                    issue: "feed_imported_again",
                    id: feed_id.to_string(),
                    was,
                    now: Some(now),
                    message: None,
                });
            }
            Some(_) => {}
        }
    };
    match kind {
        ChangeKind::Transit(change) => {
            if let Some(feed_id) = &change.feed_id {
                feed(feed_id, &mut issues);
            }
            for entry in &change.edits {
                for feed_id in lookup.edit_feeds(entry) {
                    feed(&feed_id, &mut issues);
                }
                if let Some((edit_id, version)) = stored_edit(entry) {
                    let newest = lookup.edit_version(&edit_id);
                    let Some(newest) = newest else {
                        issues.push(TransitIssue {
                            issue: "edit_missing",
                            id: edit_id.clone(),
                            was: version.map(|v| v.to_string()),
                            now: None,
                            message: Some(format!("timetable edit '{edit_id}' is not stored")),
                        });
                        continue;
                    };
                    let stamped = stamp.edits.iter().find(|edit| edit.edit_id == edit_id);
                    let was = version.or(stamped.map(|edit| edit.version));
                    // A reference with its version keeps it; one without
                    // takes the newest.
                    if version.is_none() && was.is_some_and(|was| was != newest) {
                        issues.push(TransitIssue {
                            issue: "edit_newer",
                            id: edit_id.clone(),
                            was: was.map(|v| v.to_string()),
                            now: Some(newest.to_string()),
                            message: None,
                        });
                    }
                }
                for problem in lookup.edit_problems(entry) {
                    issues.push(TransitIssue {
                        issue: "edit_problem",
                        id: stored_edit(entry).map_or_else(|| "inline edit".into(), |e| e.0),
                        was: None,
                        now: None,
                        message: Some(problem),
                    });
                }
            }
        }
        ChangeKind::Feeds(change) => {
            for feed_id in change.add.iter().chain(change.replace.iter().flatten()) {
                feed(feed_id, &mut issues);
            }
            if let Some(set) = &change.feed_set {
                match lookup.feeds_of_set(set) {
                    Some(feeds) => feeds.iter().for_each(|feed_id| feed(feed_id, &mut issues)),
                    None => issues.push(TransitIssue {
                        issue: "feed_set_missing",
                        id: set.clone(),
                        was: None,
                        now: None,
                        message: Some(format!("there is no feed set '{set}'")),
                    }),
                }
            }
        }
        _ => {}
    }
    check.status = issues
        .iter()
        .map(|issue| match issue.issue {
            "feed_imported_again" | "edit_newer" => CheckStatus::Changed,
            _ => CheckStatus::Broken,
        })
        .max()
        .unwrap_or(CheckStatus::Ok);
    check.transit = issues;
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
        missing_elements: Vec::new(),
        transit: Vec::new(),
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
    if matches!(change.kind, ChangeKind::Transit(_) | ChangeKind::Feeds(_)) {
        match base.transit {
            Some(lookup) => check_transit(&mut check, &change.kind, found, lookup),
            None => check.status = CheckStatus::Unchecked,
        }
        return check;
    }
    if let ChangeKind::Indoor(change) = &change.kind {
        let found = base
            .unknown_elements
            .map(|unknown| unknown(&change.site_id, &change.operations));
        check.status = match found {
            None => CheckStatus::Unchecked,
            Some(Ok(missing)) if missing.is_empty() => CheckStatus::Ok,
            Some(Ok(missing)) => {
                check.missing_elements = missing;
                CheckStatus::Broken
            }
            Some(Err(error)) => {
                check.message = Some(error.to_string());
                CheckStatus::Broken
            }
        };
        return check;
    }
    if matches!(
        change.kind,
        ChangeKind::Demand(_) | ChangeKind::Places(_) | ChangeKind::Simulation(_)
    ) {
        check.message = Some("counts on the data of a request, not on the streets".into());
        return check;
    }
    let mut missing_features = |features: &[i64]| {
        let wanted = features.iter().copied().collect::<FxHashSet<_>>();
        let way = |edge| base.topology.edge_source_way_id(edge);
        let present = select_edges(base.topology, |edge| wanted.contains(&way(edge)));
        let ways = present.iter().map(|&edge| way(edge as usize));
        let ways = ways.collect::<FxHashSet<_>>();
        let mut missing = wanted.difference(&ways).copied().collect::<Vec<_>>();
        missing.sort_unstable();
        check.missing_features.extend(missing);
        present.len()
    };
    // Live states name their streets without a selector.
    let updated = match &change.kind {
        ChangeKind::Traffic(change) if !change.updates.is_empty() => {
            let ways = change.updates.iter().map(|update| update.feature_id);
            missing_features(&ways.collect::<Vec<_>>())
        }
        _ => 0,
    };
    check.edges += updated;
    let everywhere = match &change.kind {
        ChangeKind::Profile(_) => true,
        ChangeKind::Traffic(change) => change.selector.is_none(),
        _ => false,
    };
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
            missing_features(&selector.features);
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
    let matches_nothing = check.edges == 0 && !named_nodes && !everywhere;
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
