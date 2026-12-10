//! `job_status`: the background jobs of the workspace (imports, updates,
//! activations), and the wait loop that the import tools share.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::input::{integer, object_schema, text};
use crate::output::out_schema;
use crate::tools::{Access, Tool, ToolContext, ToolError, ToolFuture, ToolOutput, vrp};

/// Longest wait of one tool call, in seconds.
pub(crate) const MAX_WAIT_S: u64 = 3600;

pub(crate) fn wait_schema(default_s: u64) -> Value {
    json!({
        "type": "integer",
        "minimum": 0,
        "maximum": MAX_WAIT_S,
        "description": format!("Longest wait for the job, which continues after it. Default {default_s}.")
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
        "result": {"type": "object"}
    })
}

pub(crate) fn tool() -> Tool {
    let mut properties = job_properties();
    properties["jobs"] = json!({"type": "array", "items": {"type": "object"}, "description": "All jobs, without `job_id`."});
    Tool {
        name: "job_status",
        title: "Status of background jobs",
        description: "Reports one background job (an import, a dataset update, an activation, a \
                      vehicle routing or location-allocation job) with its result, or lists all. \
                      Can wait for the job. A server restart forgets the jobs. For simulations \
                      use `simulation_status`.",
        input_schema: object_schema(
            &[],
            json!({
                "job_id": {"type": "string", "description": "Leave it out to list every job."},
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
        Ok(job_output(ctx, &job))
    })
}

/// Results above this size go to a file, not into the response.
const MAX_INLINE_RESULT_CHARS: usize = 4000;

fn small_result(job: &Value) -> Option<&Value> {
    let result = job.get("result").filter(|result| result.is_object())?;
    (result.to_string().len() <= MAX_INLINE_RESULT_CHARS).then_some(result)
}

/// One job as a short row. A large result is left out.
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
    if let Some(result) = small_result(job) {
        row["result"] = result.clone();
    }
    row
}

/// The tool output for one job. The result of a vehicle routing job is
/// shown as `solve_vrp` shows it; another large result goes to a file.
pub(crate) fn job_output(ctx: &ToolContext, job: &Value) -> ToolOutput {
    let mut out = job_row(job);
    let mut links = Vec::new();
    if job["kind"] == vrp::VRP_JOB_KIND && job["result"]["result"]["routes"].is_array() {
        let solution = vrp::solution_output(ctx, &job["result"], false);
        out["summary"] = json!(format!(
            "Job {} is done. {}",
            job["job_id"].as_str().unwrap_or("?"),
            solution.structured["summary"].as_str().unwrap_or("")
        ));
        out["result"] = solution.structured;
        return ToolOutput {
            structured: out,
            links: solution.links,
        };
    }
    if job["result"].is_object() && small_result(job).is_none() {
        links.extend(ctx.server.0.results.write(
            ctx.tool_name,
            false,
            &job["result"],
            "Result of the job",
        ));
    }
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
    ToolOutput {
        structured: out,
        links,
    }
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
