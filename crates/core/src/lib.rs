//! Core data types shared across the NetWeevil workspace: graph primitives
//! (nodes, directed edges, edge-based topology), persisted topology bundles,
//! compiled profile metrics, and the customizable contraction hierarchy
//! (CCH) acceleration structures.
//!
//! This crate holds plain data and invariants only; import logic lives in
//! `netweevil-ingest` and search algorithms in `netweevil-query`.

pub mod acceleration;
pub mod attributes;
pub mod column;
pub mod dataset;
pub mod edge_shape;
pub mod elevation;
pub mod extension;
pub mod geo;
pub mod graph;
pub mod guidance;
pub mod hierarchy_extension;
pub mod junction;
pub mod local_frame;
pub mod memory;
pub mod metrics;
mod private_copy;
pub mod progress;
pub mod regions;
pub mod routing_graph;
pub mod temporal;
pub mod traffic;
pub mod vehicle;

pub use acceleration::{
    ACCELERATION_BUNDLE_SCHEMA_VERSION, AccelerationBundleStats, CCH_ALGORITHM, CsrOffsets,
    DatasetAccelerationBundle,
};
pub use attributes::{
    FeatureAttributeColumn, FeatureAttributeColumnData, FeatureAttributeDefinition,
    FeatureAttributeTable, FeatureAttributeType, FeatureAttributeValueRef, NO_FEATURE_ROW,
    normalize_attribute_name,
};
pub use column::{Column, ColumnMut, WeakColumn};
pub use dataset::{BuildStage, CacheBundleId, DatasetId, SourceFormat, TravelMode};
pub use edge_shape::{
    EXACT_SHAPE_REACH_M, EdgePoint, EdgePoints, EdgeShapeEdits, EdgeShapes, EdgeShapesBuilder,
    GUIDANCE_HEADING_LOOKAHEAD_M, GUIDANCE_REVERSE_TURN_DEG, ShapePoint,
};
pub use elevation::{
    DemFormat, DemImportSummary, DemSourceInfo, ELEVATION_RASTER_SCHEMA_VERSION,
    ElevationRasterHeader, RasterCrs, RasterGrid, TopologyElevation,
};
pub use extension::{
    AddedEdge, AddedNode, AdjacencyRows, EdgeMeasures, LONG_EDGE_M, TopologyExtension,
};
pub use graph::{
    AccessMask, ConnectedComponentKind, ConnectedComponentsMeta, DirectedEdge, EDGE_FLAG_BRIDGE,
    EDGE_FLAG_DELETED, EDGE_FLAG_INFERRED_BICYCLE_CONTRAFLOW,
    EDGE_FLAG_INFERRED_FOOT_REVERSE_ONEWAY, EDGE_FLAG_JUNCTION_CONTROL, EDGE_FLAG_ROUNDABOUT,
    EDGE_FLAG_TARGET_TRAFFIC_SIGNAL, EDGE_FLAG_TEMPORAL_MATERIALIZED_DIRECTION, EDGE_FLAG_TUNNEL,
    EdgeBasedTopology, EdgeId, EdgeProfileAttributes, HighwayClass, NodeId, NodeSpatialIndex,
    RoadClass, RoutingEdge, SmoothnessClass, SpatialIndexCell, SurfaceClass,
    TOPOLOGY_BUNDLE_SCHEMA_VERSION, TopologyBounds, TopologyBundle, TopologyBundleMeta,
    TopologyEdgeLayers, TopologyNode, TurnRestriction, TurnRestrictionCondition,
    TurnRestrictionKind,
};
pub use guidance::{EDGE_NAME_BUNDLE_SCHEMA_VERSION, EdgeGuidance, EdgeNameBundle};
pub use hierarchy_extension::{ArcWeightColumns, HierarchyExtension};
pub use junction::{
    Approach, ApproachControl, DEFAULT_SIGNAL_CYCLE_S, DEFAULT_SIGNAL_GREEN_SHARE, JunctionTable,
    SignalPriority, SignalTiming, junction_penalty_s,
};
pub use local_frame::LocalFrame;
pub use memory::{MemoryLimit, memory_limit};
pub use metrics::{
    CCH_WEIGHT_INFINITY, CCH_WEIGHT_OVERFLOW, CCH_WEIGHT_SCALE,
    COMPILED_ACCELERATION_SCHEMA_VERSION, COMPILED_PROFILE_BUNDLE_SCHEMA_VERSION,
    CompiledAcceleration, CompiledCostComponent, CompiledEdgeMetric, CompiledProfileBundle,
    CompiledTemporalProfile, CompiledTemporalRules, CompiledTurnCostConfig,
    CompiledVehicleExclusions, add_cch_weights, decode_cch_weight, encode_cch_weight,
    fresh_metric_key,
};
#[cfg(not(target_family = "wasm"))]
pub use private_copy::MappedFile;
pub use private_copy::PrivateCopy;
pub use regions::{
    AdminArea, AdminBoundarySource, DrivingSide, NO_ADMIN_AREA, NO_TIMEZONE, TopologyRegions,
    country_driving_side,
};
pub use routing_graph::{CompiledRoutingGraph, EdgeTreeNode, KeyedColumn, RoutingGraphArrays};
pub use temporal::{
    ALL_WEEKDAYS, CalendarDate, DateRange, EVERY_DAY, FRIDAY, MONDAY, MinuteInterval,
    PUBLIC_HOLIDAY, SATURDAY, SUNDAY, THURSDAY, TUESDAY, TemporalEffect, TemporalRule,
    TemporalRuleSet, WEDNESDAY,
};
pub use traffic::{
    TRAFFIC_BACKWARD, TRAFFIC_BUNDLE_SCHEMA_VERSION, TRAFFIC_FORWARD, TRAFFIC_SPEED_NO_DATA,
    TRAFFIC_SPEED_UNITS_PER_KPH, TrafficSpeedBundle,
};
pub use vehicle::{
    AdrTunnelCategory, VehicleParams, VehicleRestriction, VehicleRestrictionKind,
    VehicleRestrictionTable,
};
