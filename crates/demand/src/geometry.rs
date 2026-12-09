//! Planar polygon helpers on WGS84 coordinates: areas in square metres,
//! centroids, clipping against H3 cells and point-in-polygon lookups.
//!
//! Areas use a local equirectangular projection at the latitude of each
//! ring. That is exact enough for buildings and districts; distributions
//! normalize by the sum of the pieces, so totals do not depend on it.

use h3o::{CellIndex, Resolution};
use rustc_hash::FxHashSet;

/// Mean Earth radius in metres.
const EARTH_RADIUS_M: f64 = 6_371_008.8;
const METRES_PER_DEGREE: f64 = EARTH_RADIUS_M * std::f64::consts::PI / 180.0;

/// `[lon, lat]` positions; the first need not be repeated last.
pub type Ring = Vec<[f64; 2]>;

/// One polygon: an outer ring and holes.
#[derive(Debug, Clone, PartialEq)]
pub struct Polygon {
    pub exterior: Ring,
    pub holes: Vec<Ring>,
}

/// Maps degrees to metres around a reference point.
#[derive(Debug, Clone, Copy)]
pub(crate) struct LocalFrame {
    lon0: f64,
    lat0: f64,
    kx: f64,
}

impl LocalFrame {
    pub(crate) fn at(lon0: f64, lat0: f64) -> Self {
        Self {
            lon0,
            lat0,
            kx: METRES_PER_DEGREE * lat0.to_radians().cos(),
        }
    }

    pub(crate) fn project(&self, point: [f64; 2]) -> [f64; 2] {
        [
            (point[0] - self.lon0) * self.kx,
            (point[1] - self.lat0) * METRES_PER_DEGREE,
        ]
    }

    pub(crate) fn unproject(&self, point: [f64; 2]) -> [f64; 2] {
        [
            point[0] / self.kx + self.lon0,
            point[1] / METRES_PER_DEGREE + self.lat0,
        ]
    }
}

/// Signed shoelace area (counter-clockwise positive) and the area moment,
/// of a ring in planar coordinates.
fn planar_moments(ring: &[[f64; 2]]) -> (f64, [f64; 2]) {
    let mut area = 0.0;
    let mut moment = [0.0, 0.0];
    for index in 0..ring.len() {
        let a = ring[index];
        let b = ring[(index + 1) % ring.len()];
        let cross = a[0] * b[1] - b[0] * a[1];
        area += cross;
        moment[0] += (a[0] + b[0]) * cross;
        moment[1] += (a[1] + b[1]) * cross;
    }
    (area / 2.0, [moment[0] / 6.0, moment[1] / 6.0])
}

pub(crate) fn planar_area(ring: &[[f64; 2]]) -> f64 {
    planar_moments(ring).0.abs()
}

impl Polygon {
    pub fn new(exterior: Ring, holes: Vec<Ring>) -> Self {
        Self { exterior, holes }
    }

    pub(crate) fn frame(&self) -> LocalFrame {
        let first = self.exterior.first().copied().unwrap_or([0.0, 0.0]);
        LocalFrame::at(first[0], first[1])
    }

    /// Area in square metres, holes removed.
    pub fn area_m2(&self) -> f64 {
        let frame = self.frame();
        let area = |ring: &Ring| planar_area(&project_ring(&frame, ring));
        (area(&self.exterior) - self.holes.iter().map(area).sum::<f64>()).max(0.0)
    }

    /// Area-weighted centroid; the mean of the vertices for a degenerate
    /// polygon.
    pub fn centroid(&self) -> [f64; 2] {
        let frame = self.frame();
        let mut area = 0.0;
        let mut moment = [0.0, 0.0];
        for (sign, ring) in
            std::iter::once((1.0, &self.exterior)).chain(self.holes.iter().map(|hole| (-1.0, hole)))
        {
            let (ring_area, ring_moment) = planar_moments(&project_ring(&frame, ring));
            // Orient each ring by its role, whatever its winding.
            let orient = sign * ring_area.signum();
            area += orient * ring_area;
            moment[0] += orient * ring_moment[0];
            moment[1] += orient * ring_moment[1];
        }
        if area.abs() < 1e-9 {
            return vertex_mean(&self.exterior);
        }
        frame.unproject([moment[0] / area, moment[1] / area])
    }

    pub fn bbox(&self) -> [f64; 4] {
        bbox_of(self.exterior.iter())
    }

    /// Even-odd test over the outer ring and the holes.
    pub fn contains(&self, point: [f64; 2]) -> bool {
        ring_contains(&self.exterior, point)
            && !self.holes.iter().any(|hole| ring_contains(hole, point))
    }

    /// Area in square metres of the part of the polygon inside `cell`.
    pub fn intersection_area_m2(&self, cell: CellIndex) -> f64 {
        let frame = self.frame();
        let hexagon = project_ring(&frame, &netweevil_h3::cell_ring(cell));
        let clipped =
            |ring: &Ring| planar_area(&clip_convex(&project_ring(&frame, ring), &hexagon));
        (clipped(&self.exterior) - self.holes.iter().map(clipped).sum::<f64>()).max(0.0)
    }

    /// The cells of `resolution` the polygon overlaps, with the area of the
    /// overlap in square metres. Cells with no overlap are left out.
    pub fn cell_overlaps(&self, resolution: Resolution) -> Vec<(CellIndex, f64)> {
        let vertex_cells = self
            .exterior
            .iter()
            .filter_map(|point| netweevil_h3::cell_at(point[0], point[1], resolution))
            .collect::<FxHashSet<_>>();
        if vertex_cells.len() == 1 {
            // A cell is convex: all vertices inside means the polygon is.
            let cell = *vertex_cells.iter().next().expect("one cell");
            return vec![(cell, self.area_m2())];
        }
        // Every cell that overlaps the box has its centre within one cell
        // radius of the box.
        let [min_lon, min_lat, max_lon, max_lat] = self.bbox();
        let pad_lat = 1.5 * resolution.edge_length_m() / METRES_PER_DEGREE;
        let pad_lon = pad_lat
            / min_lat
                .abs()
                .max(max_lat.abs())
                .min(89.0)
                .to_radians()
                .cos();
        let mut candidates = netweevil_h3::cover_bbox(
            [
                min_lon - pad_lon,
                min_lat - pad_lat,
                max_lon + pad_lon,
                max_lat + pad_lat,
            ],
            resolution,
            20_000_000,
        )
        .unwrap_or_default();
        candidates.extend(vertex_cells);
        candidates.sort_unstable();
        candidates.dedup();
        candidates
            .into_iter()
            .filter_map(|cell| {
                let area = self.intersection_area_m2(cell);
                (area > 0.0).then_some((cell, area))
            })
            .collect()
    }
}

fn project_ring(frame: &LocalFrame, ring: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let mut projected = ring
        .iter()
        .map(|point| frame.project(*point))
        .collect::<Vec<_>>();
    if projected.len() > 1 && projected.first() == projected.last() {
        projected.pop();
    }
    projected
}

pub(crate) fn vertex_mean(points: &[[f64; 2]]) -> [f64; 2] {
    let count = points.len().max(1) as f64;
    let sum = points.iter().fold([0.0, 0.0], |sum, point| {
        [sum[0] + point[0], sum[1] + point[1]]
    });
    [sum[0] / count, sum[1] / count]
}

pub(crate) fn bbox_of<'a>(points: impl Iterator<Item = &'a [f64; 2]>) -> [f64; 4] {
    points.fold(
        [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ],
        |bbox, point| {
            [
                bbox[0].min(point[0]),
                bbox[1].min(point[1]),
                bbox[2].max(point[0]),
                bbox[3].max(point[1]),
            ]
        },
    )
}

pub(crate) fn ring_contains(ring: &[[f64; 2]], point: [f64; 2]) -> bool {
    if ring.len() < 3 {
        return false;
    }
    let mut inside = false;
    let mut previous = ring[ring.len() - 1];
    for &current in ring {
        if (current[1] > point[1]) != (previous[1] > point[1])
            && point[0]
                < (previous[0] - current[0]) * (point[1] - current[1]) / (previous[1] - current[1])
                    + current[0]
        {
            inside = !inside;
        }
        previous = current;
    }
    inside
}

/// Sutherland-Hodgman clipping of any simple ring by a convex ring. The
/// result can have edges running along the clip boundary twice, which add
/// no area, so its shoelace area is the area of the intersection.
pub(crate) fn clip_convex(subject: &[[f64; 2]], clip: &[[f64; 2]]) -> Vec<[f64; 2]> {
    let orientation = planar_moments(clip).0.signum();
    let mut output = subject.to_vec();
    for index in 0..clip.len() {
        if output.is_empty() {
            break;
        }
        let a = clip[index];
        let b = clip[(index + 1) % clip.len()];
        let side = |p: [f64; 2]| {
            orientation * ((b[0] - a[0]) * (p[1] - a[1]) - (b[1] - a[1]) * (p[0] - a[0]))
        };
        let input = std::mem::take(&mut output);
        let mut previous = input[input.len() - 1];
        for &current in &input {
            let (sp, sc) = (side(previous), side(current));
            if sc >= 0.0 {
                if sp < 0.0 {
                    output.push(intersect(previous, current, sp, sc));
                }
                output.push(current);
            } else if sp >= 0.0 {
                output.push(intersect(previous, current, sp, sc));
            }
            previous = current;
        }
    }
    output
}

fn intersect(p: [f64; 2], q: [f64; 2], sp: f64, sq: f64) -> [f64; 2] {
    let t = sp / (sp - sq);
    [p[0] + t * (q[0] - p[0]), p[1] + t * (q[1] - p[1])]
}

/// Polygons bucketed on a grid by their boxes, for point lookups.
pub struct PolygonIndex<'a> {
    polygons: Vec<(usize, &'a Polygon, [f64; 4])>,
    origin: [f64; 2],
    cell_size: [f64; 2],
    columns: usize,
    rows: usize,
    buckets: Vec<Vec<u32>>,
}

impl<'a> PolygonIndex<'a> {
    /// Indexes `(key, polygon)` pairs; lookups return the keys.
    pub fn new(polygons: impl IntoIterator<Item = (usize, &'a Polygon)>) -> Self {
        let polygons = polygons
            .into_iter()
            .map(|(key, polygon)| (key, polygon, polygon.bbox()))
            .collect::<Vec<_>>();
        let extent = bbox_of(
            polygons
                .iter()
                .flat_map(|(_, _, bbox)| [[bbox[0], bbox[1]], [bbox[2], bbox[3]]])
                .collect::<Vec<_>>()
                .iter(),
        );
        let side = ((polygons.len() as f64).sqrt().ceil() as usize).clamp(1, 1024);
        let width = (extent[2] - extent[0]).max(1e-9);
        let height = (extent[3] - extent[1]).max(1e-9);
        let mut index = Self {
            origin: [extent[0], extent[1]],
            cell_size: [width / side as f64, height / side as f64],
            columns: side,
            rows: side,
            buckets: vec![Vec::new(); side * side],
            polygons: Vec::new(),
        };
        for (position, (_, _, bbox)) in polygons.iter().enumerate() {
            if !bbox.iter().all(|value| value.is_finite()) {
                continue;
            }
            let (c0, r0) = index.bucket_of([bbox[0], bbox[1]]);
            let (c1, r1) = index.bucket_of([bbox[2], bbox[3]]);
            for row in r0..=r1 {
                for column in c0..=c1 {
                    index.buckets[row * index.columns + column].push(position as u32);
                }
            }
        }
        index.polygons = polygons;
        index
    }

    fn bucket_of(&self, point: [f64; 2]) -> (usize, usize) {
        let column = ((point[0] - self.origin[0]) / self.cell_size[0]).floor();
        let row = ((point[1] - self.origin[1]) / self.cell_size[1]).floor();
        (
            (column.max(0.0) as usize).min(self.columns - 1),
            (row.max(0.0) as usize).min(self.rows - 1),
        )
    }

    /// The key of the first indexed polygon (in input order) containing
    /// `point`.
    pub fn find(&self, point: [f64; 2]) -> Option<usize> {
        if self.polygons.is_empty() {
            return None;
        }
        let (column, row) = self.bucket_of(point);
        self.buckets[row * self.columns + column]
            .iter()
            .map(|position| &self.polygons[*position as usize])
            .find(|(_, polygon, bbox)| {
                point[0] >= bbox[0]
                    && point[0] <= bbox[2]
                    && point[1] >= bbox[1]
                    && point[1] <= bbox[3]
                    && polygon.contains(point)
            })
            .map(|(key, _, _)| *key)
    }
}

/// Splits rings into polygons: each ring that lies inside another is a
/// hole of the smallest ring containing it.
pub fn polygons_from_rings(outer: Vec<Ring>, inner: Vec<Ring>) -> Vec<Polygon> {
    let mut polygons = outer
        .into_iter()
        .filter(|ring| ring.len() >= 3)
        .map(|ring| Polygon::new(ring, Vec::new()))
        .collect::<Vec<_>>();
    for hole in inner.into_iter().filter(|ring| ring.len() >= 3) {
        let probe = vertex_mean(&hole);
        let owner = polygons
            .iter()
            .enumerate()
            .filter(|(_, polygon)| ring_contains(&polygon.exterior, probe))
            .min_by(|a, b| a.1.area_m2().total_cmp(&b.1.area_m2()))
            .map(|(index, _)| index);
        if let Some(owner) = owner {
            polygons[owner].holes.push(hole);
        }
    }
    polygons
}
