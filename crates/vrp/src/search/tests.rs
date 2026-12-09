//! Consistency of move pricing: the predicted change of every applied
//! move must match the change of the recomputed solution cost.

use crate::model::{
    Client, Depot, Matrix, Profile, Shipment, ShipmentStop, TimeWindow, VehicleType, VrpProblem,
};
use crate::problem::Problem;
use crate::rng::Rng;
use crate::search::island::{Horizon, Island};
use crate::search::state::{Move, Piece, Plan};

pub(crate) fn random_problem(
    seed: u64,
    clients: usize,
    windows: bool,
    mixed: bool,
    shipments: usize,
) -> VrpProblem {
    let mut rng = Rng::new(seed, 7);
    let size = 1 + clients + 2 * shipments;
    let points: Vec<(f64, f64)> = (0..size)
        .map(|_| (rng.unit() * 100.0, rng.unit() * 100.0))
        .collect();
    let matrix = Matrix::from_fn(size, |a, b| {
        ((points[a].0 - points[b].0).powi(2) + (points[a].1 - points[b].1).powi(2)).sqrt()
    });
    let window = |rng: &mut Rng| {
        if windows {
            let start = rng.unit() * 300.0;
            vec![TimeWindow::new(start, start + 40.0 + rng.unit() * 100.0)]
        } else {
            Vec::new()
        }
    };
    let clients = (0..clients)
        .map(|index| Client {
            location: index + 1,
            delivery: vec![1.0 + rng.below(9) as f64],
            pickup: if mixed {
                vec![rng.below(6) as f64]
            } else {
                Vec::new()
            },
            service_duration: if windows { 5.0 } else { 0.0 },
            time_windows: window(&mut rng),
            ..Client::default()
        })
        .collect::<Vec<_>>();
    let first = 1 + clients.len();
    let shipments = (0..shipments)
        .map(|index| Shipment {
            pickup: ShipmentStop {
                location: first + 2 * index,
                ..ShipmentStop::default()
            },
            delivery: ShipmentStop {
                location: first + 2 * index + 1,
                ..ShipmentStop::default()
            },
            amount: vec![1.0 + rng.below(5) as f64],
            ..Shipment::default()
        })
        .collect();
    VrpProblem {
        profiles: vec![Profile {
            name: String::new(),
            distances: matrix.clone(),
            durations: matrix,
            time_slices: Vec::new(),
        }],
        depots: vec![Depot {
            location: 0,
            ..Depot::default()
        }],
        vehicle_types: vec![VehicleType {
            count: size,
            capacity: vec![30.0],
            ..VehicleType::default()
        }],
        clients,
        shipments,
        ..VrpProblem::default()
    }
}

fn check(request: &VrpProblem, seed: u64) {
    let p = Problem::compile(request, 10).unwrap();
    let mut island = Island::new(&p, seed, 0);
    let started = std::time::Instant::now();
    island.construct(None, started);
    let mut rng = Rng::new(seed, 99);
    let st = &mut island.search.st;
    let mut applied = 0;
    for _ in 0..4000 {
        let u = rng.below(p.n_act) as u32;
        let v = rng.below(p.n_act) as u32;
        if u == v
            || !st.assigned(u)
            || !st.assigned(v)
            || p.kind[u as usize] != crate::problem::Kind::Client
        {
            continue;
        }
        let (ru, rv) = (st.route_of[u as usize], st.route_of[v as usize]);
        let (i, j) = (st.pos_of[u as usize], st.pos_of[v as usize]);
        let mv = if ru != rv {
            match rng.below(3) {
                0 => Move::two(
                    Plan::new(ru)
                        .with(Piece::Pre(i - 1))
                        .with(Piece::Suf(ru, i + 1)),
                    Plan::new(rv)
                        .with(Piece::Pre(j))
                        .with(Piece::Node(u))
                        .with(Piece::Suf(rv, j + 1)),
                ),
                1 if !p.has_shipments => Move::two(
                    Plan::new(ru).with(Piece::Pre(i)).with(Piece::Suf(rv, j)),
                    Plan::new(rv)
                        .with(Piece::Pre(j - 1))
                        .with(Piece::Suf(ru, i + 1)),
                ),
                _ if p.kind[v as usize] == crate::problem::Kind::Client => Move::two(
                    Plan::new(ru)
                        .with(Piece::Pre(i - 1))
                        .range(rv, j, j)
                        .with(Piece::Suf(ru, i + 1)),
                    Plan::new(rv)
                        .with(Piece::Pre(j - 1))
                        .range(ru, i, i)
                        .with(Piece::Suf(rv, j + 1)),
                ),
                _ => continue,
            }
        } else if !p.has_shipments && i + 1 < j {
            Move::one(
                Plan::new(ru)
                    .with(Piece::Pre(i))
                    .with(Piece::Rev(ru, i + 1, j))
                    .with(Piece::Suf(ru, j + 1)),
            )
        } else {
            continue;
        };
        let before = st.cost();
        let delta = st.eval(&mv, f64::INFINITY).expect("unbounded eval");
        st.apply(&mv);
        st.reprice();
        let after = st.cost();
        assert!(
            (after - before - delta).abs() < 1e-6 * (1.0 + before.abs()),
            "predicted {delta}, got {}",
            after - before
        );
        applied += 1;
    }
    assert!(applied > 200, "only {applied} moves exercised");
}

#[test]
fn move_pricing_matches_recomputation_capacity_only() {
    check(&random_problem(1, 40, false, false, 0), 1);
}

#[test]
fn move_pricing_matches_recomputation_with_windows() {
    check(&random_problem(2, 40, true, false, 0), 2);
}

#[test]
fn move_pricing_matches_recomputation_with_mixed_loads() {
    check(&random_problem(3, 40, true, true, 0), 3);
}

#[test]
fn move_pricing_matches_recomputation_with_shipments() {
    check(&random_problem(4, 20, false, false, 10), 4);
}

fn iterate(request: &VrpProblem, seed: u64, iterations: u64) {
    let p = Problem::compile(request, 10).unwrap();
    let mut island = Island::new(&p, seed, 0);
    let started = std::time::Instant::now();
    island.construct(None, started);
    island.search.st.check();
    let horizon = Horizon {
        deadline: None,
        time_limit_s: None,
        progress: 0.0,
        progress_per_iteration: 1.0 / iterations as f64,
    };
    island.run(iterations, &horizon, started);
    assert!(
        island.best_cost.is_finite(),
        "no feasible solution found for seed {seed}"
    );
}

#[test]
fn iterations_keep_the_state_consistent() {
    iterate(&random_problem(11, 60, false, false, 0), 1, 150);
    iterate(&random_problem(12, 60, true, true, 0), 2, 150);
    iterate(&random_problem(13, 20, true, false, 12), 3, 150);
}
