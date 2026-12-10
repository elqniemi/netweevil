//! The area that a GTFS filter keeps: a bounding box, polygons, or the cells
//! that hold the nodes of a street network, each with a margin in metres.

use std::collections::HashSet;

use anyhow::{Result, bail, ensure};
use serde_json::Value;

const METRES_PER_DEGREE_LAT: f64 = 110_540.0;
const METRES_PER_DEGREE_LON: f64 = 111_320.0;

/// Smallest cell of a point cover, in metres.
const MIN_COVER_CELL_M: f64 = 250.0;

/// An area with a margin. A point is in the region when it is in the area or
/// at most `buffer_m` metres from it.
#[derive(Debug, Clone)]
pub struct GtfsRegion {
    shape: RegionShape,
    buffer_m: f64,
    /// `[west, south, east, north]` of the area with its margin. No point
    /// outside this box is in the region.
    bounds: [f64; 4],
}

#[derive(Debug, Clone)]
enum RegionShape {
    Bbox([f64; 4]),
    Polygons(Vec<Polygon>),
    Cover(PointCover),
}

/// Rings of `[lon, lat]`; the first is the outer ring, the others are holes.
#[derive(Debug, Clone)]
struct Polygon {
    rings: Vec<Vec<[f64; 2]>>,
}

/// Grid cells that hold one or more points.
#[derive(Debug, Clone)]
struct PointCover {
    cells: HashSet<(i32, i32)>,
    cell_lon: f64,
    cell_lat: f64,
}

fn lon_scale(lat: f64) -> f64 {
    METRES_PER_DEGREE_LON * lat.to_radians().cos().max(0.01)
}

fn check_buffer(buffer_m: f64) -> Result<()> {
    ensure!(
        buffer_m.is_finite() && buffer_m >= 0.0,
        "buffer_m must be zero or more"
    );
    Ok(())
}

fn expand(bounds: [f64; 4], buffer_m: f64) -> [f64; 4] {
    let lat = bounds[1].abs().max(bounds[3].abs()).min(89.0);
    let d_lat = buffer_m / METRES_PER_DEGREE_LAT;
    let d_lon = buffer_m / lon_scale(lat);
    [
        bounds[0] - d_lon,
        bounds[1] - d_lat,
        bounds[2] + d_lon,
        bounds[3] + d_lat,
    ]
}

impl GtfsRegion {
    /// The box `[west, south, east, north]` in degrees.
    pub fn bbox(bbox: [f64; 4], buffer_m: f64) -> Result<Self> {
        check_buffer(buffer_m)?;
        let [west, south, east, north] = bbox;
        ensure!(
            bbox.iter().all(|value| value.is_finite()) && west < east && south < north,
            "the box is [west, south, east, north] in degrees, with west < east and south < north"
        );
        Ok(Self {
            shape: RegionShape::Bbox(bbox),
            buffer_m,
            bounds: expand(bbox, buffer_m),
        })
    }

    /// The polygons of a GeoJSON value: a `Polygon` or `MultiPolygon`
    /// geometry, a `Feature`, a `FeatureCollection` or a
    /// `GeometryCollection`. Coordinates are WGS84 `[lon, lat]`.
    pub fn geojson(value: &Value, buffer_m: f64) -> Result<Self> {
        check_buffer(buffer_m)?;
        let mut polygons = Vec::new();
        collect_polygons(value, &mut polygons)?;
        ensure!(
            !polygons.is_empty(),
            "the GeoJSON has no Polygon or MultiPolygon geometry"
        );
        let mut bounds = [f64::INFINITY, f64::INFINITY, -f64::INFINITY, -f64::INFINITY];
        for point in polygons.iter().flat_map(|polygon| polygon.rings[0].iter()) {
            bounds[0] = bounds[0].min(point[0]);
            bounds[1] = bounds[1].min(point[1]);
            bounds[2] = bounds[2].max(point[0]);
            bounds[3] = bounds[3].max(point[1]);
        }
        Ok(Self {
            shape: RegionShape::Polygons(polygons),
            buffer_m,
            bounds: expand(bounds, buffer_m),
        })
    }

    /// The grid cells that hold the given `(lon, lat)` points, for example
    /// the nodes of a street network. The cell is 250 m, or a quarter of the
    /// margin when that is larger, so the edge of the region is exact to one
    /// cell.
    pub fn points(points: impl IntoIterator<Item = (f64, f64)>, buffer_m: f64) -> Result<Self> {
        check_buffer(buffer_m)?;
        let cell_m = MIN_COVER_CELL_M.max(buffer_m / 4.0);
        let mut cover = None::<PointCover>;
        let mut bounds = [f64::INFINITY, f64::INFINITY, -f64::INFINITY, -f64::INFINITY];
        for (lon, lat) in points {
            if !lon.is_finite() || !lat.is_finite() {
                continue;
            }
            let cover = cover.get_or_insert_with(|| PointCover {
                cells: HashSet::new(),
                cell_lon: cell_m / lon_scale(lat),
                cell_lat: cell_m / METRES_PER_DEGREE_LAT,
            });
            cover.cells.insert(cover.cell(lon, lat));
            bounds[0] = bounds[0].min(lon);
            bounds[1] = bounds[1].min(lat);
            bounds[2] = bounds[2].max(lon);
            bounds[3] = bounds[3].max(lat);
        }
        let Some(cover) = cover else {
            bail!("the region has no points");
        };
        // A point in a cell is up to one cell from the node of the cell.
        let bounds = expand(
            [
                bounds[0] - cover.cell_lon,
                bounds[1] - cover.cell_lat,
                bounds[2] + cover.cell_lon,
                bounds[3] + cover.cell_lat,
            ],
            buffer_m,
        );
        Ok(Self {
            shape: RegionShape::Cover(cover),
            buffer_m,
            bounds,
        })
    }

    pub fn buffer_m(&self) -> f64 {
        self.buffer_m
    }

    /// `[west, south, east, north]` of the area with its margin.
    pub fn bounds(&self) -> [f64; 4] {
        self.bounds
    }

    pub fn contains(&self, lon: f64, lat: f64) -> bool {
        if !lon.is_finite()
            || !lat.is_finite()
            || lon < self.bounds[0]
            || lat < self.bounds[1]
            || lon > self.bounds[2]
            || lat > self.bounds[3]
        {
            return false;
        }
        match &self.shape {
            RegionShape::Bbox([west, south, east, north]) => {
                let dx = (lon.clamp(*west, *east) - lon) * lon_scale(lat);
                let dy = (lat.clamp(*south, *north) - lat) * METRES_PER_DEGREE_LAT;
                dx * dx + dy * dy <= self.buffer_m * self.buffer_m
            }
            RegionShape::Polygons(polygons) => polygons
                .iter()
                .any(|polygon| polygon.contains(lon, lat, self.buffer_m)),
            RegionShape::Cover(cover) => cover.contains(lon, lat, self.buffer_m),
        }
    }
}

impl Polygon {
    fn contains(&self, lon: f64, lat: f64, buffer_m: f64) -> bool {
        // Even-odd over all rings: inside the outer ring and in no hole.
        let mut inside = false;
        for ring in &self.rings {
            for (a, b) in ring_segments(ring) {
                if (a[1] > lat) != (b[1] > lat)
                    && lon < (b[0] - a[0]) * (lat - a[1]) / (b[1] - a[1]) + a[0]
                {
                    inside = !inside;
                }
            }
        }
        if inside || buffer_m <= 0.0 {
            return inside;
        }
        let scale = lon_scale(lat);
        let limit = buffer_m * buffer_m;
        self.rings.iter().any(|ring| {
            ring_segments(ring).any(|(a, b)| {
                let ax = (a[0] - lon) * scale;
                let ay = (a[1] - lat) * METRES_PER_DEGREE_LAT;
                let bx = (b[0] - lon) * scale;
                let by = (b[1] - lat) * METRES_PER_DEGREE_LAT;
                segment_distance_sq(ax, ay, bx, by) <= limit
            })
        })
    }
}

fn ring_segments(ring: &[[f64; 2]]) -> impl Iterator<Item = ([f64; 2], [f64; 2])> + '_ {
    (0..ring.len()).map(|index| (ring[index], ring[(index + 1) % ring.len()]))
}

/// Squared distance from the origin to the segment `a`-`b`.
fn segment_distance_sq(ax: f64, ay: f64, bx: f64, by: f64) -> f64 {
    let (dx, dy) = (bx - ax, by - ay);
    let length_sq = dx * dx + dy * dy;
    let t = if length_sq > 0.0 {
        (-(ax * dx + ay * dy) / length_sq).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let (x, y) = (ax + t * dx, ay + t * dy);
    x * x + y * y
}

impl PointCover {
    fn cell(&self, lon: f64, lat: f64) -> (i32, i32) {
        (
            (lon / self.cell_lon).floor() as i32,
            (lat / self.cell_lat).floor() as i32,
        )
    }

    fn contains(&self, lon: f64, lat: f64, buffer_m: f64) -> bool {
        let (cx, cy) = self.cell(lon, lat);
        if self.cells.contains(&(cx, cy)) {
            return true;
        }
        if buffer_m <= 0.0 {
            return false;
        }
        let scale = lon_scale(lat);
        let reach_x = (buffer_m / (self.cell_lon * scale)).ceil() as i32 + 1;
        let reach_y = (buffer_m / (self.cell_lat * METRES_PER_DEGREE_LAT)).ceil() as i32 + 1;
        let limit = buffer_m * buffer_m;
        for y in (cy - reach_y)..=(cy + reach_y) {
            let south = y as f64 * self.cell_lat;
            let dy = (lat.clamp(south, south + self.cell_lat) - lat) * METRES_PER_DEGREE_LAT;
            if dy * dy > limit {
                continue;
            }
            for x in (cx - reach_x)..=(cx + reach_x) {
                if !self.cells.contains(&(x, y)) {
                    continue;
                }
                let west = x as f64 * self.cell_lon;
                let dx = (lon.clamp(west, west + self.cell_lon) - lon) * scale;
                if dx * dx + dy * dy <= limit {
                    return true;
                }
            }
        }
        false
    }
}

fn collect_polygons(value: &Value, out: &mut Vec<Polygon>) -> Result<()> {
    match value.get("type").and_then(Value::as_str) {
        Some("FeatureCollection") => {
            for feature in array(value.get("features"), "features")? {
                collect_polygons(feature, out)?;
            }
        }
        Some("Feature") => match value.get("geometry") {
            Some(geometry) if !geometry.is_null() => collect_polygons(geometry, out)?,
            _ => {}
        },
        Some("GeometryCollection") => {
            for geometry in array(value.get("geometries"), "geometries")? {
                collect_polygons(geometry, out)?;
            }
        }
        Some("Polygon") => out.push(polygon(value.get("coordinates"))?),
        Some("MultiPolygon") => {
            for coordinates in array(value.get("coordinates"), "coordinates")? {
                out.push(polygon(Some(coordinates))?);
            }
        }
        // Points and lines carry no area.
        Some(_) => {}
        None => bail!("the region is not GeoJSON: it has no `type`"),
    }
    Ok(())
}

fn array<'a>(value: Option<&'a Value>, name: &str) -> Result<&'a Vec<Value>> {
    match value.and_then(Value::as_array) {
        Some(items) => Ok(items),
        None => bail!("the GeoJSON `{name}` member is not an array"),
    }
}

fn polygon(coordinates: Option<&Value>) -> Result<Polygon> {
    let mut rings = Vec::new();
    for ring in array(coordinates, "coordinates")? {
        let mut points = Vec::new();
        for position in array(Some(ring), "coordinates")? {
            let lon = position.get(0).and_then(Value::as_f64);
            let lat = position.get(1).and_then(Value::as_f64);
            match (lon, lat) {
                (Some(lon), Some(lat)) if lon.is_finite() && lat.is_finite() => {
                    points.push([lon, lat]);
                }
                _ => bail!("a GeoJSON position is not [lon, lat]"),
            }
        }
        ensure!(
            points.len() >= 3,
            "a GeoJSON ring has fewer than 3 positions"
        );
        rings.push(points);
    }
    ensure!(!rings.is_empty(), "a GeoJSON polygon has no ring");
    Ok(Polygon { rings })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_box_keeps_points_inside_its_margin() {
        let region = GtfsRegion::bbox([6.0, 53.0, 6.1, 53.1], 1000.0).unwrap();
        assert!(region.contains(6.05, 53.05));
        // 0.01 degrees of longitude at latitude 53 is about 670 m.
        assert!(region.contains(6.11, 53.05));
        assert!(!region.contains(6.12, 53.05));
        // 0.01 degrees of latitude is about 1105 m.
        assert!(!region.contains(6.05, 53.11));
        assert!(GtfsRegion::bbox([6.1, 53.0, 6.0, 53.1], 0.0).is_err());
        assert!(GtfsRegion::bbox([6.0, 53.0, 6.1, 53.1], -1.0).is_err());
    }

    #[test]
    fn a_polygon_with_a_hole_and_a_margin() {
        let geometry = json!({
            "type": "Feature",
            "geometry": {"type": "Polygon", "coordinates": [
                [[6.0, 53.0], [6.3, 53.0], [6.3, 53.3], [6.0, 53.3], [6.0, 53.0]],
                [[6.1, 53.1], [6.2, 53.1], [6.2, 53.2], [6.1, 53.2], [6.1, 53.1]]
            ]}
        });
        let exact = GtfsRegion::geojson(&geometry, 0.0).unwrap();
        assert!(exact.contains(6.05, 53.05));
        assert!(!exact.contains(6.15, 53.15), "the hole is outside");
        assert!(!exact.contains(6.31, 53.05));
        let wide = GtfsRegion::geojson(&geometry, 1000.0).unwrap();
        assert!(wide.contains(6.31, 53.05), "670 m east of the outer ring");
        assert!(!wide.contains(6.33, 53.05), "2 km east of the outer ring");
        assert!(wide.contains(6.105, 53.15), "335 m inside the hole");
        assert!(!wide.contains(6.15, 53.15), "the middle of the hole");
    }

    #[test]
    fn multipolygons_and_collections_are_read() {
        let collection = json!({"type": "FeatureCollection", "features": [
            {"type": "Feature", "geometry": {"type": "MultiPolygon", "coordinates": [
                [[[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0], [0.0, 0.0]]],
                [[[5.0, 5.0], [6.0, 5.0], [6.0, 6.0], [5.0, 6.0], [5.0, 5.0]]]
            ]}},
            {"type": "Feature", "geometry": {"type": "Point", "coordinates": [9.0, 9.0]}}
        ]});
        let region = GtfsRegion::geojson(&collection, 0.0).unwrap();
        assert!(region.contains(0.5, 0.5));
        assert!(region.contains(5.5, 5.5));
        assert!(!region.contains(3.0, 3.0));
        assert!(!region.contains(9.0, 9.0));
        assert!(
            GtfsRegion::geojson(&json!({"type": "Point", "coordinates": [1, 2]}), 0.0).is_err()
        );
        assert!(GtfsRegion::geojson(&json!({"coordinates": []}), 0.0).is_err());
    }

    #[test]
    fn a_point_cover_follows_the_points() {
        // Nodes along latitude 53 from lon 6.00 to 6.10, every ~67 m.
        let nodes = (0..=100).map(|step| (6.0 + step as f64 * 0.001, 53.0));
        let exact = GtfsRegion::points(nodes.clone(), 0.0).unwrap();
        assert!(exact.contains(6.05, 53.0));
        assert!(!exact.contains(6.05, 53.01), "1.1 km north of the nodes");
        let wide = GtfsRegion::points(nodes, 2000.0).unwrap();
        assert!(wide.contains(6.05, 53.01));
        assert!(wide.contains(6.12, 53.0), "1.3 km east of the last node");
        assert!(!wide.contains(6.05, 53.03), "3.3 km north of the nodes");
        assert!(!wide.contains(6.15, 53.0), "3.3 km east of the last node");
        assert!(GtfsRegion::points(std::iter::empty(), 0.0).is_err());
    }
}
