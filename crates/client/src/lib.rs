//! Client of a running NetWeevil API: JSON requests, the Arrow endpoints
//! (`POST /v1/arrow/*`) and the binary route stream
//! (`GET /v1/stream/routes`).

use std::fmt::Write as _;
use std::time::Duration;

use anyhow::{Context, Result};
use netweevil_columnar::{
    ARROW_STREAM_MIME, IpcEvent, MatrixTable, MatrixTableRequest, RecordBatch, RouteTableGeometry,
    SchemaRef, encode_ipc_stream, pairs_batch, pairs_schema, read_ipc_stream,
};
use netweevil_query::EngineMode;
use serde::Serialize;

mod stream;

pub use stream::{RouteStream, RouteStreamOptions};

/// A failed request. `status` is the HTTP status when the server answered.
#[derive(Debug, Clone)]
pub struct ClientError {
    pub status: Option<u16>,
    pub message: String,
    /// Analysis diagnostics of the error body, `null` when there are none.
    pub diagnostics: serde_json::Value,
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ClientError {}

impl ClientError {
    fn transport(error: impl std::fmt::Display) -> Self {
        Self {
            status: None,
            message: error.to_string(),
            diagnostics: serde_json::Value::Null,
        }
    }

    /// The error of a non-2xx answer; the API sends `{error, diagnostics}`.
    pub(crate) fn from_body(status: u16, body: &[u8]) -> Self {
        let parsed = serde_json::from_slice::<serde_json::Value>(body).ok();
        let message = parsed
            .as_ref()
            .and_then(|value| value.get("error"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| {
                let text = String::from_utf8_lossy(body);
                if text.trim().is_empty() {
                    format!("HTTP {status}")
                } else {
                    text.trim().to_string()
                }
            });
        Self {
            status: Some(status),
            message,
            diagnostics: parsed
                .and_then(|mut value| value.get_mut("diagnostics").map(serde_json::Value::take))
                .unwrap_or_default(),
        }
    }
}

impl From<anyhow::Error> for ClientError {
    fn from(error: anyhow::Error) -> Self {
        Self::transport(format!("{error:#}"))
    }
}

/// The answer of [`Client::request`], whatever its status.
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

/// A whole table: its schema and record batches.
pub type Table = (SchemaRef, Vec<RecordBatch>);

#[derive(Serialize)]
struct Envelope<'a, T> {
    #[serde(skip_serializing_if = "Option::is_none")]
    profile_id: Option<&'a str>,
    request: &'a T,
}

/// Percent-encodes a query value.
pub(crate) fn query_value(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

pub(crate) fn engine_mode_name(mode: EngineMode) -> Result<String> {
    Ok(serde_json::to_value(mode)?
        .as_str()
        .context("engine mode has no name")?
        .to_string())
}

/// A connection pool to one API server. Cheap to clone and share.
#[derive(Debug, Clone)]
pub struct Client {
    base: String,
    agent: ureq::Agent,
}

impl Client {
    /// `url` is the server's base, for example `http://127.0.0.1:8080`.
    /// Without a timeout a request waits as long as the analysis takes.
    pub fn new(url: &str, timeout: Option<Duration>) -> Result<Self> {
        anyhow::ensure!(
            url.starts_with("http://") || url.starts_with("https://"),
            "the server URL must start with http:// or https://"
        );
        let config = ureq::Agent::config_builder()
            .timeout_global(timeout)
            .user_agent(concat!("netweevil-client/", env!("CARGO_PKG_VERSION")))
            .http_status_as_error(false)
            .build();
        Ok(Self {
            base: url.trim_end_matches('/').to_string(),
            agent: config.into(),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base
    }

    fn send(
        &self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<ureq::http::Response<ureq::Body>, ClientError> {
        let url = format!("{}{path}", self.base);
        let response = match method.to_ascii_uppercase().as_str() {
            "GET" => self.agent.get(&url).call(),
            "DELETE" => self.agent.delete(&url).call(),
            method @ ("POST" | "PUT" | "PATCH") => {
                let mut request = match method {
                    "POST" => self.agent.post(&url),
                    "PUT" => self.agent.put(&url),
                    _ => self.agent.patch(&url),
                };
                if let Some(content_type) = content_type {
                    request = request.header("content-type", content_type);
                }
                request.send(body)
            }
            other => {
                return Err(ClientError::transport(format!(
                    "unsupported HTTP method {other}"
                )));
            }
        };
        response.map_err(ClientError::transport)
    }

    /// One HTTP request. Any status is an `Ok` reply.
    pub fn request(
        &self,
        method: &str,
        path: &str,
        content_type: Option<&str>,
        body: &[u8],
    ) -> Result<Reply, ClientError> {
        let mut response = self.send(method, path, content_type, body)?;
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        let mut body = Vec::new();
        std::io::Read::read_to_end(&mut response.body_mut().as_reader(), &mut body)
            .map_err(ClientError::transport)?;
        Ok(Reply {
            status,
            content_type,
            body,
        })
    }

    /// Sends a request and reads the Arrow IPC stream of the answer step by
    /// step. `on_event` returns `false` to stop; the connection is then
    /// closed, which cancels the rest of the computation on the server.
    fn arrow_stream(
        &self,
        path: &str,
        content_type: &str,
        body: &[u8],
        on_event: impl FnMut(IpcEvent<'_>) -> Result<bool>,
    ) -> Result<(), ClientError> {
        let mut response = self.send("POST", path, Some(content_type), body)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let mut body = Vec::new();
            let _ = std::io::Read::read_to_end(&mut response.body_mut().as_reader(), &mut body);
            return Err(ClientError::from_body(status, &body));
        }
        let reader = std::io::BufReader::with_capacity(1 << 20, response.into_body().into_reader());
        read_ipc_stream(reader, on_event)?;
        Ok(())
    }

    /// `POST /v1/arrow/matrix`. `on_progress(rows_done, rows)` runs after
    /// every block and returns `false` to cancel.
    pub fn matrix(
        &self,
        profile_id: Option<&str>,
        request: &MatrixTableRequest,
        block_cells: Option<usize>,
        mut on_progress: impl FnMut(usize, usize) -> bool,
    ) -> Result<MatrixTable, ClientError> {
        let body = serde_json::to_vec(&Envelope {
            profile_id,
            request,
        })
        .map_err(ClientError::transport)?;
        let path = match block_cells {
            Some(block_cells) => format!("/v1/arrow/matrix?block_size={block_cells}"),
            None => "/v1/arrow/matrix".to_string(),
        };
        let mut table = None;
        let mut rows_done = 0;
        let mut cancelled = false;
        self.arrow_stream(&path, "application/json", &body, |event| match event {
            IpcEvent::Schema(schema) => {
                table = Some(MatrixTable::for_schema(schema)?);
                Ok(true)
            }
            IpcEvent::Batch(batch) => {
                let table = table.as_mut().context("matrix stream has no schema")?;
                table.set_batch(&batch)?;
                rows_done += batch.num_rows();
                cancelled = !on_progress(rows_done, table.rows);
                Ok(!cancelled)
            }
        })?;
        if cancelled {
            return Err(ClientError::transport("cancelled"));
        }
        let table = table.context("matrix stream has no schema")?;
        if rows_done != table.rows {
            return Err(ClientError::transport(format!(
                "matrix stream ended after {rows_done} of {} rows",
                table.rows
            )));
        }
        Ok(table)
    }

    /// `POST /v1/arrow/routes` with the pairs sent as an Arrow table.
    /// `on_progress(pairs_done, pairs)` returns `false` to cancel.
    pub fn routes(
        &self,
        profile_id: Option<&str>,
        engine_mode: EngineMode,
        pairs: &[[f64; 4]],
        snap_max_distance_m: f64,
        geometry: RouteTableGeometry,
        block_pairs: Option<usize>,
        mut on_progress: impl FnMut(usize, usize) -> bool,
    ) -> Result<Table, ClientError> {
        let body = encode_ipc_stream(&pairs_schema(), &[pairs_batch(pairs)?])?;
        let mut path = format!(
            "/v1/arrow/routes?snap_max_distance_m={snap_max_distance_m}&engine_mode={}&geometry={}",
            engine_mode_name(engine_mode)?,
            serde_json::to_value(geometry)
                .ok()
                .and_then(|value| value.as_str().map(str::to_string))
                .unwrap_or_default(),
        );
        if let Some(profile_id) = profile_id {
            let _ = write!(path, "&profile_id={}", query_value(profile_id));
        }
        if let Some(block_pairs) = block_pairs {
            let _ = write!(path, "&block_size={block_pairs}");
        }
        let mut schema = None;
        let mut batches = Vec::new();
        let mut done = 0;
        let mut cancelled = false;
        self.arrow_stream(&path, ARROW_STREAM_MIME, &body, |event| match event {
            IpcEvent::Schema(stream_schema) => {
                schema = Some(stream_schema.clone());
                Ok(true)
            }
            IpcEvent::Batch(batch) => {
                done += batch.num_rows();
                batches.push(batch);
                cancelled = !on_progress(done, pairs.len());
                Ok(!cancelled)
            }
        })?;
        if cancelled {
            return Err(ClientError::transport("cancelled"));
        }
        if done != pairs.len() {
            return Err(ClientError::transport(format!(
                "route stream ended after {done} of {} pairs",
                pairs.len()
            )));
        }
        Ok((schema.context("route stream has no schema")?, batches))
    }

    /// A table endpoint that takes a JSON body: `/v1/arrow/od`,
    /// `/v1/arrow/service-area`, `/v1/arrow/accessibility`, `/v1/arrow/snap`.
    pub fn table(&self, path: &str, body: &[u8]) -> Result<Table, ClientError> {
        let mut schema = None;
        let mut batches = Vec::new();
        self.arrow_stream(path, "application/json", body, |event| {
            match event {
                IpcEvent::Schema(stream_schema) => schema = Some(stream_schema.clone()),
                IpcEvent::Batch(batch) => batches.push(batch),
            }
            Ok(true)
        })?;
        Ok((schema.context("table stream has no schema")?, batches))
    }

    /// Opens a binary route stream on this server.
    pub fn route_stream(&self, options: &RouteStreamOptions) -> Result<RouteStream, ClientError> {
        RouteStream::connect(&self.base, options)
    }
}
