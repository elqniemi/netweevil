//! Model Context Protocol (MCP) server for NetWeevil.
//!
//! The server gives AI agents a small set of task-level tools (route, travel
//! matrix, service area, transit trip, ...) plus resources and prompts. It
//! speaks MCP revision 2026-07-28 (stateless, `server/discover`) and the
//! `initialize`-based revisions back to 2024-11-05, over stdio and over
//! Streamable HTTP.
//!
//! The tools call the REST router of `netweevil-api` in process: the same
//! loaded dataset, no socket and no second copy of the engine. This crate
//! does not depend on `netweevil-api`; the API crate hands it the router.
//!
//! Adding a tool is one module under `tools/` that returns a [`tools::Tool`]
//! and one line in `tools::registry`.

mod backend;
mod docs;
mod files;
mod http;
mod input;
mod output;
mod prompts;
mod protocol;
mod resources;
mod schema;
mod server;
mod stdio;
mod tools;

pub use http::http_router;
pub use server::{LoadState, McpConfig, McpServer};
pub use stdio::serve_stdio;

/// The MCP endpoint path that `api serve` mounts.
pub const MCP_HTTP_PATH: &str = "/mcp";

/// `llms.txt`: the index of the documentation for language models.
pub fn llms_txt() -> &'static str {
    docs::LLMS_TXT
}

/// `llms-full.txt`: all documentation pages in one Markdown file.
pub fn llms_full_txt() -> &'static str {
    docs::LLMS_FULL_TXT
}

#[cfg(test)]
mod tests;
