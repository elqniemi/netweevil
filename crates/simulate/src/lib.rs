//! netweevil-simulate: fast mesoscopic agent-based traffic simulation on the
//! shared routing network.
//!
//! Agents are dispatched per fleet (one travel mode / compiled profile each)
//! from configurable origin/destination distributions, routed through the
//! exact `PreparedRoutingEngine`, then moved tick-by-tick over the edge graph
//! with density-dependent speeds, edge storage/outflow capacities, traffic
//! signal gates, spillback queueing, and live congested rerouting.
//!
//! Runs stream status, agent-position frames, and per-edge congestion
//! statistics through a [`SimulationHandle`] while running, accept mid-run
//! [`SimulationCommand`]s (pause/resume/step, global speed factor, zone
//! changes, extra fleets), and finish with a reproducible
//! [`SimulationResult`]. [`SimulationRunner::run`] blocks until the end;
//! [`SimulationRunner::start`] gives a [`SimulationRun`] that the caller
//! advances in slices.

mod analysis;
mod context;
mod control;
mod demand;
mod emissions;
mod engine;
mod fast_dispatch;
pub mod interchange;
mod link_stats;
mod links;
mod math;
mod network;
mod output;
mod record;
mod rng;
mod scenario;
mod signals;
mod stepping;
mod wall;
mod zones;

pub use analysis::{
    CountComparison, CountRow, EdgeDelta, FleetDelta, MetricDelta, ResultComparison,
    TrafficSourceExport, compare_counts, compare_results, traffic_source_from_trajectories,
};
pub use context::{AgentRecord, SimulationReference};
pub use control::{
    EdgeBin, EdgeBinStat, FleetStatus, Frame, SimRunState, SimulationCommand, SimulationHandle,
    SimulationStatus,
};
pub use demand::{DispatchReport, DispatchedAgent, NO_VEHICLE_TYPE, NO_VIA};
pub use emissions::{EmissionModel, EmissionSummary, FleetEmissions};
pub use engine::{AssignmentIteration, AssignmentReport, SimulationRunner};
pub use fast_dispatch::RouteOverrides;
pub use link_stats::{LinkInterval, LinkIntervals, LinkRef, NetworkTotals};
pub use links::{Leg, LinkGraph, build_link_graph};
pub use network::{SimNetwork, build_sim_network, haversine_m, network_bounds_bbox};
pub use output::{
    AgentPosition, AgentTrajectory, EdgeUsage, FleetSummary, RideHailingSummary, RideSurgePeriod,
    SimulationResult, SimulationSummary, VehicleTypeSummary, edge_bins_to_geojson,
    edge_usage_to_geojson, frame_to_geojson, frames_to_temporal_geojson, trajectory_position_at,
    trajectory_to_geojson, trapezoidal_distance,
};
pub use record::{AgentColumns, EdgeColumns, RunFigures, RunRecord};
pub use rng::SimRng;
pub use scenario::{
    AssignmentConfig, BehaviorConfig, CongestionModel, DemandConfig, DepartureConfig,
    EndpointDistribution, EngineKind, ExplicitOdPair, FleetConfig, FleetSpeedConfig,
    OdMatrixDemand, OdMatrixEntry, PositionModel, RideHailingConfig, RideSurgeConfig,
    ScenarioHeader, SimOutputConfig, SimulationScenario, TimeConfig, TrafficModelConfig, TripSpec,
    VehicleTypeConfig, WeightedPoint, ZoneConfig, ZoneEffect, load_scenario,
};
pub use stepping::{Advance, SimulationRun, Slice};
pub use zones::{PreparedCells, PreparedPolygon, PreparedZone, ZoneShape, prepare_zones};
