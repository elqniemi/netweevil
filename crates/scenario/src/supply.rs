//! The `traffic`, `demand`, `places` and `indoor` changes.

use std::collections::BTreeMap;

use netweevil_query::LiveTrafficDirection;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{Area, DayName, ModeList, Near, Selector, When};

/// Speeds and incidents that requests with a departure time meet, and
/// constant ones that every request meets.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrafficChange {
    /// Left out, a `factor` counts for every street.
    #[serde(default, rename = "where", skip_serializing_if = "Option::is_none")]
    pub selector: Option<Selector>,
    /// Motor vehicles when empty.
    #[serde(default, skip_serializing_if = "ModeList::is_empty")]
    pub modes: ModeList,
    /// The speed on the edges, in place of the measured one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_kph: Option<TrafficValue>,
    /// A factor on the measured speed, or on the profile speed without one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factor: Option<TrafficValue>,
    /// An incident that nobody passes.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closed: bool,
    /// States of source features, as `POST /v1/traffic/live` takes them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub updates: Vec<TrafficUpdate>,
    /// What happens to the live updates of the server.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<LivePolicy>,
    /// Id of an imported traffic set in place of the loaded one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Option<String>,
}

/// One number, or one for each time of the week.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum TrafficValue {
    Always(f64),
    Periods(Vec<TrafficPeriod>),
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrafficPeriod {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<DayName>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hours: Vec<String>,
    pub value: f64,
}

impl TrafficPeriod {
    pub fn when(&self) -> When {
        When {
            days: self.days.clone(),
            hours: self.hours.clone(),
            ..Default::default()
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TrafficUpdate {
    pub feature_id: i64,
    #[serde(default, skip_serializing_if = "is_both")]
    pub direction: LiveTrafficDirection,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_kph: Option<f64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closed: bool,
}

fn is_both(direction: &LiveTrafficDirection) -> bool {
    *direction == LiveTrafficDirection::Both
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LivePolicy {
    Keep,
    Ignore,
}

/// Population, trips, orders and other demand.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DemandChange {
    /// Name of the data: a member of the request such as `origins`, the id
    /// of an accessibility category, or a stored H3 layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    /// Column of a stored layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    /// The items that `factor`, `weight` and `mode_share` count for.
    #[serde(default, rename = "where", skip_serializing_if = "Option::is_none")]
    pub selector: Option<PlaceSelector>,
    /// For trips between two places: where they end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to: Option<PlaceSelector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub factor: Option<f64>,
    /// A new weight for each chosen item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<f64>,
    /// New items in the form of the request, or `{cell, value}` for a
    /// stored layer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add: Vec<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<Removal>,
    /// A share of the weight goes to other items.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub r#move: Vec<DemandMove>,
    /// Shares by mode of the chosen demand points.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub mode_share: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DemandMove {
    pub from: PlaceSelector,
    /// Takes the weight in proportion to what each item has.
    pub to: PlaceSelector,
    /// Part of the weight of `from`, 0 to 1.
    #[serde(default = "whole")]
    pub share: f64,
}

fn whole() -> f64 {
    1.0
}

/// Facilities, depots, vehicles and candidate sites.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlacesChange {
    /// As in [`DemandChange::layer`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add: Vec<Map<String, Value>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove: Vec<Removal>,
    /// Members that replace those of the item with the same `id`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub set: Vec<Map<String, Value>>,
}

/// An id, or a selector of items.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Removal {
    Id(String),
    Where(PlaceSelector),
}

/// Chooses points by identity and position. Members are combined with
/// *and*.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlaceSelector {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ids: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub area: Option<Area>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub near: Option<Near>,
    /// H3 cells that hold the point.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cells: Vec<String>,
}

/// Closed or slower elements of an indoor site.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndoorChange {
    pub site_id: String,
    pub operations: Vec<IndoorOperation>,
}

/// One closure, as `closures` of an indoor route takes it. Without `wait_s`
/// the elements are closed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndoorOperation {
    /// Ids of doors, lifts, stairs, edges, nodes or surfaces.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub elements: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub spaces: Vec<String>,
    /// Seconds that a pass takes longer, in place of closing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}
