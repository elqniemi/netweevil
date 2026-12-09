//! Random instances mixing every feature: whatever the solver returns
//! must pass the independent validator.

mod common;

use common::{euclid, options, scatter, solve_checked};
use netweevil_vrp::{
    Break, Client, ClientGroup, Depot, Objective, Profile, Shipment, ShipmentStop, SolveOptions,
    TimeSlice, TimeWindow, VehicleType, VrpProblem,
};

struct Dice(u64);

impl Dice {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 >> 11
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }

    fn real(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * (self.next() % 10_000) as f64 / 10_000.0
    }
}

fn window(dice: &mut Dice) -> Vec<TimeWindow> {
    let start = dice.real(0.0, 400.0);
    let mut windows = vec![TimeWindow::new(start, start + dice.real(60.0, 300.0))];
    if dice.chance(30) {
        let later = windows[0].latest.unwrap() + dice.real(20.0, 200.0);
        windows.push(TimeWindow::new(later, later + dice.real(30.0, 200.0)));
    }
    windows
}

/// `rich` adds what forces simulated move evaluation: breaks, time
/// slices, several windows, soft deadlines and reloads.
fn random(seed: u64, rich: bool) -> VrpProblem {
    let mut dice = Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let n_depots = 1 + dice.below(2) as usize;
    let n_clients = 8 + dice.below(18) as usize;
    let n_shipments = if dice.chance(50) {
        1 + dice.below(4) as usize
    } else {
        0
    };
    let size = n_depots + n_clients + 2 * n_shipments;
    let points = scatter(seed + 100, size);
    let distances = euclid(&points);
    let mut durations = distances.clone();
    if dice.chance(50) {
        for value in &mut durations.values {
            *value *= 1.5;
        }
    }
    let timed = dice.chance(60);
    let dims = 1 + dice.below(2) as usize;
    let amount = |dice: &mut Dice| {
        (0..dims)
            .map(|_| dice.below(5) as f64)
            .collect::<Vec<f64>>()
    };

    let mut clients = Vec::new();
    for index in 0..n_clients {
        let mut client = Client {
            location: n_depots + index,
            delivery: amount(&mut dice),
            ..Client::default()
        };
        if dice.chance(30) {
            client.pickup = amount(&mut dice);
        }
        if timed && dice.chance(60) {
            client.time_windows = window(&mut dice);
            if !rich {
                client.time_windows.truncate(1);
            }
            client.service_duration = dice.real(0.0, 15.0);
        }
        if timed && dice.chance(15) {
            client.release_time = dice.real(0.0, 100.0);
        }
        if dice.chance(20) {
            client.required = false;
            client.prize = dice.real(0.0, 80.0);
        }
        if dice.chance(15) {
            client.skills = vec!["lift".to_owned()];
        }
        if rich && dice.chance(20) {
            client.soft_latest = Some(dice.real(50.0, 300.0));
            client.lateness_cost = dice.real(0.1, 2.0);
        }
        clients.push(client);
    }
    let mut groups = Vec::new();
    if dice.chance(40) && n_clients >= 6 {
        for (group, members) in [[0, 1, 2], [3, 4, 5]].iter().enumerate() {
            for member in members {
                clients[*member].group = Some(group);
                clients[*member].required = false;
            }
            groups.push(ClientGroup {
                name: String::new(),
                clients: members.to_vec(),
                required: group == 0,
            });
            if dice.chance(50) {
                break;
            }
        }
    }
    let first = n_depots + n_clients;
    let shipments = (0..n_shipments)
        .map(|index| {
            let mut shipment = Shipment {
                pickup: ShipmentStop {
                    location: first + 2 * index,
                    ..ShipmentStop::default()
                },
                delivery: ShipmentStop {
                    location: first + 2 * index + 1,
                    ..ShipmentStop::default()
                },
                amount: amount(&mut dice),
                ..Shipment::default()
            };
            if timed && dice.chance(40) {
                shipment.delivery.time_windows = window(&mut dice);
                shipment.delivery.time_windows.truncate(1);
                shipment.pickup.service_duration = 5.0;
            }
            if dice.chance(20) {
                shipment.required = false;
                shipment.prize = dice.real(0.0, 150.0);
            }
            shipment
        })
        .collect();

    let n_types = 1 + dice.below(3) as usize;
    let mut vehicle_types = Vec::new();
    for index in 0..n_types {
        let depot = dice.below(n_depots as u64) as usize;
        let mut vehicle = VehicleType {
            count: 2 + dice.below(4) as usize,
            capacity: (0..dims).map(|_| dice.real(8.0, 20.0).floor()).collect(),
            start_depot: Some(depot),
            end_depot: Some(dice.below(n_depots as u64) as usize),
            fixed_cost: if dice.chance(40) {
                dice.real(0.0, 50.0)
            } else {
                0.0
            },
            unit_duration_cost: if dice.chance(40) {
                dice.real(0.0, 1.0)
            } else {
                0.0
            },
            ..VehicleType::default()
        };
        if index == 0 || dice.chance(50) {
            vehicle.skills = vec!["lift".to_owned()];
        }
        if dice.chance(15) {
            vehicle.end_depot = None;
        }
        if dice.chance(10) {
            vehicle.start_depot = None;
        }
        if timed && dice.chance(30) {
            vehicle.shift = Some(TimeWindow::new(0.0, dice.real(600.0, 1200.0)));
        }
        if timed && dice.chance(30) {
            vehicle.shift_duration = Some(dice.real(300.0, 600.0));
            vehicle.max_overtime = dice.real(0.0, 200.0);
            vehicle.unit_overtime_cost = dice.real(0.0, 2.0);
        }
        if dice.chance(20) {
            vehicle.max_distance = Some(dice.real(250.0, 500.0));
        }
        if dice.chance(20) {
            vehicle.max_stops = Some(3 + dice.below(6) as usize);
        }
        if dice.chance(20) {
            vehicle.initial_load = (0..dims).map(|_| dice.below(3) as f64).collect();
        }
        if rich && dice.chance(40) && vehicle.start_depot.is_some() {
            vehicle.reload_depots = vec![dice.below(n_depots as u64) as usize];
            if dice.chance(50) {
                vehicle.max_reloads = Some(1);
            }
        }
        if rich && dice.chance(40) {
            let earliest = dice.real(50.0, 200.0);
            vehicle.breaks = vec![Break {
                earliest,
                latest: earliest + dice.real(20.0, 100.0),
                duration: 20.0,
            }];
        }
        vehicle_types.push(vehicle);
    }
    let mut profile = Profile {
        distances,
        durations,
        ..Profile::default()
    };
    if rich && dice.chance(50) {
        profile.time_slices = vec![
            TimeSlice {
                start: 100.0,
                duration_factor: Some(1.6),
                durations: None,
            },
            TimeSlice {
                start: 250.0,
                duration_factor: Some(1.0),
                durations: None,
            },
        ];
    }
    let mut depots = vec![Depot::default(); n_depots];
    for (index, depot) in depots.iter_mut().enumerate() {
        depot.location = index;
        if rich && dice.chance(30) {
            depot.service_duration = 5.0;
        }
    }
    VrpProblem {
        profiles: vec![profile],
        depots,
        vehicle_types,
        clients,
        shipments,
        groups,
        objective: Objective {
            makespan_cost: if dice.chance(20) {
                dice.real(0.1, 2.0)
            } else {
                0.0
            },
        },
    }
}

#[test]
fn random_instances_with_segment_pricing_validate() {
    for seed in 1..=24 {
        let p = random(seed, false);
        let s = solve_checked(&p, &options(120));
        assert!(!s.stats.simulated_moves, "seed {seed}");
    }
}

#[test]
fn random_rich_instances_validate() {
    for seed in 1..=24 {
        let p = random(seed, true);
        solve_checked(&p, &options(60));
    }
}

#[test]
fn random_instances_validate_on_several_threads() {
    for seed in 41..=46 {
        let p = random(seed, seed % 2 == 0);
        let options = SolveOptions {
            threads: Some(3),
            ..options(60)
        };
        solve_checked(&p, &options);
    }
}
