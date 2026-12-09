//! Moves the values of point and polygon features onto H3 cells or onto
//! points, keeping the total.
//!
//! - A point keeps its value; a multipoint splits it equally.
//! - A polygon splits its value over the cells it overlaps in proportion to
//!   the overlap area (area share), or over the target points inside it in
//!   proportion to their weights (dasymetric). A polygon with no target
//!   inside keeps its value at its centroid, so nothing is lost.

use std::collections::BTreeMap;

use anyhow::{Result, bail};
use h3o::{CellIndex, Resolution};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use serde::Serialize;
use serde_json::{Map, Value};

use crate::geometry::PolygonIndex;
use crate::{Feature, Geometry};

/// A weighted point, as the analyses read it: `id`, `lon`, `lat`,
/// `weight` and further properties.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct WeightedPoint {
    pub id: String,
    pub lon: f64,
    pub lat: f64,
    pub weight: f64,
    #[serde(flatten, serialize_with = "other_properties")]
    pub properties: Map<String, Value>,
}

/// The properties without the names of the fields of [`WeightedPoint`]. A
/// second `weight` in the JSON object would replace the distributed one.
fn other_properties<S: serde::Serializer>(
    properties: &Map<String, Value>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(
        properties
            .iter()
            .filter(|(key, _)| !["id", "lon", "lat", "weight"].contains(&key.as_str())),
    )
}

/// A point that receives polygon values, such as a building.
#[derive(Debug, Clone, PartialEq)]
pub struct PointTarget {
    pub id: String,
    pub lon: f64,
    pub lat: f64,
    /// Share of the polygon value relative to the other targets in the same
    /// polygon. When all targets of a polygon weigh 0, they share equally.
    pub weight: f64,
    pub properties: Map<String, Value>,
}

/// What a polygon puts into each cell it overlaps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CellMeasure {
    /// Its value, split by area share.
    #[default]
    Value,
    /// The overlap area in square metres.
    Area,
    /// The overlap area as a share of the cell area, at most 1.
    Share,
}

impl std::str::FromStr for CellMeasure {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        Ok(match text.trim() {
            "value" => Self::Value,
            "area" => Self::Area,
            "share" => Self::Share,
            other => bail!("unknown measure '{other}'; use value, area or share"),
        })
    }
}

/// Totals of a distribution.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DistributeReport {
    pub features: usize,
    /// Features without a value (empty or negative) and lines.
    pub skipped: usize,
    pub source_total: f64,
    pub output_total: f64,
    /// Polygons with no target inside; their value stays at the centroid.
    pub polygons_without_targets: usize,
    /// Targets inside no polygon; they receive nothing.
    pub targets_outside: usize,
}

fn number_of(value: &Value) -> Result<Option<f64>> {
    Ok(match value {
        Value::Null => None,
        Value::Number(number) => number.as_f64(),
        Value::String(text) if text.trim().is_empty() => None,
        Value::String(text) => {
            let trimmed = text.trim();
            let parsed = trimmed
                .parse::<f64>()
                .or_else(|_| trimmed.replace(',', ".").parse::<f64>());
            match parsed {
                Ok(value) => Some(value),
                Err(_) => bail!("'{text}' is not a number"),
            }
        }
        Value::Bool(_) | Value::Array(_) | Value::Object(_) => {
            bail!("{value} is not a number")
        }
    })
}

/// The value of `column` of a feature, 1 without a column. Missing, empty
/// and negative values give `None` (negative numbers are often codes for
/// suppressed census values); text that is not a number is an error.
pub fn feature_value(feature: &Feature, column: Option<&str>) -> Result<Option<f64>> {
    let Some(column) = column else {
        return Ok(Some(1.0));
    };
    let Some(value) = feature.properties.get(column) else {
        return Ok(None);
    };
    let value = number_of(value)
        .map_err(|error| anyhow::anyhow!("feature '{}', column '{column}': {error}", feature.id))?;
    match value {
        Some(value) if !value.is_finite() => {
            bail!(
                "feature '{}', column '{column}': the value must be finite",
                feature.id
            )
        }
        Some(value) if value < 0.0 => Ok(None),
        other => Ok(other),
    }
}

/// The values of all features; fails when no feature has the column.
pub fn feature_values(features: &[Feature], column: Option<&str>) -> Result<Vec<Option<f64>>> {
    if let Some(column) = column
        && !features.is_empty()
        && !features
            .iter()
            .any(|feature| feature.properties.contains_key(column))
    {
        let mut names = features[0].properties.keys().cloned().collect::<Vec<_>>();
        names.truncate(20);
        bail!(
            "no feature has the value column '{column}'; the columns are {}",
            names.join(", ")
        );
    }
    features
        .iter()
        .map(|feature| feature_value(feature, column))
        .collect()
}

/// Cell values of `(geometry, value)` pairs at `resolution`, ordered by
/// cell. Lines are left out.
pub fn distribute_to_cells<'a>(
    items: impl IntoParallelIterator<Item = (&'a Geometry, f64)>,
    resolution: Resolution,
    measure: CellMeasure,
) -> Vec<(CellIndex, f64)> {
    let parts = items
        .into_par_iter()
        .map(|(geometry, value)| geometry_cells(geometry, value, resolution, measure))
        .collect::<Vec<_>>();
    let mut cells = BTreeMap::<CellIndex, f64>::new();
    for part in parts {
        for (cell, value) in part {
            *cells.entry(cell).or_default() += value;
        }
    }
    let mut cells = cells.into_iter().collect::<Vec<_>>();
    if measure == CellMeasure::Share {
        for (_, value) in &mut cells {
            *value = value.min(1.0);
        }
    }
    cells
}

fn geometry_cells(
    geometry: &Geometry,
    value: f64,
    resolution: Resolution,
    measure: CellMeasure,
) -> Vec<(CellIndex, f64)> {
    match geometry {
        Geometry::Points(points) => {
            if measure != CellMeasure::Value {
                return Vec::new();
            }
            let share = value / points.len().max(1) as f64;
            points
                .iter()
                .filter_map(|point| netweevil_h3::cell_at(point[0], point[1], resolution))
                .map(|cell| (cell, share))
                .collect()
        }
        Geometry::Line(_) => Vec::new(),
        Geometry::Polygons(polygons) => {
            let overlaps = polygons
                .iter()
                .flat_map(|polygon| polygon.cell_overlaps(resolution))
                .collect::<Vec<_>>();
            match measure {
                CellMeasure::Area => overlaps,
                CellMeasure::Share => overlaps
                    .into_iter()
                    .map(|(cell, area)| (cell, area / cell.area_m2()))
                    .collect(),
                CellMeasure::Value => {
                    let total = overlaps.iter().map(|(_, area)| area).sum::<f64>();
                    if total > 0.0 {
                        overlaps
                            .into_iter()
                            .map(|(cell, area)| (cell, value * area / total))
                            .collect()
                    } else {
                        // A degenerate polygon: its value stays at its centre.
                        geometry
                            .representative_point()
                            .and_then(|point| netweevil_h3::cell_at(point[0], point[1], resolution))
                            .map(|cell| vec![(cell, value)])
                            .unwrap_or_default()
                    }
                }
            }
        }
    }
}

/// Sums weighted points into cells of `resolution`, ordered by cell.
pub fn cells_from_points(
    points: &[WeightedPoint],
    resolution: Resolution,
) -> Vec<(CellIndex, f64)> {
    let mut cells = BTreeMap::<CellIndex, f64>::new();
    for point in points {
        if let Some(cell) = netweevil_h3::cell_at(point.lon, point.lat, resolution) {
            *cells.entry(cell).or_default() += point.weight;
        }
    }
    cells.into_iter().collect()
}

/// Weighted points from features: points keep their value, polygons put
/// theirs on the targets inside them, or at their centroid without
/// targets. Features without a value are left out.
pub fn points_from_features(
    features: &[Feature],
    values: &[Option<f64>],
    targets: Option<&[PointTarget]>,
    report: &mut DistributeReport,
) -> Vec<WeightedPoint> {
    let mut points = Vec::new();
    let source = |feature: &Feature| {
        let mut properties = Map::new();
        properties.insert("source".into(), Value::String(feature.id.clone()));
        properties
    };
    // Polygon features with a value, keyed by feature index.
    let mut polygons = Vec::new();
    for (index, (feature, value)) in features.iter().zip(values).enumerate() {
        let Some(value) = value else {
            report.skipped += 1;
            continue;
        };
        report.source_total += value;
        match &feature.geometry {
            Geometry::Points(parts) => {
                let share = value / parts.len().max(1) as f64;
                for (part, point) in parts.iter().enumerate() {
                    points.push(WeightedPoint {
                        id: if parts.len() == 1 {
                            feature.id.clone()
                        } else {
                            format!("{}#{part}", feature.id)
                        },
                        lon: point[0],
                        lat: point[1],
                        weight: share,
                        properties: feature.properties.clone(),
                    });
                }
            }
            Geometry::Line(_) => {
                report.skipped += 1;
                report.source_total -= value;
            }
            Geometry::Polygons(_) => polygons.push((index, *value)),
        }
    }
    let centroid = |index: usize, value: f64| {
        let feature = &features[index];
        let point = feature.geometry.representative_point()?;
        let mut properties = feature.properties.clone();
        properties.extend(source(feature));
        Some(WeightedPoint {
            id: feature.id.clone(),
            lon: point[0],
            lat: point[1],
            weight: value,
            properties,
        })
    };
    let Some(targets) = targets else {
        points.extend(
            polygons
                .into_iter()
                .filter_map(|(index, value)| centroid(index, value)),
        );
        report.output_total = points.iter().map(|point| point.weight).sum();
        return points;
    };
    let index = PolygonIndex::new(
        polygons
            .iter()
            .enumerate()
            .flat_map(|(slot, (feature, _))| match &features[*feature].geometry {
                Geometry::Polygons(parts) => parts.iter().map(move |part| (slot, part)).collect(),
                _ => Vec::new(),
            }),
    );
    let owners = targets
        .par_iter()
        .map(|target| index.find([target.lon, target.lat]))
        .collect::<Vec<_>>();
    let mut members = FxHashMap::<usize, Vec<usize>>::default();
    for (target, owner) in owners.iter().enumerate() {
        match owner {
            Some(slot) => members.entry(*slot).or_default().push(target),
            None => report.targets_outside += 1,
        }
    }
    for (slot, (feature_index, value)) in polygons.into_iter().enumerate() {
        let feature = &features[feature_index];
        let Some(inside) = members.get(&slot) else {
            report.polygons_without_targets += 1;
            points.extend(centroid(feature_index, value));
            continue;
        };
        let total = inside
            .iter()
            .map(|target| targets[*target].weight.max(0.0))
            .sum::<f64>();
        for target in inside {
            let target = &targets[*target];
            let share = if total > 0.0 {
                target.weight.max(0.0) / total
            } else {
                1.0 / inside.len() as f64
            };
            let mut properties = target.properties.clone();
            properties.insert("zone".into(), Value::String(feature.id.clone()));
            points.push(WeightedPoint {
                id: target.id.clone(),
                lon: target.lon,
                lat: target.lat,
                weight: value * share,
                properties,
            });
        }
    }
    report.output_total = points.iter().map(|point| point.weight).sum();
    points
}

/// What [`distribute`] produces.
#[derive(Debug, Clone, PartialEq)]
pub enum Distributed {
    Points(Vec<WeightedPoint>),
    Cells(Vec<(CellIndex, f64)>),
}

/// Options of [`distribute`].
#[derive(Debug, Clone, Copy, Default)]
pub struct DistributeOptions<'a> {
    /// Column with the value; 1 per feature without it.
    pub value_column: Option<&'a str>,
    /// Points that receive the polygon values (dasymetric distribution).
    pub targets: Option<&'a [PointTarget]>,
    /// Cells of this resolution instead of points.
    pub resolution: Option<Resolution>,
    /// What polygons put into cells; `Value` with targets.
    pub measure: CellMeasure,
}

/// Distributes the values of `features` onto points or cells.
pub fn distribute(
    features: &[Feature],
    options: &DistributeOptions<'_>,
) -> Result<(Distributed, DistributeReport)> {
    let values = feature_values(features, options.value_column)?;
    let mut report = DistributeReport {
        features: features.len(),
        ..DistributeReport::default()
    };
    match (options.resolution, options.targets) {
        (Some(resolution), None) => {
            let mut items = Vec::new();
            for (feature, value) in features.iter().zip(&values) {
                match (value, &feature.geometry) {
                    (Some(value), Geometry::Points(_) | Geometry::Polygons(_)) => {
                        report.source_total += value;
                        items.push((&feature.geometry, *value));
                    }
                    _ => report.skipped += 1,
                }
            }
            let cells = distribute_to_cells(items, resolution, options.measure);
            report.output_total = cells.iter().map(|(_, value)| value).sum();
            Ok((Distributed::Cells(cells), report))
        }
        (resolution, targets) => {
            if targets.is_some() && options.measure != CellMeasure::Value {
                bail!("targets take values only; use the value measure");
            }
            let points = points_from_features(features, &values, targets, &mut report);
            match resolution {
                Some(resolution) => {
                    let cells = cells_from_points(&points, resolution);
                    report.output_total = cells.iter().map(|(_, value)| value).sum();
                    Ok((Distributed::Cells(cells), report))
                }
                None => Ok((Distributed::Points(points), report)),
            }
        }
    }
}

/// Targets from features: points (or the centroids of polygons) weighted
/// by `weight_column`, 1 each without it.
pub fn targets_from_features(
    features: &[Feature],
    weight_column: Option<&str>,
) -> Result<Vec<PointTarget>> {
    let values = feature_values(features, weight_column)?;
    Ok(features
        .iter()
        .zip(values)
        .filter_map(|(feature, weight)| {
            let point = feature.geometry.representative_point()?;
            Some(PointTarget {
                id: feature.id.clone(),
                lon: point[0],
                lat: point[1],
                weight: weight.unwrap_or(0.0),
                properties: feature.properties.clone(),
            })
        })
        .collect())
}
