//! Result fields of requests with live data or several feeds. A request with
//! one feed and no live data never has any of them.

use serde::{Deserialize, Serialize};

/// Whether a request may use live data.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitRealtimeMode {
    /// The schedule only.
    #[default]
    Off,
    /// Live data where it is in time, else the schedule. The result says which.
    Auto,
    /// The request fails when a feed of the journey has no live data in time.
    Required,
}

/// What a run is compared with the schedule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitRunStatus {
    /// The feed says nothing about this run: its times are the schedule.
    NoData,
    /// The run is in the schedule and has live times.
    Live,
    /// The run is not in the schedule.
    Added,
    /// The run goes another way than the schedule says.
    Replaced,
}

/// Live state of one transit leg. The leg itself has the expected times.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitLegRealtime {
    pub status: TransitRunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_departure_s: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled_arrival_s: Option<u32>,
    /// Expected minus scheduled; negative for an early vehicle.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departure_delay_s: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub arrival_delay_s: Option<i32>,
}

/// Why two stops of different feeds are linked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitLinkReason {
    /// A link of the correction file.
    Correction,
    /// Both stops have the same shared identifier.
    SameId,
    /// The stops belong to the same station.
    SameStation,
    /// The stops have the same name and are close together.
    SameName,
    /// The stops are within the transfer distance.
    Nearby,
}

/// One feed of a request with several feeds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitFeedUse {
    pub feed_id: String,
    pub agency_timezone: String,
    pub service_start_date: String,
    pub service_end_date: String,
    /// False when the feed has no service at the requested time. Such a feed
    /// takes no part in the search.
    pub in_service: bool,
    /// Runs left out because another feed has the same runs.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub merged_run_count: u64,
    /// The feeds that have the runs left out here.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub merged_into: Vec<String>,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

/// Live data in a result.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitRealtimeReport {
    pub mode: TransitRealtimeMode,
    /// True when the search used live data of at least one feed.
    pub used: bool,
    pub feeds: Vec<TransitFeedRealtime>,
    /// Runs that live data cancels and that a rider of the journey could
    /// have taken instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cancellations: Vec<TransitCancellation>,
    /// Alerts about the stops, routes and trips of the journey.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alerts: Vec<TransitAlert>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitFeedRealtime {
    pub feed_id: String,
    pub used: bool,
    /// When the live data was made, as RFC 3339 in UTC.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub age_s: Option<i64>,
    /// Why the live data of this feed is not used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitCancellation {
    pub feed_id: String,
    pub route_id: String,
    pub route_short_name: String,
    pub trip_id: String,
    pub headsign: String,
    pub stop_id: String,
    pub stop_name: String,
    pub scheduled_departure_s: u32,
}

/// One GTFS-Realtime alert.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TransitAlert {
    pub feed_id: String,
    pub alert_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cause: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effect: Option<String>,
    /// Indexes of the legs the alert is about.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leg_indexes: Vec<usize>,
}
