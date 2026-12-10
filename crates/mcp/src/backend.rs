//! In-process calls to the REST router of `netweevil-api`.

use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use serde_json::Value;
use tower::ServiceExt;

/// One reply of the REST router.
pub(crate) struct ApiReply {
    pub(crate) status: u16,
    pub(crate) content_type: String,
    pub(crate) bytes: Vec<u8>,
}

impl ApiReply {
    pub(crate) fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The body as JSON, or as a JSON string when it is not JSON.
    pub(crate) fn json(&self) -> Value {
        serde_json::from_slice(&self.bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&self.bytes).into_owned()))
    }
}

#[derive(Clone)]
pub(crate) struct Backend {
    router: Router,
}

impl Backend {
    pub(crate) fn new(router: Router) -> Self {
        Self { router }
    }

    /// Sends one request through the router. `path` can have a query string.
    pub(crate) async fn call(&self, method: &str, path: &str, body: Option<&Value>) -> ApiReply {
        let mut builder = Request::builder().method(method).uri(path);
        let body = match body {
            Some(body) => {
                builder = builder.header(header::CONTENT_TYPE, "application/json");
                Body::from(serde_json::to_vec(body).unwrap_or_default())
            }
            None => Body::empty(),
        };
        let request = match builder.body(body) {
            Ok(request) => request,
            Err(error) => {
                return ApiReply {
                    status: 400,
                    content_type: "text/plain".to_string(),
                    bytes: format!("invalid request path '{path}': {error}").into_bytes(),
                };
            }
        };
        let response = match self.router.clone().oneshot(request).await {
            Ok(response) => response,
            Err(never) => match never {},
        };
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_string();
        let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .map(|bytes| bytes.to_vec())
            .unwrap_or_default();
        ApiReply {
            status,
            content_type,
            bytes,
        }
    }

    /// Whether the router has a route for `POST path`.
    pub(crate) async fn has_post_route(&self, path: &str) -> bool {
        let reply = self.call("POST", path, None).await;
        !matches!(reply.status, 404 | 405)
    }
}
