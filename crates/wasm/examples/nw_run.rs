//! Runs API requests against a workspace without a server, on any target
//! the engine builds for. The browser module answers the same requests, so
//! this is the reference to compare it with:
//!
//! ```text
//! nw_run <workspace-root> [<METHOD> <path> <json-body-or-@file-or-->]...
//! ```
//!
//! Each reply is printed as one line: status, elapsed milliseconds, body.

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
        println!(
            "{} {:.1} {}",
            reply.status,
            started.elapsed().as_secs_f64() * 1000.0,
            String::from_utf8_lossy(&reply.body)
        );
    }
    Ok(())
}
