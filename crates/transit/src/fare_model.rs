//! Fare data kept in a transit bundle, fare options of a route request, and
//! the fare reported for a journey.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::TransitMode;

/// "No value" in the per-route and per-stop index tables.
pub const FARE_NONE: u32 = u32::MAX;

/// Fare data imported from a GTFS feed. Amounts are in thousandths of the
/// currency unit.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TransitFares {
    /// `agency_id` values; `route_agency` indexes them.
    pub agencies: Vec<String>,
    /// Per route, its agency or [`FARE_NONE`].
    pub route_agency: Vec<u32>,
    /// `stops.txt` `zone_id` values; `stop_zone` indexes them.
    pub zones: Vec<String>,
    /// Per stop, its zone or [`FARE_NONE`].
    pub stop_zone: Vec<u32>,
    /// `fare_attributes.txt` and `fare_rules.txt`.
    pub v1: Option<TransitFaresV1>,
    /// `fare_products.txt`, `fare_leg_rules.txt` and their companions.
    pub v2: Option<TransitFaresV2>,
}

impl TransitFares {
    /// True when the feed carried fare files, not just agencies and zones.
    pub fn has_fare_rules(&self) -> bool {
        self.v1.is_some() || self.v2.is_some()
    }

    /// Extends the per-stop and per-route tables for stops and routes added
    /// after import (scenario overlays). The additions have no zone, area,
    /// agency or network.
    pub fn resized(mut self, stop_count: usize, route_count: usize) -> Self {
        self.stop_zone.resize(stop_count, FARE_NONE);
        self.route_agency.resize(route_count, FARE_NONE);
        if let Some(v2) = self.v2.as_mut() {
            v2.stop_areas.resize(stop_count, Vec::new());
            v2.route_network.resize(route_count, FARE_NONE);
        }
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TransitFaresV1 {
    pub fares: Vec<TransitFareAttribute>,
    pub rules: Vec<TransitFareRule>,
}

/// One `fare_attributes.txt` row.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitFareAttribute {
    pub fare_id: String,
    pub amount: i64,
    pub currency: String,
    /// 0: paid on board, 1: paid before boarding.
    pub payment_method: u8,
    /// Transfers the fare permits; `None` is unlimited.
    pub transfers: Option<u8>,
    pub transfer_duration_s: Option<u32>,
    pub agency: Option<u32>,
}

/// One `fare_rules.txt` row, with ids resolved to indexes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitFareRule {
    pub fare: u32,
    pub route: Option<u32>,
    pub origin_zone: Option<u32>,
    pub destination_zone: Option<u32>,
    pub contains_zone: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TransitFaresV2 {
    pub networks: Vec<String>,
    /// Per route, its network or [`FARE_NONE`].
    pub route_network: Vec<u32>,
    pub areas: Vec<String>,
    /// Per stop, the areas it belongs to.
    pub stop_areas: Vec<Vec<u32>>,
    pub products: Vec<TransitFareProduct>,
    pub leg_groups: Vec<String>,
    pub leg_rules: Vec<TransitFareLegRule>,
    pub transfer_rules: Vec<TransitFareTransferRule>,
    pub timeframes: Vec<TransitFareTimeframe>,
    /// The rider category flagged as the default in `rider_categories.txt`.
    pub default_rider_category: Option<String>,
    /// Whether `fare_leg_rules.txt` has a `rule_priority` column, which
    /// switches off the "empty matches everything not listed" reading.
    pub has_rule_priority: bool,
}

/// One `fare_products.txt` row. A product id repeats once per fare medium
/// and rider category.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitFareProduct {
    pub product_id: String,
    pub name: String,
    pub amount: i64,
    pub currency: String,
    pub fare_media_id: Option<String>,
    pub rider_category_id: Option<String>,
}

/// One `fare_leg_rules.txt` row, with ids resolved to indexes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitFareLegRule {
    pub leg_group: Option<u32>,
    pub network: Option<u32>,
    pub from_area: Option<u32>,
    pub to_area: Option<u32>,
    pub product_id: String,
    pub from_timeframe: Option<u32>,
    pub to_timeframe: Option<u32>,
    pub rule_priority: Option<i32>,
    /// The rule applies only to a leg reached through a transfer rule (the
    /// `transfer_only` column some feeds publish).
    pub transfer_only: bool,
}

/// One `fare_transfer_rules.txt` row, with ids resolved to indexes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitFareTransferRule {
    pub from_leg_group: Option<u32>,
    pub to_leg_group: Option<u32>,
    /// For rules between equal leg groups: consecutive transfers allowed,
    /// `-1` for no limit.
    pub transfer_count: Option<i32>,
    pub duration_limit_s: Option<u32>,
    /// 0: departure to arrival, 1: departure to departure, 2: arrival to
    /// departure, 3: arrival to arrival (current leg to next leg).
    pub duration_limit_type: u8,
    /// 0: first leg fare plus the transfer product, 1: both leg fares plus
    /// the transfer product, 2: the transfer product alone.
    pub fare_transfer_type: u8,
    pub product_id: Option<String>,
}

/// A timeframe group resolved against the bundle's service days: the
/// timetable seconds during which it is in force.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitFareTimeframe {
    pub timeframe_group_id: String,
    /// Sorted, disjoint `[start, end)` intervals.
    pub intervals: Vec<(u32, u32)>,
}

/// Fare options of a route request. Present: every returned journey carries
/// its fare. With `optimize`: the search also trades time against money.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitFareOptions {
    #[serde(default)]
    pub source: TransitFareSource,
    /// A fare model supplied with the request, for feeds without fare files
    /// or to override them. Used when `source` is `custom`, or `auto` and
    /// the model is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<TransitFareModel>,
    /// Fares V2: only products of this fare medium (products without a
    /// medium always qualify).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fare_media_id: Option<String>,
    /// Fares V2: only products of this rider category. The default is the
    /// feed's default category.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rider_category_id: Option<String>,
    /// Upper limit of the transit fare of one journey (a daily cap).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cap: Option<f64>,
    /// Money cost of access and egress legs per street mode.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub street: BTreeMap<crate::AccessMode, TransitStreetCost>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub optimize: Option<TransitFareOptimization>,
    /// Other rules for some feeds of a request with several feeds, by feed
    /// id. The fields given replace the ones above for that feed.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub feeds: BTreeMap<String, TransitFeedFareOptions>,
    /// Currency of the result, the cap and the street costs. Amounts in other
    /// currencies are converted with `exchange_rates`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    /// For each other currency, how much of `currency` one unit of it is.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub exchange_rates: BTreeMap<String, f64>,
}

/// Fare rules of one feed among several.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitFeedFareOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<TransitFareSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<TransitFareModel>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fare_media_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rider_category_id: Option<String>,
}

impl TransitFareOptions {
    /// The options as they hold for one feed.
    pub fn for_feed(&self, feed_id: &str) -> Self {
        let mut options = Self {
            feeds: BTreeMap::new(),
            ..self.clone()
        };
        if let Some(own) = self.feeds.get(feed_id).cloned() {
            if own.source.is_some() || own.model.is_some() {
                options.source = own.source.unwrap_or_default();
                options.model = own.model.or(options.model);
            }
            options.fare_media_id = own.fare_media_id.or(options.fare_media_id);
            options.rider_category_id = own.rider_category_id.or(options.rider_category_id);
        }
        options
    }

    /// What one unit of `currency` is worth in the currency of the request.
    /// `None` when the amounts stay as they are.
    pub(crate) fn rate_of(&self, currency: &str) -> anyhow::Result<Option<f64>> {
        let Some(wanted) = self.currency.as_deref() else {
            anyhow::ensure!(
                self.exchange_rates.is_empty(),
                "fares.exchange_rates needs fares.currency"
            );
            return Ok(None);
        };
        if wanted == currency {
            return Ok(None);
        }
        let Some(&rate) = self.exchange_rates.get(currency) else {
            return Ok(None);
        };
        anyhow::ensure!(
            rate.is_finite() && rate > 0.0,
            "fares.exchange_rates.{currency} must be a positive number"
        );
        Ok(Some(rate))
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitFareSource {
    /// The request model when present, else Fares V2, else Fares V1.
    #[default]
    Auto,
    GtfsV1,
    GtfsV2,
    Custom,
}

/// Money cost of one access or egress leg: `flat + per_km * km + per_min * min`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitStreetCost {
    /// Charged once per leg (parking, unlock fee).
    #[serde(default)]
    pub flat: f64,
    #[serde(default)]
    pub per_km: f64,
    #[serde(default)]
    pub per_min: f64,
}

/// A request-level fare model. The fare of one ride is the first match of
/// `by_route`, `by_agency`, `by_mode`, `boarding_fare`; a matching
/// `zone_fares` row replaces it; `per_km` times the ride distance is added.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitFareModel {
    pub currency: String,
    #[serde(default)]
    pub boarding_fare: f64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_mode: BTreeMap<TransitMode, f64>,
    /// Keyed by GTFS `agency_id`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_agency: BTreeMap<String, f64>,
    /// Keyed by GTFS `route_id`.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub by_route: BTreeMap<String, f64>,
    /// Added per kilometre along the stops of the ride.
    #[serde(default)]
    pub per_km: f64,
    /// Fares between `stops.txt` zones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub zone_fares: Vec<TransitZoneFare>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer: Option<TransitFareTransferPolicy>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitZoneFare {
    /// `zone_id` of the boarding stop; absent matches any zone.
    #[serde(default)]
    pub from_zone: Option<String>,
    /// `zone_id` of the alighting stop; absent matches any zone.
    #[serde(default)]
    pub to_zone: Option<String>,
    pub amount: f64,
}

/// Rides boarded within `window_s` of the first boarding of a ticket ride on
/// that ticket.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitFareTransferPolicy {
    pub window_s: u32,
    /// Charged for each ride on an existing ticket.
    #[serde(default)]
    pub fare: f64,
    /// Rides a ticket covers after the first; absent is unlimited.
    #[serde(default)]
    pub max_transfers: Option<u8>,
    /// Also charge the amount by which the ride's fare exceeds the highest
    /// fare paid on the ticket so far.
    #[serde(default)]
    pub pay_difference: bool,
    /// The ticket is also valid in the other feeds of the request that this
    /// model prices. Without it a ticket ends where the feed ends.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub across_feeds: bool,
}

/// What a cost-aware search optimizes. Depart-after requests only.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitFareOptimization {
    #[serde(default)]
    pub objective: TransitFareObjective,
    /// Money per hour of travel time, for `generalized_cost` and for the
    /// `balanced` journey of a Pareto set.
    #[serde(default)]
    pub value_of_time: Option<f64>,
    /// Weight of street time (access, transfer walks, egress) relative to
    /// riding time in the generalized cost.
    #[serde(default = "one")]
    pub walk_time_factor: f64,
    /// Weight of waiting time relative to riding time.
    #[serde(default = "one")]
    pub wait_time_factor: f64,
    /// Travel-time equivalent of one transfer.
    #[serde(default)]
    pub transfer_penalty_s: u32,
    /// Journeys may cost at most this much (fare plus street costs).
    #[serde(default)]
    pub max_cost: Option<f64>,
    /// Journeys may arrive at most this long after the fastest one.
    #[serde(default = "default_max_extra_time_s")]
    pub max_extra_time_s: u32,
    /// Size limit of a Pareto set.
    #[serde(default = "default_max_journeys")]
    pub max_journeys: usize,
}

impl Default for TransitFareOptimization {
    fn default() -> Self {
        Self {
            objective: TransitFareObjective::default(),
            value_of_time: None,
            walk_time_factor: 1.0,
            wait_time_factor: 1.0,
            transfer_penalty_s: 0,
            max_cost: None,
            max_extra_time_s: default_max_extra_time_s(),
            max_journeys: default_max_journeys(),
        }
    }
}

fn one() -> f64 {
    1.0
}

fn default_max_extra_time_s() -> u32 {
    60 * 60
}

fn default_max_journeys() -> usize {
    8
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitFareObjective {
    /// The journeys no other journey beats on arrival time, cost and
    /// transfers at once: the fastest as the result, the rest as alternatives.
    #[default]
    Pareto,
    /// Earliest arrival, then lowest cost. With `max_cost`: the fastest
    /// journey inside the budget.
    Fastest,
    /// Lowest cost, then earliest arrival.
    Cheapest,
    /// Lowest `cost + value_of_time * weighted travel time`.
    GeneralizedCost,
}

/// The fare of one journey.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TransitJourneyFare {
    pub currency: String,
    /// Transit fare after the cap. NaN, `null` in JSON, when the journey has
    /// fares in several currencies; see `by_currency`.
    #[serde(with = "amount_or_null")]
    pub fare: f64,
    /// Access and egress street costs.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub street_cost: f64,
    /// `fare + street_cost`.
    #[serde(with = "amount_or_null")]
    pub total: f64,
    /// False when a ride matched no fare and counts as free.
    pub complete: bool,
    pub source: TransitFareSource,
    pub components: Vec<TransitFareComponent>,
    /// `total` plus the value of the weighted travel time, when the request
    /// gave a value of time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generalized_cost: Option<f64>,
    /// Place in a Pareto set: `fastest`, `cheapest`, `balanced`,
    /// `fewest_transfers`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// The fare in each currency, when there are several.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub by_currency: Vec<TransitCurrencyFare>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitCurrencyFare {
    pub currency: String,
    pub fare: f64,
}

/// An amount of money, with `null` for "no single amount".
mod amount_or_null {
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(amount: &f64, serializer: S) -> Result<S::Ok, S::Error> {
        if amount.is_nan() {
            serializer.serialize_none()
        } else {
            serializer.serialize_f64(*amount)
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<f64, D::Error> {
        Ok(Option::deserialize(deserializer)?.unwrap_or(f64::NAN))
    }
}

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

/// One line of a fare: a ticket, a transfer, a street cost or the cap.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitFareComponent {
    pub kind: TransitFareComponentKind,
    pub amount: f64,
    /// Indexes into the journey's `legs` this line pays for.
    pub leg_indexes: Vec<usize>,
    /// `fare_id` (Fares V1) or `fare_product_id` (Fares V2).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fare_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Fares V2 leg group of the ride.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leg_group_id: Option<String>,
    /// For transfers: the leg whose ticket this ride continues.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transfer_from_leg_index: Option<usize>,
    /// Feed whose rules gave this line, in a request with several feeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_id: Option<String>,
    /// Currency of `amount`, when the journey has fares in several.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitFareComponentKind {
    /// A ticket or fare product bought for the listed legs.
    Fare,
    /// A ride on an earlier ticket: the transfer charge, or the price
    /// difference a longer ticket costs. May be zero or negative.
    Transfer,
    /// A ride no fare rule matched.
    Unpriced,
    /// Access or egress leg cost.
    Street,
    /// The reduction the fare cap gives.
    Cap,
}

/// Thousandths of a currency unit from a decimal amount.
pub fn to_milli(amount: f64) -> i64 {
    (amount * 1000.0).round() as i64
}

pub fn from_milli(amount: i64) -> f64 {
    amount as f64 / 1000.0
}
