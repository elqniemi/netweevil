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
//! - Service roads and ferries keep every node, because profiles charge
//!   penalties once per edge on them.
//! - The class of every turn between two ways at a junction (straight,
//!   left, right, U-turn), which profiles read from the nodes next to the
//!   junction: where a removal would change a class, the node next to the
//!   junction stays.
//!
//! - Both ends of a segment whose length rounds to zero metres, which takes
//!   its length from its coordinates when a profile is compiled.
//! - The nodes next to the junction of a turn restriction, where a route
//!   makes the U-turn that gets it around the restriction.
//!
//! Together these keep the distance, the travel time and the generalized
//! cost of a path between two kept nodes for profiles without a slope
//! model. A route may also make a U-turn at a node in the middle of a way;
//! after compaction it makes it at the nearest kept node.
//!
//! What changes: the removed nodes, and the position of the geometry between
//! kept nodes, by at most the tolerance (Douglas-Peucker in three
//! dimensions where the source has heights). A simplification that would
//! make two edges cross that did not cross before, or stop crossing, is
//! undone.

use rayon::prelude::*;
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};

use netweevil_core::RoadClass;
use netweevil_core::geo::{
    EARTH_RADIUS_M, distance_3d_meters, projected_delta_x, projected_delta_y,
};
pub use netweevil_persist::manifest::CompactionMode;

use crate::pbf::IdIndex;
use crate::restrictions::{TurnRestrictionCandidate, ViaSpec};
use crate::scan::{PendingWay, ScanOutput};

/// Largest accepted tolerance. Beyond it edges cut corners by more than a
/// carriageway and snapping no longer finds the right street.
pub const MAX_COMPACTION_TOLERANCE_M: f64 = 100.0;

/// Tolerance used when compaction is requested without one.
pub const DEFAULT_COMPACTION_TOLERANCE_M: f64 = 1.0;

/// Import option: remove shape nodes whose removal moves the geometry by
/// at most `tolerance_m` metres. Zero removes only nodes that lie exactly on
/// the line between their neighbours.
///
/// In [`CompactionMode::Junction`] every node that could be removed at a
/// large enough tolerance is removed from the graph, and the tolerance
/// bounds the polyline each edge keeps instead: the distance of a removed
/// node from the polyline, and the distance along the edge between its
/// place on the polyline and its place on the source segments.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CompactionOptions {
    pub tolerance_m: f64,
    #[serde(default)]
    pub mode: CompactionMode,
}

impl Default for CompactionOptions {
    fn default() -> Self {
        Self {
            tolerance_m: DEFAULT_COMPACTION_TOLERANCE_M,
            mode: CompactionMode::Tolerance,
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
    pub(crate) mode: CompactionMode,
    /// Source ids of the removed nodes.
    pub(crate) removed: IdIndex,
    /// Junction mode: the removed nodes that stay as interior points of
    /// the polyline of their edge.
    pub(crate) shape_points: IdIndex,
    /// Junction mode: largest distance along an edge between the place of
    /// a removed node on the polyline and on the source segments.
    pub(crate) max_along_shift_m: f64,
    /// Nodes that are not pinned and so could be removed.
    pub(crate) candidate_node_count: u64,
    /// Nodes kept because their removal would have changed which edges
    /// cross.
    pub(crate) crossing_kept_node_count: u64,
    /// Nodes kept because their removal would have changed the class of a
    /// turn at a junction.
    pub(crate) turn_kept_node_count: u64,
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
            frozen: scan.pending_ways.iter().map(keeps_every_node).collect(),
            restricted: restriction_junctions(&scan.pending_ways, &scan.restriction_candidates),
            node_count: scan.node_coords.len(),
            position: &|id| scan.node_coords.position(id),
            coord: &|position| coords[position],
            pinned: pinned_ids(
                &scan.traffic_signal_nodes,
                scan.junction_nodes.keys().copied(),
                &scan.restriction_candidates,
            ),
            tolerance_m: options.tolerance_m,
            mode: options.mode,
        })
    }
}

/// Whether a way keeps all its nodes. Profiles charge some costs once per
/// edge of a service road (`preferences.service_penalty_s`) and of a ferry
/// (`ferry.boarding_cost_s`), so merging their segments would change route
/// costs.
pub(crate) fn keeps_every_node(way: &PendingWay) -> bool {
    matches!(way.road_class, RoadClass::Service | RoadClass::Ferry)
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

/// The junctions of turn restrictions: via nodes and the ends of via ways.
/// A route gets around a restriction by a U-turn at the first node past
/// such a junction, so those nodes stay where they are.
pub(crate) fn restriction_junctions<'a>(
    ways: impl IntoIterator<Item = &'a PendingWay>,
    restrictions: impl IntoIterator<Item = &'a TurnRestrictionCandidate>,
) -> Vec<i64> {
    let mut junctions = Vec::new();
    let mut via_ways = FxHashSet::default();
    for candidate in restrictions {
        match &candidate.via {
            ViaSpec::Node(id) => junctions.push(*id),
            ViaSpec::Ways(ids) => via_ways.extend(ids.iter().copied()),
        }
    }
    if !via_ways.is_empty() {
        for way in ways {
            if via_ways.contains(&way.osm_way_id) {
                junctions.extend(way.node_ids.first());
                junctions.extend(way.node_ids.last());
            }
        }
    }
    junctions
}

pub(crate) struct PlanInput<'a> {
    /// Node id lists of the routable ways.
    pub(crate) ways: &'a [&'a [i64]],
    /// Per way, whether it keeps every node.
    pub(crate) frozen: Vec<bool>,
    /// Nodes whose neighbours along every way stay.
    pub(crate) restricted: Vec<i64>,
    pub(crate) node_count: usize,
    /// Position of a node id in the coordinate table.
    pub(crate) position: &'a (dyn Fn(i64) -> Option<usize> + Sync),
    /// Longitude, latitude and height of the node at a position.
    pub(crate) coord: &'a (dyn Fn(usize) -> (f64, f64, f64) + Sync),
    pub(crate) pinned: Vec<i64>,
    pub(crate) tolerance_m: f64,
    pub(crate) mode: CompactionMode,
}

type Coord<'a> = &'a (dyn Fn(usize) -> (f64, f64, f64) + Sync);

const NO_POSITION: u32 = u32::MAX;

/// One way during planning.
struct WayPlan {
    /// Coordinate-table position per way node, or [`NO_POSITION`].
    positions: Vec<u32>,
    /// Way nodes that could be removed before any guard pinned one. In
    /// junction mode these all leave the graph.
    candidate: Vec<bool>,
    /// Way nodes that may be removed. The guards clear flags; nothing sets
    /// one again, which bounds the planning loop.
    free: Vec<bool>,
    /// Whether each way node stays: the nodes that are not free and the
    /// free nodes the simplification keeps.
    keep: Vec<bool>,
    /// Largest distance of a removed node from its replacement edge.
    max_deviation_m: f64,
    /// Largest shift of a removed node along its replacement edge, when
    /// the plan bounds it.
    max_along_shift_m: f64,
    /// Whether `free` changed since `keep` was computed.
    stale: bool,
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
        frozen,
        restricted,
        node_count,
        position,
        coord,
        pinned,
        tolerance_m,
        mode,
    } = input;
    let junction = mode == CompactionMode::Junction;
    assert_eq!(ways.len(), frozen.len(), "one frozen flag per way");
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
    let mut keeps_neighbours = vec![false; node_count];
    for id in restricted {
        if let Some(position) = position(id) {
            keeps_neighbours[position] = true;
        }
    }
    // An edge whose length rounds to zero metres takes its length from its
    // coordinates when a profile is compiled, so it stays an edge.
    let rounds_to_zero = |from: u32, to: u32| {
        let (from, to) = (coord(from as usize), coord(to as usize));
        distance_3d_meters(from.0, from.1, from.2, to.0, to.1, to.2).round() == 0.0
    };

    let mut plans = positions
        .into_par_iter()
        .zip(frozen)
        .map(|(positions, frozen)| {
            let last = positions.len().saturating_sub(1);
            let free = (0..positions.len())
                .map(|index| {
                    let position = positions[index];
                    !frozen
                        && index != 0
                        && index != last
                        && position != NO_POSITION
                        && uses[position as usize] == 1
                        // A neighbour without coordinates breaks the way
                        // there, which makes this node an end.
                        && positions[index - 1] != NO_POSITION
                        && positions[index + 1] != NO_POSITION
                        && !keeps_neighbours[positions[index - 1] as usize]
                        && !keeps_neighbours[positions[index + 1] as usize]
                        && !rounds_to_zero(positions[index - 1], position)
                        && !rounds_to_zero(position, positions[index + 1])
                })
                .collect::<Vec<_>>();
            WayPlan {
                keep: Vec::new(),
                positions,
                candidate: free.clone(),
                free,
                max_deviation_m: 0.0,
                max_along_shift_m: 0.0,
                stale: true,
            }
        })
        .collect::<Vec<_>>();
    if junction {
        keep_hairpins(&mut plans, coord);
        keep_merged_edges_distinct(&mut plans);
    }
    let candidate_node_count = plans
        .iter()
        .map(|plan| plan.free.iter().filter(|free| **free).count() as u64)
        .sum();
    if junction {
        keep_end_segments(&mut plans, coord);
    }

    // Simplify, then let the guards pin nodes and simplify the ways they
    // touched again, until the guards find nothing. A pinned node splits
    // its run, and the new edges on either side are checked like any other.
    let mut crossing_kept_node_count = 0;
    let mut turn_kept_node_count = 0;
    loop {
        plans
            .par_iter_mut()
            .filter(|plan| plan.stale)
            .for_each(|plan| simplify_way(plan, coord, tolerance_m, junction));
        let crossings = pin_changed_crossings(&mut plans, coord);
        let turns = pin_changed_turns(&mut plans, &uses, coord);
        crossing_kept_node_count += crossings;
        turn_kept_node_count += turns;
        if crossings + turns == 0 {
            break;
        }
    }

    // In tolerance mode the nodes the simplification drops leave the graph.
    // In junction mode every candidate leaves it, and those the
    // simplification keeps become interior points of the edge polylines.
    let mut removed = Vec::new();
    let mut shape_points = Vec::new();
    for (way, plan) in ways.iter().zip(&plans) {
        for (index, (id, keep)) in way.iter().zip(&plan.keep).enumerate() {
            if junction {
                if plan.candidate[index] {
                    removed.push(*id);
                    if *keep {
                        shape_points.push(*id);
                    }
                }
            } else if !keep {
                removed.push(*id);
            }
        }
    }
    ShapeNodeRemoval {
        tolerance_m,
        mode,
        shape_points: IdIndex::new(shape_points),
        max_along_shift_m: plans
            .iter()
            .map(|plan| plan.max_along_shift_m)
            .fold(0.0, f64::max),
        removed: IdIndex::new(removed),
        candidate_node_count,
        crossing_kept_node_count,
        turn_kept_node_count,
        max_deviation_m: plans
            .iter()
            .map(|plan| plan.max_deviation_m)
            .fold(0.0, f64::max),
    }
}

/// Makes the candidates where a way turns back on itself stay graph nodes.
///
/// Guidance measures the heading into and out of every node over
/// [`GUIDANCE_HEADING_LOOKAHEAD_M`] of the route and says the route turns
/// back when the two differ by [`GUIDANCE_REVERSE_TURN_DEG`] or more, also
/// at a node that only gives a path its shape (a hairpin). The same measure
/// is taken here along the way. Where the way ends within the lookahead the
/// route continues on an edge this cannot see, so the limit is 45 degrees
/// lower there.
///
/// [`GUIDANCE_HEADING_LOOKAHEAD_M`]: netweevil_core::GUIDANCE_HEADING_LOOKAHEAD_M
/// [`GUIDANCE_REVERSE_TURN_DEG`]: netweevil_core::GUIDANCE_REVERSE_TURN_DEG
fn keep_hairpins(plans: &mut [WayPlan], coord: Coord<'_>) {
    let lookahead_m = f64::from(netweevil_core::GUIDANCE_HEADING_LOOKAHEAD_M);
    let bearing = |from: [f64; 2], to: [f64; 2]| {
        let delta = (to[0] - from[0]).to_radians();
        let (from_lat, to_lat) = (from[1].to_radians(), to[1].to_radians());
        (delta.sin() * to_lat.cos())
            .atan2(from_lat.cos() * to_lat.sin() - from_lat.sin() * to_lat.cos() * delta.cos())
            .to_degrees()
    };
    plans.par_iter_mut().for_each(|plan| {
        let count = plan.positions.len() as isize;
        let place = |index: isize| {
            let (lon, lat, _) = coord(plan.positions[index as usize] as usize);
            [lon, lat]
        };
        // The point `lookahead_m` along the way from `index` in direction
        // `step`, and whether the way ended first.
        let look = |index: isize, step: isize| {
            let mut travelled = 0.0;
            let mut at = index;
            let mut point = place(index);
            loop {
                let next = at + step;
                if next < 0 || next >= count || plan.positions[next as usize] == NO_POSITION {
                    return (point, true);
                }
                let (from, to) = (
                    coord(plan.positions[at as usize] as usize),
                    coord(plan.positions[next as usize] as usize),
                );
                let length_m = distance_3d_meters(from.0, from.1, from.2, to.0, to.1, to.2).round();
                let remaining_m = lookahead_m - travelled;
                point = if length_m == 0.0 || remaining_m >= length_m {
                    [to.0, to.1]
                } else {
                    let share = remaining_m / length_m;
                    [
                        from.0 + (to.0 - from.0) * share,
                        from.1 + (to.1 - from.1) * share,
                    ]
                };
                travelled += length_m;
                if travelled >= lookahead_m {
                    return (point, false);
                }
                at = next;
            }
        };
        let hairpins = (0..count)
            .filter(|&index| plan.candidate[index as usize])
            .filter(|&index| {
                let here = place(index);
                let (back, back_cut) = look(index, -1);
                let (ahead, ahead_cut) = look(index, 1);
                let turn =
                    (bearing(here, ahead) - bearing(back, here) + 180.0).rem_euclid(360.0) - 180.0;
                let margin = if back_cut || ahead_cut { 45.0 } else { 1.0 };
                turn.abs() >= netweevil_core::GUIDANCE_REVERSE_TURN_DEG - margin
            })
            .collect::<Vec<_>>();
        for index in hairpins {
            plan.free[index as usize] = false;
            plan.candidate[index as usize] = false;
        }
    });
}

/// Makes the candidates near the two ends of every run stay as points of
/// the edge polyline: those less than [`EXACT_SHAPE_REACH_M`] along the
/// way from the end, and the first one at or beyond it. A merged edge then
/// leaves its first node and reaches its last node along the source
/// segments, so turn angles, turn classes and the headings guidance
/// measures at a junction are those of the uncompacted network. Only the
/// stretch between the two ends is simplified.
fn keep_end_segments(plans: &mut [WayPlan], coord: Coord<'_>) {
    let reach = f64::from(netweevil_core::EXACT_SHAPE_REACH_M);
    plans.par_iter_mut().for_each(|plan| {
        let length = |a: usize, b: usize| {
            let (from, to) = (
                coord(plan.positions[a] as usize),
                coord(plan.positions[b] as usize),
            );
            distance_3d_meters(from.0, from.1, from.2, to.0, to.1, to.2).round()
        };
        let mut start = 0;
        while start + 1 < plan.positions.len() {
            let mut end = start + 1;
            while plan.candidate[end] {
                end += 1;
            }
            let mut along = 0.0;
            #[allow(clippy::needless_range_loop)]
            for index in start + 1..end {
                along += length(index - 1, index);
                plan.free[index] = false;
                if along >= reach {
                    break;
                }
            }
            let mut along = 0.0;
            for index in (start + 1..end).rev() {
                along += length(index, index + 1);
                plan.free[index] = false;
                if along >= reach {
                    break;
                }
            }
            start = end;
        }
    });
}

/// Junction mode merges every run of candidates between two kept nodes
/// into one edge. Two cases would give edges the source does not have, and
/// that code which finds an edge by its two nodes cannot tell apart:
///
/// - a run that starts and ends at the same node (a loop road) would
///   become an edge from a node to itself;
/// - two runs between the same two nodes (two roads around a block, a
///   dual carriageway between two junctions) would become parallel edges,
///   as would a run next to a plain segment between its ends.
///
/// A loop keeps two of its nodes and a second run keeps its middle node,
/// so every merged edge is the only one between its ends.
fn keep_merged_edges_distinct(plans: &mut [WayPlan]) {
    let key = |a: u32, b: u32| (a.min(b), a.max(b));
    let mut seen = FxHashSet::<(u32, u32)>::default();
    // Segments without candidates stay as they are; runs must not double
    // them.
    for plan in plans.iter() {
        for index in 1..plan.positions.len() {
            let (a, b) = (plan.positions[index - 1], plan.positions[index]);
            if a != NO_POSITION && b != NO_POSITION && !plan.free[index - 1] && !plan.free[index] {
                seen.insert(key(a, b));
            }
        }
    }
    for plan in plans.iter_mut() {
        let mut start = 0;
        while start + 1 < plan.positions.len() {
            let mut end = start + 1;
            while plan.free[end] {
                end += 1;
            }
            let interior = end - start - 1;
            if interior > 0 {
                let (a, b) = (plan.positions[start], plan.positions[end]);
                let pinned = if a == b {
                    if interior == 1 {
                        vec![start + 1]
                    } else {
                        vec![
                            start + 1 + (interior - 1) / 3,
                            start + 1 + (2 * interior - 1) / 3,
                        ]
                    }
                } else if !seen.insert(key(a, b)) {
                    vec![start + 1 + (interior - 1) / 2]
                } else {
                    Vec::new()
                };
                for index in pinned {
                    plan.free[index] = false;
                    plan.candidate[index] = false;
                }
            }
            start = end;
        }
    }
}

/// Computes `plan.keep`: Douglas-Peucker over each run of free nodes
/// between two nodes that are not free.
///
/// With `bound_along`, a node also stays when the line that replaces it
/// would move it along the way by more than the tolerance. The place of a
/// node on the source is the sum of the whole-metre lengths of the segments
/// before it, which is what an edge of the uncompacted network costs. Its
/// place on the replacement line is its projection onto the line, as a
/// share of the summed lengths between the two ends of the line. A route
/// that starts or ends part-way along a merged edge pays for the second;
/// the bound keeps it within the tolerance of the first.
fn simplify_way(plan: &mut WayPlan, coord: Coord<'_>, tolerance_m: f64, bound_along: bool) {
    plan.keep = plan.free.iter().map(|free| !free).collect();
    plan.max_deviation_m = 0.0;
    plan.max_along_shift_m = 0.0;
    plan.stale = false;
    let mut points = Vec::new();
    let mut along = Vec::new();
    let mut stack = Vec::new();
    let mut start = 0;
    while start + 1 < plan.positions.len() {
        // `start` is not free; find the next node that is not free either.
        let mut end = start + 1;
        while plan.free[end] {
            end += 1;
        }
        if end > start + 1 {
            local_points(&plan.positions[start..=end], coord, &mut points);
            along.clear();
            if bound_along {
                let mut sum = 0.0;
                along.push(sum);
                for pair in plan.positions[start..=end].windows(2) {
                    let (from, to) = (coord(pair[0] as usize), coord(pair[1] as usize));
                    sum += distance_3d_meters(from.0, from.1, from.2, to.0, to.1, to.2).round();
                    along.push(sum);
                }
            }
            stack.clear();
            stack.push((0_usize, points.len() - 1));
            while let Some((first, last)) = stack.pop() {
                let shift_of = |index: usize| {
                    if !bound_along {
                        return 0.0;
                    }
                    let share = segment_parameter(points[index], points[first], points[last]);
                    ((along[index] - along[first]) - share * (along[last] - along[first])).abs()
                };
                let Some((index, distance, shift)) = (first + 1..last)
                    .map(|index| {
                        (
                            index,
                            point_segment_distance(points[index], points[first], points[last]),
                            shift_of(index),
                        )
                    })
                    .max_by(|left, right| left.1.max(left.2).total_cmp(&right.1.max(right.2)))
                else {
                    continue;
                };
                // A node whose distance is not a number stays too.
                if distance.is_nan() || distance > tolerance_m || shift > tolerance_m {
                    plan.keep[start + index] = true;
                    stack.push((first, index));
                    stack.push((index, last));
                } else {
                    // The node with the largest of the two measures is
                    // within the tolerance, so every node of the run is,
                    // in both.
                    for index in first + 1..last {
                        plan.max_deviation_m = plan.max_deviation_m.max(point_segment_distance(
                            points[index],
                            points[first],
                            points[last],
                        ));
                        plan.max_along_shift_m = plan.max_along_shift_m.max(shift_of(index));
                    }
                }
            }
        }
        start = end;
    }
}

/// Where the projection of `point` onto the segment `from`-`to` lies, from
/// 0 at `from` to 1 at `to`.
fn segment_parameter(point: [f64; 3], from: [f64; 3], to: [f64; 3]) -> f64 {
    let delta = [to[0] - from[0], to[1] - from[1], to[2] - from[2]];
    let offset = [point[0] - from[0], point[1] - from[1], point[2] - from[2]];
    let along = offset[0] * delta[0] + offset[1] * delta[1] + offset[2] * delta[2];
    let length_squared = delta[0] * delta[0] + delta[1] * delta[1] + delta[2] * delta[2];
    if length_squared <= 0.0 {
        return 0.0;
    }
    (along / length_squared).clamp(0.0, 1.0)
}

/// Makes the way nodes `indexes` of `plan` stay for good; returns how many
/// were free.
fn pin(plan: &mut WayPlan, indexes: impl Iterator<Item = usize>) -> u64 {
    let mut pinned = 0;
    for index in indexes {
        if plan.free[index] {
            plan.free[index] = false;
            plan.stale = true;
            pinned += 1;
        }
    }
    pinned
}

/// The nodes at `positions` in a local metric frame at the first node:
/// east, north and up in metres. Heights count only when every node has one.
fn local_points(positions: &[u32], coord: Coord<'_>, points: &mut Vec<[f64; 3]>) {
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

/// Pins every node of the spans whose simplification changed whether they
/// intersect another span that shares no node with them. Returns the
/// number of nodes pinned.
fn pin_changed_crossings(plans: &mut [WayPlan], coord: Coord<'_>) -> u64 {
    let point = |plans: &[WayPlan], way: u32, index: u32| -> Point {
        let (lon, lat, _) = coord(plans[way as usize].positions[index as usize] as usize);
        [lon, lat]
    };
    let spans = spans_of(plans);
    let plans_ref = &*plans;
    let source_points = |span: &Span| {
        (span.start..=span.end)
            .map(|index| point(plans_ref, span.way, index))
            .collect::<Vec<_>>()
    };
    // Grid over the simplified spans, by the box of their source geometry
    // (which contains their replacement edge).
    let mut changed = Vec::new();
    let mut grid = FxHashMap::<(i64, i64), Vec<u32>>::default();
    for (span_index, span) in spans.iter().enumerate() {
        if span.end == span.start + 1 {
            continue;
        }
        let (min, max) = bounds(source_points(span).into_iter());
        let (x0, y0, x1, y1) = cell_range(min, max);
        if (x1 - x0 + 1).saturating_mul(y1 - y0 + 1) > MAX_SPAN_CELLS {
            changed.push(span_index as u32);
            continue;
        }
        for x in x0..=x1 {
            for y in y0..=y1 {
                grid.entry((x, y)).or_default().push(span_index as u32);
            }
        }
    }
    if grid.is_empty() && changed.is_empty() {
        return 0;
    }

    let mut found = spans
        .par_iter()
        .enumerate()
        .fold(Vec::new, |mut found: Vec<u32>, (other_index, other)| {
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
                // Too large to look up. Simplified, it is pinned above;
                // otherwise it is one long source segment, which the test
                // below would compare with itself.
                return found;
            }
            let mut near = Vec::new();
            for x in x0..=x1 {
                for y in y0..=y1 {
                    if let Some(candidates) = grid.get(&(x, y)) {
                        near.extend(
                            candidates
                                .iter()
                                .copied()
                                .filter(|&candidate| candidate as usize != other_index),
                        );
                    }
                }
            }
            if near.is_empty() {
                return found;
            }
            near.sort_unstable();
            near.dedup();
            let other_source = source_points(other);
            let other_positions = {
                let plan = &plans_ref[other.way as usize];
                [
                    plan.positions[other.start as usize],
                    plan.positions[other.end as usize],
                ]
            };
            for candidate_index in near {
                let candidate = &spans[candidate_index as usize];
                let plan = &plans_ref[candidate.way as usize];
                let candidate_positions = [
                    plan.positions[candidate.start as usize],
                    plan.positions[candidate.end as usize],
                ];
                // Spans that share an end node meet there before and after.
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
                    found.push(candidate_index);
                    if other.end != other.start + 1 {
                        found.push(other_index as u32);
                    }
                }
            }
            found
        })
        .reduce(Vec::new, |mut left, mut right| {
            left.append(&mut right);
            left
        });
    changed.append(&mut found);
    changed.sort_unstable();
    changed.dedup();
    changed
        .into_iter()
        .map(|span_index| {
            let span = spans[span_index as usize];
            pin(
                &mut plans[span.way as usize],
                span.start as usize + 1..span.end as usize,
            )
        })
        .sum()
}

// --- Turn guard -------------------------------------------------------------

/// How the turn from `from` over `via` to `to` is classed, two ways.
///
/// The first value repeats the arithmetic of the turn penalties of
/// `netweevil-profile` (`classify_turn`), which read the positions of the
/// nodes next to the junction. That code divides the dot product of the two
/// directions by their lengths and leaves the cross product as it is, so
/// its angle depends on the lengths of the two edges: a turn is straight
/// only when the edges are almost exactly in line, and otherwise left or
/// right by the sign of the cross product. The second value is the class
/// by the angle between the directions, with the same 30 and 150 degree
/// thresholds. Compaction keeps both, so the costs stay the same whichever
/// of the two a profile uses.
fn turn_class(from: (f64, f64), via: (f64, f64), to: (f64, f64)) -> (u8, u8) {
    const STRAIGHT_THRESHOLD_RAD: f64 = 30.0_f64.to_radians();
    const UTURN_THRESHOLD_RAD: f64 = 150.0_f64.to_radians();
    let in_x = projected_delta_x(from.0, via.1, via.0);
    let in_y = projected_delta_y(from.1, via.1);
    let out_x = projected_delta_x(via.0, via.1, to.0);
    let out_y = projected_delta_y(via.1, to.1);
    let in_norm = (in_x * in_x + in_y * in_y).sqrt();
    let out_norm = (out_x * out_x + out_y * out_y).sqrt();
    if in_norm <= f64::EPSILON || out_norm <= f64::EPSILON {
        return (0, 0);
    }
    let class = |angle: f64| {
        if angle.abs() <= STRAIGHT_THRESHOLD_RAD {
            0
        } else if angle.abs() >= UTURN_THRESHOLD_RAD {
            1
        } else if angle > 0.0 {
            2
        } else {
            3
        }
    };
    let dot = in_x * out_x + in_y * out_y;
    let cross = in_x * out_y - in_y * out_x;
    (
        class(cross.atan2((dot / (in_norm * out_norm)).clamp(-1.0, 1.0))),
        class(cross.atan2(dot)),
    )
}

/// One side of a way at a junction node.
#[derive(Clone, Copy)]
struct Arm {
    /// Coordinate-table position of the junction.
    junction: u32,
    way: u32,
    /// Way-node index of the source node next to the junction.
    source: u32,
    /// Way-node index of the kept node next to the junction.
    kept: u32,
}

/// Pins the source nodes next to a junction on the ways whose
/// simplification changed the class of a turn between them there. Returns
/// the number of nodes pinned.
fn pin_changed_turns(plans: &mut [WayPlan], uses: &[u8], coord: Coord<'_>) -> u64 {
    // Arms at nodes that more than one way uses, or one way twice.
    let mut arms = Vec::new();
    for (way, plan) in plans.iter().enumerate() {
        let node_count = plan.positions.len();
        for (index, &junction) in plan.positions.iter().enumerate() {
            if junction == NO_POSITION || uses[junction as usize] < 2 {
                continue;
            }
            if index > 0 && plan.positions[index - 1] != NO_POSITION {
                let mut kept = index - 1;
                while !plan.keep[kept] {
                    kept -= 1;
                }
                arms.push(Arm {
                    junction,
                    way: way as u32,
                    source: index as u32 - 1,
                    kept: kept as u32,
                });
            }
            if index + 1 < node_count && plan.positions[index + 1] != NO_POSITION {
                let mut kept = index + 1;
                while !plan.keep[kept] {
                    kept += 1;
                }
                arms.push(Arm {
                    junction,
                    way: way as u32,
                    source: index as u32 + 1,
                    kept: kept as u32,
                });
            }
        }
    }
    arms.sort_unstable_by_key(|arm| arm.junction);

    let lon_lat = |plans: &[WayPlan], way: u32, index: u32| {
        let (lon, lat, _) = coord(plans[way as usize].positions[index as usize] as usize);
        (lon, lat)
    };
    let mut changed = Vec::new();
    for group in arms.chunk_by(|left, right| left.junction == right.junction) {
        if group.iter().all(|arm| arm.source == arm.kept) {
            continue;
        }
        let (lon, lat, _) = coord(group[0].junction as usize);
        let via = (lon, lat);
        for from in group {
            for to in group {
                // Turns within one way have no class-dependent penalty.
                if from.way == to.way || (from.source == from.kept && to.source == to.kept) {
                    continue;
                }
                let before = turn_class(
                    lon_lat(plans, from.way, from.source),
                    via,
                    lon_lat(plans, to.way, to.source),
                );
                let now = turn_class(
                    lon_lat(plans, from.way, from.kept),
                    via,
                    lon_lat(plans, to.way, to.kept),
                );
                if before != now {
                    changed.push((from.way, from.source));
                    changed.push((to.way, to.source));
                }
            }
        }
    }
    changed
        .into_iter()
        .map(|(way, index)| pin(&mut plans[way as usize], std::iter::once(index as usize)))
        .sum()
}

#[cfg(test)]
mod tests;
