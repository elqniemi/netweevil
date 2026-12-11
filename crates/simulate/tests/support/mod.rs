//! Synthetic grid network and scenario shared by the engine tests.
#![allow(dead_code, unused_imports)]

pub use std::collections::BTreeMap;
pub use std::sync::Arc;

pub use netweevil_core::{
    AccessMask, CacheBundleId, CompiledEdgeMetric, CompiledProfileBundle, DirectedEdge,
    EdgeBasedTopology, EdgeId, NodeId, RoadClass, RoutingEdge, SmoothnessClass, SurfaceClass,
    TopologyBundle, TopologyNode, TravelMode,
};
pub use netweevil_query::PreparedRoutingEngine;
pub use netweevil_simulate::{
    DemandConfig, DepartureConfig, EndpointDistribution, FleetConfig, ScenarioHeader,
    SimulationResult, SimulationRunner, SimulationScenario, TimeConfig, WeightedPoint, ZoneConfig,
    ZoneEffect,
};

pub const GRID: usize = 7;
pub const LON_STEP: f64 = 0.0015; // ~100 m at lat 53
pub const LAT_STEP: f64 = 0.001; // ~111 m
pub const BASE_LON: f64 = 6.5;
pub const BASE_LAT: f64 = 53.2;
pub const CAR_SPEED_MPS: f64 = 13.89; // 50 kph

pub fn node_index(x: usize, y: usize) -> u32 {
    (y * GRID + x) as u32
}

pub fn node_lon(x: usize) -> f64 {
    BASE_LON + x as f64 * LON_STEP
}

pub fn node_lat(y: usize) -> f64 {
    BASE_LAT + y as f64 * LAT_STEP
}

pub fn grid_engine() -> Arc<PreparedRoutingEngine> {
    grid_engine_for("car_test", TravelMode::Car, CAR_SPEED_MPS)
}

pub fn grid_engine_for(
    profile_id: &str,
    mode: TravelMode,
    speed_mps: f64,
) -> Arc<PreparedRoutingEngine> {
    let mut nodes = Vec::new();
    for y in 0..GRID {
        for x in 0..GRID {
            nodes.push(TopologyNode::new(node_lon(x), node_lat(y), 0.0));
        }
    }

    let mut bundle = TopologyBundle {
        schema_version: 1,
        source_path: "synthetic-grid".to_string(),
        nodes: nodes.into(),
        edge_layers: Default::default(),
        turn_restrictions: Vec::new(),
        names: Vec::new(),
        edge_based_topology: Default::default(),
        spatial_index: None,
        node_component_ids: Vec::new().into(),
        edge_component_ids: Vec::new().into(),
        feature_attributes: Default::default(),
        temporal_rule_sets: Vec::new(),
        regions: Default::default(),
        elevation: Default::default(),
    };

    let mut edge_count = 0u32;
    let mut push_pair = |bundle: &mut TopologyBundle, a: u32, b: u32, length: u32| {
        for (from, to, source_direction) in [(a, b, 1), (b, a, -1)] {
            bundle.push_edge(DirectedEdge {
                edge_id: EdgeId(edge_count),
                from: NodeId(from),
                to: NodeId(to),
                source_way_id: edge_count as i64,
                length_m: length,
                ascent_m: 0.0,
                descent_m: 0.0,
                feature_row: netweevil_core::NO_FEATURE_ROW,
                source_direction,
                temporal_rule_id: None,
                duration_s: None,
                road_class: RoadClass::Residential,
                surface: SurfaceClass::Asphalt,
                smoothness: SmoothnessClass::Good,
                access_mask: AccessMask::new(AccessMask::CAR | AccessMask::BICYCLE),
                is_toll: false,
                max_speed_kph: None,
                lanes: None,
                name_index: None,
                flags: 0,
            });
            edge_count += 1;
        }
    };

    for y in 0..GRID {
        for x in 0..GRID {
            if x + 1 < GRID {
                push_pair(&mut bundle, node_index(x, y), node_index(x + 1, y), 100);
            }
            if y + 1 < GRID {
                push_pair(&mut bundle, node_index(x, y), node_index(x, y + 1), 111);
            }
        }
    }

    bundle.edge_based_topology =
        build_edge_based_topology(GRID * GRID, &bundle.edge_layers.routing);

    let edge_metrics: Vec<CompiledEdgeMetric> = (0..bundle.edge_count())
        .map(|index| {
            let length = bundle.routing_edge(index).length_m as f64;
            CompiledEdgeMetric::new(Some(length / speed_mps), Some(length / speed_mps))
        })
        .collect();
    let metrics = CompiledProfileBundle {
        stored_routing_graph: None,
        schema_version: 1,
        profile_id: profile_id.to_string(),
        metric_key: "synthetic".to_string(),
        mode,
        turn_costs: Default::default(),
        components: Vec::new(),
        temporal: Default::default(),
        source_topology_bundle_id: CacheBundleId::new("synthetic"),
        acceleration: None,
        edge_metrics: edge_metrics.into(),
        vehicle: Default::default(),
    };

    Arc::new(
        PreparedRoutingEngine::new(Arc::new(bundle), Arc::new(metrics), None)
            .expect("synthetic engine builds"),
    )
}

/// Same shape as the ingest crate's builder: node CSR + full transition
/// table (every outgoing edge at the head node).
pub fn build_edge_based_topology(node_count: usize, edges: &[RoutingEdge]) -> EdgeBasedTopology {
    let mut node_first_out = vec![0u32; node_count + 1];
    for edge in edges {
        node_first_out[edge.from.0 as usize + 1] += 1;
    }
    for index in 1..node_first_out.len() {
        node_first_out[index] += node_first_out[index - 1];
    }
    let mut node_edge_order = vec![0u32; edges.len()];
    let mut cursor = node_first_out.clone();
    for (edge_index, edge) in edges.iter().enumerate() {
        let slot = cursor[edge.from.0 as usize];
        node_edge_order[slot as usize] = edge_index as u32;
        cursor[edge.from.0 as usize] += 1;
    }
    let mut edge_transition_first_out = vec![0u32; edges.len() + 1];
    for (edge_index, edge) in edges.iter().enumerate() {
        let head = edge.to.0 as usize;
        edge_transition_first_out[edge_index + 1] = edge_transition_first_out[edge_index]
            + (node_first_out[head + 1] - node_first_out[head]);
    }
    let mut edge_transition_edges = vec![0u32; edge_transition_first_out[edges.len()] as usize];
    let mut write = edge_transition_first_out[..edges.len()].to_vec();
    for (edge_index, edge) in edges.iter().enumerate() {
        let head = edge.to.0 as usize;
        for &next in
            &node_edge_order[node_first_out[head] as usize..node_first_out[head + 1] as usize]
        {
            edge_transition_edges[write[edge_index] as usize] = next;
            write[edge_index] += 1;
        }
    }
    EdgeBasedTopology {
        node_first_out: node_first_out.into(),
        node_edge_order: node_edge_order.into(),
        edge_transition_first_out: edge_transition_first_out.into(),
        edge_transition_edges: edge_transition_edges.into(),
        rows: Default::default(),
    }
}

pub fn profiles() -> BTreeMap<String, Arc<PreparedRoutingEngine>> {
    let mut map = BTreeMap::new();
    map.insert("car_test".to_string(), grid_engine());
    map
}

pub fn run_with(
    scenario: SimulationScenario,
    engines: BTreeMap<String, Arc<PreparedRoutingEngine>>,
) -> SimulationResult {
    SimulationRunner::new(scenario, grid_engine().topology_arc(), engines)
        .expect("runner builds")
        .run()
        .expect("run succeeds")
}

pub fn run(scenario: SimulationScenario) -> SimulationResult {
    run_with(scenario, profiles())
}

pub fn point(x: usize, y: usize) -> EndpointDistribution {
    EndpointDistribution::Points {
        points: vec![WeightedPoint {
            lon: node_lon(x),
            lat: node_lat(y),
            weight: 1.0,
            label: String::new(),
        }],
    }
}

pub fn base_scenario(agent_count: u32) -> SimulationScenario {
    SimulationScenario {
        scenario: ScenarioHeader {
            id: "test".to_string(),
            label: String::new(),
            seed: 42,
            description: String::new(),
        },
        time: TimeConfig {
            duration_s: 3600.0,
            tick_s: 1.0,
            stop_when_all_arrived: true,
            ..Default::default()
        },
        fleets: vec![FleetConfig {
            fleet_id: "cars".to_string(),
            profile_id: "car_test".to_string(),
            agent_count,
            demand: DemandConfig {
                origins: point(0, 3),
                destinations: point(GRID - 1, 3),
                od_pairs: Vec::new(),
                ..Default::default()
            },
            departures: DepartureConfig::Instant { at_s: 0.0 },
            behavior: Default::default(),
            speed: Default::default(),
            vehicle_types: Vec::new(),
            ride_hailing: None,
        }],
        zones: Vec::new(),
        traffic: Default::default(),
        output: Default::default(),
        assignment: None,
    }
}
