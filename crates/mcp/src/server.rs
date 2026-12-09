//! The transport-independent MCP server: message dispatch for both protocol
//! eras, tool calls, resources and prompts.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::Router;
use netweevil_persist::WorkspacePaths;
use serde_json::{Map, Value, json};
use tokio::sync::{OnceCell, mpsc, watch};

use crate::backend::Backend;
use crate::output::ResultStore;
use crate::protocol::{
    Era, INTERNAL_ERROR, INVALID_REQUEST, LEGACY_VERSIONS, META_CLIENT_CAPABILITIES,
    META_SERVER_INFO, METHOD_NOT_FOUND, MODERN_VERSION, RpcError, UNSUPPORTED_PROTOCOL_VERSION,
    notification, request_meta_version, response, supported_versions,
};
use crate::tools::{Access, Tool, ToolContext, ToolError};
use crate::{prompts, resources, schema, tools};

/// What the MCP server may do and who may reach it.
#[derive(Debug, Clone)]
pub struct McpConfig {
    /// Offer the tools that change stored or loaded state (imports, traffic
    /// updates, layer edits, deletes). Off by default.
    pub allow_write: bool,
    /// When set, HTTP requests need `Authorization: Bearer <token>`.
    pub bearer_token: Option<String>,
    /// Browser origins allowed besides localhost, for example
    /// `https://console.example.org`.
    pub allowed_origins: Vec<String>,
    /// Directories outside the workspace root from which the import tools
    /// may read source files.
    pub import_dirs: Vec<PathBuf>,
    /// Target size of one tool response in characters (about 4 per token).
    /// Tools shorten row lists to stay near it.
    pub response_char_budget: usize,
}

impl Default for McpConfig {
    fn default() -> Self {
        Self {
            allow_write: false,
            bearer_token: None,
            allowed_origins: Vec::new(),
            import_dirs: Vec::new(),
            response_char_budget: 16_000,
        }
    }
}

/// Above this size a tool response is replaced by a pointer to a result file.
pub(crate) const HARD_RESPONSE_CHAR_CAP: usize = 100_000;

/// Whether the dataset behind the server is in memory yet. `mcp serve`
/// answers the handshake at once and loads the dataset in the background.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadState {
    Loading,
    Ready,
    /// The load failed; the tools report this message.
    Failed(String),
}

pub(crate) struct Inner {
    pub(crate) backend: Backend,
    pub(crate) paths: WorkspacePaths,
    pub(crate) config: McpConfig,
    pub(crate) tools: Vec<Tool>,
    /// Names of the tools whose REST route exists in this build.
    available: OnceCell<Vec<&'static str>>,
    load: watch::Receiver<LoadState>,
    pub(crate) results: ResultStore,
    pub(crate) service_cache: Mutex<Option<(Instant, Value)>>,
    _load_keepalive: Option<watch::Sender<LoadState>>,
}

/// The MCP server. Cheap to clone.
#[derive(Clone)]
pub struct McpServer(pub(crate) Arc<Inner>);

/// Sends notifications that belong to one request (progress).
#[derive(Clone, Default)]
pub(crate) struct Notifier {
    tx: Option<mpsc::UnboundedSender<Value>>,
}

impl Notifier {
    pub(crate) fn new(tx: mpsc::UnboundedSender<Value>) -> Self {
        Self { tx: Some(tx) }
    }

    pub(crate) fn none() -> Self {
        Self { tx: None }
    }

    pub(crate) fn send(&self, message: Value) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(message);
        }
    }
}

/// The outcome of one incoming message.
pub(crate) struct Handled {
    /// `None` for notifications.
    pub(crate) response: Option<Value>,
    pub(crate) era: Era,
    pub(crate) error_code: Option<i64>,
}

impl McpServer {
    /// `rest` is the REST router of `netweevil-api` with its state attached.
    pub fn new(rest: Router, paths: WorkspacePaths, config: McpConfig) -> Self {
        let (tx, rx) = watch::channel(LoadState::Ready);
        let mut server = Self::with_load_state(rest, paths, config, rx);
        if let Some(inner) = Arc::get_mut(&mut server.0) {
            inner._load_keepalive = Some(tx);
        }
        server
    }

    /// Like [`McpServer::new`], for a dataset that is still loading. Tool
    /// calls wait until `load` leaves [`LoadState::Loading`].
    pub fn with_load_state(
        rest: Router,
        paths: WorkspacePaths,
        config: McpConfig,
        load: watch::Receiver<LoadState>,
    ) -> Self {
        let results = ResultStore::new(paths.state_dir.join("agent").join("results"));
        Self(Arc::new(Inner {
            backend: Backend::new(rest),
            paths,
            config,
            tools: tools::registry(),
            available: OnceCell::new(),
            load,
            results,
            service_cache: Mutex::new(None),
            _load_keepalive: None,
        }))
    }

    /// Where `result` breaks the full output schema of `tool`, for tests
    /// that run the tools against the real REST router.
    #[doc(hidden)]
    pub fn output_problems(&self, tool: &str, result: &Value) -> Vec<String> {
        match self.0.tools.iter().find(|known| known.name == tool) {
            Some(tool) => schema::validate(&tool.output_schema, result),
            None => vec![format!("no tool is named `{tool}`")],
        }
    }

    pub fn config(&self) -> &McpConfig {
        &self.0.config
    }

    /// The tools that this server offers: the REST route of the tool exists
    /// and the write setting allows it.
    pub(crate) async fn offered_tools(&self) -> Vec<&Tool> {
        let available = self
            .0
            .available
            .get_or_init(|| async {
                let mut names = Vec::new();
                for tool in &self.0.tools {
                    let present = match tool.requires_route {
                        Some(route) => self.0.backend.has_post_route(route).await,
                        None => true,
                    };
                    if present {
                        names.push(tool.name);
                    }
                }
                names
            })
            .await;
        self.0
            .tools
            .iter()
            .filter(|tool| available.contains(&tool.name))
            .filter(|tool| self.0.config.allow_write || !tool.access.needs_write())
            .collect()
    }

    fn server_info() -> Value {
        json!({
            "name": "netweevil",
            "title": "NetWeevil",
            "version": env!("CARGO_PKG_VERSION"),
        })
    }

    fn capabilities() -> Value {
        json!({
            "tools": {"listChanged": false},
            "resources": {"subscribe": false, "listChanged": false},
            "prompts": {"listChanged": false},
        })
    }

    fn instructions(&self) -> String {
        let mut text = String::from(
            "NetWeevil runs routing and network analyses on one locally imported street dataset \
             (OSM), with optional GTFS transit, traffic, H3 cell layers and agent simulation. \
             Call `describe_workspace` first: it gives the dataset bounds, the loaded profiles \
             (travel modes) and what is available. Coordinates are WGS84 in [lon, lat] order. \
             There is no geocoder: pass coordinates, not addresses. Distances are metres or \
             kilometres and times are seconds or minutes, as each field name says. Results are \
             short by default; set `detail: \"detailed\"` or `include_geometry: true` for more. \
             Every result has `summary`; it can also have `warnings`, `truncated` with a `hint` \
             that says how to get the rest, and `files`: large results are written under \
             `.netweevil/agent/results/` and returned as resource links with `uri` and `path`. \
             Points are [lon, lat], {lon, lat, id} or \"lon,lat\"; results refer to points by \
             `id`, which defaults to a prefix plus the position (`o1`, `d2`). The docs are \
             resources under `netweevil://docs/`.",
        );
        if self.0.config.allow_write {
            text.push_str(" Write tools are enabled: imports and edits change the workspace.");
        } else {
            text.push_str(
                " This server is read-only: tools that import data or change stored state are \
                 not offered. The operator enables them with `--allow-write`.",
            );
        }
        text
    }

    /// Handles one JSON-RPC message. Notifications give no response.
    pub(crate) async fn handle(&self, message: Value, notifier: Notifier) -> Handled {
        let null = Value::Null;
        if message.is_array() {
            return Handled {
                response: Some(
                    RpcError::new(
                        INVALID_REQUEST,
                        "JSON-RPC batches are not supported; send one message at a time",
                    )
                    .to_response(&null),
                ),
                era: Era::Legacy,
                error_code: Some(INVALID_REQUEST),
            };
        }
        let id = message.get("id").cloned();
        let method = message.get("method").and_then(Value::as_str);
        let Some(method) = method else {
            // A response from the client, or junk. Responses need no answer.
            let is_response = message.get("result").is_some() || message.get("error").is_some();
            return Handled {
                response: (!is_response).then(|| {
                    RpcError::new(INVALID_REQUEST, "the message has no `method`")
                        .to_response(id.as_ref().unwrap_or(&null))
                }),
                era: Era::Legacy,
                error_code: (!is_response).then_some(INVALID_REQUEST),
            };
        };
        let Some(id) = id else {
            // Notification: nothing to answer. Cancellation is a transport matter.
            return Handled {
                response: None,
                era: Era::Legacy,
                error_code: None,
            };
        };

        let era = match request_meta_version(&message) {
            Some(_) => Era::Modern,
            None => Era::Legacy,
        };
        let outcome = match self.check_modern_meta(&message, era) {
            Err(error) => Err(error),
            Ok(()) => self.dispatch(method, &message, era, notifier).await,
        };
        match outcome {
            Ok(mut result) => {
                if era == Era::Modern
                    && let Some(object) = result.as_object_mut()
                {
                    object
                        .entry("resultType")
                        .or_insert_with(|| Value::String("complete".to_string()));
                    let meta = object
                        .entry("_meta")
                        .or_insert_with(|| Value::Object(Map::new()));
                    if let Some(meta) = meta.as_object_mut() {
                        meta.insert(META_SERVER_INFO.to_string(), Self::server_info());
                    }
                }
                Handled {
                    response: Some(response(&id, result)),
                    era,
                    error_code: None,
                }
            }
            Err(error) => Handled {
                response: Some(error.to_response(&id)),
                era,
                error_code: Some(error.code),
            },
        }
    }

    fn check_modern_meta(&self, message: &Value, era: Era) -> Result<(), RpcError> {
        if era != Era::Modern {
            return Ok(());
        }
        let version = request_meta_version(message).and_then(Value::as_str);
        if version != Some(MODERN_VERSION) {
            // A modern-style request that names a legacy revision is served
            // by the rules of that revision after `initialize`.
            if version.is_some_and(|version| LEGACY_VERSIONS.contains(&version)) {
                return Ok(());
            }
            return Err(RpcError::new(
                UNSUPPORTED_PROTOCOL_VERSION,
                "Unsupported protocol version",
            )
            .with_data(json!({
                "supported": supported_versions(),
                "requested": request_meta_version(message).cloned().unwrap_or(Value::Null),
            })));
        }
        let has_capabilities = message
            .get("params")
            .and_then(|params| params.get("_meta"))
            .and_then(|meta| meta.get(META_CLIENT_CAPABILITIES))
            .is_some_and(Value::is_object);
        if !has_capabilities {
            return Err(RpcError::invalid_params(format!(
                "the request `_meta` needs `{META_CLIENT_CAPABILITIES}` (an object)"
            )));
        }
        Ok(())
    }

    async fn dispatch(
        &self,
        method: &str,
        message: &Value,
        era: Era,
        notifier: Notifier,
    ) -> Result<Value, RpcError> {
        let empty = json!({});
        let params = message.get("params").unwrap_or(&empty);
        match method {
            "initialize" => {
                let requested = params.get("protocolVersion").and_then(Value::as_str);
                let version = requested
                    .filter(|version| LEGACY_VERSIONS.contains(version))
                    .unwrap_or(LEGACY_VERSIONS[0]);
                Ok(json!({
                    "protocolVersion": version,
                    "capabilities": Self::capabilities(),
                    "serverInfo": Self::server_info(),
                    "instructions": self.instructions(),
                }))
            }
            "server/discover" => Ok(json!({
                "supportedVersions": supported_versions(),
                "capabilities": Self::capabilities(),
                "instructions": self.instructions(),
                "ttlMs": 300_000,
                "cacheScope": "public",
            })),
            "ping" => Ok(json!({})),
            "tools/list" => {
                let tools = self
                    .offered_tools()
                    .await
                    .into_iter()
                    .map(|tool| {
                        let mut definition = tool.definition();
                        // With writes on, the generic API call can delete.
                        if tool.name == "call_api" && self.0.config.allow_write {
                            definition["annotations"]["destructiveHint"] = json!(true);
                        }
                        // `store_layer` replaces a column of a cell layer.
                        if tool.name == "distribute_demand" && self.0.config.allow_write {
                            definition["annotations"] =
                                tools::annotations(Access::Destructive, true);
                        }
                        definition
                    })
                    .collect::<Vec<_>>();
                Ok(cacheable(json!({"tools": tools}), era, 300_000))
            }
            "tools/call" => self.call_tool(params, notifier).await,
            "resources/list" => {
                let listed = resources::list(self, params).await?;
                Ok(cacheable(listed, era, 10_000))
            }
            "resources/templates/list" => Ok(cacheable(
                json!({"resourceTemplates": resources::templates()}),
                era,
                300_000,
            )),
            "resources/read" => {
                let read = resources::read(self, params).await?;
                Ok(cacheable(read, era, 0))
            }
            "prompts/list" => Ok(cacheable(json!({"prompts": prompts::list()}), era, 300_000)),
            "prompts/get" => prompts::get(params),
            other => Err(RpcError::new(
                METHOD_NOT_FOUND,
                format!("Method not found: {other}"),
            )),
        }
    }

    async fn call_tool(&self, params: &Value, notifier: Notifier) -> Result<Value, RpcError> {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(|| RpcError::invalid_params("tools/call needs `name`"))?;
        let offered = self.offered_tools().await;
        let Some(tool) = offered.iter().find(|tool| tool.name == name) else {
            if let Some(tool) = self.0.tools.iter().find(|tool| tool.name == name) {
                // The tool exists but this server does not offer it. The
                // model can act on the reason, so this is a tool result.
                let reason = if tool.access.needs_write() && !self.0.config.allow_write {
                    format!(
                        "`{name}` changes stored state and this server is read-only. Ask the \
                         operator to restart it with `--allow-write` (`netweevil mcp serve \
                         --allow-write` or `netweevil api serve --mcp-allow-write`)."
                    )
                } else {
                    format!("`{name}` is not available in this build of NetWeevil.")
                };
                return Ok(error_result(&reason));
            }
            let known = offered
                .iter()
                .map(|tool| tool.name.to_string())
                .collect::<Vec<_>>();
            let hint = schema::closest(name, &known)
                .map(|near| format!(" Did you mean `{near}`?"))
                .unwrap_or_default();
            return Err(RpcError::invalid_params(format!(
                "Unknown tool: {name}.{hint} Available tools: {}",
                known.join(", ")
            )));
        };
        let arguments = match params.get("arguments") {
            None | Some(Value::Null) => json!({}),
            Some(Value::Object(object)) => Value::Object(object.clone()),
            Some(_) => {
                return Err(RpcError::invalid_params(
                    "tools/call `arguments` must be an object",
                ));
            }
        };
        let problems = schema::validate(&tool.input_schema, &arguments);
        if !problems.is_empty() {
            return Ok(error_result(&format!(
                "Invalid arguments for `{name}`:\n- {}\nFix the arguments and call the tool again.",
                problems.join("\n- ")
            )));
        }
        if let Err(message) = self.wait_until_loaded().await {
            return Ok(error_result(&message));
        }
        let context = ToolContext {
            server: self.clone(),
            notifier,
            progress_token: params
                .get("_meta")
                .and_then(|meta| meta.get("progressToken"))
                .cloned(),
            progress: AtomicU64::new(0),
            tool_name: tool.name,
        };
        let started = Instant::now();
        let outcome = (tool.run)(&context, arguments).await;
        tracing::debug!(
            tool = name,
            elapsed_ms = started.elapsed().as_millis() as u64,
            ok = outcome.is_ok(),
            "mcp tool call"
        );
        match outcome {
            Ok(output) => Ok(self.0.results.finish(tool, output)),
            Err(ToolError { message }) => Ok(error_result(&message)),
        }
    }

    /// Waits for a background dataset load. A failed load is reported by the
    /// tools themselves (`describe_workspace` still works in setup mode).
    async fn wait_until_loaded(&self) -> Result<(), String> {
        let mut load = self.0.load.clone();
        loop {
            if *load.borrow() != LoadState::Loading {
                return Ok(());
            }
            if load.changed().await.is_err() {
                return Ok(());
            }
        }
    }

    /// The message of a failed background load, if there was one.
    pub(crate) fn load_failure(&self) -> Option<String> {
        match &*self.0.load.borrow() {
            LoadState::Failed(message) => Some(message.clone()),
            _ => None,
        }
    }
}

impl ToolContext {
    /// Sends `notifications/progress` when the request asked for progress.
    /// `total` 0 means unknown.
    pub(crate) fn progress(&self, fraction: Option<f64>, message: &str) {
        let Some(token) = &self.progress_token else {
            return;
        };
        // The protocol wants increasing values; count events and report the
        // job percentage in the message.
        let step = self.progress.fetch_add(1, Ordering::Relaxed) + 1;
        let mut params = json!({
            "progressToken": token,
            "progress": step,
            "message": message,
        });
        if let Some(fraction) = fraction {
            let percent = (fraction.clamp(0.0, 1.0) * 100.0).round();
            params["message"] = Value::String(format!("{message} ({percent}%)"));
        }
        self.notifier
            .send(notification("notifications/progress", params));
    }
}

fn cacheable(mut result: Value, era: Era, ttl_ms: u64) -> Value {
    if era == Era::Modern {
        result["ttlMs"] = json!(ttl_ms);
        result["cacheScope"] = json!("private");
    }
    result
}

pub(crate) fn error_result(message: &str) -> Value {
    json!({
        "content": [{"type": "text", "text": message}],
        "isError": true,
    })
}

#[allow(dead_code)]
pub(crate) fn internal_error(message: impl Into<String>) -> RpcError {
    RpcError::new(INTERNAL_ERROR, message)
}

impl Access {
    pub(crate) fn needs_write(self) -> bool {
        matches!(self, Access::Write | Access::Destructive)
    }
}
