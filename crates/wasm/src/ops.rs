//! Operations of the browser module that the HTTP API has no endpoint for.
//! On a computer the `netweevil` command does this work; here the page
//! calls it through [`crate::nw_op`]. Each operation takes a JSON request
//! and returns a JSON value.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};
use netweevil_core::{LocalFrame, RoadClass};
use netweevil_demand::write::{self, store_layer};
use netweevil_demand::{
    ExtractOptions, Geometry, LayerSpec, Preset, Shape, WeightRule, extract, extracted_cells,
    extracted_points,
};
use netweevil_ingest::indoor::{IndoorSourceOptions, read_indoor_source};
use netweevil_ingest::{
    OsmTagFilter, TrafficSynthesisOptions, read_traffic_source, synthesize_traffic_source,
    traffic_binding_stats,
};
use netweevil_persist::indoor::{read_indoor_site_manifests, remove_indoor_site};
use netweevil_persist::manifest::{
    AlgorithmInfo, BundleRef, RunKind, RunStatus, SoftwareInfo, new_run_manifest, now_rfc3339,
};
use netweevil_persist::{
    TrafficManifest, WorkspacePaths, read_dataset_manifest, read_topology_bundle,
    read_traffic_manifests, traffic_bundle_path, write_json, write_run_manifest,
    write_traffic_bundle, write_traffic_manifest,
};
use netweevil_report::{load_run_result_summary, render_run_html, render_run_markdown};
use serde::Deserialize;
use serde_json::{Value, json};

/// Directory, under the state directory, of files written for download.
pub(crate) fn exports_dir(paths: &WorkspacePaths) -> PathBuf {
    paths.state_dir.join("exports")
}

fn file_name(name: &str) -> Result<&str> {
    ensure!(
        !name.is_empty() && !name.contains(['/', '\\']) && !name.starts_with('.'),
        "'{name}' is not a file name"
    );
    Ok(name)
}

fn upload(paths: &WorkspacePaths, name: &str) -> Result<PathBuf> {
    let path = paths.uploads_dir.join(file_name(name)?);
    ensure!(path.exists(), "no uploaded file '{name}'");
    Ok(path)
}

fn export(paths: &WorkspacePaths, name: &str) -> Result<PathBuf> {
    let dir = exports_dir(paths);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir.join(file_name(name)?))
}

fn parse<T: for<'de> Deserialize<'de>>(body: &[u8], what: &str) -> Result<T> {
    serde_json::from_slice(body).with_context(|| format!("invalid {what} request"))
}

fn size_of(path: &Path) -> u64 {
    std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0)
}

// --- Historical traffic -------------------------------------------------------

#[derive(Deserialize)]
struct TrafficImport {
    /// Upload name of the source document (`.yml`, `.yaml` or `.json`). CSV
    /// files it names are read from the uploads too.
    source: String,
    dataset_id: String,
    #[serde(default)]
    name: Option<String>,
}

pub(crate) fn traffic_import(paths: &WorkspacePaths, body: &[u8]) -> Result<Value> {
    let request: TrafficImport = parse(body, "traffic import")?;
    let source = upload(paths, &request.source)?;
    import_traffic_source(paths, &source, &request.dataset_id, request.name.as_deref())
}

fn import_traffic_source(
    paths: &WorkspacePaths,
    source: &Path,
    dataset_id: &str,
    name: Option<&str>,
) -> Result<Value> {
    let dataset = read_dataset_manifest(paths, dataset_id)
        .with_context(|| format!("reading dataset manifest for '{dataset_id}'"))?;
    let topology_ref = dataset
        .topology_bundle
        .context("dataset is missing a topology bundle")?;
    let topology = read_topology_bundle(&topology_ref.path)?;
    let imported = read_traffic_source(source, name, Some(&topology))?;
    let bundle = imported.bundle;
    let stats = traffic_binding_stats(&bundle, &topology);
    if stats.matched_edge_count == 0 {
        bail!(
            "no road of dataset '{dataset_id}' matches a feature of traffic set '{}'; the feature ids must be the OpenStreetMap way ids of the dataset",
            bundle.traffic_id
        );
    }
    let bundle_path = traffic_bundle_path(paths, &bundle.traffic_id);
    write_traffic_bundle(&bundle_path, &bundle)?;
    let manifest = TrafficManifest {
        traffic_id: bundle.traffic_id.clone(),
        dataset_id: dataset_id.to_string(),
        timezone: bundle.timezone.clone(),
        bucket_minutes: bundle.bucket_minutes,
        pattern_count: bundle.pattern_count(),
        feature_count: stats.feature_count,
        matched_feature_count: stats.matched_feature_count,
        matched_edge_count: stats.matched_edge_count,
        source_paths: imported.source_paths,
        created_at: now_rfc3339()?,
        bundle: BundleRef {
            bundle_id: netweevil_core::CacheBundleId::new(format!("traffic-{}", bundle.traffic_id)),
            path: bundle_path.display().to_string(),
        },
    };
    write_traffic_manifest(paths, &manifest)?;
    Ok(json!({"traffic": manifest, "bundle_bytes": size_of(&bundle_path)}))
}

#[derive(Deserialize)]
struct TrafficSynthesize {
    dataset_id: String,
    name: String,
    #[serde(default = "default_timezone")]
    timezone: String,
    #[serde(default = "default_bucket")]
    bucket_minutes: u16,
    /// Road classes that get speed patterns; the four main classes when empty.
    #[serde(default)]
    road_classes: Vec<RoadClass>,
    #[serde(default = "default_variants")]
    variants: u32,
    /// Import the set after writing it.
    #[serde(default = "default_true")]
    import: bool,
}

fn default_timezone() -> String {
    "Europe/Amsterdam".to_string()
}

fn default_bucket() -> u16 {
    15
}

fn default_variants() -> u32 {
    4
}

fn default_true() -> bool {
    true
}

/// Writes a synthetic weekday and weekend speed source for the roads of a
/// dataset as two files for download, and imports it.
pub(crate) fn traffic_synthesize(paths: &WorkspacePaths, body: &[u8]) -> Result<Value> {
    let request: TrafficSynthesize = parse(body, "traffic synthesis")?;
    file_name(&request.name)?;
    let dataset = read_dataset_manifest(paths, &request.dataset_id)?;
    let topology_ref = dataset
        .topology_bundle
        .context("dataset is missing a topology bundle")?;
    let topology = read_topology_bundle(&topology_ref.path)?;
    let road_classes = if request.road_classes.is_empty() {
        vec![
            RoadClass::Motorway,
            RoadClass::Trunk,
            RoadClass::Primary,
            RoadClass::Secondary,
        ]
    } else {
        request.road_classes
    };
    let (mut document, assignments) = synthesize_traffic_source(
        &topology,
        &request.name,
        &TrafficSynthesisOptions {
            timezone: request.timezone,
            bucket_minutes: request.bucket_minutes,
            road_classes,
            variants: request.variants,
        },
    )?;
    let document_name = format!("{}.yml", request.name);
    let csv_name = format!("{}_assignments.csv", request.name);
    document.assignments_csv = Some(PathBuf::from(&csv_name));
    let document_path = export(paths, &document_name)?;
    let csv_path = export(paths, &csv_name)?;
    let yaml = format!(
        "# Synthetic weekday and weekend congestion by road class, for testing\n# traffic-aware routing. Not observed data.\n{}",
        serde_yaml::to_string(&document)?
    );
    std::fs::write(&document_path, yaml)?;
    std::fs::write(&csv_path, &assignments)?;
    let imported = if request.import {
        Some(import_traffic_source(
            paths,
            &document_path,
            &request.dataset_id,
            Some(&request.name),
        )?)
    } else {
        None
    };
    Ok(json!({
        "files": [document_name, csv_name],
        "pattern_count": document.patterns.len(),
        "feature_count": assignments.lines().count().saturating_sub(1),
        "imported": imported,
    }))
}

pub(crate) fn traffic_list(paths: &WorkspacePaths) -> Result<Value> {
    Ok(json!({"traffic": read_traffic_manifests(paths)?}))
}

#[derive(Deserialize)]
struct Named {
    name: String,
}

pub(crate) fn traffic_delete(paths: &WorkspacePaths, body: &[u8]) -> Result<Value> {
    let request: Named = parse(body, "traffic delete")?;
    file_name(&request.name)?;
    let manifest =
        netweevil_persist::traffic_manifest_dir(paths).join(format!("{}.json", request.name));
    ensure!(manifest.exists(), "no traffic set '{}'", request.name);
    std::fs::remove_file(&manifest)?;
    let bundle = traffic_bundle_path(paths, &request.name);
    if bundle.exists() {
        std::fs::remove_file(&bundle)?;
    }
    Ok(json!({"deleted": request.name}))
}

// --- Indoor sites ----------------------------------------------------------------

#[derive(Deserialize)]
struct IndoorImport {
    /// Upload name: an engine input `.json`, or `.osm.pbf` / `.osm` with
    /// Simple Indoor Tagging.
    source: String,
    name: String,
    #[serde(default)]
    label: Option<String>,
    /// Site origin as `[lon, lat]`.
    #[serde(default)]
    anchor: Option<[f64; 2]>,
    #[serde(default)]
    rotation_deg: f64,
    #[serde(default)]
    elevation_m: f64,
    #[serde(default)]
    crs: Option<String>,
    /// `[min_lon, min_lat, max_lon, max_lat]`, for OpenStreetMap sources.
    #[serde(default)]
    bbox: Option<[f64; 4]>,
}

pub(crate) fn indoor_import(paths: &WorkspacePaths, body: &[u8]) -> Result<Value> {
    let request: IndoorImport = parse(body, "indoor import")?;
    let source_path = upload(paths, &request.source)?;
    let anchor = request.anchor.map(|[lon, lat]| LocalFrame {
        lon,
        lat,
        rotation_deg: request.rotation_deg,
        elevation_m: request.elevation_m,
    });
    if anchor.is_none() && (request.rotation_deg != 0.0 || request.elevation_m != 0.0) {
        bail!("a rotation or an elevation needs the position of the site origin");
    }
    let options = IndoorSourceOptions {
        anchor,
        crs: request.crs.filter(|crs| !crs.trim().is_empty()),
        bbox: request.bbox,
    };
    let source = read_indoor_source(&source_path, &options)?;
    let osm = source.osm.as_ref().map(|stats| {
        json!({
            "rooms": stats.rooms, "corridors": stats.corridors, "areas": stats.areas,
            "doors": stats.doors, "entrances": stats.entrances, "edges": stats.edges,
            "stairs": stats.stairs, "lifts": stats.lifts, "escalators": stats.escalators,
            "travelators": stats.travelators, "barriers": stats.barriers, "pois": stats.pois,
            "levels": stats.levels, "storey_height_m": stats.storey_height_m,
            "skipped_doors": stats.skipped_doors,
        })
    });
    let built = netweevil_site::build_site(
        paths,
        &request.name,
        request.label.filter(|label| !label.trim().is_empty()),
        source.input,
        source.frame,
        source.source,
    )?;
    Ok(json!({"site": built.manifest, "compile": built.report, "osm": osm}))
}

pub(crate) fn indoor_list(paths: &WorkspacePaths) -> Result<Value> {
    Ok(json!({"sites": read_indoor_site_manifests(paths)?}))
}

pub(crate) fn indoor_delete(paths: &WorkspacePaths, body: &[u8]) -> Result<Value> {
    let request: Named = parse(body, "indoor delete")?;
    remove_indoor_site(paths, &request.name)?;
    Ok(json!({"deleted": request.name}))
}

// --- Demand layers -----------------------------------------------------------------

pub(crate) fn demand_presets() -> Value {
    let presets = Preset::ALL
        .into_iter()
        .map(|preset| {
            let filters = preset
                .spec()
                .filters
                .iter()
                .map(|filter| match filter.values.as_slice() {
                    [] => filter.key.clone(),
                    values => format!("{}={}", filter.key, values.join(",")),
                })
                .collect::<Vec<_>>();
            json!({"name": preset.name(), "description": preset.description(), "filters": filters})
        })
        .collect::<Vec<_>>();
    json!({"presets": presets})
}

#[derive(Deserialize)]
struct CustomLayer {
    name: String,
    /// `key` or `key=value1,value2`.
    filters: Vec<String>,
    #[serde(default = "default_weight")]
    weight: String,
    #[serde(default)]
    areas_only: bool,
}

fn default_weight() -> String {
    "count".to_string()
}

#[derive(Deserialize)]
struct LayerScale {
    layer: String,
    /// Divides the weights by a floor area per unit (m2 per resident).
    #[serde(default)]
    per: Option<f64>,
    /// Scales the weights to a known total.
    #[serde(default)]
    total: Option<f64>,
}

#[derive(Deserialize)]
struct DemandExtract {
    /// Upload name of an OpenStreetMap PBF or an Overture GeoParquet file.
    source: String,
    #[serde(default)]
    presets: Vec<String>,
    #[serde(default)]
    custom: Vec<CustomLayer>,
    #[serde(default)]
    scale: Vec<LayerScale>,
    /// Areas larger than two cells of this resolution become points at the
    /// cells they cover; 0 keeps one point per area.
    #[serde(default = "default_split")]
    split_resolution: u8,
    /// Export name of the weighted points (`.csv` or `.geojson`).
    #[serde(default)]
    points_file: Option<String>,
    /// Export name of the area features as GeoJSON polygons.
    #[serde(default)]
    polygons_file: Option<String>,
    /// H3 resolution of the cell outputs.
    #[serde(default)]
    resolution: Option<u8>,
    /// Export name of the cell table (`.csv`, `.geojson` or `.json`).
    #[serde(default)]
    cells_file: Option<String>,
    /// Cell layer the columns are stored in.
    #[serde(default)]
    layer_id: Option<String>,
    /// Most points returned in the reply for the map; the files hold all.
    #[serde(default = "default_preview")]
    preview_points: usize,
    #[serde(default)]
    options: ExtractTuning,
}

fn default_split() -> u8 {
    10
}

fn default_preview() -> usize {
    20_000
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ExtractTuning {
    default_levels: Option<f64>,
    min_building_area_m2: Option<f64>,
    unknown_building_share: Option<f64>,
    poi_floor_area_m2: Option<f64>,
    landuse_floor_ratio: Option<f64>,
}

pub(crate) fn demand_extract(paths: &WorkspacePaths, body: &[u8]) -> Result<Value> {
    let request: DemandExtract = parse(body, "demand extraction")?;
    let source = upload(paths, &request.source)?;
    let mut layers = request
        .presets
        .iter()
        .map(|preset| Preset::parse(preset).map(Preset::spec))
        .collect::<Result<Vec<_>>>()?;
    for custom in &request.custom {
        ensure!(
            !custom.filters.is_empty(),
            "layer '{}' needs at least one tag filter",
            custom.name
        );
        layers.push(LayerSpec {
            name: custom.name.clone(),
            filters: custom
                .filters
                .iter()
                .map(|filter| OsmTagFilter::parse(filter))
                .collect::<Result<_>>()?,
            weight: WeightRule::parse(&custom.weight)?,
            shape: if custom.areas_only {
                Shape::Areas
            } else {
                Shape::Any
            },
        });
    }
    ensure!(!layers.is_empty(), "choose at least one layer");
    let mut names = std::collections::BTreeSet::new();
    for layer in &layers {
        ensure!(
            names.insert(layer.name.clone()),
            "layer '{}' is given twice",
            layer.name
        );
    }
    let defaults = ExtractOptions::default();
    let tuning = &request.options;
    let options = ExtractOptions {
        default_levels: tuning.default_levels.unwrap_or(defaults.default_levels),
        min_building_area_m2: tuning
            .min_building_area_m2
            .unwrap_or(defaults.min_building_area_m2),
        unknown_building_share: tuning
            .unknown_building_share
            .unwrap_or(defaults.unknown_building_share),
        poi_floor_area_m2: tuning
            .poi_floor_area_m2
            .unwrap_or(defaults.poi_floor_area_m2),
        landuse_floor_ratio: tuning
            .landuse_floor_ratio
            .unwrap_or(defaults.landuse_floor_ratio),
        ..defaults
    };
    crate::host_progress(
        &json!({"stage": "Demand", "message": "Reading the source", "percent": null}).to_string(),
    );
    let (mut features, report) = extract(&source, &layers, &options)?;
    for scale in &request.scale {
        let index = layers
            .iter()
            .position(|layer| layer.name == scale.layer)
            .with_context(|| format!("no layer '{}' in this extraction", scale.layer))?;
        if let Some(per) = scale.per {
            ensure!(
                per > 0.0,
                "the area per unit of '{}' must be positive",
                scale.layer
            );
            for feature in features.iter_mut().filter(|feature| feature.layer == index) {
                feature.weight /= per;
            }
        }
        if let Some(total) = scale.total {
            let sum = features
                .iter()
                .filter(|feature| feature.layer == index)
                .map(|feature| feature.weight)
                .sum::<f64>();
            ensure!(sum > 0.0, "layer '{}' has no weight to scale", scale.layer);
            for feature in features.iter_mut().filter(|feature| feature.layer == index) {
                feature.weight *= total / sum;
            }
        }
    }
    let layer_totals = layers
        .iter()
        .enumerate()
        .map(|(index, layer)| {
            let (count, total) = features
                .iter()
                .filter(|feature| feature.layer == index)
                .fold((0_usize, 0.0), |(count, total), feature| {
                    (count + 1, total + feature.weight)
                });
            json!({"layer": layer.name, "features": count, "weight": total})
        })
        .collect::<Vec<_>>();

    let split = match request.split_resolution {
        0 => None,
        value => Some(netweevil_h3::parse_resolution(value)?),
    };
    let points = extracted_points(&features, &layers, split);
    let mut files = Vec::new();
    if let Some(name) = &request.points_file {
        let path = export(paths, name)?;
        write::write_points(&path, &points)?;
        files.push(json!({"name": name, "bytes": size_of(&path), "rows": points.len()}));
    }
    if let Some(name) = &request.polygons_file {
        let polygons = features
            .iter()
            .filter(|feature| matches!(feature.geometry, Geometry::Polygons(_)))
            .map(|feature| feature.to_feature(&layers[feature.layer].name))
            .collect::<Vec<_>>();
        let path = export(paths, name)?;
        write::write_file_json(&path, &write::polygons_geojson(&polygons))?;
        files.push(json!({"name": name, "bytes": size_of(&path), "rows": polygons.len()}));
    }
    let mut cells = Value::Null;
    if let Some(resolution) = request.resolution {
        let resolution = netweevil_h3::parse_resolution(resolution)?;
        let rows = extracted_cells(&features, layers.len(), resolution);
        let columns = layers
            .iter()
            .map(|layer| layer.name.clone())
            .collect::<Vec<_>>();
        if let Some(name) = &request.cells_file {
            let path = export(paths, name)?;
            write::write_cells(&path, &columns, &rows)?;
            files.push(json!({"name": name, "bytes": size_of(&path), "rows": rows.len()}));
        }
        let stored = match &request.layer_id {
            Some(layer_id) => {
                let layer = store_layer(&paths.cell_layers_dir, layer_id, &columns, &rows)?;
                Some(json!({"layer_id": layer.layer_id, "cells": layer.cells.len()}))
            }
            None => None,
        };
        cells = json!({"count": rows.len(), "columns": columns, "stored": stored});
    }
    let preview = &points[..points.len().min(request.preview_points)];
    Ok(json!({
        "source_features": report.source_features,
        "incomplete_relations": report.incomplete_relations,
        "read_seconds": report.read_seconds,
        "total_seconds": report.total_seconds,
        "layers": layer_totals,
        "point_count": points.len(),
        "points": preview,
        "files": files,
        "cells": cells,
    }))
}

// --- Run reports and result files ------------------------------------------------------

#[derive(Deserialize)]
struct ReportRequest {
    /// The analysis: `route`, `directions`, `od`, `matrix`, `accessibility`,
    /// `service_area`, `service_area_sequence`, `betweenness`,
    /// `scenario_batch`, `location_allocation`, `vrp`, `trip` or
    /// `simulation`.
    kind: String,
    dataset_id: String,
    /// Profile file the analysis ran with.
    profile_path: String,
    /// The request as it was sent.
    request: Value,
    /// The `result` of the reply.
    result: Value,
    #[serde(default)]
    engine: Option<String>,
    #[serde(default)]
    acceleration: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

fn run_kind(kind: &str) -> Result<RunKind> {
    Ok(match kind {
        "route" => RunKind::Route,
        "directions" => RunKind::Directions,
        "route_batch" => RunKind::RouteBatch,
        "od" => RunKind::Od,
        "matrix" => RunKind::Matrix,
        "accessibility" => RunKind::Accessibility,
        "location_allocation" => RunKind::LocationAllocation,
        "vrp" => RunKind::VehicleRouting,
        "service_area" => RunKind::ServiceArea,
        "service_area_sequence" => RunKind::ServiceAreaSequence,
        "betweenness" => RunKind::Betweenness,
        "scenario_batch" => RunKind::ScenarioBatch,
        "simulation" => RunKind::Simulation,
        "trip" => RunKind::Trip,
        other => bail!("no report for analysis '{other}'"),
    })
}

/// Writes the run (manifest and result) to the runs directory, renders its
/// report as Markdown and HTML into the reports directory, and returns both
/// texts.
pub(crate) fn report(paths: &WorkspacePaths, body: &[u8]) -> Result<Value> {
    let request: ReportRequest = parse(body, "report")?;
    let kind = run_kind(&request.kind)?;
    let profile = netweevil_profile::load_profile(&request.profile_path)?;
    let mut manifest = new_run_manifest(
        kind,
        request.dataset_id,
        &profile,
        "browser app",
        RunStatus::Succeeded,
        request
            .message
            .unwrap_or_else(|| format!("{} run in the browser app", request.kind)),
        SoftwareInfo {
            executable: "netweevil browser app".to_string(),
            version: env!("CARGO_PKG_VERSION").to_string(),
            git_commit: option_env!("NETWEEVIL_GIT_COMMIT").map(ToString::to_string),
        },
        None,
        AlgorithmInfo {
            engine: request.engine.unwrap_or_else(|| "auto".to_string()),
            graph_model: "directed_edge_graph".to_string(),
            acceleration: request
                .acceleration
                .unwrap_or_else(|| "customizable_contraction_hierarchy".to_string()),
        },
        "Computed by the NetWeevil engine in a browser tab. The request is recorded in full.",
    )?;
    std::fs::create_dir_all(&paths.runs_dir)?;
    std::fs::create_dir_all(&paths.reports_dir)?;
    let result_path = paths
        .runs_dir
        .join(format!("{}-result.json", manifest.run_id));
    write_json(&result_path, &request.result)?;
    manifest.effective_request = Some(request.request);
    manifest.result_path = Some(result_path.display().to_string());
    let html_path = paths.reports_dir.join(format!("{}.html", manifest.run_id));
    manifest.report_path = Some(html_path.display().to_string());
    // A result the summary reader cannot parse (a GeoJSON reply) still gets
    // the report of its manifest.
    let summary = load_run_result_summary(&manifest).unwrap_or(None);
    let markdown = render_run_markdown(&manifest, summary.as_ref());
    let html = render_run_html(&manifest, summary.as_ref());
    std::fs::write(&html_path, &html)?;
    std::fs::write(
        paths.reports_dir.join(format!("{}.md", manifest.run_id)),
        &markdown,
    )?;
    write_run_manifest(paths, &manifest)?;
    Ok(json!({
        "run_id": manifest.run_id,
        "manifest": manifest,
        "markdown": markdown,
        "html": html,
    }))
}

#[derive(Deserialize)]
struct ExportRequest {
    /// `route`, `od`, `matrix`, `service_area`, `service_area_sequence` or
    /// `betweenness`.
    kind: String,
    /// Export file name; its extension selects the format (`.gpkg`,
    /// `.parquet`, `.geoparquet`, `.csv`, `.geojson`, `.json`).
    file_name: String,
    /// The `request` of the body that was sent.
    request: Value,
    /// The `result` of the reply.
    result: Value,
}

/// Writes a result in one of the file formats of `netweevil analyze --out`.
pub(crate) fn export_result(paths: &WorkspacePaths, body: &[u8]) -> Result<Value> {
    let request: ExportRequest = parse(body, "export")?;
    let path = export(paths, &request.file_name)?;
    let from = |value: Value, what: &str| -> Result<Value> {
        ensure!(!value.is_null(), "the {what} is missing");
        Ok(value)
    };
    let result = from(request.result, "result")?;
    let source = from(request.request, "request")?;
    match request.kind.as_str() {
        "route" => netweevil_report::write_route_result(
            &path,
            &serde_json::from_value(source).context("reading the route request")?,
            &serde_json::from_value(result).context("reading the route result")?,
        )?,
        "od" => netweevil_report::write_od_result(
            &path,
            &serde_json::from_value(source).context("reading the OD request")?,
            &serde_json::from_value(result).context("reading the OD result")?,
        )?,
        "matrix" => {
            let origins = source.get("origins").cloned().unwrap_or(Value::Null);
            let destinations = source.get("destinations").cloned().unwrap_or(Value::Null);
            netweevil_report::write_matrix_result(
                &path,
                &serde_json::from_value(origins).context("reading the matrix origins")?,
                &serde_json::from_value(destinations).context("reading the matrix destinations")?,
                &serde_json::from_value(result).context("reading the matrix result")?,
            )?
        }
        "service_area" => netweevil_report::write_service_area_result(
            &path,
            &serde_json::from_value(source).context("reading the service area request")?,
            &serde_json::from_value(result).context("reading the service area result")?,
        )?,
        "service_area_sequence" => netweevil_report::write_service_area_sequence_result(
            &path,
            &serde_json::from_value(result).context("reading the area sequence result")?,
        )?,
        "betweenness" => netweevil_report::write_betweenness_result(
            &path,
            &serde_json::from_value(result).context("reading the betweenness result")?,
        )?,
        other => bail!("results of '{other}' have no file export"),
    }
    Ok(json!({"file_name": request.file_name, "bytes": size_of(&path)}))
}

// --- Vehicle routing problem files -------------------------------------------------

use netweevil_fleetplan::vrp::io::{Instance, Rounding, parse_instance};
use netweevil_fleetplan::vrp::{SolveOptions, TimeWindow};

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct VehicleEdit {
    count: Option<usize>,
    /// Capacity in the first dimension of the file.
    capacity: Option<f64>,
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct ClientEdit {
    /// Amount delivered, in the first dimension of the file.
    amount: Option<f64>,
    service_s: Option<f64>,
    earliest_s: Option<f64>,
    latest_s: Option<f64>,
}

#[derive(Deserialize)]
struct InstanceRequest {
    /// The VRPLIB or Solomon file.
    text: String,
    /// `exact`, `nearest`, `one_decimal` or `three_decimals`.
    #[serde(default)]
    rounding: Option<String>,
    /// Changes by index of the vehicle types and clients of the file.
    #[serde(default)]
    vehicle_types: Vec<VehicleEdit>,
    #[serde(default)]
    clients: Vec<ClientEdit>,
    #[serde(default)]
    options: Option<SolveOptions>,
}

fn rounding(name: Option<&str>) -> Result<Rounding> {
    Ok(match name.unwrap_or("exact") {
        "exact" => Rounding::Exact,
        "nearest" => Rounding::Nearest,
        "one_decimal" => Rounding::TruncateOneDecimal,
        "three_decimals" => Rounding::ThreeDecimals,
        other => {
            bail!("unknown rounding '{other}'; use exact, nearest, one_decimal or three_decimals")
        }
    })
}

fn read_instance(request: &InstanceRequest) -> Result<Instance> {
    let mut instance = parse_instance(&request.text, rounding(request.rounding.as_deref())?)
        .context("the file is neither a VRPLIB nor a Solomon problem")?;
    let problem = &mut instance.problem;
    ensure!(
        request.vehicle_types.len() <= problem.vehicle_types.len(),
        "the file has {} vehicle types",
        problem.vehicle_types.len()
    );
    ensure!(
        request.clients.len() <= problem.clients.len(),
        "the file has {} clients",
        problem.clients.len()
    );
    for (vehicle, edit) in problem.vehicle_types.iter_mut().zip(&request.vehicle_types) {
        if let Some(count) = edit.count {
            ensure!(count >= 1, "a vehicle type needs at least one vehicle");
            vehicle.count = count;
        }
        if let Some(capacity) = edit.capacity {
            ensure!(capacity >= 0.0, "a capacity cannot be negative");
            match vehicle.capacity.first_mut() {
                Some(first) => *first = capacity,
                None => vehicle.capacity.push(capacity),
            }
        }
    }
    for (client, edit) in problem.clients.iter_mut().zip(&request.clients) {
        if let Some(amount) = edit.amount {
            ensure!(amount >= 0.0, "an amount cannot be negative");
            match client.delivery.first_mut() {
                Some(first) => *first = amount,
                None => client.delivery.push(amount),
            }
        }
        if let Some(service) = edit.service_s {
            ensure!(service >= 0.0, "a service time cannot be negative");
            client.service_duration = service;
        }
        if edit.earliest_s.is_some() || edit.latest_s.is_some() {
            let current = client.time_windows.first().cloned();
            let earliest = edit
                .earliest_s
                .or(current.as_ref().map(|window| window.earliest))
                .unwrap_or(0.0);
            let latest = edit
                .latest_s
                .or(current.as_ref().and_then(|window| window.latest));
            if let Some(latest) = latest {
                ensure!(
                    latest >= earliest,
                    "client '{}': the window closes before it opens",
                    client.name
                );
            }
            client.time_windows = vec![TimeWindow { earliest, latest }];
        }
    }
    Ok(instance)
}

/// The tables of a VRPLIB or Solomon problem, for a form.
pub(crate) fn vrp_instance_read(body: &[u8]) -> Result<Value> {
    let request: InstanceRequest = parse(body, "vehicle routing problem file")?;
    let instance = read_instance(&request)?;
    let problem = &instance.problem;
    let vehicle_types = problem
        .vehicle_types
        .iter()
        .map(|vehicle| {
            json!({
                "name": vehicle.name,
                "count": vehicle.count,
                "capacity": vehicle.capacity.first(),
            })
        })
        .collect::<Vec<_>>();
    let clients = problem
        .clients
        .iter()
        .map(|client| {
            let window = client.time_windows.first();
            json!({
                "name": client.name,
                "amount": client.delivery.first(),
                "service_s": client.service_duration,
                "earliest_s": window.map(|window| window.earliest),
                "latest_s": window.and_then(|window| window.latest),
            })
        })
        .collect::<Vec<_>>();
    Ok(json!({
        "name": instance.name,
        "depots": problem.depots.len(),
        "vehicle_types": vehicle_types,
        "clients": clients,
        "shipments": problem.shipments.len(),
    }))
}

/// Solves a VRPLIB or Solomon problem on the distances the file defines.
pub(crate) fn vrp_instance_solve(body: &[u8]) -> Result<Value> {
    let request: InstanceRequest = parse(body, "vehicle routing problem file")?;
    let instance = read_instance(&request)?;
    let options = request.options.clone().unwrap_or_default();
    let outcome = netweevil_fleetplan::run_instance(&instance, &options, &mut |_| true)?;
    Ok(json!({
        "name": instance.name,
        "result": outcome.result,
        "sol": outcome.vrplib_solution(),
        "csv": outcome.stops_csv(),
        "vroom": outcome.vroom(),
    }))
}

#[derive(Deserialize)]
struct PlanExport {
    /// The `result` of `POST /v1/vrp`.
    result: netweevil_fleetplan::VrpResult,
    /// `vroom`, `csv` or `geojson`.
    format: String,
}

/// A plan in another format, without solving again. The `.sol` format
/// numbers stops by the problem and is asked from `POST /v1/vrp?format=sol`.
pub(crate) fn vrp_plan_export(body: &[u8]) -> Result<Value> {
    use netweevil_fleetplan::vrp::io::vroom::plan_to_vroom;
    use netweevil_fleetplan::vrp::io::{plan_geojson, write_stops_csv};
    let request: PlanExport = parse(body, "plan export")?;
    let plan = &request.result.plan;
    Ok(match request.format.as_str() {
        "vroom" => json!({"json": plan_to_vroom(plan)}),
        "geojson" => json!({"json": plan_geojson(plan)}),
        "csv" => json!({"text": write_stops_csv(plan)}),
        other => bail!("unknown plan format '{other}'; use vroom, csv or geojson"),
    })
}

// --- Features of a file --------------------------------------------------------------

#[derive(Deserialize)]
struct FeaturesRead {
    /// Upload name: `.gpkg`, `.geojson`, `.csv` or `.parquet`.
    source: String,
    /// Table of a GeoPackage; its only feature table when absent.
    #[serde(default)]
    table: Option<String>,
    /// Reference system of the coordinates when the file does not say.
    #[serde(default)]
    crs: Option<String>,
}

/// The features of a file as GeoJSON in longitude and latitude: points as
/// `Point` features, areas as `MultiPolygon` features. Lines are left out.
pub(crate) fn features_read(paths: &WorkspacePaths, body: &[u8]) -> Result<Value> {
    let request: FeaturesRead = parse(body, "feature file")?;
    let source = upload(paths, &request.source)?;
    let options = netweevil_demand::ReadOptions {
        crs: request.crs,
        table: request.table,
        ..Default::default()
    };
    let features = netweevil_demand::read_features(&source, &options)?;
    let mut out = Vec::with_capacity(features.len());
    let mut lines = 0usize;
    for feature in &features {
        match &feature.geometry {
            netweevil_demand::Geometry::Points(points) => {
                for point in points {
                    let mut properties = feature.properties.clone();
                    properties.insert("id".into(), json!(feature.id));
                    out.push(json!({
                        "type": "Feature",
                        "geometry": {"type": "Point", "coordinates": point},
                        "properties": properties,
                    }));
                }
            }
            netweevil_demand::Geometry::Line(_) => lines += 1,
            netweevil_demand::Geometry::Polygons(_) => {}
        }
    }
    let points = out.len();
    let areas = write::polygons_geojson(&features);
    if let Some(Value::Array(polygons)) = areas.get("features") {
        out.extend(polygons.iter().cloned());
    }
    Ok(json!({
        "type": "FeatureCollection",
        "features": out,
        "points": points,
        "areas": out.len() - points,
        "lines_skipped": lines,
    }))
}

// --- Storage -----------------------------------------------------------------------

fn walk(dir: &Path, files: &mut Vec<(PathBuf, u64)>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        match entry.metadata() {
            Ok(meta) if meta.is_dir() => walk(&path, files),
            Ok(meta) => files.push((path, meta.len())),
            Err(_) => {}
        }
    }
}

fn manifest_strings(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::String(text) => out.push(text.clone()),
        Value::Array(items) => items.iter().for_each(|item| manifest_strings(item, out)),
        Value::Object(map) => map.values().for_each(|item| manifest_strings(item, out)),
        _ => {}
    }
}

/// File names a manifest refers to. A bundle is named by its path in the
/// manifest of what it belongs to.
fn names_in(manifest: &Path) -> Vec<String> {
    let mut strings = Vec::new();
    if let Ok(text) = std::fs::read_to_string(manifest)
        && let Ok(value) = serde_json::from_str::<Value>(&text)
    {
        manifest_strings(&value, &mut strings);
    }
    strings
        .into_iter()
        .filter_map(|text| {
            Path::new(&text)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
        })
        .collect()
}

fn is_partial(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.to_string_lossy().contains(".partial-"))
}

struct StorageScan {
    items: Vec<Value>,
    leftovers: Vec<PathBuf>,
    leftover_bytes: u64,
    other_bytes: u64,
    total_bytes: u64,
}

fn scan_storage(paths: &WorkspacePaths) -> StorageScan {
    let mut files = Vec::new();
    walk(&paths.state_dir, &mut files);
    let total_bytes = files.iter().map(|file| file.1).sum::<u64>();
    let bundles = files
        .iter()
        .filter(|file| file.0.starts_with(&paths.bundles_dir) && !is_partial(&file.0))
        .map(|file| {
            (
                file.0
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                file.1,
            )
        })
        .collect::<Vec<_>>();
    let manifests = files
        .iter()
        .filter(|file| {
            !file.0.starts_with(&paths.bundles_dir)
                && file.0.extension().is_some_and(|ext| ext == "json")
        })
        .map(|file| (file.0.clone(), file.1, names_in(&file.0)))
        .collect::<Vec<_>>();
    let mut referenced = std::collections::HashSet::new();
    for manifest in &manifests {
        referenced.extend(manifest.2.iter().cloned());
    }
    let owned = |manifest: &(PathBuf, u64, Vec<String>)| -> u64 {
        manifest.1
            + bundles
                .iter()
                .filter(|bundle| manifest.2.contains(&bundle.0))
                .map(|bundle| bundle.1)
                .sum::<u64>()
    };
    let stem = |path: &Path| {
        path.file_stem()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let mut items = Vec::new();
    let mut counted = 0u64;
    let traffic_dir = netweevil_persist::traffic_manifest_dir(paths);
    let kinds: [(&str, &Path); 4] = [
        ("dataset", &paths.datasets_dir),
        ("timetable", &paths.transit_feeds_dir),
        ("traffic", &traffic_dir),
        ("indoor", &paths.indoor_sites_dir),
    ];
    for (kind, dir) in kinds {
        for manifest in manifests
            .iter()
            .filter(|manifest| manifest.0.parent() == Some(dir))
        {
            let mut bytes = owned(manifest);
            if kind == "dataset" {
                // The compiled profiles of a dataset count with it.
                let id = stem(&manifest.0);
                for compiled in manifests.iter().filter(|other| {
                    other.0.starts_with(&paths.compiled_profiles_dir)
                        && std::fs::read_to_string(&other.0)
                            .ok()
                            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                            .and_then(|value| {
                                value
                                    .get("dataset_id")
                                    .and_then(Value::as_str)
                                    .map(|dataset| dataset == id)
                            })
                            .unwrap_or(false)
                }) {
                    bytes += owned(compiled);
                }
            }
            counted += bytes;
            items.push(json!({"kind": kind, "id": stem(&manifest.0), "bytes": bytes}));
        }
    }
    let exports = exports_dir(paths);
    let groups: [(&str, &Path); 4] = [
        ("export", &exports),
        ("upload", &paths.uploads_dir),
        ("cell_layer", &paths.cell_layers_dir),
        ("run", &paths.runs_dir),
    ];
    for (kind, dir) in groups {
        if kind == "run" {
            let bytes = files
                .iter()
                .filter(|file| file.0.starts_with(dir) || file.0.starts_with(&paths.reports_dir))
                .map(|file| file.1)
                .sum::<u64>();
            if bytes > 0 {
                counted += bytes;
                items.push(json!({"kind": kind, "id": "runs", "bytes": bytes}));
            }
            continue;
        }
        for file in files.iter().filter(|file| file.0.parent() == Some(dir)) {
            if is_partial(&file.0) {
                continue;
            }
            let name = file
                .0
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            counted += file.1;
            items.push(json!({"kind": kind, "id": name, "bytes": file.1}));
        }
    }
    let mut leftovers = Vec::new();
    let mut leftover_bytes = 0u64;
    for file in &files {
        let name = file
            .0
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let orphan = file.0.starts_with(&paths.bundles_dir) && !referenced.contains(&name);
        if orphan || is_partial(&file.0) {
            leftover_bytes += file.1;
            leftovers.push(file.0.clone());
        }
    }
    StorageScan {
        items,
        leftovers,
        leftover_bytes,
        other_bytes: total_bytes.saturating_sub(counted + leftover_bytes),
        total_bytes,
    }
}

/// What the workspace holds in storage, with sizes. `leftover` counts files
/// that nothing refers to: what an import leaves when it is interrupted.
pub(crate) fn storage(paths: &WorkspacePaths) -> Result<Value> {
    let scan = scan_storage(paths);
    Ok(json!({
        "items": scan.items,
        "leftover": {"files": scan.leftovers.len(), "bytes": scan.leftover_bytes},
        "other_bytes": scan.other_bytes,
        "total_bytes": scan.total_bytes,
    }))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct StorageClean {
    /// Also remove the files in the uploads directory.
    uploads: bool,
    /// Also remove stored runs and reports.
    runs: bool,
    /// One export to remove, by file name.
    export: Option<String>,
}

/// Removes files nothing refers to. Call it only while no import runs: the
/// bundles of a running import have no manifest yet.
pub(crate) fn storage_clean(paths: &WorkspacePaths, body: &[u8]) -> Result<Value> {
    let request: StorageClean = if body.is_empty() {
        StorageClean::default()
    } else {
        parse(body, "storage clean")?
    };
    let mut freed = 0u64;
    let mut removed = 0usize;
    let mut remove = |path: &Path| {
        let bytes = size_of(path);
        if std::fs::remove_file(path).is_ok() {
            freed += bytes;
            removed += 1;
        }
    };
    if let Some(name) = &request.export {
        remove(&export(paths, name)?);
    } else {
        for path in scan_storage(paths).leftovers {
            remove(&path);
        }
    }
    let mut extra = Vec::new();
    if request.uploads {
        walk(&paths.uploads_dir, &mut extra);
    }
    if request.runs {
        walk(&paths.runs_dir, &mut extra);
        walk(&paths.reports_dir, &mut extra);
    }
    for (path, _) in extra {
        remove(&path);
    }
    Ok(json!({"removed_files": removed, "freed_bytes": freed}))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CVRP: &str = "NAME : tiny\nTYPE : CVRP\nDIMENSION : 5\nEDGE_WEIGHT_TYPE : EUC_2D\nCAPACITY : 10\nNODE_COORD_SECTION\n1 0 0\n2 0 10\n3 10 0\n4 0 -10\n5 -10 0\nDEMAND_SECTION\n1 0\n2 4\n3 4\n4 4\n5 4\nDEPOT_SECTION\n1\n-1\nEOF\n";

    #[test]
    fn a_vrplib_file_is_read_and_solved_with_edits() {
        let read = vrp_instance_read(json!({"text": CVRP}).to_string().as_bytes()).unwrap();
        assert_eq!(read["name"], "tiny");
        assert_eq!(read["clients"].as_array().unwrap().len(), 4);
        assert_eq!(read["clients"][0]["amount"], 4.0);
        assert_eq!(read["vehicle_types"][0]["capacity"], 10.0);

        let solved = vrp_instance_solve(
            json!({"text": CVRP, "options": {"time_limit_s": 1.0, "max_iterations": 200}})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        // Capacity 10 and four clients of 4: two routes of two clients.
        assert_eq!(solved["result"]["routes"].as_array().unwrap().len(), 2);
        assert!(solved["sol"].as_str().unwrap().contains("Route #1"));

        // With amounts of 2 one vehicle of capacity 10 carries all four.
        let edits = json!({
            "text": CVRP,
            "clients": [{"amount": 2}, {"amount": 2}, {"amount": 2}, {"amount": 2}],
            "options": {"time_limit_s": 1.0, "max_iterations": 200},
        });
        let solved = vrp_instance_solve(edits.to_string().as_bytes()).unwrap();
        assert_eq!(solved["result"]["routes"].as_array().unwrap().len(), 1);

        let error = vrp_instance_read(json!({"text": "not a problem"}).to_string().as_bytes());
        assert!(error.is_err());

        // The plan of a reply converts without solving again.
        let csv = vrp_plan_export(
            json!({"result": solved["result"], "format": "csv"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        assert!(csv["text"].as_str().unwrap().lines().count() > 4);
        let vroom = vrp_plan_export(
            json!({"result": solved["result"], "format": "vroom"})
                .to_string()
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(vroom["json"]["routes"].as_array().unwrap().len(), 1);
    }

    fn workspace(name: &str) -> (PathBuf, WorkspacePaths) {
        let root =
            std::env::temp_dir().join(format!("netweevil-wasm-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let paths = WorkspacePaths::discover(&root).unwrap();
        paths.ensure().unwrap();
        (root, paths)
    }

    #[test]
    fn storage_lists_what_is_stored_and_removes_only_leftovers() {
        let (root, paths) = workspace("storage");
        let kept = paths.topology_bundles_dir.join("town.topology.bin");
        let orphan = paths.topology_bundles_dir.join("gone.topology.bin");
        let partial = paths.topology_bundles_dir.join("town.names.bin.partial-7");
        std::fs::write(&kept, vec![0u8; 1000]).unwrap();
        std::fs::write(&orphan, vec![0u8; 300]).unwrap();
        std::fs::write(&partial, vec![0u8; 50]).unwrap();
        let manifest =
            json!({"dataset_id": "town", "topology_bundle": {"path": kept.display().to_string()}});
        std::fs::write(paths.datasets_dir.join("town.json"), manifest.to_string()).unwrap();
        std::fs::write(export(&paths, "matrix.csv").unwrap(), vec![0u8; 20]).unwrap();

        let listed = storage(&paths).unwrap();
        let items = listed["items"].as_array().unwrap();
        let dataset = items.iter().find(|item| item["kind"] == "dataset").unwrap();
        assert_eq!(dataset["id"], "town");
        assert!(dataset["bytes"].as_u64().unwrap() >= 1000);
        assert!(
            items
                .iter()
                .any(|item| item["kind"] == "export" && item["id"] == "matrix.csv")
        );
        assert_eq!(listed["leftover"]["files"], 2);
        assert_eq!(listed["leftover"]["bytes"], 350);

        let cleaned = storage_clean(&paths, b"").unwrap();
        assert_eq!(cleaned["removed_files"], 2);
        assert!(kept.exists() && !orphan.exists() && !partial.exists());
        assert_eq!(storage(&paths).unwrap()["leftover"]["files"], 0);

        storage_clean(&paths, br#"{"export": "matrix.csv"}"#).unwrap();
        assert!(!export(&paths, "matrix.csv").unwrap().exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn features_of_a_file_come_back_as_points_and_areas() {
        let (root, paths) = workspace("features");
        std::fs::create_dir_all(&paths.uploads_dir).unwrap();
        let document = json!({"type": "FeatureCollection", "features": [
            {"type": "Feature", "properties": {"id": "a", "weight": 3}, "geometry": {"type": "Point", "coordinates": [6.5, 53.2]}},
            {"type": "Feature", "properties": {"id": "z"}, "geometry": {"type": "Polygon", "coordinates": [[[6.5, 53.2], [6.6, 53.2], [6.6, 53.3], [6.5, 53.2]]]}},
            {"type": "Feature", "properties": {"id": "l"}, "geometry": {"type": "LineString", "coordinates": [[6.5, 53.2], [6.6, 53.2]]}}
        ]});
        std::fs::write(
            paths.uploads_dir.join("places.geojson"),
            document.to_string(),
        )
        .unwrap();
        let read = features_read(&paths, br#"{"source": "places.geojson"}"#).unwrap();
        assert_eq!(read["points"], 1);
        assert_eq!(read["areas"], 1);
        assert_eq!(read["lines_skipped"], 1);
        assert_eq!(read["features"][0]["properties"]["weight"], 3);
        assert_eq!(read["features"][1]["geometry"]["type"], "MultiPolygon");
        let _ = std::fs::remove_dir_all(root);
    }
}
