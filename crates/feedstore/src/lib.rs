//! Feeds of the feed catalogue in a workspace: the local copy of the
//! catalogue, the downloads, and the import.
//!
//! [`FeedStore`] is what the CLI and the API call. The catalogue itself is
//! in `netweevil-feeds`, and the HTTP code in `netweevil-fetch`. A store
//! without a transport works with the files that are there and never uses the
//! network.

mod catalog;
mod check;
pub mod clip;
mod download;
mod import;
mod realtime;
mod reference;
pub mod relay;

use std::fs::{self, File};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use netweevil_feeds::Credentials;
use netweevil_fetch::{HttpTransport, RetryPolicy};
use netweevil_persist::WorkspacePaths;

pub use catalog::{CatalogUpdate, LoadedCatalog, SourceUrls};
pub use check::{ZipLimits, check_gtfs_zip};
pub use download::{
    DownloadRecord, FetchOptions, FetchState, FetchedFeed, MIRROR_TERMS, NoDownload,
    describe_failure,
};
pub use import::{
    DEFAULT_SERVICE_DAYS, FeedImport, ImportedFeed, UpdatedFeed, read_feed_manifests,
    service_window_contains, today,
};
pub use realtime::{LiveSources, has_live_data};
pub use reference::{ResolveOptions, ResolvedFeed, find_catalog_feed, stored_region_feeds};

pub struct FeedStore {
    pub paths: WorkspacePaths,
    transport: Option<Arc<dyn HttpTransport>>,
    /// `None` reads the environment and the credentials file when a download
    /// starts.
    credentials: Option<Credentials>,
    retries: RetryPolicy,
    sources: SourceUrls,
    mirror_base: String,
    limits: ZipLimits,
    /// The mirror gets one request at a time.
    mirror_turn: Mutex<()>,
}

impl FeedStore {
    pub fn new(paths: &WorkspacePaths, transport: Option<Arc<dyn HttpTransport>>) -> Self {
        Self {
            paths: paths.clone(),
            transport,
            credentials: None,
            retries: RetryPolicy::default(),
            sources: SourceUrls::default(),
            mirror_base: netweevil_feeds::MIRROR_BASE_URL.to_string(),
            limits: ZipLimits::default(),
            mirror_turn: Mutex::new(()),
        }
    }

    /// A store that downloads over sockets; in the browser build, one whose
    /// requests the page makes ([`relay::Relay`]).
    pub fn online(paths: &WorkspacePaths) -> Self {
        #[cfg(not(target_family = "wasm"))]
        let transport = Some(Arc::new(netweevil_fetch::NativeTransport::new(
            netweevil_fetch::USER_AGENT,
            netweevil_fetch::Timeouts::default(),
        )) as Arc<dyn HttpTransport>);
        #[cfg(not(target_family = "wasm"))]
        return Self::new(paths, transport);
        // The page makes the requests; it reports a failure and retries on
        // its own, so the engine never waits for a second try.
        #[cfg(target_family = "wasm")]
        Self::new(
            paths,
            Some(Arc::clone(relay::relay()) as Arc<dyn HttpTransport>),
        )
        .with_retries(RetryPolicy {
            attempts: 1,
            ..RetryPolicy::default()
        })
    }

    /// A store that never uses the network.
    pub fn offline(paths: &WorkspacePaths) -> Self {
        Self::new(paths, None)
    }

    pub fn with_credentials(mut self, credentials: Credentials) -> Self {
        self.credentials = Some(credentials);
        self
    }

    pub fn with_retries(mut self, retries: RetryPolicy) -> Self {
        self.retries = retries;
        self
    }

    /// Other addresses for the sources of the catalogue and for the mirror.
    pub fn with_sources(mut self, sources: SourceUrls, mirror_base: &str) -> Self {
        self.sources = sources;
        self.mirror_base = mirror_base.to_string();
        self
    }

    pub fn is_offline(&self) -> bool {
        self.transport.is_none()
    }

    /// `.netweevil/transit_catalog`
    fn state_dir(&self) -> PathBuf {
        self.paths.transit_catalog_dir.clone()
    }

    /// Where the files go that nobody gave a directory for.
    pub fn files_dir(&self) -> PathBuf {
        self.state_dir().join("files")
    }

    /// The file for the user's keys.
    pub fn credentials_path(&self) -> PathBuf {
        self.state_dir().join("credentials.toml")
    }

    fn transport(&self) -> Result<&dyn HttpTransport> {
        self.transport.as_deref().context(NoDownload)
    }

    fn credentials(&self) -> Result<Credentials> {
        match &self.credentials {
            Some(credentials) => Ok(credentials.clone()),
            None => Credentials::load(&self.credentials_path()),
        }
    }

    /// Waits until no other process works on the same thing. The lock goes
    /// with the returned file.
    fn lock(&self, name: &str) -> Result<File> {
        let directory = self.state_dir().join("downloads");
        fs::create_dir_all(&directory)
            .with_context(|| format!("creating directory {}", directory.display()))?;
        let path = directory.join(format!("{name}.lock"));
        let file = File::create(&path).with_context(|| format!("creating {}", path.display()))?;
        // Some file systems, and WASI, have no locks.
        let _ = file.lock();
        Ok(file)
    }
}

#[cfg(test)]
mod tests;
