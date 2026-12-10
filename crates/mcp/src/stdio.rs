//! The stdio transport: one JSON-RPC message per line on stdin and stdout.
//!
//! Requests run concurrently. `notifications/cancelled` aborts the named
//! request and no response is sent for it. Nothing but MCP messages goes to
//! stdout; the CLI sends its log to stderr.

use std::collections::HashMap;
use std::io::{BufRead, Write};
use std::time::Duration;

use serde_json::Value;
use tokio::sync::mpsc;
use tokio::task::{AbortHandle, JoinSet};

use crate::protocol::{PARSE_ERROR, RpcError};
use crate::server::{McpServer, Notifier};

/// After stdin closes, requests that are still running get this long to
/// finish, so `echo '{...}' | netweevil mcp serve` prints its answer.
const DRAIN_AFTER_EOF: Duration = Duration::from_secs(30);

/// Serves MCP on the standard streams of the process until stdin closes.
pub async fn serve_stdio(server: McpServer) -> std::io::Result<()> {
    let (line_tx, line_rx) = mpsc::unbounded_channel::<String>();
    std::thread::Builder::new()
        .name("mcp-stdin".to_string())
        .spawn(move || {
            let stdin = std::io::stdin();
            for line in stdin.lock().lines() {
                match line {
                    Ok(line) => {
                        if line_tx.send(line).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
        })?;
    let (out_tx, mut out_rx) = mpsc::unbounded_channel::<Value>();
    let writer = std::thread::Builder::new()
        .name("mcp-stdout".to_string())
        .spawn(move || {
            let stdout = std::io::stdout();
            while let Some(message) = out_rx.blocking_recv() {
                let mut stdout = stdout.lock();
                // serde_json never writes a raw newline inside a value.
                if writeln!(stdout, "{message}").is_err() || stdout.flush().is_err() {
                    break;
                }
            }
        })?;
    run(server, line_rx, out_tx).await;
    let _ = writer.join();
    Ok(())
}

fn request_key(id: &Value) -> String {
    id.to_string()
}

/// The message loop, separate from the process streams so tests can drive it.
pub(crate) async fn run(
    server: McpServer,
    mut lines: mpsc::UnboundedReceiver<String>,
    out: mpsc::UnboundedSender<Value>,
) {
    let mut tasks: JoinSet<String> = JoinSet::new();
    let mut running: HashMap<String, AbortHandle> = HashMap::new();
    loop {
        tokio::select! {
            line = lines.recv() => {
                let Some(line) = line else { break };
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let message: Value = match serde_json::from_str(line) {
                    Ok(message) => message,
                    Err(error) => {
                        let _ = out.send(
                            RpcError::new(PARSE_ERROR, format!("Parse error: {error}"))
                                .to_response(&Value::Null),
                        );
                        continue;
                    }
                };
                if message["method"] == "notifications/cancelled" {
                    if let Some(id) = message["params"].get("requestId")
                        && let Some(handle) = running.remove(&request_key(id))
                    {
                        handle.abort();
                    }
                    continue;
                }
                let key = message.get("id").map(request_key);
                let server = server.clone();
                let out = out.clone();
                let task_key = key.clone().unwrap_or_default();
                let handle = tasks.spawn(async move {
                    let handled = server.handle(message, Notifier::new(out.clone())).await;
                    if let Some(response) = handled.response {
                        let _ = out.send(response);
                    }
                    task_key
                });
                if let Some(key) = key {
                    running.insert(key, handle);
                }
            }
            Some(finished) = tasks.join_next(), if !tasks.is_empty() => {
                if let Ok(key) = finished {
                    running.remove(&key);
                }
            }
        }
    }
    // stdin closed: let running requests finish, within a limit.
    let drain = async { while tasks.join_next().await.is_some() {} };
    if tokio::time::timeout(DRAIN_AFTER_EOF, drain).await.is_err() {
        tasks.abort_all();
    }
}
