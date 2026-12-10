//! File access for tools, confined to the workspace.
//!
//! A tool reads a file only when its real path (symbolic links resolved) is
//! under the workspace root or under a directory that the operator allowed
//! with `--import-dir`.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::input::{Point, parse_point};
use crate::server::Inner;
use crate::tools::ToolError;

/// Largest point file a tool reads.
const MAX_POINT_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// Largest JSON file a tool passes to the REST API.
const MAX_JSON_FILE_BYTES: u64 = 128 * 1024 * 1024;

/// Resolves `raw` to an existing file that the server may read.
pub(crate) fn resolve_readable(server: &Inner, raw: &str) -> Result<PathBuf, ToolError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(ToolError::new("The file path is empty."));
    }
    let candidate = if Path::new(raw).is_absolute() {
        PathBuf::from(raw)
    } else {
        server.paths.root.join(raw)
    };
    let canonical = candidate.canonicalize().map_err(|_| {
        ToolError::new(format!(
            "File `{raw}` was not found. Relative paths start at the workspace root `{}`.",
            server.paths.root.display()
        ))
    })?;
    let mut roots = vec![server.paths.root.clone()];
    roots.extend(server.config.import_dirs.iter().cloned());
    let allowed = roots
        .iter()
        .filter_map(|root| root.canonicalize().ok())
        .any(|root| canonical.starts_with(&root));
    if !allowed {
        return Err(ToolError::new(format!(
            "File `{raw}` is outside the workspace. The server reads files only under the \
             workspace root `{}`{}. Copy the file there, or ask the operator to allow its \
             directory with `--import-dir`.",
            server.paths.root.display(),
            if server.config.import_dirs.is_empty() {
                String::new()
            } else {
                format!(
                    " and under {}",
                    server
                        .config
                        .import_dirs
                        .iter()
                        .map(|dir| format!("`{}`", dir.display()))
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            }
        )));
    }
    if !canonical.is_file() {
        return Err(ToolError::new(format!("`{raw}` is not a file.")));
    }
    Ok(canonical)
}

/// Reads a JSON file that the server may read.
pub(crate) fn read_json(server: &Inner, raw: &str) -> Result<Value, ToolError> {
    let path = resolve_readable(server, raw)?;
    let size = fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    if size > MAX_JSON_FILE_BYTES {
        return Err(ToolError::new(format!(
            "`{raw}` has {size} bytes; a JSON file can have at most {MAX_JSON_FILE_BYTES}."
        )));
    }
    let bytes =
        fs::read(&path).map_err(|e| ToolError::new(format!("`{raw}` cannot be read: {e}")))?;
    serde_json::from_slice(&bytes)
        .map_err(|error| ToolError::new(format!("`{raw}` is not valid JSON: {error}")))
}

/// Reads points from a GeoJSON, JSON or CSV file.
///
/// - GeoJSON: a `FeatureCollection` of `Point` features. The id is the
///   feature `id`, or the property `id` or `name`. The property `weight`
///   is the weight.
/// - JSON: an array of points in any of the forms a tool accepts.
/// - CSV: a header row with `lon` and `lat` columns (also `x`/`y`,
///   `lng`, `longitude`/`latitude`), an optional `id` or `name` column and
///   an optional `weight` column.
pub(crate) fn read_points(
    server: &Inner,
    raw: &str,
    prefix: &str,
    max_points: usize,
) -> Result<Vec<Point>, ToolError> {
    let path = resolve_readable(server, raw)?;
    let size = fs::metadata(&path).map(|meta| meta.len()).unwrap_or(0);
    if size > MAX_POINT_FILE_BYTES {
        return Err(ToolError::new(format!(
            "`{raw}` has {size} bytes; point files can have at most {MAX_POINT_FILE_BYTES}."
        )));
    }
    let text = fs::read_to_string(&path)
        .map_err(|error| ToolError::new(format!("`{raw}` cannot be read as text: {error}")))?;
    let is_csv = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("csv"));
    let points = if is_csv {
        parse_csv(&text, prefix, raw)?
    } else {
        let value: Value = serde_json::from_str(&text).map_err(|error| {
            ToolError::new(format!(
                "`{raw}` is not valid JSON ({error}). Point files are GeoJSON, a JSON array of \
                 points, or CSV with `lon` and `lat` columns."
            ))
        })?;
        parse_json(&value, prefix, raw)?
    };
    if points.is_empty() {
        return Err(ToolError::new(format!("`{raw}` contains no points.")));
    }
    if points.len() > max_points {
        return Err(ToolError::new(format!(
            "`{raw}` has {} points; this tool accepts at most {max_points}. Split the file or \
             sample it.",
            points.len()
        )));
    }
    Ok(points)
}

fn parse_json(value: &Value, prefix: &str, raw: &str) -> Result<Vec<Point>, ToolError> {
    let mut points = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut push = |mut point: Point, index: usize| {
        if !seen.insert(point.id.clone()) {
            point.id = format!("{}_{}", point.id, index + 1);
            seen.insert(point.id.clone());
        }
        points.push(point);
    };
    if let Some(features) = value["features"].as_array() {
        for (index, feature) in features.iter().enumerate() {
            let geometry = &feature["geometry"];
            if geometry["type"] != "Point" {
                continue;
            }
            let default_id = format!("{prefix}{}", index + 1);
            let mut point =
                parse_point(&geometry["coordinates"], &default_id, raw).or_else(|_| {
                    // GeoJSON positions may carry an elevation.
                    let coordinates = &geometry["coordinates"];
                    parse_point(
                        &serde_json::json!([coordinates[0], coordinates[1]]),
                        &default_id,
                        raw,
                    )
                })?;
            let id = [
                &feature["id"],
                &feature["properties"]["id"],
                &feature["properties"]["name"],
            ]
            .into_iter()
            .find_map(|candidate| match candidate {
                Value::String(text) if !text.is_empty() => Some(text.clone()),
                Value::Number(number) => Some(number.to_string()),
                _ => None,
            });
            if let Some(id) = id {
                point.id = id;
            }
            point.weight = feature["properties"]["weight"].as_f64();
            push(point, index);
        }
    } else if let Some(items) = value.as_array() {
        for (index, item) in items.iter().enumerate() {
            let point = parse_point(item, &format!("{prefix}{}", index + 1), raw)?;
            push(point, index);
        }
    } else {
        return Err(ToolError::new(format!(
            "`{raw}` is neither a GeoJSON FeatureCollection nor a JSON array of points."
        )));
    }
    Ok(points)
}

fn split_csv_line(line: &str) -> Vec<String> {
    let mut fields = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                field.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' | ';' | '\t' if !quoted => fields.push(std::mem::take(&mut field)),
            other => field.push(other),
        }
    }
    fields.push(field);
    fields
        .into_iter()
        .map(|field| field.trim().to_string())
        .collect()
}

fn parse_csv(text: &str, prefix: &str, raw: &str) -> Result<Vec<Point>, ToolError> {
    let mut lines = text.lines().filter(|line| !line.trim().is_empty());
    let header = lines
        .next()
        .map(split_csv_line)
        .unwrap_or_default()
        .into_iter()
        .map(|name| name.to_ascii_lowercase())
        .collect::<Vec<_>>();
    let find = |names: &[&str]| {
        header
            .iter()
            .position(|column| names.contains(&column.as_str()))
    };
    let (Some(lon), Some(lat)) = (
        find(&["lon", "lng", "long", "longitude", "x"]),
        find(&["lat", "latitude", "y"]),
    ) else {
        return Err(ToolError::new(format!(
            "`{raw}` needs a header row with `lon` and `lat` columns; found: {}.",
            header.join(", ")
        )));
    };
    let id = find(&["id", "name", "point_id"]);
    let weight = find(&["weight", "population", "demand"]);
    let mut points = Vec::new();
    for (index, line) in lines.enumerate() {
        let fields = split_csv_line(line);
        let parse = |column: usize| {
            fields
                .get(column)
                .and_then(|field| field.parse::<f64>().ok())
        };
        let (Some(lon), Some(lat)) = (parse(lon), parse(lat)) else {
            return Err(ToolError::new(format!(
                "`{raw}` row {}: `lon` and `lat` must be numbers.",
                index + 2
            )));
        };
        let point_id = id
            .and_then(|column| fields.get(column))
            .filter(|field| !field.is_empty())
            .cloned()
            .unwrap_or_else(|| format!("{prefix}{}", index + 1));
        let mut point = parse_point(
            &serde_json::json!({"lon": lon, "lat": lat, "id": point_id}),
            "",
            raw,
        )?;
        point.weight = weight.and_then(parse);
        points.push(point);
    }
    Ok(points)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{parse_csv, parse_json};

    #[test]
    fn reads_geojson_and_csv_points() {
        let geojson = json!({"type": "FeatureCollection", "features": [
            {"type": "Feature", "id": 7, "geometry": {"type": "Point", "coordinates": [6.5, 53.2, 3.0]}, "properties": {}},
            {"type": "Feature", "geometry": {"type": "Point", "coordinates": [6.6, 53.3]}, "properties": {"name": "depot"}},
            {"type": "Feature", "geometry": {"type": "LineString", "coordinates": []}, "properties": {}}
        ]});
        let points = parse_json(&geojson, "d", "file").unwrap();
        assert_eq!(points.len(), 2);
        assert_eq!(
            (points[0].id.as_str(), points[1].id.as_str()),
            ("7", "depot")
        );
        let csv = "name,Longitude,latitude\n\"north, depot\",6.5,53.2\n,6.6,53.3\n";
        let points = parse_csv(csv, "d", "file").unwrap();
        assert_eq!(points[0].id, "north, depot");
        assert_eq!(points[1].id, "d2");
        assert!(parse_csv("a,b\n1,2\n", "d", "file").is_err());
    }
}
