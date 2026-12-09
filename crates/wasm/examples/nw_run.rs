//! Runs API requests against a workspace without a server, on any target
//! the engine builds for. The browser module answers the same requests, so
//! this is the reference to compare it with:
//!
//! ```text
//! nw_run <workspace-root> [<METHOD> <path> <json-body-or-@file-or-->]...
//! ```
//!
//! Each reply is printed as one line: status, elapsed milliseconds, body.
//! A request that starts a workspace job (an import, an activation) is
//! followed until the job ends, and the line then shows the job's record
//! and the time the whole job took.

use std::time::Instant;

use netweevil_api::InProcessApi;
use netweevil_persist::WorkspacePaths;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some((root, requests)) = args.split_first() else {
        anyhow::bail!("usage: nw_run <workspace-root> [<METHOD> <path> <body>]...");
    };
    netweevil_api::set_job_progress_hook(|report| {
        eprintln!("[{}] {} {}", report.job_id, report.stage, report.message);
    });
    let api = InProcessApi::open(WorkspacePaths::discover(root)?)?;
    for request in requests.chunks(3) {
        let [method, path, body] = request else {
            anyhow::bail!("each request is METHOD PATH BODY; use - for no body");
        };
        let body = match body.as_str() {
            "-" => None,
            file if file.starts_with('@') => Some(std::fs::read(&file[1..])?),
            inline => Some(inline.as_bytes().to_vec()),
        };
        let started = Instant::now();
        let reply = api.call(
            method,
            path,
            body.as_ref().map(|_| "application/json"),
            body.unwrap_or_default(),
        )?;
        let mut status = reply.status;
        let mut text = String::from_utf8_lossy(&reply.body).into_owned();
        let job_id = serde_json::from_str::<serde_json::Value>(&text)
            .ok()
            .and_then(|value| value.get("job_id")?.as_str().map(str::to_string));
        if let Some(job_id) = job_id.filter(|_| method == "POST") {
            loop {
                let job = api.call(
                    "GET",
                    &format!("/v1/workspace/jobs/{job_id}"),
                    None,
                    Vec::new(),
                )?;
                status = job.status;
                text = String::from_utf8_lossy(&job.body).into_owned();
                if !text.contains("\"state\":\"running\"") {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        println!(
            "{} {:.3} {}",
            status,
            started.elapsed().as_secs_f64() * 1000.0,
            text
        );
    }
    Ok(())
}
