//! `accessibility`: how many destinations each origin reaches within a time.

use serde_json::{Map, Value, json};

use crate::input::{
    brief_cost_schema, check_bounds, cost_model, departure_schema, detail_schema, is_detailed,
    object_schema, points_file_schema, points_from, points_schema, profile_schema, snap_options,
    snap_schema, text,
};
use crate::output::{duration_text, fit_rows, out_schema, round};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

const MAX_ORIGINS: usize = 2000;
const MAX_DESTINATIONS: usize = 200_000;

pub(crate) fn tool() -> Tool {
    Tool {
        name: "accessibility",
        title: "Count destinations within reach",
        description: "Counts the destinations that each origin reaches within limits of time or \
                      money, and finds the nearest one: \"which depot reaches the most addresses \
                      within 10 minutes by bike\". Destinations are one set or several named \
                      `categories`.",
        input_schema: object_schema(
            &[],
            json!({
                "origins": points_schema("Places to compare", 200),
                "origins_file": points_file_schema("origins"),
                "destinations": points_schema("Places to count", 500),
                "destinations_file": points_file_schema("destinations"),
                "categories": {
                    "type": "array",
                    "maxItems": 20,
                    "description": "Named destination sets, counted separately, instead of `destinations`.",
                    "items": {
                        "type": "object",
                        "additionalProperties": false,
                        "required": ["name"],
                        "properties": {
                            "name": {"type": "string"},
                            "destinations": {"type": "array", "items": {"type": ["array", "object", "string"]}},
                            "destinations_file": {"type": "string"}
                        }
                    }
                },
                "within_minutes": {
                    "type": "array", "minItems": 1, "maxItems": 6,
                    "items": {"type": "number", "minimum": 0.5, "maximum": 600},
                    "description": "Time limits, e.g. [5, 10]. Give one of the `within_` lists."
                },
                "within_money": {"type": "array", "minItems": 1, "maxItems": 6, "items": {"type": "number", "minimum": 0.01}, "description": "Money limits under `cost`, without the start fee."},
                "within_generalized_cost": {"type": "array", "minItems": 1, "maxItems": 6, "items": {"type": "number", "minimum": 0.01}, "description": "Limits of the generalized cost of `cost` or else the profile. Not for a profile with `destination_only_penalty_s`."},
                "cost": brief_cost_schema("Money model, for the last two."),
                "profile": profile_schema(),
                "departure_time": departure_schema(),
                "max_snap_distance_m": snap_schema(),
                "detail": detail_schema("snap distances")
            }),
        ),
        output_schema: out_schema(json!({
            "profile": {"type": "string"},
            "metric": {"type": "string", "enum": ["minutes", "money", "generalized_cost"]},
            "limits": {"type": "array", "items": {"type": "number"}},
            "destination_count": {"type": "integer"},
            "best": {"type": "object", "description": "Origin with the most destinations within the largest limit.", "properties": {"origin": {"type": "string"}, "count": {"type": "integer"}, "limit": {"type": "number"}}},
            "rows": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["origin", "counts"],
                    "properties": {
                        "origin": {"type": "string"},
                        "category": {"type": "string"},
                        "counts": {"type": "array", "items": {"type": "integer"}, "description": "One count per limit."},
                        "nearest": {"type": ["string", "null"]},
                        "nearest_duration_s": {"type": ["number", "null"]},
                        "nearest_cost": {"type": ["number", "null"], "description": "Instead of the duration, with a cost limit."},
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

/// The limits of a reach analysis and what they measure.
pub(crate) struct Limits {
    /// The list name without `within_`.
    pub(crate) metric: &'static str,
    pub(crate) values: Vec<f64>,
}

/// Reads the one `within_` list that the caller gave.
pub(crate) fn limits(args: &Value, names: &[&'static str]) -> Result<Limits, ToolError> {
    let given = names
        .iter()
        .filter(|name| args[**name].is_array())
        .collect::<Vec<_>>();
    let [name] = given.as_slice() else {
        return Err(ToolError::new(format!(
            "Give exactly one of `{}`, for example `\"within_minutes\": [5, 10]`.",
            names.join("`, `")
        )));
    };
    let metric = name.trim_start_matches("within_");
    let has_cost = cost_model(args).is_some();
    if metric == "money" && !has_cost {
        return Err(ToolError::new(
            "`within_money` needs `cost`: the rates that make the money, for example \
             {\"per_km\": 0.3, \"per_minute\": 0.1}.",
        ));
    }
    if has_cost && !matches!(metric, "money" | "generalized_cost") {
        return Err(ToolError::new(format!(
            "`cost` does not change the reach of `{name}`. Use it with `within_money` or \
             `within_generalized_cost`, or leave it out."
        )));
    }
    Ok(Limits {
        metric,
        values: args[**name]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_f64)
            .collect(),
    })
}

/// The key of a threshold in `counts_within_threshold_s`.
fn threshold_key(limit: f64) -> String {
    if limit.fract().abs() <= f64::EPSILON {
        format!("{limit:.0}")
    } else {
        limit.to_string()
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
        let Limits { metric, values } = limits(
            &args,
            &["within_minutes", "within_money", "within_generalized_cost"],
        )?;
        let by_time = metric == "minutes";
        // In the unit of the request: seconds, or the unit of the cost.
        let limits_s = values
            .iter()
            .map(|limit| if by_time { limit * 60.0 } else { *limit })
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
        if let Some(cost) = cost_model(&args) {
            origin_doc.insert("cost_model".to_string(), cost);
        }
        let mut body = json!({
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
        if !by_time {
            body["request"]["impedance"] = json!(metric);
        }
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
                        row["counts_within_threshold_s"][threshold_key(*limit)]
                            .as_u64()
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
                });
                let nearest = row["nearest_travel_time_s"].as_f64();
                if by_time {
                    out["nearest_duration_s"] = json!(nearest.map(f64::round));
                } else {
                    out["nearest_cost"] = json!(nearest.map(|cost| round(cost, 2)));
                }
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
        let largest = values.iter().copied().fold(0.0, f64::max);
        let mut out = json!({
            "profile": profile_id,
            "metric": metric,
            "limits": values,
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
                match metric {
                    "minutes" => duration_text(largest * 60.0),
                    "money" => format!("money {largest}"),
                    _ => format!("generalized cost {largest}"),
                },
                if tied > 1 {
                    format!(" ({tied} rows tie)")
                } else {
                    String::new()
                }
            ));
            out["best"] = json!({"origin": origin, "count": count, "limit": largest});
        }
        out["summary"] = json!(summary);
        let total = rows.len();
        let full = json!({"profile": profile_id, "metric": metric, "limits": values, "rows": rows});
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
