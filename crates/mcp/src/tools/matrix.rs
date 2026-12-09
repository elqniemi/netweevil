//! `travel_matrix`: travel times and distances between many points.

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};

use crate::input::{
    check_bounds, departure_schema, detail_schema, flag, integer, is_detailed, object_schema,
    points_file_schema, points_from, points_schema, profile_schema, snap_options, snap_schema,
    text,
};
use crate::output::{distance_text, duration_text, fit_rows, out_schema};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

const MAX_POINTS: usize = 5000;
/// Largest number of origin-destination cells one call computes.
const MAX_CELLS: usize = 250_000;

pub(crate) fn tool() -> Tool {
    Tool {
        name: "travel_matrix",
        title: "Travel times between many points",
        description: "Calculates travel time (seconds) and distance (metres) from every origin \
                      to every destination, or pair by pair with `pairwise`. Use it to compare \
                      candidates (which depot is nearest to each customer), to rank \
                      destinations by travel time, or to get the numbers for your own \
                      optimisation. `nearest` keeps only the n nearest destinations of each \
                      origin. A small matrix is returned inline as two tables; a large one is \
                      written to a result file and summarised per origin. To count how many \
                      destinations each origin reaches within a time limit, `accessibility` is \
                      shorter.",
        input_schema: object_schema(
            &[],
            json!({
                "origins": points_schema("Start points. Id prefix `o`.", 200),
                "origins_file": points_file_schema("the origins"),
                "destinations": points_schema("End points. Id prefix `d`. Default: the origins, which gives a square matrix.", 200),
                "destinations_file": points_file_schema("the destinations"),
                "pairwise": {"type": "boolean", "description": "Calculate only origins[i] to destinations[i]. Both lists need the same length. Default false."},
                "nearest": {"type": "integer", "minimum": 1, "maximum": 50, "description": "Return only this many nearest destinations (by travel time) for each origin."},
                "profile": profile_schema(),
                "departure_time": departure_schema(),
                "max_snap_distance_m": snap_schema(),
                "detail": detail_schema()
            }),
        ),
        output_schema: out_schema(json!({
            "profile": {"type": "string"},
            "origins": {"type": "array", "items": {"type": "string"}, "description": "Row ids of the tables."},
            "destinations": {"type": "array", "items": {"type": "string"}, "description": "Column ids of the tables."},
            "duration_s": {"type": "array", "description": "duration_s[i][j] is the travel time from origins[i] to destinations[j] in seconds. Null when there is no route.", "items": {"type": "array", "items": {"type": ["number", "null"]}}},
            "distance_m": {"type": "array", "description": "Same layout as `duration_s`, in metres.", "items": {"type": "array", "items": {"type": ["number", "null"]}}},
            "pairs": {
                "type": "array",
                "description": "Present with `pairwise`.",
                "items": {"type": "object", "required": ["origin", "destination"], "properties": {"origin": {"type": "string"}, "destination": {"type": "string"}, "duration_s": {"type": ["number", "null"]}, "distance_m": {"type": ["number", "null"]}, "error": {"type": "string"}}}
            },
            "rows": {
                "type": "array",
                "description": "Present with `nearest` or for a large matrix: one row per origin.",
                "items": {
                    "type": "object",
                    "required": ["origin", "reachable"],
                    "properties": {
                        "origin": {"type": "string"},
                        "reachable": {"type": "integer", "description": "Destinations with a route."},
                        "nearest": {"type": "array", "items": {"type": "object", "required": ["destination", "duration_s", "distance_m"], "properties": {"destination": {"type": "string"}, "duration_s": {"type": "number"}, "distance_m": {"type": "number"}}}},
                        "mean_duration_s": {"type": "number"}
                    }
                }
            },
            "cell_count": {"type": "integer"},
            "unreachable_count": {"type": "integer"},
            "engine": {"type": "object"}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: None,
        run,
    }
}

fn plain_returns() -> Value {
    json!({
        "geometry": "none", "segment_rows": false, "road_type_breakdown": [],
        "surface_breakdown": [], "penalty_breakdown": false, "explain_cost_derivation": false,
    })
}

fn rounded(value: &Value) -> Value {
    value
        .as_f64()
        .map_or(Value::Null, |number| json!(number.round()))
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let detailed = is_detailed(&args);
        let origins = points_from(ctx, &args, "origins", "o", MAX_POINTS, true)?;
        let mut destinations = points_from(ctx, &args, "destinations", "d", MAX_POINTS, false)?;
        let square = destinations.is_empty();
        if square {
            destinations = origins.clone();
        }
        check_bounds(ctx, &origins).await?;
        check_bounds(ctx, &destinations).await?;
        let profile = ctx.resolve_profile(&args).await?;
        let pairwise = flag(&args, "pairwise");

        if pairwise {
            if origins.len() != destinations.len() || square {
                return Err(ToolError::new(format!(
                    "`pairwise` needs `origins` and `destinations` of the same length; got {} \
                     and {}.",
                    origins.len(),
                    if square { 0 } else { destinations.len() }
                )));
            }
            let pairs = origins
                .iter()
                .zip(&destinations)
                .enumerate()
                .map(|(index, (origin, destination))| {
                    json!({
                        "pair_id": format!("pair{}", index + 1),
                        "origin": origin.labeled(),
                        "destination": destination.labeled(),
                    })
                })
                .collect::<Vec<_>>();
            let mut request = Map::new();
            request.insert("pairs".to_string(), Value::Array(pairs));
            request.insert("snap".to_string(), snap_options(&args));
            request.insert("returns".to_string(), plain_returns());
            if let Some(time) = text(&args, "departure_time") {
                request.insert("departure_time".to_string(), json!(time));
            }
            let body = json!({"profile_id": profile, "request": request});
            let reply = ctx.api("POST", "/v1/od", Some(&body)).await?;
            let result = &reply["result"];
            let rows = result["pairs"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|pair| {
                    let mut row = json!({
                        "origin": pair["origin_id"],
                        "destination": pair["destination_id"],
                        "duration_s": rounded(&pair["total_travel_time_s"]),
                        "distance_m": pair["total_distance_m"],
                    });
                    if let Some(error) = pair["error"].as_str() {
                        row["error"] = json!(error);
                    }
                    row
                })
                .collect::<Vec<_>>();
            let total = rows.len();
            let failed = result["failed_count"].as_u64().unwrap_or(0);
            let total_duration = rows
                .iter()
                .filter_map(|row| row["duration_s"].as_f64())
                .sum::<f64>();
            let total_distance = rows
                .iter()
                .filter_map(|row| row["distance_m"].as_f64())
                .sum::<f64>();
            let full = json!({"profile": reply["service"]["profile_id"], "pairs": rows});
            let (kept, omitted) = fit_rows(rows, ctx.budget());
            let mut out = json!({
                "summary": format!(
                    "{total} pairs with profile {}: {} routed, {failed} without a route. Sum of \
                     the routed pairs: {}, {}.",
                    reply["service"]["profile_id"].as_str().unwrap_or("?"),
                    total as u64 - failed,
                    distance_text(total_distance),
                    duration_text(total_duration)
                ),
                "profile": reply["service"]["profile_id"],
                "pairs": kept,
                "cell_count": total,
                "unreachable_count": failed,
            });
            let mut link = None;
            if omitted > 0 {
                link = ctx
                    .server
                    .0
                    .results
                    .write(ctx.tool_name, false, &full, "All pair results");
                out["truncated"] = json!(true);
                out["hint"] = json!(format!(
                    "{omitted} of {total} pairs are only in the result file."
                ));
            }
            return Ok(ToolOutput::new(out).with_link(link));
        }

        let cells = origins.len() * destinations.len();
        if cells > MAX_CELLS {
            return Err(ToolError::new(format!(
                "{} origins x {} destinations = {cells} cells; one call computes at most \
                 {MAX_CELLS}. Split the origins over several calls, or use `accessibility` to \
                 count destinations within a time limit without the full matrix.",
                origins.len(),
                destinations.len()
            )));
        }
        let mut origin_doc = Map::new();
        origin_doc.insert(
            "points".to_string(),
            origins.iter().map(|point| point.labeled()).collect(),
        );
        origin_doc.insert("snap".to_string(), snap_options(&args));
        origin_doc.insert("returns".to_string(), plain_returns());
        if let Some(time) = text(&args, "departure_time") {
            origin_doc.insert("departure_time".to_string(), json!(time));
        }
        // Destination ids must not collide with origin ids inside one request.
        let body = json!({
            "profile_id": profile,
            "request": {
                "origins": origin_doc,
                "destinations": {
                    "points": destinations.iter().map(|point| point.labeled()).collect::<Vec<_>>(),
                    "snap": snap_options(&args),
                },
            }
        });
        let reply = ctx.api("POST", "/v1/matrix", Some(&body)).await?;
        let result = &reply["result"];
        let origin_index: BTreeMap<&str, usize> = origins
            .iter()
            .enumerate()
            .map(|(index, point)| (point.id.as_str(), index))
            .collect();
        let destination_index: BTreeMap<&str, usize> = destinations
            .iter()
            .enumerate()
            .map(|(index, point)| (point.id.as_str(), index))
            .collect();
        let mut durations = vec![vec![Value::Null; destinations.len()]; origins.len()];
        let mut distances = vec![vec![Value::Null; destinations.len()]; origins.len()];
        let mut errors: Vec<String> = Vec::new();
        for cell in result["cells"].as_array().into_iter().flatten() {
            let (Some(&row), Some(&column)) = (
                cell["origin_id"]
                    .as_str()
                    .and_then(|id| origin_index.get(id)),
                cell["destination_id"]
                    .as_str()
                    .and_then(|id| destination_index.get(id)),
            ) else {
                continue;
            };
            durations[row][column] = rounded(&cell["total_travel_time_s"]);
            distances[row][column] = cell["total_distance_m"].clone();
            if let Some(error) = cell["error"].as_str()
                && errors.len() < 3
                && !errors.iter().any(|known| known == error)
            {
                errors.push(error.to_string());
            }
        }
        let unreachable = durations
            .iter()
            .flatten()
            .filter(|value| value.is_null())
            .count();
        let profile_id = reply["service"]["profile_id"]
            .as_str()
            .unwrap_or("?")
            .to_string();

        // Fastest and slowest pair, leaving out the zero diagonal of a square matrix.
        let mut fastest: Option<(f64, usize, usize)> = None;
        let mut slowest: Option<(f64, usize, usize)> = None;
        for (row, values) in durations.iter().enumerate() {
            for (column, value) in values.iter().enumerate() {
                let Some(duration) = value.as_f64() else {
                    continue;
                };
                if square && row == column {
                    continue;
                }
                if fastest.is_none_or(|(best, _, _)| duration < best) {
                    fastest = Some((duration, row, column));
                }
                if slowest.is_none_or(|(worst, _, _)| duration > worst) {
                    slowest = Some((duration, row, column));
                }
            }
        }
        let mut summary = format!(
            "{} x {} matrix with profile {profile_id}.",
            origins.len(),
            destinations.len()
        );
        if let (Some((fast, fr, fc)), Some((slow, sr, sc))) = (fastest, slowest) {
            summary.push_str(&format!(
                " Fastest pair {} to {}: {} ({}). Slowest {} to {}: {} ({}).",
                origins[fr].id,
                destinations[fc].id,
                duration_text(fast),
                distance_text(distances[fr][fc].as_f64().unwrap_or(0.0)),
                origins[sr].id,
                destinations[sc].id,
                duration_text(slow),
                distance_text(distances[sr][sc].as_f64().unwrap_or(0.0)),
            ));
        }
        if unreachable > 0 {
            summary.push_str(&format!(" {unreachable} of {cells} cells have no route."));
        }

        let origin_ids = origins
            .iter()
            .map(|point| point.id.clone())
            .collect::<Vec<_>>();
        let destination_ids = destinations
            .iter()
            .map(|point| point.id.clone())
            .collect::<Vec<_>>();
        let mut out = json!({
            "summary": summary,
            "profile": profile_id,
            "cell_count": cells,
            "unreachable_count": unreachable,
        });
        if !errors.is_empty() {
            out["warnings"] = json!(errors);
            out["hint"] = json!(
                "Points in `warnings` did not attach to the network; their cells are null. \
                 Check them with `locate`, move them, or raise `max_snap_distance_m`."
            );
        }
        if detailed {
            out["engine"] = json!({
                "batch_engine": reply["service"]["batch_engine"],
                "traffic": reply["service"]["traffic"],
            });
        }
        let nearest = integer(&args, "nearest").map(|n| n as usize);
        let tables = json!({
            "profile": out["profile"],
            "origins": origin_ids,
            "destinations": destination_ids,
            "duration_s": durations,
            "distance_m": distances,
        });
        // About 7 characters per number, two tables.
        let fits_inline = cells * 14 <= ctx.budget();
        let mut link = None;
        if nearest.is_none() && fits_inline {
            for key in ["origins", "destinations", "duration_s", "distance_m"] {
                out[key] = tables[key].clone();
            }
        } else {
            let keep = nearest.unwrap_or(1);
            let rows = origins
                .iter()
                .enumerate()
                .map(|(row, origin)| {
                    let mut reached = durations[row]
                        .iter()
                        .enumerate()
                        .filter(|(column, _)| !(square && *column == row))
                        .filter_map(|(column, value)| {
                            value.as_f64().map(|duration| (duration, column))
                        })
                        .collect::<Vec<_>>();
                    reached.sort_by(|a, b| a.0.total_cmp(&b.0));
                    let mean = if reached.is_empty() {
                        Value::Null
                    } else {
                        json!(
                            (reached.iter().map(|(duration, _)| duration).sum::<f64>()
                                / reached.len() as f64)
                                .round()
                        )
                    };
                    let mut entry = json!({
                        "origin": origin.id,
                        "reachable": reached.len(),
                        "nearest": reached.iter().take(keep).map(|(duration, column)| json!({
                            "destination": destinations[*column].id,
                            "duration_s": duration,
                            "distance_m": distances[row][*column],
                        })).collect::<Vec<_>>(),
                    });
                    if !mean.is_null() {
                        entry["mean_duration_s"] = mean;
                    }
                    entry
                })
                .collect::<Vec<_>>();
            let total = rows.len();
            let (kept, omitted) = fit_rows(rows, ctx.budget());
            out["rows"] = Value::Array(kept);
            if nearest.is_none() || omitted > 0 {
                link = ctx.server.0.results.write(
                    ctx.tool_name,
                    false,
                    &tables,
                    "Full matrix: origins, destinations, duration_s and distance_m tables",
                );
                out["truncated"] = json!(true);
                out["hint"] = json!(if omitted > 0 {
                    format!(
                        "{omitted} of {total} origin rows are left out; the full matrix is in \
                         the result file. Use fewer origins for inline rows."
                    )
                } else {
                    format!(
                        "The {cells}-cell matrix is in the result file; `rows` gives the nearest \
                         destination of each origin. Set `nearest` to get more per origin, or \
                         use at most {} cells to get the tables inline.",
                        ctx.budget() / 14
                    )
                });
            }
        }
        Ok(ToolOutput::new(out).with_link(link))
    })
}
