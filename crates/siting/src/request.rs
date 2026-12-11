//! The user-level request: where demand and candidate sites come from, the
//! travel modes whose costs connect them, and the problem to solve.

use std::collections::BTreeMap;

use netweevil_facility::{ModeCombination, Problem, SiteRole, SolveOptions};
use netweevil_query::CostModel;
use netweevil_transit::{TransitFareOptions, TransitModeOptions, TransitRealtimeMode};
use netweevil_transit_network::{DuplicateRuns, EditUse};
use serde::{Deserialize, Serialize};

use crate::interchange::PointColumns;

/// Travel-time limit of a mode that sets none, in seconds.
pub const DEFAULT_CUTOFF_S: f64 = 1800.0;

/// Most candidate sites a grid or cell cover may generate.
pub const MAX_GENERATED_CANDIDATES: usize = 50_000;

fn one() -> f64 {
    1.0
}

fn yes() -> bool {
    true
}

/// A location-allocation problem stated on the network: demand, candidate
/// sites and travel modes instead of precomputed cost layers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SitingRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis_id: Option<String>,
    pub demand: DemandSource,
    pub candidates: CandidateSource,
    /// Sites added after the candidates: existing facilities (`required`)
    /// and rivals (`competitor`), or further candidates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sites: Vec<SitePoint>,
    /// One cost layer is built per mode; `combine` and coverage rules
    /// refer to modes by `name`.
    pub modes: Vec<TravelMode>,
    #[serde(default)]
    pub direction: Direction,
    /// How modes fuse into one impedance: cheapest mode, fixed shares or a
    /// logsum, with per-mode weights, penalties and segment availability.
    #[serde(default)]
    pub combine: ModeCombination,
    pub problem: Problem,
    /// Further solves over the same cost layers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scenarios: Vec<SitingScenario>,
    #[serde(default)]
    pub options: SolveOptions,
    /// Largest distance from a point to its street network position; the
    /// query default when absent. Points farther away are unreachable by
    /// street modes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snap_max_distance_m: Option<f64>,
    #[serde(default)]
    pub output: OutputOptions,
}

/// Which way trips run. It matters on one-way streets and for transit
/// timetables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    /// Demand travels to the facility (clinics, schools, shops).
    #[default]
    ToFacility,
    /// The facility travels to the demand (ambulances, deliveries).
    FromFacility,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum DemandSource {
    /// Weighted points.
    Points { points: Vec<DemandInput> },
    /// A GeoJSON feature collection of points. `weight`, `segment` and
    /// `id` come from the properties named in `columns`; other numeric
    /// properties become weight fields.
    Geojson {
        geojson: serde_json::Value,
        #[serde(default)]
        columns: PointColumns,
    },
    /// A CSV table of points with a header row, read like `geojson`.
    /// Positions come from `lon` and `lat` columns or a `wkt` column.
    Csv {
        csv: String,
        #[serde(default)]
        columns: PointColumns,
    },
    /// The cells of a stored H3 layer, at their centres. Either one weight
    /// `column`, or one column per population segment.
    Layer {
        layer_id: String,
        /// Column holding the demand weight; cells without a value or with
        /// a weight of zero are skipped.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        column: Option<String>,
        /// Further weight columns, usable as scenario `weight_field`s.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        fields: Vec<String>,
        /// One demand point per cell and segment, weighted by the
        /// segment's column.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        segments: Vec<SegmentColumn>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SegmentColumn {
    pub segment: String,
    pub column: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DemandInput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub lon: f64,
    pub lat: f64,
    #[serde(default = "one")]
    pub weight: f64,
    /// Population segment, for mode availability, shares and equity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_shares: Option<BTreeMap<String, f64>>,
    /// Other weights of the point by name, usable as scenario
    /// `weight_field`s.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub fields: BTreeMap<String, f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum CandidateSource {
    Points {
        points: Vec<SitePoint>,
    },
    /// A GeoJSON feature collection of points with the properties `id`,
    /// `role`, `capacity`, `fixed_cost` and `attractiveness`, or the ones
    /// named in `columns`.
    Geojson {
        geojson: serde_json::Value,
        #[serde(default)]
        columns: PointColumns,
    },
    /// A CSV table of points with a header row, read like `geojson`.
    Csv {
        csv: String,
        #[serde(default)]
        columns: PointColumns,
    },
    /// The cells of a stored H3 layer, at their centres.
    Layer {
        layer_id: String,
        /// Only cells with a positive value in this column; every cell
        /// when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        column: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        capacity_column: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fixed_cost_column: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        attractiveness_column: Option<String>,
    },
    /// Every distinct demand location is a candidate.
    Demand,
    /// A square grid of points over an area, for centre-point problems.
    /// The area defaults to the bounding box of the demand.
    Grid {
        spacing_m: f64,
        /// `[min_lon, min_lat, max_lon, max_lat]`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bbox: Option<[f64; 4]>,
        /// A ring of `[lon, lat]` positions.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        polygon: Option<Vec<[f64; 2]>>,
    },
    /// The centres of the H3 cells covering an area, which defaults to the
    /// bounding box of the demand.
    H3 {
        resolution: u8,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bbox: Option<[f64; 4]>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        polygon: Option<Vec<[f64; 2]>>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SitePoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    pub lon: f64,
    pub lat: f64,
    #[serde(default)]
    pub role: SiteRole,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<f64>,
    #[serde(default)]
    pub fixed_cost: f64,
    #[serde(default = "one")]
    pub attractiveness: f64,
}

/// What a mode's layer holds as its impedance. The solver weighs it with
/// the mode's `time_weight` and limits it with `cutoff_s` and coverage
/// thresholds, so under anything but `time` those are in the unit chosen
/// here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Impedance {
    /// Travel time in seconds.
    #[default]
    Time,
    /// The objective the route minimizes: the profile's generalized cost,
    /// or the cost model's objective.
    Cost,
    /// Money: the cost model of a street mode, the fare of a transit mode.
    Money,
    /// Travel time plus money converted at the value of time, in seconds.
    Generalized,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum TravelMode {
    /// Routes on the street network of a compiled profile.
    Street {
        name: String,
        /// The default profile when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_id: Option<String>,
        /// Money rates, zones and surge; also changes which route is best
        /// under its `optimize`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cost_model: Option<CostModel>,
        /// Pairs with a longer travel time are not connected by this
        /// mode. Defaults to the mode's `cutoff_s` in `combine`, then to
        /// [`DEFAULT_CUTOFF_S`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cutoff_s: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        max_distance_m: Option<f64>,
        #[serde(default)]
        impedance: Impedance,
        /// Money one hour is worth, for `generalized`; the cost model's
        /// value when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value_of_time_per_hour: Option<f64>,
    },
    /// Scheduled transit with street access to and from stops.
    Transit {
        name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feed_id: Option<String>,
        /// Several feeds as one network, instead of `feed_id`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        feed_ids: Vec<String>,
        /// A saved set of feeds, instead of `feed_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        feed_set: Option<String>,
        /// Use of live data; the schedule when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        realtime: Option<TransitRealtimeMode>,
        /// What to do with runs that several feeds have.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        duplicates: Option<DuplicateRuns>,
        /// Timetable edits on top of the feeds, the first one lowest.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        edits: Vec<EditUse>,
        /// Local date and time: the arrival deadline at the facility when
        /// demand travels to it, the departure from the facility
        /// otherwise.
        datetime: String,
        /// How far before the deadline (or after the departure) rides are
        /// searched; the transit default when absent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        search_window_s: Option<u32>,
        /// Several deadlines or departures instead of one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        window: Option<TimeWindow>,
        /// Access modes, speeds, distances, slack and transfers.
        #[serde(default)]
        modes: TransitModeOptions,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cutoff_s: Option<f64>,
        #[serde(default)]
        impedance: Impedance,
        /// An approximate fare per journey; see [`TransitFare`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fare: Option<TransitFare>,
        /// Fare rules that price each journey, as in a transit route
        /// request: the feed's GTFS Fares V2 or V1, or a fare model given
        /// here. The money of a pair is the fare of its fastest journey.
        /// `optimize` and `street` are not supported. Use this or `fare`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        fares: Option<TransitFareOptions>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value_of_time_per_hour: Option<f64>,
    },
}

impl TravelMode {
    pub fn name(&self) -> &str {
        match self {
            Self::Street { name, .. } | Self::Transit { name, .. } => name,
        }
    }

    pub fn cutoff_s(&self) -> Option<f64> {
        match self {
            Self::Street { cutoff_s, .. } | Self::Transit { cutoff_s, .. } => *cutoff_s,
        }
    }

    pub fn impedance(&self) -> Impedance {
        match self {
            Self::Street { impedance, .. } | Self::Transit { impedance, .. } => *impedance,
        }
    }
}

/// The fare of a transit journey from its number of boardings: journeys
/// that board pay `flat` once and `per_boarding` for each vehicle boarded.
/// A reduced form for feeds without fare data and studies that need no
/// more; the `fares` of a transit mode apply real fare rules instead.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitFare {
    #[serde(default)]
    pub flat: f64,
    #[serde(default)]
    pub per_boarding: f64,
}

impl TransitFare {
    pub fn of(&self, boardings: u8) -> f64 {
        if boardings == 0 {
            0.0
        } else {
            self.flat + self.per_boarding * f64::from(boardings)
        }
    }
}

/// `count` deadlines or departures `step_s` apart, starting at the mode's
/// `datetime`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimeWindow {
    pub step_s: u32,
    pub count: usize,
    #[serde(default)]
    pub aggregate: WindowAggregate,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowAggregate {
    /// The shortest travel time over the samples.
    #[default]
    Best,
    /// The mean travel time; pairs must connect at every sample.
    Mean,
}

/// One more solve over the same cost layers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SitingScenario {
    pub name: String,
    /// Demand weights from a named field of the demand source.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight_field: Option<String>,
    /// Demand weights given directly, one per demand point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weights: Option<Vec<f64>>,
    /// Problem replacing the request's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<Problem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OutputOptions {
    /// Report the allocation of every demand point.
    #[serde(default = "yes")]
    pub allocation: bool,
    /// Allocations longer than this are left out with a warning.
    #[serde(default = "default_max_allocation_rows")]
    pub max_allocation_rows: usize,
    /// List the resolved demand points (id and position), which
    /// allocation rows refer to by index.
    #[serde(default)]
    pub demand_points: bool,
}

fn default_max_allocation_rows() -> usize {
    250_000
}

impl Default for OutputOptions {
    fn default() -> Self {
        Self {
            allocation: true,
            max_allocation_rows: default_max_allocation_rows(),
            demand_points: false,
        }
    }
}

impl SitingRequest {
    /// The cost models of the street modes, for hosts that resolve stored
    /// zone layers before running the request.
    pub fn cost_models_mut(&mut self) -> impl Iterator<Item = &mut CostModel> {
        self.modes.iter_mut().filter_map(|mode| match mode {
            TravelMode::Street { cost_model, .. } => cost_model.as_mut(),
            TravelMode::Transit { .. } => None,
        })
    }
}
