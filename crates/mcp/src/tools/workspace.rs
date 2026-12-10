//! The tools that change the workspace: dataset and transit feed imports,
//! activation and deletes. All of them need `--allow-write`.
//!
//! The REST import routes read source files only from `.netweevil/uploads/`.
//! A tool resolves the source path inside the allowed directories and links
//! it into the uploads directory for the time of the job.

use std::path::{Path, PathBuf};

use serde_json::{Map, Value, json};

use crate::input::{copy_fields, flag, integer, object_schema, text};
use crate::output::out_schema;
use crate::tools::jobs::{job_output, job_properties, wait_for_job, wait_schema};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

const SOURCE_NOTE: &str = "A path in the workspace or an allowed import directory, or a name in \
                           `.netweevil/uploads/`.";

/// A source file made visible in the uploads directory. Removes its link on
/// drop when it made one.
struct Staged {
    name: String,
    link: Option<PathBuf>,
}

impl Drop for Staged {
    fn drop(&mut self) {
        if let Some(link) = &self.link {
            let _ = std::fs::remove_file(link);
        }
    }
}

fn stage(ctx: &ToolContext, raw: &str) -> Result<Staged, ToolError> {
    let server = &ctx.server.0;
    let uploads = &server.paths.uploads_dir;
    let plain_name = !raw.contains('/') && !raw.contains('\\');
    if plain_name && uploads.join(raw).is_file() {
        return Ok(Staged {
            name: raw.to_string(),
            link: None,
        });
    }
    let source = crate::files::resolve_readable(server, raw)?;
    if source.parent().is_some_and(|parent| {
        uploads
            .canonicalize()
            .is_ok_and(|uploads| parent == uploads)
    }) {
        let name = source
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        return Ok(Staged { name, link: None });
    }
    let file_name = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect::<String>();
    std::fs::create_dir_all(uploads).map_err(|error| {
        ToolError::new(format!("The uploads directory cannot be created: {error}"))
    })?;
    let name = format!("mcp-{}-{file_name}", std::process::id());
    let link = uploads.join(&name);
    let _ = std::fs::remove_file(&link);
    link_file(&source, &link).map_err(|error| {
        ToolError::new(format!(
            "The source file cannot be staged for import: {error}"
        ))
    })?;
    Ok(Staged {
        name,
        link: Some(link),
    })
}

#[cfg(unix)]
fn link_file(source: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(source, link)
}

#[cfg(not(unix))]
fn link_file(source: &Path, link: &Path) -> std::io::Result<()> {
    std::fs::hard_link(source, link).or_else(|_| std::fs::copy(source, link).map(|_| ()))
}

/// Starts a job, waits for it and builds the output. `staged` files stay
/// linked while the tool waits. When the wait ends before the job does,
/// the links are kept: the job still reads them.
async fn run_job(
    ctx: &ToolContext,
    path: &str,
    body: &Value,
    wait_s: u64,
    staged: Vec<Staged>,
) -> Result<ToolOutput, ToolError> {
    let started = ctx.api("POST", path, Some(body)).await?;
    let job_id = started["job_id"].as_str().unwrap_or("").to_string();
    let job = wait_for_job(ctx, &job_id, wait_s).await?;
    if job["state"] == "running" {
        // The job outlives this call; leave the links in place.
        staged.into_iter().for_each(|mut staged| staged.link = None);
    }
    ctx.forget_service();
    Ok(job_output(ctx, &job))
}

pub(crate) fn import_dataset_tool() -> Tool {
    Tool {
        name: "import_dataset",
        title: "Import a street dataset",
        description: "Imports a street network as a new dataset: an OSM PBF extract, Overture \
                      GeoParquet or GeoPackage files. A long job, about a minute for a province. \
                      Call `activate_workspace` afterwards to load the dataset.",
        input_schema: object_schema(
            &["sources", "name"],
            json!({
                "sources": {"type": "array", "minItems": 1, "maxItems": 64, "items": {"type": "string"}, "description": format!("One OSM PBF, or Overture or GeoPackage files. {SOURCE_NOTE}")},
                "name": {"type": "string", "description": "New dataset id."},
                "format": {"type": "string", "description": "When the file name does not show it, e.g. `osm_pbf`."},
                "mapping": {"type": "string", "description": "Mapping file; GeoPackage needs one."},
                "admin_boundaries": {"type": "string", "description": "GeoJSON or OSM PBF file."},
                "dem": {"type": "string", "description": "Elevation raster: ESRI ASCII grid or GeoTIFF."},
                "compaction": {"type": "object", "additionalProperties": false, "description": "Leave out shape nodes. Makes the dataset smaller; distances and times stay.", "properties": {"tolerance_m": {"type": "number", "minimum": 0, "maximum": 100, "description": "How far the geometry may move. Default 1."}, "mode": {"type": "string", "enum": ["tolerance", "junction"], "description": "tolerance (default) removes shape nodes; junction keeps only junctions as nodes and is much smaller."}}},
                "wait_seconds": wait_schema(300)
            }),
        ),
        output_schema: out_schema(job_properties()),
        access: Access::Write,
        idempotent: false,
        requires_route: None,
        run: import_dataset,
    }
}

fn import_dataset(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let mut staged = Vec::new();
        let mut sources = Vec::new();
        for source in args["sources"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            let file = stage(ctx, source)?;
            sources.push(json!(file.name));
            staged.push(file);
        }
        let mut body = json!({"sources": sources, "name": args["name"]});
        if let Some(format) = text(&args, "format") {
            body["format"] = json!(format);
        }
        for key in ["mapping", "admin_boundaries"] {
            if let Some(path) = text(&args, key) {
                let file = stage(ctx, path)?;
                body[key] = json!(file.name);
                staged.push(file);
            }
        }
        if let Some(path) = text(&args, "dem") {
            let file = stage(ctx, path)?;
            body["dem"] = json!({"source": file.name});
            staged.push(file);
        }
        if args["compaction"].is_object() {
            body["compaction"] = args["compaction"].clone();
        }
        let wait = integer(&args, "wait_seconds").unwrap_or(300);
        let mut out = run_job(ctx, "/v1/workspace/datasets/import", &body, wait, staged).await?;
        if out.structured["state"] == "done" {
            out.structured["hint"] = json!(format!(
                "The dataset is imported but not loaded. Call `activate_workspace` with \
                 dataset_id `{}` and a profile to use it.",
                args["name"].as_str().unwrap_or("")
            ));
        }
        Ok(out)
    })
}

pub(crate) fn import_transit_tool() -> Tool {
    Tool {
        name: "import_transit_feed",
        title: "Import a GTFS transit feed",
        description: "Imports a GTFS zip file for a window of service days. Trips outside the window \
                      cannot be planned. `clip` keeps only the trips of a region, for a national \
                      feed. Call `activate_workspace` afterwards to load the feed.",
        input_schema: object_schema(
            &["source", "name", "service_start"],
            json!({
                "source": {"type": "string", "description": format!("GTFS zip file. {SOURCE_NOTE}")},
                "name": {"type": "string", "description": "New feed id."},
                "service_start": {"type": "string", "description": "First date, `YYYY-MM-DD`."},
                "service_days": {"type": "integer", "minimum": 1, "maximum": 366, "description": "Default 7."},
                "clip": {
                    "type": "object",
                    "description": "Keeps a part of the feed. Use it for a national feed and a street dataset of one region: `{\"dataset\": \"<dataset id>\"}` keeps the trips that call in the area of that dataset. Give one region (`dataset`, `bbox` or `polygon`), or only filters.",
                    "properties": {
                        "dataset": {"type": "string", "description": "Id of an imported street dataset. The region is the area that its nodes cover."},
                        "admin_area": {"type": "string", "description": "With `dataset`: only the part in this country or state, an ISO code such as `NL-GR` or a name."},
                        "bbox": {"type": "array", "items": {"type": "number"}, "minItems": 4, "maxItems": 4, "description": "`[west, south, east, north]` in degrees."},
                        "polygon": {"type": "object", "description": "GeoJSON with Polygon or MultiPolygon geometry."},
                        "buffer_m": {"type": "number", "minimum": 0, "description": "Margin around the region in metres. Default 2000."},
                        "trips": {"type": "string", "enum": ["touching", "inside", "whole"], "description": "Stop times kept of a trip that calls in the region. `touching` (default): from the first to the last call in the region plus `outside_stops` calls on each side. `inside`: only calls in the region. `whole`: all calls."},
                        "outside_stops": {"type": "integer", "minimum": 0, "description": "Calls kept outside the region on each side of a `touching` trip. Default 1."},
                        "agencies": {"type": "array", "items": {"type": "string"}, "description": "`agency_id` values to keep."},
                        "route_types": {"type": "array", "items": {"type": "integer"}, "description": "GTFS `route_type` values to keep."},
                        "routes": {"type": "array", "items": {"type": "string"}, "description": "`route_id` values to keep."}
                    },
                    "additionalProperties": false
                },
                "wait_seconds": wait_schema(300)
            }),
        ),
        output_schema: out_schema(job_properties()),
        access: Access::Write,
        idempotent: false,
        requires_route: None,
        run: import_transit,
    }
}

fn import_transit(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let file = stage(ctx, text(&args, "source").unwrap_or(""))?;
        let mut body = Map::new();
        body.insert("source".to_string(), json!(file.name));
        copy_fields(
            &args,
            &mut body,
            &["name", "service_start", "service_days", "clip"],
        );
        let wait = integer(&args, "wait_seconds").unwrap_or(300);
        let mut out = run_job(
            ctx,
            "/v1/workspace/transit/import",
            &Value::Object(body),
            wait,
            vec![file],
        )
        .await?;
        if out.structured["state"] == "done" {
            out.structured["hint"] = json!(
                "The feed is imported but not loaded. Call `activate_workspace` with the feed \
                 id in `transit_feeds`."
            );
        }
        Ok(out)
    })
}

pub(crate) fn activate_tool() -> Tool {
    Tool {
        name: "activate_workspace",
        title: "Load a dataset, profiles and feeds",
        description: "Loads a dataset with profiles, transit feeds and traffic, replacing what is \
                      loaded now for every client. Profiles that are not compiled are compiled first \
                      (tens of seconds each). `describe_workspace` lists the ids.",
        input_schema: object_schema(
            &["dataset_id", "default_profile"],
            json!({
                "dataset_id": {"type": "string"},
                "default_profile": {"type": "string", "description": "File in `.netweevil/profiles/` or `examples/profiles/<file>.yml`."},
                "profiles": {"type": "array", "items": {"type": "string"}, "description": "More profile files."},
                "transit_feeds": {"type": "array", "items": {"type": "string"}},
                "traffic": {"type": "string", "description": "Traffic set id."},
                "wait_seconds": wait_schema(600)
            }),
        ),
        output_schema: out_schema(job_properties()),
        access: Access::Write,
        idempotent: true,
        requires_route: None,
        run: activate,
    }
}

fn activate(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let mut body = Map::new();
        copy_fields(
            &args,
            &mut body,
            &[
                "dataset_id",
                "default_profile",
                "profiles",
                "transit_feeds",
                "traffic",
            ],
        );
        let wait = integer(&args, "wait_seconds").unwrap_or(600);
        let out = run_job(
            ctx,
            "/v1/workspace/activate",
            &Value::Object(body),
            wait,
            Vec::new(),
        )
        .await?;
        Ok(out)
    })
}

pub(crate) fn delete_tool() -> Tool {
    Tool {
        name: "delete_workspace_item",
        title: "Delete a dataset, feed, layer or simulation",
        description: "Permanently deletes a dataset that is not loaded, a transit feed, an H3 layer, \
                      a simulation, or all result files. This cannot be undone.",
        input_schema: object_schema(
            &["kind", "confirm"],
            json!({
                "kind": {"type": "string", "enum": ["dataset", "transit_feed", "h3_layer", "simulation", "result_files"]},
                "id": {"type": "string", "description": "Not for `result_files`."},
                "confirm": {"type": "boolean", "description": "Must be true. Ask the user first unless they requested the delete."}
            }),
        ),
        output_schema: out_schema(json!({
            "deleted": {"type": "boolean"},
            "kind": {"type": "string"},
            "id": {"type": ["string", "null"]},
            "count": {"type": "integer"}
        })),
        access: Access::Destructive,
        idempotent: true,
        requires_route: None,
        run: delete,
    }
}

fn delete(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        if !flag(&args, "confirm") {
            return Err(ToolError::new(
                "Nothing was deleted: `confirm` must be true.",
            ));
        }
        let kind = text(&args, "kind").unwrap_or("");
        if kind == "result_files" {
            let mut count = 0;
            for entry in std::fs::read_dir(&ctx.server.0.results.dir)
                .into_iter()
                .flatten()
                .flatten()
            {
                if entry.path().is_file() && std::fs::remove_file(entry.path()).is_ok() {
                    count += 1;
                }
            }
            return Ok(ToolOutput::new(json!({
                "summary": format!("{count} result file(s) deleted."),
                "deleted": true,
                "kind": kind,
                "id": null,
                "count": count,
            })));
        }
        let id = text(&args, "id")
            .filter(|id| {
                !id.is_empty() && !id.contains('/') && !id.contains('?') && !id.contains("..")
            })
            .ok_or_else(|| {
                ToolError::new(format!("`{kind}` needs the `id` of the item to delete."))
            })?;
        let path = match kind {
            "dataset" => format!("/v1/workspace/datasets/{id}"),
            "transit_feed" => format!("/v1/workspace/transit-feeds/{id}"),
            "h3_layer" => format!("/v1/h3/layers/{id}"),
            "simulation" => format!("/v1/simulation/{id}"),
            other => return Err(ToolError::new(format!("Unknown kind `{other}`."))),
        };
        ctx.api("DELETE", &path, None).await?;
        ctx.forget_service();
        Ok(ToolOutput::new(json!({
            "summary": format!("Deleted {kind} `{id}`."),
            "deleted": true,
            "kind": kind,
            "id": id,
            "count": 1,
        })))
    })
}
