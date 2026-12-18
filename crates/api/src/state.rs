use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};

use anyhow::{Context, Result, bail};
use netweevil_core::{
    CacheBundleId, DatasetAccelerationBundle, DatasetId, EdgeNameBundle, TopologyBundle,
};
use netweevil_ingest::ElevationSampler;
use netweevil_persist::manifest::{
    BundleRef, CompiledProfileManifest, DatasetManifest, now_rfc3339,
};
use netweevil_persist::{
    WorkspaceConfig, WorkspacePaths, read_acceleration_bundle, read_compiled_profile_bundle,
    read_compiled_profile_manifests, read_dataset_manifest, read_edge_name_bundle, read_json,
    read_topology_bundle, write_compiled_profile_bundle, write_compiled_profile_manifest,
};
use netweevil_profile::{ProfileDocument, compile_profile_metrics_with_progress, load_profile};
use netweevil_query::PreparedRoutingEngine;
use netweevil_transit::{TransitFeedManifest, read_packed_transit_transfer_table};
use netweevil_transit_patterns::TransitFeedRouter;
use serde::Serialize;
use tokio::sync::Semaphore;
use tracing::info;

use crate::dynamic_profiles::DynamicProfileCache;
use crate::error::ApiError;
use crate::jobs::JobRegistry;
use crate::simulation::SimulationRegistry;

#[derive(Debug, Clone)]
pub struct ApiServeOptions {
    pub bind: SocketAddr,
    /// Dataset to load at start. When absent, the saved workspace selection
    /// is used; when that is absent too, the API starts in setup mode and
    /// waits for the console (or `POST /v1/workspace/activate`).
    pub dataset_id: Option<String>,
    pub default_profile: Option<PathBuf>,
    pub profiles: Vec<PathBuf>,
    pub transit_feeds: Vec<String>,
    /// Historical traffic set to load with the dataset.
    pub traffic: Option<String>,
    /// Poll the GTFS Realtime sources of the loaded feeds, with this many
    /// seconds between two requests to a source.
    pub transit_realtime: Option<u64>,
    /// Directory of the built web console to serve at `/`.
    pub console_dir: Option<PathBuf>,
}

impl ApiServeOptions {
    /// The explicit selection from the command line, if one was given.
    pub fn explicit_selection(&self) -> Option<WorkspaceConfig> {
        let dataset_id = self.dataset_id.clone()?;
        let default_profile = self.default_profile.as_ref()?.display().to_string();
        Some(WorkspaceConfig {
            dataset_id,
            default_profile,
            profiles: self
                .profiles
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            transit_feeds: self.transit_feeds.clone(),
            traffic: self.traffic.clone(),
            updated_at: None,
        })
    }
}

#[derive(Clone)]
pub(crate) struct ApiState {
    pub(crate) workspace: Arc<Workspace>,
    pub(crate) simulations: Arc<SimulationRegistry>,
    /// Set while a request runs on a scenario: the network it uses in place
    /// of the loaded one (see `planner`).
    scenario_runtime: Option<Arc<ServiceRuntime>>,
    /// Cell layers and indoor sites of that scenario.
    scenario_data: Option<Arc<crate::planner::ScenarioData>>,
}

impl ApiState {
    pub(crate) fn new(workspace: Arc<Workspace>) -> Self {
        Self {
            workspace,
            simulations: Arc::new(SimulationRegistry::default()),
            scenario_runtime: None,
            scenario_data: None,
        }
    }

    /// This state with `runtime` as the network of its requests.
    pub(crate) fn on_scenario(&self, runtime: Arc<ServiceRuntime>) -> Self {
        Self {
            scenario_runtime: Some(runtime),
            ..self.clone()
        }
    }

    pub(crate) fn with_data(&self, data: crate::planner::ScenarioData) -> Self {
        Self {
            scenario_data: Some(Arc::new(data)),
            ..self.clone()
        }
    }

    /// Where analyses read stored cell layers.
    pub(crate) fn cell_layers(&self) -> CellLayers {
        CellLayers {
            directory: self.workspace.paths.cell_layers_dir.clone(),
            scenario: self.scenario_data.clone(),
        }
    }

    /// The indoor sites, with the closures of the scenario in force.
    pub(crate) fn indoor_sites(&self) -> netweevil_site::SiteCatalog {
        let changed = self
            .scenario_data
            .as_ref()
            .and_then(|data| data.sites.as_ref());
        changed.unwrap_or(&self.workspace.indoor).clone()
    }

    /// The indoor sites of a scenario that changes them; `None` for the
    /// sites of the workspace.
    pub(crate) fn scenario_sites(&self) -> Option<netweevil_site::SiteCatalog> {
        let data = self.scenario_data.as_ref()?;
        data.sites.clone()
    }

    /// The loaded network, or a 503 telling the caller to finish setup.
    pub(crate) fn runtime(&self) -> Result<Arc<ServiceRuntime>, ApiError> {
        if let Some(runtime) = &self.scenario_runtime {
            return Ok(Arc::clone(runtime));
        }
        self.workspace.runtime().ok_or_else(|| {
            ApiError::unavailable(
                "no dataset is loaded; open Setup in the console or POST /v1/workspace/activate",
            )
        })
    }
}

/// The stored cell layers, some of them as a scenario sees them.
pub(crate) struct CellLayers {
    pub(crate) directory: std::path::PathBuf,
    scenario: Option<Arc<crate::planner::ScenarioData>>,
}

impl CellLayers {
    /// `None` when there is no such layer.
    pub(crate) fn find(&self, layer_id: &str) -> Result<Option<netweevil_h3::CellLayer>> {
        use netweevil_h3::{CellLayer, validate_layer_id};
        validate_layer_id(layer_id)?;
        let changed = self
            .scenario
            .as_ref()
            .and_then(|data| data.layers.get(layer_id));
        if let Some(layer) = changed {
            return Ok(Some(layer.clone()));
        }
        if !CellLayer::path(&self.directory, layer_id).exists() {
            return Ok(None);
        }
        CellLayer::load(&self.directory, layer_id).map(Some)
    }

    pub(crate) fn get(&self, layer_id: &str) -> Result<netweevil_h3::CellLayer> {
        self.find(layer_id)?
            .with_context(|| format!("no cell layer '{layer_id}'"))
    }
}

/// The `.netweevil/` workspace behind the API plus the currently loaded
/// runtime, which the setup flow can replace while the server runs.
pub(crate) struct Workspace {
    pub(crate) paths: WorkspacePaths,
    runtime: RwLock<Option<Arc<ServiceRuntime>>>,
    pub(crate) jobs: JobRegistry,
    /// Analysis requests that named a progress token.
    pub(crate) progress: crate::progress::ProgressRegistry,
    /// Indoor sites, loaded on first use. They belong to the workspace, not to
    /// the loaded street dataset, so they work in setup mode too.
    pub(crate) indoor: netweevil_site::SiteCatalog,
    /// Joined transit feeds and their live data. They follow the loaded feeds.
    pub(crate) transit: crate::transit_feeds::TransitHost,
}

impl Workspace {
    pub(crate) fn new(paths: WorkspacePaths, runtime: Option<ServiceRuntime>) -> Self {
        let workspace = Self {
            transit: crate::transit_feeds::TransitHost::new(&paths),
            indoor: netweevil_site::SiteCatalog::new(paths.clone()),
            paths,
            runtime: RwLock::new(runtime.map(Arc::new)),
            jobs: JobRegistry::default(),
            progress: crate::progress::ProgressRegistry::default(),
        };
        workspace.transit_feeds_changed();
        workspace
    }

    /// Call after transit feeds were loaded, replaced or removed.
    pub(crate) fn transit_feeds_changed(&self) {
        self.transit.follow(self.runtime().as_deref());
    }

    pub(crate) fn runtime(&self) -> Option<Arc<ServiceRuntime>> {
        self.runtime
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub(crate) fn set_runtime(&self, runtime: Option<Arc<ServiceRuntime>>) {
        *self.runtime.write().unwrap_or_else(|e| e.into_inner()) = runtime;
        self.transit_feeds_changed();
    }
}

pub(crate) struct ServiceRuntime {
    pub(crate) workspace_root: PathBuf,
    /// The selection this runtime was loaded from (what `workspace.json` records).
    pub(crate) active: WorkspaceConfig,
    pub(crate) dataset_manifest: DatasetManifest,
    pub(crate) topology: Arc<TopologyBundle>,
    pub(crate) edge_names: Arc<OnceLock<Arc<EdgeNameBundle>>>,
    pub(crate) routing_workers: Arc<Semaphore>,
    pub(crate) default_profile_id: String,
    pub(crate) profiles: BTreeMap<String, LoadedProfile>,
    pub(crate) dynamic_profiles: DynamicProfileCache,
    /// Feeds can be added and removed while running (GTFS editor builds).
    transit_feeds: RwLock<BTreeMap<String, Arc<LoadedTransitFeed>>>,
    pub(crate) capabilities: ServiceCapabilities,
    pub(crate) engine: EngineDescription,
    /// The dataset's elevation raster, opened on the first height query.
    pub(crate) elevation: Arc<OnceLock<Result<Option<Arc<ElevationSampler>>, String>>>,
    /// Historical and live traffic for the motorized profiles.
    pub(crate) traffic: Option<Arc<crate::traffic::TrafficRuntime>>,
    /// Prepared networks of recent scenarios on this one.
    pub(crate) scenarios: crate::planner::ScenarioCache,
    /// Networks of the edit states that were used last.
    pub(crate) edit_states: crate::planner::EditStates,
    /// What this network changes, when it belongs to a scenario.
    pub(crate) scenario: Option<Arc<crate::planner::ScenarioNetwork>>,
}

impl ServiceRuntime {
    /// This network with the profiles and the topology of a scenario.
    pub(crate) fn derived(
        &self,
        topology: Arc<TopologyBundle>,
        profiles: BTreeMap<String, LoadedProfile>,
        scenario: Arc<crate::planner::ScenarioNetwork>,
    ) -> Result<Self> {
        Ok(Self {
            workspace_root: self.workspace_root.clone(),
            active: self.active.clone(),
            dataset_manifest: self.dataset_manifest.clone(),
            topology,
            edge_names: match scenario.street.patch.extends_network() {
                // New edges have names of their own, made on first use.
                true => Arc::default(),
                false => Arc::clone(&self.edge_names),
            },
            routing_workers: Arc::clone(&self.routing_workers),
            default_profile_id: self.default_profile_id.clone(),
            profiles,
            dynamic_profiles: DynamicProfileCache::from_env()?,
            transit_feeds: RwLock::new(
                self.transit_feeds
                    .read()
                    .unwrap_or_else(|e| e.into_inner())
                    .clone(),
            ),
            capabilities: service_capabilities(),
            engine: self.engine,
            elevation: Arc::clone(&self.elevation),
            traffic: self.traffic.clone(),
            scenarios: crate::planner::ScenarioCache::default(),
            edit_states: Default::default(),
            scenario: Some(scenario),
        })
    }

    /// The stored DEM raster, or `None` when the dataset was imported
    /// without one.
    pub(crate) fn elevation_sampler(&self) -> Result<Option<Arc<ElevationSampler>>, String> {
        self.elevation
            .get_or_init(|| match &self.dataset_manifest.elevation_bundle {
                None => Ok(None),
                Some(bundle) => ElevationSampler::open(Path::new(&bundle.path))
                    .map(|sampler| Some(Arc::new(sampler)))
                    .map_err(|error| format!("opening elevation raster: {error:#}")),
            })
            .clone()
    }

    /// A loaded feed by its id, or by `catalog:<region>/<name>`.
    pub(crate) fn transit_feed(&self, feed_id: &str) -> Option<Arc<LoadedTransitFeed>> {
        let feed = self.loaded_transit_feed(feed_id)?;
        match &self.scenario {
            // Routed transfers near changed streets are routed again.
            Some(network) => Some(network.transit_feed(self, feed)),
            None => Some(feed),
        }
    }

    fn loaded_transit_feed(&self, feed_id: &str) -> Option<Arc<LoadedTransitFeed>> {
        let feeds = self.transit_feeds.read().unwrap_or_else(|e| e.into_inner());
        if let Some(feed) = feeds.get(feed_id) {
            return Some(Arc::clone(feed));
        }
        let catalog_id = feed_id.strip_prefix("catalog:")?;
        let of_catalog = feeds.values().filter(|feed| {
            let origin = feed.manifest.origin.as_ref();
            origin.is_some_and(|origin| origin.catalog_id == catalog_id)
        });
        // A whole feed wins over a clipped one.
        of_catalog
            .min_by_key(|feed| {
                let origin = feed.manifest.origin.as_ref();
                origin.is_some_and(|origin| origin.clip.is_some())
            })
            .cloned()
    }

    pub(crate) fn transit_feeds(&self) -> Vec<Arc<LoadedTransitFeed>> {
        self.transit_feeds
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect()
    }

    pub(crate) fn transit_feed_ids(&self) -> Vec<String> {
        self.transit_feeds
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .keys()
            .cloned()
            .collect()
    }

    pub(crate) fn insert_transit_feed(&self, feed: LoadedTransitFeed) {
        self.transit_feeds
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .insert(feed.manifest.feed_id.clone(), Arc::new(feed));
    }

    pub(crate) fn remove_transit_feed(&self, feed_id: &str) -> bool {
        self.transit_feeds
            .write()
            .unwrap_or_else(|e| e.into_inner())
            .remove(feed_id)
            .is_some()
    }
}

pub(crate) struct LoadedProfile {
    pub(crate) source_path: PathBuf,
    pub(crate) document: ProfileDocument,
    pub(crate) manifest: CompiledProfileManifest,
    pub(crate) engine: ProfileEngine,
    pub(crate) dataset_acceleration: Option<Arc<DatasetAccelerationBundle>>,
}

/// The engine of a profile: ready, or made from the engine of the base
/// network when a request of a scenario first uses it.
pub(crate) enum ProfileEngine {
    Ready(Arc<PreparedRoutingEngine>),
    Scenario(crate::planner::ScenarioEngine),
}

impl From<Arc<PreparedRoutingEngine>> for ProfileEngine {
    fn from(engine: Arc<PreparedRoutingEngine>) -> Self {
        Self::Ready(engine)
    }
}

impl std::ops::Deref for ProfileEngine {
    type Target = Arc<PreparedRoutingEngine>;

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Ready(engine) => engine,
            Self::Scenario(engine) => engine.ready(),
        }
    }
}

pub(crate) struct LoadedTransitFeed {
    pub(crate) manifest: TransitFeedManifest,
    pub(crate) router: TransitFeedRouter,
    files: TransitFeedFiles,
}

impl LoadedTransitFeed {
    /// The same feed with another router, such as one with the transfers of
    /// a scenario.
    pub(crate) fn with_router(&self, router: TransitFeedRouter) -> Self {
        Self {
            manifest: self.manifest.clone(),
            router,
            files: self.files.clone(),
        }
    }
}

/// What a loaded feed was read from, to tell whether a later load would read
/// the same thing.
#[derive(Debug, Clone, PartialEq)]
struct TransitFeedFiles {
    bundle: FileStamp,
    imported_at: String,
    stop_binding_source_path: Option<String>,
    transfer_tables: Vec<(String, FileStamp)>,
}

#[derive(Debug, Clone, PartialEq)]
struct FileStamp {
    path: String,
    length: u64,
    modified: Option<std::time::SystemTime>,
}

impl FileStamp {
    fn of(path: &str) -> Result<Self> {
        let metadata = std::fs::metadata(path).with_context(|| format!("reading {path}"))?;
        Ok(Self {
            path: path.to_string(),
            length: metadata.len(),
            modified: metadata.modified().ok(),
        })
    }
}

impl TransitFeedFiles {
    fn of(manifest: &TransitFeedManifest, dataset_id: &str) -> Result<Self> {
        Ok(Self {
            bundle: FileStamp::of(&manifest.bundle_path)?,
            imported_at: manifest.imported_at.clone(),
            stop_binding_source_path: manifest.stop_binding_source_path.clone(),
            transfer_tables: manifest
                .transfer_tables
                .iter()
                .filter(|entry| entry.dataset_id == dataset_id)
                .map(|entry| Ok((entry.created_at.clone(), FileStamp::of(&entry.path)?)))
                .collect::<Result<_>>()?,
        })
    }

    /// The same timetable, whatever the transfer tables are.
    fn same_bundle(&self, other: &Self) -> bool {
        self.bundle == other.bundle
            && self.imported_at == other.imported_at
            && self.stop_binding_source_path == other.stop_binding_source_path
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub(crate) struct EngineDescription {
    route_engine: &'static str,
    batch_engine: &'static str,
    acceleration: &'static str,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ServiceCapabilities {
    analyses: Vec<&'static str>,
    geometry: Vec<&'static str>,
    breakdown_metrics: Vec<&'static str>,
    connectivity_policies: Vec<&'static str>,
    failure_modes: Vec<&'static str>,
    /// Languages with directions phrase tables, as BCP 47 tags.
    directions_languages: Vec<&'static str>,
}

fn service_capabilities() -> ServiceCapabilities {
    ServiceCapabilities {
        analyses: vec![
            "route",
            "locate",
            "directions",
            "match",
            "waypoints",
            "trip",
            "od",
            "matrix",
            "accessibility",
            "service_area",
            "service_area_sequence",
            "height",
            "betweenness",
            "scenario_batch",
            "transit_route",
            "transit_service_area",
            "simulation",
            "indoor_route",
            "door_to_door",
        ],
        geometry: vec!["none", "full", "segments"],
        breakdown_metrics: vec!["time_s", "distance_m"],
        connectivity_policies: vec![
            "strict",
            "ignore_unreachable",
            "hop_origin_to_nearest_reachable_component",
            "hop_destination_to_nearest_reachable_component",
            "hop_either_end",
        ],
        failure_modes: vec![
            "auto_relax_unreachable",
            "allow_reverse_oneway",
            "allow_illegal_turn",
            "ignore_turn_restrictions",
            "allow_uturn_where_normally_forbidden",
        ],
        directions_languages: netweevil_query::guidance_languages()
            .into_iter()
            .map(|(tag, _)| tag)
            .collect(),
    }
}

/// Loads a dataset, its profiles and transit feeds into memory. `progress`
/// receives one line per step so long loads can be followed from the console.
/// Transit feeds of `previous` that did not change on disk are shared, not
/// read again.
pub(crate) fn load_service_runtime(
    paths: &WorkspacePaths,
    selection: &WorkspaceConfig,
    previous: Option<&ServiceRuntime>,
    mut progress: impl FnMut(&str),
) -> Result<ServiceRuntime> {
    info!(dataset_id = %selection.dataset_id, "loading dataset manifest");
    progress(&format!("Reading dataset '{}'", selection.dataset_id));
    let dataset_manifest = read_dataset_manifest(paths, &selection.dataset_id)
        .with_context(|| format!("reading dataset manifest for '{}'", selection.dataset_id))?;
    let topology_ref = dataset_manifest
        .topology_bundle
        .clone()
        .context("dataset is missing a topology bundle; run `netweevil dataset import` first")?;

    info!(
        bundle = %topology_ref.path,
        "loading topology bundle"
    );
    let topology = Arc::new(
        read_topology_bundle(&topology_ref.path)
            .with_context(|| format!("reading topology bundle {}", topology_ref.path))?,
    );
    let topology_meta = dataset_manifest.topology_meta.as_ref();
    info!(
        nodes = topology_meta.map(|m| m.node_count).unwrap_or(0),
        edges = topology_meta.map(|m| m.edge_count).unwrap_or(0),
        turns = topology_meta.map(|m| m.turn_count).unwrap_or(0),
        "topology loaded"
    );
    let routing_workers = Arc::new(Semaphore::new(
        std::thread::available_parallelism()
            .map(|count| count.get())
            .unwrap_or(1)
            .max(1),
    ));

    let mut loaded_profiles: BTreeMap<String, LoadedProfile> = BTreeMap::new();
    let default_profile_path = PathBuf::from(&selection.default_profile);
    let mut requested_paths = Vec::with_capacity(selection.profiles.len() + 1);
    requested_paths.push(default_profile_path.clone());
    requested_paths.extend(selection.profiles.iter().map(PathBuf::from));

    let compiled_manifests = read_compiled_profile_manifests(paths).unwrap_or_default();
    let mut default_profile_id = None;
    // One shared CCH topology for every profile on this dataset.
    let dataset_acceleration: Option<Arc<DatasetAccelerationBundle>> = dataset_manifest
        .acceleration_bundle
        .as_ref()
        .map(|bundle_ref| {
            read_acceleration_bundle(&bundle_ref.path)
                .with_context(|| format!("reading acceleration bundle {}", bundle_ref.path))
                .map(Arc::new)
        })
        .transpose()?;

    for profile_path in requested_paths {
        info!(path = %profile_path.display(), "loading profile");
        progress(&format!("Preparing profile {}", profile_path.display()));
        let loaded = load_or_compile_profile(
            paths,
            &dataset_manifest,
            topology_ref.bundle_id.clone(),
            topology.clone(),
            dataset_acceleration.clone(),
            &compiled_manifests,
            &profile_path,
        )?;
        let profile_id = loaded.document.profile.id.clone();
        info!(
            profile_id = %profile_id,
            edge_count = loaded.manifest.edge_count.unwrap_or(0),
            "profile ready"
        );
        if profile_path == default_profile_path {
            default_profile_id = Some(profile_id.clone());
        }
        if let Some(existing) = loaded_profiles.get(&profile_id) {
            if existing.document != loaded.document {
                bail!(
                    "profile id '{}' was loaded from multiple files with different contents",
                    profile_id
                );
            }
            continue;
        }
        loaded_profiles.insert(profile_id, loaded);
    }

    let default_profile_id =
        default_profile_id.context("default profile could not be loaded into the API runtime")?;
    let effective = loaded_profiles[&default_profile_id]
        .engine
        .effective_engine_description(netweevil_query::EngineMode::Auto);
    let engine = EngineDescription {
        route_engine: effective.route_engine,
        batch_engine: effective.batch_engine,
        acceleration: effective.acceleration,
    };

    progress("Preparing traffic");
    let traffic =
        crate::traffic::load_traffic_runtime(paths, selection, &topology, &loaded_profiles)?;

    let mut loaded_transit_feeds = BTreeMap::new();
    for feed_id in &selection.transit_feeds {
        progress(&format!("Loading transit feed '{feed_id}'"));
        let known = previous.and_then(|previous| previous.transit_feed(feed_id));
        let feed = load_transit_feed(
            paths,
            &selection.dataset_id,
            &loaded_profiles,
            feed_id,
            known.as_deref(),
        )?;
        loaded_transit_feeds.insert(feed_id.clone(), Arc::new(feed));
    }

    info!(
        profile_count = loaded_profiles.len(),
        transit_feed_count = loaded_transit_feeds.len(),
        default_profile = %default_profile_id,
        route_engine = %engine.route_engine,
        "network ready"
    );

    Ok(ServiceRuntime {
        workspace_root: paths.root.clone(),
        active: selection.clone(),
        dataset_manifest,
        topology,
        edge_names: Arc::default(),
        routing_workers,
        default_profile_id,
        profiles: loaded_profiles,
        dynamic_profiles: DynamicProfileCache::from_env()?,
        transit_feeds: RwLock::new(loaded_transit_feeds),
        capabilities: service_capabilities(),
        engine,
        elevation: Arc::default(),
        traffic: traffic.map(Arc::new),
        scenarios: crate::planner::ScenarioCache::from_env()?,
        edit_states: Default::default(),
        scenario: None,
    })
}

/// Reads one imported feed and prepares its router, attaching the transfer
/// tables built for the loaded dataset and profiles. What `known` already
/// holds of the same files is shared.
pub(crate) fn load_transit_feed(
    paths: &WorkspacePaths,
    dataset_id: &str,
    loaded_profiles: &BTreeMap<String, LoadedProfile>,
    feed_id: &str,
    known: Option<&LoadedTransitFeed>,
) -> Result<LoadedTransitFeed> {
    let manifest_path = paths.transit_feeds_dir.join(format!("{feed_id}.json"));
    let manifest: TransitFeedManifest = read_json(&manifest_path)
        .with_context(|| format!("reading transit feed manifest {}", manifest_path.display()))?;
    // Stamped before reading: a file that changes meanwhile gets a new stamp
    // at the next load.
    let files = TransitFeedFiles::of(&manifest, dataset_id)?;
    let known = known.filter(|known| known.files.same_bundle(&files));
    let table_entries = manifest
        .transfer_tables
        .iter()
        .filter(|entry| entry.dataset_id == dataset_id)
        .collect::<Vec<_>>();
    for entry in &table_entries {
        if let Some(profile) = loaded_profiles.get(&entry.profile_id)
            && serde_json::to_value(&profile.document)? != entry.profile
        {
            bail!(
                "transit transfer table '{}' was built with a different version of profile '{}'; rebuild it",
                entry.path,
                entry.profile_id
            );
        }
    }
    if let Some(known) = known.filter(|known| known.files == files) {
        info!(feed_id = %manifest.feed_id, "transit feed is unchanged; sharing the loaded one");
        return Ok(LoadedTransitFeed {
            manifest,
            router: known.router.clone(),
            files,
        });
    }
    let transfer_tables = table_entries
        .into_iter()
        .map(|entry| {
            let table = read_packed_transit_transfer_table(&entry.path)
                .with_context(|| format!("reading transit transfer table {}", entry.path))?;
            if table.dataset_id != dataset_id || table.profile_id != entry.profile_id {
                bail!(
                    "transit transfer table '{}' metadata does not match its feed manifest registration",
                    entry.path
                );
            }
            Ok(table)
        })
        .collect::<Result<Vec<_>>>()?;
    let router = match known {
        Some(known) => known.router.with_transfer_tables(transfer_tables)?,
        None => TransitFeedRouter::open(&manifest, transfer_tables)?,
    };
    info!(
        feed_id = %manifest.feed_id,
        stop_count = manifest.stop_count,
        connection_count = manifest.connection_count,
        bound_stop_count = manifest.bound_stop_count,
        timetable = %manifest.timetable,
        transfer_profiles = ?router.transfer_profile_ids(),
        "transit feed ready"
    );
    Ok(LoadedTransitFeed {
        manifest,
        router,
        files,
    })
}

fn load_or_compile_profile(
    paths: &WorkspacePaths,
    dataset_manifest: &DatasetManifest,
    topology_bundle_id: CacheBundleId,
    topology: Arc<TopologyBundle>,
    dataset_acceleration: Option<Arc<DatasetAccelerationBundle>>,
    compiled_manifests: &[CompiledProfileManifest],
    profile_path: &Path,
) -> Result<LoadedProfile> {
    let document = load_profile(profile_path)
        .with_context(|| format!("loading {}", profile_path.display()))?;
    document.validate()?;

    // Reuse a cached compiled bundle only when it was compiled for the
    // dataset's current topology, still reads cleanly and its acceleration
    // matches the dataset's current CCH bundle; otherwise fall through to a
    // fresh compile (covers format migrations, re-imports and updates).
    let cached = compiled_manifests
        .iter()
        .find(|manifest| {
            manifest.dataset_id.0 == dataset_manifest.dataset_id.0
                && manifest.profile == document
                && manifest.topology_bundle_id.as_ref() == Some(&topology_bundle_id)
        })
        .and_then(|manifest| {
            let bundle = read_compiled_profile_bundle(&manifest.bundle.path).ok()?;
            let acceleration_current = match (dataset_acceleration.as_ref(), &bundle.acceleration) {
                (Some(_), Some(acceleration)) => {
                    acceleration.algorithm == netweevil_core::CCH_ALGORITHM
                        && acceleration.schema_version
                            == netweevil_core::COMPILED_ACCELERATION_SCHEMA_VERSION
                }
                (Some(_), None) => false,
                (None, _) => true,
            };
            acceleration_current.then(|| (manifest.clone(), bundle))
        });

    let (manifest, compiled_bundle) = if let Some(cached) = cached {
        cached
    } else {
        let mut compiled_bundle = compile_profile_metrics_with_progress(
            &document,
            topology.as_ref(),
            topology_bundle_id,
            dataset_manifest
                .acceleration_bundle
                .as_ref()
                .zip(dataset_acceleration.as_ref())
                .map(|(bundle_ref, bundle)| (bundle.as_ref(), bundle_ref.bundle_id.clone())),
            |_| {},
        )
        .with_context(|| {
            format!(
                "compiling profile '{}' for dataset '{}'",
                document.profile.id, dataset_manifest.dataset_id.0
            )
        })?;
        netweevil_query::compile_routing_graph(topology.as_ref(), &mut compiled_bundle)?;
        // A large network stores its lower-bound weights in the compiled
        // profile, as `profile compile` does. For other networks the bundle
        // comes back as it is.
        if let Some(hierarchy) = dataset_acceleration.as_ref() {
            compiled_bundle = netweevil_query::compile_lower_bound_weights(
                topology.as_ref(),
                compiled_bundle,
                hierarchy.as_ref(),
            )
            .with_context(|| {
                format!(
                    "customizing the lower bounds of profile '{}' for dataset '{}'",
                    document.profile.id, dataset_manifest.dataset_id.0
                )
            })?;
        }
        let compile_id = format!("{}-{}", dataset_manifest.dataset_id.0, document.profile.id);
        let bundle_path = paths
            .metric_bundles_dir
            .join(format!("metric-{compile_id}.bin"));
        write_compiled_profile_bundle(&bundle_path, &compiled_bundle)?;
        let manifest = CompiledProfileManifest {
            compile_id: compile_id.clone(),
            dataset_id: DatasetId::new(dataset_manifest.dataset_id.0.clone()),
            profile_id: document.profile.id.clone(),
            profile: document.clone(),
            defaults_pack: document.profile.defaults_pack.clone(),
            mode: document.profile.mode,
            created_at: now_rfc3339()?,
            topology_bundle_id: Some(compiled_bundle.source_topology_bundle_id.clone()),
            edge_count: Some(compiled_bundle.edge_metrics.len() as u64),
            bundle: BundleRef {
                bundle_id: CacheBundleId::new(format!("metric-{compile_id}")),
                path: bundle_path.display().to_string(),
            },
        };
        write_compiled_profile_manifest(paths, &manifest)?;
        // Serve from the mapped file instead of the arrays built above.
        drop(compiled_bundle);
        let compiled_bundle = read_compiled_profile_bundle(&manifest.bundle.path)?;
        (manifest, compiled_bundle)
    };

    let engine = Arc::new(
        PreparedRoutingEngine::new(
            topology,
            Arc::new(compiled_bundle),
            dataset_acceleration.clone(),
        )
        .with_context(|| {
            format!(
                "preparing in-memory routing engine for profile '{}'",
                document.profile.id
            )
        })?,
    );

    Ok(LoadedProfile {
        source_path: profile_path.to_path_buf(),
        document,
        manifest,
        engine: engine.into(),
        dataset_acceleration,
    })
}

pub(crate) fn resolve_profile<'a>(
    service: &'a ServiceRuntime,
    requested_profile_id: Option<&str>,
) -> Result<&'a LoadedProfile, ApiError> {
    let profile_id = requested_profile_id.unwrap_or(&service.default_profile_id);
    service
        .profiles
        .get(profile_id)
        .ok_or_else(|| ApiError::not_found(format!("unknown profile_id '{}'", profile_id)))
}

pub(crate) async fn execute_on_routing_worker<T, F>(
    service: &ServiceRuntime,
    job: F,
) -> Result<T, anyhow::Error>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    let permit = service
        .routing_workers
        .clone()
        .acquire_owned()
        .await
        .map_err(|error| anyhow::anyhow!("routing worker pool closed: {error}"))?;
    let job = crate::progress::in_scope(job);
    crate::rt::spawn_blocking(move || {
        let _permit = permit;
        job()
    })
    .await
    .map_err(|error| anyhow::anyhow!("routing worker panicked: {error}"))?
}

/// Like [`execute_on_routing_worker`], but runs the job on the thread that
/// is already handling the request. Meant for sub-millisecond analyses
/// (single routes, directions, waypoint routes), where the two thread
/// hand-offs of `spawn_blocking` cost as much as the search itself.
///
/// The job runs directly on the runtime worker while at least one other
/// worker stays free of such jobs, so the runtime keeps a thread for IO and
/// for the tasks of a busy worker (they are stolen from its queue). Past
/// that, `block_in_place` hands this worker's other tasks to another thread
/// first. `block_in_place` on every request measured about 20% slower
/// searches on a Groningen import: each call wakes a replacement worker that
/// competes with the search. Current-thread runtimes (tests) can do neither
/// and fall back to the blocking pool.
pub(crate) async fn execute_inline_on_routing_worker<T, F>(
    service: &ServiceRuntime,
    job: F,
) -> Result<T, anyhow::Error>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T> + Send + 'static,
{
    // A wasm build has one thread: the job runs in place either way.
    #[cfg(target_family = "wasm")]
    return execute_on_routing_worker(service, job).await;
    #[cfg(not(target_family = "wasm"))]
    let handle = tokio::runtime::Handle::current();
    #[cfg(not(target_family = "wasm"))]
    if handle.runtime_flavor() != tokio::runtime::RuntimeFlavor::MultiThread {
        return execute_on_routing_worker(service, job).await;
    }
    #[cfg(not(target_family = "wasm"))]
    let _permit = service
        .routing_workers
        .clone()
        .acquire_owned()
        .await
        .map_err(|error| anyhow::anyhow!("routing worker pool closed: {error}"))?;
    #[cfg(not(target_family = "wasm"))]
    {
        let job = crate::progress::in_scope(job);
        let job = || std::panic::catch_unwind(std::panic::AssertUnwindSafe(job));
        let direct = DirectJob::enter(handle.metrics().num_workers().saturating_sub(1));
        match direct {
            Some(_running) => job(),
            None => tokio::task::block_in_place(job),
        }
        .map_err(|_| anyhow::anyhow!("routing worker panicked"))?
    }
}

/// Jobs that currently run directly on a runtime worker.
static DIRECT_JOBS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// One slot among the direct jobs, released on drop.
struct DirectJob;

impl DirectJob {
    /// Takes a slot unless `limit` direct jobs already run.
    fn enter(limit: usize) -> Option<Self> {
        use std::sync::atomic::Ordering;
        DIRECT_JOBS
            .try_update(Ordering::AcqRel, Ordering::Acquire, |running| {
                (running < limit).then_some(running + 1)
            })
            .ok()
            .map(|_| Self)
    }
}

impl Drop for DirectJob {
    fn drop(&mut self) {
        DIRECT_JOBS.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Street names, route numbers, lanes and signposts of the loaded dataset,
/// read on first use.
pub(crate) fn load_edge_names(service: &ServiceRuntime) -> Result<Arc<EdgeNameBundle>, ApiError> {
    if let Some(edge_names) = service.edge_names.get() {
        return Ok(edge_names.clone());
    }
    if let Some(network) = service.scenario.as_ref()
        && let Some(dataset) = network.dataset_names.get()
    {
        let names = network.street.edge_names(dataset);
        let names = names.map_or_else(|| Arc::clone(dataset), Arc::new);
        let _ = service.edge_names.set(Arc::clone(&names));
        return Ok(names);
    }

    let Some(bundle_ref) = service.dataset_manifest.edge_name_bundle.as_ref() else {
        return Err(ApiError::internal(format!(
            "dataset '{}' is missing the edge-name bundle required by the current format; remove the old cached dataset and re-import it",
            service.dataset_manifest.dataset_id.0
        )));
    };
    let loaded = {
        info!(bundle = %bundle_ref.path, "loading edge-name bundle");
        let bundle = read_edge_name_bundle(&bundle_ref.path).map_err(|error| {
            ApiError::internal(format!(
                "reading edge-name bundle {}: {error}",
                bundle_ref.path
            ))
        })?;
        let scenario = service.scenario.as_ref();
        let edited = scenario.and_then(|network| network.street.edge_names(&bundle));
        let bundle = edited.unwrap_or(bundle);
        if !bundle.edge_guidance.is_empty()
            && bundle.edge_guidance.len() != service.topology.edge_count()
        {
            return Err(ApiError::internal(format!(
                "edge-name bundle {} does not match the loaded topology; re-import the dataset",
                bundle_ref.path
            )));
        }
        Arc::new(bundle)
    };

    let _ = service.edge_names.set(loaded.clone());
    Ok(loaded)
}

#[cfg(test)]
pub(crate) mod test_support;
