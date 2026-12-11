//! Operations as GeoJSON features, and features as operations.

use serde_json::{Map, Value, json};

use super::{Operation, OperationReport};
use crate::{EdgeValues, Result, ScenarioError, StreetState};

/// One feature for each operation of the network edits of a scenario. The
/// geometry shows what the operation did; the member `operation` holds the
/// operation itself, which an import reads back.
pub fn to_geojson(state: &StreetState, operations: &[Value]) -> Value {
    let features = operations
        .iter()
        .zip(&state.operations)
        .map(|(operation, report)| {
            let mut properties = Map::new();
            for name in ["id", "op", "note", "name"] {
                if let Some(value) = operation.get(name) {
                    properties.insert(name.into(), value.clone());
                }
            }
            properties.insert("operation".into(), operation.clone());
            json!({
                "type": "Feature",
                "geometry": geometry(state, report),
                "properties": properties,
            })
        })
        .collect::<Vec<_>>();
    json!({"type": "FeatureCollection", "features": features})
}

fn geometry(state: &StreetState, report: &OperationReport) -> Value {
    let (base, topology) = (state.patch.base(), state.topology());
    let mut shown = Vec::new();
    let mut lines = Vec::new();
    for (topology, edges) in [(topology, &report.edges), (base, &report.removed_edges)] {
        if !lines.is_empty() {
            break;
        }
        for &edge in edges {
            // One line for both directions of a street.
            let twin = topology.opposite_edge(edge);
            if !shown.iter().any(|&other| Some(other) == twin) {
                shown.push(edge);
                let points = topology.edge_points(edge as usize);
                lines.push(points.map(|p| [p.lon, p.lat]).collect::<Vec<_>>());
            }
        }
    }
    let points = report
        .nodes
        .iter()
        .filter_map(|&node| topology.nodes.get(node as usize))
        .map(|node| [node.lon(), node.lat()])
        .collect::<Vec<_>>();
    // An operation on a node shows the node, others show their streets.
    match (report.op, lines.as_slice(), points.as_slice()) {
        ("add_node" | "set_node" | "move_node", _, [point]) => {
            json!({"type": "Point", "coordinates": point})
        }
        (_, [line], _) => json!({"type": "LineString", "coordinates": line}),
        (_, [], [point]) => json!({"type": "Point", "coordinates": point}),
        (_, [], []) => Value::Null,
        (_, [], points) => json!({"type": "MultiPoint", "coordinates": points}),
        (_, lines, _) => json!({"type": "MultiLineString", "coordinates": lines}),
    }
}

/// Reads operations from features. A feature with a member `operation` is
/// that operation. Another line is a new street: members that name edge
/// attributes set them, `name` is its name, and the rest are OSM tags.
/// Another point is a new node, which splits a street that is near.
pub fn from_geojson(value: &Value) -> Result<Vec<Value>> {
    let features = match value.get("type").and_then(Value::as_str) {
        Some("FeatureCollection") => value.get("features").and_then(Value::as_array),
        Some("Feature") => None,
        _ => {
            return Err(ScenarioError::invalid(
                "expected a GeoJSON FeatureCollection or Feature",
            ));
        }
    };
    let features = features.map_or(std::slice::from_ref(value), Vec::as_slice);
    features
        .iter()
        .enumerate()
        .map(|(index, feature)| {
            operation(feature)
                .and_then(|value| Operation::from_value(&value).map(|_| value))
                .map_err(|error| error.within(format!("feature {}", index + 1)))
        })
        .collect()
}

fn operation(feature: &Value) -> Result<Value> {
    let none = Map::new();
    let properties = feature
        .get("properties")
        .and_then(Value::as_object)
        .unwrap_or(&none);
    if let Some(operation) = properties
        .get("operation")
        .filter(|value| value.is_object())
    {
        return Ok(operation.clone());
    }
    let geometry = feature.get("geometry").unwrap_or(&Value::Null);
    let coordinates = geometry.get("coordinates").unwrap_or(&Value::Null);
    let point = |value: &Value| -> Result<Value> {
        let numbers = value.as_array().map(Vec::as_slice).unwrap_or_default();
        match numbers {
            [lon, lat] | [lon, lat, _] if lon.is_number() && lat.is_number() => {
                Ok(json!([lon, lat]))
            }
            _ => Err(ScenarioError::invalid("a position is [lon, lat]")),
        }
    };
    match geometry.get("type").and_then(Value::as_str) {
        Some("Point") => {
            let signal = properties.get("highway").and_then(Value::as_str);
            Ok(json!({
                "op": "add_node", "at": point(coordinates)?,
                "traffic_signal": signal == Some("traffic_signals"),
            }))
        }
        Some("LineString") => {
            let points = coordinates
                .as_array()
                .into_iter()
                .flatten()
                .map(point)
                .collect::<Result<Vec<_>>>()?;
            let (mut set, mut tags) = (Map::new(), Map::new());
            for (name, value) in properties {
                let text = match value {
                    Value::String(text) => text.clone(),
                    Value::Number(number) => number.to_string(),
                    Value::Bool(true) => "yes".into(),
                    Value::Bool(false) => "no".into(),
                    Value::Null => continue,
                    _ => {
                        return Err(ScenarioError::invalid(format!(
                            "'{name}' is not a text or a number"
                        )));
                    }
                };
                let attribute = Map::from_iter([(name.clone(), value.clone())]);
                let known = !matches!(name.as_str(), "highway" | "surface" | "smoothness" | "toll")
                    && serde_json::from_value::<EdgeValues>(attribute.into()).is_ok();
                if known {
                    set.insert(name.clone(), value.clone());
                } else if name != "id" && name != "name" {
                    tags.insert(name.clone(), text.into());
                }
            }
            let mut operation = json!({
                "op": "add_edge", "points": points, "tags": tags, "set": set,
            });
            if let Some(name) = properties.get("name").filter(|name| name.is_string()) {
                operation["name"] = name.clone();
            }
            Ok(operation)
        }
        Some(other) => Err(ScenarioError::invalid(format!(
            "a {other} without a member 'operation' is no network edit; use lines and points"
        ))),
        None => Err(ScenarioError::invalid("it has no geometry")),
    }
}
