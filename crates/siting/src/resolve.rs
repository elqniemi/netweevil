//! Turns demand and candidate sources into points with solver attributes.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use netweevil_facility::{CandidateSite, DemandPoint};
use netweevil_h3::{
    CellIndex, CellLayer, cell_center, cover_bbox, cover_polygon, parse_resolution,
};
use rustc_hash::FxHashMap;

use crate::interchange::{demand_from_rows, points_from_csv, points_from_geojson, sites_from_rows};
use crate::request::*;

/// A demand point or candidate site on the map.
#[derive(Debug, Clone, PartialEq)]
pub struct ResolvedPoint {
    pub id: String,
    pub lon: f64,
    pub lat: f64,
    /// The cell the point stands for, when it came from a cell layer or a
    /// cell cover.
    pub cell: Option<CellIndex>,
}

/// Demand and candidates of a request, in solver order.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub demand_points: Vec<ResolvedPoint>,
    pub demand: Vec<DemandPoint>,
    /// Alternative demand weights by field name, one per demand point.
    pub fields: BTreeMap<String, Vec<f64>>,
    pub candidate_points: Vec<ResolvedPoint>,
    pub candidates: Vec<CandidateSite>,
}

fn check_position(kind: &str, index: usize, lon: f64, lat: f64) -> Result<()> {
    ensure!(
        lon.is_finite()
            && lat.is_finite()
            && (-180.0..=180.0).contains(&lon)
            && (-90.0..=90.0).contains(&lat),
        "{kind} {index} has an invalid position ({lon}, {lat})"
    );
    Ok(())
}

fn column_of(layer: &CellLayer, column: &str) -> Result<usize> {
    layer.column_index(column).with_context(|| {
        format!(
            "layer '{}' has no column '{column}' (columns: {})",
            layer.layer_id,
            layer.columns.join(", ")
        )
    })
}

pub(crate) fn resolve(
    request: &SitingRequest,
    layer: &dyn Fn(&str) -> Result<CellLayer>,
) -> Result<Resolved> {
    let mut demand_points = Vec::new();
    let mut demand = Vec::new();
    let mut fields = BTreeMap::<String, Vec<f64>>::new();
    let demand_table = match &request.demand {
        DemandSource::Geojson { geojson, columns } => Some(
            points_from_geojson(geojson)
                .and_then(|rows| demand_from_rows(rows, columns))
                .context("demand GeoJSON")?,
        ),
        DemandSource::Csv { csv, columns } => Some(
            points_from_csv(csv, columns)
                .and_then(|rows| demand_from_rows(rows, columns))
                .context("demand CSV")?,
        ),
        _ => None,
    };
    match &request.demand {
        DemandSource::Points { .. } | DemandSource::Geojson { .. } | DemandSource::Csv { .. } => {
            let points = match &request.demand {
                DemandSource::Points { points } => points,
                _ => demand_table.as_ref().expect("read above"),
            };
            for point in points {
                for name in point.fields.keys() {
                    fields.entry(name.clone()).or_default();
                }
            }
            for (index, point) in points.iter().enumerate() {
                check_position("demand point", index, point.lon, point.lat)?;
                demand_points.push(ResolvedPoint {
                    id: point.id.clone().unwrap_or_else(|| index.to_string()),
                    lon: point.lon,
                    lat: point.lat,
                    cell: None,
                });
                demand.push(DemandPoint {
                    id: point.id.clone(),
                    weight: point.weight,
                    segment: point.segment.clone(),
                    mode_shares: point.mode_shares.clone(),
                });
                for (name, values) in &mut fields {
                    values.push(point.fields.get(name).copied().unwrap_or(0.0));
                }
            }
        }
        DemandSource::Layer {
            layer_id,
            column,
            fields: field_columns,
            segments,
        } => {
            let layer = layer(layer_id)?;
            match (column, segments.is_empty()) {
                (Some(_), false) => bail!("demand layer: give either a column or segments"),
                (None, true) => bail!("demand layer: a weight column or segments are needed"),
                _ => {}
            }
            ensure!(
                segments.is_empty() || field_columns.is_empty(),
                "demand layer: weight fields cannot be combined with segments"
            );
            let field_at = field_columns
                .iter()
                .map(|name| column_of(&layer, name))
                .collect::<Result<Vec<_>>>()?;
            for name in field_columns {
                fields.insert(name.clone(), Vec::new());
            }
            if let Some(column) = column {
                let at = column_of(&layer, column)?;
                for (cell, values) in &layer.cells {
                    let weight = values[at].unwrap_or(0.0);
                    let other = field_at
                        .iter()
                        .map(|&at| values[at].unwrap_or(0.0))
                        .collect::<Vec<_>>();
                    if weight <= 0.0 && other.iter().all(|value| *value <= 0.0) {
                        continue;
                    }
                    let [lon, lat] = cell_center(*cell);
                    demand_points.push(ResolvedPoint {
                        id: cell.to_string(),
                        lon,
                        lat,
                        cell: Some(*cell),
                    });
                    demand.push(DemandPoint {
                        id: Some(cell.to_string()),
                        weight: weight.max(0.0),
                        segment: None,
                        mode_shares: None,
                    });
                    for (name, value) in field_columns.iter().zip(other) {
                        fields
                            .get_mut(name)
                            .expect("field registered")
                            .push(value.max(0.0));
                    }
                }
            } else {
                let segment_at = segments
                    .iter()
                    .map(|segment| column_of(&layer, &segment.column))
                    .collect::<Result<Vec<_>>>()?;
                for (cell, values) in &layer.cells {
                    let [lon, lat] = cell_center(*cell);
                    for (segment, &at) in segments.iter().zip(&segment_at) {
                        let weight = values[at].unwrap_or(0.0);
                        if weight <= 0.0 {
                            continue;
                        }
                        let id = format!("{cell}:{}", segment.segment);
                        demand_points.push(ResolvedPoint {
                            id: id.clone(),
                            lon,
                            lat,
                            cell: Some(*cell),
                        });
                        demand.push(DemandPoint {
                            id: Some(id),
                            weight,
                            segment: Some(segment.segment.clone()),
                            mode_shares: None,
                        });
                    }
                }
            }
        }
    }
    ensure!(!demand.is_empty(), "the demand source has no points");

    let area = |bbox: &Option<[f64; 4]>| -> [f64; 4] {
        bbox.unwrap_or_else(|| {
            let mut area = [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ];
            for point in &demand_points {
                area[0] = area[0].min(point.lon);
                area[1] = area[1].min(point.lat);
                area[2] = area[2].max(point.lon);
                area[3] = area[3].max(point.lat);
            }
            area
        })
    };
    let mut sites = Sites::default();
    let generated = |id: String, lon: f64, lat: f64| SitePoint {
        id: Some(id),
        lon,
        lat,
        role: Default::default(),
        capacity: None,
        fixed_cost: 0.0,
        attractiveness: 1.0,
    };
    match &request.candidates {
        CandidateSource::Points { points } => {
            for point in points {
                sites.add(point, None)?;
            }
        }
        CandidateSource::Geojson { geojson, columns } => {
            for point in points_from_geojson(geojson)
                .and_then(|rows| sites_from_rows(rows, columns))
                .context("candidate GeoJSON")?
            {
                sites.add(&point, None)?;
            }
        }
        CandidateSource::Csv { csv, columns } => {
            for point in points_from_csv(csv, columns)
                .and_then(|rows| sites_from_rows(rows, columns))
                .context("candidate CSV")?
            {
                sites.add(&point, None)?;
            }
        }
        CandidateSource::Layer {
            layer_id,
            column,
            capacity_column,
            fixed_cost_column,
            attractiveness_column,
        } => {
            let layer = layer(layer_id)?;
            let at = |column: &Option<String>| {
                column
                    .as_deref()
                    .map(|column| column_of(&layer, column))
                    .transpose()
            };
            let (filter, capacity, fixed_cost, attractiveness) = (
                at(column)?,
                at(capacity_column)?,
                at(fixed_cost_column)?,
                at(attractiveness_column)?,
            );
            for (cell, values) in &layer.cells {
                if filter.is_some_and(|at| values[at].unwrap_or(0.0) <= 0.0) {
                    continue;
                }
                let [lon, lat] = cell_center(*cell);
                let mut site = generated(cell.to_string(), lon, lat);
                site.capacity = capacity.and_then(|at| values[at]);
                site.fixed_cost = fixed_cost.and_then(|at| values[at]).unwrap_or(0.0);
                site.attractiveness = attractiveness.and_then(|at| values[at]).unwrap_or(1.0);
                sites.add(&site, Some(*cell))?;
            }
        }
        CandidateSource::Demand => {
            let mut seen = FxHashMap::default();
            for point in &demand_points {
                if seen
                    .insert((point.lon.to_bits(), point.lat.to_bits()), ())
                    .is_none()
                {
                    let id = match point.cell {
                        Some(cell) => cell.to_string(),
                        None => point.id.clone(),
                    };
                    sites.add(&generated(id, point.lon, point.lat), point.cell)?;
                }
            }
        }
        CandidateSource::Grid {
            spacing_m,
            bbox,
            polygon,
        } => {
            ensure!(
                spacing_m.is_finite() && *spacing_m > 0.0,
                "the grid spacing must be positive"
            );
            let [min_lon, min_lat, max_lon, max_lat] = match polygon {
                Some(ring) => ring_bbox(ring)?,
                None => area(bbox),
            };
            let lat_step = spacing_m / 111_320.0;
            let lon_step =
                spacing_m / (111_320.0 * ((min_lat + max_lat) / 2.0).to_radians().cos().max(0.01));
            let columns = ((max_lon - min_lon) / lon_step).floor() as usize + 1;
            let rows = ((max_lat - min_lat) / lat_step).floor() as usize + 1;
            ensure!(
                columns.saturating_mul(rows) <= MAX_GENERATED_CANDIDATES * 4,
                "a {spacing_m} m grid over the area has {columns} x {rows} points; use a wider spacing"
            );
            // Centre the grid in the area.
            let lon0 = min_lon + ((max_lon - min_lon) - (columns - 1) as f64 * lon_step) / 2.0;
            let lat0 = min_lat + ((max_lat - min_lat) - (rows - 1) as f64 * lat_step) / 2.0;
            for row in 0..rows {
                for column in 0..columns {
                    let lon = lon0 + column as f64 * lon_step;
                    let lat = lat0 + row as f64 * lat_step;
                    if polygon
                        .as_ref()
                        .is_some_and(|ring| !ring_contains(ring, lon, lat))
                    {
                        continue;
                    }
                    sites.add(&generated(format!("grid-{row}-{column}"), lon, lat), None)?;
                }
            }
        }
        CandidateSource::H3 {
            resolution,
            bbox,
            polygon,
        } => {
            let resolution = parse_resolution(*resolution)?;
            let cells = match polygon {
                Some(ring) => cover_polygon(ring, resolution, MAX_GENERATED_CANDIDATES)?,
                None => cover_bbox(area(bbox), resolution, MAX_GENERATED_CANDIDATES)?,
            };
            for cell in cells {
                let [lon, lat] = cell_center(cell);
                sites.add(&generated(cell.to_string(), lon, lat), Some(cell))?;
            }
        }
    }
    ensure!(
        sites.sites.len() <= MAX_GENERATED_CANDIDATES
            || matches!(
                request.candidates,
                CandidateSource::Points { .. }
                    | CandidateSource::Geojson { .. }
                    | CandidateSource::Csv { .. }
                    | CandidateSource::Layer { .. }
            ),
        "{} generated candidate sites exceed the limit of {MAX_GENERATED_CANDIDATES}",
        sites.sites.len()
    );
    for point in &request.sites {
        sites.add(point, None)?;
    }
    ensure!(!sites.sites.is_empty(), "the candidate source has no sites");
    Ok(Resolved {
        demand_points,
        demand,
        fields,
        candidate_points: sites.points,
        candidates: sites.sites,
    })
}

#[derive(Default)]
struct Sites {
    points: Vec<ResolvedPoint>,
    sites: Vec<CandidateSite>,
}

impl Sites {
    fn add(&mut self, point: &SitePoint, cell: Option<CellIndex>) -> Result<()> {
        let index = self.points.len();
        check_position("site", index, point.lon, point.lat)?;
        self.points.push(ResolvedPoint {
            id: point.id.clone().unwrap_or_else(|| index.to_string()),
            lon: point.lon,
            lat: point.lat,
            cell,
        });
        self.sites.push(CandidateSite {
            id: point.id.clone(),
            role: point.role,
            capacity: point.capacity,
            fixed_cost: point.fixed_cost,
            attractiveness: point.attractiveness,
        });
        Ok(())
    }
}

fn ring_bbox(ring: &[[f64; 2]]) -> Result<[f64; 4]> {
    ensure!(ring.len() >= 3, "a polygon needs at least 3 vertices");
    let mut area = [
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    ];
    for &[lon, lat] in ring {
        ensure!(lon.is_finite() && lat.is_finite(), "invalid polygon vertex");
        area[0] = area[0].min(lon);
        area[1] = area[1].min(lat);
        area[2] = area[2].max(lon);
        area[3] = area[3].max(lat);
    }
    Ok(area)
}

/// Even-odd point in ring test.
fn ring_contains(ring: &[[f64; 2]], lon: f64, lat: f64) -> bool {
    let mut inside = false;
    let mut previous = ring[ring.len() - 1];
    for &vertex in ring {
        if (vertex[1] > lat) != (previous[1] > lat)
            && lon
                < (previous[0] - vertex[0]) * (lat - vertex[1]) / (previous[1] - vertex[1])
                    + vertex[0]
        {
            inside = !inside;
        }
        previous = vertex;
    }
    inside
}
