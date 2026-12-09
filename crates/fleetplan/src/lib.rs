//! Vehicle routing on the routing engines.
//!
//! [`netweevil_vrp`] solves routing problems over matrices it is handed.
//! This crate builds those matrices from the street network: a
//! [`VrpRequest`] names a fleet (depots, vehicle types, vehicles at
//! their positions), jobs and shipments on the map, and what a leg
//! costs. [`run`] resolves the positions, builds one set of matrices per
//! street profile and cost model with
//! [`PreparedRoutingEngine::cost_matrix`], solves, and joins the
//! solution with ids, positions, real distances and money into a
//! [`VrpResult`].
//!
//! The solver prices one matrix per profile. Here that matrix holds the
//! leg cost the objective asks for (travel time, distance, money, time
//! plus money, or the routing objective), and the durations matrix holds
//! travel time. Distances and money of the result are read from the
//! engine's own matrices along the chosen routes.
//!
//! [`run_vroom`] takes a VROOM problem instead and routes its profiles
//! the same way; [`run_instance`] solves a benchmark file that carries
//! its own distances. All three return a [`VrpOutcome`], which writes
//! the result as NetWeevil JSON, VROOM JSON, GeoJSON, a CSV of stops, a
//! CVRPLIB solution or an H3 cell layer.
//!
//! The API and the CLI depend on this crate; a [`PlanHost`] gives it the
//! engines and stored layers of whoever runs the request.

mod matrices;
mod request;
mod resolve;
mod result;

#[cfg(test)]
mod tests;

use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use netweevil_h3::CellLayer;
use netweevil_query::{CostModel, PreparedRoutingEngine, SnapOptions, parse_datetime};
use netweevil_vrp::io::vroom::{VroomInput, VroomLegs};
use netweevil_vrp::io::{Instance, PlanContext, ProfileLegs, build_plan};
use netweevil_vrp::{
    JobRef, Progress, SolveOptions, UnassignedReason, VrpProblem, VrpSolution, solve_with_progress,
};
use time::OffsetDateTime;

pub use netweevil_vrp as vrp;
pub use request::*;
pub use resolve::MAX_LAYER_JOBS;
pub use result::*;

/// Most positions of one request: the matrices have this many squared
/// cells, several times over.
pub const MAX_LOCATIONS: usize = 12_000;

/// A street profile's engine at an instant.
#[derive(Clone)]
pub struct StreetEngine {
    pub profile_id: String,
    pub engine: Arc<PreparedRoutingEngine>,
    /// What traffic the engine's travel times hold, when any.
    pub traffic: Option<String>,
}

/// What a request needs from the process that runs it.
pub trait PlanHost {
    /// The engine of a street profile; the default profile for `None`.
    /// With `at`, the engine whose travel times are those of traffic at
    /// that instant, when the host has traffic for the profile.
    fn street_engine(
        &self,
        profile_id: Option<&str>,
        at: Option<OffsetDateTime>,
    ) -> Result<StreetEngine>;

    /// A stored H3 cell layer.
    fn cell_layer(&self, layer_id: &str) -> Result<CellLayer>;
}

fn milliseconds(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

/// A solver problem with everything needed to report on its solution.
pub(crate) struct Prepared {
    pub(crate) problem: VrpProblem,
    pub(crate) points: Vec<(f64, f64)>,
    /// Real distances per solver profile; empty when the solver's own
    /// matrix is the distance.
    pub(crate) distances: Vec<Vec<f64>>,
    pub(crate) money: Vec<Option<Vec<f64>>>,
    pub(crate) vehicle_ids: Vec<Vec<String>>,
    pub(crate) vehicle_money: Vec<f64>,
    /// Engine and cost model per solver profile, for route geometry.
    pub(crate) engines: Vec<Option<(Arc<PreparedRoutingEngine>, Option<CostModel>)>>,
    pub(crate) client_cells: Vec<Option<(netweevil_h3::CellIndex, f64)>>,
    pub(crate) reports: Vec<MatrixReport>,
    pub(crate) warnings: Vec<String>,
    pub(crate) snap: SnapOptions,
}

fn snap_options(max_distance_m: Option<f64>) -> SnapOptions {
    let mut snap = SnapOptions::default();
    if let Some(distance) = max_distance_m {
        snap.max_distance_m = distance;
    }
    snap
}

/// Builds the matrices of `request`, solves it and reports the plan.
/// `on_progress` is called after every round of the search; returning
/// `false` stops it with the best plan so far.
pub fn run(
    host: &dyn PlanHost,
    request: &VrpRequest,
    on_progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<VrpOutcome> {
    let started = Instant::now();
    let departure = request
        .departure_time
        .as_deref()
        .map(parse_datetime)
        .transpose()
        .context("departure_time")?;
    ensure!(
        request.traffic_slices_s.is_empty() || departure.is_some(),
        "traffic_slices_s needs departure_time"
    );
    let resolved = resolve::resolve(request, &|layer_id| host.cell_layer(layer_id))?;
    ensure!(
        resolved.points.len() <= MAX_LOCATIONS,
        "{} distinct positions exceed the limit of {MAX_LOCATIONS}",
        resolved.points.len()
    );
    let resolve_ms = milliseconds(started);

    let matrices_started = Instant::now();
    let snap = snap_options(request.snap_max_distance_m);
    let built = matrices::build(host, request, &resolved, departure, &snap)?;
    let matrices_ms = milliseconds(matrices_started);

    let mut problem = resolved.problem;
    problem.profiles = built.profiles;
    // The start fee of a cost model is due once per vehicle used.
    let mut vehicle_money = Vec::with_capacity(problem.vehicle_types.len());
    for vehicle in &mut problem.vehicle_types {
        let fee = match vehicle.start_depot {
            Some(depot) => built.start_fees[vehicle.profile]
                .as_ref()
                .map_or(0.0, |fees| fees[problem.depots[depot].location]),
            None => resolved.routing[vehicle.profile]
                .cost_model
                .as_ref()
                .map_or(0.0, |model| model.start_fee),
        };
        vehicle_money.push(fee);
        vehicle.fixed_cost += match request.objective.minimize {
            Minimize::Money => fee,
            Minimize::Generalized => fee * built.seconds_per_money[vehicle.profile],
            _ => 0.0,
        };
    }
    let mut options = request.options.clone();
    if !resolved.initial_routes.is_empty() {
        options.initial_routes = resolved.initial_routes;
    }
    let prepared = Prepared {
        problem,
        points: resolved.points,
        distances: built.distances,
        money: built.money,
        vehicle_ids: resolved.vehicle_ids,
        vehicle_money,
        engines: built.engines,
        client_cells: resolved.client_cells,
        reports: built.reports,
        warnings: built.warnings,
        snap,
    };
    let mut outcome = finish(prepared, &options, &request.output, on_progress)?;
    outcome.result.analysis_id = request.analysis_id.clone();
    outcome.result.objective = ObjectiveReport::of(request.objective.minimize);
    outcome.result.departure_time = request.departure_time.clone();
    outcome.result.timings.resolve_ms = resolve_ms;
    outcome.result.timings.matrices_ms = matrices_ms;
    outcome.result.timings.total_ms = milliseconds(started);
    Ok(outcome)
}

/// Options of [`run_vroom`] that a VROOM problem has no member for.
#[derive(Debug, Clone, Default)]
pub struct VroomRun {
    pub options: SolveOptions,
    pub output: OutputOptions,
    pub departure_time: Option<String>,
    pub snap_max_distance_m: Option<f64>,
}

/// Solves a VROOM problem. A profile of the problem that has no custom
/// matrix is routed on the host's street profile of that name, or on the
/// default profile when the host has none of that name.
pub fn run_vroom(
    host: &dyn PlanHost,
    input: &VroomInput,
    run: &VroomRun,
    on_progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<VrpOutcome> {
    let started = Instant::now();
    let departure = run
        .departure_time
        .as_deref()
        .map(parse_datetime)
        .transpose()
        .context("departure_time")?;
    let snap = snap_options(run.snap_max_distance_m);
    let mut warnings = Vec::new();
    let mut reports = Vec::new();
    let mut routed: Vec<(String, Arc<PreparedRoutingEngine>)> = Vec::new();
    let matrices_started = Instant::now();
    let instance = input.instance(&mut |profile, points| {
        ensure!(
            points.len() <= MAX_LOCATIONS,
            "{} distinct positions exceed the limit of {MAX_LOCATIONS}",
            points.len()
        );
        let street = match host.street_engine(Some(profile), departure) {
            Ok(street) => street,
            Err(_) => {
                let street = host.street_engine(None, departure)?;
                warnings.push(format!(
                    "profile '{profile}' is not loaded; its vehicles are routed on '{}'",
                    street.profile_id
                ));
                street
            }
        };
        let matrix_started = Instant::now();
        let matrix = matrices::cost_matrix(&street.engine, points, &snap, None)?;
        reports.push(MatrixReport {
            profile_id: street.profile_id.clone(),
            cost_model: false,
            traffic: street.traffic.clone(),
            locations: points.len(),
            unreachable_locations: matrices::isolated(&matrix.time_s, points.len()),
            time_slices: 0,
            build_ms: milliseconds(matrix_started),
        });
        routed.push((profile.to_owned(), street.engine));
        Ok(VroomLegs {
            durations: matrix.time_s,
            distances: matrix.distance_m,
        })
    })?;
    let matrices_ms = milliseconds(matrices_started);
    warnings.extend(instance.warnings.iter().cloned());
    let engines = instance
        .routing_profiles
        .iter()
        .map(|name| {
            routed
                .iter()
                .find(|entry| entry.0 == *name)
                .map(|entry| (Arc::clone(&entry.1), None))
        })
        .collect();
    let profiles = instance.problem.profiles.len();
    let prepared = Prepared {
        problem: instance.problem,
        points: instance.coordinates,
        distances: instance.distances,
        money: vec![None; profiles],
        vehicle_ids: instance.vehicle_ids,
        vehicle_money: Vec::new(),
        engines,
        client_cells: Vec::new(),
        reports,
        warnings,
        snap,
    };
    let mut outcome = finish(prepared, &run.options, &run.output, on_progress)?;
    outcome.result.objective = ObjectiveReport {
        minimize: "vroom_costs".to_owned(),
        unit: "seconds of travel time unless the vehicles' costs say otherwise".to_owned(),
    };
    outcome.result.departure_time = run.departure_time.clone();
    outcome.result.timings.matrices_ms = matrices_ms;
    outcome.result.timings.total_ms = milliseconds(started);
    Ok(outcome)
}

/// Solves a benchmark instance that carries its own matrices. Positions
/// and distances are in the file's units.
pub fn run_instance(
    instance: &Instance,
    options: &SolveOptions,
    on_progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<VrpOutcome> {
    let started = Instant::now();
    let profiles = instance.problem.profiles.len();
    let prepared = Prepared {
        problem: instance.problem.clone(),
        points: instance.coordinates.clone(),
        distances: Vec::new(),
        money: vec![None; profiles],
        vehicle_ids: Vec::new(),
        vehicle_money: Vec::new(),
        engines: vec![None; profiles],
        client_cells: Vec::new(),
        reports: Vec::new(),
        warnings: Vec::new(),
        snap: SnapOptions::default(),
    };
    let mut outcome = finish(prepared, options, &OutputOptions::default(), on_progress)?;
    outcome.result.analysis_id = (!instance.name.is_empty()).then(|| instance.name.clone());
    outcome.result.objective = ObjectiveReport {
        minimize: "distance".to_owned(),
        unit: "the units of the instance".to_owned(),
    };
    outcome.result.timings.total_ms = milliseconds(started);
    Ok(outcome)
}

/// Whether nothing leads to or from a location under any profile.
fn unreachable(problem: &VrpProblem, location: usize) -> bool {
    problem.profiles.iter().all(|profile| {
        let size = profile.durations.size;
        let open = |value: f64| value.is_finite() && value >= 0.0;
        let out = (0..size).any(|to| to != location && open(profile.durations.get(location, to)));
        let back =
            (0..size).any(|from| from != location && open(profile.durations.get(from, location)));
        size > 1 && !(out && back)
    })
}

fn finish(
    prepared: Prepared,
    options: &SolveOptions,
    output: &OutputOptions,
    on_progress: &mut dyn FnMut(&Progress) -> bool,
) -> Result<VrpOutcome> {
    let solve_started = Instant::now();
    let mut solution: VrpSolution =
        solve_with_progress(&prepared.problem, options, |progress| on_progress(progress))?;
    let solve_ms = milliseconds(solve_started);
    for entry in &mut solution.unassigned {
        let location = match entry.job {
            JobRef::Client(index) => prepared.problem.clients[index].location,
            JobRef::Shipment(index) => {
                let shipment = &prepared.problem.shipments[index];
                if unreachable(&prepared.problem, shipment.delivery.location) {
                    shipment.delivery.location
                } else {
                    shipment.pickup.location
                }
            }
        };
        if matches!(
            entry.reason,
            UnassignedReason::Capacity | UnassignedReason::Time | UnassignedReason::Distance
        ) && unreachable(&prepared.problem, location)
        {
            entry.reason = UnassignedReason::Unreachable;
        }
    }
    let legs: Vec<ProfileLegs> = (0..prepared.problem.profiles.len())
        .map(|profile| ProfileLegs {
            distance: prepared.distances.get(profile).map(Vec::as_slice),
            money: prepared
                .money
                .get(profile)
                .and_then(|money| money.as_deref()),
        })
        .collect();
    let mut plan = build_plan(
        &prepared.problem,
        &solution,
        &PlanContext {
            coordinates: &prepared.points,
            legs: &legs,
            vehicle_ids: &prepared.vehicle_ids,
            vehicle_money: &prepared.vehicle_money,
        },
    );
    let mut warnings = prepared.warnings;
    let geometry_started = Instant::now();
    if output.geometry {
        matrices::add_geometry(
            &mut plan,
            &prepared.problem,
            &prepared.engines,
            &prepared.snap,
            output.max_geometry_legs,
            &mut warnings,
        );
    }
    let geometry_ms = if output.geometry {
        milliseconds(geometry_started)
    } else {
        0.0
    };
    let unreachable_jobs = plan
        .unassigned
        .iter()
        .filter(|entry| entry.reason == UnassignedReason::Unreachable)
        .count();
    if unreachable_jobs > 0 {
        warnings.push(format!(
            "{unreachable_jobs} jobs have no way to or from their position: too far from the network of the profile, or cut off from the depots"
        ));
    }
    let result = VrpResult {
        analysis_id: None,
        objective: ObjectiveReport::default(),
        departure_time: None,
        locations: prepared.points.len(),
        jobs: prepared.problem.clients.len(),
        shipments: prepared.problem.shipments.len(),
        vehicles: prepared
            .problem
            .vehicle_types
            .iter()
            .map(|vehicle| vehicle.count)
            .sum(),
        plan,
        matrices: prepared.reports,
        warnings,
        timings: Timings {
            resolve_ms: 0.0,
            matrices_ms: 0.0,
            solve_ms,
            geometry_ms,
            total_ms: 0.0,
        },
    };
    Ok(VrpOutcome {
        result,
        problem: prepared.problem,
        solution,
        coordinates: prepared.points,
        client_cells: prepared.client_cells,
    })
}
