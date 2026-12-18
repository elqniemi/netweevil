//! Run manifests, report rendering (Markdown/HTML), and local result
//! exports (GeoJSON, CSV, Parquet, GeoPackage) for analysis runs.

mod output;
pub mod plan;
#[cfg(test)]
mod test_support;

use std::fs;
use std::path::Path;

use anyhow::{Context, Result};
use netweevil_query::{
    AccessibilityResult, AnalysisOutcome, DirectionsResult, MatrixResult, OdResult,
    RouteBatchResult, RouteResult, ServiceAreaBandMode, ServiceAreaMultiOriginMode,
    ServiceAreaOutputMode, ServiceAreaResult,
};
use serde::Serialize;

pub use output::{
    MatrixCsvStream, OdCsvStream, write_betweenness_result, write_matrix_result, write_od_result,
    write_route_batch_result, write_route_result, write_service_area_result,
    write_service_area_sequence_result,
};

use netweevil_persist::manifest::{RunKind, RunManifest};

#[derive(Debug, Clone)]
pub enum RunResultSummary {
    Route(RouteSummary),
    Batch(BatchSummary),
    ServiceArea(ServiceAreaSummary),
}

#[derive(Debug, Clone)]
pub struct RouteSummary {
    pub route_id: String,
    pub outcome: AnalysisOutcome,
    pub total_distance_m: u64,
    pub total_travel_time_s: f64,
    pub total_generalized_cost: f64,
    pub illegal_movement_penalty_s: f64,
    pub illegal_movement_penalty_cost: f64,
    pub violation_count: usize,
    pub segment_count: usize,
    pub diagnostics_count: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct BatchSummary {
    pub label: &'static str,
    pub item_count: usize,
    pub succeeded_count: usize,
    pub failed_count: usize,
    pub ignored_count: usize,
    pub legal_count: usize,
    pub degraded_count: usize,
    pub partial_count: usize,
    pub unreachable_count: usize,
    pub diagnostics_count: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct ServiceAreaSummary {
    pub analysis_id: String,
    pub outcome: AnalysisOutcome,
    pub output_mode: ServiceAreaOutputMode,
    pub band_mode: ServiceAreaBandMode,
    pub multi_origin_mode: ServiceAreaMultiOriginMode,
    pub origin_count: usize,
    pub processed_origin_count: usize,
    pub skipped_origin_count: usize,
    pub fallback_origin_count: usize,
    pub threshold_count: usize,
    pub feature_count: usize,
    pub diagnostics_count: usize,
    pub warnings: Vec<String>,
}

pub fn load_run_result_summary(manifest: &RunManifest) -> Result<Option<RunResultSummary>> {
    let Some(result_path) = manifest.result_path.as_deref() else {
        return Ok(None);
    };
    let extension = Path::new(result_path)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase());
    if extension.as_deref() != Some("json") {
        return Ok(None);
    }
    let raw = fs::read_to_string(result_path)
        .with_context(|| format!("reading run result {}", result_path))?;
    let summary = match manifest.run_kind {
        RunKind::Route => {
            let route: RouteResult =
                serde_json::from_str(&raw).context("parsing route result JSON")?;
            RunResultSummary::Route(route_summary(route, Vec::new()))
        }
        RunKind::Directions => {
            let directions: DirectionsResult =
                serde_json::from_str(&raw).context("parsing directions result JSON")?;
            RunResultSummary::Route(route_summary(directions.route, directions.warnings))
        }
        RunKind::RouteBatch => {
            let batch: RouteBatchResult =
                serde_json::from_str(&raw).context("parsing route-batch result JSON")?;
            let tally = tally_outcomes(batch.items.iter().filter_map(|item| {
                item.route
                    .as_ref()
                    .map(|route| (route.outcome, route.diagnostics.len()))
            }));
            RunResultSummary::Batch(BatchSummary {
                label: "routes",
                item_count: batch.route_count,
                succeeded_count: batch.succeeded_count,
                failed_count: batch.failed_count,
                ignored_count: 0,
                legal_count: tally.legal_count,
                degraded_count: tally.degraded_count,
                partial_count: tally.partial_count,
                unreachable_count: tally.unreachable_count,
                diagnostics_count: tally.diagnostics_count,
                warnings: batch.warnings,
            })
        }
        RunKind::Od => {
            let od: OdResult = serde_json::from_str(&raw).context("parsing OD result JSON")?;
            let tally = tally_outcomes(
                od.pairs
                    .iter()
                    .map(|pair| (pair.outcome, pair.diagnostics.len())),
            );
            RunResultSummary::Batch(BatchSummary {
                label: "OD pairs",
                item_count: od.pair_count,
                succeeded_count: od.succeeded_count,
                failed_count: od.failed_count,
                ignored_count: od.ignored_count,
                legal_count: tally.legal_count,
                degraded_count: tally.degraded_count,
                partial_count: tally.partial_count,
                unreachable_count: tally.unreachable_count,
                diagnostics_count: tally.diagnostics_count,
                warnings: od.warnings,
            })
        }
        RunKind::Matrix => {
            let matrix: MatrixResult =
                serde_json::from_str(&raw).context("parsing matrix result JSON")?;
            let tally = tally_outcomes(
                matrix
                    .cells
                    .iter()
                    .map(|cell| (cell.outcome, cell.diagnostics.len())),
            );
            RunResultSummary::Batch(BatchSummary {
                label: "matrix cells",
                item_count: matrix.cell_count,
                succeeded_count: matrix.succeeded_count,
                failed_count: matrix.failed_count,
                ignored_count: matrix.ignored_count,
                legal_count: tally.legal_count,
                degraded_count: tally.degraded_count,
                partial_count: tally.partial_count,
                unreachable_count: tally.unreachable_count,
                diagnostics_count: tally.diagnostics_count,
                warnings: matrix.warnings,
            })
        }
        RunKind::Accessibility => {
            let accessibility: AccessibilityResult =
                serde_json::from_str(&raw).context("parsing accessibility result JSON")?;
            let tally = tally_outcomes(
                accessibility
                    .rows
                    .iter()
                    .map(|row| (row.outcome, row.diagnostics.len())),
            );
            RunResultSummary::Batch(BatchSummary {
                label: "accessibility category rows",
                item_count: accessibility.row_count,
                succeeded_count: accessibility.succeeded_count,
                failed_count: accessibility.failed_count,
                ignored_count: 0,
                legal_count: tally.legal_count,
                degraded_count: tally.degraded_count,
                partial_count: tally.partial_count,
                unreachable_count: tally.unreachable_count,
                diagnostics_count: tally.diagnostics_count,
                warnings: accessibility.warnings,
            })
        }
        RunKind::ServiceArea => {
            let service_area: ServiceAreaResult =
                serde_json::from_str(&raw).context("parsing service-area result JSON")?;
            RunResultSummary::ServiceArea(ServiceAreaSummary {
                analysis_id: service_area.analysis_id,
                outcome: service_area.outcome,
                output_mode: service_area.output_mode,
                band_mode: service_area.band_mode,
                multi_origin_mode: service_area.multi_origin_mode,
                origin_count: service_area.origin_count,
                processed_origin_count: service_area.processed_origin_count,
                skipped_origin_count: service_area.skipped_origin_count,
                fallback_origin_count: service_area.fallback_origin_count,
                threshold_count: service_area.threshold_count,
                feature_count: service_area.features.len(),
                diagnostics_count: service_area.diagnostics.len(),
                warnings: service_area.warnings,
            })
        }
        RunKind::LocationAllocation
        | RunKind::VehicleRouting
        | RunKind::Betweenness
        | RunKind::ServiceAreaSequence
        | RunKind::ScenarioBatch
        | RunKind::Experiment
        | RunKind::Simulation
        | RunKind::Trip => return Ok(None),
    };
    Ok(Some(summary))
}

/// `extra_warnings` come first, ahead of the route's own warnings.
fn route_summary(route: RouteResult, mut extra_warnings: Vec<String>) -> RouteSummary {
    extra_warnings.extend(route.warnings);
    RouteSummary {
        route_id: route.route_id,
        outcome: route.outcome,
        total_distance_m: route.summary.total_distance_m,
        total_travel_time_s: route.summary.total_travel_time_s,
        total_generalized_cost: route.summary.total_generalized_cost,
        illegal_movement_penalty_s: route.summary.illegal_movement_penalty_s,
        illegal_movement_penalty_cost: route.summary.illegal_movement_penalty_cost,
        violation_count: route.summary.violation_count,
        segment_count: route.summary.segment_count,
        diagnostics_count: route.diagnostics.len(),
        warnings: extra_warnings,
    }
}

pub fn render_run_markdown(
    manifest: &RunManifest,
    result_summary: Option<&RunResultSummary>,
) -> String {
    let mut markdown = String::new();
    markdown.push_str("# netweevil run report\n\n");
    markdown.push_str(&format!(
        "- Run ID: `{}`\n\
         - Status: `{:?}`\n\
         - Kind: `{:?}`\n\
         - Created: `{}`\n\
         - Dataset: `{}`\n\
         - Profile: `{}`\n\
         - Compiled bundle: `{}`\n\
         - Request source: `{}`\n\
         - Result path: `{}`\n\
         - Software: `{}` `{}`\n\
         - Git commit: `{}`\n\
         - Algorithm engine: `{}`\n\
         - Graph model: `{}`\n\
         - Acceleration: `{}`\n\
         - Connectivity policy: `{}`\n\
         - Fallback policy: `{}`\n\n",
        manifest.run_id,
        manifest.status,
        manifest.run_kind,
        manifest.created_at,
        manifest.dataset_id,
        manifest.profile_id,
        manifest
            .compiled_profile_bundle_id
            .as_deref()
            .unwrap_or("not_recorded"),
        manifest.request_source,
        manifest.result_path.as_deref().unwrap_or("not_written"),
        manifest.software.executable,
        manifest.software.version,
        manifest.software.git_commit.as_deref().unwrap_or("unknown"),
        manifest.algorithm.engine,
        manifest.algorithm.graph_model,
        manifest.algorithm.acceleration,
        compact_json_or_not_recorded(manifest.connectivity_policy.as_ref()),
        compact_json_or_not_recorded(manifest.fallback_policy.as_ref()),
    ));

    if let Some(summary) = result_summary {
        markdown.push_str("## Results\n\n");
        push_summary_markdown(&mut markdown, summary);
        markdown.push('\n');
    }

    markdown.push_str("## Methods\n\n");
    markdown.push_str(&manifest.methods_summary.plain_language);
    markdown.push_str("\n\n");
    markdown.push_str(&format!(
        "- Profile: `{}`\n\
         - Defaults pack: `{}`\n\n",
        manifest.profile_id,
        manifest
            .methods_summary
            .defaults_pack
            .as_deref()
            .unwrap_or("not_recorded"),
    ));

    markdown.push_str("## Message\n\n");
    markdown.push_str(&manifest.message);
    markdown.push('\n');
    markdown
}

pub fn render_run_html(
    manifest: &RunManifest,
    result_summary: Option<&RunResultSummary>,
) -> String {
    let mut html = String::new();
    // Plain document styling: system fonts, a light and a dark scheme,
    // sections separated by rules. Monospace is kept for identifiers and
    // paths (`code_html`); figures use tabular digits.
    html.push_str(
        "<!DOCTYPE html><html lang=\"en\"><head><meta charset=\"utf-8\"><meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">",
    );
    html.push_str(&format!(
        "<title>NetWeevil run report: {}</title>",
        escape_html(&manifest.run_id)
    ));
    html.push_str(
        "<style>\
         :root{color-scheme:light dark;--ink:#16232e;--muted:#55636f;--rule:#dde3e8;--paper:#fff;--code:#f3f5f7;\
         font-family:ui-sans-serif,system-ui,-apple-system,\"Segoe UI\",Roboto,\"Helvetica Neue\",Arial,sans-serif;\
         font-size:15px;line-height:1.5;font-variant-numeric:tabular-nums;}\
         @media (prefers-color-scheme:dark){:root{--ink:#e6ebef;--muted:#a3b0bb;--rule:#34414c;--paper:#12191f;--code:#1d262e;}}\
         body{margin:0;background:var(--paper);color:var(--ink);}\
         main{max-width:880px;margin:0 auto;padding:32px 20px 56px;}\
         h1{font-size:24px;margin:0 0 4px;}\
         h2{font-size:17px;margin:0 0 12px;}\
         section{border-top:1px solid var(--rule);padding:20px 0 8px;margin-top:20px;}\
         dl{display:grid;grid-template-columns:max-content 1fr;gap:6px 20px;margin:0;}\
         dt{color:var(--muted);}dd{margin:0;overflow-wrap:anywhere;}\
         ul{margin:0;padding-left:20px;}\
         code{font-family:ui-monospace,\"SFMono-Regular\",Menlo,Consolas,monospace;font-size:0.9em;background:var(--code);padding:0.1em 0.3em;border-radius:3px;}\
         p{margin:0 0 12px;max-width:70ch;}dl+p{margin-top:12px;}\
         @media (max-width:560px){dl{grid-template-columns:1fr;gap:2px;}dd{margin-bottom:8px;}}\
         </style></head><body><main>",
    );
    html.push_str("<h1>Run report</h1>");
    html.push_str("<section><h2>Run</h2><dl>");
    push_definition(&mut html, "Run ID", &code_html(&manifest.run_id));
    push_definition(
        &mut html,
        "Status",
        &escape_html(&format!("{:?}", manifest.status)),
    );
    push_definition(
        &mut html,
        "Kind",
        &escape_html(&format!("{:?}", manifest.run_kind)),
    );
    push_definition(&mut html, "Created", &escape_html(&manifest.created_at));
    push_definition(&mut html, "Dataset", &code_html(&manifest.dataset_id));
    push_definition(&mut html, "Profile", &code_html(&manifest.profile_id));
    push_definition(
        &mut html,
        "Compiled bundle",
        &code_html(
            manifest
                .compiled_profile_bundle_id
                .as_deref()
                .unwrap_or("not_recorded"),
        ),
    );
    push_definition(
        &mut html,
        "Request source",
        &code_html(&manifest.request_source),
    );
    push_definition(
        &mut html,
        "Result path",
        &code_html(manifest.result_path.as_deref().unwrap_or("not_written")),
    );
    push_definition(
        &mut html,
        "Software",
        &escape_html(&format!(
            "{} {}",
            manifest.software.executable, manifest.software.version
        )),
    );
    push_definition(
        &mut html,
        "Git commit",
        &code_html(manifest.software.git_commit.as_deref().unwrap_or("unknown")),
    );
    push_definition(
        &mut html,
        "Algorithm engine",
        &code_html(&manifest.algorithm.engine),
    );
    push_definition(
        &mut html,
        "Graph model",
        &code_html(&manifest.algorithm.graph_model),
    );
    push_definition(
        &mut html,
        "Acceleration",
        &code_html(&manifest.algorithm.acceleration),
    );
    push_definition(
        &mut html,
        "Connectivity policy",
        &code_html(&compact_json_or_not_recorded(
            manifest.connectivity_policy.as_ref(),
        )),
    );
    push_definition(
        &mut html,
        "Fallback policy",
        &code_html(&compact_json_or_not_recorded(
            manifest.fallback_policy.as_ref(),
        )),
    );
    html.push_str("</dl></section>");

    if let Some(summary) = result_summary {
        html.push_str("<section><h2>Results</h2>");
        push_summary_html(&mut html, summary);
        html.push_str("</section>");
    }

    html.push_str("<section><h2>Methods</h2>");
    html.push_str(&format!(
        "<p>{}</p><ul><li>Profile: {}</li><li>Defaults pack: {}</li></ul>",
        escape_html(&manifest.methods_summary.plain_language),
        code_html(&manifest.profile_id),
        code_html(
            manifest
                .methods_summary
                .defaults_pack
                .as_deref()
                .unwrap_or("not_recorded")
        ),
    ));
    html.push_str("</section>");

    html.push_str(&format!(
        "<section><h2>Message</h2><p>{}</p></section></main></body></html>",
        escape_html(&manifest.message)
    ));
    html
}

fn push_summary_markdown(markdown: &mut String, summary: &RunResultSummary) {
    match summary {
        RunResultSummary::Route(route) => {
            markdown.push_str(&format!(
                "- Route ID: `{}`\n\
                 - Outcome: `{}`\n\
                 - Total distance (m): `{}`\n\
                 - Total travel time (s): `{:.3}`\n\
                 - Total generalized cost: `{:.3}`\n\
                 - Illegal movement penalty (s): `{:.3}`\n\
                 - Illegal movement penalty (cost): `{:.3}`\n\
                 - Violations: `{}`\n\
                 - Segment count: `{}`\n\
                 - Diagnostics: `{}`\n",
                route.route_id,
                analysis_outcome_name(route.outcome),
                route.total_distance_m,
                route.total_travel_time_s,
                route.total_generalized_cost,
                route.illegal_movement_penalty_s,
                route.illegal_movement_penalty_cost,
                route.violation_count,
                route.segment_count,
                route.diagnostics_count,
            ));
            push_warning_markdown(markdown, &route.warnings);
        }
        RunResultSummary::Batch(batch) => {
            markdown.push_str(&format!(
                "- Item type: `{}`\n\
                 - Item count: `{}`\n\
                 - Succeeded: `{}`\n\
                 - Ignored: `{}`\n\
                 - Failed: `{}`\n\
                 - Legal: `{}`\n\
                 - Degraded: `{}`\n\
                 - Partial: `{}`\n\
                 - Unreachable: `{}`\n\
                 - Diagnostics: `{}`\n",
                batch.label,
                batch.item_count,
                batch.succeeded_count,
                batch.ignored_count,
                batch.failed_count,
                batch.legal_count,
                batch.degraded_count,
                batch.partial_count,
                batch.unreachable_count,
                batch.diagnostics_count,
            ));
            push_warning_markdown(markdown, &batch.warnings);
        }
        RunResultSummary::ServiceArea(service_area) => {
            markdown.push_str(&format!(
                "- Analysis ID: `{}`\n\
                 - Outcome: `{}`\n\
                 - Output mode: `{}`\n\
                 - Band mode: `{}`\n\
                 - Multi-origin mode: `{}`\n\
                 - Origins requested: `{}`\n\
                 - Origins processed: `{}`\n\
                 - Origins skipped: `{}`\n\
                 - Origins with fallback: `{}`\n\
                 - Thresholds: `{}`\n\
                 - Features: `{}`\n\
                 - Diagnostics: `{}`\n",
                service_area.analysis_id,
                analysis_outcome_name(service_area.outcome),
                service_area_output_mode_name(service_area.output_mode),
                service_area_band_mode_name(service_area.band_mode),
                service_area_multi_origin_mode_name(service_area.multi_origin_mode),
                service_area.origin_count,
                service_area.processed_origin_count,
                service_area.skipped_origin_count,
                service_area.fallback_origin_count,
                service_area.threshold_count,
                service_area.feature_count,
                service_area.diagnostics_count,
            ));
            push_warning_markdown(markdown, &service_area.warnings);
        }
    }
}

fn push_warning_markdown(markdown: &mut String, warnings: &[String]) {
    if warnings.is_empty() {
        markdown.push_str("- Warnings: `none`\n");
        return;
    }
    markdown.push_str("- Warnings:\n");
    for warning in warnings {
        markdown.push_str(&format!("  - {}\n", warning));
    }
}

fn push_summary_html(html: &mut String, summary: &RunResultSummary) {
    match summary {
        RunResultSummary::Route(route) => {
            html.push_str("<dl>");
            push_definition(html, "Route ID", &code_html(&route.route_id));
            push_definition(
                html,
                "Outcome",
                &escape_html(analysis_outcome_name(route.outcome)),
            );
            push_definition(
                html,
                "Total distance (m)",
                &escape_html(&route.total_distance_m.to_string()),
            );
            push_definition(
                html,
                "Total travel time (s)",
                &escape_html(&format!("{:.3}", route.total_travel_time_s)),
            );
            push_definition(
                html,
                "Total generalized cost",
                &escape_html(&format!("{:.3}", route.total_generalized_cost)),
            );
            push_definition(
                html,
                "Illegal movement penalty (s)",
                &escape_html(&format!("{:.3}", route.illegal_movement_penalty_s)),
            );
            push_definition(
                html,
                "Illegal movement penalty (cost)",
                &escape_html(&format!("{:.3}", route.illegal_movement_penalty_cost)),
            );
            push_definition(
                html,
                "Violations",
                &escape_html(&route.violation_count.to_string()),
            );
            push_definition(
                html,
                "Segment count",
                &escape_html(&route.segment_count.to_string()),
            );
            push_definition(
                html,
                "Diagnostics",
                &escape_html(&route.diagnostics_count.to_string()),
            );
            html.push_str("</dl>");
            push_warning_html(html, &route.warnings);
        }
        RunResultSummary::Batch(batch) => {
            html.push_str("<dl>");
            push_definition(html, "Item type", &escape_html(batch.label));
            push_definition(
                html,
                "Item count",
                &escape_html(&batch.item_count.to_string()),
            );
            push_definition(
                html,
                "Succeeded",
                &escape_html(&batch.succeeded_count.to_string()),
            );
            push_definition(
                html,
                "Ignored",
                &escape_html(&batch.ignored_count.to_string()),
            );
            push_definition(
                html,
                "Failed",
                &escape_html(&batch.failed_count.to_string()),
            );
            push_definition(html, "Legal", &escape_html(&batch.legal_count.to_string()));
            push_definition(
                html,
                "Degraded",
                &escape_html(&batch.degraded_count.to_string()),
            );
            push_definition(
                html,
                "Partial",
                &escape_html(&batch.partial_count.to_string()),
            );
            push_definition(
                html,
                "Unreachable",
                &escape_html(&batch.unreachable_count.to_string()),
            );
            push_definition(
                html,
                "Diagnostics",
                &escape_html(&batch.diagnostics_count.to_string()),
            );
            html.push_str("</dl>");
            push_warning_html(html, &batch.warnings);
        }
        RunResultSummary::ServiceArea(service_area) => {
            html.push_str("<dl>");
            push_definition(html, "Analysis ID", &code_html(&service_area.analysis_id));
            push_definition(
                html,
                "Outcome",
                &escape_html(analysis_outcome_name(service_area.outcome)),
            );
            push_definition(
                html,
                "Output mode",
                &escape_html(service_area_output_mode_name(service_area.output_mode)),
            );
            push_definition(
                html,
                "Band mode",
                &escape_html(service_area_band_mode_name(service_area.band_mode)),
            );
            push_definition(
                html,
                "Multi-origin mode",
                &escape_html(service_area_multi_origin_mode_name(
                    service_area.multi_origin_mode,
                )),
            );
            push_definition(
                html,
                "Origins requested",
                &escape_html(&service_area.origin_count.to_string()),
            );
            push_definition(
                html,
                "Origins processed",
                &escape_html(&service_area.processed_origin_count.to_string()),
            );
            push_definition(
                html,
                "Origins skipped",
                &escape_html(&service_area.skipped_origin_count.to_string()),
            );
            push_definition(
                html,
                "Origins with fallback",
                &escape_html(&service_area.fallback_origin_count.to_string()),
            );
            push_definition(
                html,
                "Thresholds",
                &escape_html(&service_area.threshold_count.to_string()),
            );
            push_definition(
                html,
                "Features",
                &escape_html(&service_area.feature_count.to_string()),
            );
            push_definition(
                html,
                "Diagnostics",
                &escape_html(&service_area.diagnostics_count.to_string()),
            );
            html.push_str("</dl>");
            push_warning_html(html, &service_area.warnings);
        }
    }
}

#[derive(Default)]
struct OutcomeTally {
    legal_count: usize,
    degraded_count: usize,
    partial_count: usize,
    unreachable_count: usize,
    diagnostics_count: usize,
}

fn tally_outcomes(items: impl IntoIterator<Item = (AnalysisOutcome, usize)>) -> OutcomeTally {
    let mut tally = OutcomeTally::default();
    for (outcome, diagnostics_count) in items {
        match outcome {
            AnalysisOutcome::Legal => tally.legal_count += 1,
            AnalysisOutcome::Degraded => tally.degraded_count += 1,
            AnalysisOutcome::Partial => tally.partial_count += 1,
            AnalysisOutcome::Unreachable => tally.unreachable_count += 1,
        }
        tally.diagnostics_count += diagnostics_count;
    }
    tally
}

fn analysis_outcome_name(outcome: AnalysisOutcome) -> &'static str {
    match outcome {
        AnalysisOutcome::Legal => "legal",
        AnalysisOutcome::Degraded => "degraded",
        AnalysisOutcome::Partial => "partial",
        AnalysisOutcome::Unreachable => "unreachable",
    }
}

fn service_area_output_mode_name(mode: ServiceAreaOutputMode) -> &'static str {
    match mode {
        ServiceAreaOutputMode::Network => "network",
        ServiceAreaOutputMode::Polygon => "polygon",
        ServiceAreaOutputMode::Both => "both",
    }
}

fn service_area_band_mode_name(mode: ServiceAreaBandMode) -> &'static str {
    match mode {
        ServiceAreaBandMode::Cumulative => "cumulative",
        ServiceAreaBandMode::Ring => "ring",
        ServiceAreaBandMode::Unbanded => "none",
    }
}

fn service_area_multi_origin_mode_name(mode: ServiceAreaMultiOriginMode) -> &'static str {
    match mode {
        ServiceAreaMultiOriginMode::Merge => "merge",
        ServiceAreaMultiOriginMode::Overlap => "overlap",
        ServiceAreaMultiOriginMode::Cut => "cut",
        ServiceAreaMultiOriginMode::Count => "count",
    }
}

fn compact_json_or_not_recorded<T: Serialize>(value: Option<&T>) -> String {
    value
        .map(|value| serde_json::to_string(value).unwrap_or_else(|_| "\"unavailable\"".to_string()))
        .unwrap_or_else(|| "not_recorded".to_string())
}

fn push_warning_html(html: &mut String, warnings: &[String]) {
    if warnings.is_empty() {
        html.push_str("<p>Warnings: none</p>");
        return;
    }
    html.push_str("<p>Warnings:</p><ul>");
    for warning in warnings {
        html.push_str(&format!("<li>{}</li>", escape_html(warning)));
    }
    html.push_str("</ul>");
}

fn push_definition(html: &mut String, key: &str, value: &str) {
    html.push_str(&format!("<dt>{}</dt><dd>{}</dd>", escape_html(key), value));
}

fn code_html(value: &str) -> String {
    format!("<code>{}</code>", escape_html(value))
}

fn escape_html(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests;
