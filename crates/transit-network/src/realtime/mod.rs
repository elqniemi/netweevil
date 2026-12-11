//! Live data: GTFS Realtime trip updates and alerts.
//!
//! Nothing here uses the network. A host fetches the bytes of a source
//! through [`RealtimeSource`], keeps them in a [`SourceData`], and builds a
//! [`RealtimeSnapshot`] for the feed with a [`RealtimeMatcher`]. A snapshot is
//! immutable; requests hold the one they started with.

mod alerts;
mod matching;
pub mod proto;
mod source;

pub use matching::{MatchReport, RealtimeMatcher, RealtimeSnapshot};
pub use source::{Conditional, RealtimeSource, RealtimeSourceConfig, SourceData, SourceResponse};

/// Live data older than this is not used, unless the host sets another limit.
pub const DEFAULT_MAX_AGE_S: i64 = 300;
