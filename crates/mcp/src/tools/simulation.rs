//! `start_simulation` and `simulation_status`: agent-based traffic
//! simulation runs. A run lives in memory in the server process.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::input::{flag, integer, object_schema, text};
use crate::output::{out_schema, round};
use crate::tools::jobs::MAX_WAIT_S;
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

fn status_properties() -> Value {
    json!({
        "simulation_id": {"type": "string"},
        "state": {"type": "string", "description": "One of pending, dispatching, running, paused, completed, cancelled, failed."},
        "sim_time_s": {"type": ["number", "null"]},
        "duration_s": {"type": ["number", "null"]},
        "agents": {"type": "object", "description": "Counts: total, active, arrived, pending, failed."},
        "fleets": {"type": "array", "items": {"type": "object"}},
        "result": {"type": "object", "description": "Run totals, after the run completes."},
        "busiest_edges": {"type": "array", "items": {"type": "object"}},
        "simulations": {"type": "array", "items": {"type": "object"}},
        "error": {"type": "string"}
    })
}

pub(crate) fn start_tool() -> Tool {
    Tool {
        name: "start_simulation",
        title: "Start a traffic simulation",
        description: "Starts an agent-based traffic simulation of the loaded dataset in the \
                      background and returns its `simulation_id`. `scenario` has `scenario` \
                      (id, seed), `time` (`duration_s`, `tick_s`), `fleets` (each with \
                      `fleet_id`, `profile_id` of a loaded profile, `agent_count`, `demand` \
                      with `origins` and `destinations`, `departures`) and optional `zones`. \
                      Read the full schema with `api_reference` (operation \
                      `POST /v1/simulation`) before the first call. The run uses memory and \
                      CPU in the server but stores nothing. Follow it with \
                      `simulation_status`.",
        input_schema: object_schema(
            &[],
            json!({
                "scenario": {"type": "object", "description": "The simulation scenario."},
                "scenario_file": {"type": "string", "description": "Path of a JSON or YAML scenario file, instead of `scenario`. Relative to the workspace root."},
                "wait_seconds": {"type": "integer", "minimum": 0, "maximum": MAX_WAIT_S, "description": "Wait up to this many seconds for the run to complete. Default 0: return at once."}
            }),
        ),
        output_schema: out_schema(status_properties()),
        access: Access::Compute,
        idempotent: false,
        requires_route: None,
        run: start,
    }
}

fn start(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let scenario = match (text(&args, "scenario_file"), args.get("scenario")) {
            (Some(_), Some(scenario)) if !scenario.is_null() => {
                return Err(ToolError::new(
                    "Give `scenario` or `scenario_file`, not both.",
                ));
            }
            (Some(path), _) => {
                let path = crate::files::resolve_readable(&ctx.server.0, path)?;
                let content = std::fs::read_to_string(&path).map_err(|error| {
                    ToolError::new(format!("The scenario file cannot be read: {error}"))
                })?;
                // YAML is a superset of JSON, so one parser reads both.
                serde_yaml::from_str::<Value>(&content).map_err(|error| {
                    ToolError::new(format!(
                        "The scenario file is not valid JSON or YAML: {error}"
                    ))
                })?
            }
            (None, Some(scenario)) if scenario.is_object() => scenario.clone(),
            _ => {
                return Err(ToolError::new(
                    "Give `scenario` (an object) or `scenario_file`.",
                ));
            }
        };
        // Accept the bare scenario and the `{scenario: ...}` request body.
        let body = if scenario.get("fleets").is_some() {
            json!({"scenario": scenario})
        } else {
            scenario
        };
        let reply = ctx.api("POST", "/v1/simulation", Some(&body)).await.map_err(|error| {
            ToolError::new(format!(
                "{} Call `api_reference` with operation `POST /v1/simulation` for the scenario schema.",
                error.message
            ))
        })?;
        let id = reply["simulation_id"].as_str().unwrap_or("").to_string();
        let wait = integer(&args, "wait_seconds").unwrap_or(0);
        let info = follow(ctx, &id, wait).await?;
        let mut out = describe(&info);
        if !is_final(&info) {
            out["hint"] = json!(format!(
                "The run continues in the background. Call `simulation_status` with \
                 simulation_id `{id}` (and `wait_seconds`) to follow it."
            ));
        }
        Ok(ToolOutput::new(out))
    })
}

pub(crate) fn status_tool() -> Tool {
    Tool {
        name: "simulation_status",
        title: "Status and result of a simulation",
        description: "Reports a simulation: state, simulated time, agent counts per fleet and, \
                      after completion, the run totals (arrived, unfinished, reroutes). Without \
                      `simulation_id` it lists the simulations of this server process. \
                      `wait_seconds` waits for completion with progress. `include_congestion` \
                      adds the busiest road edges and writes the edge usage of the whole run \
                      to a GeoJSON file. `cancel` stops a run that is active; its data stays \
                      until the server stops.",
        input_schema: object_schema(
            &[],
            json!({
                "simulation_id": {"type": "string", "description": "Leave it out to list the simulations."},
                "wait_seconds": {"type": "integer", "minimum": 0, "maximum": MAX_WAIT_S, "description": "Wait up to this many seconds for the run to complete. Default 0."},
                "include_congestion": {"type": "boolean", "description": "Completed runs only. Default false."},
                "cancel": {"type": "boolean", "description": "Stop the run. Default false."}
            }),
        ),
        output_schema: out_schema(status_properties()),
        access: Access::Compute,
        idempotent: true,
        requires_route: None,
        run: status,
    }
}

fn status(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let Some(id) = text(&args, "simulation_id") else {
            let list = ctx.api("GET", "/v1/simulation", None).await?;
            let rows = list
                .as_array()
                .map(|runs| {
                    runs.iter()
                        .map(|run| {
                            json!({
                                "simulation_id": run["simulation_id"],
                                "scenario_id": run["scenario_id"],
                                "created_at": run["created_at"],
                                "state": run["status"]["state"],
                                "agents_total": run["status"]["agents_total"],
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            return Ok(ToolOutput::new(json!({
                "summary": format!("{} simulation(s) in this server process.", rows.len()),
                "simulations": rows,
            })));
        };
        let path = format!("/v1/simulation/{id}");
        if flag(&args, "cancel") {
            ctx.api(
                "POST",
                &format!("{path}/control"),
                Some(&json!({"command": "cancel"})),
            )
            .await?;
        }
        let info = follow(ctx, id, integer(&args, "wait_seconds").unwrap_or(0)).await?;
        let mut out = describe(&info);
        let mut link = None;
        if flag(&args, "include_congestion") {
            if info["summary"].is_object() {
                let edges = ctx
                    .api("GET", &format!("{path}/edges?mode=summary"), None)
                    .await?;
                let mut features = edges["features"].as_array().cloned().unwrap_or_default();
                let key = ["traversals", "traversal_count", "count"]
                    .into_iter()
                    .find(|key| {
                        features
                            .first()
                            .is_some_and(|feature| feature["properties"][*key].is_number())
                    })
                    .unwrap_or("traversals");
                features.sort_by(|a, b| {
                    let (a, b) = (
                        a["properties"][key].as_f64().unwrap_or(0.0),
                        b["properties"][key].as_f64().unwrap_or(0.0),
                    );
                    b.total_cmp(&a)
                });
                out["busiest_edges"] = Value::Array(
                    features
                        .iter()
                        .take(10)
                        .map(|feature| {
                            let properties = &feature["properties"];
                            let mut row = json!({});
                            for key in [
                                "edge_id",
                                "name",
                                "road_class",
                                "length_m",
                                "traversals",
                                "congestion_share",
                            ] {
                                match &properties[key] {
                                    Value::Null => {}
                                    value if value.is_f64() => {
                                        row[key] = json!(round(value.as_f64().unwrap_or(0.0), 2));
                                    }
                                    value => row[key] = value.clone(),
                                }
                            }
                            row
                        })
                        .collect(),
                );
                link = ctx.server.0.results.write(
                    ctx.tool_name,
                    true,
                    &edges,
                    &format!("Edge usage of simulation {id} ({} edges)", features.len()),
                );
            } else {
                out["hint"] = json!("Congestion statistics are available after the run completes.");
            }
        }
        Ok(ToolOutput::new(out).with_link(link))
    })
}

fn is_final(info: &Value) -> bool {
    !matches!(
        info["status"]["state"].as_str(),
        Some("pending" | "dispatching" | "running" | "paused")
    )
}

/// Polls a simulation until it is final or `wait_s` passes.
async fn follow(ctx: &ToolContext, id: &str, wait_s: u64) -> Result<Value, ToolError> {
    let path = format!("/v1/simulation/{id}");
    let deadline = Instant::now() + Duration::from_secs(wait_s.min(MAX_WAIT_S));
    let mut delay = Duration::from_millis(100);
    let mut last = -1.0;
    loop {
        let info = ctx.api("GET", &path, None).await.map_err(|error| {
            ToolError::new(format!(
                "{} Simulations are kept only while the server process runs; call \
                 `simulation_status` without `simulation_id` to list them.",
                error.message
            ))
        })?;
        if is_final(&info) || Instant::now() >= deadline {
            return Ok(info);
        }
        let status = &info["status"];
        let (now, total) = (
            status["sim_time_s"].as_f64().unwrap_or(0.0),
            status["duration_s"].as_f64().unwrap_or(0.0),
        );
        if now > last {
            last = now;
            ctx.progress(
                (total > 0.0).then(|| now / total),
                &format!(
                    "simulated {now:.0} of {total:.0} s, {} active, {} arrived",
                    status["agents_active"], status["agents_arrived"]
                ),
            );
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(1));
    }
}

fn describe(info: &Value) -> Value {
    let status = &info["status"];
    let state = status["state"].as_str().unwrap_or("unknown");
    let id = info["simulation_id"].as_str().unwrap_or("?");
    let mut out = json!({
        "simulation_id": id,
        "state": state,
        "sim_time_s": status["sim_time_s"].as_f64().map(|value| round(value, 1)),
        "duration_s": status["duration_s"],
        "agents": {
            "total": status["agents_total"],
            "active": status["agents_active"],
            "arrived": status["agents_arrived"],
            "pending": status["agents_pending"],
            "failed": status["agents_failed"],
        },
        "fleets": status["fleets"].as_array().cloned().unwrap_or_default(),
    });
    let mut summary = format!(
        "Simulation {id} is {state}: {} of {} s simulated; agents: {} total, {} arrived, {} active, {} pending, {} failed.",
        status["sim_time_s"]
            .as_f64()
            .map_or("?".to_string(), |value| format!("{value:.0}")),
        status["duration_s"]
            .as_f64()
            .map_or("?".to_string(), |value| format!("{value:.0}")),
        status["agents_total"],
        status["agents_arrived"],
        status["agents_active"],
        status["agents_pending"],
        status["agents_failed"],
    );
    if let Some(error) = info["error"].as_str() {
        out["error"] = json!(error);
        summary.push_str(&format!(" Error: {error}"));
    }
    if info["summary"].is_object() {
        let mut result = info["summary"]["summary"].clone();
        if !result.is_object() {
            result = json!({});
        }
        result["fleets"] = info["summary"]["fleets"].clone();
        result["edge_usage_count"] = info["summary"]["edge_usage_count"].clone();
        if let Some(unfinished) = result["agents_unfinished"].as_u64() {
            summary.push_str(&format!(
                " Result: {unfinished} unfinished, {} reroutes, wall time {} ms.",
                result["total_reroutes"], result["wall_time_ms"]
            ));
        }
        out["result"] = result;
    }
    out["summary"] = json!(summary);
    out
}
