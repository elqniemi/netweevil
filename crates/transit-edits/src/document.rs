//! The edit document: what it changes, its variants and the base it was made
//! for. See `docs/concepts/transit-edits.md`.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use netweevil_transit::{TransitMode, TransitStopBindingTarget};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::days::Days;

pub const TRANSIT_EDIT_SCHEMA_VERSION: u32 = 1;

fn schema_version() -> u32 {
    TRANSIT_EDIT_SCHEMA_VERSION
}

fn yes() -> bool {
    true
}

fn is_true(value: &bool) -> bool {
    *value
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// A set of changes to the timetable of one feed or of several. The feeds stay
/// as they are.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitEdit {
    #[serde(default = "schema_version")]
    pub schema_version: u32,
    #[serde(default)]
    pub edit_id: String,
    /// Counts up each time the document is stored. 0: not stored.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub version: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// The feeds that the edit was made for.
    #[serde(default, skip_serializing_if = "EditBase::is_empty")]
    pub base: EditBase,
    /// New stops. Changes of every variant can use them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stops: Vec<EditStop>,
    /// What all variants have in common, in the order in which it is applied.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<EditChange>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<EditVariant>,
    /// The variant of a request that names none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_variant: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub created_at: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub updated_at: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditBase {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feed_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_set: Option<String>,
    /// The feeds as they were when the document was stored last.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feeds: Vec<BaseFeed>,
}

impl EditBase {
    pub fn is_empty(&self) -> bool {
        self.feed_ids.is_empty() && self.feed_set.is_none() && self.feeds.is_empty()
    }
}

/// One import of a feed, and what the edit names in it. With the names, a
/// route or stop that has another id in a newer import is found again.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseFeed {
    pub feed_id: String,
    pub fingerprint: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub routes: BTreeMap<String, BaseRoute>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub stops: BTreeMap<String, BaseStop>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseRoute {
    pub short_name: String,
    pub long_name: String,
    pub mode: TransitMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agency_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseStop {
    pub name: String,
    pub lon: f64,
    pub lat: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditVariant {
    pub variant_id: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub label: String,
    /// Ids of shared changes that this variant leaves out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub without: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stops: Vec<EditStop>,
    /// Applied after the shared changes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<EditChange>,
}

/// A new stop.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditStop {
    pub stop_id: String,
    pub name: String,
    pub lon: f64,
    pub lat: f64,
    /// Where the stop is on the street or indoor network. Without it the
    /// street search takes the nearest street.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binding: Option<TransitStopBindingTarget>,
    /// The base stop whose fare zone and areas the stop has. Without it: the
    /// nearest base stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fare_like_stop_id: Option<String>,
}

/// One change, with the operation in the field `op`.
#[derive(Debug, Clone, PartialEq)]
pub struct EditChange {
    /// Names the change in reports and in `without` of a variant.
    pub id: Option<String>,
    pub label: Option<String>,
    pub action: ChangeAction,
}

impl From<ChangeAction> for EditChange {
    fn from(action: ChangeAction) -> Self {
        Self {
            id: None,
            label: None,
            action,
        }
    }
}

impl Serialize for EditChange {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        #[derive(Serialize)]
        struct Fields<'a> {
            #[serde(skip_serializing_if = "Option::is_none")]
            id: &'a Option<String>,
            #[serde(skip_serializing_if = "Option::is_none")]
            label: &'a Option<String>,
            #[serde(flatten)]
            action: &'a ChangeAction,
        }
        Fields {
            id: &self.id,
            label: &self.label,
            action: &self.action,
        }
        .serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for EditChange {
    /// Takes `id` and `label` out first, so that an unknown field of an
    /// operation is an error that names it.
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de::Error;

        let mut fields = serde_json::Map::deserialize(deserializer)?;
        let mut text = |name: &str| match fields.remove(name) {
            None | Some(Value::Null) => Ok(None),
            Some(Value::String(text)) => Ok(Some(text)),
            Some(_) => Err(D::Error::custom(format!("`{name}` of a change is text"))),
        };
        let (id, label) = (text("id")?, text("label")?);
        let op = fields.get("op").and_then(Value::as_str).map(str::to_owned);
        let action = ChangeAction::deserialize(Value::Object(fields)).map_err(|error| {
            D::Error::custom(match (&id, op) {
                (Some(id), _) => format!("change '{id}': {error}"),
                (None, Some(op)) => format!("a change with op '{op}': {error}"),
                (None, None) => error.to_string(),
            })
        })?;
        Ok(Self { id, label, action })
    }
}

/// What a change does. Changes that name trips with `select` act on every
/// trip of the selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ChangeAction {
    AddLine(Box<EditLine>),
    CopyLine(CopyLine),
    SetHeadway(SetHeadway),
    SetServiceHours(SetServiceHours),
    CopyServiceDay(CopyServiceDay),
    AddTrips(AddTrips),
    RemoveTrips(RemoveTrips),
    RemoveRoutes(RemoveTrips),
    ShiftTrips(ShiftTrips),
    SetRunningTimes(SetRunningTimes),
    SetDwellTimes(SetDwellTimes),
    InsertStops(InsertStops),
    SkipStops(SkipStops),
    CloseStops(CloseStops),
    MoveStop(MoveStop),
    ReplaceStop(ReplaceStop),
    ExtendLine(ExtendLine),
    CutLine(CutLine),
    SplitLine(SplitLine),
    JoinLines(JoinLines),
    Reroute(Reroute),
    SetRoute(SetRoute),
}

impl ChangeAction {
    /// The value of `op`.
    pub fn op(&self) -> &'static str {
        match self {
            Self::AddLine(_) => "add_line",
            Self::CopyLine(_) => "copy_line",
            Self::SetHeadway(_) => "set_headway",
            Self::SetServiceHours(_) => "set_service_hours",
            Self::CopyServiceDay(_) => "copy_service_day",
            Self::AddTrips(_) => "add_trips",
            Self::RemoveTrips(_) => "remove_trips",
            Self::RemoveRoutes(_) => "remove_routes",
            Self::ShiftTrips(_) => "shift_trips",
            Self::SetRunningTimes(_) => "set_running_times",
            Self::SetDwellTimes(_) => "set_dwell_times",
            Self::InsertStops(_) => "insert_stops",
            Self::SkipStops(_) => "skip_stops",
            Self::CloseStops(_) => "close_stops",
            Self::MoveStop(_) => "move_stop",
            Self::ReplaceStop(_) => "replace_stop",
            Self::ExtendLine(_) => "extend_line",
            Self::CutLine(_) => "cut_line",
            Self::SplitLine(_) => "split_line",
            Self::JoinLines(_) => "join_lines",
            Self::Reroute(_) => "reroute",
            Self::SetRoute(_) => "set_route",
        }
    }

    /// The trips that the change acts on.
    pub fn selections(&self) -> Vec<&TripSelection> {
        match self {
            Self::AddLine(_) => Vec::new(),
            Self::CopyLine(change) => vec![&change.select],
            Self::SetHeadway(change) => vec![&change.select],
            Self::SetServiceHours(change) => vec![&change.select],
            Self::CopyServiceDay(change) => vec![&change.select],
            Self::AddTrips(change) => vec![&change.select],
            Self::RemoveTrips(change) | Self::RemoveRoutes(change) => vec![&change.select],
            Self::ShiftTrips(change) => vec![&change.select],
            Self::SetRunningTimes(change) => vec![&change.select],
            Self::SetDwellTimes(change) => vec![&change.select],
            Self::InsertStops(change) => vec![&change.select],
            Self::SkipStops(change) => vec![&change.select],
            Self::CloseStops(change) => vec![&change.select],
            Self::MoveStop(change) => vec![&change.select],
            Self::ReplaceStop(change) => vec![&change.select],
            Self::ExtendLine(change) => vec![&change.select],
            Self::CutLine(change) => vec![&change.select],
            Self::SplitLine(change) => vec![&change.select],
            Self::JoinLines(change) => vec![&change.select, &change.with],
            Self::Reroute(change) => vec![&change.select],
            Self::SetRoute(change) => vec![&change.select],
        }
    }

    /// The stops that the change names by id, without those of a selection.
    pub fn stop_ids(&self) -> Vec<&str> {
        fn line(stops: &[LineStop]) -> Vec<&str> {
            stops
                .iter()
                .filter_map(|stop| stop.stop_id.as_deref())
                .collect()
        }
        fn one(stop: &Option<String>) -> Vec<&str> {
            stop.as_deref().into_iter().collect()
        }
        match self {
            Self::AddLine(change) => line(&change.stops),
            Self::CopyLine(change) => change.skip_stop_ids.iter().map(String::as_str).collect(),
            Self::SetRunningTimes(change) => {
                [one(&change.from_stop_id), one(&change.to_stop_id)].concat()
            }
            Self::SetDwellTimes(change) => change.stop_ids.iter().map(String::as_str).collect(),
            Self::InsertStops(change) => [
                line(&change.stops),
                one(&change.after_stop_id),
                one(&change.before_stop_id),
            ]
            .concat(),
            Self::SkipStops(change) => change.stop_ids.iter().map(String::as_str).collect(),
            Self::CloseStops(change) => change.stop_ids.iter().map(String::as_str).collect(),
            Self::MoveStop(change) => vec![&change.stop_id],
            Self::ReplaceStop(change) => vec![&change.stop_id, &change.with_stop_id],
            Self::ExtendLine(change) => {
                [line(&change.stops), vec![change.at_stop_id.as_str()]].concat()
            }
            Self::CutLine(change) => [one(&change.from_stop_id), one(&change.to_stop_id)].concat(),
            Self::SplitLine(change) => vec![&change.at_stop_id, &change.toward_stop_id],
            Self::JoinLines(change) => one(&change.at_stop_id),
            Self::Reroute(change) => [
                line(&change.stops),
                vec![change.from_stop_id.as_str(), change.to_stop_id.as_str()],
            ]
            .concat(),
            _ => Vec::new(),
        }
    }
}

/// Which trips a change acts on. Every field that is given must hold; a list
/// holds when one of its values does. An empty selection is every trip.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct TripSelection {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub feed_ids: Vec<String>,
    /// Route ids of the feed, or line ids of this edit or of a lower one.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub route_ids: Vec<String>,
    /// Short names, as `15`.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub route_names: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub agency_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<TransitMode>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub trip_ids: Vec<String>,
    /// `direction_id`: 0 or 1.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub directions: Vec<u32>,
    /// Trips that call at one of these stops or stations.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub stop_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub area: Option<AreaSelection>,
    /// Days of the week.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days: Option<Days>,
    /// Dates (`YYYY-MM-DD`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dates: Vec<String>,
    /// First and last date, both included.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_date: Option<String>,
    /// The trip leaves its first stop from this time (`HH:MM`) on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_time: Option<String>,
    /// The trip leaves its first stop before this time.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_time: Option<String>,
}

impl TripSelection {
    pub fn of_route(route_id: impl Into<String>) -> Self {
        Self {
            route_ids: vec![route_id.into()],
            ..Self::default()
        }
    }

    /// Whether the selection names routes in some way.
    pub fn names_routes(&self) -> bool {
        !(self.route_ids.is_empty()
            && self.route_names.is_empty()
            && self.agency_ids.is_empty()
            && self.modes.is_empty()
            && self.trip_ids.is_empty()
            && self.stop_ids.is_empty()
            && self.area.is_none())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AreaSelection {
    /// `[west, south, east, north]`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[f64; 4]>,
    /// GeoJSON with polygons.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub geojson: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub buffer_m: Option<f64>,
    /// How many stops of a trip are in the area.
    pub stops: AreaRule,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AreaRule {
    Any,
    /// At least half of them.
    #[default]
    Most,
    All,
}

/// A stop of a new line or of a new part of a line: a stop of the base or of
/// the edit by its id, or a new one by its position.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LineStop {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop_id: Option<String>,
    /// The feed of `stop_id`, when several feeds have the id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub feed_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    /// Running time from the stop before, in seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub travel_s: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dwell_s: Option<u32>,
    /// The way from the stop before, as `[lon, lat]` points with both stops.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<Vec<[f64; 2]>>,
    #[serde(skip_serializing_if = "is_false")]
    pub no_pickup: bool,
    #[serde(skip_serializing_if = "is_false")]
    pub no_drop_off: bool,
}

impl LineStop {
    pub fn at(stop_id: impl Into<String>) -> Self {
        Self {
            stop_id: Some(stop_id.into()),
            ..Self::default()
        }
    }
}

/// How a new line runs: where its way comes from, and how fast it is.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Running {
    /// Finds the way between stops that have no `path`. Without it the way is
    /// a straight line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub follow: Option<Follow>,
    /// Average speed between stops.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_speed_kph: Option<f64>,
    /// Top speed and acceleration. Without it and without an average speed:
    /// the profile of the mode.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub speed_profile: Option<SpeedProfile>,
    /// Time at stops that name none. Without it: the one of the mode, or 0
    /// with an average speed.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_dwell_s: Option<u32>,
}

impl Running {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

/// The network of the loaded dataset that a line follows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Follow {
    pub network: FollowNetwork,
    /// Routing profile for `streets`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FollowNetwork {
    Streets,
    Rail,
}

/// A vehicle that speeds up, keeps its top speed and brakes between stops.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SpeedProfile {
    pub top_speed_kph: f64,
    pub acceleration_ms2: f64,
    pub braking_ms2: f64,
    /// Share of the running time that is added as a margin.
    #[serde(default)]
    pub margin: f64,
}

/// A new line, or new trips of a route with `route_id`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditLine {
    /// Becomes the route id.
    pub line_id: String,
    /// The feed that the line belongs to. Without it: the feed of its first
    /// base stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_id: Option<String>,
    /// Puts the trips on this route in place of a new one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route_id: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub short_name: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub long_name: String,
    #[serde(default = "bus")]
    pub mode: TransitMode,
    /// Hex colour without `#`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// Text on the vehicle in the listed direction, and in the other one.
    /// Without it: the name of the last stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headsign: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reverse_headsign: Option<String>,
    /// The stops in order. Absent when `geojson` gives them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stops: Vec<LineStop>,
    /// A line with its stops as points: see `geojson` of the design page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geojson: Option<Value>,
    /// A stop given by its position uses the nearest base stop within this
    /// distance that vehicles of the same mode serve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub use_stops_within_m: Option<f64>,
    #[serde(default, skip_serializing_if = "Running::is_empty")]
    pub running: Running,
    /// Trips run both ways.
    #[serde(default = "yes", skip_serializing_if = "is_true")]
    pub bidirectional: bool,
    /// `direction_id` of the trips in the listed order: 0 or 1.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub direction: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<LineService>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fare: Option<LineFare>,
}

impl Default for EditLine {
    fn default() -> Self {
        Self {
            line_id: String::new(),
            feed_id: None,
            route_id: None,
            short_name: String::new(),
            long_name: String::new(),
            mode: bus(),
            color: None,
            headsign: None,
            reverse_headsign: None,
            stops: Vec::new(),
            geojson: None,
            use_stops_within_m: None,
            running: Running::default(),
            bidirectional: true,
            direction: 0,
            services: Vec::new(),
            fare: None,
        }
    }
}

fn bus() -> TransitMode {
    TransitMode::Bus
}

/// Departures of a line from its first stop, on some days.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LineService {
    /// Every day when neither `days` nor `dates` is given.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub days: Option<Days>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dates: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to_date: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<HeadwayWindow>,
    /// Times as `HH:MM`; hours over 24 are after midnight.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub departures: Vec<String>,
}

/// A departure each `headway_min` minutes from `start` to `end`, with one at
/// `end` when it fits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeadwayWindow {
    pub start: String,
    pub end: String,
    pub headway_min: f64,
}

/// What a ride on a new line costs when the request asks for the fares of the
/// feed. Without it the line has the fares of a base route like it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LineFare {
    /// The base route whose agency and fare network the line has.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub like_route_id: Option<String>,
    /// A price of its own for each ride.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price: Option<f64>,
    /// Currency of `price`, as `EUR`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
}

/// A new line with the trips of the selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyLine {
    pub select: TripSelection,
    pub line_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<TransitMode>,
    /// Stops that the copy passes, for an express line.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub skip_stop_ids: Vec<String>,
}

/// Replaces the departures inside the windows. Each new trip has the stops and
/// running times of the trip nearest in time.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetHeadway {
    #[serde(default)]
    pub select: TripSelection,
    pub windows: Vec<HeadwayWindow>,
    #[serde(default)]
    pub per: HeadwayGroup,
}

/// The trips that get the headway together.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HeadwayGroup {
    /// A direction of a route: its branches share the departures.
    #[default]
    Direction,
    /// Each stop sequence of a route.
    Pattern,
}

/// Cuts the trips before `start` and after `end`, and fills the day up to
/// both.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetServiceHours {
    #[serde(default)]
    pub select: TripSelection,
    pub start: String,
    pub end: String,
    /// Headway of the added trips. Without it: the one between the two trips
    /// at that end of the day.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub headway_min: Option<f64>,
}

/// Runs the timetable of one day on other days.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CopyServiceDay {
    #[serde(default)]
    pub select: TripSelection,
    /// A day of the week or a date.
    pub from_day: String,
    pub to_days: Days,
    /// Keep the trips that the other days have.
    #[serde(default, skip_serializing_if = "is_false")]
    pub keep: bool,
}

/// More trips like those of the selection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddTrips {
    pub select: TripSelection,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<HeadwayWindow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub departures: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RemoveTrips {
    pub select: TripSelection,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShiftTrips {
    pub select: TripSelection,
    /// Later when positive.
    pub by_s: i32,
}

/// Changes the time between stops. Exactly one of `factor`, `add_s`,
/// `average_speed_kph` and `speed_profile` says how.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRunningTimes {
    #[serde(default)]
    pub select: TripSelection,
    /// Only between these two stops, in either direction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_stop_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_stop_id: Option<String>,
    /// 0.9 makes every running time 10 % shorter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factor: Option<f64>,
    /// Seconds for the whole part, spread by running time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_s: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub average_speed_kph: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_profile: Option<SpeedProfile>,
    #[serde(default)]
    pub keep: KeepTime,
}

/// The end of a trip whose time stays.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeepTime {
    #[default]
    Departure,
    Arrival,
}

/// Changes the time at stops. Exactly one of `dwell_s`, `add_s` and `factor`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetDwellTimes {
    #[serde(default)]
    pub select: TripSelection,
    /// Every stop between the first and the last one when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dwell_s: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub add_s: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factor: Option<f64>,
}

/// Puts stops between two calls that follow each other.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InsertStops {
    #[serde(default)]
    pub select: TripSelection,
    pub stops: Vec<LineStop>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_stop_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_stop_id: Option<String>,
    #[serde(default, skip_serializing_if = "Running::is_empty")]
    pub running: Running,
    #[serde(default, skip_serializing_if = "is_false")]
    pub exact_stops: bool,
}

/// The trips pass these stops.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkipStops {
    #[serde(default)]
    pub select: TripSelection,
    pub stop_ids: Vec<String>,
    /// Time saved at each stop beside its dwell time.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub saves_s: u32,
    /// The stops after it keep their times.
    #[serde(default, skip_serializing_if = "is_false")]
    pub keep_times: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub exact_stops: bool,
}

/// No vehicle of the selection, which is every one by default, stops there.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CloseStops {
    pub stop_ids: Vec<String>,
    #[serde(default)]
    pub select: TripSelection,
    /// Close these stops only, and not the other stops of the same place.
    #[serde(default, skip_serializing_if = "is_false")]
    pub exact_stops: bool,
}

/// Vehicles stop at another place, or the stop gets another name.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MoveStop {
    pub stop_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lon: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lat: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Id of the stop at the new place [default: `<stop_id>@<edit_id>`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_stop_id: Option<String>,
    #[serde(default)]
    pub select: TripSelection,
}

/// The trips call at one stop in place of another. The times stay.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplaceStop {
    #[serde(default)]
    pub select: TripSelection,
    pub stop_id: String,
    pub with_stop_id: String,
}

/// Trips that end at `at_stop_id` go on to `stops`, and trips that start there
/// come from `stops`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtendLine {
    pub select: TripSelection,
    pub at_stop_id: String,
    /// The new stops, the one next to `at_stop_id` first.
    pub stops: Vec<LineStop>,
    #[serde(default, skip_serializing_if = "Running::is_empty")]
    pub running: Running,
    #[serde(default, skip_serializing_if = "is_false")]
    pub exact_stops: bool,
}

/// Keeps the part of each trip between two stops, in either direction. With
/// one stop: the part from it to the end of the trip, or from the start to it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CutLine {
    pub select: TripSelection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_stop_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_stop_id: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub exact_stops: bool,
}

/// Ends each trip at a stop and starts another one there. The part on the side
/// of `toward_stop_id` becomes a line of its own.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SplitLine {
    pub select: TripSelection,
    pub at_stop_id: String,
    pub toward_stop_id: String,
    pub line_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_name: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub exact_stops: bool,
}

/// A trip of `select` that ends where a trip of `with` starts goes on as that
/// trip, and the other way round.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JoinLines {
    pub select: TripSelection,
    pub with: TripSelection,
    /// Join only at this stop.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub at_stop_id: Option<String>,
    /// Longest time between the arrival and the departure.
    #[serde(default = "default_join_wait_s")]
    pub max_wait_s: u32,
    #[serde(default, skip_serializing_if = "is_false")]
    pub exact_stops: bool,
}

fn default_join_wait_s() -> u32 {
    20 * 60
}

/// The trips go another way between two stops, in either direction.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reroute {
    pub select: TripSelection,
    pub from_stop_id: String,
    pub to_stop_id: String,
    /// The stops on the new way, without the two ends. Empty: no stop.
    #[serde(default)]
    pub stops: Vec<LineStop>,
    /// The last part, to `to_stop_id`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_travel_s: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_path: Option<Vec<[f64; 2]>>,
    #[serde(default, skip_serializing_if = "Running::is_empty")]
    pub running: Running,
    #[serde(default, skip_serializing_if = "is_false")]
    pub exact_stops: bool,
}

/// Changes what a route is called and what it is.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRoute {
    pub select: TripSelection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<TransitMode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub short_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub long_name: Option<String>,
}

/// Whether a name can be an id of an edit, a variant or a file.
pub(crate) fn is_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 120
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

fn check_text(what: &str, id: &str) -> Result<()> {
    ensure!(!id.trim().is_empty(), "{what} is empty");
    ensure!(
        !id.contains(['\n', '\r', ',', '"']),
        "{what} '{id}' has a comma, a quote or a line break"
    );
    Ok(())
}

fn check_place(what: &str, lon: f64, lat: f64) -> Result<()> {
    ensure!(
        (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat),
        "{what} is not at a longitude and latitude"
    );
    Ok(())
}

/// The stops and changes of one variant.
pub(crate) struct VariantParts<'a> {
    pub(crate) stops: Vec<&'a EditStop>,
    pub(crate) changes: Vec<&'a EditChange>,
}

impl TransitEdit {
    /// Reads a document and checks it without a timetable.
    pub fn parse(raw: &str) -> Result<Self> {
        let edit: Self = serde_json::from_str(raw.trim_start_matches('\u{feff}'))
            .context("the edit document cannot be read")?;
        edit.validate()?;
        Ok(edit)
    }

    pub fn from_value(value: &Value) -> Result<Self> {
        let edit = Self::deserialize(value).context("the edit document cannot be read")?;
        edit.validate()?;
        Ok(edit)
    }

    /// The document without what storing it adds, to tell whether two are the
    /// same.
    pub(crate) fn content(&self) -> Self {
        Self {
            version: 0,
            created_at: String::new(),
            updated_at: String::new(),
            ..self.clone()
        }
    }

    pub fn variant(&self, variant_id: &str) -> Option<&EditVariant> {
        self.variants
            .iter()
            .find(|variant| variant.variant_id == variant_id)
    }

    /// The variant that a request gets: the one it names, else the default
    /// one. An edit with variants and without a default one needs a name.
    pub fn chosen_variant(&self, named: Option<&str>) -> Result<Option<&EditVariant>> {
        let Some(variant_id) = named.or(self.default_variant.as_deref()) else {
            ensure!(
                self.variants.is_empty(),
                "edit '{}' has the variants {}; name one",
                self.edit_id,
                self.variant_names()
            );
            return Ok(None);
        };
        let variant = self.variant(variant_id).with_context(|| {
            if self.variants.is_empty() {
                format!(
                    "edit '{}' has no variant '{variant_id}'; it has none",
                    self.edit_id
                )
            } else {
                format!(
                    "edit '{}' has no variant '{variant_id}'; it has {}",
                    self.edit_id,
                    self.variant_names()
                )
            }
        })?;
        Ok(Some(variant))
    }

    fn variant_names(&self) -> String {
        let names = self.variants.iter().map(|variant| &variant.variant_id);
        names
            .map(|name| format!("'{name}'"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    pub(crate) fn parts(&self, variant: Option<&str>) -> Result<VariantParts<'_>> {
        let variant = self.chosen_variant(variant)?;
        let without = variant.map_or(&[][..], |variant| variant.without.as_slice());
        let (mut stops, mut changes) = (Vec::new(), Vec::new());
        stops.extend(&self.stops);
        changes.extend(
            self.changes
                .iter()
                .filter(|change| change.id.as_ref().is_none_or(|id| !without.contains(id))),
        );
        if let Some(variant) = variant {
            stops.extend(&variant.stops);
            changes.extend(&variant.changes);
        }
        Ok(VariantParts { stops, changes })
    }

    /// The changes of [`Self::parts`], to write to them.
    pub(crate) fn parts_mut(&mut self, variant: Option<&str>) -> Vec<&mut EditChange> {
        let chosen = variant
            .or(self.default_variant.as_deref())
            .map(str::to_owned);
        let variant = chosen.and_then(|chosen| {
            let mut variants = self.variants.iter_mut();
            variants.find(|variant| variant.variant_id == chosen)
        });
        let without = variant
            .as_ref()
            .map_or(Vec::new(), |variant| variant.without.clone());
        let shared = self.changes.iter_mut();
        let mut changes = shared
            .filter(|change| change.id.as_ref().is_none_or(|id| !without.contains(id)))
            .collect::<Vec<_>>();
        if let Some(variant) = variant {
            changes.extend(&mut variant.changes);
        }
        changes
    }

    /// Checks what can be checked without a timetable.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == TRANSIT_EDIT_SCHEMA_VERSION,
            "schema_version {} of the edit is not supported; this version reads {TRANSIT_EDIT_SCHEMA_VERSION}",
            self.schema_version
        );
        ensure!(
            self.edit_id.is_empty() || is_id(&self.edit_id),
            "edit_id '{}' needs letters, digits, '_' and '-'",
            self.edit_id
        );
        let mut variant_ids = BTreeSet::new();
        for variant in &self.variants {
            ensure!(
                is_id(&variant.variant_id),
                "variant_id '{}' needs letters, digits, '_' and '-'",
                variant.variant_id
            );
            ensure!(
                variant_ids.insert(variant.variant_id.as_str()),
                "two variants have the id '{}'",
                variant.variant_id
            );
            for id in &variant.without {
                ensure!(
                    self.changes
                        .iter()
                        .any(|change| change.id.as_ref() == Some(id)),
                    "variant '{}' leaves out change '{id}', which does not exist",
                    variant.variant_id
                );
            }
        }
        if let Some(variant) = &self.default_variant {
            self.chosen_variant(Some(variant))?;
        }
        let all = [None]
            .into_iter()
            .filter(|_| self.variants.is_empty())
            .chain(self.variants.iter().map(|v| Some(v.variant_id.as_str())));
        for variant in all {
            let parts = self.parts(variant)?;
            let check = || -> Result<()> {
                let (mut stop_ids, mut change_ids, mut line_ids) =
                    (BTreeSet::new(), BTreeSet::new(), BTreeSet::new());
                for stop in &parts.stops {
                    check_text("a stop_id", &stop.stop_id)?;
                    check_place(&format!("stop '{}'", stop.stop_id), stop.lon, stop.lat)?;
                    ensure!(
                        stop_ids.insert(stop.stop_id.as_str()),
                        "two stops have the id '{}'",
                        stop.stop_id
                    );
                }
                for (index, change) in parts.changes.iter().enumerate() {
                    if let Some(id) = &change.id {
                        check_text("the id of a change", id)?;
                        ensure!(change_ids.insert(id), "two changes have the id '{id}'");
                    }
                    let name = change_name(change, index);
                    if let Some(line_id) = change.action.new_line_id() {
                        check_text("a line_id", line_id)
                            .with_context(|| format!("change {name}"))?;
                        ensure!(
                            line_ids.insert(line_id),
                            "change {name}: two lines have the id '{line_id}'"
                        );
                    }
                    change
                        .action
                        .validate()
                        .with_context(|| format!("change {name}"))?;
                }
                Ok(())
            };
            match variant {
                None => check()?,
                Some(variant) => check().with_context(|| format!("variant '{variant}'"))?,
            }
        }
        Ok(())
    }
}

/// How reports and errors name a change: its id, or its place and operation.
pub(crate) fn change_name(change: &EditChange, index: usize) -> String {
    match &change.id {
        Some(id) => format!("'{id}'"),
        None => format!("{} ({})", index + 1, change.action.op()),
    }
}

fn positive(what: &str, value: f64) -> Result<()> {
    ensure!(
        value.is_finite() && value > 0.0,
        "{what} needs a number above 0"
    );
    Ok(())
}

impl SpeedProfile {
    pub fn validate(&self) -> Result<()> {
        positive("top_speed_kph", self.top_speed_kph)?;
        positive("acceleration_ms2", self.acceleration_ms2)?;
        positive("braking_ms2", self.braking_ms2)?;
        ensure!(
            self.margin.is_finite() && (0.0..=2.0).contains(&self.margin),
            "margin is a share of the running time, from 0 to 2"
        );
        Ok(())
    }
}

impl Running {
    pub fn validate(&self) -> Result<()> {
        if let Some(speed) = self.average_speed_kph {
            positive("average_speed_kph", speed)?;
            ensure!(
                self.speed_profile.is_none(),
                "give average_speed_kph or speed_profile, not both"
            );
        }
        if let Some(follow) = &self.follow {
            ensure!(
                follow.network == FollowNetwork::Rail || follow.profile_id.is_some(),
                "follow needs a profile_id for `streets`"
            );
        }
        self.speed_profile
            .iter()
            .try_for_each(SpeedProfile::validate)
    }
}

pub(crate) fn validate_windows(windows: &[HeadwayWindow]) -> Result<()> {
    for window in windows {
        let (start_s, end_s) = window.times()?;
        ensure!(
            end_s >= start_s,
            "the window from {} to {} ends before it starts",
            window.start,
            window.end
        );
        positive("headway_min", window.headway_min)?;
        ensure!(
            window.headway_min * 60.0 >= 10.0,
            "headway_min is below 10 seconds"
        );
    }
    Ok(())
}

fn validate_line_stops(stops: &[LineStop]) -> Result<()> {
    for (index, stop) in stops.iter().enumerate() {
        match (&stop.stop_id, stop.lon, stop.lat) {
            (Some(id), None, None) => check_text("a stop_id", id)?,
            (_, Some(lon), Some(lat)) => check_place(&format!("stop {}", index + 1), lon, lat)?,
            _ => bail!("stop {} needs a stop_id, or lon and lat", index + 1),
        }
        for [lon, lat] in stop.path.iter().flatten() {
            check_place(&format!("the path to stop {}", index + 1), *lon, *lat)?;
        }
    }
    Ok(())
}

fn exactly_one(names: &str, given: &[bool]) -> Result<()> {
    ensure!(
        given.iter().filter(|given| **given).count() == 1,
        "give exactly one of {names}"
    );
    Ok(())
}

impl TripSelection {
    pub fn validate(&self) -> Result<()> {
        if let Some(area) = &self.area {
            area.region()?;
        }
        for date in self
            .dates
            .iter()
            .chain(&self.from_date)
            .chain(&self.to_date)
        {
            crate::days::parse_date(date)?;
        }
        for time in self.from_time.iter().chain(&self.to_time) {
            crate::days::parse_time(time)?;
        }
        Ok(())
    }
}

impl ChangeAction {
    /// The line that the change creates.
    pub fn new_line_id(&self) -> Option<&str> {
        match self {
            Self::AddLine(line) => Some(&line.line_id),
            Self::CopyLine(copy) => Some(&copy.line_id),
            Self::SplitLine(split) => Some(&split.line_id),
            _ => None,
        }
    }

    pub fn validate(&self) -> Result<()> {
        for select in self.selections() {
            select.validate()?;
        }
        match self {
            Self::AddLine(line) => line.validate()?,
            Self::CopyLine(change) => ensure!(
                change.select.names_routes(),
                "`select` names no route to copy"
            ),
            Self::SetHeadway(change) => {
                ensure!(!change.windows.is_empty(), "`windows` is empty");
                validate_windows(&change.windows)?;
            }
            Self::SetServiceHours(change) => {
                let start_s = crate::days::parse_time(&change.start)?;
                let end_s = crate::days::parse_time(&change.end)?;
                ensure!(end_s > start_s, "`end` is not after `start`");
                if let Some(headway) = change.headway_min {
                    positive("headway_min", headway)?;
                }
            }
            Self::CopyServiceDay(change) => {
                crate::days::parse_day(&change.from_day)?;
            }
            Self::AddTrips(change) => {
                ensure!(
                    change.select.names_routes(),
                    "`select` names no trips to take the stops and times from"
                );
                ensure!(
                    !(change.windows.is_empty() && change.departures.is_empty()),
                    "`windows` and `departures` are empty"
                );
                validate_windows(&change.windows)?;
                for departure in &change.departures {
                    crate::days::parse_time(departure)?;
                }
            }
            Self::RemoveTrips(change) | Self::RemoveRoutes(change) => ensure!(
                change.select != TripSelection::default(),
                "`select` is empty, which would remove every trip"
            ),
            Self::ShiftTrips(_) => {}
            Self::SetRunningTimes(change) => {
                exactly_one(
                    "factor, add_s, average_speed_kph and speed_profile",
                    &[
                        change.factor.is_some(),
                        change.add_s.is_some(),
                        change.average_speed_kph.is_some(),
                        change.speed_profile.is_some(),
                    ],
                )?;
                for (name, value) in [
                    ("factor", change.factor),
                    ("average_speed_kph", change.average_speed_kph),
                ] {
                    if let Some(value) = value {
                        positive(name, value)?;
                    }
                }
                ensure!(
                    change.from_stop_id.is_some() == change.to_stop_id.is_some(),
                    "give from_stop_id and to_stop_id together"
                );
                change
                    .speed_profile
                    .iter()
                    .try_for_each(SpeedProfile::validate)?;
            }
            Self::SetDwellTimes(change) => {
                exactly_one(
                    "dwell_s, add_s and factor",
                    &[
                        change.dwell_s.is_some(),
                        change.add_s.is_some(),
                        change.factor.is_some(),
                    ],
                )?;
                ensure!(
                    change.factor.is_none_or(|f| f.is_finite() && f >= 0.0),
                    "factor needs a number of 0 or more"
                );
            }
            Self::InsertStops(change) => {
                ensure!(!change.stops.is_empty(), "`stops` is empty");
                ensure!(
                    change.after_stop_id.is_some() || change.before_stop_id.is_some(),
                    "give after_stop_id, before_stop_id or both"
                );
                validate_line_stops(&change.stops)?;
                change.running.validate()?;
            }
            Self::SkipStops(SkipStops { stop_ids, .. })
            | Self::CloseStops(CloseStops { stop_ids, .. }) => {
                ensure!(!stop_ids.is_empty(), "`stop_ids` is empty");
            }
            Self::MoveStop(change) => {
                ensure!(
                    change.lon.is_some() == change.lat.is_some(),
                    "give lon and lat together"
                );
                ensure!(
                    change.lon.is_some() || change.name.is_some(),
                    "give a new place or a new name"
                );
                if let (Some(lon), Some(lat)) = (change.lon, change.lat) {
                    check_place("the new place", lon, lat)?;
                }
                if let Some(id) = &change.new_stop_id {
                    check_text("new_stop_id", id)?;
                }
            }
            Self::ReplaceStop(change) => ensure!(
                change.stop_id != change.with_stop_id,
                "stop_id and with_stop_id are the same"
            ),
            Self::ExtendLine(change) => {
                ensure!(!change.stops.is_empty(), "`stops` is empty");
                validate_line_stops(&change.stops)?;
                change.running.validate()?;
            }
            Self::CutLine(change) => ensure!(
                change.from_stop_id.is_some() || change.to_stop_id.is_some(),
                "give from_stop_id, to_stop_id or both"
            ),
            Self::SplitLine(change) => ensure!(
                change.at_stop_id != change.toward_stop_id,
                "at_stop_id and toward_stop_id are the same"
            ),
            Self::JoinLines(_) => {}
            Self::Reroute(change) => {
                ensure!(
                    change.from_stop_id != change.to_stop_id,
                    "from_stop_id and to_stop_id are the same"
                );
                validate_line_stops(&change.stops)?;
                change.running.validate()?;
            }
            Self::SetRoute(change) => {
                ensure!(
                    change.select.names_routes(),
                    "`select` names no route to change"
                );
                ensure!(
                    change.mode.is_some()
                        || change.short_name.is_some()
                        || change.long_name.is_some(),
                    "give a mode, a short_name or a long_name"
                );
            }
        }
        Ok(())
    }
}

impl EditLine {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.route_id.is_some()
                || !self.short_name.trim().is_empty()
                || !self.long_name.trim().is_empty(),
            "line '{}' needs a short_name or a long_name",
            self.line_id
        );
        ensure!(
            self.direction <= 1,
            "the direction of line '{}' is 0 or 1",
            self.line_id
        );
        if self.geojson.is_some() {
            ensure!(
                self.stops.is_empty(),
                "line '{}' has stops and geojson; give one of them",
                self.line_id
            );
        } else {
            ensure!(
                self.stops.len() >= 2,
                "line '{}' needs at least two stops",
                self.line_id
            );
        }
        validate_line_stops(&self.stops)?;
        for pair in self.stops.windows(2) {
            ensure!(
                pair[0].stop_id.is_none() || pair[0].stop_id != pair[1].stop_id,
                "line '{}' has stop '{}' twice in a row",
                self.line_id,
                pair[0].stop_id.as_deref().unwrap_or_default()
            );
        }
        self.running.validate()?;
        ensure!(
            !self.services.is_empty(),
            "line '{}' has no service",
            self.line_id
        );
        for service in &self.services {
            ensure!(
                !(service.windows.is_empty() && service.departures.is_empty()),
                "line '{}' has a service without windows and departures",
                self.line_id
            );
            validate_windows(&service.windows)?;
            for departure in &service.departures {
                crate::days::parse_time(departure)?;
            }
            let dates = service.dates.iter().chain(&service.from_date);
            for date in dates.chain(&service.to_date) {
                crate::days::parse_date(date)?;
            }
        }
        if let Some(fare) = &self.fare {
            ensure!(
                fare.price
                    .is_none_or(|price| price.is_finite() && price >= 0.0),
                "the price of line '{}' is not a number of 0 or more",
                self.line_id
            );
            ensure!(
                fare.price.is_some() == fare.currency.is_some(),
                "the fare of line '{}' needs price and currency together",
                self.line_id
            );
        }
        Ok(())
    }
}
