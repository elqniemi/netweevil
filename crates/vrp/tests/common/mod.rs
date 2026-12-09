//! Shared builders for the integration tests.
#![allow(dead_code)]

use netweevil_vrp::{
    Client, Depot, Matrix, Profile, SolveOptions, VehicleType, VrpProblem, VrpSolution, solve,
    validate,
};

/// Straight-line matrix over points; durations equal distances.
pub fn euclid(points: &[(f64, f64)]) -> Matrix {
    Matrix::from_fn(points.len(), |a, b| {
        ((points[a].0 - points[b].0).powi(2) + (points[a].1 - points[b].1).powi(2)).sqrt()
    })
}

/// One depot at the first point, one client per further point, one
/// profile and a single vehicle type of `count` vehicles.
pub fn problem(points: &[(f64, f64)], count: usize) -> VrpProblem {
    let matrix = euclid(points);
    VrpProblem {
        profiles: vec![Profile {
            distances: matrix.clone(),
            durations: matrix,
            ..Profile::default()
        }],
        depots: vec![Depot::default()],
        vehicle_types: vec![VehicleType {
            count,
            ..VehicleType::default()
        }],
        clients: (1..points.len())
            .map(|location| Client {
                location,
                ..Client::default()
            })
            .collect(),
        ..VrpProblem::default()
    }
}

/// Points on the x axis: the depot at 0 and clients at the given offsets.
pub fn line(offsets: &[f64], count: usize) -> VrpProblem {
    let mut points = vec![(0.0, 0.0)];
    points.extend(offsets.iter().map(|x| (*x, 0.0)));
    problem(&points, count)
}

pub fn options(iterations: u64) -> SolveOptions {
    SolveOptions {
        seed: 1,
        threads: Some(1),
        max_iterations: Some(iterations),
        ..SolveOptions::default()
    }
}

/// Solves and checks the result with the independent validator.
pub fn solve_checked(problem: &VrpProblem, options: &SolveOptions) -> VrpSolution {
    let solution = solve(problem, options).expect("solve");
    let violations = validate(problem, &solution);
    assert!(violations.is_empty(), "invalid solution: {violations:#?}");
    solution
}

pub fn run(problem: &VrpProblem) -> VrpSolution {
    solve_checked(problem, &options(400))
}

/// Deterministic pseudo-random points in a 100 by 100 square.
pub fn scatter(seed: u64, count: usize) -> Vec<(f64, f64)> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 11) as f64 / (1u64 << 53) as f64 * 100.0
    };
    (0..count).map(|_| (next(), next())).collect()
}

pub fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * (1.0 + a.abs().max(b.abs()))
}
