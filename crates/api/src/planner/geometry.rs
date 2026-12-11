//! Where the items of a comparison are on the map: from the points of the
//! request, the cells and edges that keys name, and the geometries of the
//! response.

use std::collections::HashMap;

use netweevil_core::TopologyBundle;
use netweevil_scenario::compare::{Analysis, Difference, DifferenceItem, ItemState};
use serde_json::{Map, Value, json};

/// Positions and shapes that one request and its response have.
pub(super) struct Places {
    analysis: Analysis,
    /// `[lon, lat]` by the list that holds the point and its id.
    points: HashMap<(&'static str, String), [f64; 2]>,
    /// The two ends of a pair, by its id.
    pairs: HashMap<String, [[f64; 2]; 2]>,
    /// Geometries of the response, by the key of the item.
    shapes: HashMap<String, Value>,
}

impl Places {
    pub(super) fn read(analysis: Analysis, request: &[u8], response: &[u8]) -> Self {
        let mut places = Self {
            analysis,
            points: HashMap::new(),
            pairs: HashMap::new(),
            shapes: HashMap::new(),
        };
        if let Ok(request) = serde_json::from_slice::<Value>(request) {
            places.collect(&request, "");
        }
        let routes = matches!(
            analysis,
            Analysis::Route | Analysis::Directions | Analysis::ServiceArea
        );
        let routes = routes || matches!(analysis, Analysis::IndoorRoute | Analysis::Waypoints);
        let routes = routes || analysis.is_transit();
        if routes && let Ok(mut response) = serde_json::from_slice::<Value>(response) {
            let result = match response.get_mut("result") {
                Some(result) => result.take(),
                None => response,
            };
            places.shape(&result);
        }
        places
    }

    /// Finds every object with an id and a position. `list` is the one of
    /// [`LISTS`] around it, because ids of two lists can be equal.
    fn collect(&mut self, value: &Value, list: &'static str) {
        match value {
            Value::Object(object) => {
                let position = position(value);
                let id = object.get("id").and_then(id_text);
                if let (Some(id), Some(position)) = (&id, position) {
                    self.points.entry((list, id.clone())).or_insert(position);
                }
                let pair = object.get("pair_id").and_then(id_text);
                // A transit journey names its ends with `route_id`.
                let pair = pair.or_else(|| {
                    let ends =
                        object.get("origin").is_some() && object.get("destination").is_some();
                    ends.then(|| object.get("route_id").and_then(id_text))
                        .flatten()
                });
                let ends = [
                    object.get("origin").or_else(|| object.get("pickup")),
                    object
                        .get("destination")
                        .or_else(|| object.get("dropoff"))
                        .or_else(|| object.get("delivery")),
                ]
                .map(|end| end.and_then(self::position));
                if let (Some(id), [Some(from), Some(to)]) = (pair.or(id), ends) {
                    self.pairs.insert(id, [from, to]);
                }
                for (name, value) in object {
                    let inner = LISTS.into_iter().find(|list| list == name);
                    self.collect(value, inner.unwrap_or(list));
                }
            }
            Value::Array(items) => items.iter().for_each(|value| self.collect(value, list)),
            _ => {}
        }
    }

    fn shape(&mut self, result: &Value) {
        match self.analysis {
            Analysis::ServiceArea => {
                // Merged areas name no origin. With one origin, the area is
                // the one of that origin.
                let only = &result["summaries"][0]["origin_id"];
                let only = only.as_str().filter(|_| result["origin_count"] == 1);
                for area in result["features"].as_array().into_iter().flatten() {
                    let shape = &area["geometry"];
                    let polygon = shape["type"].as_str();
                    if polygon.is_some_and(|kind| kind.ends_with("Polygon")) {
                        let name = |member: &str| area[member].as_str();
                        let origin = name("origin_id").or(only).unwrap_or("");
                        let key = [origin, name("threshold_id").unwrap_or("")].join("\n");
                        self.shapes.insert(key, shape.clone());
                    }
                }
            }
            Analysis::TransitRoute | Analysis::TransitDirections => self.journey(result),
            Analysis::TransitBatch => {
                for item in result["items"].as_array().into_iter().flatten() {
                    self.journey(&item["result"]);
                }
            }
            Analysis::TransitServiceArea => {}
            Analysis::Waypoints => {
                for leg in result["legs"].as_array().into_iter().flatten() {
                    let end = |side: &str| leg[side]["point_id"].as_str().unwrap_or("").to_string();
                    let key = [end("origin"), end("destination")].join("\n");
                    self.shapes
                        .extend(line(&leg["geometry"]).map(|line| (key, line)));
                }
            }
            _ => {
                let route = if result["route"].is_object() {
                    &result["route"]
                } else {
                    result
                };
                let key = route["route_id"].as_str().unwrap_or("").to_string();
                let shape = line(&route["geometry"]);
                self.shapes.extend(shape.map(|line| (key, line)));
            }
        }
    }

    /// The legs of a transit journey as one line, by its `route_id`.
    fn journey(&mut self, result: &Value) {
        let points = result["legs"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|leg| leg["geometry"].as_array().into_iter().flatten())
            .cloned()
            .collect::<Vec<_>>();
        let key = result["route_id"].as_str().unwrap_or("").to_string();
        let shape = line(&Value::Array(points));
        self.shapes.extend(shape.map(|line| (key, line)));
    }

    fn of(&self, key: &Map<String, Value>, topology: &TopologyBundle) -> Option<Value> {
        let text = |name: &str| key.get(name).and_then(id_text);
        let whole = key.values().filter_map(id_text).collect::<Vec<_>>();
        if let Some(shape) = self.shapes.get(&whole.join("\n")) {
            return Some(shape.clone());
        }
        let point = |list, id: String| self.points.get(&(list, id)).copied();
        if let Some(edge) = key.get("edge_id").and_then(Value::as_u64) {
            let edge = edge as usize;
            return (edge < topology.edge_count()).then(|| {
                let line = topology.edge_geometry(edge);
                let line = line.iter().map(|[lon, lat, _]| [*lon, *lat]);
                json!({"type": "LineString", "coordinates": line.collect::<Vec<_>>()})
            });
        }
        if let Some(cell) = text("cell") {
            let cell = netweevil_h3::parse_cell(&cell).ok()?;
            let ring = netweevil_h3::cell_ring(cell);
            return Some(json!({"type": "Polygon", "coordinates": [ring]}));
        }
        let ends = match (text("origin_id"), text("destination_id")) {
            (Some(from), Some(to)) => Some([point("", from)?, point("destinations", to)?]),
            _ => ["pair_id", "request_id", "route_id"]
                .iter()
                .find_map(|name| self.pairs.get(&text(name)?).copied()),
        };
        if let Some(ends) = ends {
            return Some(json!({"type": "LineString", "coordinates": ends}));
        }
        ["origin_id", "stop_id", "facility_id", "job_id", "point_id"]
            .iter()
            .find_map(|name| point("", text(name)?))
            .map(|point| json!({"type": "Point", "coordinates": point}))
            .or_else(|| {
                // A site on a cell layer has the name of its cell.
                let cell = netweevil_h3::parse_cell(&text("facility_id")?).ok()?;
                let centre = netweevil_h3::cell_center(cell);
                Some(json!({"type": "Point", "coordinates": centre}))
            })
    }
}

/// Lists whose ids are apart from those of the items of a result.
const LISTS: [&str; 3] = ["demand", "destinations", "fleet"];

fn id_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn position(value: &Value) -> Option<[f64; 2]> {
    Some([value["lon"].as_f64()?, value["lat"].as_f64()?])
}

/// A line of a response: a list of positions or a GeoJSON geometry.
fn line(value: &Value) -> Option<Value> {
    if value["type"].is_string() {
        return Some(value.clone());
    }
    let points = value.as_array().filter(|points| points.len() > 1)?;
    let points = points
        .iter()
        .map(|point| match point {
            Value::Array(point) => Some(json!([point.first()?, point.get(1)?])),
            _ => position(point).map(|point| json!(point)),
        })
        .collect::<Option<Vec<_>>>()?;
    Some(json!({"type": "LineString", "coordinates": points}))
}

/// Adds a geometry to each listed item that has a place.
/// `topologies` are the networks of the baseline and of the scenario.
pub(super) fn place(
    difference: &mut Difference,
    [base_topology, topology]: [&TopologyBundle; 2],
    baseline: &Places,
    scenario: &Places,
) {
    for item in &mut difference.items {
        let DifferenceItem {
            key,
            state,
            geometry,
            baseline_geometry,
            ..
        } = item;
        let before = baseline.of(key, base_topology);
        let after = scenario.of(key, topology);
        *geometry = match state {
            ItemState::Lost => before.clone().or_else(|| after.clone()),
            _ => after.or_else(|| before.clone()),
        };
        *baseline_geometry = before.filter(|before| Some(before) != geometry.as_ref());
    }
}
