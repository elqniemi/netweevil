//! The points and origin-destination pairs of an analysis from a GIS file:
//! GeoJSON, CSV, GeoPackage or GeoParquet, in any CRS the reader knows.

use std::path::Path;

use anyhow::{Result, bail};
use rustc_hash::FxHashSet;
use serde_json::{Map, Value};

use crate::{Feature, Geometry, ReadOptions, SourceFormat, read_features};

/// One point of a file, in WGS84.
#[derive(Debug, Clone, PartialEq)]
pub struct FilePoint {
    pub id: String,
    pub lon: f64,
    pub lat: f64,
    /// The other attributes of the feature.
    pub properties: Map<String, Value>,
}

/// One pair of a file of lines, in WGS84.
#[derive(Debug, Clone, PartialEq)]
pub struct FilePair {
    pub id: String,
    /// The first vertex of the line.
    pub origin: [f64; 2],
    /// The last vertex of the line.
    pub destination: [f64; 2],
    pub properties: Map<String, Value>,
}

/// What [`read_points`] found.
#[derive(Debug, Clone, PartialEq)]
pub struct PointFile {
    pub format: SourceFormat,
    pub points: Vec<FilePoint>,
    /// What the reader changed or skipped, in words for the user.
    pub warnings: Vec<String>,
}

/// What [`read_pairs`] found.
#[derive(Debug, Clone, PartialEq)]
pub struct PairFile {
    pub format: SourceFormat,
    pub pairs: Vec<FilePair>,
    pub warnings: Vec<String>,
}

/// Reads one point for each feature of a file. A feature that is not a
/// point gives one point too (see [`file_points`]).
pub fn read_points(path: &Path, options: &ReadOptions) -> Result<PointFile> {
    let format = SourceFormat::detect(path)?;
    let features = read_features(path, options)?;
    let (points, warnings) = file_points(features);
    if points.is_empty() {
        bail!("{} has no features with a geometry", path.display());
    }
    Ok(PointFile {
        format,
        points,
        warnings,
    })
}

/// Reads one origin-destination pair for each line of a file: from the first
/// vertex of the line to its last.
pub fn read_pairs(path: &Path, options: &ReadOptions) -> Result<PairFile> {
    let format = SourceFormat::detect(path)?;
    let features = read_features(path, options)?;
    let mut warnings = Vec::new();
    let mut pairs = Vec::new();
    let mut not_lines = 0usize;
    let mut closed = 0usize;
    for feature in features {
        match feature.geometry {
            Geometry::Line(line) if line.len() >= 2 => {
                let (origin, destination) = (line[0], line[line.len() - 1]);
                closed += usize::from(origin == destination);
                pairs.push(FilePair {
                    id: feature.id,
                    origin,
                    destination,
                    properties: feature.properties,
                });
            }
            _ => not_lines += 1,
        }
    }
    if pairs.is_empty() {
        bail!(
            "{} has no line features; a file of origin-destination pairs holds one line for \
             each pair, from the origin to the destination",
            path.display()
        );
    }
    if not_lines > 0 {
        warnings.push(format!(
            "{not_lines} {} not lines and were skipped",
            plural(not_lines, "feature is", "features are")
        ));
    }
    if closed > 0 {
        warnings.push(format!(
            "{closed} {} at the point where they start",
            plural(closed, "line ends", "lines end")
        ));
    }
    warn_repeated_ids(pairs.iter().map(|pair| pair.id.as_str()), &mut warnings);
    Ok(PairFile {
        format,
        pairs,
        warnings,
    })
}

/// One point for each feature. A multipoint gives each of its points, with
/// `:2`, `:3` and so on after the id from the second point. A line gives the
/// mean of its vertices and a polygon its centroid; a warning counts them.
pub fn file_points(features: Vec<Feature>) -> (Vec<FilePoint>, Vec<String>) {
    let mut points = Vec::with_capacity(features.len());
    let mut warnings = Vec::new();
    let (mut lines, mut polygons, mut multipoints, mut empty) = (0usize, 0usize, 0usize, 0usize);
    for feature in features {
        match &feature.geometry {
            Geometry::Points(parts) if parts.len() > 1 => {
                multipoints += 1;
                for (index, part) in parts.iter().enumerate() {
                    let id = match index {
                        0 => feature.id.clone(),
                        index => format!("{}:{}", feature.id, index + 1),
                    };
                    points.push(FilePoint {
                        id,
                        lon: part[0],
                        lat: part[1],
                        properties: feature.properties.clone(),
                    });
                }
                continue;
            }
            Geometry::Points(_) => {}
            Geometry::Line(_) => lines += 1,
            Geometry::Polygons(_) => polygons += 1,
        }
        let Some([lon, lat]) = feature.geometry.representative_point() else {
            empty += 1;
            continue;
        };
        points.push(FilePoint {
            id: feature.id,
            lon,
            lat,
            properties: feature.properties,
        });
    }
    if polygons > 0 {
        warnings.push(format!(
            "{polygons} {} reduced to {}",
            plural(polygons, "polygon was", "polygons were"),
            plural(polygons, "its centroid", "their centroids")
        ));
    }
    if lines > 0 {
        warnings.push(format!(
            "{lines} {} reduced to the mean of {} vertices",
            plural(lines, "line was", "lines were"),
            plural(lines, "its", "their")
        ));
    }
    if multipoints > 0 {
        warnings.push(format!(
            "{multipoints} {} one point for each part",
            plural(multipoints, "multipoint gave", "multipoints gave")
        ));
    }
    if empty > 0 {
        warnings.push(format!(
            "{empty} {} an empty geometry and {} skipped",
            plural(empty, "feature has", "features have"),
            plural(empty, "was", "were")
        ));
    }
    warn_repeated_ids(points.iter().map(|point| point.id.as_str()), &mut warnings);
    (points, warnings)
}

fn plural<'a>(count: usize, one: &'a str, many: &'a str) -> &'a str {
    if count == 1 { one } else { many }
}

fn warn_repeated_ids<'a>(ids: impl Iterator<Item = &'a str>, warnings: &mut Vec<String>) {
    let mut seen = FxHashSet::default();
    let mut repeated = 0usize;
    let mut example = None;
    for id in ids {
        if !seen.insert(id) {
            repeated += 1;
            example.get_or_insert(id);
        }
    }
    if let Some(example) = example {
        warnings.push(format!(
            "{repeated} {} an id that an earlier one has (for example '{example}'); \
             name an attribute with unique values as the id column",
            plural(repeated, "feature has", "features have")
        ));
    }
}
