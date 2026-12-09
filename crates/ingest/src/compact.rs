//! Network compaction: removes shape nodes within a distance tolerance.
//!
//! A topology has one node per source vertex and one edge per pair of
//! consecutive vertices, so most nodes only bend a way between two
//! junctions. Compaction removes such a *shape node* when the straight edge
//! that replaces its two segments stays within the tolerance of the source
//! geometry, and merges the segments into one edge. Everything stored per
//! node and per edge (topology, acceleration hierarchy, compiled profiles,
//! search state) shrinks with the node and edge counts.
//!
//! What never changes:
//!
//! - Nodes where edges join or end: every node used by more than one way,
//!   used twice by one way, or at the end of a way stays, at its source
//!   position. The network between those nodes has the same connectivity.
//! - Traffic-signal nodes, motorway-junction nodes and turn-restriction via
//!   nodes stay, so turn restrictions and signal penalties are unchanged.
//! - A merged edge carries the summed lengths, ascents, descents and
//!   durations of the segments it replaces, measured on the source
//!   geometry, and their steepest grades.
//!
//! What changes: the removed nodes, and the position of the geometry between
//! kept nodes, by at most the tolerance (Douglas-Peucker in three
//! dimensions where the source has heights). A simplification that would
//! make two edges cross that did not cross before, or stop crossing, is
//! undone.

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use netweevil_core::geo::EARTH_RADIUS_M;

use crate::pbf::IdIndex;
use crate::restrictions::{TurnRestrictionCandidate, ViaSpec};
use crate::scan::ScanOutput;

/// Largest accepted tolerance. Beyond it edges cut corners by more than a
/// carriageway and snapping no longer finds the right street.
pub const MAX_COMPACTION_TOLERANCE_M: f64 = 100.0;

/// Tolerance used when compaction is requested without one.
pub const DEFAULT_COMPACTION_TOLERANCE_M: f64 = 1.0;

/// Import option: remove shape nodes whose removal moves the geometry by
/// at most `tolerance_m` metres. Zero removes only nodes that lie exactly on
/// the line between their neighbours.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CompactionOptions {
    pub tolerance_m: f64,
}

impl Default for CompactionOptions {
    fn default() -> Self {
        Self {
            tolerance_m: DEFAULT_COMPACTION_TOLERANCE_M,
        }
    }
}

impl CompactionOptions {
    pub fn validate(&self) -> anyhow::Result<()> {
        if !self.tolerance_m.is_finite()
            || !(0.0..=MAX_COMPACTION_TOLERANCE_M).contains(&self.tolerance_m)
        {
            anyhow::bail!(
                "compaction tolerance must be between 0 and {MAX_COMPACTION_TOLERANCE_M} metres"
            );
        }
        Ok(())
    }
}

/// The shape nodes one build removes.
#[derive(Debug, Clone, Default)]
pub(crate) struct ShapeNodeRemoval {
    pub(crate) tolerance_m: f64,
    /// Source ids of the removed nodes.
    pub(crate) removed: IdIndex,
    /// Nodes that are not pinned and so could be removed.
    pub(crate) candidate_node_count: u64,
    /// Nodes kept because their removal would have changed which edges
    /// cross.
    pub(crate) crossing_restored_node_count: u64,
    /// Largest distance of a removed node from the edge that replaces it.
    pub(crate) max_deviation_m: f64,
}

impl ShapeNodeRemoval {
    /// The ids of `sorted_ids` that stay.
    pub(crate) fn kept_ids(&self, sorted_ids: &[i64]) -> Vec<i64> {
        sorted_ids
            .iter()
            .copied()
            .filter(|id| !self.removed.contains(*id))
            .collect()
    }

    /// Plans the removal for a scan, whose node table holds every source
    /// node.
    pub(crate) fn plan_scan(scan: &ScanOutput, options: CompactionOptions) -> Self {
        let ways = scan
            .pending_ways
            .iter()
            .map(|way| way.node_ids.as_slice())
            .collect::<Vec<_>>();
        let coords = scan.node_coords.values().as_slice();
        plan(PlanInput {
            ways: &ways,
            node_count: scan.node_coords.len(),
            position: &|id| scan.node_coords.position(id),
            coord: &|position| coords[position],
            pinned: pinned_ids(
                &scan.traffic_signal_nodes,
                scan.junction_nodes.keys().copied(),
                &scan.restriction_candidates,
            ),
            tolerance_m: options.tolerance_m,
        })
    }
}

/// Ids that stay whatever their geometry: signals, motorway junctions and
/// restriction via nodes.
pub(crate) fn pinned_ids<'a>(
    traffic_signals: &FxHashSet<i64>,
    junction_nodes: impl Iterator<Item = i64>,
    restrictions: impl IntoIterator<Item = &'a TurnRestrictionCandidate>,
) -> Vec<i64> {
    let mut pinned = traffic_signals.iter().copied().collect::<Vec<_>>();
    pinned.extend(junction_nodes);
    pinned.extend(
        restrictions
            .into_iter()
            .filter_map(|candidate| match candidate.via {
                ViaSpec::Node(id) => Some(id),
                ViaSpec::Ways(_) => None,
            }),
    );
    pinned
}

pub(crate) struct PlanInput<'a> {
    /// Node id lists of the routable ways.
    pub(crate) ways: &'a [&'a [i64]],
    pub(crate) node_count: usize,
    /// Position of a node id in the coordinate table.
    pub(crate) position: &'a (dyn Fn(i64) -> Option<usize> + Sync),
    /// Longitude, latitude and height of the node at a position.
    pub(crate) coord: &'a (dyn Fn(usize) -> (f64, f64, f64) + Sync),
    pub(crate) pinned: Vec<i64>,
    pub(crate) tolerance_m: f64,
}

const NO_POSITION: u32 = u32::MAX;

/// One way during planning.
struct WayPlan {
    /// Coordinate-table position per way node, or [`NO_POSITION`].
    positions: Vec<u32>,
    /// Whether each way node stays.
    keep: Vec<bool>,
    /// Way nodes that may be removed.
    free: Vec<bool>,
}

/// A run of a way between two consecutive kept nodes, by way-node index.
#[derive(Clone, Copy)]
struct Span {
    way: u32,
    start: u32,
    end: u32,
}

pub(crate) fn plan(input: PlanInput<'_>) -> ShapeNodeRemoval {
    let PlanInput {
        ways,
        node_count,
        position,
        coord,
        pinned,
        tolerance_m,
    } = input;
    assert!(
        node_count < NO_POSITION as usize,
        "node positions fit in u32"
    );

    // A node is a candidate when exactly one way uses it, once.
    let positions = ways
        .par_iter()
        .map(|way| {
            way.iter()
                .map(|id| position(*id).map_or(NO_POSITION, |position| position as u32))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let mut uses = vec![0_u8; node_count];
    for way in &positions {
        for &position in way {
            if position != NO_POSITION {
                let count = &mut uses[position as usize];
                *count = count.saturating_add(1);
            }
        }
    }
    for id in pinned {
        if let Some(position) = position(id) {
            uses[position] = u8::MAX;
        }
    }

    let mut plans = positions
        .into_par_iter()
        .map(|positions| {
            let last = positions.len().saturating_sub(1);
            let free = (0..positions.len())
                .map(|index| {
                    let position = positions[index];
                    index != 0
                        && index != last
                        && position != NO_POSITION
                        && uses[position as usize] == 1
                        // A neighbour without coordinates breaks the way
                        // there, which makes this node an end.
                        && positions[index - 1] != NO_POSITION
                        && positions[index + 1] != NO_POSITION
                })
                .collect::<Vec<_>>();
            WayPlan {
                keep: free.iter().map(|free| !free).collect(),
                positions,
                free,
            }
        })
        .collect::<Vec<_>>();
    drop(uses);
    let candidate_node_count = plans
        .iter()
        .map(|plan| plan.free.iter().filter(|free| **free).count() as u64)
        .sum();

    // Douglas-Peucker over each run of free nodes between two kept ones.
    let max_deviation_m = plans
        .par_iter_mut()
        .map(|plan| simplify_way(plan, coord, tolerance_m))
        .reduce(|| 0.0, f64::max);

    let crossing_restored_node_count = restore_changed_crossings(&mut plans, coord);

    let mut removed = Vec::new();
    for (way, plan) in ways.iter().zip(&plans) {
        for (id, keep) in way.iter().zip(&plan.keep) {
            if !keep {
                removed.push(*id);
            }
        }
    }
    ShapeNodeRemoval {
        tolerance_m,
        removed: IdIndex::new(removed),
        candidate_node_count,
        crossing_restored_node_count,
        max_deviation_m,
    }
}

/// Marks the free nodes of `plan` that stay; returns the largest distance
/// of a removed node from its replacement edge.
fn simplify_way(
    plan: &mut WayPlan,
    coord: &(dyn Fn(usize) -> (f64, f64, f64) + Sync),
    tolerance_m: f64,
) -> f64 {
    let mut max_deviation_m = 0.0_f64;
    let mut points = Vec::new();
    let mut stack = Vec::new();
    let mut start = 0;
    while start + 1 < plan.positions.len() {
        // `start` is kept; find the next node that is not free.
        let mut end = start + 1;
        while plan.free[end] {
            end += 1;
        }
        if end > start + 1 {
            local_points(&plan.positions[start..=end], coord, &mut points);
            stack.clear();
            stack.push((0_usize, points.len() - 1));
            while let Some((first, last)) = stack.pop() {
                let Some((index, distance)) = (first + 1..last)
                    .map(|index| {
                        (
                            index,
                            point_segment_distance(points[index], points[first], points[last]),
                        )
                    })
                    .max_by(|left, right| left.1.total_cmp(&right.1))
                else {
                    continue;
                };
                // `!(<=)` also keeps a node whose distance is not a number.
                if !(distance <= tolerance_m) {
                    plan.keep[start + index] = true;
                    stack.push((first, index));
                    stack.push((index, last));
                } else {
                    max_deviation_m = max_deviation_m.max(distance);
                }
            }
        }
        start = end;
    }
    max_deviation_m
}

/// The nodes at `positions` in a local metric frame at the first node:
/// east, north and up in metres. Heights count only when every node has one.
fn local_points(
    positions: &[u32],
    coord: &(dyn Fn(usize) -> (f64, f64, f64) + Sync),
    points: &mut Vec<[f64; 3]>,
) {
    points.clear();
    let (origin_lon, origin_lat, _) = coord(positions[0] as usize);
    let east_scale = origin_lat.to_radians().cos() * EARTH_RADIUS_M;
    points.extend(positions.iter().map(|&position| {
        let (lon, lat, z) = coord(position as usize);
        [
            (lon - origin_lon).to_radians() * east_scale,
            (lat - origin_lat).to_radians() * EARTH_RADIUS_M,
            z,
        ]
    }));
    if points.iter().any(|point| !point[2].is_finite()) {
        for point in points {
            point[2] = 0.0;
        }
    }
}

/// Distance of `point` from the segment `from`-`to`. A point exactly on
/// the segment's line and between its ends has distance zero.
fn point_segment_distance(point: [f64; 3], from: [f64; 3], to: [f64; 3]) -> f64 {
    let norm = |v: [f64; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
    let delta = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
    let offset = [point[0] - from[0], point[1] - from[1], point[2] - from[2]];
    let along = offset[0] * delta[0] + offset[1] * delta[1] + offset[2] * delta[2];
    let length_squared = delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2];
    if along <= 0.0 || length_squared <= 0.0 {
        return norm(offset);
    }
    if along >= length_squared {
        return norm([point[0] - to[0], point[1] - to[1], point[2] - to[2]]);
    }
    // Between the ends: the distance from the line, as a cross product so
    // that collinear points give exactly zero.
    let cross = [
        offset[1] * delta[2] - offset[2] * delta[1],
        offset[2] * delta[0] - offset[0] * delta[2],
        offset[0] * delta[1] - offset[1] * delta[0],
    ];
    norm(cross) / length_squared.sqrt()
}

// --- Crossing guard ---------------------------------------------------------

/// Grid cell edge in degrees, about 200 m of latitude.
const CELL_DEG: f64 = 0.002;
/// A span whose box covers more cells than this is not simplified, which
/// bounds the grid; such a span is tens of kilometres of straight line.
const MAX_SPAN_CELLS: i64 = 4096;

type Point = [f64; 2];

fn cell_range(min: Point, max: Point) -> (i64, i64, i64, i64) {
    (
        (min[0] / CELL_DEG).floor() as i64,
        (min[1] / CELL_DEG).floor() as i64,
        (max[0] / CELL_DEG).floor() as i64,
        (max[1] / CELL_DEG).floor() as i64,
    )
}

fn bounds(points: impl Iterator<Item = Point>) -> (Point, Point) {
    let mut min = [f64::INFINITY; 2];
    let mut max = [f64::NEG_INFINITY; 2];
    for point in points {
        min = [min[0].min(point[0]), min[1].min(point[1])];
        max = [max[0].max(point[0]), max[1].max(point[1])];
    }
    (min, max)
}

fn orientation(a: Point, b: Point, c: Point) -> f64 {
    (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
}

fn within_box(a: Point, b: Point, point: Point) -> bool {
    point[0] >= a[0].min(b[0])
        && point[0] <= a[0].max(b[0])
        && point[1] >= a[1].min(b[1])
        && point[1] <= a[1].max(b[1])
}

/// Whether two closed segments share a point.
fn segments_intersect(a: Point, b: Point, c: Point, d: Point) -> bool {
    let (o1, o2) = (orientation(a, b, c), orientation(a, b, d));
    let (o3, o4) = (orientation(c, d, a), orientation(c, d, b));
    if ((o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0))
        && ((o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0))
    {
        return true;
    }
    (o1 == 0.0 && within_box(a, b, c))
        || (o2 == 0.0 && within_box(a, b, d))
        || (o3 == 0.0 && within_box(c, d, a))
        || (o4 == 0.0 && within_box(c, d, b))
}

fn polylines_intersect(left: &[Point], right: &[Point]) -> bool {
    left.windows(2).any(|a| {
        right
            .windows(2)
            .any(|b| segments_intersect(a[0], a[1], b[0], b[1]))
    })
}

/// The spans of every way under the current keep flags.
fn spans_of(plans: &[WayPlan]) -> Vec<Span> {
    let mut spans = Vec::new();
    for (way, plan) in plans.iter().enumerate() {
        let mut start = None;
        for (index, &position) in plan.positions.iter().enumerate() {
            if position == NO_POSITION {
                start = None;
            } else if plan.keep[index] {
                if let Some(start) = start {
                    spans.push(Span {
                        way: way as u32,
                        start: start as u32,
                        end: index as u32,
                    });
                }
                start = Some(index);
            }
        }
    }
    spans
}

/// Keeps every node of the spans whose simplification changed whether
/// they intersect another span that shares no node with them. Returns the
/// number of nodes kept for that reason.
fn restore_changed_crossings(
    plans: &mut [WayPlan],
    coord: &(dyn Fn(usize) -> (f64, f64, f64) + Sync),
) -> u64 {
    let point = |plans: &[WayPlan], way: u32, index: u32| -> Point {
        let (lon, lat, _) = coord(plans[way as usize].positions[index as usize] as usize);
        [lon, lat]
    };
    let mut restored_nodes = 0_u64;
    loop {
        let spans = spans_of(plans);
        let plans_ref = &*plans;
        let source_points = |span: &Span| {
            (span.start..=span.end)
                .map(|index| point(plans_ref, span.way, index))
                .collect::<Vec<_>>()
        };
        // Grid over the simplified spans, by the box of their source
        // geometry (which contains their replacement edge).
        let mut oversized = Vec::new();
        let mut grid = FxHashMap::<(i64, i64), Vec<u32>>::default();
        for (span_index, span) in spans.iter().enumerate() {
            if span.end == span.start + 1 {
                continue;
            }
            let (min, max) = bounds(source_points(span).into_iter());
            let (x0, y0, x1, y1) = cell_range(min, max);
            if (x1 - x0 + 1).saturating_mul(y1 - y0 + 1) > MAX_SPAN_CELLS {
                oversized.push(span_index as u32);
                continue;
            }
            for x in x0..=x1 {
                for y in y0..=y1 {
                    grid.entry((x, y)).or_default().push(span_index as u32);
                }
            }
        }
        if grid.is_empty() && oversized.is_empty() {
            return restored_nodes;
        }

        let mut restore = spans
            .par_iter()
            .enumerate()
            .fold(Vec::new, |mut restore: Vec<u32>, (other_index, other)| {
                let other_ends = [
                    point(plans_ref, other.way, other.start),
                    point(plans_ref, other.way, other.end),
                ];
                let (min, max) = if other.end == other.start + 1 {
                    bounds(other_ends.into_iter())
                } else {
                    bounds(source_points(other).into_iter())
                };
                let (x0, y0, x1, y1) = cell_range(min, max);
                if (x1 - x0 + 1).saturating_mul(y1 - y0 + 1) > MAX_SPAN_CELLS {
                    // Too large to look up; `oversized` restores it when it
                    // is simplified, and unsimplified it is one long
                    // segment that other spans find through their own box.
                    return restore;
                }
                let mut seen = Vec::new();
                for x in x0..=x1 {
                    for y in y0..=y1 {
                        if let Some(candidates) = grid.get(&(x, y)) {
                            seen.extend(
                                candidates
                                    .iter()
                                    .copied()
                                    .filter(|&candidate| candidate as usize != other_index),
                            );
                        }
                    }
                }
                if seen.is_empty() {
                    return restore;
                }
                seen.sort_unstable();
                seen.dedup();
                let other_source = source_points(other);
                let other_positions = {
                    let plan = &plans_ref[other.way as usize];
                    [
                        plan.positions[other.start as usize],
                        plan.positions[other.end as usize],
                    ]
                };
                for candidate_index in seen {
                    let candidate = &spans[candidate_index as usize];
                    let plan = &plans_ref[candidate.way as usize];
                    let candidate_positions = [
                        plan.positions[candidate.start as usize],
                        plan.positions[candidate.end as usize],
                    ];
                    // Spans that share an end node meet there before and
                    // after.
                    if candidate_positions
                        .iter()
                        .any(|position| other_positions.contains(position))
                    {
                        continue;
                    }
                    let candidate_ends = [
                        point(plans_ref, candidate.way, candidate.start),
                        point(plans_ref, candidate.way, candidate.end),
                    ];
                    let now = segments_intersect(
                        candidate_ends[0],
                        candidate_ends[1],
                        other_ends[0],
                        other_ends[1],
                    );
                    let before = polylines_intersect(&source_points(candidate), &other_source);
                    if now != before {
                        restore.push(candidate_index);
                        if other.end != other.start + 1 {
                            restore.push(other_index as u32);
                        }
                    }
                }
                restore
            })
            .reduce(Vec::new, |mut left, mut right| {
                left.append(&mut right);
                left
            });
        restore.append(&mut oversized);
        if restore.is_empty() {
            return restored_nodes;
        }
        restore.sort_unstable();
        restore.dedup();
        for span_index in restore {
            let span = spans[span_index as usize];
            let keep = &mut plans[span.way as usize].keep;
            for flag in &mut keep[span.start as usize + 1..span.end as usize] {
                if !*flag {
                    *flag = true;
                    restored_nodes += 1;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
