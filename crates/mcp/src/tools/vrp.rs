//! `solve_vrp`: plan routes for a fleet with `POST /v1/vrp`.
//!
//! The tool takes a NetWeevil or a VROOM problem, solves it at once or as a
//! job, and returns one row per route. The full solution goes to a result
//! file. `job_status` gives the same output for a vehicle routing job.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::input::{detail_schema, flag, integer, is_detailed, number, object_schema, text};
use crate::output::{compact_line, distance_text, duration_text, fit_rows, out_schema, round};
use crate::tools::jobs::{MAX_WAIT_S, job_output, wait_for_job};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

pub(crate) const VRP_ROUTE: &str = "/v1/vrp";
/// The kind of the jobs that `POST /v1/vrp` starts.
pub(crate) const VRP_JOB_KIND: &str = "vrp";
/// Unassigned jobs listed inline.
const MAX_UNASSIGNED: usize = 50;

pub(crate) fn tool() -> Tool {
    Tool {
        name: "solve_vrp",
        title: "Plan routes for a fleet",
        description: "Vehicle routing: assigns jobs (deliveries, pickups) and shipments to \
                      vehicles and orders the stops, with capacities, time windows, shifts, \
                      breaks, skills, several depots and costs. Returns one row per route with \
                      its stops in order, the totals and the unassigned jobs with the reason. \
                      For one vehicle without capacities, `optimize_trip` is simpler.",
        input_schema: object_schema(
            &[],
            json!({
                "problem": {"type": "object", "description": "{fleet: {depots: [{id, lon, lat}], vehicle_types: [{type_id, depot, count, capacity: [n], shift: {earliest_s, latest_s}, profile_id, cost_model, max_duration_s, max_stops, breaks, skills, open_end}]}, jobs: [{id, lon, lat, delivery: [n], pickup: [n], service_s, time_windows: [{earliest_s, latest_s}], required, prize, skills}], shipments: [{id, pickup: {lon, lat}, delivery: {lon, lat}, amount: [n]}], objective: {minimize: time|distance|money|generalized|cost}, departure_time}. Capacities and amounts have one value per load dimension. Times are seconds from one zero. All fields: `api_reference` with schema `VrpRequest`. A VROOM problem also works."},
                "problem_file": {"type": "string", "description": "JSON file with the problem, instead of `problem`."},
                "time_limit_s": {"type": "number", "minimum": 0.1, "maximum": 3600, "description": "Search time. Default: a fixed number of iterations, which gives the same plan each time."},
                "wait_seconds": {"type": "integer", "minimum": 0, "maximum": MAX_WAIT_S, "description": "Run as a job and wait at most this long. Default: wait for the plan."},
                "include_geometry": {"type": "boolean", "description": "Write the routes and stops to a GeoJSON file."},
                "detail": detail_schema("the timetable and loads of each stop")
            }),
        ),
        output_schema: out_schema(json!({
            "feasible": {"type": "boolean", "description": "False when a required job is unassigned."},
            "cost": {"type": "number"},
            "cost_unit": {"type": "string"},
            "vehicles_used": {"type": "integer"},
            "vehicles_available": {"type": "integer"},
            "totals": {"type": "object", "properties": {"distance_m": {"type": "number"}, "duration_s": {"type": "number"}, "travel_time_s": {"type": "number"}, "service_s": {"type": "number"}, "waiting_s": {"type": "number"}, "makespan_s": {"type": "number"}, "money": {"type": "number"}}},
            "routes": {
                "type": "array",
                "items": {"type": "object", "required": ["vehicle", "stops", "distance_m", "duration_s"], "properties": {"vehicle": {"type": "string"}, "vehicle_type": {"type": "string"}, "stops": {"type": "array", "items": {"type": "string"}, "description": "Job ids in visit order."}, "distance_m": {"type": "number"}, "duration_s": {"type": "number"}, "start_s": {"type": "number"}, "end_s": {"type": "number"}, "trips": {"type": "integer"}, "delivery": {"type": "array", "items": {"type": "number"}}, "pickup": {"type": "array", "items": {"type": "number"}}, "money": {"type": "number"}, "timetable": {"type": "array", "items": {"type": "object"}}}}
            },
            "unassigned_count": {"type": "integer"},
            "unassigned": {"type": "array", "items": {"type": "object", "required": ["id", "type", "reason"], "properties": {"id": {"type": "string"}, "type": {"type": "string"}, "reason": {"type": "string"}}}},
            "job_id": {"type": "string", "description": "When the search is still running: follow it with `job_status`."},
            "state": {"type": "string"},
            "stop_reason": {"type": "string"},
            "iterations": {"type": "integer"}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: Some(VRP_ROUTE),
        run,
    }
}

/// The body of `POST /v1/vrp` for a problem in any accepted form: the
/// NetWeevil request, a VROOM problem, or a body that already wraps one.
fn envelope(problem: Value) -> Result<Map<String, Value>, ToolError> {
    let Value::Object(mut object) = problem else {
        return Err(ToolError::new("`problem` must be a JSON object."));
    };
    for key in ["store_layer", "replace_layer"] {
        if object.contains_key(key) {
            return Err(ToolError::new(format!(
                "`{key}` is not accepted by `solve_vrp`, which stores nothing. Use `call_api` \
                 with `POST {VRP_ROUTE}` on a server started with `--allow-write`."
            )));
        }
    }
    if object.contains_key("request") || object.contains_key("vroom") {
        object.remove("async");
        return Ok(object);
    }
    if object.contains_key("vehicle_types") {
        return Err(ToolError::new(
            "This is a fleet without work. Give {\"fleet\": <this object>, \"jobs\": [...]}.",
        ));
    }
    let mut body = Map::new();
    if object.contains_key("vehicles") && !object.contains_key("fleet") {
        // A bare VROOM problem asks for geometry with `options.g`.
        if object.get("options").is_some_and(|o| o["g"] == true) {
            body.insert("output".to_string(), json!({"geometry": true}));
        }
        body.insert("vroom".to_string(), Value::Object(object));
    } else {
        body.insert("request".to_string(), Value::Object(object));
    }
    Ok(body)
}

/// Sets `body[.request].group.key`. Search and output options are part of a
/// NetWeevil request and stand next to a VROOM problem.
fn set_option(body: &mut Map<String, Value>, group: &str, key: &str, value: Value) {
    let target = match body.get_mut("request") {
        Some(Value::Object(request)) => request,
        _ => body,
    };
    let options = target.entry(group).or_insert_with(|| json!({}));
    if options.is_object() {
        options[key] = value;
    }
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let problem = match (text(&args, "problem_file"), args.get("problem")) {
            (Some(_), Some(_)) => {
                return Err(ToolError::new(
                    "Give `problem` or `problem_file`, not both.",
                ));
            }
            (Some(path), None) => crate::files::read_json(&ctx.server.0, path)?,
            (None, Some(problem)) => problem.clone(),
            (None, None) => {
                return Err(ToolError::new(
                    "Give `problem` (the fleet and the jobs) or `problem_file`.",
                ));
            }
        };
        let mut body = envelope(problem)?;
        if let Some(limit) = number(&args, "time_limit_s") {
            set_option(&mut body, "options", "time_limit_s", json!(limit));
        }
        if flag(&args, "include_geometry") {
            set_option(&mut body, "output", "geometry", json!(true));
        }
        let wait = integer(&args, "wait_seconds");
        if wait.is_some() {
            body.insert("async".to_string(), json!(true));
        }
        let explain = |error: ToolError| {
            ToolError::new(format!(
                "{} The schema of a problem is `VrpRequest`: call `api_reference` with it.",
                error.message
            ))
        };
        let reply = ctx
            .api("POST", VRP_ROUTE, Some(&Value::Object(body)))
            .await
            .map_err(explain)?;
        let Some(wait) = wait else {
            return Ok(solution_output(ctx, &reply, is_detailed(&args)));
        };
        let job_id = reply["job_id"].as_str().unwrap_or("").to_string();
        let job = wait_for_job(ctx, &job_id, wait).await?;
        match job["state"].as_str() {
            Some("done") => Ok(solution_output(ctx, &job["result"], is_detailed(&args))),
            Some("failed") => Err(explain(ToolError::new(
                job["error"].as_str().unwrap_or("The job failed."),
            ))),
            _ => Ok(job_output(ctx, &job)),
        }
    })
}

fn rounded(value: &Value, digits: i32) -> Option<Value> {
    value.as_f64().map(|number| json!(round(number, digits)))
}

/// Copies `keys` of `source` that have a number, rounded to one decimal.
fn copy_numbers(source: &Value, target: &mut Value, keys: &[&str]) {
    for key in keys {
        if let Some(value) = rounded(&source[*key], if *key == "money" { 2 } else { 1 }) {
            target[*key] = value;
        }
    }
}

/// Stops that are work, not the depot or a break.
fn is_work(stop: &&Value) -> bool {
    matches!(stop["type"].as_str(), Some("job" | "pickup" | "delivery"))
}

/// The tool output for a `VrpResponse`.
pub(crate) fn solution_output(ctx: &ToolContext, reply: &Value, detailed: bool) -> ToolOutput {
    let result = &reply["result"];
    let empty = Vec::new();
    let routes = result["routes"].as_array().unwrap_or(&empty);
    let unassigned = result["unassigned"].as_array().unwrap_or(&empty);
    let totals = &result["summary"];
    let unit = result["objective"]["unit"].as_str().unwrap_or("");

    let rows = routes
        .iter()
        .map(|route| {
            let stops = route["stops"].as_array().unwrap_or(&empty);
            let mut row = json!({
                "vehicle": route["vehicle"],
                "vehicle_type": route["vehicle_type"],
                "stops": stops.iter().filter(is_work).map(|stop| stop["id"].clone()).collect::<Vec<_>>(),
            });
            copy_numbers(
                route,
                &mut row,
                &["distance_m", "duration_s", "start_s", "end_s", "money"],
            );
            for key in ["delivery", "pickup"] {
                let used = route[key]
                    .as_array()
                    .is_some_and(|loads| loads.iter().any(|load| load.as_f64() != Some(0.0)));
                if used {
                    row[key] = route[key].clone();
                }
            }
            if route["trips"].as_u64().is_some_and(|trips| trips > 1) {
                row["trips"] = route["trips"].clone();
            }
            if detailed {
                row["timetable"] = stops
                    .iter()
                    .map(|stop| {
                        let mut entry = json!({"type": stop["type"], "id": stop["id"], "load": stop["load"]});
                        copy_numbers(stop, &mut entry, &["arrival_s", "start_s", "departure_s"]);
                        entry
                    })
                    .collect();
            }
            row
        })
        .collect::<Vec<_>>();
    let (kept, omitted) = fit_rows(rows, ctx.budget());

    let mut out = json!({
        "feasible": result["feasible"],
        "cost": rounded(&totals["cost"], 2),
        "cost_unit": unit,
        "vehicles_used": routes.len(),
        "vehicles_available": result["vehicles"],
        "totals": {},
        "routes": kept,
        "unassigned_count": unassigned.len(),
    });
    copy_numbers(
        totals,
        &mut out["totals"],
        &[
            "distance_m",
            "duration_s",
            "travel_time_s",
            "service_s",
            "waiting_s",
            "makespan_s",
            "money",
        ],
    );
    let mut reasons = BTreeMap::<&str, usize>::new();
    for item in unassigned {
        *reasons
            .entry(item["reason"].as_str().unwrap_or("unknown"))
            .or_default() += 1;
    }
    if !unassigned.is_empty() {
        out["unassigned"] = unassigned
            .iter()
            .take(MAX_UNASSIGNED)
            .map(|item| json!({"id": item["id"], "type": item["type"], "reason": item["reason"]}))
            .collect();
    }
    if detailed {
        out["stop_reason"] = result["stats"]["stop_reason"].clone();
        out["iterations"] = result["stats"]["iterations"].clone();
    }

    let mut summary = format!(
        "{} of {} vehicles used, {} and {} in total",
        routes.len(),
        result["vehicles"].as_u64().unwrap_or(0),
        distance_text(totals["distance_m"].as_f64().unwrap_or(0.0)),
        duration_text(totals["duration_s"].as_f64().unwrap_or(0.0)),
    );
    if let Some(money) = totals["money"].as_f64() {
        summary.push_str(&format!(", money {}", round(money, 2)));
    }
    summary.push('.');
    if unassigned.is_empty() {
        summary.push_str(" Every job is assigned.");
    } else {
        let text = reasons
            .iter()
            .map(|(reason, count)| format!("{reason} {count}"))
            .collect::<Vec<_>>()
            .join(", ");
        summary.push_str(&format!(" {} unassigned ({text}).", unassigned.len()));
        if result["feasible"] == false {
            summary.push_str(" NOT feasible: a required job is not served.");
        }
    }
    out["summary"] = json!(summary);
    if omitted > 0 || unassigned.len() > MAX_UNASSIGNED {
        out["truncated"] = json!(true);
        out["hint"] = json!(format!(
            "{omitted} of {} routes and {} of {} unassigned jobs are only in the result file.",
            routes.len(),
            unassigned.len().saturating_sub(MAX_UNASSIGNED),
            unassigned.len()
        ));
    }
    if let Some(warnings) = result["warnings"].as_array()
        && !warnings.is_empty()
    {
        out["warnings"] = json!(warnings);
    }
    let results = &ctx.server.0.results;
    let full = results.write(
        "solve_vrp",
        false,
        reply,
        "Full plan: timetable of each route",
    );
    let lines = routes.iter().any(|route| route["geometry"].is_array());
    let map = lines
        .then(|| results.write("solve_vrp", true, &plan_geojson(routes), "Routes and stops"))
        .flatten();
    ToolOutput::new(out).with_link(full).with_link(map)
}

/// One line per route and one point per stop.
fn plan_geojson(routes: &[Value]) -> Value {
    let mut features = Vec::new();
    for route in routes {
        features.push(json!({
            "type": "Feature",
            "geometry": {"type": "LineString", "coordinates": compact_line(&route["geometry"])},
            "properties": {"feature_type": "route", "vehicle": route["vehicle"], "distance_m": route["distance_m"], "duration_s": route["duration_s"]},
        }));
        for (sequence, stop) in route["stops"].as_array().into_iter().flatten().enumerate() {
            if stop["location"].is_array() {
                features.push(json!({
                    "type": "Feature",
                    "geometry": {"type": "Point", "coordinates": stop["location"]},
                    "properties": {"feature_type": "stop", "vehicle": route["vehicle"], "sequence": sequence, "type": stop["type"], "id": stop["id"], "arrival_s": stop["arrival_s"], "departure_s": stop["departure_s"]},
                }));
            }
        }
    }
    json!({"type": "FeatureCollection", "features": features})
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{envelope, set_option};

    #[test]
    fn wraps_each_problem_form() {
        let native = json!({"fleet": {"vehicle_types": [], "vehicles": []}, "jobs": []});
        let mut body = envelope(native.clone()).unwrap();
        set_option(&mut body, "options", "time_limit_s", json!(2));
        assert_eq!(body["request"]["fleet"], native["fleet"]);
        assert_eq!(body["request"]["options"]["time_limit_s"], 2);

        let vroom = json!({"vehicles": [{"id": 1}], "options": {"g": true}});
        let mut body = envelope(vroom.clone()).unwrap();
        set_option(&mut body, "options", "time_limit_s", json!(2));
        assert_eq!(body["vroom"], vroom);
        assert_eq!(body["output"]["geometry"], true);
        assert_eq!(body["options"]["time_limit_s"], 2);

        let wrapped = envelope(json!({"request": native, "async": true})).unwrap();
        assert_eq!(wrapped.keys().collect::<Vec<_>>(), ["request"]);
        let fleet = envelope(json!({"vehicle_types": [], "vehicles": []})).unwrap_err();
        assert!(fleet.message.contains("fleet"), "{}", fleet.message);
        let refused = envelope(json!({"request": {}, "store_layer": "plan"})).unwrap_err();
        assert!(
            refused.message.contains("store_layer"),
            "{}",
            refused.message
        );
    }
}
