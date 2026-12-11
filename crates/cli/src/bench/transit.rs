//! `netweevil bench transit`: latency of transit routes and service areas
//! over one or several feeds.
//!
//! The requests run between stops of the feeds that a seed picks, so the same
//! feeds and options give the same requests. A digest of the results shows
//! whether two builds answer the same.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use clap::Args;
use netweevil_persist::{WorkspacePaths, write_json};
use netweevil_transit::{TransitOutcome, TransitRouteRequest, TransitServiceAreaRequest};
use serde::Serialize;
use serde_json::json;

use super::{LatencyStats, SplitMix64};
use crate::transit_network::TransitFeedArgs;

#[derive(Args, Debug)]
pub(crate) struct BenchTransitArgs {
    #[command(flatten)]
    feeds: TransitFeedArgs,
    /// Local date and time of the requests, such as 2026-12-14T08:00:00.
    #[arg(long)]
    datetime: String,
    /// Number of routes of each kind.
    #[arg(long, default_value_t = 100)]
    count: usize,
    /// Number of service areas.
    #[arg(long, default_value_t = 20)]
    service_areas: usize,
    /// Longest journey of a service area in seconds.
    #[arg(long, default_value_t = 3_600)]
    max_travel_time_s: u32,
    /// Search window of the routes in seconds.
    #[arg(long, default_value_t = 14_400)]
    search_window_s: u32,
    /// Runs of each request; the fastest counts.
    #[arg(long, default_value_t = 3)]
    repeat: usize,
    /// Seed of the requests.
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Write the machine-readable report here.
    #[arg(long)]
    json: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct TransitBenchReport {
    feeds: String,
    datetime: String,
    seed: u64,
    /// Stops with a departure; the requests run between them.
    stop_count: usize,
    /// Reading the feeds, joining them, and getting live data.
    open_ms: f64,
    workloads: Vec<TransitBenchRow>,
}

#[derive(Debug, Serialize)]
struct TransitBenchRow {
    workload: &'static str,
    /// Requests with a transit service in the answer.
    scheduled: usize,
    latency: LatencyStats,
    /// FNV-1a over the results as JSON.
    results_digest: String,
}

pub(crate) fn bench_transit(paths: &WorkspacePaths, args: BenchTransitArgs) -> Result<()> {
    let started = Instant::now();
    let feeds = args.feeds.open(paths, &[&args.datetime], None)?;
    let open_ms = started.elapsed().as_secs_f64() * 1_000.0;
    let stops = feeds.served_stops();
    ensure!(!stops.is_empty(), "the feeds have no departures");
    let mut random = SplitMix64::new(args.seed);
    let mut point = |id: &str| {
        let stop = &stops[(random.next_u64() % stops.len() as u64) as usize];
        // Beside the stop, so that each request has a walk.
        json!({"id": id, "lon": stop.lon + 0.0007, "lat": stop.lat + 0.0005})
    };
    let pairs = (0..args.count)
        .map(|_| (point("o"), point("d")))
        .collect::<Vec<_>>();
    let origins = (0..args.service_areas)
        .map(|_| point("o"))
        .collect::<Vec<_>>();

    let mut workloads = Vec::new();
    for (workload, arrive_by) in [("depart_at", false), ("arrive_by", true)] {
        let requests = pairs
            .iter()
            .enumerate()
            .map(|(index, (origin, destination))| {
                serde_json::from_value::<TransitRouteRequest>(json!({
                    "route_id": format!("bench-{index}"),
                    "origin": origin,
                    "destination": destination,
                    "time": {
                        "datetime": args.datetime,
                        "arrive_by": arrive_by,
                        "search_window_s": args.search_window_s,
                    },
                }))
            })
            .collect::<Result<Vec<_>, _>>()
            .context("building the route requests")?;
        workloads.push(measure(workload, &requests, args.repeat, |request| {
            let result = feeds.execute_route(request, None)?;
            Ok((result.outcome, result))
        })?);
    }
    let requests = origins
        .iter()
        .enumerate()
        .map(|(index, origin)| {
            serde_json::from_value::<TransitServiceAreaRequest>(json!({
                "analysis_id": format!("bench-{index}"),
                "origins": [origin],
                "time": {"datetime": args.datetime},
                "max_travel_time_s": args.max_travel_time_s,
            }))
        })
        .collect::<Result<Vec<_>, _>>()
        .context("building the service area requests")?;
    workloads.push(measure(
        "service_area",
        &requests,
        args.repeat,
        |request| {
            let result = feeds.execute_service_area(request, None)?;
            Ok((result.outcome, result))
        },
    )?);

    let report = TransitBenchReport {
        feeds: feeds.label.clone(),
        datetime: args.datetime,
        seed: args.seed,
        stop_count: stops.len(),
        open_ms,
        workloads,
    };
    println!(
        "{}: {} stops with departures, opened in {open_ms:.1} ms",
        report.feeds, report.stop_count
    );
    for row in &report.workloads {
        println!(
            "{:<13} {:>4} requests, {:>4} scheduled: mean {:.2} ms, p50 {:.2}, p95 {:.2}, max {:.2}, results {}",
            row.workload,
            row.latency.count,
            row.scheduled,
            row.latency.mean_ms,
            row.latency.p50_ms,
            row.latency.p95_ms,
            row.latency.max_ms,
            row.results_digest
        );
    }
    if let Some(path) = &args.json {
        write_json(path, &report)?;
        println!("report written to {}", path.display());
    }
    Ok(())
}

fn measure<Q, R: Serialize>(
    workload: &'static str,
    requests: &[Q],
    repeat: usize,
    execute: impl Fn(&Q) -> Result<(TransitOutcome, R)>,
) -> Result<TransitBenchRow> {
    // The first request fills the transfer cache.
    if let Some(first) = requests.first() {
        execute(first)?;
    }
    let mut samples = Vec::with_capacity(requests.len());
    let mut scheduled = 0;
    let mut digest = 0xcbf2_9ce4_8422_2325_u64;
    for request in requests {
        let mut best = f64::INFINITY;
        let mut last = None;
        for _ in 0..repeat.max(1) {
            let started = Instant::now();
            let answer = execute(request)?;
            best = best.min(started.elapsed().as_secs_f64() * 1_000.0);
            last = Some(answer);
        }
        let (outcome, result) = last.expect("each request runs at least once");
        scheduled += usize::from(outcome == TransitOutcome::Scheduled);
        samples.push(best);
        for byte in serde_json::to_vec(&result)? {
            digest = (digest ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
        }
    }
    Ok(TransitBenchRow {
        workload,
        scheduled,
        latency: LatencyStats::from_samples(samples),
        results_digest: format!("{digest:016x}"),
    })
}
