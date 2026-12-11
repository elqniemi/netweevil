use std::collections::{BTreeSet, HashMap, VecDeque};

use super::contraction::contract_with_subtree_limit;
use super::dissection::{BestCut, Cell, CutBound, Projection, inertial_flow_split};
use super::flow::{FlowGraph, flow_cut};
use super::{
    RoadStates, StateGraph, build_dataset_acceleration_bundle_with_progress, build_with_order,
    patch_edge_order,
};
use crate::test_util::{edge, topology};
use netweevil_core::{
    ACCELERATION_BUNDLE_SCHEMA_VERSION, CCH_ALGORITHM, CacheBundleId, DatasetAccelerationBundle,
    TopologyBundle,
};

fn build(topology: &TopologyBundle) -> DatasetAccelerationBundle {
    build_dataset_acceleration_bundle_with_progress(
        RoadStates::new(topology),
        CacheBundleId::new("topology-test"),
        &mut |_| {},
    )
    .expect("CCH builds")
}

fn nested_dissection_order(topology: &TopologyBundle) -> anyhow::Result<Vec<u32>> {
    let RoadStates { graph, midpoints } = RoadStates::new(topology);
    super::nested_dissection_order(&graph, midpoints)
}

/// Head edges of the upward arcs leaving `edge`, ascending.
fn upward(bundle: &DatasetAccelerationBundle, edge: usize) -> Vec<u32> {
    let rank = bundle.edge_rank[edge] as usize;
    let mut heads = bundle.upward_head[bundle.upward_range(rank)]
        .iter()
        .map(|&head| bundle.edge_order[head as usize])
        .collect::<Vec<_>>();
    heads.sort_unstable();
    heads
}

/// Head edges of the downward arcs leaving `edge`, in the bundle's row
/// order (ascending edge index).
fn downward(bundle: &DatasetAccelerationBundle, edge: usize) -> Vec<u32> {
    let rank = bundle.edge_rank[edge] as usize;
    bundle.downward_head[bundle.downward_out_range(rank)]
        .iter()
        .map(|&head| bundle.edge_order[head as usize])
        .collect()
}

fn has_arc(bundle: &DatasetAccelerationBundle, from: usize, to: u32) -> bool {
    let row = if bundle.edge_rank[from] < bundle.edge_rank[to as usize] {
        upward(bundle, from)
    } else {
        downward(bundle, from)
    };
    row.binary_search(&to).is_ok()
}

fn line_topology() -> TopologyBundle {
    topology(
        &[
            (0.0, 0.0, 0.0),
            (1.0, 0.0, 0.0),
            (2.0, 0.0, 0.0),
            (3.0, 0.0, 0.0),
        ],
        &[edge(0, 0, 1, 10), edge(1, 1, 2, 11), edge(2, 2, 3, 12)],
    )
}

/// Square grid with both travel directions between neighbouring nodes.
fn grid_topology(side: u32) -> TopologyBundle {
    let mut edges = Vec::new();
    let mut connect = |a: u32, b: u32| {
        for (from, to) in [(a, b), (b, a)] {
            let id = edges.len() as u32;
            edges.push(edge(id, from, to, 1000 + i64::from(id)));
        }
    };
    for row in 0..side {
        for col in 0..side {
            let node = row * side + col;
            if col + 1 < side {
                connect(node, node + 1);
            }
            if row + 1 < side {
                connect(node, node + side);
            }
        }
    }
    let nodes = (0..side * side)
        .map(|node| {
            (
                f64::from(node % side) * 0.001,
                f64::from(node / side) * 0.001,
                0.0,
            )
        })
        .collect::<Vec<_>>();
    topology(&nodes, &edges)
}

/// Grid cell of `side * side` nodes with unit spacing.
fn grid_cell(side: usize) -> Cell {
    let node_count = side * side;
    let mut first_out = vec![0];
    let mut heads = Vec::new();
    for node in 0..node_count {
        let (row, col) = (node / side, node % side);
        if row > 0 {
            heads.push((node - side) as u32);
        }
        if col > 0 {
            heads.push((node - 1) as u32);
        }
        if col + 1 < side {
            heads.push((node + 1) as u32);
        }
        if row + 1 < side {
            heads.push((node + side) as u32);
        }
        first_out.push(heads.len() as u32);
    }
    Cell {
        ids: (0..node_count as u32).collect(),
        first_out,
        heads,
        x: (0..node_count).map(|node| (node % side) as f32).collect(),
        y: (0..node_count).map(|node| (node / side) as f32).collect(),
    }
}

#[test]
fn builds_complete_cch_bundle_for_line_topology() {
    let bundle = build(&line_topology());

    assert_eq!(bundle.schema_version, ACCELERATION_BUNDLE_SCHEMA_VERSION);
    assert_eq!(bundle.algorithm, CCH_ALGORITHM);
    assert_eq!(bundle.stats.base_arc_count, 2);
    assert_eq!(
        bundle.stats.total_arc_count,
        bundle.stats.base_arc_count + bundle.stats.shortcut_arc_count
    );
    assert_eq!(bundle.edge_order.len(), 3);
    assert_eq!(bundle.edge_rank.len(), 3);
    assert_eq!(bundle.upward_first_out.len(), 4);
    assert_eq!(bundle.downward_first_in.len(), 4);
    assert_eq!(bundle.downward_first_out.len(), 4);
    bundle.validate().expect("consistent hierarchy");
    assert_eq!(
        bundle.upward_head.len() + bundle.downward_head.len(),
        bundle.stats.total_arc_count as usize
    );
}

#[test]
fn edge_order_is_a_valid_elimination_order() {
    let topology = grid_topology(12);
    let edge_count = topology.edge_count();
    let bundle = build(&topology);

    // The order is a permutation of all edge states and the rank table
    // is exactly its inverse, so contraction visits every state once.
    let mut sorted = bundle.edge_order.to_vec();
    sorted.sort_unstable();
    assert!(sorted.into_iter().eq(0..edge_count as u32));
    for (rank, &edge_index) in bundle.edge_order.iter().enumerate() {
        assert_eq!(bundle.edge_rank[edge_index as usize], rank as u32);
    }
    // Arcs respect the order in both directions, and each row is sorted
    // so queries can binary-search it.
    for edge_index in 0..edge_count {
        let rank = bundle.edge_rank[edge_index];
        let up = upward(&bundle, edge_index);
        let down = downward(&bundle, edge_index);
        assert!(
            up.iter()
                .all(|&head| rank < bundle.edge_rank[head as usize])
        );
        assert!(
            down.iter()
                .all(|&head| rank > bundle.edge_rank[head as usize])
        );
        assert!(up.is_sorted_by(|a, b| a < b));
        assert!(down.is_sorted_by(|a, b| a < b));
        let rank = rank as usize;
        assert!(bundle.upward_head[bundle.upward_range(rank)].is_sorted_by(|a, b| a < b));
        assert!(bundle.downward_tail[bundle.downward_range(rank)].is_sorted_by(|a, b| a < b));
    }
}

#[test]
fn inertial_flow_separates_a_grid() {
    let side = 24_usize;
    let cell = grid_cell(side);
    let split = inertial_flow_split(&cell)
        .expect("split builds")
        .expect("grid admits an inertial flow split");

    // A square grid is cut by a single grid line.
    assert!(
        split.separator.len() <= side,
        "separator of {} nodes is larger than a grid line",
        split.separator.len()
    );
    assert!(!split.separator.is_empty());
    assert_eq!(
        split.side_a.len() + split.side_b.len() + split.separator.len(),
        cell.len()
    );
    // Both sides keep at least the flow source or sink set.
    assert!(split.side_a.len() * 4 >= cell.len());
    assert!(split.side_b.len() * 4 >= cell.len());

    let mut side_of = vec![0_u8; cell.len()];
    for &node in &split.side_a {
        side_of[node as usize] = 1;
    }
    for &node in &split.side_b {
        side_of[node as usize] = 2;
    }
    for node in 0..cell.len() {
        for &neighbour in cell.neighbours(node) {
            let (left, right) = (side_of[node], side_of[neighbour as usize]);
            assert!(
                left == 0 || right == 0 || left == right,
                "separator leaves an arc between the two sides"
            );
        }
    }
}

#[test]
fn edge_ordering_preserves_every_transition_including_uturns() {
    let topology = grid_topology(6);
    let bundle = build(&topology);
    let transitions = &topology.edge_based_topology;
    let mut uturns = 0;
    for edge in 0..topology.edge_count() {
        let from = topology.routing_edge(edge);
        let first_out = &transitions.edge_transition_first_out;
        for &next in &transitions.edge_transition_edges
            [first_out[edge] as usize..first_out[edge + 1] as usize]
        {
            let to = topology.routing_edge(next as usize);
            if from.from == to.to && from.to == to.from {
                uturns += 1;
            }
            assert!(has_arc(&bundle, edge, next));
        }
    }
    assert!(uturns > 0);
}

/// Lower-triangle completeness: for every state v, every incoming arc from
/// a higher-ranked x and outgoing arc to a higher-ranked y must be closed by
/// an arc between x and y. This is the invariant that makes CCH queries
/// exact with no follow-up search.
fn assert_contraction_complete(bundle: &DatasetAccelerationBundle) {
    let edge_count = bundle.edge_order.len();
    // Reverse index of downward arcs: incoming higher-ranked tails per state.
    let mut incoming_from_higher: Vec<Vec<u32>> = vec![Vec::new(); edge_count];
    for tail in 0..edge_count {
        for head in downward(bundle, tail) {
            incoming_from_higher[head as usize].push(tail as u32);
        }
    }
    for (v, incoming) in incoming_from_higher.iter().enumerate() {
        for &x in incoming {
            for y in upward(bundle, v) {
                assert!(
                    x == y || has_arc(bundle, x as usize, y),
                    "missing closure arc {x} -> {y} for contracted state {v}"
                );
            }
        }
    }
}

#[test]
fn contraction_is_complete_on_a_grid() {
    assert_contraction_complete(&build(&grid_topology(4)));
}

/// `grid_topology(6)` without the edges between nodes 0 and 1, plus a
/// diagonal two-way road between nodes 7 and 14 and a separate two-node
/// component. Returns the topology and every edge's index in the grid.
fn edited_grid(before: &TopologyBundle) -> (TopologyBundle, Vec<Option<usize>>) {
    let mut edges = Vec::new();
    let mut origin = Vec::new();
    for index in 0..before.edge_count() {
        let edge = before.edge(index);
        if (edge.from.0, edge.to.0) == (0, 1) || (edge.from.0, edge.to.0) == (1, 0) {
            continue;
        }
        edges.push(edge);
        origin.push(Some(index));
    }
    let mut nodes = before
        .nodes
        .iter()
        .map(|node| (node.lon(), node.lat(), node.z()))
        .collect::<Vec<_>>();
    nodes.extend([(0.5, 0.5, 0.0), (0.501, 0.5, 0.0)]);
    for (from, to) in [(7, 14), (14, 7), (36, 37), (37, 36)] {
        edges.push(edge(0, from, to, 9_000 + i64::from(from)));
        origin.push(None);
    }
    for (index, edge) in edges.iter_mut().enumerate() {
        edge.edge_id = netweevil_core::EdgeId(index as u32);
    }
    (topology(&nodes, &edges), origin)
}

#[test]
fn patched_order_keeps_previous_ranks_and_places_new_states_by_neighbours() {
    let before = grid_topology(6);
    let previous = build(&before);
    let (after, origin) = edited_grid(&before);
    let previous_rank = origin
        .iter()
        .map(|index| index.map(|index| previous.edge_rank[index]))
        .collect::<Vec<_>>();

    let patched =
        patch_edge_order(&RoadStates::new(&after), &previous_rank).expect("order patches");

    let edge_count = after.edge_count();
    assert_eq!(patched.reused + patched.inserted, edge_count);
    assert_eq!(patched.inserted, 4);
    let mut sorted = patched.order.clone();
    sorted.sort_unstable();
    assert!(sorted.into_iter().eq(0..edge_count as u32));
    // Reused states keep their relative order.
    let reused_ranks = patched
        .order
        .iter()
        .filter_map(|&edge| previous_rank[edge as usize])
        .collect::<Vec<_>>();
    assert!(reused_ranks.is_sorted_by(|a, b| a < b));
    // The separate component goes first.
    let isolated = (edge_count as u32 - 2..edge_count as u32).collect::<Vec<_>>();
    let mut first = patched.order[..2].to_vec();
    first.sort_unstable();
    assert_eq!(first, isolated);
    // A new grid edge follows its highest-ranked neighbour directly: every
    // reused state up to that rank precedes it, every later one follows.
    let position = |edge: u32| patched.order.iter().position(|&e| e == edge).unwrap();
    for new_edge in [edge_count as u32 - 4, edge_count as u32 - 3] {
        let routing = after.routing_edge(new_edge as usize);
        let anchor = (0..edge_count)
            .filter(|&other| {
                let other_edge = after.routing_edge(other);
                other_edge.from == routing.to || other_edge.to == routing.from
            })
            .filter_map(|other| previous_rank[other])
            .max()
            .expect("the diagonal touches the grid");
        for (other, rank) in previous_rank.iter().enumerate() {
            let Some(rank) = rank else { continue };
            assert_eq!(
                position(other as u32) < position(new_edge),
                *rank <= anchor,
                "state {other} with rank {rank} around anchor {anchor}"
            );
        }
    }

    let bundle = build_with_order(
        &StateGraph::new(&after),
        CacheBundleId::new("topology-test"),
        patched.order,
        &mut |_| {},
    )
    .expect("CCH builds");
    assert_contraction_complete(&bundle);
}

#[test]
fn patched_order_without_changes_is_the_previous_order() {
    let topology = grid_topology(6);
    let previous = build(&topology);
    let previous_rank = previous
        .edge_rank
        .iter()
        .copied()
        .map(Some)
        .collect::<Vec<_>>();

    let patched =
        patch_edge_order(&RoadStates::new(&topology), &previous_rank).expect("order patches");

    assert_eq!(patched.order, previous.edge_order);
    assert_eq!(
        (patched.reused, patched.inserted),
        (topology.edge_count(), 0)
    );
}

/// Deterministic pseudo-random numbers for fixture graphs and orders.
struct Lcg(u64);

impl Lcg {
    fn next(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0 >> 33
    }

    fn below(&mut self, bound: usize) -> usize {
        (self.next() % bound as u64) as usize
    }

    fn shuffle(&mut self, values: &mut [u32]) {
        for index in (1..values.len()).rev() {
            values.swap(index, self.below(index + 1));
        }
    }
}

/// A jittered `side * side` grid with missing roads, one-way roads and
/// diagonals, so that edge states have uneven degrees.
fn irregular_topology(side: u32, seed: u64) -> TopologyBundle {
    let mut random = Lcg(seed);
    let nodes = (0..side * side)
        .map(|node| {
            let jitter = random.below(400) as f64 * 1e-6;
            (
                f64::from(node % side) * 0.001 + jitter,
                f64::from(node / side) * 0.001 - jitter,
                0.0,
            )
        })
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    let mut connect = |a: u32, b: u32, random: &mut Lcg| match random.below(10) {
        0 => {}
        1 => edges.push(edge(edges.len() as u32, a, b, 1)),
        2 => edges.push(edge(edges.len() as u32, b, a, 1)),
        _ => {
            edges.push(edge(edges.len() as u32, a, b, 1));
            edges.push(edge(edges.len() as u32, b, a, 1));
        }
    };
    for row in 0..side {
        for col in 0..side {
            let node = row * side + col;
            if col + 1 < side {
                connect(node, node + 1, &mut random);
            }
            if row + 1 < side {
                connect(node, node + side, &mut random);
            }
            if col + 1 < side && row + 1 < side && random.below(6) == 0 {
                connect(node, node + side + 1, &mut random);
            }
        }
    }
    topology(&nodes, &edges)
}

/// Upward and downward rows of the serial elimination game: states are
/// contracted one at a time in rank order, each pair of an incoming arc
/// `x -> v` and an outgoing arc `v -> y` with higher-ranked `x != y` adding
/// `x -> y`.
struct ReferenceHierarchy {
    base_arc_count: u64,
    shortcut_arc_count: u64,
    upward: Vec<Vec<u32>>,
    downward: Vec<Vec<u32>>,
}

fn reference_hierarchy(topology: &TopologyBundle, order: &[u32]) -> ReferenceHierarchy {
    let edge_count = topology.edge_count();
    let mut rank = vec![0_u32; edge_count];
    for (position, &state) in order.iter().enumerate() {
        rank[state as usize] = position as u32;
    }
    // Arcs owned by their lower endpoint as `(other, outgoing)`.
    let mut pending = vec![BTreeSet::<(u32, bool)>::new(); edge_count];
    let insert = |pending: &mut Vec<BTreeSet<(u32, bool)>>, tail: u32, head: u32| {
        if rank[tail as usize] < rank[head as usize] {
            pending[tail as usize].insert((head, true))
        } else {
            pending[head as usize].insert((tail, false))
        }
    };
    let transitions = &topology.edge_based_topology;
    let mut base_arc_count = 0;
    for tail in 0..edge_count {
        let range = transitions.edge_transition_first_out[tail] as usize
            ..transitions.edge_transition_first_out[tail + 1] as usize;
        for &head in &transitions.edge_transition_edges[range] {
            if head as usize != tail && insert(&mut pending, tail as u32, head) {
                base_arc_count += 1;
            }
        }
    }
    let mut shortcut_arc_count = 0;
    let mut upward = vec![Vec::new(); edge_count];
    let mut downward = vec![Vec::new(); edge_count];
    for &state in order {
        let owned = std::mem::take(&mut pending[state as usize]);
        let incoming = owned
            .iter()
            .filter(|&&(_, outgoing)| !outgoing)
            .map(|&(other, _)| other)
            .collect::<Vec<_>>();
        let outgoing = owned
            .iter()
            .filter(|&&(_, outgoing)| outgoing)
            .map(|&(other, _)| other)
            .collect::<Vec<_>>();
        for &tail in &incoming {
            downward[tail as usize].push(state);
            for &head in &outgoing {
                if tail != head && insert(&mut pending, tail, head) {
                    shortcut_arc_count += 1;
                }
            }
        }
        upward[state as usize] = outgoing;
    }
    for row in &mut downward {
        row.sort_unstable();
    }
    ReferenceHierarchy {
        base_arc_count,
        shortcut_arc_count,
        upward,
        downward,
    }
}

/// `irregular_topology` with loops, parallel edges and a separate node
/// whose only edges are two loops.
fn looped_topology(side: u32, seed: u64) -> TopologyBundle {
    let plain = irregular_topology(side, seed);
    let mut nodes = plain
        .nodes
        .iter()
        .map(|node| (node.lon(), node.lat(), node.z()))
        .collect::<Vec<_>>();
    nodes.push((1.0, 1.0, 0.0));
    let alone = nodes.len() as u32 - 1;
    let mut edges = (0..plain.edge_count())
        .map(|index| plain.edge(index))
        .collect::<Vec<_>>();
    for (from, to) in [
        (5, 5),
        (5, 6),
        (5, 6),
        (6, 5),
        (9, 9),
        (alone, alone),
        (alone, alone),
    ] {
        edges.push(edge(edges.len() as u32, from, to, 1));
    }
    topology(&nodes, &edges)
}

#[test]
fn the_state_graph_holds_every_transition_both_ways() {
    for topology in fixture_topologies() {
        let graph = StateGraph::new(&topology);
        let transitions = &topology.edge_based_topology;
        let mut neighbours = vec![BTreeSet::new(); graph.len()];
        let mut predecessors = vec![Vec::new(); graph.len()];
        let mut arcs = 0;
        for edge in 0..graph.len() {
            let range = transitions.edge_transition_first_out[edge] as usize
                ..transitions.edge_transition_first_out[edge + 1] as usize;
            let next = &transitions.edge_transition_edges[range];
            assert_eq!(graph.successors(edge), next);
            for &next in next {
                predecessors[next as usize].push(edge as u32);
                if next as usize != edge {
                    arcs += 1;
                    neighbours[edge].insert(next);
                    neighbours[next as usize].insert(edge as u32);
                }
            }
        }
        assert_eq!(graph.arc_count(), arcs);
        for edge in 0..graph.len() {
            assert_eq!(graph.predecessors(edge), predecessors[edge]);
            assert!(graph.neighbours(edge).eq(neighbours[edge].iter().copied()));
        }
    }
}

fn fixture_topologies() -> Vec<TopologyBundle> {
    vec![
        grid_topology(5),
        edited_grid(&grid_topology(6)).0,
        irregular_topology(9, 7),
        irregular_topology(12, 11),
        looped_topology(8, 3),
    ]
}

/// Nested-dissection, identity, reversed and shuffled orders.
fn fixture_orders(topology: &TopologyBundle, seed: u64) -> Vec<Vec<u32>> {
    let edge_count = topology.edge_count() as u32;
    let mut random = Lcg(seed);
    let mut orders = vec![
        nested_dissection_order(topology).expect("orders"),
        (0..edge_count).collect(),
        (0..edge_count).rev().collect(),
    ];
    for _ in 0..3 {
        let mut order = (0..edge_count).collect::<Vec<_>>();
        random.shuffle(&mut order);
        orders.push(order);
    }
    orders
}

#[test]
fn parallel_contraction_matches_the_serial_elimination_game() {
    for (index, topology) in fixture_topologies().iter().enumerate() {
        for order in fixture_orders(topology, index as u64) {
            let reference = reference_hierarchy(topology, &order);
            let graph = StateGraph::new(topology);
            let mut rank = vec![0_u32; order.len()];
            for (position, &state) in order.iter().enumerate() {
                rank[state as usize] = position as u32;
            }
            // Small subtree limits leave most states to the top phase.
            for subtree_limit in [1, 3, 16, usize::MAX] {
                for threads in [1, 4] {
                    let pool = rayon::ThreadPoolBuilder::new()
                        .num_threads(threads)
                        .build()
                        .expect("thread pool builds");
                    let contraction = pool
                        .install(|| {
                            contract_with_subtree_limit(
                                &graph,
                                &order,
                                &rank,
                                subtree_limit,
                                &mut |_| {},
                            )
                        })
                        .expect("contracts");
                    assert_eq!(contraction.base_arc_count, reference.base_arc_count);
                    assert_eq!(contraction.shortcut_arc_count, reference.shortcut_arc_count);
                    let mut upward = vec![Vec::new(); order.len()];
                    let mut downward = vec![Vec::new(); order.len()];
                    for (position, &state) in order.iter().enumerate() {
                        let heads =
                            &contraction.upward_head[contraction.upward_first_out.range(position)];
                        assert!(heads.is_sorted(), "upward rows ascend by rank");
                        upward[state as usize] =
                            heads.iter().map(|&head| order[head as usize]).collect();
                        let tails = &contraction.downward_tail
                            [contraction.downward_first_in.range(position)];
                        assert!(tails.is_sorted(), "downward rows ascend by rank");
                        for &tail in tails {
                            downward[order[tail as usize] as usize].push(state);
                        }
                    }
                    for row in upward.iter_mut().chain(&mut downward) {
                        row.sort_unstable();
                    }
                    assert_eq!(upward, reference.upward);
                    assert_eq!(downward, reference.downward);
                }
            }
        }
    }
}

/// Source side, sink side and separator of the minimum vertex cut closest to
/// the source, from Edmonds-Karp on the explicit split-node network with
/// the source and sink sets contracted. `None` when a source node touches a
/// sink node.
fn reference_split(cell: &Cell, role: &[u8]) -> Option<[Vec<u32>; 3]> {
    const SOURCE: usize = 0;
    const SINK: usize = 1;
    const INFINITE: u32 = u32::MAX;
    let entry = |node: usize| 2 + 2 * node;
    let exit = |node: usize| 3 + 2 * node;
    let flow_nodes = 2 + 2 * cell.len();
    let mut capacity = HashMap::<(usize, usize), u32>::new();
    let mut adjacent = vec![BTreeSet::<usize>::new(); flow_nodes];
    let mut add = |tail: usize, head: usize, amount: u32| {
        let slot = capacity.entry((tail, head)).or_insert(0);
        *slot = slot.saturating_add(amount);
        capacity.entry((head, tail)).or_insert(0);
        adjacent[tail].insert(head);
        adjacent[head].insert(tail);
    };
    for node in 0..cell.len() {
        if role[node] == super::dissection::ROLE_INNER {
            add(entry(node), exit(node), 1);
        }
        for &neighbour in cell.neighbours(node) {
            let tail = match role[node] {
                super::dissection::ROLE_SOURCE => SOURCE,
                super::dissection::ROLE_SINK => continue,
                _ => exit(node),
            };
            let head = match role[neighbour as usize] {
                super::dissection::ROLE_SOURCE => continue,
                super::dissection::ROLE_SINK => SINK,
                _ => entry(neighbour as usize),
            };
            if (tail, head) == (SOURCE, SINK) {
                return None;
            }
            add(tail, head, INFINITE);
        }
    }
    let reach = |capacity: &HashMap<(usize, usize), u32>| {
        let mut parent = vec![usize::MAX; flow_nodes];
        parent[SOURCE] = SOURCE;
        let mut queue = VecDeque::from([SOURCE]);
        while let Some(node) = queue.pop_front() {
            for &next in &adjacent[node] {
                if parent[next] == usize::MAX && capacity[&(node, next)] > 0 {
                    parent[next] = node;
                    queue.push_back(next);
                }
            }
        }
        parent
    };
    loop {
        let parent = reach(&capacity);
        if parent[SINK] == usize::MAX {
            let mut sides = [Vec::new(), Vec::new(), Vec::new()];
            for (node, &node_role) in role.iter().enumerate() {
                let side = match node_role {
                    super::dissection::ROLE_SOURCE => 0,
                    super::dissection::ROLE_SINK => 1,
                    _ if parent[exit(node)] != usize::MAX => 0,
                    _ if parent[entry(node)] != usize::MAX => 2,
                    _ => 1,
                };
                sides[side].push(node as u32);
            }
            return Some(sides);
        }
        let mut node = SINK;
        while node != SOURCE {
            let previous = parent[node];
            let forward = capacity.get_mut(&(previous, node)).expect("arc exists");
            if *forward != INFINITE {
                *forward -= 1;
            }
            let backward = capacity.get_mut(&(node, previous)).expect("arc exists");
            if *backward != INFINITE {
                *backward += 1;
            }
            node = previous;
        }
    }
}

/// `grid_cell(side)` without a pseudo-random fifth of its nodes.
fn holey_grid_cell(side: usize, seed: u64) -> Cell {
    let mut random = Lcg(seed);
    let members = (0..(side * side) as u32)
        .filter(|_| random.below(5) != 0)
        .collect::<Vec<_>>();
    grid_cell(side).induced(&members)
}

#[test]
fn flow_split_finds_the_cut_closest_to_the_source() {
    let mut compared = 0;
    for seed in 0..12 {
        let cell = holey_grid_cell(14, seed);
        let graph = FlowGraph::new(&cell).expect("flow graph builds");
        for direction in 0..4 {
            let projection = Projection::new(&cell, direction);
            let role = projection.roles(cell.len() / 4);
            let best = BestCut::new();
            let split = flow_cut(
                &graph,
                role.clone(),
                projection,
                CutBound {
                    best: &best,
                    direction,
                },
            )
            .map(|cut| cut.into_split());
            let expected = reference_split(&cell, &role);
            assert_eq!(
                split.map(|split| [split.side_a, split.side_b, split.separator]),
                expected,
                "seed {seed}, direction {direction}"
            );
            compared += usize::from(expected.is_some());
        }
    }
    assert!(
        compared > 20,
        "only {compared} feasible assignments compared"
    );
}

#[test]
fn inertial_flow_takes_the_smallest_cut_of_the_first_direction() {
    for seed in 0..8 {
        let cell = holey_grid_cell(16, seed + 100);
        let side = cell.len() / 4;
        let expected = (0..4)
            .filter_map(|direction| {
                let role = Projection::new(&cell, direction).roles(side);
                reference_split(&cell, &role).map(|sides| (sides[2].len(), direction, sides))
            })
            .min_by_key(|&(size, direction, _)| (size, direction))
            .map(|(_, _, sides)| sides);
        let split = inertial_flow_split(&cell).expect("split builds");
        assert_eq!(
            split.map(|split| [split.side_a, split.side_b, split.separator]),
            expected,
            "seed {seed}"
        );
    }
}

#[test]
fn nested_dissection_order_does_not_depend_on_the_thread_count() {
    for topology in [grid_topology(40), irregular_topology(48, 5)] {
        let orders = [1, 2, 8].map(|threads| {
            rayon::ThreadPoolBuilder::new()
                .num_threads(threads)
                .build()
                .expect("thread pool builds")
                .install(|| nested_dissection_order(&topology))
                .expect("orders")
        });
        assert_eq!(orders[0], orders[1]);
        assert_eq!(orders[0], orders[2]);
    }
}
