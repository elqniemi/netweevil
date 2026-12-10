//! Simulation endpoints: create/run simulations in the background, stream
//! status + agent-position frames + edge congestion while running, accept
//! mid-run control commands, and serve full results for playback.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use axum::Json;
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::HeaderValue;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use netweevil_core::TopologyBundle;
use netweevil_query::PreparedRoutingEngine;
use netweevil_simulate::interchange::{
    CoordSystem, LinkCount, Utm, link_counts_from_trajectories, link_counts_to_csv,
    matsim_network_xml, matsim_plans_xml, sumo_edge_data_xml, sumo_edges_xml, sumo_fcd_xml,
    sumo_nodes_xml, sumo_routes_xml, sumo_trips_xml, trajectories_to_csv, trips_from_trajectories,
    trips_to_csv, write_matsim_events,
};
use netweevil_simulate::{
    Frame, SimNetwork, SimulationCommand, SimulationHandle, SimulationResult, SimulationRun,
    SimulationRunner, SimulationScenario, SimulationStatus, build_link_graph, compare_counts,
    compare_results, edge_bins_to_geojson, edge_usage_to_geojson, frames_to_temporal_geojson,
    network_bounds_bbox, traffic_source_from_trajectories, trajectory_to_geojson,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tracing::{info, warn};

use crate::error::ApiError;
use crate::geojson::geojson_response;
use crate::state::ApiState;

pub(crate) struct SimulationEntry {
    pub(crate) simulation_id: String,
    pub(crate) scenario_id: String,
    pub(crate) created_at: String,
    pub(crate) handle: SimulationHandle,
    pub(crate) topology: Arc<TopologyBundle>,
    pub(crate) result: Arc<OnceLock<Result<Arc<SimulationResult>, String>>>,
    /// The run itself, when the caller advances it (`simulation_session`).
    /// Removing the entry frees it.
    pub(crate) run: Mutex<Option<SimulationRun>>,
}

#[derive(Default)]
pub(crate) struct SimulationRegistry {
    counter: AtomicU64,
    entries: Mutex<BTreeMap<String, Arc<SimulationEntry>>>,
}

impl SimulationRegistry {
    pub(crate) fn insert(&self, entry: Arc<SimulationEntry>) {
        self.entries
            .lock()
            .expect("simulation registry lock poisoned")
            .insert(entry.simulation_id.clone(), entry);
    }

    fn get(&self, simulation_id: &str) -> Option<Arc<SimulationEntry>> {
        self.entries
            .lock()
            .expect("simulation registry lock poisoned")
            .get(simulation_id)
            .cloned()
    }

    fn remove(&self, simulation_id: &str) -> Option<Arc<SimulationEntry>> {
        self.entries
            .lock()
            .expect("simulation registry lock poisoned")
            .remove(simulation_id)
    }

    fn list(&self) -> Vec<Arc<SimulationEntry>> {
        self.entries
            .lock()
            .expect("simulation registry lock poisoned")
            .values()
            .cloned()
            .collect()
    }

    fn next_id(&self, scenario_id: &str) -> String {
        let number = self.counter.fetch_add(1, Ordering::Relaxed) + 1;
        format!("sim-{number:04}-{scenario_id}")
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct SimulationCreateRequest {
    pub(crate) scenario: SimulationScenario,
}

#[derive(Debug, Serialize)]
pub(crate) struct SimulationCreateResponse {
    pub(crate) simulation_id: String,
    pub(crate) status: SimulationStatus,
}

#[derive(Debug, Serialize)]
pub(crate) struct SimulationInfo {
    pub(crate) simulation_id: String,
    pub(crate) scenario_id: String,
    pub(crate) created_at: String,
    pub(crate) status: SimulationStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) summary: Option<Value>,
}

fn entry_info(entry: &SimulationEntry, include_summary: bool) -> SimulationInfo {
    let status = entry.handle.status();
    let (error, summary) = match entry.result.get() {
        Some(Ok(result)) => (
            None,
            include_summary.then(|| {
                let mut summary = json!({
                    "summary": result.summary,
                    "fleets": result.fleets,
                    "edge_usage_count": result.edge_usage.len(),
                    "trajectory_count": result
                        .trajectories
                        .as_ref()
                        .map(|trajectories| trajectories.len())
                        .unwrap_or(0),
                });
                // Results of the queue engine, when the run has them.
                if let Some(network) = &result.network {
                    summary["network"] = json!(network);
                }
                if let Some(emissions) = &result.emissions {
                    summary["emissions"] = json!(emissions);
                }
                if let Some(assignment) = &result.assignment {
                    summary["assignment"] = json!(assignment);
                }
                if let Some(intervals) = &result.link_intervals {
                    summary["link_interval_count"] = json!(intervals.intervals.len());
                }
                summary
            }),
        ),
        Some(Err(error)) => (Some(error.clone()), None),
        None => (None, None),
    };
    SimulationInfo {
        simulation_id: entry.simulation_id.clone(),
        scenario_id: entry.scenario_id.clone(),
        created_at: entry.created_at.clone(),
        status,
        error,
        summary,
    }
}

/// Checks the scenario and builds its runner, and the registry entry of
/// the simulation. The entry is not registered yet.
pub(crate) async fn prepare_simulation(
    state: &ApiState,
    payload: SimulationCreateRequest,
) -> Result<(SimulationRunner, SimulationEntry), ApiError> {
    let mut scenario = payload.scenario;
    scenario
        .validate()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let layers_dir = state.workspace.paths.cell_layers_dir.clone();
    let load_cells = move |layer_id: &str, column: &str| {
        netweevil_h3::CellLayer::load(&layers_dir, layer_id)?.weighted(column)
    };
    scenario
        .resolve_cell_layers(&load_cells)
        .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;

    let service = state.runtime()?;
    let mut profiles: BTreeMap<String, Arc<PreparedRoutingEngine>> = BTreeMap::new();
    for (profile_id, profile) in &service.profiles {
        profiles.insert(profile_id.clone(), Arc::clone(&profile.engine));
    }
    let topology = service.topology.clone();
    let entry_topology = topology.clone();
    let scenario_id = scenario.scenario.id.clone();
    let simulation_id = state.simulations.next_id(&scenario_id);

    info!(
        endpoint = "simulation",
        simulation_id = %simulation_id,
        scenario_id = %scenario_id,
        fleets = scenario.fleets.len(),
        "creating simulation"
    );

    // Building the runner compiles the simulation network (CPU bound).
    let runner =
        crate::rt::spawn_blocking(move || SimulationRunner::new(scenario, topology, profiles))
            .await
            .map_err(|error| ApiError::internal(format!("simulation build task failed: {error}")))?
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;

    let entry = SimulationEntry {
        simulation_id,
        scenario_id,
        created_at: netweevil_persist::manifest::now_rfc3339()
            .unwrap_or_else(|_| "unknown".to_string()),
        handle: runner.handle(),
        topology: entry_topology,
        result: Arc::new(OnceLock::new()),
        run: Mutex::new(None),
    };
    Ok((runner, entry))
}

pub(crate) async fn create_simulation(
    State(state): State<ApiState>,
    Json(payload): Json<SimulationCreateRequest>,
) -> Result<Json<SimulationCreateResponse>, ApiError> {
    let (runner, entry) = prepare_simulation(&state, payload).await?;
    let entry = Arc::new(entry);
    state.simulations.insert(entry.clone());

    let simulation_id = entry.simulation_id.clone();
    let result_slot = entry.result.clone();
    let task_id = simulation_id.clone();
    crate::rt::spawn_blocking(move || {
        let outcome = runner.run();
        match outcome {
            Ok(result) => {
                info!(simulation_id = %task_id, agents = result.summary.agents_total,
                    arrived = result.summary.agents_arrived,
                    wall_ms = result.summary.wall_time_ms, "simulation finished");
                let _ = result_slot.set(Ok(Arc::new(result)));
            }
            Err(error) => {
                warn!(simulation_id = %task_id, %error, "simulation failed");
                let _ = result_slot.set(Err(format!("{error:#}")));
            }
        }
    });

    Ok(Json(SimulationCreateResponse {
        simulation_id,
        status: entry.handle.status(),
    }))
}

pub(crate) async fn list_simulations(State(state): State<ApiState>) -> Json<Vec<SimulationInfo>> {
    let mut infos: Vec<SimulationInfo> = state
        .simulations
        .list()
        .iter()
        .map(|entry| entry_info(entry, false))
        .collect();
    infos.sort_by(|a, b| a.simulation_id.cmp(&b.simulation_id));
    Json(infos)
}

pub(crate) fn lookup(
    state: &ApiState,
    simulation_id: &str,
) -> Result<Arc<SimulationEntry>, ApiError> {
    state
        .simulations
        .get(simulation_id)
        .ok_or_else(|| ApiError::not_found(format!("unknown simulation '{simulation_id}'")))
}

pub(crate) async fn get_simulation(
    State(state): State<ApiState>,
    AxumPath(simulation_id): AxumPath<String>,
) -> Result<Json<SimulationInfo>, ApiError> {
    let entry = lookup(&state, &simulation_id)?;
    Ok(Json(entry_info(&entry, true)))
}

pub(crate) async fn delete_simulation(
    State(state): State<ApiState>,
    AxumPath(simulation_id): AxumPath<String>,
) -> Result<Json<Value>, ApiError> {
    let entry = lookup(&state, &simulation_id)?;
    entry.handle.send(SimulationCommand::Cancel);
    state.simulations.remove(&simulation_id);
    Ok(Json(
        json!({"simulation_id": simulation_id, "removed": true}),
    ))
}

pub(crate) async fn control_simulation(
    State(state): State<ApiState>,
    AxumPath(simulation_id): AxumPath<String>,
    Json(command): Json<SimulationCommand>,
) -> Result<Json<SimulationInfo>, ApiError> {
    let entry = lookup(&state, &simulation_id)?;
    if entry.handle.is_finished() && !matches!(command, SimulationCommand::Cancel) {
        return Err(ApiError::bad_request(format!(
            "simulation '{simulation_id}' has finished; commands are no longer accepted"
        )));
    }
    if let SimulationCommand::AddZone { zone } = &command
        && !zone.cells.is_empty()
    {
        zone.validate()
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    }
    if let SimulationCommand::Step { seconds } = &command
        && !(seconds.is_finite() && *seconds > 0.0)
    {
        return Err(ApiError::bad_request("seconds of a step must be positive"));
    }
    let mut command = command;
    if let SimulationCommand::SpawnFleet { fleet } = &mut command {
        let layers_dir = state.workspace.paths.cell_layers_dir.clone();
        fleet
            .resolve_cell_layers(&|layer_id, column| {
                netweevil_h3::CellLayer::load(&layers_dir, layer_id)?.weighted(column)
            })
            .map_err(|error| ApiError::bad_request(format!("{error:#}")))?;
    }
    info!(simulation_id = %simulation_id, command = ?command, "simulation control");
    entry.handle.send(command);
    // Give the engine a moment to apply on the next tick before reporting.
    #[cfg(not(target_family = "wasm"))]
    tokio::time::sleep(std::time::Duration::from_millis(30)).await;
    Ok(Json(entry_info(&entry, false)))
}

#[derive(Debug, Deserialize)]
pub(crate) struct FrameQuery {
    pub(crate) start_s: Option<f64>,
    pub(crate) end_s: Option<f64>,
    /// Cap agents per frame (deterministic stride subsample).
    pub(crate) max_agents: Option<usize>,
    /// "json" (columnar, default) or "geojson" (last frame only).
    pub(crate) format: Option<String>,
}

/// A frame as columns with coordinates, with at most `max_agents` agents.
pub(crate) fn frame_columns(
    frame: &Frame,
    network: &SimNetwork,
    fleet_ids: &[String],
    max_agents: usize,
) -> Value {
    let stride = frame.agent_id.len().div_ceil(max_agents.max(1)).max(1);
    let mut ids = Vec::new();
    let mut fleets = Vec::new();
    let mut lons = Vec::new();
    let mut lats = Vec::new();
    let mut speeds = Vec::new();
    let mut edges = Vec::new();
    for slot in (0..frame.agent_id.len()).step_by(stride) {
        let (lon, lat) = network.position_on_edge(frame.edge[slot], frame.fraction[slot] as f64);
        ids.push(frame.agent_id[slot]);
        fleets.push(
            fleet_ids
                .get(frame.fleet[slot] as usize)
                .cloned()
                .unwrap_or_else(|| frame.fleet[slot].to_string()),
        );
        lons.push((lon * 1e7).round() / 1e7);
        lats.push((lat * 1e7).round() / 1e7);
        speeds.push((frame.speed_mps[slot] * 10.0).round() / 10.0);
        edges.push(frame.edge[slot]);
    }
    json!({
        "t": frame.t,
        "active_total": frame.active_total,
        "agents": {
            "id": ids,
            "fleet": fleets,
            "lon": lons,
            "lat": lats,
            "speed_mps": speeds,
            "edge": edges,
        }
    })
}

pub(crate) async fn simulation_frames(
    State(state): State<ApiState>,
    AxumPath(simulation_id): AxumPath<String>,
    Query(query): Query<FrameQuery>,
) -> Result<Response, ApiError> {
    let entry = lookup(&state, &simulation_id)?;
    let network = entry
        .handle
        .network()
        .ok_or_else(|| ApiError::internal("simulation network unavailable"))?;
    let status = entry.handle.status();
    let start_s = query.start_s.unwrap_or(0.0);
    let end_s = query.end_s.unwrap_or(f64::MAX);
    let frames = entry.handle.frames_in_range(start_s, end_s);
    let fleet_ids: Vec<String> = status
        .fleets
        .iter()
        .map(|fleet| fleet.fleet_id.clone())
        .collect();
    let max_agents = query.max_agents.unwrap_or(usize::MAX).max(1);

    if query.format.as_deref() == Some("geojson") {
        let empty;
        let frame = match frames.last() {
            Some(frame) => frame.as_ref(),
            None => {
                empty = netweevil_simulate::Frame {
                    t: start_s,
                    active_total: 0,
                    agent_id: Vec::new(),
                    fleet: Vec::new(),
                    edge: Vec::new(),
                    fraction: Vec::new(),
                    speed_mps: Vec::new(),
                };
                &empty
            }
        };
        let geojson = netweevil_simulate::frame_to_geojson(frame, &network, &fleet_ids);
        return geojson_response(geojson);
    }

    let frame_payloads: Vec<Value> = frames
        .iter()
        .map(|frame| frame_columns(frame, &network, &fleet_ids, max_agents))
        .collect();

    let body = json!({
        "simulation_id": simulation_id,
        "state": status.state,
        "sim_time_s": status.sim_time_s,
        "frame_interval_s": status.frame_interval_s,
        "frames_available": status.frames_available,
        "frames": frame_payloads,
    });
    Ok(Json(body).into_response())
}

#[derive(Debug, Deserialize)]
pub(crate) struct EdgeStatsQuery {
    pub(crate) start_s: Option<f64>,
    pub(crate) end_s: Option<f64>,
    /// Skip edges quieter than this mean occupancy (PCU).
    pub(crate) min_occupancy: Option<f64>,
    /// "bins" (time window, default) or "summary" (whole run busy segments).
    pub(crate) mode: Option<String>,
    pub(crate) min_traversals: Option<u32>,
}

pub(crate) async fn simulation_edges(
    State(state): State<ApiState>,
    AxumPath(simulation_id): AxumPath<String>,
    Query(query): Query<EdgeStatsQuery>,
) -> Result<Response, ApiError> {
    let entry = lookup(&state, &simulation_id)?;
    let network = entry
        .handle
        .network()
        .ok_or_else(|| ApiError::internal("simulation network unavailable"))?;

    let geojson = if query.mode.as_deref() == Some("summary") {
        let result = match entry.result.get() {
            Some(Ok(result)) => result.clone(),
            Some(Err(error)) => return Err(ApiError::bad_request(error.clone())),
            None => {
                return Err(ApiError::bad_request(
                    "summary edge usage is available after the simulation completes; \
                     use mode=bins while running",
                ));
            }
        };
        edge_usage_to_geojson(
            &result.edge_usage,
            &network,
            query.min_traversals.unwrap_or(1),
        )
    } else {
        let bins = entry.handle.edge_bins_in_range(
            query.start_s.unwrap_or(0.0),
            query.end_s.unwrap_or(f64::MAX),
        );
        edge_bins_to_geojson(&bins, &network, query.min_occupancy.unwrap_or(0.0))
    };
    geojson_response(geojson)
}

#[derive(Debug, Deserialize)]
pub(crate) struct TemporalQuery {
    pub(crate) start_s: Option<f64>,
    pub(crate) end_s: Option<f64>,
    pub(crate) max_agents: Option<usize>,
    /// Reference instant for frame timestamps (ISO, default 2026-01-01T00:00:00).
    pub(crate) base_datetime: Option<String>,
}

pub(crate) async fn simulation_temporal(
    State(state): State<ApiState>,
    AxumPath(simulation_id): AxumPath<String>,
    Query(query): Query<TemporalQuery>,
) -> Result<Response, ApiError> {
    let entry = lookup(&state, &simulation_id)?;
    let network = entry
        .handle
        .network()
        .ok_or_else(|| ApiError::internal("simulation network unavailable"))?;
    let status = entry.handle.status();
    let fleet_ids: Vec<String> = status
        .fleets
        .iter()
        .map(|fleet| fleet.fleet_id.clone())
        .collect();
    let mut frames = entry.handle.frames_in_range(
        query.start_s.unwrap_or(0.0),
        query.end_s.unwrap_or(f64::MAX),
    );
    // Subsample agents per frame when requested.
    if let Some(max_agents) = query.max_agents {
        let max_agents = max_agents.max(1);
        frames = frames
            .iter()
            .map(|frame| {
                let stride = frame.agent_id.len().div_ceil(max_agents).max(1);
                if stride == 1 {
                    return frame.clone();
                }
                let keep: Vec<usize> = (0..frame.agent_id.len()).step_by(stride).collect();
                Arc::new(netweevil_simulate::Frame {
                    t: frame.t,
                    active_total: frame.active_total,
                    agent_id: keep.iter().map(|&slot| frame.agent_id[slot]).collect(),
                    fleet: keep.iter().map(|&slot| frame.fleet[slot]).collect(),
                    edge: keep.iter().map(|&slot| frame.edge[slot]).collect(),
                    fraction: keep.iter().map(|&slot| frame.fraction[slot]).collect(),
                    speed_mps: keep.iter().map(|&slot| frame.speed_mps[slot]).collect(),
                })
            })
            .collect();
    }
    let base = query
        .base_datetime
        .unwrap_or_else(|| "2026-01-01T00:00:00".to_string());
    let geojson = frames_to_temporal_geojson(&frames, &network, &fleet_ids, &base);
    geojson_response(geojson)
}

pub(crate) async fn simulation_agent(
    State(state): State<ApiState>,
    AxumPath((simulation_id, agent_id)): AxumPath<(String, u32)>,
) -> Result<Json<Value>, ApiError> {
    let entry = lookup(&state, &simulation_id)?;
    let network = entry
        .handle
        .network()
        .ok_or_else(|| ApiError::internal("simulation network unavailable"))?;
    let result = match entry.result.get() {
        Some(Ok(result)) => result.clone(),
        Some(Err(error)) => return Err(ApiError::bad_request(error.clone())),
        None => {
            return Err(ApiError::bad_request(
                "agent trajectories are available after the simulation completes",
            ));
        }
    };
    let trajectories = result.trajectories.as_ref().ok_or_else(|| {
        ApiError::bad_request("this simulation was run with store_trajectories=false")
    })?;
    let trajectory = trajectories
        .iter()
        .find(|trajectory| trajectory.agent_id == agent_id)
        .ok_or_else(|| ApiError::not_found(format!("unknown agent {agent_id}")))?;
    Ok(Json(trajectory_to_geojson(trajectory, &network)))
}

fn finished_result(entry: &SimulationEntry, what: &str) -> Result<Arc<SimulationResult>, ApiError> {
    match entry.result.get() {
        Some(Ok(result)) => Ok(result.clone()),
        Some(Err(error)) => Err(ApiError::bad_request(error.clone())),
        None => Err(ApiError::bad_request(format!(
            "{what} are available after the simulation completes"
        ))),
    }
}

fn text_response(content_type: &'static str, body: impl Into<axum::body::Body>) -> Response {
    (
        [(header::CONTENT_TYPE, HeaderValue::from_static(content_type))],
        body.into(),
    )
        .into_response()
}

#[derive(Debug, Deserialize)]
pub(crate) struct LinkResultsQuery {
    /// "geojson" (default) or "csv".
    pub(crate) format: Option<String>,
}

/// Link results of a queue run with `output.link_intervals`.
pub(crate) async fn simulation_links(
    State(state): State<ApiState>,
    AxumPath(simulation_id): AxumPath<String>,
    Query(query): Query<LinkResultsQuery>,
) -> Result<Response, ApiError> {
    let entry = lookup(&state, &simulation_id)?;
    let network = entry
        .handle
        .network()
        .ok_or_else(|| ApiError::internal("simulation network unavailable"))?;
    let result = finished_result(&entry, "link results")?;
    let intervals = result.link_intervals.as_ref().ok_or_else(|| {
        ApiError::bad_request(
            "this simulation has no link results; run with time.engine=queue and output.link_intervals=true",
        )
    })?;
    match query.format.as_deref().unwrap_or("geojson") {
        "csv" => Ok(text_response("text/csv; charset=utf-8", intervals.to_csv())),
        "geojson" => {
            let graph = build_link_graph(&network);
            geojson_response(intervals.to_geojson(&graph, &network))
        }
        other => Err(ApiError::bad_request(format!(
            "unknown format '{other}'; use geojson or csv"
        ))),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct ExportQuery {
    pub(crate) format: String,
    /// Coordinates of MATSim files: "utm" (default), "wgs84" or an EPSG code.
    pub(crate) crs: Option<String>,
    /// Interval of counts, edge data and traffic buckets, in seconds.
    pub(crate) interval_s: Option<f64>,
    /// IANA time zone of the traffic export.
    pub(crate) timezone: Option<String>,
}

/// A finished run in the format of another tool.
pub(crate) async fn simulation_export(
    State(state): State<ApiState>,
    AxumPath(simulation_id): AxumPath<String>,
    Query(query): Query<ExportQuery>,
) -> Result<Response, ApiError> {
    let entry = lookup(&state, &simulation_id)?;
    let network = entry
        .handle
        .network()
        .ok_or_else(|| ApiError::internal("simulation network unavailable"))?;
    let result = finished_result(&entry, "exports")?;
    let interval_s = query
        .interval_s
        .filter(|value| *value > 0.0)
        .unwrap_or(900.0);
    let crs = || -> Result<CoordSystem, ApiError> {
        let text = query.crs.as_deref().unwrap_or("utm");
        match text.to_ascii_lowercase().as_str() {
            "utm" => {
                let [min_lon, min_lat, max_lon, max_lat] = network_bounds_bbox(&network);
                Ok(CoordSystem::Utm(Utm::for_point(
                    (min_lon + max_lon) / 2.0,
                    (min_lat + max_lat) / 2.0,
                )))
            }
            "wgs84" => Ok(CoordSystem::Wgs84),
            _ => CoordSystem::from_epsg(text).ok_or_else(|| {
                ApiError::bad_request(format!(
                    "unknown crs '{text}'; use utm, wgs84 or the EPSG code of a UTM zone"
                ))
            }),
        }
    };
    let mode = result
        .fleets
        .first()
        .map(|fleet| fleet.mode.clone())
        .unwrap_or_else(|| "car".to_string());
    let format = query.format.clone();
    let topology = entry.topology.clone();
    let timezone = query.timezone.clone().unwrap_or_else(|| "UTC".to_string());
    let needs_crs = matches!(format.as_str(), "matsim-network" | "matsim-plans");
    let crs = if needs_crs { Some(crs()?) } else { None };

    // The exports walk every trajectory: keep them off the async threads.
    crate::rt::spawn_blocking(move || -> Result<Response, ApiError> {
        const XML: &str = "application/xml; charset=utf-8";
        const CSV: &str = "text/csv; charset=utf-8";
        let trajectories = || {
            result.trajectories.as_deref().ok_or_else(|| {
                ApiError::bad_request("this simulation was run with store_trajectories=false")
            })
        };
        Ok(match format.as_str() {
            "matsim-network" => text_response(
                XML,
                matsim_network_xml(&network, 0, &mode, crs.expect("crs resolved")),
            ),
            "matsim-plans" => text_response(
                XML,
                matsim_plans_xml(trajectories()?, &mode, crs.expect("crs resolved")),
            ),
            "matsim-events" => {
                let mut body = Vec::new();
                write_matsim_events(trajectories()?, &mode, &mut body)
                    .map_err(|error| ApiError::internal(format!("{error:#}")))?;
                text_response(XML, body)
            }
            "sumo-nodes" => text_response(XML, sumo_nodes_xml(&network, 0)),
            "sumo-edges" => text_response(XML, sumo_edges_xml(&network, 0)),
            "sumo-routes" => text_response(XML, sumo_routes_xml(trajectories()?)),
            "sumo-trips" => text_response(
                XML,
                sumo_trips_xml(&trips_from_trajectories(trajectories()?, false)),
            ),
            "sumo-edge-data" => text_response(
                XML,
                sumo_edge_data_xml(trajectories()?, &network, interval_s),
            ),
            "sumo-fcd" => text_response(
                XML,
                sumo_fcd_xml(result.frames.iter().map(|frame| frame.as_ref()), &network),
            ),
            "trajectories-csv" => text_response(CSV, trajectories_to_csv(trajectories()?)),
            "trips-csv" => text_response(
                CSV,
                trips_to_csv(&trips_from_trajectories(trajectories()?, true)),
            ),
            "counts-csv" => text_response(
                CSV,
                link_counts_to_csv(&link_counts_from_trajectories(trajectories()?, interval_s)),
            ),
            "traffic" => {
                let bucket_minutes = [5u16, 10, 15, 20, 30, 60]
                    .into_iter()
                    .find(|minutes| *minutes as f64 * 60.0 >= interval_s)
                    .unwrap_or(60);
                let export = traffic_source_from_trajectories(
                    trajectories()?,
                    &network,
                    &|edge| {
                        (
                            topology.edge_source_way_id(edge),
                            topology.edge_source_direction(edge),
                        )
                    },
                    &format!("simulation_{}", result.scenario.scenario.id),
                    &timezone,
                    bucket_minutes,
                    "assignments.csv",
                    1,
                );
                Json(json!(export)).into_response()
            }
            other => {
                return Err(ApiError::bad_request(format!(
                    "unknown format '{other}'; use matsim-network, matsim-plans, matsim-events, \
                     sumo-nodes, sumo-edges, sumo-routes, sumo-trips, sumo-edge-data, sumo-fcd, \
                     trajectories-csv, trips-csv, counts-csv or traffic"
                )));
            }
        })
    })
    .await
    .map_err(|error| ApiError::internal(format!("export task failed: {error}")))?
}

#[derive(Debug, Deserialize)]
pub(crate) struct CompareQuery {
    /// Edges with the largest change in traversals to list (default 200).
    pub(crate) edges: Option<usize>,
    /// "json" (default) or "geojson" for the listed edges.
    pub(crate) format: Option<String>,
}

/// Deltas of another finished simulation against this one as the base.
pub(crate) async fn simulation_compare(
    State(state): State<ApiState>,
    AxumPath((simulation_id, other_id)): AxumPath<(String, String)>,
    Query(query): Query<CompareQuery>,
) -> Result<Response, ApiError> {
    let base_entry = lookup(&state, &simulation_id)?;
    let other_entry = lookup(&state, &other_id)?;
    let base = finished_result(&base_entry, "comparisons")?;
    let other = finished_result(&other_entry, "comparisons")?;
    let comparison = compare_results(&base, &other, query.edges.unwrap_or(200).min(100_000));
    match query.format.as_deref().unwrap_or("json") {
        "json" => Ok(Json(comparison).into_response()),
        "geojson" => {
            let network = base_entry
                .handle
                .network()
                .ok_or_else(|| ApiError::internal("simulation network unavailable"))?;
            geojson_response(comparison.edges_to_geojson(&network))
        }
        other => Err(ApiError::bad_request(format!(
            "unknown format '{other}'; use json or geojson"
        ))),
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct CountsRequest {
    pub(crate) counts: Vec<LinkCount>,
}

/// Compares a finished run with observed link counts.
pub(crate) async fn simulation_counts(
    State(state): State<ApiState>,
    AxumPath(simulation_id): AxumPath<String>,
    Json(payload): Json<CountsRequest>,
) -> Result<Json<Value>, ApiError> {
    let entry = lookup(&state, &simulation_id)?;
    let result = finished_result(&entry, "count comparisons")?;
    if payload.counts.is_empty() {
        return Err(ApiError::bad_request("counts must not be empty"));
    }
    let trajectories = result.trajectories.as_deref().ok_or_else(|| {
        ApiError::bad_request("this simulation was run with store_trajectories=false")
    })?;
    let comparison = compare_counts(trajectories, &payload.counts, result.summary.simulated_s);
    Ok(Json(json!(comparison)))
}
