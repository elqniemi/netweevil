use super::*;
use crate::{EdgeId, NodeId, NodeSpatialIndex, TopologyEdgeLayers};

/// Nodes on a line, 0.001 degrees apart, with two-way edges between
/// neighbours, except that `gap` parts them.
fn line(nodes: usize, gap: usize) -> TopologyBundle {
    let points = (0..nodes)
        .map(|node| TopologyNode::new(6.0 + node as f64 * 0.001, 53.0, f64::NAN))
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    for node in (0..nodes - 1).filter(|node| *node != gap) {
        for (from, to) in [(node, node + 1), (node + 1, node)] {
            edges.push(crate::DirectedEdge {
                edge_id: EdgeId(edges.len() as u32),
                from: NodeId(from as u32),
                to: NodeId(to as u32),
                source_way_id: 7,
                length_m: 67,
                ascent_m: 0.0,
                descent_m: 0.0,
                feature_row: NO_FEATURE_ROW,
                source_direction: if from < to { 1 } else { -1 },
                temporal_rule_id: None,
                duration_s: None,
                road_class: Default::default(),
                surface: Default::default(),
                smoothness: Default::default(),
                access_mask: Default::default(),
                is_toll: false,
                max_speed_kph: None,
                lanes: None,
                name_index: None,
                flags: 0,
            });
        }
    }
    let layers = TopologyEdgeLayers::from_directed_edges(&edges);
    TopologyBundle {
        schema_version: crate::TOPOLOGY_BUNDLE_SCHEMA_VERSION,
        source_path: "test".into(),
        edge_based_topology: EdgeBasedTopology::build(nodes, edges.len(), |edge| {
            (edges[edge].from.0, edges[edge].to.0)
        }),
        edge_layers: layers,
        turn_restrictions: Vec::new(),
        names: Vec::new(),
        spatial_index: NodeSpatialIndex::build(&points),
        node_component_ids: (0..nodes).map(|node| u32::from(node > gap)).collect(),
        nodes: points.into(),
        edge_component_ids: Column::new(),
        feature_attributes: Default::default(),
        temporal_rule_sets: Vec::new(),
        regions: Default::default(),
        elevation: Default::default(),
    }
}

#[test]
fn an_added_edge_joins_rows_components_and_shapes() {
    let base = line(6, 2);
    let measures = EdgeMeasures {
        length_m: 80,
        ascent_m: 0.0,
        descent_m: 0.0,
        max_grades_permille: (0, 0),
    };
    let edge = |from: u32, to: u32| AddedEdge {
        routing: RoutingEdge::new(NodeId(from), NodeId(to), 0, None, 0),
        measures,
        attributes: EdgeProfileAttributes::default(),
        source_way_id: -1,
        source_direction: 1,
        feature_row: NO_FEATURE_ROW,
        name_index: None,
        vehicle_restrictions: Vec::new(),
    };
    let bend = crate::ShapePoint {
        lon: 6.0025,
        lat: 53.0003,
        z: f64::NAN,
        share: 0.5,
    };
    let extension = TopologyExtension {
        nodes: vec![AddedNode {
            node: TopologyNode::new(6.0035, 53.001, f64::NAN),
            near: Some(3),
        }],
        edges: vec![edge(2, 3), edge(3, 6)],
        moved_nodes: vec![(0, TopologyNode::new(5.999, 53.0, f64::NAN))],
        remeasured: vec![(
            0,
            EdgeMeasures {
                length_m: 134,
                ..measures
            },
        )],
        shapes: EdgeShapeEdits {
            rows: vec![vec![bend]],
            edges: vec![(8, Some((0, false)))],
        },
    };
    let changed = base.extended(&extension);
    assert_eq!((changed.nodes.len(), changed.edge_count()), (7, 10));
    assert_eq!(changed.edges_from(2), [3, 8]);
    assert_eq!(changed.edges_after(2), [3, 8]);
    assert_eq!(changed.edges_into(3), [5, 8]);
    assert_eq!(changed.edges_into(6), [9]);
    assert_eq!(changed.edges_from(6), [0_u32; 0]);
    assert_eq!(base.edges_from(2), [3]);
    assert_eq!(base.opposite_edge(0), Some(1));
    assert_eq!(changed.opposite_edge(8), None);
    assert_eq!(changed.routing_edge(0).length_m, 134);
    assert_eq!(changed.edge_geometry(8).len(), 3);
    assert_eq!(changed.edge_points(8).nth(1).unwrap().lat, 53.0003);
    assert!(!changed.edge_has_interior(9));
    // One component now, with the number of the larger part.
    let component = changed.node_component_id(0);
    assert!((0..7).all(|node| changed.node_component_id(node) == component));
    // The rows of a full build.
    let contiguous = changed.contiguous_adjacency();
    for edge in 0..changed.edge_count() {
        let range = contiguous.edge_transition_first_out[edge] as usize
            ..contiguous.edge_transition_first_out[edge + 1] as usize;
        assert_eq!(
            contiguous.edge_transition_edges[range],
            *changed.edges_after(edge)
        );
    }
    // Every node is listed in the cell of its position.
    let index = changed.spatial_index.as_ref().unwrap();
    for (node, position) in changed.nodes.iter().enumerate() {
        let cell = index.cells[index.cell_at(position.lon(), position.lat())];
        let listed =
            &index.node_ids[cell.node_start as usize..(cell.node_start + cell.node_len) as usize];
        assert!(listed.contains(&(node as u32)), "node {node}");
    }
}
