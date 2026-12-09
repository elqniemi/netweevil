//! `distribute_demand`: values of polygons or points, such as census
//! counts, onto weighted points or H3 cells.

use serde_json::{Map, Value, json};

use crate::files;
use crate::input::{copy_fields, integer, object_schema, text};
use crate::output::{fit_rows, out_schema, round};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

/// Most target points that a CSV file can have.
const MAX_TARGETS: usize = 1_000_000;

pub(crate) fn tool() -> Tool {
    Tool {
        name: "distribute_demand",
        title: "Make demand points or cells",
        description: "Spreads the values of polygons or points, such as the population of census \
                      districts, over `targets` such as buildings, over H3 cells, or to one point \
                      for each feature. The total stays the same. The result file is a \
                      `demand_file` for `location_allocation` when it has points.",
        input_schema: object_schema(
            &[],
            json!({
                "features": {"type": "object", "description": "GeoJSON FeatureCollection with the values."},
                "features_file": {"type": "string", "description": "GeoJSON file instead of `features`."},
                "value": {"type": "string", "description": "Property with the value. Default: 1 for each feature."},
                "crs": {"type": "string", "description": "Of the features, e.g. `EPSG:28992`. Default WGS84."},
                "targets": {"type": "object", "description": "GeoJSON points that share the value of the polygon around them."},
                "targets_file": {"type": "string", "description": "GeoJSON or CSV (lon, lat, id, weight) file instead of `targets`."},
                "target_weight": {"type": "string", "description": "Property of GeoJSON targets that sets the shares. Default: equal shares."},
                "resolution": {"type": "integer", "minimum": 0, "maximum": 15, "description": "H3 cells of this resolution (9 is about 200 m) instead of points."},
                "measure": {"type": "string", "enum": ["value", "area", "share"], "description": "What a polygon gives a cell: its value (default), the overlap in m2 or the overlap as a share of the cell."},
                "store_layer": {"type": "object", "additionalProperties": false, "required": ["layer_id"], "description": "Store the cells as a column of a cell layer. Needs a server with `--allow-write`.", "properties": {"layer_id": {"type": "string"}, "column": {"type": "string"}}}
            }),
        ),
        output_schema: out_schema(json!({
            "source_total": {"type": "number"},
            "output_total": {"type": "number", "description": "Equal to `source_total`, except with `measure`."},
            "feature_count": {"type": "integer"},
            "skipped_features": {"type": "integer", "description": "Without a value, or not a point or polygon."},
            "polygons_without_targets": {"type": "integer", "description": "Their value stays at the centroid."},
            "targets_outside": {"type": "integer"},
            "point_count": {"type": "integer"},
            "cell_count": {"type": "integer"},
            "largest": {"type": "array", "description": "The rows with the most weight.", "items": {"type": "object", "properties": {"id": {"type": "string"}, "location": {"type": "array", "items": {"type": "number"}}, "cell": {"type": "string"}, "weight": {"type": "number"}}}},
            "layer_id": {"type": "string"}
        })),
        // `store_layer` writes. The server refuses it without
        // `--allow-write`, and the tool list is not read-only with it.
        access: Access::Read,
        idempotent: true,
        requires_route: Some("/v1/demand/distribute"),
        run,
    }
}

/// The GeoJSON of `name` or of the file `<name>_file`.
fn collection(ctx: &ToolContext, args: &Value, name: &str) -> Result<Option<Value>, ToolError> {
    let key = format!("{name}_file");
    let inline = args.get(name).filter(|value| value.is_object());
    match (inline, text(args, &key)) {
        (Some(_), Some(_)) => Err(ToolError::new(format!(
            "Give `{name}` or `{key}`, not both."
        ))),
        (Some(value), None) => Ok(Some(value.clone())),
        (None, Some(path)) => files::read_json(&ctx.server.0, path).map(Some),
        (None, None) => Ok(None),
    }
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let store = args.get("store_layer").filter(|layer| layer.is_object());
        if store.is_some() && !ctx.server.0.config.allow_write {
            return Err(ToolError::new(
                "`store_layer` writes a cell layer and this server is read-only. Leave it out; the \
                 cells are in the result file. Or ask the operator to restart the server with \
                 `--allow-write`.",
            ));
        }
        if args.get("resolution").is_none() && (store.is_some() || args.get("measure").is_some()) {
            return Err(ToolError::new(
                "`store_layer` and `measure` need `resolution`: they are for H3 cells.",
            ));
        }
        let Some(features) = collection(ctx, &args, "features")? else {
            return Err(ToolError::new(
                "Give the data as `features` (a GeoJSON FeatureCollection) or `features_file`.",
            ));
        };
        let csv_targets = text(&args, "targets_file")
            .filter(|path| path.to_ascii_lowercase().ends_with(".csv"))
            .filter(|_| args.get("targets").is_none());
        let mut target_weight = text(&args, "target_weight");
        let targets = match csv_targets {
            Some(path) => {
                if target_weight.is_some_and(|name| name != "weight") {
                    return Err(ToolError::new(
                        "A CSV `targets_file` has its shares in the column `weight`. Rename the \
                         column, or use a GeoJSON file.",
                    ));
                }
                let points = files::read_points(&ctx.server.0, path, "t", MAX_TARGETS)?;
                if points.iter().any(|point| point.weight.is_some()) {
                    target_weight = Some("weight");
                }
                let features = points
                    .iter()
                    .map(|point| {
                        json!({
                            "type": "Feature",
                            "id": point.id,
                            "properties": {"id": point.id, "weight": point.weight},
                            "geometry": {"type": "Point", "coordinates": point.lon_lat()},
                        })
                    })
                    .collect::<Vec<_>>();
                Some(json!({"type": "FeatureCollection", "features": features}))
            }
            None => collection(ctx, &args, "targets")?,
        };
        if targets.is_some() && args.get("resolution").is_some() {
            return Err(ToolError::new(
                "Give `targets` for points or `resolution` for cells, not both.",
            ));
        }
        let mut body = Map::new();
        body.insert("features".to_string(), features);
        copy_fields(
            &args,
            &mut body,
            &["value", "crs", "resolution", "measure", "store_layer"],
        );
        if let Some(targets) = targets {
            body.insert("targets".to_string(), targets);
            if let Some(weight) = target_weight {
                body.insert("target_weight".to_string(), json!(weight));
            }
        }
        let reply = ctx
            .api("POST", "/v1/demand/distribute", Some(&Value::Object(body)))
            .await?;
        let report = &reply["report"];
        let cells = reply["cells"].as_array();
        let rows = cells
            .or_else(|| reply["points"].as_array())
            .map(Vec::as_slice)
            .unwrap_or_default();
        let (link, what) = if cells.is_some() {
            let file = json!({"cells": rows});
            let description = format!("All {} cells with their weight", rows.len());
            (
                ctx.server
                    .0
                    .results
                    .write(ctx.tool_name, false, &file, &description),
                "H3 cell(s)",
            )
        } else {
            let file = points_geojson(rows);
            let description = format!("All {} points with their weight", rows.len());
            (
                ctx.server
                    .0
                    .results
                    .write(ctx.tool_name, true, &file, &description),
                "point(s)",
            )
        };
        let weight = |row: &Value| row["weight"].as_f64().unwrap_or(0.0);
        let mut order = rows.iter().collect::<Vec<_>>();
        order.sort_by(|a, b| weight(b).total_cmp(&weight(a)));
        let largest = order
            .into_iter()
            .take(10)
            .map(|row| match row["cell"].as_str() {
                Some(cell) => json!({"cell": cell, "weight": round(weight(row), 2)}),
                None => json!({
                    "id": row["id"],
                    "location": [
                        round(row["lon"].as_f64().unwrap_or(0.0), 5),
                        round(row["lat"].as_f64().unwrap_or(0.0), 5),
                    ],
                    "weight": round(weight(row), 2),
                }),
            })
            .collect::<Vec<_>>();
        let (largest, _) = fit_rows(largest, ctx.budget());
        let total = round(report["output_total"].as_f64().unwrap_or(0.0), 2);
        let mut summary = format!(
            "{} feature(s) became {} {what} with a total of {total}.",
            report["features"],
            rows.len()
        );
        let count = |name: &str| report[name].as_u64().unwrap_or(0);
        if count("skipped") > 0 {
            summary.push_str(&format!(" {} without a value skipped.", count("skipped")));
        }
        if count("polygons_without_targets") > 0 {
            summary.push_str(&format!(
                " {} polygon(s) have no target inside; their value is at the centroid.",
                count("polygons_without_targets")
            ));
        }
        let mut out = json!({
            "source_total": round(report["source_total"].as_f64().unwrap_or(0.0), 2),
            "output_total": total,
            "feature_count": report["features"],
            "skipped_features": report["skipped"],
            "polygons_without_targets": report["polygons_without_targets"],
            "targets_outside": report["targets_outside"],
            "largest": largest,
        });
        out[if cells.is_some() {
            "cell_count"
        } else {
            "point_count"
        }] = json!(rows.len());
        if let Some(layer) = store {
            let layer_id = layer["layer_id"].as_str().unwrap_or("?");
            summary.push_str(&format!(" Stored in the cell layer `{layer_id}`."));
            out["layer_id"] = json!(layer_id);
        }
        out["summary"] = json!(summary);
        if integer(&args, "resolution").is_none() && rows.iter().all(|row| weight(row) == 0.0) {
            out["hint"] = json!("Every weight is 0. Check the name in `value`.");
        }
        Ok(ToolOutput::new(out).with_link(link))
    })
}

/// Weighted points as GeoJSON, with `id` and `weight` as properties.
fn points_geojson(rows: &[Value]) -> Value {
    let features = rows
        .iter()
        .map(|row| {
            let mut properties = row.as_object().cloned().unwrap_or_default();
            let lon = properties.remove("lon");
            let lat = properties.remove("lat");
            json!({
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [lon, lat]},
                "properties": properties,
            })
        })
        .collect::<Vec<_>>();
    json!({"type": "FeatureCollection", "features": features})
}
