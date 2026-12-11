//! The live data sources of the feeds of a workspace: those of the feed
//! catalogue, with the user's keys, and those that the user added.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use netweevil_feeds::{CatalogFeed, Credentials};
use netweevil_fetch::HttpTransport;
use netweevil_transit::TransitFeedManifest;
use netweevil_transit_network::NetworkStore;
use netweevil_transit_network::realtime::{
    Conditional, HttpSource, HttpSourceLimits, RealtimeSource, SourceResponse,
};

use crate::FeedStore;
use crate::download::{NoDownload, host_request, ready_request};

/// Sources by feed id, for `LiveData::set_sources`.
#[derive(Default)]
pub struct LiveSources {
    pub sources: BTreeMap<String, Vec<Arc<dyn RealtimeSource>>>,
    /// What could not be read. The other sources work.
    pub problems: Vec<String>,
}

/// One live data source of a catalogue feed. It reads the user's key when it
/// is asked for data, so that a key can come or change while a server runs.
/// Without its key it fails with the name of the feed and the page to get one.
struct CatalogSource {
    feed: Arc<CatalogFeed>,
    /// Number in `feed.realtime`.
    index: usize,
    credentials: Option<Credentials>,
    credentials_path: PathBuf,
    transport: Arc<dyn HttpTransport>,
}

impl RealtimeSource for CatalogSource {
    fn fetch(&self, known: &Conditional) -> Result<SourceResponse> {
        let loaded;
        let credentials = match &self.credentials {
            Some(credentials) => credentials,
            None => {
                loaded = Credentials::load(&self.credentials_path)?;
                &loaded
            }
        };
        let endpoint = &self.feed.realtime[self.index].endpoint;
        let (ready, secrets) = ready_request(credentials, &self.feed, endpoint)?;
        HttpSource::of_request(
            host_request(&ready, false),
            secrets,
            ready.public_url,
            HttpSourceLimits::default(),
            Arc::clone(&self.transport),
        )
        .fetch(known)
    }

    fn label(&self) -> String {
        match &self.feed.realtime[self.index].endpoint.url {
            Some(url) => url.clone(),
            None => format!("live data of feed '{}'", self.feed.id),
        }
    }
}

impl FeedStore {
    /// The live data sources of feeds. A feed of the catalogue has those that
    /// the catalogue links to it, unless the user added the same address. An
    /// error when the store has no network.
    pub fn realtime_sources<'a>(
        &self,
        feeds: impl IntoIterator<Item = &'a TransitFeedManifest>,
    ) -> Result<LiveSources> {
        let transport = self.transport.as_ref().context(NoDownload)?;
        let mut live = LiveSources::default();
        let own = NetworkStore::new(self.paths.transit_networks_dir())
            .realtime_sources()
            .unwrap_or_else(|error| {
                live.problems.push(format!("{error:#}"));
                Default::default()
            });
        let mut catalog = None;
        for manifest in feeds {
            let feed_id = &manifest.feed_id;
            let mut sources = Vec::<Arc<dyn RealtimeSource>>::new();
            let configs = own.feeds.get(feed_id).map_or(&[][..], Vec::as_slice);
            for config in configs {
                match HttpSource::new(config, HttpSourceLimits::default(), Arc::clone(transport)) {
                    Ok(source) => sources.push(Arc::new(source)),
                    Err(error) => live.problems.push(format!("feed '{feed_id}': {error:#}")),
                }
            }
            if let Some(origin) = &manifest.origin {
                let catalog = catalog.get_or_insert_with(|| {
                    self.catalog()
                        .map_err(|error| live.problems.push(format!("{error:#}")))
                        .ok()
                });
                let feed = catalog
                    .as_ref()
                    .and_then(|loaded| loaded.catalog.feed(&origin.catalog_id))
                    .map(|feed| Arc::new(feed.clone()));
                for (feed, index) in feed
                    .iter()
                    .flat_map(|feed| (0..feed.realtime.len()).map(move |index| (feed, index)))
                {
                    let source = &feed.realtime[index];
                    let added = configs
                        .iter()
                        .any(|own| Some(&own.url) == source.endpoint.url.as_ref());
                    if source.is_usable() && !added {
                        sources.push(Arc::new(CatalogSource {
                            feed: Arc::clone(feed),
                            index,
                            credentials: self.credentials.clone(),
                            credentials_path: self.credentials_path(),
                            transport: Arc::clone(transport),
                        }));
                    }
                }
            }
            if !sources.is_empty() {
                live.sources.insert(feed_id.clone(), sources);
            }
        }
        Ok(live)
    }
}

/// Whether the catalogue has live data for a feed that NetWeevil can use.
pub fn has_live_data(feed: &CatalogFeed) -> bool {
    feed.realtime.iter().any(|source| source.is_usable())
}
