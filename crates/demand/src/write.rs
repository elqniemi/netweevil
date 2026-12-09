//! Output forms the analyses read: weighted point tables (CSV, GeoJSON,
//! JSON), cell tables, and zones for cost models and simulation scenarios.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::{Context, Result, bail};
use h3o::CellIndex;
use serde_json::{Map, Value, json};

use crate::{Feature, Geometry, WeightedPoint};

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default()
}

fn text(value: &Value) -> String {
    match value {
        Value::Null => String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    }
}

/// CSV with `id,lon,lat,weight` and then every property, as
/// `analyze location-allocation --demand`, `h3 aggregate` and
/// `h3 layer import` read it.
pub fn points_csv(points: &[WeightedPoint]) -> Result<String> {
    let reserved = ["id", "lon", "lat", "weight"];
    let columns = points
        .iter()
        .flat_map(|point| point.properties.keys())
        .filter(|key| !reserved.contains(&key.as_str()))
        .cloned()
        .collect::<BTreeSet<_>>();
    let mut writer = csv::Writer::from_writer(Vec::new());
    writer.write_record(
        reserved
            .iter()
            .copied()
            .chain(columns.iter().map(String::as_str)),
    )?;
    for point in points {
        let mut record = vec![
            point.id.clone(),
            format!("{:.7}", point.lon),
            format!("{:.7}", point.lat),
            point.weight.to_string(),
        ];
        record.extend(
            columns
                .iter()
                .map(|column| point.properties.get(column).map(text).unwrap_or_default()),
        );
        writer.write_record(record)?;
    }
    Ok(String::from_utf8(writer.into_inner()?)?)
}

/// A `FeatureCollection` of points with `id`, `weight` and the properties.
pub fn points_geojson(points: &[WeightedPoint]) -> Value {
    let features = points
        .iter()
        .map(|point| {
            let mut properties = point.properties.clone();
            properties.insert("id".into(), json!(point.id));
            properties.insert("weight".into(), json!(point.weight));
            json!({
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [point.lon, point.lat]},
                "properties": properties,
            })
        })
        .collect::<Vec<_>>();
    json!({"type": "FeatureCollection", "features": features})
}

/// Writes points by the extension of `path`: `.csv`, `.geojson`, or
/// `.json` (a list of `{id, lon, lat, weight, ...}`, the `points` of a
/// simulation demand).
pub fn write_points(path: &Path, points: &[WeightedPoint]) -> Result<()> {
    let body = match extension(path).as_str() {
        "csv" => points_csv(points)?,
        "geojson" => serde_json::to_string(&points_geojson(points))?,
        "json" => serde_json::to_string_pretty(points)?,
        other => bail!("unknown point output '.{other}'; use .csv, .geojson or .json"),
    };
    write_file(path, &body)
}

/// Writes a JSON value.
pub fn write_file_json(path: &Path, value: &Value) -> Result<()> {
    write_file(path, &serde_json::to_string(value)?)
}

pub(crate) fn write_file(path: &Path, body: &str) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(path, body).with_context(|| format!("writing {}", path.display()))
}

/// One cell with one optional value per column.
pub type CellRow = (CellIndex, Vec<Option<f64>>);

/// Writes a cell table by extension: `.csv` (`cell,resolution,<columns>`),
/// `.geojson` (hexagons) or `.json` (`[{cell, resolution, weight,
/// <columns>}]`, where `weight` is the first column, so the list serves as
/// simulation `cells` and cost-zone `cells`).
pub fn write_cells(path: &Path, columns: &[String], rows: &[CellRow]) -> Result<()> {
    let object = |values: &[Option<f64>]| {
        let mut properties = Map::new();
        for (column, value) in columns.iter().zip(values) {
            if let Some(value) = value {
                properties.insert(column.clone(), json!(value));
            }
        }
        properties
    };
    let body = match extension(path).as_str() {
        "csv" => {
            let mut writer = csv::Writer::from_writer(Vec::new());
            writer.write_record(
                ["cell", "resolution"]
                    .into_iter()
                    .chain(columns.iter().map(String::as_str)),
            )?;
            for (cell, values) in rows {
                let mut record = vec![cell.to_string(), u8::from(cell.resolution()).to_string()];
                record.extend(
                    values
                        .iter()
                        .map(|value| value.map(|value| value.to_string()).unwrap_or_default()),
                );
                writer.write_record(record)?;
            }
            String::from_utf8(writer.into_inner()?)?
        }
        "geojson" => serde_json::to_string(&netweevil_h3::cells_geojson(
            rows.iter().map(|(cell, values)| (*cell, object(values))),
        ))?,
        "json" => {
            let list = rows
                .iter()
                .map(|(cell, values)| {
                    let mut item = Map::new();
                    item.insert("cell".into(), json!(cell.to_string()));
                    item.insert("resolution".into(), json!(u8::from(cell.resolution())));
                    item.insert(
                        "weight".into(),
                        json!(values.first().copied().flatten().unwrap_or(0.0)),
                    );
                    item.extend(object(values));
                    Value::Object(item)
                })
                .collect::<Vec<_>>();
            serde_json::to_string_pretty(&list)?
        }
        other => bail!("unknown cell output '.{other}'; use .csv, .geojson or .json"),
    };
    write_file(path, &body)
}

/// A `FeatureCollection` of the polygon features with their properties.
pub fn polygons_geojson(features: &[Feature]) -> Value {
    let features = features
        .iter()
        .filter_map(|feature| {
            let Geometry::Polygons(polygons) = &feature.geometry else {
                return None;
            };
            let coordinates = polygons
                .iter()
                .map(polygon_coordinates)
                .collect::<Vec<_>>();
            let mut properties = feature.properties.clone();
            properties.insert("id".into(), json!(feature.id));
            Some(json!({
                "type": "Feature",
                "geometry": {"type": "MultiPolygon", "coordinates": coordinates},
                "properties": properties,
            }))
        })
        .collect::<Vec<_>>();
    json!({"type": "FeatureCollection", "features": features})
}

fn closed(ring: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let mut ring = ring.to_vec();
    if ring.first() != ring.last()
        && let Some(first) = ring.first().copied()
    {
        ring.push(first);
    }
    ring
}

fn polygon_coordinates(polygon: &crate::Polygon) -> Vec<Vec<[f64; 2]>> {
    std::iter::once(&polygon.exterior)
        .chain(&polygon.holes)
        .map(|ring| closed(ring))
        .collect()
}

/// Which document zones are written for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoneTarget {
    /// `zones` of a cost model: `{id, polygon | cells, <fields>}`.
    CostModel,
    /// `zones` of a simulation scenario: `{zone_id, label, polygon | cells,
    /// effect}`. Polygon zones have no holes.
    Simulation,
}

/// One zone per polygon part. `fields` are merged into each cost-model
/// zone, or are the `effect` of each simulation zone.
pub fn polygon_zones(
    features: &[Feature],
    target: ZoneTarget,
    fields: &Map<String, Value>,
) -> Vec<Value> {
    let mut zones = Vec::new();
    for feature in features {
        let Geometry::Polygons(polygons) = &feature.geometry else {
            continue;
        };
        for (part, polygon) in polygons.iter().enumerate() {
            let id = if polygons.len() == 1 {
                feature.id.clone()
            } else {
                format!("{}#{part}", feature.id)
            };
            zones.push(match target {
                ZoneTarget::CostModel => {
                    let mut zone = Map::new();
                    zone.insert("id".into(), json!(id));
                    zone.insert("polygon".into(), json!(polygon_coordinates(polygon)));
                    zone.extend(fields.clone());
                    Value::Object(zone)
                }
                ZoneTarget::Simulation => json!({
                    "zone_id": id,
                    "label": feature.properties.get("name").map(text).unwrap_or_default(),
                    "polygon": closed(&polygon.exterior),
                    "effect": fields,
                }),
            });
        }
    }
    zones
}

/// One zone of cells. Cost-model cells carry their value as `weight`.
pub fn cell_zone(
    id: &str,
    cells: &[(CellIndex, f64)],
    target: ZoneTarget,
    fields: &Map<String, Value>,
) -> Value {
    match target {
        ZoneTarget::CostModel => {
            let mut zone = Map::new();
            zone.insert("id".into(), json!(id));
            zone.insert(
                "cells".into(),
                json!(
                    cells
                        .iter()
                        .map(|(cell, weight)| json!({"cell": cell.to_string(), "weight": weight}))
                        .collect::<Vec<_>>()
                ),
            );
            zone.extend(fields.clone());
            Value::Object(zone)
        }
        ZoneTarget::Simulation => json!({
            "zone_id": id,
            "label": id,
            "cells": cells.iter().map(|(cell, _)| cell.to_string()).collect::<Vec<_>>(),
            "effect": fields,
        }),
    }
}

/// Appends `zones` to the `zones` list of `base` (a cost model or a
/// scenario; an empty object without one) and returns the document.
pub fn with_zones(base: Option<Value>, zones: Vec<Value>) -> Result<Value> {
    let mut document = base.unwrap_or_else(|| json!({}));
    let object = document
        .as_object_mut()
        .context("the document to add zones to must be an object")?;
    let list = object
        .entry("zones")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .context("'zones' of the document must be a list")?;
    list.extend(zones);
    Ok(document)
}

/// Writes a JSON or YAML document by extension.
pub fn write_document(path: &Path, document: &Value) -> Result<()> {
    let body = match extension(path).as_str() {
        "yml" | "yaml" => serde_yaml::to_string(document)?,
        "json" => serde_json::to_string_pretty(document)?,
        other => bail!("unknown document output '.{other}'; use .json, .yml or .yaml"),
    };
    write_file(path, &body)
}

/// Reads a JSON or YAML document.
pub fn read_document(path: &Path) -> Result<Value> {
    let text =
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    Ok(match extension(path).as_str() {
        "yml" | "yaml" => serde_yaml::from_str(&text)
            .with_context(|| format!("parsing YAML {}", path.display()))?,
        _ => serde_json::from_str(&text)
            .with_context(|| format!("parsing JSON {}", path.display()))?,
    })
}

/// Stores cell rows as columns of the cell layer `layer_id` in `dir`,
/// creating the layer when needed. Each column is replaced as a whole;
/// other columns of the layer stay.
pub fn store_layer(
    dir: &Path,
    layer_id: &str,
    columns: &[String],
    rows: &[CellRow],
) -> Result<netweevil_h3::CellLayer> {
    use netweevil_h3::{Aggregation, CellLayer, ColumnSpec, LayerBuilder};
    let mut layer = if CellLayer::path(dir, layer_id).exists() {
        CellLayer::load(dir, layer_id)?
    } else {
        CellLayer::new(layer_id)?
    };
    for column in columns {
        layer.remove_column(column);
    }
    let mut builder = LayerBuilder::new(
        columns
            .iter()
            .map(|column| ColumnSpec {
                source: column.clone(),
                name: column.clone(),
                aggregation: Aggregation::Sum,
            })
            .collect(),
    )?;
    for (cell, values) in rows {
        builder.add(*cell, values);
    }
    layer.merge(builder)?;
    layer.save(dir)?;
    Ok(layer)
}
