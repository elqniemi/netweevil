//! Shared tool inputs: points, profile, detail level, and schema fragments.

use serde_json::{Map, Value, json};

use crate::tools::{ToolContext, ToolError};

/// A WGS84 point with the id that results refer to.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Point {
    pub(crate) id: String,
    pub(crate) lon: f64,
    pub(crate) lat: f64,
    /// Demand weight, where a tool uses one.
    pub(crate) weight: Option<f64>,
}

impl Point {
    /// The `LabeledPoint` of the REST API.
    pub(crate) fn labeled(&self) -> Value {
        json!({"id": self.id, "lon": self.lon, "lat": self.lat})
    }

    pub(crate) fn lon_lat(&self) -> Value {
        json!([self.lon, self.lat])
    }
}

const POINT_FORMS: &str = "a point as [lon, lat], as {\"lon\": 6.57, \"lat\": 53.22, \"id\": \
                           \"optional_name\"} or as the string \"lon,lat\" (WGS84 degrees, \
                           longitude first)";

/// The JSON types of a point argument.
pub(crate) const POINT_TYPES: [&str; 3] = ["array", "object", "string"];

/// Schema of one point argument. `parse_point` checks the value and
/// explains the accepted forms, so the schema stays short.
pub(crate) fn point_schema(description: &str) -> Value {
    json!({
        "type": ["array", "object", "string"],
        "description": format!("{description}, [lon, lat]."),
    })
}

/// Schema of a list of points.
pub(crate) fn points_schema(description: &str, max_items: usize) -> Value {
    json!({
        "type": "array",
        "minItems": 1,
        "maxItems": max_items,
        "description": format!("{description}: [lon, lat] or {{lon, lat, id}}."),
        "items": {"type": ["array", "object", "string"]}
    })
}

pub(crate) fn profile_schema() -> Value {
    json!({
        "type": "string",
        "description": "Profile id or mode: car, bicycle, foot, truck."
    })
}

/// Schema of `detail`. `adds` names what `detailed` adds to the result.
pub(crate) fn detail_schema(adds: &str) -> Value {
    json!({
        "type": "string",
        "enum": ["concise", "detailed"],
        "description": format!("`detailed` adds {adds}."),
    })
}

pub(crate) fn snap_schema() -> Value {
    json!({
        "type": "number",
        "minimum": 0,
        "maximum": 100000,
        "description": "Farthest road from a point. Default 500."
    })
}

pub(crate) fn departure_schema() -> Value {
    json!({
        "type": "string",
        "description": "RFC 3339 time, for traffic and timed restrictions."
    })
}

/// Schema of `cost`, the cost model of a street request.
pub(crate) fn cost_schema(description: &str) -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "description": description,
        "properties": {
            "optimize": {"type": "string", "enum": ["fastest", "cheapest", "generalized"], "description": "`fastest` (default) only adds the price. `cheapest` minimizes money. `generalized` minimizes money plus time at `value_of_time_per_hour`."},
            "value_of_time_per_hour": {"type": "number"},
            "start_fee": {"type": "number"},
            "per_km": {"type": "number"},
            "per_minute": {"type": "number"},
            "toll_per_km": {"type": "number", "description": "On toll roads, added to `per_km`."},
            "currency": {"type": "string"},
            "zones": {"type": "array", "items": {"type": "object"}, "description": "Areas with charges: {id, polygon: [ring of [lon, lat]] or layer: {layer_id}, entry_charge, per_km, per_minute, cost_factor}."}
        }
    })
}

/// [`cost_schema`] for the tools other than `route`, which list the fields
/// only.
pub(crate) fn brief_cost_schema(description: &str) -> Value {
    let mut schema = cost_schema(description);
    schema["x-brief"] = json!(format!(
        "{description} {{optimize: fastest|cheapest|generalized, start_fee, per_km, per_minute, \
         toll_per_km, value_of_time_per_hour, currency, zones}}, as in `route`."
    ));
    schema
}

/// The `cost_model` of the REST API from `cost`.
pub(crate) fn cost_model(args: &Value) -> Option<Value> {
    args.get("cost").filter(|cost| cost.is_object()).cloned()
}

/// An object schema that rejects unknown fields.
pub(crate) fn object_schema(required: &[&str], properties: Value) -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "required": required,
        "properties": properties,
    })
}

pub(crate) fn is_detailed(args: &Value) -> bool {
    args.get("detail").and_then(Value::as_str) == Some("detailed")
}

pub(crate) fn flag(args: &Value, name: &str) -> bool {
    args.get(name).and_then(Value::as_bool).unwrap_or(false)
}

pub(crate) fn text<'a>(args: &'a Value, name: &str) -> Option<&'a str> {
    args.get(name).and_then(Value::as_str)
}

pub(crate) fn number(args: &Value, name: &str) -> Option<f64> {
    args.get(name).and_then(Value::as_f64)
}

pub(crate) fn integer(args: &Value, name: &str) -> Option<u64> {
    args.get(name).and_then(Value::as_u64)
}

/// The `snap` object of the REST API from `max_snap_distance_m`.
pub(crate) fn snap_options(args: &Value) -> Value {
    json!({"max_distance_m": number(args, "max_snap_distance_m").unwrap_or(500.0)})
}

/// Parses one point. `field` names the argument in error messages.
pub(crate) fn parse_point(
    value: &Value,
    default_id: &str,
    field: &str,
) -> Result<Point, ToolError> {
    let weight = value.get("weight").and_then(Value::as_f64);
    let (lon, lat, id) = match value {
        Value::Array(items) => {
            let lon = items.first().and_then(Value::as_f64);
            let lat = items.get(1).and_then(Value::as_f64);
            match (lon, lat) {
                (Some(lon), Some(lat)) => (lon, lat, None),
                _ => return Err(bad_point(field, value)),
            }
        }
        Value::Object(object) => {
            let lon = object.get("lon").and_then(Value::as_f64);
            let lat = object.get("lat").and_then(Value::as_f64);
            let id = object.get("id").and_then(Value::as_str).map(str::to_string);
            match (lon, lat) {
                (Some(lon), Some(lat)) => (lon, lat, id),
                _ => return Err(bad_point(field, value)),
            }
        }
        Value::String(text) => {
            let parts = text
                .split(',')
                .map(|part| part.trim().parse::<f64>())
                .collect::<Result<Vec<_>, _>>();
            match parts.as_deref() {
                Ok([lon, lat]) => (*lon, *lat, None),
                _ => {
                    return Err(ToolError::new(format!(
                        "`{field}`: \"{text}\" is not a coordinate pair. NetWeevil has no \
                         geocoder, so place names and addresses cannot be used. Give \
                         {POINT_FORMS}."
                    )));
                }
            }
        }
        _ => return Err(bad_point(field, value)),
    };
    if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
        let swapped = (-90.0..=90.0).contains(&lon) && (-180.0..=180.0).contains(&lat);
        let hint = if swapped {
            format!(" The values look swapped: use [{lat}, {lon}].")
        } else {
            String::new()
        };
        return Err(ToolError::new(format!(
            "`{field}`: [{lon}, {lat}] is not a valid [lon, lat] pair (longitude -180..180 \
             first, latitude -90..90 second).{hint}"
        )));
    }
    Ok(Point {
        id: id.unwrap_or_else(|| default_id.to_string()),
        lon,
        lat,
        weight,
    })
}

fn bad_point(field: &str, value: &Value) -> ToolError {
    ToolError::new(format!(
        "`{field}`: {value} is not a point. Give {POINT_FORMS}."
    ))
}

/// Parses a list of points. Points without an id get `<prefix><n>`.
pub(crate) fn parse_points(
    value: Option<&Value>,
    prefix: &str,
    field: &str,
) -> Result<Vec<Point>, ToolError> {
    let Some(items) = value.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    let mut points = Vec::with_capacity(items.len());
    let mut seen = std::collections::BTreeSet::new();
    for (index, item) in items.iter().enumerate() {
        let point = parse_point(
            item,
            &format!("{prefix}{}", index + 1),
            &format!("{field}[{index}]"),
        )?;
        if !seen.insert(point.id.clone()) {
            return Err(ToolError::new(format!(
                "`{field}`: the id `{}` is used twice. Give every point its own id, or leave \
                 the ids out.",
                point.id
            )));
        }
        points.push(point);
    }
    Ok(points)
}

/// Schema of the file alternative to the inline point list `inline`.
pub(crate) fn points_file_schema(inline: &str) -> Value {
    json!({
        "type": "string",
        "description": format!("CSV (lon, lat, id, weight) or GeoJSON file instead of `{inline}`.")
    })
}

/// Reads a point list from the inline argument `inline` or the file
/// argument `<inline>_file`. Exactly one of them must be given when
/// `required`.
pub(crate) fn points_from(
    ctx: &ToolContext,
    args: &Value,
    inline: &str,
    prefix: &str,
    max_points: usize,
    required: bool,
) -> Result<Vec<Point>, ToolError> {
    let file_key = format!("{inline}_file");
    let has_inline = args.get(inline).is_some_and(|value| !value.is_null());
    match (has_inline, text(args, &file_key)) {
        (true, Some(_)) => Err(ToolError::new(format!(
            "Give `{inline}` or `{file_key}`, not both."
        ))),
        (true, None) => {
            let points = parse_points(args.get(inline), prefix, inline)?;
            if points.len() > max_points {
                return Err(ToolError::new(format!(
                    "`{inline}` has {} points; at most {max_points} are accepted.",
                    points.len()
                )));
            }
            Ok(points)
        }
        (false, Some(path)) => crate::files::read_points(&ctx.server.0, path, prefix, max_points),
        (false, None) if required => Err(ToolError::new(format!(
            "Give `{inline}` (a list of points) or `{file_key}` (a file with points)."
        ))),
        (false, None) => Ok(Vec::new()),
    }
}

/// Rejects points that cannot be in the loaded dataset before the engine
/// runs, with a message that names the bounds. A swapped pair is the usual
/// cause, so the message says when swapping the values would fit.
pub(crate) async fn check_bounds(ctx: &ToolContext, points: &[Point]) -> Result<(), ToolError> {
    let Ok(service) = ctx.service().await else {
        return Ok(());
    };
    let bounds = &service["dataset"]["topology_bounds"];
    let (Some(min_lon), Some(min_lat), Some(max_lon), Some(max_lat)) = (
        bounds["min_lon"].as_f64(),
        bounds["min_lat"].as_f64(),
        bounds["max_lon"].as_f64(),
        bounds["max_lat"].as_f64(),
    ) else {
        return Ok(());
    };
    // Points a little outside can still snap to an edge at the border.
    let margin = 0.05;
    let inside = |lon: f64, lat: f64| {
        lon >= min_lon - margin
            && lon <= max_lon + margin
            && lat >= min_lat - margin
            && lat <= max_lat + margin
    };
    for point in points {
        if inside(point.lon, point.lat) {
            continue;
        }
        let hint = if inside(point.lat, point.lon) {
            format!(
                " The values look swapped: [{}, {}] is inside the dataset.",
                point.lat, point.lon
            )
        } else {
            String::new()
        };
        return Err(ToolError::new(format!(
            "Point `{}` at [lon {}, lat {}] is outside the loaded dataset `{}`, which covers \
             lon {min_lon:.4}..{max_lon:.4}, lat {min_lat:.4}..{max_lat:.4}.{hint} Use \
             coordinates inside these bounds.",
            point.id,
            point.lon,
            point.lat,
            service["dataset"]["dataset_id"].as_str().unwrap_or("?"),
        )));
    }
    Ok(())
}

/// Copies the named optional arguments into a REST request object.
pub(crate) fn copy_fields(args: &Value, target: &mut Map<String, Value>, names: &[&str]) {
    for name in names {
        if let Some(value) = args.get(*name)
            && !value.is_null()
        {
            target.insert((*name).to_string(), value.clone());
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{parse_point, parse_points};

    #[test]
    fn parses_the_three_point_forms() {
        let array = parse_point(&json!([6.5665, 53.2194]), "origin", "origin").unwrap();
        assert_eq!(
            (array.lon, array.lat, array.id.as_str()),
            (6.5665, 53.2194, "origin")
        );
        let object = parse_point(
            &json!({"lon": 6.5, "lat": 53.2, "id": "depot"}),
            "x",
            "origin",
        )
        .unwrap();
        assert_eq!(object.id, "depot");
        let string = parse_point(&json!("6.5, 53.2"), "x", "origin").unwrap();
        assert_eq!((string.lon, string.lat), (6.5, 53.2));
    }

    #[test]
    fn explains_swapped_and_named_points() {
        let swapped = parse_point(&json!([53.2194, 96.5]), "x", "origin").unwrap_err();
        assert!(
            swapped.message.contains("looks swapped") || swapped.message.contains("look swapped")
        );
        let named = parse_point(&json!("Groningen station"), "x", "origin").unwrap_err();
        assert!(named.message.contains("no geocoder"), "{}", named.message);
    }

    #[test]
    fn numbers_points_and_rejects_duplicate_ids() {
        let points =
            parse_points(Some(&json!([[6.5, 53.2], [6.6, 53.3]])), "o", "origins").unwrap();
        assert_eq!(points[1].id, "o2");
        let duplicate = parse_points(
            Some(&json!([{"lon": 6.5, "lat": 53.2, "id": "a"}, {"lon": 6.6, "lat": 53.3, "id": "a"}])),
            "o",
            "origins",
        )
        .unwrap_err();
        assert!(duplicate.message.contains("used twice"));
    }
}
