//! `locate`: where points attach to the network.

use serde_json::{Value, json};

use crate::input::{
    check_bounds, detail_schema, integer, is_detailed, object_schema, parse_points, points_schema,
    profile_schema, snap_options, snap_schema,
};
use crate::output::{drop_nulls, out_schema, round};
use crate::tools::{Access, Tool, ToolContext, ToolFuture, ToolOutput};

const MAX_POINTS: usize = 100;

pub(crate) fn tool() -> Tool {
    Tool {
        name: "locate",
        title: "Snap points to the network",
        description: "Finds the nearest road for each point: the snapped position, the distance \
                      to it in metres, and the road name, class and speed for the profile. Use \
                      it to check that a coordinate is on a usable road before routing, to \
                      explain a failed route (a point too far from the network, or on a road the \
                      mode cannot use), or to get the name of the road at a location. This is \
                      not a geocoder: it takes coordinates, not addresses.",
        input_schema: object_schema(
            &["points"],
            json!({
                "points": points_schema("The points to snap. Id prefix `p`.", MAX_POINTS),
                "profile": profile_schema(),
                "candidates": {"type": "integer", "minimum": 1, "maximum": 5, "description": "Nearest roads to return for each point. Default 1."},
                "max_snap_distance_m": snap_schema(),
                "detail": detail_schema()
            }),
        ),
        output_schema: out_schema(json!({
            "profile": {"type": "string"},
            "points": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["id", "snapped"],
                    "properties": {
                        "id": {"type": "string"},
                        "snapped": {"type": "boolean", "description": "False when no usable road is within the snap distance."},
                        "location": {"type": "array", "items": {"type": "number"}, "description": "Snapped [lon, lat]."},
                        "snap_distance_m": {"type": "number"},
                        "road": {"type": "string", "description": "Name of the nearest road, or its class when it has no name."},
                        "road_class": {"type": "string"},
                        "speed_kph": {"type": ["number", "null"], "description": "Profile speed on the road. Null when the profile cannot use it."},
                        "usable": {"type": "boolean", "description": "Whether the profile can travel on the nearest road."},
                        "nearest": {"type": "array", "items": {"type": "object"}}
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

fn road_row(segment: &Value, detailed: bool) -> Value {
    let edge = &segment["edges"][0];
    let name = edge["name"]
        .as_str()
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| format!("unnamed {}", edge["highway"].as_str().unwrap_or("road")));
    let mut row = json!({
        "road": name,
        "road_class": edge["highway"],
        "distance_m": round(segment["distance_m"].as_f64().unwrap_or(0.0), 1),
        "location": [round(segment["lon"].as_f64().unwrap_or(0.0), 6), round(segment["lat"].as_f64().unwrap_or(0.0), 6)],
        "speed_kph": edge["speed_kph"].as_f64().map(|speed| round(speed, 1)),
        "usable": !edge["travel_time_s"].is_null(),
    });
    if detailed {
        row["way_id"] = edge["way_id"].clone();
        row["edge_id"] = edge["edge_id"].clone();
        row["oneway"] = edge["oneway"].clone();
        row["surface"] = edge["surface"].clone();
        row["max_speed_kph"] = edge["max_speed_kph"].clone();
        row["length_m"] = edge["length_m"].clone();
    }
    drop_nulls(row)
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let detailed = is_detailed(&args);
        let points = parse_points(args.get("points"), "p", "points")?;
        check_bounds(ctx, &points).await?;
        let profile = ctx.resolve_profile(&args).await?;
        let count = integer(&args, "candidates").unwrap_or(1);
        let body = json!({
            "profile_id": profile,
            "request": {
                "points": points.iter().map(|point| point.labeled()).collect::<Vec<_>>(),
                "snap": snap_options(&args),
                "count": count,
            }
        });
        let reply = ctx.api("POST", "/v1/locate", Some(&body)).await?;
        let mut unsnapped = 0;
        let rows = reply["result"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .iter()
            .map(|located| {
                let candidate = &located["candidates"][0];
                let nearest = located["nearest"].as_array().cloned().unwrap_or_default();
                let mut row = json!({"id": located["point_id"], "snapped": !candidate.is_null()});
                if candidate.is_null() {
                    unsnapped += 1;
                } else {
                    row["location"] = json!([
                        round(candidate["snapped_lon"].as_f64().unwrap_or(0.0), 6),
                        round(candidate["snapped_lat"].as_f64().unwrap_or(0.0), 6)
                    ]);
                    row["snap_distance_m"] = json!(round(
                        candidate["snap_distance_m"].as_f64().unwrap_or(0.0),
                        1
                    ));
                }
                if let Some(first) = nearest.first() {
                    let road = road_row(first, false);
                    row["road"] = road["road"].clone();
                    row["road_class"] = road["road_class"].clone();
                    row["speed_kph"] = road.get("speed_kph").cloned().unwrap_or(Value::Null);
                    row["usable"] = road["usable"].clone();
                }
                if count > 1 || detailed {
                    row["nearest"] = nearest
                        .iter()
                        .map(|segment| road_row(segment, detailed))
                        .collect();
                }
                row
            })
            .collect::<Vec<_>>();
        let summary = if rows.len() == 1 {
            let row = &rows[0];
            if row["snapped"] == true {
                format!(
                    "Point `{}` snaps {} m away to {} ({}).",
                    row["id"].as_str().unwrap_or("?"),
                    row["snap_distance_m"],
                    row["road"].as_str().unwrap_or("a road"),
                    row["road_class"].as_str().unwrap_or("?")
                )
            } else {
                format!(
                    "Point `{}` does not snap: no usable road within the snap distance.",
                    row["id"].as_str().unwrap_or("?")
                )
            }
        } else {
            format!(
                "{} of {} points snap to the network.",
                rows.len() - unsnapped,
                rows.len()
            )
        };
        let mut out = json!({
            "summary": summary,
            "profile": reply["service"]["profile_id"],
            "points": rows,
        });
        if unsnapped > 0 {
            out["hint"] = json!(
                "Points with `snapped: false` are farther than `max_snap_distance_m` from a road \
                 that the profile can use. Raise `max_snap_distance_m`, move the point, or use \
                 another profile."
            );
        }
        Ok(ToolOutput::new(out))
    })
}
