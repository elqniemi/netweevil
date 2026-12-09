//! `accessibility`: how many destinations each origin reaches within a time.

use serde_json::{Map, Value, json};

use crate::input::{
    check_bounds, departure_schema, detail_schema, is_detailed, object_schema, points_file_schema,
    points_from, points_schema, profile_schema, snap_options, snap_schema, text,
};
use crate::output::{duration_text, fit_rows, out_schema};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

const MAX_ORIGINS: usize = 2000;
const MAX_DESTINATIONS: usize = 200_000;

pub(crate) fn tool() -> Tool {
    Tool {
        name: "accessibility",
        title: "Count destinations within reach",
        description: "For each origin, counts the destinations that can be reached within \
                      each time limit, and gives the nearest destination with its travel time. \
                      Use it for questions like \"which of these depots reaches the most \
                      addresses within 10 minutes by bike\" or \"how many schools are within 15 \
                      minutes of each neighbourhood\". Destinations can be one set or several \
                      named `categories`. Large destination sets come from a file. The search \
                      runs from the origins outwards.",
        input_schema: object_schema(
            &["within_minutes"],
            json!({
                "origins": points_schema("The places to compare, for example depots. Id prefix `o`.", 200),
                "origins_file": points_file_schema("the origins"),
                "destinations": points_schema("The places to count, for example addresses. Id prefix `d`.", 500),
                "destinations_file": points_file_schema("the destinations"),
                "categories": {
                    "type": "array",
                    "maxItems": 20,
                    "description": "Several named destination sets, counted separately. Use this instead of `destinations`.",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["name"],
                        "properties": {
                            "name": {"type": "string"},
                            "destinations": points_schema("Destinations of this category.", 500),
                            "destinations_file": points_file_schema("the destinations of this category")
                        }
                    }
                },
                "within_minutes": {
                    "type": "array", "minItems": 1, "maxItems": 6,
                    "items": {"type": "number", "minimum": 0.5, "maximum": 600},
                    "description": "Travel time limits in minutes, for example [5, 10, 15]."
                },
                "profile": profile_schema(),
                "departure_time": departure_schema(),
                "max_snap_distance_m": snap_schema(),
                "detail": detail_schema()
            }),
        ),
        output_schema: out_schema(json!({
            "profile": {"type": "string"},
            "within_minutes": {"type": "array", "items": {"type": "number"}},
            "destination_count": {"type": "integer"},
            "best": {"type": "object", "description": "The origin that reaches the most destinations within the largest limit.", "properties": {"origin": {"type": "string"}, "count": {"type": "integer"}, "within_minutes": {"type": "number"}}},
            "rows": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["origin", "counts"],
                    "properties": {
                        "origin": {"type": "string"},
                        "category": {"type": "string"},
                        "counts": {"type": "array", "items": {"type": "integer"}, "description": "Destinations reached within each limit, in the order of `within_minutes`."},
                        "nearest": {"type": ["string", "null"], "description": "Id of the nearest destination."},
                        "nearest_duration_s": {"type": ["number", "null"]},
                        "origin_snap_distance_m": {"type": ["number", "null"]},
                        "error": {"type": "string"}
                    }
                }
            }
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
        let origins = points_from(ctx, &args, "origins", "o", MAX_ORIGINS, true)?;
        check_bounds(ctx, &origins).await?;
        let mut categories = Vec::new();
        let single = points_from(ctx, &args, "destinations", "d", MAX_DESTINATIONS, false)?;
        if !single.is_empty() {
            categories.push(("destinations".to_string(), single));
        }
        for category in args["categories"].as_array().into_iter().flatten() {
            let name = text(category, "name").unwrap_or("category").to_string();
            let points = points_from(ctx, category, "destinations", "d", MAX_DESTINATIONS, true)?;
            categories.push((name, points));
        }
        if categories.is_empty() {
            return Err(ToolError::new(
                "Give `destinations`, `destinations_file` or `categories`: the places to count.",
            ));
        }
        let profile = ctx.resolve_profile(&args).await?;
        let limits_min = args["within_minutes"]
            .as_array()
            .map(|limits| limits.iter().filter_map(Value::as_f64).collect::<Vec<_>>())
            .unwrap_or_default();
        let limits_s = limits_min
            .iter()
            .map(|minutes| minutes * 60.0)
            .collect::<Vec<_>>();
        let max_s = limits_s.iter().copied().fold(0.0, f64::max);

        let mut origin_doc = Map::new();
        origin_doc.insert(
            "points".to_string(),
            origins.iter().map(|point| point.labeled()).collect(),
        );
        origin_doc.insert("snap".to_string(), snap_options(&args));
        if let Some(time) = text(&args, "departure_time") {
            origin_doc.insert("departure_time".to_string(), json!(time));
        }
        let destination_count = categories
            .iter()
            .map(|(_, points)| points.len())
            .sum::<usize>();
        let body = json!({
            "profile_id": profile,
            "request": {
                "origins": origin_doc,
                "categories": categories.iter().map(|(name, points)| json!({
                    "category_id": name,
                    "destinations": {
                        "points": points.iter().map(|point| point.labeled()).collect::<Vec<_>>(),
                        "snap": snap_options(&args),
                    },
                })).collect::<Vec<_>>(),
                "thresholds_s": limits_s,
                "max_travel_time_s": max_s,
            }
        });
        let reply = ctx.api("POST", "/v1/accessibility", Some(&body)).await?;
        let multi = categories.len() > 1;
        let mut best: Option<(u64, String, String)> = None;
        let rows = reply["result"]["rows"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|row| {
                let counts = limits_s
                    .iter()
                    .map(|limit| {
                        let key = format!("{}", *limit as i64);
                        row["counts_within_threshold_s"][&key]
                            .as_u64()
                            .or_else(|| {
                                row["counts_within_threshold_s"][limit.to_string()].as_u64()
                            })
                            .unwrap_or(0)
                    })
                    .collect::<Vec<_>>();
                let origin = row["origin_id"].as_str().unwrap_or("?").to_string();
                let category = row["category_id"].as_str().unwrap_or("").to_string();
                let top = counts.iter().copied().max().unwrap_or(0);
                if best.as_ref().is_none_or(|(count, _, _)| top > *count) {
                    best = Some((top, origin.clone(), category.clone()));
                }
                let mut out = json!({
                    "origin": origin,
                    "counts": counts,
                    "nearest": row["nearest_destination_id"],
                    "nearest_duration_s": row["nearest_travel_time_s"].as_f64().map(f64::round),
                });
                if multi {
                    out["category"] = json!(category);
                }
                if detailed {
                    out["origin_snap_distance_m"] = row["origin_snap_distance_m"].clone();
                }
                // "No destination was reachable" is a count of zero, not a failure.
                if row["status"] == "failed"
                    && let Some(error) = row["error"].as_str()
                    && !error.contains("reachable within")
                {
                    out["error"] = json!(error);
                }
                out
            })
            .collect::<Vec<_>>();
        let profile_id = reply["service"]["profile_id"]
            .as_str()
            .unwrap_or("?")
            .to_string();
        let largest = limits_min.iter().copied().fold(0.0, f64::max);
        let mut out = json!({
            "profile": profile_id,
            "within_minutes": limits_min,
            "destination_count": destination_count,
        });
        let mut summary = format!(
            "{} origins, {destination_count} destinations, profile {profile_id}.",
            origins.len()
        );
        if let Some((count, origin, category)) = &best {
            let tied = rows
                .iter()
                .filter(|row| {
                    row["counts"]
                        .as_array()
                        .and_then(|counts| counts.iter().filter_map(Value::as_u64).max())
                        == Some(*count)
                })
                .count();
            summary.push_str(&format!(
                " `{origin}` reaches the most: {count}{} within {}{}.",
                if multi {
                    format!(" `{category}`")
                } else {
                    String::new()
                },
                duration_text(largest * 60.0),
                if tied > 1 {
                    format!(" ({tied} rows tie)")
                } else {
                    String::new()
                }
            ));
            out["best"] = json!({"origin": origin, "count": count, "within_minutes": largest});
        }
        out["summary"] = json!(summary);
        let total = rows.len();
        let full = json!({"profile": profile_id, "within_minutes": limits_min, "rows": rows});
        let (kept, omitted) = fit_rows(rows, ctx.budget());
        out["rows"] = Value::Array(kept);
        let mut link = None;
        if omitted > 0 {
            link =
                ctx.server
                    .0
                    .results
                    .write(ctx.tool_name, false, &full, "All accessibility rows");
            out["truncated"] = json!(true);
            out["hint"] = json!(format!(
                "{omitted} of {total} rows are only in the result file. `best` names the top origin."
            ));
        }
        for warning in reply["result"]["warnings"].as_array().into_iter().flatten() {
            match out.get_mut("warnings").and_then(Value::as_array_mut) {
                Some(warnings) => warnings.push(warning.clone()),
                None => out["warnings"] = json!([warning]),
            }
        }
        Ok(ToolOutput::new(out).with_link(link))
    })
}
