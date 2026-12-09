//! `elevation`: heights from the DEM of the dataset.

use serde_json::{Value, json};

use crate::input::{number, object_schema, parse_points, points_schema};
use crate::output::{out_schema, round};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

pub(crate) fn tool() -> Tool {
    Tool {
        name: "elevation",
        title: "Heights at points or along a line",
        description: "Samples the elevation raster of the dataset at points, or along the line \
                      through them at a fixed interval with `resample_distance_m`. Returns \
                      heights in metres, the minimum and maximum, and the ascent and descent \
                      along the line. Works only when the dataset was imported with a DEM; \
                      otherwise it returns an error that says so. For the climb of a route, \
                      `route` with `include_elevation` is shorter.",
        input_schema: object_schema(
            &["points"],
            json!({
                "points": points_schema("The points, or the vertices of a line in order. Id prefix `p`.", 500),
                "resample_distance_m": {"type": "number", "minimum": 1, "maximum": 100000, "description": "Treat the points as a line and sample it at this interval."}
            }),
        ),
        output_schema: out_schema(json!({
            "heights_m": {"type": "array", "items": {"type": ["number", "null"]}, "description": "One height per point (or per sample). Null outside the raster."},
            "min_m": {"type": ["number", "null"]},
            "max_m": {"type": ["number", "null"]},
            "ascent_m": {"type": "number"},
            "descent_m": {"type": "number"},
            "sample_count": {"type": "integer"},
            "vertical_datum": {"type": ["string", "null"]}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: None,
        run,
    }
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let points = parse_points(args.get("points"), "p", "points")?;
        let mut body = json!({
            "points": points.iter().map(|point| point.lon_lat()).collect::<Vec<_>>(),
        });
        if let Some(interval) = number(&args, "resample_distance_m") {
            body["resample_distance_m"] = json!(interval);
        }
        let reply = ctx.api("POST", "/v1/height", Some(&body)).await.map_err(|error| {
            ToolError::new(format!(
                "{} Heights need a dataset that was imported with a DEM (`dataset import --dem`).",
                error.message
            ))
        })?;
        let heights = reply["result"]["heights"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let known = heights.iter().filter_map(Value::as_f64).collect::<Vec<_>>();
        let (mut ascent, mut descent) = (0.0, 0.0);
        for pair in known.windows(2) {
            let change = pair[1] - pair[0];
            if change > 0.0 {
                ascent += change;
            } else {
                descent -= change;
            }
        }
        let min = known.iter().copied().fold(f64::INFINITY, f64::min);
        let max = known.iter().copied().fold(f64::NEG_INFINITY, f64::max);
        let total = heights.len();
        let limit = (ctx.budget() / 8).max(50);
        let shown = heights
            .iter()
            .take(limit)
            .map(|height| {
                height
                    .as_f64()
                    .map_or(Value::Null, |height| json!(round(height, 1)))
            })
            .collect::<Vec<_>>();
        let mut out = json!({
            "summary": if known.is_empty() {
                "No height is known at these points: they are outside the elevation raster.".to_string()
            } else {
                format!(
                    "{} of {total} samples have a height: {} to {} m, ascent {} m, descent {} m along the sequence.",
                    known.len(), round(min, 1), round(max, 1), round(ascent, 1), round(descent, 1)
                )
            },
            "heights_m": shown,
            "min_m": if known.is_empty() { Value::Null } else { json!(round(min, 1)) },
            "max_m": if known.is_empty() { Value::Null } else { json!(round(max, 1)) },
            "ascent_m": round(ascent, 1),
            "descent_m": round(descent, 1),
            "sample_count": total,
            "vertical_datum": reply["service"]["vertical_datum"],
        });
        if total > limit {
            out["truncated"] = json!(true);
            out["hint"] = json!(format!(
                "The first {limit} of {total} heights are listed. Use a larger \
                 `resample_distance_m` or fewer points to get all of them."
            ));
        }
        Ok(ToolOutput::new(out))
    })
}
