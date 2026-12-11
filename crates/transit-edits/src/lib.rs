//! Timetable edits: small documents that change the timetable of transit feeds
//! without touching the feeds.
//!
//! A [`TransitEdit`] lists changes. [`apply`] puts a stack of edits on the
//! prepared feeds of a request and gives an overlay for each feed that they
//! change, with a report of what each change did. A search takes the overlays
//! as they are, so nothing is built or imported. See
//! `docs/concepts/transit-edits.md`.

mod apply;
mod cache;
mod compare;
mod course;
mod days;
mod document;
mod export;
mod fill;
mod finder;
mod fleet;
mod host;
mod index;
mod lines;
mod map;
mod report;
mod request;
mod running;
mod scenario;
mod select;
mod store;
mod tracks;
mod trips;
mod work;

pub use apply::{EditLayer, EditedFeed, EditedFeeds, apply};
pub use cache::{EditCache, PreparedEdits};
pub use compare::{CompareOptions, CompareSummary, edit_from_feeds};
pub use days::Days;
pub use document::*;
pub use export::{EDIT_FILE, ExportContent, ExportSummary, REMOVED_TRIPS_FILE};
pub use fill::FilledWays;
pub use finder::{NetworkFinder, WayCache};
pub use fleet::{DayFleet, FleetFigures, FleetOptions, FleetReport, RouteFleet};
pub use host::{EditHost, StreetHost};
pub use index::fingerprint;
pub use report::{
    AppliedEdit, ChangeEffect, EditBrief, EditConflict, EditIssue, EditReport, Severity,
};
pub use request::{ChosenEdit, UnknownEdit, layers, unchosen_feeds};
pub use running::{PathFinder, mode_profile};
pub use store::{EditStore, EditSummary, StoredEdit, VariantSummary, VersionConflict};
pub use tracks::TrackNetwork;

#[cfg(test)]
mod tests;
