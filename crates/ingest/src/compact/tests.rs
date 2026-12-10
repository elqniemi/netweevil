use std::path::Path;

use netweevil_core::geo::EARTH_RADIUS_M;
use netweevil_core::{RoadClass, TopologyBundle, TopologyNode};
use rustc_hash::FxHashSet;

use super::*;
use crate::restrictions::{RestrictionKind, TurnRestrictionCandidate, ViaSpec};
use crate::scan::{NodeCoords, ScanOutput};
use crate::test_util::pending_way;
use crate::topology::{build_compacted_topology_from_scan, build_topology_from_scan};

const ORIGIN_LON: f64 = 6.5;
const ORIGIN_LAT: f64 = 53.2;

/// Longitude and latitude of a point `east_m`, `north_m` metres from the
/// test origin.
fn lon_lat(east_m: f64, north_m: f64) -> (f64, f64) {
    (
        ORIGIN_LON + (east_m / (EARTH_RADIUS_M * ORIGIN_LAT.to_radians().cos())).to_degrees(),
        ORIGIN_LAT + (north_m / EARTH_RADIUS_M).to_degrees(),
    )
}

fn metres(node: &TopologyNode) -> [f64; 2] {
    [
        (node.lon() - ORIGIN_LON).to_radians() * EARTH_RADIUS_M * ORIGIN_LAT.to_radians().cos(),
        (node.lat() - ORIGIN_LAT).to_radians() * EARTH_RADIUS_M,
    ]
}

/// A scan of `ways` (way id, node ids) over nodes at metre offsets.
fn scan(nodes: &[(i64, f64, f64, f64)], ways: &[(i64, &[i64])]) -> ScanOutput {
    ScanOutput {
        pending_ways: ways
            .iter()
            .map(|(id, nodes)| pending_way(*id, nodes))
            .collect(),
        node_coords: NodeCoords::from_iter(nodes.iter().map(|&(id, east, north, z)| {
            let (lon, lat) = lon_lat(east, north);
            (id, (lon, lat, z))
        })),
        ..ScanOutput::default()
    }
}

fn removed(scan: &ScanOutput, tolerance_m: f64) -> Vec<i64> {
    ShapeNodeRemoval::plan_scan(
        scan,
        CompactionOptions {
            tolerance_m,
            ..Default::default()
        },
    )
    .removed
    .ids()
    .to_vec()
}

fn distance_to_segment(point: [f64; 2], from: [f64; 2], to: [f64; 2]) -> f64 {
    point_segment_distance(
        [point[0], point[1], 0.0],
        [from[0], from[1], 0.0],
        [to[0], to[1], 0.0],
    )
}

#[test]
fn removes_shape_nodes_within_the_tolerance_only() {
    // Node 2 is 3 m off the line from node 1 to node 5. Nodes 3 and 4 are
    // 0.4 m and 0.9 m off the line from node 2 to node 5.
    let scan = scan(
        &[
            (1, 0.0, 0.0, 0.0),
            (2, 100.0, 3.0, 0.0),
            (3, 200.0, 2.4, 0.0),
            (4, 300.0, 0.1, 0.0),
            (5, 400.0, 0.0, 0.0),
        ],
        &[(10, &[1, 2, 3, 4, 5])],
    );
    assert_eq!(removed(&scan, 0.0), Vec::<i64>::new());
    assert_eq!(removed(&scan, 0.2), Vec::<i64>::new());
    let plan = ShapeNodeRemoval::plan_scan(
        &scan,
        CompactionOptions {
            tolerance_m: 1.0,
            ..Default::default()
        },
    );
    assert_eq!(plan.removed.ids(), [3, 4]);
    assert_eq!(plan.candidate_node_count, 3);
    assert!(plan.max_deviation_m > 0.5 && plan.max_deviation_m <= 1.0);
    assert_eq!(removed(&scan, 5.0), [2, 3, 4]);
}

#[test]
fn zero_tolerance_removes_only_nodes_on_the_line() {
    // Nodes on one parallel are collinear in the local frame; node 5 is
    // one OSM coordinate step (about a centimetre) off its line.
    let scan = ScanOutput {
        pending_ways: vec![pending_way(10, &[1, 2, 3]), pending_way(11, &[4, 5, 6])],
        node_coords: NodeCoords::from_iter([
            (1, (6.5, 53.2, 0.0)),
            (2, (6.501, 53.2, 0.0)),
            (3, (6.502, 53.2, 0.0)),
            (4, (6.5, 53.3, 0.0)),
            (5, (6.501, 53.3000001, 0.0)),
            (6, (6.502, 53.3, 0.0)),
        ]),
        ..ScanOutput::default()
    };
    assert_eq!(removed(&scan, 0.0), [2]);
    assert_eq!(removed(&scan, 0.1), [2, 5]);
}

#[test]
fn keeps_junctions_way_ends_and_tagged_nodes() {
    // Every node is on one straight line, so only pins keep a node.
    let nodes = (1..=9)
        .map(|id| (id, id as f64 * 50.0, 0.0, 0.0))
        .chain([(20, 150.0, 80.0, 0.0), (21, 350.0, 80.0, 0.0)])
        .collect::<Vec<_>>();
    let mut scan = scan(
        &nodes,
        &[
            (10, &[1, 2, 3, 4, 5, 6, 7, 8, 9]),
            // Meets way 10 at node 3.
            (11, &[3, 20]),
            // A loop over node 7: used twice by one way.
            (12, &[7, 21, 7]),
        ],
    );
    scan.traffic_signal_nodes = FxHashSet::from_iter([5]);
    scan.restriction_candidates = vec![TurnRestrictionCandidate {
        relation_id: 1,
        from_way_id: 10,
        via: ViaSpec::Node(8),
        to_way_id: 10,
        kind: RestrictionKind::NoTurn,
        mode_mask: Default::default(),
        condition: None,
    }];
    // Way ends 1 and 9, junctions 3 and 7, signal 5 and via 8 stay.
    assert_eq!(removed(&scan, 1.0), [2, 4, 6]);
}

#[test]
fn a_node_without_coordinates_ends_the_run() {
    // Node 3 has no coordinates: the way breaks there, so nodes 2 and 4
    // are ends of what remains.
    let scan = scan(
        &[
            (1, 0.0, 0.0, 0.0),
            (2, 50.0, 0.0, 0.0),
            (4, 150.0, 0.0, 0.0),
            (5, 200.0, 0.0, 0.0),
            (6, 250.0, 0.0, 0.0),
        ],
        &[(10, &[1, 2, 3, 4, 5, 6])],
    );
    assert_eq!(removed(&scan, 1.0), [5]);
}

#[test]
fn heights_count_towards_the_tolerance() {
    // A straight way in plan with a 3 m bump at node 2.
    let nodes = [
        (1, 0.0, 0.0, 10.0),
        (2, 50.0, 0.0, 13.0),
        (3, 100.0, 0.0, 10.0),
        (4, 150.0, 0.0, 10.0),
        (5, 200.0, 0.0, 10.0),
    ];
    let scan = scan(&nodes, &[(10, &[1, 2, 3, 4, 5])]);
    assert_eq!(removed(&scan, 1.0), [4]);
    assert_eq!(removed(&scan, 5.0), [2, 3, 4]);
}

#[test]
fn undoes_a_simplification_that_changes_a_crossing() {
    // Way 10 bends 4 m north around the end of way 11, which stops 1 m
    // short of it. The straight edge would cut through way 11.
    let nodes = [
        (1, 0.0, 0.0, 0.0),
        (2, 40.0, 0.0, 0.0),
        (3, 50.0, 4.0, 0.0),
        (4, 60.0, 0.0, 0.0),
        (5, 100.0, 0.0, 0.0),
        (6, 50.0, -20.0, 0.0),
        (7, 50.0, 3.0, 0.0),
        // Way 12 has the same bend with nothing near it.
        (11, 0.0, 500.0, 0.0),
        (12, 40.0, 500.0, 0.0),
        (13, 50.0, 504.0, 0.0),
        (14, 60.0, 500.0, 0.0),
        (15, 100.0, 500.0, 0.0),
    ];
    let scan = scan(
        &nodes,
        &[
            (10, &[1, 2, 3, 4, 5]),
            (11, &[6, 7]),
            (12, &[11, 12, 13, 14, 15]),
        ],
    );
    let plan = ShapeNodeRemoval::plan_scan(
        &scan,
        CompactionOptions {
            tolerance_m: 5.0,
            ..Default::default()
        },
    );
    assert_eq!(plan.removed.ids(), [12, 13, 14]);
    assert_eq!(plan.crossing_kept_node_count, 3);
}

#[test]
fn keeps_an_existing_crossing_without_a_shared_node() {
    // Way 11 passes under way 10 without a shared node, before and after.
    let nodes = [
        (1, 0.0, 0.0, 0.0),
        (2, 40.0, 0.5, 0.0),
        (3, 60.0, -0.5, 0.0),
        (4, 100.0, 0.0, 0.0),
        (6, 50.0, -20.0, 0.0),
        (7, 50.0, 20.0, 0.0),
    ];
    let scan = scan(&nodes, &[(10, &[1, 2, 3, 4]), (11, &[6, 7])]);
    let plan = ShapeNodeRemoval::plan_scan(
        &scan,
        CompactionOptions {
            tolerance_m: 1.0,
            ..Default::default()
        },
    );
    assert_eq!(plan.removed.ids(), [2, 3]);
    assert_eq!(plan.crossing_kept_node_count, 0);
}

#[test]
fn service_roads_and_ferries_keep_every_node() {
    // Three straight ways. Profiles charge a penalty per edge of a service
    // road and of a ferry, so only the residential way loses its nodes.
    let nodes = (0..3)
        .flat_map(|way| {
            (1..=4).map(move |node| (way * 10 + node, node as f64 * 50.0, way as f64 * 500.0, 0.0))
        })
        .collect::<Vec<_>>();
    let mut scan = scan(
        &nodes,
        &[
            (10, &[1, 2, 3, 4]),
            (11, &[11, 12, 13, 14]),
            (12, &[21, 22, 23, 24]),
        ],
    );
    scan.pending_ways[1].road_class = RoadClass::Service;
    scan.pending_ways[2].road_class = RoadClass::Ferry;
    let plan = ShapeNodeRemoval::plan_scan(
        &scan,
        CompactionOptions {
            tolerance_m: 1.0,
            ..Default::default()
        },
    );
    assert_eq!(plan.removed.ids(), [2, 3]);
    assert_eq!(plan.candidate_node_count, 2);
}

#[test]
fn keeps_the_node_that_decides_a_turn_class() {
    // Way 11 leaves the end of way 10 at 22 degrees (a straight turn) and
    // bends to 45 degrees at node 3, which is 4.2 m off the line from node
    // 2 to node 4. Without node 3 the turn from way 10 would be a left
    // turn. Way 13 has the same shape and no junction.
    let nodes = [
        (1, 0.0, 0.0, 0.0),
        (2, 100.0, 0.0, 0.0),
        (3, 110.0, 4.0, 0.0),
        (4, 200.0, 100.0, 0.0),
        (12, 100.0, 500.0, 0.0),
        (13, 110.0, 504.0, 0.0),
        (14, 200.0, 600.0, 0.0),
    ];
    let scan = scan(
        &nodes,
        &[(10, &[1, 2]), (11, &[2, 3, 4]), (13, &[12, 13, 14])],
    );
    let plan = ShapeNodeRemoval::plan_scan(
        &scan,
        CompactionOptions {
            tolerance_m: 5.0,
            ..Default::default()
        },
    );
    assert_eq!(plan.removed.ids(), [13]);
    assert_eq!(plan.turn_kept_node_count, 1);
    assert_eq!(plan.crossing_kept_node_count, 0);

    // A bend from 2 degrees to 7 degrees stays a straight turn.
    let nodes = [
        (1, 0.0, 0.0, 0.0),
        (2, 100.0, 0.0, 0.0),
        (3, 200.0, 4.0, 0.0),
        (4, 300.0, 25.0, 0.0),
    ];
    let gentle = super::tests::scan(&nodes, &[(10, &[1, 2][..]), (11, &[2, 3, 4][..])]);
    let plan = ShapeNodeRemoval::plan_scan(
        &gentle,
        CompactionOptions {
            tolerance_m: 10.0,
            ..Default::default()
        },
    );
    assert_eq!(plan.removed.ids(), [3]);
    assert_eq!(plan.turn_kept_node_count, 0);
}

#[test]
fn turn_classes_match_the_profile_thresholds() {
    let via = lon_lat(0.0, 0.0);
    let from = lon_lat(-100.0, 0.0);
    let class = |degrees: f64| {
        let (sin, cos) = degrees.to_radians().sin_cos();
        turn_class(from, via, lon_lat(100.0 * cos, 100.0 * sin)).1
    };
    assert_eq!(class(0.0), class(29.0));
    assert_eq!(class(0.0), class(-29.0));
    assert_ne!(class(29.0), class(31.0));
    assert_eq!(class(31.0), class(149.0));
    assert_ne!(class(149.0), class(151.0));
    assert_eq!(class(151.0), class(-151.0));
    assert_ne!(class(90.0), class(-90.0));

    // The profile arithmetic: left or right by the side, unless the edges
    // are in line.
    let profile = |degrees: f64| {
        let (sin, cos) = degrees.to_radians().sin_cos();
        turn_class(from, via, lon_lat(100.0 * cos, 100.0 * sin)).0
    };
    assert_eq!(profile(0.0), class(0.0));
    assert_eq!(profile(10.0), class(90.0));
    assert_eq!(profile(-10.0), class(-90.0));
    assert_eq!(profile(170.0), class(90.0));
}

/// A deterministic pseudo-random sequence in `[0, 1)`.
struct Sequence(u64);

impl Sequence {
    fn next(&mut self) -> f64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        (self.0 >> 11) as f64 / (1_u64 << 53) as f64
    }
}

/// A 6 by 6 grid of junctions 200 m apart; every street between two
/// junctions is its own way with shape nodes up to `wiggle_m` off its line.
fn wiggly_grid(wiggle_m: f64) -> ScanOutput {
    const SIDE: i64 = 6;
    let junction = |row: i64, col: i64| row * SIDE + col + 1;
    let mut random = Sequence(7);
    let mut nodes = Vec::new();
    let mut ways: Vec<(i64, Vec<i64>)> = Vec::new();
    for row in 0..SIDE {
        for col in 0..SIDE {
            nodes.push((
                junction(row, col),
                col as f64 * 200.0,
                row as f64 * 200.0,
                0.0,
            ));
        }
    }
    let mut next_node = 1_000;
    let mut street = |from: (i64, i64), to: (i64, i64), nodes: &mut Vec<(i64, f64, f64, f64)>| {
        let shape_count = 1 + (random.next() * 12.0) as i64;
        let mut way = vec![junction(from.0, from.1)];
        for step in 1..=shape_count {
            let t = step as f64 / (shape_count + 1) as f64;
            let along = (
                (from.1 as f64 + (to.1 - from.1) as f64 * t) * 200.0,
                (from.0 as f64 + (to.0 - from.0) as f64 * t) * 200.0,
            );
            let offset = (random.next() - 0.5) * 2.0 * wiggle_m;
            // Offset across the street: north for a row, east for a column.
            let (east, north) = if from.0 == to.0 {
                (along.0, along.1 + offset)
            } else {
                (along.0 + offset, along.1)
            };
            nodes.push((next_node, east, north, 0.0));
            way.push(next_node);
            next_node += 1;
        }
        way.push(junction(to.0, to.1));
        ways.push((10_000 + ways.len() as i64, way));
    };
    for row in 0..SIDE {
        for col in 0..SIDE {
            if col + 1 < SIDE {
                street((row, col), (row, col + 1), &mut nodes);
            }
            if row + 1 < SIDE {
                street((row, col), (row + 1, col), &mut nodes);
            }
        }
    }
    let ways = ways
        .iter()
        .map(|(id, nodes)| (*id, nodes.as_slice()))
        .collect::<Vec<_>>();
    let mut scan = scan(&nodes, &ways);
    // One-way streets and a duration, so directions and durations merge too.
    for way in scan.pending_ways.iter_mut().step_by(5) {
        way.reverse_access_mask = Default::default();
    }
    scan.traffic_signal_nodes = FxHashSet::from_iter([junction(2, 2), 1_003]);
    scan.restriction_candidates = vec![TurnRestrictionCandidate {
        relation_id: 77,
        from_way_id: 10_000,
        via: ViaSpec::Node(junction(0, 1)),
        to_way_id: 10_002,
        kind: RestrictionKind::NoTurn,
        mode_mask: netweevil_core::AccessMask::new(netweevil_core::AccessMask::CAR),
        condition: None,
    }];
    scan
}

/// One edge of a topology, or one run of edges through removed nodes, by
/// what must survive compaction.
#[derive(Debug, Clone, PartialEq, PartialOrd)]
struct EdgeIdentity {
    way: i64,
    from: [i64; 2],
    to: [i64; 2],
    length_m: u32,
    flags: u32,
    source_direction: i8,
}

/// Node position in whole centimetres, which identifies a node across the
/// two builds.
fn node_key(node: &TopologyNode) -> [i64; 2] {
    let [east, north] = metres(node);
    [
        (east * 100.0).round() as i64,
        (north * 100.0).round() as i64,
    ]
}

/// The edges of `full` merged along the nodes missing from `compacted`,
/// with the shape of each merged run.
fn contract(
    full: &TopologyBundle,
    compacted: &TopologyBundle,
) -> Vec<(EdgeIdentity, Vec<[f64; 2]>)> {
    let kept = compacted
        .nodes
        .iter()
        .map(node_key)
        .collect::<FxHashSet<_>>();
    let is_kept = |node: u32| kept.contains(&node_key(&full.nodes[node as usize]));
    let out_edges = |node: u32| {
        let ebt = &full.edge_based_topology;
        let range = ebt.node_first_out[node as usize] as usize
            ..ebt.node_first_out[node as usize + 1] as usize;
        ebt.node_edge_order[range].to_vec()
    };
    let mut merged = Vec::new();
    for first in 0..full.edge_count() {
        let start = full.routing_edge(first);
        if !is_kept(start.from.0) {
            continue;
        }
        let way = full.edge_source_way_id(first);
        let mut shape = vec![metres(&full.nodes[start.from.0 as usize])];
        let mut length_m = 0;
        let mut edge = first;
        loop {
            let routing = full.routing_edge(edge);
            length_m += routing.length_m;
            shape.push(metres(&full.nodes[routing.to.0 as usize]));
            if is_kept(routing.to.0) {
                break;
            }
            // A removed node continues into exactly one edge of its way
            // that does not turn back.
            let next = out_edges(routing.to.0)
                .into_iter()
                .filter(|&next| full.routing_edge(next as usize).to != routing.from)
                .collect::<Vec<_>>();
            assert_eq!(next.len(), 1, "a removed node has one way through");
            edge = next[0] as usize;
            assert_eq!(full.edge_source_way_id(edge), way);
        }
        let end = full.routing_edge(edge);
        merged.push((
            EdgeIdentity {
                way,
                from: node_key(&full.nodes[start.from.0 as usize]),
                to: node_key(&full.nodes[end.to.0 as usize]),
                length_m,
                flags: end.flags,
                source_direction: full.edge_source_direction(first),
            },
            shape,
        ));
    }
    merged
}

fn identities(topology: &TopologyBundle) -> Vec<EdgeIdentity> {
    (0..topology.edge_count())
        .map(|edge| {
            let routing = topology.routing_edge(edge);
            EdgeIdentity {
                way: topology.edge_source_way_id(edge),
                from: node_key(&topology.nodes[routing.from.0 as usize]),
                to: node_key(&topology.nodes[routing.to.0 as usize]),
                length_m: routing.length_m,
                flags: routing.flags,
                source_direction: topology.edge_source_direction(edge),
            }
        })
        .collect()
}

fn sorted<T: PartialOrd>(mut values: Vec<T>) -> Vec<T> {
    values.sort_by(|left, right| left.partial_cmp(right).expect("comparable"));
    values
}

#[test]
fn compaction_keeps_the_junction_network_and_edge_lengths() {
    for tolerance_m in [0.0, 1.0, 5.0] {
        let (full, _, _) =
            build_topology_from_scan(Path::new("grid"), wiggly_grid(4.0), &mut |_| {})
                .expect("full topology builds");
        let (compacted, _, summary) = build_compacted_topology_from_scan(
            Path::new("grid"),
            wiggly_grid(4.0),
            CompactionOptions {
                tolerance_m,
                ..Default::default()
            },
        )
        .expect("compacted topology builds");

        assert_eq!(summary.source_node_count, full.nodes.len() as u64);
        assert_eq!(summary.source_edge_count, full.edge_count() as u64);
        assert_eq!(
            summary.removed_node_count,
            (full.nodes.len() - compacted.nodes.len()) as u64
        );
        assert_eq!(
            summary.removed_edge_count,
            (full.edge_count() - compacted.edge_count()) as u64
        );
        if tolerance_m >= 1.0 {
            assert!(summary.removed_node_count > 0);
        }
        assert!(summary.max_deviation_m <= tolerance_m);

        // Every node that is not a plain shape node stays where it was:
        // junctions, dead ends and the signal on a shape node.
        let kept = compacted
            .nodes
            .iter()
            .map(node_key)
            .collect::<FxHashSet<_>>();
        let ebt = &full.edge_based_topology;
        for (node, position) in full.nodes.iter().enumerate() {
            let out = &ebt.node_edge_order
                [ebt.node_first_out[node] as usize..ebt.node_first_out[node + 1] as usize];
            let neighbours = out
                .iter()
                .map(|&edge| full.routing_edge(edge as usize).to)
                .chain(
                    (0..full.edge_count())
                        .map(|edge| full.routing_edge(edge))
                        .filter(|edge| edge.to.0 as usize == node)
                        .map(|edge| edge.from),
                )
                .collect::<FxHashSet<_>>();
            if neighbours.len() != 2 {
                assert!(kept.contains(&node_key(position)), "junction {node} stays");
            }
        }
        assert_eq!(kept.len(), compacted.nodes.len());

        // The compacted edges are the full edges merged through the
        // removed nodes: same ends, way, direction, flags and length.
        let merged = contract(&full, &compacted);
        assert_eq!(
            sorted(merged.iter().map(|(edge, _)| edge.clone()).collect()),
            sorted(identities(&compacted)),
            "tolerance {tolerance_m}"
        );

        // Every source vertex of a merged edge lies within the tolerance
        // of the edge, and every point of the edge near the source shape.
        for (_, shape) in &merged {
            let (from, to) = (shape[0], *shape.last().expect("shape"));
            for point in shape {
                assert!(distance_to_segment(*point, from, to) <= tolerance_m + 1e-6);
            }
            for step in 0..=50 {
                let t = step as f64 / 50.0;
                let on_edge = [
                    from[0] + (to[0] - from[0]) * t,
                    from[1] + (to[1] - from[1]) * t,
                ];
                let nearest = shape
                    .windows(2)
                    .map(|pair| distance_to_segment(on_edge, pair[0], pair[1]))
                    .fold(f64::INFINITY, f64::min);
                assert!(nearest <= tolerance_m + 1e-6);
            }
        }

        // Restrictions and components carry over.
        assert_eq!(
            full.turn_restrictions.len(),
            compacted.turn_restrictions.len()
        );
        assert!(!compacted.turn_restrictions.is_empty());
        let restriction_ways = |topology: &TopologyBundle| {
            sorted(
                topology
                    .turn_restrictions
                    .iter()
                    .map(|restriction| {
                        let ways = restriction
                            .edge_path
                            .iter()
                            .map(|edge| topology.edge_source_way_id(edge.0 as usize))
                            .collect::<Vec<_>>();
                        let via = topology
                            .routing_edge(restriction.edge_path[0].0 as usize)
                            .to;
                        (
                            restriction.relation_id,
                            ways,
                            node_key(&topology.nodes[via.0 as usize]),
                        )
                    })
                    .collect(),
            )
        };
        assert_eq!(restriction_ways(&full), restriction_ways(&compacted));
        let components = |topology: &TopologyBundle| {
            topology
                .node_component_ids
                .iter()
                .collect::<FxHashSet<_>>()
                .len()
        };
        assert_eq!(components(&full), components(&compacted));
    }
}

#[test]
fn short_segments_stay_edges_and_merged_edges_add_up_durations() {
    // Segments of 0.3 m round to zero metres each. A profile takes the
    // length of such an edge from its coordinates, so they stay edges; node
    // 6 is the only one that goes.
    let nodes = [
        (1, 0.0, 0.0, 0.0),
        (2, 0.3, 0.0, 0.0),
        (3, 0.6, 0.0, 0.0),
        (4, 0.9, 0.0, 0.0),
        (5, 1.2, 0.0, 0.0),
        (6, 101.2, 0.0, 0.0),
        (7, 201.2, 0.0, 0.0),
    ];
    let mut scan = scan(&nodes, &[(10, &[1, 2, 3, 4, 5, 6, 7])]);
    scan.pending_ways[0].duration_s = Some(600.0);
    assert_eq!(removed(&scan, 1.0), [6]);
    let (compacted, _, _) = build_compacted_topology_from_scan(
        Path::new("line"),
        scan,
        CompactionOptions {
            tolerance_m: 1.0,
            ..Default::default()
        },
    )
    .expect("compacted topology builds");
    assert_eq!(compacted.nodes.len(), 6);
    assert_eq!(compacted.edge_count(), 10);
    let mut lengths = (0..10)
        .map(|edge| compacted.routing_edge(edge).length_m)
        .collect::<Vec<_>>();
    lengths.sort_unstable();
    assert_eq!(lengths, [0, 0, 0, 0, 0, 0, 0, 0, 200, 200]);
    // The duration of the way is shared out over both directions.
    let duration = (0..10)
        .map(|edge| compacted.edge_profile(edge).duration_s.expect("duration"))
        .sum::<f64>();
    assert!((duration - 1200.0).abs() < 1e-6, "{duration}");
}

#[test]
fn rejects_tolerances_outside_the_range() {
    assert!(
        CompactionOptions {
            tolerance_m: 0.0,
            ..Default::default()
        }
        .validate()
        .is_ok()
    );
    assert!(
        CompactionOptions {
            tolerance_m: 5.0,
            ..Default::default()
        }
        .validate()
        .is_ok()
    );
    for tolerance_m in [-1.0, f64::NAN, f64::INFINITY, 1_000.0] {
        assert!(
            CompactionOptions {
                tolerance_m,
                ..Default::default()
            }
            .validate()
            .is_err()
        );
    }
}

/// A point snaps to a compacted network at the same distance as to the
/// source network, to within the tolerance, and the place it snaps to lies
/// within the tolerance of the source geometry.
///
/// The snapped position itself can move farther than the tolerance: the
/// nearest point of a line that turned slightly, seen from far away, slides
/// along the line, and a point between two streets can change sides.
#[test]
fn points_snap_to_a_compacted_network_within_the_tolerance() {
    use std::sync::Arc;

    use netweevil_query::{LabeledPoint, PreparedRoutingEngine, SnapOptions};

    let profile = netweevil_profile::load_profile(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/profiles/car_research_v1.yml"),
    )
    .expect("car profile loads");
    let engine = |topology: TopologyBundle| {
        let metrics = netweevil_profile::compile_profile_bundle(
            &profile,
            &topology,
            netweevil_core::CacheBundleId::new("grid"),
        )
        .expect("profile compiles");
        PreparedRoutingEngine::new(Arc::new(topology), Arc::new(metrics), None)
            .expect("engine builds")
    };
    let (full, _, _) = build_topology_from_scan(Path::new("grid"), wiggly_grid(4.0), &mut |_| {})
        .expect("full topology builds");
    let segments = (0..full.edge_count())
        .map(|edge| {
            let edge = full.routing_edge(edge);
            (
                metres(&full.nodes[edge.from.0 as usize]),
                metres(&full.nodes[edge.to.0 as usize]),
            )
        })
        .collect::<Vec<_>>();
    let full_engine = engine(full);
    let options = SnapOptions {
        max_distance_m: 5_000.0,
        ..SnapOptions::default()
    };

    for tolerance_m in [0.0, 1.0, 5.0] {
        let (compacted, _, summary) = build_compacted_topology_from_scan(
            Path::new("grid"),
            wiggly_grid(4.0),
            CompactionOptions {
                tolerance_m,
                ..Default::default()
            },
        )
        .expect("compacted topology builds");
        assert!(tolerance_m == 0.0 || summary.removed_node_count > 0);
        let compacted_engine = engine(compacted);
        // The snapper measures in a local plane and the check below in
        // another; they agree to well under a millimetre at this extent.
        let slack_m = 1.0e-3;
        let mut random = Sequence(11);
        let mut moved = 0;
        for index in 0..600 {
            // The grid spans 1000 m; points fall on and around it.
            let (lon, lat) = lon_lat(
                random.next() * 1_400.0 - 200.0,
                random.next() * 1_400.0 - 200.0,
            );
            let point = LabeledPoint {
                id: format!("p{index}"),
                lon,
                lat,
                z: None,
            };
            for is_origin in [true, false] {
                let nearest = |engine: &PreparedRoutingEngine| {
                    engine
                        .snap_route_candidates_with_options(&point, &options, is_origin)
                        .expect("the point snaps")
                        .remove(0)
                };
                let (before, after) = (nearest(&full_engine), nearest(&compacted_engine));
                assert!(
                    (before.snap_distance_m - after.snap_distance_m).abs() <= tolerance_m + slack_m,
                    "snap distance {} became {} at {tolerance_m} m",
                    before.snap_distance_m,
                    after.snap_distance_m
                );
                let place = metres(&TopologyNode::new(
                    after.snapped_lon,
                    after.snapped_lat,
                    f64::NAN,
                ));
                let off_source = segments
                    .iter()
                    .map(|&(from, to)| distance_to_segment(place, from, to))
                    .fold(f64::INFINITY, f64::min);
                assert!(
                    off_source <= tolerance_m + slack_m,
                    "snapped {off_source} m off the source geometry at {tolerance_m} m"
                );
                let before = metres(&TopologyNode::new(
                    before.snapped_lon,
                    before.snapped_lat,
                    f64::NAN,
                ));
                if (before[0] - place[0]).hypot(before[1] - place[1]) > slack_m {
                    moved += 1;
                }
            }
        }
        if tolerance_m == 0.0 {
            assert_eq!(moved, 0, "nothing moves without a tolerance");
        } else {
            assert!(moved > 0, "the test must cover moved geometry");
        }
    }
}

fn junction_options(tolerance_m: f64) -> CompactionOptions {
    CompactionOptions {
        tolerance_m,
        mode: CompactionMode::Junction,
    }
}

/// The polyline of an edge in metres from the test origin.
fn polyline(topology: &TopologyBundle, edge: usize) -> Vec<[f64; 2]> {
    topology
        .edge_points(edge)
        .map(|point| metres(&TopologyNode::new(point.lon, point.lat, 0.0)))
        .collect()
}

/// Largest distance from the vertices and segment midpoints of `from` to
/// the line `to`.
fn directed_distance(from: &[[f64; 2]], to: &[[f64; 2]]) -> f64 {
    let to_line = |point: [f64; 2]| {
        to.windows(2)
            .map(|pair| distance_to_segment(point, pair[0], pair[1]))
            .fold(f64::INFINITY, f64::min)
    };
    from.iter()
        .copied()
        .chain(from.windows(2).map(|pair| {
            [
                (pair[0][0] + pair[1][0]) / 2.0,
                (pair[0][1] + pair[1][1]) / 2.0,
            ]
        }))
        .map(to_line)
        .fold(0.0, f64::max)
}

#[test]
fn junction_mode_keeps_junctions_as_nodes_and_shapes_as_polylines() {
    // Interior points are stored as 1e-7 degrees, about a centimetre.
    const STORED_M: f64 = 0.02;
    let (full, _, _) = build_topology_from_scan(Path::new("grid"), wiggly_grid(4.0), &mut |_| {})
        .expect("full topology builds");
    let mut point_counts = Vec::new();
    for tolerance_m in [0.0, 1.0, 5.0] {
        let (compacted, _, summary) = build_compacted_topology_from_scan(
            Path::new("grid"),
            wiggly_grid(4.0),
            junction_options(tolerance_m),
        )
        .expect("junction topology builds");
        assert_eq!(summary.mode, CompactionMode::Junction);
        assert!(compacted.has_edge_shapes());
        assert_eq!(
            summary.shape_point_count,
            compacted.edge_layers.shapes.point_count() as u64
        );
        assert!(summary.max_deviation_m <= tolerance_m);
        assert!(summary.max_along_shift_m <= tolerance_m);
        point_counts.push(summary.shape_point_count);

        // The same nodes leave the graph at every tolerance: all that are
        // not junctions, ends, signals or held by a restriction.
        assert_eq!(summary.removed_node_count, summary.candidate_node_count);
        assert_eq!(
            summary.removed_node_count,
            (full.nodes.len() - compacted.nodes.len()) as u64
        );

        // The edges are the full edges merged through the removed nodes:
        // same ends, way, direction, flags and summed length.
        let merged = contract(&full, &compacted);
        assert_eq!(
            sorted(merged.iter().map(|(edge, _)| edge.clone()).collect()),
            sorted(identities(&compacted)),
            "tolerance {tolerance_m}"
        );

        // No edge from a node to itself and no two edges of one direction
        // between the same nodes.
        let mut ends = FxHashSet::default();
        for edge in 0..compacted.edge_count() {
            let routing = compacted.routing_edge(edge);
            assert_ne!(routing.from, routing.to);
            assert!(ends.insert((routing.from, routing.to)));
        }

        for edge in 0..compacted.edge_count() {
            let routing = compacted.routing_edge(edge);
            let line = polyline(&compacted, edge);
            let identity = &identities(&compacted)[edge];
            let (_, shape) = merged
                .iter()
                .find(|(candidate, _)| candidate == identity)
                .expect("the edge has a source run");

            // The polyline starts and ends at the nodes and stays within
            // the tolerance of the source shape, and the shape of it.
            assert_eq!(
                node_key(&compacted.nodes[routing.from.0 as usize]),
                identity.from
            );
            assert!(directed_distance(shape, &line) <= tolerance_m + STORED_M);
            assert!(directed_distance(&line, shape) <= tolerance_m + STORED_M);

            // Shares rise from 0 to 1.
            let shares = compacted
                .edge_points(edge)
                .map(|point| point.share)
                .collect::<Vec<_>>();
            assert_eq!((shares[0], *shares.last().expect("share")), (0.0, 1.0));
            assert!(shares.windows(2).all(|pair| pair[0] <= pair[1]));

            // Within the exact reach of each end the polyline is the
            // source shape, node for node, and one node beyond it.
            let reach = f64::from(netweevil_core::EXACT_SHAPE_REACH_M);
            for (shape, line) in [
                (shape.clone(), line.clone()),
                (
                    shape.iter().rev().copied().collect::<Vec<_>>(),
                    line.iter().rev().copied().collect::<Vec<_>>(),
                ),
            ] {
                let mut along = 0.0;
                for index in 1..shape.len() - 1 {
                    along += ((shape[index][0] - shape[index - 1][0])
                        .hypot(shape[index][1] - shape[index - 1][1]))
                    .round();
                    let stored = line[index.min(line.len() - 1)];
                    assert!(
                        (stored[0] - shape[index][0]).hypot(stored[1] - shape[index][1])
                            <= STORED_M,
                        "tolerance {tolerance_m}: node {index} of edge {edge} is kept"
                    );
                    if along >= reach {
                        break;
                    }
                }
            }
        }

        // The two directions of a street share one stored polyline.
        for edge in 0..compacted.edge_count() {
            let routing = compacted.routing_edge(edge);
            let Some(reverse) = (0..compacted.edge_count()).find(|&other| {
                let other = compacted.routing_edge(other);
                other.from == routing.to && other.to == routing.from
            }) else {
                continue;
            };
            assert_eq!(
                compacted.edge_shape_row(edge),
                compacted.edge_shape_row(reverse)
            );
            let mut back = polyline(&compacted, reverse);
            back.reverse();
            assert_eq!(polyline(&compacted, edge), back);
        }

        // Restrictions carry over.
        assert_eq!(
            full.turn_restrictions.len(),
            compacted.turn_restrictions.len()
        );
    }
    // A larger tolerance keeps fewer points; zero keeps every node that is
    // not on the line between its neighbours.
    assert!(point_counts[0] >= point_counts[1] && point_counts[1] >= point_counts[2]);
    assert!(point_counts[2] > 0);
}

#[test]
fn junction_mode_keeps_loops_and_parallel_streets_apart() {
    // Way 10 leaves junction 1 and comes back to it. Ways 11 and 12 both
    // run from junction 1 to junction 5. Way 13 makes 1 and 5 junctions.
    let scan = scan(
        &[
            (1, 0.0, 0.0, 0.0),
            (2, 100.0, 100.0, 0.0),
            (3, 200.0, 0.0, 0.0),
            (4, 100.0, -100.0, 0.0),
            (5, 0.0, 400.0, 0.0),
            (6, -50.0, 200.0, 0.0),
            (7, 50.0, 200.0, 0.0),
            (8, -300.0, 0.0, 0.0),
            (9, -300.0, 400.0, 0.0),
        ],
        &[
            (10, &[1, 2, 3, 4, 1]),
            (11, &[1, 6, 5]),
            (12, &[1, 7, 5]),
            (13, &[8, 1]),
            (14, &[5, 9]),
        ],
    );
    let (compacted, _, _) =
        build_compacted_topology_from_scan(Path::new("loop"), scan, junction_options(1.0))
            .expect("junction topology builds");
    let mut ends = FxHashSet::default();
    for edge in 0..compacted.edge_count() {
        let routing = compacted.routing_edge(edge);
        assert_ne!(routing.from, routing.to, "no edge from a node to itself");
        assert!(
            ends.insert((routing.from, routing.to)),
            "one edge per direction between two nodes"
        );
    }
    // The loop keeps two of its three inner nodes and one of the two
    // parallel streets keeps its middle node.
    assert_eq!(compacted.nodes.len(), 4 + 2 + 1);
}

#[test]
fn junction_mode_keeps_the_node_of_a_hairpin() {
    // A path runs 200 m north, turns back at node 3 and returns 2 m to the
    // east. Node 6 is a right-angle bend on the way out.
    let scan = scan(
        &[
            (1, 0.0, 0.0, 0.0),
            (2, 0.0, 100.0, 0.0),
            (3, 1.0, 200.0, 0.0),
            (4, 2.0, 100.0, 0.0),
            (5, 2.0, 0.0, 0.0),
            (6, 100.0, 0.0, 0.0),
            (7, 100.0, 100.0, 0.0),
        ],
        &[(10, &[1, 2, 3, 4, 5, 6, 7])],
    );
    let (compacted, _, _) =
        build_compacted_topology_from_scan(Path::new("hairpin"), scan, junction_options(1.0))
            .expect("junction topology builds");
    // The two ends and the hairpin are nodes. The bend is a polyline point.
    assert_eq!(compacted.nodes.len(), 3);
    let hairpin = lon_lat(1.0, 200.0);
    assert!(compacted.nodes.iter().any(|node| {
        (node.lon() - hairpin.0).abs() < 1e-6 && (node.lat() - hairpin.1).abs() < 1e-6
    }));
    assert!((0..compacted.edge_count()).any(|edge| compacted.edge_has_interior(edge)));
}
