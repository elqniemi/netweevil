//! What the API and the CLI keep to answer requests with edits.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use anyhow::{Context, Result};
use netweevil_query::PreparedRoutingEngine;
use netweevil_transit::{
    PreparedTransitRouter, StreetTimeEstimator, TransitStop, TransitTransferBuildOptions,
};
use netweevil_transit_network::AddedStopWalks;

use crate::cache::{EditCache, PreparedEdits};
use crate::finder::{NetworkFinder, WayCache};
use crate::request::{ChosenEdit, layers};
use crate::running::PathFinder;
use crate::store::EditStore;
use crate::tracks::TrackNetwork;

/// Sets of routed walks that stay known.
const KNOWN_WALKS: usize = 16;

/// The street dataset of a host.
pub trait StreetHost: Sync {
    fn dataset_id(&self) -> &str;
    /// Names the state of the streets: the dataset, or a changed network of
    /// it. Ways and walks are kept apart by it.
    fn network_key(&self) -> &str {
        self.dataset_id()
    }
    /// The routing engine of a profile.
    fn engine(&self, profile_id: &str) -> Result<Arc<PreparedRoutingEngine>>;
}

struct KnownWalks {
    edits: Weak<PreparedEdits>,
    options: (String, String, u64),
    walks: Option<Arc<AddedStopWalks>>,
}

/// The stored edits of a workspace, with what was prepared for requests.
pub struct EditHost {
    pub store: EditStore,
    cache: EditCache,
    ways: WayCache,
    walks: Mutex<Vec<KnownWalks>>,
    tracks: Mutex<Option<(String, Arc<TrackNetwork>)>>,
    tracks_dir: PathBuf,
}

fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

impl EditHost {
    /// `edits_dir` has the stored edits, `tracks_dir` the track networks of
    /// the datasets.
    pub fn new(edits_dir: impl Into<PathBuf>, tracks_dir: impl Into<PathBuf>) -> Self {
        Self {
            store: EditStore::new(edits_dir),
            cache: EditCache::new(),
            ways: WayCache::default(),
            walks: Mutex::default(),
            tracks: Mutex::default(),
            tracks_dir: tracks_dir.into(),
        }
    }

    pub fn tracks_path(&self, dataset_id: &str) -> PathBuf {
        self.tracks_dir.join(format!("{dataset_id}.bin"))
    }

    /// The tracks of a dataset, which a separate step reads from its OSM file.
    pub fn tracks(&self, dataset_id: &str) -> Result<Arc<TrackNetwork>> {
        let mut tracks = locked(&self.tracks);
        if let Some((known, tracks)) = tracks.as_ref()
            && known == dataset_id
        {
            return Ok(Arc::clone(tracks));
        }
        let network = TrackNetwork::read(&self.tracks_path(dataset_id)).with_context(|| {
            format!(
                "dataset '{dataset_id}' has no track network; build it with `netweevil transit edit tracks {dataset_id}`"
            )
        })?;
        let network = Arc::new(network);
        *tracks = Some((dataset_id.to_owned(), Arc::clone(&network)));
        Ok(network)
    }

    /// Writes the track network of a dataset.
    pub fn write_tracks(&self, dataset_id: &str, network: &TrackNetwork) -> Result<PathBuf> {
        let path = self.tracks_path(dataset_id);
        network.write(&path)?;
        *locked(&self.tracks) = None;
        self.ways.clear();
        self.cache.clear();
        Ok(path)
    }

    /// Runs `job` with a finder on the dataset of the host.
    pub fn with_finder<T>(
        &self,
        streets: Option<&dyn StreetHost>,
        job: impl FnOnce(Option<&dyn PathFinder>) -> T,
    ) -> T {
        let Some(host) = streets else {
            return job(None);
        };
        let finder = NetworkFinder {
            dataset_id: host.network_key(),
            streets: &|profile_id| host.engine(profile_id),
            tracks: &|| self.tracks(host.dataset_id()),
            known: &self.ways,
        };
        job(Some(&finder))
    }

    /// The overlays of a stack of edits, from the cache when it has them.
    pub fn prepare(
        &self,
        edits: &[ChosenEdit],
        routers: &[Arc<PreparedTransitRouter>],
        streets: Option<&dyn StreetHost>,
    ) -> Result<Arc<PreparedEdits>> {
        let dataset_id = streets.map_or("", |host| host.network_key());
        self.with_finder(streets, |finder| {
            self.cache
                .prepare(&layers(edits), routers, dataset_id, finder)
        })
    }

    /// Applies a stack of edits for a report or an export.
    pub fn apply(
        &self,
        edits: &[ChosenEdit],
        routers: &[Arc<PreparedTransitRouter>],
        streets: Option<&dyn StreetHost>,
    ) -> Result<crate::EditedFeeds> {
        self.with_finder(streets, |finder| {
            self.cache.apply(&layers(edits), routers, finder)
        })
    }

    /// The routed walks of added stops, for requests with a transfer profile.
    /// `estimator` is called when they are not known yet.
    pub fn walks<E: StreetTimeEstimator>(
        &self,
        edits: &Arc<PreparedEdits>,
        options: &TransitTransferBuildOptions,
        estimator: impl FnOnce(&[TransitStop]) -> Result<E>,
    ) -> Result<Option<Arc<AddedStopWalks>>> {
        let key = (
            options.dataset_id.clone(),
            options.profile_id.clone(),
            options.max_transfer_distance_m.to_bits(),
        );
        {
            let mut walks = locked(&self.walks);
            walks.retain(|known| known.edits.strong_count() > 0);
            let known = walks.iter().find(|known| {
                std::ptr::eq(known.edits.as_ptr(), Arc::as_ptr(edits)) && known.options == key
            });
            if let Some(known) = known {
                return Ok(known.walks.clone());
            }
        }
        let feeds = edits
            .feeds
            .iter()
            .map(|feed| (Arc::clone(&feed.router), feed.overlay.clone()))
            .collect::<Vec<_>>();
        let walks = AddedStopWalks::build(&feeds, options, estimator)?.map(Arc::new);
        let mut known = locked(&self.walks);
        if known.len() >= KNOWN_WALKS {
            known.remove(0);
        }
        known.push(KnownWalks {
            edits: Arc::downgrade(edits),
            options: key,
            walks: walks.clone(),
        });
        Ok(walks)
    }
}
