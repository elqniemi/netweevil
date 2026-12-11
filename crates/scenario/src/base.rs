//! The link of a document to the dataset it was made on: anchors for edge
//! ids, a check against another build, and migration.

use std::collections::BTreeMap;

use netweevil_core::TopologyBundle;
use netweevil_query::{distance_to_segment_m, select_edges};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use serde_json::Value;

use crate::bundle::StoredDocument;
use crate::params::{parameter_values, substitute, used_parameters};
use crate::store::DocumentKind;
use crate::street::select;
use crate::{
    BaseInfo, Change, ChangeKind, EdgeAnchor, ParameterValues, Part, Result, Scenario,
    ScenarioError, Selector,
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

/// Calls `visit` for each list of edge ids in a document.
fn visit_edge_lists(value: &mut Value, visit: &mut dyn FnMut(&mut Vec<Value>)) {
    match value {
        Value::Array(items) => {
            for item in items {
                visit_edge_lists(item, visit);
            }
        }
        Value::Object(object) => {
            for (name, item) in object.iter_mut() {
                match item {
                    // The analyses of a plan hold requests, not selectors.
                    _ if name == "base" || name == "analyses" => {}
                    Value::Array(edges) if name == "edges" => visit(edges),
                    item => visit_edge_lists(item, visit),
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

/// Writes the base of a document: the dataset and an anchor for each edge id.
pub fn stamp(document: &mut Value, base: Base<'_>) -> Result<()> {
    let mut edges = Vec::new();
    visit_edge_lists(document, &mut |list| {
        edges.extend(list.iter().filter_map(Value::as_u64));
    });
    edges.sort_unstable();
    edges.dedup();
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
    };
    let made_on = info.base.unwrap_or_default();
    let same_base = made_on.topology == base.topology_id;
    let found = if same_base {
        FxHashMap::default()
    } else {
        find_anchors(base.topology, &made_on.anchors)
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
    let migrated = if !same_base && !found.is_empty() {
        let mut value = document.value.clone();
        visit_edge_lists(&mut value, &mut |list| {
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
        _ => return None,
    })
}

fn check_change(
    index: usize,
    raw: &Value,
    values: &ParameterValues,
    same_base: bool,
    found: &FxHashMap<u32, Vec<u32>>,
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
    let Some(selectors) = selectors(&change.kind) else {
        check.status = CheckStatus::NotSupportedYet;
        return check;
    };
    for selector in selectors {
        let mut selector = selector.clone();
        if !same_base && !selector.edges.is_empty() {
            let mut edges = Vec::new();
            for &edge in &selector.edges {
                match found.get(&edge) {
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
    let matches_nothing = check.edges == 0 && !matches!(change.kind, ChangeKind::Profile(_));
    check.status =
        if matches_nothing || !check.missing_edges.is_empty() || !check.missing_features.is_empty()
        {
            CheckStatus::Broken
        } else if !check.moved_edges.is_empty() {
            CheckStatus::Moved
        } else {
            CheckStatus::Ok
        };
    check
}
