//! Round trips of the interchange formats on the synthetic grid.

mod support;

use netweevil_simulate::interchange::{
    CoordSystem, Utm, link_counts_from_trajectories, link_counts_from_trips, link_counts_to_csv,
    matsim_network_xml, matsim_plans_xml, parse_link_counts_csv, parse_matsim_events,
    parse_matsim_network, parse_matsim_plans, parse_sumo_demand, parse_sumo_edge_data,
    sumo_edge_data_xml, sumo_edges_xml, sumo_fcd_xml, sumo_nodes_xml, sumo_routes_xml,
    sumo_trips_xml, trajectories_to_csv, trips_from_trajectories, write_matsim_events,
};
use netweevil_simulate::{
    EngineKind, SimNetwork, compare_counts, compare_results, traffic_source_from_trajectories,
};
use support::*;

fn scenario(agents: u32) -> SimulationScenario {
    let mut scenario = base_scenario(agents);
    scenario.time.engine = EngineKind::Queue;
    scenario.fleets[0].demand.origins = EndpointDistribution::RandomBounds;
    scenario.fleets[0].demand.destinations = EndpointDistribution::RandomBounds;
    scenario.fleets[0].departures = DepartureConfig::Uniform {
        start_s: 0.0,
        end_s: 600.0,
    };
    scenario
}

fn run_with_network(scenario: SimulationScenario) -> (SimulationResult, Arc<SimNetwork>) {
    let runner = SimulationRunner::new(scenario, grid_engine().topology_arc(), profiles())
        .expect("runner builds");
    let network = runner.network();
    (runner.run().expect("run succeeds"), network)
}

#[test]
fn matsim_network_plans_and_events_round_trip() {
    let (result, network) = run_with_network(scenario(40));
    let trajectories = result.trajectories.as_ref().expect("trajectories");
    assert!(trajectories.len() >= 30);
    let crs = CoordSystem::Utm(Utm::for_point(BASE_LON, BASE_LAT));

    // Network: every directed edge is a link, coordinates are UTM metres.
    let xml = matsim_network_xml(&network, 0, "car", crs);
    let parsed = parse_matsim_network(&xml).expect("network parses");
    assert_eq!(parsed.links.len(), network.edge_count());
    assert_eq!(parsed.nodes.len(), network.node_count());
    assert_eq!(parsed.crs.as_deref(), Some("EPSG:32632"));
    let link = &parsed.links[0];
    assert_eq!(link.id, "0");
    assert!((link.length_m - network.edge_length_m[0] as f64).abs() < 0.01);
    assert!((link.freespeed_mps - CAR_SPEED_MPS).abs() < 0.01);
    assert!(link.capacity > 600.0);
    let node = &parsed.nodes[1];
    let (lon, lat) = crs.inverse(node.x, node.y);
    assert!((lon - network.node_lon[1]).abs() < 1e-6 && (lat - network.node_lat[1]).abs() < 1e-6);

    // Plans: the same trips with the same routes come back.
    let xml = matsim_plans_xml(trajectories, "car", crs);
    let trips = parse_matsim_plans(&xml, CoordSystem::Wgs84, Some("car"), true).expect("plans");
    assert_eq!(trips.len(), trajectories.len());
    for trip in &trips {
        let id: u32 = trip.id.as_ref().unwrap().parse().unwrap();
        let trajectory = trajectories
            .iter()
            .find(|trajectory| trajectory.agent_id == id)
            .unwrap();
        assert_eq!(trip.route, trajectory.edges);
        assert!((trip.depart_s - trajectory.depart_s).abs() <= 0.5);
        assert!((trip.origin[0] - trajectory.origin[0]).abs() < 1e-6);
        assert!((trip.destination[1] - trajectory.destination[1]).abs() < 1e-6);
    }
    let without = parse_matsim_plans(&xml, CoordSystem::Wgs84, Some("bike"), true).unwrap();
    assert!(without.is_empty());

    // The imported plans drive the same routes in a new run.
    let mut replay = scenario(0);
    replay.fleets[0].demand.trips = trips.clone();
    let replayed = run(replay);
    let replayed = replayed.trajectories.as_ref().unwrap();
    assert_eq!(replayed.len(), trips.len());
    let mut routes: Vec<&Vec<u32>> = trips.iter().map(|trip| &trip.route).collect();
    let mut driven: Vec<&Vec<u32>> = replayed.iter().map(|agent| &agent.edges).collect();
    routes.sort();
    driven.sort();
    assert_eq!(routes, driven);

    // Events: edges and times of each vehicle come back.
    let mut events = Vec::new();
    write_matsim_events(trajectories, "car", &mut events).expect("events written");
    let text = String::from_utf8(events.clone()).unwrap();
    let times: Vec<f64> = text
        .lines()
        .filter_map(|line| line.split("time=\"").nth(1))
        .map(|rest| rest.split('"').next().unwrap().parse().unwrap())
        .collect();
    assert!(
        times.windows(2).all(|pair| pair[0] <= pair[1]),
        "events in time order"
    );
    let observed = parse_matsim_events(events.as_slice()).expect("events parse");
    assert_eq!(observed.len(), trajectories.len());
    for trip in &observed {
        let id: u32 = trip.id.parse().unwrap();
        let trajectory = trajectories
            .iter()
            .find(|trajectory| trajectory.agent_id == id)
            .unwrap();
        assert_eq!(trip.edges, trajectory.edges);
        assert!((trip.depart_s - trajectory.depart_s).abs() < 0.01);
        assert_eq!(trip.arrive_s.is_some(), trajectory.arrive_s.is_some());
        for (seen, own) in trip.enter_s.iter().zip(&trajectory.enter_s).skip(1) {
            assert!((seen - *own as f64).abs() < 0.01);
        }
    }
    // Counts from the events equal counts from the run.
    let from_events = link_counts_from_trips(&observed, 300.0);
    let from_run = link_counts_from_trajectories(trajectories, 300.0);
    let total = |counts: &[netweevil_simulate::interchange::LinkCount]| -> f64 {
        counts.iter().map(|count| count.count).sum()
    };
    assert_eq!(total(&from_events), total(&from_run));
}

#[test]
fn sumo_files_round_trip() {
    let (result, network) = run_with_network(scenario(40));
    let trajectories = result.trajectories.as_ref().expect("trajectories");

    let nodes = sumo_nodes_xml(&network, 0);
    let edges = sumo_edges_xml(&network, 0);
    assert_eq!(nodes.matches("<node ").count(), network.node_count());
    assert_eq!(edges.matches("<edge ").count(), network.edge_count());

    // Routes keep the edges of each vehicle.
    let xml = sumo_routes_xml(trajectories);
    let trips = parse_sumo_demand(&xml, &network).expect("routes parse");
    assert_eq!(trips.len(), trajectories.len());
    assert!(
        trips
            .windows(2)
            .all(|pair| pair[0].depart_s <= pair[1].depart_s)
    );
    for trip in &trips {
        let id: u32 = trip.id.as_ref().unwrap().parse().unwrap();
        let trajectory = trajectories
            .iter()
            .find(|trajectory| trajectory.agent_id == id)
            .unwrap();
        assert_eq!(trip.route, trajectory.edges);
        assert!((trip.depart_s - trajectory.depart_s).abs() < 0.01);
    }

    // Trips keep the endpoints as lon,lat.
    let plain = trips_from_trajectories(trajectories, false);
    let parsed = parse_sumo_demand(&sumo_trips_xml(&plain), &network).expect("trips parse");
    assert_eq!(parsed.len(), plain.len());
    for trip in &parsed {
        let source = plain.iter().find(|other| other.id == trip.id).unwrap();
        assert!((trip.origin[0] - source.origin[0]).abs() < 1e-6);
        assert!((trip.destination[1] - source.destination[1]).abs() < 1e-6);
        assert!(trip.route.is_empty());
    }
    // A trip between two edges, a named route and a flow.
    let xml = r#"<routes>
        <route id="r" edges="0 2"/>
        <vehicle id="v" depart="5" route="r"/>
        <trip id="t" depart="0:01:00" from="0" to="2"/>
        <flow id="f" begin="0" end="100" number="4" from="0" to="2"/>
    </routes>"#;
    let parsed = parse_sumo_demand(xml, &network).expect("demand parses");
    assert_eq!(parsed.len(), 6);
    assert_eq!(parsed.iter().filter(|trip| trip.route == [0, 2]).count(), 1);
    assert!(parsed.iter().any(|trip| trip.depart_s == 60.0));
    assert!(
        parse_sumo_demand(
            "<routes><trip id=\"x\" depart=\"0\" from=\"a\" to=\"b\"/></routes>",
            &network
        )
        .is_err()
    );

    // Edge data gives the counts of the run.
    let xml = sumo_edge_data_xml(trajectories, &network, 300.0);
    let counts = parse_sumo_edge_data(&xml).expect("edge data parses");
    let own = link_counts_from_trajectories(trajectories, 300.0);
    // A cell in which vehicles only left an edge has the count 0.
    assert_eq!(
        counts.iter().filter(|count| count.count > 0.0).count(),
        own.len()
    );
    let total: f64 = counts.iter().map(|count| count.count).sum();
    let own_total: f64 = own.iter().map(|count| count.count).sum();
    assert_eq!(total, own_total);
    assert_eq!(
        parse_link_counts_csv(&link_counts_to_csv(&own)).unwrap(),
        own
    );

    let fcd = sumo_fcd_xml(result.frames.iter().map(|frame| frame.as_ref()), &network);
    assert_eq!(fcd.matches("<timestep ").count(), result.frames.len());
    assert!(fcd.contains("<vehicle id="));

    let csv = trajectories_to_csv(trajectories);
    let rows: usize = trajectories.iter().map(|agent| agent.edges.len()).sum();
    assert_eq!(csv.lines().count(), rows + 1);
}

#[test]
fn counts_comparison_and_run_comparison() {
    let (result, network) = run_with_network(scenario(60));
    let trajectories = result.trajectories.as_ref().expect("trajectories");

    // A run reproduces its own counts.
    let counts = link_counts_from_trajectories(trajectories, 300.0);
    let comparison = compare_counts(trajectories, &counts, result.summary.simulated_s);
    assert_eq!(comparison.rows.len(), counts.len());
    assert!(comparison.mean_geh < 1e-9 && comparison.rmse < 1e-9);
    assert!((comparison.suggested_scale - 1.0).abs() < 1e-9);
    assert!((comparison.geh_below_5_share - 1.0).abs() < 1e-9);
    assert!(comparison.to_csv().lines().count() == counts.len() + 1);

    // Half the demand has about half the counts: the scale is near 2.
    let (half, _) = run_with_network(scenario(30));
    let half_counts = compare_counts(
        half.trajectories.as_ref().unwrap(),
        &counts,
        half.summary.simulated_s,
    );
    assert!(half_counts.mean_geh > 0.0);
    assert!(
        half_counts.suggested_scale > 1.3 && half_counts.suggested_scale < 3.0,
        "scale {}",
        half_counts.suggested_scale
    );

    let same = compare_results(&result, &result, 10);
    assert!(same.metrics.iter().all(|metric| metric.delta == 0.0));
    assert!(same.edges.is_empty());
    let delta = compare_results(&result, &half, 10);
    let arrived = delta
        .metrics
        .iter()
        .find(|metric| metric.name == "agents_arrived")
        .unwrap();
    assert!(arrived.delta < 0.0 && arrived.delta_pct.unwrap() < 0.0);
    assert!(
        delta
            .metrics
            .iter()
            .any(|metric| metric.name == "vehicle_km")
    );
    assert!(!delta.edges.is_empty() && delta.edges.len() <= 10);
    assert!(delta.edges_changed as usize >= delta.edges.len());
    assert!(delta.to_text().contains("agents_arrived"));
    let geojson = delta.edges_to_geojson(&network);
    assert_eq!(
        geojson["features"].as_array().unwrap().len(),
        delta.edges.len()
    );

    // Speeds of the run as a traffic source.
    let export = traffic_source_from_trajectories(
        trajectories,
        &network,
        &|edge| (edge as i64 / 2, if edge % 2 == 0 { 1 } else { -1 }),
        "sim",
        "Europe/Amsterdam",
        15,
        "assignments.csv",
        1,
    );
    assert!(export.features > 0);
    assert_eq!(export.document["bucket_minutes"], 15);
    let row = export
        .assignments_csv
        .lines()
        .nth(1)
        .expect("one assignment");
    let speeds: Vec<f64> = row
        .rsplit(',')
        .next()
        .unwrap()
        .split(' ')
        .map(|speed| speed.parse().unwrap())
        .collect();
    assert_eq!(speeds.len(), 96);
    let seen: Vec<f64> = speeds.into_iter().filter(|speed| *speed > 0.0).collect();
    assert!(!seen.is_empty());
    assert!(
        seen.iter().all(|speed| *speed > 5.0 && *speed <= 60.0),
        "{seen:?}"
    );
}
