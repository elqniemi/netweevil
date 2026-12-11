//! Several feeds in one request, and live data of the loaded feeds.
//!
//! [`TransitHost`] belongs to the workspace: it joins the loaded feeds, keeps
//! the links between them and their live data, and follows the feeds when they
//! are loaded, replaced or removed. With `api serve --transit-realtime` a
//! worker polls the sources. Requests take the snapshot that is there and
//! never wait for a source.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, OnceLock, RwLock, Weak};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use axum::Json;
use axum::extract::{Path, State};
use netweevil_feeds::CatalogReference;
use netweevil_feedstore::{FeedStore, stored_region_feeds};
use netweevil_persist::WorkspacePaths;
use netweevil_query::PreparedRoutingEngine;
use netweevil_transit::{
    PreparedTransitRouter, TransitModeOptions, TransitNamedCredit, TransitRealtimeMode,
    TransitStop, TransitTransferBuildOptions,
};
use netweevil_transit_edits::{
    ChosenEdit, EditBrief, EditHost, StreetHost, UnknownEdit, unchosen_feeds,
};
use netweevil_transit_network::realtime::{DEFAULT_MAX_AGE_S, LiveData, LiveFeedStatus};
use netweevil_transit_network::{
    EditUse, FeedOverlay, FeedSelection, FeedSet, LinkCorrections, LiveFeed, NetworkFeed,
    NetworkOptions, NetworkStore, NetworkView, RealtimeUnavailable, StopLink, TransitNetworks,
    is_catalog_reference,
};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;
use tracing::{info, warn};

use crate::dto::TransitExecutionContext;
use crate::error::ApiError;
use crate::state::{
    ApiState, LoadedTransitFeed, ServiceRuntime, Workspace, execute_on_routing_worker,
};
use crate::transit::TransferWalkEstimator;
use crate::transit_catalog::unknown_feed;

pub(crate) struct TransitHost {
    networks: TransitNetworks,
    live: LiveData,
    pub(crate) store: NetworkStore,
    /// The sources of live data, and the transport to them.
    feeds: FeedStore,
    /// Time between two requests to a source. Absent while nothing polls.
    interval: OnceLock<Duration>,
    /// The routers that the links and the live data were last set for.
    known: Mutex<HashMap<String, Weak<PreparedTransitRouter>>>,
    /// Link tables that are there and cannot be used.
    link_problems: RwLock<Vec<String>>,
    pub(crate) edits: EditHost,
}

fn now_unix_s() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

impl TransitHost {
    pub(crate) fn new(paths: &WorkspacePaths) -> Self {
        Self {
            networks: TransitNetworks::new(),
            live: LiveData::new(DEFAULT_MAX_AGE_S),
            store: NetworkStore::new(paths.transit_networks_dir()),
            feeds: FeedStore::online(paths),
            interval: OnceLock::new(),
            known: Mutex::default(),
            link_problems: RwLock::default(),
            edits: EditHost::new(paths.transit_edits_dir(), paths.track_bundles_dir()),
        }
    }

    /// Takes over the loaded feeds. Called after each change of them; the
    /// feeds that stayed keep their links and live data.
    pub(crate) fn follow(&self, runtime: Option<&ServiceRuntime>) {
        let feeds = runtime
            .map(ServiceRuntime::transit_feeds)
            .unwrap_or_default();
        let routers = feeds
            .iter()
            .filter_map(|feed| {
                let router = feed.router.connections("joined feeds").ok()?;
                Some((feed.manifest.feed_id.clone(), Arc::clone(router)))
            })
            .collect::<BTreeMap<_, _>>();
        let changed = {
            let mut known = self.known.lock().unwrap_or_else(|e| e.into_inner());
            let changed = known
                .iter()
                .filter(|(feed_id, before)| {
                    routers
                        .get(*feed_id)
                        .is_none_or(|router| !std::ptr::eq(before.as_ptr(), Arc::as_ptr(router)))
                })
                .map(|(feed_id, _)| feed_id.clone())
                .collect::<Vec<_>>();
            *known = routers
                .iter()
                .map(|(feed_id, router)| (feed_id.clone(), Arc::downgrade(router)))
                .collect();
            changed
        };
        for feed_id in &changed {
            self.networks.forget_feed(feed_id);
        }
        if let Some(runtime) = runtime {
            self.load_links(runtime, &feeds);
        }
        if self.interval.get().is_some() {
            self.load_sources(&feeds);
            let now_unix_s = now_unix_s();
            for feed_id in &changed {
                if let Some(router) = routers.get(feed_id) {
                    self.live.publish(router, now_unix_s);
                }
            }
        }
    }

    /// Reads the corrections and the link tables of the loaded dataset. What
    /// cannot be used is reported, and requests go on without it.
    fn load_links(&self, runtime: &ServiceRuntime, feeds: &[Arc<LoadedTransitFeed>]) {
        let mut problems = Vec::new();
        let corrections = self.store.corrections().unwrap_or_else(|error| {
            problems.push(format!("{error:#}"));
            LinkCorrections::default()
        });
        let entries = self.store.link_tables().unwrap_or_else(|error| {
            problems.push(format!("{error:#}"));
            Vec::new()
        });
        let imported_at = |feed_id: &str| {
            feeds
                .iter()
                .find(|feed| feed.manifest.feed_id == feed_id)
                .map(|feed| feed.manifest.imported_at.clone())
        };
        let mut tables = Vec::new();
        for entry in entries {
            let loaded = entry.dataset_id == runtime.active.dataset_id
                && entry
                    .feeds
                    .iter()
                    .all(|feed| imported_at(&feed.feed_id).is_some());
            if !loaded {
                continue;
            }
            let name = format!(
                "link table of feeds '{}' and '{}' for profile '{}'",
                entry.feeds[0].feed_id, entry.feeds[1].feed_id, entry.profile_id
            );
            let same_profile = runtime
                .profiles
                .get(&entry.profile_id)
                .is_none_or(|profile| {
                    serde_json::to_value(&profile.document)
                        .is_ok_and(|document| document == entry.profile)
                });
            if !same_profile || !entry.is_current(imported_at) {
                problems.push(format!(
                    "the {name} is older than a feed or the profile; build it again"
                ));
                continue;
            }
            match self.store.read_link_table(&entry) {
                Ok(table) => tables.push(table),
                Err(error) => problems.push(format!("the {name} cannot be read: {error:#}")),
            }
        }
        for problem in &problems {
            warn!(%problem, "link between feeds left out");
        }
        *self
            .link_problems
            .write()
            .unwrap_or_else(|e| e.into_inner()) = problems;
        self.networks.set_links(corrections, tables);
    }

    /// Sets the sources of the loaded feeds: those of the feed catalogue and
    /// those that the user added.
    fn load_sources(&self, feeds: &[Arc<LoadedTransitFeed>]) {
        let manifests = feeds
            .iter()
            .filter(|feed| feed.router.connections("realtime").is_ok())
            .map(|feed| &feed.manifest);
        match self.feeds.realtime_sources(manifests) {
            Ok(live) => {
                for problem in live.problems {
                    warn!(%problem, "realtime source left out");
                }
                self.live.set_sources(live.sources);
            }
            Err(error) => warn!(error = %format!("{error:#}"), "no realtime sources"),
        }
    }

    fn live_feed(
        &self,
        router: &Arc<PreparedTransitRouter>,
        edits: Option<&Arc<FeedOverlay>>,
    ) -> LiveFeed {
        if self.interval.get().is_none() {
            #[cfg(target_family = "wasm")]
            let reason = "live data is off; turn it on under Live data in the page";
            #[cfg(not(target_family = "wasm"))]
            let reason = "the server does not get live data; start it with --transit-realtime";
            return LiveFeed::Missing(reason.to_owned());
        }
        self.live.live_feed(router, edits, now_unix_s())
    }
}

/// Starts to poll the realtime sources of the loaded feeds. The worker ends
/// with the workspace. Each request to a source has a thread of its own, so
/// that a slow one holds up nothing else.
#[cfg(not(target_family = "wasm"))]
pub(crate) fn start_polling(workspace: &Arc<Workspace>, interval: Duration) {
    let Some(interval) = enable_live_data(workspace, interval) else {
        return;
    };
    let feed_ids = workspace.transit.live.feed_ids();
    if feed_ids.is_empty() {
        warn!(
            "--transit-realtime is on, but no loaded feed has a realtime source; add one with `netweevil transit realtime add`"
        );
    } else {
        info!(feeds = ?feed_ids, interval_s = interval.as_secs(), "polling realtime sources");
    }
    let workspace = Arc::downgrade(workspace);
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        loop {
            tick.tick().await;
            let Some(workspace) = workspace.upgrade() else {
                return;
            };
            for (feed_id, index) in workspace.transit.live.due(now_unix_s()) {
                let workspace = Arc::clone(&workspace);
                std::thread::spawn(move || poll(&workspace, &feed_id, index, interval));
            }
        }
    });
}

/// Turns on live data and reads the sources of the loaded feeds. `None` when
/// it was on already. The caller polls.
pub(crate) fn enable_live_data(workspace: &Workspace, interval: Duration) -> Option<Duration> {
    let interval = interval.max(netweevil_transit_network::realtime::MIN_POLL_INTERVAL);
    workspace.transit.interval.set(interval).ok()?;
    workspace.transit_feeds_changed();
    Some(interval)
}

impl TransitHost {
    pub(crate) fn live_data(&self) -> &LiveData {
        &self.live
    }

    pub(crate) fn live_interval(&self) -> Option<Duration> {
        self.interval.get().copied()
    }
}

pub(crate) fn poll(workspace: &Workspace, feed_id: &str, index: usize, interval: Duration) {
    let live = &workspace.transit.live;
    let feed = workspace
        .runtime()
        .and_then(|runtime| runtime.transit_feed(feed_id));
    let router = feed
        .as_ref()
        .and_then(|feed| feed.router.connections("realtime").ok());
    let Some(router) = router else {
        live.release(feed_id, index);
        return;
    };
    if let Err(error) = live.poll(feed_id, index, router, interval, &now_unix_s) {
        warn!(feed_id, error = %format!("{error:#}"), "realtime source failed");
    }
}

/// The feeds of a request: one scheduled feed, which needs no more than its
/// own router, or a network.
pub(crate) enum RequestFeeds {
    One(Arc<LoadedTransitFeed>),
    Network(NetworkRequest),
}

pub(crate) struct NetworkRequest {
    feeds: Vec<NetworkFeed>,
    options: NetworkOptions,
    workspace: Arc<Workspace>,
    credits: Vec<TransitNamedCredit>,
    /// The edits on top of the feeds, with the dataset that they can use.
    edits: Option<(Vec<ChosenEdit>, Arc<ServiceRuntime>)>,
}

impl NetworkRequest {
    /// Who to credit for each feed that came from the feed catalogue.
    pub(crate) fn take_credits(&mut self) -> Vec<TransitNamedCredit> {
        std::mem::take(&mut self.credits)
    }

    /// The scheduled feeds and the edits, for a job that is not a search.
    pub(crate) fn into_edits(self) -> (Vec<Arc<PreparedTransitRouter>>, Vec<ChosenEdit>) {
        let routers = self.feeds.into_iter().map(|feed| feed.router).collect();
        (routers, self.edits.map_or(Vec::new(), |(edits, _)| edits))
    }

    /// Joins the feeds. Takes a moment for feeds that were not joined before,
    /// so it runs on a routing worker. Edits that were not used before are
    /// prepared here too.
    pub(crate) fn view(
        mut self,
        modes: &TransitModeOptions,
    ) -> Result<(NetworkView, Option<EditBrief>)> {
        let transit = &self.workspace.transit;
        let Some((edits, runtime)) = self.edits.take() else {
            let view = transit.networks.view(self.feeds, &self.options)?;
            return Ok((view, None));
        };
        let routers = self.feeds.iter().map(|feed| Arc::clone(&feed.router));
        let edits = transit
            .edits
            .prepare(&edits, &routers.collect::<Vec<_>>(), Some(&*runtime))
            // The place in the document and the cause are in the chain.
            .map_err(|error| anyhow::anyhow!("{error:#}"))?;
        for (feed, edited) in self.feeds.iter_mut().zip(&edits.feeds) {
            let Some(overlay) = &edited.overlay else {
                continue;
            };
            feed.edits = Some(Arc::clone(overlay));
            if self.options.realtime != TransitRealtimeMode::Off {
                feed.live = transit.live_feed(&feed.router, Some(overlay));
            }
        }
        let mut brief = edits.brief.clone();
        let mut walks = None;
        if let Some(profile_id) = &modes.transfer_profile_id {
            match runtime.profiles.get(profile_id) {
                Some(profile) => {
                    let options = TransitTransferBuildOptions {
                        dataset_id: StreetHost::network_key(&*runtime).to_owned(),
                        profile_id: profile_id.clone(),
                        max_transfer_distance_m: modes.max_transfer_distance_m,
                        ..TransitTransferBuildOptions::default()
                    };
                    let engine = Arc::clone(&profile.engine);
                    walks = transit.edits.walks(&edits, &options, |_| {
                        Ok(TransferWalkEstimator::new(profile_id, engine))
                    })?;
                    brief.report_walks(Ok(walks.as_deref()));
                }
                None => brief.report_walks(Err(format!("profile '{profile_id}' is not loaded"))),
            }
        }
        let view = transit
            .networks
            .view_with_walks(self.feeds, &self.options, walks)?;
        Ok((view.with_notes(brief.notes()), Some(brief)))
    }
}

/// The loaded feeds of a catalogue reference. A reference without any stays
/// as it is, and the caller reports it.
fn expand_reference(runtime: &ServiceRuntime, name: &str) -> Vec<String> {
    let feeds = match CatalogReference::parse(name) {
        None | Some(CatalogReference::Feed(_)) => runtime
            .transit_feed(name)
            .map(|feed| feed.manifest.feed_id.clone())
            .into_iter()
            .collect(),
        Some(CatalogReference::Region(region)) => {
            let loaded = runtime.transit_feeds();
            stored_region_feeds(loaded.iter().map(|feed| &feed.manifest), &region)
                .into_iter()
                .map(|manifest| manifest.feed_id.clone())
                .collect::<Vec<_>>()
        }
    };
    if feeds.is_empty() {
        vec![name.trim().to_owned()]
    } else {
        feeds
    }
}

/// The usable feeds of the regions (`catalog:<region>`) of a request that the
/// server does not have. A request without a region does nothing here.
pub(crate) async fn feeds_not_loaded(
    state: &ApiState,
    runtime: &Arc<ServiceRuntime>,
    selection: &FeedSelection,
) -> Result<Vec<String>, ApiError> {
    let transit = &state.workspace.transit;
    let store = &transit.store;
    let edits = choose_edits(transit, &selection.edits)?;
    let of_edit = unchosen_feeds(selection, &edits);
    let selection = of_edit.as_ref().unwrap_or(selection);
    let names = selection
        .names(|set| store.feeds_of_set(set))
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let regions = names
        .iter()
        .filter_map(|name| match CatalogReference::parse(name) {
            Some(CatalogReference::Region(region)) => Some(region),
            _ => None,
        })
        .collect::<Vec<_>>();
    if regions.is_empty() {
        return Ok(Vec::new());
    }
    let runtime = Arc::clone(runtime);
    crate::transit_catalog::with_catalog(&state.workspace, move |_, loaded| {
        let mut missing = Vec::new();
        for region in &regions {
            let feeds = loaded
                .catalog
                .region_feeds(region, false)
                .map_err(|error| ApiError::bad_request(error.to_string()))?;
            for feed in feeds {
                if runtime
                    .transit_feed(&format!("catalog:{}", feed.id))
                    .is_none()
                {
                    missing.push(feed.id.clone());
                }
            }
        }
        Ok(missing)
    })
    .await
}

/// Reads the edits that a request names.
pub(crate) fn choose_edits(
    transit: &TransitHost,
    uses: &[EditUse],
) -> Result<Vec<ChosenEdit>, ApiError> {
    if uses.is_empty() {
        return Ok(Vec::new());
    }
    transit.edits.store.choose(uses).map_err(edit_error)
}

/// 404 for an edit that is not stored, 400 for what is wrong with a document.
pub(crate) fn edit_error(error: anyhow::Error) -> ApiError {
    if error.is::<UnknownEdit>() {
        ApiError::not_found(format!("{error:#}"))
    } else {
        ApiError::bad_request(format!("{error:#}"))
    }
}

impl StreetHost for ServiceRuntime {
    fn dataset_id(&self) -> &str {
        &self.active.dataset_id
    }

    fn network_key(&self) -> &str {
        match &self.scenario {
            Some(network) => &network.host_id,
            None => &self.active.dataset_id,
        }
    }

    fn engine(&self, profile_id: &str) -> Result<Arc<PreparedRoutingEngine>> {
        let profile = self.profiles.get(profile_id);
        profile
            .map(|profile| Arc::clone(&profile.engine))
            .with_context(|| format!("profile '{profile_id}' is not loaded"))
    }
}

pub(crate) fn request_feeds(
    state: &ApiState,
    runtime: &ServiceRuntime,
    selection: &FeedSelection,
) -> Result<RequestFeeds, ApiError> {
    let transit = &state.workspace.transit;
    let edits = choose_edits(transit, &selection.edits)?;
    let of_edit = unchosen_feeds(selection, &edits);
    let selection = of_edit.as_ref().unwrap_or(selection);
    let feed_ids = selection
        .resolve(
            |set| transit.store.feeds_of_set(set),
            |name| Ok(expand_reference(runtime, name)),
        )
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let feeds = feed_ids
        .iter()
        .map(|feed_id| {
            runtime
                .transit_feed(feed_id)
                .ok_or_else(|| unknown_feed(feed_id))
        })
        .collect::<Result<Vec<_>, _>>()?;
    if selection.is_plain(&feed_ids) {
        let feed = feeds.into_iter().next().expect("one feed was named");
        return Ok(RequestFeeds::One(feed));
    }
    let feature = if feeds.len() > 1 {
        "a request over several feeds"
    } else if !edits.is_empty() {
        "timetable edits"
    } else {
        "`realtime`"
    };
    let mut options = NetworkOptions::new(now_unix_s());
    options.realtime = selection.realtime();
    options.duplicates = selection.duplicates.unwrap_or_default();
    options.max_age_s = transit.live.max_age_s();
    let credits = feeds
        .iter()
        .filter_map(|feed| feed.manifest.named_credit())
        .collect();
    let feeds = feeds
        .iter()
        .map(|feed| {
            let router = feed
                .router
                .connections(feature)
                .map_err(|error| ApiError::bad_request(error.to_string()))?;
            let mut network_feed = NetworkFeed::scheduled(Arc::clone(router));
            if options.realtime != TransitRealtimeMode::Off {
                network_feed.live = transit.live_feed(router, None);
            }
            Ok(network_feed)
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(RequestFeeds::Network(NetworkRequest {
        feeds,
        options,
        workspace: Arc::clone(&state.workspace),
        credits,
        edits: match edits.is_empty() {
            true => None,
            false => Some((edits, state.runtime()?)),
        },
    }))
}

/// 503 when a request requires live data that is not there.
pub(crate) fn unavailable(error: &anyhow::Error) -> Option<ApiError> {
    error
        .downcast_ref::<RealtimeUnavailable>()
        .map(|error| ApiError::unavailable(error.to_string()))
}

/// The service block of a response over a network: what the manifest of the
/// feed tells for one feed.
pub(crate) fn network_context(
    view: &NetworkView,
    route_engine: &str,
    mut credits: Vec<TransitNamedCredit>,
    edits: Option<EditBrief>,
) -> TransitExecutionContext {
    let network = view.network();
    let ids = network
        .feeds()
        .map(|bundle| bundle.feed_id.clone())
        .collect::<Vec<_>>();
    let first = network
        .feeds()
        .min_by_key(|bundle| bundle.time_origin_unix_s);
    let start = network
        .feeds()
        .filter_map(|bundle| bundle.service_dates.first())
        .min();
    let dates = network
        .feeds()
        .flat_map(|bundle| &bundle.service_dates)
        .collect::<std::collections::BTreeSet<_>>();
    // One feed has the field that it has without live data.
    let credit = (ids.len() == 1)
        .then(|| credits.pop())
        .flatten()
        .map(|named| named.credit);
    TransitExecutionContext {
        feed_id: ids.join(","),
        feed_ids: if ids.len() > 1 { ids } else { Vec::new() },
        service_start_date: start.cloned().unwrap_or_default(),
        service_days: dates.len() as u32,
        agency_timezone: first.map_or_else(String::new, |bundle| bundle.agency_timezone.clone()),
        time_origin_unix_s: network.time_origin_unix_s(),
        route_engine: route_engine.to_owned(),
        walking_geometry: String::new(),
        transfer_profile_id: None,
        pedestrian_profile_id: None,
        access_profile_id: None,
        egress_profile_id: None,
        credit,
        credits,
        feeds_not_loaded: Vec::new(),
        edits,
    }
}

/// Finds a stop of a result by the feed id, if the result names feeds, and
/// the stop id.
pub(crate) type FindStop<'a> = &'a dyn Fn(Option<&str>, &str) -> Option<&'a TransitStop>;

#[derive(Serialize)]
pub(crate) struct RealtimeStatusResponse {
    /// The server polls sources (`api serve --transit-realtime`).
    polling: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    interval_s: Option<u64>,
    max_age_s: i64,
    feeds: Vec<LiveFeedStatus>,
}

/// `GET /v1/transit-realtime`: the state of each realtime source.
pub(crate) async fn realtime_status(State(state): State<ApiState>) -> Json<RealtimeStatusResponse> {
    let transit = &state.workspace.transit;
    Json(RealtimeStatusResponse {
        polling: transit.interval.get().is_some(),
        interval_s: transit.interval.get().map(Duration::as_secs),
        max_age_s: transit.live.max_age_s(),
        feeds: transit.live.status(now_unix_s()),
    })
}

#[derive(Serialize)]
pub(crate) struct FeedSetsResponse {
    feed_sets: BTreeMap<String, FeedSet>,
}

fn internal(error: anyhow::Error) -> ApiError {
    ApiError::internal(format!("{error:#}"))
}

/// `GET /v1/transit-feed-sets`
pub(crate) async fn list_feed_sets(
    State(state): State<ApiState>,
) -> Result<Json<FeedSetsResponse>, ApiError> {
    let feed_sets = state
        .workspace
        .transit
        .store
        .feed_sets()
        .map_err(internal)?;
    Ok(Json(FeedSetsResponse { feed_sets }))
}

/// `PUT /v1/transit-feed-sets/{set_id}`
pub(crate) async fn put_feed_set(
    State(state): State<ApiState>,
    Path(set_id): Path<String>,
    Json(set): Json<FeedSet>,
) -> Result<Json<FeedSet>, ApiError> {
    let references = set
        .feed_ids
        .iter()
        .filter_map(|name| CatalogReference::parse(name))
        .collect::<Vec<_>>();
    if !references.is_empty() {
        crate::transit_catalog::with_catalog(&state.workspace, move |workspace, loaded| {
            let store = FeedStore::offline(&workspace.paths);
            for reference in &references {
                store
                    .feeds_of(&loaded.catalog, reference, true)
                    .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
            }
            Ok(())
        })
        .await?;
    }
    for feed_id in &set.feed_ids {
        if is_catalog_reference(feed_id) {
            continue;
        }
        let manifest = state
            .workspace
            .paths
            .transit_feeds_dir
            .join(format!("{feed_id}.json"));
        if !crate::workspace::is_identifier(feed_id) || !manifest.exists() {
            return Err(ApiError::bad_request(format!(
                "transit feed '{feed_id}' does not exist; import it first"
            )));
        }
    }
    state
        .workspace
        .transit
        .store
        .put_feed_set(&set_id, set.clone())
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(Json(set))
}

/// `DELETE /v1/transit-feed-sets/{set_id}`
pub(crate) async fn delete_feed_set(
    State(state): State<ApiState>,
    Path(set_id): Path<String>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let store = &state.workspace.transit.store;
    if store.remove_feed_set(&set_id).map_err(internal)? {
        Ok(Json(serde_json::json!({ "deleted": true })))
    } else {
        Err(ApiError::not_found(format!("unknown feed set '{set_id}'")))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct StopLinksRequest {
    #[serde(default)]
    feed_ids: Vec<String>,
    #[serde(default)]
    feed_set: Option<String>,
    #[serde(default)]
    max_transfer_distance_m: Option<f64>,
    #[serde(default)]
    transfer_profile_id: Option<String>,
    #[serde(default)]
    walk_speed_kph: Option<f64>,
    #[serde(default = "default_link_limit")]
    limit: usize,
}

fn default_link_limit() -> usize {
    1000
}

#[derive(Serialize)]
pub(crate) struct StopLinksResponse {
    feed_ids: Vec<String>,
    /// Links of the network; `links` holds at most `limit` of them.
    link_count: usize,
    links: Vec<StopLink>,
    diagnostics: Vec<String>,
}

/// `POST /v1/transit-links`: the transfers between stops of different feeds,
/// with the reason for each.
pub(crate) async fn stop_links(
    State(state): State<ApiState>,
    Json(payload): Json<StopLinksRequest>,
) -> Result<Json<StopLinksResponse>, ApiError> {
    let runtime = state.runtime()?;
    let mut modes = TransitModeOptions {
        transfer_profile_id: payload.transfer_profile_id,
        ..TransitModeOptions::default()
    };
    if let Some(distance_m) = payload.max_transfer_distance_m {
        modes.max_transfer_distance_m = distance_m;
    }
    if let Some(speed_kph) = payload.walk_speed_kph {
        modes.walk_speed_kph = speed_kph;
    }
    let selection = FeedSelection {
        feed_ids: payload.feed_ids,
        feed_set: payload.feed_set,
        ..FeedSelection::default()
    };
    let feeds = match request_feeds(&state, &runtime, &selection)? {
        RequestFeeds::Network(feeds) => feeds,
        RequestFeeds::One(_) => {
            return Err(ApiError::bad_request("links need at least two feeds"));
        }
    };
    let workspace = Arc::clone(&state.workspace);
    execute_on_routing_worker(&runtime, move || {
        let valid = |value: f64| value.is_finite() && value > 0.0;
        ensure!(
            valid(modes.max_transfer_distance_m) && valid(modes.walk_speed_kph),
            "max_transfer_distance_m and walk_speed_kph need numbers above 0"
        );
        let (view, _) = feeds.view(&modes)?;
        let (mut links, mut diagnostics) = view.stop_links(&modes)?;
        let problems = workspace.transit.link_problems.read();
        diagnostics.extend(problems.unwrap_or_else(|e| e.into_inner()).iter().cloned());
        let link_count = links.len();
        links.truncate(payload.limit);
        Ok(StopLinksResponse {
            feed_ids: view
                .network()
                .feeds()
                .map(|bundle| bundle.feed_id.clone())
                .collect(),
            link_count,
            links,
            diagnostics,
        })
    })
    .await
    .map(Json)
    .map_err(ApiError::from_execution_error)
}

/// `GET /v1/transit-links/corrections`
pub(crate) async fn get_link_corrections(
    State(state): State<ApiState>,
) -> Result<Json<LinkCorrections>, ApiError> {
    let corrections = state.workspace.transit.store.corrections();
    corrections.map(Json).map_err(internal)
}

/// `PUT /v1/transit-links/corrections`: replaces the corrections. Requests
/// use them from then on.
pub(crate) async fn put_link_corrections(
    State(state): State<ApiState>,
    Json(corrections): Json<LinkCorrections>,
) -> Result<Json<LinkCorrections>, ApiError> {
    corrections
        .validate()
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    let workspace = Arc::clone(&state.workspace);
    crate::rt::spawn_blocking(move || {
        workspace.transit.store.write_corrections(&corrections)?;
        workspace.transit_feeds_changed();
        Ok(corrections)
    })
    .await
    .map_err(|error| ApiError::internal(error.to_string()))?
    .map(Json)
    .map_err(internal)
}

#[cfg(test)]
mod tests;
