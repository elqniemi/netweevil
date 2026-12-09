//! `job_status`: the background jobs of the workspace (imports, updates,
//! activations), and the wait loop that the import tools share.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::input::{integer, object_schema, text};
use crate::output::out_schema;
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput};

/// Longest wait of one tool call, in seconds.
pub(crate) const MAX_WAIT_S: u64 = 3600;

pub(crate) fn wait_schema(default_s: u64) -> Value {
    json!({
        "type": "integer",
        "minimum": 0,
        "maximum": MAX_WAIT_S,
        "description": format!(
            "Seconds to wait for the job before the tool returns. Default {default_s}. The job \
             keeps running after that; follow it with `job_status`."
        )
    })
}

pub(crate) fn job_properties() -> Value {
    json!({
        "job_id": {"type": "string"},
        "kind": {"type": "string"},
        "state": {"type": "string", "enum": ["running", "done", "failed"]},
        "stage": {"type": "string"},
        "percent": {"type": ["number", "null"]},
        "elapsed_s": {"type": ["number", "null"]},
        "error": {"type": "string"},
        "result": {"type": "object", "description": "The job result, when the job is done."}
    })
}

pub(crate) fn tool() -> Tool {
    let mut properties = job_properties();
    properties["jobs"] = json!({"type": "array", "items": {"type": "object"}, "description": "All jobs, when no `job_id` was given."});
    Tool {
        name: "job_status",
        title: "Status of background jobs",
        description: "Reports one background job of the workspace (a dataset import, a transit \
                      feed import, a dataset update or an activation) or lists all of them. \
                      With `wait_seconds` the tool waits for the job to finish and reports \
                      progress while it waits. Jobs live in the server process: a restart \
                      forgets them. For simulations use `simulation_status`.",
        input_schema: object_schema(
            &[],
            json!({
                "job_id": {"type": "string", "description": "The job to report. Leave it out to list every job."},
                "wait_seconds": wait_schema(0)
            }),
        ),
        output_schema: out_schema(properties),
        access: Access::Read,
        idempotent: true,
        requires_route: None,
        run,
    }
}

fn run(ctx: &ToolContext, args: Value) -> ToolFuture<'_> {
    Box::pin(async move {
        let Some(job_id) = text(&args, "job_id") else {
            let jobs = ctx.api("GET", "/v1/workspace/jobs", None).await?;
            let rows = jobs
                .as_array()
                .map(|jobs| jobs.iter().map(job_row).collect::<Vec<_>>())
                .unwrap_or_default();
            let running = rows.iter().filter(|job| job["state"] == "running").count();
            return Ok(ToolOutput::new(json!({
                "summary": format!("{} job(s) in this server process, {running} running.", rows.len()),
                "jobs": rows,
            })));
        };
        let wait = integer(&args, "wait_seconds").unwrap_or(0);
        let job = wait_for_job(ctx, job_id, wait).await?;
        Ok(ToolOutput::new(job_output(&job)))
    })
}

/// One job as a short row.
pub(crate) fn job_row(job: &Value) -> Value {
    let mut row = json!({
        "job_id": job["job_id"],
        "kind": job["kind"],
        "state": job["state"],
        "stage": job["stage"],
        "percent": job["percent"],
    });
    if let Some(error) = job["error"].as_str() {
        row["error"] = json!(error);
    }
    if job["result"].is_object() {
        row["result"] = job["result"].clone();
    }
    row
}

/// The tool output for one job.
pub(crate) fn job_output(job: &Value) -> Value {
    let mut out = job_row(job);
    let id = job["job_id"].as_str().unwrap_or("?");
    let label = job["label"].as_str().unwrap_or("job");
    out["summary"] = json!(match job["state"].as_str() {
        Some("done") => format!("Job {id} ({label}) is done."),
        Some("failed") => format!(
            "Job {id} ({label}) failed: {}",
            job["error"].as_str().unwrap_or("no error message")
        ),
        _ => format!(
            "Job {id} ({label}) is running: stage `{}`{}. {}",
            job["stage"].as_str().unwrap_or("?"),
            job["percent"]
                .as_f64()
                .map(|percent| format!(", {percent:.0}%"))
                .unwrap_or_default(),
            job["message"].as_str().unwrap_or("")
        ),
    });
    if job["state"] == "running" {
        out["hint"] = json!(format!(
            "Call `job_status` with job_id `{id}` and `wait_seconds` to follow the job."
        ));
    }
    out
}

/// Polls a job until it finishes or `wait_s` passes. Sends progress
/// notifications when the request asked for them.
pub(crate) async fn wait_for_job(
    ctx: &ToolContext,
    job_id: &str,
    wait_s: u64,
) -> Result<Value, ToolError> {
    let path = format!("/v1/workspace/jobs/{job_id}");
    let deadline = Instant::now() + Duration::from_secs(wait_s.min(MAX_WAIT_S));
    let mut last = String::new();
    let mut delay = Duration::from_millis(100);
    loop {
        let job = ctx.api("GET", &path, None).await.map_err(|error| {
            ToolError::new(format!(
                "{} Jobs are kept only while the server process runs; call `job_status` without \
                 `job_id` to list them.",
                error.message
            ))
        })?;
        if job["state"] != "running" || Instant::now() >= deadline {
            return Ok(job);
        }
        let line = format!(
            "{}: {}",
            job["stage"].as_str().unwrap_or(""),
            job["message"].as_str().unwrap_or("")
        );
        let percent = job["percent"].as_f64();
        let key = format!("{line}{percent:?}");
        if key != last {
            ctx.progress(percent.map(|percent| percent / 100.0), &line);
            last = key;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_secs(1));
    }
}
