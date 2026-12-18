use std::path::{Path, PathBuf};

use anyhow::{Result, bail};
use netweevil_core::{
    AdminBoundarySource, CacheBundleId, ConnectedComponentKind, ConnectedComponentsMeta,
    DemImportSummary, DirectedEdge, EDGE_FLAG_ROUNDABOUT, EDGE_FLAG_TARGET_TRAFFIC_SIGNAL,
    EdgeBasedTopology, EdgeId, EdgeNameBundle, EdgeShapesBuilder, NodeId, RoutingEdge, ShapePoint,
    TOPOLOGY_BUNDLE_SCHEMA_VERSION, TopologyBundle, TopologyBundleMeta, TopologyElevation,
    TopologyNode, VehicleRestriction, VehicleRestrictionTable,
};
use std::collections::BTreeMap;

use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use crate::admin::{AdminIndex, read_boundaries_file};
use crate::compact::{CompactionMode, CompactionOptions, ShapeNodeRemoval};
use crate::dem::{DemRaster, LonLatBounds};
use crate::elevation::{DemSampling, SegmentElevation, assign_node_elevations, segment_elevation};
use crate::guidance::GuidanceInterner;
use crate::heap::release_freed;
use crate::import::{
    DatasetImportProgress, DatasetImportStage, DemImportOptions, PercentReporter, emit_progress,
};
use crate::pbf::IdIndex;
use crate::restrictions::{RestrictionEdges, RestrictionWays, build_turn_restrictions};
use crate::scan::{PendingWay, ScanOutput};
use crate::source::OsmSourceState;
use crate::timezones::assign_timezones;
use netweevil_core::SourceFormat;
use rayon::prelude::*;

use columns::{EdgeColumnsBuilder, EdgeExtras};

/// Optional inputs that enrich nodes and edges beyond the network source.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct EnrichmentInputs {
    /// Boundaries file (GeoJSON or OSM PBF) replacing the extract's admin
    /// relations.
    pub(crate) admin_boundaries: Option<PathBuf>,
    /// DEM to sample.
    pub(crate) dem: Option<DemImportOptions>,
}

/// A topology built from a dataset source, plus what the import persists
/// next to it.
pub(crate) struct BuiltTopology {
    pub(crate) bundle: TopologyBundle,
    pub(crate) names: EdgeNameBundle,
    pub(crate) meta: TopologyBundleMeta,
    /// Whether the build wrote a source snapshot (OSM sources).
    pub(crate) source_snapshot_written: bool,
    /// The cropped DEM, for the runtime elevation raster.
    pub(crate) dem: Option<DemRaster>,
    pub(crate) warnings: Vec<String>,
    /// What compaction removed, when the build compacts.
    pub(crate) compaction: Option<netweevil_persist::manifest::DatasetCompaction>,
}

/// Where an OSM build writes its source snapshot: the snapshot file and the
/// id of the topology bundle it belongs to.
pub(crate) struct SnapshotTarget<'a> {
    pub(crate) path: &'a Path,
    pub(crate) topology_bundle_id: CacheBundleId,
}

/// Scans the dataset source and builds its topology. An OSM source writes
/// its snapshot to `snapshot` right after the scan and releases the source
/// state before the topology build.
pub(crate) fn build_topology_bundle(
    source_paths: &[PathBuf],
    source_size_bytes: u64,
    source_format: SourceFormat,
    mapping: Option<&crate::GeoPackageMapping>,
    enrichment: &EnrichmentInputs,
    compaction: Option<CompactionOptions>,
    road_classes: Option<&[netweevil_core::RoadClass]>,
    snapshot: SnapshotTarget<'_>,
    progress: &mut impl FnMut(DatasetImportProgress),
) -> Result<BuiltTopology> {
    let source_path = source_paths
        .first()
        .ok_or_else(|| anyhow::anyhow!("dataset import requires at least one source"))?;
    let mut source_snapshot_written = false;
    let mut removal = None;
    let scan = match source_format {
        SourceFormat::OsmPbf => {
            let state = OsmSourceState::scan_pbf_files(source_paths, road_classes, progress)?;
            let source_node_ids = state.topology_node_ids();
            removal = compaction.map(|options| {
                emit_compaction_progress(progress, options);
                state.shape_node_removal(options)
            });
            // The snapshot lists the nodes the topology keeps; removed
            // shape nodes are stored with the other source nodes.
            let topology_node_ids = match &removal {
                Some(removal) => removal.kept_ids(&source_node_ids),
                None => source_node_ids.clone(),
            };
            emit_progress(
                progress,
                DatasetImportStage::WriteTopologyBundle,
                None,
                format!("Writing source snapshot bundle {}", snapshot.path.display()),
            );
            state.write_snapshot(
                snapshot.path,
                snapshot.topology_bundle_id,
                topology_node_ids,
                enrichment,
            )?;
            source_snapshot_written = true;
            let scan =
                state.into_scan_output(source_node_ids, enrichment.admin_boundaries.is_none());
            release_freed();
            scan
        }
        SourceFormat::OvertureParquet => {
            crate::overture::scan_overture(source_path, source_size_bytes, progress)?
        }
        SourceFormat::GeoPackage => crate::geopackage::scan_geopackages(
            source_paths,
            mapping.ok_or_else(|| anyhow::anyhow!("GeoPackage import requires a mapping"))?,
            progress,
        )?,
    };
    if let (None, Some(options)) = (&removal, compaction) {
        emit_compaction_progress(progress, options);
        removal = Some(ShapeNodeRemoval::plan_scan(&scan, options));
    }
    let mut built = build_enriched_topology(
        source_path,
        scan,
        source_format,
        enrichment,
        removal.as_ref(),
        progress,
    )?;
    built.bundle.source_path = source_paths
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(";");
    built.source_snapshot_written = source_snapshot_written;
    Ok(built)
}

fn emit_compaction_progress(
    progress: &mut impl FnMut(DatasetImportProgress),
    options: CompactionOptions,
) {
    emit_progress(
        progress,
        DatasetImportStage::BuildTopology,
        None,
        match options.mode {
            CompactionMode::Tolerance => format!(
                "Selecting shape nodes to remove within {} m",
                options.tolerance_m
            ),
            CompactionMode::Junction => format!(
                "Selecting junctions and simplifying edge shapes within {} m",
                options.tolerance_m
            ),
        },
    );
}

/// Builds the topology of a scan and enriches it: DEM heights and grades,
/// timezones and admin areas. Imports and dataset updates share it, so an
/// update with the same inputs builds what a full import builds. `removal`
/// lists the shape nodes of the scan that the topology leaves out.
pub(crate) fn build_enriched_topology(
    source_path: &Path,
    scan: ScanOutput,
    source_format: SourceFormat,
    enrichment: &EnrichmentInputs,
    removal: Option<&ShapeNodeRemoval>,
    progress: &mut impl FnMut(DatasetImportProgress),
) -> Result<BuiltTopology> {
    let mut warnings = Vec::new();
    let bounds = node_bounds(&scan);
    let dem = match &enrichment.dem {
        None => None,
        Some(_) if source_format == SourceFormat::GeoPackage => bail!(
            "DEM sampling applies to OSM and Overture sources; GeoPackage imports keep their surveyed heights"
        ),
        Some(options) => {
            emit_progress(
                progress,
                DatasetImportStage::SampleElevation,
                Some(0.0),
                format!("Reading DEM {}", options.path.display()),
            );
            let bounds =
                bounds.ok_or_else(|| anyhow::anyhow!("the source has no nodes to sample"))?;
            Some(DemRaster::read(
                &options.path,
                options.crs.as_deref(),
                Some(bounds),
            )?)
        }
    };
    let (admin_source, boundaries, incomplete) = match &enrichment.admin_boundaries {
        Some(path) => {
            let (boundaries, incomplete) = read_boundaries_file(path)?;
            (
                AdminBoundarySource::File {
                    path: path.display().to_string(),
                },
                boundaries,
                incomplete,
            )
        }
        None => (
            AdminBoundarySource::SourceExtract,
            scan.admin_boundaries.clone(),
            scan.incomplete_admin_relations.clone(),
        ),
    };
    if let Some(first) = incomplete.first() {
        warnings.push(format!(
            "{} admin boundary relation(s) are incomplete in the boundaries source and were skipped (for example relation {first}); pass --admin-boundaries with complete boundaries",
            incomplete.len(),
        ));
    }

    let sampling = dem.as_ref().map(|dem| {
        let reference_lat = bounds.map_or(0.0, |bounds| (bounds.min_lat + bounds.max_lat) / 2.0);
        DemSampling::new(dem, reference_lat)
    });
    let (mut bundle, names, meta, compaction) =
        build_topology(source_path, scan, sampling.as_ref(), removal, progress)?;
    if let (Some(sampling), Some(options)) = (&sampling, &enrichment.dem)
        && let Some(summary) = bundle.elevation.dem.as_mut()
    {
        summary.source = sampling
            .dem
            .source_info(&options.path, options.vertical_datum.clone());
    }

    emit_progress(
        progress,
        DatasetImportStage::AssignRegions,
        None,
        format!("Assigning timezones to {} nodes", bundle.nodes.len()),
    );
    let (timezones, node_timezone) = assign_timezones(&bundle.nodes);
    bundle.regions.timezones = timezones;
    bundle.regions.node_timezone = node_timezone.into();
    let index = AdminIndex::new(boundaries);
    if !index.is_empty() {
        emit_progress(
            progress,
            DatasetImportStage::AssignRegions,
            None,
            format!(
                "Assigning administrative areas to {} nodes",
                bundle.nodes.len()
            ),
        );
        let (areas, node_areas) = index.assign(&bundle.nodes);
        bundle.regions.admin_source = Some(admin_source);
        bundle.regions.admin_areas = areas;
        bundle.regions.node_admin_area = node_areas.into();
    } else if enrichment.admin_boundaries.is_some() {
        warnings
            .push("the boundaries file contains no usable admin_level 2 or 4 areas".to_string());
    }

    Ok(BuiltTopology {
        bundle,
        names,
        meta,
        source_snapshot_written: false,
        dem,
        warnings,
        compaction,
    })
}

fn node_bounds(scan: &ScanOutput) -> Option<LonLatBounds> {
    let mut coords = scan.node_coords.values();
    let &(lon, lat, _) = coords.next()?;
    let mut bounds = LonLatBounds {
        min_lon: lon,
        min_lat: lat,
        max_lon: lon,
        max_lat: lat,
    };
    for &(lon, lat, _) in coords {
        bounds.min_lon = bounds.min_lon.min(lon);
        bounds.min_lat = bounds.min_lat.min(lat);
        bounds.max_lon = bounds.max_lon.max(lon);
        bounds.max_lat = bounds.max_lat.max(lat);
    }
    Some(bounds)
}

/// Builds a topology from a scan without DEM sampling.
pub(crate) fn build_topology_from_scan(
    source_path: &Path,
    scan: ScanOutput,
    progress: &mut impl FnMut(DatasetImportProgress),
) -> Result<(TopologyBundle, EdgeNameBundle, TopologyBundleMeta)> {
    let (bundle, names, meta, _) = build_topology(source_path, scan, None, None, progress)?;
    Ok((bundle, names, meta))
}

/// Builds a topology from a scan after removing its shape nodes within
/// the tolerance of `options`.
#[cfg(test)]
pub(crate) fn build_compacted_topology_from_scan(
    source_path: &Path,
    scan: ScanOutput,
    options: CompactionOptions,
) -> Result<(
    TopologyBundle,
    EdgeNameBundle,
    netweevil_persist::manifest::DatasetCompaction,
)> {
    let removal = ShapeNodeRemoval::plan_scan(&scan, options);
    let (bundle, names, _, compaction) =
        build_topology(source_path, scan, None, Some(&removal), &mut |_| {})?;
    Ok((bundle, names, compaction.expect("compaction summary")))
}

/// Builds the topology; with `dem`, node heights come from the DEM and every
/// edge carries a densified ascent/descent and its steepest grades. The
/// nodes of `removal` do not become topology nodes: the segments on either
/// side of one are measured on the source geometry and merged into one
/// edge.
pub(crate) fn build_topology(
    source_path: &Path,
    scan: ScanOutput,
    dem: Option<&DemSampling<'_>>,
    removal: Option<&ShapeNodeRemoval>,
    progress: &mut impl FnMut(DatasetImportProgress),
) -> Result<(
    TopologyBundle,
    EdgeNameBundle,
    TopologyBundleMeta,
    Option<netweevil_persist::manifest::DatasetCompaction>,
)> {
    let ScanOutput {
        pending_ways,
        restriction_candidates,
        mut node_coords,
        traffic_signal_nodes,
        junction_nodes,
        counts,
        feature_attributes,
        temporal_rule_sets,
        structure_ways,
        ..
    } = scan;
    let node_elevation_stats = dem.map(|sampling| {
        emit_progress(
            progress,
            DatasetImportStage::SampleElevation,
            None,
            format!("Sampling DEM heights for {} nodes", node_coords.len()),
        );
        assign_node_elevations(sampling, &mut node_coords, &pending_ways, &structure_ways)
    });
    let node_coordinate_count = node_coords.len();
    let (source_node_ids, coords) = node_coords.into_parts();
    // Segments are measured between source nodes; `topology_index` maps a
    // source node to its topology node, or `REMOVED_NODE`.
    let source_nodes = coords
        .into_iter()
        .map(|(lon, lat, z)| TopologyNode::new(lon, lat, z))
        .collect::<Vec<_>>();
    let topology_index = removal.map(|removal| {
        let mut next = 0_u32;
        source_node_ids
            .ids()
            .iter()
            .map(|id| {
                if removal.removed.contains(*id) {
                    REMOVED_NODE
                } else {
                    next += 1;
                    next - 1
                }
            })
            .collect::<Vec<_>>()
    });
    let topology_node_count = topology_index.as_ref().map_or(source_nodes.len(), |index| {
        index.iter().filter(|index| **index != REMOVED_NODE).count()
    });
    checked_u32(topology_node_count, "nodes")?;
    let names = distinct_names(&pending_ways);
    let routable_way_count = pending_ways.len();
    let restriction_ways = RestrictionWays::new(&restriction_candidates, &pending_ways, |id| {
        removal.is_none_or(|removal| !removal.removed.contains(id))
    });
    let edge_capacity = directed_edge_bound(&pending_ways, removal);

    emit_progress(
        progress,
        DatasetImportStage::BuildTopology,
        Some(0.0),
        format!(
            "Building topology from {} routable ways and {} node coordinates",
            routable_way_count, node_coordinate_count
        ),
    );
    let mut source_edge_count = 0_u64;

    let mut edges = EdgeColumnsBuilder::with_capacity(edge_capacity);
    let mut shapes = EdgeShapesBuilder::new();
    let mut shape_point_count = 0_u64;
    let mut guidance = GuidanceInterner::new();
    let mut vehicle_restrictions = VehicleRestrictionTableBuilder::default();
    // Steepest grades per edge (uphill, downhill), with a DEM only.
    let mut edge_max_uphill_permille = Vec::new();
    let mut edge_max_downhill_permille = Vec::new();
    let mut skipped_way_count = 0_u64;
    let mut build_reporter = PercentReporter::starting_at_zero();
    let mut way_index = 0;
    let mut remaining_ways = pending_ways.into_iter();
    loop {
        // Ways are released chunk by chunk once their edges exist.
        let chunk = remaining_ways.by_ref().take(WAY_CHUNK).collect::<Vec<_>>();
        if chunk.is_empty() {
            break;
        }
        // Segments are measured in parallel; edges are emitted in way order.
        let chunk_segments = chunk
            .par_iter()
            .map(|way| {
                way_segments(
                    way,
                    &source_node_ids,
                    &source_nodes,
                    topology_index.as_deref(),
                    removal
                        .filter(|removal| removal.mode == CompactionMode::Junction)
                        .map(|removal| &removal.shape_points),
                    dem,
                    &structure_ways,
                )
            })
            .collect::<Vec<_>>();
        for (way, (segments, source_segment_count)) in chunk.iter().zip(chunk_segments) {
            way_index += 1;
            source_edge_count += source_segment_count
                * (u64::from(way.has_forward_edge()) + u64::from(way.has_reverse_edge()));
            let name_index = way
                .name
                .as_ref()
                .and_then(|name| names.binary_search(name).ok())
                .map(|index| index as u32);

            if segments.is_empty() {
                skipped_way_count += 1;
                continue;
            }

            let total_length_m = segments.iter().map(|segment| segment.length_m as u64).sum();
            let segment_count = segments.len() as u32;
            for segment in segments {
                let Segment {
                    from_id,
                    to_id,
                    from_osm_id,
                    to_osm_id,
                    length_m,
                    profile,
                    shape,
                } = segment;
                let shape_row = (!shape.is_empty()).then(|| {
                    shape_point_count += shape.len() as u64;
                    shapes.push_row(&shape)
                });
                let SegmentElevation {
                    ascent_m,
                    descent_m,
                    ..
                } = profile;
                let duration_s =
                    apportioned_duration_s(way.duration_s, length_m, total_length_m, segment_count);
                let mut forward_flags = 0_u32;
                let mut reverse_flags = 0_u32;
                if way.is_roundabout {
                    forward_flags |= EDGE_FLAG_ROUNDABOUT;
                    reverse_flags |= EDGE_FLAG_ROUNDABOUT;
                }
                if traffic_signal_nodes.contains(&to_osm_id) {
                    forward_flags |= EDGE_FLAG_TARGET_TRAFFIC_SIGNAL;
                }
                if traffic_signal_nodes.contains(&from_osm_id) {
                    reverse_flags |= EDGE_FLAG_TARGET_TRAFFIC_SIGNAL;
                }

                if way.has_forward_edge() {
                    let edge_id = checked_u32(edges.len(), "directed edges")?;
                    if let Some(row) = shape_row {
                        shapes.set_edge(edge_id as usize, row, false);
                    }
                    vehicle_restrictions.add_edge(edge_id, &way.vehicle_restrictions);
                    let edge = DirectedEdge {
                        edge_id: EdgeId(edge_id),
                        from: from_id,
                        to: to_id,
                        source_way_id: way.osm_way_id,
                        length_m,
                        ascent_m,
                        descent_m,
                        feature_row: way.feature_row,
                        source_direction: 1,
                        temporal_rule_id: way.forward_temporal_rule_id,
                        duration_s,
                        road_class: way.road_class,
                        surface: way.surface,
                        smoothness: way.smoothness,
                        access_mask: way.forward_access_mask,
                        is_toll: way.is_toll,
                        max_speed_kph: way.forward_max_speed_kph,
                        lanes: way.forward_lanes,
                        name_index,
                        flags: forward_flags | way.forward_extra_flags,
                    };
                    edges.push(
                        &edge,
                        EdgeExtras {
                            highway: way.highway,
                            destination_only: way.forward_destination_only,
                            conditional_access: way.forward_conditional_access,
                        },
                    );
                    guidance.push_edge(
                        way.guidance.as_deref(),
                        true,
                        way.highway,
                        junction_nodes.get(&from_osm_id),
                    );
                    if dem.is_some() {
                        edge_max_uphill_permille.push(profile.max_uphill_permille);
                        edge_max_downhill_permille.push(profile.max_downhill_permille);
                    }
                }

                if way.has_reverse_edge() {
                    let edge_id = checked_u32(edges.len(), "directed edges")?;
                    if let Some(row) = shape_row {
                        shapes.set_edge(edge_id as usize, row, true);
                    }
                    vehicle_restrictions.add_edge(edge_id, &way.vehicle_restrictions);
                    let edge = DirectedEdge {
                        edge_id: EdgeId(edge_id),
                        from: to_id,
                        to: from_id,
                        source_way_id: way.osm_way_id,
                        length_m,
                        ascent_m: descent_m,
                        descent_m: ascent_m,
                        feature_row: way.feature_row,
                        source_direction: -1,
                        temporal_rule_id: way.reverse_temporal_rule_id,
                        duration_s,
                        road_class: way.road_class,
                        surface: way.surface,
                        smoothness: way.smoothness,
                        access_mask: way.reverse_access_mask,
                        is_toll: way.is_toll,
                        max_speed_kph: way.reverse_max_speed_kph,
                        lanes: way.reverse_lanes,
                        name_index,
                        flags: reverse_flags | way.reverse_extra_flags,
                    };
                    edges.push(
                        &edge,
                        EdgeExtras {
                            highway: way.highway,
                            destination_only: way.reverse_destination_only,
                            conditional_access: way.reverse_conditional_access,
                        },
                    );
                    guidance.push_edge(
                        way.guidance.as_deref(),
                        false,
                        way.highway,
                        junction_nodes.get(&to_osm_id),
                    );
                    if dem.is_some() {
                        let profile = profile.reversed();
                        edge_max_uphill_permille.push(profile.max_uphill_permille);
                        edge_max_downhill_permille.push(profile.max_downhill_permille);
                    }
                }
            }

            build_reporter.emit_if_needed(
                way_index as u64,
                routable_way_count as u64,
                DatasetImportStage::BuildTopology,
                progress,
                |percent| {
                    format!(
                        "Building topology {:.0}% ({}/{})",
                        percent, way_index, routable_way_count
                    )
                },
            );
        }
    }

    drop(remaining_ways);
    drop((traffic_signal_nodes, junction_nodes, structure_ways));
    let edge_name_bundle = guidance.finish(names);
    let mut edge_layers = edges.finish();
    edge_layers.vehicle_restrictions = vehicle_restrictions.finish();
    edge_layers.shapes = shapes.finish();
    // Topology nodes and their source ids: the source nodes that stay.
    let (nodes, node_ids) = match (topology_index, removal) {
        (Some(index), Some(removal)) => {
            let nodes = source_nodes
                .into_iter()
                .zip(index)
                .filter(|(_, index)| *index != REMOVED_NODE)
                .map(|(node, _)| node)
                .collect::<Vec<_>>();
            (
                nodes,
                IdIndex::from_sorted(removal.kept_ids(source_node_ids.ids())),
            )
        }
        _ => (source_nodes, source_node_ids),
    };

    emit_progress(
        progress,
        DatasetImportStage::BuildTopology,
        Some(100.0),
        format!(
            "Building edge-transition topology from {} directed edges",
            edge_layers.len()
        ),
    );
    let edge_based_topology = build_edge_based_topology(nodes.len(), &edge_layers.routing)?;

    emit_progress(
        progress,
        DatasetImportStage::BuildTopology,
        Some(100.0),
        format!(
            "Resolving {} turn restrictions",
            restriction_candidates.len()
        ),
    );
    let turn_restrictions = build_turn_restrictions(
        &restriction_candidates,
        &restriction_ways,
        &node_ids,
        &RestrictionEdges {
            routing: &edge_layers.routing,
            source_way_ids: &edge_layers.source_way_ids,
            node_first_out: &edge_based_topology.node_first_out,
            node_edge_order: &edge_based_topology.node_edge_order,
        },
    );
    drop((restriction_candidates, restriction_ways, node_ids));
    let spatial_index = build_spatial_index(&nodes);
    let components = label_weak_components(nodes.len(), &edge_layers.routing);

    let bundle = TopologyBundle {
        schema_version: TOPOLOGY_BUNDLE_SCHEMA_VERSION,
        source_path: source_path.display().to_string(),
        nodes: nodes.into(),
        edge_layers,
        turn_restrictions,
        names: Vec::new(),
        edge_based_topology,
        spatial_index,
        node_component_ids: components.node_component_ids.into(),
        // Every edge has the component of its tail node.
        edge_component_ids: Vec::new().into(),
        feature_attributes,
        temporal_rule_sets,
        regions: Default::default(),
        elevation: match (dem, node_elevation_stats) {
            (Some(sampling), Some(stats)) => TopologyElevation {
                dem: Some(DemImportSummary {
                    source: sampling.dem.source_info(source_path, None),
                    sample_spacing_m: sampling.spacing_m,
                    sampled_node_count: stats.sampled,
                    missing_node_count: stats.missing,
                    structure_node_count: stats.structure,
                }),
                edge_max_uphill_permille: edge_max_uphill_permille.into(),
                edge_max_downhill_permille: edge_max_downhill_permille.into(),
            },
            _ => TopologyElevation::default(),
        },
    };
    let meta = TopologyBundleMeta {
        node_count: bundle.nodes.len() as u64,
        edge_count: bundle.edge_count() as u64,
        turn_count: bundle.turn_restrictions.len() as u64,
        connected_components: Some(ConnectedComponentsMeta {
            kind: ConnectedComponentKind::Weak,
            component_count: components.component_count,
            largest_component_node_count: components.largest_component_node_count,
            largest_component_edge_count: components.largest_component_edge_count,
        }),
        source_node_count: counts.nodes,
        source_way_count: counts.ways,
        source_relation_count: counts.relations,
        routable_way_count: routable_way_count as u64,
        skipped_way_count,
    };
    let compaction = removal.map(|removal| netweevil_persist::manifest::DatasetCompaction {
        tolerance_m: removal.tolerance_m,
        mode: removal.mode,
        shape_point_count,
        max_along_shift_m: removal.max_along_shift_m,
        source_node_count: node_coordinate_count as u64,
        source_edge_count,
        candidate_node_count: removal.candidate_node_count,
        removed_node_count: node_coordinate_count as u64 - meta.node_count,
        removed_edge_count: source_edge_count - meta.edge_count,
        crossing_kept_node_count: removal.crossing_kept_node_count,
        turn_kept_node_count: removal.turn_kept_node_count,
        max_deviation_m: removal.max_deviation_m,
    });
    Ok((bundle, edge_name_bundle, meta, compaction))
}

/// [`build_topology`]'s topology index of a removed source node.
const REMOVED_NODE: u32 = u32::MAX;

/// Interns way-level restrictions into the sparse per-edge table. Edges are
/// added in index order, so rows stay sorted.
#[derive(Default)]
pub(crate) struct VehicleRestrictionTableBuilder {
    table: VehicleRestrictionTable,
    ids: FxHashMap<VehicleRestriction, u32>,
}

impl VehicleRestrictionTableBuilder {
    pub(crate) fn add_edge(&mut self, edge_id: u32, restrictions: &[VehicleRestriction]) {
        for restriction in restrictions {
            let next_id = self.table.restrictions.len() as u32;
            let id = *self.ids.entry(*restriction).or_insert_with(|| {
                self.table.restrictions.push(*restriction);
                next_id
            });
            self.table.edges.push(edge_id);
            self.table.edge_restrictions.push(id);
        }
    }

    pub(crate) fn finish(self) -> VehicleRestrictionTable {
        self.table
    }
}

/// The edge-transition graph of `edges`, after checking that its
/// transitions (one per edge entering a node and edge leaving it) fit the
/// graph's 32-bit offsets.
pub(crate) fn build_edge_based_topology(
    node_count: usize,
    edges: &[RoutingEdge],
) -> Result<EdgeBasedTopology> {
    let mut out_degree = vec![0_u64; node_count];
    for edge in edges {
        out_degree[edge.from.0 as usize] += 1;
    }
    let transitions = edges
        .iter()
        .map(|edge| out_degree[edge.to.0 as usize])
        .sum::<u64>();
    checked_u32(
        usize::try_from(transitions).unwrap_or(usize::MAX),
        "edge transitions",
    )?;
    Ok(EdgeBasedTopology::build(
        node_count,
        edges.len(),
        |edge_index| (edges[edge_index].from.0, edges[edge_index].to.0),
    ))
}

#[derive(Debug, Clone)]
struct WeakComponentLabels {
    node_component_ids: Vec<u32>,
    component_count: u32,
    largest_component_node_count: u64,
    largest_component_edge_count: u64,
}

fn label_weak_components(node_count: usize, edges: &[RoutingEdge]) -> WeakComponentLabels {
    let mut parent = (0..node_count as u32).collect::<Vec<_>>();
    let mut rank = vec![0_u8; node_count];

    for edge in edges {
        union_components(
            &mut parent,
            &mut rank,
            edge.from.0 as usize,
            edge.to.0 as usize,
        );
    }

    let mut root_to_component = BTreeMap::<u32, u32>::new();
    let mut node_counts = Vec::<u64>::new();
    let mut node_component_ids = vec![0_u32; node_count];

    for (node_index, component_slot) in node_component_ids.iter_mut().enumerate() {
        let root = find_component_root(&mut parent, node_index);
        let component_id = if let Some(&component_id) = root_to_component.get(&root) {
            component_id
        } else {
            let component_id = root_to_component.len() as u32;
            root_to_component.insert(root, component_id);
            node_counts.push(0);
            component_id
        };
        *component_slot = component_id;
        node_counts[component_id as usize] += 1;
    }

    let mut edge_counts = vec![0_u64; node_counts.len()];
    for edge in edges {
        edge_counts[node_component_ids[edge.from.0 as usize] as usize] += 1;
    }

    WeakComponentLabels {
        node_component_ids,
        component_count: node_counts.len() as u32,
        largest_component_node_count: node_counts.into_iter().max().unwrap_or_default(),
        largest_component_edge_count: edge_counts.into_iter().max().unwrap_or_default(),
    }
}

fn find_component_root(parent: &mut [u32], index: usize) -> u32 {
    // Iterative two-pass find with full path compression: long parent
    // chains on continent graphs would overflow the stack recursively.
    let mut root = index as u32;
    while parent[root as usize] != root {
        root = parent[root as usize];
    }
    let mut cursor = index as u32;
    while parent[cursor as usize] != root {
        let next = parent[cursor as usize];
        parent[cursor as usize] = root;
        cursor = next;
    }
    root
}

fn union_components(parent: &mut [u32], rank: &mut [u8], left: usize, right: usize) {
    let left_root = find_component_root(parent, left);
    let right_root = find_component_root(parent, right);
    if left_root == right_root {
        return;
    }

    let left_rank = rank[left_root as usize];
    let right_rank = rank[right_root as usize];
    if left_rank < right_rank {
        parent[left_root as usize] = right_root;
    } else if left_rank > right_rank {
        parent[right_root as usize] = left_root;
    } else if left_root <= right_root {
        parent[right_root as usize] = left_root;
        rank[left_root as usize] += 1;
    } else {
        parent[left_root as usize] = right_root;
        rank[right_root as usize] += 1;
    }
}

/// Routable ways measured per parallel batch of the topology build.
const WAY_CHUNK: usize = 1 << 14;

/// One segment of a way between consecutive distinct nodes that both have
/// coordinates.
struct Segment {
    from_id: NodeId,
    to_id: NodeId,
    from_osm_id: i64,
    to_osm_id: i64,
    length_m: u32,
    profile: SegmentElevation,
    /// Junction compaction: the removed nodes inside the segment that its
    /// polyline keeps, in way order, each with its share of the length.
    shape: Vec<ShapePoint>,
}

/// The segments of `way` and the number of source segments they were
/// measured from; `node_ids` are the source ids of `nodes`. With
/// `topology_index`, segment ends are topology nodes and the source
/// segments that meet at a removed node are merged: lengths, ascents and
/// descents add up and the steepest grades are kept.
fn way_segments(
    way: &PendingWay,
    node_ids: &IdIndex,
    nodes: &[TopologyNode],
    topology_index: Option<&[u32]>,
    shape_points: Option<&IdIndex>,
    dem: Option<&DemSampling<'_>>,
    structure_ways: &FxHashSet<i64>,
) -> (Vec<Segment>, u64) {
    let mut segments: Vec<Segment> = Vec::new();
    let mut source_segment_count = 0_u64;
    // Source length of the short pieces of the segment being merged that
    // round to zero metres on their own.
    let mut short_pieces_m = 0.0_f64;
    for pair in way.node_ids.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        if from == to {
            continue;
        }
        let (Some(from_index), Some(to_index)) = (node_ids.position(from), node_ids.position(to))
        else {
            continue;
        };
        let (from_node, to_node) = (&nodes[from_index], &nodes[to_index]);
        let (from_lon, from_lat, from_z) = (from_node.lon(), from_node.lat(), from_node.z());
        let (to_lon, to_lat, to_z) = (to_node.lon(), to_node.lat(), to_node.z());
        let exact_length_m = distance_3d_meters(from_lon, from_lat, from_z, to_lon, to_lat, to_z);
        let length_m = exact_length_m.round() as u32;
        source_segment_count += 1;
        let profile = match dem {
            Some(sampling) => segment_elevation(
                sampling,
                (from_lon, from_lat, from_z),
                (to_lon, to_lat, to_z),
                structure_ways.contains(&way.osm_way_id),
            ),
            None => {
                let (ascent_m, descent_m) = ascent_descent_meters(from_z, to_z);
                SegmentElevation {
                    ascent_m,
                    descent_m,
                    ..SegmentElevation::default()
                }
            }
        };
        let Some(topology_index) = topology_index else {
            segments.push(Segment {
                from_id: NodeId(from_index as u32),
                to_id: NodeId(to_index as u32),
                from_osm_id: from,
                to_osm_id: to,
                length_m,
                profile,
                shape: Vec::new(),
            });
            continue;
        };
        let short_piece_m = if length_m == 0 { exact_length_m } else { 0.0 };
        if topology_index[from_index] == REMOVED_NODE {
            // A removed node is inside one way, between two nodes with
            // coordinates, so the previous source segment ended at it.
            let merged = segments
                .last_mut()
                .expect("a removed node follows a segment of its way");
            debug_assert_eq!(merged.to_osm_id, from);
            if shape_points.is_some_and(|points| points.contains(from)) {
                // The share holds the length before the node until the
                // segment is complete.
                merged.shape.push(ShapePoint {
                    lon: from_lon,
                    lat: from_lat,
                    z: from_z,
                    share: f64::from(merged.length_m) + short_pieces_m,
                });
            }
            merged.to_osm_id = to;
            merged.to_id = NodeId(topology_index[to_index]);
            merged.length_m += length_m;
            short_pieces_m += short_piece_m;
            merged.profile = SegmentElevation {
                ascent_m: merged.profile.ascent_m + profile.ascent_m,
                descent_m: merged.profile.descent_m + profile.descent_m,
                max_uphill_permille: merged
                    .profile
                    .max_uphill_permille
                    .max(profile.max_uphill_permille),
                max_downhill_permille: merged
                    .profile
                    .max_downhill_permille
                    .max(profile.max_downhill_permille),
            };
        } else {
            short_pieces_m = short_piece_m;
            segments.push(Segment {
                from_id: NodeId(topology_index[from_index]),
                to_id: NodeId(topology_index[to_index]),
                from_osm_id: from,
                to_osm_id: to,
                length_m,
                profile,
                shape: Vec::new(),
            });
        }
        if topology_index[to_index] != REMOVED_NODE {
            // The merged segment is complete: add the pieces that rounded
            // to zero, which an unmerged edge takes from its coordinates.
            if let Some(merged) = segments.last_mut() {
                let total_m = f64::from(merged.length_m) + short_pieces_m;
                for point in &mut merged.shape {
                    point.share = if total_m > 0.0 {
                        (point.share / total_m).clamp(0.0, 1.0)
                    } else {
                        0.0
                    };
                }
                merged.length_m += short_pieces_m.round() as u32;
            }
            short_pieces_m = 0.0;
        }
    }
    (segments, source_segment_count)
}

/// Narrows a count or next id to the 32-bit ids topologies and CCH
/// hierarchies use, failing when the network exceeds them.
pub(crate) fn checked_u32(value: usize, what: &str) -> Result<u32> {
    u32::try_from(value).map_err(|_| {
        anyhow::anyhow!(
            "the network has more than {} {what}, the limit of 32-bit ids",
            u32::MAX
        )
    })
}

/// The distinct way names, sorted. A name's position is its name index.
fn distinct_names(ways: &[PendingWay]) -> Vec<String> {
    let mut names = ways
        .iter()
        .filter_map(|way| way.name.as_deref())
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    names.into_iter().map(str::to_string).collect()
}

/// An upper bound of the directed edges `ways` become, close enough to
/// reserve the edge columns once.
fn directed_edge_bound(ways: &[PendingWay], removal: Option<&ShapeNodeRemoval>) -> usize {
    ways.par_iter()
        .with_min_len(WAY_CHUNK / 16)
        .map(|way| {
            let nodes = match removal {
                Some(removal) => way
                    .node_ids
                    .iter()
                    .filter(|id| !removal.removed.contains(**id))
                    .count(),
                None => way.node_ids.len(),
            };
            let directions =
                usize::from(way.has_forward_edge()) + usize::from(way.has_reverse_edge());
            nodes.saturating_sub(1) * directions
        })
        .sum()
}

fn build_spatial_index(nodes: &[TopologyNode]) -> Option<netweevil_core::NodeSpatialIndex> {
    netweevil_core::NodeSpatialIndex::build(nodes)
}

fn apportioned_duration_s(
    total_duration_s: Option<f64>,
    segment_length_m: u32,
    total_length_m: u64,
    segment_count: u32,
) -> Option<f64> {
    let total_duration_s = total_duration_s?;
    if total_length_m > 0 {
        return Some(total_duration_s * segment_length_m as f64 / total_length_m as f64);
    }
    if segment_count > 0 {
        return Some(total_duration_s / segment_count as f64);
    }
    None
}

use netweevil_core::geo::{ascent_descent_meters, distance_3d_meters};

mod columns;
#[cfg(test)]
mod tests;
