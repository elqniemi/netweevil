//! Vehicle routing over the loaded network: travel costs come from the
//! matrix analysis, the routes from the `netweevil-vrp` solver.

use anyhow::{Context, Result, bail};
use netweevil_api::InProcessResponse;
use netweevil_vrp::{Matrix, SolveOptions, VrpProblem, solve_with_progress, validate};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::OpError;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct VrpRequest {
    /// Places the problem's `location` indices refer to.
    #[serde(default)]
    locations: Vec<Location>,
    /// A `VrpProblem`. `profiles` may be left out when `locations` are
    /// given: one profile is then built from the network.
    problem: Value,
    #[serde(default)]
    options: Option<SolveOptions>,
    /// Routing profile of the travel costs; the default profile when absent.
    #[serde(default)]
    profile_id: Option<String>,
    #[serde(default = "default_snap")]
    snap_max_distance_m: f64,
}

/// A place; other keys (an id, a label) are the caller's own.
#[derive(Deserialize)]
struct Location {
    lon: f64,
    lat: f64,
}

fn default_snap() -> f64 {
    500.0
}

pub(crate) type ApiCall<'a> = dyn Fn(&str, &str, Vec<u8>) -> Result<InProcessResponse, String> + 'a;

pub(crate) fn solve(body: &[u8], api: &ApiCall<'_>) -> Result<Value, OpError> {
    let request: VrpRequest =
        serde_json::from_slice(body).map_err(|error| OpError::bad_request(error.to_string()))?;
    let mut problem = request.problem;
    let has_profiles = problem
        .get("profiles")
        .and_then(Value::as_array)
        .is_some_and(|profiles| !profiles.is_empty());
    let mut unreachable_pairs = 0_usize;
    if !has_profiles {
        if request.locations.is_empty() {
            return Err(OpError::bad_request(
                "give `locations` to take travel costs from the network, or `problem.profiles` with your own matrices",
            ));
        }
        let (distances, durations, unreachable) = network_matrices(
            &request.locations,
            request.profile_id.as_deref(),
            request.snap_max_distance_m,
            api,
        )?;
        unreachable_pairs = unreachable;
        let profile = json!({
            "name": request.profile_id.clone().unwrap_or_default(),
            "distances": distances,
            "durations": durations,
        });
        problem
            .as_object_mut()
            .ok_or_else(|| OpError::bad_request("`problem` must be an object"))?
            .insert("profiles".to_string(), json!([profile]));
    }
    let problem: VrpProblem = serde_json::from_value(problem)
        .map_err(|error| OpError::bad_request(format!("problem: {error}")))?;
    let options = request.options.unwrap_or_default();
    let solution = solve_with_progress(&problem, &options, |progress| {
        report_progress(progress.elapsed_s, progress.iterations, progress.best_cost);
        true
    })?;
    let violations: Vec<Value> = validate(&problem, &solution)
        .into_iter()
        .map(|violation| json!({"route": violation.route, "message": violation.message}))
        .collect();
    Ok(json!({
        "solution": solution,
        "violations": violations,
        "unreachable_pairs": unreachable_pairs,
    }))
}

fn report_progress(elapsed_s: f64, iterations: u64, best_cost: Option<f64>) {
    let line = json!({
        "job_id": "vrp",
        "stage": "Searching",
        "message": match best_cost {
            Some(cost) => format!("{iterations} iterations, best cost {cost:.0}"),
            None => format!("{iterations} iterations, no complete solution yet"),
        },
        "elapsed_s": elapsed_s,
        "percent": Value::Null,
    })
    .to_string();
    crate::host_progress(&line);
}

/// Distance (m) and duration (s) between every pair of locations. A pair
/// without a route is `-1`, which the solver reads as no connection.
fn network_matrices(
    locations: &[Location],
    profile_id: Option<&str>,
    snap_max_distance_m: f64,
    api: &ApiCall<'_>,
) -> Result<(Matrix, Matrix, usize), OpError> {
    let size = locations.len();
    let points: Vec<Value> = locations
        .iter()
        .enumerate()
        .map(|(index, location)| json!({"id": index.to_string(), "lon": location.lon, "lat": location.lat}))
        .collect();
    let side = json!({
        "points": points,
        "snap": {"max_distance_m": snap_max_distance_m},
        "returns": {"geometry": "none"},
    });
    let mut request = json!({"request": {"origins": side, "destinations": side}});
    if let Some(profile_id) = profile_id {
        request["profile_id"] = json!(profile_id);
    }
    let response = api("POST", "/v1/matrix", request.to_string().into_bytes())
        .map_err(OpError::bad_request)?;
    if response.status != 200 {
        return Err(OpError::upstream(response.status, &response.body));
    }
    let (distances, durations, unreachable) =
        parse_matrix(&response.body, size).map_err(OpError::from)?;
    Ok((distances, durations, unreachable))
}

fn parse_matrix(body: &[u8], size: usize) -> Result<(Matrix, Matrix, usize)> {
    #[derive(Deserialize)]
    struct Envelope {
        result: MatrixBody,
    }
    #[derive(Deserialize)]
    struct MatrixBody {
        cells: Vec<Cell>,
    }
    #[derive(Deserialize)]
    struct Cell {
        origin_id: String,
        destination_id: String,
        #[serde(default)]
        total_distance_m: Option<f64>,
        #[serde(default)]
        total_travel_time_s: Option<f64>,
    }
    let envelope: Envelope = serde_json::from_slice(body).context("reading the matrix result")?;
    let mut distances = vec![-1.0; size * size];
    let mut durations = vec![-1.0; size * size];
    for cell in envelope.result.cells {
        let from: usize = cell.origin_id.parse().context("matrix origin id")?;
        let to: usize = cell
            .destination_id
            .parse()
            .context("matrix destination id")?;
        if from >= size || to >= size {
            bail!("matrix cell {from},{to} is outside the {size} locations");
        }
        if let (Some(distance), Some(duration)) = (cell.total_distance_m, cell.total_travel_time_s)
        {
            distances[from * size + to] = distance;
            durations[from * size + to] = duration;
        }
    }
    for index in 0..size {
        distances[index * size + index] = 0.0;
        durations[index * size + index] = 0.0;
    }
    let unreachable = durations.iter().filter(|value| **value < 0.0).count();
    Ok((
        Matrix::new(size, distances),
        Matrix::new(size, durations),
        unreachable,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_cells_fill_row_major_and_mark_missing_pairs() {
        let body = json!({"result": {"cells": [
            {"origin_id": "0", "destination_id": "1", "total_distance_m": 1200, "total_travel_time_s": 90.5},
            {"origin_id": "1", "destination_id": "0", "total_distance_m": null, "total_travel_time_s": null},
        ]}})
        .to_string();
        let (distances, durations, unreachable) = parse_matrix(body.as_bytes(), 2).unwrap();
        assert_eq!(distances.values, vec![0.0, 1200.0, -1.0, 0.0]);
        assert_eq!(durations.values, vec![0.0, 90.5, -1.0, 0.0]);
        assert_eq!(unreachable, 1);
    }

    #[test]
    fn solves_with_caller_matrices_and_no_network() {
        let matrix = json!({"size": 3, "values": [0, 10, 20, 10, 0, 10, 20, 10, 0]});
        let request = json!({
            "problem": {
                "profiles": [{"distances": matrix, "durations": matrix}],
                "depots": [{"location": 0}],
                "vehicle_types": [{"count": 1}],
                "clients": [{"location": 1}, {"location": 2}],
            },
            "options": {"max_iterations": 200},
        })
        .to_string();
        let never = |_: &str, _: &str, _: Vec<u8>| -> Result<InProcessResponse, String> {
            Err("no network".to_string())
        };
        let reply = solve(request.as_bytes(), &never).unwrap_or_else(|_| panic!("solve failed"));
        assert_eq!(reply["solution"]["feasible"], json!(true));
        assert_eq!(reply["solution"]["routes"].as_array().unwrap().len(), 1);
        assert_eq!(reply["violations"], json!([]));
    }
}
