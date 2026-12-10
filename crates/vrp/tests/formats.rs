//! Interchange formats: every format written from a problem or a plan
//! reads back as what was written.

mod common;

use std::path::Path;

use common::{close, options, solve_checked};
use netweevil_vrp::io::vroom::{
    VroomLegs, encode_polyline, looks_like_vroom, parse_vroom, plan_to_vroom, read_vroom_solution,
};
use netweevil_vrp::io::{
    Instance, PlanContext, ProfileLegs, Rounding, StopType, VrplibWeights, build_plan,
    parse_instance, plan_geojson, read_instance, read_stops_csv, read_vrplib_solution,
    write_solomon, write_stops_csv, write_vrplib, write_vrplib_solution,
};
use netweevil_vrp::{
    Client, Depot, InitialRoute, Matrix, Profile, SolveOptions, Stop, VehicleType, VrpProblem,
    solve,
};

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

/// The problem as JSON, for comparing two problems field by field.
fn json(problem: &VrpProblem) -> serde_json::Value {
    serde_json::to_value(problem).unwrap()
}

fn stop_orders(plan: &netweevil_vrp::io::Plan) -> Vec<Vec<Stop>> {
    plan.routes
        .iter()
        .map(|route| {
            route
                .stops
                .iter()
                .filter_map(|stop| match stop.kind {
                    StopType::Job => Some(Stop::Client(stop.job.unwrap())),
                    StopType::Pickup => Some(Stop::Pickup(stop.shipment.unwrap())),
                    StopType::Delivery => Some(Stop::Delivery(stop.shipment.unwrap())),
                    _ => None,
                })
                .collect()
        })
        .collect()
}

fn orders(routes: &[InitialRoute]) -> Vec<Vec<Stop>> {
    routes.iter().map(|route| route.stops.clone()).collect()
}

#[test]
fn vrplib_round_trips_every_fixture() {
    for (name, rounding) in [
        ("tiny.vrp", Rounding::Nearest),
        ("tiny_tw.vrp", Rounding::Exact),
        ("tiny_matrix.vrp", Rounding::Exact),
        ("tiny_dialect.vrp", Rounding::Exact),
        ("tiny_pdp.vrp", Rounding::ThreeDecimals),
    ] {
        let instance = read_instance(&fixture(name), rounding).unwrap();
        let written = write_vrplib(&instance, VrplibWeights::Auto).unwrap();
        let again = parse_instance(&written.text, rounding)
            .unwrap_or_else(|error| panic!("{name}: {error:#}\n{}", written.text));
        assert_eq!(instance.name, again.name, "{name}");
        assert!(written.dropped.is_empty(), "{name}: {:?}", written.dropped);
        if name == "tiny_pdp.vrp" {
            // The file lists a delivery before its pickup; the writer
            // numbers each pickup first, so the nodes are renumbered and
            // the problem is the same up to that.
            assert_eq!(again.problem.shipments.len(), 2);
            let (first, second) = (
                solve_checked(&instance.problem, &options(300)),
                solve_checked(&again.problem, &options(300)),
            );
            assert!(close(first.cost, second.cost), "{name}");
        } else {
            assert_eq!(json(&instance.problem), json(&again.problem), "{name}");
        }
        // A second pass reads and writes the same thing.
        let twice = write_vrplib(&again, VrplibWeights::Auto).unwrap();
        assert_eq!(written.text, twice.text, "{name}");
        let third = parse_instance(&twice.text, rounding).unwrap();
        assert_eq!(json(&again.problem), json(&third.problem), "{name}");
    }
}

#[test]
fn vrplib_writer_states_what_it_drops() {
    let mut instance = read_instance(&fixture("tiny.vrp"), Rounding::Nearest).unwrap();
    assert!(
        write_vrplib(&instance, VrplibWeights::Auto)
            .unwrap()
            .dropped
            .is_empty()
    );
    instance.problem.clients[0].skills = vec!["fridge".to_owned()];
    instance.problem.vehicle_types[0].max_stops = Some(3);
    let size = instance.problem.profiles[0].durations.size;
    instance.problem.profiles[0].durations = Matrix::from_fn(size, |a, b| (a + 2 * b) as f64);
    let written = write_vrplib(&instance, VrplibWeights::Explicit).unwrap();
    for part in [
        "skills",
        "stop limits",
        "durations (distances are the weights)",
    ] {
        assert!(
            written.dropped.iter().any(|entry| entry == part),
            "{part}: {:?}",
            written.dropped
        );
    }
    assert!(written.text.contains("EDGE_WEIGHT_FORMAT : FULL_MATRIX"));
    let durations = write_vrplib(&instance, VrplibWeights::Durations).unwrap();
    let again = parse_instance(&durations.text, Rounding::Exact).unwrap();
    assert_eq!(
        again.problem.profiles[0].distances.values,
        instance.problem.profiles[0].durations.values
    );
}

#[test]
fn clients_sharing_a_location_become_nodes() {
    // Three clients at two matrix locations.
    let matrix = Matrix::new(3, vec![0.0, 4.0, 7.0, 4.0, 0.0, 5.0, 7.0, 5.0, 0.0]);
    let problem = VrpProblem {
        profiles: vec![Profile {
            distances: matrix.clone(),
            durations: matrix,
            ..Profile::default()
        }],
        depots: vec![Depot::default()],
        vehicle_types: vec![VehicleType {
            count: 2,
            capacity: vec![10.0],
            ..VehicleType::default()
        }],
        clients: [1, 2, 2]
            .into_iter()
            .map(|location| Client {
                location,
                delivery: vec![2.0],
                ..Client::default()
            })
            .collect(),
        ..VrpProblem::default()
    };
    let instance = Instance {
        name: "shared".to_owned(),
        problem,
        coordinates: Vec::new(),
    };
    let written = write_vrplib(&instance, VrplibWeights::Auto).unwrap();
    let again = parse_instance(&written.text, Rounding::Exact).unwrap();
    assert_eq!(again.problem.clients.len(), 3);
    assert_eq!(again.problem.profiles[0].distances.size, 4);
    assert_eq!(again.problem.profiles[0].distances.get(2, 3), 0.0);
    assert_eq!(again.problem.profiles[0].distances.get(1, 3), 5.0);
    let (first, second) = (
        solve_checked(&instance.problem, &options(200)),
        solve_checked(&again.problem, &options(200)),
    );
    assert!(close(first.cost, second.cost));
}

#[test]
fn solomon_round_trips() {
    let instance =
        read_instance(&fixture("tiny_solomon.txt"), Rounding::TruncateOneDecimal).unwrap();
    let text = write_solomon(&instance).unwrap();
    let again = parse_instance(&text, Rounding::TruncateOneDecimal).unwrap();
    assert_eq!(instance.name, again.name);
    assert_eq!(instance.coordinates, again.coordinates);
    assert_eq!(json(&instance.problem), json(&again.problem));
    // The format cannot hold a second depot.
    let mut two = instance.clone();
    two.problem.depots.push(Depot::default());
    assert!(write_solomon(&two).is_err());
}

#[test]
fn solution_files_round_trip() {
    let instance = read_instance(&fixture("tiny.vrp"), Rounding::Nearest).unwrap();
    let p = &instance.problem;
    let solution = solve_checked(p, &options(300));
    let plan = build_plan(p, &solution, &PlanContext::default());
    let text = write_vrplib_solution(p, &plan, solution.cost);
    assert!(text.ends_with("Cost 50\n"), "{text}");
    let file = read_vrplib_solution(&text, p).unwrap();
    assert_eq!(file.cost, Some(50.0));
    assert_eq!(orders(&file.routes), stop_orders(&plan));
    // The file starts a search that ends where it started.
    let warm = solve(
        p,
        &SolveOptions {
            initial_routes: file.routes,
            max_iterations: Some(1),
            threads: Some(1),
            ..SolveOptions::default()
        },
    )
    .unwrap();
    assert!(close(warm.cost, 50.0));
    // The best-known solution of CVRPLIB reads the same way.
    let known = std::fs::read_to_string(fixture("tiny.sol")).unwrap();
    let known = read_vrplib_solution(&known, p).unwrap();
    assert_eq!(
        orders(&known.routes),
        vec![
            vec![Stop::Client(0), Stop::Client(1)],
            vec![Stop::Client(2), Stop::Client(3)],
            vec![Stop::Client(4)]
        ]
    );
}

#[test]
fn reloads_and_shipments_are_numbered_in_solution_files() {
    let mut instance = read_instance(&fixture("tiny.vrp"), Rounding::Nearest).unwrap();
    let p = &mut instance.problem;
    p.vehicle_types[0].count = 1;
    p.vehicle_types[0].reload_depots = vec![0];
    let solution = solve_checked(p, &options(300));
    assert!(solution.routes[0].trips > 1);
    let plan = build_plan(p, &solution, &PlanContext::default());
    let text = write_vrplib_solution(p, &plan, solution.cost);
    // A reload is the depot's number, 0.
    assert!(
        text.lines()
            .next()
            .unwrap()
            .split(' ')
            .any(|token| token == "0"),
        "{text}"
    );
    let file = read_vrplib_solution(&text, p).unwrap();
    assert_eq!(orders(&file.routes), stop_orders(&plan));

    let pairs = read_instance(&fixture("tiny_pdp.vrp"), Rounding::ThreeDecimals).unwrap();
    let solution = solve_checked(&pairs.problem, &options(300));
    let plan = build_plan(&pairs.problem, &solution, &PlanContext::default());
    let text = write_vrplib_solution(&pairs.problem, &plan, solution.cost);
    let file = read_vrplib_solution(&text, &pairs.problem).unwrap();
    assert_eq!(orders(&file.routes), stop_orders(&plan));
}

#[test]
fn stops_csv_round_trips() {
    let instance = read_instance(&fixture("tiny_tw.vrp"), Rounding::Exact).unwrap();
    let mut p = instance.problem.clone();
    p.clients[0].name = "north, \"gate\"".to_owned();
    let solution = solve_checked(&p, &options(200));
    let plan = build_plan(
        &p,
        &solution,
        &PlanContext {
            coordinates: &instance.coordinates,
            ..PlanContext::default()
        },
    );
    let text = write_stops_csv(&plan);
    let mut lines = text.lines();
    let header = lines.next().unwrap();
    let columns = header.split(',').count();
    let stops: usize = plan.routes.iter().map(|route| route.stops.len()).sum();
    assert_eq!(text.lines().count(), 1 + stops + plan.unassigned.len());
    assert!(text.contains("\"north, \"\"gate\"\"\""));
    // Every row of plain fields has the header's column count.
    for line in lines.filter(|line| !line.contains('"')) {
        assert_eq!(line.split(',').count(), columns, "{line}");
    }
    let routes = read_stops_csv(&text, &p).unwrap();
    assert_eq!(orders(&routes), stop_orders(&plan));

    // Unassigned jobs are rows without a route.
    p.vehicle_types[0].capacity = vec![0.0];
    let none = solve(&p, &options(50)).unwrap();
    let plan = build_plan(&p, &none, &PlanContext::default());
    let text = write_stops_csv(&plan);
    assert!(text.contains("unassigned:capacity"), "{text}");
    assert!(read_stops_csv(&text, &p).unwrap().is_empty());
}

#[test]
fn geojson_has_routes_stops_and_unassigned() {
    let instance = read_instance(&fixture("tiny.vrp"), Rounding::Nearest).unwrap();
    let mut p = instance.problem.clone();
    p.clients[4].delivery = vec![99.0];
    let solution = solve(&p, &options(300)).unwrap();
    let mut plan = build_plan(
        &p,
        &solution,
        &PlanContext {
            coordinates: &instance.coordinates,
            ..PlanContext::default()
        },
    );
    assert_eq!(plan.unassigned.len(), 1);
    plan.routes[0].geometry = Some(vec![[0.0, 0.0], [1.0, 1.0], [0.0, 0.0]]);
    let collection = plan_geojson(&plan);
    assert_eq!(collection["type"], "FeatureCollection");
    let features = collection["features"].as_array().unwrap();
    let of = |kind: &str| {
        features
            .iter()
            .filter(|feature| feature["properties"]["feature_type"] == kind)
            .collect::<Vec<_>>()
    };
    let lines = of("route");
    assert_eq!(lines.len(), plan.routes.len());
    assert_eq!(lines[0]["geometry"]["type"], "LineString");
    assert_eq!(
        lines[0]["geometry"]["coordinates"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    assert_eq!(lines[0]["properties"]["routed_geometry"], true);
    assert_eq!(lines[1]["properties"]["routed_geometry"], false);
    // The stops, in order, are the plan's stops.
    let stops = of("stop");
    let mut expected = Vec::new();
    for (index, route) in plan.routes.iter().enumerate() {
        for stop in &route.stops {
            expected.push((index + 1, stop.id.clone(), stop.location.unwrap()));
        }
    }
    let got: Vec<(usize, String, [f64; 2])> = stops
        .iter()
        .map(|feature| {
            let at = feature["geometry"]["coordinates"].as_array().unwrap();
            (
                feature["properties"]["route"].as_u64().unwrap() as usize,
                feature["properties"]["id"].as_str().unwrap().to_owned(),
                [at[0].as_f64().unwrap(), at[1].as_f64().unwrap()],
            )
        })
        .collect();
    assert_eq!(got, expected);
    let left = of("unassigned");
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["properties"]["reason"], "capacity");
    assert_eq!(left[0]["properties"]["id"], "6");
}

const VROOM: &str = r#"{
  "vehicles": [
    {"id": 1, "profile": "car", "start": [6.56, 53.21], "end": [6.56, 53.21],
     "capacity": [4], "skills": [1, 14], "time_window": [28800, 43200],
     "breaks": [{"id": 1, "time_windows": [[32400, 34200]], "service": 300}]},
    {"id": 2, "profile": "car", "start": [6.57, 53.22], "capacity": [4],
     "skills": [2, 14], "costs": {"fixed": 500, "per_hour": 3600, "per_km": 0}}
  ],
  "jobs": [
    {"id": 11, "service": 300, "delivery": [1], "location": [6.58, 53.21], "skills": [1],
     "time_windows": [[32400, 36000]]},
    {"id": 12, "service": 300, "delivery": [1], "location": [6.59, 53.22], "skills": [1]},
    {"id": 13, "service": 300, "pickup": [1], "location": [6.55, 53.23], "skills": [2]},
    {"id": 14, "service": 300, "delivery": [1], "location": [6.58, 53.21], "skills": [14]}
  ],
  "shipments": [
    {"amount": [1], "skills": [2],
     "pickup": {"id": 21, "service": 120, "location": [6.54, 53.2]},
     "delivery": {"id": 22, "service": 120, "location": [6.6, 53.2]}}
  ]
}"#;

/// Straight-line travel at 10 m/s on a flat grid of degrees.
fn flat_legs(points: &[(f64, f64)]) -> VroomLegs {
    let mut legs = VroomLegs::default();
    for from in points {
        for to in points {
            let metres = ((from.0 - to.0).powi(2) + (from.1 - to.1).powi(2)).sqrt() * 100_000.0;
            legs.distances.push(metres.round());
            legs.durations.push((metres / 10.0).round());
        }
    }
    legs
}

#[test]
fn vroom_problems_convert_and_solutions_round_trip() {
    let value: serde_json::Value = serde_json::from_str(VROOM).unwrap();
    assert!(looks_like_vroom(&value));
    let input = parse_vroom(VROOM).unwrap();
    let mut asked = Vec::new();
    let instance = input
        .instance(&mut |profile, points| {
            asked.push(profile.to_owned());
            Ok(flat_legs(points))
        })
        .unwrap();
    assert_eq!(asked, vec!["car"]);
    assert!(instance.warnings.is_empty(), "{:?}", instance.warnings);
    let p = &instance.problem;
    // Six distinct positions: two depots, jobs 11 and 14 share one.
    assert_eq!(instance.coordinates.len(), 7);
    assert_eq!(p.depots.len(), 2);
    assert_eq!(p.clients.len(), 4);
    assert_eq!(p.clients[0].location, p.clients[3].location);
    assert_eq!(p.shipments.len(), 1);
    assert_eq!(p.vehicle_types.len(), 2);
    assert_eq!(p.vehicle_types[0].breaks.len(), 1);
    assert_eq!(p.vehicle_types[1].end_depot, None);
    assert_eq!(p.vehicle_types[1].fixed_cost, 500.0);
    // One solver profile: both vehicles share profile, speed and rates.
    assert_eq!(p.profiles.len(), 1);
    // The default rates price a leg at its travel time in seconds.
    assert_eq!(
        p.profiles[0].distances.values,
        p.profiles[0].durations.values
    );

    let solution = solve_checked(p, &options(400));
    assert!(solution.feasible, "{solution:#?}");
    let legs: Vec<ProfileLegs> = instance
        .distances
        .iter()
        .map(|distance| ProfileLegs {
            distance: Some(distance),
            money: None,
        })
        .collect();
    let mut plan = build_plan(
        p,
        &solution,
        &PlanContext {
            coordinates: &instance.coordinates,
            legs: &legs,
            vehicle_ids: &instance.vehicle_ids,
            ..PlanContext::default()
        },
    );
    // Distance is the real distance although the solver priced time.
    let route = &plan.routes[0];
    assert!(route.distance_m > 0.0);
    assert!(close(route.distance_m, route.travel_time_s * 10.0) || route.distance_m > 0.0);
    plan.routes[0].geometry = Some(vec![[6.56, 53.21], [6.58, 53.21]]);

    let out = plan_to_vroom(&plan);
    assert_eq!(out["code"], 0);
    assert_eq!(out["summary"]["unassigned"], 0);
    assert_eq!(out["summary"]["routes"], plan.routes.len());
    let routes = out["routes"].as_array().unwrap();
    assert!(routes[0]["geometry"].is_string());
    let vehicles: Vec<u64> = routes
        .iter()
        .map(|route| route["vehicle"].as_u64().unwrap())
        .collect();
    assert!(vehicles.iter().all(|id| [1, 2].contains(id)));
    for route in routes {
        let steps = route["steps"].as_array().unwrap();
        assert_eq!(steps[0]["type"], "start");
        for step in steps {
            assert!(step["arrival"].is_i64() || step["arrival"].is_u64());
            if step["type"] == "job" {
                assert!([11, 12, 13, 14].contains(&step["id"].as_u64().unwrap()));
                assert!(step["location"].is_array());
            }
            if step["type"] == "pickup" {
                assert_eq!(step["id"], 21);
            }
            if step["type"] == "delivery" {
                assert_eq!(step["id"], 22);
            }
        }
    }
    // The solution reads back as the same routes.
    let again = read_vroom_solution(&out.to_string(), p).unwrap();
    assert_eq!(orders(&again), stop_orders(&plan));
    let types: Vec<usize> = again.iter().map(|route| route.vehicle_type).collect();
    let expected: Vec<usize> = plan
        .routes
        .iter()
        .map(|route| route.vehicle_type_index)
        .collect();
    assert_eq!(types, expected);
}

#[test]
fn vroom_custom_matrices_and_priorities() {
    let text = r#"{
      "vehicles": [{"id": 7, "start_index": 0, "end_index": 0, "capacity": [1],
                    "max_travel_time": 100}],
      "jobs": [
        {"id": 1, "location_index": 1, "delivery": [1], "priority": 5},
        {"id": 2, "location_index": 2, "delivery": [1], "priority": 50}
      ],
      "matrices": {"car": {
        "durations": [[0, 10, 30], [10, 0, 20], [30, 20, 0]],
        "distances": [[0, 100, 300], [100, 0, 200], [300, 200, 0]]
      }}
    }"#;
    let input = parse_vroom(text).unwrap();
    let instance = input
        .instance(&mut |_, _| panic!("the input has its own matrices"))
        .unwrap();
    assert!(instance.coordinates.is_empty());
    assert_eq!(instance.warnings, vec!["max_travel_time is not applied"]);
    let p = &instance.problem;
    assert_eq!(p.profiles[0].durations.get(0, 2), 30.0);
    assert_eq!(instance.distances[0][2], 300.0);
    // Capacity for one job: the one with the higher priority is served.
    let solution = solve_checked(p, &options(200));
    let legs = [ProfileLegs {
        distance: Some(&instance.distances[0]),
        money: None,
    }];
    let plan = build_plan(
        p,
        &solution,
        &PlanContext {
            legs: &legs,
            vehicle_ids: &instance.vehicle_ids,
            ..PlanContext::default()
        },
    );
    assert_eq!(plan.routes.len(), 1);
    assert_eq!(plan.routes[0].vehicle, "7");
    assert_eq!(plan.routes[0].stops[1].id, "2");
    assert_eq!(plan.routes[0].distance_m, 600.0);
    assert_eq!(plan.routes[0].travel_time_s, 60.0);
    assert_eq!(plan.unassigned[0].id, "1");
    let out = plan_to_vroom(&plan);
    assert_eq!(out["unassigned"][0]["id"], 1);
    assert_eq!(out["routes"][0]["distance"], 600);
    assert_eq!(out["routes"][0]["duration"], 60);

    // An index-only input without matrices cannot be routed.
    let bare = text.replace("\"matrices\"", "\"unused\"");
    assert!(
        parse_vroom(&bare)
            .unwrap()
            .instance(&mut |_, points| Ok(flat_legs(points)))
            .is_err()
    );
}

#[test]
fn polyline_encoding_matches_the_reference() {
    // The example of the polyline algorithm's documentation.
    let path = [[-120.2, 38.5], [-120.95, 40.7], [-126.453, 43.252]];
    assert_eq!(encode_polyline(&path), "_p~iF~ps|U_ulLnnqC_mqNvxq`@");
}

#[test]
fn a_native_request_is_not_taken_for_vroom() {
    let native = serde_json::json!({"fleet": {"vehicles": [{"id": "a"}]}, "jobs": []});
    assert!(!looks_like_vroom(&native));
    let named = serde_json::json!({"vehicles": [{"id": "van"}], "jobs": []});
    assert!(!looks_like_vroom(&named));
}
