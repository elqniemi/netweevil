//! Persisted manifest types for `.netweevil/` state: dataset imports,
//! compiled profiles, and analysis runs.

use anyhow::{Context, Result};
use netweevil_core::{
    AccelerationBundleStats, BuildStage, CacheBundleId, DatasetId, SourceFormat,
    TopologyBundleMeta, TravelMode,
};
use netweevil_profile::ProfileDocument;
use netweevil_query::{ConnectivityPolicy, FallbackPolicy};
use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DatasetManifest {
    pub dataset_id: DatasetId,
    pub label: String,
    pub source_path: String,
    #[serde(default)]
    pub source_paths: Vec<String>,
    pub source_size_bytes: u64,
    #[serde(default)]
    pub source_format: SourceFormat,
    pub imported_at: String,
    pub build_stage: BuildStage,
    #[serde(default)]
    pub topology_bundle: Option<BundleRef>,
    #[serde(default)]
    pub edge_name_bundle: Option<BundleRef>,
    #[serde(default)]
    pub acceleration_bundle: Option<BundleRef>,
    /// Tiled DEM raster for runtime height queries, when the import sampled
    /// a DEM.
    #[serde(default)]
    pub elevation_bundle: Option<BundleRef>,
    #[serde(default)]
    pub topology_meta: Option<TopologyBundleMeta>,
    #[serde(default)]
    pub acceleration_stats: Option<AccelerationBundleStats>,
    /// Retained OSM source objects that `dataset update` applies change
    /// files to. Only OSM PBF imports have one.
    #[serde(default)]
    pub source_snapshot_bundle: Option<BundleRef>,
    /// The last full nested-dissection ordering of the CCH. Updates reuse
    /// that order and compare their fill against it.
    #[serde(default)]
    pub acceleration_ordering: Option<AccelerationOrdering>,
    /// The most recent `dataset update`, absent until the first one.
    #[serde(default)]
    pub last_update: Option<DatasetUpdateRecord>,
    /// Every change file since the import or the last complete extract, in
    /// the order in which they were applied.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub change_files: Vec<String>,
    /// Shape-node removal applied by the import (`--compact`); absent for a
    /// dataset that keeps every source node. Updates apply it again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compaction: Option<DatasetCompaction>,
    /// Road classes that the import kept (`--road-classes`); empty for a
    /// dataset with every class.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub road_classes: Vec<netweevil_core::RoadClass>,
}

/// How compaction reduces a network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CompactionMode {
    /// Remove the shape nodes within the tolerance. The edges between the
    /// kept nodes are straight.
    #[default]
    Tolerance,
    /// Remove every node that is not a junction. An edge runs from
    /// junction to junction and keeps its shape, simplified to the
    /// tolerance, as a polyline.
    Junction,
}

impl CompactionMode {
    pub fn is_tolerance(&self) -> bool {
        *self == Self::Tolerance
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Tolerance => "tolerance",
            Self::Junction => "junction",
        }
    }
}

/// What network compaction removed from a dataset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasetCompaction {
    /// `tolerance` (the default, left out of the file) or `junction`.
    #[serde(default, skip_serializing_if = "CompactionMode::is_tolerance")]
    pub mode: CompactionMode,
    /// Largest distance, in metres, the geometry between kept nodes may
    /// move.
    pub tolerance_m: f64,
    /// Topology nodes and directed edges of the source before removal.
    #[serde(default)]
    pub source_node_count: u64,
    #[serde(default)]
    pub source_edge_count: u64,
    /// Nodes that are not junctions, way ends or tagged nodes, and so
    /// could be removed at a large enough tolerance.
    #[serde(default)]
    pub candidate_node_count: u64,
    #[serde(default)]
    pub removed_node_count: u64,
    #[serde(default)]
    pub removed_edge_count: u64,
    /// Nodes kept because removing them would have changed which edges
    /// cross.
    #[serde(default)]
    pub crossing_kept_node_count: u64,
    /// Nodes kept because removing them would have changed the class of a
    /// turn at a junction (straight, left, right or U-turn).
    #[serde(default)]
    pub turn_kept_node_count: u64,
    /// Largest distance of a removed node from the edge that replaces it;
    /// in junction mode, from the polyline of its edge.
    #[serde(default)]
    pub max_deviation_m: f64,
    /// Junction mode: interior points of the edge polylines.
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub shape_point_count: u64,
    /// Junction mode: the largest distance, in metres along an edge,
    /// between the place of a removed node on the polyline and its place
    /// on the source segments. Bounds the cost difference of a route that
    /// starts or ends part-way along an edge.
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub max_along_shift_m: f64,
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

fn is_zero_f64(value: &f64) -> bool {
    *value == 0.0
}

/// Shortcut density of the last full CCH ordering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AccelerationOrdering {
    pub ordered_at: String,
    pub edge_count: u64,
    pub shortcut_arc_count: u64,
    /// Updates applied since that ordering, each with a patched order.
    pub patched_updates: u64,
}

impl AccelerationOrdering {
    /// Shortcuts per edge state of the full ordering.
    pub fn shortcut_density(&self) -> f64 {
        self.shortcut_arc_count as f64 / self.edge_count.max(1) as f64
    }

    /// `shortcut_arc_count` over the shortcut count a fresh ordering of
    /// `edge_count` states is expected to produce at this ordering's
    /// density: 1.0 means no fill growth.
    pub fn fill_growth(&self, edge_count: u64, shortcut_arc_count: u64) -> f64 {
        let expected = self.shortcut_density() * edge_count as f64;
        if expected <= 0.0 {
            return if shortcut_arc_count == 0 {
                1.0
            } else {
                f64::INFINITY
            };
        }
        shortcut_arc_count as f64 / expected
    }
}

/// What one `dataset update` applied and how its hierarchy compares with
/// a fresh ordering.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DatasetUpdateRecord {
    pub updated_at: String,
    /// `osm_change` for change files or `source` for a replacement extract.
    pub kind: String,
    pub inputs: Vec<String>,
    /// Directed edge states whose CCH rank was carried over.
    pub reused_edge_states: u64,
    /// Directed edge states placed next to their neighbours' ranks.
    pub inserted_edge_states: u64,
    /// Whether this update ran a full nested-dissection ordering.
    pub reordered: bool,
    /// Shortcut count relative to the last full ordering's density.
    pub fill_growth: f64,
    pub elapsed_s: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledProfileManifest {
    pub compile_id: String,
    pub dataset_id: DatasetId,
    pub profile_id: String,
    /// The profile the bundle was compiled from. A bundle is reused only for
    /// an identical profile.
    pub profile: ProfileDocument,
    pub defaults_pack: String,
    pub mode: TravelMode,
    pub created_at: String,
    #[serde(default)]
    pub topology_bundle_id: Option<CacheBundleId>,
    #[serde(default)]
    pub edge_count: Option<u64>,
    pub bundle: BundleRef,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BundleRef {
    pub bundle_id: CacheBundleId,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunManifest {
    pub run_id: String,
    pub run_kind: RunKind,
    pub status: RunStatus,
    pub created_at: String,
    pub dataset_id: String,
    pub profile_id: String,
    #[serde(default)]
    pub compiled_profile_bundle_id: Option<String>,
    pub request_source: String,
    /// Fully resolved request executed by the CLI after command-line
    /// overrides. Omitted from the manifest when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effective_request: Option<serde_json::Value>,
    #[serde(default)]
    pub result_path: Option<String>,
    #[serde(default)]
    pub report_path: Option<String>,
    pub software: SoftwareInfo,
    pub algorithm: AlgorithmInfo,
    pub methods_summary: MethodsSummary,
    #[serde(default)]
    pub connectivity_policy: Option<ConnectivityPolicy>,
    #[serde(default)]
    pub fallback_policy: Option<FallbackPolicy>,
    pub message: String,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunKind {
    Route,
    /// A route with turn-by-turn maneuvers (`analyze directions`).
    Directions,
    RouteBatch,
    Od,
    Matrix,
    Accessibility,
    /// Facility siting (`analyze location-allocation`).
    LocationAllocation,
    /// Vehicle routing (`analyze vrp`).
    VehicleRouting,
    ServiceArea,
    ServiceAreaSequence,
    Betweenness,
    ScenarioBatch,
    Experiment,
    Simulation,
    Trip,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Planned,
    Succeeded,
    Failed,
    NotImplemented,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SoftwareInfo {
    pub executable: String,
    pub version: String,
    pub git_commit: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AlgorithmInfo {
    pub engine: String,
    pub graph_model: String,
    pub acceleration: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MethodsSummary {
    pub plain_language: String,
    #[serde(default)]
    pub defaults_pack: Option<String>,
}

pub fn now_rfc3339() -> Result<String> {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .context("formatting timestamp")
}

/// Builds a run manifest. `algorithm` and `methods_summary` describe the engine
/// that actually produced the run, so callers must supply the finished values
/// rather than patching them onto a freshly constructed manifest.
pub fn new_run_manifest(
    run_kind: RunKind,
    dataset_id: impl Into<String>,
    profile: &ProfileDocument,
    request_source: impl Into<String>,
    status: RunStatus,
    message: impl Into<String>,
    software: SoftwareInfo,
    compiled_profile_bundle_id: Option<String>,
    algorithm: AlgorithmInfo,
    methods_summary: impl Into<String>,
) -> Result<RunManifest> {
    Ok(RunManifest {
        run_id: Uuid::new_v4().to_string(),
        run_kind,
        status,
        created_at: now_rfc3339()?,
        dataset_id: dataset_id.into(),
        profile_id: profile.profile.id.clone(),
        compiled_profile_bundle_id,
        request_source: request_source.into(),
        effective_request: None,
        result_path: None,
        report_path: None,
        software,
        algorithm,
        methods_summary: MethodsSummary {
            plain_language: methods_summary.into(),
            defaults_pack: Some(profile.profile.defaults_pack.clone()),
        },
        connectivity_policy: None,
        fallback_policy: None,
        message: message.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiled_manifests_round_trip_every_example_profile_unchanged() {
        // Cached bundles are reused only when the stored document equals the
        // loaded one, so the JSON round trip must be lossless.
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/profiles");
        let mut checked = 0;
        for entry in std::fs::read_dir(&dir).expect("example profiles") {
            let path = entry.expect("profile entry").path();
            let profile = netweevil_profile::load_profile(&path).expect("example profile loads");
            let json = serde_json::to_string(&profile).expect("profile serializes");
            let decoded: ProfileDocument = serde_json::from_str(&json).expect("profile parses");
            assert!(
                decoded == profile,
                "{} changed in a round trip",
                path.display()
            );
            checked += 1;
        }
        assert!(checked > 0);
    }

    #[test]
    fn effective_request_is_omitted_when_absent_and_round_trips_when_present() {
        let mut manifest: RunManifest = serde_json::from_value(serde_json::json!({
            "run_id": "run",
            "run_kind": "matrix",
            "status": "succeeded",
            "created_at": "2026-07-10T00:00:00Z",
            "dataset_id": "dataset",
            "profile_id": "profile",
            "request_source": "origins.json | destinations.json",
            "software": {"executable": "netweevil", "version": "0.1.0", "git_commit": null},
            "algorithm": {"engine": "exact", "graph_model": "directed_edge_graph", "acceleration": "none"},
            "methods_summary": {"plain_language": "test"},
            "message": "ok"
        }))
        .expect("manifest without effective_request parses");
        assert!(manifest.effective_request.is_none());
        let json = serde_json::to_string(&manifest).expect("manifest serializes");
        assert!(!json.contains("effective_request"));

        manifest.effective_request = Some(serde_json::json!({
            "origins": {"departure_time": "2026-07-10T09:00:00+08:00"},
            "destinations": {"points": []}
        }));
        let json = serde_json::to_string(&manifest).expect("manifest serializes");
        let decoded: RunManifest = serde_json::from_str(&json).expect("manifest re-parses");
        assert_eq!(decoded.effective_request, manifest.effective_request);
    }
}
