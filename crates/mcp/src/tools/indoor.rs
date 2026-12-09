//! `indoor_route`: routes inside an indoor site and from door to door.

use serde_json::{Map, Value, json};

use crate::input::{detail_schema, flag, is_detailed, object_schema, text};
use crate::output::{compact_line, distance_text, duration_text, out_schema, round};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

fn end_schema(description: &str) -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "description": format!(
            "{description} An indoor end is {{\"site_id\": .., \"poi\": \"name or id\"}}, \
             {{\"site_id\": .., \"space\": \"id\"}} or {{\"site_id\": .., \"lon\": .., \"lat\": .., \
             \"level\": ..}}. A street end is {{\"lon\": .., \"lat\": ..}} without `site_id`."
        ),
        "properties": {
            "site_id": {"type": "string"},
            "poi": {"type": "string"},
            "space": {"type": "string"},
            "lon": {"type": "number"},
            "lat": {"type": "number"},
            "level": {"type": ["string", "number"]}
        }
    })
}

pub(crate) fn tool() -> Tool {
    Tool {
        name: "indoor_route",
        title: "Route inside or between buildings",
        description: "Finds a walking route inside an imported indoor site (a station, a mall, \
                      a hospital) between rooms, POIs or positions on a level, and from door \
                      to door: indoor to a street address, or between two sites, through the \
                      best entrances. Returns the duration, the length, the climb and the \
                      sequence of spaces and vertical connections. `describe_workspace` lists \
                      the indoor sites; the resource `netweevil://indoor/{site_id}` lists the \
                      levels, POIs and entrances of one. `profile` is `walk`, `wheelchair` \
                      (step-free), `fastest`, `bike` or `evacuation`.",
        input_schema: object_schema(
            &["origin", "destination"],
            json!({
                "origin": end_schema("Start."),
                "destination": end_schema("End."),
                "profile": {"type": "string", "enum": ["walk", "wheelchair", "fastest", "bike", "evacuation"], "description": "Indoor profile. Default `walk`."},
                "street_profile": {"type": "string", "description": "Loaded street profile id or mode for the street part of a door-to-door route. Default: the default profile; `foot` is usual."},
                "include_geometry": {"type": "boolean", "description": "Write the route line to a GeoJSON result file. Default false."},
                "detail": detail_schema()
            }),
        ),
        output_schema: out_schema(json!({
            "duration_s": {"type": "number"},
            "length_m": {"type": "number"},
            "climb_m": {"type": "number"},
            "descent_m": {"type": "number"},
            "indoor_duration_s": {"type": "number"},
            "street_duration_s": {"type": "number"},
            "spaces": {"type": "array", "items": {"type": "string"}},
            "steps": {"type": "array", "items": {"type": "object", "properties": {"kind": {"type": "string"}, "level": {"type": ["string", "null"]}, "length_m": {"type": "number"}, "duration_s": {"type": "number"}, "site_id": {"type": "string"}}}},
            "entrances": {"type": "array", "items": {"type": "object"}}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: None,
        run,
    }
}

fn vertical_steps(segments: &Value, detailed: bool) -> Vec<Value> {
    segments
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .filter(|segment| {
            detailed || matches!(segment["type"].as_str(), Some("vertical" | "portal"))
        })
        .map(|segment| {
            json!({
                "kind": segment["kind"],
                "level": segment["level"],
                "length_m": round(segment["length_m"].as_f64().unwrap_or(0.0), 1),
                "duration_s": round(segment["duration_s"].as_f64().unwrap_or(0.0), 0),
            })
        })
        .take(60)
        .collect()
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let detailed = is_detailed(&args);
        let origin = &args["origin"];
        let destination = &args["destination"];
        let site = |end: &Value| end["site_id"].as_str().map(str::to_string);
        let (origin_site, destination_site) = (site(origin), site(destination));
        if origin_site.is_none() && destination_site.is_none() {
            return Err(ToolError::new(
                "Neither end has a `site_id`, so this is a street route: use `route`. \
                 `describe_workspace` lists the indoor sites.",
            ));
        }
        let indoor_profile = text(&args, "profile").unwrap_or("walk");
        let want_geometry = flag(&args, "include_geometry");
        let strip = |end: &Value| {
            let mut object = end.as_object().cloned().unwrap_or_default();
            object.remove("site_id");
            Value::Object(object)
        };
        let mut out;
        #[allow(clippy::needless_late_init)]
        let geometry;
        if origin_site.is_some() && origin_site == destination_site {
            let body = json!({
                "route_id": "indoor",
                "site_id": origin_site,
                "origin": strip(origin),
                "destination": strip(destination),
                "profile": indoor_profile,
            });
            let reply = ctx.api("POST", "/v1/indoor/route", Some(&body)).await?;
            let result = if reply["result"].is_object() {
                &reply["result"]
            } else {
                &reply
            };
            let summary = &result["summary"];
            out = json!({
                "duration_s": round(summary["duration_s"].as_f64().unwrap_or(0.0), 0),
                "length_m": round(summary["length_m"].as_f64().unwrap_or(0.0), 1),
                "climb_m": round(summary["climb_m"].as_f64().unwrap_or(0.0), 1),
                "descent_m": round(summary["descent_m"].as_f64().unwrap_or(0.0), 1),
                "spaces": result["spaces"],
                "steps": vertical_steps(&result["segments"], detailed),
            });
            out["summary"] = json!(format!(
                "Indoor route in `{}`: {}, {} with profile {indoor_profile}.",
                origin_site.as_deref().unwrap_or("?"),
                distance_text(summary["length_m"].as_f64().unwrap_or(0.0)),
                duration_text(summary["duration_s"].as_f64().unwrap_or(0.0)),
            ));
            for warning in result["warnings"].as_array().into_iter().flatten() {
                match out.get_mut("warnings").and_then(Value::as_array_mut) {
                    Some(warnings) => warnings.push(warning.clone()),
                    None => out["warnings"] = json!([warning]),
                }
            }
            geometry = result["geometry"].clone();
        } else {
            let mut street_args = Map::new();
            if let Some(profile) = text(&args, "street_profile") {
                street_args.insert("profile".to_string(), json!(profile));
            }
            let street_profile = ctx.resolve_profile(&Value::Object(street_args)).await?;
            let label = |end: &Value, id: &str| {
                let mut object = end.as_object().cloned().unwrap_or_default();
                object.insert("id".to_string(), json!(id));
                Value::Object(object)
            };
            let body = json!({
                "profile_id": street_profile,
                "request": {
                    "route_id": "door_to_door",
                    "origin": label(origin, "origin"),
                    "destination": label(destination, "destination"),
                    "indoor": {"profile": indoor_profile},
                }
            });
            let reply = ctx
                .api("POST", "/v1/door-to-door/route", Some(&body))
                .await?;
            let result = &reply["result"];
            let summary = &result["summary"];
            let legs = result["legs"].as_array().cloned().unwrap_or_default();
            let mut line = Vec::new();
            let steps = legs
                .iter()
                .map(|leg| {
                    if let Some(points) = leg["geometry"].as_array() {
                        line.extend(points.iter().cloned());
                    }
                    let mut step = json!({
                        "kind": leg["leg_type"],
                        "length_m": round(leg["length_m"].as_f64().unwrap_or(0.0), 1),
                        "duration_s": round(leg["duration_s"].as_f64().unwrap_or(0.0), 0),
                    });
                    if let Some(site) = leg["site_id"].as_str() {
                        step["site_id"] = json!(site);
                    }
                    step
                })
                .collect::<Vec<_>>();
            out = json!({
                "duration_s": round(summary["duration_s"].as_f64().unwrap_or(0.0), 0),
                "length_m": round(summary["length_m"].as_f64().unwrap_or(0.0), 1),
                "indoor_duration_s": round(summary["indoor_duration_s"].as_f64().unwrap_or(0.0), 0),
                "street_duration_s": round(summary["street_duration_s"].as_f64().unwrap_or(0.0), 0),
                "steps": steps,
            });
            let entrances = [&result["origin_entrance"], &result["destination_entrance"]]
                .into_iter()
                .filter(|entrance| entrance.is_object())
                .map(|entrance| {
                    json!({
                        "site_id": entrance["site_id"],
                        "id": entrance["id"],
                        "name": entrance["name"],
                    })
                })
                .collect::<Vec<_>>();
            if !entrances.is_empty() {
                out["entrances"] = Value::Array(entrances);
            }
            out["summary"] = json!(format!(
                "Door to door: {}, {} ({} indoors, {} on the street).",
                distance_text(summary["length_m"].as_f64().unwrap_or(0.0)),
                duration_text(summary["duration_s"].as_f64().unwrap_or(0.0)),
                duration_text(summary["indoor_duration_s"].as_f64().unwrap_or(0.0)),
                duration_text(summary["street_duration_s"].as_f64().unwrap_or(0.0)),
            ));
            geometry = Value::Array(line);
        }
        let mut link = None;
        if want_geometry && geometry.as_array().is_some_and(|line| line.len() > 1) {
            link = ctx.server.0.results.write(
                ctx.tool_name,
                true,
                &json!({"type": "FeatureCollection", "features": [{
                    "type": "Feature",
                    "geometry": {"type": "LineString", "coordinates": compact_line(&geometry)},
                    "properties": {"duration_s": out["duration_s"], "length_m": out["length_m"]},
                }]}),
                "Route line as GeoJSON",
            );
        }
        Ok(ToolOutput::new(out).with_link(link))
    })
}
