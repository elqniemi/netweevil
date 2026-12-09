//! One test per modelling feature, each on an instance small enough to
//! know the answer.

mod common;

use common::{close, line, options, problem, run, scatter, solve_checked};
use netweevil_vrp::{
    Activity, Break, Client, ClientGroup, Depot, JobRef, Objective, Shipment, ShipmentStop,
    TimeSlice, TimeWindow, UnassignedReason, VehicleType, VrpProblem,
};

fn clients_of(solution: &netweevil_vrp::VrpSolution, route: usize) -> Vec<usize> {
    solution.routes[route]
        .visits
        .iter()
        .filter_map(|visit| match visit.activity {
            Activity::Client { client } => Some(client),
            _ => None,
        })
        .collect()
}

#[test]
fn capacity_splits_routes() {
    let mut p = line(&[10.0, 20.0, -10.0, -20.0], 4);
    p.vehicle_types[0].capacity = vec![2.0];
    for client in &mut p.clients {
        client.delivery = vec![1.0];
    }
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 2);
    assert!(close(s.cost, 80.0), "{}", s.cost);
    assert!(close(s.summary.distance, 80.0));
}

#[test]
fn no_capacity_is_no_limit() {
    let mut p = line(&[10.0, 20.0, 30.0], 1);
    p.vehicle_types[0].capacity = Vec::new();
    for client in &mut p.clients {
        client.delivery = vec![5.0];
    }
    let s = run(&p);
    assert!(s.feasible);
    assert!(s.unassigned.is_empty());
    assert_eq!(s.routes.len(), 1);
}

#[test]
fn several_load_dimensions() {
    let mut p = line(&[10.0, 11.0, 12.0], 3);
    p.vehicle_types[0].capacity = vec![10.0, 3.0];
    for client in &mut p.clients {
        client.delivery = vec![1.0, 2.0];
    }
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 3);
    assert_eq!(s.routes[0].visits[0].load, vec![1.0, 2.0]);
}

#[test]
fn multiple_depots() {
    let points = [
        (0.0, 0.0),
        (100.0, 0.0),
        (5.0, 0.0),
        (95.0, 0.0),
        (6.0, 1.0),
        (94.0, 1.0),
    ];
    let mut p = problem(&points[1..], 1);
    // Locations shift by one because `problem` drops the first point.
    p = VrpProblem {
        profiles: problem(&points, 1).profiles,
        depots: vec![
            Depot {
                location: 0,
                ..Depot::default()
            },
            Depot {
                location: 1,
                ..Depot::default()
            },
        ],
        vehicle_types: vec![
            VehicleType {
                start_depot: Some(0),
                end_depot: Some(0),
                ..VehicleType::default()
            },
            VehicleType {
                start_depot: Some(1),
                end_depot: Some(1),
                ..VehicleType::default()
            },
        ],
        clients: (2..6)
            .map(|location| Client {
                location,
                ..Client::default()
            })
            .collect(),
        ..p
    };
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 2);
    for route in &s.routes {
        let expected = if route.vehicle_type == 0 {
            [0, 2]
        } else {
            [1, 3]
        };
        let mut clients: Vec<usize> = route
            .visits
            .iter()
            .filter_map(|visit| match visit.activity {
                Activity::Client { client } => Some(client),
                _ => None,
            })
            .collect();
        clients.sort_unstable();
        assert_eq!(clients, expected);
    }
}

#[test]
fn different_start_and_end_depots() {
    let points = [(0.0, 0.0), (100.0, 0.0), (30.0, 0.0), (60.0, 0.0)];
    let mut p = problem(&points, 1);
    p.depots = vec![
        Depot {
            location: 0,
            ..Depot::default()
        },
        Depot {
            location: 1,
            ..Depot::default()
        },
    ];
    p.vehicle_types[0].end_depot = Some(1);
    p.clients = vec![
        Client {
            location: 2,
            ..Client::default()
        },
        Client {
            location: 3,
            ..Client::default()
        },
    ];
    let s = run(&p);
    assert!(close(s.cost, 100.0));
    assert_eq!(
        s.routes[0].visits.last().unwrap().activity,
        Activity::End { depot: Some(1) }
    );
}

#[test]
fn heterogeneous_fleet_weighs_fixed_and_unit_costs() {
    let mut p = line(&[10.0, 20.0], 1);
    for client in &mut p.clients {
        client.delivery = vec![1.0];
    }
    p.vehicle_types = vec![
        VehicleType {
            capacity: vec![1.0],
            count: 2,
            ..VehicleType::default()
        },
        VehicleType {
            capacity: vec![2.0],
            fixed_cost: 5.0,
            unit_distance_cost: 1.5,
            ..VehicleType::default()
        },
    ];
    // Two small vehicles: 20 + 40 = 60. One large: 5 + 1.5 * 40 = 65.
    let s = run(&p);
    assert!(close(s.cost, 60.0), "{}", s.cost);
    p.vehicle_types[1].unit_distance_cost = 1.0;
    let s = run(&p);
    assert!(close(s.cost, 45.0), "{}", s.cost);
    assert!(close(s.summary.fixed_cost, 5.0));
    assert_eq!(s.routes[0].vehicle_type, 1);
}

#[test]
fn duration_cost_counts_waiting() {
    let mut p = line(&[10.0], 1);
    p.vehicle_types[0].unit_duration_cost = 2.0;
    p.clients[0].service_duration = 3.0;
    let s = run(&p);
    assert!(close(s.cost, 20.0 + 2.0 * 23.0), "{}", s.cost);
}

#[test]
fn time_windows_set_the_order() {
    let mut p = line(&[10.0, 20.0, 30.0], 1);
    p.clients[2].time_windows = vec![TimeWindow::new(0.0, 30.0)];
    p.clients[0].time_windows = vec![TimeWindow::new(50.0, 60.0)];
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 1);
    assert_eq!(*clients_of(&s, 0).first().unwrap(), 2);
    assert_eq!(*clients_of(&s, 0).last().unwrap(), 0);
}

#[test]
fn departure_is_delayed_to_avoid_waiting() {
    let mut p = line(&[10.0], 1);
    p.clients[0].time_windows = vec![TimeWindow::new(100.0, 200.0)];
    p.vehicle_types[0].unit_duration_cost = 1.0;
    let s = run(&p);
    assert!(close(s.routes[0].start_time, 90.0));
    assert!(close(s.routes[0].duration, 20.0));
    assert!(close(s.summary.waiting, 0.0));
}

#[test]
fn several_windows_per_client() {
    let mut p = line(&[50.0, 60.0], 1);
    p.clients[0].time_windows = vec![TimeWindow::new(0.0, 10.0), TimeWindow::new(100.0, 110.0)];
    p.clients[1].time_windows = vec![TimeWindow::new(0.0, 70.0)];
    let s = run(&p);
    assert!(s.feasible, "{s:#?}");
    assert!(s.stats.simulated_moves);
    assert_eq!(clients_of(&s, 0), vec![1, 0]);
    let visit = &s.routes[0].visits[2];
    assert!(close(visit.start, 100.0), "{}", visit.start);
}

#[test]
fn release_times_hold_the_vehicle_back() {
    let mut p = line(&[10.0, 20.0], 2);
    p.clients[1].release_time = 100.0;
    p.vehicle_types[0].unit_duration_cost = 0.01;
    let s = run(&p);
    assert!(s.feasible);
    for route in &s.routes {
        if route
            .visits
            .iter()
            .any(|visit| visit.activity == Activity::Client { client: 1 })
        {
            assert!(route.start_time >= 100.0 - 1e-9);
        }
    }
}

#[test]
fn simultaneous_pickup_and_delivery() {
    let mut p = line(&[10.0, 20.0], 2);
    p.vehicle_types[0].capacity = vec![10.0];
    // Picking up 8 at the first stop while 6 is still on board for the
    // second overloads the vehicle; the far client must come first.
    p.clients[0].delivery = vec![4.0];
    p.clients[0].pickup = vec![8.0];
    p.clients[1].delivery = vec![6.0];
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 1);
    assert_eq!(clients_of(&s, 0), vec![1, 0]);
    assert_eq!(s.routes[0].visits[0].load, vec![10.0]);
    assert_eq!(s.routes[0].visits.last().unwrap().load, vec![8.0]);
}

fn shipment(pickup: usize, delivery: usize, amount: f64) -> Shipment {
    Shipment {
        pickup: ShipmentStop {
            location: pickup,
            ..ShipmentStop::default()
        },
        delivery: ShipmentStop {
            location: delivery,
            ..ShipmentStop::default()
        },
        amount: vec![amount],
        ..Shipment::default()
    }
}

#[test]
fn shipments_keep_precedence_and_capacity() {
    let mut p = line(&[10.0, 20.0, 30.0, 40.0], 1);
    p.clients.clear();
    p.vehicle_types[0].capacity = vec![5.0];
    // Delivery of the first lies before its pickup on the way out.
    p.shipments = vec![shipment(2, 1, 5.0), shipment(3, 4, 5.0)];
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 1);
    let order: Vec<Activity> = s.routes[0]
        .visits
        .iter()
        .map(|visit| visit.activity)
        .collect();
    let at = |activity: Activity| order.iter().position(|other| *other == activity).unwrap();
    for index in 0..2 {
        assert!(
            at(Activity::Pickup { shipment: index }) < at(Activity::Delivery { shipment: index })
        );
    }
    assert!(s.routes[0].visits.iter().all(|visit| visit.load[0] <= 5.0));
    assert!(close(s.cost, 80.0), "{}", s.cost);
}

#[test]
fn shipments_with_clients_and_windows() {
    let points = scatter(5, 15);
    let mut p = problem(&points[..9], 4);
    p.profiles = problem(&points, 4).profiles;
    p.vehicle_types[0].capacity = vec![6.0];
    for client in &mut p.clients {
        client.delivery = vec![1.0];
        client.time_windows = vec![TimeWindow::new(0.0, 400.0)];
    }
    p.shipments = (0..3)
        .map(|index| shipment(9 + 2 * index, 10 + 2 * index, 3.0))
        .collect();
    p.shipments[0].delivery.time_windows = vec![TimeWindow::new(150.0, 300.0)];
    let s = solve_checked(&p, &options(1500));
    assert!(s.feasible);
    assert!(s.unassigned.is_empty());
}

#[test]
fn optional_clients_are_served_when_the_prize_pays() {
    let mut p = line(&[10.0, 100.0, 12.0], 1);
    p.clients[1].required = false;
    p.clients[1].prize = 50.0;
    p.clients[2].required = false;
    p.clients[2].prize = 5.0;
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.unassigned.len(), 1);
    assert_eq!(s.unassigned[0].job, JobRef::Client(1));
    assert_eq!(s.unassigned[0].reason, UnassignedReason::NotProfitable);
    assert!(close(s.summary.uncollected_prizes, 50.0));
    assert!(close(s.cost, 24.0 + 50.0));
}

#[test]
fn one_client_of_a_group_is_served() {
    let mut p = line(&[10.0, 50.0, 7.0, 30.0], 1);
    for client in &mut p.clients[1..4] {
        client.group = Some(0);
        client.required = false;
    }
    p.groups = vec![ClientGroup {
        name: String::new(),
        clients: vec![1, 2, 3],
        required: true,
    }];
    let s = run(&p);
    assert!(s.feasible);
    assert!(close(s.cost, 20.0));
    let mut served = clients_of(&s, 0);
    served.sort_unstable();
    assert_eq!(served, vec![0, 2]);
    assert_eq!(s.unassigned.len(), 2);
    assert!(
        s.unassigned
            .iter()
            .all(|entry| entry.reason == UnassignedReason::GroupAlternative)
    );
}

#[test]
fn optional_group_can_stay_out() {
    let mut p = line(&[10.0, 50.0, 70.0], 1);
    for client in &mut p.clients[1..3] {
        client.group = Some(0);
        client.required = false;
        client.prize = 1.0;
    }
    p.groups = vec![ClientGroup {
        name: String::new(),
        clients: vec![1, 2],
        required: false,
    }];
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(clients_of(&s, 0), vec![0]);
}

#[test]
fn reloading_allows_several_trips() {
    let mut p = line(&[10.0, 12.0, -10.0, -12.0], 1);
    p.vehicle_types[0].capacity = vec![10.0];
    p.vehicle_types[0].reload_depots = vec![0];
    for client in &mut p.clients {
        client.delivery = vec![5.0];
    }
    let s = run(&p);
    assert!(s.feasible, "{s:#?}");
    assert_eq!(s.routes.len(), 1);
    assert_eq!(s.routes[0].trips, 2);
    assert!(close(s.cost, 48.0), "{}", s.cost);

    p.vehicle_types[0].max_reloads = Some(0);
    let s = run(&p);
    assert!(!s.feasible);
    assert_eq!(s.unassigned.len(), 2);
    assert!(
        s.unassigned
            .iter()
            .all(|entry| entry.reason == UnassignedReason::Capacity)
    );
}

#[test]
fn reload_at_another_depot() {
    let points = [(0.0, 0.0), (50.0, 0.0), (40.0, 0.0), (60.0, 0.0)];
    let mut p = problem(&points, 1);
    p.depots = vec![
        Depot {
            location: 0,
            ..Depot::default()
        },
        Depot {
            location: 1,
            service_duration: 5.0,
            ..Depot::default()
        },
    ];
    p.clients = vec![
        Client {
            location: 2,
            delivery: vec![1.0],
            ..Client::default()
        },
        Client {
            location: 3,
            delivery: vec![1.0],
            ..Client::default()
        },
    ];
    p.vehicle_types[0].capacity = vec![1.0];
    p.vehicle_types[0].reload_depots = vec![1];
    let s = run(&p);
    assert!(s.feasible, "{s:#?}");
    assert!(close(s.cost, 120.0), "{}", s.cost);
    assert!(
        s.routes[0]
            .visits
            .iter()
            .any(|visit| visit.activity == Activity::Reload { depot: 1 })
    );
    assert!(close(s.routes[0].duration, 125.0));
}

#[test]
fn initial_load_takes_capacity() {
    let mut p = line(&[10.0, 11.0], 2);
    p.vehicle_types[0].capacity = vec![10.0];
    p.vehicle_types[0].initial_load = vec![6.0];
    for client in &mut p.clients {
        client.delivery = vec![3.0];
    }
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 2);
}

#[test]
fn overtime_is_paid_and_capped() {
    let mut p = line(&[60.0], 1);
    p.vehicle_types[0].shift_duration = Some(100.0);
    p.vehicle_types[0].max_overtime = 30.0;
    p.vehicle_types[0].unit_overtime_cost = 2.0;
    let s = run(&p);
    assert!(s.feasible);
    assert!(close(s.summary.overtime, 20.0));
    assert!(close(s.cost, 120.0 + 40.0), "{}", s.cost);

    p.vehicle_types[0].max_overtime = 10.0;
    let s = run(&p);
    assert!(!s.feasible);
    assert_eq!(s.unassigned[0].reason, UnassignedReason::Time);
}

#[test]
fn shift_window_bounds_the_route() {
    let mut p = line(&[10.0, 20.0], 2);
    p.vehicle_types[0].shift = Some(TimeWindow::new(100.0, 155.0));
    for client in &mut p.clients {
        client.service_duration = 10.0;
    }
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 2);
    assert!(
        s.routes
            .iter()
            .all(|route| route.start_time >= 100.0 && route.end_time <= 155.0 + 1e-9)
    );
}

#[test]
fn distance_limit_splits_routes() {
    let mut p = line(&[10.0, -10.0], 2);
    p.vehicle_types[0].max_distance = Some(25.0);
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 2);

    p.vehicle_types[0].max_distance = Some(15.0);
    let s = run(&p);
    assert!(!s.feasible);
    assert!(
        s.unassigned
            .iter()
            .all(|entry| entry.reason == UnassignedReason::Distance)
    );
}

#[test]
fn skills_restrict_vehicles() {
    let mut p = line(&[10.0, -11.0], 1);
    p.vehicle_types = vec![
        VehicleType::default(),
        VehicleType {
            skills: vec!["crane".into()],
            unit_distance_cost: 3.0,
            ..VehicleType::default()
        },
    ];
    p.clients[1].skills = vec!["crane".into()];
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 2);
    let special = s
        .routes
        .iter()
        .find(|route| route.vehicle_type == 1)
        .unwrap();
    assert_eq!(special.visits[1].activity, Activity::Client { client: 1 });

    p.clients[0].skills = vec!["diving".into()];
    let s = run(&p);
    assert!(!s.feasible);
    assert_eq!(s.unassigned[0].job, JobRef::Client(0));
    assert_eq!(
        s.unassigned[0].reason,
        UnassignedReason::NoCompatibleVehicle
    );
}

#[test]
fn allowed_vehicle_types_restrict_vehicles() {
    let mut p = line(&[10.0, 11.0], 1);
    p.vehicle_types = vec![
        VehicleType::default(),
        VehicleType {
            unit_distance_cost: 3.0,
            ..VehicleType::default()
        },
    ];
    p.clients[0].allowed_vehicle_types = Some(vec![1]);
    let s = run(&p);
    assert!(s.feasible);
    let route = s
        .routes
        .iter()
        .find(|route| route.vehicle_type == 1)
        .unwrap();
    assert!(
        route
            .visits
            .iter()
            .any(|visit| visit.activity == Activity::Client { client: 0 })
    );
}

#[test]
fn stop_limit_splits_routes() {
    let mut p = line(&[10.0, 11.0, 12.0, 13.0, 14.0], 3);
    p.vehicle_types[0].max_stops = Some(2);
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 3);
    assert!(s.routes.iter().all(|route| route.visits.len() <= 4));
}

#[test]
fn breaks_are_scheduled() {
    let mut p = line(&[40.0, 80.0], 1);
    p.vehicle_types[0].breaks = vec![Break {
        earliest: 50.0,
        latest: 70.0,
        duration: 30.0,
    }];
    p.vehicle_types[0].shift = Some(TimeWindow {
        earliest: 0.0,
        latest: None,
    });
    p.vehicle_types[0].latest_start = Some(0.0);
    let s = run(&p);
    assert!(s.feasible, "{s:#?}");
    assert!(s.stats.simulated_moves);
    let rest = s.routes[0]
        .visits
        .iter()
        .find(|visit| visit.activity == Activity::Break { index: 0 })
        .expect("break");
    assert!(rest.start >= 50.0 - 1e-9 && rest.start <= 70.0 + 1e-9);
    assert!(close(rest.departure - rest.start, 30.0));
    assert!(close(s.routes[0].duration, 200.0), "{:#?}", s.routes[0]);
}

#[test]
fn soft_deadline_costs_lateness() {
    let mut p = line(&[10.0, -30.0], 1);
    p.clients[0].soft_latest = Some(5.0);
    p.clients[0].lateness_cost = 2.0;
    let s = run(&p);
    assert!(s.feasible);
    // Serving the near client first makes it 5 late: 80 + 10.
    assert!(close(s.cost, 90.0), "{}", s.cost);
    assert!(close(s.summary.lateness_cost, 10.0));
    p.clients[1].soft_latest = Some(0.0);
    p.clients[1].lateness_cost = 100.0;
    let s = run(&p);
    // Now the far client goes first: 30 late there, 65 late at the near.
    assert_eq!(clients_of(&s, 0), vec![1, 0]);
    assert!(
        close(s.summary.lateness_cost, 3000.0 + 130.0),
        "{}",
        s.summary.lateness_cost
    );
}

#[test]
fn travel_slows_down_in_a_time_slice() {
    let mut p = line(&[10.0, 20.0], 1);
    p.vehicle_types[0].unit_duration_cost = 1.0;
    p.vehicle_types[0].unit_distance_cost = 0.0;
    p.profiles[0].time_slices = vec![TimeSlice {
        start: 15.0,
        duration_factor: Some(3.0),
        durations: None,
    }];
    p.vehicle_types[0].latest_start = Some(0.0);
    let s = run(&p);
    assert!(s.feasible);
    assert!(s.stats.simulated_moves);
    // 0 -> 10 (t = 10) -> 20 (t = 20, left before the slice) -> home at
    // three times the duration: 20 + 60.
    assert!(
        close(s.routes[0].duration, 80.0),
        "{}",
        s.routes[0].duration
    );
}

#[test]
fn open_routes_end_at_the_last_stop() {
    let mut p = line(&[10.0, 20.0], 1);
    p.vehicle_types[0].end_depot = None;
    let s = run(&p);
    assert!(close(s.cost, 20.0), "{}", s.cost);
    assert_eq!(
        s.routes[0].visits.last().unwrap().activity,
        Activity::End { depot: None }
    );
    p.vehicle_types[0].start_depot = None;
    let s = run(&p);
    assert!(close(s.cost, 10.0), "{}", s.cost);
}

#[test]
fn makespan_term_balances_routes() {
    let mut p = line(&[10.0, 12.0, 14.0, 16.0], 2);
    let s = run(&p);
    assert_eq!(s.routes.len(), 1);
    for client in &mut p.clients {
        client.service_duration = 100.0;
    }
    p.objective = Objective { makespan_cost: 1.0 };
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 2);
    assert!(close(s.summary.makespan_cost, s.summary.makespan));
    assert!(s.summary.makespan < 240.0);
}

#[test]
fn unreachable_legs_are_avoided() {
    let mut p = line(&[10.0, 20.0], 2);
    let size = 3;
    // No way from the first client to the second or back.
    for (from, to) in [(1, 2), (2, 1)] {
        p.profiles[0].distances.values[from * size + to] = f64::INFINITY;
        p.profiles[0].durations.values[from * size + to] = f64::INFINITY;
    }
    let s = run(&p);
    assert!(s.feasible);
    assert_eq!(s.routes.len(), 2);
    assert!(close(s.cost, 60.0));
}

#[test]
fn profiles_give_each_vehicle_type_its_own_matrices() {
    let mut p = line(&[10.0, 20.0], 1);
    let mut slow = p.profiles[0].clone();
    slow.name = "slow".into();
    for value in &mut slow.durations.values {
        *value *= 4.0;
    }
    p.profiles.push(slow);
    p.vehicle_types[0].profile = 1;
    p.vehicle_types[0].unit_duration_cost = 1.0;
    let s = run(&p);
    assert!(close(s.cost, 40.0 + 160.0), "{}", s.cost);
}

#[test]
fn too_few_vehicles_leaves_stops_out_with_a_reason() {
    let mut p = line(&[10.0, 20.0, 30.0], 1);
    p.vehicle_types[0].capacity = vec![2.0];
    for client in &mut p.clients {
        client.delivery = vec![1.0];
    }
    let s = run(&p);
    assert!(!s.feasible);
    assert_eq!(s.unassigned.len(), 1);
    assert_eq!(s.unassigned[0].reason, UnassignedReason::Capacity);
}

#[test]
fn depot_window_and_service_apply() {
    let mut p = line(&[10.0], 1);
    p.depots[0].time_window = Some(TimeWindow::new(50.0, 100.0));
    p.depots[0].service_duration = 5.0;
    let s = run(&p);
    assert!(s.feasible);
    assert!(s.routes[0].start_time >= 50.0 - 1e-9);
    assert!(s.routes[0].end_time <= 100.0 + 1e-9);
}
