//! Joined feeds, edits and live data on small feeds. Times are Amsterdam
//! time on Monday 2026-05-11 unless a test says otherwise.

mod edits;
mod feeds;
mod live;
mod money;

use std::sync::Arc;

use crate::*;
use netweevil_transit::internals::{GtfsFiles, build_bundle_from_files};

pub(crate) use crate::fixtures::*;

/// 2026-05-11T00:00 in Amsterdam.
pub(crate) const MIDNIGHT: i64 = 1_778_450_400;

/// Imports three days of a feed with the details for live data.
pub(crate) fn load(feed_id: &str, files: GtfsFiles) -> Arc<PreparedTransitRouter> {
    load_days(feed_id, files, SERVICE_START, 3)
}

pub(crate) fn load_days(
    feed_id: &str,
    files: GtfsFiles,
    start: &str,
    days: u32,
) -> Arc<PreparedTransitRouter> {
    let bundle = build_bundle_from_files(
        files,
        TransitImportOptions {
            name: feed_id.to_owned(),
            source_label: "fixture".to_owned(),
            service_start_date: start.to_owned(),
            service_days: days,
            realtime_details: true,
        },
    )
    .expect("fixture imports");
    Arc::new(PreparedTransitRouter::new(Arc::new(bundle)))
}

pub(crate) fn scheduled(routers: &[&Arc<PreparedTransitRouter>]) -> Vec<NetworkFeed> {
    routers
        .iter()
        .map(|router| NetworkFeed::scheduled(Arc::clone(router)))
        .collect()
}

pub(crate) fn joined(routers: &[&Arc<PreparedTransitRouter>]) -> NetworkView {
    TransitNetworks::new()
        .view(scheduled(routers), &NetworkOptions::new(0))
        .unwrap()
}

pub(crate) fn route(view: &NetworkView, request: &TransitRouteRequest) -> TransitRouteResult {
    view.execute_route(request, None).unwrap()
}

pub(crate) fn lines_of(rows: &[String]) -> Vec<&str> {
    rows.iter().map(String::as_str).collect()
}

/// `(trip id, departure, arrival)` of the rides.
pub(crate) fn rides(legs: &[TransitLeg]) -> Vec<(&str, u32, u32)> {
    legs.iter()
        .filter(|leg| leg.leg_type == TransitLegType::Transit)
        .map(|leg| {
            (
                leg.trip_id.as_deref().unwrap_or_default(),
                leg.departure_s,
                leg.arrival_s,
            )
        })
        .collect()
}
