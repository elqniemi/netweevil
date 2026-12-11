//! The operations of a `network_edit` change, as a map editor sends them:
//! one operation for one action of the user.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{DirectionValue, EdgeValues, ModeList, Result, ScenarioError};

/// Distance at which the end of a new street joins the network.
pub const DEFAULT_SNAP_M: f64 = 10.0;

/// One operation. `id` names what it makes, for later operations and for
/// the `refs` of selectors.
#[derive(Debug, Clone, PartialEq)]
pub struct Operation {
    pub id: Option<String>,
    pub note: Option<String>,
    pub kind: OperationKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OperationKind {
    AddNode(AddNode),
    AddEdge(AddEdge),
    SplitEdge(SplitEdge),
    MoveNode(MoveNode),
    ReshapeEdge(ReshapeEdge),
    ReconnectEdge(ReconnectEdge),
    JoinNodes(JoinNodes),
    DeleteEdge(DeleteEdge),
    DeleteNode(DeleteNode),
    AddReverse(AddReverse),
    SetEdge(SetEdge),
    SetNode(SetNode),
    Turn(Turn),
    LinkIndoor(LinkIndoor),
}

impl Operation {
    pub fn from_value(value: &Value) -> Result<Self> {
        let Value::Object(object) = value else {
            return Err(ScenarioError::invalid("an operation is a JSON object"));
        };
        let mut object = object.clone();
        let mut text = |name: &str| match object.remove(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(ScenarioError::invalid(format!("'{name}' must be a string"))),
        };
        let (id, op, note) = (text("id")?, text("op")?, text("note")?);
        let op = op.ok_or_else(|| ScenarioError::invalid("an operation needs 'op'"))?;
        if let Some(id) = &id {
            crate::store::check_id(id)?;
        }
        let tagged = Map::from_iter([(op, Value::Object(object))]);
        let kind = serde_json::from_value::<OperationKind>(Value::Object(tagged))
            .map_err(|error| ScenarioError::invalid(error.to_string()))?;
        Ok(Self { id, note, kind })
    }

    pub fn to_value(&self) -> Value {
        let tagged = serde_json::to_value(&self.kind).expect("operations are JSON");
        let Value::Object(tagged) = tagged else {
            unreachable!("an operation is tagged");
        };
        let (op, members) = tagged.into_iter().next().expect("an operation is tagged");
        let mut object = Map::new();
        if let Some(id) = &self.id {
            object.insert("id".into(), id.clone().into());
        }
        object.insert("op".into(), op.into());
        if let Some(note) = &self.note {
            object.insert("note".into(), note.clone().into());
        }
        if let Value::Object(members) = members {
            object.extend(members);
        }
        Value::Object(object)
    }
}

impl OperationKind {
    pub fn name(&self) -> &'static str {
        match self {
            Self::AddNode(_) => "add_node",
            Self::AddEdge(_) => "add_edge",
            Self::SplitEdge(_) => "split_edge",
            Self::MoveNode(_) => "move_node",
            Self::ReshapeEdge(_) => "reshape_edge",
            Self::ReconnectEdge(_) => "reconnect_edge",
            Self::JoinNodes(_) => "join_nodes",
            Self::DeleteEdge(_) => "delete_edge",
            Self::DeleteNode(_) => "delete_node",
            Self::AddReverse(_) => "add_reverse",
            Self::SetEdge(_) => "set_edge",
            Self::SetNode(_) => "set_node",
            Self::Turn(_) => "turn",
            Self::LinkIndoor(_) => "link_indoor",
        }
    }
}

/// A place in the network: a node of the dataset (`node`), something an
/// earlier operation made (`ref`), or a position that snaps to the network.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Value")]
pub struct PointRef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<u32>,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    /// Join the network here. The ends of a street do when absent, points
    /// between them do not.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snap: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub snap_m: Option<f64>,
    /// Elevation in metres; from the ground heights of the dataset when
    /// absent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub z: Option<f64>,
}

impl PointRef {
    pub fn at(lon: f64, lat: f64) -> Self {
        Self {
            lon: Some(lon),
            lat: Some(lat),
            ..Default::default()
        }
    }

    pub fn position(&self) -> Option<[f64; 2]> {
        Some([self.lon?, self.lat?])
    }
}

/// The members of a point; `PointRef` also reads `[lon, lat]`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PointMembers {
    node: Option<u32>,
    #[serde(rename = "ref")]
    reference: Option<String>,
    lon: Option<f64>,
    lat: Option<f64>,
    snap: Option<bool>,
    snap_m: Option<f64>,
    z: Option<f64>,
}

impl TryFrom<Value> for PointRef {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, String> {
        if let Value::Array(_) = value {
            let [lon, lat] = serde_json::from_value::<[f64; 2]>(value)
                .map_err(|_| "a position is [lon, lat]".to_string())?;
            return Ok(Self::at(lon, lat));
        }
        let members = serde_json::from_value::<PointMembers>(value)
            .map_err(|error| format!("a place: {error}"))?;
        let point = Self {
            node: members.node,
            reference: members.reference,
            lon: members.lon,
            lat: members.lat,
            snap: members.snap,
            snap_m: members.snap_m,
            z: members.z,
        };
        let position = match (point.lon, point.lat) {
            (Some(_), Some(_)) => true,
            (None, None) => false,
            _ => return Err("a position needs 'lon' and 'lat'".into()),
        };
        let given = usize::from(point.node.is_some())
            + usize::from(point.reference.is_some())
            + usize::from(position);
        if given != 1 {
            return Err("a place is one of 'node', 'ref', or 'lon' and 'lat'".into());
        }
        Ok(point)
    }
}

/// A street piece: an edge of the dataset (`edge`), something an earlier
/// operation made (`ref`), or the street nearest to a position. With `edge`
/// or `ref`, the position tells which piece of a split street is meant.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Value")]
pub struct EdgeRef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edge: Option<u32>,
    #[serde(rename = "ref", skip_serializing_if = "Option::is_none")]
    pub reference: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EdgeMembers {
    edge: Option<u32>,
    #[serde(rename = "ref")]
    reference: Option<String>,
    lon: Option<f64>,
    lat: Option<f64>,
}

impl TryFrom<Value> for EdgeRef {
    type Error = String;

    fn try_from(value: Value) -> Result<Self, String> {
        match &value {
            Value::Number(number) => {
                let edge = number.as_u64().and_then(|edge| u32::try_from(edge).ok());
                return Ok(Self {
                    edge: Some(edge.ok_or("an edge id is a whole number")?),
                    ..Default::default()
                });
            }
            Value::String(reference) => {
                return Ok(Self {
                    reference: Some(reference.clone()),
                    ..Default::default()
                });
            }
            _ => {}
        }
        let members = serde_json::from_value::<EdgeMembers>(value)
            .map_err(|error| format!("an edge: {error}"))?;
        if members.lon.is_some() != members.lat.is_some() {
            return Err("a position needs 'lon' and 'lat'".into());
        }
        let named = usize::from(members.edge.is_some()) + usize::from(members.reference.is_some());
        if named > 1 || (named == 0 && members.lon.is_none()) {
            return Err("an edge is one of 'edge', 'ref', or 'lon' and 'lat'".into());
        }
        Ok(Self {
            edge: members.edge,
            reference: members.reference,
            lon: members.lon,
            lat: members.lat,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddNode {
    /// With `snap`, a node on a street within `snap_m` splits it.
    pub at: PointRef,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub traffic_signal: bool,
}

/// Where a new street gets junctions with the streets it meets.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Connect {
    /// At its two ends.
    #[default]
    Ends,
    /// At its ends and at every street that it crosses at ground level.
    Crossings,
    /// Only at points that name a node.
    None,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddEdge {
    /// The line of the street in its forward direction, 2 points or more.
    pub points: Vec<PointRef>,
    #[serde(flatten)]
    pub street: StreetMembers,
    #[serde(default, skip_serializing_if = "is_default")]
    pub connect: Connect,
}

/// Attributes of a new street. `tags` are OSM tags; the other members take
/// the place of the tags that say the same.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct StreetMembers {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub tags: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "is_default")]
    pub set: EdgeValues,
    /// Attributes of the backward direction that differ from `set`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_backward: Option<EdgeValues>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub structure: Option<Structure>,
    /// Level of a bridge, a tunnel or a floor (`layer` in OSM).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<CostValues>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Structure {
    Ground,
    Bridge,
    Tunnel,
}

/// Factors on the time and cost of a street, as an `adjust` change has them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CostValues {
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SplitEdge {
    pub edge: EdgeRef,
    /// Position of the new node: the nearest point of the edge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at: Option<PointRef>,
    /// In place of `at`: share of the length from the tail, above 0 and
    /// below 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub share: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveNode {
    pub node: PointRef,
    /// The new position. A `node` or `ref` here joins the two nodes.
    pub to: PointRef,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReshapeEdge {
    pub edge: EdgeRef,
    /// Points between the two nodes, in the direction of the edge; none for
    /// a straight street.
    pub points: Vec<[f64; 2]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EdgeEnd {
    From,
    To,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReconnectEdge {
    pub edge: EdgeRef,
    /// The end of the edge, in its direction, that gets another node.
    pub end: EdgeEnd,
    pub to: PointRef,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JoinNodes {
    /// The node that stays.
    pub into: PointRef,
    /// The streets of these nodes connect to `into`.
    pub nodes: Vec<PointRef>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteEdge {
    pub edge: EdgeRef,
    /// Delete only the edge of the named direction.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub one_direction: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeleteNode {
    pub node: PointRef,
    /// Join the two streets that meet at the node into one, instead of
    /// deleting every street at the node.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_street: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddReverse {
    pub edge: EdgeRef,
    /// Modes of the new direction; the vehicles of the present direction
    /// when empty.
    #[serde(default, skip_serializing_if = "ModeList::is_empty")]
    pub modes: ModeList,
    /// Attributes that differ from those of the present direction.
    #[serde(default, skip_serializing_if = "is_default")]
    pub set: EdgeValues,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetEdge {
    pub edge: EdgeRef,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub one_direction: bool,
    #[serde(default, skip_serializing_if = "is_default")]
    pub set: EdgeValues,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost: Option<CostValues>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetNode {
    pub node: PointRef,
    /// Traffic lights at the node, or none.
    pub traffic_signal: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnRule {
    /// No traffic may turn from `from` onto `to`.
    Ban,
    /// Traffic from `from` may only go to `to`.
    Only,
    /// Lifts the restrictions on this turn.
    Allow,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub action: TurnRule,
    pub from: EdgeRef,
    pub to: EdgeRef,
    /// The junction; needed when the two streets meet more than once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<PointRef>,
    #[serde(default, skip_serializing_if = "ModeList::is_empty")]
    pub modes: ModeList,
}

/// A street from the outdoor side of an entrance of an indoor site to the
/// network, so that door-to-door routes can use the entrance.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkIndoor {
    pub site_id: String,
    /// Name or id of the entrance.
    pub entrance: String,
    /// Position of the outdoor side. A client reads it from the site.
    pub at: [f64; 2],
    pub to: PointRef,
    #[serde(flatten)]
    pub street: StreetMembers,
}

fn is_default<T: Default + PartialEq>(value: &T) -> bool {
    *value == T::default()
}

/// The OSM tags of a street: its `tags`, and those that say what the other
/// members say.
pub fn street_tags(street: &StreetMembers) -> Result<BTreeMap<String, String>> {
    let mut tags = street.tags.clone();
    if let Some(name) = &street.name {
        tags.insert("name".into(), name.clone());
    }
    if let Some(layer) = street.layer {
        tags.insert("layer".into(), layer.to_string());
    }
    match street.structure {
        Some(Structure::Bridge) => {
            tags.remove("tunnel");
            tags.entry("bridge".into()).or_insert("yes".into());
        }
        Some(Structure::Tunnel) => {
            tags.remove("bridge");
            tags.entry("tunnel".into()).or_insert("yes".into());
        }
        Some(Structure::Ground) => {
            tags.remove("bridge");
            tags.remove("tunnel");
        }
        None => {}
    }
    let backward = street.set_backward.as_ref().unwrap_or(&street.set);
    values_to_tags(&street.set, backward, &mut tags)?;
    Ok(tags)
}

/// Writes edge attributes of the two directions as OSM tags.
pub fn values_to_tags(
    forward: &EdgeValues,
    backward: &EdgeValues,
    tags: &mut BTreeMap<String, String>,
) -> Result<()> {
    for set in [forward, backward] {
        if set
            .max_speed_kph
            .is_some_and(|speed| !speed.is_finite() || speed <= 0.0)
        {
            return Err(ScenarioError::invalid("'max_speed_kph' must be above 0"));
        }
    }
    for (name, values) in [
        (
            "highway",
            forward
                .highway
                .map(|_| ())
                .zip(backward.highway.map(|_| ())),
        ),
        (
            "surface",
            forward
                .surface
                .map(|_| ())
                .zip(backward.surface.map(|_| ())),
        ),
    ] {
        let differ = match name {
            "highway" => forward.highway != backward.highway,
            _ => forward.surface != backward.surface,
        };
        if values.is_some() && differ {
            return Err(ScenarioError::invalid(format!(
                "'{name}' is the same in both directions of a street"
            )));
        }
    }
    let word = |value: Value| value.as_str().unwrap_or_default().to_string();
    let json = |value: Result<Value, serde_json::Error>| word(value.unwrap_or_default());
    if let Some(highway) = forward.highway.or(backward.highway) {
        let name = json(serde_json::to_value(highway));
        if name == "ferry" {
            tags.remove("highway");
            tags.insert("route".into(), name);
        } else {
            tags.insert("highway".into(), name);
        }
    }
    if let Some(surface) = forward.surface.or(backward.surface) {
        tags.insert("surface".into(), json(serde_json::to_value(surface)));
    }
    if let Some(smoothness) = forward.smoothness.or(backward.smoothness) {
        tags.insert("smoothness".into(), json(serde_json::to_value(smoothness)));
    }
    if let Some(toll) = forward.toll.or(backward.toll) {
        tags.insert("toll".into(), if toll { "yes" } else { "no" }.into());
    }
    match (forward.max_speed_kph, backward.max_speed_kph) {
        (None, None) => {}
        (Some(a), Some(b)) if a == b => {
            tags.remove("maxspeed:forward");
            tags.remove("maxspeed:backward");
            tags.insert("maxspeed".into(), a.to_string());
        }
        (a, b) => {
            for (key, speed) in [("maxspeed:forward", a), ("maxspeed:backward", b)] {
                if let Some(speed) = speed {
                    tags.insert(key.into(), speed.to_string());
                }
            }
        }
    }
    if forward.lanes.is_some() || backward.lanes.is_some() {
        tags.remove("lanes");
    }
    for (key, lanes) in [
        ("lanes:forward", forward.lanes),
        ("lanes:backward", backward.lanes),
    ] {
        if let Some(lanes) = lanes {
            tags.insert(key.into(), lanes.to_string());
        }
    }
    access_tags(forward, backward, tags);
    if let Some(direction) = forward.direction {
        direction_tags(direction, &forward.direction_modes, tags);
    }
    Ok(())
}

/// The OSM key of a mode or a group of modes.
fn access_key(mode: crate::ModeName) -> &'static str {
    use crate::ModeName::*;
    match mode {
        All => "access",
        Vehicle => "vehicle",
        MotorVehicle => "motor_vehicle",
        Car => "motorcar",
        Bicycle => "bicycle",
        Foot => "foot",
        Bus => "bus",
        Hgv => "hgv",
        Taxi => "taxi",
        Motorcycle => "motorcycle",
        Moped => "moped",
    }
}

pub(super) const SINGLE_MODES: [crate::ModeName; 8] = [
    crate::ModeName::Car,
    crate::ModeName::Bicycle,
    crate::ModeName::Foot,
    crate::ModeName::Bus,
    crate::ModeName::Hgv,
    crate::ModeName::Taxi,
    crate::ModeName::Motorcycle,
    crate::ModeName::Moped,
];

fn access_tags(forward: &EdgeValues, backward: &EdgeValues, tags: &mut BTreeMap<String, String>) {
    use crate::AccessValue;
    let word = |value: AccessValue| match value {
        AccessValue::Yes => "yes",
        AccessValue::No => "no",
        AccessValue::Destination => "destination",
    };
    // The values apply to every mode of a group, so each mode is written:
    // a tag of a single mode wins over the tags of its groups.
    let of = |set: &EdgeValues, mode: crate::ModeName| {
        set.access
            .iter()
            .filter(|(group, _)| group.bits() & mode.bits() != 0)
            .map(|(_, value)| *value)
            .next_back()
    };
    for mode in SINGLE_MODES {
        let key = access_key(mode);
        let (a, b) = (of(forward, mode), of(backward, mode));
        if a.is_none() && b.is_none() {
            continue;
        }
        tags.remove(&format!("{key}:forward"));
        tags.remove(&format!("{key}:backward"));
        match (a, b) {
            (Some(a), Some(b)) if a == b => {
                tags.insert(key.into(), word(a).into());
            }
            (a, b) if matches!(mode, crate::ModeName::Bicycle | crate::ModeName::Foot) => {
                // These modes have one access value and a direction.
                let open = |value: Option<AccessValue>| value.is_some_and(|v| v != AccessValue::No);
                let value = a.filter(|_| open(a)).or(b.filter(|_| open(b)));
                tags.insert(key.into(), value.map_or("no", word).into());
                let oneway = match (open(a), open(b)) {
                    (true, false) => "yes",
                    (false, true) => "-1",
                    _ => "no",
                };
                tags.insert(format!("oneway:{key}"), oneway.into());
            }
            (a, b) => {
                for (suffix, value) in [("forward", a), ("backward", b)] {
                    if let Some(value) = value {
                        tags.insert(format!("{key}:{suffix}"), word(value).into());
                    }
                }
            }
        }
    }
}

fn direction_tags(
    direction: DirectionValue,
    modes: &ModeList,
    tags: &mut BTreeMap<String, String>,
) {
    let value = match direction {
        DirectionValue::Forward => "yes",
        DirectionValue::Backward => "-1",
        DirectionValue::Both => "no",
    };
    let bits = modes.bits_or(netweevil_core::AccessMask::VEHICLES);
    if bits == netweevil_core::AccessMask::VEHICLES {
        tags.retain(|key, _| !key.starts_with("oneway:") || key == "oneway:foot");
        tags.insert("oneway".into(), value.into());
        // Cycling against a one-way street is an inferred direction; a
        // stated direction does not infer it.
        tags.insert("oneway:bicycle".into(), value.into());
        return;
    }
    for mode in SINGLE_MODES {
        if bits & mode.bits() != 0 {
            tags.insert(format!("oneway:{}", access_key(mode)), value.into());
        }
    }
}
