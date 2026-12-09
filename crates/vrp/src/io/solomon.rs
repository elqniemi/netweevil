//! Solomon (1987) and Gehring-Homberger VRPTW instance format.

use anyhow::{Context, Result, bail, ensure};

use crate::io::{Instance, Rounding, euclidean};
use crate::model::{Client, Depot, Matrix, Profile, TimeWindow, VehicleType, VrpProblem};

/// Parses the fixed-column text format: a name, a `VEHICLE` block with
/// fleet size and capacity, and a `CUSTOMER` table whose row 0 is the
/// depot. Travel time equals distance.
pub fn parse_solomon(text: &str, rounding: Rounding) -> Result<Instance> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let name = lines.next().context("empty instance")?.to_owned();
    let mut fleet = None;
    let mut rows: Vec<[f64; 7]> = Vec::new();
    for line in lines {
        let numbers: Vec<f64> = line
            .split_whitespace()
            .map_while(|token| token.parse::<f64>().ok())
            .collect();
        if numbers.len() != line.split_whitespace().count() {
            continue;
        }
        match numbers.len() {
            2 if fleet.is_none() => fleet = Some((numbers[0] as usize, numbers[1])),
            7 => rows.push([
                numbers[0], numbers[1], numbers[2], numbers[3], numbers[4], numbers[5], numbers[6],
            ]),
            _ => bail!("unexpected row: {line}"),
        }
    }
    let (vehicles, capacity) = fleet.context("missing VEHICLE block")?;
    ensure!(rows.len() >= 2, "instance has no customers");
    let coordinates: Vec<(f64, f64)> = rows.iter().map(|row| (row[1], row[2])).collect();
    let size = coordinates.len();
    let matrix = Matrix::new(size, euclidean(&coordinates, rounding));
    let depot = rows[0];
    let clients = rows[1..]
        .iter()
        .enumerate()
        .map(|(index, row)| Client {
            name: format!("{}", row[0] as i64),
            location: index + 1,
            delivery: vec![row[3]],
            service_duration: row[6],
            time_windows: vec![TimeWindow::new(row[4], row[5])],
            ..Client::default()
        })
        .collect();
    let problem = VrpProblem {
        profiles: vec![Profile {
            name: "euclidean".to_owned(),
            distances: matrix.clone(),
            durations: matrix,
            time_slices: Vec::new(),
        }],
        depots: vec![Depot {
            name: "depot".to_owned(),
            location: 0,
            time_window: Some(TimeWindow::new(depot[4], depot[5])),
            service_duration: 0.0,
        }],
        vehicle_types: vec![VehicleType {
            count: vehicles,
            capacity: vec![capacity],
            ..VehicleType::default()
        }],
        clients,
        ..VrpProblem::default()
    };
    Ok(Instance {
        name,
        problem,
        coordinates,
    })
}
