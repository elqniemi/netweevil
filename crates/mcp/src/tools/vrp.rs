//! `solve_vrp`: the vehicle routing endpoint, when this build has it.
//!
//! The tool is offered only when the REST router has `POST /v1/vrp`. It
//! passes the problem through and returns a short summary; the full solution
//! goes to a result file.

use serde_json::{Value, json};

use crate::input::{object_schema, text};
use crate::output::{out_schema, round};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

pub(crate) const VRP_ROUTE: &str = "/v1/vrp";

pub(crate) fn tool() -> Tool {
    Tool {
        name: "solve_vrp",
        title: "Solve a vehicle routing problem",
        description: "Plans routes for a fleet: assigns jobs (deliveries, pickups, shipments) \
                      to vehicles and orders them, with capacities, time windows, breaks and \
                      costs. `problem` is the request body of `POST /v1/vrp`; get its schema \
                      with `api_reference` (operation `POST /v1/vrp`) before the first call. \
                      Returns the number of vehicles used, the totals, the unassigned jobs and \
                      one row per route; the full solution is written to a result file. For one \
                      vehicle without capacities, `optimize_trip` is simpler.",
        input_schema: object_schema(
            &[],
            json!({
                "problem": {"type": "object", "description": "The body of `POST /v1/vrp`."},
                "problem_file": {"type": "string", "description": "Path of a JSON file with the body, instead of `problem`. Relative to the workspace root."}
            }),
        ),
        output_schema: out_schema(json!({
            "feasible": {"type": ["boolean", "null"]},
            "cost": {"type": ["number", "null"]},
            "vehicles_used": {"type": ["integer", "null"]},
            "unassigned_count": {"type": "integer"},
            "totals": {"type": "object"},
            "routes": {"type": "array", "items": {"type": "object"}},
            "unassigned": {"type": "array"}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: Some(VRP_ROUTE),
        run,
    }
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let problem = match text(&args, "problem_file") {
            Some(path) => {
                let path = crate::files::resolve_readable(&ctx.server.0, path)?;
                let text = std::fs::read_to_string(&path).map_err(|error| {
                    ToolError::new(format!("The problem file cannot be read: {error}"))
                })?;
                serde_json::from_str::<Value>(&text).map_err(|error| {
                    ToolError::new(format!("The problem file is not valid JSON: {error}"))
                })?
            }
            None if args["problem"].is_object() => args["problem"].clone(),
            None => {
                return Err(ToolError::new(
                    "Give `problem` (the request body) or `problem_file`.",
                ));
            }
        };
        let reply = ctx.api("POST", VRP_ROUTE, Some(&problem)).await.map_err(|error| {
            ToolError::new(format!(
                "{} Call `api_reference` with operation `POST /v1/vrp` to see the request schema.",
                error.message
            ))
        })?;
        // The solution may be at the top level or under `result`.
        let solution = if reply["result"].is_object() {
            &reply["result"]
        } else {
            &reply
        };
        let solution = if solution["solution"].is_object() {
            &solution["solution"]
        } else {
            solution
        };
        let routes = solution["routes"].as_array().cloned().unwrap_or_default();
        let unassigned = solution["unassigned"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let rows = routes
            .iter()
            .enumerate()
            .map(|(index, route)| {
                let mut row = json!({"route": index + 1});
                for key in [
                    "vehicle",
                    "vehicle_id",
                    "vehicle_type",
                    "distance",
                    "distance_m",
                    "duration",
                    "duration_s",
                    "cost",
                    "trips",
                ] {
                    if let Some(value) = route.get(key) {
                        row[key] = match value.as_f64() {
                            Some(number) if value.is_f64() => json!(round(number, 1)),
                            _ => value.clone(),
                        };
                    }
                }
                let stops = route["visits"]
                    .as_array()
                    .or_else(|| route["stops"].as_array())
                    .map(Vec::len);
                if let Some(stops) = stops {
                    row["visit_count"] = json!(stops);
                }
                row
            })
            .collect::<Vec<_>>();
        let vehicles = solution["summary"]["vehicles_used"]
            .as_u64()
            .or(Some(routes.len() as u64));
        let mut out = json!({
            "feasible": solution["feasible"],
            "cost": solution["cost"],
            "vehicles_used": vehicles,
            "unassigned_count": unassigned.len(),
            "routes": rows,
        });
        if solution["summary"].is_object() {
            out["totals"] = solution["summary"].clone();
        }
        if !unassigned.is_empty() {
            out["unassigned"] = Value::Array(unassigned.iter().take(20).cloned().collect());
        }
        out["summary"] = json!(format!(
            "{} route(s), {} unassigned job(s){}{}.",
            routes.len(),
            unassigned.len(),
            solution["cost"]
                .as_f64()
                .map(|cost| format!(", cost {}", round(cost, 1)))
                .unwrap_or_default(),
            match solution["feasible"].as_bool() {
                Some(false) => ". Not every required job is served",
                _ => "",
            }
        ));
        let link = ctx
            .server
            .0
            .results
            .write(ctx.tool_name, false, &reply, "Full VRP solution");
        Ok(ToolOutput::new(out).with_link(link))
    })
}
