use std::sync::Arc;

use netweevil_core::{
    AccessMask, Approach, ApproachControl, EDGE_FLAG_TARGET_TRAFFIC_SIGNAL, HighwayClass,
    SignalPriority, SignalTiming,
};

use super::*;
use crate::engine::recustomize::tests::{graph_view, grid};
use crate::service_area::ServiceAreaMetricKind;
use crate::tests::fixtures::build_test_cch;

fn profile() -> ProfileDocument {
    serde_yaml::from_str(
        "profile: {id: patch-test, label: Test, mode: car, defaults_pack: eu_car_2026_01}
cost: {objective: fastest, time_weight: 1.0}
speeds: {posted_limits: prefer}
speed_rules:
  - match: {highway: residential}
    speed_kph: 30
turns: {left_penalty_s: 4, right_penalty_s: 1, uturn_penalty_s: 25, traffic_signal_penalty_s: 6}
components:
  minutes: {weight: 0.5, expression: \"time\"}
",
    )
    .expect("profile parses")
}

/// An engine over `topology` built from nothing but the dataset hierarchy.
fn fresh(
    topology: &Arc<TopologyBundle>,
    bundle: &Arc<netweevil_core::DatasetAccelerationBundle>,
) -> PreparedRoutingEngine {
    let metrics = netweevil_profile::compile_profile_bundle_with_acceleration(
        &profile(),
        topology,
        bundle.source_topology_bundle_id.clone(),
        Some((bundle, netweevil_core::CacheBundleId::new("patch-test"))),
    )
    .expect("profile compiles");
    PreparedRoutingEngine::new(topology.clone(), Arc::new(metrics), Some(bundle.clone()))
        .expect("engine prepares")
}

fn assert_same_engine(patched: &PreparedRoutingEngine, fresh: &PreparedRoutingEngine, case: &str) {
    let topology = fresh.topology.as_ref();
    let (left, right) = (&patched.default_routing_graph, &fresh.default_routing_graph);
    assert_eq!(
        graph_view(left, topology),
        graph_view(right, topology),
        "{case}: graph"
    );
    assert_eq!(
        format!("{:?}", patched.metrics.edge_metrics),
        format!("{:?}", fresh.metrics.edge_metrics),
        "{case}: metrics"
    );
    for (left, right) in patched
        .metrics
        .components
        .iter()
        .zip(&fresh.metrics.components)
    {
        assert_eq!(left.edge_values, right.edge_values, "{case}: components");
    }
    for edge in 0..topology.edge_count() {
        for slot in left.transition_range(edge) {
            let next = left.transition_edges[slot] as usize;
            assert_eq!(
                left.turn_seconds_between(topology, &patched.metrics, edge, next)
                    .to_bits(),
                turn_penalty_seconds(topology, &fresh.metrics, edge, next).to_bits(),
                "{case}: turn {edge} -> {next}"
            );
        }
    }
    let (left, right) = (
        left.acceleration.as_ref().expect("accelerated"),
        right.acceleration.as_ref().expect("accelerated"),
    );
    // Rows that moved leave entries behind that no search reads.
    let in_rows = |weights: Option<(&[u32], &[u32])>| {
        let (upward, downward) = weights.expect("weights");
        (0..left.source.state_count())
            .flat_map(|rank| {
                let up = upward[left.source.upward_range(rank)].iter();
                up.chain(&downward[left.source.downward_range(rank)])
            })
            .copied()
            .collect::<Vec<_>>()
    };
    assert_eq!(
        in_rows(Some(left.ranked.weights())),
        in_rows(Some(right.ranked.weights())),
        "{case}: cost weights"
    );
    for kind in [
        ServiceAreaMetricKind::TravelTimeS,
        ServiceAreaMetricKind::DistanceM,
    ] {
        assert_eq!(
            in_rows(left.metric_weights(kind, &patched.topology)),
            in_rows(right.metric_weights(kind, topology)),
            "{case}: {kind:?} weights"
        );
    }
    // The snapping index holds the same edges.
    let everywhere = [-180.0, -90.0, 180.0, 90.0];
    assert_eq!(
        patched.routable_edges_in_bbox(everywhere),
        fresh.routable_edges_in_bbox(everywhere),
        "{case}: snapping"
    );
}

#[test]
fn a_patched_engine_equals_one_built_on_the_changed_network() {
    let (mut topology, metrics) = grid();
    for edge in 0..topology.edge_count() {
        topology.edge_layers.update_profile(edge, |attributes| {
            attributes.highway = HighwayClass::Residential;
            attributes.road_class = attributes.highway.road_class();
            attributes.access_mask = AccessMask::new(AccessMask::ALL);
            attributes.max_speed_kph = Some(30.0 + (edge % 4) as f32 * 10.0);
        });
    }
    // Two edges that cars cannot use until a patch opens them.
    for edge in [14, 15] {
        topology.edge_layers.update_profile(edge, |attributes| {
            attributes.access_mask = AccessMask::new(4)
        });
    }
    let (bundle, _) = build_test_cch(&topology, &metrics);
    let topology = Arc::new(topology);
    let base = fresh(&topology, &bundle);
    let close = |patch: &mut NetworkPatchBuilder, edge| {
        patch.edge(edge).attributes.access_mask = AccessMask::default();
    };
    type Case = (
        &'static str,
        PatchPreparation,
        Box<dyn Fn(&mut NetworkPatchBuilder)>,
    );
    let cases: Vec<Case> = vec![
        (
            "closures",
            PatchPreparation::Patched,
            Box::new(move |patch| {
                for edge in [3, 8, 11, 20, 21] {
                    close(patch, edge);
                }
            }),
        ),
        (
            "speeds and a signal",
            PatchPreparation::Patched,
            Box::new(|patch| {
                for edge in [1, 2, 30, 31] {
                    patch.edge(edge).attributes.max_speed_kph = Some(15.0);
                }
                patch.edge(6).flags |= EDGE_FLAG_TARGET_TRAFFIC_SIGNAL;
            }),
        ),
        (
            "junction control",
            PatchPreparation::Patched,
            Box::new(|patch| {
                let mut bus = Approach::new(ApproachControl::Signal);
                bus.timing = Some(SignalTiming::simple(90.0, 0.4));
                bus.priority = Some(SignalPriority {
                    modes: AccessMask::BUS,
                    early_green_s: 10.0,
                    extension_s: 10.0,
                });
                patch.set_approach(6, Some(bus));
                patch.set_approach(9, Some(Approach::new(ApproachControl::Stop)));
            }),
        ),
        (
            "a banned turn",
            PatchPreparation::Patched,
            Box::new(|patch| {
                let mut ban = patch.topology().turn_restrictions[0].clone();
                ban.edge_path = vec![netweevil_core::EdgeId(1), netweevil_core::EdgeId(2)];
                patch.turn_restrictions().push(ban);
            }),
        ),
        (
            "an opened street and an allowed turn",
            PatchPreparation::Patched,
            Box::new(move |patch| {
                patch.edge(14).attributes.access_mask = AccessMask::new(AccessMask::ALL);
                patch.edge(15).attributes.access_mask = AccessMask::new(AccessMask::ALL);
                patch.turn_restrictions().clear();
                close(patch, 40);
            }),
        ),
        (
            "a footway for cars only",
            PatchPreparation::Shared,
            Box::new(|patch| {
                patch.edge(5).attributes.access_mask =
                    AccessMask::new(AccessMask::ALL & !AccessMask::FOOT);
            }),
        ),
    ];
    for (case, preparation, change) in cases {
        let mut builder = NetworkPatchBuilder::new(topology.clone());
        change(&mut builder);
        let patch = builder.build().expect("patch builds");
        // The grid is small, so let every patch use the partial path.
        let engine = base
            .patched_for_test(&profile(), &patch)
            .expect("patch applies");
        assert_eq!(
            engine.patch_report().expect("report").preparation,
            preparation,
            "{case}"
        );
        assert_same_engine(&engine, &fresh(patch.topology(), &bundle), case);
    }
}

#[test]
fn factors_change_time_cost_and_components() {
    let (topology, metrics) = grid();
    let (bundle, _) = build_test_cch(&topology, &metrics);
    let topology = Arc::new(topology);
    let base = fresh(&topology, &bundle);
    let mut builder = NetworkPatchBuilder::new(topology);
    builder.adjust(EdgeAdjustment {
        speed_factor: 0.5,
        cost_factor: 3.0,
        ..EdgeAdjustment::neutral(4)
    });
    builder.adjust(EdgeAdjustment {
        modes: AccessMask::FOOT,
        speed_factor: 0.1,
        ..EdgeAdjustment::neutral(5)
    });
    let patch = builder.build().unwrap();
    let engine = base.patched_for_test(&profile(), &patch).unwrap();
    let time = |engine: &PreparedRoutingEngine, edge: usize| {
        engine.metrics.edge_metrics[edge].travel_time_s().unwrap()
    };
    let cost = |engine: &PreparedRoutingEngine, edge: usize| {
        engine.metrics.edge_metrics[edge]
            .generalized_cost()
            .unwrap()
    };
    assert!((time(&engine, 4) - 2.0 * time(&base, 4)).abs() < 1e-9);
    assert!((cost(&engine, 4) - 6.0 * cost(&base, 4)).abs() < 1e-6);
    assert_eq!(
        engine.metrics.components[0].edge_values[4],
        2.0 * base.metrics.components[0].edge_values[4]
    );
    assert_eq!(time(&engine, 5), time(&base, 5));
}

#[test]
fn new_edges_join_the_engine_as_in_one_built_with_them() {
    let (mut topology, metrics) = grid();
    for edge in 0..topology.edge_count() {
        topology.edge_layers.update_profile(edge, |attributes| {
            attributes.highway = HighwayClass::Residential;
            attributes.road_class = attributes.highway.road_class();
            attributes.access_mask = AccessMask::new(AccessMask::ALL);
        });
    }
    let (bundle, _) = build_test_cch(&topology, &metrics);
    let topology = Arc::new(topology);
    let base = fresh(&topology, &bundle);
    let nodes = topology.nodes.len() as u32;
    let measures = |length_m| netweevil_core::EdgeMeasures {
        length_m,
        ascent_m: 0.0,
        descent_m: 0.0,
        max_grades_permille: (0, 0),
    };
    let edge = |from: u32, to: u32, length_m| netweevil_core::AddedEdge {
        routing: netweevil_core::RoutingEdge::new(
            netweevil_core::NodeId(from),
            netweevil_core::NodeId(to),
            length_m,
            None,
            0,
        ),
        measures: measures(length_m),
        attributes: topology.edge_profile(0),
        source_way_id: -1,
        source_direction: 1,
        feature_row: netweevil_core::NO_FEATURE_ROW,
        name_index: None,
        vehicle_restrictions: Vec::new(),
    };
    let first = topology.nodes[0];
    let last = topology.nodes[nodes as usize - 1];
    let moved = topology.nodes[5];
    let extension = TopologyExtension {
        nodes: vec![netweevil_core::AddedNode {
            node: netweevil_core::TopologyNode::new(
                (first.lon() + last.lon()) / 2.0,
                (first.lat() + last.lat()) / 2.0,
                f64::NAN,
            ),
            near: None,
        }],
        // A street across the grid over a new node, both ways, and a one-way
        // edge next to it.
        edges: vec![
            edge(0, nodes, 40),
            edge(nodes, 0, 40),
            edge(nodes, nodes - 1, 50),
            edge(nodes - 1, nodes, 50),
            edge(2, nodes, 30),
        ],
        moved_nodes: vec![(
            5,
            netweevil_core::TopologyNode::new(moved.lon() + 0.0004, moved.lat(), f64::NAN),
        )],
        remeasured: topology
            .edges_from(5)
            .iter()
            .chain(topology.edges_into(5))
            .map(|&edge| (edge, measures(90)))
            .collect(),
        shapes: Default::default(),
    };
    let mut builder = NetworkPatchBuilder::extended(topology.clone(), &extension);
    let new = topology.edge_count() as u32;
    // A deleted edge, a closed new one, a banned turn into the new street.
    builder.edge(7).attributes.access_mask = AccessMask::default();
    builder.edge(7).flags |= netweevil_core::EDGE_FLAG_DELETED;
    builder.edge(new + 3).attributes.access_mask = AccessMask::default();
    let mut ban = topology.turn_restrictions[0].clone();
    ban.edge_path = vec![
        netweevil_core::EdgeId(topology.edges_into(0)[0]),
        netweevil_core::EdgeId(new),
    ];
    builder.turn_restrictions().push(ban);
    let patch = builder.build().expect("patch builds");
    let NewStates::Above(above) = patch.extended_hierarchy(&bundle) else {
        panic!("room for new states");
    };
    let hierarchy = above.hierarchy.clone();
    let built = fresh(patch.topology(), &hierarchy);
    let engine = base
        .patched_for_test(&profile(), &patch)
        .expect("patch applies");
    let report = engine.patch_report().expect("report");
    assert_eq!(report.preparation, PatchPreparation::Patched);
    assert_eq!(report.opened_edges, 4);
    assert_same_engine(&engine, &built, "new edges");
    // Customized in full it is the same engine too.
    let full = base
        .with_network_patch_up_to(&profile(), &patch, 0)
        .expect("patch applies");
    assert_eq!(
        full.patch_report().expect("report").preparation,
        PatchPreparation::Customized
    );
    assert_same_engine(&full, &built, "new edges, customized");
}

#[test]
fn a_junction_costs_in_proportion_to_its_wait() {
    let (topology, metrics) = grid();
    let (bundle, _) = build_test_cch(&topology, &metrics);
    let topology = Arc::new(topology);
    let base = fresh(&topology, &bundle);
    let delay = |approach: Option<Approach>| {
        let mut builder = NetworkPatchBuilder::new(topology.clone());
        builder.set_approach(6, approach);
        let patch = builder.build().unwrap();
        let engine = base.patched_for_test(&profile(), &patch).unwrap();
        let next = topology.edge_based_topology.edge_transition_edges
            [topology.edge_based_topology.edge_transition_first_out[6] as usize];
        turn_penalty_seconds(&engine.topology, &engine.metrics, 6, next as usize)
            - turn_penalty_seconds(&topology, &base.metrics, 6, next as usize)
    };
    let mut signal = Approach::new(ApproachControl::Signal);
    assert_eq!(delay(Some(signal.clone())), 6.0);
    signal.timing = Some(SignalTiming::simple(60.0, 0.55));
    assert_eq!(delay(Some(signal.clone())), 6.0, "the default plan");
    signal.timing = Some(SignalTiming::simple(120.0, 0.55));
    assert!((delay(Some(signal)) - 12.0).abs() < 1e-9, "twice the cycle");
    assert_eq!(delay(None), 0.0);
}
