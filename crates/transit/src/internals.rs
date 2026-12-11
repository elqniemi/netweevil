//! Parts of this crate that `netweevil-transit-patterns` shares, so that both
//! timetable layouts read GTFS, price street legs and build results the same
//! way. Not a public interface.
//!
//! The pattern engine is a crate of its own because its code next to the
//! connection engine changes how the compiler splits and inlines that
//! engine, which made its queries slower.

pub use crate::csr::Csr;
pub use crate::fusion::index_transit_transfers;
/// For the tests of the pattern engine, which run on the fixtures of this crate.
pub use crate::gtfs::{GtfsFiles, build_bundle_from_files};
pub use crate::gtfs::{
    StopTimeRow, interpolate_stop_times, parse_gtfs_date, parse_gtfs_time, parse_iso_date,
    parse_pickup_drop_off,
};
pub use crate::legs::{
    build_transit_route_stop_segments, build_transit_route_stops, coalesce_transit_legs,
    haversine_m, nearest_shape_point_indexes, seconds_for_distance, shape_geometry_between_stops,
    shape_visit, street_geometry_if_requested, summarize_legs, transit_geometry_requested,
    transit_leg_minimums_enabled,
};
pub use crate::router::unreachable_transit_route_diagnostic;
pub use crate::runtime::{StopCandidate, StreetCandidate, best_street_candidates_of};
pub use crate::service_area::{
    STOPS_LIMIT_ADVICE, ensure_transit_service_area_output_room, geometry_point_count,
};
pub use crate::timetable_time::{request_time_seconds, service_time_basis};
pub use crate::transfer_rules::TIMED_TRANSFER_DIAGNOSTIC;
