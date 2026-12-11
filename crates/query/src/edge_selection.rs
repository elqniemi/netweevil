//! Edges chosen by position, for changes to the network. The functions look
//! at every edge of the dataset, also at those no profile can use, in one
//! parallel pass over the node and edge columns. They keep no index.

use netweevil_core::{LONG_EDGE_M, TopologyBundle, TopologyNode, geo::EARTH_RADIUS_M};
use rayon::prelude::*;

use crate::avoid::{point_segment_distance_m, segment_touches_polygon};

const METERS_PER_DEGREE: f64 = EARTH_RADIUS_M * std::f64::consts::PI / 180.0;

/// Coordinates of a GeoJSON Polygon: an outer `[lon, lat]` ring and its holes.
pub type PolygonRings = Vec<Vec<[f64; 2]>>;

/// The edges for which `test` holds, ascending. `test` runs on many threads.
pub fn select_edges(topology: &TopologyBundle, test: impl Fn(usize) -> bool + Sync) -> Vec<u32> {
    (0..topology.edge_count())
        .into_par_iter()
        .with_min_len(4096)
        .filter(|&edge| test(edge))
        .map(|edge| edge as u32)
        .collect()
}

/// The edges of which a part lies in one of `polygons`, or with `whole` the
/// edges that lie in one polygon completely.
pub fn edges_in_polygons(
    topology: &TopologyBundle,
    polygons: &[PolygonRings],
    whole: bool,
) -> Vec<u32> {
    let areas = polygons
        .iter()
        .filter(|rings| rings.first().is_some_and(|ring| ring.len() >= 3))
        .map(|rings| (bounds(rings[0].iter().copied()), rings))
        .collect::<Vec<_>>();
    select_edges(topology, |edge| {
        let points = || topology.edge_points(edge).map(|p| [p.lon, p.lat]);
        let edge_bounds = bounds(points());
        areas.iter().any(|(area, rings)| {
            if !overlap(edge_bounds, *area) {
                return false;
            }
            let points = points().collect::<Vec<_>>();
            if whole {
                points.iter().all(|&point| in_polygon(point, rings))
                    && !points
                        .windows(2)
                        .any(|piece| crosses_boundary(piece[0], piece[1], rings))
            } else {
                points
                    .windows(2)
                    .any(|piece| segment_touches_polygon(piece[0], piece[1], rings))
            }
        })
    })
}

/// The edges that come within `radius_m` metres of a position.
pub fn edges_near(topology: &TopologyBundle, lon: f64, lat: f64, radius_m: f64) -> Vec<u32> {
    let lat_reach = radius_m / METERS_PER_DEGREE * 1.01;
    let lon_reach = lat_reach / lat.to_radians().cos().abs().max(0.01);
    let reach = [
        lon - lon_reach,
        lat - lat_reach,
        lon + lon_reach,
        lat + lat_reach,
    ];
    select_edges(topology, |edge| {
        let points = || topology.edge_points(edge);
        if !overlap(bounds(points().map(|p| [p.lon, p.lat])), reach) {
            return false;
        }
        let nodes = points()
            .map(|p| TopologyNode::new(p.lon, p.lat, p.z))
            .collect::<Vec<_>>();
        nodes
            .windows(2)
            .any(|piece| point_segment_distance_m(lon, lat, &piece[0], &piece[1]) <= radius_m)
    })
}

/// The edges whose bounds overlap `[west, south, east, north]`, ascending.
/// It looks at the streets around the box and not at the whole network, so
/// it suits small boxes; [`edges_near`] and [`edges_in_polygons`] scan.
pub fn edges_in_box(topology: &TopologyBundle, area: [f64; 4]) -> Vec<u32> {
    let inside = |edge: u32| {
        let points = topology.edge_points(edge as usize);
        overlap(bounds(points.map(|p| [p.lon, p.lat])), area)
    };
    let Some(index) = &topology.spatial_index else {
        return select_edges(topology, |edge| inside(edge as u32));
    };
    // An edge that enters the box has a node no farther from it than the
    // edge is long.
    let lat_reach = f64::from(LONG_EDGE_M + 1) / METERS_PER_DEGREE * 1.01;
    let widest = area[1].abs().max(area[3].abs()) + lat_reach;
    let lon_reach = lat_reach / widest.to_radians().cos().abs().max(0.01);
    let reach = [
        area[0] - lon_reach,
        area[1] - lat_reach,
        area[2] + lon_reach,
        area[3] + lat_reach,
    ];
    let mut edges = index
        .nodes_around(reach)
        // The cells of the index are larger than the reach.
        .filter(|&node| {
            let node = &topology.nodes[node as usize];
            (reach[0]..=reach[2]).contains(&node.lon())
                && (reach[1]..=reach[3]).contains(&node.lat())
        })
        .flat_map(|node| topology.edges_from(node))
        .chain(topology.long_edges())
        .copied()
        .filter(|&edge| inside(edge))
        .collect::<Vec<_>>();
    edges.sort_unstable();
    edges.dedup();
    edges
}

/// Distance in metres from a position to the straight line between two
/// others.
pub fn distance_to_segment_m(point: [f64; 2], from: [f64; 2], to: [f64; 2]) -> f64 {
    let node = |[lon, lat]: [f64; 2]| TopologyNode::new(lon, lat, f64::NAN);
    point_segment_distance_m(point[0], point[1], &node(from), &node(to))
}

fn in_polygon(point: [f64; 2], rings: &[Vec<[f64; 2]>]) -> bool {
    segment_touches_polygon(point, point, rings)
}

/// Whether a point lies in one of `polygons`.
pub fn point_in_polygons(point: [f64; 2], polygons: &[PolygonRings]) -> bool {
    polygons.iter().any(|rings| in_polygon(point, rings))
}

fn crosses_boundary(a: [f64; 2], b: [f64; 2], rings: &[Vec<[f64; 2]>]) -> bool {
    rings.iter().any(|ring| {
        (0..ring.len()).any(|index| {
            let (c, d) = (ring[index], ring[(index + 1) % ring.len()]);
            let side = |p: [f64; 2], q: [f64; 2], r: [f64; 2]| {
                (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
            };
            side(a, b, c) * side(a, b, d) < 0.0 && side(c, d, a) * side(c, d, b) < 0.0
        })
    })
}

fn bounds(points: impl Iterator<Item = [f64; 2]>) -> [f64; 4] {
    points.fold(
        [
            f64::INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NEG_INFINITY,
        ],
        |[west, south, east, north], [lon, lat]| {
            [west.min(lon), south.min(lat), east.max(lon), north.max(lat)]
        },
    )
}

fn overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}
