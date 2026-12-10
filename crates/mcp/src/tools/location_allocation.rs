//! `location_allocation`: choose facility sites for a demand surface.

use serde_json::{Map, Value, json};

use crate::input::{
    Point, check_bounds, detail_schema, integer, is_detailed, number, object_schema,
    points_file_schema, points_from, points_schema, profile_schema, text,
};
use crate::output::{duration_text, fit_rows, out_schema, round};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

const MAX_DEMAND: usize = 200_000;
const MAX_CANDIDATES: usize = 20_000;

fn weighted_points_schema(description: &str) -> Value {
    json!({
        "type": "array",
        "minItems": 1,
        "maxItems": 500,
        "description": format!("{description}: [lon, lat] or {{lon, lat, id, weight}}."),
        "items": {"type": ["array", "object", "string"]}
    })
}

pub(crate) fn tool() -> Tool {
    Tool {
        name: "location_allocation",
        title: "Choose facility sites",
        description: "Chooses which candidate sites to open so that they serve the demand best by \
                      travel time: \"where should we open 3 depots\". Returns the chosen sites with \
                      the demand of each, the coverage and the travel times; the allocation of each \
                      demand point goes to a file. To compare given sites use `accessibility`.",
        input_schema: object_schema(
            &["objective"],
            json!({
                "demand": weighted_points_schema("Demand points"),
                "demand_file": points_file_schema("demand"),
                "demand_layer": {"type": "object", "additionalProperties": false, "required": ["layer_id"], "description": "A stored H3 cell layer as the demand.", "properties": {"layer_id": {"type": "string"}, "column": {"type": "string"}}},
                "candidates": points_schema("Candidate sites", 500),
                "candidates_file": points_file_schema("candidates"),
                "candidate_grid_m": {"type": "number", "minimum": 100, "maximum": 50000, "description": "Candidates on a grid over the demand area, instead of points."},
                "existing": points_schema("Sites that stay open", 500),
                "objective": {"type": "string", "enum": ["minimize_travel_time", "maximize_coverage", "minimize_worst_case", "minimize_facilities"], "description": "p-median, most demand within `within_minutes`, p-center, or fewest sites that cover `coverage_share` within `within_minutes`."},
                "facilities": {"type": "integer", "minimum": 1, "maximum": 1000, "description": "Number of sites, `existing` included. Not needed for `minimize_facilities`."},
                "within_minutes": {"type": "number", "minimum": 0.5, "maximum": 600, "description": "Time that counts as covered."},
                "coverage_share": {"type": "number", "minimum": 0.01, "maximum": 1, "description": "Default 0.9."},
                "max_minutes": {"type": "number", "minimum": 1, "maximum": 600, "description": "Longest possible trip. Default 30."},
                "direction": {"type": "string", "enum": ["to_facility", "from_facility"], "description": "Who travels. Default `to_facility`."},
                "profile": profile_schema(),
                "detail": detail_schema("the objective value and the gap")
            }),
        ),
        output_schema: out_schema(json!({
            "profile": {"type": "string"},
            "status": {"type": "string", "description": "`optimal`, `feasible` or `infeasible`."},
            "sites": {
                "type": "array",
                "items": {"type": "object", "required": ["id", "location"], "properties": {"id": {"type": "string"}, "location": {"type": "array", "items": {"type": "number"}}, "demand_points": {"type": "integer"}, "demand_weight": {"type": "number"}, "mean_s": {"type": ["number", "null"]}, "max_s": {"type": ["number", "null"]}, "existing": {"type": "boolean"}}}
            },
            "demand_count": {"type": "integer"},
            "candidate_count": {"type": "integer"},
            "total_weight": {"type": "number"},
            "served_weight": {"type": "number", "description": "Weight that reaches a site."},
            "covered_weight": {"type": ["number", "null"], "description": "Weight within `within_minutes`."},
            "covered_share": {"type": ["number", "null"]},
            "mean_s": {"type": ["number", "null"], "description": "Weighted mean travel time."},
            "max_s": {"type": ["number", "null"]},
            "median_s": {"type": ["number", "null"]},
            "unsnapped_demand": {"type": "integer"},
            "objective_value": {"type": ["number", "null"]},
            "gap": {"type": ["number", "null"], "description": "Relative gap to the bound."}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: Some("/v1/location-allocation"),
        run,
    }
}

fn site(point: &Point, role: Option<&str>) -> Value {
    let mut site = json!({"id": point.id, "lon": point.lon, "lat": point.lat});
    if let Some(role) = role {
        site["role"] = json!(role);
    }
    site
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let detailed = is_detailed(&args);
        let objective_name = text(&args, "objective").unwrap_or("minimize_travel_time");
        let within_s = number(&args, "within_minutes").map(|minutes| minutes * 60.0);
        let needs_within = matches!(objective_name, "maximize_coverage" | "minimize_facilities");
        if needs_within && within_s.is_none() {
            return Err(ToolError::new(format!(
                "`{objective_name}` needs `within_minutes`: the travel time that counts as covered."
            )));
        }
        let facilities = integer(&args, "facilities");
        if objective_name != "minimize_facilities" && facilities.is_none() {
            return Err(ToolError::new(format!(
                "`{objective_name}` needs `facilities`: the number of sites to choose."
            )));
        }
        let objective = match objective_name {
            "maximize_coverage" => json!({
                "type": "maximize_coverage",
                "coverage": {"type": "impedance", "max": within_s},
            }),
            "minimize_worst_case" => json!({"type": "minimize_max_impedance"}),
            "minimize_facilities" => json!({
                "type": "minimize_facilities",
                "target": {
                    "type": "coverage",
                    "coverage": {"type": "impedance", "max": within_s},
                    "share": number(&args, "coverage_share").unwrap_or(0.9),
                },
            }),
            _ => json!({"type": "minimize_impedance"}),
        };

        let demand = match args.get("demand_layer") {
            Some(layer) if layer.is_object() => {
                let mut demand = json!({"type": "layer", "layer_id": layer["layer_id"]});
                if let Some(column) = layer["column"].as_str() {
                    demand["column"] = json!(column);
                }
                demand
            }
            _ => {
                let points = points_from(ctx, &args, "demand", "d", MAX_DEMAND, false)?;
                if points.is_empty() {
                    return Err(ToolError::new(
                        "Give the demand as `demand` (points), `demand_file` or `demand_layer`.",
                    ));
                }
                check_bounds(ctx, &points).await?;
                json!({
                    "type": "points",
                    "points": points.iter().map(|point| json!({
                        "id": point.id, "lon": point.lon, "lat": point.lat,
                        "weight": point.weight.unwrap_or(1.0),
                    })).collect::<Vec<_>>(),
                })
            }
        };
        let candidate_points = points_from(ctx, &args, "candidates", "c", MAX_CANDIDATES, false)?;
        check_bounds(ctx, &candidate_points).await?;
        let candidates = match (
            candidate_points.is_empty(),
            number(&args, "candidate_grid_m"),
        ) {
            (false, None) => json!({
                "type": "points",
                "points": candidate_points.iter().map(|point| site(point, None)).collect::<Vec<_>>(),
            }),
            (true, Some(spacing)) => json!({"type": "grid", "spacing_m": spacing}),
            (true, None) => {
                return Err(ToolError::new(
                    "Give the candidate sites as `candidates`, `candidates_file` or \
                     `candidate_grid_m` (a grid over the demand area).",
                ));
            }
            (false, Some(_)) => {
                return Err(ToolError::new(
                    "Give candidate points or `candidate_grid_m`, not both.",
                ));
            }
        };
        let existing = points_from(ctx, &args, "existing", "e", 1000, false)?;
        let profile = ctx.resolve_profile(&args).await?;
        let cutoff_s =
            (number(&args, "max_minutes").unwrap_or(30.0) * 60.0).max(within_s.unwrap_or(0.0));
        let mut mode = Map::new();
        mode.insert("type".to_string(), json!("street"));
        mode.insert("name".to_string(), json!("street"));
        mode.insert("cutoff_s".to_string(), json!(cutoff_s));
        if let Some(profile) = &profile {
            mode.insert("profile_id".to_string(), json!(profile));
        }
        let mut problem = json!({"objective": objective});
        if let Some(facilities) = facilities {
            problem["facilities"] = json!(facilities);
        }
        let mut request = json!({
            "demand": demand,
            "candidates": candidates,
            "modes": [Value::Object(mode)],
            "direction": text(&args, "direction").unwrap_or("to_facility"),
            "problem": problem,
            "output": {"allocation": true, "demand_points": true},
        });
        if !existing.is_empty() {
            request["sites"] = existing
                .iter()
                .map(|point| site(point, Some("required")))
                .collect();
        }
        ctx.progress(None, "Building the travel time table");
        let reply = ctx
            .api(
                "POST",
                "/v1/location-allocation",
                Some(&json!({"request": request})),
            )
            .await?;
        let result = &reply["result"];
        let solution = &result["solution"];
        let stats = &solution["summary"];
        let profile_id = result["modes"][0]["profile_id"]
            .as_str()
            .unwrap_or("?")
            .to_string();
        let seconds = |value: &Value| value.as_f64().map(f64::round);
        let existing_ids = existing
            .iter()
            .map(|point| point.id.as_str())
            .collect::<Vec<_>>();
        let sites = result["sites"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|chosen| {
                let load = solution["facilities"]
                    .as_array()
                    .and_then(|loads| loads.iter().find(|load| load["candidate"] == chosen["candidate"]))
                    .cloned()
                    .unwrap_or(Value::Null);
                let mut row = json!({
                    "id": chosen["id"],
                    "location": [round(chosen["lon"].as_f64().unwrap_or(0.0), 5), round(chosen["lat"].as_f64().unwrap_or(0.0), 5)],
                    "demand_points": load["demand_count"],
                    "demand_weight": load["weight"].as_f64().map(|weight| round(weight, 2)),
                    "mean_s": seconds(&load["mean_impedance"]),
                    "max_s": seconds(&load["max_impedance"]),
                });
                if chosen["id"].as_str().is_some_and(|id| existing_ids.contains(&id)) {
                    row["existing"] = json!(true);
                }
                row
            })
            .collect::<Vec<_>>();
        let weight = |value: &Value| value.as_f64().map(|weight| round(weight, 2));
        let total = weight(&stats["total_weight"]).unwrap_or(0.0);
        let covered = weight(&stats["covered_weight"]);
        let median = stats["percentiles"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["percentile"] == 50.0))
            .and_then(|row| row["impedance"].as_f64())
            .map(f64::round);
        let site_count = sites.len();
        let site_ids = sites
            .iter()
            .filter_map(|site| site["id"].as_str())
            .take(12)
            .collect::<Vec<_>>()
            .join(", ");
        let (kept, omitted) = fit_rows(sites, ctx.budget());
        let mut out = json!({
            "profile": profile_id,
            "status": solution["status"],
            "sites": kept,
            "demand_count": result["demand_count"],
            "candidate_count": result["candidate_count"],
            "total_weight": total,
            "served_weight": weight(&stats["served_weight"]),
            "covered_weight": covered,
            "covered_share": covered.filter(|_| total > 0.0).map(|covered| round(covered / total, 3)),
            "mean_s": seconds(&stats["mean_impedance"]),
            "max_s": seconds(&stats["max_impedance"]),
            "median_s": median,
            "unsnapped_demand": result["modes"][0]["unsnapped_demand"],
        });
        if detailed {
            out["objective_value"] = solution["objective"]["value"].clone();
            out["gap"] = solution["objective"]["gap"].clone();
        }
        let mut summary = format!(
            "Chose {site_count} site(s): {site_ids}{}. Status {}.",
            if site_count > 12 { ", ..." } else { "" },
            solution["status"].as_str().unwrap_or("?")
        );
        if solution["status"] == "infeasible" {
            summary.push_str(
                " The target cannot be met with these candidates and limits; this is the best \
                 attempt.",
            );
        }
        if let (Some(covered), Some(within)) = (covered, within_s) {
            summary.push_str(&format!(
                " {covered} of {total} demand weight ({:.0}%) is within {}.",
                if total > 0.0 {
                    covered / total * 100.0
                } else {
                    0.0
                },
                duration_text(within)
            ));
        }
        if let Some(mean) = stats["mean_impedance"].as_f64() {
            summary.push_str(&format!(
                " Mean travel time {}, longest {}.",
                duration_text(mean),
                duration_text(stats["max_impedance"].as_f64().unwrap_or(0.0))
            ));
        }
        let unserved = weight(&stats["unserved_weight"]).unwrap_or(0.0);
        if unserved > 0.0 {
            summary.push_str(&format!(
                " {unserved} demand weight reaches no chosen site within {}.",
                duration_text(cutoff_s)
            ));
        }
        out["summary"] = json!(summary);
        if omitted > 0 {
            out["truncated"] = json!(true);
            out["hint"] = json!(format!(
                "{omitted} of {site_count} chosen sites are only in the result file."
            ));
        }
        for warning in result["warnings"].as_array().into_iter().flatten() {
            match out.get_mut("warnings").and_then(Value::as_array_mut) {
                Some(warnings) => warnings.push(warning.clone()),
                None => out["warnings"] = json!([warning]),
            }
        }
        let link = ctx.server.0.results.write(
            ctx.tool_name,
            false,
            &reply,
            "Full location-allocation result: chosen sites and the allocation of every demand point",
        );
        Ok(ToolOutput::new(out).with_link(link))
    })
}
