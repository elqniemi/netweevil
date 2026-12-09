//! Travel cost matrices of a request, one set per street profile and
//! cost model, and the paths of chosen routes.

use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use netweevil_profile::{ReturnConfig, ReturnGeometry};
use netweevil_query::{
    CostMatrix, CostMatrixRequest, CostModel, LabeledPoint, PreparedRoutingEngine, RouteRequest,
    SnapOptions,
};
use netweevil_vrp::io::{Plan, StopType};
use netweevil_vrp::{Matrix, Profile, TimeSlice, VrpProblem};
use rayon::prelude::*;
use time::OffsetDateTime;

use crate::request::{Minimize, VrpRequest};
use crate::resolve::Resolved;
use crate::result::MatrixReport;
use crate::{PlanHost, milliseconds};

pub(crate) struct Built {
    pub(crate) profiles: Vec<Profile>,
    pub(crate) distances: Vec<Vec<f64>>,
    pub(crate) money: Vec<Option<Vec<f64>>>,
    /// Start fee at each location, per profile with a cost model.
    pub(crate) start_fees: Vec<Option<Vec<f64>>>,
    /// Seconds one unit of money is worth under `generalized`.
    pub(crate) seconds_per_money: Vec<f64>,
    pub(crate) engines: Vec<Option<(Arc<PreparedRoutingEngine>, Option<CostModel>)>>,
    pub(crate) reports: Vec<MatrixReport>,
    pub(crate) warnings: Vec<String>,
}

fn labeled(points: &[(f64, f64)]) -> Vec<LabeledPoint> {
    points
        .iter()
        .map(|(lon, lat)| LabeledPoint {
            // Ids only key per-point snap constraints, which are not used.
            id: String::new(),
            lon: *lon,
            lat: *lat,
            z: None,
        })
        .collect()
}

/// All-pairs cost, time, distance and money between `points`.
pub(crate) fn cost_matrix(
    engine: &PreparedRoutingEngine,
    points: &[(f64, f64)],
    snap: &SnapOptions,
    cost_model: Option<&CostModel>,
) -> Result<CostMatrix> {
    let points = labeled(points);
    let matrix = engine.cost_matrix(&CostMatrixRequest {
        origins: &points,
        destinations: &points,
        snap: snap.clone(),
        cost_model,
    })?;
    ensure!(
        matrix.rows == points.len() && matrix.columns == points.len(),
        "the engine returned a {} x {} matrix for {} positions",
        matrix.rows,
        matrix.columns,
        points.len()
    );
    Ok(matrix)
}

/// Locations that no other location reaches or that reach no other.
pub(crate) fn isolated(time_s: &[f64], size: usize) -> usize {
    if size < 2 {
        return 0;
    }
    let mut reaches = vec![false; size];
    let mut reached = vec![false; size];
    for from in 0..size {
        let row = &time_s[from * size..(from + 1) * size];
        for (to, value) in row.iter().enumerate() {
            if from != to && value.is_finite() {
                reaches[from] = true;
                reached[to] = true;
            }
        }
    }
    (0..size)
        .filter(|location| !(reaches[*location] && reached[*location]))
        .count()
}

pub(crate) fn build(
    host: &dyn PlanHost,
    request: &VrpRequest,
    resolved: &Resolved,
    departure: Option<OffsetDateTime>,
    snap: &SnapOptions,
) -> Result<Built> {
    let size = resolved.points.len();
    let mut built = Built {
        profiles: Vec::new(),
        distances: Vec::new(),
        money: Vec::new(),
        start_fees: Vec::new(),
        seconds_per_money: Vec::new(),
        engines: Vec::new(),
        reports: Vec::new(),
        warnings: Vec::new(),
    };
    let mut slices = request.traffic_slices_s.clone();
    slices.sort_by(f64::total_cmp);
    slices.dedup();
    ensure!(
        slices
            .iter()
            .all(|offset| offset.is_finite() && *offset > 0.0),
        "traffic_slices_s must be positive numbers of seconds"
    );
    for key in &resolved.routing {
        let started = Instant::now();
        let street = host.street_engine(key.profile_id.as_deref(), departure)?;
        let what = format!("profile '{}'", street.profile_id);
        // Models that differ in `breakdown` alone share one engine.
        let model = key.cost_model.clone().map(|mut model| {
            model.breakdown = false;
            model
        });
        if model.as_ref().is_some_and(CostModel::has_layer_references) {
            bail!("{what}: the cost model names stored layers the host did not resolve");
        }
        let mut matrix = cost_matrix(&street.engine, &resolved.points, snap, model.as_ref())
            .with_context(|| what.clone())?;
        if request.objective.minimize != Minimize::Cost {
            // Only the `cost` objective reads the routing objective.
            matrix.cost = Vec::new();
        }
        // A leg's money includes the start fee of its origin; a route
        // pays it once, at its start.
        let start_fees = match &model {
            Some(model) => {
                let engine = street.engine.cost_model_engine(model)?;
                let resolved_model = engine
                    .cost_model()
                    .context("the cost engine carries no cost model")?;
                let fees: Vec<f64> = resolved
                    .points
                    .iter()
                    .map(|(lon, lat)| resolved_model.start_fee_at(*lon, *lat))
                    .collect();
                if let Some(money) = matrix.money.as_mut() {
                    money
                        .par_chunks_mut(size.max(1))
                        .zip(&fees)
                        .for_each(|(row, fee)| {
                            for value in row {
                                *value -= fee;
                            }
                        });
                }
                Some(fees)
            }
            None => None,
        };
        let seconds_per_money = match request.objective.minimize {
            Minimize::Generalized => {
                let value = request
                    .objective
                    .value_of_time_per_hour
                    .or(model
                        .as_ref()
                        .and_then(|model| model.value_of_time_per_hour))
                    .with_context(|| {
                        format!("{what}: a generalized objective needs value_of_time_per_hour")
                    })?;
                ensure!(
                    value.is_finite() && value > 0.0,
                    "value_of_time_per_hour must be positive"
                );
                3600.0 / value
            }
            _ => 0.0,
        };
        let money_of = |matrix: &CostMatrix| -> Result<Vec<f64>> {
            matrix
                .money
                .clone()
                .with_context(|| format!("{what}: the cost model reported no money"))
        };
        let leg_cost = match request.objective.minimize {
            Minimize::Time => matrix.time_s.clone(),
            Minimize::Distance => matrix.distance_m.clone(),
            Minimize::Cost => std::mem::take(&mut matrix.cost),
            Minimize::Money => money_of(&matrix)?,
            Minimize::Generalized => {
                let money = money_of(&matrix)?;
                matrix
                    .time_s
                    .par_iter()
                    .zip(&money)
                    .map(|(time, money)| time + money * seconds_per_money)
                    .collect()
            }
        };
        let mut time_slices = Vec::with_capacity(slices.len());
        let mut traffic = street.traffic.clone();
        if let Some(departure) = departure {
            for offset in &slices {
                let at = departure + time::Duration::seconds_f64(*offset);
                let later = host.street_engine(key.profile_id.as_deref(), Some(at))?;
                if Arc::ptr_eq(&later.engine, &street.engine) {
                    // Same traffic bucket: nothing changes at this instant.
                    continue;
                }
                let slice = cost_matrix(&later.engine, &resolved.points, snap, model.as_ref())
                    .with_context(|| format!("{what}, traffic slice at {offset} s"))?;
                time_slices.push(TimeSlice {
                    start: *offset,
                    duration_factor: None,
                    durations: Some(Matrix::new(size, slice.time_s)),
                });
                traffic = traffic.or(later.traffic);
            }
        }
        if departure.is_some() && street.traffic.is_none() && traffic.is_none() {
            let note = format!(
                "{what} has no traffic speeds: travel times are the profile's at any time of day"
            );
            if !built.warnings.contains(&note) {
                built.warnings.push(note);
            }
        }
        let unreachable_locations = isolated(&matrix.time_s, size);
        built.reports.push(MatrixReport {
            profile_id: street.profile_id.clone(),
            cost_model: model.is_some(),
            traffic,
            locations: size,
            unreachable_locations,
            time_slices: time_slices.len(),
            build_ms: milliseconds(started),
        });
        built.profiles.push(Profile {
            name: street.profile_id.clone(),
            distances: Matrix::new(size, leg_cost),
            durations: Matrix::new(size, std::mem::take(&mut matrix.time_s)),
            time_slices,
        });
        built.distances.push(std::mem::take(&mut matrix.distance_m));
        built.money.push(matrix.money.take());
        built.start_fees.push(start_fees);
        built.seconds_per_money.push(seconds_per_money);
        built.engines.push(Some((street.engine, model)));
    }
    Ok(built)
}

/// Routes every leg of every route again and stores the paths.
pub(crate) fn add_geometry(
    plan: &mut Plan,
    problem: &VrpProblem,
    engines: &[Option<(Arc<PreparedRoutingEngine>, Option<CostModel>)>],
    snap: &SnapOptions,
    max_legs: usize,
    warnings: &mut Vec<String>,
) {
    // Stops with a position, per route: breaks happen where the vehicle
    // stands and open ends have none.
    let waypoints: Vec<Vec<[f64; 2]>> = plan
        .routes
        .iter()
        .map(|route| {
            let mut points: Vec<[f64; 2]> = Vec::new();
            for stop in &route.stops {
                if stop.kind == StopType::Break {
                    continue;
                }
                if let Some(location) = stop.location
                    && points.last() != Some(&location)
                {
                    points.push(location);
                }
            }
            points
        })
        .collect();
    let legs: usize = waypoints
        .iter()
        .map(|points| points.len().saturating_sub(1))
        .sum();
    if legs > max_legs {
        warnings.push(format!(
            "the plan has {legs} legs, more than output.max_geometry_legs ({max_legs}); geometry was left out"
        ));
        return;
    }
    let mut tasks = Vec::with_capacity(legs);
    for (route, points) in waypoints.iter().enumerate() {
        for leg in 1..points.len() {
            tasks.push((route, points[leg - 1], points[leg]));
        }
    }
    let paths: Vec<Option<Vec<[f64; 2]>>> = tasks
        .par_iter()
        .map(|(route, from, to)| {
            let profile = problem.vehicle_types[plan.routes[*route].vehicle_type_index].profile;
            let (engine, model) = engines.get(profile)?.as_ref()?;
            let point = |at: &[f64; 2]| LabeledPoint {
                id: String::new(),
                lon: at[0],
                lat: at[1],
                z: None,
            };
            let mut request = RouteRequest {
                route_id: String::new(),
                origin: point(from),
                destination: point(to),
                snap: snap.clone(),
                connectivity: Default::default(),
                fallback: Default::default(),
                returns: ReturnConfig {
                    geometry: ReturnGeometry::Full,
                    ..ReturnConfig::default()
                },
                alternatives: Default::default(),
                temporal: Default::default(),
            };
            request.temporal.cost_model = model.clone();
            let result = engine.execute_route(&request).ok()?;
            let geometry = result.geometry?;
            (geometry.len() >= 2).then(|| geometry.iter().map(|at| [at[0], at[1]]).collect())
        })
        .collect();
    let mut missing = 0;
    let mut next = 0;
    for (route, points) in waypoints.iter().enumerate() {
        if points.len() < 2 {
            continue;
        }
        let mut line: Vec<[f64; 2]> = Vec::new();
        let mut routed = false;
        for leg in 1..points.len() {
            match &paths[next] {
                Some(path) => {
                    routed = true;
                    let skip = usize::from(line.last() == path.first());
                    line.extend_from_slice(&path[skip..]);
                }
                None => {
                    missing += 1;
                    if line.last() != Some(&points[leg - 1]) {
                        line.push(points[leg - 1]);
                    }
                    line.push(points[leg]);
                }
            }
            next += 1;
        }
        if routed {
            plan.routes[route].geometry = Some(line);
        }
    }
    if missing > 0 {
        warnings.push(format!(
            "{missing} legs could not be routed for geometry and are drawn as straight lines"
        ));
    }
}
