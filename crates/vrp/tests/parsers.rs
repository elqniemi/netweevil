//! Benchmark file readers, on small hand-made fixtures.

mod common;

use std::path::Path;

use common::{close, options, solve_checked};
use netweevil_vrp::io::{Rounding, parse_instance, parse_vrplib_solution, read_instance};
use netweevil_vrp::{Activity, TimeWindow};

fn fixture(name: &str) -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/data")
        .join(name)
}

#[test]
fn reads_a_coordinate_instance() {
    let instance = read_instance(&fixture("tiny.vrp"), Rounding::Nearest).unwrap();
    let p = &instance.problem;
    assert_eq!(instance.name, "tiny-n6-k2");
    assert_eq!(instance.coordinates.len(), 6);
    assert_eq!(p.clients.len(), 5);
    assert_eq!(p.clients[1].delivery, vec![5.0]);
    assert_eq!(p.clients[1].location, 2);
    assert_eq!(p.vehicle_types[0].capacity, vec![10.0]);
    assert_eq!(p.vehicle_types[0].count, 5);
    assert_eq!(p.profiles[0].distances.get(0, 2), 10.0);
    assert_eq!(p.profiles[0].distances.get(1, 3), 6.0);

    let text = std::fs::read_to_string(fixture("tiny.sol")).unwrap();
    let (routes, cost) = parse_vrplib_solution(&text).unwrap();
    assert_eq!(routes, vec![vec![0, 1], vec![2, 3], vec![4]]);
    assert_eq!(cost, Some(50.0));

    let s = solve_checked(p, &options(300));
    assert!(s.feasible);
    assert!(close(s.cost, 50.0), "{}", s.cost);
}

#[test]
fn rounding_conventions() {
    let text = std::fs::read_to_string(fixture("tiny.vrp"))
        .unwrap()
        .replace("2 3 4", "2 3 3");
    let value = |rounding| {
        parse_instance(&text, rounding).unwrap().problem.profiles[0]
            .distances
            .get(0, 1)
    };
    assert!(close(value(Rounding::Exact), 18f64.sqrt()));
    assert_eq!(value(Rounding::Nearest), 4.0);
    assert_eq!(value(Rounding::TruncateOneDecimal), 4.2);
}

#[test]
fn reads_an_explicit_matrix() {
    let instance = read_instance(&fixture("tiny_matrix.vrp"), Rounding::Exact).unwrap();
    let matrix = &instance.problem.profiles[0].distances;
    assert_eq!(
        matrix.values,
        vec![
            0.0, 5.0, 7.0, 6.0, 5.0, 0.0, 3.0, 9.0, 7.0, 3.0, 0.0, 4.0, 6.0, 9.0, 4.0, 0.0
        ]
    );
    assert_eq!(instance.problem.vehicle_types[0].count, 2);
    assert!(instance.coordinates.is_empty());
    let s = solve_checked(&instance.problem, &options(200));
    // {1, 2} and {3}: 5 + 3 + 7 + 12, against {2, 3} and {1}: 7 + 4 + 6 + 10.
    assert!(close(s.cost, 27.0), "{}", s.cost);
}

#[test]
fn reads_time_windows_and_service_times() {
    let instance = read_instance(&fixture("tiny_tw.vrp"), Rounding::Exact).unwrap();
    let p = &instance.problem;
    assert_eq!(p.clients[0].time_windows, vec![TimeWindow::new(60.0, 80.0)]);
    assert_eq!(p.clients[0].service_duration, 5.0);
    assert_eq!(p.depots[0].time_window, Some(TimeWindow::new(0.0, 200.0)));
    let s = solve_checked(p, &options(200));
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 1);
    let order: Vec<Activity> = s.routes[0]
        .visits
        .iter()
        .map(|visit| visit.activity)
        .collect();
    assert_eq!(
        order[1..4],
        [
            Activity::Client { client: 1 },
            Activity::Client { client: 2 },
            Activity::Client { client: 0 }
        ]
    );
}

#[test]
fn reads_the_solomon_format() {
    let instance =
        read_instance(&fixture("tiny_solomon.txt"), Rounding::TruncateOneDecimal).unwrap();
    let p = &instance.problem;
    assert_eq!(instance.name, "TINY1");
    assert_eq!(p.clients.len(), 4);
    assert_eq!(p.vehicle_types[0].count, 3);
    assert_eq!(p.vehicle_types[0].capacity, vec![20.0]);
    assert_eq!(
        p.clients[2].time_windows,
        vec![TimeWindow::new(90.0, 120.0)]
    );
    assert_eq!(p.clients[2].service_duration, 10.0);
    assert_eq!(p.profiles[0].distances.get(0, 1), 18.6);
    let s = solve_checked(p, &options(300));
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 2);
}

#[test]
fn reads_the_vehicle_and_prize_sections() {
    let instance = read_instance(&fixture("tiny_dialect.vrp"), Rounding::Exact).unwrap();
    let p = &instance.problem;
    assert_eq!(p.depots.len(), 2);
    assert_eq!(p.clients.len(), 4);
    assert_eq!(p.clients[1].release_time, 30.0);
    assert!(p.clients[0].required && !p.clients[3].required);
    assert_eq!(p.clients[3].prize, 5.0);
    assert_eq!(p.vehicle_types.len(), 2);
    let (near, far) = (&p.vehicle_types[0], &p.vehicle_types[1]);
    assert_eq!((near.count, far.count), (2, 1));
    assert_eq!((near.start_depot, far.start_depot), (Some(0), Some(1)));
    assert_eq!(far.capacity, vec![6.0]);
    assert_eq!((far.fixed_cost, far.unit_distance_cost), (7.0, 2.0));
    assert_eq!(far.reload_depots, vec![1]);
    assert_eq!(near.shift_duration, Some(500.0));
    let s = solve_checked(p, &options(300));
    assert!(s.feasible);
    // Clients 3 and 4 from the first depot (40), client 5 from the
    // second (7 + 2 * 20); the prize of 5 does not pay for client 6.
    assert!(close(s.cost, 40.0 + 47.0 + 5.0), "{}", s.cost);
}

#[test]
fn reads_paired_pickups_and_deliveries() {
    let instance = read_instance(&fixture("tiny_pdp.vrp"), Rounding::ThreeDecimals).unwrap();
    let p = &instance.problem;
    assert!(p.clients.is_empty());
    assert_eq!(p.shipments.len(), 2);
    assert_eq!(
        (
            p.shipments[0].pickup.location,
            p.shipments[0].delivery.location
        ),
        (2, 1)
    );
    assert_eq!(
        (
            p.shipments[1].pickup.location,
            p.shipments[1].delivery.location
        ),
        (3, 4)
    );
    assert_eq!(p.shipments[0].amount, vec![10.0]);
    assert_eq!(p.shipments[0].delivery.service_duration, 3.0);
    assert_eq!(p.depots[0].time_window, Some(TimeWindow::new(0.0, 500.0)));
    let s = solve_checked(p, &options(300));
    assert!(s.feasible);
    assert!(close(s.cost, 80.0), "{}", s.cost);
}

#[test]
fn malformed_files_are_errors() {
    assert!(
        parse_instance(
            "NAME : x\nNODE_COORD_SECTION\n1 0 0\nEOF\n",
            Rounding::Exact
        )
        .is_err()
    );
    assert!(parse_instance("just text", Rounding::Exact).is_err());
    assert!(parse_vrplib_solution("Route #1 1 2").is_err());
    let text = std::fs::read_to_string(fixture("tiny_matrix.vrp"))
        .unwrap()
        .replace("6 9 4", "6 9");
    assert!(parse_instance(&text, Rounding::Exact).is_err());
}
