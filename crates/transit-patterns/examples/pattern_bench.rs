//! Compares the two timetable layouts on one feed.
//!
//! ```text
//! pattern_bench import <gtfs> <timetable> [<YYYY-MM-DD> <days>]
//! pattern_bench requests <timetable> <YYYY-MM-DD> <days> <count> <requests.jsonl>
//! pattern_bench run <timetable or connection bundle> <requests.jsonl> [--arrive-by]
//!     [--out results.jsonl]
//! pattern_bench compare <connection bundle> <timetable> <requests.jsonl> [--arrive-by]
//! ```
//!
//! `requests` draws origins, destinations and departure times with a fixed
//! seed. `compare` answers every request with both engines and checks that
//! the best journeys arrive (with `--arrive-by`: depart) at the same time.
//! The pattern engine returns the fewest transfers for that time and the
//! connection engine any number, so a difference in transfers is checked by
//! limiting the connection engine to the transfers of the pattern engine.
//! Connection bundles come from `transit_bench import`.

use std::io::{BufRead, BufReader, BufWriter, Write};
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use netweevil_transit::{
    PreparedTransitRouter, TransitOutcome, TransitRouteRequest, TransitRouteResult,
    read_transit_bundle,
};
use netweevil_transit_patterns::{
    PatternImportOptions, PatternTimetable, PatternTransitRouter, import_gtfs_patterns,
};

fn main() -> Result<()> {
    let args = std::env::args().skip(1).collect::<Vec<_>>();
    match args.first().map(String::as_str) {
        Some("import") if args.len() == 3 || args.len() == 5 => import(&args[1..]),
        Some("requests") if args.len() == 6 => requests(&args[1..]),
        Some("run") if args.len() >= 3 => run(&args[1..]),
        Some("compare") if args.len() >= 4 => compare(&args[1..]),
        _ => bail!("usage: pattern_bench import|requests|run|compare ... (see the file header)"),
    }
}

fn import(args: &[String]) -> Result<()> {
    let started = Instant::now();
    let (timetable, _) = import_gtfs_patterns(
        &args[0],
        &args[1],
        &PatternImportOptions {
            name: "bench".into(),
            source_label: args[0].clone(),
            service_start_date: args.get(2).cloned(),
            service_days: args.get(3).map(|days| days.parse()).transpose()?,
            clip: None,
        },
    )?;
    let summary = timetable.summary();
    let trips = timetable.pattern_trip_count();
    timetable.write(&args[1])?;
    println!(
        "imported {} days from {}: {} stops, {} routes, {} trips, {} patterns, {trips} pattern trips, {} rides in {:.1}s, {} bytes, {}",
        summary.service_days,
        summary.service_start_date,
        summary.stop_count,
        summary.route_count,
        summary.trip_count,
        summary.pattern_count,
        summary.connection_count,
        started.elapsed().as_secs_f64(),
        std::fs::metadata(&args[1])?.len(),
        memory(),
    );
    Ok(())
}

/// Resident memory of this process by kind, and its peak.
fn memory() -> String {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    ["VmHWM", "RssAnon", "RssFile"]
        .iter()
        .filter_map(|key| {
            let line = status.lines().find(|line| line.starts_with(key))?;
            let kilobytes = line.split_whitespace().nth(1)?.parse::<u64>().ok()?;
            Some(format!("{key} {:.1} MB", kilobytes as f64 / 1e3))
        })
        .collect::<Vec<_>>()
        .join(", ")
}

struct Random(u64);

impl Random {
    fn below(&mut self, count: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % count
    }
}

fn requests(args: &[String]) -> Result<()> {
    let timetable = PatternTimetable::open(&args[0])?;
    let days = timetable
        .service_dates()
        .iter()
        .skip_while(|date| **date != args[1])
        .take(args[2].parse()?)
        .collect::<Vec<_>>();
    if days.is_empty() {
        bail!("{} is not a service date of the feed", args[1]);
    }
    let served = (0..timetable.stop_count() as u32)
        .filter(|stop| timetable.stop_is_served(*stop))
        .map(|stop| timetable.stop(stop))
        .collect::<Vec<_>>();
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    let mut out = BufWriter::new(std::fs::File::create(&args[4])?);
    for index in 0..args[3].parse::<u64>()? {
        let from = &served[random.below(served.len() as u64) as usize];
        let mut to = &served[random.below(served.len() as u64) as usize];
        // Two out of three destinations are within about 25 km.
        for _ in 0..if index % 3 == 0 { 0 } else { 2000 } {
            if (from.lon - to.lon).abs() < 0.35 && (from.lat - to.lat).abs() < 0.2 {
                break;
            }
            to = &served[random.below(served.len() as u64) as usize];
        }
        let minute = 5 * 60 + random.below(19 * 60);
        let request = serde_json::json!({
            "route_id": format!("q{index}"),
            "origin": {"id": "o", "lon": from.lon + 0.0007, "lat": from.lat + 0.0005},
            "destination": {"id": "d", "lon": to.lon - 0.0006, "lat": to.lat + 0.0004},
            "time": {
                "datetime": format!(
                    "{}T{:02}:{:02}:00",
                    days[random.below(days.len() as u64) as usize],
                    minute / 60,
                    minute % 60,
                ),
                "search_window_s": 7200 * (1 + random.below(2)),
            },
            "modes": {"max_transfers": 1 + 2 * random.below(3)},
        });
        serde_json::to_writer(&mut out, &request)?;
        out.write_all(b"\n")?;
    }
    out.flush()?;
    Ok(())
}

fn read_requests(path: &str, args: &[String]) -> Result<Vec<TransitRouteRequest>> {
    let arrive_by = args.iter().any(|arg| arg == "--arrive-by");
    BufReader::new(std::fs::File::open(path).with_context(|| format!("opening {path}"))?)
        .lines()
        .map(|line| {
            let mut request: TransitRouteRequest = serde_json::from_str(&line?)?;
            request.time.arrive_by = arrive_by;
            Ok(request)
        })
        .collect()
}

enum Engine {
    Connections(PreparedTransitRouter),
    Patterns(PatternTransitRouter),
}

impl Engine {
    fn load(path: &str) -> Result<Self> {
        let started = Instant::now();
        let engine = match PatternTimetable::open(path) {
            Ok(timetable) => Self::Patterns(PatternTransitRouter::new(Arc::new(timetable))),
            Err(_) => Self::Connections(PreparedTransitRouter::new(Arc::new(read_transit_bundle(
                path,
            )?))),
        };
        println!(
            "loaded {path} in {:.4}s: {}",
            started.elapsed().as_secs_f64(),
            memory()
        );
        Ok(engine)
    }

    fn route(&self, request: &TransitRouteRequest) -> Result<TransitRouteResult> {
        match self {
            Self::Connections(router) => router.execute_route(request),
            Self::Patterns(router) => router.execute_route(request),
        }
    }
}

fn run(args: &[String]) -> Result<()> {
    let requests = read_requests(&args[1], args)?;
    let engine = Engine::load(&args[0])?;
    let mut out = args
        .iter()
        .position(|arg| arg == "--out")
        .and_then(|index| args.get(index + 1))
        .map(std::fs::File::create)
        .transpose()?
        .map(BufWriter::new);
    let started = Instant::now();
    engine.route(&requests[0])?;
    println!(
        "first query {:.2} ms",
        started.elapsed().as_secs_f64() * 1e3
    );
    let mut scheduled = 0;
    let mut times = Vec::with_capacity(requests.len());
    for request in &requests {
        let started = Instant::now();
        let result = engine.route(request)?;
        times.push(started.elapsed().as_secs_f64() * 1e3);
        scheduled += usize::from(result.outcome == TransitOutcome::Scheduled);
        if let Some(out) = out.as_mut() {
            serde_json::to_writer(&mut *out, &result)?;
            out.write_all(b"\n")?;
        }
    }
    times.sort_by(f64::total_cmp);
    let pick = |share: f64| times[((times.len() - 1) as f64 * share) as usize];
    println!(
        "{} queries, {scheduled} scheduled: mean {:.3} ms, p50 {:.3}, p95 {:.3}, p99 {:.3}, max {:.3}; {}",
        times.len(),
        times.iter().sum::<f64>() / times.len() as f64,
        pick(0.5),
        pick(0.95),
        pick(0.99),
        pick(1.0),
        memory()
    );
    Ok(())
}

fn compare(args: &[String]) -> Result<()> {
    let connections = Engine::load(&args[0])?;
    let patterns = Engine::load(&args[1])?;
    let requests = read_requests(&args[2], args)?;
    // Feeds with other first service days count seconds from other instants.
    let time = |result: &TransitRouteResult, arrive_by: bool| {
        let origin_s = result.time_context.time_origin_unix_s;
        let time_s = if arrive_by {
            Some(result.summary.departure_s)
        } else {
            result.summary.arrival_s
        };
        (result.outcome == TransitOutcome::Scheduled)
            .then(|| time_s.map(|time_s| origin_s + i64::from(time_s)))
            .flatten()
    };
    let (mut same, mut scheduled, mut fewer, mut different) = (0, 0, 0, 0);
    for request in &requests {
        let arrive_by = request.time.arrive_by;
        let old = connections.route(request)?;
        let new = patterns.route(request)?;
        let (old_s, new_s) = (time(&old, arrive_by), time(&new, arrive_by));
        let (old_count, new_count) = (old.summary.boarding_count, new.summary.boarding_count);
        scheduled += usize::from(old_s.is_some());
        if old_s == new_s && (old_s.is_none() || old_count == new_count) {
            same += 1;
            continue;
        }
        if old_s == new_s && new_count < old_count {
            let limited = |max_transfers: u8| -> Result<Option<i64>> {
                let mut request = request.clone();
                request.modes.max_transfers = max_transfers;
                Ok(time(&connections.route(&request)?, arrive_by))
            };
            if limited(new_count - 1)? == new_s
                && (new_count < 2 || limited(new_count - 2)? != new_s)
            {
                fewer += 1;
                continue;
            }
        }
        different += 1;
        if different <= 20 {
            println!(
                "DIFFERENT {}: {old_s:?} with {old_count} boardings, patterns {new_s:?} with {new_count}",
                serde_json::to_string(request)?
            );
        }
    }
    println!(
        "{} requests, {scheduled} scheduled: {same} equal, {fewer} at the same time with the fewest transfers where the connection engine returns more, {different} different",
        requests.len()
    );
    Ok(())
}
