//! Comparison of analysis results by identity, and indicators.
//!
//! [`Analysis::table`] reads the response body of an endpoint into rows
//! with a key and values. Only the members that the comparison uses are
//! parsed. [`difference`] joins two tables on the key and [`indicators`]
//! summarizes a plan.

use std::collections::BTreeMap;

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use serde_json::value::RawValue;
use serde_json::{Map, Value};

use crate::simulation::SimulationView;
use crate::{Engine, Result, ScenarioError};

/// The analyses that take a scenario or a plan.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Analysis {
    Route,
    Directions,
    BarebonesRoute,
    BarebonesBatch,
    Waypoints,
    Trip,
    Match,
    Locate,
    Od,
    Matrix,
    Accessibility,
    ServiceArea,
    ServiceAreaSequence,
    Betweenness,
    Expansion,
    LocationAllocation,
    Vrp,
    Dispatch,
    Surge,
    IndoorRoute,
    DoorToDoor,
    H3Network,
    NetworkEdges,
    Simulation,
    Tiles,
    ArrowMatrix,
    ArrowRoutes,
    ArrowOd,
    ArrowServiceArea,
    ArrowAccessibility,
    ArrowSnap,
    TransitRoute,
    TransitDirections,
    TransitServiceArea,
    TransitBatch,
}

impl Analysis {
    pub const ALL: [Self; 35] = [
        Self::Route,
        Self::Directions,
        Self::BarebonesRoute,
        Self::BarebonesBatch,
        Self::Waypoints,
        Self::Trip,
        Self::Match,
        Self::Locate,
        Self::Od,
        Self::Matrix,
        Self::Accessibility,
        Self::ServiceArea,
        Self::ServiceAreaSequence,
        Self::Betweenness,
        Self::Expansion,
        Self::LocationAllocation,
        Self::Vrp,
        Self::Dispatch,
        Self::Surge,
        Self::IndoorRoute,
        Self::DoorToDoor,
        Self::H3Network,
        Self::NetworkEdges,
        Self::Simulation,
        Self::Tiles,
        Self::ArrowMatrix,
        Self::ArrowRoutes,
        Self::ArrowOd,
        Self::ArrowServiceArea,
        Self::ArrowAccessibility,
        Self::ArrowSnap,
        Self::TransitRoute,
        Self::TransitDirections,
        Self::TransitServiceArea,
        Self::TransitBatch,
    ];

    /// The endpoint. `analysis` of a plan takes this path without `/v1/`.
    pub fn path(self) -> &'static str {
        match self {
            Self::Route => "/v1/route",
            Self::Directions => "/v1/directions",
            Self::BarebonesRoute => "/v1/route/barebones",
            Self::BarebonesBatch => "/v1/route/barebones/batch",
            Self::Waypoints => "/v1/waypoints",
            Self::Trip => "/v1/trip",
            Self::Match => "/v1/match",
            Self::Locate => "/v1/locate",
            Self::Od => "/v1/od",
            Self::Matrix => "/v1/matrix",
            Self::Accessibility => "/v1/accessibility",
            Self::ServiceArea => "/v1/service-area",
            Self::ServiceAreaSequence => "/v1/service-area-sequence",
            Self::Betweenness => "/v1/betweenness",
            Self::Expansion => "/v1/expansion",
            Self::LocationAllocation => "/v1/location-allocation",
            Self::Vrp => "/v1/vrp",
            Self::Dispatch => "/v1/dispatch",
            Self::Surge => "/v1/h3/surge",
            Self::IndoorRoute => "/v1/indoor/route",
            Self::DoorToDoor => "/v1/door-to-door/route",
            Self::H3Network => "/v1/h3/network",
            Self::NetworkEdges => "/v1/network/edges",
            Self::Simulation => "/v1/simulation/run",
            Self::Tiles => "/v1/tiles/{z}/{x}/{tile}",
            Self::ArrowMatrix => "/v1/arrow/matrix",
            Self::ArrowRoutes => "/v1/arrow/routes",
            Self::ArrowOd => "/v1/arrow/od",
            Self::ArrowServiceArea => "/v1/arrow/service-area",
            Self::ArrowAccessibility => "/v1/arrow/accessibility",
            Self::ArrowSnap => "/v1/arrow/snap",
            Self::TransitRoute => "/v1/transit-route",
            Self::TransitDirections => "/v1/transit-directions",
            Self::TransitServiceArea => "/v1/transit-service-area",
            Self::TransitBatch => "/v1/transit-batch",
        }
    }

    pub fn name(self) -> &'static str {
        &self.path()["/v1/".len()..]
    }

    /// Reads the name of an analysis: the path of its endpoint, with or
    /// without `/v1/`.
    pub fn parse(name: &str) -> Result<Self> {
        let wanted = name.strip_prefix("/v1/").unwrap_or(name);
        Self::ALL
            .into_iter()
            .find(|analysis| analysis.name() == wanted)
            .ok_or_else(|| {
                let known = Self::ALL.map(Self::name).join(", ");
                ScenarioError::invalid(format!("unknown analysis '{name}'; known are {known}"))
            })
    }

    /// The engines that the analysis uses, for
    /// [`crate::StreetChanges::of`].
    pub fn engines(self) -> &'static [Engine] {
        match self {
            Self::LocationAllocation => &[Engine::Street, Engine::Siting],
            Self::Vrp | Self::Dispatch => &[Engine::Street, Engine::Fleet],
            Self::Simulation => &[Engine::Street, Engine::Simulation],
            Self::DoorToDoor => &[Engine::Street, Engine::DoorToDoor],
            Self::IndoorRoute => &[Engine::Indoor],
            // Street changes count for the walks, rides and drives to, from
            // and between the stops.
            Self::TransitRoute
            | Self::TransitDirections
            | Self::TransitServiceArea
            | Self::TransitBatch => &[Engine::Street, Engine::Transit],
            // It needs no network.
            Self::Surge => &[],
            _ => &[Engine::Street],
        }
    }

    pub fn is_arrow(self) -> bool {
        self.path().starts_with("/v1/arrow/")
    }

    pub fn is_transit(self) -> bool {
        matches!(
            self,
            Self::TransitRoute
                | Self::TransitDirections
                | Self::TransitServiceArea
                | Self::TransitBatch
        )
    }

    /// Whether a plan can run the analysis. A map tile is one picture.
    pub fn takes_plan(self) -> bool {
        self != Self::Tiles
    }

    /// The rows of a JSON response that the planner compares; `None` for a
    /// result without such rows.
    pub fn table(self, body: &[u8]) -> Result<Option<Table>> {
        let read = || ResultTable::read(self, body);
        match self {
            Self::NetworkEdges | Self::Tiles => Ok(None),
            Self::Simulation => Ok(Some(SimulationView::read(body)?.agents())),
            _ if self.is_arrow() => Ok(None),
            _ => read().map(Some).map_err(|error| {
                ScenarioError::internal(format!("reading the {} result: {error}", self.name()))
            }),
        }
    }
}

/// One member of a key. Texts and numbers stay apart.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Key {
    Number(i64),
    Text(String),
}

impl From<String> for Key {
    fn from(text: String) -> Self {
        Self::Text(text)
    }
}

impl From<usize> for Key {
    fn from(number: usize) -> Self {
        Self::Number(number as i64)
    }
}

impl From<u32> for Key {
    fn from(number: u32) -> Self {
        Self::Number(number.into())
    }
}

/// How a value is summarized and which direction is better.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Measure {
    pub name: &'static str,
    pub unit: &'static str,
    /// The name of its indicator; empty for none.
    indicator: &'static str,
    sum: bool,
    better: &'static str,
}

pub(crate) const fn mean(
    name: &'static str,
    unit: &'static str,
    indicator: &'static str,
) -> Measure {
    Measure {
        name,
        unit,
        indicator,
        sum: false,
        better: "lower",
    }
}

pub(crate) const fn total(
    name: &'static str,
    unit: &'static str,
    indicator: &'static str,
    better: &'static str,
) -> Measure {
    Measure {
        name,
        unit,
        indicator,
        sum: true,
        better,
    }
}

const TRAVEL: &[Measure] = &[
    mean("travel_time_s", "s", "mean_travel_time_s"),
    mean("distance_m", "m", "mean_distance_m"),
    mean("cost", "", "mean_cost"),
];

#[derive(Debug, Clone, Default)]
pub struct Row {
    pub key: Vec<Key>,
    /// False for an item without a result, such as an unreachable pair.
    pub reached: bool,
    /// In the order of `Table::measures`, then of `Table::counts`.
    pub values: Vec<Option<f64>>,
}

/// The comparable content of one result.
#[derive(Debug, Clone, Default)]
pub struct Table {
    pub key: &'static [&'static str],
    pub measures: &'static [Measure],
    /// Values whose names depend on the request, such as destinations
    /// within a threshold. More is better.
    pub counts: Vec<String>,
    /// Fares by currency, after the counts: `fare_<currency>`. Less is
    /// better, and currencies are never added up.
    pub fares: Vec<String>,
    pub rows: Vec<Row>,
    /// Figures of the whole result. [`crate::weighted::reserved`] lists the
    /// names of the simulation and of transit.
    pub totals: Vec<Total>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Total {
    pub name: &'static str,
    pub unit: &'static str,
    pub better: &'static str,
    pub value: f64,
}

impl Table {
    /// The table of an analysis whose one item has no result.
    pub fn unreached(like: &Table) -> Self {
        Self {
            key: like.key,
            measures: like.measures,
            counts: like.counts.clone(),
            fares: like.fares.clone(),
            rows: like
                .rows
                .iter()
                .map(|row| Row {
                    key: row.key.clone(),
                    ..Default::default()
                })
                .collect(),
            totals: Vec::new(),
        }
    }

    fn value_names(&self) -> impl Iterator<Item = &str> {
        self.measures
            .iter()
            .map(|measure| measure.name)
            .chain(self.counts.iter().map(String::as_str))
            .chain(self.fares.iter().map(String::as_str))
    }

    fn total(&mut self, name: &'static str, unit: &'static str, better: &'static str, value: f64) {
        self.totals.push(Total {
            name,
            unit,
            better,
            value,
        });
    }
}

// Minimal views of the responses: serde skips every other member.

#[derive(Deserialize)]
struct Enveloped<'a> {
    #[serde(borrow, default)]
    result: Option<&'a RawValue>,
}

#[derive(Deserialize, Default)]
struct RouteView {
    #[serde(default)]
    route_id: String,
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    origin: Option<PointView>,
    #[serde(default)]
    destination: Option<PointView>,
    #[serde(default)]
    summary: RouteTotals,
}

#[derive(Deserialize)]
struct PointView {
    point_id: String,
}

#[derive(Deserialize, Default)]
struct RouteTotals {
    #[serde(default, rename = "total_travel_time_s")]
    travel_time_s: Option<f64>,
    #[serde(default, rename = "total_distance_m")]
    distance_m: Option<f64>,
    #[serde(default, rename = "total_generalized_cost")]
    cost: Option<f64>,
}

impl RouteTotals {
    fn values(&self) -> Vec<Option<f64>> {
        vec![self.travel_time_s, self.distance_m, self.cost]
    }
}

#[derive(Deserialize)]
struct TourView {
    #[serde(default)]
    legs: Vec<RouteView>,
    #[serde(flatten)]
    totals: RouteTotals,
}

#[derive(Deserialize)]
struct TripView {
    visits: Vec<VisitView>,
    total_travel_time_s: f64,
    total_distance_m: f64,
    #[serde(default)]
    total_lateness_s: f64,
}

#[derive(Deserialize)]
struct VisitView {
    point_id: String,
    arrival_s: Option<f64>,
    #[serde(default)]
    lateness_s: Option<f64>,
}

#[derive(Deserialize)]
struct PairView {
    #[serde(default)]
    pair_id: Option<String>,
    #[serde(default)]
    origin_id: String,
    #[serde(default)]
    destination_id: String,
    status: String,
    #[serde(flatten)]
    totals: RouteTotals,
}

#[derive(Deserialize)]
struct PairsView {
    #[serde(alias = "pairs")]
    cells: Vec<PairView>,
}

#[derive(Deserialize)]
struct BarebonesView {
    status: String,
    travel_time_s: Option<f64>,
    distance_m: Option<f64>,
    generalized_cost: Option<f64>,
}

#[derive(Deserialize)]
struct BarebonesBatchView {
    status: Vec<String>,
    #[serde(default)]
    travel_time_s: Vec<Option<f64>>,
    #[serde(default)]
    distance_m: Vec<Option<f64>>,
    #[serde(default)]
    generalized_cost: Vec<Option<f64>>,
}

#[derive(Deserialize)]
struct AccessibilityView {
    rows: Vec<AccessibilityRow>,
}

#[derive(Deserialize)]
struct AccessibilityRow {
    origin_id: String,
    category_id: String,
    nearest_travel_time_s: Option<f64>,
    #[serde(default)]
    counts_within_threshold_s: BTreeMap<String, f64>,
}

#[derive(Deserialize)]
struct AreaView {
    summaries: Vec<AreaRow>,
}

#[derive(Deserialize)]
struct AreaRow {
    origin_id: Option<String>,
    threshold_id: Option<String>,
    threshold_limit: f64,
    threshold_metric: String,
    reachable_network_length_m: f64,
    reachable_edge_count: f64,
}

#[derive(Deserialize)]
struct SequenceView {
    frames: Vec<FrameView>,
}

#[derive(Deserialize)]
struct FrameView {
    departure_time: String,
    result: AreaView,
}

#[derive(Deserialize)]
struct BetweennessView {
    edges: Vec<EdgeScore>,
    routed_pair_count: f64,
    unreachable_pair_count: f64,
}

#[derive(Deserialize)]
struct EdgeScore {
    edge_id: u32,
    score: f64,
}

#[derive(Deserialize)]
struct ExpansionView {
    features: Vec<ExpansionFeature>,
}

#[derive(Deserialize)]
struct ExpansionFeature {
    properties: ExpansionEdge,
}

#[derive(Deserialize)]
struct ExpansionEdge {
    edge_id: Option<u32>,
    cost: Option<f64>,
}

#[derive(Deserialize)]
struct SitingView {
    solution: SitingSolution,
}

#[derive(Deserialize)]
struct SitingSolution {
    objective: SitingObjective,
    facilities: Vec<FacilityRow>,
    summary: SitingSummary,
}

#[derive(Deserialize)]
struct SitingObjective {
    value: f64,
    sense: String,
}

#[derive(Deserialize)]
struct FacilityRow {
    candidate: u32,
    id: Option<String>,
    weight: f64,
    mean_impedance: Option<f64>,
}

#[derive(Deserialize)]
struct SitingSummary {
    served_weight: f64,
    unserved_weight: f64,
    mean_impedance: Option<f64>,
}

#[derive(Deserialize)]
struct FleetView {
    routes: Vec<FleetRoute>,
    #[serde(default)]
    unassigned: Vec<UnassignedJob>,
    summary: FleetSummary,
}

#[derive(Deserialize)]
struct FleetRoute {
    vehicle: String,
    stops: Vec<FleetStop>,
}

#[derive(Deserialize)]
struct FleetStop {
    #[serde(default)]
    id: Option<Value>,
    #[serde(rename = "type")]
    kind: String,
    arrival_s: f64,
}

#[derive(Deserialize)]
struct UnassignedJob {
    #[serde(default)]
    id: Option<Value>,
}

#[derive(Deserialize)]
struct FleetSummary {
    cost: f64,
    distance_m: f64,
    travel_time_s: f64,
    #[serde(default)]
    unassigned: f64,
}

#[derive(Deserialize)]
struct DispatchView {
    assignments: Vec<AssignmentRow>,
    unassigned: Vec<UnassignedRide>,
}

#[derive(Deserialize)]
struct AssignmentRow {
    request_id: String,
    pickup_time_s: Option<f64>,
    pickup_distance_m: Option<f64>,
    trip_time_s: Option<f64>,
    fare: Option<f64>,
}

#[derive(Deserialize)]
struct UnassignedRide {
    request_id: String,
}

#[derive(Deserialize)]
struct CellsView {
    cells: Vec<CellRow>,
}

#[derive(Deserialize)]
struct CellRow {
    cell: String,
    edge_count: f64,
    edge_length_m: f64,
}

#[derive(Deserialize)]
struct MatchView {
    tracepoints: Vec<Option<TracePoint>>,
    matchings: Vec<MatchingRow>,
}

#[derive(Deserialize)]
struct TracePoint {
    observation_index: usize,
    #[serde(default)]
    matching_index: Option<usize>,
    #[serde(default)]
    snapped: Option<SnapView>,
}

#[derive(Deserialize)]
struct SnapView {
    snap_distance_m: f64,
}

#[derive(Deserialize)]
struct MatchingRow {
    total_distance_m: f64,
    confidence: Option<f64>,
}

#[derive(Deserialize)]
struct LocatedPoint {
    point_id: String,
    candidates: Vec<SnapView>,
}

#[derive(Deserialize, Default)]
struct TransitView {
    #[serde(default)]
    route_id: String,
    #[serde(default)]
    outcome: Option<String>,
    #[serde(default)]
    summary: TransitSummary,
}

#[derive(Deserialize, Default)]
struct TransitSummary {
    #[serde(default)]
    total_travel_time_s: Option<f64>,
    #[serde(default)]
    boarding_count: Option<f64>,
    #[serde(default)]
    wait_time_s: Option<f64>,
    #[serde(default)]
    access_egress_time_s: Option<f64>,
    #[serde(default)]
    fare: Option<TransitFareView>,
}

#[derive(Deserialize)]
struct TransitFareView {
    #[serde(default)]
    currency: String,
    #[serde(default)]
    fare: Option<f64>,
    #[serde(default)]
    by_currency: Vec<CurrencyFare>,
}

#[derive(Deserialize)]
struct CurrencyFare {
    currency: String,
    fare: f64,
}

impl TransitFareView {
    /// The fare in each currency; one amount for a journey in one currency.
    fn amounts(&self) -> Vec<(String, f64)> {
        if !self.by_currency.is_empty() {
            return self
                .by_currency
                .iter()
                .map(|fare| (fare.currency.clone(), fare.fare))
                .collect();
        }
        self.fare
            .map(|fare| vec![(self.currency.clone(), fare)])
            .unwrap_or_default()
    }
}

#[derive(Deserialize)]
struct TransitBatchView {
    #[serde(default)]
    items: Vec<TransitBatchItem>,
    #[serde(default)]
    failures: Vec<TransitBatchFailure>,
}

#[derive(Deserialize)]
struct TransitBatchItem {
    result: TransitView,
}

#[derive(Deserialize)]
struct TransitBatchFailure {
    route_id: String,
}

#[derive(Deserialize)]
struct TransitAreaView {
    #[serde(default)]
    stops: Vec<TransitAreaStop>,
    #[serde(default)]
    features: Vec<TransitAreaFeature>,
}

#[derive(Deserialize)]
struct TransitAreaStop {
    origin_id: String,
    stop_id: String,
    #[serde(default)]
    feed_id: Option<String>,
    travel_time_s: f64,
    boarding_count: f64,
}

#[derive(Deserialize)]
struct TransitAreaFeature {
    reachable_network_length_m: f64,
}

/// Values of a transit journey: times, transfers and walks.
const TRANSIT: &[Measure] = &[
    mean("travel_time_s", "s", "mean_travel_time_s"),
    mean("transfers", "", "mean_transfers"),
    mean("wait_time_s", "s", "mean_wait_time_s"),
    mean("access_egress_time_s", "s", "mean_access_egress_time_s"),
];

struct ResultTable;

const AREA: &[Measure] = &[
    total(
        "reachable_network_length_m",
        "m",
        "reachable_network_length_m",
        "higher",
    ),
    total("reachable_edge_count", "", "reachable_edge_count", "higher"),
];

impl ResultTable {
    fn read(analysis: Analysis, body: &[u8]) -> serde_json::Result<Table> {
        // Most endpoints wrap the result; a few return it as it is.
        let result = serde_json::from_slice::<Enveloped<'_>>(body)
            .ok()
            .and_then(|envelope| envelope.result);
        let text = match result {
            Some(result) => result.get().as_bytes(),
            None => body,
        };
        Ok(match analysis {
            Analysis::TransitRoute => Self::transit(vec![serde_json::from_slice(text)?], &[]),
            Analysis::TransitDirections => {
                // The journey is `result`; the steps are beside it.
                Self::transit(vec![serde_json::from_slice(text)?], &[])
            }
            Analysis::TransitBatch => {
                let view = serde_json::from_slice::<TransitBatchView>(text)?;
                let failed = view
                    .failures
                    .into_iter()
                    .map(|failure| failure.route_id)
                    .collect::<Vec<_>>();
                Self::transit(
                    view.items.into_iter().map(|item| item.result).collect(),
                    &failed,
                )
            }
            Analysis::TransitServiceArea => {
                let view = serde_json::from_slice::<TransitAreaView>(text)?;
                let mut table = Table {
                    key: &["origin_id", "stop_id"],
                    measures: const {
                        &[
                            mean("travel_time_s", "s", "mean_travel_time_s"),
                            mean("transfers", "", "mean_transfers"),
                        ]
                    },
                    rows: view
                        .stops
                        .into_iter()
                        .map(|stop| {
                            let stop_id = match stop.feed_id {
                                Some(feed_id) => format!("{feed_id}:{}", stop.stop_id),
                                None => stop.stop_id,
                            };
                            Row {
                                key: vec![stop.origin_id.into(), stop_id.into()],
                                reached: true,
                                values: vec![
                                    Some(stop.travel_time_s),
                                    Some((stop.boarding_count - 1.0).max(0.0)),
                                ],
                            }
                        })
                        .collect(),
                    ..Default::default()
                };
                if !view.features.is_empty() {
                    let length = view
                        .features
                        .iter()
                        .map(|feature| feature.reachable_network_length_m)
                        .sum::<f64>();
                    table.total("reachable_network_length_m", "m", "higher", length);
                }
                table
            }
            Analysis::Route => Self::route(serde_json::from_slice(text)?),
            Analysis::Directions => {
                #[derive(Deserialize)]
                struct View {
                    route: RouteView,
                }
                Self::route(serde_json::from_slice::<View>(text)?.route)
            }
            Analysis::BarebonesRoute => {
                let view = serde_json::from_slice::<BarebonesView>(text)?;
                Table {
                    key: &["route"],
                    measures: TRAVEL,
                    rows: vec![Row {
                        key: vec![0_usize.into()],
                        reached: view.status == "ok" || view.travel_time_s.is_some(),
                        values: vec![view.travel_time_s, view.distance_m, view.generalized_cost],
                    }],
                    ..Default::default()
                }
            }
            Analysis::BarebonesBatch => {
                let view = serde_json::from_slice::<BarebonesBatchView>(text)?;
                let at = |list: &[Option<f64>], index| list.get(index).copied().flatten();
                Table {
                    key: &["route"],
                    measures: TRAVEL,
                    rows: (0..view.status.len())
                        .map(|index| Row {
                            key: vec![index.into()],
                            reached: view.status[index] == "ok",
                            values: vec![
                                at(&view.travel_time_s, index),
                                at(&view.distance_m, index),
                                at(&view.generalized_cost, index),
                            ],
                        })
                        .collect(),
                    ..Default::default()
                }
            }
            Analysis::Waypoints => {
                let view = serde_json::from_slice::<TourView>(text)?;
                let mut table = Table {
                    key: &["origin_id", "destination_id"],
                    measures: TRAVEL,
                    rows: view.legs.into_iter().map(Self::leg).collect(),
                    ..Default::default()
                };
                let totals = view.totals;
                for (name, unit, value) in [
                    ("total_travel_time_s", "s", totals.travel_time_s),
                    ("total_distance_m", "m", totals.distance_m),
                ] {
                    if let Some(value) = value {
                        table.total(name, unit, "lower", value);
                    }
                }
                table
            }
            Analysis::Trip => {
                let view = serde_json::from_slice::<TripView>(text)?;
                let mut table = Table {
                    key: &["stop_id"],
                    measures: const {
                        &[
                            mean("arrival_s", "s", ""),
                            total("lateness_s", "s", "", "lower"),
                        ]
                    },
                    rows: view
                        .visits
                        .into_iter()
                        .map(|visit| Row {
                            key: vec![visit.point_id.into()],
                            reached: visit.arrival_s.is_some(),
                            values: vec![visit.arrival_s, visit.lateness_s],
                        })
                        .collect(),
                    ..Default::default()
                };
                table.total(
                    "total_travel_time_s",
                    "s",
                    "lower",
                    view.total_travel_time_s,
                );
                table.total("total_distance_m", "m", "lower", view.total_distance_m);
                table.total("total_lateness_s", "s", "lower", view.total_lateness_s);
                table
            }
            Analysis::Match => {
                let view = serde_json::from_slice::<MatchView>(text)?;
                let mut table = Table {
                    key: &["observation_index"],
                    measures: const { &[mean("snap_distance_m", "m", "mean_snap_distance_m")] },
                    rows: view
                        .tracepoints
                        .into_iter()
                        .flatten()
                        .map(|point| Row {
                            key: vec![point.observation_index.into()],
                            reached: point.matching_index.is_some(),
                            values: vec![point.snapped.map(|snap| snap.snap_distance_m)],
                        })
                        .collect(),
                    ..Default::default()
                };
                let distance = view.matchings.iter().map(|m| m.total_distance_m).sum();
                table.total("matched_distance_m", "m", "", distance);
                let confidences = view
                    .matchings
                    .iter()
                    .filter_map(|matching| matching.confidence)
                    .collect::<Vec<_>>();
                if !confidences.is_empty() {
                    let mean = confidences.iter().sum::<f64>() / confidences.len() as f64;
                    table.total("mean_confidence", "", "higher", mean);
                }
                table
            }
            Analysis::Locate => Table {
                key: &["point_id"],
                measures: const { &[mean("snap_distance_m", "m", "mean_snap_distance_m")] },
                rows: serde_json::from_slice::<Vec<LocatedPoint>>(text)?
                    .into_iter()
                    .map(|point| Row {
                        key: vec![point.point_id.into()],
                        reached: !point.candidates.is_empty(),
                        values: vec![point.candidates.first().map(|snap| snap.snap_distance_m)],
                    })
                    .collect(),
                ..Default::default()
            },
            Analysis::Od | Analysis::Matrix => {
                let pairs = serde_json::from_slice::<PairsView>(text)?.cells;
                let by_pair = analysis == Analysis::Od;
                Table {
                    key: if by_pair {
                        &["pair_id"]
                    } else {
                        &["origin_id", "destination_id"]
                    },
                    measures: TRAVEL,
                    rows: pairs
                        .into_iter()
                        .map(|pair| Row {
                            key: match pair.pair_id {
                                Some(id) if by_pair => vec![id.into()],
                                _ => vec![pair.origin_id.into(), pair.destination_id.into()],
                            },
                            reached: pair.status == "succeeded",
                            values: pair.totals.values(),
                        })
                        .collect(),
                    ..Default::default()
                }
            }
            Analysis::Accessibility => {
                let rows = serde_json::from_slice::<AccessibilityView>(text)?.rows;
                let mut thresholds = rows
                    .iter()
                    .flat_map(|row| row.counts_within_threshold_s.keys().cloned())
                    .collect::<Vec<_>>();
                thresholds.sort();
                thresholds.dedup();
                Table {
                    key: &["origin_id", "category_id"],
                    measures: const {
                        &[mean(
                            "nearest_travel_time_s",
                            "s",
                            "mean_nearest_travel_time_s",
                        )]
                    },
                    fares: Vec::new(),
                    counts: thresholds
                        .iter()
                        .map(|threshold| format!("destinations_within_{threshold}_s"))
                        .collect(),
                    rows: rows
                        .into_iter()
                        .map(|row| Row {
                            reached: row.nearest_travel_time_s.is_some(),
                            values: std::iter::once(row.nearest_travel_time_s)
                                .chain(
                                    thresholds
                                        .iter()
                                        .map(|t| row.counts_within_threshold_s.get(t).copied()),
                                )
                                .collect(),
                            key: vec![row.origin_id.into(), row.category_id.into()],
                        })
                        .collect(),
                    totals: Vec::new(),
                }
            }
            Analysis::ServiceArea => Table {
                key: &["origin_id", "threshold_id"],
                measures: AREA,
                rows: Self::area(serde_json::from_slice(text)?, None),
                ..Default::default()
            },
            Analysis::ServiceAreaSequence => Table {
                key: &["departure_time", "origin_id", "threshold_id"],
                measures: AREA,
                rows: serde_json::from_slice::<SequenceView>(text)?
                    .frames
                    .into_iter()
                    .flat_map(|frame| Self::area(frame.result, Some(frame.departure_time)))
                    .collect(),
                ..Default::default()
            },
            Analysis::Betweenness => {
                let view = serde_json::from_slice::<BetweennessView>(text)?;
                let mut table = Table {
                    key: &["edge_id"],
                    measures: const { &[total("score", "", "", "")] },
                    rows: view
                        .edges
                        .into_iter()
                        .map(|edge| Row {
                            key: vec![edge.edge_id.into()],
                            reached: edge.score > 0.0,
                            values: vec![Some(edge.score)],
                        })
                        .collect(),
                    ..Default::default()
                };
                table.total("routed_pairs", "", "higher", view.routed_pair_count);
                table.total(
                    "unreachable_pairs",
                    "",
                    "lower",
                    view.unreachable_pair_count,
                );
                table
            }
            Analysis::Expansion => Table {
                key: &["edge_id"],
                measures: const { &[mean("cost", "", "")] },
                rows: serde_json::from_slice::<ExpansionView>(text)?
                    .features
                    .into_iter()
                    .filter_map(|feature| {
                        let edge = feature.properties;
                        Some(Row {
                            key: vec![edge.edge_id?.into()],
                            reached: true,
                            values: vec![edge.cost],
                        })
                    })
                    .collect(),
                ..Default::default()
            },
            Analysis::LocationAllocation => {
                let solution = serde_json::from_slice::<SitingView>(text)?.solution;
                let mut table = Table {
                    key: &["facility_id"],
                    measures: const {
                        &[
                            total("weight", "", "", "higher"),
                            mean("mean_impedance", "", ""),
                        ]
                    },
                    rows: solution
                        .facilities
                        .into_iter()
                        .map(|facility| Row {
                            key: vec![match facility.id {
                                Some(id) => id.into(),
                                // As the solver names it where it needs a text.
                                None => facility.candidate.to_string().into(),
                            }],
                            reached: true,
                            values: vec![Some(facility.weight), facility.mean_impedance],
                        })
                        .collect(),
                    ..Default::default()
                };
                let better = if solution.objective.sense.starts_with("max") {
                    "higher"
                } else {
                    "lower"
                };
                table.total("objective", "", better, solution.objective.value);
                let summary = solution.summary;
                table.total("served_weight", "", "higher", summary.served_weight);
                table.total("unserved_weight", "", "lower", summary.unserved_weight);
                if let Some(impedance) = summary.mean_impedance {
                    table.total("mean_impedance", "", "lower", impedance);
                }
                table
            }
            Analysis::Vrp => {
                let view = serde_json::from_slice::<FleetView>(text)?;
                let name = |id: Value| match id {
                    Value::String(text) => Key::Text(text),
                    other => Key::Text(other.to_string()),
                };
                let mut rows = Vec::new();
                for route in view.routes {
                    for stop in route.stops {
                        // Depot visits have no identity of their own.
                        if let Some(id) = stop.id.filter(|id| !id.is_null())
                            && !matches!(
                                stop.kind.as_str(),
                                "start" | "end" | "depot" | "reload" | "break"
                            )
                        {
                            rows.push(Row {
                                key: vec![name(id), stop.kind.into()],
                                reached: true,
                                values: vec![Some(stop.arrival_s)],
                            });
                        }
                    }
                    drop(route.vehicle);
                }
                let mut table = Table {
                    key: &["job_id", "stop_type"],
                    measures: const { &[mean("arrival_s", "s", "")] },
                    rows,
                    ..Default::default()
                };
                let missing = view
                    .unassigned
                    .iter()
                    .filter(|job| job.id.is_some())
                    .count();
                let summary = view.summary;
                table.total("total_cost", "", "lower", summary.cost);
                table.total("total_distance_m", "m", "lower", summary.distance_m);
                table.total("total_travel_time_s", "s", "lower", summary.travel_time_s);
                table.total(
                    "unassigned_jobs",
                    "",
                    "lower",
                    summary.unassigned.max(missing as f64),
                );
                table
            }
            Analysis::Dispatch => {
                let view = serde_json::from_slice::<DispatchView>(text)?;
                let assigned = view.assignments.into_iter().map(|ride| Row {
                    key: vec![ride.request_id.into()],
                    reached: true,
                    values: vec![
                        ride.pickup_time_s,
                        ride.pickup_distance_m,
                        ride.trip_time_s,
                        ride.fare,
                    ],
                });
                let unassigned = view.unassigned.into_iter().map(|ride| Row {
                    key: vec![ride.request_id.into()],
                    reached: false,
                    values: vec![None; 4],
                });
                Table {
                    key: &["request_id"],
                    measures: const {
                        &[
                            mean("pickup_time_s", "s", "mean_pickup_time_s"),
                            mean("pickup_distance_m", "m", "mean_pickup_distance_m"),
                            mean("trip_time_s", "s", "mean_trip_time_s"),
                            total("fare", "", "total_fare", ""),
                        ]
                    },
                    rows: assigned.chain(unassigned).collect(),
                    ..Default::default()
                }
            }
            Analysis::Surge => {
                #[derive(Deserialize)]
                struct View {
                    cells: Vec<BalanceRow>,
                }
                #[derive(Deserialize)]
                struct BalanceRow {
                    cell: String,
                    demand: f64,
                    supply: f64,
                    multiplier: f64,
                }
                Table {
                    key: &["cell"],
                    measures: const {
                        &[
                            total("demand", "", "total_demand", ""),
                            total("supply", "", "total_supply", ""),
                            mean("multiplier", "", "mean_multiplier"),
                        ]
                    },
                    rows: serde_json::from_slice::<View>(text)?
                        .cells
                        .into_iter()
                        .map(|cell| Row {
                            key: vec![cell.cell.into()],
                            reached: true,
                            values: vec![
                                Some(cell.demand),
                                Some(cell.supply),
                                Some(cell.multiplier),
                            ],
                        })
                        .collect(),
                    ..Default::default()
                }
            }
            Analysis::IndoorRoute | Analysis::DoorToDoor => {
                #[derive(Deserialize)]
                struct View {
                    #[serde(default)]
                    route_id: Option<String>,
                    summary: Walk,
                }
                #[derive(Deserialize)]
                struct Walk {
                    duration_s: f64,
                    length_m: f64,
                }
                let view = serde_json::from_slice::<View>(text)?;
                Table {
                    key: &["route_id"],
                    measures: const { TRAVEL.split_at(2).0 },
                    rows: vec![Row {
                        key: vec![view.route_id.unwrap_or_default().into()],
                        reached: true,
                        values: vec![Some(view.summary.duration_s), Some(view.summary.length_m)],
                    }],
                    ..Default::default()
                }
            }
            Analysis::H3Network => Table {
                key: &["cell"],
                measures: const {
                    &[
                        total("edge_count", "", "edge_count", "higher"),
                        total("edge_length_m", "m", "edge_length_m", "higher"),
                    ]
                },
                rows: serde_json::from_slice::<CellsView>(text)?
                    .cells
                    .into_iter()
                    .map(|cell| Row {
                        key: vec![cell.cell.into()],
                        reached: true,
                        values: vec![Some(cell.edge_count), Some(cell.edge_length_m)],
                    })
                    .collect(),
                ..Default::default()
            },
            other => unreachable!("{} has no table", other.name()),
        })
    }

    /// Journeys by route id. `failed` are requests without a result.
    fn transit(journeys: Vec<TransitView>, failed: &[String]) -> Table {
        let mut currencies = journeys
            .iter()
            .filter_map(|journey| journey.summary.fare.as_ref())
            .flat_map(|fare| fare.amounts().into_iter().map(|(currency, _)| currency))
            .collect::<Vec<_>>();
        currencies.sort();
        currencies.dedup();
        let mut rows = journeys
            .into_iter()
            .map(|journey| {
                let summary = &journey.summary;
                let amounts = summary
                    .fare
                    .as_ref()
                    .map(TransitFareView::amounts)
                    .unwrap_or_default();
                let mut values = vec![
                    summary.total_travel_time_s,
                    summary.boarding_count.map(|count| (count - 1.0).max(0.0)),
                    summary.wait_time_s,
                    summary.access_egress_time_s,
                ];
                values.extend(currencies.iter().map(|currency| {
                    amounts
                        .iter()
                        .find(|(found, _)| found == currency)
                        .map(|(_, fare)| *fare)
                }));
                Row {
                    key: vec![journey.route_id.into()],
                    reached: journey.outcome.as_deref() == Some("scheduled")
                        && summary.total_travel_time_s.is_some(),
                    values,
                }
            })
            .collect::<Vec<_>>();
        rows.extend(failed.iter().map(|route_id| Row {
            key: vec![route_id.clone().into()],
            ..Default::default()
        }));
        Table {
            key: &["route_id"],
            measures: TRANSIT,
            fares: currencies
                .into_iter()
                .map(|currency| format!("fare_{currency}"))
                .collect(),
            rows,
            ..Default::default()
        }
    }

    fn route(view: RouteView) -> Table {
        Table {
            key: &["route_id"],
            measures: TRAVEL,
            rows: vec![Row {
                key: vec![view.route_id.into()],
                reached: view.outcome.as_deref() != Some("failed")
                    && view.summary.travel_time_s.is_some(),
                values: view.summary.values(),
            }],
            ..Default::default()
        }
    }

    fn leg(view: RouteView) -> Row {
        let id =
            |point: Option<PointView>| Key::Text(point.map_or_else(String::new, |p| p.point_id));
        Row {
            key: vec![id(view.origin), id(view.destination)],
            reached: view.summary.travel_time_s.is_some(),
            values: view.summary.values(),
        }
    }

    fn area(view: AreaView, frame: Option<String>) -> Vec<Row> {
        view.summaries
            .into_iter()
            .map(|row| Row {
                key: frame
                    .iter()
                    .cloned()
                    .chain([
                        row.origin_id.unwrap_or_default(),
                        row.threshold_id.unwrap_or_else(|| {
                            format!("{} {}", row.threshold_limit, row.threshold_metric)
                        }),
                    ])
                    .map(Key::Text)
                    .collect(),
                reached: row.reachable_edge_count > 0.0,
                values: vec![
                    Some(row.reachable_network_length_m),
                    Some(row.reachable_edge_count),
                ],
            })
            .collect()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemState {
    Lost,
    Gained,
    Changed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DifferenceItem {
    pub key: Map<String, Value>,
    pub state: ItemState,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub baseline: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub scenario: Map<String, Value>,
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub change: Map<String, Value>,
    /// GeoJSON geometry of the item on the scenario.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub geometry: Option<Value>,
    /// Its geometry on the baseline, when that is another one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline_geometry: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Difference {
    /// Items of either result.
    pub compared: usize,
    pub changed: usize,
    pub unchanged: usize,
    /// Reached in the scenario only.
    pub gained: usize,
    /// Reached in the baseline only.
    pub lost: usize,
    /// Name of the first value, which orders the items.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub measure: String,
    /// Lost items first, then gained ones, then the largest changes of the
    /// first value.
    pub items: Vec<DifferenceItem>,
    pub items_omitted: usize,
}

/// Rows of both tables with equal keys. A key that occurs twice is matched
/// in order.
fn join<'a>(baseline: &'a Table, scenario: &'a Table) -> Vec<(Option<&'a Row>, Option<&'a Row>)> {
    let mut seen = FxHashMap::<&[Key], usize>::default();
    let mut index = FxHashMap::<(&[Key], usize), &Row>::default();
    for row in &scenario.rows {
        let count = seen.entry(&row.key).or_default();
        index.insert((&row.key, *count), row);
        *count += 1;
    }
    seen.clear();
    let mut pairs = Vec::with_capacity(baseline.rows.len());
    for row in &baseline.rows {
        let count = seen.entry(&row.key).or_default();
        pairs.push((Some(row), index.remove(&(&row.key[..], *count))));
        *count += 1;
    }
    // The rest is only in the scenario; keep its order.
    if !index.is_empty() {
        let mut seen = FxHashMap::<&[Key], usize>::default();
        for row in &scenario.rows {
            let count = seen.entry(&row.key).or_default();
            if index.contains_key(&(&row.key[..], *count)) {
                pairs.push((None, Some(row)));
            }
            *count += 1;
        }
    }
    pairs
}

pub fn difference(baseline: &Table, scenario: &Table, max_items: usize) -> Difference {
    let mut result = Difference {
        measure: scenario.value_names().next().unwrap_or("").into(),
        ..Default::default()
    };
    let mut items = Vec::<(ItemState, f64, Option<&Row>, Option<&Row>)>::new();
    for (before, after) in join(baseline, scenario) {
        result.compared += 1;
        let reached = |row: Option<&Row>| row.is_some_and(|row| row.reached);
        let state = match (reached(before), reached(after)) {
            (true, false) => {
                result.lost += 1;
                ItemState::Lost
            }
            (false, true) => {
                result.gained += 1;
                ItemState::Gained
            }
            (true, true) if before.map(|row| &row.values) != after.map(|row| &row.values) => {
                result.changed += 1;
                ItemState::Changed
            }
            _ => {
                result.unchanged += 1;
                continue;
            }
        };
        let first = |row: Option<&Row>| row.and_then(|row| row.values.first().copied().flatten());
        let size = match (first(before), first(after)) {
            (Some(before), Some(after)) => (after - before).abs(),
            _ => 0.0,
        };
        items.push((state, size, before, after));
    }
    items.sort_by(|a, b| (a.0 as u8).cmp(&(b.0 as u8)).then(b.1.total_cmp(&a.1)));
    result.items_omitted = items.len().saturating_sub(max_items);
    items.truncate(max_items);

    let names = scenario.value_names().collect::<Vec<_>>();
    let base_names = baseline.value_names().collect::<Vec<_>>();
    let object = |names: &[&str], values: &[Option<f64>]| {
        names
            .iter()
            .zip(values)
            .filter_map(|(name, value)| Some((name.to_string(), number((*value)?))))
            .collect::<Map<_, _>>()
    };
    let shown = |names: &[&str], row: Option<&Row>| {
        row.filter(|row| row.reached)
            .map(|row| object(names, &row.values))
            .unwrap_or_default()
    };
    result.items = items
        .into_iter()
        .map(|(state, _, before, after)| {
            let row = before.or(after).expect("an item is in one of the results");
            let (before_values, after_values) = (shown(&base_names, before), shown(&names, after));
            let change = after_values
                .iter()
                .filter_map(|(name, after)| {
                    let before = before_values.get(name)?.as_f64()?;
                    Some((name.clone(), number(after.as_f64()? - before)))
                })
                .collect();
            DifferenceItem {
                key: baseline
                    .key
                    .iter()
                    .zip(&row.key)
                    .map(|(name, key)| {
                        (
                            name.to_string(),
                            serde_json::to_value(key).expect("a key is JSON"),
                        )
                    })
                    .collect(),
                state,
                baseline: before_values,
                scenario: after_values,
                change,
                geometry: None,
                baseline_geometry: None,
            }
        })
        .collect();
    result
}

/// Whole numbers print without a fraction.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        Value::from(value as i64)
    } else {
        Value::from(value)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Indicator {
    pub name: String,
    /// What it counts for, such as a category of places or a threshold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// The population group; everybody when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub unit: String,
    /// `lower`, `higher`, or empty when neither is better.
    pub better: String,
    /// Over all items that the baseline reaches.
    pub baseline: Option<f64>,
    pub values: Vec<IndicatorValue>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndicatorValue {
    pub scenario: String,
    /// Over all items that the scenario reaches.
    pub value: Option<f64>,
    /// Over the items that both reach.
    pub change: Option<f64>,
    pub change_percent: Option<f64>,
}

impl Indicator {
    /// The name with its category and group.
    pub fn title(&self) -> String {
        let mut title = self.name.clone();
        for part in [&self.category, &self.group].into_iter().flatten() {
            title.push_str(", ");
            title.push_str(part);
        }
        title
    }
}

/// The first value of the items that both results reach.
pub(crate) fn joined_first_values(baseline: &Table, scenario: &Table) -> Vec<(f64, f64)> {
    let first = |row: Option<&Row>| {
        row.filter(|row| row.reached)
            .and_then(|row| row.values.first().copied().flatten())
    };
    join(baseline, scenario)
        .into_iter()
        .filter_map(|(before, after)| first(before).zip(first(after)))
        .collect()
}

/// Summary figures of a plan. A scenario without a table has no values.
pub fn indicators(baseline: &Table, scenarios: &[(&str, Option<&Table>)]) -> Vec<Indicator> {
    let mut result = Vec::new();
    let joined = scenarios
        .iter()
        .map(|(_, table)| table.map(|table| join(baseline, table)))
        .collect::<Vec<_>>();
    let percent = |change: f64, before: f64| (before != 0.0).then(|| change / before.abs() * 100.0);

    if baseline.rows.len() > 1 || baseline.rows.iter().any(|row| !row.reached) {
        let reached = |table: &Table| table.rows.iter().filter(|row| row.reached).count() as f64;
        let before = reached(baseline);
        result.push(Indicator {
            name: "reached_items".into(),
            category: None,
            group: None,
            unit: String::new(),
            better: "higher".into(),
            baseline: Some(before),
            values: scenarios
                .iter()
                .map(|(id, table)| {
                    let value = table.map(reached);
                    let change = value.map(|value| value - before);
                    IndicatorValue {
                        scenario: id.to_string(),
                        value,
                        change,
                        change_percent: change.and_then(|change| percent(change, before)),
                    }
                })
                .collect(),
        });
    }

    let count_measure = Measure {
        name: "",
        unit: "",
        indicator: "",
        sum: false,
        better: "higher",
    };
    let fare_measure = Measure {
        name: "",
        unit: "",
        indicator: "",
        sum: false,
        better: "lower",
    };
    let columns = baseline
        .measures
        .iter()
        .map(|measure| {
            let unit = measure.unit.to_string();
            (*measure, measure.indicator.to_string(), unit, None)
        })
        .chain(
            baseline
                .counts
                .iter()
                .map(|name| (count_measure, format!("mean_{name}"), String::new(), None)),
        )
        .chain(baseline.fares.iter().map(|name| {
            let currency = name.strip_prefix("fare_").unwrap_or(name).to_string();
            (
                fare_measure,
                "mean_fare".to_string(),
                currency.clone(),
                Some(currency),
            )
        }));
    for (column, (measure, name, unit, category)) in columns.enumerate() {
        if name.is_empty() {
            continue;
        }
        let summarize = |values: &mut dyn Iterator<Item = f64>| {
            let (mut sum, mut count) = (0.0, 0_usize);
            for value in values {
                sum += value;
                count += 1;
            }
            if measure.sum {
                Some(sum)
            } else {
                (count > 0).then(|| sum / count as f64)
            }
        };
        // Column order can differ for counts; find them by name.
        let find = |table: &Table| {
            let name = baseline.value_names().nth(column)?;
            table.value_names().position(|found| found == name)
        };
        let value = |row: &Row, column: usize| {
            row.values
                .get(column)
                .copied()
                .flatten()
                .filter(|_| row.reached || measure.sum || column >= baseline.measures.len())
        };
        let whole = |table: &Table| {
            let column = find(table)?;
            summarize(&mut table.rows.iter().filter_map(|row| value(row, column)))
        };
        result.push(Indicator {
            name,
            category,
            group: None,
            unit,
            better: measure.better.into(),
            baseline: whole(baseline),
            values: scenarios
                .iter()
                .zip(&joined)
                .map(|((id, table), pairs)| {
                    let both = table.zip(pairs.as_ref()).and_then(|(table, pairs)| {
                        let other = find(table)?;
                        if measure.sum {
                            return Some((whole(baseline)?, whole(table)?));
                        }
                        let common = pairs
                            .iter()
                            .filter_map(|(before, after)| {
                                Some((value((*before)?, column)?, value((*after)?, other)?))
                            })
                            .collect::<Vec<_>>();
                        Some((
                            summarize(&mut common.iter().map(|pair| pair.0))?,
                            summarize(&mut common.iter().map(|pair| pair.1))?,
                        ))
                    });
                    let change = both.map(|(before, after)| after - before);
                    IndicatorValue {
                        scenario: id.to_string(),
                        value: table.and_then(whole),
                        change,
                        change_percent: both
                            .and_then(|(before, after)| percent(after - before, before)),
                    }
                })
                .collect(),
        });
    }

    for total in &baseline.totals {
        result.push(Indicator {
            name: total.name.into(),
            category: None,
            group: None,
            unit: total.unit.into(),
            better: total.better.into(),
            baseline: Some(total.value),
            values: scenarios
                .iter()
                .map(|(id, table)| {
                    let value = table.and_then(|table| {
                        let found = table.totals.iter().find(|found| found.name == total.name);
                        found.map(|found| found.value)
                    });
                    let change = value.map(|value| value - total.value);
                    IndicatorValue {
                        scenario: id.to_string(),
                        value,
                        change,
                        change_percent: change.and_then(|change| percent(change, total.value)),
                    }
                })
                .collect(),
        });
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matrix(cells: &[(&str, &str, Option<f64>)]) -> Table {
        let cells = cells
            .iter()
            .map(|(origin, destination, time)| {
                serde_json::json!({
                    "origin_id": origin, "destination_id": destination,
                    "status": if time.is_some() { "succeeded" } else { "failed" },
                    "total_travel_time_s": time,
                })
            })
            .collect::<Vec<_>>();
        let body = serde_json::json!({"service": {}, "result": {"cells": cells}}).to_string();
        Analysis::Matrix.table(body.as_bytes()).unwrap().unwrap()
    }

    #[test]
    fn results_match_by_identity_and_means_compare_common_items() {
        let before = matrix(&[
            ("a", "x", Some(100.0)),
            ("a", "y", Some(900.0)),
            ("b", "x", None),
            ("b", "y", Some(50.0)),
        ]);
        // Other order, one lost, one gained, one slower.
        let after = matrix(&[
            ("b", "y", Some(50.0)),
            ("b", "x", Some(10.0)),
            ("a", "x", Some(130.0)),
            ("a", "y", None),
        ]);
        let found = difference(&before, &after, 2);
        assert_eq!(
            (found.lost, found.gained, found.changed, found.unchanged),
            (1, 1, 1, 1)
        );
        assert_eq!(found.items_omitted, 1);
        assert_eq!(found.items[0].state, ItemState::Lost);

        let indicators = indicators(&before, &[("s", Some(&after))]);
        let time = indicators
            .iter()
            .find(|indicator| indicator.name == "mean_travel_time_s")
            .unwrap();
        assert_eq!(time.baseline, Some(350.0));
        // (130 + 50) / 2 against (100 + 50) / 2.
        assert_eq!(time.values[0].change, Some(15.0));
    }
}
