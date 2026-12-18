//! Progress of analysis requests that ask for it.
//!
//! A client names a token in the `X-NetWeevil-Progress` header of a request,
//! reads `GET /v1/progress/{token}` while the request runs, and can stop it
//! with `DELETE /v1/progress/{token}`. The request then runs with a
//! [`Progress`] of its own: [`tracked`] makes it the progress of the task, and
//! [`in_scope`] carries it to the thread that executes the analysis, where
//! the engine finds it (see `netweevil_core::progress`).
//!
//! A request without the header runs as before and costs one header lookup.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::Json;
use axum::body::{Body, Bytes, HttpBody};
use axum::extract::{Path as AxumPath, Request, State};
use axum::http::HeaderMap;
use axum::http::header::CONTENT_LENGTH;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use futures_util::Stream;
use netweevil_core::progress::{Cancelled, Progress, ProgressSnapshot};
use serde::Serialize;

use crate::error::ApiError;
use crate::state::{ApiState, Workspace};

/// The request header with the progress token.
pub(crate) const PROGRESS_HEADER: &str = "x-netweevil-progress";

/// How long the record of a request stays readable after the request ended.
const KEEP_AFTER_END: Duration = Duration::from_secs(60);

/// Shortest time between two reports to the host of an in-process API.
const HOST_REPORT_INTERVAL: Duration = Duration::from_millis(100);

tokio::task_local! {
    /// The progress of the request that the task serves.
    static REQUEST_PROGRESS: Arc<Progress>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProgressState {
    Running,
    Done,
    Failed,
    Cancelled,
}

/// The body of `GET` and `DELETE /v1/progress/{token}`.
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ProgressResponse {
    id: String,
    state: ProgressState,
    /// The loop that counts, such as "matrix rows". Empty before the first.
    stage: String,
    done: u64,
    /// 0 when the stage cannot tell.
    total: u64,
    /// `null` without a total.
    percent: Option<f64>,
    elapsed_s: f64,
    cancel_requested: bool,
}

struct Record {
    progress: Arc<Progress>,
    /// The outcome and the moment of the end; `None` while the request runs.
    ended: Option<(ProgressState, Duration, Instant)>,
}

impl Record {
    fn response(&self, token: &str) -> ProgressResponse {
        let snapshot = self.progress.snapshot();
        let (state, elapsed) = match self.ended {
            Some((state, elapsed, _)) => (state, elapsed),
            None => (ProgressState::Running, snapshot.elapsed),
        };
        ProgressResponse {
            id: token.to_string(),
            state,
            percent: percent(&snapshot),
            stage: snapshot.stage,
            done: snapshot.done,
            total: snapshot.total,
            elapsed_s: (elapsed.as_secs_f64() * 1000.0).round() / 1000.0,
            cancel_requested: snapshot.cancelled,
        }
    }
}

/// The complete share of the stage in percent, to one decimal.
fn percent(snapshot: &ProgressSnapshot) -> Option<f64> {
    snapshot
        .fraction()
        .map(|fraction| (fraction * 1000.0).round() / 10.0)
}

/// The requests that named a progress token, by token.
#[derive(Default)]
pub(crate) struct ProgressRegistry {
    records: Mutex<HashMap<String, Record>>,
}

impl ProgressRegistry {
    fn records(&self) -> std::sync::MutexGuard<'_, HashMap<String, Record>> {
        let mut records = self.records.lock().unwrap_or_else(|e| e.into_inner());
        records.retain(|_, record| {
            record
                .ended
                .is_none_or(|(_, _, at)| at.elapsed() < KEEP_AFTER_END)
        });
        records
    }

    /// Starts the record of a request. A token of a request that still runs
    /// is refused; one of an ended request starts over.
    fn begin(&self, token: &str) -> Result<Arc<Progress>, ApiError> {
        let mut records = self.records();
        if records
            .get(token)
            .is_some_and(|record| record.ended.is_none())
        {
            return Err(ApiError::conflict(format!(
                "progress token '{token}' belongs to a request that still runs"
            )));
        }
        let progress = new_progress(token);
        records.insert(
            token.to_string(),
            Record {
                progress: Arc::clone(&progress),
                ended: None,
            },
        );
        Ok(progress)
    }

    fn end(&self, token: &str, state: ProgressState) {
        if let Some(record) = self.records().get_mut(token)
            && record.ended.is_none()
        {
            let elapsed = record.progress.snapshot().elapsed;
            record.ended = Some((state, elapsed, Instant::now()));
        }
    }

    pub(crate) fn get(&self, token: &str) -> Option<ProgressResponse> {
        self.records()
            .get(token)
            .map(|record| record.response(token))
    }

    /// Asks the request of `token` to stop. `None` for an unknown token.
    pub(crate) fn cancel(&self, token: &str) -> Option<ProgressResponse> {
        let records = self.records();
        let record = records.get(token)?;
        if record.ended.is_none() {
            record.progress.cancel();
        }
        Some(record.response(token))
    }
}

/// A host that runs the API in place (one thread) cannot poll while an
/// analysis runs. With a job progress hook registered it gets the progress
/// of a request as reports of a job whose id is the token.
fn new_progress(token: &str) -> Arc<Progress> {
    if !crate::in_process::has_job_progress_hook() {
        return Progress::new();
    }
    let token = token.to_string();
    Progress::with_observer(
        HOST_REPORT_INTERVAL,
        Box::new(move |snapshot| {
            let message = host_message(snapshot);
            crate::in_process::report_job_progress(&crate::in_process::JobProgress {
                job_id: &token,
                stage: &snapshot.stage,
                message: &message,
                percent: percent(snapshot),
            });
        }),
    )
}

/// The sentence of a report to the host: the stage and its count.
fn host_message(snapshot: &ProgressSnapshot) -> String {
    match (snapshot.total, snapshot.done) {
        (0, 0) => snapshot.stage.clone(),
        (0, done) => format!("{}: {done}", snapshot.stage),
        (total, done) => format!("{}: {} of {total}", snapshot.stage, done.min(total)),
    }
}

/// 8 to 64 characters of `[A-Za-z0-9_-]`.
fn valid_token(token: &str) -> bool {
    (8..=64).contains(&token.len())
        && token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

/// The progress token of a request; `None` without the header.
pub(crate) fn token_of(headers: &HeaderMap) -> Result<Option<String>, ApiError> {
    let Some(value) = headers.get(PROGRESS_HEADER) else {
        return Ok(None);
    };
    match value.to_str() {
        Ok(token) if valid_token(token) => Ok(Some(token.to_string())),
        _ => Err(ApiError::bad_request(
            "the X-NetWeevil-Progress header takes 8 to 64 characters of A-Z, a-z, 0-9, '_' and '-'",
        )),
    }
}

/// Ends the record of a request, as cancelled when the request is dropped
/// before it answered (the client went away). The analysis is then asked to
/// stop as well, so that it does not run on for nobody.
struct Running {
    workspace: Arc<Workspace>,
    token: String,
    progress: Arc<Progress>,
    ended: bool,
}

impl Running {
    fn end(&mut self, state: ProgressState) {
        self.ended = true;
        self.workspace.progress.end(&self.token, state);
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        if !self.ended {
            self.progress.cancel();
            self.workspace
                .progress
                .end(&self.token, ProgressState::Cancelled);
        }
    }
}

/// Runs `work`, the rest of a request, under a progress token.
pub(crate) async fn tracked(
    workspace: &Arc<Workspace>,
    token: String,
    work: impl Future<Output = Response>,
) -> Response {
    let progress = match workspace.progress.begin(&token) {
        Ok(progress) => progress,
        Err(error) => return error.into_response(),
    };
    let mut running = Running {
        workspace: Arc::clone(workspace),
        token,
        progress: Arc::clone(&progress),
        ended: false,
    };
    let response = REQUEST_PROGRESS.scope(Arc::clone(&progress), work).await;
    if response.status().is_success() {
        // An answer of a known length is computed. Its body can still be a
        // stream of parts, and the server stops reading such a stream at the
        // declared length, before the stream says that it ended.
        if response.body().size_hint().exact().is_some()
            || response.headers().contains_key(CONTENT_LENGTH)
        {
            running.end(ProgressState::Done);
            return response;
        }
        // A streamed answer is still being computed: the record ends with
        // the stream.
        let (parts, body) = response.into_parts();
        let stream = Tracked {
            body: Box::pin(body.into_data_stream()),
            running,
        };
        return Response::from_parts(parts, Body::from_stream(stream));
    }
    if !progress.is_cancelled() {
        running.end(ProgressState::Failed);
        return response;
    }
    // Handlers give the error of a stopped analysis the status of their
    // other errors. A client gets one answer for it.
    let (parts, body) = response.into_parts();
    let body = axum::body::to_bytes(body, usize::MAX)
        .await
        .unwrap_or_default();
    let cancelled = Cancelled.to_string();
    if memchr::memmem::find(&body, cancelled.as_bytes()).is_some() {
        running.end(ProgressState::Cancelled);
        ApiError::conflict(cancelled).into_response()
    } else {
        running.end(ProgressState::Failed);
        Response::from_parts(parts, Body::from(body))
    }
}

/// The data of a streamed answer; its record ends when the stream does.
struct Tracked {
    body: Pin<Box<axum::body::BodyDataStream>>,
    running: Running,
}

impl Stream for Tracked {
    type Item = Result<Bytes, axum::Error>;

    fn poll_next(mut self: Pin<&mut Self>, context: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let next = self.body.as_mut().poll_next(context);
        match &next {
            Poll::Ready(None) => self.running.end(ProgressState::Done),
            Poll::Ready(Some(Err(_))) => {
                let state = if self.running.progress.is_cancelled() {
                    ProgressState::Cancelled
                } else {
                    ProgressState::Failed
                };
                self.running.end(state);
            }
            _ => {}
        }
        next
    }
}

/// Middleware of a route that is not an analysis of the planner; those go
/// through [`tracked`] in the planner's own middleware.
pub(crate) async fn track(State(state): State<ApiState>, request: Request, next: Next) -> Response {
    match token_of(request.headers()) {
        Ok(None) => next.run(request).await,
        Ok(Some(token)) => tracked(&state.workspace, token, next.run(request)).await,
        Err(error) => error.into_response(),
    }
}

/// Makes `job` run with the progress of the request that the calling task
/// serves, when it has one. Call it on the task, before the job moves to the
/// thread that runs it.
pub(crate) fn in_scope<T>(job: impl FnOnce() -> T) -> impl FnOnce() -> T {
    let progress = REQUEST_PROGRESS.try_with(Arc::clone).ok();
    move || match progress {
        Some(progress) => netweevil_core::progress::scope(&progress, job),
        None => job(),
    }
}

/// Whether an analysis failed because it was asked to stop.
pub(crate) fn is_cancelled(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<Cancelled>())
}

fn unknown(token: &str) -> ApiError {
    ApiError::not_found(format!(
        "no progress for token '{token}': the request has not arrived, or it ended more than {} seconds ago",
        KEEP_AFTER_END.as_secs()
    ))
}

/// `GET /v1/progress/{token}`.
pub(crate) async fn get_progress(
    State(state): State<ApiState>,
    AxumPath(token): AxumPath<String>,
) -> Result<Json<ProgressResponse>, ApiError> {
    let found = state.workspace.progress.get(&token);
    found.map(Json).ok_or_else(|| unknown(&token))
}

/// `DELETE /v1/progress/{token}`: asks the analysis of the request to stop.
pub(crate) async fn cancel_progress(
    State(state): State<ApiState>,
    AxumPath(token): AxumPath<String>,
) -> Result<Json<ProgressResponse>, ApiError> {
    let found = state.workspace.progress.cancel(&token);
    found.map(Json).ok_or_else(|| unknown(&token))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_8_to_64_plain_characters() {
        assert!(valid_token("abcdEF12"));
        assert!(valid_token("run_2026-12-18_a1b2c3"));
        assert!(valid_token(&"a".repeat(64)));
        assert!(!valid_token("short"));
        assert!(!valid_token(&"a".repeat(65)));
        assert!(!valid_token("has space1"));
        assert!(!valid_token("slash/12345"));
    }

    #[test]
    fn a_host_report_names_the_stage_and_the_count() {
        let snapshot = |stage: &str, done, total| ProgressSnapshot {
            stage: stage.into(),
            done,
            total,
            elapsed: Duration::ZERO,
            cancelled: false,
        };
        assert_eq!(
            host_message(&snapshot("matrix rows", 12, 40)),
            "matrix rows: 12 of 40"
        );
        assert_eq!(
            host_message(&snapshot("matrix rows", 41, 40)),
            "matrix rows: 40 of 40"
        );
        assert_eq!(host_message(&snapshot("od pairs", 7, 0)), "od pairs: 7");
        assert_eq!(host_message(&snapshot("loading", 0, 0)), "loading");
    }

    #[test]
    fn a_record_follows_its_progress_and_keeps_the_end() {
        let registry = ProgressRegistry::default();
        assert!(registry.get("token-0001").is_none());
        let progress = registry.begin("token-0001").unwrap();
        // The token is taken while its request runs.
        assert!(registry.begin("token-0001").is_err());

        let before = registry.get("token-0001").unwrap();
        assert_eq!(before.state, ProgressState::Running);
        assert_eq!((before.stage.as_str(), before.percent), ("", None));

        let stage = progress.stage("matrix rows", 8);
        stage.advance(3);
        let running = registry.get("token-0001").unwrap();
        assert_eq!(
            (running.stage.as_str(), running.done, running.total),
            ("matrix rows", 3, 8)
        );
        assert_eq!(running.percent, Some(37.5));

        let asked = registry.cancel("token-0001").unwrap();
        assert!(asked.cancel_requested);
        assert!(progress.is_cancelled());
        assert_eq!(asked.state, ProgressState::Running);

        registry.end("token-0001", ProgressState::Cancelled);
        let ended = registry.get("token-0001").unwrap();
        assert_eq!(ended.state, ProgressState::Cancelled);
        // The first end stands, and the time stops with it.
        registry.end("token-0001", ProgressState::Done);
        let again = registry.get("token-0001").unwrap();
        assert_eq!(again.state, ProgressState::Cancelled);
        assert_eq!(again.elapsed_s, ended.elapsed_s);

        // An ended token can be used again.
        assert!(registry.begin("token-0001").is_ok());
        assert!(registry.cancel("token-0002").is_none());
    }

    #[test]
    fn a_stopped_analysis_is_found_through_its_context() {
        let error = anyhow::Error::new(Cancelled).context("matrix failed");
        assert!(is_cancelled(&error));
        assert!(!is_cancelled(&anyhow::anyhow!("no route")));
    }

    mod http {
        use axum::Router;
        use axum::http::{Method, Request, StatusCode};
        use axum::routing::{get, post};
        use netweevil_persist::WorkspacePaths;
        use serde_json::Value;
        use tower::ServiceExt;

        use super::super::*;

        /// Counts 3 of 10 units, then waits until it is asked to stop.
        async fn wait_for_stop() -> Result<&'static str, ApiError> {
            let job = in_scope(|| -> anyhow::Result<()> {
                let stage = netweevil_core::progress::stage("test units", 10);
                stage.advance(3);
                loop {
                    stage.check()?;
                    std::thread::sleep(Duration::from_millis(2));
                }
            });
            let result = tokio::task::spawn_blocking(job).await.unwrap();
            // The status that a handler without the mapping would give.
            result.map_err(|error| ApiError::internal(format!("{error:#}")))?;
            Ok("unreachable")
        }

        async fn count_all() -> Result<&'static str, ApiError> {
            let job = in_scope(|| {
                let stage = netweevil_core::progress::stage("test units", 4);
                stage.advance(4);
            });
            tokio::task::spawn_blocking(job).await.unwrap();
            Ok("counted")
        }

        async fn fail() -> Result<&'static str, ApiError> {
            Err(ApiError::bad_request("no such thing"))
        }

        /// Two blocks, the second after the test lets it through.
        async fn stream(State(gate): State<Arc<tokio::sync::Notify>>) -> Response {
            let blocks = futures_util::stream::unfold(0, move |sent| {
                let gate = Arc::clone(&gate);
                async move {
                    match sent {
                        0 => Some((Ok::<_, std::io::Error>(Bytes::from_static(b"one")), 1)),
                        1 => {
                            gate.notified().await;
                            Some((Ok(Bytes::from_static(b"two")), 2))
                        }
                        _ => None,
                    }
                }
            });
            Body::from_stream(blocks).into_response()
        }

        /// A computed answer in two parts, with its length declared.
        async fn parts() -> Response {
            let blocks = futures_util::stream::iter([
                Ok::<_, std::io::Error>(Bytes::from_static(b"one")),
                Ok(Bytes::from_static(b"two")),
            ]);
            ([(CONTENT_LENGTH, "6")], Body::from_stream(blocks)).into_response()
        }

        fn router() -> (Router, Arc<tokio::sync::Notify>) {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let root = std::env::temp_dir().join(format!("netweevil-progress-test-{unique}"));
            let paths = WorkspacePaths::discover(root).unwrap();
            let state = ApiState::new(Arc::new(Workspace::new(paths, None)));
            let gate = Arc::new(tokio::sync::Notify::new());
            let tracked = axum::middleware::from_fn_with_state(state.clone(), track);
            let router = Router::new()
                .route("/wait", post(wait_for_stop))
                .route("/count", post(count_all))
                .route("/fail", post(fail))
                .route("/stream", post(stream).with_state(Arc::clone(&gate)))
                .route("/parts", post(parts))
                .layer(tracked)
                .route(
                    "/v1/progress/{token}",
                    get(get_progress).delete(cancel_progress),
                )
                .with_state(state);
            (router, gate)
        }

        fn request(method: Method, path: &str, token: Option<&str>) -> Request<Body> {
            let mut request = Request::builder().method(method).uri(path);
            if let Some(token) = token {
                request = request.header(PROGRESS_HEADER, token);
            }
            request.body(Body::empty()).unwrap()
        }

        async fn json(response: Response) -> Value {
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            serde_json::from_slice(&body).unwrap()
        }

        async fn progress_of(router: &Router, token: &str) -> (StatusCode, Value) {
            let path = format!("/v1/progress/{token}");
            let response = router
                .clone()
                .oneshot(request(Method::GET, &path, None))
                .await
                .unwrap();
            (response.status(), json(response).await)
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_request_reports_progress_and_stops_when_asked() {
            let (router, _) = router();
            let (status, body) = progress_of(&router, "run-00000001").await;
            assert_eq!(status, StatusCode::NOT_FOUND);
            assert!(body["error"].as_str().unwrap().contains("run-00000001"));

            let call = router
                .clone()
                .oneshot(request(Method::POST, "/wait", Some("run-00000001")));
            let call = tokio::spawn(call);
            let mut seen = Value::Null;
            for _ in 0..500 {
                let (status, body) = progress_of(&router, "run-00000001").await;
                if status == StatusCode::OK && body["done"] == 3 {
                    seen = body;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
            assert_eq!(seen["state"], "running");
            assert_eq!(seen["stage"], "test units");
            assert_eq!(
                (&seen["total"], &seen["percent"]),
                (&10.into(), &30.0.into())
            );
            assert_eq!(seen["cancel_requested"], false);

            let stop = request(Method::DELETE, "/v1/progress/run-00000001", None);
            let stopped = router.clone().oneshot(stop).await.unwrap();
            assert_eq!(stopped.status(), StatusCode::OK);
            assert_eq!(json(stopped).await["cancel_requested"], true);

            let answer = call.await.unwrap().unwrap();
            assert_eq!(answer.status(), StatusCode::CONFLICT);
            assert_eq!(json(answer).await["error"], "the analysis was cancelled");
            let (_, ended) = progress_of(&router, "run-00000001").await;
            assert_eq!(ended["state"], "cancelled");
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn the_record_keeps_the_outcome_of_the_request() {
            let (router, _) = router();
            let counted = request(Method::POST, "/count", Some("run-00000002"));
            let counted = router.clone().oneshot(counted).await.unwrap();
            assert_eq!(counted.status(), StatusCode::OK);
            let (_, done) = progress_of(&router, "run-00000002").await;
            assert_eq!(done["state"], "done");
            assert_eq!(
                (&done["done"], &done["percent"]),
                (&4.into(), &100.0.into())
            );

            let failed = request(Method::POST, "/fail", Some("run-00000003"));
            let failed = router.clone().oneshot(failed).await.unwrap();
            assert_eq!(failed.status(), StatusCode::BAD_REQUEST);
            assert_eq!(json(failed).await["error"], "no such thing");
            let (_, record) = progress_of(&router, "run-00000003").await;
            assert_eq!(record["state"], "failed");

            // No header, no record; a malformed token is refused.
            let plain = request(Method::POST, "/count", None);
            let plain = router.clone().oneshot(plain).await.unwrap();
            assert_eq!(plain.status(), StatusCode::OK);
            let wrong = request(Method::POST, "/count", Some("a b"));
            let wrong = router.clone().oneshot(wrong).await.unwrap();
            assert_eq!(wrong.status(), StatusCode::BAD_REQUEST);
            let unknown = request(Method::DELETE, "/v1/progress/run-00000009", None);
            let unknown = router.clone().oneshot(unknown).await.unwrap();
            assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_request_that_is_dropped_stops_its_analysis() {
            let (router, _) = router();
            let call = router
                .clone()
                .oneshot(request(Method::POST, "/wait", Some("run-00000004")));
            // The client goes away while the analysis waits.
            let gone = tokio::time::timeout(Duration::from_millis(100), call).await;
            assert!(gone.is_err());
            let (_, record) = progress_of(&router, "run-00000004").await;
            assert_eq!(record["state"], "cancelled");
            assert_eq!(record["cancel_requested"], true);
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn a_streamed_answer_ends_with_its_stream() {
            let (router, gate) = router();
            let call = request(Method::POST, "/stream", Some("run-00000005"));
            let response = router.clone().oneshot(call).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let (_, record) = progress_of(&router, "run-00000005").await;
            assert_eq!(record["state"], "running");
            gate.notify_one();
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            assert_eq!(&body[..], b"onetwo");
            let (_, record) = progress_of(&router, "run-00000005").await;
            assert_eq!(record["state"], "done");
        }

        #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
        async fn an_answer_in_parts_with_a_length_is_done_when_it_is_sent() {
            let (router, _) = router();
            let call = request(Method::POST, "/parts", Some("run-00000006"));
            let response = router.clone().oneshot(call).await.unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            // A server reads such a body up to its length and drops it, so
            // the end of the stream is not what ends the record.
            drop(response);
            let (_, record) = progress_of(&router, "run-00000006").await;
            assert_eq!(record["state"], "done");
            assert_eq!(record["cancel_requested"], false);
        }
    }
}
