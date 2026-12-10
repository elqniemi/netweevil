//! The Streamable HTTP transport: one `POST` endpoint.
//!
//! A request gets a JSON response, or a `text/event-stream` response when it
//! asked for progress (`_meta.progressToken`) and accepts event streams. The
//! server keeps no sessions: every request stands alone, which serves the
//! stateless 2026-07-28 revision and the earlier revisions alike. `GET` and
//! `DELETE` give 405.
//!
//! Protection against other web pages on the same machine: an `Origin` header
//! must name a local origin (or one from the allow list), and without a
//! bearer token the `Host` header must be a loopback name, which stops DNS
//! rebinding.

use std::convert::Infallible;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
#[cfg(not(target_family = "wasm"))]
use axum::response::sse::KeepAlive;
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use futures_util::stream;
use serde_json::Value;
use tokio::sync::mpsc;

use crate::MCP_HTTP_PATH;
use crate::protocol::{
    Era, HEADER_MISMATCH, INVALID_PARAMS, INVALID_REQUEST, LEGACY_VERSIONS, METHOD_NOT_FOUND,
    MODERN_VERSION, PARSE_ERROR, RpcError, UNSUPPORTED_PROTOCOL_VERSION, request_meta_version,
    supported_versions,
};
use crate::server::{McpServer, Notifier};

/// The router that serves the MCP endpoint at [`MCP_HTTP_PATH`].
pub fn http_router(server: McpServer) -> Router {
    Router::new()
        .route(
            MCP_HTTP_PATH,
            post(handle_post)
                .get(method_not_allowed)
                .delete(method_not_allowed),
        )
        .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
        .with_state(server)
}

async fn method_not_allowed() -> Response {
    (
        StatusCode::METHOD_NOT_ALLOWED,
        [(header::ALLOW, "POST")],
        "The MCP endpoint accepts POST only. It keeps no sessions and no standalone event stream.",
    )
        .into_response()
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}

fn rejection(status: StatusCode, code: i64, message: impl Into<String>) -> Response {
    json_response(
        status,
        &RpcError::new(code, message).to_response(&Value::Null),
    )
}

fn is_loopback_host(host: &str) -> bool {
    // `host` may carry a port; IPv6 literals are in brackets.
    let name = if let Some(rest) = host.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        host.rsplit_once(':').map_or(host, |(name, port)| {
            if port.chars().all(|c| c.is_ascii_digit()) {
                name
            } else {
                host
            }
        })
    };
    let name = name.to_ascii_lowercase();
    name == "localhost"
        || name.ends_with(".localhost")
        || name == "::1"
        || name
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|address| address.is_loopback())
}

fn origin_allowed(origin: &str, allowed: &[String]) -> bool {
    if allowed
        .iter()
        .any(|entry| entry.trim_end_matches('/').eq_ignore_ascii_case(origin))
    {
        return true;
    }
    let Some((scheme, rest)) = origin.split_once("://") else {
        return false;
    };
    matches!(scheme, "http" | "https") && is_loopback_host(rest)
}

fn tokens_match(given: &str, expected: &str) -> bool {
    // Compare without an early exit so the time does not depend on the
    // position of the first wrong byte.
    let given = given.as_bytes();
    let expected = expected.as_bytes();
    let mut difference = given.len() ^ expected.len();
    for (index, byte) in expected.iter().enumerate() {
        difference |= (given.get(index).copied().unwrap_or(0) ^ byte) as usize;
    }
    difference == 0
}

/// Checks the origin, the host and the bearer token.
#[allow(clippy::result_large_err)]
fn authorize(server: &McpServer, headers: &HeaderMap) -> Result<(), Response> {
    let config = server.config();
    if let Some(origin) = headers.get(header::ORIGIN) {
        let origin = origin.to_str().unwrap_or("");
        if !origin_allowed(origin, &config.allowed_origins) {
            return Err(rejection(
                StatusCode::FORBIDDEN,
                INVALID_REQUEST,
                format!(
                    "Origin '{origin}' is not allowed. The MCP endpoint accepts local origins; \
                     add others with --mcp-allow-origin."
                ),
            ));
        }
    }
    match &config.bearer_token {
        Some(expected) => {
            let given = headers
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                .and_then(|value| {
                    value
                        .strip_prefix("Bearer ")
                        .or_else(|| value.strip_prefix("bearer "))
                })
                .unwrap_or("");
            if !tokens_match(given.trim(), expected) {
                let mut response = rejection(
                    StatusCode::UNAUTHORIZED,
                    INVALID_REQUEST,
                    "Missing or wrong bearer token. Send `Authorization: Bearer <token>`.",
                );
                response.headers_mut().insert(
                    header::WWW_AUTHENTICATE,
                    HeaderValue::from_static("Bearer realm=\"netweevil-mcp\""),
                );
                return Err(response);
            }
        }
        None => {
            // No token: only names of this machine are served, so a page
            // that rebinds its DNS name to 127.0.0.1 is refused.
            let host = headers
                .get(header::HOST)
                .and_then(|value| value.to_str().ok())
                .unwrap_or("");
            if !host.is_empty() && !is_loopback_host(host) {
                return Err(rejection(
                    StatusCode::FORBIDDEN,
                    INVALID_REQUEST,
                    format!(
                        "Host '{host}' is not a local name. Without a bearer token the MCP \
                         endpoint serves only localhost. Set a token with --mcp-token to use it \
                         from other machines."
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn header_text<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

/// Decodes the `=?base64?...?=` form that the specification uses for header
/// values outside plain ASCII.
fn decode_header_value(value: &str) -> String {
    let Some(encoded) = value
        .strip_prefix("=?base64?")
        .and_then(|rest| rest.strip_suffix("?="))
    else {
        return value.to_string();
    };
    let mut bits = 0u32;
    let mut count = 0;
    let mut bytes = Vec::new();
    for c in encoded.bytes() {
        let six = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        };
        bits = (bits << 6) | u32::from(six);
        count += 6;
        if count >= 8 {
            count -= 8;
            bytes.push((bits >> count) as u8);
            bits &= (1 << count) - 1;
        }
    }
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Checks the request metadata headers of a 2026-07-28 request against the
/// body. Earlier revisions have no such headers.
fn validate_modern_headers(headers: &HeaderMap, message: &Value) -> Result<(), RpcError> {
    let mismatch = |text: String| RpcError::new(HEADER_MISMATCH, text);
    let body_version = request_meta_version(message)
        .and_then(Value::as_str)
        .unwrap_or("");
    match header_text(headers, "mcp-protocol-version") {
        None => {
            return Err(mismatch(
                "Header mismatch: the MCP-Protocol-Version header is missing".to_string(),
            ));
        }
        Some(value) if value != body_version => {
            return Err(mismatch(format!(
                "Header mismatch: MCP-Protocol-Version header value '{value}' does not match \
                 body value '{body_version}'"
            )));
        }
        Some(_) => {}
    }
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    match header_text(headers, "mcp-method") {
        None => {
            return Err(mismatch(
                "Header mismatch: the Mcp-Method header is missing".to_string(),
            ));
        }
        Some(value) if value != method => {
            return Err(mismatch(format!(
                "Header mismatch: Mcp-Method header value '{value}' does not match body value \
                 '{method}'"
            )));
        }
        Some(_) => {}
    }
    let name = match method {
        "tools/call" | "prompts/get" => message["params"]["name"].as_str(),
        "resources/read" => message["params"]["uri"].as_str(),
        _ => None,
    };
    if let Some(name) = name {
        match header_text(headers, "mcp-name").map(decode_header_value) {
            None => {
                return Err(mismatch(
                    "Header mismatch: the Mcp-Name header is missing".to_string(),
                ));
            }
            Some(value) if value != name => {
                return Err(mismatch(format!(
                    "Header mismatch: Mcp-Name header value '{value}' does not match body value \
                     '{name}'"
                )));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

fn status_for(era: Era, error_code: Option<i64>) -> StatusCode {
    match (era, error_code) {
        (Era::Modern, Some(METHOD_NOT_FOUND)) => StatusCode::NOT_FOUND,
        (Era::Modern, Some(UNSUPPORTED_PROTOCOL_VERSION | HEADER_MISMATCH)) => {
            StatusCode::BAD_REQUEST
        }
        (_, Some(PARSE_ERROR | INVALID_REQUEST)) => StatusCode::BAD_REQUEST,
        _ => StatusCode::OK,
    }
}

/// Aborts the request task when the response stream is dropped, which is
/// how a client cancels over HTTP.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn handle_post(State(server): State<McpServer>, headers: HeaderMap, body: Bytes) -> Response {
    if let Err(response) = authorize(&server, &headers) {
        return response;
    }
    let content_type = header_text(&headers, "content-type").unwrap_or("");
    if !content_type
        .to_ascii_lowercase()
        .starts_with("application/json")
    {
        return rejection(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            INVALID_REQUEST,
            "Send the JSON-RPC message with Content-Type: application/json.",
        );
    }
    let message: Value = match serde_json::from_slice(&body) {
        Ok(message) => message,
        Err(error) => {
            return rejection(
                StatusCode::BAD_REQUEST,
                PARSE_ERROR,
                format!("Parse error: {error}"),
            );
        }
    };
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    let is_request = message.get("method").is_some() && message.get("id").is_some();
    if !message.is_array() && !is_request {
        // Notifications and client responses: accepted, nothing to send.
        return StatusCode::ACCEPTED.into_response();
    }

    let modern = request_meta_version(&message).and_then(Value::as_str) == Some(MODERN_VERSION);
    if modern {
        if let Err(error) = validate_modern_headers(&headers, &message) {
            return json_response(StatusCode::BAD_REQUEST, &error.to_response(&id));
        }
        let has_capabilities = message["params"]["_meta"]
            .get(crate::protocol::META_CLIENT_CAPABILITIES)
            .is_some_and(Value::is_object);
        if !has_capabilities {
            let error = RpcError::new(
                INVALID_PARAMS,
                format!(
                    "the request `_meta` needs `{}` (an object)",
                    crate::protocol::META_CLIENT_CAPABILITIES
                ),
            );
            return json_response(StatusCode::BAD_REQUEST, &error.to_response(&id));
        }
    } else if let Some(version) = header_text(&headers, "mcp-protocol-version")
        && version != MODERN_VERSION
        && !LEGACY_VERSIONS.contains(&version)
    {
        let error = RpcError::new(UNSUPPORTED_PROTOCOL_VERSION, "Unsupported protocol version")
            .with_data(serde_json::json!({
                "supported": supported_versions(),
                "requested": version,
            }));
        return json_response(StatusCode::BAD_REQUEST, &error.to_response(&id));
    }

    let wants_stream = message["params"]["_meta"].get("progressToken").is_some()
        && header_text(&headers, "accept")
            .is_some_and(|accept| accept.contains("text/event-stream"));
    if !wants_stream {
        let handled = server.handle(message, Notifier::none()).await;
        return match handled.response {
            Some(body) => json_response(status_for(handled.era, handled.error_code), &body),
            None => StatusCode::ACCEPTED.into_response(),
        };
    }

    // Progress notifications first, the response last, then the stream ends.
    let (tx, rx) = mpsc::unbounded_channel::<Value>();
    let notifier = Notifier::new(tx.clone());
    let task = tokio::spawn(async move {
        let handled = server.handle(message, notifier).await;
        if let Some(mut response) = handled.response {
            response["__final"] = Value::Bool(true);
            let _ = tx.send(response);
        }
    });
    let events = stream::unfold(
        (rx, AbortOnDrop(task), false),
        |(mut rx, guard, done)| async move {
            if done {
                return None;
            }
            let mut message = rx.recv().await?;
            let last = message
                .as_object_mut()
                .is_some_and(|object| object.remove("__final").is_some());
            let event = Event::default().event("message").data(message.to_string());
            Some((Ok::<_, Infallible>(event), (rx, guard, last)))
        },
    );
    // The keep-alive timer needs the tokio runtime of the native server.
    // The browser module has no connection to keep open.
    #[cfg(not(target_family = "wasm"))]
    let stream = Sse::new(events).keep_alive(KeepAlive::default());
    #[cfg(target_family = "wasm")]
    let stream = Sse::new(events);
    let mut response = stream.into_response();
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

#[cfg(test)]
mod tests {
    use super::{decode_header_value, is_loopback_host, origin_allowed, tokens_match};

    #[test]
    fn loopback_hosts() {
        for host in [
            "localhost",
            "localhost:8080",
            "127.0.0.1:8080",
            "[::1]:8080",
            "app.localhost",
        ] {
            assert!(is_loopback_host(host), "{host}");
        }
        for host in [
            "example.org",
            "192.168.1.5:8080",
            "localhost.evil.example",
            "evil.example:80",
        ] {
            assert!(!is_loopback_host(host), "{host}");
        }
    }

    #[test]
    fn origins() {
        assert!(origin_allowed("http://localhost:5173", &[]));
        assert!(origin_allowed("http://127.0.0.1:8080", &[]));
        assert!(!origin_allowed("https://evil.example", &[]));
        assert!(!origin_allowed("null", &[]));
        assert!(origin_allowed(
            "https://console.example.org",
            &["https://console.example.org/".to_string()]
        ));
    }

    #[test]
    fn tokens_and_encoded_headers() {
        assert!(tokens_match("secret", "secret"));
        assert!(!tokens_match("secret1", "secret"));
        assert!(!tokens_match("", "secret"));
        assert_eq!(decode_header_value("route"), "route");
        assert_eq!(decode_header_value("=?base64?bmV0d2Vldmls?="), "netweevil");
    }
}
