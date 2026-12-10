//! The queue engine on the synthetic grid: the same behaviour checks as the
//! tick engine, agreement of travel times between the two, conservation of
//! vehicles, the fundamental diagram, and the demand and output options
//! that only the queue engine has.

mod support;

use netweevil_simulate::{
    AssignmentConfig, EngineKind, OdMatrixDemand, OdMatrixEntry, TripSpec, build_link_graph,
};
use support::*;

fn queue_scenario(agent_count: u32) -> SimulationScenario {
    let mut scenario = base_scenario(agent_count);
    scenario.time.engine = EngineKind::Queue;
    scenario
}

#[test]
fn single_agent_crosses_the_grid_in_free_flow_time() {
    let result = run(queue_scenario(1));
    assert_eq!(result.summary.agents_arrived, 1);
    let trajectory = &result.trajectories.as_ref().expect("trajectories")[0];
    assert_eq!(trajectory.edges.len(), 6);
    assert_eq!(trajectory.edges.len(), trajectory.enter_s.len());
    assert!((trajectory.distance_m - 600.0).abs() < 1.0);
    // 600 m at 50 kph is 43.2 s; the agent's own speed factor is near 1.
    let arrive = trajectory.arrive_s.expect("arrived");
    assert!(arrive > 30.0 && arrive < 60.0, "arrive_s {arrive}");
    assert!(
        trajectory.enter_s.windows(2).all(|pair| pair[0] <= pair[1]),
        "edge entry times rise"
    );
    assert!(!result.frames.is_empty());
    assert!(!result.edge_usage.is_empty());
    let totals = result.network.as_ref().expect("network totals");
    assert_eq!(totals.engine, "queue");
    assert!((totals.vehicle_km - 0.6).abs() < 0.01);
}

#[test]
fn runs_are_deterministic() {
    let trajectories = |seed: u64| {
        let mut scenario = queue_scenario(60);
        scenario.scenario.seed = seed;
        scenario.fleets[0].demand.origins = EndpointDistribution::RandomBounds;
        scenario.fleets[0].demand.destinations = EndpointDistribution::RandomBounds;
        scenario.fleets[0].departures = DepartureConfig::Uniform {
            start_s: 0.0,
            end_s: 120.0,
        };
        let result = run(scenario);
        serde_json::to_string(&(result.trajectories, result.edge_bins, result.fleets))
            .expect("serializes")
    };
    let first = trajectories(7);
    assert_eq!(first, trajectories(7), "same seed, same run");
    assert_ne!(first, trajectories(8), "another seed differs");
}

#[test]
fn congestion_delays_a_platoon_and_every_vehicle_is_accounted_for() {
    let solo = run(queue_scenario(1));
    let crowd = run(queue_scenario(80));
    assert_eq!(crowd.summary.agents_arrived, 80);
    assert_eq!(crowd.summary.agents_unfinished, 0);
    assert_eq!(crowd.summary.agents_never_departed, 0);
    let solo_time = solo.fleets[0].mean_travel_time_s.expect("solo arrives");
    let crowd_time = crowd.fleets[0].mean_travel_time_s.expect("crowd arrives");
    assert!(
        crowd_time > solo_time * 1.3,
        "solo {solo_time:.1}s crowd {crowd_time:.1}s"
    );
    assert!(
        crowd
            .edge_bins
            .iter()
            .flat_map(|bin| bin.stats.iter())
            .any(|stat| stat.mean_speed_factor < 0.95),
        "a congested edge bin"
    );
    // Flow conservation: each edge of a trajectory is one traversal.
    let traversed: usize = crowd
        .trajectories
        .as_ref()
        .unwrap()
        .iter()
        .map(|trajectory| trajectory.edges.len())
        .sum();
    let counted: u32 = crowd.edge_usage.iter().map(|usage| usage.traversals).sum();
    assert_eq!(traversed as u32, counted);
}

#[test]
fn travel_times_agree_with_the_tick_engine() {
    // A light load, where both engines are near free flow, and a platoon
    // through one corridor.
    for (agents, tolerance) in [(1u32, 0.10), (12, 0.25)] {
        let mut tick = base_scenario(agents);
        tick.fleets[0].departures = DepartureConfig::Uniform {
            start_s: 0.0,
            end_s: 240.0,
        };
        let mut queue = tick.clone();
        queue.time.engine = EngineKind::Queue;
        let tick_time = run(tick).fleets[0].mean_travel_time_s.unwrap();
        let queue_time = run(queue).fleets[0].mean_travel_time_s.unwrap();
        let difference = (queue_time - tick_time).abs() / tick_time;
        assert!(
            difference <= tolerance,
            "{agents} agents: tick {tick_time:.1}s queue {queue_time:.1}s"
        );
    }
}

/// Vehicles a minute that leave the busiest link, and the longest queue.
fn corridor_flow(agents: u32, over_s: f64) -> (u32, u32, SimulationResult) {
    let mut scenario = queue_scenario(agents);
    scenario.output.link_intervals = true;
    scenario.output.edge_stats_interval_s = 60.0;
    scenario.fleets[0].departures = DepartureConfig::Uniform {
        start_s: 0.0,
        end_s: over_s,
    };
    scenario.fleets[0].behavior.alternative_route_share = 0.0;
    scenario.fleets[0].behavior.reroute_eagerness = 0.0;
    scenario.fleets[0].behavior.heterogeneity = 0.0;
    let result = run(scenario);
    let intervals = result.link_intervals.as_ref().expect("link intervals");
    let (mut peak, mut queued) = (0u32, 0u32);
    for interval in &intervals.intervals {
        let full = interval.end_s - interval.start_s >= 59.0;
        for index in 0..interval.link.len() {
            if full {
                peak = peak.max(interval.exited[index]);
            }
            queued = queued.max(interval.max_queue[index]);
        }
    }
    (peak, queued, result)
}

#[test]
fn link_flow_follows_demand_up_to_capacity() {
    // A residential lane lets 0.35 PCU/s out: 21 vehicles a minute.
    // Below capacity (0.2 vehicles/s) the flow is the demand.
    let (peak, _, result) = corridor_flow(120, 600.0);
    assert_eq!(result.summary.agents_arrived, 120);
    assert!(
        (8..=21).contains(&peak),
        "near 12 a minute expected, got {peak}"
    );
    let free_time = result.fleets[0].mean_travel_time_s.unwrap();
    assert!(free_time < 80.0, "near free flow: {free_time}");

    // Above capacity (1 vehicle/s) the outflow stays at or below it, a
    // queue forms and travel times rise.
    let (peak, queued, result) = corridor_flow(300, 300.0);
    assert_eq!(result.summary.agents_arrived, 300);
    assert!(peak <= 22, "capacity is 21 a minute, got {peak}");
    assert!(queued > 1, "vehicles queue at link ends");
    assert!(result.fleets[0].mean_travel_time_s.unwrap() > 3.0 * free_time);
    let csv = result.link_intervals.as_ref().unwrap().to_csv();
    assert!(csv.starts_with("start_s,end_s,link_id"));
    assert!(csv.lines().count() > 10);
}

#[test]
fn no_access_zone_is_routed_around() {
    let mut scenario = queue_scenario(8);
    let mid_lon = node_lon(GRID / 2);
    scenario.zones.push(ZoneConfig {
        zone_id: "blocked".to_string(),
        label: String::new(),
        cells: Vec::new(),
        polygon: vec![
            [mid_lon - LON_STEP * 0.6, BASE_LAT - LAT_STEP],
            [mid_lon + LON_STEP * 0.6, BASE_LAT - LAT_STEP],
            [
                mid_lon + LON_STEP * 0.6,
                node_lat(GRID - 2) + LAT_STEP * 0.4,
            ],
            [
                mid_lon - LON_STEP * 0.6,
                node_lat(GRID - 2) + LAT_STEP * 0.4,
            ],
        ],
        effect: ZoneEffect::NoAccess { modes: Vec::new() },
    });
    let result = run(scenario);
    assert_eq!(result.summary.agents_arrived, 8);
    let trajectory = &result.trajectories.as_ref().unwrap()[0];
    assert!(
        trajectory.distance_m > 700.0,
        "detour distance {}",
        trajectory.distance_m
    );
}

#[test]
fn explicit_trips_and_od_matrix_make_the_demand() {
    let mut scenario = queue_scenario(0);
    scenario.fleets[0].demand.trips = vec![
        TripSpec {
            id: Some("a".to_string()),
            depart_s: 10.0,
            origin: [node_lon(0), node_lat(0)],
            destination: [node_lon(4), node_lat(0)],
            route: Vec::new(),
        },
        TripSpec {
            id: None,
            depart_s: 30.0,
            origin: [node_lon(0), node_lat(6)],
            destination: [node_lon(6), node_lat(6)],
            route: Vec::new(),
        },
    ];
    let result = run(scenario);
    assert_eq!(result.summary.agents_total, 2);
    assert_eq!(result.summary.agents_arrived, 2);
    let trajectories = result.trajectories.as_ref().unwrap();
    assert_eq!(trajectories[0].depart_s, 10.0);
    assert_eq!(trajectories[1].depart_s, 30.0);
    assert!((trajectories[0].distance_m - 400.0).abs() < 1.0);

    // A fixed route is driven as given.
    let fixed = trajectories[1].edges.clone();
    let mut scenario = queue_scenario(0);
    scenario.fleets[0].demand.trips = vec![TripSpec {
        id: None,
        depart_s: 0.0,
        origin: [node_lon(3), node_lat(3)],
        destination: [node_lon(3), node_lat(3)],
        route: fixed.clone(),
    }];
    let result = run(scenario);
    assert_eq!(result.trajectories.as_ref().unwrap()[0].edges, fixed);

    // Zone-to-zone trips in two periods.
    let zone = |zone_id: &str, x: usize| ZoneConfig {
        zone_id: zone_id.to_string(),
        label: String::new(),
        cells: Vec::new(),
        polygon: vec![
            [node_lon(x) - LON_STEP * 0.4, BASE_LAT - LAT_STEP * 0.4],
            [node_lon(x) + LON_STEP * 0.4, BASE_LAT - LAT_STEP * 0.4],
            [
                node_lon(x) + LON_STEP * 0.4,
                node_lat(GRID - 1) + LAT_STEP * 0.4,
            ],
            [
                node_lon(x) - LON_STEP * 0.4,
                node_lat(GRID - 1) + LAT_STEP * 0.4,
            ],
        ],
        effect: ZoneEffect::Spawn { weight: 1.0 },
    };
    let mut scenario = queue_scenario(0);
    scenario.zones = vec![zone("west", 0), zone("east", GRID - 1)];
    scenario.fleets[0].demand.od_matrix = Some(OdMatrixDemand {
        scale: 1.0,
        entries: vec![
            OdMatrixEntry {
                origin: "west".to_string(),
                destination: "east".to_string(),
                trips: 20.0,
                start_s: Some(0.0),
                end_s: Some(300.0),
            },
            OdMatrixEntry {
                origin: "east".to_string(),
                destination: "west".to_string(),
                trips: 10.0,
                start_s: Some(600.0),
                end_s: Some(900.0),
            },
        ],
    });
    let result = run(scenario.clone());
    assert_eq!(result.summary.agents_total, 30);
    assert_eq!(result.summary.agents_arrived, 30);
    let trajectories = result.trajectories.as_ref().unwrap();
    let eastbound = trajectories
        .iter()
        .filter(|trajectory| trajectory.depart_s < 300.0)
        .count();
    assert_eq!(eastbound, 20);
    assert!(
        trajectories
            .iter()
            .filter(|trajectory| trajectory.depart_s >= 600.0)
            .all(|trajectory| trajectory.origin[0] > node_lon(GRID - 2))
    );
    // The tick engine takes the same demand.
    scenario.time.engine = EngineKind::Tick;
    assert_eq!(run(scenario).summary.agents_arrived, 30);
}

#[test]
fn warm_up_agents_load_the_network_but_do_not_count() {
    let mut scenario = queue_scenario(40);
    scenario.fleets[0].departures = DepartureConfig::Uniform {
        start_s: 0.0,
        end_s: 400.0,
    };
    let all = run(scenario.clone());
    scenario.time.warmup_s = 200.0;
    let counted = run(scenario);
    assert_eq!(counted.summary.agents_arrived, 40);
    let all_km = all.network.as_ref().unwrap().vehicle_km;
    let counted_km = counted.network.as_ref().unwrap().vehicle_km;
    assert!(counted_km < all_km * 0.75 && counted_km > all_km * 0.25);
}

#[test]
fn emissions_grow_with_congestion() {
    let run_with_emissions = |agents: u32| {
        let mut scenario = queue_scenario(agents);
        scenario.output.emissions = true;
        let result = run(scenario);
        let emissions = result.emissions.expect("emissions");
        emissions.co2_kg / emissions.fleets[0].vehicle_km
    };
    let free = run_with_emissions(1);
    let jammed = run_with_emissions(150);
    assert!(free > 0.15 && free < 0.20, "free-flow kg/km {free}");
    assert!(jammed > free * 1.1, "jammed {jammed} free {free}");
}

#[test]
fn assignment_spreads_a_platoon_over_parallel_streets() {
    // A lane closure in the middle of the direct street. The streets next
    // to it stay free.
    let mut scenario = queue_scenario(240);
    let mid_lon = node_lon(GRID / 2);
    let mid_lat = node_lat(3);
    scenario.zones.push(ZoneConfig {
        zone_id: "works".to_string(),
        label: String::new(),
        cells: Vec::new(),
        polygon: vec![
            [mid_lon - LON_STEP * 0.6, mid_lat - LAT_STEP * 0.4],
            [mid_lon + LON_STEP * 0.6, mid_lat - LAT_STEP * 0.4],
            [mid_lon + LON_STEP * 0.6, mid_lat + LAT_STEP * 0.4],
            [mid_lon - LON_STEP * 0.6, mid_lat + LAT_STEP * 0.4],
        ],
        effect: ZoneEffect::CapacityFactor { factor: 0.3 },
    });
    scenario.fleets[0].departures = DepartureConfig::Uniform {
        start_s: 0.0,
        end_s: 900.0,
    };
    scenario.fleets[0].behavior.alternative_route_share = 0.0;
    scenario.fleets[0].behavior.reroute_eagerness = 0.0;
    let single = run(scenario.clone());
    scenario.assignment = Some(AssignmentConfig {
        max_iterations: 8,
        target_gap: 0.01,
        interval_s: 300.0,
        replan_share: 0.0,
        switch_threshold: 0.02,
    });
    let assigned = run(scenario);
    let report = assigned.assignment.as_ref().expect("assignment report");
    assert!(report.iterations.len() >= 2);
    let first = &report.iterations[0];
    let last = report.iterations.last().unwrap();
    assert!(
        first.switched > 0,
        "agents change route after the first run"
    );
    assert!(
        last.relative_gap < first.relative_gap,
        "gap falls: {} -> {}",
        first.relative_gap,
        last.relative_gap
    );
    assert!(
        last.mean_travel_time_s < single.fleets[0].mean_travel_time_s.unwrap(),
        "mean travel time falls"
    );
    assert_eq!(assigned.summary.agents_arrived, 240);
}

#[test]
fn links_join_edges_between_junctions() {
    // On the grid every node is a junction or a corner: a corner joins two
    // neighbours, so the two edges around it make one link.
    let engine = grid_engine();
    let runner =
        SimulationRunner::new(queue_scenario(1), engine.topology_arc(), profiles()).unwrap();
    let network = runner.network();
    let links = build_link_graph(&network);
    assert_eq!(links.link_edges.len(), network.edge_count());
    assert_eq!(links.link_count(), network.edge_count() - 8);
    for link in 0..links.link_count() as u32 {
        let edges = links.edges(link);
        for pair in edges.windows(2) {
            assert_eq!(
                network.edge_to[pair[0] as usize],
                network.edge_from[pair[1] as usize]
            );
        }
        let (legs, _) = links.legs_of(edges, None);
        assert_eq!(legs.len(), 1);
        assert_eq!(links.edges_of(&legs), edges);
    }
}
