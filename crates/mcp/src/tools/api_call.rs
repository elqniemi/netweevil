//! `api_reference` and `call_api`: the REST API as documentation and as an
//! escape hatch for the operations that have no task-level tool.

use std::collections::BTreeSet;
use std::sync::OnceLock;

use serde_json::{Map, Value, json};

use crate::input::{object_schema, text};
use crate::output::out_schema;
use crate::schema::closest;
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

/// `POST` routes that only compute. Every other non-GET request changes
/// state and needs `--allow-write`.
const COMPUTE_POST_ROUTES: [&str; 26] = [
    "/v1/route",
    "/v1/route/barebones",
    "/v1/route/barebones/batch",
    "/v1/directions",
    "/v1/waypoints",
    "/v1/trip",
    "/v1/vrp",
    "/v1/location-allocation",
    "/v1/match",
    "/v1/locate",
    "/v1/expansion",
    "/v1/od",
    "/v1/matrix",
    "/v1/service-area",
    "/v1/service-area-sequence",
    "/v1/accessibility",
    "/v1/betweenness",
    "/v1/scenario-batch",
    "/v1/transit-route",
    "/v1/transit-directions",
    "/v1/transit-service-area",
    "/v1/h3/aggregate",
    "/v1/h3/surge",
    "/v1/dispatch",
    "/v1/height",
    "/v1/indoor/route",
];
const COMPUTE_POST_ROUTES_EXTRA: [&str; 2] = ["/v1/door-to-door/route", "/v1/simulation"];

fn is_compute_post(path: &str) -> bool {
    COMPUTE_POST_ROUTES.contains(&path) || COMPUTE_POST_ROUTES_EXTRA.contains(&path)
}

static OPENAPI: OnceLock<Value> = OnceLock::new();

/// The OpenAPI document of the REST router, parsed once.
async fn openapi(ctx: &ToolContext) -> Result<&'static Value, ToolError> {
    if let Some(document) = OPENAPI.get() {
        return Ok(document);
    }
    let reply = ctx.api_reply("GET", "/openapi.yaml", None).await;
    if !reply.is_success() {
        return Err(ToolError::new(
            "The API reference is not available from this server.",
        ));
    }
    let document = serde_yaml::from_slice::<Value>(&reply.bytes)
        .map_err(|error| ToolError::new(format!("The API reference cannot be parsed: {error}")))?;
    Ok(OPENAPI.get_or_init(|| document))
}

pub(crate) fn reference_tool() -> Tool {
    Tool {
        name: "api_reference",
        title: "Look up the REST API reference",
        description: "Reads the OpenAPI reference of the NetWeevil REST API. Without arguments \
                      it lists every operation. `query` filters the list by words. `operation` \
                      (for example `POST /v1/route`) returns one operation with its parameters, \
                      request schema and an example; `schema` returns one named schema. Use it \
                      before `call_api`, `solve_vrp` or `start_simulation`, and to find request \
                      fields that the task-level tools do not expose.",
        input_schema: object_schema(
            &[],
            json!({
                "query": {"type": "string", "description": "Words to look for in paths, summaries and descriptions."},
                "operation": {"type": "string", "description": "`METHOD /path`, for example `POST /v1/matrix`."},
                "schema": {"type": "string", "description": "Name of a schema under `components.schemas`, for example `RouteRequest`."}
            }),
        ),
        output_schema: out_schema(json!({
            "operations": {"type": "array", "items": {"type": "string"}, "description": "`METHOD /path: summary`."},
            "operation": {"type": "object"},
            "schema": {"type": "object"},
            "referenced_schemas": {"type": "array", "items": {"type": "string"}, "description": "Schemas that were not expanded; read them with `schema`."}
        })),
        access: Access::Read,
        idempotent: true,
        requires_route: None,
        run: reference,
    }
}

const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

fn reference(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let document = openapi(ctx).await?;
        let budget = ctx.budget();
        if let Some(name) = text(&args, "schema") {
            let schemas = document["components"]["schemas"].as_object();
            let Some(schema) = schemas.and_then(|schemas| schemas.get(name)) else {
                let names = schemas
                    .map(|schemas| schemas.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                return Err(ToolError::new(format!(
                    "No schema is named `{name}`.{}",
                    closest(name, &names)
                        .map(|near| format!(" Did you mean `{near}`?"))
                        .unwrap_or_default()
                )));
            };
            let mut left = BTreeSet::new();
            let expanded = expand(
                document,
                schema,
                budget,
                &mut left,
                &mut vec![name.to_string()],
            );
            return Ok(ToolOutput::new(json!({
                "summary": format!("Schema `{name}`."),
                "schema": expanded,
                "referenced_schemas": left,
            })));
        }
        if let Some(wanted) = text(&args, "operation") {
            let mut parts = wanted.split_whitespace();
            let (method, path) = match (parts.next(), parts.next()) {
                (Some(method), Some(path)) => (method.to_ascii_lowercase(), path),
                (Some(path), None) if path.starts_with('/') => ("".to_string(), path),
                _ => {
                    return Err(ToolError::new(
                        "`operation` has the form `METHOD /path`, for example `POST /v1/route`.",
                    ));
                }
            };
            let Some(item) = document["paths"].get(path) else {
                let paths = document["paths"]
                    .as_object()
                    .map(|paths| paths.keys().cloned().collect::<Vec<_>>())
                    .unwrap_or_default();
                return Err(ToolError::new(format!(
                    "The API has no path `{path}`.{} Call `api_reference` without arguments for the list.",
                    closest(path, &paths)
                        .map(|near| format!(" Did you mean `{near}`?"))
                        .unwrap_or_default()
                )));
            };
            let method = if method.is_empty() {
                METHODS
                    .iter()
                    .find(|method| item.get(**method).is_some())
                    .copied()
                    .unwrap_or("get")
                    .to_string()
            } else {
                method
            };
            let Some(operation) = item.get(&method) else {
                let present = METHODS
                    .iter()
                    .filter(|method| item.get(**method).is_some())
                    .map(|method| method.to_uppercase())
                    .collect::<Vec<_>>();
                return Err(ToolError::new(format!(
                    "`{path}` has no {} operation. It has: {}.",
                    method.to_uppercase(),
                    present.join(", ")
                )));
            };
            let mut left = BTreeSet::new();
            let mut out = Map::new();
            out.insert("method".to_string(), json!(method.to_uppercase()));
            out.insert("path".to_string(), json!(path));
            for key in ["summary", "description"] {
                if let Some(value) = operation.get(key) {
                    out.insert(key.to_string(), value.clone());
                }
            }
            if let Some(parameters) = operation.get("parameters") {
                out.insert(
                    "parameters".to_string(),
                    expand(document, parameters, budget / 4, &mut left, &mut Vec::new()),
                );
            }
            let content = &operation["requestBody"]["content"]["application/json"];
            if let Some(schema) = content.get("schema") {
                out.insert(
                    "request_schema".to_string(),
                    expand(
                        document,
                        schema,
                        budget * 6 / 10,
                        &mut left,
                        &mut Vec::new(),
                    ),
                );
            }
            if let Some(example) = content.get("example") {
                out.insert("request_example".to_string(), example.clone());
            } else if let Some(examples) = content["examples"].as_object()
                && let Some((name, example)) = examples.iter().next()
            {
                out.insert("request_example".to_string(), example["value"].clone());
                out.insert("request_example_name".to_string(), json!(name));
            }
            if let Some(schema) =
                operation["responses"]["200"]["content"]["application/json"].get("schema")
            {
                // Responses are named, not expanded: they are large and the
                // caller sees a real one after the call.
                out.insert("response_schema".to_string(), schema.clone());
                collect_refs(schema, &mut left);
            }
            return Ok(ToolOutput::new(json!({
                "summary": format!("{} {path}: {}", method.to_uppercase(), operation["summary"].as_str().unwrap_or("")),
                "operation": out,
                "referenced_schemas": left,
            })));
        }
        let words = text(&args, "query")
            .map(|query| {
                query
                    .to_ascii_lowercase()
                    .split_whitespace()
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let mut rows = Vec::new();
        for (path, item) in document["paths"].as_object().into_iter().flatten() {
            for method in METHODS {
                let Some(operation) = item.get(method) else {
                    continue;
                };
                let summary = operation["summary"].as_str().unwrap_or("");
                let haystack = format!(
                    "{path} {summary} {} {}",
                    operation["description"].as_str().unwrap_or(""),
                    operation["tags"]
                )
                .to_ascii_lowercase();
                let score = words
                    .iter()
                    .filter(|word| haystack.contains(word.as_str()))
                    .count();
                if words.is_empty() || score > 0 {
                    rows.push((
                        score,
                        format!("{} {path}: {summary}", method.to_uppercase()),
                    ));
                }
            }
        }
        rows.sort_by_key(|row| std::cmp::Reverse(row.0));
        let total = rows.len();
        let operations = rows.into_iter().map(|(_, row)| row).collect::<Vec<_>>();
        Ok(ToolOutput::new(json!({
            "summary": format!("{total} operation(s). Pass one as `operation` for its request schema."),
            "operations": operations,
        })))
    })
}

fn collect_refs(value: &Value, left: &mut BTreeSet<String>) {
    match value {
        Value::Object(object) => {
            if let Some(Value::String(reference)) = object.get("$ref") {
                left.insert(
                    reference
                        .rsplit('/')
                        .next()
                        .unwrap_or(reference)
                        .to_string(),
                );
            }
            object.values().for_each(|value| collect_refs(value, left));
        }
        Value::Array(items) => items.iter().for_each(|value| collect_refs(value, left)),
        _ => {}
    }
}

/// Replaces `$ref` with the referenced schema while the result stays under
/// `budget` characters. References that do not fit stay as names in `left`.
fn expand(
    document: &Value,
    value: &Value,
    budget: usize,
    left: &mut BTreeSet<String>,
    stack: &mut Vec<String>,
) -> Value {
    match value {
        Value::Object(object) => {
            if let Some(Value::String(reference)) = object.get("$ref") {
                let name = reference
                    .rsplit('/')
                    .next()
                    .unwrap_or(reference)
                    .to_string();
                let target = reference
                    .strip_prefix("#/")
                    .and_then(|pointer| document.pointer(&format!("/{pointer}")));
                return match target {
                    Some(target)
                        if !stack.contains(&name) && target.to_string().len() <= budget =>
                    {
                        stack.push(name);
                        let expanded = expand(document, target, budget, left, stack);
                        stack.pop();
                        expanded
                    }
                    _ => {
                        left.insert(name.clone());
                        json!({"$ref": name})
                    }
                };
            }
            let share = budget / object.len().clamp(1, 4);
            Value::Object(
                object
                    .iter()
                    .map(|(key, value)| {
                        (
                            key.clone(),
                            expand(document, value, share.max(budget / 2), left, stack),
                        )
                    })
                    .collect(),
            )
        }
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|value| expand(document, value, budget, left, stack))
                .collect(),
        ),
        other => other.clone(),
    }
}

pub(crate) fn call_tool() -> Tool {
    Tool {
        name: "call_api",
        title: "Call a REST API operation",
        description: "Calls one operation of the NetWeevil REST API in process and returns the \
                      response. Use it for analyses without a task-level tool (betweenness, \
                      scenario batches, expansion, service-area sequences, dispatch, transit \
                      stops and routes, network edges) and for request fields that the other \
                      tools do not expose. Read the operation with `api_reference` first. A \
                      response above the size limit is written to a result file and a preview \
                      is returned. GET requests and the POST requests that only compute are \
                      always allowed; requests that change state need a server started with \
                      `--allow-write`.",
        input_schema: object_schema(
            &["method", "path"],
            json!({
                "method": {"type": "string", "enum": ["GET", "POST", "PUT", "PATCH", "DELETE"]},
                "path": {"type": "string", "description": "Path with an optional query string, for example `/v1/transit-feeds/groningen_ov/stops?limit=20`."},
                "body": {"type": "object", "description": "JSON request body."},
                "save_to_file": {"type": "boolean", "description": "Always write the response to a result file and return only a preview. Default false."}
            }),
        ),
        output_schema: out_schema(json!({
            "status": {"type": "integer", "description": "HTTP status code."},
            "response": {"description": "The response body when it fits."},
            "preview": {"type": "string", "description": "The first characters of a response that did not fit."},
            "response_chars": {"type": "integer"}
        })),
        // With `--allow-write` this tool can change and delete state; the
        // tool list then marks it destructive.
        access: Access::Compute,
        idempotent: false,
        requires_route: None,
        run: call,
    }
}

fn call(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let method = text(&args, "method").unwrap_or("GET");
        let path = text(&args, "path").unwrap_or("").trim();
        let bare = path.split('?').next().unwrap_or("").trim_end_matches('/');
        if !bare.starts_with('/') || bare.contains("..") || bare.contains("//") {
            return Err(ToolError::new(
                "`path` must be an API path that starts with `/`, for example `/v1/service`.",
            ));
        }
        if bare.starts_with("/mcp") {
            return Err(ToolError::new("`call_api` does not call the MCP endpoint."));
        }
        let read_only = method == "GET" || (method == "POST" && is_compute_post(bare));
        if !read_only && !ctx.server.0.config.allow_write {
            return Err(ToolError::new(format!(
                "`{method} {bare}` changes state and this server is read-only. Ask the operator \
                 to restart it with `--allow-write`. GET requests and compute requests such as \
                 `POST /v1/route` work without it."
            )));
        }
        let reply = ctx
            .api_reply(
                method,
                path,
                args.get("body").filter(|body| !body.is_null()),
            )
            .await;
        if !reply.is_success() {
            let mut error = crate::tools::api_error(&reply, bare);
            error.message = format!(
                "HTTP {}: {} Check the operation with `api_reference`.",
                reply.status, error.message
            );
            return Err(error);
        }
        if !read_only {
            ctx.forget_service();
        }
        let json_body = reply.content_type.contains("json");
        let body = if json_body {
            reply.json()
        } else {
            Value::String(String::from_utf8_lossy(&reply.bytes).into_owned())
        };
        let chars = reply.bytes.len();
        let mut out = json!({"status": reply.status, "response_chars": chars});
        let too_large = chars > ctx.budget();
        let mut link = None;
        if too_large || args["save_to_file"] == true {
            let geojson = reply.content_type.contains("geo+json");
            link = ctx.server.0.results.write(
                ctx.tool_name,
                geojson,
                &body,
                &format!("Response of {method} {bare}"),
            );
            let text = String::from_utf8_lossy(&reply.bytes);
            let cut = text
                .char_indices()
                .nth(ctx.budget() / 8)
                .map_or(text.len(), |(index, _)| index);
            out["preview"] = json!(&text[..cut]);
            out["truncated"] = json!(true);
            out["hint"] = json!(
                "The full response is in the result file. Narrow the request (fewer items, a \
                 smaller area, a `returns` or `limit` field of the operation) to get it inline."
            );
            out["summary"] = json!(format!(
                "{method} {bare} returned HTTP {} with {chars} characters; see the result file.",
                reply.status
            ));
        } else {
            out["response"] = body;
            out["summary"] = json!(format!("{method} {bare} returned HTTP {}.", reply.status));
        }
        Ok(ToolOutput::new(out).with_link(link))
    })
}
