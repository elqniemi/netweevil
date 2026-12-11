//! Location-allocation on the routing engines.
//!
//! [`netweevil_facility`] solves facility location over cost layers it is
//! handed. This crate builds those layers from the networks: a
//! [`SitingRequest`] names demand (weighted points or the cells of an H3
//! layer), candidate sites (points, cells, the demand itself, or a grid or
//! cell cover of an area) and travel modes, each a street profile or a
//! transit feed. [`run`] resolves the points, builds one sparse cost layer
//! per mode within its travel-time cutoff, and hands them to the solver
//! with the request's mode combination, problem and scenarios unchanged.
//!
//! Street layers come from
//! [`PreparedRoutingEngine::sparse_cost_matrix`]: exact hierarchy costs,
//! pruned at the cutoff, with the candidates as the indexed side. Their
//! impedance may be time, the routing objective, or the money or
//! generalized cost of a cost model. Transit layers run one stop-level
//! search per candidate and add a straight-line access leg at the demand
//! end; see [`TravelMode`] for what that leaves out.
//!
//! The crate depends on the solver and on the street and transit engines,
//! and the API and CLI depend on it; a [`SitingHost`] gives it the engines
//! and stored layers of whoever runs the request.

mod interchange;
mod request;
mod resolve;
mod result;
mod street;
mod transit;

use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use netweevil_facility::{
    LocationAllocationRequest, MAX_MODES, ModeLayer, Scenario, Solution, solve,
};
use netweevil_h3::CellLayer;
use netweevil_query::PreparedRoutingEngine;
use netweevil_transit::TransitModeOptions;
use netweevil_transit_network::FeedSelection;

pub use interchange::*;
pub use netweevil_facility as facility;
pub use request::*;
pub use resolve::{Resolved, ResolvedPoint};
pub use result::*;
pub use transit::StopNetwork;

/// A street profile's engine.
#[derive(Clone)]
pub struct StreetEngine {
    pub profile_id: String,
    pub engine: Arc<PreparedRoutingEngine>,
}

/// What a request needs from the process that runs it.
pub trait SitingHost {
    /// The engine of a street profile; the default profile for `None`.
    fn street_engine(&self, profile_id: Option<&str>) -> Result<StreetEngine>;

    /// The timetable of the feeds of a transit mode.
    fn stop_network(
        &self,
        feeds: &FeedSelection,
        modes: &TransitModeOptions,
    ) -> Result<Arc<dyn StopNetwork>>;

    /// A stored H3 cell layer.
    fn cell_layer(&self, layer_id: &str) -> Result<CellLayer>;
}

fn milliseconds(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

fn sites_of(solution: &Solution, resolved: &Resolved) -> Vec<SiteLocation> {
    solution
        .chosen
        .iter()
        .map(|&candidate| {
            let point = &resolved.candidate_points[candidate as usize];
            SiteLocation {
                candidate,
                id: point.id.clone(),
                lon: point.lon,
                lat: point.lat,
            }
        })
        .collect()
}

/// Builds the cost layers of `request` and solves it.
pub fn run(host: &dyn SitingHost, request: &SitingRequest) -> Result<SitingOutcome> {
    let started = Instant::now();
    ensure!(
        !request.modes.is_empty(),
        "at least one travel mode is needed"
    );
    ensure!(
        request.modes.len() <= MAX_MODES,
        "at most {MAX_MODES} travel modes are supported"
    );
    for (index, mode) in request.modes.iter().enumerate() {
        ensure!(!mode.name().is_empty(), "travel mode {index} has no name");
        ensure!(
            !request.modes[..index]
                .iter()
                .any(|other| other.name() == mode.name()),
            "travel mode '{}' is listed twice",
            mode.name()
        );
    }
    for spec in &request.combine.modes {
        ensure!(
            request.modes.iter().any(|mode| mode.name() == spec.mode),
            "combine names the mode '{}', which is not among the travel modes",
            spec.mode
        );
    }
    let resolved = resolve::resolve(request, &|layer_id| host.cell_layer(layer_id))?;
    let resolve_ms = milliseconds(started);

    let layers_started = Instant::now();
    let mut reports = Vec::with_capacity(request.modes.len());
    let mut layers = Vec::with_capacity(request.modes.len());
    let mut warnings = Vec::new();
    for mode in &request.modes {
        let mode_started = Instant::now();
        let name = mode.name().to_string();
        let cutoff_s = mode
            .cutoff_s()
            .or_else(|| {
                request
                    .combine
                    .modes
                    .iter()
                    .find(|spec| spec.mode == name)
                    .and_then(|spec| spec.cutoff_s)
                    // The solver's cutoff is on the layer's impedance,
                    // which is a travel time only under `time`.
                    .filter(|_| mode.impedance() == Impedance::Time)
            })
            .unwrap_or(DEFAULT_CUTOFF_S);
        ensure!(
            cutoff_s.is_finite() && cutoff_s >= 0.0,
            "mode '{name}': the cutoff must be a non-negative number of seconds"
        );
        let mut report = ModeReport {
            name: name.clone(),
            impedance: mode.impedance(),
            cutoff_s,
            ..Default::default()
        };
        let costs = match mode {
            TravelMode::Street {
                profile_id,
                cost_model,
                max_distance_m,
                impedance,
                value_of_time_per_hour,
                ..
            } => {
                let street = host
                    .street_engine(profile_id.as_deref())
                    .with_context(|| format!("mode '{name}'"))?;
                report.network = "street".into();
                report.profile_id = Some(street.profile_id.clone());
                if cost_model
                    .as_ref()
                    .is_some_and(|model| model.has_layer_references())
                {
                    bail!(
                        "mode '{name}': the cost model names stored layers the host did not resolve"
                    );
                }
                street::street_layer(
                    &street.engine,
                    &resolved.demand_points,
                    &resolved.candidate_points,
                    request.direction,
                    &street::StreetMode {
                        cost_model: cost_model.as_ref(),
                        cutoff_s,
                        max_distance_m: *max_distance_m,
                        impedance: *impedance,
                        value_of_time_per_hour: *value_of_time_per_hour,
                        snap_max_distance_m: request.snap_max_distance_m,
                    },
                    &mut report,
                )
                .with_context(|| format!("mode '{name}'"))?
            }
            TravelMode::Transit {
                feed_id,
                feed_ids,
                feed_set,
                realtime,
                duplicates,
                edits,
                datetime,
                search_window_s,
                window,
                modes,
                impedance,
                fare,
                fares,
                value_of_time_per_hour,
                ..
            } => {
                let feeds = FeedSelection {
                    feed_id: feed_id.clone(),
                    feed_ids: feed_ids.clone(),
                    feed_set: feed_set.clone(),
                    realtime: *realtime,
                    duplicates: *duplicates,
                    edits: edits.clone(),
                };
                let network = host
                    .stop_network(&feeds, modes)
                    .with_context(|| format!("mode '{name}'"))?;
                report.network = "transit".into();
                report.feed_id.clone_from(feed_id);
                let costs = transit::transit_layer(
                    &*network,
                    &resolved.demand_points,
                    &resolved.candidate_points,
                    request.direction,
                    &transit::TransitMode {
                        datetime,
                        search_window_s: *search_window_s,
                        window: *window,
                        modes,
                        cutoff_s,
                        impedance: *impedance,
                        fare: *fare,
                        fares: fares.as_ref(),
                        value_of_time_per_hour: *value_of_time_per_hour,
                    },
                    &mut report,
                )
                .with_context(|| format!("mode '{name}'"))?;
                if let Some(network) = report.stop_network.take() {
                    report.feeds = network.feeds;
                    report.realtime = network.realtime;
                    warnings.extend(
                        network
                            .diagnostics
                            .into_iter()
                            .map(|text| format!("mode '{name}': {text}")),
                    );
                }
                costs
            }
        };
        report.build_ms = milliseconds(mode_started);
        reports.push(report);
        layers.push(ModeLayer { mode: name, costs });
    }
    let layers_ms = milliseconds(layers_started);

    for report in &reports {
        if report.pairs == 0 {
            warnings.push(format!(
                "mode '{}' connects no demand point to any candidate within {} s",
                report.name, report.cutoff_s
            ));
        }
    }
    let scenarios = request
        .scenarios
        .iter()
        .map(|scenario| {
            let weights = match (&scenario.weight_field, &scenario.weights) {
                (Some(_), Some(_)) => {
                    bail!("scenario '{}': give weight_field or weights, not both", scenario.name)
                }
                (Some(field), None) => Some(
                    resolved
                        .fields
                        .get(field)
                        .with_context(|| {
                            format!(
                                "scenario '{}': the demand has no weight field '{field}' (fields: {})",
                                scenario.name,
                                resolved.fields.keys().cloned().collect::<Vec<_>>().join(", ")
                            )
                        })?
                        .clone(),
                ),
                (None, weights) => weights.clone(),
            };
            Ok(Scenario {
                name: scenario.name.clone(),
                weights,
                problem: scenario.problem.clone(),
            })
        })
        .collect::<Result<Vec<_>>>()?;
    let mut options = request.options.clone();
    options.include_allocation = request.output.allocation && options.include_allocation;
    let solver_request = LocationAllocationRequest {
        demand: resolved.demand,
        candidates: resolved.candidates,
        layers,
        combine: request.combine.clone(),
        problem: request.problem.clone(),
        scenarios,
        options,
    };
    let solved = solve(&solver_request)?;
    let resolved = Resolved {
        demand: solver_request.demand,
        candidates: solver_request.candidates,
        ..resolved
    };

    let limit = request.output.max_allocation_rows;
    let mut trim = |label: &str, solution: &mut Solution| {
        if solution.allocation.len() > limit {
            warnings.push(format!(
                "{label}: the allocation has {} rows, more than output.max_allocation_rows ({limit}); it was left out",
                solution.allocation.len()
            ));
            solution.allocation = Vec::new();
        }
    };
    let mut solution = solved.solution;
    trim("solution", &mut solution);
    let scenario_results = solved
        .scenarios
        .into_iter()
        .map(|mut scenario| {
            trim(
                &format!("scenario '{}'", scenario.name),
                &mut scenario.solution,
            );
            ScenarioResult {
                sites: sites_of(&scenario.solution, &resolved),
                name: scenario.name,
                solution: scenario.solution,
            }
        })
        .collect();
    let result = SitingResult {
        analysis_id: request.analysis_id.clone(),
        direction: request.direction,
        demand_count: resolved.demand.len(),
        candidate_count: resolved.candidates.len(),
        mode_names: solved.modes,
        modes: reports,
        sites: sites_of(&solution, &resolved),
        solution,
        scenarios: scenario_results,
        demand: request.output.demand_points.then(|| {
            resolved
                .demand_points
                .iter()
                .map(|point| PointLocation {
                    id: point.id.clone(),
                    lon: point.lon,
                    lat: point.lat,
                })
                .collect()
        }),
        warnings,
        timings: Timings {
            resolve_ms,
            layers_ms,
            prepare_ms: solved.prepare_ms,
            solve_ms: solved.total_ms - solved.prepare_ms,
            total_ms: milliseconds(started),
        },
    };
    Ok(SitingOutcome { result, resolved })
}

#[cfg(test)]
mod tests;
