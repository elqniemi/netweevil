//! Dataset import pipeline: scans `.osm.pbf` extracts or Overture Maps
//! transportation GeoParquet, builds the routable topology (edge-based
//! graph, turn restrictions, connected components, road classification),
//! and preprocesses the CCH acceleration bundle used by the query engine.
//! Imports also assign each node its IANA timezone and, optionally, its
//! administrative area and DEM height.

// GeoPackage reading is compiled out of wasm builds, with its helpers.
#![cfg_attr(target_family = "wasm", allow(dead_code))]

mod acceleration;
mod access;
mod admin;
#[cfg(not(target_family = "wasm"))]
mod audit;
mod classify;
mod compact;
mod conditional;
pub mod dem;
mod elevation;
#[cfg(not(target_family = "wasm"))]
mod geopackage;
mod guidance;
mod import;
pub mod indoor;
mod mapping;
mod memory;
mod opening_hours;
mod osm_change;
mod osm_features;
mod osm_points;
mod overture;
mod pbf;
mod restrictions;
mod scan;
mod source;
mod timezones;
mod topology;
mod traffic;
mod update;
mod vehicle_tags;
mod wkb;

#[cfg(not(target_family = "wasm"))]
pub use audit::{
    AttributeDrift, AttributeSchemaDrift, DatasetAuditReport, EdgeAttributeLinkDrift,
    GeometryDrift, GeometrySegment, audit_geopackage_dataset,
};
pub use compact::{CompactionOptions, DEFAULT_COMPACTION_TOLERANCE_M, MAX_COMPACTION_TOLERANCE_M};
pub use dem::ElevationSampler;
pub use import::{
    DatasetImportOptions, DatasetImportProgress, DatasetImportStage, DemImportOptions,
    detect_source_format, import_dataset,
};
pub use mapping::{
    CoordinateMapping, CoordinateQuantization, DirectionValue, FieldMapping,
    GeoPackageLayerMapping, GeoPackageMapping, LayerDefaults, RetainMode, load_gpkg_mapping,
};
pub use memory::{
    BuiltNetwork, MEMORY_TOPOLOGY_BUNDLE_ID, NetworkBuildOptions, build_network_from_pbf_bytes,
};
pub use opening_hours::parse_access_schedule;
pub use osm_features::{
    OsmFeature, OsmFeatureGeometry, OsmFeatureQuery, OsmFeatureScan, OsmTagFilter,
    scan_osm_features,
};
pub use osm_points::{OsmTaggedPoint, scan_osm_tagged_points};
pub use traffic::{
    ImportedTraffic, TrafficAssignmentSource, TrafficBindingStats, TrafficCellAssignmentSource,
    TrafficPatternSource, TrafficSourceDirection, TrafficSourceDocument, TrafficSynthesisOptions,
    build_traffic_bundle, read_traffic_source, synthesize_traffic_source, traffic_binding_stats,
};
pub use update::{
    ChangedObjects, DEFAULT_MAX_FILL_GROWTH, DatasetUpdateInput, DatasetUpdateOptions,
    DatasetUpdateReport, ReorderPolicy, update_dataset,
};

#[cfg(test)]
mod test_util;
