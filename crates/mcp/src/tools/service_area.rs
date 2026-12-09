//! `service_area`: the area reachable within a time or a distance.

use serde_json::{Map, Value, json};

use crate::input::{
    check_bounds, departure_schema, detail_schema, flag, is_detailed, object_schema, parse_points,
    points_schema, profile_schema, snap_options, snap_schema, text,
};
use crate::output::{distance_text, duration_text, out_schema, round};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

const MAX_ORIGINS: usize = 50;
/// Inline polygons above this many vertices in total go to the file only.
const MAX_INLINE_POLYGON_POINTS: usize = 400;

pub(crate) fn tool() -> Tool {
    Tool {
        name: "service_area",
        title: "Area reachable within a limit",
        description: "Calculates the isochrone: the area that can be reached from the origins \
                      within each travel time (`within_minutes`) or network distance \
                      (`within_meters`). Returns the area in km2 and the reachable road length \
                      for each limit, and writes the polygons to a GeoJSON result file. Use it \
                      for catchment areas, delivery zones and coverage maps. `direction: \
                      \"to_origins\"` gives the area from which the origins can be reached. To \
                      count known points inside the reach, use `accessibility`. For public \
                      transport, use `transit_reach`.",
        input_schema: object_schema(
            &["origins"],
            json!({
                "origins": points_schema("Centre points. Id prefix `o`.", MAX_ORIGINS),
                "within_minutes": {"type": "array", "minItems": 1, "maxItems": 8, "items": {"type": "number", "minimum": 0.5, "maximum": 600}, "description": "Travel time limits in minutes, for example [5, 10, 15]. Give this or `within_meters`."},
                "within_meters": {"type": "array", "minItems": 1, "maxItems": 8, "items": {"type": "number", "minimum": 50, "maximum": 500000}, "description": "Network distance limits in metres."},
                "profile": profile_schema(),
                "direction": {"type": "string", "enum": ["from_origins", "to_origins"], "description": "Default `from_origins`."},
                "separate_origins": {"type": "boolean", "description": "One area per origin instead of one merged area. Default false."},
                "departure_time": departure_schema(),
                "include_geometry": {"type": "boolean", "description": "Also return the polygons inline when they are small. They are always in the result file. Default false."},
                "max_snap_distance_m": snap_schema(),
                "detail": detail_schema()
            }),
        ),
        output_schema: out_schema(json!({
            "profile": {"type": "string"},
            "metric": {"type": "string", "enum": ["minutes", "meters"]},
            "areas": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["limit", "area_km2", "reachable_road_km"],
                    "properties": {
                        "limit": {"type": "number", "description": "In the unit of `metric`."},
                        "origin": {"type": "string", "description": "Present with `separate_origins`."},
                        "area_km2": {"type": "number", "description": "Area of the polygon. With several limits each area includes the smaller ones."},
                        "reachable_road_km": {"type": "number"},
                        "polygon": {"type": "object", "description": "GeoJSON geometry, with `include_geometry`."}
                    }
                }
            },
            "skipped_origins": {"type": "integer"}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: None,
        run,
    }
}

/// Area of a GeoJSON Polygon or MultiPolygon in square metres, on a local
/// equal-area approximation around the polygon's own latitude.
pub(crate) fn polygon_area_m2(geometry: &Value) -> f64 {
    fn ring_area(ring: &Value) -> f64 {
        let Some(points) = ring.as_array() else {
            return 0.0;
        };
        if points.len() < 4 {
            return 0.0;
        }
        let lat0 = points
            .iter()
            .filter_map(|point| point[1].as_f64())
            .sum::<f64>()
            / points.len() as f64;
        let metres_per_degree = 111_320.0;
        let scale_x = metres_per_degree * lat0.to_radians().cos();
        let mut twice = 0.0;
        for pair in points.windows(2) {
            let (x1, y1) = (
                pair[0][0].as_f64().unwrap_or(0.0) * scale_x,
                pair[0][1].as_f64().unwrap_or(0.0) * metres_per_degree,
            );
            let (x2, y2) = (
                pair[1][0].as_f64().unwrap_or(0.0) * scale_x,
                pair[1][1].as_f64().unwrap_or(0.0) * metres_per_degree,
            );
            twice += x1 * y2 - x2 * y1;
        }
        (twice / 2.0).abs()
    }
    fn polygon_area(rings: &Value) -> f64 {
        let Some(rings) = rings.as_array() else {
            return 0.0;
        };
        let outer = rings.first().map(ring_area).unwrap_or(0.0);
        let holes = rings.iter().skip(1).map(ring_area).sum::<f64>();
        (outer - holes).max(0.0)
    }
    match geometry["type"].as_str() {
        Some("Polygon") => polygon_area(&geometry["coordinates"]),
        Some("MultiPolygon") => geometry["coordinates"]
            .as_array()
            .map(|polygons| polygons.iter().map(polygon_area).sum())
            .unwrap_or(0.0),
        _ => 0.0,
    }
}

pub(crate) fn vertex_count(geometry: &Value) -> usize {
    fn count(value: &Value) -> usize {
        match value.as_array() {
            Some(items) if items.first().is_some_and(Value::is_number) => 1,
            Some(items) => items.iter().map(count).sum(),
            None => 0,
        }
    }
    count(&geometry["coordinates"])
}

/// Rounds every coordinate to 5 decimals.
pub(crate) fn compact_geometry(geometry: &Value) -> Value {
    fn walk(value: &Value) -> Value {
        match value {
            Value::Array(items) if items.first().is_some_and(Value::is_number) => json!([
                round(items[0].as_f64().unwrap_or(0.0), 5),
                round(items[1].as_f64().unwrap_or(0.0), 5)
            ]),
            Value::Array(items) => Value::Array(items.iter().map(walk).collect()),
            other => other.clone(),
        }
    }
    json!({"type": geometry["type"], "coordinates": walk(&geometry["coordinates"])})
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let detailed = is_detailed(&args);
        let origins = parse_points(args.get("origins"), "o", "origins")?;
        check_bounds(ctx, &origins).await?;
        let minutes = args["within_minutes"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let meters = args["within_meters"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let (limits, by_time) = match (minutes.is_empty(), meters.is_empty()) {
            (false, true) => (minutes, true),
            (true, false) => (meters, false),
            _ => {
                return Err(ToolError::new(
                    "Give exactly one of `within_minutes` (for example [5, 10]) and \
                     `within_meters` (for example [1000, 2000]).",
                ));
            }
        };
        let profile = ctx.resolve_profile(&args).await?;
        let separate = flag(&args, "separate_origins");
        let mut request = Map::new();
        request.insert("analysis_id".to_string(), json!("service_area"));
        request.insert(
            "origins".to_string(),
            origins.iter().map(|point| point.labeled()).collect(),
        );
        request.insert(
            "thresholds".to_string(),
            limits
                .iter()
                .filter_map(Value::as_f64)
                .map(|limit| {
                    json!({
                        "limit": if by_time { limit * 60.0 } else { limit },
                        "metric": if by_time { "travel_time_s" } else { "distance_m" },
                    })
                })
                .collect(),
        );
        request.insert("snap".to_string(), snap_options(&args));
        request.insert("output_mode".to_string(), json!("polygon"));
        request.insert("band_mode".to_string(), json!("cumulative"));
        request.insert(
            "multi_origin_mode".to_string(),
            json!(if separate { "overlap" } else { "merge" }),
        );
        request.insert(
            "direction".to_string(),
            json!(if text(&args, "direction") == Some("to_origins") {
                "inbound"
            } else {
                "outbound"
            }),
        );
        request.insert(
            "returns".to_string(),
            json!({"geometry": true, "attributes": true, "per_threshold_summary": true, "segments": false}),
        );
        if let Some(time) = text(&args, "departure_time") {
            request.insert("departure_time".to_string(), json!(time));
        }
        let body = json!({"profile_id": profile, "request": request});
        let reply = ctx.api("POST", "/v1/service-area", Some(&body)).await?;
        let result = &reply["result"];
        let profile_id = reply["service"]["profile_id"]
            .as_str()
            .unwrap_or("?")
            .to_string();

        let mut features = result["features"].as_array().cloned().unwrap_or_default();
        features.sort_by(|a, b| {
            a["threshold_limit"]
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&b["threshold_limit"].as_f64().unwrap_or(0.0))
        });
        let unit = |limit: f64| {
            if by_time {
                round(limit / 60.0, 2)
            } else {
                limit
            }
        };
        let inline_points = features
            .iter()
            .map(|feature| vertex_count(&feature["geometry"]))
            .sum::<usize>();
        let inline = flag(&args, "include_geometry") && inline_points <= MAX_INLINE_POLYGON_POINTS;
        let mut geojson_features = Vec::new();
        let areas = features
            .iter()
            .filter(|feature| feature["geometry"].is_object())
            .map(|feature| {
                let limit = unit(feature["threshold_limit"].as_f64().unwrap_or(0.0));
                let area_km2 = round(polygon_area_m2(&feature["geometry"]) / 1e6, 2);
                let road_km = round(
                    feature["reachable_network_length_m"]
                        .as_f64()
                        .unwrap_or(0.0)
                        / 1000.0,
                    1,
                );
                let mut row = json!({
                    "limit": limit,
                    "area_km2": area_km2,
                    "reachable_road_km": road_km,
                });
                if let Some(origin) = feature["origin_id"].as_str() {
                    row["origin"] = json!(origin);
                }
                let geometry = compact_geometry(&feature["geometry"]);
                geojson_features.push(json!({
                    "type": "Feature",
                    "geometry": geometry,
                    "properties": {
                        "limit": limit,
                        "metric": if by_time { "minutes" } else { "meters" },
                        "origin": feature["origin_id"],
                        "area_km2": area_km2,
                        "reachable_road_km": road_km,
                        "profile": profile_id,
                    }
                }));
                if inline {
                    row["polygon"] = geometry;
                }
                row
            })
            .collect::<Vec<_>>();
        if areas.is_empty() {
            return Err(ToolError::new(
                "No area was produced: no origin attached to a road that the profile can use. \
                 Check the origins with `locate`, raise `max_snap_distance_m`, or use another \
                 profile.",
            ));
        }
        let text_rows = areas
            .iter()
            .map(|area| {
                let limit = area["limit"].as_f64().unwrap_or(0.0);
                format!(
                    "{}{}: {} km2, {} of roads",
                    area["origin"]
                        .as_str()
                        .map(|origin| format!("{origin} "))
                        .unwrap_or_default(),
                    if by_time {
                        duration_text(limit * 60.0)
                    } else {
                        distance_text(limit)
                    },
                    area["area_km2"],
                    distance_text(area["reachable_road_km"].as_f64().unwrap_or(0.0) * 1000.0),
                )
            })
            .collect::<Vec<_>>();
        let shown = text_rows
            .iter()
            .take(6)
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        let mut out = json!({
            "summary": format!(
                "Reach with profile {profile_id} from {} origin(s): {shown}{}.",
                origins.len(),
                if text_rows.len() > 6 { "; ..." } else { "" }
            ),
            "profile": profile_id,
            "metric": if by_time { "minutes" } else { "meters" },
            "areas": areas,
        });
        let skipped = result["skipped_origin_count"].as_u64().unwrap_or(0);
        if skipped > 0 || detailed {
            out["skipped_origins"] = json!(skipped);
        }
        if skipped > 0 {
            out["warnings"] = json!([format!(
                "{skipped} origin(s) did not attach to the network and are not in the areas."
            )]);
        }
        if flag(&args, "include_geometry") && !inline {
            out["hint"] = json!(format!(
                "The polygons have {inline_points} points and are in the GeoJSON file only."
            ));
        }
        let link = ctx.server.0.results.write(
            ctx.tool_name,
            true,
            &json!({"type": "FeatureCollection", "features": geojson_features}),
            "Service area polygons as GeoJSON, one feature per limit",
        );
        Ok(ToolOutput::new(out).with_link(link))
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::polygon_area_m2;

    #[test]
    fn polygon_area_subtracts_holes() {
        // About 0.01 degree squares at 53 N: 668 m x 1113 m.
        let square = json!({"type": "Polygon", "coordinates": [
            [[6.50, 53.20], [6.51, 53.20], [6.51, 53.21], [6.50, 53.21], [6.50, 53.20]]
        ]});
        let area = polygon_area_m2(&square);
        assert!((area - 743_000.0).abs() < 10_000.0, "{area}");
        let with_hole = json!({"type": "Polygon", "coordinates": [
            [[6.50, 53.20], [6.51, 53.20], [6.51, 53.21], [6.50, 53.21], [6.50, 53.20]],
            [[6.502, 53.202], [6.507, 53.202], [6.507, 53.207], [6.502, 53.207], [6.502, 53.202]]
        ]});
        assert!((polygon_area_m2(&with_hole) - area * 0.75).abs() < 5_000.0);
    }
}
