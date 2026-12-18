mod fetch;

use std::path::PathBuf;

use anyhow::{Context, Result};
use clap::{Args, Subcommand, ValueEnum};
use netweevil_core::SourceFormat;
use netweevil_ingest::{
    CompactionOptions, DEFAULT_COMPACTION_TOLERANCE_M, DEFAULT_MAX_FILL_GROWTH,
    DatasetImportOptions, DatasetImportProgress, DatasetImportStage, DatasetUpdateInput,
    DatasetUpdateOptions, DemImportOptions, ReorderPolicy, audit_geopackage_dataset,
    import_dataset, load_gpkg_mapping, return_freed_memory_early, update_dataset,
};
use netweevil_persist::{WorkspacePaths, read_dataset_manifests, read_topology_bundle};

pub(crate) use fetch::{DatasetFetchArgs, dataset_fetch};

#[derive(Subcommand, Debug)]
pub(crate) enum DatasetCommand {
    /// Import a road network from OSM, Overture or GeoPackage sources.
    Import(DatasetImportArgs),
    /// Download an OSM extract from Geofabrik or a URL, and optionally
    /// import it.
    Fetch(DatasetFetchArgs),
    /// Apply OSM change files or a newer extract to an imported OSM dataset.
    ///
    /// The update reuses the CCH elimination order of the dataset.
    Update(DatasetUpdateArgs),
    /// Rebuild an imported OSM dataset with shape nodes removed within a
    /// tolerance, or with every source node restored.
    ///
    /// The rebuild reads the source snapshot of the dataset, not the
    /// extract, and orders the CCH again.
    Compact(DatasetCompactArgs),
    /// Compare a GeoPackage dataset with its source files.
    Audit(DatasetAuditArgs),
    /// List the imported datasets.
    List,
    /// List the states that a dataset had before edits were applied to it.
    States {
        /// Id of the dataset.
        dataset: String,
    },
    /// Make an earlier state of a dataset the present one.
    ///
    /// The present state is kept as a state too. A running API shows the
    /// change after a reload.
    Restore {
        /// Id of the dataset.
        dataset: String,
        /// Number of the state, as `dataset states` lists it.
        #[arg(long)]
        state: u32,
    },
}

pub(crate) fn dataset_states(paths: &WorkspacePaths, dataset: &str) -> Result<()> {
    let present = netweevil_persist::read_dataset_manifest(paths, dataset)?;
    let topology = |manifest: &netweevil_persist::manifest::DatasetManifest| {
        let bundle = manifest.topology_bundle.as_ref();
        bundle.map_or(String::new(), |bundle| bundle.bundle_id.0.clone())
    };
    let present = topology(&present);
    for state in netweevil_persist::dataset_states(paths, dataset)? {
        let topology = topology(&state.manifest);
        println!(
            "{}{} {} {topology}: {}",
            if topology == present { "*" } else { " " },
            state.state,
            state.saved_at,
            state.reason
        );
    }
    println!("present topology: {present}");
    Ok(())
}

pub(crate) fn dataset_restore(paths: &WorkspacePaths, dataset: &str, state: u32) -> Result<()> {
    netweevil_persist::restore_dataset_state(paths, dataset, state)?;
    println!("dataset '{dataset}' has state {state} again");
    println!(
        "compile the profiles again: run `netweevil profile compile`, or POST /v1/workspace/reload to a running API"
    );
    print_planner_check(paths, dataset, false)
}

#[derive(Args, Debug)]
pub(crate) struct DatasetImportArgs {
    /// OSM `.osm.pbf` extracts, an Overture transportation GeoParquet file,
    /// a directory of Overture parquet files, or GeoPackages. Several OSM
    /// extracts become one dataset.
    #[arg(required = true, num_args = 1..)]
    sources: Vec<PathBuf>,
    /// Id of the new dataset.
    #[arg(long)]
    name: String,
    /// Source format; detected from the path when omitted.
    #[arg(long, value_enum)]
    format: Option<SourceFormatArg>,
    /// GeoPackage field/semantic mapping (YAML or JSON).
    #[arg(long)]
    mapping: Option<PathBuf>,
    /// Country (admin_level 2) and state (admin_level 4) boundaries as
    /// GeoJSON or OSM PBF, used instead of the boundary relations in an OSM
    /// extract (for extracts that cut them).
    #[arg(long)]
    admin_boundaries: Option<PathBuf>,
    /// DEM (ESRI ASCII grid `.asc` or GeoTIFF) sampled for node heights and
    /// edge grades of OSM and Overture sources.
    #[arg(long)]
    dem: Option<PathBuf>,
    /// DEM CRS as `EPSG:<code>` or a `+proj=` definition; GeoTIFFs normally
    /// carry their own, ASCII grids default to longitude/latitude.
    #[arg(long, requires = "dem")]
    dem_crs: Option<String>,
    /// Vertical datum label recorded with DEM heights (for example `HKPD`).
    #[arg(long, requires = "dem")]
    dem_vertical_datum: Option<String>,
    /// Make the dataset smaller in memory and on disk. `--compact` removes
    /// the shape nodes whose removal moves the geometry by at most
    /// `--tolerance-m`. `--compact=junction` removes every node that is not
    /// a junction: an edge then runs from junction to junction and keeps
    /// its shape as a polyline within `--tolerance-m`. Junctions, turn
    /// restrictions and edge lengths are kept in both modes.
    #[arg(
        long,
        value_enum,
        value_name = "MODE",
        num_args = 0..=1,
        require_equals = true,
        default_missing_value = "tolerance"
    )]
    compact: Option<CompactModeArg>,
    /// Largest distance in metres that `--compact` may move the geometry
    /// between two kept nodes.
    #[arg(long, requires = "compact", default_value_t = DEFAULT_COMPACTION_TOLERANCE_M)]
    tolerance_m: f64,
    /// Import an OSM extract even when it is estimated to need more memory
    /// than this machine has. Without this flag such an import stops before
    /// it starts and reports both numbers.
    #[arg(long)]
    skip_memory_check: bool,
    /// Keep only these road classes of an OSM extract, separated by commas:
    /// `motorway`, `trunk`, `primary`, `secondary`, `tertiary`,
    /// `residential`, `service`, `track`, `path`, `ferry`. A class includes
    /// its link roads. Without this flag the import keeps every class.
    #[arg(long, value_delimiter = ',', value_name = "CLASSES")]
    road_classes: Vec<RoadClassArg>,
}

/// A road class on the command line.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RoadClassArg {
    Motorway,
    Trunk,
    Primary,
    Secondary,
    Tertiary,
    Residential,
    Service,
    Track,
    Path,
    Ferry,
}

impl From<RoadClassArg> for netweevil_core::RoadClass {
    fn from(value: RoadClassArg) -> Self {
        match value {
            RoadClassArg::Motorway => Self::Motorway,
            RoadClassArg::Trunk => Self::Trunk,
            RoadClassArg::Primary => Self::Primary,
            RoadClassArg::Secondary => Self::Secondary,
            RoadClassArg::Tertiary => Self::Tertiary,
            RoadClassArg::Residential => Self::Residential,
            RoadClassArg::Service => Self::Service,
            RoadClassArg::Track => Self::Track,
            RoadClassArg::Path => Self::Path,
            RoadClassArg::Ferry => Self::Ferry,
        }
    }
}

/// Compaction mode on the command line.
#[derive(clap::ValueEnum, Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CompactModeArg {
    /// Remove shape nodes within the tolerance; edges are straight.
    Tolerance,
    /// Keep only junctions as nodes; edges keep a polyline within the
    /// tolerance.
    Junction,
}

impl From<CompactModeArg> for netweevil_ingest::CompactionMode {
    fn from(mode: CompactModeArg) -> Self {
        match mode {
            CompactModeArg::Tolerance => Self::Tolerance,
            CompactModeArg::Junction => Self::Junction,
        }
    }
}

#[derive(Args, Debug)]
pub(crate) struct DatasetCompactArgs {
    /// Id of an imported OSM dataset.
    #[arg(long)]
    dataset: String,
    /// Largest distance in metres that the geometry between two kept
    /// nodes may move.
    #[arg(long, default_value_t = DEFAULT_COMPACTION_TOLERANCE_M, conflicts_with = "restore")]
    tolerance_m: f64,
    /// `tolerance` removes shape nodes within the tolerance. `junction`
    /// keeps only junctions as nodes and gives each edge a polyline.
    #[arg(
        long,
        value_enum,
        default_value = "tolerance",
        conflicts_with = "restore"
    )]
    mode: CompactModeArg,
    /// Rebuild with every source node instead of compacting.
    #[arg(long)]
    restore: bool,
}

#[derive(Args, Debug)]
#[command(group(
    clap::ArgGroup::new("input").required(true).args(["diff", "source"])
))]
pub(crate) struct DatasetUpdateArgs {
    /// Id of an imported OSM dataset.
    #[arg(long)]
    dataset: String,
    /// osmChange file (`.osc` or `.osc.gz`); repeat to apply several in
    /// order.
    #[arg(long, num_args = 1..)]
    diff: Vec<PathBuf>,
    /// A newer `.osm.pbf` extract of the same area, used instead of change
    /// files.
    #[arg(long)]
    source: Option<PathBuf>,
    /// `auto` patches the previous CCH order and runs a full nested
    /// dissection when the shortcut fill grows past `--max-fill-growth`;
    /// `always` reorders from scratch; `never` always patches.
    #[arg(long, value_enum, default_value_t = ReorderArg::Auto)]
    reorder: ReorderArg,
    /// Shortcuts per edge state relative to the last full ordering above
    /// which `--reorder auto` reorders.
    #[arg(long, default_value_t = DEFAULT_MAX_FILL_GROWTH)]
    max_fill_growth: f64,
    /// Store new versions of the scenarios, parts and plans that name edges
    /// by id. Without it the command only reports changes that differ.
    #[arg(long)]
    migrate_scenarios: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum ReorderArg {
    Auto,
    Always,
    Never,
}

#[derive(Args, Debug)]
pub(crate) struct DatasetAuditArgs {
    /// Id of an imported GeoPackage dataset.
    #[arg(long)]
    dataset: String,
    /// Original GeoPackage source(s) to compare against the retained bundle.
    #[arg(long, required = true, num_args = 1..)]
    against: Vec<PathBuf>,
    /// GeoPackage field/semantic mapping (YAML or JSON) used at import.
    #[arg(long)]
    mapping: PathBuf,
    /// Emit the full machine-readable audit report.
    #[arg(long)]
    json: bool,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub(crate) enum SourceFormatArg {
    OsmPbf,
    Overture,
    Gpkg,
}

impl From<SourceFormatArg> for SourceFormat {
    fn from(value: SourceFormatArg) -> Self {
        match value {
            SourceFormatArg::OsmPbf => Self::OsmPbf,
            SourceFormatArg::Overture => Self::OvertureParquet,
            SourceFormatArg::Gpkg => Self::GeoPackage,
        }
    }
}

pub(crate) fn dataset_import(paths: &WorkspacePaths, args: DatasetImportArgs) -> Result<()> {
    return_freed_memory_early();
    if args.skip_memory_check {
        netweevil_ingest::set_memory_check(false);
    }
    let mut progress_line_len = 0_usize;
    let source_label = args
        .sources
        .iter()
        .map(|source| source.display().to_string())
        .collect::<Vec<_>>()
        .join(";");
    let manifest = import_dataset(
        paths,
        &args.sources,
        DatasetImportOptions {
            name: args.name,
            source: source_label,
            format: args.format.map(SourceFormat::from),
            mapping: args.mapping,
            admin_boundaries: args.admin_boundaries,
            dem: args.dem.map(|path| DemImportOptions {
                path,
                crs: args.dem_crs,
                vertical_datum: args.dem_vertical_datum,
            }),
            compaction: args.compact.map(|mode| CompactionOptions {
                tolerance_m: args.tolerance_m,
                mode: mode.into(),
            }),
            road_classes: args.road_classes.into_iter().map(Into::into).collect(),
        },
        |event| render_import_progress(&event, &mut progress_line_len),
    )?;
    let mut summary = format!(
        "imported dataset '{}' with {} nodes and {} directed edges",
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
            .unwrap_or_default(),
    );
    if let Some(stats) = manifest.acceleration_stats.as_ref() {
        summary.push_str(&format!(
            ", acceleration arcs {} ({} base, {} shortcuts)",
            stats.total_arc_count, stats.base_arc_count, stats.shortcut_arc_count
        ));
    }
    println!("{summary}");
    print_compaction(&manifest);
    Ok(())
}

fn print_compaction(manifest: &netweevil_persist::manifest::DatasetManifest) {
    let Some(compaction) = manifest.compaction.as_ref() else {
        return;
    };
    if compaction.mode == netweevil_ingest::CompactionMode::Junction {
        println!(
            "junction compaction at {} m: removed {} of {} nodes and {} of {} directed edges; {} interior points kept in edge polylines; largest deviation {:.3} m, largest shift along an edge {:.3} m; {} points kept to preserve crossings and {} to preserve turn classes",
            compaction.tolerance_m,
            compaction.removed_node_count,
            compaction.source_node_count,
            compaction.removed_edge_count,
            compaction.source_edge_count,
            compaction.shape_point_count,
            compaction.max_deviation_m,
            compaction.max_along_shift_m,
            compaction.crossing_kept_node_count,
            compaction.turn_kept_node_count,
        );
        return;
    }
    println!(
        "compaction at {} m: removed {} of {} nodes and {} of {} directed edges; largest deviation {:.3} m; {} nodes kept to preserve crossings and {} to preserve turn classes",
        compaction.tolerance_m,
        compaction.removed_node_count,
        compaction.source_node_count,
        compaction.removed_edge_count,
        compaction.source_edge_count,
        compaction.max_deviation_m,
        compaction.crossing_kept_node_count,
        compaction.turn_kept_node_count,
    );
}

pub(crate) fn dataset_compact(paths: &WorkspacePaths, args: DatasetCompactArgs) -> Result<()> {
    let mut progress_line_len = 0_usize;
    let report = update_dataset(
        paths,
        DatasetUpdateOptions {
            dataset_id: args.dataset,
            input: DatasetUpdateInput::Compaction((!args.restore).then_some(CompactionOptions {
                tolerance_m: args.tolerance_m,
                mode: args.mode.into(),
            })),
            // The edge set changes everywhere, so the previous order does
            // not carry over.
            reorder: ReorderPolicy::Always,
        },
        |event| render_import_progress(&event, &mut progress_line_len),
    )?;
    let manifest = &report.manifest;
    let meta = manifest.topology_meta.as_ref();
    println!(
        "rebuilt dataset '{}' with {} nodes and {} directed edges",
        manifest.dataset_id.0,
        meta.map(|meta| meta.node_count).unwrap_or_default(),
        meta.map(|meta| meta.edge_count).unwrap_or_default(),
    );
    print_compaction(manifest);
    println!(
        "compiled profiles for the previous build are stale: rerun `netweevil profile compile`, or POST /v1/workspace/reload to a running API"
    );
    // Compaction numbers every edge anew.
    print_planner_check(paths, &manifest.dataset_id.0, false)
}

pub(crate) fn dataset_update(paths: &WorkspacePaths, args: DatasetUpdateArgs) -> Result<()> {
    let mut progress_line_len = 0_usize;
    let input = match args.source {
        Some(source) => DatasetUpdateInput::Source(source),
        None => DatasetUpdateInput::OsmChanges(args.diff),
    };
    let reorder = match args.reorder {
        ReorderArg::Auto => ReorderPolicy::Auto {
            max_fill_growth: args.max_fill_growth,
        },
        ReorderArg::Always => ReorderPolicy::Always,
        ReorderArg::Never => ReorderPolicy::Never,
    };
    let report = update_dataset(
        paths,
        DatasetUpdateOptions {
            dataset_id: args.dataset,
            input,
            reorder,
        },
        |event| render_import_progress(&event, &mut progress_line_len),
    )?;
    let manifest = &report.manifest;
    let record = manifest
        .last_update
        .as_ref()
        .expect("an update records itself in the manifest");
    if let Some(changed) = report.changed_objects {
        println!(
            "applied changes to {} nodes, {} ways and {} relations",
            changed.nodes, changed.ways, changed.relations
        );
    }
    println!(
        "updated dataset '{}' to {} nodes and {} directed edges in {:.2} s",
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
            .unwrap_or_default(),
        record.elapsed_s
    );
    println!(
        "CCH order: {} edge states reused, {} inserted; patched order {} shortcuts (fill growth {:.4}){}",
        record.reused_edge_states,
        record.inserted_edge_states,
        report.patched_shortcut_arc_count,
        report.patched_fill_growth,
        if record.reordered {
            format!(
                "; reordered by nested dissection: {} shortcuts",
                manifest
                    .acceleration_stats
                    .as_ref()
                    .map(|stats| stats.shortcut_arc_count)
                    .unwrap_or_default()
            )
        } else {
            String::new()
        }
    );
    if let Some(ordering) = manifest.acceleration_ordering.as_ref() {
        println!(
            "updates since the last full ordering: {}",
            ordering.patched_updates
        );
    }
    let stages = report
        .stage_seconds
        .iter()
        .map(|(stage, seconds)| format!("{stage} {seconds:.2} s"))
        .collect::<Vec<_>>()
        .join(", ");
    println!("stages: {stages}");
    print_planner_check(paths, &manifest.dataset_id.0, args.migrate_scenarios)?;
    println!(
        "compiled profiles for the previous build are stale: rerun `netweevil profile compile`, or POST /v1/workspace/reload to a running API"
    );
    Ok(())
}

/// What the new build does to the stored scenarios.
fn print_planner_check(paths: &WorkspacePaths, dataset_id: &str, migrate: bool) -> Result<()> {
    let Some(found) = netweevil_api::check_planner_documents(paths, dataset_id, migrate)
        .context("checking the stored scenarios")?
    else {
        return Ok(());
    };
    println!(
        "scenario documents: {} checked, {} with changes that differ",
        found.checked,
        found.documents.len()
    );
    for document in &found.documents {
        let name = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
        for change in document["changes"].as_array().into_iter().flatten() {
            if change["status"] != "ok" {
                println!(
                    "{} '{}' version {}: change '{}' is {}",
                    name(&document["kind"]),
                    name(&document["id"]),
                    document["version"],
                    name(&change["change"]),
                    name(&change["status"])
                );
            }
        }
    }
    for saved in &found.saved {
        println!(
            "stored {} '{}' version {}",
            saved.kind.singular(),
            saved.id,
            saved.version
        );
    }
    Ok(())
}

pub(crate) fn dataset_audit(paths: &WorkspacePaths, args: DatasetAuditArgs) -> Result<()> {
    let manifest = read_dataset_manifests(paths)?
        .into_iter()
        .find(|manifest| manifest.dataset_id.0 == args.dataset)
        .ok_or_else(|| anyhow::anyhow!("dataset '{}' not found", args.dataset))?;
    if manifest.source_format != SourceFormat::GeoPackage {
        anyhow::bail!("dataset audit --against currently supports GeoPackage datasets only");
    }
    let bundle_ref = manifest
        .topology_bundle
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("dataset '{}' has no topology bundle", args.dataset))?;
    if let Some(compaction) = manifest.compaction.as_ref() {
        eprintln!(
            "dataset '{}' was compacted at {} m: the audit reports its removed shape nodes as geometry drift",
            args.dataset, compaction.tolerance_m
        );
    }
    let topology = read_topology_bundle(&bundle_ref.path)?;
    let mapping = load_gpkg_mapping(&args.mapping)?;
    let report = audit_geopackage_dataset(&topology, &args.against, &mapping)?;
    if args.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        println!(
            "dataset audit {}: {} retained features, {} source fields, {} segments; {} missing features, {} unexpected features, {} missing fields, {} unexpected fields, {} schema drifts, {} value drifts, {} geometry-order drifts, {} edge/attribute-link drifts, {} missing segments, {} unexpected segments",
            if report.passed { "passed" } else { "failed" },
            report.retained_feature_count,
            report.retained_field_count,
            report.compared_segment_count,
            report.missing_features.len(),
            report.unexpected_features.len(),
            report.missing_fields.len(),
            report.unexpected_fields.len(),
            report.attribute_schema_drifts.len(),
            report.attribute_drifts.len(),
            report.geometry_order_drifts.len(),
            report.edge_attribute_link_drift_count,
            report.missing_segments,
            report.unexpected_segments,
        );
    }
    if !report.passed {
        anyhow::bail!("dataset audit detected source retention or geometry drift");
    }
    Ok(())
}

fn render_import_progress(event: &DatasetImportProgress, last_line_len: &mut usize) {
    let mut line = format!("[{}] {}", event.stage.label(), event.message);
    if matches!(event.stage, DatasetImportStage::Complete) {
        line.push_str(" [done]");
    }
    let padding = last_line_len.saturating_sub(line.len());
    eprint!("\r{line}{:padding$}", "");
    // A warning keeps its line; other progress overwrites the last line.
    if matches!(event.stage, DatasetImportStage::Complete) || event.message.starts_with("Warning: ")
    {
        eprintln!();
        *last_line_len = 0;
    } else {
        *last_line_len = line.len();
    }
}

pub(crate) fn dataset_list(paths: &WorkspacePaths) -> Result<()> {
    for manifest in read_dataset_manifests(paths)? {
        println!(
            "{}\t{}\t{:?}\t{}{}",
            manifest.dataset_id.0,
            manifest.source_path,
            manifest.build_stage,
            manifest.imported_at,
            manifest
                .compaction
                .as_ref()
                .map(|compaction| match compaction.mode {
                    netweevil_ingest::CompactionMode::Tolerance => {
                        format!("\tcompacted at {} m", compaction.tolerance_m)
                    }
                    netweevil_ingest::CompactionMode::Junction => {
                        format!("\tcompacted to junctions at {} m", compaction.tolerance_m)
                    }
                })
                .unwrap_or_default()
        );
    }
    Ok(())
}
