//! Point files (CSV or GeoJSON) as rows of properties and a coordinate, and
//! the reader of GIS point files that request documents and point-set flags
//! use.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use netweevil_demand::ReadOptions;
use netweevil_query::{LabeledPoint, OdPair, PointFileReaders, PointFileReference};
use serde_json::{Map, Value};

/// Reads GeoJSON, GeoPackage, GeoParquet and CSV point files for
/// `netweevil_query` (see `set_point_file_readers`).
pub(crate) const GIS_READERS: PointFileReaders = PointFileReaders {
    points: gis_points,
    pairs: gis_pairs,
};

fn read_options(reference: &PointFileReference) -> ReadOptions {
    ReadOptions {
        crs: reference.crs.clone(),
        table: reference.layer.clone(),
        id_column: reference.id_column.clone(),
        ..ReadOptions::default()
    }
}

fn warn(reference: &PointFileReference, warnings: &[String]) {
    for warning in warnings {
        eprintln!("warning: {}: {warning}", reference.path.display());
    }
}

fn labeled(id: String, [lon, lat]: [f64; 2]) -> LabeledPoint {
    LabeledPoint {
        id,
        lon,
        lat,
        z: None,
    }
}

fn gis_points(reference: &PointFileReference) -> Result<Vec<LabeledPoint>> {
    let file = netweevil_demand::read_points(&reference.path, &read_options(reference))?;
    warn(reference, &file.warnings);
    let points = file.points.into_iter();
    Ok(points
        .map(|point| labeled(point.id, [point.lon, point.lat]))
        .collect())
}

/// One pair for each line, with the point ids of an OD CSV table.
fn gis_pairs(reference: &PointFileReference) -> Result<Vec<OdPair>> {
    let file = netweevil_demand::read_pairs(&reference.path, &read_options(reference))?;
    warn(reference, &file.warnings);
    let pairs = file.pairs.into_iter();
    Ok(pairs
        .map(|pair| OdPair {
            origin: labeled(format!("{}:source", pair.id), pair.origin),
            destination: labeled(format!("{}:target", pair.id), pair.destination),
            pair_id: pair.id,
        })
        .collect())
}

/// Column value as a JSON number, or nothing when it is not one.
fn number(text: &str) -> Option<Value> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(Value::from)
}

/// Splits one CSV line; quoted cells may hold commas and doubled quotes.
fn csv_cells(line: &str) -> Vec<String> {
    let mut cells = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => cells.push(std::mem::take(&mut cell)),
            other => cell.push(other),
        }
    }
    cells.push(cell);
    cells
}

/// Rows of a point file as `(properties, lon, lat)`.
pub(super) fn point_rows(path: &Path) -> Result<Vec<(Map<String, Value>, f64, f64)>> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("reading point file {}", path.display()))?;
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    match extension.as_deref() {
        Some("csv") => {
            let mut lines = raw.lines().filter(|line| !line.trim().is_empty());
            let header = csv_cells(lines.next().context("the CSV file is empty")?);
            let column = |names: &[&str]| {
                header
                    .iter()
                    .position(|name| names.contains(&name.trim().to_ascii_lowercase().as_str()))
            };
            let lon = column(&["lon", "lng", "longitude", "x"]).context("no lon column")?;
            let lat = column(&["lat", "latitude", "y"]).context("no lat column")?;
            lines
                .enumerate()
                .map(|(row, line)| {
                    let cells = csv_cells(line);
                    let coordinate = |index: usize| {
                        cells
                            .get(index)
                            .and_then(|cell| cell.trim().parse::<f64>().ok())
                            .with_context(|| format!("row {}: bad coordinate", row + 2))
                    };
                    let mut properties = Map::new();
                    for (index, name) in header.iter().enumerate() {
                        if index == lon || index == lat {
                            continue;
                        }
                        let Some(cell) = cells.get(index).filter(|cell| !cell.trim().is_empty())
                        else {
                            continue;
                        };
                        let value = number(cell).unwrap_or_else(|| Value::from(cell.trim()));
                        properties.insert(name.trim().to_string(), value);
                    }
                    Ok((properties, coordinate(lon)?, coordinate(lat)?))
                })
                .collect()
        }
        Some("geojson" | "json") => {
            let document: Value = serde_json::from_str(&raw).context("parsing GeoJSON")?;
            let features = document["features"]
                .as_array()
                .context("the file is not a GeoJSON feature collection")?;
            features
                .iter()
                .enumerate()
                .map(|(index, feature)| {
                    let geometry = &feature["geometry"];
                    ensure!(
                        geometry["type"] == "Point",
                        "feature {index} is not a Point"
                    );
                    let coordinate = |axis: usize| {
                        geometry["coordinates"][axis]
                            .as_f64()
                            .with_context(|| format!("feature {index}: bad coordinates"))
                    };
                    let properties = feature["properties"]
                        .as_object()
                        .cloned()
                        .unwrap_or_default();
                    Ok((properties, coordinate(0)?, coordinate(1)?))
                })
                .collect()
        }
        _ => bail!(
            "unsupported point file {}; use .csv or .geojson",
            path.display()
        ),
    }
}

pub(super) fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}
