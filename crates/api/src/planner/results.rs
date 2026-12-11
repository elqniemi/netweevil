//! Results of plan runs: the stored documents, their reports and exports.

use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use netweevil_report::plan::{PlanFormat, PlanResult, PlanTableKind, render_plan_html, write_plan};
use serde::Deserialize;
use serde_json::json;

use crate::error::ApiError;
use crate::state::ApiState;

pub(super) fn run_dir(state: &ApiState, run_id: &str) -> PathBuf {
    state.workspace.paths.runs_dir.join(run_id)
}

fn known_run(state: &ApiState, run_id: &str) -> Result<PathBuf, ApiError> {
    // Run ids join a prefix, a plan id and a time, so they can be longer
    // than the id of a document.
    let plain = |byte: u8| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte);
    let directory = run_dir(state, run_id);
    if !run_id.starts_with("plan-") || !run_id.bytes().all(plain) || !directory.is_dir() {
        return Err(ApiError::not_found(format!("unknown plan run '{run_id}'")));
    }
    Ok(directory)
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    crate::rt::spawn_blocking(work)
        .await
        .map_err(|error| ApiError::internal(error.to_string()))?
}

fn failed(error: impl std::fmt::Display) -> ApiError {
    ApiError::internal(format!("{error:#}"))
}

#[derive(Deserialize)]
pub(super) struct ResultQuery {
    /// `json` (default), or a format of [`PlanFormat`].
    format: Option<String>,
    /// `differences` (default) or `indicators`.
    table: Option<String>,
}

impl ResultQuery {
    fn format(&self) -> Result<Option<PlanFormat>, ApiError> {
        let name = self.format.as_deref().filter(|name| *name != "json");
        name.map(PlanFormat::parse)
            .transpose()
            .map_err(|error| ApiError::bad_request(error.to_string()))
    }
}

/// `GET /v1/plans/runs/{run_id}`: the analyses of a run, or the report of
/// all of them with `format=html`.
pub(super) async fn get_plan_run(
    State(state): State<ApiState>,
    Path(run_id): Path<String>,
    Query(query): Query<ResultQuery>,
) -> Result<Response, ApiError> {
    let directory = known_run(&state, &run_id)?;
    let format = query.format()?;
    if format.is_some_and(|format| format != PlanFormat::Html) {
        return Err(ApiError::bad_request(
            "a run has the formats json and html; export one analysis for the others",
        ));
    }
    blocking(move || {
        let mut files = std::fs::read_dir(&directory)
            .map_err(failed)?
            .filter_map(|entry| {
                let path = entry.ok()?.path();
                let id = path.file_stem()?.to_str()?.to_string();
                let kind = path.extension()?.to_str()?.to_string();
                let is_result = !id.starts_with('.') && matches!(kind.as_str(), "json" | "arrow");
                is_result.then_some((id, kind, path))
            })
            .collect::<Vec<_>>();
        files.sort();
        if format.is_none() {
            let analyses = files.iter().map(|(id, kind, path)| {
                json!({
                    "id": id,
                    "format": kind,
                    "bytes": std::fs::metadata(path).map_or(0, |found| found.len()),
                    "url": format!("/v1/plans/runs/{run_id}/{id}"),
                })
            });
            let analyses = analyses.collect::<Vec<_>>();
            return Ok(Json(json!({ "run_id": run_id, "analyses": analyses })).into_response());
        }
        let results = files
            .iter()
            .filter(|(_, kind, _)| kind == "json")
            .map(|(_, _, path)| PlanResult::from_slice(&std::fs::read(path)?))
            .collect::<anyhow::Result<Vec<_>>>()
            .map_err(failed)?;
        if results.is_empty() {
            return Err(ApiError::not_found(format!(
                "the run '{run_id}' has no JSON result to report"
            )));
        }
        let kind = [(header::CONTENT_TYPE, PlanFormat::Html.content_type())];
        Ok((kind, render_plan_html(&results)).into_response())
    })
    .await
}

/// `GET /v1/plans/runs/{run_id}/{analysis_id}`
pub(super) async fn get_plan_result(
    State(state): State<ApiState>,
    Path((run_id, analysis_id)): Path<(String, String)>,
    Query(query): Query<ResultQuery>,
) -> Result<Response, ApiError> {
    netweevil_scenario::store::check_id(&analysis_id)?;
    let directory = known_run(&state, &run_id)?;
    let format = query.format()?;
    let table = query.table.as_deref().map(PlanTableKind::parse).transpose();
    let table = table.map_err(|error| ApiError::bad_request(error.to_string()))?;
    let document = directory.join(format!("{analysis_id}.json"));
    let arrow = directory.join(format!("{analysis_id}.arrow"));
    blocking(move || {
        if document.is_file() {
            let bytes = std::fs::read(&document).map_err(failed)?;
            let Some(format) = format else {
                let kind = [(header::CONTENT_TYPE, "application/json")];
                return Ok((kind, bytes).into_response());
            };
            let result = PlanResult::from_slice(&bytes).map_err(failed)?;
            let bytes = exported(&directory, &result, format, table.unwrap_or_default())?;
            let name = format!(
                "attachment; filename=\"{analysis_id}.{}\"",
                format.extension()
            );
            let mut response =
                ([(header::CONTENT_TYPE, format.content_type())], bytes).into_response();
            if format != PlanFormat::Html {
                let name = name.parse().expect("an id is plain text");
                response
                    .headers_mut()
                    .insert(header::CONTENT_DISPOSITION, name);
            }
            return Ok(response);
        }
        if arrow.is_file() {
            if table.is_some() || format.is_some_and(|format| format != PlanFormat::Arrow) {
                return Err(ApiError::bad_request(
                    "this analysis gives one Arrow table without a comparison; \
                     run its JSON endpoint for reports and exports",
                ));
            }
            let kind = [(header::CONTENT_TYPE, "application/vnd.apache.arrow.stream")];
            return Ok((kind, std::fs::read(arrow).map_err(failed)?).into_response());
        }
        Err(ApiError::not_found(format!(
            "the run '{run_id}' has no result '{analysis_id}'"
        )))
    })
    .await
}

/// The bytes of an export. A GeoPackage needs a file, so all formats go
/// through one.
fn exported(
    directory: &std::path::Path,
    result: &PlanResult,
    format: PlanFormat,
    table: PlanTableKind,
) -> Result<Vec<u8>, ApiError> {
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    let number = NEXT.fetch_add(1, Ordering::Relaxed);
    // The browser app has no process id, so the clock keeps two servers on
    // one workspace apart.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
    let now = now.map_or(0, |now| now.as_nanos());
    let path = directory.join(format!(".export-{now}-{number}"));
    let bytes = write_plan(result, format, table, &path).map_err(failed);
    let bytes = bytes.and_then(|()| std::fs::read(&path).map_err(failed));
    std::fs::remove_file(&path).ok();
    bytes
}
