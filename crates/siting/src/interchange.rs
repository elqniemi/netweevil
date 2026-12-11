//! Demand, candidate sites and solutions in the formats other software
//! reads and writes: CSV point tables, GeoJSON feature collections and
//! GeoPackage layers.
//!
//! Reading turns a table of points into [`DemandInput`]s or [`SitePoint`]s.
//! Writing turns an outcome into one of four [`FeatureTable`]s (the chosen
//! sites, the allocation lines, the demand points with their assignment,
//! every candidate) and renders it. The point tables written here are read
//! back by the readers.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail, ensure};
use netweevil_facility::{SiteRole, Solution};
use rusqlite::{Connection, OpenFlags, params_from_iter, types::ValueRef};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::request::{CandidateSource, DemandInput, DemandSource, SitePoint};
use crate::result::SitingOutcome;

/// Names of the columns (CSV, GeoPackage) or properties (GeoJSON) that hold
/// the attributes of a point. Absent names use the defaults: `id`,
/// `weight`, `segment`, `capacity`, `fixed_cost`, `attractiveness` and
/// `role`; `lon` and `lat` also answer to `lng`, `longitude`, `x`,
/// `latitude` and `y`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PointColumns {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// CSV only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lon: Option<String>,
    /// CSV only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lat: Option<String>,
    /// Demand weight.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weight: Option<String>,
    /// Population segment of a demand point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fixed_cost: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attractiveness: Option<String>,
    /// `candidate`, `required` or `competitor`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

/// One point of a table: its attributes and position.
pub type PointRow = (Map<String, Value>, f64, f64);

/// Column value as a JSON number, or nothing when it is not one.
fn number(text: &str) -> Option<Value> {
    text.trim()
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite())
        .map(Value::from)
}

/// Splits CSV text into records; quoted cells may hold commas, line breaks
/// and doubled quotes.
fn csv_records(text: &str) -> Vec<Vec<String>> {
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut cell = String::new();
    let mut quoted = false;
    let mut chars = text.trim_start_matches('\u{feff}').chars().peekable();
    while let Some(character) = chars.next() {
        match character {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cell.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => record.push(std::mem::take(&mut cell)),
            '\r' if !quoted => {}
            '\n' if !quoted => {
                record.push(std::mem::take(&mut cell));
                records.push(std::mem::take(&mut record));
            }
            other => cell.push(other),
        }
    }
    if !cell.is_empty() || !record.is_empty() {
        record.push(cell);
        records.push(record);
    }
    records.retain(|record| record.iter().any(|cell| !cell.trim().is_empty()));
    records
}

/// `[lon, lat]` of a WKT `POINT`, with or without `Z`.
fn wkt_point(text: &str) -> Option<[f64; 2]> {
    let text = text.trim();
    let rest = text
        .get(..5)
        .filter(|head| head.eq_ignore_ascii_case("point"))
        .map(|_| &text[5..])?;
    let inner = rest.trim().trim_start_matches(['Z', 'z', 'M', 'm', ' ']);
    let inner = inner.strip_prefix('(')?.strip_suffix(')')?;
    let mut parts = inner.split_whitespace().map(str::parse::<f64>);
    let (lon, lat) = (parts.next()?.ok()?, parts.next()?.ok()?);
    Some([lon, lat])
}

/// The points of a CSV table. Positions come from a longitude and a
/// latitude column, or from a `wkt`, `geometry` or `geom` column of WKT
/// points (the layout QGIS writes).
pub fn points_from_csv(text: &str, columns: &PointColumns) -> Result<Vec<PointRow>> {
    let mut records = csv_records(text).into_iter();
    let header = records.next().context("the CSV table is empty")?;
    let find = |named: &Option<String>, defaults: &[&str]| -> Result<Option<usize>> {
        match named {
            Some(name) => header
                .iter()
                .position(|cell| cell.trim() == name)
                .map(Some)
                .with_context(|| format!("the CSV table has no column '{name}'")),
            None => Ok(header
                .iter()
                .position(|cell| defaults.contains(&cell.trim().to_ascii_lowercase().as_str()))),
        }
    };
    let lon = find(&columns.lon, &["lon", "lng", "longitude", "x"])?;
    let lat = find(&columns.lat, &["lat", "latitude", "y"])?;
    let wkt = find(&None, &["wkt", "geometry", "geom"])?;
    ensure!(
        lon.is_some() && lat.is_some() || wkt.is_some(),
        "the CSV table needs lon and lat columns, or a wkt column of points"
    );
    records
        .enumerate()
        .map(|(row, cells)| {
            let line = row + 2;
            let (x, y) = match (lon, lat) {
                (Some(lon), Some(lat)) => {
                    let coordinate = |index: usize| {
                        cells
                            .get(index)
                            .and_then(|cell| cell.trim().parse::<f64>().ok())
                            .with_context(|| format!("row {line}: bad coordinate"))
                    };
                    (coordinate(lon)?, coordinate(lat)?)
                }
                _ => {
                    let [x, y] = cells
                        .get(wkt.expect("checked above"))
                        .and_then(|cell| wkt_point(cell))
                        .with_context(|| format!("row {line}: the geometry is not a WKT point"))?;
                    (x, y)
                }
            };
            let mut properties = Map::new();
            for (index, name) in header.iter().enumerate() {
                if Some(index) == lon || Some(index) == lat || Some(index) == wkt {
                    continue;
                }
                let Some(cell) = cells.get(index).filter(|cell| !cell.trim().is_empty()) else {
                    continue;
                };
                let value = number(cell).unwrap_or_else(|| Value::from(cell.trim()));
                properties.insert(name.trim().to_string(), value);
            }
            Ok((properties, x, y))
        })
        .collect()
}

/// The points of a GeoJSON feature collection (or one feature, or an array
/// of features). Every feature must be a `Point`.
pub fn points_from_geojson(document: &Value) -> Result<Vec<PointRow>> {
    let single;
    let features = match document {
        Value::Array(features) => features,
        _ if document["type"] == "Feature" => {
            single = [document.clone()];
            &single[..]
        }
        _ => document["features"]
            .as_array()
            .context("the GeoJSON is not a feature collection")?,
    };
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
            let mut properties = feature["properties"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            // A feature id stands in for a missing `id` property.
            if !properties.contains_key("id")
                && let Some(id) = feature.get("id").filter(|id| !id.is_null())
            {
                properties.insert("id".into(), id.clone());
            }
            Ok((properties, coordinate(0)?, coordinate(1)?))
        })
        .collect()
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn named<'a>(column: &'a Option<String>, default: &'a str) -> &'a str {
    column.as_deref().unwrap_or(default)
}

/// Demand points of a point table: `id`, `weight` and `segment` by their
/// columns; every other numeric attribute becomes a weight field.
pub fn demand_from_rows(rows: Vec<PointRow>, columns: &PointColumns) -> Result<Vec<DemandInput>> {
    rows.into_iter()
        .enumerate()
        .map(|(index, (mut properties, lon, lat))| {
            let id = properties
                .remove(named(&columns.id, "id"))
                .as_ref()
                .and_then(text);
            let weight = match properties.remove(named(&columns.weight, "weight")) {
                None | Some(Value::Null) => {
                    ensure!(
                        columns.weight.is_none(),
                        "demand {index}: no value in the weight column"
                    );
                    1.0
                }
                Some(value) => value
                    .as_f64()
                    .with_context(|| format!("demand {index}: the weight is not a number"))?,
            };
            let segment = properties
                .remove(named(&columns.segment, "segment"))
                .as_ref()
                .and_then(text);
            Ok(DemandInput {
                id: Some(id.unwrap_or_else(|| index.to_string())),
                lon,
                lat,
                weight,
                segment,
                mode_shares: None,
                fields: properties
                    .into_iter()
                    .filter_map(|(name, value)| Some((name, value.as_f64()?)))
                    .collect::<BTreeMap<_, _>>(),
            })
        })
        .collect()
}

/// Sites of a point table: `id`, `role`, `capacity`, `fixed_cost` and
/// `attractiveness` by their columns.
pub fn sites_from_rows(rows: Vec<PointRow>, columns: &PointColumns) -> Result<Vec<SitePoint>> {
    rows.into_iter()
        .enumerate()
        .map(|(index, (properties, lon, lat))| {
            let numeric = |column: &Option<String>, default: &str| {
                properties
                    .get(named(column, default))
                    .and_then(Value::as_f64)
            };
            let role = match properties.get(named(&columns.role, "role")) {
                None | Some(Value::Null) => SiteRole::Candidate,
                Some(value) => serde_json::from_value(value.clone()).with_context(|| {
                    format!("site {index}: the role is not candidate, required or competitor")
                })?,
            };
            Ok(SitePoint {
                id: Some(
                    properties
                        .get(named(&columns.id, "id"))
                        .and_then(text)
                        .unwrap_or_else(|| index.to_string()),
                ),
                lon,
                lat,
                role,
                capacity: numeric(&columns.capacity, "capacity"),
                fixed_cost: numeric(&columns.fixed_cost, "fixed_cost").unwrap_or(0.0),
                attractiveness: numeric(&columns.attractiveness, "attractiveness").unwrap_or(1.0),
            })
        })
        .collect()
}

/// The points of a file by its extension: `.csv`, `.geojson` or `.json`,
/// or `.gpkg`, whose `layer` defaults to its only feature table.
pub fn points_from_file(
    path: &Path,
    layer: Option<&str>,
    columns: &PointColumns,
) -> Result<Vec<PointRow>> {
    let extension = path
        .extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase);
    let read = || {
        std::fs::read_to_string(path)
            .with_context(|| format!("reading point file {}", path.display()))
    };
    match extension.as_deref() {
        Some("csv") => points_from_csv(&read()?, columns),
        Some("geojson" | "json") => {
            points_from_geojson(&serde_json::from_str(&read()?).context("parsing GeoJSON")?)
        }
        Some("gpkg") => points_from_geopackage(path, layer),
        _ => bail!(
            "unsupported point file {}; use .csv, .geojson or .gpkg",
            path.display()
        ),
    }
    .with_context(|| format!("point file {}", path.display()))
}

/// A table of an outcome that other software can open.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Table {
    /// The chosen sites with their load.
    Sites,
    /// One line per allocation row, from the demand point to its site.
    Allocation,
    /// Every demand point with the site that serves it.
    Demand,
    /// Every candidate site, chosen or not.
    Candidates,
}

impl Table {
    pub const ALL: [Self; 4] = [
        Self::Sites,
        Self::Allocation,
        Self::Demand,
        Self::Candidates,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Self::Sites => "sites",
            Self::Allocation => "allocation",
            Self::Demand => "demand",
            Self::Candidates => "candidates",
        }
    }

    pub fn parse(name: &str) -> Result<Self> {
        Self::ALL
            .into_iter()
            .find(|table| table.name().eq_ignore_ascii_case(name))
            .ok_or_else(|| {
                anyhow!("unknown table '{name}'; use sites, allocation, demand or candidates")
            })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColumnKind {
    Text,
    Real,
    Integer,
    Boolean,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Geometry {
    Point([f64; 2]),
    Line([[f64; 2]; 2]),
}

/// Features with one geometry type and a fixed list of attributes.
#[derive(Debug, Clone)]
pub struct FeatureTable {
    pub name: &'static str,
    pub columns: Vec<(&'static str, ColumnKind)>,
    pub rows: Vec<(Geometry, Vec<Value>)>,
}

fn csv_cell(value: &Value) -> String {
    let text = match value {
        Value::Null => return String::new(),
        Value::String(text) => text.clone(),
        other => other.to_string(),
    };
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text
    }
}

impl FeatureTable {
    /// A GeoJSON feature collection in WGS84.
    pub fn to_geojson(&self) -> Value {
        let features = self
            .rows
            .iter()
            .map(|(geometry, values)| {
                let geometry = match geometry {
                    Geometry::Point(position) => json!({"type": "Point", "coordinates": position}),
                    Geometry::Line(line) => json!({"type": "LineString", "coordinates": line}),
                };
                let properties = self
                    .columns
                    .iter()
                    .zip(values)
                    .map(|((name, _), value)| (name.to_string(), value.clone()))
                    .collect::<Map<_, _>>();
                json!({"type": "Feature", "geometry": geometry, "properties": properties})
            })
            .collect::<Vec<_>>();
        json!({"type": "FeatureCollection", "name": self.name, "features": features})
    }

    /// CSV with the attributes and the position: `lon` and `lat` after the
    /// first column for points, `from_lon`, `from_lat`, `to_lon` and
    /// `to_lat` at the end for lines.
    pub fn to_csv(&self) -> String {
        let lines = matches!(self.rows.first(), Some((Geometry::Line(_), _)))
            || self.name == Table::Allocation.name();
        let mut header = self
            .columns
            .iter()
            .map(|(name, _)| name.to_string())
            .collect::<Vec<_>>();
        if lines {
            header.extend(["from_lon", "from_lat", "to_lon", "to_lat"].map(String::from));
        } else {
            header.splice(1..1, ["lon".to_string(), "lat".to_string()]);
        }
        let mut out = header.join(",");
        out.push('\n');
        for (geometry, values) in &self.rows {
            let mut cells = values.iter().map(csv_cell).collect::<Vec<_>>();
            match geometry {
                Geometry::Point([lon, lat]) => {
                    cells.splice(1..1, [lon.to_string(), lat.to_string()]);
                }
                Geometry::Line([from, to]) => {
                    cells.extend([from[0], from[1], to[0], to[1]].map(|value| value.to_string()));
                }
            }
            out.push_str(&cells.join(","));
            out.push('\n');
        }
        out
    }
}

fn optional(value: Option<f64>) -> Value {
    value.map_or(Value::Null, Value::from)
}

impl SitingOutcome {
    /// One table of the solution (of a scenario when named).
    pub fn feature_table(&self, table: Table, scenario: Option<&str>) -> Result<FeatureTable> {
        use ColumnKind::{Boolean, Integer, Real, Text};
        let solution = self.solution_of(scenario)?;
        let modes = &self.result.mode_names;
        let resolved = &self.resolved;
        let mode_name = |mode: Option<u8>| {
            mode.and_then(|mode| modes.get(mode as usize))
                .map_or(Value::Null, |mode| Value::from(mode.as_str()))
        };
        let (columns, rows) = match table {
            Table::Sites => (
                vec![
                    ("id", Text),
                    ("candidate", Integer),
                    ("required", Boolean),
                    ("weight", Real),
                    ("demand_count", Integer),
                    ("capacity", Real),
                    ("utilization", Real),
                    ("mean_impedance", Real),
                    ("max_impedance", Real),
                    ("fixed_cost", Real),
                    ("attractiveness", Real),
                ],
                solution
                    .facilities
                    .iter()
                    .map(|facility| {
                        let at = facility.candidate as usize;
                        let (point, site) =
                            (&resolved.candidate_points[at], &resolved.candidates[at]);
                        (
                            Geometry::Point([point.lon, point.lat]),
                            vec![
                                point.id.as_str().into(),
                                facility.candidate.into(),
                                facility.required.into(),
                                facility.weight.into(),
                                facility.demand_count.into(),
                                optional(facility.capacity),
                                optional(facility.utilization),
                                optional(facility.mean_impedance),
                                optional(facility.max_impedance),
                                site.fixed_cost.into(),
                                site.attractiveness.into(),
                            ],
                        )
                    })
                    .collect(),
            ),
            Table::Allocation => (
                vec![
                    ("demand_id", Text),
                    ("facility_id", Text),
                    ("facility_candidate", Integer),
                    ("mode", Text),
                    ("weight", Real),
                    ("impedance", Real),
                    ("time_s", Real),
                    ("distance_m", Real),
                    ("covered", Boolean),
                    ("captured", Real),
                ],
                solution
                    .allocation
                    .iter()
                    .filter_map(|row| {
                        let demand = &resolved.demand_points[row.demand as usize];
                        let facility = row.facility?;
                        let site = &resolved.candidate_points[facility as usize];
                        Some((
                            Geometry::Line([[demand.lon, demand.lat], [site.lon, site.lat]]),
                            vec![
                                demand.id.as_str().into(),
                                site.id.as_str().into(),
                                facility.into(),
                                mode_name(row.mode),
                                row.weight.into(),
                                optional(row.impedance),
                                optional(row.time_s),
                                optional(row.distance_m),
                                row.covered.map_or(Value::Null, Value::from),
                                optional(row.captured),
                            ],
                        ))
                    })
                    .collect(),
            ),
            Table::Demand => {
                let assigned = demand_assignment(solution, resolved.demand.len());
                (
                    vec![
                        ("id", Text),
                        ("weight", Real),
                        ("segment", Text),
                        ("facility_id", Text),
                        ("facility_candidate", Integer),
                        ("mode", Text),
                        ("served_weight", Real),
                        ("impedance", Real),
                        ("time_s", Real),
                        ("distance_m", Real),
                    ],
                    resolved
                        .demand_points
                        .iter()
                        .zip(&resolved.demand)
                        .zip(assigned)
                        .map(|((point, demand), assigned)| {
                            let facility = assigned.facility;
                            (
                                Geometry::Point([point.lon, point.lat]),
                                vec![
                                    point.id.as_str().into(),
                                    demand.weight.into(),
                                    demand.segment.as_deref().map_or(Value::Null, Value::from),
                                    facility.map_or(Value::Null, |facility| {
                                        resolved.candidate_points[facility as usize]
                                            .id
                                            .as_str()
                                            .into()
                                    }),
                                    facility.map_or(Value::Null, Value::from),
                                    mode_name(assigned.mode),
                                    assigned.listed.then_some(assigned.served).into(),
                                    optional(assigned.impedance),
                                    optional(assigned.time_s),
                                    optional(assigned.distance_m),
                                ],
                            )
                        })
                        .collect(),
                )
            }
            Table::Candidates => (
                vec![
                    ("id", Text),
                    ("candidate", Integer),
                    ("role", Text),
                    ("capacity", Real),
                    ("fixed_cost", Real),
                    ("attractiveness", Real),
                    ("chosen", Boolean),
                ],
                resolved
                    .candidate_points
                    .iter()
                    .zip(&resolved.candidates)
                    .enumerate()
                    .map(|(index, (point, site))| {
                        (
                            Geometry::Point([point.lon, point.lat]),
                            vec![
                                point.id.as_str().into(),
                                index.into(),
                                serde_json::to_value(site.role).unwrap_or(Value::Null),
                                optional(site.capacity),
                                site.fixed_cost.into(),
                                site.attractiveness.into(),
                                solution
                                    .chosen
                                    .binary_search(&(index as u32))
                                    .is_ok()
                                    .into(),
                            ],
                        )
                    })
                    .collect(),
            ),
        };
        Ok(FeatureTable {
            name: table.name(),
            columns,
            rows,
        })
    }

    /// Writes the four tables of the solution as the layers of a
    /// GeoPackage, replacing the file.
    pub fn write_geopackage(&self, path: &Path, scenario: Option<&str>) -> Result<()> {
        let tables = Table::ALL
            .into_iter()
            .map(|table| self.feature_table(table, scenario))
            .collect::<Result<Vec<_>>>()?;
        write_geopackage(path, &tables)
    }
}

/// What serves one demand point, over its allocation rows.
#[derive(Debug, Clone, Copy, Default)]
struct Assignment {
    /// Whether the allocation lists the point at all.
    listed: bool,
    /// The site that serves most of the point's weight.
    facility: Option<u32>,
    mode: Option<u8>,
    served: f64,
    /// Weighted means over the served rows.
    impedance: Option<f64>,
    time_s: Option<f64>,
    distance_m: Option<f64>,
}

fn demand_assignment(solution: &Solution, demand_count: usize) -> Vec<Assignment> {
    #[derive(Clone, Default)]
    struct Sums {
        listed: bool,
        served: f64,
        by_site: Vec<(u32, Option<u8>, f64)>,
        impedance: (f64, f64),
        time: (f64, f64),
        distance: (f64, f64),
    }
    let mut sums = vec![Sums::default(); demand_count];
    for row in &solution.allocation {
        let sum = &mut sums[row.demand as usize];
        sum.listed = true;
        let Some(facility) = row.facility else {
            continue;
        };
        sum.served += row.weight;
        match sum.by_site.iter_mut().find(|entry| entry.0 == facility) {
            Some(entry) => entry.2 += row.weight,
            None => sum.by_site.push((facility, row.mode, row.weight)),
        }
        // A zero weight still has an impedance worth reporting.
        let weight = row.weight.max(f64::MIN_POSITIVE);
        for (value, total) in [
            (row.impedance, &mut sum.impedance),
            (row.time_s, &mut sum.time),
            (row.distance_m, &mut sum.distance),
        ] {
            if let Some(value) = value {
                total.0 += weight * value;
                total.1 += weight;
            }
        }
    }
    sums.into_iter()
        .map(|sum| {
            let main = sum
                .by_site
                .iter()
                .copied()
                .reduce(|best, entry| if entry.2 > best.2 { entry } else { best });
            let mean = |(total, weight): (f64, f64)| (weight > 0.0).then(|| total / weight);
            Assignment {
                listed: sum.listed,
                facility: main.map(|main| main.0),
                mode: main.and_then(|main| main.1),
                served: sum.served,
                impedance: mean(sum.impedance),
                time_s: mean(sum.time),
                distance_m: mean(sum.distance),
            }
        })
        .collect()
}

const WGS84: i32 = 4326;

/// GeoPackage geometry blob: header without envelope, then little-endian
/// WKB.
fn geopackage_geometry(geometry: &Geometry) -> Vec<u8> {
    let mut blob = vec![b'G', b'P', 0, 1];
    blob.extend(WGS84.to_le_bytes());
    blob.push(1);
    match geometry {
        Geometry::Point(position) => {
            blob.extend(1_u32.to_le_bytes());
            for value in position {
                blob.extend(value.to_le_bytes());
            }
        }
        Geometry::Line(line) => {
            blob.extend(2_u32.to_le_bytes());
            blob.extend(2_u32.to_le_bytes());
            for value in line.iter().flatten() {
                blob.extend(value.to_le_bytes());
            }
        }
    }
    blob
}

/// Writes `tables` as the feature tables of a new GeoPackage in WGS84.
pub fn write_geopackage(path: &Path, tables: &[FeatureTable]) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    if path.exists() {
        std::fs::remove_file(path).with_context(|| format!("replacing {}", path.display()))?;
    }
    let mut connection = Connection::open(path)
        .with_context(|| format!("creating GeoPackage {}", path.display()))?;
    connection.execute_batch(
        "
        PRAGMA application_id = 1196444487;
        PRAGMA user_version = 10200;
        CREATE TABLE gpkg_spatial_ref_sys (
            srs_name TEXT NOT NULL,
            srs_id INTEGER NOT NULL PRIMARY KEY,
            organization TEXT NOT NULL,
            organization_coordsys_id INTEGER NOT NULL,
            definition TEXT NOT NULL,
            description TEXT
        );
        INSERT INTO gpkg_spatial_ref_sys VALUES
            ('Undefined cartesian SRS', -1, 'NONE', -1, 'undefined', NULL),
            ('Undefined geographic SRS', 0, 'NONE', 0, 'undefined', NULL),
            ('WGS 84 geodetic', 4326, 'EPSG', 4326,
             'GEOGCS[\"WGS 84\",DATUM[\"WGS_1984\",SPHEROID[\"WGS 84\",6378137,298.257223563,AUTHORITY[\"EPSG\",\"7030\"]],AUTHORITY[\"EPSG\",\"6326\"]],PRIMEM[\"Greenwich\",0,AUTHORITY[\"EPSG\",\"8901\"]],UNIT[\"degree\",0.0174532925199433,AUTHORITY[\"EPSG\",\"9122\"]],AUTHORITY[\"EPSG\",\"4326\"]]',
             NULL);
        CREATE TABLE gpkg_contents (
            table_name TEXT NOT NULL PRIMARY KEY,
            data_type TEXT NOT NULL,
            identifier TEXT UNIQUE,
            description TEXT DEFAULT '',
            last_change DATETIME NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ', 'now')),
            min_x DOUBLE,
            min_y DOUBLE,
            max_x DOUBLE,
            max_y DOUBLE,
            srs_id INTEGER,
            CONSTRAINT fk_gc_r_srs_id FOREIGN KEY (srs_id) REFERENCES gpkg_spatial_ref_sys(srs_id)
        );
        CREATE TABLE gpkg_geometry_columns (
            table_name TEXT NOT NULL,
            column_name TEXT NOT NULL,
            geometry_type_name TEXT NOT NULL,
            srs_id INTEGER NOT NULL,
            z TINYINT NOT NULL,
            m TINYINT NOT NULL,
            CONSTRAINT pk_geom_cols PRIMARY KEY (table_name, column_name),
            CONSTRAINT fk_gc_tn FOREIGN KEY (table_name) REFERENCES gpkg_contents(table_name),
            CONSTRAINT fk_gc_srs FOREIGN KEY (srs_id) REFERENCES gpkg_spatial_ref_sys(srs_id)
        );
        ",
    )?;
    for table in tables {
        let lines = table.name == Table::Allocation.name();
        let fields = table
            .columns
            .iter()
            .map(|(name, kind)| {
                let kind = match kind {
                    ColumnKind::Text => "TEXT",
                    ColumnKind::Real => "DOUBLE",
                    ColumnKind::Integer => "INTEGER",
                    ColumnKind::Boolean => "BOOLEAN",
                };
                format!(", \"{name}\" {kind}")
            })
            .collect::<String>();
        connection.execute_batch(&format!(
            "CREATE TABLE \"{}\" (fid INTEGER PRIMARY KEY AUTOINCREMENT NOT NULL, geom BLOB{fields});",
            table.name
        ))?;
        let mut bounds = [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ];
        let transaction = connection.transaction()?;
        {
            let placeholders = (0..table.columns.len() + 1)
                .map(|index| format!("?{}", index + 1))
                .collect::<Vec<_>>()
                .join(", ");
            let names = table
                .columns
                .iter()
                .map(|(name, _)| format!(", \"{name}\""))
                .collect::<String>();
            let mut insert = transaction.prepare(&format!(
                "INSERT INTO \"{}\" (geom{names}) VALUES ({placeholders})",
                table.name
            ))?;
            for (geometry, values) in &table.rows {
                let positions: &[[f64; 2]] = match geometry {
                    Geometry::Point(position) => std::slice::from_ref(position),
                    Geometry::Line(line) => line,
                };
                for [lon, lat] in positions {
                    bounds = [
                        bounds[0].min(*lon),
                        bounds[1].min(*lat),
                        bounds[2].max(*lon),
                        bounds[3].max(*lat),
                    ];
                }
                let cells =
                    std::iter::once(rusqlite::types::Value::Blob(geopackage_geometry(geometry)))
                        .chain(values.iter().map(|value| match value {
                            Value::Null => rusqlite::types::Value::Null,
                            Value::Bool(flag) => rusqlite::types::Value::Integer(i64::from(*flag)),
                            Value::Number(number) => match number.as_i64() {
                                Some(integer) => rusqlite::types::Value::Integer(integer),
                                None => rusqlite::types::Value::Real(
                                    number.as_f64().unwrap_or(f64::NAN),
                                ),
                            },
                            Value::String(text) => rusqlite::types::Value::Text(text.clone()),
                            other => rusqlite::types::Value::Text(other.to_string()),
                        }));
                insert.execute(params_from_iter(cells))?;
            }
        }
        let bound = |value: f64| value.is_finite().then_some(value);
        transaction.execute(
            "INSERT INTO gpkg_contents (table_name, data_type, identifier, description, min_x, min_y, max_x, max_y, srs_id)
             VALUES (?1, 'features', ?1, 'NetWeevil location-allocation', ?2, ?3, ?4, ?5, ?6)",
            rusqlite::params![
                table.name,
                bound(bounds[0]),
                bound(bounds[1]),
                bound(bounds[2]),
                bound(bounds[3]),
                WGS84
            ],
        )?;
        transaction.execute(
            "INSERT INTO gpkg_geometry_columns VALUES (?1, 'geom', ?2, ?3, 0, 0)",
            rusqlite::params![
                table.name,
                if lines { "LINESTRING" } else { "POINT" },
                WGS84
            ],
        )?;
        transaction.commit()?;
    }
    Ok(())
}

/// `[x, y]` of a GeoPackage geometry blob that holds a point.
fn geopackage_point(blob: &[u8]) -> Option<[f64; 2]> {
    if blob.len() < 8 || &blob[..2] != b"GP" {
        return None;
    }
    let flags = blob[3];
    let envelope = match (flags >> 1) & 0b111 {
        0 => 0,
        1 => 32,
        2 | 3 => 48,
        4 => 64,
        _ => return None,
    };
    let wkb = blob.get(8 + envelope..)?;
    let little = *wkb.first()? == 1;
    let u32_at = |at: usize| {
        let bytes: [u8; 4] = wkb.get(at..at + 4)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    let f64_at = |at: usize| {
        let bytes: [u8; 8] = wkb.get(at..at + 8)?.try_into().ok()?;
        Some(if little {
            f64::from_le_bytes(bytes)
        } else {
            f64::from_be_bytes(bytes)
        })
    };
    // Point, with or without Z and M in the ISO or the EWKB numbering.
    let kind = u32_at(1)?;
    if (kind & 0x1fff_ffff) % 1000 != 1 {
        return None;
    }
    Some([f64_at(5)?, f64_at(13)?])
}

/// The points of a GeoPackage feature table in a geographic reference
/// system. `layer` defaults to the only feature table of the file.
pub fn points_from_geopackage(path: &Path, layer: Option<&str>) -> Result<Vec<PointRow>> {
    let connection = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("opening GeoPackage {}", path.display()))?;
    let mut layers = connection
        .prepare(
            "SELECT c.table_name, g.column_name, g.srs_id FROM gpkg_contents c
             JOIN gpkg_geometry_columns g ON g.table_name = c.table_name
             WHERE c.data_type = 'features' ORDER BY c.table_name",
        )
        .context("the file is not a GeoPackage")?
        .query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, i64>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let names = || {
        layers
            .iter()
            .map(|layer| layer.0.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let (table, geometry_column, srs) = match layer {
        Some(layer) => {
            let at = layers
                .iter()
                .position(|known| known.0 == layer)
                .with_context(|| format!("no layer '{layer}' (layers: {})", names()))?;
            layers.swap_remove(at)
        }
        None => {
            ensure!(
                layers.len() == 1,
                "the GeoPackage has {} feature layers ({}); name one",
                layers.len(),
                names()
            );
            layers.remove(0)
        }
    };
    let organization: Option<(String, i64)> = connection
        .query_row(
            "SELECT organization, organization_coordsys_id FROM gpkg_spatial_ref_sys WHERE srs_id = ?1",
            [srs],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .ok();
    ensure!(
        matches!(&organization, Some((organization, 4326 | 4979 | 4258))
            if organization.eq_ignore_ascii_case("EPSG")),
        "layer '{table}' is not in WGS84 (EPSG:4326); reproject it first"
    );
    let quoted = |name: &str| format!("\"{}\"", name.replace('"', "\"\""));
    let mut statement = connection.prepare(&format!("SELECT * FROM {}", quoted(&table)))?;
    let columns = statement
        .column_names()
        .into_iter()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let geometry_at = columns
        .iter()
        .position(|name| *name == geometry_column)
        .with_context(|| format!("layer '{table}' has no column '{geometry_column}'"))?;
    let mut rows = statement.query([])?;
    let mut points = Vec::new();
    while let Some(row) = rows.next()? {
        let index = points.len();
        let [lon, lat] = match row.get_ref(geometry_at)? {
            ValueRef::Blob(blob) => geopackage_point(blob),
            _ => None,
        }
        .with_context(|| format!("layer '{table}': feature {index} is not a point"))?;
        let mut properties = Map::new();
        for (at, name) in columns.iter().enumerate() {
            if at == geometry_at {
                continue;
            }
            let value = match row.get_ref(at)? {
                ValueRef::Null | ValueRef::Blob(_) => continue,
                ValueRef::Integer(value) => Value::from(value),
                ValueRef::Real(value) => Value::from(value),
                ValueRef::Text(text) => Value::from(String::from_utf8_lossy(text).into_owned()),
            };
            properties.insert(name.clone(), value);
        }
        // The feature id stands in for a missing `id` column.
        if !properties.contains_key("id")
            && let Some(fid) = properties.get("fid").cloned()
        {
            properties.insert("id".into(), fid);
        }
        properties.remove("fid");
        points.push((properties, lon, lat));
    }
    Ok(points)
}

impl DemandSource {
    /// The points of a GeoJSON or CSV table; every other source as it is.
    pub fn read_table(self) -> Result<Self> {
        let points = match self {
            Self::Geojson { geojson, columns } => {
                demand_from_rows(points_from_geojson(&geojson)?, &columns)?
            }
            Self::Csv { csv, columns } => {
                demand_from_rows(points_from_csv(&csv, &columns)?, &columns)?
            }
            other => return Ok(other),
        };
        Ok(Self::Points { points })
    }
}

impl CandidateSource {
    /// The points of a GeoJSON or CSV table; every other source as it is.
    pub fn read_table(self) -> Result<Self> {
        let points = match self {
            Self::Geojson { geojson, columns } => {
                sites_from_rows(points_from_geojson(&geojson)?, &columns)?
            }
            Self::Csv { csv, columns } => {
                sites_from_rows(points_from_csv(&csv, &columns)?, &columns)?
            }
            other => return Ok(other),
        };
        Ok(Self::Points { points })
    }
}
