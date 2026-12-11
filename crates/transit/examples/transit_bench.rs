//! Transit query latency probe.
//!
//! ```text
//! cargo run --release -p netweevil-transit --example transit_bench -- \
//!     import <gtfs.zip> <bundle> <YYYY-MM-DD> <days> [<west,south,east,north>]
//! cargo run --release -p netweevil-transit --example transit_bench -- \
//!     run <bundle> <local datetime> <queries> [--out results.jsonl] [--arrive-by]
//!     [--window-s N] [--alternatives N] [--repeat N] [--only <index>]
//!     [--patch '<json merged into every request>']
//!     [--service-area <max travel time in seconds>]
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
    DEFAULT_CLIP_BUFFER_M, GtfsClipOptions, GtfsRegion, PreparedTransitRouter,
    TransitImportOptions, TransitOutcome, TransitRouteRequest, TransitServiceAreaRequest,
    import_gtfs, import_gtfs_clipped, read_transit_bundle, write_transit_bundle,
};

fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.first().map(String::as_str) {
        Some("import") if args.len() == 5 || args.len() == 6 => {
            let started = Instant::now();
            let options = TransitImportOptions {
                name: std::env::var("BENCH_NAME").unwrap_or_else(|_| "bench".into()),
                source_label: args[1].clone(),
                service_start_date: args[3].clone(),
                service_days: args[4].parse()?,
                realtime_details: std::env::var_os("BENCH_DETAILS").is_some(),
            };
            let bundle = match args.get(5) {
                None => import_gtfs(&args[1], options)?,
                Some(bbox) => {
                    let sides = bbox
                        .split(',')
                        .map(str::parse)
                        .collect::<Result<Vec<f64>, _>>()?;
                    let sides = <[f64; 4]>::try_from(sides.as_slice())
                        .context("the box needs west,south,east,north")?;
                    let clip = GtfsClipOptions {
                        region: Some(GtfsRegion::bbox(sides, DEFAULT_CLIP_BUFFER_M)?),
                        ..GtfsClipOptions::default()
                    };
                    import_gtfs_clipped(&args[1], options, &clip)?.0
                }
            };
            let built = started.elapsed().as_secs_f64();
            print_memory("build");
            write_transit_bundle(&args[2], &bundle)?;
            print_memory("write");
            println!("built in {built:.2}s");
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

/// Resident memory of this process, where the system reports it.
fn print_memory(stage: &str) {
    let Ok(status) = std::fs::read_to_string("/proc/self/status") else {
        return;
    };
    let mib = |name: &str| {
        status
            .lines()
            .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
            .and_then(|value| value.split_whitespace().next()?.parse::<f64>().ok())
            .unwrap_or_default()
            / 1024.0
    };
    println!(
        "memory after {stage}: rss {:.1} MiB (anon {:.1}, file {:.1}), peak {:.1} MiB",
        mib("VmRSS"),
        mib("RssAnon"),
        mib("RssFile"),
        mib("VmHWM")
    );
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
    let started = Instant::now();
    let bundle = Arc::new(read_transit_bundle(&args[0])?);
    println!("read bundle in {:.3}s", started.elapsed().as_secs_f64());
    print_memory("load");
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
        "prepared router over {} connections in {:.3}s",
        bundle.connections.len(),
        started.elapsed().as_secs_f64()
    );
    print_memory("prepare");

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
    let service_area: Option<u32> = flag(args, "--service-area").map(str::parse).transpose()?;
    let mut areas: Vec<TransitServiceAreaRequest> = Vec::new();
    let mut requests = Vec::with_capacity(count);
    for index in 0..count {
        let from = &bundle.stops[served[next() as usize % served.len()]];
        let to = &bundle.stops[served[next() as usize % served.len()]];
        if let Some(max_travel_time_s) = service_area {
            let mut request = serde_json::json!({
                "analysis_id": format!("q{index}"),
                "origins": [{"id": "o", "lon": from.lon + 0.0007, "lat": from.lat + 0.0005}],
                "time": {"datetime": args[1], "arrive_by": arrive_by, "search_window_s": window_s},
                "max_travel_time_s": max_travel_time_s,
                "returns": {"include_stops": true, "include_stop_segments": true, "include_geometry": true},
            });
            merge(&mut request, &patch);
            areas.push(serde_json::from_value(request)?);
            continue;
        }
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

    let mut out = flag(args, "--out")
        .map(std::fs::File::create)
        .transpose()?
        .map(std::io::BufWriter::new);
    let scheduled = |outcome| matches!(outcome, TransitOutcome::Scheduled);
    let (mut latencies, scheduled) = if service_area.is_some() {
        time_queries(&areas, repeat, out.as_mut(), |request| {
            let result = router.execute_service_area(request)?;
            Ok((scheduled(result.outcome), result))
        })?
    } else {
        time_queries(&requests, repeat, out.as_mut(), |request| {
            let result = router.execute_route(request)?;
            Ok((scheduled(result.outcome), result))
        })?
    };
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
    print_memory("queries");
    Ok(())
}

/// The best time of each query in milliseconds, and how many found a service.
fn time_queries<Q, R: serde::Serialize>(
    requests: &[Q],
    repeat: usize,
    mut out: Option<&mut std::io::BufWriter<std::fs::File>>,
    execute: impl Fn(&Q) -> Result<(bool, R)>,
) -> Result<(Vec<f64>, usize)> {
    // Warm the per-radius transfer cache outside the timed loop.
    if let Some(first) = requests.first() {
        execute(first)?;
    }
    let mut latencies = Vec::with_capacity(requests.len());
    let mut scheduled = 0_usize;
    for request in requests {
        let mut best = f64::INFINITY;
        let mut last = None;
        for _ in 0..repeat.max(1) {
            let started = Instant::now();
            let current = execute(request)?;
            best = best.min(started.elapsed().as_secs_f64() * 1e3);
            last = Some(current);
        }
        let (found, result) = last.expect("repeat is at least one");
        scheduled += usize::from(found);
        latencies.push(best);
        if let Some(out) = out.as_deref_mut() {
            serde_json::to_writer(&mut *out, &result)?;
            out.write_all(b"\n")?;
        }
    }
    Ok((latencies, scheduled))
}
