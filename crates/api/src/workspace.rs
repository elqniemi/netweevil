//! Workspace setup through the API: where state lives, file uploads, dataset
//! and GTFS imports, profile files, and activating a dataset/profile/feed
//! selection without restarting the server. Every read and write stays under
//! `.netweevil/` (plus the repository's example profiles): requests name
//! uploads, profiles, datasets and feeds by name, never by server path.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, anyhow, bail};
use axum::Json;
use axum::body::Body;
use axum::extract::{Path as AxumPath, Query, State};
use futures_util::StreamExt;
use netweevil_core::SourceFormat;
use netweevil_ingest::{
    CompactionOptions, DEFAULT_MAX_FILL_GROWTH, DatasetImportOptions, DatasetUpdateInput,
    DatasetUpdateOptions, DemImportOptions, ReorderPolicy, import_dataset, update_dataset,
};
use netweevil_persist::manifest::{DatasetManifest, now_rfc3339};
use netweevil_persist::{
    WorkspaceConfig, WorkspaceLocation, WorkspacePaths, list_json_files,
    read_compiled_profile_manifests, read_dataset_manifests, read_json, read_workspace_config,
    write_json, write_workspace_config,
};
use netweevil_profile::{ProfileDocument, load_profile};
use netweevil_transit::{
    GtfsClipReport, TransitBundle, TransitFeedManifest, TransitImportOptions,
    TransitTimetableLayout, import_gtfs, import_gtfs_clipped, transit_import_summary,
    write_transit_bundle,
};
use netweevil_transit_network::NetworkStore;
use netweevil_transit_patterns::{PatternImportOptions, import_gtfs_patterns};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
#[cfg(not(target_family = "wasm"))]
use tokio::io::AsyncWriteExt;
use tracing::info;

use crate::error::ApiError;
use crate::jobs::{JobHandle, JobRecord, spawn_job};
use crate::state::{ApiState, Workspace, load_service_runtime};

// --- Overview -------------------------------------------------------------

#[derive(Debug, Serialize)]
pub(crate) struct WorkspaceInfo {
    pub(crate) root: String,
    pub(crate) state_dir: String,
    pub(crate) config_path: String,
    pub(crate) locations: Vec<WorkspaceLocation>,
    /// Whether a dataset is loaded and analyses can run.
    pub(crate) loaded: bool,
    /// The selection currently loaded in memory.
    pub(crate) active: Option<WorkspaceConfig>,
    /// The selection saved for the next plain `api serve` start.
    pub(crate) saved: Option<WorkspaceConfig>,
    pub(crate) datasets: Vec<DatasetSummary>,
    pub(crate) profiles: Vec<ProfileFileInfo>,
    pub(crate) transit_feeds: Vec<TransitFeedSummary>,
    pub(crate) uploads: Vec<UploadInfo>,
    pub(crate) jobs: Vec<JobRecord>,
    pub(crate) example_profiles_dir: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct DatasetSummary {
    pub(crate) dataset_id: String,
    pub(crate) label: String,
    pub(crate) source_path: String,
    pub(crate) source_format: SourceFormat,
    pub(crate) source_size_bytes: u64,
    pub(crate) imported_at: String,
    pub(crate) node_count: Option<u64>,
    pub(crate) edge_count: Option<u64>,
    pub(crate) has_acceleration: bool,
    /// Shape-node removal of the dataset, when it was compacted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) compaction: Option<netweevil_persist::manifest::DatasetCompaction>,
    pub(crate) compiled_profile_ids: Vec<String>,
    pub(crate) active: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ProfileFileInfo {
    pub(crate) path: String,
    pub(crate) file_name: String,
    /// `workspace` for `.netweevil/profiles`, `examples` for `examples/profiles`.
    pub(crate) source: &'static str,
    pub(crate) profile_id: Option<String>,
    pub(crate) label: Option<String>,
    pub(crate) mode: Option<String>,
    pub(crate) error: Option<String>,
    pub(crate) active: bool,
    pub(crate) is_default: bool,
}

#[derive(Debug, Serialize)]
pub(crate) struct TransitFeedSummary {
    pub(crate) feed_id: String,
    pub(crate) label: String,
    pub(crate) source_path: String,
    pub(crate) imported_at: String,
    pub(crate) service_start_date: String,
    pub(crate) service_days: u32,
    pub(crate) agency_timezone: String,
    pub(crate) stop_count: u64,
    pub(crate) route_count: u64,
    pub(crate) trip_count: u64,
    #[serde(skip_serializing_if = "TransitTimetableLayout::is_default")]
    pub(crate) timetable: TransitTimetableLayout,
    pub(crate) bundle_path: String,
    pub(crate) loaded: bool,
    /// Set when the feed was built by the GTFS editor from a scenario.
    pub(crate) scenario_id: Option<String>,
    /// Download, licence and import options of a feed of the feed catalogue.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) origin: Option<netweevil_transit::TransitFeedOrigin>,
}

#[derive(Debug, Serialize)]
pub(crate) struct UploadInfo {
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) size_bytes: u64,
    pub(crate) kind: &'static str,
}

pub(crate) async fn workspace_info(
    State(state): State<ApiState>,
) -> Result<Json<WorkspaceInfo>, ApiError> {
    let workspace = Arc::clone(&state.workspace);
    let info = crate::rt::spawn_blocking(move || build_workspace_info(&workspace))
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    Ok(Json(info))
}

fn build_workspace_info(workspace: &Workspace) -> Result<WorkspaceInfo> {
    let paths = &workspace.paths;
    let runtime = workspace.runtime();
    let active = runtime.as_ref().map(|runtime| {
        let mut active = runtime.active.clone();
        active.transit_feeds = runtime.transit_feed_ids();
        active
    });
    let saved = read_workspace_config(paths)?;
    let compiled = read_compiled_profile_manifests(paths).unwrap_or_default();
    let datasets = read_dataset_manifests(paths)?
        .into_iter()
        .map(|manifest| DatasetSummary {
            active: active
                .as_ref()
                .is_some_and(|active| active.dataset_id == manifest.dataset_id.0),
            compiled_profile_ids: compiled
                .iter()
                .filter(|entry| entry.dataset_id.0 == manifest.dataset_id.0)
                .map(|entry| entry.profile_id.clone())
                .collect::<HashSet<_>>()
                .into_iter()
                .collect(),
            dataset_id: manifest.dataset_id.0,
            label: manifest.label,
            source_path: manifest.source_path,
            source_format: manifest.source_format,
            source_size_bytes: manifest.source_size_bytes,
            imported_at: manifest.imported_at,
            node_count: manifest.topology_meta.as_ref().map(|meta| meta.node_count),
            edge_count: manifest.topology_meta.as_ref().map(|meta| meta.edge_count),
            has_acceleration: manifest.acceleration_bundle.is_some(),
            compaction: manifest.compaction,
        })
        .collect();

    let active_profile_paths = active
        .as_ref()
        .map(|active| {
            let mut all = vec![active.default_profile.clone()];
            all.extend(active.profiles.iter().cloned());
            all.into_iter()
                .map(|path| canonical_string(Path::new(&path)))
                .collect::<HashSet<_>>()
        })
        .unwrap_or_default();
    let default_profile = active
        .as_ref()
        .map(|active| canonical_string(Path::new(&active.default_profile)));
    let example_dir = paths.root.join("examples").join("profiles");
    let mut profiles = list_profile_files(&paths.profiles_dir, "workspace")?;
    if example_dir.is_dir() {
        profiles.extend(list_profile_files(&example_dir, "examples")?);
    }
    for profile in &mut profiles {
        let canonical = canonical_string(Path::new(&profile.path));
        profile.active = active_profile_paths.contains(&canonical);
        profile.is_default = default_profile.as_deref() == Some(canonical.as_str());
    }

    let loaded_feed_ids = runtime
        .as_ref()
        .map(|runtime| runtime.transit_feed_ids())
        .unwrap_or_default();
    let transit_feeds = list_json_files(&paths.transit_feeds_dir)?
        .into_iter()
        .filter_map(|path| read_json::<TransitFeedManifest>(&path).ok())
        .map(|manifest| TransitFeedSummary {
            loaded: loaded_feed_ids.contains(&manifest.feed_id),
            scenario_id: scenario_id_of_feed(paths, &manifest),
            feed_id: manifest.feed_id,
            label: manifest.label,
            source_path: manifest.source_path,
            imported_at: manifest.imported_at,
            service_start_date: manifest.service_start_date,
            service_days: manifest.service_days,
            agency_timezone: manifest.agency_timezone,
            stop_count: manifest.stop_count,
            route_count: manifest.route_count,
            trip_count: manifest.trip_count,
            timetable: manifest.timetable,
            bundle_path: manifest.bundle_path,
            origin: manifest.origin,
        })
        .collect();

    let mut uploads = Vec::new();
    for entry in fs::read_dir(&paths.uploads_dir)
        .with_context(|| format!("reading {}", paths.uploads_dir.display()))?
    {
        let entry = entry?;
        let metadata = entry.metadata()?;
        if !metadata.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().to_string();
        uploads.push(UploadInfo {
            kind: upload_kind(&name),
            path: entry.path().display().to_string(),
            size_bytes: metadata.len(),
            name,
        });
    }
    uploads.sort_by(|a, b| a.name.cmp(&b.name));

    Ok(WorkspaceInfo {
        root: paths.root.display().to_string(),
        state_dir: paths.state_dir.display().to_string(),
        config_path: paths.workspace_config_path.display().to_string(),
        locations: paths.locations(),
        loaded: runtime.is_some(),
        active,
        saved,
        datasets,
        profiles,
        transit_feeds,
        uploads,
        jobs: workspace.jobs.list(),
        example_profiles_dir: example_dir
            .is_dir()
            .then(|| example_dir.display().to_string()),
    })
}

/// Feeds built by the GTFS editor record their scenario document as source.
pub(crate) fn scenario_id_of_feed(
    paths: &WorkspacePaths,
    manifest: &TransitFeedManifest,
) -> Option<String> {
    let source = Path::new(&manifest.source_path);
    (source.starts_with(&paths.gtfs_scenarios_dir)
        && source.extension().is_some_and(|ext| ext == "json"))
    .then(|| {
        source
            .file_stem()
            .map(|stem| stem.to_string_lossy().to_string())
    })
    .flatten()
}

fn canonical_string(path: &Path) -> String {
    crate::rt::canonicalize(path)
        .unwrap_or_else(|_| path.to_path_buf())
        .display()
        .to_string()
}

fn upload_kind(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(".osm.pbf") || lower.ends_with(".pbf") {
        "osm"
    } else if lower.ends_with(".parquet") || lower.ends_with(".geoparquet") {
        "overture"
    } else if lower.ends_with(".gpkg") {
        "gpkg"
    } else if lower.ends_with(".zip") {
        "gtfs"
    } else if lower.ends_with(".yml") || lower.ends_with(".yaml") || lower.ends_with(".toml") {
        "profile"
    } else {
        "other"
    }
}

fn list_profile_files(dir: &Path, source: &'static str) -> Result<Vec<ProfileFileInfo>> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir).with_context(|| format!("reading {}", dir.display()))? {
        let path = entry?.path();
        let Some(extension) = path.extension().and_then(|ext| ext.to_str()) else {
            continue;
        };
        if !matches!(extension, "yml" | "yaml" | "toml") {
            continue;
        }
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().to_string())
            .unwrap_or_default();
        let parsed = load_profile(&path).and_then(|document| {
            document.validate()?;
            Ok(document)
        });
        files.push(match parsed {
            Ok(document) => ProfileFileInfo {
                path: path.display().to_string(),
                file_name,
                source,
                profile_id: Some(document.profile.id.clone()),
                label: Some(document.profile.label.clone()),
                mode: Some(mode_label(&document)),
                error: None,
                active: false,
                is_default: false,
            },
            Err(error) => ProfileFileInfo {
                path: path.display().to_string(),
                file_name,
                source,
                profile_id: None,
                label: None,
                mode: None,
                error: Some(format!("{error:#}")),
                active: false,
                is_default: false,
            },
        });
    }
    files.sort_by(|a, b| a.file_name.cmp(&b.file_name));
    Ok(files)
}

fn mode_label(document: &ProfileDocument) -> String {
    serde_json::to_value(document.profile.mode)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".to_string())
}

// --- Jobs -------------------------------------------------------------------

pub(crate) async fn list_jobs(State(state): State<ApiState>) -> Json<Vec<JobRecord>> {
    Json(state.workspace.jobs.list())
}

pub(crate) async fn get_job(
    State(state): State<ApiState>,
    AxumPath(job_id): AxumPath<String>,
) -> Result<Json<JobRecord>, ApiError> {
    state
        .workspace
        .jobs
        .get(&job_id)
        .map(Json)
        .ok_or_else(|| ApiError::not_found(format!("unknown job '{job_id}'")))
}

/// `DELETE /v1/workspace/jobs/{job_id}`: asks a job to stop.
pub(crate) async fn cancel_job(
    State(state): State<ApiState>,
    AxumPath(job_id): AxumPath<String>,
) -> Result<Json<JobRecord>, ApiError> {
    match state.workspace.jobs.cancel(&job_id) {
        Some(true) => get_job(State(state), AxumPath(job_id)).await,
        Some(false) => Err(ApiError::conflict(format!(
            "job '{job_id}' has ended or cannot be cancelled"
        ))),
        None => Err(ApiError::not_found(format!("unknown job '{job_id}'"))),
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct JobStarted {
    pub(crate) job_id: String,
}

// --- Uploads ----------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct UploadQuery {
    pub(crate) name: String,
    /// Replace an existing upload of the same name.
    #[serde(default)]
    pub(crate) overwrite: bool,
}

/// Streams the request body into `.netweevil/uploads/<name>` so multi-gigabyte
/// extracts never sit in memory. Send the file as the raw body.
pub(crate) async fn upload_file(
    State(state): State<ApiState>,
    Query(query): Query<UploadQuery>,
    body: Body,
) -> Result<Json<UploadInfo>, ApiError> {
    let name = sanitize_file_name(&query.name)?;
    let path = state.workspace.paths.uploads_dir.join(&name);
    if path.exists() && !query.overwrite {
        return Err(ApiError::conflict(format!(
            "an upload named '{name}' already exists; pass overwrite=true to replace it"
        )));
    }
    let partial = state
        .workspace
        .paths
        .uploads_dir
        .join(format!("{name}.uploading"));
    #[cfg(not(target_family = "wasm"))]
    let size = {
        let mut file = tokio::fs::File::create(&partial).await.map_err(|error| {
            ApiError::internal(format!("creating {}: {error}", partial.display()))
        })?;
        let mut stream = body.into_data_stream();
        let mut size = 0_u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk
                .map_err(|error| ApiError::bad_request(format!("upload interrupted: {error}")))?;
            size += chunk.len() as u64;
            if let Err(error) = file.write_all(&chunk).await {
                let _ = tokio::fs::remove_file(&partial).await;
                return Err(ApiError::internal(format!("writing upload: {error}")));
            }
        }
        file.flush()
            .await
            .map_err(|error| ApiError::internal(format!("flushing upload: {error}")))?;
        drop(file);
        tokio::fs::rename(&partial, &path)
            .await
            .map_err(|error| ApiError::internal(format!("finishing upload: {error}")))?;
        size
    };
    // Wasm builds have no async file IO; the write is synchronous.
    #[cfg(target_family = "wasm")]
    let size = {
        let mut file = fs::File::create(&partial).map_err(|error| {
            ApiError::internal(format!("creating {}: {error}", partial.display()))
        })?;
        let mut stream = body.into_data_stream();
        let mut size = 0_u64;
        while let Some(chunk) = stream.next().await {
            let chunk = chunk
                .map_err(|error| ApiError::bad_request(format!("upload interrupted: {error}")))?;
            size += chunk.len() as u64;
            if let Err(error) = std::io::Write::write_all(&mut file, &chunk) {
                let _ = fs::remove_file(&partial);
                return Err(ApiError::internal(format!("writing upload: {error}")));
            }
        }
        drop(file);
        fs::rename(&partial, &path)
            .map_err(|error| ApiError::internal(format!("finishing upload: {error}")))?;
        size
    };
    info!(name = %name, size_bytes = size, "upload stored");
    Ok(Json(UploadInfo {
        kind: upload_kind(&name),
        path: path.display().to_string(),
        size_bytes: size,
        name,
    }))
}

pub(crate) async fn delete_upload(
    State(state): State<ApiState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let name = sanitize_file_name(&name)?;
    let path = state.workspace.paths.uploads_dir.join(&name);
    if !path.is_file() {
        return Err(ApiError::not_found(format!("no upload named '{name}'")));
    }
    fs::remove_file(&path).map_err(|error| ApiError::internal(error.to_string()))?;
    Ok(Json(json!({ "deleted": name })))
}

fn sanitize_file_name(raw: &str) -> Result<String, ApiError> {
    let base = Path::new(raw)
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let cleaned = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    if cleaned.is_empty() || cleaned.starts_with('.') {
        return Err(ApiError::bad_request(format!("invalid file name '{raw}'")));
    }
    Ok(cleaned)
}

/// Resolves an import source given as the name of a file in
/// `.netweevil/uploads/`. Paths are rejected: the API never reads files
/// outside the state directory on a caller's behalf.
pub(crate) fn resolve_upload(paths: &WorkspacePaths, raw: &str) -> Result<PathBuf> {
    let raw = raw.trim();
    if raw.is_empty() {
        bail!("source is empty; upload a file and pass its name");
    }
    if sanitize_file_name(raw).ok().as_deref() != Some(raw) {
        bail!(
            "source '{raw}' must be the name of an upload in .netweevil/uploads/, not a path; upload the file first or import it with the CLI"
        );
    }
    let path = paths.uploads_dir.join(raw);
    if !path.is_file() {
        bail!("no upload named '{raw}'; upload the file first");
    }
    Ok(path)
}

/// Resolves a profile given as a file name in `.netweevil/profiles/`, as
/// `examples/<file>`, or as a path that already lies inside one of those two
/// directories (the form `/v1/workspace` lists and `workspace.json` saves).
fn resolve_profile_source(paths: &WorkspacePaths, raw: &str) -> Result<PathBuf> {
    let raw = raw.trim();
    let candidate = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        profile_file_path(paths, raw).map_err(|_| anyhow!("invalid profile name '{raw}'"))?
    };
    let allowed = [
        paths.profiles_dir.clone(),
        paths.root.join("examples").join("profiles"),
    ];
    let canonical = crate::rt::canonicalize(&candidate)
        .map_err(|_| anyhow!("profile '{raw}' was not found"))?;
    let contained = canonical.is_file()
        && allowed.iter().any(|dir| {
            crate::rt::canonicalize(dir).is_ok_and(|dir| canonical.parent() == Some(dir.as_path()))
        });
    if !contained {
        bail!(
            "profile '{raw}' must be a file in .netweevil/profiles/ or examples/profiles/; save it with POST /v1/workspace/profiles first"
        );
    }
    Ok(canonical)
}

// --- Datasets ---------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct DatasetImportRequest {
    /// Upload names or paths; several Overture parquet files may be combined.
    pub(crate) sources: Vec<String>,
    pub(crate) name: String,
    /// `osm_pbf`, `overture_parquet` or `geo_package`; detected when absent.
    #[serde(default)]
    pub(crate) format: Option<SourceFormat>,
    #[serde(default)]
    pub(crate) mapping: Option<String>,
    /// Upload name or path of a GeoJSON/OSM PBF boundaries file.
    #[serde(default)]
    pub(crate) admin_boundaries: Option<String>,
    /// DEM to sample for node heights and edge grades.
    #[serde(default)]
    pub(crate) dem: Option<DemImportRequest>,
    /// Remove shape nodes within a tolerance to shrink the network.
    #[serde(default)]
    pub(crate) compaction: Option<CompactionRequest>,
}

/// Network compaction of an import or update.
#[derive(Debug, Clone, Copy, Deserialize)]
pub(crate) struct CompactionRequest {
    /// `false` imports every source node; in an update it restores them.
    #[serde(default = "default_true")]
    pub(crate) enabled: bool,
    /// Largest distance in metres the geometry between kept nodes may
    /// move; 1 when absent.
    #[serde(default)]
    pub(crate) tolerance_m: Option<f64>,
    /// `tolerance` (the default) removes shape nodes within the tolerance.
    /// `junction` keeps only junctions as nodes; each edge keeps a
    /// polyline within the tolerance.
    #[serde(default)]
    pub(crate) mode: netweevil_ingest::CompactionMode,
}

fn default_true() -> bool {
    true
}

impl CompactionRequest {
    fn options(self) -> Result<Option<CompactionOptions>, ApiError> {
        if !self.enabled {
            return Ok(None);
        }
        let options = CompactionOptions {
            tolerance_m: self
                .tolerance_m
                .unwrap_or(netweevil_ingest::DEFAULT_COMPACTION_TOLERANCE_M),
            mode: self.mode,
        };
        options
            .validate()
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        Ok(Some(options))
    }
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct DemImportRequest {
    /// Upload name or path of an ESRI ASCII grid or GeoTIFF.
    pub(crate) source: String,
    #[serde(default)]
    pub(crate) crs: Option<String>,
    #[serde(default)]
    pub(crate) vertical_datum: Option<String>,
}

pub(crate) async fn import_dataset_handler(
    State(state): State<ApiState>,
    Json(payload): Json<DatasetImportRequest>,
) -> Result<Json<JobStarted>, ApiError> {
    let paths = state.workspace.paths.clone();
    validate_identifier(&payload.name)?;
    if paths
        .datasets_dir
        .join(format!("{}.json", payload.name))
        .exists()
    {
        return Err(ApiError::conflict(format!(
            "dataset '{}' already exists; choose another name or delete it first",
            payload.name
        )));
    }
    let sources = payload
        .sources
        .iter()
        .map(|source| resolve_upload(&paths, source))
        .collect::<Result<Vec<_>>>()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    if sources.is_empty() {
        return Err(ApiError::bad_request("at least one source is required"));
    }
    if state.workspace.jobs.is_running("dataset-import") {
        return Err(ApiError::conflict(
            "another dataset import is still running",
        ));
    }
    let mapping = payload
        .mapping
        .as_deref()
        .map(|mapping| resolve_upload(&paths, mapping))
        .transpose()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let admin_boundaries = payload
        .admin_boundaries
        .as_deref()
        .map(|source| resolve_upload(&paths, source))
        .transpose()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let dem = payload
        .dem
        .as_ref()
        .map(|dem| {
            resolve_upload(&paths, &dem.source).map(|path| DemImportOptions {
                path,
                crs: dem.crs.clone(),
                vertical_datum: dem.vertical_datum.clone(),
            })
        })
        .transpose()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let compaction = payload
        .compaction
        .map(CompactionRequest::options)
        .transpose()?
        .flatten();
    let name = payload.name.clone();
    let label = format!("Import dataset '{name}'");
    let source_label = sources
        .iter()
        .map(|source| source.display().to_string())
        .collect::<Vec<_>>()
        .join(";");
    let job_id = spawn_job(
        Arc::clone(&state.workspace),
        "dataset-import",
        &label,
        move |job| {
            let manifest = import_dataset(
                &paths,
                &sources,
                DatasetImportOptions {
                    name,
                    source: source_label,
                    format: payload.format,
                    mapping,
                    admin_boundaries,
                    dem,
                    compaction,
                    road_classes: Vec::new(),
                },
                |event| job.progress(event.stage.label(), &event.message, event.stage_percent),
            )?;
            Ok(json!({
                "dataset_id": manifest.dataset_id.0,
                "node_count": manifest.topology_meta.as_ref().map(|meta| meta.node_count),
                "edge_count": manifest.topology_meta.as_ref().map(|meta| meta.edge_count),
                "manifest_path": paths.datasets_dir.join(format!("{}.json", manifest.dataset_id.0)).display().to_string(),
            }))
        },
    );
    Ok(Json(JobStarted { job_id }))
}

pub(crate) async fn delete_dataset(
    State(state): State<ApiState>,
    AxumPath(dataset_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    if let Some(runtime) = state.workspace.runtime()
        && runtime.active.dataset_id == dataset_id
    {
        return Err(ApiError::conflict(
            "the dataset is loaded; activate another one before deleting it",
        ));
    }
    let paths = state.workspace.paths.clone();
    crate::rt::spawn_blocking(move || remove_dataset(&paths, &dataset_id))
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(Json(json!({ "deleted": true })))
}

fn remove_dataset(paths: &WorkspacePaths, dataset_id: &str) -> Result<()> {
    if !is_identifier(dataset_id) {
        bail!("'{dataset_id}' is not a valid dataset id");
    }
    let manifest_path = paths.datasets_dir.join(format!("{dataset_id}.json"));
    let manifest: DatasetManifest = read_json(&manifest_path)
        .with_context(|| format!("dataset '{dataset_id}' was not found"))?;
    for bundle in [
        manifest.topology_bundle.as_ref(),
        manifest.edge_name_bundle.as_ref(),
        manifest.acceleration_bundle.as_ref(),
    ]
    .into_iter()
    .flatten()
    {
        remove_workspace_file(paths, Path::new(&bundle.path));
    }
    for compiled in read_compiled_profile_manifests(paths).unwrap_or_default() {
        if compiled.dataset_id.0 == dataset_id {
            remove_workspace_file(paths, Path::new(&compiled.bundle.path));
            let _ = fs::remove_file(
                paths
                    .compiled_profiles_dir
                    .join(format!("{}.json", compiled.compile_id)),
            );
        }
    }
    netweevil_persist::delete_dataset_states(paths, dataset_id)?;
    fs::remove_file(&manifest_path)
        .with_context(|| format!("removing {}", manifest_path.display()))?;
    if let Some(mut saved) = read_workspace_config(paths)?
        && saved.dataset_id == dataset_id
    {
        saved.dataset_id.clear();
        let _ = fs::remove_file(&paths.workspace_config_path);
        let _ = saved;
    }
    Ok(())
}

/// Deletes derived files only when they resolve inside `.netweevil/`; the
/// check follows `..` and symlinks, so a manifest cannot point outside it.
pub(crate) fn remove_workspace_file(paths: &WorkspacePaths, path: &Path) {
    let (Ok(path), Ok(state_dir)) = (
        crate::rt::canonicalize(path),
        crate::rt::canonicalize(&paths.state_dir),
    ) else {
        return;
    };
    if path.starts_with(&state_dir) {
        let _ = fs::remove_file(path);
    }
}

/// Names that are safe as a single path component: letters, digits, `_`, `-`.
pub(crate) fn is_identifier(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

fn validate_identifier(name: &str) -> Result<(), ApiError> {
    if !is_identifier(name) {
        return Err(ApiError::bad_request(format!(
            "'{name}' is not a valid name; use letters, digits, '_' and '-'"
        )));
    }
    Ok(())
}

// --- Profiles ---------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ProfileTemplate {
    pub(crate) template_id: &'static str,
    pub(crate) label: &'static str,
    pub(crate) mode: &'static str,
    pub(crate) description: &'static str,
    pub(crate) yaml: &'static str,
}

pub(crate) const PROFILE_TEMPLATES: &[ProfileTemplate] = &[
    ProfileTemplate {
        template_id: "car",
        label: "Car (default)",
        mode: "car",
        description: "Fastest-route car profile with posted speed limits capping the class speeds, turn penalties and ferries allowed.",
        yaml: include_str!("../templates/car_default.yml"),
    },
    ProfileTemplate {
        template_id: "bicycle",
        label: "Bicycle (default)",
        mode: "bicycle",
        description: "Bicycle profile preferring cycle paths and quiet streets, avoiding motorways and rough surfaces.",
        yaml: include_str!("../templates/bicycle_default.yml"),
    },
    ProfileTemplate {
        template_id: "pedestrian",
        label: "Pedestrian (default)",
        mode: "foot",
        description: "Walking profile at 5 km/h ignoring one-way streets, excluding motorways; also used for transit access and transfers.",
        yaml: include_str!("../templates/pedestrian_default.yml"),
    },
    ProfileTemplate {
        template_id: "truck",
        label: "Truck (HGV, default)",
        mode: "hgv",
        description: "40 t articulated truck (4.0 m high, 2.55 m wide, 16.5 m long, one trailer) at truck speeds; edges with lower height, weight or similar limits are excluded, and requests can override the dimensions.",
        yaml: include_str!("../templates/truck_default.yml"),
    },
    ProfileTemplate {
        template_id: "bus",
        label: "Bus (default)",
        mode: "bus",
        description: "12 m single-deck city bus (3.2 m high, 19 t) using bus-only roads and lanes, with the vehicle's height and weight limits applied.",
        yaml: include_str!("../templates/bus_default.yml"),
    },
    ProfileTemplate {
        template_id: "taxi",
        label: "Taxi (default)",
        mode: "taxi",
        description: "Car speeds and turn costs with access to roads open to taxis or public service vehicles, such as many bus lanes.",
        yaml: include_str!("../templates/taxi_default.yml"),
    },
    ProfileTemplate {
        template_id: "motorcycle",
        label: "Motorcycle (default)",
        mode: "motorcycle",
        description: "Fastest-route motorcycle profile with car-like speeds and stronger slow-downs on loose or rough surfaces.",
        yaml: include_str!("../templates/motorcycle_default.yml"),
    },
    ProfileTemplate {
        template_id: "moped",
        label: "Moped (default)",
        mode: "moped",
        description: "Mopeds and scooters at up to 45 km/h, excluding motorways; cycleway and road access follow the dataset's moped tags.",
        yaml: include_str!("../templates/moped_default.yml"),
    },
];

pub(crate) async fn profile_templates() -> Json<&'static [ProfileTemplate]> {
    Json(PROFILE_TEMPLATES)
}

#[derive(Debug, Deserialize)]
pub(crate) struct CreateProfileRequest {
    pub(crate) yaml: String,
    /// File name under `.netweevil/profiles`; defaults to `<profile id>.yml`.
    #[serde(default)]
    pub(crate) file_name: Option<String>,
    #[serde(default)]
    pub(crate) overwrite: bool,
}

pub(crate) async fn create_profile(
    State(state): State<ApiState>,
    Json(payload): Json<CreateProfileRequest>,
) -> Result<Json<ProfileFileInfo>, ApiError> {
    let document: ProfileDocument = serde_yaml::from_str(&payload.yaml)
        .map_err(|error| ApiError::bad_request(format!("profile YAML does not parse: {error}")))?;
    document
        .validate()
        .map_err(|error| ApiError::bad_request(format!("profile is invalid: {error:#}")))?;
    let file_name = match payload.file_name {
        Some(name) => sanitize_file_name(&name)?,
        None => sanitize_file_name(&format!("{}.yml", document.profile.id))?,
    };
    if !file_name.ends_with(".yml") && !file_name.ends_with(".yaml") {
        return Err(ApiError::bad_request(
            "profile file name must end with .yml",
        ));
    }
    let path = state.workspace.paths.profiles_dir.join(&file_name);
    if path.exists() && !payload.overwrite {
        return Err(ApiError::conflict(format!(
            "profile file '{file_name}' already exists; pass overwrite=true to replace it"
        )));
    }
    fs::write(&path, payload.yaml.as_bytes())
        .map_err(|error| ApiError::internal(format!("writing {}: {error}", path.display())))?;
    info!(path = %path.display(), profile_id = %document.profile.id, "profile saved");
    Ok(Json(ProfileFileInfo {
        path: path.display().to_string(),
        file_name,
        source: "workspace",
        profile_id: Some(document.profile.id.clone()),
        label: Some(document.profile.label.clone()),
        mode: Some(mode_label(&document)),
        error: None,
        active: false,
        is_default: false,
    }))
}

#[derive(Debug, Serialize)]
pub(crate) struct ProfileFileContent {
    pub(crate) path: String,
    pub(crate) file_name: String,
    pub(crate) yaml: String,
}

pub(crate) async fn get_profile_file(
    State(state): State<ApiState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<ProfileFileContent>, ApiError> {
    let path = profile_file_path(&state.workspace.paths, &name)?;
    let yaml = fs::read_to_string(&path)
        .map_err(|_| ApiError::not_found(format!("no profile file named '{name}'")))?;
    Ok(Json(ProfileFileContent {
        path: path.display().to_string(),
        file_name: name,
        yaml,
    }))
}

pub(crate) async fn delete_profile_file(
    State(state): State<ApiState>,
    AxumPath(name): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let path = profile_file_path(&state.workspace.paths, &name)?;
    if let Some(runtime) = state.workspace.runtime() {
        let canonical = canonical_string(&path);
        let in_use = std::iter::once(&runtime.active.default_profile)
            .chain(runtime.active.profiles.iter())
            .any(|used| canonical_string(Path::new(used)) == canonical);
        if in_use {
            return Err(ApiError::conflict(
                "the profile is loaded; activate a selection without it before deleting",
            ));
        }
    }
    if !path.is_file() {
        return Err(ApiError::not_found(format!(
            "no profile file named '{name}'"
        )));
    }
    fs::remove_file(&path).map_err(|error| ApiError::internal(error.to_string()))?;
    Ok(Json(json!({ "deleted": name })))
}

/// Profile files are addressed by name inside `.netweevil/profiles`, or by
/// `examples/<file>` for the repository examples (read-only in practice).
fn profile_file_path(paths: &WorkspacePaths, name: &str) -> Result<PathBuf, ApiError> {
    if let Some(example) = name.strip_prefix("examples/") {
        let file = sanitize_file_name(example)?;
        return Ok(paths.root.join("examples").join("profiles").join(file));
    }
    let file = sanitize_file_name(name)?;
    Ok(paths.profiles_dir.join(file))
}

// --- Transit ----------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct TransitImportRequest {
    /// Upload name or path of a GTFS zip (or an unzipped GTFS directory).
    pub(crate) source: String,
    pub(crate) name: String,
    /// First service date, `YYYY-MM-DD`. Required for the default
    /// timetable layout.
    #[serde(default)]
    pub(crate) service_start: Option<String>,
    /// Default: 7, or the rest of the calendar with `timetable: patterns`.
    #[serde(default)]
    pub(crate) service_days: Option<u32>,
    #[serde(default)]
    pub(crate) timetable: TransitTimetableLayout,
    /// Keep the trip and stop details that live data and links between feeds
    /// need.
    #[serde(default)]
    pub(crate) realtime_details: bool,
    /// Region and filters: keep a part of the feed.
    #[serde(default)]
    pub(crate) clip: Option<crate::transit_clip::TransitClipRequest>,
}

const DEFAULT_SERVICE_DAYS: u32 = 7;

pub(crate) async fn import_transit_handler(
    State(state): State<ApiState>,
    Json(payload): Json<TransitImportRequest>,
) -> Result<Json<JobStarted>, ApiError> {
    let paths = state.workspace.paths.clone();
    validate_identifier(&payload.name)?;
    if paths
        .transit_feeds_dir
        .join(format!("{}.json", payload.name))
        .exists()
    {
        return Err(ApiError::conflict(format!(
            "transit feed '{}' already exists; choose another name or delete it first",
            payload.name
        )));
    }
    if payload.timetable == TransitTimetableLayout::Connections && payload.service_start.is_none() {
        return Err(ApiError::bad_request(
            "service_start is required; only `timetable: patterns` imports the whole calendar without it",
        ));
    }
    if payload.timetable == TransitTimetableLayout::Patterns && payload.realtime_details {
        return Err(ApiError::bad_request(
            "`realtime_details` is for the default timetable layout; `timetable: patterns` has no live data",
        ));
    }
    let source = resolve_upload(&paths, &payload.source)
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let clip = payload.clip.clone().filter(|clip| !clip.is_empty());
    if let Some(clip) = &clip {
        clip.validate()
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        if let Some(dataset_id) = &clip.dataset {
            validate_identifier(dataset_id)?;
            if !paths
                .datasets_dir
                .join(format!("{dataset_id}.json"))
                .exists()
            {
                return Err(ApiError::bad_request(format!(
                    "dataset '{dataset_id}' of `clip.dataset` does not exist; import it first"
                )));
            }
        }
    }
    // The loaded dataset has its nodes in memory already.
    let loaded_topology = clip
        .as_ref()
        .and_then(|clip| clip.dataset.as_deref())
        .and_then(|dataset_id| {
            state
                .workspace
                .runtime()
                .filter(|runtime| runtime.active.dataset_id == dataset_id)
                .map(|runtime| Arc::clone(&runtime.topology))
        });
    if state.workspace.jobs.is_running("transit-import") {
        return Err(ApiError::conflict(
            "another transit import is still running",
        ));
    }
    let label = format!("Import GTFS feed '{}'", payload.name);
    let job_id = spawn_job(
        Arc::clone(&state.workspace),
        "transit-import",
        &label,
        move |job| {
            job.progress("Import", &format!("Reading {}", source.display()), None);
            let clip = clip
                .map(|clip| clip.resolve(&paths, loaded_topology.as_deref()))
                .transpose()?;
            drop(loaded_topology);
            if payload.timetable == TransitTimetableLayout::Patterns {
                let options = PatternImportOptions {
                    name: payload.name.clone(),
                    source_label: source.display().to_string(),
                    service_start_date: payload.service_start.clone(),
                    service_days: payload.service_days,
                    clip,
                };
                let (manifest, report) =
                    import_pattern_feed(&paths, &source, &options, &source.display().to_string())?;
                // The browser app reads the memory of the import from the reports.
                job.progress("Write", "Timetable written", None);
                return import_result(&manifest, report);
            }
            let options = TransitImportOptions {
                name: payload.name.clone(),
                source_label: source.display().to_string(),
                service_start_date: payload.service_start.clone().unwrap_or_default(),
                service_days: payload.service_days.unwrap_or(DEFAULT_SERVICE_DAYS),
                realtime_details: payload.realtime_details,
            };
            let (bundle, report) = match &clip {
                Some(clip) => {
                    let (bundle, report) = import_gtfs_clipped(&source, options, clip)
                        .with_context(|| format!("importing GTFS feed {}", source.display()))?;
                    (bundle, Some(report))
                }
                None => (
                    import_gtfs(&source, options)
                        .with_context(|| format!("importing GTFS feed {}", source.display()))?,
                    None,
                ),
            };
            job.progress("Write", "Writing transit bundle", None);
            let manifest = write_transit_feed(
                &paths,
                bundle,
                &format!("GTFS transit feed {}", payload.name),
                &source.display().to_string(),
            )?;
            import_result(&manifest, report)
        },
    );
    Ok(Json(JobStarted { job_id }))
}

fn import_result(manifest: &TransitFeedManifest, clip: Option<GtfsClipReport>) -> Result<Value> {
    let mut result = json!({
        "feed_id": manifest.feed_id,
        "stop_count": manifest.stop_count,
        "route_count": manifest.route_count,
        "trip_count": manifest.trip_count,
        "connection_count": manifest.connection_count,
        "bundle_path": manifest.bundle_path,
    });
    if !manifest.timetable.is_default() {
        result["timetable"] = json!(manifest.timetable);
        result["service_start_date"] = json!(manifest.service_start_date);
        result["service_days"] = json!(manifest.service_days);
    }
    if let Some(report) = clip {
        result["clip"] = serde_json::to_value(report)?;
    }
    Ok(result)
}

/// Imports a feed in the pattern layout and writes its timetable and
/// manifest under `.netweevil/`.
fn import_pattern_feed(
    paths: &WorkspacePaths,
    source: &Path,
    options: &PatternImportOptions,
    source_path: &str,
) -> Result<(TransitFeedManifest, Option<GtfsClipReport>)> {
    let bundle_path = paths
        .transit_bundles_dir
        .join(TransitTimetableLayout::Patterns.bundle_file_name(&options.name));
    let (timetable, report) = import_gtfs_patterns(source, &bundle_path, options)
        .with_context(|| format!("importing GTFS feed {}", source.display()))?;
    let manifest =
        timetable
            .summary()
            .manifest(&options.name, source_path, now_rfc3339()?, &bundle_path);
    timetable.write(&bundle_path)?;
    write_json(
        paths
            .transit_feeds_dir
            .join(format!("{}.json", manifest.feed_id)),
        &manifest,
    )?;
    Ok((manifest, report))
}

/// Writes a transit bundle and its manifest under `.netweevil/` the way the
/// CLI import does, so both paths produce interchangeable feeds.
pub(crate) fn write_transit_feed(
    paths: &WorkspacePaths,
    bundle: TransitBundle,
    label: &str,
    source_path: &str,
) -> Result<TransitFeedManifest> {
    let summary = transit_import_summary(&bundle);
    let bundle_path = paths
        .transit_bundles_dir
        .join(format!("transit-{}.bin", bundle.feed_id));
    write_transit_bundle(&bundle_path, &bundle)?;
    let manifest = TransitFeedManifest {
        feed_id: bundle.feed_id.clone(),
        label: label.to_string(),
        source_path: source_path.to_string(),
        imported_at: now_rfc3339()?,
        service_start_date: summary.service_start_date.clone(),
        service_days: summary.service_days,
        agency_timezone: summary.agency_timezone.clone(),
        time_origin_unix_s: summary.time_origin_unix_s,
        stop_count: summary.stop_count as u64,
        route_count: summary.route_count as u64,
        trip_count: summary.trip_count as u64,
        connection_count: summary.connection_count as u64,
        timetable: TransitTimetableLayout::Connections,
        bundle_path: bundle_path.display().to_string(),
        stop_binding_source_path: None,
        bound_stop_count: bundle
            .stops
            .iter()
            .filter(|stop| stop.binding.is_some())
            .count() as u64,
        transfer_tables: Vec::new(),
        origin: None,
    };
    write_json(
        paths
            .transit_feeds_dir
            .join(format!("{}.json", manifest.feed_id)),
        &manifest,
    )?;
    Ok(manifest)
}

pub(crate) async fn delete_transit_feed(
    State(state): State<ApiState>,
    AxumPath(feed_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let workspace = Arc::clone(&state.workspace);
    crate::rt::spawn_blocking(move || remove_transit_feed(&workspace, &feed_id))
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    Ok(Json(json!({ "deleted": true })))
}

/// Unloads a feed if it is loaded, forgets it in the saved selection, and
/// deletes its manifest and bundle. The source GTFS file is left alone.
pub(crate) fn remove_transit_feed(workspace: &Workspace, feed_id: &str) -> Result<()> {
    if !is_identifier(feed_id) {
        bail!("'{feed_id}' is not a valid feed id");
    }
    let paths = &workspace.paths;
    let manifest_path = paths.transit_feeds_dir.join(format!("{feed_id}.json"));
    let manifest: TransitFeedManifest = read_json(&manifest_path)
        .with_context(|| format!("transit feed '{feed_id}' was not found"))?;
    if let Some(runtime) = workspace.runtime() {
        runtime.remove_transit_feed(feed_id);
        workspace.transit_feeds_changed();
    }
    NetworkStore::new(paths.transit_networks_dir()).remove_feed(feed_id)?;
    if let Some(mut saved) = read_workspace_config(paths)? {
        let before = saved.transit_feeds.len();
        saved.transit_feeds.retain(|id| id != feed_id);
        if saved.transit_feeds.len() != before {
            saved.updated_at = now_rfc3339().ok();
            write_workspace_config(paths, &saved)?;
        }
    }
    remove_workspace_file(paths, Path::new(&manifest.bundle_path));
    for table in &manifest.transfer_tables {
        remove_workspace_file(paths, Path::new(&table.path));
    }
    fs::remove_file(&manifest_path)
        .with_context(|| format!("removing {}", manifest_path.display()))?;
    info!(feed_id, "transit feed removed");
    Ok(())
}

/// Adds a freshly written feed to the running service and to the saved
/// selection so it survives a restart.
pub(crate) fn register_transit_feed(workspace: &Workspace, feed_id: &str) -> Result<bool> {
    let paths = &workspace.paths;
    let mut loaded = false;
    if let Some(runtime) = workspace.runtime() {
        let feed = crate::state::load_transit_feed(
            paths,
            &runtime.active.dataset_id,
            &runtime.profiles,
            feed_id,
            runtime.transit_feed(feed_id).as_deref(),
        )?;
        runtime.insert_transit_feed(feed);
        workspace.transit_feeds_changed();
        loaded = true;
    }
    if let Some(mut saved) = read_workspace_config(paths)?
        && !saved.transit_feeds.iter().any(|id| id == feed_id)
    {
        saved.transit_feeds.push(feed_id.to_string());
        saved.updated_at = now_rfc3339().ok();
        write_workspace_config(paths, &saved)?;
    }
    Ok(loaded)
}

// --- Activation -------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(crate) struct ActivateRequest {
    pub(crate) dataset_id: String,
    /// Profile file path (workspace, examples, or absolute).
    pub(crate) default_profile: String,
    #[serde(default)]
    pub(crate) profiles: Vec<String>,
    #[serde(default)]
    pub(crate) transit_feeds: Vec<String>,
    /// Imported historical traffic set; live updates work without one.
    #[serde(default)]
    pub(crate) traffic: Option<String>,
}

/// Loads the selection in the background (compiling profiles that were not
/// compiled for the dataset yet), swaps it in, and saves it as the default
/// for the next start.
pub(crate) async fn activate(
    State(state): State<ApiState>,
    Json(payload): Json<ActivateRequest>,
) -> Result<Json<JobStarted>, ApiError> {
    let paths = state.workspace.paths.clone();
    validate_identifier(&payload.dataset_id)?;
    for feed_id in &payload.transit_feeds {
        validate_identifier(feed_id)?;
    }
    if !paths
        .datasets_dir
        .join(format!("{}.json", payload.dataset_id))
        .exists()
    {
        return Err(ApiError::bad_request(format!(
            "dataset '{}' does not exist; import it first",
            payload.dataset_id
        )));
    }
    let resolve_profile = |raw: &str| -> Result<String, ApiError> {
        let path = resolve_profile_source(&paths, raw)
            .map_err(|error| ApiError::bad_request(error.to_string()))?;
        Ok(path.display().to_string())
    };
    let default_profile = resolve_profile(&payload.default_profile)?;
    let profiles = payload
        .profiles
        .iter()
        .map(|raw| resolve_profile(raw))
        .collect::<Result<Vec<_>, _>>()?;
    for feed_id in &payload.transit_feeds {
        if !paths
            .transit_feeds_dir
            .join(format!("{feed_id}.json"))
            .exists()
        {
            return Err(ApiError::bad_request(format!(
                "transit feed '{feed_id}' does not exist; import it first"
            )));
        }
    }
    ensure_no_runtime_job(&state.workspace)?;
    let selection = WorkspaceConfig {
        dataset_id: payload.dataset_id.clone(),
        default_profile,
        profiles,
        transit_feeds: payload.transit_feeds.clone(),
        traffic: payload.traffic.clone(),
        updated_at: None,
    };
    let workspace = Arc::clone(&state.workspace);
    let label = format!("Load dataset '{}'", payload.dataset_id);
    let job_id = spawn_job(
        Arc::clone(&state.workspace),
        "activate",
        &label,
        move |job| {
            let mut summary = reload_runtime(&workspace, &selection, |message| {
                job.progress("Load", message, None)
            })?;
            let mut saved = selection.clone();
            saved.updated_at = now_rfc3339().ok();
            write_workspace_config(&paths, &saved)?;
            summary["config_path"] = json!(paths.workspace_config_path.display().to_string());
            info!("workspace activated");
            Ok(summary)
        },
    );
    Ok(Json(JobStarted { job_id }))
}

// --- Reload and dataset updates ----------------------------------------------

/// Job kinds that replace the loaded runtime; only one runs at a time.
const RUNTIME_JOB_KINDS: [&str; 2] = ["activate", "dataset-update"];

pub(crate) fn ensure_no_runtime_job(workspace: &Workspace) -> Result<(), ApiError> {
    if RUNTIME_JOB_KINDS
        .iter()
        .any(|kind| workspace.jobs.is_running(kind))
    {
        return Err(ApiError::conflict(
            "another activation, reload or dataset update is still running",
        ));
    }
    Ok(())
}

/// Loads `selection` from disk while the current runtime keeps serving,
/// then swaps the new runtime in. Requests that already hold the previous
/// runtime finish on it; profiles compiled for an older topology are
/// recompiled during the load.
pub(crate) fn reload_runtime(
    workspace: &Workspace,
    selection: &WorkspaceConfig,
    progress: impl FnMut(&str),
) -> Result<Value> {
    let previous = workspace.runtime();
    let runtime = load_service_runtime(&workspace.paths, selection, previous.as_deref(), progress)?;
    // Live traffic is keyed by source feature ids, so it survives a reload.
    if let (Some(previous), Some(next)) = (
        previous
            .as_ref()
            .and_then(|previous| previous.traffic.as_ref().map(|t| Arc::clone(&t.service))),
        runtime.traffic.as_ref(),
    ) {
        next.carry_live_from(&previous);
    }
    let manifest = &runtime.dataset_manifest;
    let summary = json!({
        "dataset_id": manifest.dataset_id.0,
        "topology_bundle_id": manifest.topology_bundle.as_ref().map(|bundle| bundle.bundle_id.0.clone()),
        "default_profile_id": runtime.default_profile_id,
        "profile_ids": runtime.profiles.keys().cloned().collect::<Vec<_>>(),
        "transit_feed_ids": runtime.transit_feed_ids(),
    });
    workspace.set_runtime(Some(Arc::new(runtime)));
    info!(dataset_id = %selection.dataset_id, "runtime swapped in");
    Ok(summary)
}

/// Loads a dataset again when it is the loaded one; `null` otherwise.
pub(crate) fn reload_if_loaded(
    workspace: &Workspace,
    dataset_id: &str,
    job: &JobHandle,
) -> Result<Value> {
    let selection = workspace
        .runtime()
        .map(|runtime| runtime.active.clone())
        .filter(|active| active.dataset_id == dataset_id);
    match selection {
        Some(selection) => reload_runtime(workspace, &selection, |message| {
            job.progress("Reload", message, None)
        }),
        None => Ok(Value::Null),
    }
}

/// `GET /v1/workspace/datasets/{dataset_id}/states`: the states that the
/// dataset had before edits were applied to it.
pub(crate) async fn list_dataset_states(
    State(state): State<ApiState>,
    AxumPath(dataset_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    validate_identifier(&dataset_id)?;
    let paths = &state.workspace.paths;
    let failed = |error: anyhow::Error| ApiError::internal(format!("{error:#}"));
    let present = netweevil_persist::read_dataset_manifest(paths, &dataset_id)
        .map_err(|_| ApiError::not_found(format!("dataset '{dataset_id}' does not exist")))?;
    let topology = |manifest: &DatasetManifest| {
        let bundle = manifest.topology_bundle.as_ref();
        bundle.map(|bundle| bundle.bundle_id.0.clone())
    };
    let states = netweevil_persist::dataset_states(paths, &dataset_id).map_err(failed)?;
    let states = states
        .iter()
        .map(|known| {
            json!({
                "state": known.state,
                "saved_at": known.saved_at,
                "reason": known.reason,
                "topology": topology(&known.manifest),
                "present": topology(&known.manifest) == topology(&present),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(json!({
        "dataset_id": dataset_id, "topology": topology(&present), "states": states,
    })))
}

/// `POST /v1/workspace/datasets/{dataset_id}/states/{state}/restore`: makes
/// a saved state the present one and loads it.
pub(crate) async fn restore_dataset_state_handler(
    State(state): State<ApiState>,
    AxumPath((dataset_id, number)): AxumPath<(String, u32)>,
) -> Result<Json<JobStarted>, ApiError> {
    validate_identifier(&dataset_id)?;
    let known = netweevil_persist::dataset_states(&state.workspace.paths, &dataset_id)
        .map_err(|error| ApiError::internal(format!("{error:#}")))?;
    if !known.iter().any(|known| known.state == number) {
        return Err(ApiError::not_found(format!(
            "dataset '{dataset_id}' has no state {number}"
        )));
    }
    ensure_no_runtime_job(&state.workspace)?;
    let workspace = Arc::clone(&state.workspace);
    let label = format!("Restore state {number} of dataset '{dataset_id}'");
    let job_id = spawn_job(
        Arc::clone(&state.workspace),
        "dataset-update",
        &label,
        move |job| {
            netweevil_persist::restore_dataset_state(&workspace.paths, &dataset_id, number)?;
            let reloaded = reload_if_loaded(&workspace, &dataset_id, &job)?;
            // Stored documents can name edges of another build of the dataset.
            let planner =
                crate::planner::planner_check_result(&workspace.paths, &dataset_id, false);
            Ok(json!({
                "dataset_id": dataset_id, "state": number, "reloaded": reloaded,
                "planner": planner,
            }))
        },
    );
    Ok(Json(JobStarted { job_id }))
}

/// Reloads the loaded selection (or the saved one) from disk, picking up a
/// dataset that `netweevil dataset update` changed while the API runs.
pub(crate) async fn reload(State(state): State<ApiState>) -> Result<Json<JobStarted>, ApiError> {
    let selection = match state.workspace.runtime() {
        Some(runtime) => runtime.active.clone(),
        None => read_workspace_config(&state.workspace.paths)
            .map_err(|error| ApiError::internal(error.to_string()))?
            .ok_or_else(|| {
                ApiError::bad_request(
                    "no dataset is loaded or saved; POST /v1/workspace/activate first",
                )
            })?,
    };
    ensure_no_runtime_job(&state.workspace)?;
    let workspace = Arc::clone(&state.workspace);
    let label = format!("Reload dataset '{}'", selection.dataset_id);
    let job_id = spawn_job(
        Arc::clone(&state.workspace),
        "activate",
        &label,
        move |job| {
            reload_runtime(&workspace, &selection, |message| {
                job.progress("Load", message, None)
            })
        },
    );
    Ok(Json(JobStarted { job_id }))
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ReorderMode {
    #[default]
    Auto,
    Always,
    Never,
}

#[derive(Debug, Deserialize)]
pub(crate) struct DatasetUpdateRequest {
    /// osmChange files, as upload names in `.netweevil/uploads/`, applied in order.
    #[serde(default)]
    pub(crate) diffs: Vec<String>,
    /// A newer OSM PBF extract (an upload name), instead of change files.
    #[serde(default)]
    pub(crate) source: Option<String>,
    #[serde(default)]
    pub(crate) reorder: ReorderMode,
    #[serde(default)]
    pub(crate) max_fill_growth: Option<f64>,
    /// Instead of `diffs` or `source`: rebuild the dataset from its source
    /// snapshot with this compaction.
    #[serde(default)]
    pub(crate) compaction: Option<CompactionRequest>,
    /// Store new versions of the scenarios, parts and plans that name edges
    /// by id. Without it the job only reports changes that differ.
    #[serde(default)]
    pub(crate) migrate_scenarios: bool,
}

/// Applies change files (or a newer extract) to an OSM dataset in the
/// background. When the dataset is the loaded one, the updated build is
/// loaded next to the running one and swapped in once ready.
pub(crate) async fn update_dataset_handler(
    State(state): State<ApiState>,
    AxumPath(dataset_id): AxumPath<String>,
    Json(payload): Json<DatasetUpdateRequest>,
) -> Result<Json<JobStarted>, ApiError> {
    validate_identifier(&dataset_id)?;
    let paths = state.workspace.paths.clone();
    if !paths
        .datasets_dir
        .join(format!("{dataset_id}.json"))
        .exists()
    {
        return Err(ApiError::not_found(format!(
            "dataset '{dataset_id}' does not exist"
        )));
    }
    let resolve = |raw: &str| {
        resolve_upload(&paths, raw).map_err(|error| ApiError::bad_request(error.to_string()))
    };
    let input = match (
        payload.source.as_deref(),
        payload.diffs.is_empty(),
        payload.compaction,
    ) {
        (None, true, Some(compaction)) => DatasetUpdateInput::Compaction(compaction.options()?),
        (Some(source), true, None) => DatasetUpdateInput::Source(resolve(source)?),
        (None, false, None) => DatasetUpdateInput::OsmChanges(
            payload
                .diffs
                .iter()
                .map(|diff| resolve(diff))
                .collect::<Result<_, _>>()?,
        ),
        _ => {
            return Err(ApiError::bad_request(
                "give one of `diffs` (osmChange files), `source` (an OSM PBF extract) or `compaction`",
            ));
        }
    };
    let reorder = match payload.reorder {
        // A changed compaction changes the edge set everywhere, so the
        // previous order does not carry over.
        _ if payload.compaction.is_some() => ReorderPolicy::Always,
        ReorderMode::Auto => ReorderPolicy::Auto {
            max_fill_growth: payload.max_fill_growth.unwrap_or(DEFAULT_MAX_FILL_GROWTH),
        },
        ReorderMode::Always => ReorderPolicy::Always,
        ReorderMode::Never => ReorderPolicy::Never,
    };
    ensure_no_runtime_job(&state.workspace)?;
    let workspace = Arc::clone(&state.workspace);
    let label = format!("Update dataset '{dataset_id}'");
    let job_id = spawn_job(
        Arc::clone(&state.workspace),
        "dataset-update",
        &label,
        move |job| {
            let report = update_dataset(
                &workspace.paths,
                DatasetUpdateOptions {
                    dataset_id: dataset_id.clone(),
                    input,
                    reorder,
                },
                |event| job.progress(event.stage.label(), &event.message, event.stage_percent),
            )?;
            let reloaded = reload_if_loaded(&workspace, &dataset_id, &job)?;
            let planner = crate::planner::planner_check_result(
                &workspace.paths,
                &dataset_id,
                payload.migrate_scenarios,
            );
            Ok(json!({
                "dataset_id": dataset_id,
                "planner": planner,
                "last_update": report.manifest.last_update,
                "stage_seconds": report.stage_seconds,
                "reloaded": reloaded,
            }))
        },
    );
    Ok(Json(JobStarted { job_id }))
}

#[cfg(test)]
mod tests;
