//! `analyze route --barebones`: the totals of `POST /v1/route/barebones`
//! for a route request file.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use netweevil_persist::manifest::{RunKind, RunStatus, new_run_manifest};
use netweevil_persist::{WorkspacePaths, write_json, write_run_manifest};
use netweevil_profile::ProfileDocument;
use netweevil_query::{
    BarebonesRoute, BarebonesRouteRequest, EngineMode, PreparedRoutingEngine, RouteRequest,
};

use super::{
    StoredRun, engine_description_from, load_route_execution_inputs, record_effective_request,
};
use crate::{algorithm_info, software_info};

/// Routes a static request with the barebones engine and stores the result
/// as JSON with a run manifest. Unreachable and unsnapped pairs are a
/// status in the result, not an error.
pub(super) fn run_barebones_route_analysis(
    paths: &WorkspacePaths,
    dataset_id: &str,
    profile: &ProfileDocument,
    request_path: &Path,
    request: &RouteRequest,
    out: Option<PathBuf>,
) -> Result<(BarebonesRoute, StoredRun)> {
    if let Some(out) = &out
        && !out
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("json"))
    {
        bail!(
            "barebones results are written as JSON; use a .json --out path instead of {}",
            out.display()
        );
    }
    let barebones = BarebonesRouteRequest::from_route_request(request)?;
    let (topology, acceleration, compiled_manifest, compiled_bundle) =
        load_route_execution_inputs(paths, dataset_id, profile)?;
    let prepared = PreparedRoutingEngine::new(
        Arc::new(topology),
        Arc::new(compiled_bundle),
        acceleration.map(Arc::new),
    )
    .context("preparing routing engine")?;
    let engine = engine_description_from(&prepared);
    let result = prepared
        .execute_barebones_route(&barebones, EngineMode::Auto)
        .with_context(|| format!("executing barebones route '{}'", request.route_id))?;
    let mut manifest = new_run_manifest(
        RunKind::Route,
        dataset_id.to_string(),
        profile,
        request_path.display().to_string(),
        RunStatus::Succeeded,
        format!(
            "Barebones route '{}' finished with status '{}'.",
            request.route_id,
            serde_json::to_string(&result.status)?.trim_matches('"'),
        ),
        software_info(),
        Some(compiled_manifest.bundle.bundle_id.0.clone()),
        algorithm_info(engine.route_engine, engine.acceleration),
        engine.route_summary,
    )?;
    record_effective_request(&mut manifest, request)?;
    let result_path = out.unwrap_or_else(|| {
        paths
            .runs_dir
            .join(format!("{}-result.json", manifest.run_id))
    });
    write_json(&result_path, &result)?;
    manifest.result_path = Some(result_path.display().to_string());
    let manifest_path = write_run_manifest(paths, &manifest)?;
    let summary = serde_json::to_value(&result)?;
    Ok((
        result,
        StoredRun {
            result_path,
            manifest_path,
            summary: Some(summary),
        },
    ))
}
