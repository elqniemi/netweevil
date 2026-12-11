//! The API without a listener: a loaded workspace that answers requests in
//! this process. The Python bindings are built on it.
//!
//! [`Service::request`] passes a request through the same router as the
//! HTTP server, so every endpoint is available with the same semantics.
//! The table functions skip HTTP and encoding altogether and hand back
//! record batches, or plans that compute them block by block.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use axum::Router;
use axum::body::Body;
use axum::http::{Request, header};
use netweevil_columnar::{
    MatrixPlan, MatrixTableRequest, RecordBatch, RouteTableGeometry, RoutesPlan, SchemaRef,
};
use netweevil_persist::{WorkspaceConfig, WorkspacePaths, read_workspace_config};
use netweevil_query::{BarebonesBatchRequest, EngineMode, PreparedRoutingEngine};
use tower::ServiceExt;

use crate::arrow::{self, parse_json};
use crate::error::ApiError;
use crate::state::{ApiState, Workspace, load_service_runtime, resolve_profile};

/// What to load when a [`Service`] opens.
#[derive(Debug, Clone, Default)]
pub struct ServiceOptions {
    /// Directory that holds `.netweevil/`.
    pub root: PathBuf,
    /// Dataset to load. Without one, the selection saved in
    /// `.netweevil/workspace.json` is used when `use_saved_selection` is
    /// set; otherwise the service starts in setup mode.
    pub dataset_id: Option<String>,
    pub default_profile: Option<PathBuf>,
    pub profiles: Vec<PathBuf>,
    pub transit_feeds: Vec<String>,
    pub traffic: Option<String>,
    pub use_saved_selection: bool,
}

/// A failed request: the HTTP status the API would answer with, the message
/// and the analysis diagnostics as JSON.
#[derive(Debug, Clone)]
pub struct ServiceError {
    pub status: u16,
    pub message: String,
    pub diagnostics: serde_json::Value,
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.message)
    }
}

impl std::error::Error for ServiceError {}

impl From<ApiError> for ServiceError {
    fn from(error: ApiError) -> Self {
        let (status, message, diagnostics) = error.into_parts();
        Self {
            status: status.as_u16(),
            message,
            diagnostics: serde_json::to_value(diagnostics).unwrap_or_default(),
        }
    }
}

fn execution_error(error: anyhow::Error) -> ServiceError {
    ApiError::from_execution_error(error).into()
}

/// The answer of [`Service::request`].
#[derive(Debug, Clone)]
pub struct Reply {
    pub status: u16,
    pub content_type: Option<String>,
    pub body: Vec<u8>,
}

/// A whole table: its schema and record batches.
pub type Table = (SchemaRef, Vec<RecordBatch>);

/// A workspace loaded into this process.
pub struct Service {
    state: ApiState,
    router: Router,
    runtime: Option<tokio::runtime::Runtime>,
}

impl Service {
    /// Opens the workspace under `options.root` and loads the selected
    /// dataset, profiles and feeds. Profiles that were not compiled for the
    /// dataset are compiled and cached, as `api serve` does. The saved
    /// selection of the workspace is not changed.
    pub fn open(options: &ServiceOptions) -> Result<Self> {
        let paths = WorkspacePaths::discover(&options.root)?;
        let selection = match (&options.dataset_id, &options.default_profile) {
            (Some(dataset_id), Some(default_profile)) => Some(WorkspaceConfig {
                dataset_id: dataset_id.clone(),
                default_profile: default_profile.display().to_string(),
                profiles: options
                    .profiles
                    .iter()
                    .map(|path| path.display().to_string())
                    .collect(),
                transit_feeds: options.transit_feeds.clone(),
                traffic: options.traffic.clone(),
                updated_at: None,
            }),
            (None, None) if options.use_saved_selection => {
                read_workspace_config(&paths).context("reading .netweevil/workspace.json")?
            }
            (None, None) => None,
            _ => anyhow::bail!("a dataset and a default profile must be given together"),
        };
        // Profile paths are written relative to the workspace root; a
        // process that embeds the service may run in any directory.
        let selection = selection.map(|mut selection| {
            let anchor = |path: &mut String| {
                let relative = std::path::Path::new(path.as_str());
                if relative.is_relative() && !relative.exists() {
                    let anchored = options.root.join(relative);
                    if anchored.exists() {
                        *path = anchored.display().to_string();
                    }
                }
            };
            anchor(&mut selection.default_profile);
            selection.profiles.iter_mut().for_each(anchor);
            selection
        });
        let runtime = selection
            .as_ref()
            .map(|selection| load_service_runtime(&paths, selection, None, |_| {}))
            .transpose()?;
        let state = ApiState::new(Arc::new(Workspace::new(paths, runtime)));
        let router = crate::router(state.clone(), None);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("netweevil-embed")
            .enable_all()
            .build()
            .context("starting the embedded runtime")?;
        Ok(Self {
            state,
            router,
            runtime: Some(runtime),
        })
    }

    #[cfg(test)]
    pub(crate) fn for_state(state: ApiState) -> Self {
        Self {
            router: crate::router(state.clone(), None),
            state,
            runtime: Some(
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .enable_all()
                    .build()
                    .unwrap(),
            ),
        }
    }

    fn runtime(&self) -> &tokio::runtime::Runtime {
        self.runtime.as_ref().expect("runtime lives until drop")
    }

    /// Whether a dataset is loaded.
    pub fn is_ready(&self) -> bool {
        self.state.workspace.runtime().is_some()
    }

    pub fn dataset_id(&self) -> Option<String> {
        self.state
            .workspace
            .runtime()
            .map(|runtime| runtime.dataset_manifest.dataset_id.0.clone())
    }

    pub fn default_profile_id(&self) -> Option<String> {
        self.state
            .workspace
            .runtime()
            .map(|runtime| runtime.default_profile_id.clone())
    }

    pub fn profile_ids(&self) -> Vec<String> {
        self.state
            .workspace
            .runtime()
            .map(|runtime| runtime.profiles.keys().cloned().collect())
            .unwrap_or_default()
    }

    /// The prepared engine of a loaded profile (the default profile without
    /// an id) and its profile id. The engine is shared and thread-safe.
    pub fn engine(
        &self,
        profile_id: Option<&str>,
    ) -> Result<(Arc<PreparedRoutingEngine>, String), ServiceError> {
        let runtime = self.state.runtime()?;
        let profile = resolve_profile(&runtime, profile_id)?;
        Ok((
            Arc::clone(&profile.engine),
            profile.document.profile.id.clone(),
        ))
    }

    /// The engine of a loaded profile on the network of a scenario:
    /// `scenario` is a reference to a stored one, or the document.
    pub fn engine_on_scenario(
        &self,
        scenario: &serde_json::Value,
        profile_id: &str,
    ) -> Result<crate::EngineOnScenario, ServiceError> {
        let made = crate::planner::engine_on(&self.state, scenario, profile_id);
        Ok(self.runtime().block_on(made)?)
    }

    /// Answers one API request through the router, without a socket.
    /// `uri` is the path and query, for example `/v1/route?format=geojson`.
    pub fn request(
        &self,
        method: &str,
        uri: &str,
        content_type: Option<&str>,
        body: Vec<u8>,
    ) -> Result<Reply> {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(content_type) = content_type {
            request = request.header(header::CONTENT_TYPE, content_type);
        }
        let request = request
            .body(Body::from(body))
            .context("building the request")?;
        let router = self.router.clone();
        self.runtime().block_on(async move {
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
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .context("reading the response body")?
                .to_vec();
            Ok(Reply {
                status,
                content_type,
                body,
            })
        })
    }

    /// The matrix of `POST /v1/arrow/matrix`, to be computed block by
    /// block, with its dense and long schemas.
    pub fn matrix(
        &self,
        profile_id: Option<&str>,
        request: MatrixTableRequest,
        block_cells: Option<usize>,
    ) -> Result<(MatrixPlan, SchemaRef, SchemaRef), ServiceError> {
        Ok(arrow::prepare_matrix(
            &self.state,
            profile_id,
            request,
            block_cells,
        )?)
    }

    /// The route batch of `POST /v1/arrow/routes`, to be routed block by
    /// block.
    pub fn routes(
        &self,
        profile_id: Option<&str>,
        engine_mode: EngineMode,
        request: BarebonesBatchRequest,
        geometry: RouteTableGeometry,
        block_pairs: Option<usize>,
    ) -> Result<(RoutesPlan, SchemaRef), ServiceError> {
        Ok(arrow::prepare_routes(
            &self.state,
            profile_id,
            engine_mode,
            request,
            geometry,
            block_pairs,
        )?)
    }

    /// `POST /v1/arrow/od` for the JSON request body `body`.
    pub fn od_table(&self, body: &[u8]) -> Result<Table, ServiceError> {
        arrow::prepare_od(&self.state, parse_json(body)?)?().map_err(execution_error)
    }

    /// `POST /v1/arrow/service-area` for the JSON request body `body`.
    pub fn service_area_table(&self, body: &[u8]) -> Result<Table, ServiceError> {
        arrow::prepare_service_area(&self.state, parse_json(body)?)?().map_err(execution_error)
    }

    /// `POST /v1/arrow/accessibility` for the JSON request body `body`.
    pub fn accessibility_table(&self, body: &[u8]) -> Result<Table, ServiceError> {
        arrow::prepare_accessibility(&self.state, parse_json(body)?)?().map_err(execution_error)
    }

    /// `POST /v1/arrow/snap` for the JSON request body `body`.
    pub fn snap_table(&self, body: &[u8]) -> Result<Table, ServiceError> {
        arrow::prepare_snap(&self.state, parse_json(body)?)?().map_err(execution_error)
    }
}

impl Drop for Service {
    fn drop(&mut self) {
        // Background jobs (imports, simulations) must not block the caller.
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

/// Maps an execution error of a plan to the error the API would answer.
pub fn plan_error(error: anyhow::Error) -> ServiceError {
    execution_error(error)
}
