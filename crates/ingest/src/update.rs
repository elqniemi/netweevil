//! Incremental dataset updates: apply OSM change files (or a newer extract)
//! to an imported OSM dataset without repeating the nested-dissection
//! ordering.
//!
//! The source snapshot restores the scanned OSM objects; changes are applied
//! to them and the topology is rebuilt by the import code, so it equals the
//! topology a full import of the changed extract builds. The CCH elimination
//! order of the previous build is carried over edge state by edge state (see
//! [`patch_edge_order`]) and the hierarchy is contracted again with it.
//! Contraction stays complete for any order, so routing results are those of
//! a full import; only the shortcut count can drift. Each update measures
//! that drift against the last full ordering and can reorder from scratch.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use netweevil_core::{
    CacheBundleId, DatasetAccelerationBundle, EdgeNameBundle, SourceFormat, TopologyBundle,
    TopologyBundleMeta,
};
use netweevil_persist::manifest::{
    AccelerationOrdering, DatasetManifest, DatasetUpdateRecord, now_rfc3339,
};
use netweevil_persist::{
    WorkspacePaths, read_acceleration_bundle, read_dataset_manifest, read_source_snapshot_bundle,
    read_topology_bundle, write_dataset_manifest,
};
use rustc_hash::FxHashMap;

use crate::acceleration::{
    PatchedOrder, RoadStates, build_with_order, nested_dissection_order, patch_edge_order,
};
use crate::compact::{CompactionOptions, ShapeNodeRemoval};
use crate::dem::DemRaster;
use crate::import::{
    DatasetBundleRefs, DatasetImportProgress, DatasetImportStage, emit_progress, emit_warnings,
    source_size, write_dataset_bundles,
};
use crate::osm_change::{effective_changes, read_osm_change_file};
use crate::scan::ScanOutput;
use crate::source::{OsmSourceSnapshot, OsmSourceState, open_base};
use crate::topology::{EnrichmentInputs, build_enriched_topology};

/// Fill growth above which [`ReorderPolicy::Auto`] reorders by default.
pub const DEFAULT_MAX_FILL_GROWTH: f64 = 1.10;

/// What a dataset update applies.
#[derive(Debug, Clone)]
pub enum DatasetUpdateInput {
    /// osmChange files (`.osc` or `.osc.gz`), applied in the given order to
    /// the dataset's source snapshot.
    OsmChanges(Vec<PathBuf>),
    /// A newer OSM PBF extract of the same area, scanned in full.
    Source(PathBuf),
    /// No source change: rebuild from the source snapshot with this
    /// compaction (`None` restores every source node).
    Compaction(Option<CompactionOptions>),
}

/// When an update runs a full nested-dissection ordering instead of
/// patching the previous order.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum ReorderPolicy {
    /// Patch the previous order, and reorder when the patched hierarchy's
    /// fill growth (see [`AccelerationOrdering::fill_growth`]) exceeds
    /// `max_fill_growth`.
    Auto {
        max_fill_growth: f64,
    },
    Always,
    Never,
}

#[derive(Debug, Clone)]
pub struct DatasetUpdateOptions {
    pub dataset_id: String,
    pub input: DatasetUpdateInput,
    pub reorder: ReorderPolicy,
}

/// Source objects the change files touched, one count per object.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChangedObjects {
    pub nodes: u64,
    pub ways: u64,
    pub relations: u64,
}

#[derive(Debug, Clone)]
pub struct DatasetUpdateReport {
    pub manifest: DatasetManifest,
    /// `None` when the update scanned a replacement extract.
    pub changed_objects: Option<ChangedObjects>,
    /// Shortcuts of the patched order, also when the update then reordered.
    pub patched_shortcut_arc_count: u64,
    /// Fill growth of the patched order against the last full ordering.
    pub patched_fill_growth: f64,
    /// Wall-clock seconds per update stage, in execution order.
    pub stage_seconds: Vec<(&'static str, f64)>,
}

/// Applies `options.input` to an imported OSM dataset, writes new bundles
/// next to the previous ones and repoints the dataset manifest at them.
/// Profiles compiled for the previous topology are stale afterwards; the API
/// recompiles them when it reloads the dataset.
pub fn update_dataset<F>(
    paths: &WorkspacePaths,
    options: DatasetUpdateOptions,
    mut progress: F,
) -> Result<DatasetUpdateReport>
where
    F: FnMut(DatasetImportProgress),
{
    let started = Instant::now();
    let mut timer = StageTimer::new();
    let mut manifest = read_dataset_manifest(paths, &options.dataset_id)
        .with_context(|| format!("reading dataset manifest for '{}'", options.dataset_id))?;
    if manifest.source_format != SourceFormat::OsmPbf {
        bail!(
            "dataset '{}' was imported from {}; only OSM PBF datasets can be updated",
            options.dataset_id,
            manifest.source_format.label()
        );
    }
    let reimport = || {
        format!(
            "dataset '{}' has no source snapshot; re-import it to enable updates",
            options.dataset_id
        )
    };
    let snapshot_ref = manifest
        .source_snapshot_bundle
        .clone()
        .with_context(reimport)?;
    let topology_ref = manifest.topology_bundle.clone().with_context(reimport)?;
    let acceleration_ref = manifest
        .acceleration_bundle
        .clone()
        .with_context(reimport)?;

    emit_progress(
        &mut progress,
        DatasetImportStage::LoadPreviousBuild,
        None,
        format!("Reading the bundles of dataset '{}'", options.dataset_id),
    );
    let (topology, (acceleration, snapshot)) = rayon::join(
        || read_topology_bundle(&topology_ref.path),
        || {
            rayon::join(
                || read_acceleration_bundle(&acceleration_ref.path),
                || read_source_snapshot_bundle(&snapshot_ref.path),
            )
        },
    );
    let topology = topology?;
    let acceleration = acceleration?;
    let snapshot: OsmSourceSnapshot = snapshot?;
    if snapshot.source_topology_bundle_id != topology_ref.bundle_id
        || acceleration.source_topology_bundle_id != topology_ref.bundle_id
    {
        bail!(
            "the bundles of dataset '{}' belong to different builds; re-import it",
            options.dataset_id
        );
    }
    let enrichment = verified_enrichment(snapshot.extras.enrichment())?;
    // Updates keep the compaction of the dataset unless they change it.
    let compaction = match &options.input {
        DatasetUpdateInput::Compaction(compaction) => *compaction,
        _ => manifest
            .compaction
            .as_ref()
            .map(|compaction| CompactionOptions {
                tolerance_m: compaction.tolerance_m,
                mode: compaction.mode,
            }),
    };
    if let Some(compaction) = &compaction {
        compaction.validate()?;
    }
    let previous = PreviousBuild {
        topology_node_ids: snapshot.topology_node_ids.clone(),
        edges: topology
            .edge_layers
            .routing
            .iter()
            .zip(&topology.edge_layers.source_way_ids)
            .map(|(edge, &source_way_id)| (edge.from.0, edge.to.0, source_way_id))
            .collect(),
        edge_rank: acceleration.edge_rank.into_vec(),
    };
    timer.lap("load previous build");

    if !matches!(options.input, DatasetUpdateInput::Compaction(_))
        && (manifest.source_paths.len() > 1 || !manifest.road_classes.is_empty())
    {
        bail!(
            "dataset '{}' was imported from several extracts or with `--road-classes`; \
             `dataset update` cannot change such a dataset: import it again",
            options.dataset_id
        );
    }
    let (state, kind, inputs, changed_objects) = match &options.input {
        DatasetUpdateInput::OsmChanges(files) => {
            if files.is_empty() {
                bail!("dataset update needs at least one change file");
            }
            let mut state = OsmSourceState::from_snapshot(snapshot, &topology)?;
            drop(topology);
            let mut changed = ChangedObjects::default();
            for file in files {
                emit_progress(
                    &mut progress,
                    DatasetImportStage::ApplyChanges,
                    None,
                    format!("Applying {}", file.display()),
                );
                let summary = state.apply_changes(effective_changes(read_osm_change_file(file)?));
                changed.nodes += summary.nodes;
                changed.ways += summary.ways;
                changed.relations += summary.relations;
            }
            let base_path = PathBuf::from(&manifest.source_path);
            let base = state.base().cloned();
            emit_progress(
                &mut progress,
                DatasetImportStage::ApplyChanges,
                None,
                "Reading objects the changes refer to".to_string(),
            );
            state.resolve(|| open_base(&base_path, base.as_ref()))?;
            timer.lap("apply changes");
            (state, "osm_change", files.clone(), Some(changed))
        }
        DatasetUpdateInput::Source(path) => {
            drop(topology);
            let size = source_size(path)?;
            let state = OsmSourceState::scan_pbf(path, &mut progress)?;
            manifest.source_path = path.display().to_string();
            manifest.source_paths = vec![manifest.source_path.clone()];
            manifest.source_size_bytes = size;
            timer.lap("scan source");
            (state, "source", vec![path.clone()], None)
        }
        DatasetUpdateInput::Compaction(_) => {
            let state = OsmSourceState::from_snapshot(snapshot, &topology)?;
            drop(topology);
            timer.lap("restore source");
            (state, "compaction", Vec::new(), None)
        }
    };

    let refs = DatasetBundleRefs::new(paths, &manifest.dataset_id);
    let source_node_ids = state.topology_node_ids();
    let removal = compaction.map(|options| {
        emit_progress(
            &mut progress,
            DatasetImportStage::BuildTopology,
            None,
            format!(
                "Selecting shape nodes to remove within {} m",
                options.tolerance_m
            ),
        );
        state.shape_node_removal(options)
    });
    let topology_node_ids = match &removal {
        Some(removal) => removal.kept_ids(&source_node_ids),
        None => source_node_ids.clone(),
    };
    state.write_snapshot(
        Path::new(&refs.source.path),
        refs.topology.bundle_id.clone(),
        topology_node_ids.clone(),
        &enrichment,
    )?;
    let scan = state.into_scan_output(source_node_ids, enrichment.admin_boundaries.is_none());
    timer.lap("write source snapshot");
    let ordering = manifest.acceleration_ordering.clone().unwrap_or_else(|| {
        // Datasets without an ordering record measure against the build
        // they had.
        AccelerationOrdering {
            ordered_at: manifest.imported_at.clone(),
            edge_count: previous.edge_rank.len() as u64,
            shortcut_arc_count: manifest
                .acceleration_stats
                .as_ref()
                .map(|stats| stats.shortcut_arc_count)
                .unwrap_or_default(),
            patched_updates: 0,
        }
    });
    let rebuilt = rebuild_dataset(
        scan,
        &topology_node_ids,
        &previous,
        Path::new(&manifest.source_path),
        &enrichment,
        removal.as_ref(),
        refs.topology.bundle_id.clone(),
        &ordering,
        options.reorder,
        &mut timer,
        &mut progress,
    )
    .inspect_err(|_| {
        let _ = std::fs::remove_file(&refs.source.path);
    })?;
    let elevation_bundle = write_dataset_bundles(
        &refs,
        &rebuilt.topology,
        &rebuilt.names,
        &rebuilt.acceleration,
        rebuilt.dem.as_ref(),
        &mut progress,
    )?;
    timer.lap("write bundles");

    let updated_at = now_rfc3339()?;
    let stats = rebuilt.acceleration.stats.clone();
    let edge_count = rebuilt.topology.edge_count() as u64;
    let fill_growth = ordering.fill_growth(edge_count, stats.shortcut_arc_count);
    manifest.acceleration_ordering = Some(if rebuilt.reordered {
        AccelerationOrdering {
            ordered_at: updated_at.clone(),
            edge_count,
            shortcut_arc_count: stats.shortcut_arc_count,
            patched_updates: 0,
        }
    } else {
        AccelerationOrdering {
            patched_updates: ordering.patched_updates + 1,
            ..ordering.clone()
        }
    });
    manifest.topology_bundle = Some(refs.topology);
    manifest.edge_name_bundle = Some(refs.edge_names);
    manifest.acceleration_bundle = Some(refs.acceleration);
    manifest.elevation_bundle = elevation_bundle;
    manifest.source_snapshot_bundle = Some(refs.source);
    manifest.topology_meta = Some(rebuilt.meta);
    manifest.compaction = rebuilt.compaction;
    manifest.acceleration_stats = Some(stats);
    match kind {
        "osm_change" => {
            let files = inputs.iter().map(|path| path.display().to_string());
            manifest.change_files.extend(files);
        }
        "source" => manifest.change_files.clear(),
        _ => {}
    }
    manifest.last_update = Some(DatasetUpdateRecord {
        updated_at,
        kind: kind.to_string(),
        inputs: inputs
            .iter()
            .map(|path| path.display().to_string())
            .collect(),
        reused_edge_states: rebuilt.patched.reused as u64,
        inserted_edge_states: rebuilt.patched.inserted as u64,
        reordered: rebuilt.reordered,
        fill_growth,
        elapsed_s: started.elapsed().as_secs_f64(),
    });
    emit_progress(
        &mut progress,
        DatasetImportStage::WriteManifest,
        None,
        format!("Writing dataset manifest for '{}'", manifest.dataset_id.0),
    );
    write_dataset_manifest(paths, &manifest)?;
    timer.lap("write manifest");
    emit_progress(
        &mut progress,
        DatasetImportStage::Complete,
        Some(100.0),
        format!(
            "Updated dataset '{}' to {} directed edges",
            manifest.dataset_id.0, edge_count
        ),
    );

    Ok(DatasetUpdateReport {
        manifest,
        changed_objects,
        patched_shortcut_arc_count: rebuilt.patched_shortcut_arc_count,
        patched_fill_growth: ordering.fill_growth(edge_count, rebuilt.patched_shortcut_arc_count),
        stage_seconds: timer.stages,
    })
}

/// What an update keeps from the previous build: the OSM ids of its
/// topology nodes, its edge states and their CCH ranks.
pub(crate) struct PreviousBuild {
    pub(crate) topology_node_ids: Vec<i64>,
    /// Tail node, head node and source way of every edge state.
    pub(crate) edges: Vec<(u32, u32, i64)>,
    pub(crate) edge_rank: Vec<u32>,
}

pub(crate) struct RebuiltDataset {
    pub(crate) topology: TopologyBundle,
    pub(crate) names: EdgeNameBundle,
    pub(crate) meta: TopologyBundleMeta,
    pub(crate) acceleration: DatasetAccelerationBundle,
    /// The cropped DEM when the dataset samples one.
    pub(crate) dem: Option<DemRaster>,
    pub(crate) patched: PatchedOrder,
    pub(crate) patched_shortcut_arc_count: u64,
    pub(crate) reordered: bool,
    pub(crate) compaction: Option<netweevil_persist::manifest::DatasetCompaction>,
}

/// Builds the topology of `scan`, whose topology nodes have the OSM ids
/// `topology_node_ids` (the scan's nodes without those of `removal`), and
/// its CCH from the previous build's order, reordering from scratch as
/// `policy` decides.
pub(crate) fn rebuild_dataset(
    scan: ScanOutput,
    topology_node_ids: &[i64],
    previous: &PreviousBuild,
    source_path: &Path,
    enrichment: &EnrichmentInputs,
    removal: Option<&ShapeNodeRemoval>,
    topology_bundle_id: CacheBundleId,
    ordering: &AccelerationOrdering,
    policy: ReorderPolicy,
    timer: &mut StageTimer,
    progress: &mut impl FnMut(DatasetImportProgress),
) -> Result<RebuiltDataset> {
    let built = build_enriched_topology(
        source_path,
        scan,
        SourceFormat::OsmPbf,
        enrichment,
        removal,
        progress,
    )?;
    emit_warnings(&built.warnings, progress);
    let compaction = built.compaction;
    let (topology, names, meta, dem) = (built.bundle, built.names, built.meta, built.dem);
    timer.lap("build topology");

    let states = RoadStates::new(&topology);
    let patched = patch_edge_order(
        &states,
        &previous_ranks(previous, &topology, topology_node_ids),
    )?;
    timer.lap("patch order");
    emit_progress(
        progress,
        DatasetImportStage::BuildAcceleration,
        Some(0.0),
        format!(
            "Contracting with the previous order: {} edge states reused, {} inserted",
            patched.reused, patched.inserted
        ),
    );
    let mut acceleration = build_with_order(
        &states.graph,
        topology_bundle_id.clone(),
        patched.order.clone(),
        progress,
    )?;
    timer.lap("contract");
    let patched_shortcut_arc_count = acceleration.stats.shortcut_arc_count;
    let growth = ordering.fill_growth(topology.edge_count() as u64, patched_shortcut_arc_count);
    let reordered = match policy {
        ReorderPolicy::Always => true,
        ReorderPolicy::Never => false,
        ReorderPolicy::Auto { max_fill_growth } => growth > max_fill_growth,
    };
    if reordered {
        emit_progress(
            progress,
            DatasetImportStage::BuildAcceleration,
            Some(0.0),
            format!(
                "Ordering {} edge states by nested dissection (patched fill growth {growth:.3})",
                topology.edge_count()
            ),
        );
        // The patched hierarchy is replaced; release it first.
        drop(acceleration);
        let RoadStates { graph, midpoints } = states;
        let order = nested_dissection_order(&graph, midpoints)?;
        timer.lap("reorder");
        acceleration = build_with_order(&graph, topology_bundle_id, order, progress)?;
        timer.lap("contract reordered");
    }
    Ok(RebuiltDataset {
        topology,
        names,
        meta,
        acceleration,
        dem,
        patched,
        patched_shortcut_arc_count,
        reordered,
        compaction,
    })
}

/// The previous CCH rank of every edge state of `topology`.
///
/// Edge states are identified by source way, OSM tail and head node, and
/// occurrence (a way can repeat a node pair). States that lost that identity
/// (way splits and merges) fall back to an unclaimed previous state over the
/// same node pair. Unmatched states are new.
pub(crate) fn previous_ranks(
    previous: &PreviousBuild,
    topology: &TopologyBundle,
    topology_node_ids: &[i64],
) -> Vec<Option<u32>> {
    let keys = |node_ids: &[i64], tails_heads_ways: &mut dyn Iterator<Item = (u32, u32, i64)>| {
        let mut occurrences = FxHashMap::<(i64, i64, i64), u32>::default();
        tails_heads_ways
            .map(|(from, to, way)| {
                let pair = (way, node_ids[from as usize], node_ids[to as usize]);
                let occurrence = occurrences.entry(pair).or_default();
                *occurrence += 1;
                (pair, *occurrence)
            })
            .collect::<Vec<_>>()
    };
    let previous_keys = keys(
        &previous.topology_node_ids,
        &mut previous.edges.iter().copied(),
    );
    let mut by_identity = FxHashMap::default();
    by_identity.reserve(previous_keys.len());
    for (edge, key) in previous_keys.iter().enumerate() {
        by_identity.insert(*key, edge as u32);
    }
    let current_keys = keys(
        topology_node_ids,
        &mut topology
            .edge_layers
            .routing
            .iter()
            .zip(&topology.edge_layers.source_way_ids)
            .map(|(edge, &source_way_id)| (edge.from.0, edge.to.0, source_way_id)),
    );
    let mut ranks = current_keys
        .iter()
        .map(|key| by_identity.remove(key))
        .collect::<Vec<_>>();
    let mut by_node_pair = FxHashMap::<(i64, i64), Vec<u32>>::default();
    for (((_, from, to), _), edge) in by_identity {
        by_node_pair.entry((from, to)).or_default().push(edge);
    }
    for list in by_node_pair.values_mut() {
        // Deterministic claims, highest previous edge last.
        list.sort_unstable_by(|left, right| right.cmp(left));
    }
    for (rank, ((_, from, to), _)) in ranks.iter_mut().zip(&current_keys) {
        if rank.is_none() {
            *rank = by_node_pair
                .get_mut(&(*from, *to))
                .and_then(|edges| edges.pop());
        }
    }
    ranks
        .into_iter()
        .map(|edge| edge.map(|edge| previous.edge_rank[edge as usize]))
        .collect()
}

/// The boundaries file and DEM the dataset was built with, after checking
/// that they are still there: an update must apply the inputs a full import
/// would use.
fn verified_enrichment(enrichment: &EnrichmentInputs) -> Result<EnrichmentInputs> {
    let check = |what: &str, path: &Path| -> Result<()> {
        if !path.exists() {
            bail!(
                "the {what} {} the dataset was built with is missing; re-import the dataset",
                path.display()
            );
        }
        Ok(())
    };
    if let Some(path) = &enrichment.admin_boundaries {
        check("admin boundaries file", path)?;
    }
    if let Some(dem) = &enrichment.dem {
        check("DEM", &dem.path)?;
    }
    Ok(enrichment.clone())
}

/// Records wall-clock time per update stage.
pub(crate) struct StageTimer {
    last: Instant,
    pub(crate) stages: Vec<(&'static str, f64)>,
}

impl StageTimer {
    pub(crate) fn new() -> Self {
        Self {
            last: Instant::now(),
            stages: Vec::new(),
        }
    }

    pub(crate) fn lap(&mut self, stage: &'static str) {
        let now = Instant::now();
        self.stages
            .push((stage, now.duration_since(self.last).as_secs_f64()));
        self.last = now;
    }
}

#[cfg(test)]
mod tests;
