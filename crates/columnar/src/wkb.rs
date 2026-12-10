//! Geometry encodings of the tables: little-endian ISO WKB written from
//! route coordinates and GeoJSON geometries, and polyline decoding.

use anyhow::{Context, Result, bail};
use serde_json::Value;

const WKB_POINT: u32 = 1;
const WKB_LINESTRING: u32 = 2;
const WKB_POLYGON: u32 = 3;
const WKB_MULTIPOINT: u32 = 4;
const WKB_MULTILINESTRING: u32 = 5;
const WKB_MULTIPOLYGON: u32 = 6;
/// ISO WKB adds 1000 to the type code of a geometry with Z.
const WKB_Z: u32 = 1000;

fn header(out: &mut Vec<u8>, kind: u32, dimensions: usize) {
    out.push(1);
    let code = if dimensions == 3 { kind + WKB_Z } else { kind };
    out.extend_from_slice(&code.to_le_bytes());
}

fn count(out: &mut Vec<u8>, count: usize) {
    out.extend_from_slice(&(count as u32).to_le_bytes());
}

/// A WKB LineString of `[lon, lat]` points.
pub fn linestring_wkb(points: &[[f64; 2]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + points.len() * 16);
    header(&mut out, WKB_LINESTRING, 2);
    count(&mut out, points.len());
    for point in points {
        out.extend_from_slice(&point[0].to_le_bytes());
        out.extend_from_slice(&point[1].to_le_bytes());
    }
    out
}

/// A WKB LineString Z of `[lon, lat, z]` points.
pub fn linestring_z_wkb(points: &[[f64; 3]]) -> Vec<u8> {
    let mut out = Vec::with_capacity(9 + points.len() * 24);
    header(&mut out, WKB_LINESTRING, 3);
    count(&mut out, points.len());
    for point in points {
        for value in point {
            out.extend_from_slice(&value.to_le_bytes());
        }
    }
    out
}

/// Decodes an encoded polyline (latitude first) into `[lon, lat]` points.
pub fn decode_polyline(encoded: &str, precision: u32) -> Result<Vec<[f64; 2]>> {
    let scale = 10_f64.powi(precision as i32);
    let bytes = encoded.as_bytes();
    let mut position = 0;
    let mut current = [0_i64; 2];
    let mut points = Vec::with_capacity(bytes.len() / 4);
    let next = |position: &mut usize| -> Result<i64> {
        let (mut value, mut shift) = (0_i64, 0_u32);
        loop {
            let byte = *bytes
                .get(*position)
                .context("encoded polyline ends inside a value")?;
            *position += 1;
            if !(63..=126).contains(&byte) || shift > 60 {
                bail!("invalid encoded polyline");
            }
            let chunk = i64::from(byte - 63);
            value |= (chunk & 0x1f) << shift;
            shift += 5;
            if chunk < 0x20 {
                break;
            }
        }
        Ok(if value & 1 == 1 {
            !(value >> 1)
        } else {
            value >> 1
        })
    };
    while position < bytes.len() {
        current[0] += next(&mut position)?;
        current[1] += next(&mut position)?;
        points.push([current[1] as f64 / scale, current[0] as f64 / scale]);
    }
    Ok(points)
}

fn position_dimensions(value: &Value) -> Result<usize> {
    match value.as_array().map(Vec::len) {
        Some(2) => Ok(2),
        Some(3) => Ok(3),
        _ => bail!("GeoJSON position must have 2 or 3 numbers"),
    }
}

fn first_position(value: &Value) -> Option<&Value> {
    let items = value.as_array()?;
    match items.first()? {
        Value::Number(_) => Some(value),
        first => first_position(first),
    }
}

fn position(out: &mut Vec<u8>, value: &Value, dimensions: usize) -> Result<()> {
    let items = value
        .as_array()
        .context("GeoJSON position must be an array")?;
    if items.len() < dimensions {
        bail!("GeoJSON positions of one geometry must have the same dimension");
    }
    for item in &items[..dimensions] {
        let number = item
            .as_f64()
            .context("GeoJSON coordinate must be a number")?;
        out.extend_from_slice(&number.to_le_bytes());
    }
    Ok(())
}

fn positions(out: &mut Vec<u8>, value: &Value, dimensions: usize) -> Result<()> {
    let items = value
        .as_array()
        .context("GeoJSON coordinates must be an array")?;
    count(out, items.len());
    for item in items {
        position(out, item, dimensions)?;
    }
    Ok(())
}

fn rings(out: &mut Vec<u8>, value: &Value, dimensions: usize) -> Result<()> {
    let items = value
        .as_array()
        .context("GeoJSON polygon coordinates must be an array of rings")?;
    count(out, items.len());
    for ring in items {
        positions(out, ring, dimensions)?;
    }
    Ok(())
}

/// WKB of a GeoJSON geometry object (Point, LineString, Polygon and their
/// Multi forms). Positions with three numbers give a Z geometry.
pub fn geojson_geometry_wkb(geometry: &Value) -> Result<Vec<u8>> {
    let kind = geometry
        .get("type")
        .and_then(Value::as_str)
        .context("GeoJSON geometry has no type")?;
    let coordinates = geometry
        .get("coordinates")
        .context("GeoJSON geometry has no coordinates")?;
    let dimensions = match first_position(coordinates) {
        Some(first) => position_dimensions(first)?,
        None => 2,
    };
    let mut out = Vec::new();
    let parts = |out: &mut Vec<u8>,
                 code: u32,
                 part_code: u32,
                 write: &dyn Fn(&mut Vec<u8>, &Value, usize) -> Result<()>|
     -> Result<()> {
        header(out, code, dimensions);
        let items = coordinates
            .as_array()
            .context("GeoJSON coordinates must be an array")?;
        count(out, items.len());
        for item in items {
            header(out, part_code, dimensions);
            write(out, item, dimensions)?;
        }
        Ok(())
    };
    match kind {
        "Point" => {
            header(&mut out, WKB_POINT, dimensions);
            position(&mut out, coordinates, dimensions)?;
        }
        "LineString" => {
            header(&mut out, WKB_LINESTRING, dimensions);
            positions(&mut out, coordinates, dimensions)?;
        }
        "Polygon" => {
            header(&mut out, WKB_POLYGON, dimensions);
            rings(&mut out, coordinates, dimensions)?;
        }
        "MultiPoint" => parts(&mut out, WKB_MULTIPOINT, WKB_POINT, &position)?,
        "MultiLineString" => parts(&mut out, WKB_MULTILINESTRING, WKB_LINESTRING, &positions)?,
        "MultiPolygon" => parts(&mut out, WKB_MULTIPOLYGON, WKB_POLYGON, &rings)?,
        other => bail!("GeoJSON geometry type {other:?} has no WKB form here"),
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn polyline_round_trips_through_the_engine_encoder() {
        let points = [[6.566502, 53.219383], [6.5, 53.2], [-0.000001, -89.999999]];
        for precision in [5, 6] {
            let encoded = netweevil_query::encode_polyline(points, precision);
            let decoded = decode_polyline(&encoded, precision).unwrap();
            assert_eq!(decoded.len(), points.len());
            let tolerance = 0.51 * 10_f64.powi(-(precision as i32));
            for (decoded, point) in decoded.iter().zip(points) {
                assert!((decoded[0] - point[0]).abs() <= tolerance);
                assert!((decoded[1] - point[1]).abs() <= tolerance);
            }
        }
        assert!(decode_polyline("_", 6).is_err());
        assert!(decode_polyline("\u{7f}", 6).is_err());
    }

    #[test]
    fn linestring_wkb_layout() {
        let wkb = linestring_wkb(&[[1.0, 2.0], [3.0, 4.0]]);
        assert_eq!(wkb.len(), 1 + 4 + 4 + 32);
        assert_eq!(&wkb[..9], &[1, 2, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(f64::from_le_bytes(wkb[33..41].try_into().unwrap()), 4.0);
        let z = linestring_z_wkb(&[[1.0, 2.0, 3.0]]);
        assert_eq!(u32::from_le_bytes(z[1..5].try_into().unwrap()), 1002);
        assert_eq!(z.len(), 9 + 24);
    }

    #[test]
    fn geojson_geometries_become_wkb() {
        let polygon = json!({"type": "Polygon", "coordinates": [
            [[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0]]
        ]});
        let wkb = geojson_geometry_wkb(&polygon).unwrap();
        assert_eq!(&wkb[..5], &[1, 3, 0, 0, 0]);
        assert_eq!(wkb.len(), 5 + 4 + 4 + 4 * 16);

        let multi = json!({"type": "MultiPolygon", "coordinates": [
            [[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 0.0]]],
            [[[2.0, 2.0], [3.0, 2.0], [3.0, 3.0], [2.0, 2.0]]]
        ]});
        let wkb = geojson_geometry_wkb(&multi).unwrap();
        assert_eq!(&wkb[..9], &[1, 6, 0, 0, 0, 2, 0, 0, 0]);
        assert_eq!(wkb.len(), 9 + 2 * (5 + 4 + 4 + 4 * 16));

        let line = json!({"type": "MultiLineString", "coordinates": [
            [[0.0, 0.0, 5.0], [1.0, 0.0, 6.0]]
        ]});
        let wkb = geojson_geometry_wkb(&line).unwrap();
        assert_eq!(u32::from_le_bytes(wkb[1..5].try_into().unwrap()), 1005);
        assert_eq!(u32::from_le_bytes(wkb[10..14].try_into().unwrap()), 1002);

        assert!(geojson_geometry_wkb(&json!({"type": "GeometryCollection"})).is_err());
    }
}
