//! MCP resources: workspace state, dataset manifests, profiles, run
//! reports, result files, documentation pages and the OpenAPI document.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::docs;
use crate::output::RESULT_URI_PREFIX;
use crate::protocol::RpcError;
use crate::server::McpServer;

const PAGE_SIZE: usize = 100;
/// Largest resource the server returns in one read.
const MAX_RESOURCE_BYTES: u64 = 8 * 1024 * 1024;

const WORKSPACE_URI: &str = "netweevil://workspace";
const SERVICE_URI: &str = "netweevil://service";
const OPENAPI_URI: &str = "netweevil://openapi";
const LLMS_URI: &str = "netweevil://docs/llms.txt";
const DOCS_PREFIX: &str = "netweevil://docs/";
const DATASET_PREFIX: &str = "netweevil://datasets/";
const PROFILE_PREFIX: &str = "netweevil://profiles/";
const REPORT_PREFIX: &str = "netweevil://reports/";
const RUN_PREFIX: &str = "netweevil://runs/";

fn resource(uri: String, name: &str, title: &str, description: &str, mime: &str) -> Value {
    json!({
        "uri": uri,
        "name": name,
        "title": title,
        "description": description,
        "mimeType": mime,
    })
}

/// Files directly under `dir`, newest first, as `(name, path)`.
fn files_in(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut files = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.path().is_file())
        .filter_map(|entry| {
            let modified = entry.metadata().ok()?.modified().ok()?;
            Some((
                modified,
                entry.file_name().to_string_lossy().into_owned(),
                entry.path(),
            ))
        })
        .collect::<Vec<_>>();
    files.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    files
        .into_iter()
        .map(|(_, name, path)| (name, path))
        .collect()
}

fn mime_of(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("") {
        "json" => "application/json",
        "geojson" => "application/geo+json",
        "md" => "text/markdown",
        "html" => "text/html",
        "csv" => "text/csv",
        "yml" | "yaml" => "application/yaml",
        _ => "text/plain",
    }
}

async fn all(server: &McpServer) -> Vec<Value> {
    let inner = &server.0;
    let mut list = vec![
        resource(
            WORKSPACE_URI.to_string(),
            "workspace",
            "Workspace state",
            "Datasets, profile files, transit feeds, uploads and jobs of the workspace, and what is loaded.",
            "application/json",
        ),
        resource(
            SERVICE_URI.to_string(),
            "service",
            "Loaded service",
            "The loaded dataset with its bounds, the loaded profiles and transit feeds.",
            "application/json",
        ),
        resource(
            OPENAPI_URI.to_string(),
            "openapi",
            "REST API description",
            "The OpenAPI document of the HTTP API. The tool `api_reference` reads single operations from it.",
            "application/yaml",
        ),
        resource(
            LLMS_URI.to_string(),
            "llms.txt",
            "Documentation index",
            "One line per documentation page.",
            "text/markdown",
        ),
    ];
    let workspace = inner.backend.call("GET", "/v1/workspace", None).await;
    if workspace.is_success() {
        let workspace = workspace.json();
        for dataset in workspace["datasets"].as_array().into_iter().flatten() {
            if let Some(id) = dataset["dataset_id"].as_str() {
                list.push(resource(
                    format!("{DATASET_PREFIX}{id}"),
                    &format!("dataset {id}"),
                    &format!("Dataset manifest: {id}"),
                    "Source, import time, counts, bounds and bundles of one imported dataset.",
                    "application/json",
                ));
            }
        }
    }
    let profiles = inner.backend.call("GET", "/v1/profiles", None).await;
    if profiles.is_success() {
        let profiles = profiles.json();
        let rows = profiles["profiles"]
            .as_array()
            .or_else(|| profiles.as_array());
        for profile in rows.into_iter().flatten() {
            if let Some(id) = profile["profile_id"].as_str() {
                list.push(resource(
                    format!("{PROFILE_PREFIX}{id}"),
                    &format!("profile {id}"),
                    &format!("Loaded profile: {id}"),
                    "The profile document: travel mode, speeds, access rules and penalties.",
                    "application/json",
                ));
            }
        }
    }
    for (name, _) in files_in(&inner.results.dir) {
        list.push(resource(
            format!("{RESULT_URI_PREFIX}{name}"),
            &name,
            &format!("Result file {name}"),
            "A result that a tool wrote.",
            mime_of(&name),
        ));
    }
    for (prefix, dir, what) in [
        (REPORT_PREFIX, &inner.paths.reports_dir, "Run report"),
        (RUN_PREFIX, &inner.paths.runs_dir, "Run manifest"),
    ] {
        for (name, _) in files_in(dir) {
            list.push(resource(
                format!("{prefix}{name}"),
                &name,
                &format!("{what} {name}"),
                "Written by `netweevil analyze` or `netweevil report`.",
                mime_of(&name),
            ));
        }
    }
    for page in docs::pages() {
        list.push(resource(
            format!("{DOCS_PREFIX}{}", page.path),
            page.path,
            &format!("Docs: {}", page.title),
            "A documentation page.",
            "text/markdown",
        ));
    }
    list
}

/// `resources/list` with cursor pagination. The cursor is the offset.
pub(crate) async fn list(server: &McpServer, params: &Value) -> Result<Value, RpcError> {
    let offset = match params.get("cursor") {
        None | Some(Value::Null) => 0,
        Some(cursor) => cursor
            .as_str()
            .and_then(|cursor| cursor.parse::<usize>().ok())
            .ok_or_else(|| RpcError::invalid_params("Invalid cursor"))?,
    };
    let everything = all(server).await;
    if offset > everything.len() {
        return Err(RpcError::invalid_params("Invalid cursor"));
    }
    let page = everything
        .iter()
        .skip(offset)
        .take(PAGE_SIZE)
        .cloned()
        .collect::<Vec<_>>();
    let mut result = json!({"resources": page});
    if offset + PAGE_SIZE < everything.len() {
        result["nextCursor"] = json!((offset + PAGE_SIZE).to_string());
    }
    Ok(result)
}

pub(crate) fn templates() -> Value {
    let template = |uri: &str, name: &str, title: &str, description: &str, mime: &str| json!({"uriTemplate": uri, "name": name, "title": title, "description": description, "mimeType": mime});
    json!([
        template(
            "netweevil://datasets/{dataset_id}",
            "dataset",
            "Dataset manifest",
            "The manifest of an imported dataset.",
            "application/json"
        ),
        template(
            "netweevil://profiles/{profile_id}",
            "profile",
            "Loaded profile",
            "The document of a loaded profile.",
            "application/json"
        ),
        template(
            "netweevil://results/{file}",
            "result",
            "Result file",
            "A result file that a tool wrote under `.netweevil/agent/results/`.",
            "application/json"
        ),
        template(
            "netweevil://reports/{file}",
            "report",
            "Run report",
            "A file under `.netweevil/reports/`.",
            "text/markdown"
        ),
        template(
            "netweevil://runs/{file}",
            "run",
            "Run manifest",
            "A file under `.netweevil/runs/`.",
            "application/json"
        ),
        template(
            "netweevil://docs/{+path}",
            "docs",
            "Documentation page",
            "A documentation page, for example `netweevil://docs/guides/routing.md`.",
            "text/markdown"
        ),
    ])
}

fn not_found(uri: &str) -> RpcError {
    RpcError::invalid_params(format!(
        "Resource not found: {uri}. `resources/list` shows the resources that exist."
    ))
    .with_data(json!({"uri": uri}))
}

fn text_content(uri: &str, mime: &str, text: String) -> Value {
    json!({"contents": [{"uri": uri, "mimeType": mime, "text": text}]})
}

/// Reads one file of `dir` by its bare name. A name with a path separator
/// is refused, so a URI cannot leave the directory.
fn read_file(uri: &str, dir: &Path, name: &str) -> Result<Value, RpcError> {
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
        return Err(not_found(uri));
    }
    let path = dir.join(name);
    let metadata = fs::symlink_metadata(&path).map_err(|_| not_found(uri))?;
    if !metadata.is_file() {
        return Err(not_found(uri));
    }
    if metadata.len() > MAX_RESOURCE_BYTES {
        return Err(RpcError::invalid_params(format!(
            "Resource {uri} has {} bytes, above the limit of {MAX_RESOURCE_BYTES}. Open the file at {} instead.",
            metadata.len(),
            path.display()
        ))
        .with_data(json!({"uri": uri})));
    }
    let text = fs::read_to_string(&path).map_err(|_| not_found(uri))?;
    Ok(text_content(uri, mime_of(name), text))
}

/// `resources/read`.
pub(crate) async fn read(server: &McpServer, params: &Value) -> Result<Value, RpcError> {
    let uri = params
        .get("uri")
        .and_then(Value::as_str)
        .ok_or_else(|| RpcError::invalid_params("resources/read needs `uri`"))?;
    let inner = &server.0;
    let api = |path: String, mime: &'static str| async move {
        let reply = inner.backend.call("GET", &path, None).await;
        if !reply.is_success() {
            return Err(not_found(uri));
        }
        Ok(text_content(
            uri,
            mime,
            String::from_utf8_lossy(&reply.bytes).into_owned(),
        ))
    };
    let segment =
        |id: &str| !id.is_empty() && !id.contains(['/', '?', '#', '%']) && !id.contains("..");
    if uri == WORKSPACE_URI {
        return api("/v1/workspace".to_string(), "application/json").await;
    }
    if uri == SERVICE_URI {
        return api("/v1/service".to_string(), "application/json").await;
    }
    if uri == OPENAPI_URI {
        return api("/openapi.yaml".to_string(), "application/yaml").await;
    }
    if uri == LLMS_URI {
        return Ok(text_content(
            uri,
            "text/markdown",
            docs::LLMS_TXT.to_string(),
        ));
    }
    if let Some(path) = uri.strip_prefix(DOCS_PREFIX) {
        let page = docs::pages()
            .iter()
            .find(|page| page.path == path)
            .ok_or_else(|| not_found(uri))?;
        return Ok(text_content(uri, "text/markdown", page.text.to_string()));
    }
    if let Some(id) = uri.strip_prefix(DATASET_PREFIX) {
        if !segment(id) {
            return Err(not_found(uri));
        }
        return read_file(uri, &inner.paths.datasets_dir, &format!("{id}.json"));
    }
    if let Some(id) = uri.strip_prefix(PROFILE_PREFIX) {
        if !segment(id) {
            return Err(not_found(uri));
        }
        return api(format!("/v1/profiles/{id}"), "application/json").await;
    }
    if let Some(name) = uri.strip_prefix(RESULT_URI_PREFIX) {
        return read_file(uri, &inner.results.dir, name);
    }
    if let Some(name) = uri.strip_prefix(REPORT_PREFIX) {
        return read_file(uri, &inner.paths.reports_dir, name);
    }
    if let Some(name) = uri.strip_prefix(RUN_PREFIX) {
        return read_file(uri, &inner.paths.runs_dir, name);
    }
    Err(not_found(uri))
}
