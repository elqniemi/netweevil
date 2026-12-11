//! GTFS transit support: feed import into a compact binary bundle plus
//! scheduled transit routing and transit service areas with walk, bicycle,
//! and car street access. Routes and service areas run either depart-after
//! (earliest arrival) or arrive-by (latest departure). Street access is priced
//! by straight-line distance by default; hosts can inject a
//! [`StreetTimeEstimator`] for real network times.

mod backward;
mod bounds;
mod clip;
mod csr;
pub mod editor;
mod expand;
mod fare_engine;
mod fare_import;
mod fare_model;
mod fare_search;
mod feed;
mod fusion;
mod gtfs;
#[doc(hidden)]
pub mod internals;
mod legs;
mod live_model;
mod model;
mod network;
mod origin;
mod region;
mod router;
mod run_details;
mod runtime;
mod service_area;
mod settled;
mod shape_points;
mod stop_context;
mod stop_costs;
mod stop_times;
mod timetable_pack;
mod timetable_time;
mod transfer_pack;
mod transfer_rules;

pub use clip::{
    DEFAULT_CLIP_BUFFER_M, DEFAULT_CLIP_OUTSIDE_STOPS, GtfsClipOptions, GtfsClipReport,
    GtfsClipTable, GtfsTripPolicy, clip_gtfs, import_gtfs_clipped,
};
pub use editor::{
    GTFS_SCENARIO_SCHEMA_VERSION, GtfsScenario, ScenarioAgency, ScenarioBuildOptions,
    ScenarioHeadwayWindow, ScenarioLine, ScenarioLineStop, ScenarioService, ScenarioStop,
    ScenarioSummary, TransitPatternStop, TransitRoutePattern, build_scenario_bundle,
    route_patterns, write_gtfs_zip,
};
pub use fare_model::{
    FARE_NONE, TransitCurrencyFare, TransitFareAttribute, TransitFareComponent,
    TransitFareComponentKind, TransitFareLegRule, TransitFareModel, TransitFareObjective,
    TransitFareOptimization, TransitFareOptions, TransitFareProduct, TransitFareRule,
    TransitFareSource, TransitFareTimeframe, TransitFareTransferPolicy, TransitFareTransferRule,
    TransitFares, TransitFaresV1, TransitFaresV2, TransitFeedFareOptions, TransitJourneyFare,
    TransitStreetCost, TransitZoneFare,
};
pub use fusion::{
    apply_transit_stop_bindings, build_packed_transit_transfer_table, build_transit_transfer_table,
    load_transit_stop_bindings, network_transfer, read_packed_transit_transfer_table,
    read_transit_transfer_table, reroute_transfers_near, write_transit_transfer_table,
};
pub use gtfs::{
    import_gtfs, read_transit_bundle, read_transit_bundle_stops, transit_import_summary,
    write_transit_bundle,
};
pub use live_model::{
    TransitAlert, TransitCancellation, TransitFeedRealtime, TransitFeedUse, TransitLegRealtime,
    TransitLinkReason, TransitRealtimeMode, TransitRealtimeReport, TransitRunStatus,
};
pub use model::{
    AccessMode, TRANSIT_BUNDLE_SCHEMA_VERSION, TRANSIT_STOP_BINDING_SCHEMA_VERSION,
    TRANSIT_TRANSFER_TABLE_SCHEMA_VERSION, TransitAlternativeOptions, TransitBundle,
    TransitConnection, TransitFeedManifest, TransitImportOptions, TransitImportSummary,
    TransitIndoorPart, TransitLeg, TransitLegType, TransitMode, TransitModeOptions,
    TransitNetworkTransfer, TransitOutcome, TransitPoint, TransitQueryTime, TransitReturnOptions,
    TransitRoute, TransitRouteAlternative, TransitRouteRequest, TransitRouteResult,
    TransitRouteStop, TransitRouteStopSegment, TransitRouteSummary, TransitServiceAreaRequest,
    TransitServiceAreaResult, TransitServiceAreaReturnOptions, TransitServiceAreaSegment,
    TransitServiceAreaStop, TransitShape, TransitStop, TransitStopBinding,
    TransitStopBindingSummary, TransitStopBindingTable, TransitStopBindingTarget,
    TransitStreetAccessModel, TransitStreetPath, TransitTimeContext, TransitTimetableLayout,
    TransitTransferBuildOptions, TransitTransferRule, TransitTransferTable,
    TransitTransferTableManifest, TransitTransferType, TransitTrip, TransitWalkingGeometry,
    load_transit_request,
};
pub use model::{TransitCatchmentMode, TransitIsochroneFeature};
pub use origin::{
    TransitFeedCredit, TransitFeedDownloadSource, TransitFeedOrigin, TransitNamedCredit,
};
pub use region::GtfsRegion;
pub use router::{PreparedTransitRouter, execute_transit_route};
pub use run_details::{
    DETAIL_NONE, TransitFrequencyStarts, TransitRunDetails, TransitStation, TransitStopDetail,
    TransitTripDetail,
};
pub use runtime::StreetTimeEstimator;
pub use service_area::execute_transit_service_area;
pub use shape_points::TransitShapePoints;
pub use stop_context::{GtfsStopContext, read_gtfs_stop_context};
pub use stop_costs::{TransitStopCost, TransitStopCostRequest, TransitStopCosts};
pub use transfer_pack::{PackedTransitTransferTable, write_packed_transit_transfer_table};

#[cfg(test)]
mod tests;
