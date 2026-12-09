//! `match_trace`: snap a GPS trace to the roads it travelled.

use serde_json::{Value, json};

use crate::input::{
    check_bounds, detail_schema, flag, is_detailed, number, object_schema, points_file_schema,
    points_from, points_schema, profile_schema,
};
use crate::output::{compact_line, distance_text, out_schema, round};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

const MAX_POINTS: usize = 20_000;

pub(crate) fn tool() -> Tool {
    Tool {
        name: "match_trace",
        title: "Match a GPS trace to roads",
        description: "Map matching: takes GPS positions in travel order and finds the roads \
                      that were driven, cycled or walked. Returns the matched distance, how \
                      many positions matched, the gaps and a confidence value, and writes the \
                      matched line to a GeoJSON result file. Use it to clean a recorded track \
                      or to measure the distance actually travelled. The positions are in \
                      order; noise of some tens of metres is fine.",
        input_schema: object_schema(
            &[],
            json!({
                "points": points_schema("GPS positions in travel order. Id prefix `p`.", 500),
                "points_file": points_file_schema("the GPS positions in travel order"),
                "timestamps_s": {"type": "array", "items": {"type": "number"}, "description": "Time of each position in seconds on one axis, same length as the points. Improves the match."},
                "gps_accuracy_m": {"type": "number", "minimum": 1, "maximum": 200, "description": "Typical position error in metres. Default 10."},
                "profile": profile_schema(),
                "include_geometry": {"type": "boolean", "description": "Also return the matched line inline when it is short. Default false."},
                "detail": detail_schema()
            }),
        ),
        output_schema: out_schema(json!({
            "profile": {"type": "string"},
            "matched_points": {"type": "integer"},
            "point_count": {"type": "integer"},
            "distance_m": {"type": "number"},
            "confidence": {"type": "number", "description": "Model fit between 0 and 1. It is not a probability."},
            "parts": {"type": "integer", "description": "Number of separate matched stretches. More than 1 means the trace has gaps."},
            "gaps": {"type": "array", "items": {"type": "object", "properties": {"before_point": {"type": "integer"}, "reason": {"type": "string"}}}},
            "geometry": {"type": "array", "items": {"type": "array", "items": {"type": "number"}}}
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
        let points = points_from(ctx, &args, "points", "p", MAX_POINTS, true)?;
        if points.len() < 2 {
            return Err(ToolError::new("A trace needs at least 2 positions."));
        }
        check_bounds(ctx, &points).await?;
        let timestamps = args["timestamps_s"].as_array();
        if let Some(timestamps) = timestamps
            && timestamps.len() != points.len()
        {
            return Err(ToolError::new(format!(
                "`timestamps_s` has {} values for {} positions; give one per position or leave \
                 it out.",
                timestamps.len(),
                points.len()
            )));
        }
        let profile = ctx.resolve_profile(&args).await?;
        let observations = points
            .iter()
            .enumerate()
            .map(|(index, point)| {
                let mut observation = json!({"point": point.labeled()});
                if let Some(timestamps) = timestamps {
                    observation["timestamp_s"] = timestamps[index].clone();
                }
                observation
            })
            .collect::<Vec<_>>();
        // The engine default lets a transition search 20 km of network, which
        // exceeds its work limit in a city. Positions of one trace are close
        // together, so the search radius follows the largest gap.
        let largest_gap_m = points
            .windows(2)
            .map(|pair| straight_distance_m(&pair[0], &pair[1]))
            .fold(0.0, f64::max);
        let mut request = json!({
            "trace_id": "trace",
            "observations": observations,
            "max_transition_distance_m": (largest_gap_m * 3.0 + 200.0).clamp(300.0, 20_000.0),
            "max_search_states": 20_000_000,
            "max_transition_states": 2_000_000,
        });
        if let Some(accuracy) = number(&args, "gps_accuracy_m") {
            request["gps_accuracy_m"] = json!(accuracy);
            request["snap"] = json!({"max_distance_m": (accuracy * 5.0).max(50.0)});
        }
        let reply = ctx
            .api(
                "POST",
                "/v1/match",
                Some(&json!({"profile_id": profile, "request": request})),
            )
            .await
            .map_err(|error| {
                if error.message.contains("max_search_states")
                    || error.message.contains("max_transition_states")
                {
                    ToolError::new(format!(
                        "The trace is too sparse to match: the largest gap between positions is \
                         {largest_gap_m:.0} m. Trace matching needs positions about every 5 to \
                         150 m (a GPS log at 1 to 10 s). Send the full log, or use `route` with \
                         `via` points for a few waypoints."
                    ))
                } else {
                    error
                }
            })?;
        let result = &reply["result"];
        let matchings = result["matchings"].as_array().cloned().unwrap_or_default();
        let matched = result["tracepoints"]
            .as_array()
            .map(|points| points.iter().filter(|point| !point.is_null()).count())
            .unwrap_or(0);
        let distance = matchings
            .iter()
            .filter_map(|matching| matching["total_distance_m"].as_f64())
            .sum::<f64>();
        let confidence = matchings
            .iter()
            .filter_map(|matching| matching["confidence"].as_f64())
            .fold(f64::INFINITY, f64::min);
        let confidence = if confidence.is_finite() {
            round(confidence, 3)
        } else {
            0.0
        };
        let gaps = result["gaps"].as_array().cloned().unwrap_or_default();
        let mut out = json!({
            "summary": format!(
                "{matched} of {} positions matched; {} travelled in {} stretch(es); confidence {confidence}.",
                points.len(),
                distance_text(distance),
                matchings.len()
            ),
            "profile": reply["service"]["profile_id"],
            "matched_points": matched,
            "point_count": points.len(),
            "distance_m": distance.round(),
            "confidence": confidence,
            "parts": matchings.len(),
        });
        if !gaps.is_empty() {
            out["gaps"] = gaps
                .iter()
                .take(if detailed { 100 } else { 10 })
                .map(|gap| json!({"before_point": gap["before_observation"], "reason": gap["reason"]}))
                .collect();
        }
        if matchings.is_empty() {
            out["hint"] = json!(
                "Nothing matched. Check the [lon, lat] order, that the positions are in travel \
                 order and on roads that the profile can use, or raise `gps_accuracy_m`."
            );
            return Ok(ToolOutput::new(out));
        }
        let features = matchings
            .iter()
            .map(|matching| {
                json!({
                    "type": "Feature",
                    "geometry": {"type": "LineString", "coordinates": compact_line(&matching["geometry"])},
                    "properties": {
                        "distance_m": matching["total_distance_m"],
                        "confidence": matching["confidence"],
                    }
                })
            })
            .collect::<Vec<_>>();
        if flag(&args, "include_geometry") && matchings.len() == 1 {
            let line = compact_line(&matchings[0]["geometry"]);
            if line.as_array().is_some_and(|points| points.len() <= 300) {
                out["geometry"] = line;
            }
        }
        let link = ctx.server.0.results.write(
            ctx.tool_name,
            true,
            &json!({"type": "FeatureCollection", "features": features}),
            "Matched trace as GeoJSON lines",
        );
        Ok(ToolOutput::new(out).with_link(link))
    })
}

/// Straight-line distance in metres, good enough for gaps of a GPS trace.
fn straight_distance_m(a: &crate::input::Point, b: &crate::input::Point) -> f64 {
    let x = (a.lon - b.lon) * 111_320.0 * ((a.lat + b.lat) / 2.0).to_radians().cos();
    let y = (a.lat - b.lat) * 110_540.0;
    x.hypot(y)
}
