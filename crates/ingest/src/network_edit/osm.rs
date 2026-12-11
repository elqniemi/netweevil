//! OSM objects for a network editor: the source objects of a dataset with
//! their tags, and change files.

use std::collections::BTreeMap;
use std::fmt::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use netweevil_core::TopologyBundle;
use netweevil_persist::manifest::DatasetManifest;
use netweevil_persist::read_source_snapshot_bundle;
use osmpbfreader::{OsmId, OsmObj};

use super::osm_tags;
use crate::access::ConditionalCounts;
use crate::osm_change::{ChangeAction, effective_changes, parse_osm_change, read_osm_change_file};
use crate::pbf::{IdIndex, ObjectKind, OsmSource};
use crate::scan::{PendingWay, RuleSetInterner, pending_osm_way};
use crate::source::{OsmSourceSnapshot, OsmSourceState, open_base};

pub type TagMap = BTreeMap<String, String>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ObjectAction {
    Create,
    Modify,
    Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemberKind {
    Node,
    Way,
    Relation,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub kind: MemberKind,
    pub id: i64,
    pub role: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ObjectData {
    Node { lon: f64, lat: f64 },
    Way { nodes: Vec<i64> },
    Relation { members: Vec<Member> },
}

/// One object of a change file.
#[derive(Debug, Clone, PartialEq)]
pub struct ChangedObject {
    pub action: ObjectAction,
    pub id: i64,
    pub data: ObjectData,
    pub tags: TagMap,
}

fn tag_map(tags: &osmpbfreader::Tags) -> TagMap {
    tags.iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

fn converted(object: &OsmObj, action: ObjectAction) -> ChangedObject {
    let (id, data, tags) = match object {
        OsmObj::Node(node) => (
            node.id.0,
            ObjectData::Node {
                lon: node.lon(),
                lat: node.lat(),
            },
            &node.tags,
        ),
        OsmObj::Way(way) => (
            way.id.0,
            ObjectData::Way {
                nodes: way.nodes.iter().map(|node| node.0).collect(),
            },
            &way.tags,
        ),
        OsmObj::Relation(relation) => {
            let members = relation.refs.iter().map(|member| Member {
                kind: match member.member {
                    OsmId::Node(_) => MemberKind::Node,
                    OsmId::Way(_) => MemberKind::Way,
                    OsmId::Relation(_) => MemberKind::Relation,
                },
                id: member.member.inner_id(),
                role: member.role.to_string(),
            });
            (
                relation.id.0,
                ObjectData::Relation {
                    members: members.collect(),
                },
                &relation.tags,
            )
        }
    };
    ChangedObject {
        action,
        id,
        data,
        tags: tag_map(tags),
    }
}

/// Reads an osmChange document; of several versions of an object the newest
/// one counts.
pub fn read_osm_change(text: &str) -> Result<Vec<ChangedObject>> {
    Ok(effective_changes(parse_osm_change(text.as_bytes())?)
        .into_iter()
        .map(|change| {
            let action = match change.action {
                ChangeAction::Create => ObjectAction::Create,
                ChangeAction::Modify => ObjectAction::Modify,
                ChangeAction::Delete => ObjectAction::Delete,
            };
            converted(&change.object, action)
        })
        .collect())
}

/// Writes an osmChange document.
pub fn write_osm_change(objects: &[ChangedObject]) -> String {
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<osmChange version=\"0.6\" generator=\"NetWeevil\">\n",
    );
    for object in objects {
        let action = match object.action {
            ObjectAction::Create => "create",
            ObjectAction::Modify => "modify",
            ObjectAction::Delete => "delete",
        };
        let _ = writeln!(xml, "  <{action}>");
        let id = object.id;
        // The versions of the source are not kept; 1 marks them as present.
        let name = match &object.data {
            ObjectData::Node { lon, lat } => {
                let _ = writeln!(
                    xml,
                    "    <node id=\"{id}\" version=\"1\" lat=\"{lat:.7}\" lon=\"{lon:.7}\">"
                );
                "node"
            }
            ObjectData::Way { nodes } => {
                let _ = writeln!(xml, "    <way id=\"{id}\" version=\"1\">");
                for node in nodes {
                    let _ = writeln!(xml, "      <nd ref=\"{node}\"/>");
                }
                "way"
            }
            ObjectData::Relation { members } => {
                let _ = writeln!(xml, "    <relation id=\"{id}\" version=\"1\">");
                for member in members {
                    let kind = match member.kind {
                        MemberKind::Node => "node",
                        MemberKind::Way => "way",
                        MemberKind::Relation => "relation",
                    };
                    let _ = writeln!(
                        xml,
                        "      <member type=\"{kind}\" ref=\"{}\" role=\"{}\"/>",
                        member.id,
                        escaped(&member.role)
                    );
                }
                "relation"
            }
        };
        for (key, value) in &object.tags {
            let _ = writeln!(
                xml,
                "      <tag k=\"{}\" v=\"{}\"/>",
                escaped(key),
                escaped(value)
            );
        }
        let _ = writeln!(xml, "    </{name}>\n  </{action}>");
    }
    xml.push_str("</osmChange>\n");
    xml
}

fn escaped(text: &str) -> String {
    let mut result = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => result.push_str("&amp;"),
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            '"' => result.push_str("&quot;"),
            '\n' | '\r' | '\t' => {
                let _ = write!(result, "&#{};", u32::from(character));
            }
            character => result.push(character),
        }
    }
    result
}

/// The OSM objects that a dataset was built from.
pub struct SourceNetwork {
    state: OsmSourceState,
    topology_node_ids: Vec<i64>,
    extract: PathBuf,
    change_files: Vec<String>,
    tolerance_m: f64,
}

/// Objects with their tags.
#[derive(Debug, Default)]
pub struct SourceObjects {
    pub nodes: BTreeMap<i64, ChangedObject>,
    pub ways: BTreeMap<i64, ChangedObject>,
    pub relations: BTreeMap<i64, ChangedObject>,
}

impl SourceNetwork {
    /// Reads the source snapshot of a dataset. `topology` is its topology.
    pub fn open(manifest: &DatasetManifest, topology: &TopologyBundle) -> Result<Self> {
        let name = &manifest.dataset_id.0;
        let bundle = manifest.source_snapshot_bundle.as_ref().with_context(|| {
            format!(
                "dataset '{name}' ({}) keeps no OSM source objects, so its edits cannot become \
                 OSM changes; they work in a scenario",
                manifest.source_format.label()
            )
        })?;
        let snapshot: OsmSourceSnapshot = read_source_snapshot_bundle(&bundle.path)?;
        let current = manifest.topology_bundle.as_ref().map(|b| &b.bundle_id);
        if Some(&snapshot.source_topology_bundle_id) != current {
            bail!("the bundles of dataset '{name}' belong to different builds; re-import it");
        }
        let topology_node_ids = snapshot.topology_node_ids.clone();
        Ok(Self {
            state: OsmSourceState::from_snapshot(snapshot, topology)?,
            topology_node_ids,
            extract: PathBuf::from(&manifest.source_path),
            change_files: manifest.change_files.clone(),
            tolerance_m: manifest
                .compaction
                .as_ref()
                .map_or(0.0, |compaction| compaction.tolerance_m),
        })
    }

    /// How far the compaction of the dataset moved its lines.
    pub fn tolerance_m(&self) -> f64 {
        self.tolerance_m
    }

    /// OSM id of a topology node.
    pub fn node_id(&self, node: u32) -> i64 {
        self.topology_node_ids[node as usize]
    }

    /// Topology node of an OSM node; `None` for one that compaction removed.
    pub fn topology_node(&self, id: i64) -> Option<u32> {
        let found = self.topology_node_ids.binary_search(&id).ok()?;
        Some(found as u32)
    }

    pub fn position(&self, id: i64) -> Option<[f64; 2]> {
        self.state.node_position(id)
    }

    pub fn way_nodes(&self, id: i64) -> Option<&[i64]> {
        self.state.way(id).map(|way| way.node_ids.as_slice())
    }

    /// Ids below this are free for new nodes, ways and relations.
    pub fn least_id(&self) -> i64 {
        self.state.least_id().min(0)
    }

    /// Reads objects with their tags from the extract that the dataset was
    /// imported from and the change files that it was updated with.
    pub fn read(&self, nodes: &[i64], ways: &[i64], relations: &[i64]) -> Result<SourceObjects> {
        let mut found = SourceObjects::default();
        let wanted = [
            (ObjectKind::Node, nodes),
            (ObjectKind::Way, ways),
            (ObjectKind::Relation, relations),
        ];
        if wanted.iter().all(|(_, ids)| ids.is_empty()) {
            return Ok(found);
        }
        let mut extract = open_base(&self.extract, self.state.base())?;
        for (kind, ids) in wanted {
            if ids.is_empty() {
                continue;
            }
            let ids = IdIndex::new(ids.to_vec());
            extract.read_pass(
                kind,
                |objects| {
                    objects
                        .filter(|object| ids.contains(object.id().inner_id()))
                        .map(|object| converted(&object, ObjectAction::Modify))
                        .collect::<Vec<_>>()
                },
                |objects| {
                    for object in objects {
                        found.insert(object);
                    }
                },
                &mut |_| {},
            )?;
        }
        for file in &self.change_files {
            let path = Path::new(file);
            if !path.exists() {
                // The check below finds out whether the file mattered.
                continue;
            }
            for change in effective_changes(read_osm_change_file(path)?) {
                let id = change.object.id().inner_id();
                let list = match &change.object {
                    OsmObj::Node(_) => nodes,
                    OsmObj::Way(_) => ways,
                    OsmObj::Relation(_) => relations,
                };
                if list.contains(&id) && change.action != ChangeAction::Delete {
                    found.insert(converted(&change.object, ObjectAction::Modify));
                }
            }
        }
        for &id in ways {
            let known = found.ways.get(&id).is_some_and(|way| {
                let current = self.state.way(id);
                current.is_some_and(|current| same_class(way, current))
            });
            if !known {
                bail!(
                    "the tags of way {id} are not known: a change file that the dataset was \
                     updated with is gone; update the dataset from a complete extract first"
                );
            }
        }
        Ok(found)
    }
}

impl SourceObjects {
    fn insert(&mut self, object: ChangedObject) {
        let map = match object.data {
            ObjectData::Node { .. } => &mut self.nodes,
            ObjectData::Way { .. } => &mut self.ways,
            ObjectData::Relation { .. } => &mut self.relations,
        };
        map.insert(object.id, object);
    }
}

/// Whether the tags of `way` give what the dataset has for it.
fn same_class(way: &ChangedObject, current: &PendingWay) -> bool {
    let mut interner = RuleSetInterner::default();
    let mut counts = ConditionalCounts::default();
    let tags = osm_tags(&way.tags);
    let ids = current.node_ids.clone();
    let Some(mut class) = pending_osm_way(way.id, ids, &tags, &mut interner, &mut counts) else {
        return false;
    };
    // Rule sets have other numbers in the dataset.
    class.forward_temporal_rule_id = class
        .forward_temporal_rule_id
        .and(current.forward_temporal_rule_id);
    class.reverse_temporal_rule_id = class
        .reverse_temporal_rule_id
        .and(current.reverse_temporal_rule_id);
    class == *current
}
