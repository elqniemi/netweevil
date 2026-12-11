use netweevil_core::{CompiledEdgeMetric, EdgeId, TurnRestriction, TurnRestrictionKind};

use super::*;
use crate::tests::fixtures::{edge, topology, uniform_metrics};

#[test]
fn offsets_close_the_last_row() {
    assert_eq!(offsets(vec![2, 0, 3]), vec![0, 2, 2, 5]);
    assert_eq!(offsets(Vec::new()), vec![0]);
}

#[test]
fn grouping_keeps_items_in_order() {
    let rows = 3 * ROW_CHUNK + 7;
    let row_of = |item: usize| (item * 7 % rows) as u32;
    let items = 5 * rows / 2;
    let (first, order) = group_by_row(rows, items, row_of);
    let mut expected = vec![Vec::new(); rows];
    for item in 0..items {
        expected[row_of(item) as usize].push(item as u32);
    }
    for (row, expected) in expected.iter().enumerate() {
        assert_eq!(
            &order[first[row] as usize..first[row + 1] as usize],
            expected.as_slice()
        );
    }
}

#[test]
fn turn_classes_are_numbered_in_order_of_appearance() {
    let chunk = |values: &[f64]| TurnChunk {
        values: values.to_vec(),
        overflow: false,
    };
    let chunks = [chunk(&[0.0, 5.0]), chunk(&[-0.0, 5.0, 0.0])];
    let mut first = [0, 1, 0];
    let mut second = [0, 1, 2];
    let values = merge_turn_classes(&chunks, vec![&mut first, &mut second]).unwrap();
    assert_eq!(
        values
            .iter()
            .map(|value| value.to_bits())
            .collect::<Vec<_>>(),
        [0.0_f64, 5.0, -0.0].map(f64::to_bits)
    );
    assert_eq!((first, second), ([0, 1, 0], [2, 1, 0]));

    let many = (0..200).map(f64::from).collect::<Vec<_>>();
    let more = (200..300).map(f64::from).collect::<Vec<_>>();
    assert!(merge_turn_classes(&[chunk(&many), chunk(&more)], Vec::new()).is_none());
}

/// The arrays by the definition of each, one edge at a time.
#[test]
fn arrays_match_their_definitions() {
    let side = 140_u32;
    let nodes = (0..side * side)
        .map(|index| {
            (
                6.0 + f64::from(index % side) * 0.001,
                53.0 + f64::from(index / side) * 0.001 + f64::from(index % 5) * 1e-5,
            )
        })
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    for index in 0..side * side {
        for neighbour in [index + 1, index + side] {
            if neighbour < side * side && (neighbour == index + side || neighbour % side != 0) {
                for (from, to) in [(index, neighbour), (neighbour, index)] {
                    edges.push(edge(edges.len() as u32, from, to, i64::from(index), 70));
                }
            }
        }
    }
    let mut topology = topology("grid", &nodes, &edges);
    let edge_count = topology.edge_count();
    assert!(edge_count > 4 * ROW_CHUNK);
    let mut metrics = uniform_metrics(edge_count, 5.0);
    metrics.turn_costs.left_penalty_s = 7.5;
    metrics.turn_costs.right_penalty_s = 2.5;
    metrics.turn_costs.uturn_penalty_s = 60.0;
    metrics.turn_costs.cost_time_weight = 1.3;
    for edge in (0..edge_count).step_by(11) {
        metrics.edge_metrics[edge] = CompiledEdgeMetric::ABSENT;
    }
    let adjacency = topology.edge_based_topology.clone();
    let next_edges = |edge: usize| {
        let range = adjacency.edge_transition_first_out[edge] as usize
            ..adjacency.edge_transition_first_out[edge + 1] as usize;
        &adjacency.edge_transition_edges[range]
    };
    for edge in (0..edge_count).step_by(97) {
        topology.turn_restrictions.push(TurnRestriction {
            kind: TurnRestrictionKind::NoTurn,
            edge_path: vec![EdgeId(edge as u32), EdgeId(next_edges(edge)[1])],
            mode_mask: netweevil_core::AccessMask::new(u16::MAX),
            condition: None,
            relation_id: 0,
        });
    }

    let mut compiled = metrics.clone();
    compile_routing_graph(&topology, &mut compiled).unwrap();
    let arrays = compiled.routing_graph().unwrap();
    arrays.validate(nodes.len(), edge_count).unwrap();

    let open = |edge: u32| {
        metrics.edge_metrics[edge as usize]
            .generalized_cost()
            .is_some()
    };
    let mut outgoing = vec![Vec::new(); nodes.len()];
    let mut incoming = vec![Vec::new(); nodes.len()];
    for node in 0..nodes.len() {
        for &edge in &adjacency.node_edge_order
            [adjacency.node_first_out[node] as usize..adjacency.node_first_out[node + 1] as usize]
        {
            if open(edge) {
                outgoing[node].push(edge);
                incoming[topology.routing_edge(edge as usize).to.0 as usize].push(edge);
            }
        }
    }
    let mut reverse = vec![Vec::new(); edge_count];
    let mut forward_first = vec![0_u32];
    let mut forward_edges = Vec::new();
    let mut costs = Vec::new();
    let mut seconds = Vec::new();
    for edge in 0..edge_count {
        for &next in next_edges(edge) {
            let forbidden = topology
                .turn_restrictions
                .get(edge / 97)
                .is_some_and(|restriction| {
                    restriction.edge_path == [EdgeId(edge as u32), EdgeId(next)]
                });
            if open(edge as u32) && open(next) && !forbidden {
                reverse[next as usize].push((edge as u32, forward_edges.len() as u32));
                forward_edges.push(next);
                costs.push(5.0 + turn_penalty_cost(&metrics, &topology, edge, next as usize));
                seconds.push(turn_penalty_seconds(
                    &topology,
                    &metrics,
                    edge,
                    next as usize,
                ));
            }
        }
        forward_first.push(forward_edges.len() as u32);
    }
    let first_of = |rows: &[Vec<u32>]| offsets(rows.iter().map(|row| row.len() as u32).collect());
    assert_eq!(arrays.first_out.values, first_of(&outgoing));
    assert_eq!(arrays.edge_order.values, outgoing.concat());
    assert_eq!(arrays.incoming_first_out.values, first_of(&incoming));
    assert_eq!(arrays.incoming_edge_order.values, incoming.concat());
    assert_eq!(arrays.transition_first_out.values, forward_first);
    assert_eq!(arrays.transition_edges.values, forward_edges);
    assert_eq!(arrays.transition_costs.values, costs);
    let reverse = reverse.concat();
    let (tails, positions): (Vec<u32>, Vec<u32>) = reverse.into_iter().unzip();
    assert_eq!(arrays.reverse_transition_edges.values, tails);
    assert_eq!(arrays.reverse_transition_forward.values, positions);
    let table = arrays
        .turn_second_classes
        .values
        .iter()
        .map(|class| arrays.turn_second_values[usize::from(*class)])
        .collect::<Vec<_>>();
    assert_eq!(table, seconds);
    assert!(arrays.turn_second_values.len() >= 4);
}
