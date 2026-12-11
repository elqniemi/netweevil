//! Finds ways along tracks. The street graph has no rail, so the tracks come
//! from the OSM file of the dataset as a network of their own.

use std::cmp::Ordering;
use std::collections::{BinaryHeap, HashMap};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, ensure};
use netweevil_ingest::{OsmFeatureGeometry, OsmFeatureQuery, OsmTagFilter, scan_osm_features};
use serde::{Deserialize, Serialize};

use crate::running::distance_m;

const SCHEMA_VERSION: u32 = 1;
/// Cells of the point grid, in degrees.
const CELL_DEG: f64 = 0.01;
/// A stop can use every track up to here, and the nearest one up to
/// [`MAX_STOP_M`].
const STOP_M: f64 = 300.0;
const MAX_STOP_M: f64 = 3_000.0;
/// The way from the stop to the track counts more than the same way on it.
const OFF_TRACK: f64 = 5.0;
/// Sharpest turn of a vehicle between two pieces of track, as its cosine
/// (75 degrees). A train cannot turn back on a switch.
const SHARPEST_TURN: f64 = 0.26;

/// Tracks of trains, trams and metros as a graph of their points.
#[derive(Serialize, Deserialize)]
pub struct TrackNetwork {
    schema_version: u32,
    points: Vec<[f64; 2]>,
    /// Neighbours of point `i`: `targets[offsets[i]..offsets[i + 1]]`.
    offsets: Vec<u32>,
    targets: Vec<u32>,
    #[serde(skip)]
    grid: HashMap<(i32, i32), Vec<u32>>,
}

#[derive(PartialEq)]
struct Open {
    /// Cost so far with the straight rest of the way.
    total: f64,
    cost: f64,
    /// Piece of track, as a position in `targets`.
    piece: u32,
}

impl Eq for Open {}

impl Ord for Open {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .total
            .total_cmp(&self.total)
            .then(other.piece.cmp(&self.piece))
    }
}

impl PartialOrd for Open {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

fn cell(place: [f64; 2]) -> (i32, i32) {
    let index = |value: f64| (value / CELL_DEG).floor() as i32;
    (index(place[0]), index(place[1]))
}

impl TrackNetwork {
    /// Reads the tracks in use from an OSM PBF file.
    pub fn from_osm(path: &Path) -> Result<Self> {
        let filter = "railway=rail,light_rail,subway,tram,narrow_gauge,monorail,funicular";
        let query = OsmFeatureQuery {
            filters: vec![OsmTagFilter::parse(filter)?],
            keep_tags: Vec::new(),
        };
        let scan = scan_osm_features(path, &query)?;
        let lines = scan
            .features
            .iter()
            .filter_map(|feature| match &feature.geometry {
                OsmFeatureGeometry::Line(points) => Some(
                    points
                        .iter()
                        .map(|(lon, lat)| [*lon, *lat])
                        .collect::<Vec<_>>(),
                ),
                _ => None,
            });
        Self::from_lines(lines)
    }

    /// Joins lines where they have a point in common.
    pub fn from_lines(lines: impl IntoIterator<Item = Vec<[f64; 2]>>) -> Result<Self> {
        let mut numbers = HashMap::<(i64, i64), u32>::new();
        let mut points = Vec::new();
        let mut pairs = Vec::new();
        for line in lines {
            let mut before = None;
            for point in line {
                let key = point.map(|value| (value * 1e7).round() as i64);
                let number = *numbers.entry((key[0], key[1])).or_insert_with(|| {
                    points.push(point);
                    points.len() as u32 - 1
                });
                if let Some(before) = before.filter(|before| *before != number) {
                    pairs.push((before, number));
                    pairs.push((number, before));
                }
                before = Some(number);
            }
        }
        ensure!(!pairs.is_empty(), "the dataset has no tracks");
        pairs.sort_unstable();
        pairs.dedup();
        let mut offsets = vec![0_u32; points.len() + 1];
        for (from, _) in &pairs {
            offsets[*from as usize + 1] += 1;
        }
        for index in 1..offsets.len() {
            offsets[index] += offsets[index - 1];
        }
        let mut network = Self {
            schema_version: SCHEMA_VERSION,
            points,
            offsets,
            targets: pairs.into_iter().map(|(_, to)| to).collect(),
            grid: HashMap::new(),
        };
        network.fill_grid();
        Ok(network)
    }

    fn fill_grid(&mut self) {
        for (point, number) in self.points.iter().zip(0..) {
            self.grid.entry(cell(*point)).or_default().push(number);
        }
    }

    pub fn point_count(&self) -> usize {
        self.points.len()
    }

    pub fn write(&self, path: &Path) -> Result<()> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        let part = path.with_extension("part");
        fs::write(&part, bincode::serialize(self)?)
            .with_context(|| format!("writing {}", part.display()))?;
        fs::rename(&part, path).with_context(|| format!("writing {}", path.display()))
    }

    pub fn read(path: &Path) -> Result<Self> {
        let raw = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        let mut network = bincode::deserialize::<Self>(&raw)
            .with_context(|| format!("{} is not a track network", path.display()))?;
        ensure!(
            network.schema_version == SCHEMA_VERSION,
            "{} is of another version; build the tracks again",
            path.display()
        );
        network.fill_grid();
        Ok(network)
    }

    /// Points for a stop with their distance: all that are near, else the
    /// nearest one.
    fn near(&self, place: [f64; 2]) -> Vec<(u32, f64)> {
        let scale = place[1].to_radians().cos().max(0.05);
        let within = |limit_m: f64| {
            let rows = (limit_m / 111_000.0 / CELL_DEG).ceil() as i32;
            let columns = (limit_m / 111_000.0 / CELL_DEG / scale).ceil() as i32;
            let (x, y) = cell(place);
            let cells = (x - columns..=x + columns)
                .flat_map(|x| (y - rows..=y + rows).map(move |y| (x, y)));
            let points = cells.filter_map(|cell| self.grid.get(&cell)).flatten();
            let points =
                points.map(|point| (*point, distance_m(place, self.points[*point as usize])));
            points
                .filter(|(_, distance)| *distance <= limit_m)
                .collect::<Vec<_>>()
        };
        let near = within(STOP_M);
        if !near.is_empty() {
            return near;
        }
        let nearest = within(MAX_STOP_M)
            .into_iter()
            .min_by(|a, b| a.1.total_cmp(&b.1));
        nearest.into_iter().collect()
    }

    fn pieces(&self, point: u32) -> std::ops::Range<u32> {
        self.offsets[point as usize]..self.offsets[point as usize + 1]
    }

    fn turns(&self, from: u32, at: u32, to: u32) -> bool {
        let [a, b, c] = [from, at, to].map(|point| self.points[point as usize]);
        let scale = b[1].to_radians().cos();
        let first = [(b[0] - a[0]) * scale, b[1] - a[1]];
        let second = [(c[0] - b[0]) * scale, c[1] - b[1]];
        let product = first[0] * second[0] + first[1] * second[1];
        let lengths = first[0].hypot(first[1]) * second[0].hypot(second[1]);
        lengths == 0.0 || product / lengths >= SHARPEST_TURN
    }

    /// The shortest way along the tracks, with both places as its ends.
    pub fn find(&self, from: [f64; 2], to: [f64; 2]) -> Result<Vec<[f64; 2]>> {
        let starts = self.near(from);
        ensure!(!starts.is_empty(), "no track within 3 km of the first stop");
        let ends = self.near(to).into_iter().collect::<HashMap<_, _>>();
        ensure!(!ends.is_empty(), "no track within 3 km of the second stop");
        let rest = |point: u32| distance_m(self.points[point as usize], to);
        // The cost of each piece of track and the piece before it. A piece
        // and not a point is the state, because the way on depends on where
        // the vehicle comes from.
        let mut best = HashMap::<u32, (f64, u32, u32)>::new();
        let mut open = BinaryHeap::new();
        let mut done = None::<(f64, u32)>;
        let step = |point: u32, piece: u32| {
            let next = self.points[self.targets[piece as usize] as usize];
            distance_m(self.points[point as usize], next)
        };
        for (point, distance) in starts {
            for piece in self.pieces(point) {
                let cost = distance * OFF_TRACK + step(point, piece);
                let known = best.get(&piece).map_or(f64::INFINITY, |known| known.0);
                if cost < known {
                    best.insert(piece, (cost, u32::MAX, point));
                    let total = cost + rest(self.targets[piece as usize]);
                    open.push(Open { total, cost, piece });
                }
            }
        }
        while let Some(Open { total, cost, piece }) = open.pop() {
            if done.is_some_and(|done| total >= done.0) {
                break;
            }
            let (known, _, start) = best[&piece];
            if cost > known {
                continue;
            }
            let point = self.targets[piece as usize];
            if let Some(distance) = ends.get(&point) {
                let whole = cost + distance * OFF_TRACK;
                if done.is_none_or(|done| whole < done.0) {
                    done = Some((whole, piece));
                }
            }
            for next in self.pieces(point) {
                if !self.turns(start, point, self.targets[next as usize]) {
                    continue;
                }
                let cost = cost + step(point, next);
                if best.get(&next).is_none_or(|known| cost < known.0) {
                    best.insert(next, (cost, piece, point));
                    let total = cost + rest(self.targets[next as usize]);
                    open.push(Open {
                        total,
                        cost,
                        piece: next,
                    });
                }
            }
        }
        let (_, mut piece) = done.context("the tracks do not join the two stops")?;
        let mut points = vec![to];
        loop {
            let (_, before, start) = best[&piece];
            points.push(self.points[self.targets[piece as usize] as usize]);
            if before == u32::MAX {
                points.push(self.points[start as usize]);
                break;
            }
            piece = before;
        }
        points.push(from);
        points.reverse();
        points.dedup();
        Ok(points)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_train_does_not_turn_back_on_a_switch() {
        // Two tracks meet at [6.02, 53.0] from the west; the end is on the
        // second one, which only a train from the east reaches. A longer
        // curve leads there too.
        let main = [[6.0, 53.0], [6.01, 53.0], [6.02, 53.0], [6.03, 53.0]];
        let back = [[6.02, 53.0], [6.005, 53.004]];
        let curve = [
            [6.03, 53.0],
            [6.035, 53.002],
            [6.036, 53.003],
            [6.035, 53.004],
            [6.03, 53.006],
            [6.02, 53.0065],
            [6.01, 53.006],
            [6.005, 53.004],
        ];
        let network =
            TrackNetwork::from_lines([main.to_vec(), back.to_vec(), curve.to_vec()]).unwrap();
        let way = network.find([6.0, 53.0], [6.005, 53.004]).unwrap();
        assert!(way.contains(&[6.036, 53.003]), "{way:?}");
        let straight = network.find([6.0, 53.0], [6.03, 53.0]).unwrap();
        assert_eq!(straight, main);
        assert!(network.find([6.0, 53.0], [7.0, 53.0]).is_err());
    }
}
