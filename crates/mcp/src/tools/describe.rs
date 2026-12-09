//! `describe_workspace`: what is loaded and what can be asked.

use serde_json::{Value, json};

use crate::input::{detail_schema, is_detailed, object_schema};
use crate::output::{out_schema, round};
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

pub(crate) fn tool() -> Tool {
    Tool {
        name: "describe_workspace",
        title: "Describe the workspace",
        description: "Start here. Returns the loaded street dataset with its bounding box, the \
                      loaded routing profiles (one per travel mode), the loaded GTFS transit \
                      feeds with their service dates, traffic, H3 cell layers, indoor sites and \
                      running simulations, and whether write tools are enabled. Also lists the \
                      imported datasets, profile files and feeds that are not loaded. Use the \
                      bounds to choose valid coordinates and the profile ids or modes for the \
                      `profile` argument of the other tools.",
        input_schema: object_schema(&[], json!({"detail": detail_schema()})),
        output_schema: out_schema(json!({
            "status": {"type": "string", "enum": ["ready", "setup", "load_failed"], "description": "`setup` means no dataset is loaded and analyses cannot run."},
            "dataset": {
                "type": "object",
                "properties": {
                    "id": {"type": "string"},
                    "bounds": {"type": "array", "items": {"type": "number"}, "description": "[min_lon, min_lat, max_lon, max_lat]"},
                    "center": {"type": "array", "items": {"type": "number"}, "description": "[lon, lat]"},
                    "node_count": {"type": ["integer", "null"]},
                    "edge_count": {"type": ["integer", "null"]},
                    "imported_at": {"type": "string"}
                }
            },
            "profiles": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["id", "mode", "default"],
                    "properties": {
                        "id": {"type": "string"},
                        "mode": {"type": "string"},
                        "label": {"type": "string"},
                        "default": {"type": "boolean"}
                    }
                }
            },
            "transit_feeds": {
                "type": "array",
                "items": {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": {"type": "string"},
                        "service_start_date": {"type": "string"},
                        "service_days": {"type": "integer"},
                        "timezone": {"type": "string"},
                        "stop_count": {"type": "integer"},
                        "route_count": {"type": "integer"}
                    }
                }
            },
            "traffic": {"type": "object"},
            "cell_layers": {"type": "array", "items": {"type": "string"}},
            "indoor_sites": {"type": "array", "items": {"type": "string"}},
            "simulations": {"type": "array", "items": {"type": "object"}},
            "analyses": {"type": "array", "items": {"type": "string"}},
            "write_enabled": {"type": "boolean"},
            "not_loaded": {
                "type": "object",
                "description": "Imported items that are on disk but not loaded.",
                "properties": {
                    "datasets": {"type": "array", "items": {"type": "string"}},
                    "profile_files": {"type": "array", "items": {"type": "string"}},
                    "transit_feeds": {"type": "array", "items": {"type": "string"}},
                    "uploads": {"type": "array", "items": {"type": "string"}}
                }
            },
            "workspace": {"type": "object"},
            "engine": {"type": "object"},
            "running_jobs": {"type": "array", "items": {"type": "object"}}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: None,
        run,
    }
}

fn names(items: &Value, key: &str) -> Vec<Value> {
    items
        .as_array()
        .map(|items| items.iter().map(|item| item[key].clone()).collect())
        .unwrap_or_default()
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let detailed = is_detailed(&args);
        ctx.forget_service();
        let service = ctx.service().await.ok();
        let workspace = ctx.api("GET", "/v1/workspace", None).await.ok();
        let mut out = json!({
            "write_enabled": ctx.server.0.config.allow_write,
        });
        let mut summary;
        match &service {
            Some(service) => {
                out["status"] = json!("ready");
                let dataset = &service["dataset"];
                let bounds = &dataset["topology_bounds"];
                let mut described = json!({
                    "id": dataset["dataset_id"],
                    "node_count": dataset["node_count"],
                    "edge_count": dataset["edge_count"],
                    "imported_at": dataset["imported_at"],
                });
                if let (Some(min_lon), Some(min_lat), Some(max_lon), Some(max_lat)) = (
                    bounds["min_lon"].as_f64(),
                    bounds["min_lat"].as_f64(),
                    bounds["max_lon"].as_f64(),
                    bounds["max_lat"].as_f64(),
                ) {
                    described["bounds"] = json!([
                        round(min_lon, 4),
                        round(min_lat, 4),
                        round(max_lon, 4),
                        round(max_lat, 4)
                    ]);
                    described["center"] = json!([
                        round((min_lon + max_lon) / 2.0, 4),
                        round((min_lat + max_lat) / 2.0, 4)
                    ]);
                }
                out["dataset"] = described;
                let default_id = service["default_profile_id"].as_str().unwrap_or("");
                let profiles = service["loaded_profiles"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                out["profiles"] = profiles
                    .iter()
                    .map(|profile| {
                        json!({
                            "id": profile["profile_id"],
                            "mode": profile["mode"],
                            "label": profile["label"],
                            "default": profile["profile_id"] == default_id,
                        })
                    })
                    .collect();
                let feeds = service["loaded_transit_feeds"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default();
                out["transit_feeds"] = feeds
                    .iter()
                    .map(|feed| {
                        json!({
                            "id": feed["feed_id"],
                            "service_start_date": feed["service_start_date"],
                            "service_days": feed["service_days"],
                            "timezone": feed["agency_timezone"],
                            "stop_count": feed["stop_count"],
                            "route_count": feed["route_count"],
                        })
                    })
                    .collect();
                out["analyses"] = service["capabilities"]["analyses"].clone();
                if detailed {
                    out["engine"] = service["engine"].clone();
                }
                let profile_text = profiles
                    .iter()
                    .map(|profile| {
                        format!(
                            "{} ({}{})",
                            profile["profile_id"].as_str().unwrap_or("?"),
                            profile["mode"].as_str().unwrap_or("?"),
                            if profile["profile_id"] == default_id {
                                ", default"
                            } else {
                                ""
                            }
                        )
                    })
                    .collect::<Vec<_>>()
                    .join(", ");
                summary = format!(
                    "Dataset `{}` is loaded ({} nodes, {} directed edges). Profiles: {}. \
                     Transit feeds: {}.",
                    dataset["dataset_id"].as_str().unwrap_or("?"),
                    dataset["node_count"],
                    dataset["edge_count"],
                    if profile_text.is_empty() {
                        "none".to_string()
                    } else {
                        profile_text
                    },
                    if feeds.is_empty() {
                        "none".to_string()
                    } else {
                        feeds
                            .iter()
                            .filter_map(|feed| feed["feed_id"].as_str())
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                );
            }
            None => match ctx.server.load_failure() {
                Some(failure) => {
                    out["status"] = json!("load_failed");
                    summary = format!(
                        "The dataset could not be loaded: {failure}. Analyses cannot run. Check \
                         the `--dataset` and `--default-profile` arguments of the server."
                    );
                }
                None => {
                    out["status"] = json!("setup");
                    summary = "No dataset is loaded (setup mode). Analyses cannot run until one \
                               is loaded with `activate_workspace` (needs --allow-write) or the \
                               server is started with `--dataset` and `--default-profile`."
                        .to_string();
                }
            },
        }

        if service.is_some() {
            if let Ok(traffic) = ctx.api("GET", "/v1/traffic", None).await {
                let enabled = traffic["historical"].is_object()
                    || traffic["live"]["entry_count"].as_u64().unwrap_or(0) > 0;
                if enabled || detailed {
                    out["traffic"] = traffic;
                }
            }
            if let Ok(simulations) = ctx.api("GET", "/v1/simulation", None).await {
                let listed = simulations
                    .as_array()
                    .or_else(|| simulations["simulations"].as_array())
                    .cloned()
                    .unwrap_or_default();
                if !listed.is_empty() {
                    out["simulations"] = listed
                        .iter()
                        .map(|simulation| {
                            json!({
                                "simulation_id": simulation["simulation_id"],
                                "scenario_id": simulation["scenario_id"],
                                "state": simulation["status"]["state"],
                            })
                        })
                        .collect();
                }
            }
        }
        if let Ok(layers) = ctx.api("GET", "/v1/h3/layers", None).await {
            let ids = names(layers.get("layers").unwrap_or(&layers), "layer_id");
            if !ids.is_empty() {
                out["cell_layers"] = Value::Array(ids);
            }
        }
        if let Ok(sites) = ctx.api("GET", "/v1/indoor/sites", None).await {
            let ids = names(sites.get("sites").unwrap_or(&sites), "site_id");
            if !ids.is_empty() {
                out["indoor_sites"] = Value::Array(ids);
            }
        }
        if let Some(workspace) = &workspace {
            let datasets = workspace["datasets"]
                .as_array()
                .map(|datasets| {
                    datasets
                        .iter()
                        .filter(|dataset| dataset["active"] != true)
                        .map(|dataset| dataset["dataset_id"].clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let profile_files = workspace["profiles"]
                .as_array()
                .map(|profiles| {
                    profiles
                        .iter()
                        .filter(|profile| profile["active"] != true && profile["error"].is_null())
                        .map(|profile| {
                            Value::String(format!(
                                "{} ({})",
                                profile["path"].as_str().unwrap_or("?"),
                                profile["mode"].as_str().unwrap_or("?")
                            ))
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let feeds = workspace["transit_feeds"]
                .as_array()
                .map(|feeds| {
                    feeds
                        .iter()
                        .filter(|feed| feed["loaded"] != true)
                        .map(|feed| feed["feed_id"].clone())
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            let uploads = names(&workspace["uploads"], "name");
            let mut not_loaded = json!({});
            if !datasets.is_empty() {
                not_loaded["datasets"] = Value::Array(datasets);
            }
            if !feeds.is_empty() {
                not_loaded["transit_feeds"] = Value::Array(feeds);
            }
            if !uploads.is_empty() {
                not_loaded["uploads"] = Value::Array(uploads);
            }
            // Profile files are many (the examples); list them on request
            // or when nothing is loaded and one must be chosen.
            if (detailed || service.is_none()) && !profile_files.is_empty() {
                not_loaded["profile_files"] = Value::Array(profile_files);
            }
            if not_loaded
                .as_object()
                .is_some_and(|object| !object.is_empty())
            {
                out["not_loaded"] = not_loaded;
            }
            let running = workspace["jobs"]
                .as_array()
                .map(|jobs| {
                    jobs.iter()
                        .filter(|job| job["state"] == "running")
                        .map(|job| {
                            json!({
                                "job_id": job["job_id"],
                                "label": job["label"],
                                "stage": job["stage"],
                            })
                        })
                        .collect::<Vec<_>>()
                })
                .unwrap_or_default();
            if !running.is_empty() {
                out["running_jobs"] = Value::Array(running);
            }
            if detailed {
                out["workspace"] = json!({
                    "root": workspace["root"],
                    "state_dir": workspace["state_dir"],
                });
            }
        }
        if ctx.server.0.config.allow_write {
            summary.push_str(" Write tools are enabled.");
        } else {
            summary.push_str(" Read-only: write tools are not offered.");
        }
        out["summary"] = json!(summary);
        if service.is_none() && workspace.is_none() {
            return Err(ToolError::new(
                "The workspace cannot be read. Check that the server runs in a directory with a \
                 `.netweevil/` state directory.",
            ));
        }
        Ok(ToolOutput::new(out))
    })
}
