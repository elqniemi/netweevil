//! GeoJSON and CSV forms of the results. The GeoJSON properties are numbers
//! and strings only, so that a GIS reads every one as a field.

use serde_json::{Map, Value, json};

use super::sweep::{BottleneckResult, BottleneckRow};
use super::{ResilienceRoute, ResilienceRouteResult, StructureFeature, StructuresResult};

fn join<T: ToString>(values: &[T]) -> String {
    values
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

fn serde_label<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_string))
        .unwrap_or_default()
}

fn structure_properties(structure: &StructureFeature) -> Map<String, Value> {
    let mut properties = Map::new();
    let mut put = |key: &str, value: Value| {
        if !value.is_null() {
            properties.insert(key.to_string(), value);
        }
    };
    put("feature_type", json!("structure"));
    put("id", json!(structure.id));
    put("kind", json!(structure.kind.label()));
    put("status", json!(structure.status.label()));
    put("name", json!(structure.name));
    put("ref", json!(structure.reference));
    put("way_ids", json!(join(&structure.way_ids)));
    put("length_m", json!(structure.length_m));
    put("road_class", json!(serde_label(&structure.road_class)));
    put("max_height_m", json!(structure.limits.max_height_m));
    put("max_weight_t", json!(structure.limits.max_weight_t));
    put("max_width_m", json!(structure.limits.max_width_m));
    put("max_length_m", json!(structure.limits.max_length_m));
    put("max_axle_load_t", json!(structure.limits.max_axle_load_t));
    if !structure.on_routes.is_empty() {
        put("on_routes", json!(join(&structure.on_routes)));
    }
    put("position_m", json!(structure.position_m));
    put("score", json!(structure.score));
    put("extra_time_s", json!(structure.extra_time_s));
    put("route_left", json!(structure.route_left));
    properties
}

fn structure_geometry(structure: &StructureFeature) -> Value {
    if structure.lines.is_empty() {
        json!({"type": "Point", "coordinates": [structure.lon, structure.lat]})
    } else {
        json!({"type": "MultiLineString", "coordinates": structure.lines})
    }
}

fn route_feature(route_id: &str, route: &ResilienceRoute) -> Option<Value> {
    let geometry = route.geometry.as_ref()?;
    let mut properties = Map::new();
    let mut put = |key: &str, value: Value| {
        if !value.is_null() {
            properties.insert(key.to_string(), value);
        }
    };
    put("feature_type", json!("route"));
    put("route_id", json!(route_id));
    put("rank", json!(route.rank));
    put("role", json!(serde_label(&route.role)));
    put("travel_time_s", json!(route.travel_time_s));
    put("distance_m", json!(route.distance_m));
    put("extra_time_s", json!(route.extra_time_s));
    put("shared_share", json!(route.shared_share));
    put("certainty", json!(route.certainty));
    put("lowest_score", json!(route.lowest_score));
    put(
        "weakest_way_id",
        json!(route.weakest_section.as_ref().map(|section| section.way_id)),
    );
    put("structure_count", json!(route.structure_count));
    Some(json!({
        "type": "Feature",
        "properties": properties,
        "geometry": {"type": "LineString", "coordinates": geometry},
    }))
}

fn collection(features: Vec<Value>) -> Value {
    json!({"type": "FeatureCollection", "features": features})
}

/// The routes of a result as a GeoJSON feature collection of lines.
pub fn resilience_routes_geojson(result: &ResilienceRouteResult) -> Value {
    collection(
        result
            .routes
            .iter()
            .filter_map(|route| route_feature(&result.route_id, route))
            .collect(),
    )
}

/// The structures of an inventory as a GeoJSON feature collection: one
/// multi-line feature for each structure, then the routes of the request.
pub fn structures_geojson(result: &StructuresResult) -> Value {
    let mut features = result
        .structures
        .iter()
        .map(|structure| {
            json!({
                "type": "Feature",
                "id": structure.id,
                "properties": structure_properties(structure),
                "geometry": structure_geometry(structure),
            })
        })
        .collect::<Vec<_>>();
    if let Some(route) = &result.route {
        features.extend(
            route
                .routes
                .iter()
                .filter_map(|found| route_feature(&route.route_id, found)),
        );
    }
    collection(features)
}

fn row_properties(row: &BottleneckRow, properties: &mut Map<String, Value>) {
    let mut put = |key: &str, value: Value| {
        if !value.is_null() {
            properties.insert(key.to_string(), value);
        }
    };
    put("feature_type", json!("bottleneck"));
    put("pair_id", json!(row.pair_id));
    put("outcome", json!(row.outcome.label()));
    put("on_routes", json!(join(&row.on_routes)));
    put("position_m", json!(row.position_m));
    put("travel_time_s", json!(row.travel_time_s));
    put("distance_m", json!(row.distance_m));
    put("extra_time_s", json!(row.extra_time_s));
    put("extra_distance_m", json!(row.extra_distance_m));
    put("certainty", json!(row.certainty));
    put("lowest_score", json!(row.lowest_score));
}

/// The rows of a sweep as a GeoJSON feature collection: one feature for
/// each row with the geometry of its structure, then the routes of the
/// pairs.
pub fn bottlenecks_geojson(result: &BottleneckResult) -> Value {
    let by_id = result
        .structures
        .iter()
        .map(|structure| (structure.id.as_str(), structure))
        .collect::<std::collections::HashMap<_, _>>();
    let mut features = Vec::new();
    for row in &result.rows {
        let Some(structure) = by_id.get(row.structure_id.as_str()) else {
            continue;
        };
        let mut properties = structure_properties(structure);
        row_properties(row, &mut properties);
        features.push(json!({
            "type": "Feature",
            "properties": properties,
            "geometry": structure_geometry(structure),
        }));
    }
    for pair in &result.pairs {
        features.extend(
            pair.routes
                .iter()
                .filter_map(|route| route_feature(&pair.pair_id, route)),
        );
    }
    collection(features)
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

/// The rows of a sweep as CSV with a header.
pub fn bottlenecks_csv(result: &BottleneckResult) -> String {
    let mut csv = String::from(
        "pair_id,structure_id,kind,name,ref,way_ids,length_m,road_class,on_routes,position_m,\
         outcome,travel_time_s,distance_m,extra_time_s,extra_distance_m,certainty,lowest_score,\
         lon,lat\n",
    );
    let number = |value: Option<f64>, digits: usize| {
        value.map_or(String::new(), |value| format!("{value:.digits$}"))
    };
    for row in &result.rows {
        let fields = [
            csv_field(&row.pair_id),
            csv_field(&row.structure_id),
            row.kind.label().to_string(),
            csv_field(row.name.as_deref().unwrap_or_default()),
            csv_field(row.reference.as_deref().unwrap_or_default()),
            row.way_ids
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(";"),
            format!("{:.0}", row.length_m),
            serde_label(&row.road_class),
            row.on_routes
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(";"),
            number(row.position_m, 0),
            row.outcome.label().to_string(),
            number(row.travel_time_s, 1),
            row.distance_m
                .map_or(String::new(), |value| value.to_string()),
            number(row.extra_time_s, 1),
            row.extra_distance_m
                .map_or(String::new(), |value| value.to_string()),
            number(row.certainty, 6),
            number(row.lowest_score, 4),
            format!("{:.6}", row.lon),
            format!("{:.6}", row.lat),
        ];
        csv.push_str(&fields.join(","));
        csv.push('\n');
    }
    csv
}
