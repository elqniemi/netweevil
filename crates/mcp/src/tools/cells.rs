//! `h3_cells` (read) and `edit_h3_layer` (write): H3 cell layers, network
//! summaries per cell and point aggregation.

use serde_json::{Map, Value, json};

use crate::input::{
    copy_fields, integer, object_schema, points_file_schema, points_from, points_schema, text,
};
use crate::output::{fit_rows, out_schema, round};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

const RESOLUTION: &str = "H3 resolution 0 to 15. Cell edge length is about 1.4 km at 7, 530 m at 8, 200 m at 9 and 75 m at 10.";

pub(crate) fn read_tool() -> Tool {
    Tool {
        name: "h3_cells",
        title: "H3 cell layers and summaries",
        description: "Works with H3 hexagon cells. `action` selects one of: `list_layers` (the \
                      stored cell layers with their columns), `get_layer` (the cells and values \
                      of one layer), `network_summary` (node count, edge count and road length \
                      of the loaded dataset per cell of one resolution) and `aggregate_points` \
                      (count points and sum their weights per cell). Returns the cells with the \
                      largest values inline and all cells in a result file. Stored layers can \
                      feed other analyses, for example demand weights.",
        input_schema: object_schema(
            &["action"],
            json!({
                "action": {"type": "string", "enum": ["list_layers", "get_layer", "network_summary", "aggregate_points"]},
                "layer_id": {"type": "string", "description": "For `get_layer`."},
                "resolution": {"type": "integer", "minimum": 0, "maximum": 15, "description": format!("For `network_summary` and `aggregate_points`. {RESOLUTION}")},
                "points": points_schema("For `aggregate_points`: the points; a point can have a `weight`.", 5000),
                "points_file": points_file_schema("the points to aggregate"),
                "sort_by": {"type": "string", "description": "Column that orders the inline rows, largest first. Defaults: `edge_length_m` for `network_summary`, `weight` for `aggregate_points`, the first column for `get_layer`."},
                "limit": {"type": "integer", "minimum": 1, "maximum": 500, "description": "Inline rows. Default 25."}
            }),
        ),
        output_schema: out_schema(json!({
            "layers": {"type": "array", "items": {"type": "object"}},
            "layer_id": {"type": "string"},
            "resolution": {"type": "integer"},
            "cell_count": {"type": "integer"},
            "columns": {"type": "array", "items": {"type": "string"}},
            "totals": {"type": "object", "description": "Sum of each column over all cells."},
            "cells": {"type": "array", "items": {"type": "object"}, "description": "Rows with `cell` (H3 id) and one field per column."}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: None,
        run: read,
    }
}

fn read(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let limit = integer(&args, "limit").unwrap_or(25) as usize;
        match text(&args, "action").unwrap_or("") {
            "list_layers" => {
                let reply = ctx.api("GET", "/v1/h3/layers", None).await?;
                let layers = reply["layers"].as_array().cloned().unwrap_or_default();
                let rows = layers
                    .iter()
                    .map(|layer| {
                        json!({
                            "layer_id": layer["layer_id"],
                            "label": layer["label"],
                            "cell_count": layer["cell_count"],
                            "resolutions": layer["resolutions"],
                            "columns": layer["columns"],
                        })
                    })
                    .collect::<Vec<_>>();
                let mut out = json!({
                    "summary": format!("{} stored cell layer(s).", rows.len()),
                    "layers": rows,
                });
                if layers.is_empty() {
                    out["hint"] = json!(
                        "No layer is stored. `edit_h3_layer` creates one (needs --allow-write); \
                         `network_summary` and `aggregate_points` work without a layer."
                    );
                }
                Ok(ToolOutput::new(out))
            }
            "get_layer" => {
                let layer_id = text(&args, "layer_id").ok_or_else(|| {
                    ToolError::new("`get_layer` needs `layer_id`. `list_layers` shows the ids.")
                })?;
                let reply = ctx
                    .api("GET", &format!("/v1/h3/layers/{layer_id}"), None)
                    .await?;
                let layer = &reply["layer"];
                let columns = layer["columns"]
                    .as_array()
                    .map(|columns| {
                        columns
                            .iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let rows = layer["cells"]
                    .as_object()
                    .map(|cells| {
                        cells
                            .iter()
                            .map(|(cell, values)| {
                                let mut row = Map::new();
                                row.insert("cell".to_string(), json!(cell));
                                for (column, value) in
                                    columns.iter().zip(values.as_array().into_iter().flatten())
                                {
                                    row.insert(column.clone(), value.clone());
                                }
                                Value::Object(row)
                            })
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let sort = text(&args, "sort_by")
                    .map(str::to_string)
                    .or_else(|| columns.first().cloned());
                let mut out = table(ctx, rows, &columns, sort.as_deref(), limit, "cell layer");
                out.structured["layer_id"] = json!(layer_id);
                Ok(out)
            }
            "network_summary" => {
                let resolution = integer(&args, "resolution").ok_or_else(|| {
                    ToolError::new(format!(
                        "`network_summary` needs `resolution`. {RESOLUTION}"
                    ))
                })?;
                let reply = ctx
                    .api(
                        "GET",
                        &format!("/v1/h3/network?resolution={resolution}"),
                        None,
                    )
                    .await
                    .map_err(|error| {
                        ToolError::new(format!(
                            "{} Use a coarser (smaller) resolution.",
                            error.message
                        ))
                    })?;
                let rows = reply["cells"].as_array().cloned().unwrap_or_default();
                let columns = ["node_count", "edge_count", "edge_length_m"].map(str::to_string);
                let sort = text(&args, "sort_by").unwrap_or("edge_length_m");
                let mut out = table(
                    ctx,
                    rows,
                    &columns,
                    Some(sort),
                    limit,
                    "network summary per cell",
                );
                out.structured["resolution"] = json!(resolution);
                Ok(out)
            }
            "aggregate_points" => {
                let resolution = integer(&args, "resolution").ok_or_else(|| {
                    ToolError::new(format!(
                        "`aggregate_points` needs `resolution`. {RESOLUTION}"
                    ))
                })?;
                let points = points_from(ctx, &args, "points", "p", 200_000, true)?;
                let body = json!({
                    "points": points.iter().map(|point| {
                        let mut row = json!({"lon": point.lon, "lat": point.lat});
                        if let Some(weight) = point.weight {
                            row["weight"] = json!(weight);
                        }
                        row
                    }).collect::<Vec<_>>(),
                    "resolutions": [resolution],
                });
                let reply = ctx.api("POST", "/v1/h3/aggregate", Some(&body)).await?;
                let mut rows = reply["cells"].as_array().cloned().unwrap_or_default();
                for row in &mut rows {
                    if let Some(object) = row.as_object_mut() {
                        object.remove("resolution");
                    }
                }
                let columns = rows
                    .first()
                    .and_then(Value::as_object)
                    .map(|row| {
                        row.keys()
                            .filter(|key| *key != "cell" && row[*key].is_number())
                            .cloned()
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();
                let sort = text(&args, "sort_by").map(str::to_string).or_else(|| {
                    ["weight", "count"]
                        .iter()
                        .find(|name| columns.iter().any(|column| column == *name))
                        .map(|name| (*name).to_string())
                });
                let mut out = table(
                    ctx,
                    rows,
                    &columns,
                    sort.as_deref(),
                    limit,
                    "aggregated points per cell",
                );
                out.structured["resolution"] = json!(resolution);
                Ok(out)
            }
            other => Err(ToolError::new(format!("Unknown action `{other}`."))),
        }
    })
}

/// A cell table as a tool result: totals, the top rows inline, all rows in
/// a file.
fn table(
    ctx: &ToolContext,
    mut rows: Vec<Value>,
    columns: &[String],
    sort_by: Option<&str>,
    limit: usize,
    what: &str,
) -> ToolOutput {
    let total = rows.len();
    let mut totals = Map::new();
    for column in columns {
        let sum = rows
            .iter()
            .filter_map(|row| row[column.as_str()].as_f64())
            .sum::<f64>();
        totals.insert(column.clone(), json!(round(sum, 2)));
    }
    if let Some(sort) = sort_by {
        rows.sort_by(|a, b| {
            let (a, b) = (
                a[sort].as_f64().unwrap_or(f64::MIN),
                b[sort].as_f64().unwrap_or(f64::MIN),
            );
            b.total_cmp(&a)
        });
    }
    let link = (total > 0)
        .then(|| {
            ctx.server.0.results.write(
                ctx.tool_name,
                false,
                &json!({"cells": rows}),
                &format!("All {total} cells: {what}"),
            )
        })
        .flatten();
    rows.truncate(limit);
    for row in &mut rows {
        if let Some(object) = row.as_object_mut() {
            for value in object.values_mut() {
                if let Some(number) = value.as_f64().filter(|_| value.is_f64()) {
                    *value = json!(round(number, 2));
                }
            }
        }
    }
    let (kept, _) = fit_rows(rows, ctx.budget());
    let shown = kept.len();
    let mut out = json!({
        "summary": format!(
            "{total} cell(s). Totals: {}.{}",
            totals.iter().map(|(name, value)| format!("{name} {value}")).collect::<Vec<_>>().join(", "),
            if shown < total {
                format!(" The {shown} largest by `{}` are listed.", sort_by.unwrap_or("cell"))
            } else {
                String::new()
            }
        ),
        "cell_count": total,
        "columns": columns,
        "totals": totals,
        "cells": kept,
    });
    if shown < total {
        out["truncated"] = json!(true);
        out["hint"] = json!(
            "All cells are in the result file. Raise `limit` (max 500) or change `sort_by` for other rows."
        );
    }
    ToolOutput::new(out).with_link(link)
}

pub(crate) fn edit_tool() -> Tool {
    Tool {
        name: "edit_h3_layer",
        title: "Create or paint an H3 cell layer",
        description: "Changes a stored H3 cell layer. `action: \"create\"` makes a layer from \
                      `cells` (cell id plus values) or from a point table in `csv` aggregated \
                      at `resolution`; `merge` extends and `replace` overwrites a layer with the \
                      same id. `action: \"paint\"` sets, adds, multiplies or clears one column \
                      on the cells given by `cells`, `bbox`, `polygon` or `points`. Layers are \
                      files under `.netweevil/`. To delete a layer use `delete_workspace_item`.",
        input_schema: object_schema(
            &["action", "layer_id"],
            json!({
                "action": {"type": "string", "enum": ["create", "paint"]},
                "layer_id": {"type": "string", "description": "ASCII letters, digits, `_` and `-`."},
                "label": {"type": "string"},
                "description": {"type": "string"},
                "merge": {"type": "boolean", "description": "create: keep the cells and columns of the stored layer."},
                "replace": {"type": "boolean", "description": "create: replace a stored layer that has the same id."},
                "cells": {"type": "array", "description": "create: objects `{cell, values: {column: number}}`. paint: H3 cell ids.", "items": {"type": ["object", "string"]}},
                "csv": {"type": "string", "description": "create: a cell table or a point table as CSV text."},
                "csv_file": {"type": "string", "description": "create: path of a CSV file, instead of `csv`. Relative to the workspace root."},
                "resolution": {"type": "integer", "minimum": 0, "maximum": 15, "description": format!("create: aggregate the CSV rows as points at this resolution. paint: resolution of the cells of `bbox`, `polygon` and `points`. {RESOLUTION}")},
                "lon_column": {"type": "string", "description": "create: default `lon`."},
                "lat_column": {"type": "string", "description": "create: default `lat`."},
                "columns": {"type": "array", "description": "create: objects `{source, name, aggregation}`; aggregation is one of sum, mean, min, max, count, last.", "items": {"type": "object"}},
                "column": {"type": "string", "description": "paint: the column to change."},
                "op": {"type": "string", "enum": ["set", "add", "multiply", "clear"], "description": "paint: default `set`."},
                "value": {"type": "number", "description": "paint: default 0."},
                "bbox": {"type": "array", "minItems": 4, "maxItems": 4, "items": {"type": "number"}, "description": "paint: [min_lon, min_lat, max_lon, max_lat]."},
                "polygon": {"type": "array", "items": {"type": "array", "items": {"type": "number"}}, "description": "paint: outer ring of [lon, lat] positions."},
                "points": {"type": "array", "items": {"type": "array", "items": {"type": "number"}}, "description": "paint: [lon, lat] positions; the cell of each is painted once."}
            }),
        ),
        output_schema: out_schema(json!({
            "layer": {"type": "object", "description": "The layer summary after the change."},
            "changed_cells": {"type": ["integer", "null"]}
        })),
        access: Access::Write,
        idempotent: false,
        requires_route: None,
        run: edit,
    }
}

fn edit(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let layer_id = text(&args, "layer_id").unwrap_or("");
        let mut body = Map::new();
        let reply = match text(&args, "action").unwrap_or("") {
            "create" => {
                body.insert("layer_id".to_string(), json!(layer_id));
                copy_fields(
                    &args,
                    &mut body,
                    &[
                        "label",
                        "description",
                        "merge",
                        "replace",
                        "cells",
                        "csv",
                        "resolution",
                        "lon_column",
                        "lat_column",
                        "columns",
                    ],
                );
                if let Some(path) = text(&args, "csv_file") {
                    let path = crate::files::resolve_readable(&ctx.server.0, path)?;
                    let csv = std::fs::read_to_string(&path).map_err(|error| {
                        ToolError::new(format!("The CSV file cannot be read: {error}"))
                    })?;
                    body.insert("csv".to_string(), json!(csv));
                }
                if !body.contains_key("cells") && !body.contains_key("csv") {
                    return Err(ToolError::new(
                        "`create` needs `cells`, `csv` or `csv_file`.",
                    ));
                }
                ctx.api("POST", "/v1/h3/layers", Some(&Value::Object(body)))
                    .await?
            }
            "paint" => {
                copy_fields(
                    &args,
                    &mut body,
                    &[
                        "column",
                        "op",
                        "value",
                        "cells",
                        "bbox",
                        "polygon",
                        "points",
                        "resolution",
                    ],
                );
                if !body.contains_key("column") {
                    return Err(ToolError::new("`paint` needs `column`."));
                }
                if !["cells", "bbox", "polygon", "points"]
                    .iter()
                    .any(|key| body.contains_key(*key))
                {
                    return Err(ToolError::new(
                        "`paint` needs the cells to change: `cells`, `bbox`, `polygon` or `points`.",
                    ));
                }
                ctx.api(
                    "POST",
                    &format!("/v1/h3/layers/{layer_id}/paint"),
                    Some(&Value::Object(body)),
                )
                .await?
            }
            other => return Err(ToolError::new(format!("Unknown action `{other}`."))),
        };
        let summary = ["summary", "layer"]
            .iter()
            .map(|key| &reply[*key])
            .find(|value| value.is_object())
            .unwrap_or(&reply);
        let changed = ["changed", "changed_cells", "painted", "cells_changed"]
            .iter()
            .find_map(|key| reply[*key].as_u64());
        Ok(ToolOutput::new(json!({
            "summary": format!(
                "Layer `{layer_id}` now has {} cell(s){}.",
                summary["cell_count"].as_u64().map_or("?".to_string(), |count| count.to_string()),
                changed.map(|changed| format!("; {changed} changed")).unwrap_or_default()
            ),
            "layer": summary,
            "changed_cells": changed,
        })))
    })
}
