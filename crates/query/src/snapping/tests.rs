use super::*;
use netweevil_core::{NodeSpatialIndex, SpatialIndexCell, TopologyBounds};

#[test]
fn finite_global_snap_radius_is_bounded_by_the_node_grid() {
    let topology = TopologyBundle {
        schema_version: 1,
        source_path: "test".into(),
        nodes: vec![TopologyNode::new(6.0, 53.0, 0.0)].into(),
        edge_layers: Default::default(),
        feature_attributes: Default::default(),
        temporal_rule_sets: vec![],
        regions: Default::default(),
        elevation: Default::default(),
        turn_restrictions: vec![],
        names: vec![],
        edge_based_topology: Default::default(),
        spatial_index: None,
        node_component_ids: vec![0].into(),
        edge_component_ids: vec![].into(),
    };
    let index = NodeSpatialIndex {
        bounds: TopologyBounds {
            min_lon: 6.0,
            min_lat: 53.0,
            max_lon: 6.001,
            max_lat: 53.001,
        },
        columns: 1,
        rows: 1,
        cell_width_deg: 0.001,
        cell_height_deg: 0.001,
        cells: vec![SpatialIndexCell {
            node_start: 0,
            node_len: 1,
        }]
        .into(),
        node_ids: vec![0].into(),
    };
    for (lon, lat) in [(6.0, 53.0), (-180.0, -90.0), (180.0, 90.0)] {
        let point = LabeledPoint {
            id: "global".into(),
            lon,
            lat,
            z: None,
        };
        let mut found = Vec::new();
        for_each_spatial_node(&topology, &index, &point, f64::MAX, &mut |node, _| {
            found.push(node)
        });
        assert_eq!(found, vec![0]);
    }
}

#[test]
fn nearest_segments_group_directions_and_rank_by_distance() {
    use crate::tests::fixtures::{forbidden_uturn_topology, point, snap_within, uniform_metrics};
    // Two-way segment 0 <-> 1 along the latitude, one-way edge 2 north.
    let topology = forbidden_uturn_topology();
    let metrics = uniform_metrics(topology.edge_count(), 10.0);
    let graph = build_routing_graph(&topology, &metrics).unwrap();
    let located = point("p", 6.0004, 53.0001);

    let nearest = nearest_segments(&topology, &graph, &located, &snap_within(500.0), 5).unwrap();
    let edges = nearest
        .iter()
        .map(|segment| {
            let mut edges = segment
                .edges
                .iter()
                .map(|edge| edge.edge_index)
                .collect::<Vec<_>>();
            edges.sort_unstable();
            edges
        })
        .collect::<Vec<_>>();
    assert_eq!(edges, vec![vec![0, 1], vec![2]]);
    assert!(nearest[0].distance_m < nearest[1].distance_m);
    let fractions = nearest[0]
        .edges
        .iter()
        .map(|edge| edge.fraction)
        .sum::<f64>();
    assert!(
        (fractions - 1.0).abs() < 1e-9,
        "opposite directions mirror the fraction"
    );

    let only = nearest_segments(&topology, &graph, &located, &snap_within(500.0), 1).unwrap();
    assert_eq!(only.len(), 1);
    assert!(
        nearest_segments(&topology, &graph, &located, &snap_within(1.0), 3)
            .unwrap()
            .is_empty()
    );
}

/// Forty nodes that no route can leave lie nearer to the point than the end
/// of the only usable edge. The usable node is found however many unusable
/// ones are nearer.
#[test]
fn unusable_nodes_do_not_hide_a_usable_node_farther_away() {
    use crate::tests::fixtures::{edge, metrics, point, snap_within, topology};
    let mut nodes = (0..40)
        .map(|index| (6.0 + f64::from(index) * 1.0e-6, 53.0001))
        .collect::<Vec<_>>();
    nodes.push((6.002, 53.0));
    nodes.push((6.004, 53.0));
    let mut edges = (0..39)
        .map(|index| edge(index, index, index + 1, 1, 1))
        .collect::<Vec<_>>();
    edges.push(edge(39, 40, 41, 2, 134));
    edges.push(edge(40, 41, 40, 2, 134));
    let topology = topology("hidden-node", &nodes, &edges);
    // Only the last two edges have a cost.
    let mut costs = vec![f64::INFINITY; 41];
    costs[39] = 10.0;
    costs[40] = 10.0;
    let mut metrics = metrics(&costs);
    for edge in 0..39 {
        crate::tests::fixtures::set_edge_cost(&mut metrics, edge, None);
    }
    let graph = build_routing_graph(&topology, &metrics).unwrap();
    let located = point("p", 6.0, 53.0);

    for is_origin in [true, false] {
        let candidates = snap_candidates_with_options(
            &topology,
            &graph,
            &located,
            &snap_within(500.0),
            is_origin,
        )
        .unwrap();
        assert_eq!(candidates[0].snapped_node_id, 40);
        assert!(candidates[0].snapped_edge_id.is_none());
        assert!((candidates[0].snap_distance_m - 133.8).abs() < 1.0);
        // The widening search and one scan at the full radius agree.
        let single = snap_candidates_single_scan(
            &topology,
            &graph,
            &located,
            &snap_within(500.0),
            is_origin,
        )
        .unwrap();
        assert_eq!(
            candidates
                .iter()
                .map(snap_candidate_key)
                .collect::<Vec<_>>(),
            single.iter().map(snap_candidate_key).collect::<Vec<_>>()
        );
    }
}

#[test]
fn the_candidate_cut_keeps_both_directions_of_the_last_edge() {
    let node = |id: u32, distance: f64| SnappedPoint {
        point_id: "p".into(),
        requested_lon: 6.0,
        requested_lat: 53.0,
        snapped_node_id: id,
        snapped_lon: 6.0 + f64::from(id) * 1e-4,
        snapped_lat: 53.0,
        snapped_z: 0.0,
        snap_distance_m: distance,
        snapped_edge_id: None,
        snapped_edge_fraction: None,
        snapped_from_node_id: None,
        snapped_to_node_id: None,
        component_id: None,
    };
    let edge = |id: u32, from: u32, to: u32, fraction: f64| SnappedPoint {
        snapped_edge_id: Some(id),
        snapped_edge_fraction: Some(fraction),
        snapped_from_node_id: Some(from),
        snapped_to_node_id: Some(to),
        snapped_lon: 6.01,
        ..node(from, 50.0)
    };
    // Seven nearer nodes, then the two directions of one edge at one
    // distance, then another edge.
    let mut candidates = (0..7).map(|id| node(id, f64::from(id))).collect::<Vec<_>>();
    candidates.push(edge(100, 20, 21, 0.4));
    candidates.push(edge(101, 21, 20, 0.6));
    candidates.push(edge(102, 30, 31, 0.5));
    truncate_snap_candidates(&mut candidates);
    assert_eq!(candidates.len(), MAX_SNAP_CANDIDATES + 1);
    assert_eq!(candidates[7].snapped_edge_id, Some(100));
    assert_eq!(candidates[8].snapped_edge_id, Some(101));

    // A cut that does not fall inside a pair keeps the plain limit.
    let mut candidates = (0..6).map(|id| node(id, f64::from(id))).collect::<Vec<_>>();
    candidates.push(edge(100, 20, 21, 0.4));
    candidates.push(edge(101, 21, 20, 0.6));
    candidates.push(edge(102, 30, 31, 0.5));
    truncate_snap_candidates(&mut candidates);
    assert_eq!(candidates.len(), MAX_SNAP_CANDIDATES);
}
