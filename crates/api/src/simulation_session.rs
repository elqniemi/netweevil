//! Simulations that the caller advances in slices, for a host without
//! threads. The browser module answers one call at a time, so a run that
//! went to its end inside `POST /v1/simulation` could not be paused. Here
//! the host starts the run, then asks for slice after slice and sends the
//! ordinary requests of `/v1/simulation/{simulation_id}` (control, edges,
//! the results, the removal) in between.
//!
//! The routes exist only in the in-process API. They are not part of the
//! HTTP API: a server runs its simulations on threads.

use std::sync::{Arc, Mutex};

use axum::extract::{Path as AxumPath, State};
use axum::routing::post;
use axum::{Json, Router};
use netweevil_simulate::{Advance, SimulationStatus, Slice};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::error::ApiError;
use crate::simulation::{
    Creation, SimulationCreateResponse, frame_columns, lookup, planned_response, prepare_planned,
    prepare_simulation,
};
use crate::state::ApiState;

pub(crate) fn router(state: ApiState) -> Router {
    Router::new()
        .route("/in-process/simulation", post(start_simulation))
        .route(
            "/in-process/simulation/{simulation_id}/advance",
            post(advance_simulation),
        )
        .with_state(state)
}

/// `POST /v1/simulation` without running the simulation.
async fn start_simulation(
    State(state): State<ApiState>,
    request: Creation,
) -> Result<Json<SimulationCreateResponse>, ApiError> {
    let payload = match request {
        Creation::Plain(payload) => payload,
        // One session for each scenario and seed. The caller advances them.
        Creation::Planned(request) => {
            let mut entries = Vec::new();
            for (runner, mut entry) in prepare_planned(&state, request).await? {
                entry.run = Mutex::new(Some(runner.start()));
                let entry = Arc::new(entry);
                state.simulations.insert(Arc::clone(&entry));
                entries.push(entry);
            }
            return planned_response(&entries).map(Json);
        }
    };
    let (runner, mut entry) = prepare_simulation(&state, payload).await?;
    entry.run = Mutex::new(Some(runner.start()));
    let response = SimulationCreateResponse {
        simulation_id: entry.simulation_id.clone(),
        status: entry.handle.status(),
        simulations: Vec::new(),
    };
    state.simulations.insert(Arc::new(entry));
    Ok(Json(response))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct AdvanceRequest {
    /// Wall time after which the slice ends.
    wall_ms: Option<u64>,
    /// Simulated time after which the slice ends.
    sim_s: Option<f64>,
    /// Recorded frames from this index on are returned.
    #[serde(default)]
    frames_from: usize,
    /// Also return the positions at the end of the slice. A paused run
    /// returns them in any case.
    #[serde(default)]
    now: bool,
    /// Agents per returned frame.
    max_agents: Option<usize>,
}

#[derive(Debug, Serialize)]
struct AdvanceResponse {
    status: SimulationStatus,
    /// The run is over; its results are at `/v1/simulation/{simulation_id}`.
    finished: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
    frames: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    now: Option<Value>,
}

async fn advance_simulation(
    State(state): State<ApiState>,
    AxumPath(simulation_id): AxumPath<String>,
    Json(request): Json<AdvanceRequest>,
) -> Result<Json<AdvanceResponse>, ApiError> {
    let entry = lookup(&state, &simulation_id)?;
    let (finished, paused) = {
        let mut slot = entry.run.lock().expect("simulation run lock poisoned");
        let outcome = match slot.as_mut() {
            Some(run) => run.advance(Slice {
                sim_s: request.sim_s,
                wall_ms: request.wall_ms,
            }),
            None if entry.result.get().is_some() => {
                return Err(ApiError::conflict(format!(
                    "simulation '{simulation_id}' has finished"
                )));
            }
            None => {
                return Err(ApiError::conflict(format!(
                    "simulation '{simulation_id}' runs by itself"
                )));
            }
        };
        match outcome {
            Advance::Finished(result) => {
                // The state of the run is no longer needed.
                *slot = None;
                let _ = entry
                    .result
                    .set(result.map(Arc::new).map_err(|error| format!("{error:#}")));
                (true, false)
            }
            Advance::Paused => (false, true),
            Advance::Running => (false, false),
        }
    };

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
    let max_agents = request.max_agents.unwrap_or(usize::MAX);
    let columns =
        |frame: &netweevil_simulate::Frame| frame_columns(frame, &network, &fleet_ids, max_agents);
    Ok(Json(AdvanceResponse {
        finished,
        error: entry
            .result
            .get()
            .and_then(|result| result.as_ref().err().cloned()),
        frames: entry
            .handle
            .frames_from(request.frames_from)
            .iter()
            .map(|frame| columns(frame))
            .collect(),
        now: (!finished && (request.now || paused))
            .then(|| entry.handle.current_frame())
            .flatten()
            .map(|frame| columns(&frame)),
        status,
    }))
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use axum::http::Request;
    use serde_json::json;
    use tower::ServiceExt;

    use super::*;

    async fn call(api: &Router, method: &str, path: &str, body: Value) -> (u16, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = api.clone().oneshot(request).await.unwrap();
        let status = response.status().as_u16();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    fn scenario(state: &ApiState) -> Value {
        let profile_id = state.runtime().unwrap().default_profile_id.clone();
        json!({"scenario": {
            "scenario": {"id": "session", "seed": 1},
            "time": {"duration_s": 600, "tick_s": 1, "stop_when_all_arrived": false},
            "fleets": [{
                "fleet_id": "cars", "profile_id": profile_id, "agent_count": 20,
                "departures": {"kind": "uniform", "start_s": 0, "end_s": 500},
            }],
            "output": {"frame_interval_s": 10, "edge_stats_interval_s": 60},
        }})
    }

    /// The ordinary endpoints serve a run between its slices, and its
    /// summary is the one of a run on a thread of its own.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_session_is_advanced_controlled_and_removed() {
        let state = crate::traffic::tests::state();
        let body = scenario(&state);
        let api = crate::router(state.clone(), None).merge(router(state));

        let (status, created) = call(&api, "POST", "/in-process/simulation", body.clone()).await;
        assert_eq!(status, 200, "{created}");
        assert_eq!(created["status"]["state"], "pending");
        let id = created["simulation_id"].as_str().unwrap();
        let path = format!("/v1/simulation/{id}");
        let advance = format!("/in-process/simulation/{id}/advance");
        let control = format!("{path}/control");

        let (status, slice) = call(&api, "POST", &advance, json!({"sim_s": 60, "now": true})).await;
        assert_eq!(status, 200, "{slice}");
        assert_eq!(slice["finished"], false);
        assert_eq!(slice["status"]["state"], "running");
        assert_eq!(slice["status"]["sim_time_s"], 60.0);
        assert_eq!(slice["now"]["t"], 60.0);
        let mut seen = slice["frames"].as_array().unwrap().len();
        assert!(seen > 0);

        for (command, time) in [
            (json!({"command": "pause"}), 60.0),
            (json!({"command": "step", "seconds": 5}), 65.0),
        ] {
            assert_eq!(call(&api, "POST", &control, command).await.0, 200);
            let request = json!({"frames_from": seen});
            let (_, slice) = call(&api, "POST", &advance, request).await;
            assert_eq!(slice["status"]["state"], "paused");
            assert_eq!(slice["status"]["sim_time_s"], time);
            assert_eq!(slice["now"]["t"], time, "a paused run has its positions");
            seen += slice["frames"].as_array().unwrap().len();
        }
        let (status, _) = call(
            &api,
            "POST",
            &control,
            json!({"command": "step", "seconds": 0}),
        )
        .await;
        assert_eq!(status, 400);

        call(&api, "POST", &control, json!({"command": "resume"})).await;
        let (_, last) = call(&api, "POST", &advance, json!({"frames_from": seen})).await;
        assert_eq!(last["finished"], true, "{last}");
        assert_eq!(last["status"]["state"], "completed");
        assert_eq!(last["frames"][0]["t"], 10.0 * seen as f64, "no frame twice");
        assert_eq!(call(&api, "POST", &advance, json!({})).await.0, 409);

        // The same scenario on a thread.
        let (status, created) = call(&api, "POST", "/v1/simulation", body).await;
        assert_eq!(status, 200, "{created}");
        let other = format!(
            "/v1/simulation/{}",
            created["simulation_id"].as_str().unwrap()
        );
        let threaded = loop {
            let (_, info) = call(&api, "GET", &other, Value::Null).await;
            if info["summary"].is_object() {
                break info;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        };
        let (_, info) = call(&api, "GET", &path, Value::Null).await;
        let summary = |info: &Value| {
            let mut summary = info["summary"].clone();
            summary["summary"]["wall_time_ms"] = Value::Null;
            summary
        };
        assert!(
            info["summary"]["summary"]["agents_arrived"]
                .as_u64()
                .unwrap()
                > 0,
            "{info}"
        );
        assert_eq!(summary(&info), summary(&threaded));

        assert!(call(&api, "DELETE", &path, Value::Null).await.0 < 300);
        assert_eq!(call(&api, "POST", &advance, json!({})).await.0, 404);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_plan_gives_a_session_for_each_scenario_and_seed() {
        let state = crate::traffic::tests::state();
        let body = json!({
            "simulation": scenario(&state)["scenario"], "seeds": 2,
            "plan": {"id": "p", "scenarios": [{"id": "more", "changes": [
                {"kind": "simulation", "demand_factor": 2}
            ]}]},
        });
        let api = crate::router(state.clone(), None).merge(router(state));
        let (status, created) = call(&api, "POST", "/in-process/simulation", body).await;
        assert_eq!(status, 200, "{created}");
        let runs = created["simulations"].as_array().unwrap();
        let names = runs
            .iter()
            .map(|run| format!("{} {}", run["scenario"], run["seed"]));
        assert_eq!(
            names.collect::<Vec<_>>(),
            [
                "\"baseline\" 1",
                "\"baseline\" 2",
                "\"more\" 1",
                "\"more\" 2"
            ]
        );
        for (run, agents) in runs.iter().zip([20, 20, 40, 40]) {
            let id = run["simulation_id"].as_str().unwrap();
            let advance = format!("/in-process/simulation/{id}/advance");
            let (_, slice) = call(&api, "POST", &advance, json!({})).await;
            assert_eq!(slice["finished"], true, "{slice}");
            let path = format!("/v1/simulation/{id}");
            let (_, info) = call(&api, "GET", &path, Value::Null).await;
            assert_eq!(info["summary"]["summary"]["agents_total"], agents);
            assert_eq!(info["planner"]["scenario"]["id"], run["scenario"]);
        }
    }

    /// The public router does not have the routes.
    #[tokio::test]
    async fn the_http_api_has_no_sessions() {
        let state = crate::traffic::tests::state();
        let body = scenario(&state);
        let api = crate::router(state, None);
        let (status, _) = call(&api, "POST", "/in-process/simulation", body).await;
        assert!(status == 404 || status == 405, "{status}");
    }
}
