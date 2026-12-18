use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use netweevil_core::{
    BuildStage, CacheBundleId, DatasetAccelerationBundle, DatasetId, EdgeNameBundle, RoadClass,
    SourceFormat, TopologyBundle,
};
use netweevil_persist::manifest::{AccelerationOrdering, BundleRef, DatasetManifest, now_rfc3339};
use netweevil_persist::{
    WorkspacePaths, write_acceleration_bundle, write_dataset_manifest, write_edge_name_bundle,
    write_elevation_raster, write_topology_bundle,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::acceleration::{RoadStates, build_dataset_acceleration_bundle_with_progress};
use crate::compact::CompactionOptions;
use crate::dem::DemRaster;
use crate::heap::release_freed;
use crate::memory_check::{check_import_memory, estimate_import_memory};
use crate::topology::{BuiltTopology, EnrichmentInputs, SnapshotTarget, build_topology_bundle};

#[derive(Debug, Clone, Default)]
pub struct DatasetImportOptions {
    pub name: String,
    pub source: String,
    /// Source file format; detected from the path when not set.
    pub format: Option<SourceFormat>,
    /// Required for GeoPackage sources; ignored by other readers.
    pub mapping: Option<PathBuf>,
    /// Admin boundaries (GeoJSON or OSM PBF) used instead of the
    /// `boundary=administrative` relations in an OSM extract, for extracts
    /// that cut country or state boundaries.
    pub admin_boundaries: Option<PathBuf>,
    /// DEM sampled for node heights and edge grades (OSM and Overture).
    pub dem: Option<DemImportOptions>,
    /// Remove shape nodes within a tolerance to shrink the network.
    pub compaction: Option<CompactionOptions>,
    /// Road classes that an OSM import keeps; empty keeps every class. A
    /// class includes its link roads (`motorway` keeps `motorway_link`).
    pub road_classes: Vec<RoadClass>,
}

/// A DEM to sample during import.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DemImportOptions {
    /// ESRI ASCII grid (`.asc`) or GeoTIFF.
    pub path: PathBuf,
    /// Raster CRS as `EPSG:<code>` or a `+proj=` definition; GeoTIFFs
    /// normally carry their own.
    pub crs: Option<String>,
    /// Vertical datum label recorded with the heights (`HKPD`, `EGM2008`).
    pub vertical_datum: Option<String>,
}

/// Tile edge length, in cells, of the stored elevation raster.
const ELEVATION_TILE_SIZE: u32 = 256;

/// Infers the source format from the path: a directory or a
/// `.parquet`/`.geoparquet` file is Overture GeoParquet, `.gpkg` is an OGC
/// GeoPackage, and anything else is treated as an OSM PBF extract.
pub fn detect_source_format(source_path: &Path) -> SourceFormat {
    if source_path.is_dir() {
        return SourceFormat::OvertureParquet;
    }
    match source_path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("parquet") | Some("geoparquet") => SourceFormat::OvertureParquet,
        Some("gpkg") => SourceFormat::GeoPackage,
        _ => SourceFormat::OsmPbf,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatasetImportStage {
    LoadPreviousBuild,
    ApplyChanges,
    ScanRoutableObjects,
    SampleElevation,
    BuildTopology,
    AssignRegions,
    BuildAcceleration,
    WriteTopologyBundle,
    WriteManifest,
    Complete,
}

impl DatasetImportStage {
    pub const fn label(self) -> &'static str {
        match self {
            Self::LoadPreviousBuild => "Load Previous Build",
            Self::ApplyChanges => "Apply Changes",
            Self::ScanRoutableObjects => "Scan Routable Objects",
            Self::SampleElevation => "Sample Elevation",
            Self::BuildTopology => "Build Topology",
            Self::AssignRegions => "Assign Regions",
            Self::BuildAcceleration => "Build Acceleration",
            Self::WriteTopologyBundle => "Write Topology Bundle",
            Self::WriteManifest => "Write Dataset Manifest",
            Self::Complete => "Complete",
        }
    }
}

#[derive(Debug, Clone)]
pub struct DatasetImportProgress {
    pub stage: DatasetImportStage,
    pub stage_percent: Option<f64>,
    pub message: String,
}

/// Imports one or more sources into a single dataset, reporting staged
/// progress through `progress`. Pass `|_| {}` when progress is not needed.
pub fn import_dataset<F>(
    paths: &WorkspacePaths,
    source_paths: &[PathBuf],
    options: DatasetImportOptions,
    mut progress: F,
) -> Result<DatasetManifest>
where
    F: FnMut(DatasetImportProgress),
{
    if source_paths.is_empty() {
        bail!("dataset import requires at least one source");
    }
    for source_path in source_paths {
        if !source_path.exists() {
            bail!("dataset source does not exist: {}", source_path.display());
        }
    }
    let source_format = options
        .format
        .unwrap_or_else(|| detect_source_format(&source_paths[0]));
    if source_format == SourceFormat::OvertureParquet && source_paths.len() != 1 {
        bail!("an Overture import takes one file or one directory");
    }
    if source_format != SourceFormat::OsmPbf && !options.road_classes.is_empty() {
        bail!("a road-class filter applies to OSM PBF sources only");
    }
    if source_paths
        .iter()
        .any(|path| detect_source_format(path) != source_format)
    {
        bail!("all dataset sources must use the selected source format");
    }
    let mapping = match (&options.mapping, source_format) {
        (Some(path), SourceFormat::GeoPackage) => Some(crate::load_gpkg_mapping(path)?),
        (None, SourceFormat::GeoPackage) => bail!("GeoPackage import requires `--mapping <path>`"),
        (Some(_), _) => bail!("an ingest mapping is only valid for GeoPackage sources"),
        (None, _) => None,
    };

    if let Some(compaction) = &options.compaction {
        compaction.validate()?;
    }

    let size = source_paths
        .iter()
        .map(|path| source_size(path))
        .sum::<Result<u64>>()?;
    // An import that cannot fit stops here, with the two numbers, and not
    // later when the operating system kills the process.
    let compaction_mode = options.compaction.map(|compaction| compaction.mode);
    if crate::memory_check::memory_check()
        && let Some(estimate) =
            estimate_import_memory(size, source_format, compaction_mode, &options.road_classes)
        && let Some(limit) = netweevil_core::memory_limit()
        && let Some(warning) = check_import_memory(estimate, limit, compaction_mode)?
    {
        emit_progress(
            &mut progress,
            DatasetImportStage::ScanRoutableObjects,
            None,
            format!("Warning: {warning}"),
        );
    }
    let enrichment = EnrichmentInputs {
        admin_boundaries: options.admin_boundaries.clone(),
        dem: options.dem.clone(),
    };
    let dataset_id = DatasetId::new(options.name);
    let bundles = DatasetBundleRefs::new(paths, &dataset_id);
    let snapshot_path = Path::new(&bundles.source.path);
    let built = build_topology_bundle(
        source_paths,
        size,
        source_format,
        mapping.as_ref(),
        &enrichment,
        options.compaction,
        (!options.road_classes.is_empty()).then_some(options.road_classes.as_slice()),
        SnapshotTarget {
            path: snapshot_path,
            topology_bundle_id: bundles.topology.bundle_id.clone(),
        },
        &mut progress,
    )
    .inspect_err(|_| {
        let _ = std::fs::remove_file(snapshot_path);
    })?;
    emit_warnings(&built.warnings, &mut progress);
    // Every large part is written and released before the next one is
    // built: the hierarchy build needs only the edge states.
    let BuiltTopology {
        bundle: topology,
        names,
        meta,
        source_snapshot_written,
        dem,
        compaction,
        ..
    } = built;
    let written = (|| {
        let elevation_bundle =
            write_topology_bundles(&bundles, &topology, &names, dem.as_ref(), &mut progress)?;
        drop((names, dem));
        let states = RoadStates::new(&topology);
        drop(topology);
        release_freed();
        let acceleration = build_dataset_acceleration_bundle_with_progress(
            states,
            bundles.topology.bundle_id.clone(),
            &mut progress,
        )?;
        write_acceleration(&bundles, &acceleration, &mut progress)?;
        anyhow::Ok((elevation_bundle, acceleration.stats))
    })();
    let (elevation_bundle, acceleration_stats) = written.inspect_err(|_| bundles.remove_files())?;
    let imported_at = now_rfc3339()?;

    let manifest = DatasetManifest {
        dataset_id,
        label: options.source,
        source_path: source_paths[0].display().to_string(),
        source_paths: source_paths
            .iter()
            .map(|path| path.display().to_string())
            .collect(),
        source_size_bytes: size,
        source_format,
        build_stage: BuildStage::TopologyReady,
        topology_bundle: Some(bundles.topology),
        edge_name_bundle: Some(bundles.edge_names),
        acceleration_bundle: Some(bundles.acceleration),
        elevation_bundle,
        source_snapshot_bundle: source_snapshot_written.then_some(bundles.source),
        acceleration_ordering: Some(AccelerationOrdering {
            ordered_at: imported_at.clone(),
            edge_count: meta.edge_count,
            shortcut_arc_count: acceleration_stats.shortcut_arc_count,
            patched_updates: 0,
        }),
        topology_meta: Some(meta),
        acceleration_stats: Some(acceleration_stats),
        imported_at,
        last_update: None,
        change_files: Vec::new(),
        compaction,
        road_classes: options.road_classes,
    };

    emit_progress(
        &mut progress,
        DatasetImportStage::WriteManifest,
        None,
        format!("Writing dataset manifest for '{}'", manifest.dataset_id.0),
    );
    write_dataset_manifest(paths, &manifest)?;
    emit_progress(
        &mut progress,
        DatasetImportStage::Complete,
        Some(100.0),
        format!(
            "Imported dataset '{}' with {} nodes and {} directed edges",
            manifest.dataset_id.0,
            manifest
                .topology_meta
                .as_ref()
                .map(|meta| meta.node_count)
                .unwrap_or_default(),
            manifest
                .topology_meta
                .as_ref()
                .map(|meta| meta.edge_count)
                .unwrap_or_default()
        ),
    );
    Ok(manifest)
}

pub(crate) fn emit_warnings(warnings: &[String], progress: &mut impl FnMut(DatasetImportProgress)) {
    for warning in warnings {
        emit_progress(
            progress,
            DatasetImportStage::AssignRegions,
            None,
            format!("Warning: {warning}"),
        );
    }
}

/// Ids and paths of the bundles one build of a dataset writes. Every build
/// gets fresh ids, so compiled profiles never outlive the topology they were
/// built on and an update writes new files next to the ones a running API
/// may still be reading.
pub(crate) struct DatasetBundleRefs {
    pub(crate) topology: BundleRef,
    pub(crate) edge_names: BundleRef,
    pub(crate) acceleration: BundleRef,
    pub(crate) elevation: BundleRef,
    pub(crate) source: BundleRef,
}

impl DatasetBundleRefs {
    pub(crate) fn new(paths: &WorkspacePaths, dataset_id: &DatasetId) -> Self {
        let build = Uuid::new_v4().simple().to_string();
        let bundle = |dir: &Path, kind: &str| {
            let bundle_id = CacheBundleId::new(format!("{kind}-{}-{}", dataset_id.0, &build[..12]));
            let path = dir.join(format!("{}.bin", bundle_id.0));
            BundleRef {
                bundle_id,
                path: path.display().to_string(),
            }
        };
        Self {
            topology: bundle(&paths.topology_bundles_dir, "topology"),
            edge_names: bundle(&paths.edge_name_bundles_dir, "edge-names"),
            acceleration: bundle(&paths.acceleration_bundles_dir, "acceleration"),
            elevation: bundle(&paths.elevation_bundles_dir, "elevation"),
            source: bundle(&paths.source_bundles_dir, "source"),
        }
    }

    /// Removes whatever a failed build wrote.
    fn remove_files(&self) {
        for bundle in [
            &self.topology,
            &self.edge_names,
            &self.acceleration,
            &self.elevation,
            &self.source,
        ] {
            let _ = std::fs::remove_file(&bundle.path);
        }
    }
}

/// Writes the bundles of one dataset build besides the source snapshot,
/// which the build writes before its topology. Returns the reference of the
/// elevation raster when a DEM was sampled.
pub(crate) fn write_dataset_bundles(
    refs: &DatasetBundleRefs,
    topology: &TopologyBundle,
    names: &EdgeNameBundle,
    acceleration: &DatasetAccelerationBundle,
    dem: Option<&DemRaster>,
    progress: &mut impl FnMut(DatasetImportProgress),
) -> Result<Option<BundleRef>> {
    let elevation = write_topology_bundles(refs, topology, names, dem, progress)?;
    write_acceleration(refs, acceleration, progress)?;
    Ok(elevation)
}

fn announce_bundle(
    what: &str,
    bundle: &BundleRef,
    progress: &mut impl FnMut(DatasetImportProgress),
) {
    emit_progress(
        progress,
        DatasetImportStage::WriteTopologyBundle,
        None,
        format!("Writing {what} bundle {}", bundle.path),
    );
}

fn write_acceleration(
    refs: &DatasetBundleRefs,
    acceleration: &DatasetAccelerationBundle,
    progress: &mut impl FnMut(DatasetImportProgress),
) -> Result<()> {
    announce_bundle("acceleration", &refs.acceleration, progress);
    write_acceleration_bundle(&refs.acceleration.path, acceleration)
}

/// Writes the topology and edge-name bundles and, when a DEM was sampled,
/// the elevation raster, whose reference is returned.
fn write_topology_bundles(
    refs: &DatasetBundleRefs,
    topology: &TopologyBundle,
    names: &EdgeNameBundle,
    dem: Option<&DemRaster>,
    progress: &mut impl FnMut(DatasetImportProgress),
) -> Result<Option<BundleRef>> {
    announce_bundle("topology", &refs.topology, progress);
    write_topology_bundle(&refs.topology.path, topology)?;
    announce_bundle("edge-name", &refs.edge_names, progress);
    write_edge_name_bundle(&refs.edge_names.path, names)?;
    let (Some(dem), Some(summary)) = (dem, topology.elevation.dem.as_ref()) else {
        return Ok(None);
    };
    announce_bundle("elevation raster", &refs.elevation, progress);
    let (header, tiles) = dem.to_tiles(summary.source.clone(), ELEVATION_TILE_SIZE);
    write_elevation_raster(&refs.elevation.path, &header, &tiles)?;
    Ok(Some(refs.elevation.clone()))
}

/// Size of the dataset source: a single file, or every file of a directory
/// source.
pub(crate) fn source_size(source_path: &Path) -> Result<u64> {
    let metadata = std::fs::metadata(source_path)
        .with_context(|| format!("reading metadata for {}", source_path.display()))?;
    if !metadata.is_dir() {
        return Ok(metadata.len());
    }
    let mut total_size = 0_u64;
    for entry in std::fs::read_dir(source_path)
        .with_context(|| format!("reading directory {}", source_path.display()))?
    {
        total_size += source_size(&entry?.path())?;
    }
    Ok(total_size)
}

pub(crate) fn emit_progress(
    progress: &mut impl FnMut(DatasetImportProgress),
    stage: DatasetImportStage,
    stage_percent: Option<f64>,
    message: String,
) {
    progress(DatasetImportProgress {
        stage,
        stage_percent,
        message,
    });
}

pub(crate) struct PercentReporter {
    last_bucket: Option<u32>,
}

impl PercentReporter {
    pub(crate) fn starting_at_zero() -> Self {
        Self {
            last_bucket: Some(0),
        }
    }

    pub(crate) fn emit_if_needed<F>(
        &mut self,
        completed: u64,
        total: u64,
        stage: DatasetImportStage,
        progress: &mut impl FnMut(DatasetImportProgress),
        message: F,
    ) where
        F: FnOnce(f64) -> String,
    {
        if total == 0 {
            return;
        }
        let percent = ((completed as f64 / total as f64) * 100.0).clamp(0.0, 100.0);
        if percent >= 100.0 {
            return;
        }
        let bucket = (percent / 5.0).floor() as u32;
        if self.last_bucket == Some(bucket) {
            return;
        }
        self.last_bucket = Some(bucket);
        let quantized_percent = (bucket * 5) as f64;
        emit_progress(
            progress,
            stage,
            Some(quantized_percent),
            message(quantized_percent),
        );
    }
}
