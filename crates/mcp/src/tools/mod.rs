//! The tool registry and what every tool gets to work with.
//!
//! To add a tool: write a module with a `pub(crate) fn tool() -> Tool`, add
//! it to [`registry`]. Set `requires_route` when the tool needs a REST route
//! that not every build has; the tool is then offered only when the route
//! exists.

use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::backend::ApiReply;
use crate::output::ResourceLink;
use crate::server::{McpServer, Notifier};

mod accessibility;
mod api_call;
mod cells;
mod demand;
mod describe;
mod elevation;
mod indoor;
mod jobs;
mod locate;
mod location_allocation;
mod matrix;
mod route;
mod service_area;
mod simulation;
mod trace;
mod traffic;
mod transit;
mod trip;
mod vrp;
mod workspace;

/// Every tool, in the order `tools/list` returns them.
pub(crate) fn registry() -> Vec<Tool> {
    vec![
        describe::tool(),
        locate::tool(),
        route::tool(),
        matrix::tool(),
        service_area::tool(),
        accessibility::tool(),
        transit::tool(),
        transit::reach_tool(),
        trip::tool(),
        vrp::tool(),
        location_allocation::tool(),
        demand::tool(),
        trace::tool(),
        elevation::tool(),
        indoor::tool(),
        cells::read_tool(),
        simulation::start_tool(),
        simulation::status_tool(),
        jobs::tool(),
        api_call::reference_tool(),
        api_call::call_tool(),
        workspace::import_dataset_tool(),
        workspace::import_transit_tool(),
        workspace::activate_tool(),
        traffic::tool(),
        cells::edit_tool(),
        workspace::delete_tool(),
    ]
}

/// What a tool does to state. It sets the MCP tool annotations and whether
/// the tool needs `--allow-write`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Access {
    /// Reads and computes only.
    Read,
    /// Starts an in-memory job (a simulation). Nothing is stored.
    Compute,
    /// Adds or changes stored or loaded state. Needs `--allow-write`.
    Write,
    /// Can delete or overwrite. Needs `--allow-write`.
    Destructive,
}

pub(crate) type ToolFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ToolOutput, ToolError>> + Send + 'a>>;

pub(crate) struct Tool {
    pub(crate) name: &'static str,
    pub(crate) title: &'static str,
    pub(crate) description: &'static str,
    pub(crate) input_schema: Value,
    pub(crate) output_schema: Value,
    pub(crate) access: Access,
    /// Calling it again with the same arguments changes nothing more.
    pub(crate) idempotent: bool,
    /// `POST` route that must exist in the REST router.
    pub(crate) requires_route: Option<&'static str>,
    pub(crate) run: for<'a> fn(&'a ToolContext, Value) -> ToolFuture<'a>,
}

impl Tool {
    /// The tool as `tools/list` shows it.
    pub(crate) fn definition(&self) -> Value {
        json!({
            "name": self.name,
            "title": self.title,
            "description": self.description,
            "inputSchema": advertised_input_schema(&self.input_schema),
            "outputSchema": advertised_output_schema(&self.output_schema),
            "annotations": annotations(self.access, self.idempotent),
        })
    }
}

/// The MCP tool annotations. The protocol gives `destructiveHint` and
/// `idempotentHint` a meaning only for tools that are not read-only.
pub(crate) fn annotations(access: Access, idempotent: bool) -> Value {
    // Everything runs on local data; no tool reaches the internet.
    if access == Access::Read {
        return json!({"readOnlyHint": true, "openWorldHint": false});
    }
    json!({
        "readOnlyHint": false,
        "destructiveHint": access == Access::Destructive,
        "idempotentHint": idempotent,
        "openWorldHint": false,
    })
}

/// The input schema as `tools/list` shows it: without the bounds that no
/// caller gets wrong by accident, and with the usual forms of a point only.
/// A schema with an `x-brief` text is shown as that text. Arguments are
/// checked against the full [`Tool::input_schema`], and the error names what
/// is wrong.
pub(crate) fn advertised_input_schema(schema: &Value) -> Value {
    fn walk(value: &mut Value) {
        match value {
            Value::Object(object) => {
                if let Some(Value::String(brief)) = object.get("x-brief") {
                    let kind = object["type"].clone();
                    *value = json!({"type": kind, "description": brief});
                    return;
                }
                if object.get("type") == Some(&json!(crate::input::POINT_TYPES)) {
                    if object.contains_key("description") {
                        object.insert("type".to_string(), json!("array"));
                        object.insert("items".to_string(), json!({"type": "number"}));
                    } else {
                        object.insert("type".to_string(), json!(["array", "object"]));
                    }
                }
                object.retain(|key, value| match key.as_str() {
                    "required" => !value.as_array().is_some_and(Vec::is_empty),
                    "additionalProperties" => !value.is_boolean(),
                    "minItems" => !value.as_u64().is_some_and(|count| count <= 1),
                    "minimum" => !value.is_number(),
                    "maximum" => !value.as_f64().is_some_and(|bound| bound > 1000.0),
                    _ => true,
                });
                object.values_mut().for_each(walk);
            }
            Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    let mut out = schema.clone();
    walk(&mut out);
    out["additionalProperties"] = json!(false);
    portable(out)
}

/// The output schema as `tools/list` shows it. Nested objects are reduced
/// to their field names, which keeps the tool list small. The full schema
/// stays in [`Tool::output_schema`]; the tests check every result against it.
/// A field that can be null has no type here, because clients may check a
/// result against this schema.
pub(crate) fn advertised_output_schema(schema: &Value) -> Value {
    let mut out = schema.clone();
    if let Some(properties) = out["properties"].as_object_mut() {
        for property in properties.values_mut() {
            let nested = if property["items"]["properties"].is_object() {
                Some(property["items"]["properties"].clone())
            } else if property["properties"].is_object() {
                Some(property["properties"].clone())
            } else {
                None
            };
            let Some(nested) = nested else {
                if property["type"].is_array()
                    && let Some(property) = property.as_object_mut()
                {
                    property.remove("type");
                }
                if property["items"]["type"] != "string"
                    && let Some(property) = property.as_object_mut()
                {
                    property.remove("items");
                }
                continue;
            };
            let fields = nested
                .as_object()
                .map(|fields| fields.keys().cloned().collect::<Vec<_>>().join(", "))
                .unwrap_or_default();
            let description = match property["description"].as_str() {
                Some(text) => format!("{text} Fields: {fields}."),
                None => format!("Fields: {fields}."),
            };
            let is_array = property["type"] == "array";
            *property = if is_array {
                json!({"type": "array", "description": description})
            } else {
                json!({"type": "object", "description": description})
            };
        }
    }
    portable(out)
}

/// Rewrites `"type": [a, b]` to `anyOf` branches with one type each. Both
/// are valid JSON Schema, but clients that map tool schemas to a dialect
/// with a single `type` accept only the second form.
pub(crate) fn portable(mut schema: Value) -> Value {
    fn walk(value: &mut Value) {
        match value {
            Value::Object(object) => {
                if object.get("type").is_some_and(Value::is_array) && !object.contains_key("anyOf")
                {
                    let types = object.remove("type").unwrap_or_default();
                    let branches: Vec<Value> = types
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|kind| json!({"type": kind}))
                        .collect();
                    object.insert("anyOf".to_string(), Value::Array(branches));
                }
                object.values_mut().for_each(walk);
            }
            Value::Array(items) => items.iter_mut().for_each(walk),
            _ => {}
        }
    }
    walk(&mut schema);
    schema
}

/// A tool result: an object with at least `summary`.
pub(crate) struct ToolOutput {
    pub(crate) structured: Value,
    pub(crate) links: Vec<ResourceLink>,
}

impl ToolOutput {
    pub(crate) fn new(structured: Value) -> Self {
        Self {
            structured,
            links: Vec::new(),
        }
    }

    pub(crate) fn with_link(mut self, link: Option<ResourceLink>) -> Self {
        self.links.extend(link);
        self
    }
}

/// A failure the model can act on: what went wrong and what to change.
#[derive(Debug)]
pub(crate) struct ToolError {
    pub(crate) message: String,
}

impl ToolError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }
}

pub(crate) struct ToolContext {
    pub(crate) server: McpServer,
    pub(crate) notifier: Notifier,
    pub(crate) progress_token: Option<Value>,
    pub(crate) progress: AtomicU64,
    pub(crate) tool_name: &'static str,
}

const SERVICE_CACHE_TTL: Duration = Duration::from_secs(5);

impl ToolContext {
    /// Calls the REST API in process.
    pub(crate) async fn api_reply(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> ApiReply {
        self.server.0.backend.call(method, path, body).await
    }

    /// Calls the REST API and turns a failure into an actionable message.
    pub(crate) async fn api(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, ToolError> {
        let reply = self.api_reply(method, path, body).await;
        if reply.is_success() {
            Ok(reply.json())
        } else {
            Err(api_error(&reply, path))
        }
    }

    /// `GET /v1/service`: the loaded dataset, profiles and feeds. Cached for
    /// a few seconds because most tools read it for defaults.
    pub(crate) async fn service(&self) -> Result<Value, ToolError> {
        {
            let cache = self
                .server
                .0
                .service_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some((at, value)) = cache.as_ref()
                && at.elapsed() < SERVICE_CACHE_TTL
            {
                return Ok(value.clone());
            }
        }
        let value = self.api("GET", "/v1/service", None).await?;
        *self
            .server
            .0
            .service_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), value.clone()));
        Ok(value)
    }

    pub(crate) fn forget_service(&self) {
        *self
            .server
            .0
            .service_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = None;
    }

    /// Resolves the `profile` argument: a loaded profile id, or a travel
    /// mode (`car`, `bicycle`, `foot`, ...) that picks the first loaded
    /// profile of that mode. `None` means the default profile.
    pub(crate) async fn resolve_profile(&self, args: &Value) -> Result<Option<String>, ToolError> {
        let Some(wanted) = args.get("profile").and_then(Value::as_str) else {
            return Ok(None);
        };
        let service = self.service().await?;
        let profiles = service["loaded_profiles"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if profiles
            .iter()
            .any(|profile| profile["profile_id"] == wanted)
        {
            return Ok(Some(wanted.to_string()));
        }
        let mode = match wanted.to_ascii_lowercase().as_str() {
            "bike" | "cycling" | "cycle" | "bicycle" => "bicycle",
            "walk" | "walking" | "pedestrian" | "foot" => "foot",
            "drive" | "driving" | "auto" | "car" => "car",
            "truck" | "hgv" | "lorry" => "hgv",
            "transit" | "bus" => "bus",
            "scooter" | "motor_scooter" | "moped" => "moped",
            "motorbike" | "motorcycle" => "motorcycle",
            "taxi" => "taxi",
            _ => "",
        };
        // The default profile wins when it has the requested mode.
        let default_id = service["default_profile_id"].as_str().unwrap_or("");
        let mut matching = profiles
            .iter()
            .filter(|profile| !mode.is_empty() && profile["mode"] == mode)
            .filter_map(|profile| profile["profile_id"].as_str())
            .collect::<Vec<_>>();
        matching.sort_by_key(|id| *id != default_id);
        if let Some(id) = matching.first() {
            return Ok(Some((*id).to_string()));
        }
        let loaded = profiles
            .iter()
            .map(|profile| {
                format!(
                    "{} (mode {})",
                    profile["profile_id"].as_str().unwrap_or("?"),
                    profile["mode"].as_str().unwrap_or("?")
                )
            })
            .collect::<Vec<_>>()
            .join(", ");
        Err(ToolError::new(format!(
            "No loaded profile matches `{wanted}`. Loaded profiles: {loaded}. Pass one of these \
             profile ids or a mode that one of them has. Other modes need a profile that the \
             operator loads with `--profile <file>`."
        )))
    }

    /// Soft size target of one response in characters.
    pub(crate) fn budget(&self) -> usize {
        self.server.0.config.response_char_budget
    }
}

/// Turns a REST failure into a message that says what to change.
pub(crate) fn api_error(reply: &ApiReply, path: &str) -> ToolError {
    let body = reply.json();
    let mut message = match &body {
        Value::Object(object) => object
            .get("error")
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| body.to_string()),
        Value::String(text) => text.trim().to_string(),
        other => other.to_string(),
    };
    if let Some(diagnostics) = body.get("diagnostics").and_then(Value::as_array) {
        for diagnostic in diagnostics {
            if let Some(text) = diagnostic["message"].as_str()
                && !message.contains(text)
            {
                message.push_str(&format!(" {text}"));
            }
            let actions = diagnostic["suggested_actions"]
                .as_array()
                .map(|actions| {
                    actions
                        .iter()
                        .filter_map(Value::as_str)
                        .collect::<Vec<_>>()
                        .join("; ")
                })
                .unwrap_or_default();
            if !actions.is_empty() {
                message.push_str(&format!(" Suggested: {actions}."));
            }
        }
    }
    // The REST field names differ from the tool arguments.
    message = message
        .replace(
            "Increase snap.max_distance_m",
            "Raise `max_snap_distance_m`",
        )
        .replace("snap.max_distance_m", "`max_snap_distance_m`");
    let hint = match reply.status {
        503 => {
            " No dataset is loaded. Call `describe_workspace` to see the imported datasets; \
             then `activate_workspace` loads one (needs a server started with --allow-write), \
             or the operator starts the server with `--dataset` and `--default-profile`."
        }
        404 if path.starts_with("/v1/transit") => {
            " Call `describe_workspace` to see the loaded transit feed ids."
        }
        404 => " Call `describe_workspace` to see the ids that exist.",
        422 => " The request body does not match the API schema; check the field names and types.",
        _ => "",
    };
    if message.contains("no traversable candidate") || message.contains("No traversable node") {
        message.push_str(
            " The point is far from every road that this travel mode can use. The bounding \
             box of a dataset can include areas without data; `locate` shows where a point \
             attaches.",
        );
    }
    ToolError::new(format!("{message}{hint}"))
}
