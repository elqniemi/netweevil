//! The documents of the planner: parts, scenarios and plans, and the kinds
//! of change. `docs/concepts/scenarios.md` describes every member.
//!
//! Changes stay JSON values in the documents, because a member can hold a
//! parameter (`"${limit}"`). [`Change::from_value`] gives the typed form
//! after the parameters have their values.

use std::collections::BTreeMap;

use netweevil_core::{
    AccessMask, HighwayClass, RoadClass, SmoothnessClass, SurfaceClass, TemporalRule,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{Engine, Result, ScenarioError};

pub const PART_SCHEMA: &str = "netweevil.part/1";
pub const SCENARIO_SCHEMA: &str = "netweevil.scenario/1";
pub const PLAN_SCHEMA: &str = "netweevil.plan/1";
pub const EDITS_SCHEMA: &str = "netweevil.edits/1";
/// A plan expands to at most this many scenarios.
pub const MAX_PLAN_SCENARIOS: usize = 200;

/// Reads a document from JSON or YAML text.
pub fn parse_text(text: &str) -> Result<Value> {
    serde_json::from_str(text).or_else(|json_error| {
        if text.trim_start().starts_with(['{', '[']) {
            return Err(ScenarioError::invalid(json_error.to_string()));
        }
        serde_yaml::from_str(text).map_err(|error| ScenarioError::invalid(error.to_string()))
    })
}

/// Members that every document has.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct DocumentInfo {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub schema: String,
    #[serde(default)]
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Set by the store; 0 in a document that was never saved.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<BaseInfo>,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// The dataset that a document was made on.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseInfo {
    pub dataset_id: String,
    /// Id of the topology bundle.
    pub topology: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anchors: Vec<EdgeAnchor>,
    /// Nodes that operations of network edits name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub nodes: Vec<NodeAnchor>,
}

/// Where a node was, to find it again in another build of the dataset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NodeAnchor {
    pub node: u32,
    /// `[lon, lat]`.
    pub at: [f64; 2],
}

/// What an edge id stood for, to find it again in another build of the
/// dataset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeAnchor {
    pub edge: u32,
    pub feature: i64,
    /// Direction relative to the source geometry: 1 or -1.
    pub direction: i8,
    /// `[lon, lat]` of the two ends.
    pub from: [f64; 2],
    pub to: [f64; 2],
}

/// A value for a parameter. `default` may be absent; then every use gives it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Parameter {
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub default: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
}

pub type ParameterValues = BTreeMap<String, Value>;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variant {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "ParameterValues::is_empty")]
    pub parameters: ParameterValues,
    /// Replaces the change list of the part.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changes: Option<Vec<Value>>,
}

macro_rules! document {
    ($name:ident, $schema:expr, [$($member:literal),* $(,)?]) => {
        impl $name {
            /// Reads a document and rejects members it does not know.
            pub fn from_value(value: &Value) -> Result<Self> {
                check_members(value, $schema, &[$($member),*])?;
                let mut document = serde_json::from_value::<Self>(value.clone())
                    .map_err(|error| ScenarioError::invalid(format!("{}: {error}", $schema)))?;
                document.info.schema = $schema.to_string();
                Ok(document)
            }

            pub fn to_value(&self) -> Value {
                serde_json::to_value(self).expect("planner documents are JSON")
            }
        }
    };
}

const COMMON_MEMBERS: &[&str] = &[
    "schema",
    "id",
    "label",
    "description",
    "version",
    "author",
    "created_at",
    "comment",
    "base",
];

pub(crate) fn check_members(value: &Value, schema: &str, members: &[&str]) -> Result<()> {
    let object = value
        .as_object()
        .ok_or_else(|| ScenarioError::invalid(format!("a {schema} document is a JSON object")))?;
    if let Some(found) = object.get("schema").and_then(Value::as_str)
        && found != schema
    {
        return Err(ScenarioError::invalid(format!(
            "the document has schema '{found}', expected '{schema}'"
        )));
    }
    match object
        .keys()
        .find(|key| !COMMON_MEMBERS.contains(&key.as_str()) && !members.contains(&key.as_str()))
    {
        Some(key) => Err(ScenarioError::invalid(format!(
            "unknown member '{key}' in a {schema} document; it takes {}",
            members.join(", ")
        ))),
        None => Ok(()),
    }
}

/// A named list of changes that belong together.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Part {
    #[serde(flatten)]
    pub info: DocumentInfo,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub parameters: BTreeMap<String, Parameter>,
    #[serde(default)]
    pub changes: Vec<Value>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub variants: BTreeMap<String, Variant>,
}
document!(Part, PART_SCHEMA, ["parameters", "changes", "variants"]);

/// Parts and own changes on the base or on another scenario.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Scenario {
    #[serde(flatten)]
    pub info: DocumentInfo,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub based_on: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<PartEntry>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<Value>,
    #[serde(default, skip_serializing_if = "ParameterValues::is_empty")]
    pub parameters: ParameterValues,
    /// The local moment for which time limits are evaluated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    /// Public holidays (`YYYY-MM-DD`) for `at`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub holidays: Vec<String>,
}
document!(
    Scenario,
    SCENARIO_SCHEMA,
    [
        "based_on",
        "parts",
        "changes",
        "parameters",
        "at",
        "holidays"
    ]
);

/// One part in a scenario: a reference, an object with a reference, or the
/// part itself.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum PartEntry {
    Reference(String),
    Use(PartUse),
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartUse {
    /// A reference (`id`, `id@version`) or a part document.
    pub part: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<String>,
    #[serde(default, skip_serializing_if = "ParameterValues::is_empty")]
    pub parameters: ParameterValues,
    #[serde(default = "yes", skip_serializing_if = "Clone::clone")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

/// A baseline and the scenarios to compare with it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Plan {
    #[serde(flatten)]
    pub info: DocumentInfo,
    /// The base when absent or null.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<Value>,
    /// References, [`ScenarioUse`] objects or scenario documents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scenarios: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sweeps: Vec<Sweep>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<Phase>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub analyses: Vec<PlannedAnalysis>,
    #[serde(default)]
    pub conflicts: ConflictPolicy,
}
document!(
    Plan,
    PLAN_SCHEMA,
    [
        "baseline",
        "scenarios",
        "sweeps",
        "phases",
        "analyses",
        "conflicts"
    ]
);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    /// The last change in the order wins and the report lists the conflict.
    #[default]
    LastWins,
    Error,
}

/// A stored or inline scenario with other values.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScenarioUse {
    /// A reference or a scenario document.
    pub scenario: Value,
    /// Name in the results; the id of the scenario when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "ParameterValues::is_empty")]
    pub parameters: ParameterValues,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// One scenario for each combination of parameter values.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sweep {
    pub id: String,
    pub scenario: Value,
    pub parameters: BTreeMap<String, Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
}

/// A scenario at a date.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Phase {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub date: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<String>,
    pub scenario: Value,
    #[serde(default, skip_serializing_if = "ParameterValues::is_empty")]
    pub parameters: ParameterValues,
}

/// An analysis that belongs to a plan. `analysis` names an endpoint, see
/// [`crate::compare::Analysis`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlannedAnalysis {
    pub id: String,
    pub analysis: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The request body of the endpoint.
    pub request: Value,
}

/// One change with its parameters replaced by values.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub id: Option<String>,
    pub note: Option<String>,
    pub when: Option<When>,
    pub kind: ChangeKind,
}

impl Change {
    pub fn from_value(value: &Value) -> Result<Self> {
        let Value::Object(object) = value else {
            return Err(ScenarioError::invalid("a change is a JSON object"));
        };
        let mut object = object.clone();
        let mut text = |name: &str| -> Result<Option<String>> {
            match object.remove(name) {
                None | Some(Value::Null) => Ok(None),
                Some(Value::String(text)) => Ok(Some(text)),
                Some(Value::Number(number)) if name == "id" => Ok(Some(number.to_string())),
                Some(_) => Err(ScenarioError::invalid(format!("'{name}' must be a string"))),
            }
        };
        let (id, kind, note) = (text("id")?, text("kind")?, text("note")?);
        let kind = kind.ok_or_else(|| ScenarioError::invalid("a change needs 'kind'"))?;
        let when = object
            .remove("when")
            .filter(|when| !when.is_null())
            .map(serde_json::from_value::<When>)
            .transpose()
            .map_err(|error| ScenarioError::invalid(format!("'when': {error}")))?;
        let mut tagged = Map::new();
        tagged.insert(kind.clone(), Value::Object(object));
        let kind = serde_json::from_value::<ChangeKind>(Value::Object(tagged))
            .map_err(|error| ScenarioError::invalid(format!("'{kind}' change: {error}")))?;
        Ok(Self {
            id,
            note,
            when,
            kind,
        })
    }

    pub fn to_value(&self) -> Value {
        let tagged = serde_json::to_value(&self.kind).expect("changes are JSON");
        let Value::Object(tagged) = tagged else {
            unreachable!("a change kind is tagged");
        };
        let (kind, members) = tagged.into_iter().next().expect("a change kind is tagged");
        let mut object = Map::new();
        if let Some(id) = &self.id {
            object.insert("id".into(), id.clone().into());
        }
        object.insert("kind".into(), kind.into());
        if let Some(note) = &self.note {
            object.insert("note".into(), note.clone().into());
        }
        if let Some(when) = &self.when {
            object.insert(
                "when".into(),
                serde_json::to_value(when).expect("time limits are JSON"),
            );
        }
        if let Value::Object(members) = members {
            object.extend(members);
        }
        Value::Object(object)
    }
}

/// The kinds of change. Add an arm for a new kind, say in [`Self::affects`]
/// which engines must look at it, and evaluate it there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChangeKind {
    Close(CloseChange),
    SetEdges(SetEdgesChange),
    Adjust(AdjustChange),
    Turns(TurnsChange),
    Schedule(ScheduleChange),
    Profile(ProfileChange),
    NetworkEdit(NetworkEditChange),
    Signals(SignalsChange),
    Traffic(TrafficChange),
    Demand(DemandChange),
    Places(PlacesChange),
    Transit(TransitChange),
    Feeds(FeedsChange),
    Indoor(IndoorChange),
    Simulation(SimulationChange),
}

impl ChangeKind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::Close(_) => "close",
            Self::SetEdges(_) => "set_edges",
            Self::Adjust(_) => "adjust",
            Self::Turns(_) => "turns",
            Self::Schedule(_) => "schedule",
            Self::Profile(_) => "profile",
            Self::NetworkEdit(_) => "network_edit",
            Self::Signals(_) => "signals",
            Self::Traffic(_) => "traffic",
            Self::Demand(_) => "demand",
            Self::Places(_) => "places",
            Self::Transit(_) => "transit",
            Self::Feeds(_) => "feeds",
            Self::Indoor(_) => "indoor",
            Self::Simulation(_) => "simulation",
        }
    }

    /// The engines whose results the change can alter. An engine leaves out
    /// a change that does not name it and lists it as not applicable.
    pub fn affects(&self) -> &'static [Engine] {
        use Engine::*;
        match self {
            Self::Close(_)
            | Self::SetEdges(_)
            | Self::Adjust(_)
            | Self::Turns(_)
            | Self::Schedule(_)
            | Self::Profile(_)
            | Self::NetworkEdit(_) => &[Street, Transit, DoorToDoor, Simulation, Siting, Fleet],
            Self::Signals(_) | Self::Traffic(_) => &[Street, DoorToDoor, Simulation, Siting, Fleet],
            Self::Demand(_) => &[Siting, Fleet, Simulation],
            Self::Places(_) => &[Siting, Fleet],
            Self::Transit(_) | Self::Feeds(_) => &[Transit, DoorToDoor],
            Self::Indoor(_) => &[Indoor, DoorToDoor],
            Self::Simulation(_) => &[Simulation],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloseChange {
    #[serde(rename = "where")]
    pub selector: Selector,
    #[serde(default, skip_serializing_if = "ModeList::is_empty")]
    pub modes: ModeList,
    #[serde(default, skip_serializing_if = "ModeList::is_empty")]
    pub except_modes: ModeList,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetEdgesChange {
    #[serde(rename = "where")]
    pub selector: Selector,
    pub set: EdgeValues,
}

/// New values of edge attributes; absent members stay as they are.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EdgeValues {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_speed_kph: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highway: Option<HighwayClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<SurfaceClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smoothness: Option<SmoothnessClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lanes: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toll: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub access: BTreeMap<ModeName, AccessValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<DirectionValue>,
    /// Modes that `direction` binds; all vehicles when empty.
    #[serde(default, skip_serializing_if = "ModeList::is_empty")]
    pub direction_modes: ModeList,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessValue {
    Yes,
    No,
    Destination,
}

/// The allowed direction of travel, relative to the source geometry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DirectionValue {
    Forward,
    Backward,
    Both,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AdjustChange {
    #[serde(rename = "where")]
    pub selector: Selector,
    #[serde(default, skip_serializing_if = "ModeList::is_empty")]
    pub modes: ModeList,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_factor: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_factor: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_time_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_cost: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnAction {
    Ban,
    Allow,
}

/// Turns from an edge of `from` onto an edge of `to`, or the source
/// restriction relations to lift.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TurnsChange {
    pub action: TurnAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<Selector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<Selector>,
    /// Only at junctions within `radius_m` of this position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<Near>,
    #[serde(default, skip_serializing_if = "ModeList::is_empty")]
    pub modes: ModeList,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub relations: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScheduleChange {
    #[serde(rename = "where")]
    pub selector: Selector,
    #[serde(default)]
    pub rules: Vec<TemporalRule>,
    /// The rules take the place of those of the dataset.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replace: bool,
    /// No rule applies, and a direction that only a schedule opens is open.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub open: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileChange {
    /// All profiles when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    /// Members of a profile document that replace those of the profile.
    pub overrides: Map<String, Value>,
}

/// Street geometry: new, moved, split and deleted edges and nodes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NetworkEditChange {
    /// An edit log, `id` or `id@version`. Its operations come first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edits: Option<String>,
    /// A named state of the log.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operations: Vec<Value>,
}

/// Control of junctions.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalsChange {
    /// The junctions: `nodes`, `area` or `near`.
    #[serde(rename = "where")]
    pub junctions: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<Value>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remove: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add: Option<Value>,
}

/// Speeds and flows by time of week.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrafficChange {
    #[serde(default, rename = "where", skip_serializing_if = "Option::is_none")]
    pub selector: Option<Selector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_kph: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factor: Option<Value>,
    /// Id of a traffic set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DemandChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factor: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub r#move: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_share: Option<Value>,
}

/// Facilities, depots and candidate sites.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacesChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub set: Vec<Value>,
}

/// Timetable changes of one feed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitChange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_id: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operations: Vec<Value>,
    /// Id of a GTFS editor document, or the document.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub document: Option<Value>,
}

/// The set of feeds in use.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FeedsChange {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replace: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndoorChange {
    pub site_id: String,
    pub operations: Vec<Value>,
}

/// Members of a simulation scenario that replace those of the run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SimulationChange {
    pub overrides: Map<String, Value>,
}

/// One mode or a group of modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModeName {
    // Groups come first, so that single modes are applied after them.
    All,
    Vehicle,
    MotorVehicle,
    Car,
    Bicycle,
    Foot,
    Bus,
    Hgv,
    Taxi,
    Motorcycle,
    Moped,
}

impl ModeName {
    pub fn bits(self) -> u16 {
        match self {
            Self::All => AccessMask::ALL,
            Self::Vehicle => AccessMask::VEHICLES,
            Self::MotorVehicle => AccessMask::MOTOR_VEHICLES,
            Self::Car => AccessMask::CAR,
            Self::Bicycle => AccessMask::BICYCLE,
            Self::Foot => AccessMask::FOOT,
            Self::Bus => AccessMask::BUS,
            Self::Hgv => AccessMask::HGV,
            Self::Taxi => AccessMask::TAXI,
            Self::Motorcycle => AccessMask::MOTORCYCLE,
            Self::Moped => AccessMask::MOPED,
        }
    }
}

/// Modes as `AccessMask` bits; empty for "not given".
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ModeList(pub Vec<ModeName>);

impl ModeList {
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn bits(&self) -> u16 {
        self.0.iter().fold(0, |bits, mode| bits | mode.bits())
    }

    pub fn bits_or(&self, default: u16) -> u16 {
        if self.is_empty() {
            default
        } else {
            self.bits()
        }
    }
}

/// Chooses directed street edges: members are combined with *and*, the
/// values of a list with *or*.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selector {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub all: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edges: Vec<u32>,
    /// Edges that operations of a `network_edit` change made, by the `id` of
    /// the operation (`bridge`) or one of its edges (`bridge/2`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub refs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<i64>,
    /// GeoJSON Polygon or MultiPolygon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<Area>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub within: Option<Area>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub near: Option<Near>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub highway: Vec<HighwayClass>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub road_class: Vec<RoadClass>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub surface: Vec<SurfaceClass>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
    #[serde(default, skip_serializing_if = "ModeList::is_empty")]
    pub modes: ModeList,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_speed_kph: Option<SpeedRange>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, AttributeValues>,
    /// `forward` or `backward`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<DirectionValue>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub except: Option<Box<Selector>>,
    /// A selector without a match is an error.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub required: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeedRange {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub above: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub below: Option<f32>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum AttributeValues {
    One(String),
    Any(Vec<String>),
}

impl AttributeValues {
    pub fn as_slice(&self) -> &[String] {
        match self {
            Self::One(value) => std::slice::from_ref(value),
            Self::Any(values) => values,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Near {
    pub lon: f64,
    pub lat: f64,
    #[serde(default = "default_radius")]
    pub radius_m: f64,
}

fn default_radius() -> f64 {
    25.0
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", deny_unknown_fields)]
pub enum Area {
    Polygon {
        coordinates: netweevil_query::PolygonRings,
    },
    MultiPolygon {
        coordinates: Vec<netweevil_query::PolygonRings>,
    },
}

impl Area {
    pub fn polygons(&self) -> Vec<netweevil_query::PolygonRings> {
        match self {
            Self::Polygon { coordinates } => vec![coordinates.clone()],
            Self::MultiPolygon { coordinates } => coordinates.clone(),
        }
    }
}

/// Limits of a change in local time.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct When {
    /// First day, or first moment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// Last day (the day belongs to the period), or the moment it ends.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<DayName>,
    /// `HH:MM-HH:MM`; a period may pass midnight.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hours: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DayName {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
    Weekdays,
    Weekend,
    Holidays,
}
