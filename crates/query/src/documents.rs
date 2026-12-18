use std::fs;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{Context, Result, bail};
use netweevil_profile::ReturnConfig;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::*;

/// Reads a JSON/YAML request document from a local file (CLI side) and
/// inlines the local files it references (see [`inline_file_references`]).
pub fn read_request_document<T: DeserializeOwned>(path: &Path, label: &str) -> Result<T> {
    let raw =
        fs::read_to_string(path).with_context(|| format!("reading {label} {}", path.display()))?;
    let mut value: Value = match path.extension().and_then(|ext| ext.to_str()) {
        Some("json") => {
            serde_json::from_str(&raw).with_context(|| format!("parsing JSON {label}"))?
        }
        Some("yaml") | Some("yml") => {
            serde_yaml::from_str(&raw).with_context(|| format!("parsing YAML {label}"))?
        }
        other => bail!(
            "unsupported {label} extension {:?}; use .json, .yml, or .yaml",
            other
        ),
    };
    inline_file_references(&mut value, path.parent().unwrap_or_else(|| Path::new(".")))
        .with_context(|| format!("inlining files referenced by {label} {}", path.display()))?;
    serde_json::from_value(value).with_context(|| format!("parsing {label} {}", path.display()))
}

/// Request documents on disk may name local files that the API never reads.
/// This replaces every such reference, anywhere in the document, with the
/// file's content; relative paths resolve against `base` (the document's
/// directory):
///
/// - `scenario_file` -> `scenario` (scenario overlay, JSON/YAML)
/// - `holiday_calendar_file` -> appended to `holidays` (JSON/YAML dates)
/// - `overlay_files` -> appended to `overlays` (CSV/Parquet temporal overlays)
/// - `overlay_file` -> `overlay` (scenario-batch case overlay, JSON/YAML)
/// - `ranking_file` -> `ranking` (scenario-batch top-k feature scores)
///
/// Points come from GIS files (see [`PointFileReference`]) the same way:
///
/// - `points_file`, `origins_file`, `destinations_file` -> appended to
///   `points`, `origins`, `destinations` as `{id, lon, lat}`
/// - `stops_file`, `waypoints_file` -> appended to `stops`, `waypoints` as
///   `{point: {id, lon, lat}}`
/// - `origin_file`, `destination_file` -> `origin`, `destination`: the one
///   point of the file, or the point with the `id` of the reference
/// - `pairs_file` -> appended to `pairs`: one pair for each line of the file
pub fn inline_file_references(value: &mut Value, base: &Path) -> Result<()> {
    match value {
        Value::Array(items) => {
            for item in items {
                inline_file_references(item, base)?;
            }
        }
        Value::Object(object) => {
            for item in object.values_mut() {
                inline_file_references(item, base)?;
            }
            let path_value = |value: Value, key: &str| -> Result<std::path::PathBuf> {
                let Value::String(path) = value else {
                    bail!("'{key}' must be a file path string");
                };
                Ok(base.join(path))
            };
            if let Some(path) = object.remove("scenario_file") {
                let path = path_value(path, "scenario_file")?;
                object.insert(
                    "scenario".into(),
                    serde_json::to_value(load_scenario_overlay(&path)?)?,
                );
            }
            if let Some(path) = object.remove("holiday_calendar_file") {
                let path = path_value(path, "holiday_calendar_file")?;
                let dates = load_holiday_calendar(&path)?;
                append_array(object, "holidays", dates.into_iter().map(Value::String))?;
            }
            if let Some(paths) = object.remove("overlay_files") {
                let Value::Array(paths) = paths else {
                    bail!("'overlay_files' must be a list of file paths");
                };
                let overlays = paths
                    .into_iter()
                    .map(|path| {
                        let path = path_value(path, "overlay_files")?;
                        Ok(serde_json::to_value(load_temporal_overlay(&path)?)?)
                    })
                    .collect::<Result<Vec<_>>>()?;
                append_array(object, "overlays", overlays)?;
            }
            if let Some(path) = object.remove("overlay_file") {
                let path = path_value(path, "overlay_file")?;
                object.insert(
                    "overlay".into(),
                    serde_json::to_value(load_scenario_overlay(&path)?)?,
                );
            }
            if let Some(path) = object.remove("ranking_file") {
                let path = path_value(path, "ranking_file")?;
                object.insert(
                    "ranking".into(),
                    serde_json::to_value(load_scenario_feature_ranking(&path)?)?,
                );
            }
            inline_point_files(object, base)?;
        }
        _ => {}
    }
    Ok(())
}

/// A GIS file with the points of a request: GeoJSON, CSV, GeoPackage or
/// GeoParquet. A request document names one as a path, or as an object with
/// the path and what the reader needs to know.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointFileReference {
    pub path: PathBuf,
    /// Layer (table) of a GeoPackage that has more than one.
    #[serde(default)]
    pub layer: Option<String>,
    /// Attribute with the ids of the points.
    #[serde(default)]
    pub id_column: Option<String>,
    /// CRS of the coordinates, for a file that does not declare it, as
    /// `EPSG:<code>` or a `+proj=` definition.
    #[serde(default)]
    pub crs: Option<String>,
    /// For a reference that takes one point: the id of that point.
    #[serde(default)]
    pub id: Option<String>,
}

impl PointFileReference {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            ..Self::default()
        }
    }

    /// Whether the file is in a format of the GIS reader and not a request
    /// document (JSON, YAML) or a CSV table of this crate.
    pub fn is_gis_file(&self) -> bool {
        let extension = self.path.extension().and_then(|ext| ext.to_str());
        let extension = extension.map(str::to_ascii_lowercase);
        matches!(
            extension.as_deref(),
            Some("geojson" | "gpkg" | "parquet" | "geoparquet")
        ) || self.path.is_dir()
    }
}

/// The functions that read GIS files for this crate; see
/// [`set_point_file_readers`].
#[derive(Clone, Copy)]
pub struct PointFileReaders {
    /// One point for each feature of the file.
    pub points: fn(&PointFileReference) -> Result<Vec<LabeledPoint>>,
    /// One pair for each line of the file, from its first to its last vertex.
    pub pairs: fn(&PointFileReference) -> Result<Vec<OdPair>>,
}

static POINT_FILE_READERS: OnceLock<PointFileReaders> = OnceLock::new();

/// Registers the reader of GIS point files. This crate has no reader of its
/// own, so that it stays free of the GIS formats; the program that reads
/// request documents from disk (the CLI) brings one. The first registration
/// wins.
pub fn set_point_file_readers(readers: PointFileReaders) {
    let _ = POINT_FILE_READERS.set(readers);
}

fn point_file_readers() -> Result<&'static PointFileReaders> {
    POINT_FILE_READERS.get().context(
        "this program has no reader for point files (GeoPackage, GeoJSON, GeoParquet); \
         put the points in the document",
    )
}

/// The points of a GIS file.
pub fn read_point_file(reference: &PointFileReference) -> Result<Vec<LabeledPoint>> {
    (point_file_readers()?.points)(reference)
}

/// The origin-destination pairs of a GIS file of lines.
pub fn read_pair_file(reference: &PointFileReference) -> Result<Vec<OdPair>> {
    (point_file_readers()?.pairs)(reference)
}

fn point_file_reference(value: Value, key: &str, base: &Path) -> Result<PointFileReference> {
    let mut reference = match value {
        Value::String(path) => PointFileReference::new(path),
        value @ Value::Object(_) => serde_json::from_value(value)
            .with_context(|| format!("'{key}' takes path, layer, id_column, crs and id"))?,
        _ => bail!("'{key}' must be a file path or an object with a path"),
    };
    reference.path = base.join(&reference.path);
    Ok(reference)
}

fn inline_point_files(object: &mut serde_json::Map<String, Value>, base: &Path) -> Result<()> {
    for (file_key, key) in [
        ("points_file", "points"),
        ("origins_file", "origins"),
        ("destinations_file", "destinations"),
    ] {
        if let Some(reference) = object.remove(file_key) {
            let reference = point_file_reference(reference, file_key, base)?;
            let points = read_point_file(&reference)?;
            let points = points.into_iter().map(serde_json::to_value);
            append_array(object, key, points.collect::<Result<Vec<_>, _>>()?)?;
        }
    }
    for (file_key, key) in [("stops_file", "stops"), ("waypoints_file", "waypoints")] {
        if let Some(reference) = object.remove(file_key) {
            let reference = point_file_reference(reference, file_key, base)?;
            let points = read_point_file(&reference)?;
            let stops = points
                .into_iter()
                .map(|point| serde_json::json!({ "point": point }));
            append_array(object, key, stops)?;
        }
    }
    for (file_key, key) in [
        ("origin_file", "origin"),
        ("destination_file", "destination"),
    ] {
        if let Some(reference) = object.remove(file_key) {
            if object.contains_key(key) {
                bail!("the document has both '{key}' and '{file_key}'");
            }
            let reference = point_file_reference(reference, file_key, base)?;
            let mut points = read_point_file(&reference)?;
            let file = reference.path.display();
            let point = match &reference.id {
                Some(id) => points
                    .into_iter()
                    .find(|point| &point.id == id)
                    .with_context(|| format!("'{file_key}': {file} has no point '{id}'"))?,
                None if points.len() == 1 => points.remove(0),
                None => bail!(
                    "'{file_key}': {file} has {} points; name one with 'id'",
                    points.len()
                ),
            };
            object.insert(key.into(), serde_json::to_value(point)?);
        }
    }
    if let Some(reference) = object.remove("pairs_file") {
        let reference = point_file_reference(reference, "pairs_file", base)?;
        let pairs = read_pair_file(&reference)?;
        let pairs = pairs.into_iter().map(serde_json::to_value);
        append_array(object, "pairs", pairs.collect::<Result<Vec<_>, _>>()?)?;
    }
    Ok(())
}

fn append_array(
    object: &mut serde_json::Map<String, Value>,
    key: &str,
    values: impl IntoIterator<Item = Value>,
) -> Result<()> {
    match object
        .entry(key)
        .or_insert_with(|| Value::Array(Vec::new()))
    {
        Value::Array(items) => {
            items.extend(values);
            Ok(())
        }
        _ => bail!("'{key}' must be a list"),
    }
}

pub fn load_route_request(path: impl AsRef<Path>) -> Result<RouteRequest> {
    read_request_document(path.as_ref(), "route request")
}

/// A cost model from a YAML, JSON or TOML file.
pub fn load_cost_model(path: impl AsRef<Path>) -> Result<CostModel> {
    read_request_document(path.as_ref(), "cost model")
}

pub fn load_trip_request(path: impl AsRef<Path>) -> Result<TripRequest> {
    read_request_document(path.as_ref(), "trip request")
}

pub fn load_route_batch(path: impl AsRef<Path>) -> Result<RouteBatchDocument> {
    read_request_document(path.as_ref(), "route batch")
}

pub fn load_service_area_request(path: impl AsRef<Path>) -> Result<ServiceAreaRequest> {
    validate_service_area_request(read_request_document(
        path.as_ref(),
        "service-area request",
    )?)
}

/// A service-area request with `origins` in place of the origins of the
/// document, which may have none.
pub fn load_service_area_request_with_origins(
    path: impl AsRef<Path>,
    origins: Vec<LabeledPoint>,
) -> Result<ServiceAreaRequest> {
    let mut request: ServiceAreaRequest =
        read_request_document(path.as_ref(), "service-area request")?;
    request.origins = origins;
    validate_service_area_request(request)
}

pub fn load_service_area_sequence_request(
    path: impl AsRef<Path>,
) -> Result<ServiceAreaSequenceRequest> {
    let request: ServiceAreaSequenceRequest =
        read_request_document(path.as_ref(), "service-area sequence request")?;
    request.validate_timing()?;
    Ok(request)
}

pub fn load_betweenness_request(path: impl AsRef<Path>) -> Result<BetweennessRequest> {
    read_request_document(path.as_ref(), "betweenness request")
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OdPair {
    pub pair_id: String,
    pub origin: LabeledPoint,
    pub destination: LabeledPoint,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteBatchEntry {
    #[serde(default)]
    pub profile_id: Option<String>,
    pub request: RouteRequest,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteBatchDocument {
    #[serde(default)]
    pub requests: Vec<RouteBatchEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OdPairsDocument {
    #[serde(default)]
    pub pairs: Vec<OdPair>,
    #[serde(default)]
    pub snap: SnapOptions,
    #[serde(default)]
    pub connectivity: ConnectivityPolicy,
    #[serde(default)]
    pub fallback: FallbackPolicy,
    #[serde(default)]
    pub returns: ReturnConfig,
    #[serde(default)]
    pub alternatives: AlternativeRouteOptions,
    #[serde(default, flatten)]
    pub temporal: TemporalRequestOptions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointSetDocument {
    #[serde(default)]
    pub points: Vec<LabeledPoint>,
    #[serde(default)]
    pub snap: SnapOptions,
    #[serde(default)]
    pub connectivity: ConnectivityPolicy,
    #[serde(default)]
    pub fallback: FallbackPolicy,
    #[serde(default)]
    pub returns: ReturnConfig,
    #[serde(default)]
    pub alternatives: AlternativeRouteOptions,
    #[serde(default, flatten)]
    pub temporal: TemporalRequestOptions,
}

impl OdPairsDocument {
    /// The pairs with the default options of a request.
    pub fn from_pairs(pairs: Vec<OdPair>) -> Self {
        Self {
            pairs,
            snap: SnapOptions::default(),
            connectivity: ConnectivityPolicy::default(),
            fallback: FallbackPolicy::default(),
            returns: ReturnConfig::default(),
            alternatives: AlternativeRouteOptions::default(),
            temporal: TemporalRequestOptions::default(),
        }
    }
}

impl PointSetDocument {
    /// The points with the default options of a request.
    pub fn from_points(points: Vec<LabeledPoint>) -> Self {
        Self {
            points,
            snap: SnapOptions::default(),
            connectivity: ConnectivityPolicy::default(),
            fallback: FallbackPolicy::default(),
            returns: ReturnConfig::default(),
            alternatives: AlternativeRouteOptions::default(),
            temporal: TemporalRequestOptions::default(),
        }
    }
}

pub fn load_od_pairs(path: impl AsRef<Path>) -> Result<OdPairsDocument> {
    load_od_pairs_from(&PointFileReference::new(path.as_ref()))
}

/// OD pairs from a request document (JSON, YAML), a CSV table with the
/// columns `id,source_lon,source_lat,target_lon,target_lat`, or a GIS file
/// with one line for each pair (GeoJSON, GeoPackage, GeoParquet, or a CSV
/// with a WKT column).
pub fn load_od_pairs_from(reference: &PointFileReference) -> Result<OdPairsDocument> {
    let path = reference.path.as_path();
    let read = || {
        fs::read_to_string(path)
            .with_context(|| format!("reading OD pairs file {}", path.display()))
    };
    let extension = path.extension().and_then(|ext| ext.to_str());
    let document = match extension.map(str::to_ascii_lowercase).as_deref() {
        Some("json") | Some("yaml") | Some("yml") => read_request_document(path, "OD pairs")?,
        Some("csv") => {
            let raw = read()?;
            if csv_has_columns(&raw, &["id", "source_lon", "source_lat"]) {
                load_od_pairs_csv(&raw)?
            } else {
                OdPairsDocument::from_pairs(read_pair_file(reference)?)
            }
        }
        _ if reference.is_gis_file() => OdPairsDocument::from_pairs(read_pair_file(reference)?),
        other => bail!(
            "unsupported OD pairs extension {:?}; use .json, .yml, .yaml, .csv, .geojson, \
             .gpkg or .parquet",
            other
        ),
    };
    if document.pairs.is_empty() {
        bail!("OD pairs document must contain at least one pair");
    }
    Ok(document)
}

pub fn load_point_set(path: impl AsRef<Path>) -> Result<PointSetDocument> {
    load_point_set_from(&PointFileReference::new(path.as_ref()))
}

/// A point set from a request document (JSON, YAML), a CSV table with the
/// columns `id,lon,lat`, or a GIS file (GeoJSON, GeoPackage, GeoParquet, or
/// a CSV with other coordinate columns or WKT).
pub fn load_point_set_from(reference: &PointFileReference) -> Result<PointSetDocument> {
    let path = reference.path.as_path();
    let read = || {
        fs::read_to_string(path).with_context(|| format!("reading point set {}", path.display()))
    };
    let options = reference.layer.is_some() || reference.id_column.is_some();
    let extension = path.extension().and_then(|ext| ext.to_str());
    let document = match extension.map(str::to_ascii_lowercase).as_deref() {
        Some("json") | Some("yaml") | Some("yml") => read_request_document(path, "point set")?,
        Some("csv") => {
            let raw = read()?;
            let plain = csv_has_columns(&raw, &["id", "lon", "lat"]);
            if plain && !options && reference.crs.is_none() {
                load_point_set_csv(&raw)?
            } else {
                PointSetDocument::from_points(read_point_file(reference)?)
            }
        }
        _ if reference.is_gis_file() => PointSetDocument::from_points(read_point_file(reference)?),
        other => bail!(
            "unsupported point-set extension {:?}; use .json, .yml, .yaml, .csv, .geojson, \
             .gpkg or .parquet",
            other
        ),
    };
    if document.points.is_empty() {
        bail!("point set must contain at least one point");
    }
    Ok(document)
}

/// Whether the header row of a CSV names every one of `columns`.
fn csv_has_columns(raw: &str, columns: &[&str]) -> bool {
    let header = csv_rows(raw).next().unwrap_or_default();
    columns
        .iter()
        .all(|column| optional_header_index(&header, column).is_some())
}

fn load_od_pairs_csv(raw: &str) -> Result<OdPairsDocument> {
    let mut rows = csv_rows(raw);
    let header = rows.next().context(
        "OD CSV must start with a header row: id,source_lon,source_lat,target_lon,target_lat",
    )?;
    let id_index = header_index(&header, "id")?;
    let source_lon_index = header_index(&header, "source_lon")?;
    let source_lat_index = header_index(&header, "source_lat")?;
    let target_lon_index = header_index(&header, "target_lon")?;
    let target_lat_index = header_index(&header, "target_lat")?;
    let source_z_index = optional_header_index(&header, "source_z");
    let target_z_index = optional_header_index(&header, "target_z");

    let mut pairs = Vec::new();
    for (row_number, row) in rows.enumerate() {
        let pair_id = csv_field(&row, id_index, row_number + 2, "id")?.to_string();
        let source_lon = parse_csv_f64(&row, source_lon_index, row_number + 2, "source_lon")?;
        let source_lat = parse_csv_f64(&row, source_lat_index, row_number + 2, "source_lat")?;
        let target_lon = parse_csv_f64(&row, target_lon_index, row_number + 2, "target_lon")?;
        let target_lat = parse_csv_f64(&row, target_lat_index, row_number + 2, "target_lat")?;

        pairs.push(OdPair {
            pair_id: pair_id.clone(),
            origin: LabeledPoint {
                id: format!("{pair_id}:source"),
                lon: source_lon,
                lat: source_lat,
                z: parse_optional_csv_f64(&row, source_z_index, row_number + 2, "source_z")?,
            },
            destination: LabeledPoint {
                id: format!("{pair_id}:target"),
                lon: target_lon,
                lat: target_lat,
                z: parse_optional_csv_f64(&row, target_z_index, row_number + 2, "target_z")?,
            },
        });
    }

    Ok(OdPairsDocument::from_pairs(pairs))
}

fn load_point_set_csv(raw: &str) -> Result<PointSetDocument> {
    let mut rows = csv_rows(raw);
    let header = rows
        .next()
        .context("point-set CSV must start with a header row: id,lon,lat")?;
    let id_index = header_index(&header, "id")?;
    let x_index = header_index(&header, "lon")?;
    let y_index = header_index(&header, "lat")?;
    let z_index = optional_header_index(&header, "z");

    let mut points = Vec::new();
    for (row_number, row) in rows.enumerate() {
        points.push(LabeledPoint {
            id: csv_field(&row, id_index, row_number + 2, "id")?.to_string(),
            lon: parse_csv_f64(&row, x_index, row_number + 2, "lon")?,
            lat: parse_csv_f64(&row, y_index, row_number + 2, "lat")?,
            z: parse_optional_csv_f64(&row, z_index, row_number + 2, "z")?,
        });
    }

    Ok(PointSetDocument::from_points(points))
}

fn header_index(header: &[String], column: &str) -> Result<usize> {
    optional_header_index(header, column)
        .with_context(|| format!("missing required CSV column '{column}'"))
}

fn optional_header_index(header: &[String], column: &str) -> Option<usize> {
    header.iter().position(|value| value == column)
}

fn csv_field<'a>(
    row: &'a [String],
    index: usize,
    row_number: usize,
    column_name: &str,
) -> Result<&'a str> {
    row.get(index)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .with_context(|| {
            format!("CSV row {row_number} is missing a value for column '{column_name}'")
        })
}

fn parse_csv_f64(
    row: &[String],
    index: usize,
    row_number: usize,
    column_name: &str,
) -> Result<f64> {
    csv_field(row, index, row_number, column_name)?
        .parse::<f64>()
        .with_context(|| {
            format!("CSV row {row_number} has an invalid float in column '{column_name}'")
        })
}

fn parse_optional_csv_f64(
    row: &[String],
    index: Option<usize>,
    row_number: usize,
    column_name: &str,
) -> Result<Option<f64>> {
    let Some(index) = index else {
        return Ok(None);
    };
    let Some(value) = row.get(index).map(|value| value.trim()) else {
        return Ok(None);
    };
    if value.is_empty() {
        return Ok(None);
    }
    value.parse::<f64>().map(Some).with_context(|| {
        format!("CSV row {row_number} has an invalid float in column '{column_name}'")
    })
}

fn csv_rows(raw: &str) -> impl Iterator<Item = Vec<String>> + '_ {
    raw.lines()
        .filter(|line| !line.trim().is_empty())
        .map(parse_csv_line)
}

fn parse_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut current = String::new();
    let mut chars = line.chars().peekable();
    let mut in_quotes = false;

    while let Some(ch) = chars.next() {
        match ch {
            '"' => {
                if in_quotes && chars.peek() == Some(&'"') {
                    current.push('"');
                    chars.next();
                } else {
                    in_quotes = !in_quotes;
                }
            }
            ',' if !in_quotes => {
                fields.push(current.trim().to_string());
                current.clear();
            }
            _ => current.push(ch),
        }
    }
    fields.push(current.trim().to_string());
    fields
}

fn validate_service_area_request(request: ServiceAreaRequest) -> Result<ServiceAreaRequest> {
    if request.analysis_id.trim().is_empty() {
        bail!("service-area request must contain a non-empty analysis_id");
    }
    if request.origins.is_empty() {
        bail!("service-area request must contain at least one origin");
    }
    if request.thresholds.is_empty() {
        bail!("service-area request must contain at least one threshold");
    }
    if request
        .thresholds
        .iter()
        .any(|threshold| threshold.limit <= 0.0)
    {
        bail!("service-area thresholds must be greater than zero");
    }
    if request.fallback != FallbackPolicy::default() {
        bail!(
            "service-area execution does not support fallback failure modes yet; leave fallback at the default strict value"
        );
    }
    Ok(request)
}

pub(crate) fn merge_point_set_returns(left: &ReturnConfig, right: &ReturnConfig) -> ReturnConfig {
    let mut merged = left.clone();
    if matches!(merged.geometry, netweevil_profile::ReturnGeometry::None) {
        merged.geometry = right.geometry;
    }
    merged.segment_rows |= right.segment_rows;
    if merged.road_type_breakdown.is_empty() {
        merged.road_type_breakdown = right.road_type_breakdown.clone();
    }
    if merged.surface_breakdown.is_empty() {
        merged.surface_breakdown = right.surface_breakdown.clone();
    }
    merged.penalty_breakdown |= right.penalty_breakdown;
    merged.explain_cost_derivation |= right.explain_cost_derivation;
    merged.admin_areas |= right.admin_areas;
    merged.elevation |= right.elevation;
    merged
}

pub(crate) fn merge_point_set_connectivity_policy(
    left: &ConnectivityPolicy,
    right: &ConnectivityPolicy,
) -> ConnectivityPolicy {
    if *left == ConnectivityPolicy::default() {
        right.clone()
    } else {
        left.clone()
    }
}

pub(crate) fn merge_point_set_fallback_policy(
    left: &FallbackPolicy,
    right: &FallbackPolicy,
) -> FallbackPolicy {
    if *left == FallbackPolicy::default() {
        right.clone()
    } else {
        left.clone()
    }
}

pub(crate) fn merge_point_set_alternatives(
    left: &AlternativeRouteOptions,
    right: &AlternativeRouteOptions,
) -> AlternativeRouteOptions {
    if *left == AlternativeRouteOptions::default() {
        right.clone()
    } else {
        left.clone()
    }
}

pub fn load_experiment(path: impl AsRef<Path>) -> Result<ExperimentDocument> {
    let path = path.as_ref();
    let raw = fs::read_to_string(path)
        .with_context(|| format!("reading experiment file {}", path.display()))?;
    match path.extension().and_then(|ext| ext.to_str()) {
        Some("toml") => toml::from_str(&raw).context("parsing TOML experiment"),
        Some("yaml") | Some("yml") => serde_yaml::from_str(&raw).context("parsing YAML experiment"),
        other => bail!(
            "unsupported experiment extension {:?}; use .yml, .yaml, or .toml",
            other
        ),
    }
}

#[cfg(test)]
mod point_file_tests {
    use serde_json::json;

    use super::*;

    /// A reader that makes its points from the reference, so that a test
    /// sees what the reader was asked. A file named `one` has one point.
    fn fake_points(reference: &PointFileReference) -> Result<Vec<LabeledPoint>> {
        let stem = reference.path.file_stem().unwrap().to_string_lossy();
        let folder = reference.path.parent().unwrap().file_name().unwrap();
        let layer = reference.layer.as_deref().unwrap_or("-");
        let column = reference.id_column.as_deref().unwrap_or("-");
        let crs = reference.crs.as_deref().unwrap_or("-");
        let label = format!("{}/{stem}/{layer}/{column}/{crs}", folder.to_string_lossy());
        let count = if stem == "one" { 1 } else { 2 };
        Ok((0..count)
            .map(|index| LabeledPoint {
                id: format!("{label}#{index}"),
                lon: 6.5 + index as f64,
                lat: 53.2,
                z: None,
            })
            .collect())
    }

    fn fake_pairs(reference: &PointFileReference) -> Result<Vec<OdPair>> {
        let points = fake_points(reference)?;
        Ok(vec![OdPair {
            pair_id: "trip".into(),
            origin: points[0].clone(),
            destination: points[points.len() - 1].clone(),
        }])
    }

    fn register() {
        set_point_file_readers(PointFileReaders {
            points: fake_points,
            pairs: fake_pairs,
        });
    }

    fn inlined(mut document: Value) -> Result<Value> {
        register();
        inline_file_references(&mut document, Path::new("/data/project"))?;
        Ok(document)
    }

    #[test]
    fn point_lists_come_from_files_with_their_options() {
        let document = inlined(json!({
            "analysis_id": "reach",
            "origins_file": {"path": "stops.gpkg", "layer": "stops", "id_column": "name"},
            "matrix": {
                "origins": {"points_file": "homes.geojson"},
                "destinations": {
                    "points": [{"id": "kept", "lon": 1.0, "lat": 2.0}],
                    "points_file": {"path": "shops.csv", "crs": "EPSG:28992"}
                }
            }
        }))
        .unwrap();
        assert!(document.get("origins_file").is_none());
        let ids = |value: &Value| -> Vec<String> {
            let points = value.as_array().unwrap().iter();
            points
                .map(|point| point["id"].as_str().unwrap().to_string())
                .collect()
        };
        // Relative paths are under the folder of the document.
        assert_eq!(
            ids(&document["origins"]),
            [
                "project/stops/stops/name/-#0",
                "project/stops/stops/name/-#1"
            ]
        );
        assert_eq!(ids(&document["matrix"]["origins"]["points"]).len(), 2);
        // A file adds to the points that the document has.
        assert_eq!(
            ids(&document["matrix"]["destinations"]["points"]),
            [
                "kept",
                "project/shops/-/-/EPSG:28992#0",
                "project/shops/-/-/EPSG:28992#1"
            ]
        );
        let request: ServiceAreaRequest = serde_json::from_value(json!({
            "analysis_id": "reach", "origins": document["origins"],
        }))
        .unwrap();
        assert_eq!(request.origins.len(), 2);
    }

    #[test]
    fn single_points_stops_and_pairs_come_from_files() {
        let document = inlined(json!({
            "route_id": "r",
            "origin_file": "one.gpkg",
            "destination_file": {"path": "many.gpkg", "id": "project/many/-/-/-#1"},
            "stops_file": "many.geojson",
            "pairs_file": "trips.gpkg"
        }))
        .unwrap();
        assert_eq!(document["origin"]["id"], "project/one/-/-/-#0");
        assert_eq!(document["destination"]["lon"], 7.5);
        assert_eq!(document["stops"][1]["point"]["id"], "project/many/-/-/-#1");
        assert_eq!(document["pairs"][0]["pair_id"], "trip");
        let route: RouteRequest = serde_json::from_value(json!({
            "route_id": "r", "origin": document["origin"], "destination": document["destination"],
        }))
        .unwrap();
        assert_eq!(route.destination.id, "project/many/-/-/-#1");
        let trip: Vec<crate::TripStop> = serde_json::from_value(document["stops"].clone()).unwrap();
        assert_eq!(trip.len(), 2);

        let message = |document: Value| format!("{:#}", inlined(document).unwrap_err());
        assert!(message(json!({"origin_file": "many.gpkg"})).contains("has 2 points"));
        assert!(
            message(json!({"origin_file": {"path": "many.gpkg", "id": "x"}}))
                .contains("has no point 'x'")
        );
        assert!(
            message(json!({"origin_file": "one.gpkg", "origin": {"id": "a", "lon": 1, "lat": 2}}))
                .contains("both 'origin' and 'origin_file'")
        );
        assert!(
            message(json!({"points_file": {"path": "a.gpkg", "table": "t"}})).contains("layer")
        );
        assert!(message(json!({"points_file": 7})).contains("file path"));
    }

    #[test]
    fn point_set_and_pair_loaders_take_gis_files() {
        register();
        let reference = PointFileReference {
            layer: Some("stops".into()),
            ..PointFileReference::new("/data/project/stops.gpkg")
        };
        let set = load_point_set_from(&reference).unwrap();
        assert_eq!(set.points[0].id, "project/stops/stops/-/-#0");
        assert_eq!(set.snap, SnapOptions::default());
        let pairs = load_od_pairs_from(&PointFileReference::new("/data/project/trips.geojson"));
        assert_eq!(pairs.unwrap().pairs[0].pair_id, "trip");
        let error = load_point_set("/data/project/stops.shp").unwrap_err();
        assert!(format!("{error:#}").contains("unsupported point-set extension"));

        // A CSV with the plain columns is read here; any other goes to the
        // GIS reader, which knows more column names, WKT and CRS.
        let folder =
            std::env::temp_dir().join(format!("netweevil-point-set-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        let plain = folder.join("plain.csv");
        fs::write(&plain, "id,lon,lat,z\na,6.5,53.2,4\n").unwrap();
        let set = load_point_set(&plain).unwrap();
        assert_eq!(
            (set.points[0].id.as_str(), set.points[0].z),
            ("a", Some(4.0))
        );
        let other = folder.join("other.csv");
        fs::write(&other, "name,x,y\na,233900,582000\n").unwrap();
        let set = load_point_set(&other).unwrap();
        assert!(
            set.points[0].id.ends_with("/other/-/-/-#0"),
            "{}",
            set.points[0].id
        );
        let projected = PointFileReference {
            crs: Some("EPSG:28992".into()),
            ..PointFileReference::new(&plain)
        };
        let set = load_point_set_from(&projected).unwrap();
        assert!(set.points[0].id.ends_with("/plain/-/-/EPSG:28992#0"));
        let _ = fs::remove_dir_all(&folder);
    }
}
