//! Builds a routable network from source bytes held in memory, without a
//! workspace: nothing is read from or written to the file system.

use std::path::Path;

use anyhow::Result;
use netweevil_core::{
    CacheBundleId, DatasetAccelerationBundle, EdgeNameBundle, SourceFormat, TopologyBundle,
    TopologyBundleMeta,
};
use netweevil_persist::manifest::DatasetCompaction;

use crate::acceleration::{RoadStates, build_dataset_acceleration_bundle_with_progress};
use crate::compact::CompactionOptions;
use crate::import::DatasetImportProgress;
use crate::pbf::PbfFile;
use crate::source::OsmSourceState;
use crate::topology::{EnrichmentInputs, build_enriched_topology};

/// What [`build_network_from_pbf_bytes`] builds.
#[derive(Debug, Clone, Copy, Default)]
pub struct NetworkBuildOptions {
    /// Remove shape nodes within a tolerance to shrink the network.
    pub compaction: Option<CompactionOptions>,
    /// Also order and contract the CCH hierarchy that accelerated routing
    /// and matrices need. Exact routing works without it.
    pub acceleration: bool,
}

/// A network built in memory. Every part owns its data; none of it refers
/// to a file or a memory map.
pub struct BuiltNetwork {
    pub topology: TopologyBundle,
    pub edge_names: EdgeNameBundle,
    pub meta: TopologyBundleMeta,
    /// What compaction removed, when it was requested.
    pub compaction: Option<DatasetCompaction>,
    /// Present when [`NetworkBuildOptions::acceleration`] is set. Its
    /// source topology id is `topology-memory`.
    pub acceleration: Option<DatasetAccelerationBundle>,
    pub warnings: Vec<String>,
}

/// Bundle id of the topology an in-memory build produces; compile profiles
/// for it with this id.
pub const MEMORY_TOPOLOGY_BUNDLE_ID: &str = "topology-memory";

/// Builds the network of an OSM PBF extract from its bytes, as
/// `dataset import` builds it from a file, without the DEM, boundaries
/// file and source snapshot that an import can add. Admin areas come from
/// the boundary relations in the extract.
pub fn build_network_from_pbf_bytes(
    bytes: impl AsRef<[u8]> + Send + Sync + 'static,
    options: &NetworkBuildOptions,
    mut progress: impl FnMut(DatasetImportProgress),
) -> Result<BuiltNetwork> {
    if let Some(compaction) = &options.compaction {
        compaction.validate()?;
    }
    let label = Path::new("memory.osm.pbf");
    let state = OsmSourceState::scan_source(PbfFile::from_bytes(bytes, label)?, &mut progress)?;
    let source_node_ids = state.topology_node_ids();
    let removal = options
        .compaction
        .map(|compaction| state.shape_node_removal(compaction));
    let scan = state.into_scan_output(source_node_ids, true);
    let built = build_enriched_topology(
        label,
        scan,
        SourceFormat::OsmPbf,
        &EnrichmentInputs::default(),
        removal.as_ref(),
        &mut progress,
    )?;
    let acceleration = options
        .acceleration
        .then(|| {
            build_dataset_acceleration_bundle_with_progress(
                RoadStates::new(&built.bundle),
                CacheBundleId::new(MEMORY_TOPOLOGY_BUNDLE_ID),
                &mut progress,
            )
        })
        .transpose()?;
    Ok(BuiltNetwork {
        topology: built.bundle,
        edge_names: built.names,
        meta: built.meta,
        compaction: built.compaction,
        acceleration,
        warnings: built.warnings,
    })
}
