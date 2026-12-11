//! The street network of a scenario as a [`ServiceRuntime`], and the cache
//! of recent ones.
//!
//! A derived runtime shares everything with the loaded one that the scenario
//! does not change. Its profile engines are made when a request first needs
//! them. It holds no pointer to the loaded runtime, which owns the cache.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use netweevil_ingest::network_edit::GroundHeights;
use netweevil_persist::manifest::DatasetManifest;
use netweevil_profile::ProfileDocument;
use netweevil_query::{PreparedRoutingEngine, TrafficChanges, TrafficRouter, TrafficService};
use netweevil_scenario::{ChangeKind, ScenarioError, StreetChanges, StreetContext, StreetState};
use serde_json::Value;
use tokio::sync::OnceCell;
use tracing::info;

use crate::dynamic_profiles::{compile_on, merge_overrides, parse_document};
use crate::error::ApiError;
use crate::state::{
    LoadedProfile, LoadedTransitFeed, ProfileEngine, ServiceRuntime, load_edge_names,
};
use netweevil_transit::reroute_transfers_near;
use netweevil_transit_patterns::TransitFeedRouter;

/// What a scenario changes about the streets, shared by its engines.
pub(crate) struct ScenarioNetwork {
    pub(crate) street: StreetState,
    /// Street names of the dataset, when they were read.
    pub(crate) dataset_names: Arc<OnceLock<Arc<netweevil_core::EdgeNameBundle>>>,
    /// The service of another traffic set.
    traffic: Option<Arc<TrafficService>>,
    /// Traffic routers on the engines of this network, by profile.
    routers: Mutex<BTreeMap<String, Arc<TrafficRouter>>>,
    /// Names the street state for caches of ways and walks:
    /// `<dataset>#scenario-<key>`.
    pub(crate) host_id: String,
    /// Feeds with their routed transfers on this network, by feed id, with
    /// the loaded feed they were made of.
    feeds: Mutex<BTreeMap<String, (Weak<LoadedTransitFeed>, Arc<LoadedTransitFeed>)>>,
}

/// Fastest walk that a routed transfer can have: a stop whose longest walk
/// cannot reach a changed street at this speed keeps its transfers.
const MAX_WALK_SPEED_MPS: f64 = 2.0;

impl ScenarioNetwork {
    /// `feed` on this network. Its routed transfer tables are routed again
    /// for the stops near a changed street, once per network; the feed stays
    /// as it is when nothing is near or the routing fails.
    pub(crate) fn transit_feed(
        &self,
        runtime: &ServiceRuntime,
        feed: Arc<LoadedTransitFeed>,
    ) -> Arc<LoadedTransitFeed> {
        if feed.router.transfer_profile_ids().is_empty() {
            return feed;
        }
        let feed_id = feed.manifest.feed_id.clone();
        let mut feeds = self.feeds.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((base, made)) = feeds.get(&feed_id)
            && std::ptr::eq(base.as_ptr(), Arc::as_ptr(&feed))
        {
            return Arc::clone(made);
        }
        let started = Instant::now();
        let made = match self.reroute(runtime, &feed) {
            Ok(Some((router, origins))) => {
                info!(
                    feed_id,
                    origins,
                    ms = started.elapsed().as_millis() as u64,
                    "routed the transfers near the changed streets again"
                );
                Arc::new(feed.with_router(router))
            }
            Ok(None) => Arc::clone(&feed),
            Err(error) => {
                tracing::warn!(feed_id, "transfers of the scenario: {error:#}");
                Arc::clone(&feed)
            }
        };
        feeds.insert(feed_id, (Arc::downgrade(&feed), Arc::clone(&made)));
        made
    }

    /// The router with every transfer table of `feed` routed again near the
    /// changed edges, and the number of stops that were.
    fn reroute(
        &self,
        runtime: &ServiceRuntime,
        feed: &LoadedTransitFeed,
    ) -> Result<Option<(TransitFeedRouter, usize)>> {
        let segments = self.changed_segments();
        if segments.is_empty() {
            return Ok(None);
        }
        let stops = feed.router.stops();
        let mut tables = Vec::new();
        let mut routed = 0;
        for profile_id in feed.router.transfer_profile_ids() {
            let table = feed
                .router
                .transfer_table(profile_id)
                .context("a listed transfer table")?;
            let Some(profile) = runtime.profiles.get(profile_id) else {
                tables.push(table.clone());
                continue;
            };
            let engine = Arc::clone(&profile.engine);
            let estimator = crate::transit::TransferWalkEstimator::new(profile_id, engine);
            match reroute_transfers_near(&stops, table, &estimator, &segments, MAX_WALK_SPEED_MPS)?
            {
                Some((table, origins)) => {
                    routed += origins;
                    tables.push(table);
                }
                None => tables.push(table.clone()),
            }
        }
        if routed == 0 {
            return Ok(None);
        }
        Ok(Some((feed.router.with_transfer_tables(tables)?, routed)))
    }

    /// The pieces of the edges that the changes touch, as they are before
    /// and after.
    fn changed_segments(&self) -> Vec<[[f64; 2]; 2]> {
        let patch = &self.street.patch;
        let mut edges = patch.edges().to_vec();
        edges.extend(patch.adjustments().iter().map(|adjustment| adjustment.edge));
        edges.sort_unstable();
        edges.dedup();
        let mut segments = Vec::new();
        for edge in edges {
            let edge = edge as usize;
            let mut add = |topology: &netweevil_core::TopologyBundle| {
                if edge >= topology.edge_count() {
                    return;
                }
                let points = topology.edge_geometry(edge);
                segments.extend(
                    points
                        .windows(2)
                        .map(|pair| [[pair[0][0], pair[0][1]], [pair[1][0], pair[1][1]]]),
                );
            };
            add(patch.base());
            add(patch.topology());
        }
        segments
    }

    /// The engine of a profile that the dataset has no engine for, with
    /// `acceleration` as the hierarchy of the dataset.
    pub(crate) fn compile(
        &self,
        manifest: &DatasetManifest,
        acceleration: Option<Arc<netweevil_core::DatasetAccelerationBundle>>,
        document: &ProfileDocument,
    ) -> Result<PreparedRoutingEngine> {
        let patch = &self.street.patch;
        if patch.extends_network() {
            // The hierarchy has no states for new edges, so the profile
            // compiles on the dataset and the changes follow.
            let engine = compile_on(patch.base(), manifest, acceleration, document)?;
            return engine.with_network_patch(document, patch);
        }
        let engine = compile_on(patch.topology(), manifest, acceleration, document)?;
        if patch.adjustments().is_empty() {
            return Ok(engine);
        }
        engine.with_network_patch(document, &patch.adjustments_only())
    }

    /// Edges whose attributes, rules or factors the scenario changes,
    /// ascending.
    pub(crate) fn changed_edges(&self) -> Vec<u32> {
        let patch = &self.street.patch;
        let adjusted = patch.adjustments().iter().map(|adjustment| adjustment.edge);
        let mut edges = patch
            .edges()
            .iter()
            .copied()
            .chain(adjusted)
            .collect::<Vec<_>>();
        edges.sort_unstable();
        edges.dedup();
        edges
    }

    /// The router of a profile with the speeds of `loaded`, or of the
    /// traffic set of the scenario, and the changes to them.
    pub(crate) fn traffic_router(
        &self,
        profile_id: &str,
        loaded: &Arc<TrafficRouter>,
        engine: &Arc<PreparedRoutingEngine>,
    ) -> Arc<TrafficRouter> {
        let mut routers = self.routers.lock().unwrap_or_else(|e| e.into_inner());
        let router = routers.entry(profile_id.to_string()).or_insert_with(|| {
            let other = self
                .traffic
                .as_ref()
                .and_then(|service| service.router(profile_id));
            let loaded = other.as_ref().unwrap_or(loaded);
            // A changed profile can differ on every edge.
            let edges = self
                .street
                .profiles
                .is_empty()
                .then(|| self.changed_edges());
            let traffic = &self.street.traffic;
            Arc::new(TrafficRouter::on_scenario(
                loaded,
                Arc::clone(engine),
                TRAFFIC_BUCKETS,
                // Time rules of the scenario change inside a departure bucket.
                self.street.has_time_rules,
                TrafficChanges {
                    overlay: Arc::new(traffic.overlay.clone()),
                    edges: edges.as_deref(),
                    turns_changed: self.street.patch.turns_changed(),
                    ignore_live: traffic.ignore_live,
                },
            ))
        });
        Arc::clone(router)
    }
}

/// Traffic engines that the network of one scenario keeps.
const TRAFFIC_BUCKETS: usize = 2;

/// The engine of one profile on the network of a scenario.
pub(crate) struct ScenarioEngine {
    base: Arc<PreparedRoutingEngine>,
    document: ProfileDocument,
    network: Arc<ScenarioNetwork>,
    /// Set when the scenario changes the profile itself, so that the
    /// profile compiles for the whole network.
    recompiled: Option<(
        DatasetManifest,
        Option<Arc<netweevil_core::DatasetAccelerationBundle>>,
    )>,
    engine: OnceLock<Result<Arc<PreparedRoutingEngine>, String>>,
}

impl ScenarioEngine {
    /// Makes the engine, or returns the one made before. This can take long;
    /// call it on a worker thread.
    pub(crate) fn prepare(&self) -> Result<&Arc<PreparedRoutingEngine>> {
        let made = self.engine.get_or_init(|| {
            let started = Instant::now();
            let engine = self.make().map_err(|error| format!("{error:#}"))?;
            info!(
                profile_id = %self.document.profile.id,
                prepare_ms = started.elapsed().as_secs_f64() * 1000.0,
                report = ?engine.patch_report(),
                "scenario engine prepared"
            );
            Ok(Arc::new(engine))
        });
        match made {
            Ok(engine) => Ok(engine),
            Err(message) => bail!("profile '{}': {message}", self.document.profile.id),
        }
    }

    fn make(&self) -> Result<PreparedRoutingEngine> {
        let patch = &self.network.street.patch;
        match &self.recompiled {
            Some((manifest, acceleration)) => {
                self.network
                    .compile(manifest, acceleration.clone(), &self.document)
            }
            None => self.base.with_network_patch(&self.document, patch),
        }
    }

    /// The prepared engine. Requests prepare their profiles before they run
    /// ([`prepare_profiles`]); a profile that this missed is made here.
    pub(crate) fn ready(&self) -> &Arc<PreparedRoutingEngine> {
        self.prepare()
            .unwrap_or_else(|error| panic!("the engine of the scenario failed: {error:#}"))
    }

    /// Private memory of the engine, when it is made.
    fn bytes(&self) -> u64 {
        let Some(Ok(engine)) = self.engine.get() else {
            return 0;
        };
        match engine.patch_report() {
            Some(report) if self.recompiled.is_none() => report.private_bytes as u64,
            // Metric, search arrays and hierarchy weights of a whole profile.
            _ => engine.topology().edge_count() as u64 * 240,
        }
    }
}

/// Calls `work` with what the evaluation of changes reads beside the
/// network. Street names load on first use, with `named`.
pub(super) fn with_context<T>(
    runtime: &ServiceRuntime,
    named: bool,
    work: impl FnOnce(StreetContext<'_>) -> Result<T, ApiError>,
) -> Result<T, ApiError> {
    let names = named.then(|| load_edge_names(runtime)).transpose()?;
    let dem = runtime.topology.elevation.dem.as_ref();
    let spacing = dem.map(|dem| dem.sample_spacing_m);
    let sampler = match spacing {
        Some(_) => runtime.elevation_sampler().map_err(ApiError::internal)?,
        None => None,
    };
    work(StreetContext {
        names: names.as_ref().map(|names| names.names.as_slice()),
        heights: sampler
            .as_deref()
            .zip(spacing)
            .map(|(sampler, spacing_m)| GroundHeights { sampler, spacing_m }),
    })
}

/// Makes the network of a scenario. The engines follow on first use.
fn derive(runtime: &ServiceRuntime, changes: &StreetChanges) -> Result<ServiceRuntime, ApiError> {
    let edits = changes
        .changes
        .iter()
        .any(|change| matches!(change.kind, ChangeKind::NetworkEdit(_)));
    let named = edits || changes.key.contains("\"names\"");
    let street = with_context(runtime, named, |context| {
        Ok(StreetState::prepare_with(
            &runtime.topology,
            &context,
            changes,
        )?)
    })?;
    let documents = changed_profiles(runtime, &street)?;
    let traffic = street
        .traffic
        .set
        .as_deref()
        .map(|set| runtime.scenarios.traffic_set(runtime, set))
        .transpose()?;
    let network = Arc::new(ScenarioNetwork {
        street,
        dataset_names: Arc::clone(&runtime.edge_names),
        traffic,
        routers: Mutex::default(),
        host_id: format!(
            "{}#scenario-{}",
            runtime.active.dataset_id,
            changes.key_hash()
        ),
        feeds: Mutex::default(),
    });
    let profiles = runtime
        .profiles
        .iter()
        .map(|(id, profile)| {
            let changed = documents.get(id);
            let document = changed.unwrap_or(&profile.document).clone();
            let engine = ScenarioEngine {
                base: Arc::clone(&profile.engine),
                document: document.clone(),
                network: Arc::clone(&network),
                recompiled: changed.map(|_| {
                    (
                        runtime.dataset_manifest.clone(),
                        profile.dataset_acceleration.clone(),
                    )
                }),
                engine: OnceLock::new(),
            };
            let profile = LoadedProfile {
                source_path: profile.source_path.clone(),
                document,
                manifest: profile.manifest.clone(),
                engine: ProfileEngine::Scenario(engine),
                dataset_acceleration: profile.dataset_acceleration.clone(),
            };
            (id.clone(), profile)
        })
        .collect();
    let topology = Arc::clone(network.street.patch.topology());
    runtime
        .derived(topology, profiles, network)
        .map_err(|error| ApiError::internal(format!("{error:#}")))
}

/// The documents of profiles that `profile` changes replace members of.
fn changed_profiles(
    runtime: &ServiceRuntime,
    street: &StreetState,
) -> Result<BTreeMap<String, ProfileDocument>, ApiError> {
    let mut documents = BTreeMap::new();
    for (profile_id, overrides) in &street.profiles {
        let chosen = match profile_id {
            Some(id) if runtime.profiles.contains_key(id) => vec![id.clone()],
            Some(id) => {
                return Err(ScenarioError::invalid(format!(
                    "a 'profile' change names the profile '{id}', which is not loaded"
                ))
                .into());
            }
            None => runtime.profiles.keys().cloned().collect(),
        };
        for id in chosen {
            let current = documents
                .get(&id)
                .unwrap_or(&runtime.profiles[&id].document);
            let mut raw = serde_json::to_value(current)
                .map_err(|error| ApiError::internal(error.to_string()))?;
            merge_overrides(&mut raw, Value::Object(overrides.clone()));
            let document = parse_document(raw)
                .with_context(|| format!("profile '{id}' with the changes of the scenario"))
                .map_err(|error| ScenarioError::invalid(format!("{error:#}")))?;
            documents.insert(id, document);
        }
    }
    Ok(documents)
}

/// Makes the engines of `profile_ids` on this network.
pub(crate) fn prepare_profiles(runtime: &ServiceRuntime, profile_ids: &[String]) -> Result<()> {
    for id in profile_ids {
        if let Some(LoadedProfile {
            engine: ProfileEngine::Scenario(engine),
            ..
        }) = runtime.profiles.get(id)
        {
            engine.prepare()?;
        }
    }
    Ok(())
}

fn network_bytes(runtime: &ServiceRuntime) -> u64 {
    runtime
        .profiles
        .values()
        .map(|profile| match &profile.engine {
            ProfileEngine::Scenario(engine) => engine.bytes(),
            ProfileEngine::Ready(_) => 0,
        })
        .sum()
}

type Slot = Arc<OnceCell<Arc<ServiceRuntime>>>;

/// Networks of recent scenarios, the one used last at the end. Each key has
/// a slot of its own, so only requests for one new scenario wait for each
/// other.
#[derive(Default)]
pub(crate) struct ScenarioCache {
    max_entries: usize,
    max_bytes: u64,
    slots: Mutex<VecDeque<(String, Slot)>>,
    /// Traffic sets that scenarios name, on the loaded engines. Scenarios
    /// share their bucket engines.
    traffic_sets: Mutex<BTreeMap<String, Arc<TrafficService>>>,
}

impl ScenarioCache {
    pub(crate) fn from_env() -> Result<Self> {
        let browser = cfg!(target_family = "wasm");
        let read = |name: &str, default: usize| match std::env::var(name) {
            Ok(value) => value
                .parse::<usize>()
                .ok()
                .filter(|value| *value > 0)
                .with_context(|| format!("{name} must be an integer above 0")),
            Err(_) => Ok(default),
        };
        let max_entries = read(
            "NETWEEVIL_SCENARIO_CACHE_ENTRIES",
            if browser { 3 } else { 16 },
        )?;
        let max_mb = read(
            "NETWEEVIL_SCENARIO_CACHE_MB",
            if browser { 256 } else { 2048 },
        )?;
        Ok(Self {
            max_entries,
            max_bytes: max_mb as u64 * 1024 * 1024,
            slots: Mutex::default(),
            traffic_sets: Mutex::default(),
        })
    }

    /// The speeds of an imported traffic set.
    fn traffic_set(
        &self,
        runtime: &ServiceRuntime,
        traffic_id: &str,
    ) -> Result<Arc<TrafficService>, ApiError> {
        let mut sets = self.traffic_sets.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(service) = sets.get(traffic_id) {
            return Ok(Arc::clone(service));
        }
        let Some(loaded) = &runtime.traffic else {
            return Err(ScenarioError::invalid(format!(
                "the traffic set '{traffic_id}' needs a loaded motor vehicle profile"
            ))
            .into());
        };
        let read = || -> Result<TrafficService> {
            let paths = netweevil_persist::WorkspacePaths::discover(&runtime.workspace_root)?;
            let manifest = netweevil_persist::read_traffic_manifest(&paths, traffic_id)?;
            let bundle = netweevil_persist::read_traffic_bundle(&manifest.bundle.path)?;
            loaded.service.with_historical(&bundle, TRAFFIC_BUCKETS)
        };
        let service = Arc::new(read().map_err(|error| {
            ScenarioError::invalid(format!("traffic set '{traffic_id}': {error:#}"))
        })?);
        sets.insert(traffic_id.to_string(), Arc::clone(&service));
        Ok(service)
    }

    /// The network for `changes`, and whether it was there.
    pub(crate) async fn network(
        &self,
        runtime: &Arc<ServiceRuntime>,
        changes: &StreetChanges,
    ) -> Result<(Arc<ServiceRuntime>, bool), ApiError> {
        let slot = {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            let slot = match slots.iter().position(|(key, _)| *key == changes.key) {
                Some(index) => slots.remove(index).expect("the slot exists"),
                None => (changes.key.clone(), Slot::default()),
            };
            slots.push_back(slot.clone());
            slot.1
        };
        let known = slot.initialized();
        let made = slot
            .get_or_try_init(|| async {
                let (runtime, changes) = (Arc::clone(runtime), changes.clone());
                crate::rt::spawn_blocking(move || derive(&runtime, &changes).map(Arc::new))
                    .await
                    .map_err(|error| ApiError::internal(format!("scenario failed: {error}")))?
            })
            .await;
        if made.is_err() {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            slots.retain(|(_, other)| !Arc::ptr_eq(other, &slot) || other.initialized());
        }
        Ok((Arc::clone(made?), known))
    }

    /// Drops the networks used longest ago until the limits hold. The last
    /// one stays; requests that still use a dropped one keep it.
    pub(crate) fn trim(&self) {
        let mut dropped = Vec::new();
        {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            let bytes = |slot: &Slot| slot.get().map_or(0, |runtime| network_bytes(runtime));
            let mut total = slots.iter().map(|(_, slot)| bytes(slot)).sum::<u64>();
            while slots.len() > 1 && (slots.len() > self.max_entries || total > self.max_bytes) {
                let (_, slot) = slots.pop_front().expect("more than one slot");
                total -= bytes(&slot);
                dropped.push(slot);
            }
        }
        // Unmapping happens outside the lock.
        drop(dropped);
    }
}
