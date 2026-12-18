//! The NetWeevil routing engine: exact point-to-point routes, alternatives,
//! OD batches, travel-time matrices, service areas (isochrones), and
//! accessibility over an edge-based graph with turn costs and restrictions.
//!
//! Customizable contraction hierarchies minimize the compiled fixed-point
//! metric; route summaries use original floating-point edge costs. Temporal
//! and constrained requests use exact label searches. `PreparedRoutingEngine`
//! is the shared, thread-safe entry point used by the CLI, API, and simulation.

mod accessibility;
mod alternatives;
mod annotations;
mod avoid;
mod barebones;
mod batch;
mod betweenness;
mod cost_matrix;
mod cost_model;
mod diagnostics;
mod dispatch;
mod documents;
mod edge_paths;
mod edge_selection;
mod edge_spatial_index;
mod engine;
mod expansion;
mod geometry;
mod impedance;
mod isochrone_polygon;
mod local_time;
mod low_memory;
mod navigation;
mod pareto;
mod provenance;
mod requests;
mod resilience;
mod results;
mod route;
mod scenario_batch;
mod service_area;
mod service_area_sequence;
mod snapping;
mod stage_ticks;
mod temporal;
mod trace_matching;
mod traffic;
mod trip;
mod vehicle;
mod waypoints;

pub use accessibility::*;
pub(crate) use alternatives::*;
pub use annotations::{RouteAdminSpan, RouteElevationProfile, RouteRegions};
pub(crate) use annotations::{annotate_route, wants_annotations};
pub use avoid::{AvoidOptions, AvoidPoint, AvoidPolygon};
pub(crate) use avoid::{ResolvedAvoid, ensure_no_avoid, resolve_avoid};
pub use barebones::*;
pub use batch::*;
pub(crate) use betweenness::execute_betweenness_with_graph;
pub use betweenness::{
    BetweennessEdgeScore, BetweennessPairResult, BetweennessRequest, BetweennessResult,
    WeightedPoint,
};
pub use cost_matrix::{CostMatrix, CostMatrixRequest};
pub use cost_model::{
    CostModel, CostObjective, CostZone, CostZoneLayer, CostZoneSurge, MONEY_COMPONENT,
    MONEY_EDGES_COMPONENT, ResolvedCostModel, ZoneValueField,
};
pub(crate) use cost_model::{ensure_no_cost_model, reject_cost_model};
pub use diagnostics::*;
pub use dispatch::*;
pub use documents::*;
pub use edge_selection::{
    PolygonRings, distance_to_segment_m, edges_in_box, edges_in_polygons, edges_near,
    point_in_polygons, select_edges,
};
pub use engine::*;
pub use expansion::*;
pub(crate) use geometry::*;
pub use impedance::AccessibilityImpedance;
pub use local_time::{NetworkTimezones, in_zone, parse_local_datetime};
pub use low_memory::{MEMORY_BUDGET_ENV, MemoryBudget, resolve_budget};
pub use navigation::*;
pub(crate) use pareto::*;
pub(crate) use provenance::*;
pub use requests::*;
pub use resilience::*;
pub use results::*;
pub use route::*;
pub use scenario_batch::*;
pub use service_area::*;
pub use service_area_sequence::*;
pub(crate) use snapping::*;
pub use snapping::{edge_share_nearest_point, with_tail_frame_snap_projection};
pub(crate) use stage_ticks::{StageTicks, UnitDone};
pub use temporal::{
    HolidayCalendarDocument, ScenarioFeatureOverride, ScenarioOverlay, TemporalContext,
    TemporalOverlayDocument, TemporalOverlayRow, TemporalOverlaySeries, everyday_mask,
    load_holiday_calendar, load_scenario_overlay, load_temporal_overlay, parse_datetime,
    rule_active, with_exhaustive_label_search,
};
pub use trace_matching::*;
pub use traffic::{
    HistoricalTraffic, LiveSwapReport, LiveTrafficDirection, LiveTrafficEntry, LiveTrafficSnapshot,
    LiveTrafficUpdate, TrafficBucketInfo, TrafficChanges, TrafficEffect, TrafficOverlay,
    TrafficProfileStatus, TrafficRouter, TrafficRule, TrafficSelection, TrafficService,
    TrafficSpeedPolicy, TrafficStatus,
};
pub use trip::solver as trip_solver;
pub use trip::{
    MAX_TRIP_STOPS, TripMode, TripOptimization, TripOptimizerOptions, TripRequest, TripResult,
    TripStop, TripTimeWindow, TripVisit,
};
pub use waypoints::*;

#[cfg(test)]
mod tests;

#[cfg(feature = "test-fixtures")]
#[doc(hidden)]
pub mod testing;
