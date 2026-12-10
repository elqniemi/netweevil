//! `route`: one route, with optional via points, directions, alternatives,
//! avoidances, a money model and vehicle dimensions.

use serde_json::{Map, Value, json};

use crate::input::{
    check_bounds, copy_fields, cost_model, cost_schema, departure_schema, detail_schema, flag,
    integer, is_detailed, number, object_schema, parse_point, parse_points, point_schema,
    points_schema, profile_schema, snap_options, snap_schema, text,
};
use crate::output::{compact_line, distance_text, duration_text, fit_rows, out_schema, round};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

/// Inline geometry above this many vertices goes to the result file only.
const MAX_INLINE_GEOMETRY_POINTS: usize = 300;
const MAX_VIA: usize = 23;

pub(crate) fn tool() -> Tool {
    Tool {
        name: "route",
        title: "Calculate a route",
        description: "Calculates the best route for a travel mode: distance and travel time, with \
                      options for stops in a fixed order (`via`), directions, alternatives, \
                      avoidances, money costs and tolls, truck dimensions and traffic. For many \
                      origin-destination pairs use `travel_matrix`, for the best stop order \
                      `optimize_trip`, for public transport `transit_trip`.",
        input_schema: object_schema(
            &["origin", "destination"],
            json!({
                "origin": point_schema("Start"),
                "destination": point_schema("End"),
                "via": points_schema("Stops in order", MAX_VIA),
                "profile": profile_schema(),
                "departure_time": departure_schema(),
                "directions": {"type": "boolean", "description": "Add turn-by-turn instructions."},
                "language": {"type": "string", "description": "Of the directions: `en` (default), `nl`, `de`, ..."},
                "alternatives": {"type": "integer", "minimum": 0, "maximum": 3, "description": "Extra routes besides the best one."},
                "avoid": {
                    "type": "object",
                    "additionalProperties": false,
                    "properties": {
                        "road_types": {
                            "type": "array",
                            "items": {"type": "string", "enum": ["motorways", "tolls", "ferries", "tracks"]},
                            "description": "`tolls` is a preference; the others are excluded."
                        },
                        "points": points_schema("Places to avoid", 50),
                        "point_radius_m": {"type": "number", "minimum": 1, "maximum": 5000, "description": "Around each point. Default 50."},
                        "areas": {
                            "type": "array",
                            "maxItems": 20,
                            "description": "Polygons, each one closed ring of [lon, lat].",
                            "items": {"type": "array", "minItems": 4, "items": {"type": "array", "minItems": 2, "maxItems": 2, "items": {"type": "number"}}}
                        }
                    }
                },
                "cost": cost_schema("Money model. The result then has `money`."),
                "vehicle": {
                    "type": "object",
                    "additionalProperties": false,
                    "description": "Replaces values of the profile. Roads too small for the vehicle are not used.",
                    "properties": {
                        "height_m": {"type": "number"},
                        "width_m": {"type": "number"},
                        "length_m": {"type": "number"},
                        "weight_t": {"type": "number", "description": "Gross weight."},
                        "axle_load_t": {"type": "number"},
                        "hazmat": {"type": "boolean"}
                    }
                },
                "include_geometry": {"type": "boolean", "description": "Write the line to a GeoJSON file; a short line is also inline."},
                "include_elevation": {"type": "boolean", "description": "Add ascent and descent. Needs a DEM."},
                "max_snap_distance_m": snap_schema(),
                "detail": detail_schema("road types, snap distances and engine")
            }),
        ),
        output_schema: out_schema(json!({
            "profile": {"type": "string"},
            "distance_m": {"type": "number"},
            "duration_s": {"type": "number"},
            "outcome": {"type": "string", "description": "`legal` for a normal route."},
            "departure_time": {"type": "string"},
            "arrival_time": {"type": "string"},
            "snap_distance_m": {"type": "object", "properties": {"origin": {"type": "number"}, "destination": {"type": "number"}}},
            "money": {
                "type": "object",
                "description": "With `cost`. `total` is the sum of the parts.",
                "properties": {
                    "currency": {"type": "string"},
                    "total": {"type": "number"},
                    "toll": {"type": "number"},
                    "distance": {"type": "number"},
                    "time": {"type": "number"},
                    "start_fee": {"type": "number"},
                    "toll_distance_m": {"type": "number"},
                    "zones": {"type": "object", "description": "Money per cost zone."}
                }
            },
            "road_types": {
                "type": "array",
                "description": "Length by road class.",
                "items": {"type": "object", "required": ["road_class", "distance_m"], "properties": {"road_class": {"type": "string"}, "distance_m": {"type": "number"}, "duration_s": {"type": "number"}}}
            },
            "elevation": {"type": "object", "properties": {"ascent_m": {"type": "number"}, "descent_m": {"type": "number"}, "min_m": {"type": ["number", "null"]}, "max_m": {"type": ["number", "null"]}}},
            "legs": {
                "type": "array",
                "description": "With `via`.",
                "items": {"type": "object", "required": ["from", "to", "distance_m", "duration_s"], "properties": {"from": {"type": "string"}, "to": {"type": "string"}, "distance_m": {"type": "number"}, "duration_s": {"type": "number"}, "money_total": {"type": "number"}}}
            },
            "alternatives": {
                "type": "array",
                "items": {"type": "object", "required": ["rank", "distance_m", "duration_s"], "properties": {"rank": {"type": "integer"}, "distance_m": {"type": "number"}, "duration_s": {"type": "number"}, "extra_duration_s": {"type": "number"}, "money_total": {"type": "number"}}}
            },
            "directions": {
                "type": "array",
                "items": {"type": "object", "required": ["instruction", "distance_m"], "properties": {"instruction": {"type": "string"}, "distance_m": {"type": "number"}, "duration_s": {"type": "number"}, "location": {"type": "array", "items": {"type": "number"}}}}
            },
            "geometry": {"type": "array", "items": {"type": "array", "items": {"type": "number"}}},
            "geometry_points": {"type": "integer"},
            "engine": {"type": "object"}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: None,
        run,
    }
}

fn returns(geometry: bool, breakdown: bool, elevation: bool) -> Value {
    json!({
        "geometry": if geometry { "full" } else { "none" },
        "segment_rows": false,
        "road_type_breakdown": if breakdown { json!(["distance_m", "time_s"]) } else { json!([]) },
        "surface_breakdown": [],
        "penalty_breakdown": false,
        "explain_cost_derivation": false,
        "admin_areas": false,
        "elevation": elevation,
    })
}

/// The exclusion rules of the profile file behind a loaded profile. A
/// request override replaces the whole rule list, so the rules of the base
/// profile must be sent again.
async fn base_exclude_rules(ctx: &ToolContext, profile_id: Option<&str>) -> Vec<Value> {
    let Ok(service) = ctx.service().await else {
        return Vec::new();
    };
    let wanted = profile_id
        .map(str::to_string)
        .or_else(|| service["default_profile_id"].as_str().map(str::to_string))
        .unwrap_or_default();
    let source = service["loaded_profiles"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|profile| profile["profile_id"] == wanted.as_str())
        .and_then(|profile| profile["source_path"].as_str());
    let Some(source) = source else {
        return Vec::new();
    };
    let path = std::path::Path::new(source);
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        ctx.server.0.paths.root.join(path)
    };
    std::fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_yaml::from_str::<Value>(&text).ok())
        .and_then(|document| document["exclude_rules"].as_array().cloned())
        .unwrap_or_default()
}

/// Profile changes for `avoid.road_types`. Motorways and tracks are
/// excluded. Toll roads get the lowest preference, which is a cost factor
/// and not a ban. Ferries are switched off.
fn profile_overrides(road_types: &[&str], base_rules: Vec<Value>) -> Option<Value> {
    let mut preferences = Map::new();
    let mut overrides = Map::new();
    let mut rules = Vec::new();
    for road_type in road_types {
        match *road_type {
            "motorways" => {
                rules.push(json!({"match": {"highway": "motorway"}}));
                rules.push(json!({"match": {"highway": "motorway_link"}}));
            }
            "tolls" => {
                preferences.insert("use_tolls".to_string(), json!(0.0));
            }
            "tracks" => {
                rules.push(json!({"match": {"highway": "track"}}));
            }
            "ferries" => {
                overrides.insert("ferry".to_string(), json!({"allow": false}));
            }
            _ => {}
        }
    }
    if !rules.is_empty() {
        let mut all = base_rules;
        all.extend(rules);
        overrides.insert("exclude_rules".to_string(), Value::Array(all));
    }
    if !preferences.is_empty() {
        overrides.insert("preferences".to_string(), Value::Object(preferences));
    }
    (!overrides.is_empty()).then_some(Value::Object(overrides))
}

fn seconds(value: &Value) -> f64 {
    round(value.as_f64().unwrap_or(0.0), 0)
}

fn money(components: &Value, cost: &Value) -> Option<Value> {
    let total = components.get("money")?.as_f64()?;
    let mut money = json!({"total": round(total, 2)});
    if let Some(currency) = cost.get("currency") {
        money["currency"] = currency.clone();
    }
    for (key, name) in [
        ("money_toll", "toll"),
        ("money_distance", "distance"),
        ("money_time", "time"),
        ("money_start_fee", "start_fee"),
    ] {
        if let Some(amount) = components.get(key).and_then(Value::as_f64) {
            money[name] = json!(round(amount, 2));
        }
    }
    let zones = components
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(key, amount)| {
            let zone = key.strip_prefix("money_zone.")?;
            Some((zone.to_string(), json!(round(amount.as_f64()?, 2))))
        })
        .collect::<Map<_, _>>();
    if !zones.is_empty() {
        money["zones"] = Value::Object(zones);
    }
    let toll_rate = cost
        .get("toll_per_km")
        .and_then(Value::as_f64)
        .unwrap_or(0.0);
    if toll_rate > 0.0
        && let Some(toll) = components.get("money_toll").and_then(Value::as_f64)
    {
        money["toll_distance_m"] = json!(round(toll / toll_rate * 1000.0, 0));
    }
    Some(money)
}

/// The money of a route with via points: the parts summed over the legs,
/// and the start fee once.
fn waypoint_money(result: &Value, cost: &Value) -> Option<Value> {
    let mut components = Map::new();
    for leg in result["legs"].as_array()? {
        for (key, amount) in leg["summary"]["components"].as_object()? {
            if key.starts_with("money") {
                let sum = components.get(key).and_then(Value::as_f64).unwrap_or(0.0);
                components.insert(key.clone(), json!(sum + amount.as_f64().unwrap_or(0.0)));
            }
        }
    }
    components.insert("money".to_string(), result["total_money"].clone());
    components.insert(
        "money_start_fee".to_string(),
        result["money_start_fee"].clone(),
    );
    money(&Value::Object(components), cost)
}

fn road_types(breakdowns: &Value) -> Option<Value> {
    let classes = breakdowns.get("road_class")?.as_object()?;
    let mut rows = classes
        .iter()
        .map(|(class, metrics)| {
            (
                metrics["distance_m"].as_f64().unwrap_or(0.0),
                json!({
                    "road_class": class,
                    "distance_m": metrics["distance_m"],
                    "duration_s": seconds(&metrics["time_s"]),
                }),
            )
        })
        .filter(|(distance, _)| *distance > 0.0)
        .collect::<Vec<_>>();
    rows.sort_by(|a, b| b.0.total_cmp(&a.0));
    Some(Value::Array(rows.into_iter().map(|(_, row)| row).collect()))
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let detailed = is_detailed(&args);
        let origin = parse_point(&args["origin"], "origin", "origin")?;
        let destination = parse_point(&args["destination"], "destination", "destination")?;
        let via = parse_points(args.get("via"), "via", "via")?;
        let mut all = vec![origin.clone()];
        all.extend(via.iter().cloned());
        all.push(destination.clone());
        check_bounds(ctx, &all).await?;
        let profile = ctx.resolve_profile(&args).await?;

        let want_directions = flag(&args, "directions");
        let want_geometry = flag(&args, "include_geometry");
        let want_elevation = flag(&args, "include_elevation");
        let alternatives = integer(&args, "alternatives").unwrap_or(0);
        let avoid = args.get("avoid").cloned().unwrap_or_else(|| json!({}));
        let avoided_types = avoid["road_types"]
            .as_array()
            .map(|types| types.iter().filter_map(Value::as_str).collect::<Vec<_>>())
            .unwrap_or_default();
        let mut overrides: Option<Value> = None;
        let has_type_avoidance = !avoided_types.is_empty();
        let cost = cost_model(&args);
        let breakdown = detailed || !avoided_types.is_empty();

        if !via.is_empty() {
            let unsupported = [
                (want_directions, "directions"),
                (alternatives > 0, "alternatives"),
                (has_type_avoidance, "avoid.road_types"),
            ]
            .iter()
            .filter(|(used, _)| *used)
            .map(|(_, name)| format!("`{name}`"))
            .collect::<Vec<_>>();
            if !unsupported.is_empty() {
                return Err(ToolError::new(format!(
                    "{} cannot be combined with `via`. Call `route` once per leg (origin to the \
                     first via point, and so on) with these options, or drop them to get the \
                     whole route in one call.",
                    unsupported.join(", ")
                )));
            }
        }

        // The parts of the request that the three REST operations share.
        let mut request = Map::new();
        request.insert("snap".to_string(), snap_options(&args));
        request.insert(
            "returns".to_string(),
            returns(want_geometry, breakdown, want_elevation),
        );
        copy_fields(&args, &mut request, &["departure_time", "vehicle"]);
        let mut avoid_options = Map::new();
        let avoid_points = parse_points(avoid.get("points"), "avoid", "avoid.points")?;
        if !avoid_points.is_empty() {
            let radius = number(&avoid, "point_radius_m").unwrap_or(50.0);
            avoid_options.insert(
                "points".to_string(),
                avoid_points
                    .iter()
                    .map(|point| json!({"lon": point.lon, "lat": point.lat, "radius_m": radius}))
                    .collect(),
            );
        }
        if let Some(areas) = avoid["areas"].as_array()
            && !areas.is_empty()
        {
            avoid_options.insert(
                "polygons".to_string(),
                areas.iter().map(|ring| json!({"rings": [ring]})).collect(),
            );
        }
        if !avoid_options.is_empty() {
            request.insert("avoid".to_string(), Value::Object(avoid_options));
        }

        if let Some(cost) = &cost {
            let mut model = cost.clone();
            model["breakdown"] = json!(true);
            request.insert("cost_model".to_string(), model);
        }

        let mut out = json!({});
        let mut geometry = Value::Null;
        let reply;
        if via.is_empty() {
            request.insert("route_id".to_string(), json!("route"));
            request.insert("origin".to_string(), origin.labeled());
            request.insert("destination".to_string(), destination.labeled());
            if alternatives > 0 {
                request.insert(
                    "alternatives".to_string(),
                    json!({"max_routes": alternatives + 1}),
                );
            }
            let mut body = json!({"profile_id": profile, "request": request});
            if has_type_avoidance {
                let base = base_exclude_rules(ctx, profile.as_deref()).await;
                overrides = profile_overrides(&avoided_types, base);
            }
            if let Some(overrides) = &overrides {
                body["profile_overrides"] = overrides.clone();
            }
            let path = if want_directions {
                if let Some(language) = text(&args, "language") {
                    body["directions_options"] = json!({"language": language});
                }
                "/v1/directions"
            } else {
                "/v1/route"
            };
            reply = ctx.api("POST", path, Some(&body)).await?;
            let result = if want_directions {
                &reply["result"]["route"]
            } else {
                &reply["result"]
            };
            let summary = &result["summary"];
            out["distance_m"] = summary["total_distance_m"].clone();
            out["duration_s"] = json!(seconds(&summary["total_travel_time_s"]));
            out["outcome"] = result["outcome"].clone();
            for key in ["departure_time", "arrival_time"] {
                if summary[key].is_string() {
                    out[key] = summary[key].clone();
                }
            }
            let origin_snap = result["origin"]["snap_distance_m"].as_f64().unwrap_or(0.0);
            let destination_snap = result["destination"]["snap_distance_m"]
                .as_f64()
                .unwrap_or(0.0);
            if detailed || origin_snap > 50.0 || destination_snap > 50.0 {
                out["snap_distance_m"] = json!({
                    "origin": round(origin_snap, 1),
                    "destination": round(destination_snap, 1),
                });
            }
            if let Some(cost) = &cost
                && let Some(money) = money(&summary["components"], cost)
            {
                out["money"] = money;
            }
            if breakdown && let Some(rows) = road_types(&result["breakdowns"]) {
                out["road_types"] = rows;
            }
            if want_elevation {
                let elevation = &result["elevation"];
                if elevation.is_object() {
                    out["elevation"] = json!({
                        "ascent_m": round(elevation["ascent_m"].as_f64().unwrap_or(0.0), 1),
                        "descent_m": round(elevation["descent_m"].as_f64().unwrap_or(0.0), 1),
                        "min_m": elevation["min_elevation_m"],
                        "max_m": elevation["max_elevation_m"],
                    });
                }
            }
            let others = result["alternatives"]
                .as_array()
                .cloned()
                .unwrap_or_default();
            if alternatives > 0 {
                let best = summary["total_travel_time_s"].as_f64().unwrap_or(0.0);
                out["alternatives"] = others
                    .iter()
                    .filter(|other| other["rank"].as_u64().unwrap_or(0) > 0)
                    .map(|other| {
                        let duration = other["summary"]["total_travel_time_s"]
                            .as_f64()
                            .unwrap_or(0.0);
                        let mut row = json!({
                            "rank": other["rank"],
                            "distance_m": other["summary"]["total_distance_m"],
                            "duration_s": round(duration, 0),
                            "extra_duration_s": round(duration - best, 0),
                        });
                        if let Some(total) = other["summary"]["components"]["money"].as_f64() {
                            row["money_total"] = json!(round(total, 2));
                        }
                        row
                    })
                    .collect();
            }
            if want_directions {
                let maneuvers = reply["result"]["maneuvers"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                let rows = maneuvers
                    .iter()
                    .map(|maneuver| {
                        let mut row = json!({
                            "instruction": maneuver["instruction"],
                            "distance_m": maneuver["distance_m"],
                        });
                        if detailed {
                            row["duration_s"] = json!(seconds(&maneuver["edge_time_s"]));
                            row["location"] = maneuver["location"].clone();
                        }
                        row
                    })
                    .collect::<Vec<_>>();
                let total = rows.len();
                let (kept, omitted) = fit_rows(rows, ctx.budget());
                out["directions"] = Value::Array(kept);
                if omitted > 0 {
                    out["truncated"] = json!(true);
                    out["hint"] = json!(format!(
                        "{omitted} of {total} instructions were left out to keep the response \
                         short. Route a shorter stretch (use a `via` point as the new origin) to \
                         get the rest."
                    ));
                }
            }
            geometry = result["geometry"].clone();
            for warning in result["warnings"].as_array().into_iter().flatten() {
                push_warning(&mut out, warning.clone());
            }
            if result["fallback_used"] == true {
                push_warning(
                    &mut out,
                    json!(
                        "The route uses a fallback: no fully legal route exists between the points."
                    ),
                );
            }
        } else {
            let mut waypoints = vec![json!({"point": origin.labeled()})];
            waypoints.extend(via.iter().map(|point| json!({"point": point.labeled()})));
            waypoints.push(json!({"point": destination.labeled()}));
            request.insert("route_id".to_string(), json!("route"));
            request.insert("waypoints".to_string(), Value::Array(waypoints));
            let body = json!({"profile_id": profile, "request": request});
            reply = ctx.api("POST", "/v1/waypoints", Some(&body)).await?;
            let result = &reply["result"];
            out["distance_m"] = result["total_distance_m"].clone();
            out["duration_s"] = json!(seconds(&result["total_travel_time_s"]));
            let legs = result["legs"].as_array().cloned().unwrap_or_default();
            let mut line = Vec::new();
            out["legs"] = legs
                .iter()
                .map(|leg| {
                    if let Some(points) = leg["geometry"].as_array() {
                        line.extend(points.iter().cloned());
                    }
                    let mut row = json!({
                        "from": leg["origin"]["point_id"],
                        "to": leg["destination"]["point_id"],
                        "distance_m": leg["summary"]["total_distance_m"],
                        "duration_s": seconds(&leg["summary"]["total_travel_time_s"]),
                    });
                    if let Some(total) = leg["summary"]["components"]["money"].as_f64() {
                        row["money_total"] = json!(round(total, 2));
                    }
                    row
                })
                .collect();
            if let Some(cost) = &cost
                && let Some(money) = waypoint_money(result, cost)
            {
                out["money"] = money;
            }
            if !line.is_empty() {
                geometry = Value::Array(line);
            }
        }

        let profile_id = reply["service"]["profile_id"]
            .as_str()
            .unwrap_or("?")
            .to_string();
        out["profile"] = json!(profile_id);
        if detailed {
            out["engine"] = json!({
                "route_engine": reply["service"]["route_engine"],
                "acceleration": reply["service"]["acceleration"],
                "traffic": reply["service"]["traffic"],
            });
        }
        let distance = out["distance_m"].as_f64().unwrap_or(0.0);
        let duration = out["duration_s"].as_f64().unwrap_or(0.0);
        let mut summary = format!(
            "{}, {} with profile {profile_id}",
            distance_text(distance),
            duration_text(duration)
        );
        if !via.is_empty() {
            summary.push_str(&format!(" through {} via point(s)", via.len()));
        }
        summary.push('.');
        if let Some(total) = out["money"]["total"].as_f64() {
            let currency = out["money"]["currency"].as_str().unwrap_or("money units");
            summary.push_str(&format!(" Cost {total} {currency}"));
            if let Some(toll) = out["money"]["toll"].as_f64() {
                summary.push_str(&format!(", of which toll {toll}"));
            }
            summary.push('.');
        }
        if !avoided_types.is_empty()
            && let Some(rows) = out["road_types"].as_array()
        {
            let on_motorway = rows
                .iter()
                .filter(|row| {
                    row["road_class"]
                        .as_str()
                        .is_some_and(|class| class.starts_with("motorway"))
                })
                .filter_map(|row| row["distance_m"].as_f64())
                .sum::<f64>();
            if avoided_types.contains(&"motorways") {
                summary.push_str(&if on_motorway > 0.0 {
                    format!(
                        " The route still has {} on motorways.",
                        distance_text(on_motorway)
                    )
                } else {
                    " The route uses no motorways.".to_string()
                });
            }
        }
        if let Some(others) = out["alternatives"].as_array() {
            if others.is_empty() {
                summary.push_str(
                    " No alternative within the limits (35% extra cost, 20% different roads).",
                );
            } else {
                let text = others
                    .iter()
                    .map(|other| {
                        format!(
                            "{}, {}",
                            distance_text(other["distance_m"].as_f64().unwrap_or(0.0)),
                            duration_text(other["duration_s"].as_f64().unwrap_or(0.0))
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                summary.push_str(&format!(" Alternatives: {text}."));
            }
        }
        out["summary"] = json!(summary);

        let mut link = None;
        if want_geometry && let Some(points) = geometry.as_array() {
            let line = compact_line(&geometry);
            out["geometry_points"] = json!(points.len());
            let feature = json!({
                "type": "FeatureCollection",
                "features": [{
                    "type": "Feature",
                    "geometry": {"type": "LineString", "coordinates": line},
                    "properties": {
                        "profile": profile_id,
                        "distance_m": out["distance_m"],
                        "duration_s": out["duration_s"],
                    }
                }]
            });
            link =
                ctx.server
                    .0
                    .results
                    .write(ctx.tool_name, true, &feature, "Route line as GeoJSON");
            if points.len() <= MAX_INLINE_GEOMETRY_POINTS {
                out["geometry"] = line;
            } else if out.get("hint").is_none() {
                out["hint"] = json!(format!(
                    "The route line has {} points and is in the GeoJSON file only.",
                    points.len()
                ));
            }
        }
        Ok(ToolOutput::new(out).with_link(link))
    })
}

fn push_warning(out: &mut Value, warning: Value) {
    match out.get_mut("warnings").and_then(Value::as_array_mut) {
        Some(warnings) => warnings.push(warning),
        None => out["warnings"] = json!([warning]),
    }
}
