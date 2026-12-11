//! Edit logs: network edits with their history, as planner documents.
//!
//! A log is a document of the kind `edits`. Each version of it is one entry
//! that never changes: what a user did, and which earlier entries hold after
//! it. So the state before every edit stays readable, undo and redo only
//! choose another state, and a history takes as much space as its edits.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::Operation;
use crate::base::{Base, stamp};
use crate::model::check_members;
use crate::store::{DocumentKind, PlannerStore, Reference, SaveOptions, check_id, save};
use crate::{DocumentInfo, EDITS_SCHEMA, NetworkEditChange, Result, ScenarioError};

/// Operations that one state can hold.
pub const MAX_OPERATIONS: usize = 20_000;
/// Attempts to append when others append at the same time.
const ATTEMPTS: usize = 20;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EditAction {
    /// Operations that follow the state before.
    #[default]
    Edit,
    /// Operations that were read from a file.
    Import,
    /// The state without its last entry.
    Undo,
    /// The state with the entry that the last undo took away.
    Redo,
    /// The state of an earlier entry.
    Goto,
    /// A name for the state of an entry.
    Name,
    /// The edits are in the dataset now; the state is empty.
    Apply,
}

/// Where the edits of a state went.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AppliedTo {
    pub dataset_id: String,
    /// Topology bundle of the dataset with the edits.
    pub topology: String,
    /// Number of the dataset state before, to restore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_before: Option<u32>,
}

/// One version of an edit log.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EditEntry {
    #[serde(flatten)]
    pub info: DocumentInfo,
    #[serde(default)]
    pub action: EditAction,
    /// Earlier entries whose operations hold, in order. The operations of
    /// this entry follow them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holds: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operations: Vec<Value>,
    /// Entries that redo puts back, the next one last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub undone: Vec<u32>,
    /// The entry that `undo`, `redo`, `goto` and `name` are about.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<u32>,
    /// The name that a `name` entry gives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applied: Option<AppliedTo>,
}

impl EditEntry {
    pub fn from_value(value: &Value) -> Result<Self> {
        let members = [
            "action",
            "holds",
            "operations",
            "undone",
            "entry",
            "name",
            "applied",
        ];
        check_members(value, EDITS_SCHEMA, &members)?;
        let mut entry = serde_json::from_value::<Self>(value.clone())
            .map_err(|error| ScenarioError::invalid(format!("{EDITS_SCHEMA}: {error}")))?;
        entry.info.schema = EDITS_SCHEMA.into();
        Ok(entry)
    }

    pub fn to_value(&self) -> Value {
        serde_json::to_value(self).expect("planner documents are JSON")
    }

    /// The entries whose operations make the state after this one.
    fn groups(&self) -> Vec<u32> {
        let mut groups = self.holds.clone();
        if !self.operations.is_empty() {
            groups.push(self.info.version);
        }
        groups
    }

    pub(crate) fn validate(&self) -> Result<()> {
        for (index, operation) in self.operations.iter().enumerate() {
            Operation::from_value(operation)
                .map_err(|error| error.within(format!("operation {}", index + 1)))?;
        }
        self.name.as_deref().map_or(Ok(()), check_name)
    }
}

/// Names of states are ids that are not numbers.
fn check_name(name: &str) -> Result<()> {
    check_id(name)?;
    if name.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(ScenarioError::invalid(format!(
            "'{name}' is the number of an entry, not a name"
        )));
    }
    Ok(())
}

/// Who did something, and why.
#[derive(Debug, Clone, Default)]
pub struct Authorship {
    pub author: Option<String>,
    pub comment: Option<String>,
    /// RFC 3339 time.
    pub created_at: Option<String>,
}

/// What to append to a log.
#[derive(Debug, Clone)]
pub enum Step {
    Edit(Vec<Value>),
    Import(Vec<Value>),
    Undo,
    Redo,
    /// A number of an entry or the name of a state.
    Goto(String),
    /// Names the state of an entry; the current one when `state` is `None`.
    Name {
        name: String,
        state: Option<String>,
    },
    /// The state of entry `version` is in the dataset now. Edits that came
    /// after it stay.
    Apply {
        version: u32,
        applied: AppliedTo,
    },
}

/// A state of a log.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct EditState {
    /// The entry that the state belongs to; 0 for an empty log.
    pub version: u32,
    pub operations: Vec<Value>,
    /// The dataset build that the edge and node ids belong to.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub topology: Option<String>,
}

/// An entry in the list of the history.
#[derive(Debug, Clone, Serialize)]
pub struct HistoryItem {
    pub version: u32,
    pub action: EditAction,
    /// Kinds of the operations and how many there are.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub operations: BTreeMap<String, usize>,
    /// The operations hold in the current state.
    pub holds: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entry: Option<u32>,
    /// Names of the state after this entry.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub applied: Option<AppliedTo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct History {
    pub id: String,
    pub version: u32,
    pub can_undo: bool,
    pub can_redo: bool,
    /// The newest entry first.
    pub entries: Vec<HistoryItem>,
}

/// An edit log in a store.
#[derive(Clone, Copy)]
pub struct EditLog<'a> {
    pub store: &'a dyn PlannerStore,
    pub id: &'a str,
}

const KIND: DocumentKind = DocumentKind::Edits;

impl EditLog<'_> {
    fn reference(&self, version: Option<u32>) -> Reference {
        Reference {
            id: self.id.to_string(),
            version,
        }
    }

    pub fn entry(&self, version: u32) -> Result<EditEntry> {
        EditEntry::from_value(&self.store.find(KIND, &self.reference(Some(version)))?)
    }

    /// The last entry; an empty one for a log without entries.
    pub fn latest(&self) -> Result<EditEntry> {
        match self.store.versions(KIND, self.id)?.last() {
            Some(&version) => self.entry(version),
            None => Ok(EditEntry::default()),
        }
    }

    /// The entry that a number, a name or `None` (the last one) stands for.
    pub fn find(&self, state: Option<&str>) -> Result<EditEntry> {
        let Some(state) = state else {
            let latest = self.latest()?;
            return if latest.info.version > 0 {
                Ok(latest)
            } else {
                self.store.find(KIND, &self.reference(None)).map(|_| latest)
            };
        };
        if let Ok(version) = state.parse::<u32>() {
            return self.entry(version);
        }
        check_name(state)?;
        // The newest entry that gives the name wins.
        for version in self.store.versions(KIND, self.id)?.into_iter().rev() {
            let entry = self.entry(version)?;
            if entry.name.as_deref() == Some(state)
                && let Some(named) = entry.entry
            {
                return self.entry(named);
            }
        }
        Err(ScenarioError::NotFound(format!(
            "the edits '{}' have no state '{state}'",
            self.id
        )))
    }

    /// The operations that hold after `entry`.
    pub fn state(&self, entry: &EditEntry) -> Result<EditState> {
        let mut operations = Vec::new();
        let mut topology = entry.info.base.as_ref().map(|base| base.topology.clone());
        for &version in &entry.holds {
            let group = self.entry(version)?;
            let made_on = group.info.base.map(|base| base.topology);
            topology = topology.or(made_on);
            operations.extend(group.operations);
        }
        operations.extend(entry.operations.iter().cloned());
        Ok(EditState {
            version: entry.info.version,
            topology: topology.filter(|_| !operations.is_empty()),
            operations,
        })
    }

    pub fn history(&self) -> Result<History> {
        let latest = self.find(None)?;
        let holds = latest.groups();
        let mut names = BTreeMap::<String, u32>::new();
        let mut entries = Vec::new();
        for version in self.store.versions(KIND, self.id)?.into_iter().rev() {
            let entry = self.entry(version)?;
            if let (Some(name), Some(named)) = (&entry.name, entry.entry) {
                names.entry(name.clone()).or_insert(named);
            }
            let mut operations = BTreeMap::new();
            for operation in &entry.operations {
                let op = operation.get("op").and_then(Value::as_str);
                *operations.entry(op.unwrap_or("").to_string()).or_insert(0) += 1;
            }
            entries.push(HistoryItem {
                version,
                action: entry.action,
                operations,
                holds: holds.contains(&version),
                entry: entry.entry,
                names: Vec::new(),
                applied: entry.applied,
                author: entry.info.author,
                created_at: entry.info.created_at,
                comment: entry.info.comment,
            });
        }
        for entry in &mut entries {
            let of = names.iter().filter(|(_, named)| **named == entry.version);
            entry.names = of.map(|(name, _)| name.clone()).collect();
        }
        Ok(History {
            id: self.id.to_string(),
            version: latest.info.version,
            can_undo: !holds.is_empty(),
            can_redo: !latest.undone.is_empty(),
            entries,
        })
    }

    /// The entry that `step` makes after `latest`, not stored yet.
    pub fn next(&self, latest: &EditEntry, step: &Step) -> Result<EditEntry> {
        let version = latest.info.version + 1;
        let mut entry = EditEntry {
            info: DocumentInfo {
                id: self.id.to_string(),
                label: latest.info.label.clone(),
                description: latest.info.description.clone(),
                version,
                ..Default::default()
            },
            holds: latest.groups(),
            ..Default::default()
        };
        match step {
            Step::Edit(operations) | Step::Import(operations) => {
                if operations.is_empty() {
                    return Err(ScenarioError::invalid("'operations' is empty"));
                }
                entry.action = match step {
                    Step::Import(_) => EditAction::Import,
                    _ => EditAction::Edit,
                };
                entry.operations = operations
                    .iter()
                    .enumerate()
                    .map(|(index, operation)| named(operation, version, index + 1))
                    .collect();
            }
            Step::Undo => {
                entry.action = EditAction::Undo;
                let last = entry
                    .holds
                    .pop()
                    .ok_or_else(|| ScenarioError::Conflict("there is nothing to undo".into()))?;
                entry.undone = latest.undone.clone();
                entry.undone.push(last);
                entry.entry = Some(last);
            }
            Step::Redo => {
                entry.action = EditAction::Redo;
                entry.undone = latest.undone.clone();
                let next = entry
                    .undone
                    .pop()
                    .ok_or_else(|| ScenarioError::Conflict("there is nothing to redo".into()))?;
                entry.holds.push(next);
                entry.entry = Some(next);
            }
            Step::Goto(state) => {
                let target = self.find(Some(state))?;
                entry.action = EditAction::Goto;
                entry.holds = target.groups();
                entry.entry = Some(target.info.version);
            }
            Step::Name { name, state } => {
                check_name(name)?;
                let target = match state {
                    Some(state) => self.find(Some(state))?.info.version,
                    None => latest.info.version,
                };
                if target == 0 {
                    return Err(ScenarioError::invalid("the log has no state to name yet"));
                }
                entry.action = EditAction::Name;
                entry.undone = latest.undone.clone();
                entry.name = Some(name.clone());
                entry.entry = Some(target);
            }
            Step::Apply { version, applied } => {
                entry.action = EditAction::Apply;
                let done = self.entry(*version)?.groups();
                entry.holds.retain(|group| !done.contains(group));
                entry.applied = Some(applied.clone());
                entry.entry = Some(*version);
            }
        }
        Ok(entry)
    }

    /// Appends a step. `check` looks at the new entry and the operations of
    /// its state before they are stored, and its answer comes back too.
    pub fn append<T>(
        &self,
        step: &Step,
        expected_version: Option<u32>,
        by: &Authorship,
        base: Option<Base<'_>>,
        check: impl Fn(&EditEntry, &EditState) -> Result<T>,
    ) -> Result<(EditEntry, T)> {
        check_id(self.id)?;
        for attempt in 1.. {
            let latest = self.latest()?;
            if let Some(expected) = expected_version
                && expected != latest.info.version
            {
                return Err(ScenarioError::Conflict(format!(
                    "the edits '{}' are at version {}, not {expected}; read them again and repeat \
                     the change",
                    self.id, latest.info.version
                )));
            }
            let mut entry = self.next(&latest, step)?;
            let state = self.state(&entry)?;
            if state.operations.len() > MAX_OPERATIONS {
                return Err(ScenarioError::invalid(format!(
                    "a state of an edit log holds at most {MAX_OPERATIONS} operations"
                )));
            }
            if !entry.operations.is_empty()
                && let (Some(base), Some(made_on)) = (base, &state.topology)
                && made_on != base.topology_id
            {
                return Err(ScenarioError::Conflict(format!(
                    "the edits '{}' were made on another build of the dataset; move them to this \
                     one first (check with migrate)",
                    self.id
                )));
            }
            let checked = check(&entry, &state)?;
            let mut value = entry.to_value();
            if let Some(base) = base.filter(|_| !entry.operations.is_empty()) {
                stamp(&mut value, base)?;
            }
            let options = SaveOptions {
                expected_version: Some(latest.info.version),
                author: by.author.clone(),
                comment: by.comment.clone(),
                created_at: by.created_at.clone(),
            };
            match save(self.store, KIND, &value, &options) {
                Ok(stored) => {
                    entry = EditEntry::from_value(&stored)?;
                    return Ok((entry, checked));
                }
                // Another writer was first: the step follows its entry.
                Err(ScenarioError::Conflict(_))
                    if expected_version.is_none() && attempt < ATTEMPTS => {}
                Err(error) => return Err(error),
            }
        }
        unreachable!("the attempts end with a return")
    }
}

/// Gives an operation an id that stays the same in later states.
fn named(operation: &Value, version: u32, number: usize) -> Value {
    let mut operation = operation.clone();
    if let Some(object) = operation.as_object_mut()
        && object.get("id").is_none_or(Value::is_null)
    {
        object.insert("id".into(), format!("e{version}-{number}").into());
    }
    operation
}

/// The version of a log as one entry that holds all its operations, for a
/// file or another store.
pub(crate) fn flat(store: &dyn PlannerStore, value: &Value) -> Result<Value> {
    let entry = EditEntry::from_value(value)?;
    if entry.holds.is_empty() && entry.undone.is_empty() && entry.entry.is_none() {
        return Ok(value.clone());
    }
    let id = entry.info.id.clone();
    let log = EditLog { store, id: &id };
    let state = log.state(&entry)?;
    let mut base = entry.info.base.clone();
    for &version in &entry.holds {
        let Some(other) = log.entry(version)?.info.base else {
            continue;
        };
        match &mut base {
            Some(base) if base.topology == other.topology => {
                for anchor in other.anchors {
                    if !base.anchors.iter().any(|known| known.edge == anchor.edge) {
                        base.anchors.push(anchor);
                    }
                }
            }
            Some(_) => {}
            None => base = Some(other),
        }
    }
    let flat = EditEntry {
        info: DocumentInfo { base, ..entry.info },
        action: EditAction::Import,
        operations: state.operations,
        ..Default::default()
    };
    Ok(flat.to_value())
}

/// Replaces the reference of a network edit with the operations of the log.
pub(crate) fn expand(
    store: &dyn PlannerStore,
    change: &mut NetworkEditChange,
) -> Result<Option<crate::resolve::MadeOn>> {
    let state = change.state.take();
    let Some(raw) = change.edits.take() else {
        return match state {
            Some(_) => Err(ScenarioError::invalid("'state' needs 'edits'")),
            None => Ok(None),
        };
    };
    let reference = Reference::parse(&raw)?;
    if reference.version.is_some() && state.is_some() {
        return Err(ScenarioError::invalid(
            "give a version in 'edits' or a 'state', not both",
        ));
    }
    let log = EditLog {
        store,
        id: &reference.id,
    };
    let wanted = reference
        .version
        .map(|version| version.to_string())
        .or(state);
    let found = log.state(&log.find(wanted.as_deref())?)?;
    let made_on = found.topology.map(|topology| crate::resolve::MadeOn {
        document: format!("edits '{}@{}'", reference.id, found.version),
        topology,
        // Its operations name edges and nodes of that build.
        names_ids: !found.operations.is_empty(),
    });
    let mut operations = found.operations;
    operations.append(&mut change.operations);
    change.operations = operations;
    Ok(made_on)
}
