//! Several transit feeds as one network, with live data and timetable edits
//! on top.
//!
//! The searches are those of `netweevil-transit`. This crate gives them a
//! timetable that joins prepared feeds ([`TransitNetworks`]), and puts changes
//! on a feed without touching it ([`FeedOverlay`]). Live data
//! ([`realtime`]) is one source of such changes; an edited timetable is
//! another. See `docs/concepts/transit-feeds.md`.
//!
//! It is a crate of its own because it compiles the searches a second time:
//! next to each other the two would change how the compiler lays out the code
//! of a search in one feed.

mod added_stop_walks;
mod bounds;
mod duplicates;
mod fares;
mod links;
mod merge;
mod network;
mod network_time;
mod numbers;
pub mod overlay;
pub mod realtime;
mod router;
mod selection;
mod store;
mod walks;

pub use added_stop_walks::AddedStopWalks;
pub use links::{
    LINK_CORRECTIONS_SCHEMA_VERSION, LinkCorrection, LinkCorrections, LinkStop, PairTable,
};
pub use network::{StopLink, TransitNetwork};
pub use overlay::{
    FeedOverlay, NewRun, OverlayBuilder, OverlayFares, RoutePrice, RunCall, RunLookup, RunRef,
    RunSet,
};
pub use router::{
    DuplicateRuns, LiveFeed, NetworkFeed, NetworkOptions, NetworkReport, NetworkView,
    RealtimeUnavailable, TransitNetworks,
};

pub use selection::{EditSource, EditUse, FeedSelection, is_catalog_reference};
pub use store::{FeedSet, LinkTableEntry, LinkTableFeed, NetworkStore, RealtimeSources};

#[cfg(test)]
use netweevil_transit::*;
/// The fixtures name their feed type by its path in `netweevil-transit`.
#[cfg(test)]
mod gtfs {
    pub(crate) use netweevil_transit::internals::{GtfsFiles, build_bundle_from_files};
}
#[cfg(test)]
#[path = "../../transit/src/tests/fixtures.rs"]
#[allow(dead_code)]
mod fixtures;
#[cfg(test)]
mod tests;
