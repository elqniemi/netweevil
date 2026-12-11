//! The catalogue of public transit feeds: where a feed is, what it needs to
//! be downloaded, its licence, and its live data.
//!
//! The crate has no network code. It reads the files of four public sources
//! ([`SourceFiles`]), resolves them to one [`Catalog`], and finds feeds in it.
//! NetWeevil uses the Transitous feed list for the choice of feeds and their
//! import options, and the Transitland Atlas and the Mobility Database for
//! the records that the list refers to. See `NOTICE-feed-catalogues.md`.
//!
//! For live data: [`Catalog::realtime_sources`] gives the GTFS-RT sources of
//! a feed, and [`Credentials::request_for`] the address and headers to use.

mod archive;
mod atlas;
mod credentials;
mod mirror;
mod mobility_database;
mod model;
mod resolve;
mod search;
mod snapshot;
mod transitous;

pub use archive::{SourceArchive, read_feed_files, read_feed_files_dir};
pub use credentials::{CREDENTIALS_FILE_ENV, Credentials, MissingKey, ReadyRequest, env_name};
pub use mirror::{MIRROR_BASE_URL, mirror_url};
pub use model::{
    Attribution, AuthPart, AuthPlace, CATALOG_SCHEMA_VERSION, Catalog, CatalogDiagnostic,
    CatalogFeed, CatalogHeader, CatalogRevision, CatalogSource, Endpoint, FeedAuth, FeedKind,
    FeedLicense, FeedOptions, Provenance, RealtimeEntity, RealtimeSource, Region, local_feed_id,
};
pub use resolve::{SourceFiles, build_catalog};
pub use search::{CatalogReference, FeedFilter, FeedSelection};
pub use snapshot::{decode_catalog, embedded_catalog, encode_catalog};

/// Where the catalogue comes from, for every place that shows it.
pub const CATALOG_CREDITS: &str = "NetWeevil uses the Transitous feed list, the Transitland Atlas and the Mobility Database. These projects do not endorse NetWeevil.";

#[cfg(test)]
mod tests;
