//! `transit_trip` and `transit_reach`: scheduled public transport.

use serde_json::{Map, Value, json};

use crate::input::{
    check_bounds, detail_schema, flag, integer, is_detailed, number, object_schema, parse_point,
    point_schema, text,
};
use crate::output::{duration_text, fit_rows, out_schema, round};
use crate::tools::service_area::{compact_geometry, polygon_area_m2};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

fn time_properties() -> Value {
    json!({
        "depart_at": {"type": "string", "description": "Earliest departure, RFC 3339 with UTC offset, for example `2026-12-10T08:30:00+01:00`. The date must be inside the service days of the feed (see `describe_workspace`). Give this or `arrive_by`."},
        "arrive_by": {"type": "string", "description": "Latest arrival, same format."},
        "feed": {"type": "string", "description": "Transit feed id. Default: the loaded feed when there is exactly one."},
        "access": {"type": "string", "enum": ["walk", "bicycle", "car"], "description": "How to get to the first stop. Default `walk`."},
        "max_access_distance_m": {"type": "number", "minimum": 50, "maximum": 50000, "description": "Largest straight-line distance to the first and from the last stop. Default 1000 for walk, 5000 for bicycle, 15000 for car."},
        "max_transfers": {"type": "integer", "minimum": 0, "maximum": 8, "description": "Default 4."}
    })
}

pub(crate) fn tool() -> Tool {
    let mut properties = json!({
        "origin": point_schema("Start of the journey."),
        "destination": point_schema("End of the journey."),
        "alternatives": {"type": "integer", "minimum": 0, "maximum": 3, "description": "Other journeys to return besides the best one. Default 0."},
        "search_window_minutes": {"type": "number", "minimum": 5, "maximum": 1440, "description": "The whole trip must fit in this many minutes after `depart_at` (or before `arrive_by`). Default 240."},
        "include_geometry": {"type": "boolean", "description": "Write the journey lines to a GeoJSON result file. Default false."},
        "detail": detail_schema()
    });
    if let (Some(target), Value::Object(time)) = (properties.as_object_mut(), time_properties()) {
        target.extend(time);
    }
    Tool {
        name: "transit_trip",
        title: "Plan a public transport journey",
        description: "Finds the earliest-arriving public transport journey between two points \
                      at a given time, from the loaded GTFS timetable: walk (or cycle or drive) \
                      to a stop, ride, transfer, walk to the destination. Returns departure and \
                      arrival clock times, the duration, the transfers and one row per leg with \
                      the line and the stop names. Needs a loaded transit feed; \
                      `describe_workspace` lists the feeds and their service dates.",
        input_schema: object_schema(&["origin", "destination"], properties),
        output_schema: out_schema(json!({
            "feed": {"type": "string"},
            "found": {"type": "boolean", "description": "False when no journey exists in the search window."},
            "departure": {"type": "string", "description": "Local clock time HH:MM."},
            "arrival": {"type": "string"},
            "duration_s": {"type": "number"},
            "transfers": {"type": "integer"},
            "walk_s": {"type": "number", "description": "Time on access, egress and transfer legs."},
            "wait_s": {"type": "number"},
            "fare": {"type": "object"},
            "legs": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["type", "from", "to", "depart", "arrive"],
                    "properties": {
                        "type": {"type": "string", "description": "`access`, `transit`, `transfer`, `egress` or `indoor`."},
                        "mode": {"type": "string"},
                        "line": {"type": "string"},
                        "headsign": {"type": "string"},
                        "from": {"type": "string"},
                        "to": {"type": "string"},
                        "depart": {"type": "string"},
                        "arrive": {"type": "string"},
                        "duration_s": {"type": "number"},
                        "trip_id": {"type": "string"}
                    }
                }
            },
            "alternatives": {
                "type": "array",
                "items": {"type": "object", "required": ["departure", "arrival", "duration_s", "transfers"], "properties": {"departure": {"type": "string"}, "arrival": {"type": "string"}, "duration_s": {"type": "number"}, "transfers": {"type": "integer"}, "lines": {"type": "array", "items": {"type": "string"}}}}
            },
            "timezone": {"type": "string"}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: None,
        run: run_trip,
    }
}

pub(crate) fn reach_tool() -> Tool {
    let mut properties = json!({
        "origin": point_schema("Start point."),
        "within_minutes": {"type": "number", "minimum": 1, "maximum": 240, "description": "Total travel time limit, including the walk to the first stop and waiting."},
        "include_area": {"type": "boolean", "description": "Also calculate the area that can be walked to from the reached stops within the remaining time, and write it to a GeoJSON result file. Slower. Default false."},
        "max_stops": {"type": "integer", "minimum": 1, "maximum": 200, "description": "Stops to list, nearest in time first. Default 15."},
        "detail": detail_schema()
    });
    if let (Some(target), Value::Object(time)) = (properties.as_object_mut(), time_properties()) {
        target.extend(time);
        target.remove("arrive_by");
    }
    Tool {
        name: "transit_reach",
        title: "Stops reachable by public transport",
        description: "Lists the public transport stops that can be reached from a point within \
                      a total travel time when leaving at `depart_at`, with the travel time to \
                      each stop and the number of boardings. With `include_area` it also gives \
                      the area in km2 that can be reached on foot from those stops. Use it for \
                      public transport catchments. For car, bicycle and foot use `service_area`.",
        input_schema: object_schema(&["origin", "within_minutes", "depart_at"], properties),
        output_schema: out_schema(json!({
            "feed": {"type": "string"},
            "stop_count": {"type": "integer"},
            "stops": {
                "type": "array",
                "items": {"type": "object", "required": ["name", "duration_s", "boardings"], "properties": {"name": {"type": "string"}, "stop_id": {"type": "string"}, "duration_s": {"type": "number"}, "boardings": {"type": "integer"}, "location": {"type": "array", "items": {"type": "number"}}}}
            },
            "area_km2": {"type": "number"},
            "timezone": {"type": "string"}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: None,
        run: run_reach,
    }
}

/// Days since 1970-01-01 of a civil date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year.rem_euclid(400);
    let month_index = (month + 9) % 12;
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

fn parse_date(text: &str) -> Option<i64> {
    let mut parts = text.get(..10)?.split('-');
    let year = parts.next()?.parse().ok()?;
    let month = parts.next()?.parse().ok()?;
    let day = parts.next()?.parse().ok()?;
    ((1..=12).contains(&month) && (1..=31).contains(&day))
        .then(|| days_from_civil(year, month, day))
}

/// UTC offset in seconds of an RFC 3339 time, or `None` when it has none.
fn utc_offset_s(datetime: &str) -> Option<i64> {
    let time = datetime.split_once(['T', 't', ' '])?.1;
    if time.ends_with(['Z', 'z']) {
        return Some(0);
    }
    let position = time.rfind(['+', '-'])?;
    let (sign, rest) = time.split_at(position);
    let _ = sign;
    let negative = rest.starts_with('-');
    let mut parts = rest[1..].split(':');
    let hours: i64 = parts.next()?.parse().ok()?;
    let minutes: i64 = parts.next().unwrap_or("0").parse().ok()?;
    let offset = hours * 3600 + minutes * 60;
    Some(if negative { -offset } else { offset })
}

/// `HH:MM` local clock time of a Unix time at a UTC offset.
fn clock(unix_s: i64, offset_s: i64) -> String {
    let local = (unix_s + offset_s).rem_euclid(86_400);
    format!("{:02}:{:02}", local / 3600, (local % 3600) / 60)
}

struct TransitQuery {
    feed_id: String,
    timezone: String,
    datetime: String,
    arrive_by: bool,
    offset_s: i64,
}

/// Picks the feed and checks the time against its service days.
async fn transit_query(ctx: &ToolContext, args: &Value) -> Result<TransitQuery, ToolError> {
    let service = ctx.service().await?;
    let feeds = service["loaded_transit_feeds"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let ids = feeds
        .iter()
        .filter_map(|feed| feed["feed_id"].as_str())
        .collect::<Vec<_>>();
    let feed = match text(args, "feed") {
        Some(wanted) => feeds
            .iter()
            .find(|feed| feed["feed_id"] == wanted)
            .ok_or_else(|| {
                ToolError::new(format!(
                    "No loaded transit feed is called `{wanted}`. Loaded feeds: {}.",
                    if ids.is_empty() {
                        "none".to_string()
                    } else {
                        ids.join(", ")
                    }
                ))
            })?,
        None => match feeds.as_slice() {
            [only] => only,
            [] => {
                return Err(ToolError::new(
                    "No transit feed is loaded, so public transport cannot be planned. \
                     `describe_workspace` shows imported feeds that are not loaded; \
                     `activate_workspace` loads one (needs --allow-write), and \
                     `import_transit_feed` imports a GTFS zip.",
                ));
            }
            _ => {
                return Err(ToolError::new(format!(
                    "Several transit feeds are loaded: {}. Name one with `feed`.",
                    ids.join(", ")
                )));
            }
        },
    };
    let (datetime, arrive_by) = match (text(args, "depart_at"), text(args, "arrive_by")) {
        (Some(time), None) => (time, false),
        (None, Some(time)) => (time, true),
        _ => {
            return Err(ToolError::new(
                "Give exactly one of `depart_at` and `arrive_by`, for example \
                 `2026-12-10T08:30:00+01:00`.",
            ));
        }
    };
    let timezone = feed["agency_timezone"]
        .as_str()
        .unwrap_or("UTC")
        .to_string();
    let start = feed["service_start_date"].as_str().unwrap_or("");
    let days = feed["service_days"].as_i64().unwrap_or(0);
    let window = format!(
        "The feed `{}` has service from {start} for {days} day(s), timezone {timezone}.",
        feed["feed_id"].as_str().unwrap_or("?")
    );
    let Some(offset_s) = utc_offset_s(datetime) else {
        return Err(ToolError::new(format!(
            "`{datetime}` needs a date, a time and a UTC offset, like \
             `{start}T08:30:00+01:00`. {window}"
        )));
    };
    if let (Some(first), Some(asked)) = (parse_date(start), parse_date(datetime))
        && (asked < first || asked >= first + days)
    {
        return Err(ToolError::new(format!(
            "The date of `{datetime}` is outside the imported timetable. {window} Use a date \
             in that range."
        )));
    }
    Ok(TransitQuery {
        feed_id: feed["feed_id"].as_str().unwrap_or("").to_string(),
        timezone,
        datetime: datetime.to_string(),
        arrive_by,
        offset_s,
    })
}

fn mode_options(args: &Value) -> Value {
    let access = text(args, "access").unwrap_or("walk");
    let mut modes = Map::new();
    modes.insert("access".to_string(), json!([access]));
    modes.insert("egress".to_string(), json!(["walk"]));
    if access != "walk" {
        modes.insert("mixed_access_egress".to_string(), json!(true));
    }
    if let Some(limit) = number(args, "max_access_distance_m") {
        let key = match access {
            "bicycle" => "max_bicycle_access_distance_m",
            "car" => "max_car_access_distance_m",
            _ => "max_access_distance_m",
        };
        modes.insert(key.to_string(), json!(limit));
        if access == "walk" {
            modes.insert("max_egress_distance_m".to_string(), json!(limit));
        }
    }
    if let Some(transfers) = integer(args, "max_transfers") {
        modes.insert("max_transfers".to_string(), json!(transfers));
    }
    Value::Object(modes)
}

fn leg_rows(
    legs: &Value,
    origin_unix: i64,
    offset_s: i64,
    detailed: bool,
) -> (Vec<Value>, Vec<String>) {
    let mut lines = Vec::new();
    let rows = legs
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|leg| {
            let departure = leg["departure_s"].as_i64().unwrap_or(0);
            let arrival = leg["arrival_s"].as_i64().unwrap_or(0);
            let mut row = json!({
                "type": leg["leg_type"],
                "from": leg["from_name"],
                "to": leg["to_name"],
                "depart": clock(origin_unix + departure, offset_s),
                "arrive": clock(origin_unix + arrival, offset_s),
                "duration_s": arrival - departure,
            });
            if leg["leg_type"] == "transit" {
                row["mode"] = leg["mode"].clone();
                let line = leg["route_short_name"]
                    .as_str()
                    .filter(|name| !name.is_empty())
                    .or(leg["route_id"].as_str())
                    .unwrap_or("?");
                row["line"] = json!(line);
                lines.push(format!("{} {line}", leg["mode"].as_str().unwrap_or("line")));
                if let Some(headsign) = leg["headsign"].as_str().filter(|sign| !sign.is_empty()) {
                    row["headsign"] = json!(headsign);
                }
                if detailed {
                    row["trip_id"] = leg["trip_id"].clone();
                }
            } else if let Some(mode) = leg["street_mode"].as_str() {
                row["mode"] = json!(mode);
            }
            row
        })
        .collect();
    (rows, lines)
}

fn run_trip(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let detailed = is_detailed(&args);
        let origin = parse_point(&args["origin"], "origin", "origin")?;
        let destination = parse_point(&args["destination"], "destination", "destination")?;
        check_bounds(ctx, &[origin.clone(), destination.clone()]).await?;
        let query = transit_query(ctx, &args).await?;
        let alternatives = integer(&args, "alternatives").unwrap_or(0);
        let want_geometry = flag(&args, "include_geometry");
        let window_s = (number(&args, "search_window_minutes").unwrap_or(240.0) * 60.0) as i64;
        let body = json!({
            "feed_id": query.feed_id,
            "request": {
                "route_id": "trip",
                "origin": origin.labeled(),
                "destination": destination.labeled(),
                "time": {"datetime": query.datetime, "arrive_by": query.arrive_by, "search_window_s": window_s},
                "modes": mode_options(&args),
                "returns": {"include_geometry": want_geometry, "include_stops": false, "include_stop_segments": false},
                "alternatives": {"max_routes": alternatives + 1},
            }
        });
        let reply = ctx.api("POST", "/v1/transit-route", Some(&body)).await?;
        let result = &reply["result"];
        let origin_unix = result["time_context"]["time_origin_unix_s"]
            .as_i64()
            .unwrap_or(0);
        let mut out = json!({"feed": query.feed_id, "timezone": query.timezone});
        let summary = &result["summary"];
        if result["outcome"] != "scheduled" || summary["arrival_s"].is_null() {
            out["found"] = json!(false);
            let reasons = result["diagnostics"]
                .as_array()
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            out["summary"] = json!(format!(
                "No public transport journey was found {} {} within the search window. {reasons}",
                if query.arrive_by {
                    "arriving by"
                } else {
                    "departing from"
                },
                query.datetime
            ));
            out["hint"] = json!(
                "Widen `search_window_minutes`, raise `max_access_distance_m` (the nearest stop \
                 may be farther than the limit), try another time of day, or check with \
                 `transit_reach` which stops the origin reaches."
            );
            return Ok(ToolOutput::new(out));
        }
        let departure = summary["departure_s"].as_i64().unwrap_or(0);
        let arrival = summary["arrival_s"].as_i64().unwrap_or(0);
        let boardings = summary["boarding_count"].as_i64().unwrap_or(0);
        let (legs, lines) = leg_rows(&result["legs"], origin_unix, query.offset_s, detailed);
        out["found"] = json!(true);
        out["departure"] = json!(clock(origin_unix + departure, query.offset_s));
        out["arrival"] = json!(clock(origin_unix + arrival, query.offset_s));
        out["duration_s"] = json!(arrival - departure);
        out["transfers"] = json!((boardings - 1).max(0));
        out["walk_s"] = json!(
            summary["access_egress_time_s"].as_i64().unwrap_or(0)
                + summary["transfer_time_s"].as_i64().unwrap_or(0)
        );
        out["wait_s"] = summary["wait_time_s"].clone();
        if summary["fare"].is_object() {
            out["fare"] = summary["fare"].clone();
        }
        out["legs"] = Value::Array(legs);
        out["summary"] = json!(format!(
            "Depart {}, arrive {} ({}), {}. {}.",
            out["departure"].as_str().unwrap_or("?"),
            out["arrival"].as_str().unwrap_or("?"),
            duration_text((arrival - departure) as f64),
            match (boardings - 1).max(0) {
                0 if boardings == 0 => "on foot only".to_string(),
                0 => "no transfer".to_string(),
                1 => "1 transfer".to_string(),
                n => format!("{n} transfers"),
            },
            if lines.is_empty() {
                "No ride".to_string()
            } else {
                lines.join(", then ")
            }
        ));
        if alternatives > 0 {
            out["alternatives"] = result["alternatives"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter(|other| other["rank"].as_u64().unwrap_or(0) > 0)
                .map(|other| {
                    let departure = other["summary"]["departure_s"].as_i64().unwrap_or(0);
                    let arrival = other["summary"]["arrival_s"].as_i64().unwrap_or(0);
                    let (_, lines) = leg_rows(&other["legs"], origin_unix, query.offset_s, false);
                    json!({
                        "departure": clock(origin_unix + departure, query.offset_s),
                        "arrival": clock(origin_unix + arrival, query.offset_s),
                        "duration_s": arrival - departure,
                        "transfers": (other["summary"]["boarding_count"].as_i64().unwrap_or(0) - 1).max(0),
                        "lines": lines,
                    })
                })
                .collect();
        }
        let mut link = None;
        if want_geometry {
            let features = result["legs"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .filter(|leg| leg["geometry"].as_array().is_some_and(|line| line.len() > 1))
                .map(|leg| {
                    json!({
                        "type": "Feature",
                        "geometry": {"type": "LineString", "coordinates": crate::output::compact_line(&leg["geometry"])},
                        "properties": {
                            "leg_type": leg["leg_type"],
                            "mode": leg["mode"],
                            "line": leg["route_short_name"],
                            "from": leg["from_name"],
                            "to": leg["to_name"],
                        }
                    })
                })
                .collect::<Vec<_>>();
            link = ctx.server.0.results.write(
                ctx.tool_name,
                true,
                &json!({"type": "FeatureCollection", "features": features}),
                "Journey legs as GeoJSON lines",
            );
        }
        Ok(ToolOutput::new(out).with_link(link))
    })
}

fn run_reach(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let detailed = is_detailed(&args);
        let origin = parse_point(&args["origin"], "origin", "origin")?;
        check_bounds(ctx, std::slice::from_ref(&origin)).await?;
        let query = transit_query(ctx, &args).await?;
        let limit_s = (number(&args, "within_minutes").unwrap_or(30.0) * 60.0) as i64;
        let want_area = flag(&args, "include_area");
        let mut modes = mode_options(&args);
        if want_area {
            modes["street_access"] = json!("network");
        }
        let body = json!({
            "feed_id": query.feed_id,
            "request": {
                "analysis_id": "reach",
                "catchment_mode": if want_area { "street_isochrone" } else { "stops" },
                "origins": [origin.labeled()],
                "time": {"datetime": query.datetime, "arrive_by": false, "search_window_s": limit_s},
                "modes": modes,
                "max_travel_time_s": limit_s,
                "returns": {"include_stops": true, "include_stop_segments": false, "include_geometry": want_area},
            }
        });
        let reply = ctx
            .api("POST", "/v1/transit-service-area", Some(&body))
            .await?;
        let result = &reply["result"];
        let mut stops = result["stops"].as_array().cloned().unwrap_or_default();
        stops.sort_by_key(|stop| stop["travel_time_s"].as_i64().unwrap_or(i64::MAX));
        let total = stops.len();
        let listed = integer(&args, "max_stops").unwrap_or(15) as usize;
        // Platforms of one station share a name; concise rows keep the
        // fastest of each name.
        let mut seen = std::collections::BTreeSet::new();
        let rows = stops
            .iter()
            .filter(|stop| {
                detailed || seen.insert(stop["stop_name"].as_str().unwrap_or("").to_string())
            })
            .take(listed)
            .map(|stop| {
                let mut row = json!({
                    "name": stop["stop_name"],
                    "duration_s": stop["travel_time_s"],
                    "boardings": stop["boarding_count"],
                });
                if detailed {
                    row["stop_id"] = stop["stop_id"].clone();
                    row["location"] = json!([
                        round(stop["lon"].as_f64().unwrap_or(0.0), 5),
                        round(stop["lat"].as_f64().unwrap_or(0.0), 5)
                    ]);
                }
                row
            })
            .collect::<Vec<_>>();
        let (kept, _) = fit_rows(rows, ctx.budget());
        let shown = kept.len();
        let mut out = json!({
            "feed": query.feed_id,
            "timezone": query.timezone,
            "stop_count": total,
            "stops": kept,
        });
        let mut summary = format!(
            "{total} stops are reachable within {} when leaving at {}.",
            duration_text(limit_s as f64),
            query.datetime
        );
        let mut features = stops
            .iter()
            .map(|stop| {
                json!({
                    "type": "Feature",
                    "geometry": {"type": "Point", "coordinates": [stop["lon"], stop["lat"]]},
                    "properties": {
                        "stop_id": stop["stop_id"],
                        "name": stop["stop_name"],
                        "duration_s": stop["travel_time_s"],
                        "boardings": stop["boarding_count"],
                    }
                })
            })
            .collect::<Vec<_>>();
        if want_area {
            let mut area_m2 = 0.0;
            for feature in result["features"].as_array().into_iter().flatten() {
                if feature["geometry"].is_object() {
                    area_m2 += polygon_area_m2(&feature["geometry"]);
                    features.push(json!({
                        "type": "Feature",
                        "geometry": compact_geometry(&feature["geometry"]),
                        "properties": {"kind": "reachable_area", "mode": feature["mode"]},
                    }));
                }
            }
            out["area_km2"] = json!(round(area_m2 / 1e6, 2));
            summary.push_str(&format!(" Reachable area: {} km2.", out["area_km2"]));
        }
        out["summary"] = json!(summary);
        let mut link = None;
        if total > shown || want_area {
            link = ctx.server.0.results.write(
                ctx.tool_name,
                true,
                &json!({"type": "FeatureCollection", "features": features}),
                "Reachable stops (and area) as GeoJSON",
            );
        }
        if total > shown {
            out["truncated"] = json!(true);
            out["hint"] = json!(format!(
                "The {shown} stops nearest in time are listed; all {total} are in the result \
                 file. Raise `max_stops` (up to 200) to list more."
            ));
        }
        if total == 0 {
            out["hint"] = json!(
                "No stop is within reach. Raise `max_access_distance_m` or `within_minutes`, or \
                 check that the origin is near the transit network."
            );
        }
        Ok(ToolOutput::new(out).with_link(link))
    })
}

#[cfg(test)]
mod tests {
    use super::{clock, parse_date, utc_offset_s};

    #[test]
    fn dates_offsets_and_clock_times() {
        assert_eq!(parse_date("1970-01-01"), Some(0));
        assert_eq!(parse_date("2026-12-10T08:00:00+01:00"), Some(20_797));
        assert_eq!(utc_offset_s("2026-12-10T08:30:00+01:00"), Some(3600));
        assert_eq!(utc_offset_s("2026-12-10T08:30:00-05:30"), Some(-19_800));
        assert_eq!(utc_offset_s("2026-12-10T08:30:00Z"), Some(0));
        assert_eq!(utc_offset_s("2026-12-10T08:30:00"), None);
        assert_eq!(utc_offset_s("2026-12-10"), None);
        // 2026-12-10T07:30:00Z is 08:30 at +01:00.
        assert_eq!(clock(20_797 * 86_400 + 7 * 3600 + 1800, 3600), "08:30");
    }
}
