//! Readers for custom point and polygon data: GeoJSON, CSV (longitude and
//! latitude columns or a WKT column), GeoPackage and GeoParquet. Projected
//! sources are transformed to WGS84.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use arrow_array::{Array, cast::AsArray};
use arrow_schema::DataType;
use netweevil_core::RasterCrs;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use proj4rs::Proj;
use serde_json::{Map, Value};

use crate::geometry::{Polygon, Ring, polygons_from_rings};
use crate::{Feature, Geometry};

/// Options of [`read_features`].
#[derive(Debug, Clone, Default)]
pub struct ReadOptions {
    /// CRS of the coordinates, as `EPSG:<code>` or a `+proj=` definition.
    /// GeoPackage layers default to the CRS they declare, everything else
    /// to WGS84.
    pub crs: Option<String>,
    /// GeoPackage table; required when a file has more than one.
    pub table: Option<String>,
    /// Property used as the feature id.
    pub id_column: Option<String>,
    /// CSV longitude and latitude columns; detected when absent.
    pub lon_column: Option<String>,
    pub lat_column: Option<String>,
    /// CSV column with WKT geometry; detected when absent.
    pub wkt_column: Option<String>,
}

/// The file formats [`read_features`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFormat {
    GeoJson,
    Csv,
    GeoPackage,
    GeoParquet,
}

impl SourceFormat {
    /// The name of the format in reports and answers.
    pub fn name(self) -> &'static str {
        match self {
            Self::GeoJson => "geojson",
            Self::Csv => "csv",
            Self::GeoPackage => "geopackage",
            Self::GeoParquet => "geoparquet",
        }
    }

    pub fn detect(path: &Path) -> Result<Self> {
        if path.is_dir() {
            return Ok(Self::GeoParquet);
        }
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        Ok(match extension.as_str() {
            "geojson" | "json" => Self::GeoJson,
            "csv" | "tsv" | "txt" => Self::Csv,
            "gpkg" => Self::GeoPackage,
            "parquet" | "geoparquet" => Self::GeoParquet,
            "shp" | "fgb" | "kml" | "gml" => bail!(
                "{}: .{extension} files are not read directly; convert them with \
                 `ogr2ogr -f GPKG out.gpkg {}` or to GeoJSON",
                path.display(),
                path.display()
            ),
            _ => bail!(
                "{}: unknown format; use .geojson, .csv, .gpkg or .parquet",
                path.display()
            ),
        })
    }
}

/// Reads the features of a point or polygon file, in WGS84.
pub fn read_features(path: &Path, options: &ReadOptions) -> Result<Vec<Feature>> {
    let format = SourceFormat::detect(path)?;
    let read = || -> Result<(Vec<Feature>, Option<String>)> {
        Ok(match format {
            SourceFormat::GeoJson => {
                let text = std::fs::read_to_string(path)?;
                let document: Value = serde_json::from_str(&text).context("parsing GeoJSON")?;
                (geojson_features(&document, options)?, None)
            }
            SourceFormat::Csv => (
                csv_features(&std::fs::read_to_string(path)?, options)?,
                None,
            ),
            SourceFormat::GeoPackage => geopackage_features(path, options)?,
            SourceFormat::GeoParquet => (geoparquet_features(path, options)?, None),
        })
    };
    let (mut features, declared_crs) =
        read().with_context(|| format!("reading {}", path.display()))?;
    let crs = match (&options.crs, declared_crs) {
        (Some(crs), _) => Some(crs.clone()),
        (None, declared) => declared,
    };
    if let Some(crs) = crs {
        reproject(&mut features, &crs).with_context(|| format!("{}", path.display()))?;
    }
    validate_coordinates(&features).with_context(|| format!("{}", path.display()))?;
    Ok(features)
}

fn validate_coordinates(features: &[Feature]) -> Result<()> {
    for feature in features {
        let bad = feature
            .geometry
            .positions()
            .find(|point| !(point[0].abs() <= 180.0 && point[1].abs() <= 90.0));
        if let Some(point) = bad {
            bail!(
                "feature '{}' has the position {point:?}, which is not longitude and latitude; \
                 pass the CRS of the data (for example --crs EPSG:28992)",
                feature.id
            );
        }
    }
    Ok(())
}

// --- GeoJSON ------------------------------------------------------------------

/// Features of a GeoJSON `FeatureCollection`, `Feature` or bare geometry.
pub fn geojson_features(document: &Value, options: &ReadOptions) -> Result<Vec<Feature>> {
    let features = match document.get("type").and_then(Value::as_str) {
        Some("FeatureCollection") => document
            .get("features")
            .and_then(Value::as_array)
            .context("FeatureCollection without a features array")?
            .iter()
            .collect::<Vec<_>>(),
        Some("Feature") => vec![document],
        Some(_) => {
            return Ok(vec![Feature {
                id: "0".into(),
                geometry: geojson_geometry(document)?,
                properties: Map::new(),
            }]);
        }
        None => bail!("not a GeoJSON object: no 'type'"),
    };
    features
        .into_iter()
        .enumerate()
        .filter_map(|(index, feature)| {
            let properties = feature
                .get("properties")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let geometry = match feature.get("geometry") {
                None | Some(Value::Null) => return None,
                Some(geometry) => geometry,
            };
            let id = options
                .id_column
                .as_ref()
                .and_then(|column| properties.get(column))
                .or_else(|| feature.get("id"))
                .or_else(|| properties.get("id"))
                .and_then(value_text)
                .unwrap_or_else(|| index.to_string());
            Some(
                geojson_geometry(geometry)
                    .with_context(|| format!("feature {index}"))
                    .map(|geometry| Feature {
                        id,
                        geometry,
                        properties,
                    }),
            )
        })
        .collect()
}

fn value_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn position(value: &Value) -> Result<[f64; 2]> {
    let lon = value.get(0).and_then(Value::as_f64);
    let lat = value.get(1).and_then(Value::as_f64);
    lon.zip(lat)
        .map(|(lon, lat)| [lon, lat])
        .context("a position must be [lon, lat]")
}

fn positions(value: &Value) -> Result<Vec<[f64; 2]>> {
    value
        .as_array()
        .context("expected an array of positions")?
        .iter()
        .map(position)
        .collect()
}

fn polygon_rings(value: &Value) -> Result<Polygon> {
    let rings = value
        .as_array()
        .context("polygon coordinates must be an array of rings")?
        .iter()
        .map(positions)
        .collect::<Result<Vec<_>>>()?;
    let mut rings = rings.into_iter();
    let exterior = rings.next().context("polygon without rings")?;
    Ok(Polygon::new(exterior, rings.collect()))
}

pub(crate) fn geojson_geometry(geometry: &Value) -> Result<Geometry> {
    let coordinates = || {
        geometry
            .get("coordinates")
            .context("geometry has no coordinates")
    };
    Ok(match geometry.get("type").and_then(Value::as_str) {
        Some("Point") => Geometry::Points(vec![position(coordinates()?)?]),
        Some("MultiPoint") => Geometry::Points(positions(coordinates()?)?),
        Some("LineString") => Geometry::Line(positions(coordinates()?)?),
        Some("MultiLineString") => Geometry::Line(
            coordinates()?
                .as_array()
                .context("MultiLineString coordinates must be an array")?
                .iter()
                .map(positions)
                .collect::<Result<Vec<_>>>()?
                .concat(),
        ),
        Some("Polygon") => Geometry::Polygons(vec![polygon_rings(coordinates()?)?]),
        Some("MultiPolygon") => Geometry::Polygons(
            coordinates()?
                .as_array()
                .context("MultiPolygon coordinates must be an array")?
                .iter()
                .map(polygon_rings)
                .collect::<Result<Vec<_>>>()?,
        ),
        Some("GeometryCollection") => {
            let parts = geometry
                .get("geometries")
                .and_then(Value::as_array)
                .context("GeometryCollection without geometries")?
                .iter()
                .map(geojson_geometry)
                .collect::<Result<Vec<_>>>()?;
            Geometry::merge(parts)
        }
        other => bail!("unsupported geometry type {other:?}"),
    })
}

// --- CSV ----------------------------------------------------------------------

const LON_NAMES: &[&str] = &["lon", "lng", "long", "longitude", "x"];
const LAT_NAMES: &[&str] = &["lat", "latitude", "y"];
const WKT_NAMES: &[&str] = &["wkt", "geometry", "geom", "the_geom", "wkt_geom"];

/// Features of a CSV with longitude and latitude columns or a WKT column.
/// The delimiter is `,`, or `;` or a tab when the header has no comma.
pub fn csv_features(text: &str, options: &ReadOptions) -> Result<Vec<Feature>> {
    let header = text.lines().next().unwrap_or("");
    let delimiter = if header.contains(',') {
        b','
    } else if header.contains(';') {
        b';'
    } else if header.contains('\t') {
        b'\t'
    } else {
        b','
    };
    let mut reader = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .from_reader(text.as_bytes());
    let headers = reader
        .headers()?
        .iter()
        .map(|header| header.trim().trim_start_matches('\u{feff}').to_string())
        .collect::<Vec<_>>();
    let find = |explicit: &Option<String>, names: &[&str], what: &str| -> Result<Option<usize>> {
        match explicit {
            Some(name) => headers
                .iter()
                .position(|header| header == name)
                .map(Some)
                .with_context(|| format!("CSV has no {what} column '{name}'")),
            None => Ok(headers
                .iter()
                .position(|header| names.contains(&header.to_ascii_lowercase().as_str()))),
        }
    };
    let wkt = find(&options.wkt_column, WKT_NAMES, "WKT")?;
    let lon = find(&options.lon_column, LON_NAMES, "longitude")?;
    let lat = find(&options.lat_column, LAT_NAMES, "latitude")?;
    let locate = match (options.wkt_column.is_some(), wkt, lon, lat) {
        (false, _, Some(lon), Some(lat)) => Locate::LonLat(lon, lat),
        (_, Some(wkt), _, _) => Locate::Wkt(wkt),
        _ => bail!(
            "CSV needs longitude and latitude columns ({} / {}) or a WKT column ({}); found {}",
            LON_NAMES.join(", "),
            LAT_NAMES.join(", "),
            WKT_NAMES.join(", "),
            headers.join(", ")
        ),
    };
    let id_index = match &options.id_column {
        Some(name) => Some(
            headers
                .iter()
                .position(|header| header == name)
                .with_context(|| format!("CSV has no id column '{name}'"))?,
        ),
        None => headers.iter().position(|header| header == "id"),
    };
    let mut features = Vec::new();
    for (row, record) in reader.records().enumerate() {
        let line = row + 2;
        let record = record.with_context(|| format!("CSV line {line}"))?;
        let field = |index: usize| record.get(index).unwrap_or("").trim();
        let geometry = match locate {
            Locate::LonLat(lon, lat) => {
                let parse = |index: usize, name: &str| {
                    let raw = field(index).replace(',', ".");
                    raw.parse::<f64>().with_context(|| {
                        format!("CSV line {line}: {name} '{}' is not a number", field(index))
                    })
                };
                Geometry::Points(vec![[parse(lon, "longitude")?, parse(lat, "latitude")?]])
            }
            Locate::Wkt(column) => {
                parse_wkt(field(column)).with_context(|| format!("CSV line {line}"))?
            }
        };
        let mut properties = Map::new();
        for (index, header) in headers.iter().enumerate() {
            let skip = match locate {
                Locate::LonLat(lon, lat) => index == lon || index == lat,
                Locate::Wkt(column) => index == column,
            };
            if !skip {
                properties.insert(header.clone(), Value::String(field(index).to_string()));
            }
        }
        features.push(Feature {
            id: id_index
                .map(|index| field(index).to_string())
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| row.to_string()),
            geometry,
            properties,
        });
    }
    Ok(features)
}

#[derive(Clone, Copy)]
enum Locate {
    LonLat(usize, usize),
    Wkt(usize),
}

// --- WKT ----------------------------------------------------------------------

/// Parses WKT `POINT`, `LINESTRING`, `POLYGON` and their `MULTI` forms,
/// with optional `Z`/`M` dimensions and an `SRID=n;` prefix.
pub fn parse_wkt(text: &str) -> Result<Geometry> {
    let text = text.trim();
    let text = match text.split_once(';') {
        Some((prefix, rest)) if prefix.trim().to_ascii_uppercase().starts_with("SRID=") => rest,
        _ => text,
    };
    let mut parser = WktParser {
        bytes: text.as_bytes(),
        position: 0,
    };
    let geometry = parser.geometry()?;
    parser.skip_space();
    if parser.position != parser.bytes.len() {
        bail!(
            "unexpected text after the WKT geometry: '{}'",
            &text[parser.position..]
        );
    }
    Ok(geometry)
}

struct WktParser<'a> {
    bytes: &'a [u8],
    position: usize,
}

/// Nested coordinate lists of a WKT geometry.
enum WktNode {
    Position([f64; 2]),
    List(Vec<WktNode>),
}

impl WktParser<'_> {
    fn skip_space(&mut self) {
        while self
            .bytes
            .get(self.position)
            .is_some_and(u8::is_ascii_whitespace)
        {
            self.position += 1;
        }
    }

    fn word(&mut self) -> String {
        self.skip_space();
        let start = self.position;
        while self
            .bytes
            .get(self.position)
            .is_some_and(u8::is_ascii_alphabetic)
        {
            self.position += 1;
        }
        String::from_utf8_lossy(&self.bytes[start..self.position]).to_ascii_uppercase()
    }

    fn peek(&mut self) -> Option<u8> {
        self.skip_space();
        self.bytes.get(self.position).copied()
    }

    fn expect(&mut self, byte: u8) -> Result<()> {
        if self.peek() != Some(byte) {
            bail!(
                "invalid WKT: expected '{}' at character {}",
                byte as char,
                self.position + 1
            );
        }
        self.position += 1;
        Ok(())
    }

    fn number(&mut self) -> Result<f64> {
        self.skip_space();
        let start = self.position;
        while self
            .bytes
            .get(self.position)
            .is_some_and(|byte| byte.is_ascii_digit() || b"+-.eE".contains(byte))
        {
            self.position += 1;
        }
        let text = std::str::from_utf8(&self.bytes[start..self.position]).unwrap_or("");
        text.parse::<f64>()
            .with_context(|| format!("invalid WKT number at character {}", start + 1))
    }

    fn node(&mut self) -> Result<WktNode> {
        if self.peek() == Some(b'(') {
            self.position += 1;
            let mut items = vec![self.node()?];
            while self.peek() == Some(b',') {
                self.position += 1;
                items.push(self.node()?);
            }
            self.expect(b')')?;
            return Ok(WktNode::List(items));
        }
        let x = self.number()?;
        let y = self.number()?;
        // Z and M values are dropped.
        while matches!(self.peek(), Some(byte) if byte.is_ascii_digit() || byte == b'-' || byte == b'+' || byte == b'.')
        {
            self.number()?;
        }
        Ok(WktNode::Position([x, y]))
    }

    fn geometry(&mut self) -> Result<Geometry> {
        let kind = self.word();
        if kind.is_empty() {
            bail!("invalid WKT: expected a geometry type");
        }
        let mut dimension = self.word();
        if matches!(dimension.as_str(), "Z" | "M" | "ZM") {
            dimension = self.word();
        }
        if dimension == "EMPTY" {
            return Ok(match kind.as_str() {
                "POLYGON" | "MULTIPOLYGON" => Geometry::Polygons(Vec::new()),
                "LINESTRING" | "MULTILINESTRING" => Geometry::Line(Vec::new()),
                _ => Geometry::Points(Vec::new()),
            });
        }
        if !dimension.is_empty() {
            bail!("invalid WKT: unexpected '{dimension}'");
        }
        if kind == "GEOMETRYCOLLECTION" {
            self.expect(b'(')?;
            let mut parts = vec![self.geometry()?];
            while self.peek() == Some(b',') {
                self.position += 1;
                parts.push(self.geometry()?);
            }
            self.expect(b')')?;
            return Ok(Geometry::merge(parts));
        }
        let node = self.node()?;
        let flat = |node: WktNode| -> Result<Vec<[f64; 2]>> {
            match node {
                WktNode::Position(position) => Ok(vec![position]),
                WktNode::List(items) => items
                    .into_iter()
                    .map(|item| match item {
                        WktNode::Position(position) => Ok(position),
                        // MULTIPOINT ((1 2), (3 4))
                        WktNode::List(mut inner) if inner.len() == 1 => match inner.pop() {
                            Some(WktNode::Position(position)) => Ok(position),
                            _ => bail!("invalid WKT coordinates"),
                        },
                        WktNode::List(_) => bail!("invalid WKT coordinates"),
                    })
                    .collect(),
            }
        };
        let list = |node: WktNode| -> Result<Vec<WktNode>> {
            match node {
                WktNode::List(items) => Ok(items),
                WktNode::Position(_) => bail!("invalid WKT: expected a list"),
            }
        };
        let polygon = |node: WktNode| -> Result<Polygon> {
            let mut rings = list(node)?
                .into_iter()
                .map(flat)
                .collect::<Result<Vec<_>>>()?
                .into_iter();
            let exterior = rings.next().context("WKT polygon without rings")?;
            Ok(Polygon::new(exterior, rings.collect()))
        };
        Ok(match kind.as_str() {
            "POINT" | "MULTIPOINT" => Geometry::Points(flat(node)?),
            "LINESTRING" => Geometry::Line(flat(node)?),
            "MULTILINESTRING" => Geometry::Line(
                list(node)?
                    .into_iter()
                    .map(flat)
                    .collect::<Result<Vec<_>>>()?
                    .concat(),
            ),
            "POLYGON" => Geometry::Polygons(vec![polygon(node)?]),
            "MULTIPOLYGON" => Geometry::Polygons(
                list(node)?
                    .into_iter()
                    .map(polygon)
                    .collect::<Result<Vec<_>>>()?,
            ),
            other => bail!("unsupported WKT geometry type '{other}'"),
        })
    }
}

// --- WKB ----------------------------------------------------------------------

/// Parses a WKB or EWKB geometry; Z and M values are dropped.
pub fn parse_wkb(bytes: &[u8]) -> Result<Geometry> {
    let mut cursor = WkbCursor { bytes, position: 0 };
    let geometry = cursor.geometry()?;
    Ok(geometry)
}

/// Parses a GeoPackage geometry blob: the `GP` header, then WKB.
pub fn parse_geopackage_geometry(blob: &[u8]) -> Result<Geometry> {
    if blob.len() < 8 || &blob[..2] != b"GP" {
        bail!("invalid GeoPackage geometry header");
    }
    let flags = blob[3];
    let envelope = match (flags >> 1) & 0x07 {
        0 => 0,
        1 => 32,
        2 | 3 => 48,
        4 => 64,
        code => bail!("invalid GeoPackage envelope type {code}"),
    };
    if flags & 0x10 != 0 {
        return Ok(Geometry::Points(Vec::new()));
    }
    let start = 8 + envelope;
    if blob.len() < start {
        bail!("truncated GeoPackage geometry");
    }
    parse_wkb(&blob[start..])
}

struct WkbCursor<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl WkbCursor<'_> {
    fn take<const N: usize>(&mut self) -> Result<[u8; N]> {
        let end = self.position + N;
        let slice = self
            .bytes
            .get(self.position..end)
            .context("truncated WKB geometry")?;
        self.position = end;
        Ok(slice.try_into().expect("slice has N bytes"))
    }

    fn u32(&mut self, little: bool) -> Result<u32> {
        let bytes = self.take::<4>()?;
        Ok(if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    }

    fn f64(&mut self, little: bool) -> Result<f64> {
        let bytes = self.take::<8>()?;
        Ok(if little {
            f64::from_le_bytes(bytes)
        } else {
            f64::from_be_bytes(bytes)
        })
    }

    fn count(&mut self, little: bool, item_bytes: usize) -> Result<usize> {
        let count = self.u32(little)? as usize;
        if count.saturating_mul(item_bytes) > self.bytes.len() - self.position {
            bail!("truncated WKB geometry");
        }
        Ok(count)
    }

    fn positions(&mut self, little: bool, dimensions: usize) -> Result<Vec<[f64; 2]>> {
        let count = self.count(little, dimensions * 8)?;
        let mut points = Vec::with_capacity(count);
        for _ in 0..count {
            let x = self.f64(little)?;
            let y = self.f64(little)?;
            for _ in 2..dimensions {
                self.f64(little)?;
            }
            points.push([x, y]);
        }
        Ok(points)
    }

    fn polygon(&mut self, little: bool, dimensions: usize) -> Result<Option<Polygon>> {
        let rings = self.count(little, 4)?;
        let mut parsed = Vec::<Ring>::with_capacity(rings);
        for _ in 0..rings {
            parsed.push(self.positions(little, dimensions)?);
        }
        let mut parsed = parsed.into_iter();
        Ok(parsed
            .next()
            .map(|exterior| Polygon::new(exterior, parsed.collect())))
    }

    fn geometry(&mut self) -> Result<Geometry> {
        let little = match self.take::<1>()?[0] {
            0 => false,
            1 => true,
            other => bail!("invalid WKB byte order {other}"),
        };
        let raw = self.u32(little)?;
        if raw & 0x2000_0000 != 0 {
            self.u32(little)?;
        }
        let mut kind = raw & 0x0fff_ffff;
        let mut dimensions =
            2 + usize::from(raw & 0x8000_0000 != 0) + usize::from(raw & 0x4000_0000 != 0);
        if kind >= 1000 {
            dimensions = match kind / 1000 {
                1 | 2 => 3,
                _ => 4,
            };
            kind %= 1000;
        }
        Ok(match kind {
            1 => {
                let x = self.f64(little)?;
                let y = self.f64(little)?;
                for _ in 2..dimensions {
                    self.f64(little)?;
                }
                // An empty point is NaN, NaN.
                Geometry::Points(if x.is_nan() { Vec::new() } else { vec![[x, y]] })
            }
            2 => Geometry::Line(self.positions(little, dimensions)?),
            3 => Geometry::Polygons(self.polygon(little, dimensions)?.into_iter().collect()),
            4..=7 => {
                let count = self.count(little, 5)?;
                let mut parts = Vec::with_capacity(count);
                for _ in 0..count {
                    parts.push(self.geometry()?);
                }
                Geometry::merge(parts)
            }
            other => bail!("unsupported WKB geometry type {other}"),
        })
    }
}

// --- GeoPackage ---------------------------------------------------------------

fn geopackage_features(
    path: &Path,
    options: &ReadOptions,
) -> Result<(Vec<Feature>, Option<String>)> {
    use rusqlite::{Connection, OpenFlags, types::ValueRef};
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut statement = connection.prepare(
        "SELECT g.table_name, g.column_name, s.organization, s.organization_coordsys_id, s.definition
         FROM gpkg_geometry_columns g
         LEFT JOIN gpkg_spatial_ref_sys s ON s.srs_id = g.srs_id
         ORDER BY g.table_name",
    )?;
    let layers = statement
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, Option<String>>(2)?,
                row.get::<_, Option<i64>>(3)?,
                row.get::<_, Option<String>>(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()
        .context("reading gpkg_geometry_columns; is this a GeoPackage?")?;
    let names = layers
        .iter()
        .map(|layer| layer.0.as_str())
        .collect::<Vec<_>>()
        .join(", ");
    let (table, column, organization, code, _definition) = match &options.table {
        Some(table) => layers
            .iter()
            .find(|layer| &layer.0 == table)
            .with_context(|| format!("no feature table '{table}'; the tables are {names}"))?,
        None if layers.len() == 1 => &layers[0],
        None if layers.is_empty() => bail!("the GeoPackage has no feature tables"),
        None => {
            bail!(
                "the GeoPackage has several feature tables ({names}); name one as the table or layer"
            )
        }
    };
    let declared_crs = match (organization.as_deref(), code) {
        (Some(org), Some(code)) if org.eq_ignore_ascii_case("EPSG") && *code != 4326 => {
            Some(format!("EPSG:{code}"))
        }
        // Undefined Cartesian and geographic systems (-1, 0) and WGS84.
        _ => None,
    };
    let quote = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
    let mut statement = connection.prepare(&format!("SELECT * FROM {}", quote(table)))?;
    let columns = statement
        .column_names()
        .iter()
        .map(|name| name.to_string())
        .collect::<Vec<_>>();
    let geometry_index = columns
        .iter()
        .position(|name| name == column)
        .with_context(|| format!("table '{table}' has no geometry column '{column}'"))?;
    let mut rows = statement.query([])?;
    let mut features = Vec::new();
    let mut row_number = 0;
    while let Some(row) = rows.next()? {
        row_number += 1;
        let mut properties = Map::new();
        let mut geometry = None;
        for (index, name) in columns.iter().enumerate() {
            let value = row.get_ref(index)?;
            if index == geometry_index {
                if let ValueRef::Blob(blob) = value {
                    geometry = Some(
                        parse_geopackage_geometry(blob)
                            .with_context(|| format!("table '{table}' row {row_number}"))?,
                    );
                }
                continue;
            }
            let value = match value {
                ValueRef::Null => Value::Null,
                ValueRef::Integer(value) => Value::from(value),
                ValueRef::Real(value) => serde_json::Number::from_f64(value)
                    .map(Value::Number)
                    .unwrap_or(Value::Null),
                ValueRef::Text(text) => Value::String(String::from_utf8_lossy(text).into_owned()),
                ValueRef::Blob(_) => continue,
            };
            properties.insert(name.clone(), value);
        }
        let Some(geometry) = geometry else {
            continue;
        };
        let id = options
            .id_column
            .as_ref()
            .and_then(|column| properties.get(column))
            .or_else(|| properties.get("fid"))
            .or_else(|| properties.get("id"))
            .and_then(value_text)
            .unwrap_or_else(|| row_number.to_string());
        features.push(Feature {
            id,
            geometry,
            properties,
        });
    }
    Ok((features, declared_crs))
}

// --- GeoParquet ---------------------------------------------------------------

/// Parquet files of a path: the file itself, or every `.parquet` file under
/// a directory.
pub(crate) fn parquet_files(path: &Path) -> Result<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    let mut files = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir)
            .with_context(|| format!("reading directory {}", dir.display()))?
        {
            let path = entry?.path();
            if path.is_dir() {
                stack.push(path);
            } else if path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("parquet") || ext.eq_ignore_ascii_case("geoparquet")
                })
            {
                files.push(path);
            }
        }
    }
    files.sort();
    if files.is_empty() {
        bail!("no parquet files under {}", path.display());
    }
    Ok(files)
}

/// One GeoParquet row: its WKB geometry and its other columns as JSON,
/// with struct columns flattened to dotted keys (`names.primary`).
pub(crate) fn geoparquet_rows(
    path: &Path,
    mut each: impl FnMut(Option<Geometry>, Map<String, Value>) -> Result<()>,
) -> Result<()> {
    // A WASI file cannot be cloned, which the reader does: read it whole there.
    #[cfg(not(target_family = "wasm"))]
    let file = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    #[cfg(target_family = "wasm")]
    let file = bytes::Bytes::from(
        std::fs::read(path).with_context(|| format!("opening {}", path.display()))?,
    );
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)
        .with_context(|| format!("{} is not a parquet file", path.display()))?;
    let primary = builder
        .metadata()
        .file_metadata()
        .key_value_metadata()
        .and_then(|pairs| pairs.iter().find(|pair| pair.key == "geo"))
        .and_then(|pair| pair.value.as_deref())
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
        .and_then(|geo| geo.get("primary_column")?.as_str().map(str::to_string))
        .unwrap_or_else(|| "geometry".to_string());
    let reader = builder.build()?;
    for batch in reader {
        let batch = batch?;
        let schema = batch.schema();
        let geometry_index = schema
            .column_with_name(&primary)
            .map(|(index, _)| index)
            .with_context(|| format!("{} has no '{primary}' column", path.display()))?;
        let others = (0..batch.num_columns())
            .filter(|index| *index != geometry_index)
            .collect::<Vec<_>>();
        let attributes = batch.project(&others)?;
        let mut writer = arrow_json::ArrayWriter::new(Vec::new());
        writer.write(&attributes)?;
        writer.finish()?;
        let bytes = writer.into_inner();
        let rows: Vec<Map<String, Value>> = if bytes.is_empty() {
            vec![Map::new(); batch.num_rows()]
        } else {
            serde_json::from_slice(&bytes).context("decoding parquet rows")?
        };
        let geometry = batch.column(geometry_index);
        for (row, attributes) in rows.into_iter().enumerate() {
            let parsed = if geometry.is_null(row) {
                None
            } else {
                let bytes: &[u8] = match geometry.data_type() {
                    DataType::Binary => geometry.as_binary::<i32>().value(row),
                    DataType::LargeBinary => geometry.as_binary::<i64>().value(row),
                    DataType::BinaryView => geometry.as_binary_view().value(row),
                    other => bail!("unsupported geometry column type {other}; expected WKB"),
                };
                Some(parse_wkb(bytes).with_context(|| format!("{} row {row}", path.display()))?)
            };
            let mut flat = Map::new();
            flatten_into(&mut flat, "", Value::Object(attributes));
            each(parsed, flat)?;
        }
    }
    Ok(())
}

fn flatten_into(out: &mut Map<String, Value>, prefix: &str, value: Value) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                let key = if prefix.is_empty() {
                    key
                } else {
                    format!("{prefix}.{key}")
                };
                flatten_into(out, &key, value);
            }
        }
        value => {
            out.insert(prefix.to_string(), value);
        }
    }
}

fn geoparquet_features(path: &Path, options: &ReadOptions) -> Result<Vec<Feature>> {
    let mut features = Vec::new();
    for file in parquet_files(path)? {
        geoparquet_rows(&file, |geometry, properties| {
            if let Some(geometry) = geometry {
                let id = options
                    .id_column
                    .as_ref()
                    .and_then(|column| properties.get(column))
                    .or_else(|| properties.get("id"))
                    .and_then(value_text)
                    .unwrap_or_else(|| features.len().to_string());
                features.push(Feature {
                    id,
                    geometry,
                    properties,
                });
            }
            Ok(())
        })?;
    }
    Ok(features)
}

// --- CRS ----------------------------------------------------------------------

/// Transforms every position of `features` from `crs` to WGS84.
pub fn reproject(features: &mut [Feature], crs: &str) -> Result<()> {
    let RasterCrs::Proj4 { definition, .. } = netweevil_ingest::dem::resolve_crs(crs)? else {
        return Ok(());
    };
    let source = Proj::from_proj_string(&definition)
        .with_context(|| format!("invalid CRS definition '{definition}'"))?;
    let wgs84 = Proj::from_proj_string("+proj=longlat +datum=WGS84 +no_defs")
        .context("building the WGS84 CRS")?;
    for feature in features.iter_mut() {
        let id = feature.id.clone();
        feature.geometry.try_map_positions(|point| {
            let mut value = (point[0], point[1], 0.0);
            proj4rs::transform::transform(&source, &wgs84, &mut value).map_err(|error| {
                anyhow::anyhow!("feature '{id}': cannot transform {point:?}: {error}")
            })?;
            Ok([value.0.to_degrees(), value.1.to_degrees()])
        })?;
    }
    Ok(())
}

/// Rings from `(lon, lat)` pairs.
pub(crate) fn rings(rings: Vec<Vec<(f64, f64)>>) -> Vec<Ring> {
    rings
        .into_iter()
        .map(|ring| ring.into_iter().map(|(lon, lat)| [lon, lat]).collect())
        .collect()
}

pub(crate) fn osm_polygons(
    outer: Vec<Vec<(f64, f64)>>,
    inner: Vec<Vec<(f64, f64)>>,
) -> Vec<Polygon> {
    polygons_from_rings(rings(outer), rings(inner))
}
