//! Demand and environment layers from OSM, Overture and custom data.
//!
//! - [`extract`] reads an OSM PBF or Overture GeoParquet and builds layers
//!   from tag filters and presets: residential floor area from buildings,
//!   activity from non-residential buildings and POIs, candidate sites, and
//!   environment polygons such as parks, water or low-emission zones.
//! - [`read_features`] reads custom points and polygons from GeoJSON, CSV
//!   (coordinates or WKT), GeoPackage or GeoParquet.
//! - [`read_points`] and [`read_pairs`] read the points and the
//!   origin-destination pairs of an analysis from the same formats.
//! - [`distribute`] moves feature values onto H3 cells by area share, or
//!   onto target points (dasymetric), keeping the total.
//! - [`write`] writes the results in the forms the analyses read: weighted
//!   point tables, cell tables and zones.

mod distribute;
mod extract;
mod geometry;
mod points;
mod read;
pub mod write;

use anyhow::{Result, bail};
use serde_json::{Map, Value};

pub use distribute::{
    CellMeasure, DistributeOptions, DistributeReport, Distributed, PointTarget, WeightedPoint,
    cells_from_points, distribute, distribute_to_cells, feature_value, feature_values,
    points_from_features, targets_from_features,
};
pub use extract::{
    ExtractOptions, ExtractReport, ExtractedFeature, LayerSpec, Preset, Shape, WeightRule, extract,
    extracted_cells, extracted_points,
};
pub use geometry::{Polygon, PolygonIndex, Ring, polygons_from_rings};
pub use points::{FilePair, FilePoint, PairFile, PointFile, file_points, read_pairs, read_points};
pub use read::{
    ReadOptions, SourceFormat, csv_features, geojson_features, parse_geopackage_geometry,
    parse_wkb, parse_wkt, read_features, reproject,
};

/// The geometry of a feature, in WGS84 `[lon, lat]`.
#[derive(Debug, Clone, PartialEq)]
pub enum Geometry {
    /// One point, or the parts of a multipoint.
    Points(Vec<[f64; 2]>),
    /// A line; the parts of a multiline are joined.
    Line(Vec<[f64; 2]>),
    Polygons(Vec<Polygon>),
}

impl Geometry {
    /// Joins the parts of a collection: polygons win over lines, lines
    /// over points.
    pub fn merge(parts: Vec<Geometry>) -> Geometry {
        let mut points = Vec::new();
        let mut line = Vec::new();
        let mut polygons = Vec::new();
        for part in parts {
            match part {
                Geometry::Points(part) => points.extend(part),
                Geometry::Line(part) => line.extend(part),
                Geometry::Polygons(part) => polygons.extend(part),
            }
        }
        if !polygons.is_empty() {
            Geometry::Polygons(polygons)
        } else if !line.is_empty() {
            Geometry::Line(line)
        } else {
            Geometry::Points(points)
        }
    }

    pub fn positions(&self) -> Box<dyn Iterator<Item = [f64; 2]> + '_> {
        match self {
            Geometry::Points(points) | Geometry::Line(points) => Box::new(points.iter().copied()),
            Geometry::Polygons(polygons) => Box::new(polygons.iter().flat_map(|polygon| {
                polygon
                    .exterior
                    .iter()
                    .chain(polygon.holes.iter().flatten())
                    .copied()
            })),
        }
    }

    pub(crate) fn try_map_positions(
        &mut self,
        mut map: impl FnMut([f64; 2]) -> Result<[f64; 2]>,
    ) -> Result<()> {
        let mut apply = |points: &mut Vec<[f64; 2]>| -> Result<()> {
            for point in points.iter_mut() {
                *point = map(*point)?;
            }
            Ok(())
        };
        match self {
            Geometry::Points(points) | Geometry::Line(points) => apply(points),
            Geometry::Polygons(polygons) => {
                for polygon in polygons {
                    apply(&mut polygon.exterior)?;
                    for hole in &mut polygon.holes {
                        apply(hole)?;
                    }
                }
                Ok(())
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        match self {
            Geometry::Points(points) | Geometry::Line(points) => points.is_empty(),
            Geometry::Polygons(polygons) => polygons.is_empty(),
        }
    }

    /// Area in square metres; zero for points and lines.
    pub fn area_m2(&self) -> f64 {
        match self {
            Geometry::Polygons(polygons) => polygons.iter().map(Polygon::area_m2).sum(),
            _ => 0.0,
        }
    }

    /// One position for the feature: the point, the mean of a multipoint or
    /// line, or the area-weighted centroid of the polygons.
    pub fn representative_point(&self) -> Option<[f64; 2]> {
        match self {
            Geometry::Points(points) | Geometry::Line(points) => {
                (!points.is_empty()).then(|| geometry::vertex_mean(points))
            }
            Geometry::Polygons(polygons) => {
                let mut area = 0.0;
                let mut sum = [0.0, 0.0];
                for polygon in polygons {
                    let part = polygon.area_m2();
                    let centroid = polygon.centroid();
                    area += part;
                    sum[0] += centroid[0] * part;
                    sum[1] += centroid[1] * part;
                }
                if area > 0.0 {
                    Some([sum[0] / area, sum[1] / area])
                } else {
                    polygons.first().map(Polygon::centroid)
                }
            }
        }
    }
}

/// A point, line or polygon feature with its properties.
#[derive(Debug, Clone, PartialEq)]
pub struct Feature {
    pub id: String,
    pub geometry: Geometry,
    pub properties: Map<String, Value>,
}

/// Parses `NAME=NUMBER`.
pub fn parse_named_number(text: &str) -> Result<(String, f64)> {
    let Some((name, value)) = text.split_once('=') else {
        bail!("expected NAME=NUMBER, got '{text}'");
    };
    let value = value
        .trim()
        .parse::<f64>()
        .map_err(|_| anyhow::anyhow!("'{value}' in '{text}' is not a number"))?;
    if !value.is_finite() {
        bail!("'{text}': the number must be finite");
    }
    Ok((name.trim().to_string(), value))
}

#[cfg(test)]
mod tests;
