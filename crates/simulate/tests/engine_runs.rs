//! End-to-end engine tests on a small synthetic grid network: dispatch via
//! the real routing engine, deterministic runs, congestion delays, and
//! forced rerouting around a no-access zone added in the scenario.

mod support;

use support::*;

#[test]
fn single_agent_crosses_the_grid() {
    let result = run(base_scenario(1));

    assert_eq!(result.summary.agents_total, 1);
    assert_eq!(result.summary.agents_arrived, 1);
    let trajectories = result.trajectories.as_ref().expect("trajectories stored");
    let trajectory = &trajectories[0];
    // Six 100 m edges straight across.
    assert!(
        trajectory.edges.len() >= 6,
        "edges: {}",
        trajectory.edges.len()
    );
    assert!(
        trajectory.distance_m >= 595.0,
        "distance {}",
        trajectory.distance_m
    );
    let arrive = trajectory.arrive_s.expect("arrived");
    // Free flow would be ~43 s at 50 kph; allow generous slack for the
    // speed floor and tick rounding but catch order-of-magnitude breaks.
    assert!(arrive > 20.0 && arrive < 240.0, "arrive_s {arrive}");
    assert!(!result.frames.is_empty());
    assert!(!result.edge_usage.is_empty());
}

#[test]
fn runs_are_deterministic() {
    let trajectories = |seed: u64| {
        let mut scenario = base_scenario(40);
        scenario.scenario.seed = seed;
        serde_json::to_string(&run(scenario).trajectories).expect("serializes")
    };
    let first = trajectories(7);
    let second = trajectories(7);
    assert_eq!(first, second, "same seed must reproduce identical runs");
    let other_seed = trajectories(8);
    assert_ne!(first, other_seed, "different seed should differ");
}

#[test]
fn congestion_delays_a_platoon() {
    // One agent free-flowing vs 80 agents pushed through the same corridor.
    let solo = run(base_scenario(1));
    let crowd = run(base_scenario(80));

    assert_eq!(crowd.summary.agents_arrived, crowd.summary.agents_total);
    let solo_time = solo.fleets[0].mean_travel_time_s.expect("solo arrives");
    let crowd_time = crowd.fleets[0].mean_travel_time_s.expect("crowd arrives");
    assert!(
        crowd_time > solo_time * 1.3,
        "expected congestion delay: solo {solo_time:.1}s crowd {crowd_time:.1}s"
    );
    // Busy segments must be visible in the edge statistics.
    assert!(
        crowd
            .edge_bins
            .iter()
            .flat_map(|bin| bin.stats.iter())
            .any(|stat| stat.mean_speed_factor < 0.95),
        "expected at least one congested edge bin"
    );
}

#[test]
fn no_access_zone_forces_reroute_around() {
    let mut scenario = base_scenario(8);
    // Block the middle column except the top row; agents are routed through
    // it at dispatch (zones are invisible to the router) and must reroute.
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

    assert!(
        result.summary.agents_arrived >= 1,
        "agents should find the detour: {:?}",
        result.summary
    );
    assert!(
        result.summary.total_reroutes >= 1,
        "expected forced reroutes, got {:?}",
        result.summary
    );
    // The detour is longer than the straight 600 m line.
    let trajectories = result.trajectories.as_ref().expect("trajectories stored");
    let arrived = trajectories.iter().find(|t| t.arrive_s.is_some()).unwrap();
    assert!(
        arrived.distance_m > 700.0,
        "detour distance {}",
        arrived.distance_m
    );
}

#[test]
fn car_and_bicycle_fleets_run_simultaneously() {
    let mut scenario = base_scenario(10);
    scenario.fleets.push(FleetConfig {
        fleet_id: "bikes".to_string(),
        profile_id: "bike_test".to_string(),
        agent_count: 10,
        demand: DemandConfig {
            origins: point(0, 1),
            destinations: point(GRID - 1, 5),
            od_pairs: Vec::new(),
            ..Default::default()
        },
        departures: DepartureConfig::Instant { at_s: 0.0 },
        behavior: Default::default(),
        speed: Default::default(),
        vehicle_types: Vec::new(),
        ride_hailing: None,
    });
    let mut engines = profiles();
    engines.insert(
        "bike_test".to_string(),
        grid_engine_for("bike_test", TravelMode::Bicycle, 5.5),
    );
    let result = run_with(scenario, engines);

    assert_eq!(result.summary.agents_total, 20);
    assert_eq!(result.summary.agents_arrived, 20, "{:?}", result.summary);
    let car = result.fleets.iter().find(|f| f.fleet_id == "cars").unwrap();
    let bike = result
        .fleets
        .iter()
        .find(|f| f.fleet_id == "bikes")
        .unwrap();
    assert_eq!(car.mode, "car");
    assert_eq!(bike.mode, "bicycle");
    // Bikes are paced by their own (slower) profile speeds.
    let car_speed = car.mean_distance_m.unwrap() / car.mean_travel_time_s.unwrap();
    let bike_speed = bike.mean_distance_m.unwrap() / bike.mean_travel_time_s.unwrap();
    assert!(
        bike_speed < car_speed * 0.85,
        "bike {bike_speed:.1} m/s vs car {car_speed:.1} m/s"
    );
    // ...and bikes never exceed their 5.5 m/s free-flow profile speed.
    assert!(bike_speed <= 5.6, "bike speed {bike_speed:.2} m/s");
}

#[test]
fn vehicle_types_split_a_fleet_by_share() {
    let mut scenario = base_scenario(60);
    scenario.fleets[0].departures = DepartureConfig::Uniform {
        start_s: 0.0,
        end_s: 600.0,
    };
    scenario.fleets[0].behavior.heterogeneity = 0.0;
    scenario.fleets[0].speed.speed_multiplier_std = 0.0;
    scenario.fleets[0].vehicle_types = serde_json::from_value(serde_json::json!([
        {"type_id": "compact", "share": 3.0},
        {"type_id": "truck", "share": 1.0, "pcu": 2.5, "max_speed_kph": 15.0}
    ]))
    .unwrap();
    scenario.validate().unwrap();
    let result = run(scenario);

    let types = &result.fleets[0].vehicle_types;
    assert_eq!(types.len(), 2);
    assert_eq!(types[0].type_id, "compact");
    assert_eq!(types[0].dispatched + types[1].dispatched, 60);
    assert!(
        types[0].dispatched > types[1].dispatched && types[1].dispatched > 3,
        "{types:?}"
    );
    assert_eq!(types[0].arrived + types[1].arrived, 60);
    assert!(
        types[1].mean_travel_time_s.unwrap() > types[0].mean_travel_time_s.unwrap() * 1.5,
        "the capped trucks are slower: {types:?}"
    );
    let trajectories = result.trajectories.as_ref().unwrap();
    assert!(
        trajectories
            .iter()
            .all(|trajectory| trajectory.vehicle_type.is_some())
    );
}

#[test]
fn ride_hailing_fleet_picks_riders_up_and_reports_surge() {
    let mut scenario = base_scenario(12);
    let fleet = &mut scenario.fleets[0];
    fleet.demand.origins = point(3, 3);
    fleet.departures = DepartureConfig::Uniform {
        start_s: 0.0,
        end_s: 240.0,
    };
    fleet.vehicle_types = serde_json::from_value(serde_json::json!([
        {"type_id": "standard", "share": 2.0},
        {"type_id": "van", "share": 1.0, "request_share": 1.0}
    ]))
    .unwrap();
    fleet.ride_hailing = Some(
        serde_json::from_value(serde_json::json!({
            "vehicle_count": 6,
            "vehicles": {"kind": "points", "points": [{"lon": node_lon(0), "lat": node_lat(3)}]},
            "max_wait_s": 900.0,
            "surge": {"interval_s": 120.0, "config": {"resolution": 9, "smoothing_rings": 0}}
        }))
        .unwrap(),
    );
    scenario.validate().unwrap();
    let result = run(scenario.clone());

    let ride = result.fleets[0]
        .ride_hailing
        .as_ref()
        .expect("ride summary");
    assert_eq!((ride.requests, ride.vehicles, ride.priced_out), (12, 6, 0));
    assert_eq!(ride.served + ride.unserved, 12);
    assert!(ride.served >= 6, "{ride:?}");
    assert_eq!(ride.picked_up, ride.served);
    assert_eq!(ride.completed, ride.served);
    assert!(ride.mean_wait_s.unwrap() > 0.0);
    assert!(ride.mean_planned_wait_s.unwrap() > 0.0);
    assert_eq!(ride.surge_periods.len(), 2);
    // Twelve requests at one place against six vehicles.
    assert!(ride.mean_surge_multiplier.unwrap() > 1.0, "{ride:?}");
    assert_eq!(result.fleets[0].dispatched, ride.served);

    let pickup_edge_end = node_lon(3);
    for trajectory in result.trajectories.as_ref().unwrap() {
        let (request_s, pickup_s) = (trajectory.request_s.unwrap(), trajectory.pickup_s.unwrap());
        assert!(pickup_s > request_s && pickup_s < trajectory.arrive_s.unwrap());
        // Requests need a van here, and the trip starts where the vehicle is.
        assert_eq!(trajectory.vehicle_type.as_deref(), Some("van"));
        assert!(trajectory.origin[0] < pickup_edge_end || trajectory.depart_s > 0.0);
        assert!(trajectory.edges.len() >= 6, "via the pickup to the dropoff");
    }

    // Price-sensitive riders leave under surge; the run stays deterministic.
    let mut elastic = scenario;
    elastic.fleets[0]
        .ride_hailing
        .as_mut()
        .unwrap()
        .surge
        .as_mut()
        .unwrap()
        .price_elasticity = 3.0;
    let first = run(elastic.clone());
    let second = run(elastic);
    let priced_out =
        |result: &SimulationResult| result.fleets[0].ride_hailing.as_ref().unwrap().priced_out;
    assert!(priced_out(&first) > 0);
    assert_eq!(priced_out(&first), priced_out(&second));
    assert_eq!(first.summary.agents_arrived, second.summary.agents_arrived);
}

#[test]
fn large_vehicles_pass_edges_shorter_than_themselves() {
    // 100 m residential edges store 13 PCU; a capacity cut leaves 0.4 PCU,
    // less than one car, on the middle column.
    let mut scenario = base_scenario(6);
    scenario.fleets[0].speed.pcu = Some(3.0);
    let mid_lon = node_lon(GRID / 2);
    scenario.zones.push(ZoneConfig {
        zone_id: "narrow".to_string(),
        label: String::new(),
        cells: Vec::new(),
        polygon: vec![
            [mid_lon - LON_STEP * 0.6, BASE_LAT - LAT_STEP],
            [mid_lon + LON_STEP * 0.6, BASE_LAT - LAT_STEP],
            [mid_lon + LON_STEP * 0.6, node_lat(GRID - 1) + LAT_STEP],
            [mid_lon - LON_STEP * 0.6, node_lat(GRID - 1) + LAT_STEP],
        ],
        effect: ZoneEffect::CapacityFactor { factor: 0.03 },
    });
    let result = run(scenario);
    assert_eq!(result.summary.agents_arrived, 6);
}
