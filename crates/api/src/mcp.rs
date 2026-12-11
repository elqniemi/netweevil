//! Mounts the MCP server (`netweevil-mcp`) on the API and runs it on stdio.
//!
//! The MCP tools call the REST router in process, so they use the dataset
//! that the API has loaded.

use std::sync::Arc;

use anyhow::{Context, Result};
use axum::Router;
use axum::http::header;
use axum::response::{IntoResponse, Response};
use netweevil_mcp::{LoadState, McpConfig, McpServer};
use netweevil_persist::{WorkspacePaths, read_workspace_config};
use tokio::sync::watch;
use tracing::{info, warn};

use crate::simulation::SimulationRegistry;
use crate::state::{ApiServeOptions, ApiState, Workspace, load_service_runtime};

/// How `api serve` offers the MCP endpoint.
#[derive(Debug, Clone)]
pub struct McpServeOptions {
    /// Mount the endpoint at `/mcp`.
    pub enabled: bool,
    pub config: McpConfig,
}

impl Default for McpServeOptions {
    fn default() -> Self {
        Self {
            enabled: true,
            config: McpConfig::default(),
        }
    }
}

/// Adds `/mcp` to the API router. The endpoint is outside the CORS layer of
/// the REST routes: it does its own origin check.
///
/// On an address that other computers can reach, the endpoint is mounted
/// only when a bearer token is set.
pub(crate) fn mount(
    app: Router,
    paths: &WorkspacePaths,
    bind: std::net::SocketAddr,
    options: McpServeOptions,
) -> Router {
    if !options.enabled {
        return app;
    }
    if !bind.ip().is_loopback() && options.config.bearer_token.is_none() {
        warn!(
            bind = %bind,
            "MCP endpoint not mounted: the address is not localhost and no token is set (--mcp-token or NETWEEVIL_MCP_TOKEN)"
        );
        return app;
    }
    info!(
        path = netweevil_mcp::MCP_HTTP_PATH,
        allow_write = options.config.allow_write,
        token = options.config.bearer_token.is_some(),
        "serving the MCP endpoint"
    );
    let server = McpServer::new(app.clone(), paths.clone(), options.config);
    app.merge(netweevil_mcp::http_router(server))
}

/// Runs the MCP server on stdin and stdout until stdin closes.
///
/// The server answers the handshake at once. The dataset of `options` (or
/// the saved selection) loads in the background; tool calls wait for it.
/// `options.bind` and `options.console_dir` are not used.
pub async fn serve_mcp_stdio(
    paths: WorkspacePaths,
    options: ApiServeOptions,
    config: McpConfig,
) -> Result<()> {
    let selection = match options.explicit_selection() {
        Some(selection) => Some(selection),
        None => read_workspace_config(&paths).context("reading .netweevil/workspace.json")?,
    };
    let workspace = Arc::new(Workspace::new(paths.clone(), None));
    let state = ApiState {
        workspace: workspace.clone(),
        simulations: Arc::new(SimulationRegistry::default()),
    };
    let rest = crate::router(state, None);
    let (tx, rx) = watch::channel(match selection {
        Some(_) => LoadState::Loading,
        None => LoadState::Ready,
    });
    if let Some(selection) = selection {
        let load_paths = paths.clone();
        tokio::task::spawn_blocking(move || {
            let loaded = load_service_runtime(&load_paths, &selection, None, |_| {});
            let state = match loaded {
                Ok(runtime) => {
                    workspace.set_runtime(Some(Arc::new(runtime)));
                    LoadState::Ready
                }
                Err(error) => {
                    warn!(error = %format!("{error:#}"), "loading the dataset failed");
                    LoadState::Failed(format!("{error:#}"))
                }
            };
            // The last value stays readable after the sender is dropped.
            let _ = tx.send(state);
        });
    }
    let server = McpServer::with_load_state(rest, paths, config, rx);
    netweevil_mcp::serve_stdio(server)
        .await
        .context("running the MCP server on stdio")
}

pub(crate) async fn llms_txt() -> Response {
    (
        [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
        netweevil_mcp::llms_txt(),
    )
        .into_response()
}

pub(crate) async fn llms_full_txt() -> Response {
    (
        [(header::CONTENT_TYPE, "text/markdown; charset=utf-8")],
        netweevil_mcp::llms_full_txt(),
    )
        .into_response()
}

#[cfg(test)]
mod tests;
