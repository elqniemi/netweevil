//! An imported feed with either timetable layout.

use std::borrow::Cow;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result};

use crate::{PatternTimetable, PatternTransitRouter};
use netweevil_transit::{
    PackedTransitTransferTable, PreparedTransitRouter, StreetTimeEstimator, TransitBundle,
    TransitFeedManifest, TransitRoute, TransitRouteRequest, TransitRouteResult,
    TransitServiceAreaRequest, TransitServiceAreaResult, TransitTimetableLayout,
    read_transit_bundle,
};

/// The router of a feed, whichever its layout.
#[derive(Clone)]
pub enum TransitFeedRouter {
    Connections(Arc<PreparedTransitRouter>),
    Patterns(Arc<PatternTransitRouter>),
}

impl TransitFeedRouter {
    /// Reads the bundle that `manifest` names. `transfer_tables` are the
    /// network transfer tables to attach.
    pub fn open(
        manifest: &TransitFeedManifest,
        transfer_tables: Vec<PackedTransitTransferTable>,
    ) -> Result<Self> {
        Ok(match manifest.timetable {
            TransitTimetableLayout::Connections => {
                let bundle =
                    Arc::new(read_transit_bundle(&manifest.bundle_path).with_context(|| {
                        format!("reading transit bundle {}", manifest.bundle_path)
                    })?);
                Self::connections_router(bundle, transfer_tables)?
            }
            TransitTimetableLayout::Patterns => {
                let timetable = Arc::new(PatternTimetable::open(&manifest.bundle_path)?);
                Self::patterns_router(timetable, transfer_tables)?
            }
        })
    }

    /// A router on the loaded timetable of this one, with `transfer_tables`
    /// in place of its own tables.
    pub fn with_transfer_tables(
        &self,
        transfer_tables: Vec<PackedTransitTransferTable>,
    ) -> Result<Self> {
        match self {
            Self::Connections(router) => {
                Self::connections_router(router.shared_bundle(), transfer_tables)
            }
            Self::Patterns(router) => {
                Self::patterns_router(router.shared_timetable(), transfer_tables)
            }
        }
    }

    fn connections_router(
        bundle: Arc<TransitBundle>,
        transfer_tables: Vec<PackedTransitTransferTable>,
    ) -> Result<Self> {
        Ok(Self::Connections(Arc::new(if transfer_tables.is_empty() {
            PreparedTransitRouter::new(bundle)
        } else {
            PreparedTransitRouter::new_with_packed_transfer_tables(bundle, transfer_tables)?
        })))
    }

    fn patterns_router(
        timetable: Arc<PatternTimetable>,
        transfer_tables: Vec<PackedTransitTransferTable>,
    ) -> Result<Self> {
        Ok(Self::Patterns(Arc::new(
            PatternTransitRouter::new(timetable).with_transfer_tables(transfer_tables)?,
        )))
    }

    pub fn layout(&self) -> TransitTimetableLayout {
        match self {
            Self::Connections(_) => TransitTimetableLayout::Connections,
            Self::Patterns(_) => TransitTimetableLayout::Patterns,
        }
    }

    /// The connection engine, for a feature that only it has. `feature`
    /// names it in the error for a feed in the pattern layout.
    pub fn connections(&self, feature: &str) -> Result<&Arc<PreparedTransitRouter>> {
        match self {
            Self::Connections(router) => Ok(router),
            Self::Patterns(router) => Err(PatternTransitRouter::unsupported(
                router.timetable().feed_id(),
                feature,
            )),
        }
    }

    pub fn execute_route_with_street_estimator(
        &self,
        request: &TransitRouteRequest,
        street_estimator: Option<&dyn StreetTimeEstimator>,
    ) -> Result<TransitRouteResult> {
        match self {
            Self::Connections(router) => {
                router.execute_route_with_street_estimator(request, street_estimator)
            }
            Self::Patterns(router) => {
                router.execute_route_with_street_estimator(request, street_estimator)
            }
        }
    }

    pub fn execute_service_area_with_street_estimator(
        &self,
        request: &TransitServiceAreaRequest,
        street_estimator: Option<&dyn StreetTimeEstimator>,
    ) -> Result<TransitServiceAreaResult> {
        match self {
            Self::Connections(router) => {
                router.execute_service_area_with_street_estimator(request, street_estimator)
            }
            Self::Patterns(router) => {
                router.execute_service_area_with_street_estimator(request, street_estimator)
            }
        }
    }

    /// The routed transfer table of a profile.
    pub fn transfer_table(&self, profile_id: &str) -> Option<&PackedTransitTransferTable> {
        match self {
            Self::Connections(router) => router.transfer_table(profile_id),
            Self::Patterns(router) => router.transfer_table(profile_id),
        }
    }

    pub fn transfer_profile_ids(&self) -> Vec<&str> {
        match self {
            Self::Connections(router) => router.transfer_profile_ids(),
            Self::Patterns(router) => router.transfer_profile_ids(),
        }
    }

    /// The feed with all its stops. Only the identity, the service window
    /// and the stops are there in both layouts.
    pub fn stops(&self) -> Cow<'_, TransitBundle> {
        match self {
            Self::Connections(router) => Cow::Borrowed(router.bundle()),
            Self::Patterns(router) => Cow::Owned(router.timetable().stops_bundle()),
        }
    }

    /// The feed with at least the stops that `result` names.
    pub fn result_stops(&self, result: &TransitRouteResult) -> Cow<'_, TransitBundle> {
        match self {
            Self::Connections(router) => Cow::Borrowed(router.bundle()),
            Self::Patterns(router) => Cow::Owned(router.result_stops(result)),
        }
    }

    /// The routes in feed order and the number of trips of each.
    pub fn routes(&self) -> Vec<(TransitRoute, usize)> {
        match self {
            Self::Connections(router) => {
                let bundle = router.bundle();
                let mut counts = vec![0_usize; bundle.routes.len()];
                for trip in &bundle.trips {
                    if let Some(count) = counts.get_mut(trip.route_index as usize) {
                        *count += 1;
                    }
                }
                bundle.routes.iter().cloned().zip(counts).collect()
            }
            Self::Patterns(router) => router.timetable().routes(),
        }
    }
}

/// Removes the bundle that an earlier import of the same feed left in the
/// other layout.
pub fn remove_other_layout_bundle(manifest: &TransitFeedManifest) {
    let other = manifest
        .timetable
        .other()
        .bundle_file_name(&manifest.feed_id);
    let _ = std::fs::remove_file(Path::new(&manifest.bundle_path).with_file_name(other));
}
