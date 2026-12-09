//! Transit query latency probe.
//!
//! ```text
//! cargo run --release -p netweevil-transit --example transit_bench -- \
//!     import <gtfs.zip> <bundle> <YYYY-MM-DD> <days>
//! cargo run --release -p netweevil-transit --example transit_bench -- \
//!     run <bundle> <local datetime> <queries> [--out results.jsonl] [--arrive-by]
//!     [--window-s N] [--alternatives N] [--repeat N] [--only <index>]
//!     [--patch '<json merged into every request>']
//! ```
//!
//! `run` draws seeded origin/destination pairs from the feed's stops, times
//! every query and can write the results as JSON lines so two builds can be
//! compared byte for byte.

use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use netweevil_transit::{
    PreparedTransitRouter, TransitImportOptions, TransitRouteRequest, import_gtfs,
    read_transit_bundle, write_transit_bundle,
};

fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.first().map(String::as_str) {
        Some("import") if args.len() == 5 => {
            let started = Instant::now();
            let bundle = import_gtfs(
                &args[1],
                TransitImportOptions {
                    name: "bench".into(),
                    source_label: args[1].clone(),
                    service_start_date: args[3].clone(),
                    service_days: args[4].parse()?,
                },
            )?;
            write_transit_bundle(&args[2], &bundle)?;
            println!(
                "imported {} stops, {} routes, {} connections in {:.1}s",
                bundle.stops.len(),
                bundle.routes.len(),
                bundle.connections.len(),
                started.elapsed().as_secs_f64()
            );
            Ok(())
        }
        Some("run") if args.len() >= 4 => run(&args[1..]),
        _ => bail!("usage: transit_bench import|run ... (see the file header)"),
    }
}

fn flag<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|index| args.get(index + 1))
        .map(String::as_str)
}

/// Deep-merges `patch` into `target`; `null` leaves the target alone.
fn merge(target: &mut serde_json::Value, patch: &serde_json::Value) {
    match (target, patch) {
        (_, serde_json::Value::Null) => {}
        (serde_json::Value::Object(target), serde_json::Value::Object(patch)) => {
            for (key, value) in patch {
                merge(
                    target.entry(key.clone()).or_insert(serde_json::Value::Null),
                    value,
                );
            }
        }
        (target, patch) => *target = patch.clone(),
    }
}

fn run(args: &[String]) -> Result<()> {
    let bundle = Arc::new(read_transit_bundle(&args[0])?);
    let count: usize = args[2].parse()?;
    let repeat: usize = flag(args, "--repeat").map_or(Ok(1), str::parse)?;
    let window_s: u32 = flag(args, "--window-s").map_or(Ok(7200), str::parse)?;
    let arrive_by = args.iter().any(|arg| arg == "--arrive-by");
    let patch: serde_json::Value = flag(args, "--patch")
        .map(serde_json::from_str)
        .transpose()
        .context("parsing --patch")?
        .unwrap_or(serde_json::Value::Null);
    let only: Option<usize> = flag(args, "--only").map(str::parse).transpose()?;
    let alternatives: usize = flag(args, "--alternatives").map_or(Ok(1), str::parse)?;

    let started = Instant::now();
    let router = PreparedTransitRouter::new(Arc::clone(&bundle));
    println!(
        "prepared router over {} connections in {:.2}s",
        bundle.connections.len(),
        started.elapsed().as_secs_f64()
    );

    // Stops that have departures, so pairs are not dominated by unreachable ends.
    let mut served = vec![false; bundle.stops.len()];
    for connection in &bundle.connections {
        served[connection.from_stop_index as usize] = true;
    }
    let served = (0..bundle.stops.len())
        .filter(|index| served[*index])
        .collect::<Vec<_>>();
    let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut requests = Vec::with_capacity(count);
    for index in 0..count {
        let from = &bundle.stops[served[next() as usize % served.len()]];
        let to = &bundle.stops[served[next() as usize % served.len()]];
        let mut request = serde_json::json!({
            "route_id": format!("q{index}"),
            "origin": {"id": "o", "lon": from.lon + 0.0007, "lat": from.lat + 0.0005},
            "destination": {"id": "d", "lon": to.lon - 0.0006, "lat": to.lat + 0.0004},
            "time": {"datetime": args[1], "arrive_by": arrive_by, "search_window_s": window_s},
            "alternatives": {"max_routes": alternatives},
        });
        merge(&mut request, &patch);
        let request: TransitRouteRequest = serde_json::from_value(request)?;
        if only.is_none_or(|only| only == index) {
            requests.push(request);
        }
    }

    // Warm the per-radius transfer cache outside the timed loop.
    let _ = router.execute_route(&requests[0])?;
    let mut out = flag(args, "--out")
        .map(std::fs::File::create)
        .transpose()?
        .map(std::io::BufWriter::new);
    let mut latencies = Vec::with_capacity(count);
    let mut scheduled = 0_usize;
    for request in &requests {
        let mut best = f64::INFINITY;
        let mut result = None;
        for _ in 0..repeat {
            let started = Instant::now();
            let current = router.execute_route(request)?;
            best = best.min(started.elapsed().as_secs_f64() * 1e3);
            result = Some(current);
        }
        let result = result.expect("repeat is at least one");
        if matches!(result.outcome, netweevil_transit::TransitOutcome::Scheduled) {
            scheduled += 1;
        }
        latencies.push(best);
        if let Some(out) = out.as_mut() {
            serde_json::to_writer(&mut *out, &result)?;
            out.write_all(b"\n")?;
        }
    }
    latencies.sort_by(f64::total_cmp);
    let pick = |q: f64| latencies[((latencies.len() - 1) as f64 * q) as usize];
    let count = latencies.len();
    println!(
        "{count} queries, {scheduled} scheduled: mean {:.2} ms, p50 {:.2}, p90 {:.2}, p99 {:.2}, max {:.2}, total {:.2}s",
        latencies.iter().sum::<f64>() / count as f64,
        pick(0.5),
        pick(0.9),
        pick(0.99),
        pick(1.0),
        latencies.iter().sum::<f64>() / 1e3
    );
    Ok(())
}
