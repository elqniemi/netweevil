//! Calls the API router without a socket. The browser build runs the whole
//! API inside a WebAssembly module this way; native code and tests can use
//! it to drive the same handlers the HTTP server exposes.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use netweevil_ingest::ElevationSampler;
use netweevil_persist::WorkspacePaths;
use tower::ServiceExt;

use crate::state::{ApiState, Workspace};

/// One progress report of a workspace job (import, activation, build).
#[derive(Debug, Clone)]
pub struct JobProgress<'a> {
    pub job_id: &'a str,
    pub stage: &'a str,
    pub message: &'a str,
    pub percent: Option<f64>,
}

static JOB_PROGRESS_HOOK: OnceLock<fn(&JobProgress<'_>)> = OnceLock::new();

/// Registers a function that receives every job progress report as it is
/// made. A host that runs jobs in place (one thread) cannot poll
/// `/v1/workspace/jobs` while a job runs, so it listens here instead. The
/// first registration wins.
///
/// An analysis request with an `X-NetWeevil-Progress` header reports here
/// too, as a job whose id is the token of the header.
pub fn set_job_progress_hook(hook: fn(&JobProgress<'_>)) {
    let _ = JOB_PROGRESS_HOOK.set(hook);
}

/// Whether a host listens to progress reports.
pub(crate) fn has_job_progress_hook() -> bool {
    JOB_PROGRESS_HOOK.get().is_some()
}

pub(crate) fn report_job_progress(progress: &JobProgress<'_>) {
    if let Some(hook) = JOB_PROGRESS_HOOK.get() {
        hook(progress);
    }
}

/// The response of one in-process call.
#[derive(Debug, Clone)]
pub struct InProcessResponse {
    pub status: u16,
    pub content_type: Option<String>,
    /// `x-netweevil-*` response headers, lower-case names.
    pub hints: Vec<(String, String)>,
    pub body: Vec<u8>,
}

/// The stored heights of the loaded dataset.
pub struct LoadedHeights {
    pub dataset_id: String,
    /// Latitude of a place in the network, for the ground size of a cell.
    pub lat: f64,
    pub sampler: Option<Arc<ElevationSampler>>,
}

/// The API router over one workspace, driven by direct calls.
pub struct InProcessApi {
    router: Router,
    runtime: tokio::runtime::Runtime,
    workspace: Arc<Workspace>,
}

impl InProcessApi {
    /// Opens the workspace in setup mode: no dataset is loaded until a
    /// caller posts to `/v1/workspace/activate`.
    pub fn open(paths: WorkspacePaths) -> Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .context("creating the in-process API runtime")?;
        let workspace = Arc::new(Workspace::new(paths, None));
        let state = ApiState::new(Arc::clone(&workspace));
        Ok(Self {
            router: crate::router(state.clone(), None)
                .merge(crate::simulation_session::router(state)),
            runtime,
            workspace,
        })
    }

    /// The stored heights of the loaded dataset, for hosts that draw them.
    /// `None` when no dataset is loaded; the sampler is `None` when the
    /// dataset was imported without a height file.
    pub fn loaded_heights(&self) -> Result<Option<LoadedHeights>> {
        let Some(runtime) = self.workspace.runtime() else {
            return Ok(None);
        };
        let nodes = &runtime.topology.nodes;
        Ok(Some(LoadedHeights {
            dataset_id: runtime.dataset_manifest.dataset_id.0.clone(),
            lat: nodes.get(nodes.len() / 2).map_or(0.0, |node| node.lat()),
            sampler: runtime.elevation_sampler().map_err(anyhow::Error::msg)?,
        }))
    }

    /// Turns on live data of the loaded feeds, for a host that makes the
    /// requests itself (the browser app). `interval` is the time between two
    /// requests to one source; at least 30 seconds. False when it was on.
    pub fn start_live_data(&self, interval: std::time::Duration) -> bool {
        crate::transit_feeds::enable_live_data(&self.workspace, interval).is_some()
    }

    /// Whether live data is on.
    pub fn live_data_on(&self) -> bool {
        self.workspace.transit.live_interval().is_some()
    }

    /// The sources to get now, as feed id and number. Each is given once,
    /// until [`Self::poll_live_source`] or [`Self::release_live_source`].
    /// Empty while live data is off.
    pub fn due_live_sources(&self) -> Vec<(String, usize)> {
        let transit = &self.workspace.transit;
        if transit.live_interval().is_none() {
            return Vec::new();
        }
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        transit.live_data().due(now)
    }

    /// Asks a source for data with the transport of the source; a host
    /// relays the answer first. Failures are in `GET /v1/transit-realtime`.
    pub fn poll_live_source(&self, feed_id: &str, index: usize) {
        if let Some(interval) = self.workspace.transit.live_interval() {
            crate::transit_feeds::poll(&self.workspace, feed_id, index, interval);
        }
    }

    pub fn release_live_source(&self, feed_id: &str, index: usize) {
        self.workspace.transit.live_data().release(feed_id, index);
    }

    /// A source of a loaded feed and the validators of its last answer.
    pub fn live_source(
        &self,
        feed_id: &str,
        index: usize,
    ) -> Option<(
        std::sync::Arc<dyn netweevil_transit_network::realtime::RealtimeSource>,
        netweevil_transit_network::realtime::Conditional,
    )> {
        self.workspace.transit.live_data().source(feed_id, index)
    }

    /// Runs one request to completion. `path_and_query` is what follows the
    /// host in a URL, such as `/v1/route?format=geojson`.
    ///
    /// Two requests exist only here, for a host that has to interrupt a
    /// simulation and has no second thread to do it from:
    /// `POST /in-process/simulation` takes the body of `POST /v1/simulation`
    /// and starts the simulation without running it, and
    /// `POST /in-process/simulation/{simulation_id}/advance` runs one slice
    /// (`wall_ms`, `sim_s`) and returns the status with the new frames.
    pub fn call(
        &self,
        method: &str,
        path_and_query: &str,
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> Result<InProcessResponse> {
        let mut request = Request::builder().method(method).uri(path_and_query);
        if let Some(content_type) = content_type {
            request = request.header(header::CONTENT_TYPE, content_type);
        }
        // A host that listens to progress reports gets those of analyses
        // too: the call names a progress token of its own.
        if method.eq_ignore_ascii_case("POST") && has_job_progress_hook() {
            static CALLS: AtomicU64 = AtomicU64::new(0);
            let call = CALLS.fetch_add(1, Ordering::Relaxed);
            request = request.header(
                crate::progress::PROGRESS_HEADER,
                format!("in-process-{call}"),
            );
        }
        let request = request
            .body(Body::from(body))
            .context("building the request")?;
        let router = self.router.clone();
        self.runtime.block_on(async move {
            let response = router
                .oneshot(request)
                .await
                .unwrap_or_else(|never| match never {});
            let status = response.status().as_u16();
            let content_type = response
                .headers()
                .get(header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string);
            let hints = response
                .headers()
                .iter()
                .filter(|(name, _)| name.as_str().starts_with("x-netweevil-"))
                .filter_map(|(name, value)| {
                    Some((name.as_str().to_string(), value.to_str().ok()?.to_string()))
                })
                .collect();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .context("reading the response body")?;
            Ok(InProcessResponse {
                status,
                content_type,
                hints,
                body: body.to_vec(),
            })
        })
    }
}
