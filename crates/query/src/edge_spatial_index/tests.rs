use super::{EdgeSpatialIndex, LEAF_SIZE, METERS_PER_DEGREE, build_tree, routable_edge_set};
use crate::tests::fixtures::{edge, topology, uniform_metrics};

/// The tree query returns exactly the edges a brute-force bbox test finds.
#[test]
fn edges_in_bbox_matches_brute_force() {
    let topology = grid();
    let metrics = uniform_metrics(topology.edge_count(), 5.0);
    let graph = crate::build_routing_graph(&topology, &metrics).unwrap();

    for bbox in [
        [6.0, 53.0, 6.0005, 53.0005],
        [6.0012, 53.0012, 6.0038, 53.0021],
        [5.0, 52.0, 7.0, 54.0],
        [6.0101, 53.0, 6.02, 53.01],
    ] {
        let expected = (0..topology.edge_count() as u32)
            .filter(|&index| {
                let edge = topology.routing_edge(index as usize);
                let (from, to) = (
                    &topology.nodes[edge.from.0 as usize],
                    &topology.nodes[edge.to.0 as usize],
                );
                from.lon().min(to.lon()) <= bbox[2]
                    && from.lon().max(to.lon()) >= bbox[0]
                    && from.lat().min(to.lat()) <= bbox[3]
                    && from.lat().max(to.lat()) >= bbox[1]
            })
            .collect::<Vec<_>>();
        assert_eq!(
            graph.edge_spatial_index.edges_in_bbox(&topology, bbox),
            expected,
            "bbox {bbox:?}"
        );
    }
}

/// A 6 x 6 grid of 70 m two-way segments.
fn grid() -> netweevil_core::TopologyBundle {
    let side = 6_u32;
    let nodes = (0..side * side)
        .map(|index| {
            (
                6.0 + f64::from(index % side) * 0.001,
                53.0 + f64::from(index / side) * 0.001,
            )
        })
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    for index in 0..side * side {
        for neighbour in [index + 1, index + side] {
            let same_row = neighbour == index + side || neighbour % side != 0;
            if neighbour < side * side && same_row {
                for (from, to) in [(index, neighbour), (neighbour, index)] {
                    edges.push(edge(edges.len() as u32, from, to, i64::from(index), 70));
                }
            }
        }
    }
    topology("grid", &nodes, &edges)
}

/// A tree over every edge restricted to a subset answers like a tree built
/// over the subset: the same bbox edges, and the same candidates once each
/// is tested against the query radius as snapping and avoid resolution do.
#[test]
fn restricted_tree_answers_like_a_tree_of_the_subset() {
    let topology = grid();
    let all = vec![1.0; topology.edge_count()];
    let subset = (0..topology.edge_count())
        .map(|edge| if edge % 3 == 0 { f64::INFINITY } else { 1.0 })
        .collect::<Vec<_>>();
    let full = EdgeSpatialIndex::build(&topology, &all);
    let restricted = full.restricted_to(routable_edge_set(&subset).into());
    let dedicated = EdgeSpatialIndex::build(&topology, &subset);

    for bbox in [
        [6.0, 53.0, 6.0005, 53.0005],
        [6.0012, 53.0012, 6.0038, 53.0021],
        [5.0, 52.0, 7.0, 54.0],
    ] {
        assert_eq!(
            restricted.edges_in_bbox(&topology, bbox),
            dedicated.edges_in_bbox(&topology, bbox)
        );
    }
    let within = |index: &EdgeSpatialIndex, lon: f64, lat: f64, radius_m: f64| {
        index
            .candidates(lon, lat, radius_m)
            .into_iter()
            .filter(|&edge| {
                let edge = topology.routing_edge(edge as usize);
                let from = &topology.nodes[edge.from.0 as usize];
                let to = &topology.nodes[edge.to.0 as usize];
                crate::avoid::point_segment_distance_m(lon, lat, from, to) <= radius_m
            })
            .collect::<Vec<_>>()
    };
    for (lon, lat) in [(6.0, 53.0), (6.0023, 53.0031), (6.0049, 53.0012)] {
        for radius_m in [5.0, 40.0, 120.0, 500.0] {
            let expected = within(&dedicated, lon, lat, radius_m);
            assert_eq!(within(&restricted, lon, lat, radius_m), expected);
            assert!(
                expected
                    .iter()
                    .all(|&edge| subset[edge as usize].is_finite())
            );
        }
    }
}

/// The tree by plain recursion, with the nodes numbered as they are made.
fn reference_tree(
    topology: &netweevil_core::TopologyBundle,
    edge_costs: &[f64],
) -> (Vec<netweevil_core::EdgeTreeNode>, Vec<u32>) {
    fn build(
        topology: &netweevil_core::TopologyBundle,
        nodes: &mut Vec<netweevil_core::EdgeTreeNode>,
        edges: &mut [u32],
        slot: usize,
        start: usize,
    ) {
        let mut bounds = [f64::MAX, f64::MAX, f64::MIN, f64::MIN];
        for &edge in edges.iter() {
            let edge = topology.edge_bounds(edge as usize);
            for side in 0..2 {
                bounds[side] = bounds[side].min(edge[side]);
                bounds[side + 2] = bounds[side + 2].max(edge[side + 2]);
            }
        }
        let latitude = bounds[1].abs().max(bounds[3].abs());
        let longitude_scale = latitude.to_radians().cos().max(0.0) * METERS_PER_DEGREE;
        nodes[slot].bounds = bounds;
        nodes[slot].longitude_scale = longitude_scale;
        if edges.len() <= LEAF_SIZE {
            edges.sort_unstable();
            nodes[slot].first = start as u32;
            nodes[slot].count = edges.len() as u32;
            return;
        }
        let axis = usize::from(
            (bounds[2] - bounds[0]) * longitude_scale < (bounds[3] - bounds[1]) * METERS_PER_DEGREE,
        );
        edges.sort_unstable_by(|&left, &right| {
            let center = |edge: u32| {
                let bounds = topology.edge_bounds(edge as usize);
                bounds[axis] + bounds[axis + 2]
            };
            center(left)
                .total_cmp(&center(right))
                .then(left.cmp(&right))
        });
        let child = nodes.len();
        nodes[slot].first = child as u32;
        nodes.resize(child + 2, Default::default());
        let midpoint = edges.len() / 2;
        let (left, right) = edges.split_at_mut(midpoint);
        build(topology, nodes, left, child, start);
        build(topology, nodes, right, child + 1, start + midpoint);
    }
    let mut edges = (0..edge_costs.len() as u32)
        .filter(|&edge| edge_costs[edge as usize].is_finite())
        .collect::<Vec<_>>();
    let mut nodes = vec![Default::default()];
    build(topology, &mut nodes, &mut edges, 0, 0);
    (nodes, edges)
}

/// The parallel build gives the tree of the plain recursion, node for node,
/// at sizes around every split and above the parallel threshold.
#[test]
fn parallel_build_gives_the_same_tree() {
    let side = 110_u32;
    let nodes = (0..side * side)
        .map(|index| {
            // Repeatable scatter with many equal longitudes.
            let jitter = f64::from(index.wrapping_mul(2_654_435_761) >> 22) * 1e-7;
            (
                6.0 + f64::from(index % side) * 0.001,
                53.0 + f64::from(index / side) * 0.0007 + jitter,
            )
        })
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    for index in 0..side * side {
        for neighbour in [index + 1, index + side] {
            if neighbour < side * side {
                for (from, to) in [(index, neighbour), (neighbour, index)] {
                    edges.push(edge(edges.len() as u32, from, to, i64::from(index), 70));
                }
            }
        }
    }
    let topology = topology("scatter", &nodes, &edges);
    let edge_count = topology.edge_count();
    assert!(edge_count > 2 * super::PARALLEL_EDGES);
    for indexed in (1..140).chain([1_000, 4_097, 33_333, edge_count]) {
        let costs = (0..edge_count)
            .map(|edge| if edge < indexed { 1.0 } else { f64::INFINITY })
            .collect::<Vec<_>>();
        assert!(
            build_tree(&topology, &costs) == reference_tree(&topology, &costs),
            "{indexed} edges"
        );
    }
}
