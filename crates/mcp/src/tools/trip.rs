//! `optimize_trip`: the best order to visit a set of stops with one vehicle.

use serde_json::{Map, Value, json};

use crate::input::{
    brief_cost_schema, check_bounds, cost_model, detail_schema, flag, is_detailed, number,
    object_schema, parse_point, points_file_schema, profile_schema, snap_options, snap_schema,
    text,
};
use crate::output::{compact_line, distance_text, duration_text, out_schema, round};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

const MAX_STOPS: usize = 200;

pub(crate) fn tool() -> Tool {
    Tool {
        name: "optimize_trip",
        title: "Best order to visit stops",
        description: "Finds the best order of stops for one vehicle (travelling salesman), with \
                      service times and time windows. Returns the order, arrival times and totals. \
                      The default `roundtrip` starts and ends at the first stop. For several \
                      vehicles or capacities use `solve_vrp`.",
        input_schema: object_schema(
            &[],
            json!({
                "stops": {
                    "type": "array", "minItems": 2, "maxItems": MAX_STOPS,
                    "description": "Each [lon, lat], {lon, lat, id} or {point, service_min, earliest_min, latest_min}: minutes at the stop and the window in which service starts.",
                    "items": {"type": ["array", "object", "string"]}
                },
                "stops_file": points_file_schema("stops"),
                "mode": {"type": "string", "enum": ["roundtrip", "fixed_start", "fixed_end", "fixed_endpoints", "open"], "description": "`fixed_` keeps the first stop, the last stop or both. `open`: any start and end."},
                "start_time_min": {"type": "number", "description": "Earliest start, on the axis of the windows."},
                "allow_late": {"type": "boolean", "description": "Accept the order with the least lateness when no order meets all windows."},
                "profile": profile_schema(),
                "cost": brief_cost_schema("Money model. The order minimizes its `optimize`; the result has `money`."),
                "include_geometry": {"type": "boolean", "description": "Write the line to a GeoJSON file."},
                "max_snap_distance_m": snap_schema(),
                "detail": detail_schema("the distance, time and money of each leg")
            }),
        ),
        output_schema: out_schema(json!({
            "profile": {"type": "string"},
            "order": {"type": "array", "items": {"type": "string"}, "description": "Stop ids. A roundtrip ends with its start."},
            "distance_m": {"type": "number"},
            "travel_s": {"type": "number", "description": "Without service and waiting."},
            "total_s": {"type": "number", "description": "With service and waiting."},
            "saved_s": {"type": "number", "description": "Against the input order."},
            "optimal": {"type": "boolean", "description": "Proven optimal."},
            "time_windows_met": {"type": "boolean"},
            "money": {"type": "object", "description": "With `cost`.", "properties": {"total": {"type": "number"}, "start_fee": {"type": "number"}, "currency": {"type": "string"}}},
            "visits": {
                "type": "array",
                "items": {"type": "object", "required": ["stop", "arrival_min"], "properties": {"stop": {"type": "string"}, "arrival_min": {"type": "number"}, "wait_min": {"type": "number"}, "departure_min": {"type": "number"}, "late_min": {"type": "number"}, "leg_distance_m": {"type": "number"}, "leg_duration_s": {"type": "number"}, "leg_money": {"type": "number"}}}
            },
            "method": {"type": "string"}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: None,
        run,
    }
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let detailed = is_detailed(&args);
        let mut points = Vec::new();
        let mut stops = Vec::new();
        let from_file = match text(&args, "stops_file") {
            Some(_) if args["stops"].is_array() => {
                return Err(ToolError::new("Give `stops` or `stops_file`, not both."));
            }
            Some(path) => crate::files::read_points(&ctx.server.0, path, "s", MAX_STOPS)?
                .iter()
                .map(|point| point.labeled())
                .collect::<Vec<_>>(),
            None => Vec::new(),
        };
        let items = match args["stops"].as_array() {
            Some(items) => items.clone(),
            None => from_file,
        };
        if items.len() < 2 {
            return Err(ToolError::new(
                "Give at least two stops in `stops` (a list) or `stops_file` (a file with points).",
            ));
        }
        for (index, item) in items.iter().enumerate() {
            let default_id = format!("s{}", index + 1);
            let field = format!("stops[{index}]");
            let (point_value, options) = match item.get("point") {
                Some(point) => (point, item),
                None => (item, &Value::Null),
            };
            let point = parse_point(point_value, &default_id, &field)?;
            if points
                .iter()
                .any(|known: &crate::input::Point| known.id == point.id)
            {
                return Err(ToolError::new(format!(
                    "`stops`: the id `{}` is used twice. Give every stop its own id.",
                    point.id
                )));
            }
            let mut stop = Map::new();
            stop.insert("point".to_string(), point.labeled());
            if let Some(service) = number(options, "service_min") {
                stop.insert("service_s".to_string(), json!(service * 60.0));
            }
            let earliest = number(options, "earliest_min");
            let latest = number(options, "latest_min");
            if earliest.is_some() || latest.is_some() {
                stop.insert(
                    "time_window".to_string(),
                    json!({
                        "earliest_s": earliest.unwrap_or(0.0) * 60.0,
                        "latest_s": latest.map(|minutes| minutes * 60.0),
                    }),
                );
            }
            points.push(point);
            stops.push(Value::Object(stop));
        }
        check_bounds(ctx, &points).await?;
        let profile = ctx.resolve_profile(&args).await?;
        let want_geometry = flag(&args, "include_geometry");
        let mut request = Map::new();
        request.insert("trip_id".to_string(), json!("trip"));
        request.insert("stops".to_string(), Value::Array(stops));
        request.insert(
            "mode".to_string(),
            json!(text(&args, "mode").unwrap_or("roundtrip")),
        );
        request.insert(
            "departure_s".to_string(),
            json!(number(&args, "start_time_min").unwrap_or(0.0) * 60.0),
        );
        request.insert("allow_late".to_string(), json!(flag(&args, "allow_late")));
        request.insert("snap".to_string(), snap_options(&args));
        request.insert(
            "returns".to_string(),
            json!({
                "geometry": if want_geometry { "full" } else { "none" },
                "segment_rows": false, "road_type_breakdown": [], "surface_breakdown": [],
                "penalty_breakdown": false, "explain_cost_derivation": false,
            }),
        );
        let cost = cost_model(&args);
        if let Some(cost) = &cost {
            request.insert("cost_model".to_string(), cost.clone());
        }
        let body = json!({"profile_id": profile, "request": request});
        let reply = ctx
            .api("POST", "/v1/trip", Some(&body))
            .await
            .map_err(|error| {
                if error.message.contains("time window") && !flag(&args, "allow_late") {
                    ToolError::new(format!(
                        "{} Set `allow_late: true` to get the order with the least lateness, or \
                     widen the time windows.",
                        error.message
                    ))
                } else {
                    error
                }
            })?;
        let result = &reply["result"];
        let profile_id = reply["service"]["profile_id"]
            .as_str()
            .unwrap_or("?")
            .to_string();
        let order = result["stop_order"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(|index| index.as_u64())
            .filter_map(|index| points.get(index as usize).map(|point| point.id.clone()))
            .collect::<Vec<_>>();
        let legs = result["legs"].as_array().cloned().unwrap_or_default();
        let visits = result["visits"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .enumerate()
            .map(|(position, visit)| {
                let minutes = |key: &str| round(visit[key].as_f64().unwrap_or(0.0) / 60.0, 1);
                let mut row = json!({
                    "stop": visit["point_id"],
                    "arrival_min": minutes("arrival_s"),
                    "departure_min": minutes("departure_s"),
                });
                if visit["wait_s"].as_f64().unwrap_or(0.0) > 0.0 {
                    row["wait_min"] = json!(minutes("wait_s"));
                }
                if visit["lateness_s"].as_f64().unwrap_or(0.0) > 0.0 {
                    row["late_min"] = json!(minutes("lateness_s"));
                }
                // legs[k] leads to visit k + 1.
                if detailed
                    && position > 0
                    && let Some(leg) = legs.get(position - 1)
                {
                    row["leg_distance_m"] = leg["summary"]["total_distance_m"].clone();
                    row["leg_duration_s"] = json!(
                        leg["summary"]["total_travel_time_s"]
                            .as_f64()
                            .unwrap_or(0.0)
                            .round()
                    );
                    if let Some(money) = leg["summary"]["components"]["money"].as_f64() {
                        row["leg_money"] = json!(round(money, 2));
                    }
                }
                row
            })
            .collect::<Vec<_>>();
        let optimization = &result["optimization"];
        let travel = result["total_travel_time_s"].as_f64().unwrap_or(0.0);
        let total =
            result["end_s"].as_f64().unwrap_or(0.0) - result["start_s"].as_f64().unwrap_or(0.0);
        let mut out = json!({
            "profile": profile_id,
            "order": order,
            "distance_m": result["total_distance_m"],
            "travel_s": travel.round(),
            "total_s": total.round(),
            "optimal": optimization["proven_optimal"],
            "time_windows_met": result["time_windows_met"],
            "visits": visits,
        });
        // Another objective than the fastest order is not in seconds.
        let in_seconds = cost
            .as_ref()
            .and_then(|cost| text(cost, "optimize"))
            .is_none_or(|optimize| optimize == "fastest");
        if let (true, Some(input), Some(cost)) = (
            in_seconds,
            optimization["input_order_cost"].as_f64(),
            optimization["cost"].as_f64(),
        ) && input > cost
        {
            out["saved_s"] = json!((input - cost).round());
        }
        if let (Some(cost), Some(total)) = (&cost, result["total_money"].as_f64()) {
            out["money"] = json!({
                "total": round(total, 2),
                "start_fee": result["money_start_fee"],
            });
            if let Some(currency) = text(cost, "currency") {
                out["money"]["currency"] = json!(currency);
            }
        }
        if detailed {
            out["method"] = optimization["method"].clone();
        }
        let mut summary = format!(
            "Order: {}. {} driving, {} in total, {}{}.",
            out["order"]
                .as_array()
                .map(|ids| ids
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(" > "))
                .unwrap_or_default(),
            duration_text(travel),
            duration_text(total),
            distance_text(result["total_distance_m"].as_f64().unwrap_or(0.0)),
            if optimization["proven_optimal"] == true {
                ", proven optimal"
            } else {
                ", heuristic"
            }
        );
        if let Some(total) = out["money"]["total"].as_f64() {
            let currency = out["money"]["currency"].as_str().unwrap_or("money units");
            summary.push_str(&format!(" Cost {total} {currency}."));
        }
        if result["time_windows_met"] == false {
            summary.push_str(&format!(
                " Time windows are NOT all met: {} late in total.",
                duration_text(result["total_lateness_s"].as_f64().unwrap_or(0.0))
            ));
        }
        out["summary"] = json!(summary);
        let mut link = None;
        if want_geometry {
            let features = legs
                .iter()
                .filter(|leg| leg["geometry"].is_array())
                .map(|leg| {
                    json!({
                        "type": "Feature",
                        "geometry": {"type": "LineString", "coordinates": compact_line(&leg["geometry"])},
                        "properties": {
                            "from": leg["origin"]["point_id"],
                            "to": leg["destination"]["point_id"],
                            "distance_m": leg["summary"]["total_distance_m"],
                            "duration_s": leg["summary"]["total_travel_time_s"],
                        }
                    })
                })
                .collect::<Vec<_>>();
            link = ctx.server.0.results.write(
                ctx.tool_name,
                true,
                &json!({"type": "FeatureCollection", "features": features}),
                "Trip legs as GeoJSON lines, in visit order",
            );
        }
        Ok(ToolOutput::new(out).with_link(link))
    })
}
