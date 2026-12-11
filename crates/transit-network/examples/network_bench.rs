//! Probe for joined feeds and live data.
//!
//! ```text
//! cargo run --release -p netweevil-transit-network --example network_bench -- \
//!     <local datetime> <queries> <bundle>... [--against <bundle>]
//!     [--live <seconds around the request>] [--patch '<json for modes>']
//!     [--service-area <max travel time in seconds>] [--keep-duplicates]
//!     [--request '<json merged into each route request>'] [--out <results.jsonl>]
//! ```
//!
//! It draws seeded pairs of stops and runs each query on the joined feeds.
//! `--against` runs the same queries on one prepared feed and compares the
//! times and the boardings, as for a feed that was split into parts. `--live`
//! makes trip updates with delays for the runs near the request time, and
//! compares the overlay with a router rebuilt from a changed timetable.
//! `--out` writes the results of the joined feeds, so that two builds can be
//! compared byte for byte.

use std::io::Write;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use netweevil_transit::{
    PreparedTransitRouter, TransitBundle, TransitModeOptions, TransitOutcome, TransitPoint,
    TransitRealtimeMode, TransitRouteRequest, TransitRouteResult, TransitServiceAreaRequest,
    read_transit_bundle,
};
use netweevil_transit_network::realtime::proto::{
    FeedEntity, FeedMessage, StopTimeEvent, StopTimeUpdate, TripDescriptor, TripUpdate,
};
use netweevil_transit_network::realtime::{RealtimeMatcher, SourceData};
use netweevil_transit_network::{
    DuplicateRuns, LiveFeed, NetworkFeed, NetworkOptions, NetworkView, TransitNetworks,
};

struct Random(u64);

impl Random {
    fn below(&mut self, limit: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 % limit as u64) as usize
    }
}

fn ms(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1000.0
}

fn load(path: &str) -> Result<Arc<PreparedTransitRouter>> {
    let started = Instant::now();
    let router = PreparedTransitRouter::new(Arc::new(read_transit_bundle(path)?));
    let bundle = router.bundle();
    println!(
        "{path}: feed '{}', {} stops, {} connections, prepared in {:.0} ms",
        bundle.feed_id,
        bundle.stops.len(),
        bundle.connections.len(),
        ms(started)
    );
    Ok(Arc::new(router))
}

fn timed<T>(
    label: &str,
    requests: &[TransitRouteRequest],
    mut run: impl FnMut(&TransitRouteRequest) -> Result<T>,
) -> Result<Vec<T>> {
    // The first round fills the caches.
    for request in requests {
        run(request)?;
    }
    let mut times = Vec::new();
    let mut results = Vec::new();
    for _ in 0..3 {
        results.clear();
        for request in requests {
            let started = Instant::now();
            results.push(run(request)?);
            times.push(ms(started));
        }
    }
    times.sort_by(f64::total_cmp);
    println!(
        "{label}: mean {:.3} ms, median {:.3}, p95 {:.3}",
        times.iter().sum::<f64>() / times.len() as f64,
        times[times.len() / 2],
        times[times.len() * 95 / 100]
    );
    Ok(results)
}

/// The moments of a journey as POSIX times, and its boardings.
fn key(result: &TransitRouteResult) -> Option<(i64, i64, u8)> {
    (result.outcome == TransitOutcome::Scheduled).then(|| {
        let origin = result.time_context.time_origin_unix_s;
        (
            origin + i64::from(result.summary.departure_s),
            origin + i64::from(result.summary.arrival_s.unwrap_or_default()),
            result.summary.boarding_count,
        )
    })
}

fn write<T: serde::Serialize>(
    out: &mut Option<std::io::BufWriter<std::fs::File>>,
    results: &[T],
) -> Result<()> {
    let Some(out) = out else { return Ok(()) };
    for result in results {
        serde_json::to_writer(&mut *out, result)?;
        out.write_all(b"\n")?;
    }
    Ok(())
}

fn main() -> Result<()> {
    let mut args = std::env::args().skip(1).collect::<Vec<_>>();
    let mut flag = |name: &str, has_value: bool| -> Option<String> {
        let at = args.iter().position(|arg| arg == name)?;
        args.remove(at);
        Some(if has_value {
            args.remove(at)
        } else {
            String::new()
        })
    };
    let against = flag("--against", true);
    let live = flag("--live", true);
    let patch = flag("--patch", true);
    let area_s = flag("--service-area", true);
    let request_patch = flag("--request", true);
    let mut out = flag("--out", true)
        .map(std::fs::File::create)
        .transpose()?
        .map(std::io::BufWriter::new);
    let keep = flag("--keep-duplicates", false).is_some();
    ensure!(args.len() >= 3, "usage: see the file header");
    let datetime = args[0].clone();
    let count = args[1].parse::<usize>()?;
    let routers = args[2..]
        .iter()
        .map(|path| load(path))
        .collect::<Result<Vec<_>>>()?;

    let mut modes = serde_json::to_value(TransitModeOptions::default())?;
    if let Some(patch) = patch {
        let patch: serde_json::Map<String, serde_json::Value> = serde_json::from_str(&patch)?;
        modes.as_object_mut().context("modes")?.extend(patch);
    }
    let modes = serde_json::from_value::<TransitModeOptions>(modes)?;

    let request_patch = request_patch
        .map(|patch| serde_json::from_str::<serde_json::Map<_, serde_json::Value>>(&patch))
        .transpose()?
        .unwrap_or_default();

    let mut places = Vec::new();
    for router in &routers {
        let bundle = router.bundle();
        let mut served = vec![false; bundle.stops.len()];
        for connection in &bundle.connections {
            served[connection.from_stop_index as usize] = true;
        }
        places.extend(
            bundle
                .stops
                .iter()
                .zip(served)
                .filter(|(_, served)| *served)
                .map(|(stop, _)| (stop.lon, stop.lat)),
        );
    }
    places.sort_by(|a, b| a.partial_cmp(b).expect("finite"));
    places.dedup();
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let mut point = |id: &str| {
        let (lon, lat) = places[random.below(places.len())];
        TransitPoint {
            id: id.into(),
            lon: lon + 0.0007,
            lat: lat + 0.0004,
            z: None,
            site_id: None,
            level: None,
            poi: None,
            space: None,
        }
    };
    let requests = |arrive_by: bool, pairs: &[(TransitPoint, TransitPoint)]| {
        pairs
            .iter()
            .map(|(origin, destination)| {
                let mut request = serde_json::json!({
                    "route_id": "probe",
                    "origin": origin,
                    "destination": destination,
                    "time": {"datetime": datetime, "arrive_by": arrive_by, "search_window_s": 7200},
                    "modes": modes,
                });
                request
                    .as_object_mut()
                    .context("request")?
                    .extend(request_patch.clone());
                serde_json::from_value(request).map_err(Into::into)
            })
            .collect::<Result<Vec<TransitRouteRequest>>>()
    };
    let pairs = (0..count)
        .map(|_| (point("origin"), point("destination")))
        .collect::<Vec<_>>();

    let networks = TransitNetworks::new();
    let mut options = NetworkOptions::new(0);
    if keep {
        options.duplicates = DuplicateRuns::Keep;
    }
    let feeds = || {
        routers
            .iter()
            .map(|router| NetworkFeed::scheduled(Arc::clone(router)))
            .collect::<Vec<_>>()
    };
    let started = Instant::now();
    let view = networks.view(feeds(), &options)?;
    println!("joined {} feeds in {:.1} ms", routers.len(), ms(started));
    let started = Instant::now();
    let links = view.link_count(&modes)?;
    println!(
        "{links} links between feeds in {:.1} ms; {} bytes beside the feeds",
        ms(started),
        view.bytes()
    );
    let started = Instant::now();
    let again = networks.view(feeds(), &options)?;
    again.link_count(&modes)?;
    println!("the same network again in {:.3} ms", ms(started));
    if routers.len() > 1 {
        // One feed imported again: only its pairs are new.
        let mut changed = feeds();
        changed[0].router = Arc::new(PreparedTransitRouter::new(routers[0].shared_bundle()));
        let started = Instant::now();
        networks.view(changed, &options)?.link_count(&modes)?;
        println!("joined with one feed replaced in {:.1} ms", ms(started));
    }

    let one = against.as_deref().map(load).transpose()?;
    for arrive_by in [false, true] {
        let label = if arrive_by { "arrive-by" } else { "depart-at" };
        let requests = requests(arrive_by, &pairs)?;
        let joined = timed(&format!("{label}, joined"), &requests, |request| {
            view.execute_route(request, None)
        })?;
        write(&mut out, &joined)?;
        let Some(one) = &one else { continue };
        let single = timed(&format!("{label}, one feed"), &requests, |request| {
            one.execute_route(request)
        })?;
        let different = joined
            .iter()
            .zip(&single)
            .filter(|(a, b)| key(a) != key(b))
            .collect::<Vec<_>>();
        println!(
            "{label}: {} of {} journeys differ; {} found",
            different.len(),
            joined.len(),
            single.iter().filter(|result| key(result).is_some()).count()
        );
        for (a, b) in different.iter().take(5) {
            println!("  joined {:?}, one feed {:?}", key(a), key(b));
        }
    }
    if let Some(area_s) = area_s {
        let areas = pairs
            .iter()
            .take(20)
            .map(|(origin, _)| {
                serde_json::from_value(serde_json::json!({
                    "analysis_id": "probe", "catchment_mode": "stops", "origins": [origin],
                    "time": {"datetime": datetime, "arrive_by": false, "search_window_s": 7200},
                    "max_travel_time_s": area_s.parse::<u32>()?, "modes": modes,
                }))
                .map_err(Into::into)
            })
            .collect::<Result<Vec<TransitServiceAreaRequest>>>()?;
        let time = |label: &str, run: &dyn Fn(&TransitServiceAreaRequest) -> Result<usize>| {
            let mut counts = Vec::new();
            for area in &areas {
                counts.push(run(area)?);
            }
            let started = Instant::now();
            for _ in 0..3 {
                for area in &areas {
                    run(area)?;
                }
            }
            println!(
                "service area, {label}: mean {:.2} ms, {} stops",
                ms(started) / (areas.len() * 3) as f64,
                counts.iter().sum::<usize>()
            );
            anyhow::Ok(())
        };
        if out.is_some() {
            let results = areas
                .iter()
                .map(|area| view.execute_service_area(area, None))
                .collect::<Result<Vec<_>>>()?;
            write(&mut out, &results)?;
        }
        time("joined", &|area| {
            Ok(view.execute_service_area(area, None)?.stops.len())
        })?;
        if let Some(one) = &one {
            time("one feed", &|area| {
                Ok(one.execute_service_area(area)?.stops.len())
            })?;
        }
    }
    if let Some(around_s) = live {
        let requests = requests(false, &pairs)?;
        live_probe(
            &networks,
            &routers,
            &view,
            around_s.parse()?,
            &requests,
            options,
            &mut out,
        )?;
    }
    Ok(())
}

fn live_probe(
    networks: &TransitNetworks,
    routers: &[Arc<PreparedTransitRouter>],
    view: &NetworkView,
    around_s: u32,
    requests: &[TransitRouteRequest],
    mut options: NetworkOptions,
    out: &mut Option<std::io::BufWriter<std::fs::File>>,
) -> Result<()> {
    let now = view.network().request_unix_s(&requests[0].time.datetime)?;
    options.now_unix_s = now;
    options.realtime = TransitRealtimeMode::Auto;
    let mut feeds = Vec::new();
    for router in routers {
        let started = Instant::now();
        let matcher = RealtimeMatcher::new(Arc::clone(router))?;
        println!("matcher ready in {:.1} ms", ms(started));
        let lookup = matcher.lookup();
        let bundle = router.bundle();
        let at_s = (now - bundle.time_origin_unix_s) as u32;
        let mut entities = Vec::new();
        for trip in 0..bundle.trips.len() as u32 {
            for run in lookup.runs(trip) {
                if run.start_s.abs_diff(at_s) > around_s {
                    continue;
                }
                let delay = (run.run % 7) as i32 * 60 - 60;
                entities.push(FeedEntity {
                    id: run.run.to_string(),
                    trip_update: Some(TripUpdate {
                        trip: TripDescriptor {
                            trip_id: Some(bundle.trips[trip as usize].trip_id.clone()),
                            start_date: Some(
                                bundle.service_dates[run.date as usize].replace('-', ""),
                            ),
                            ..Default::default()
                        },
                        stop_times: lookup
                            .sequences(trip)
                            .iter()
                            .map(|sequence| StopTimeUpdate {
                                stop_sequence: Some(*sequence),
                                departure: Some(StopTimeEvent {
                                    delay: Some(delay),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .collect(),
                        ..Default::default()
                    }),
                    ..Default::default()
                });
            }
        }
        let bytes = FeedMessage {
            version: "2.0".into(),
            timestamp: Some(now as u64),
            entities,
            ..Default::default()
        }
        .encode();
        let started = Instant::now();
        let mut source = SourceData::default();
        source.apply(FeedMessage::decode(&bytes)?, now);
        let decoded = ms(started);
        let started = Instant::now();
        let snapshot = matcher.snapshot(None, &[&source], now, 300)?;
        println!(
            "snapshot of {} runs ({} bytes of data): decode {decoded:.1} ms, match and build {:.1} ms, {} bytes; {:?}",
            snapshot.overlay().runs().len(),
            bytes.len(),
            ms(started),
            snapshot.bytes(),
            snapshot.report()
        );
        feeds.push(NetworkFeed {
            router: Arc::clone(router),
            edits: None,
            live: LiveFeed::Snapshot(Arc::new(snapshot)),
        });
    }
    let started = Instant::now();
    let live = networks.view(feeds.clone(), &options)?;
    println!("joined with live data in {:.2} ms", ms(started));
    let overlaid = timed("depart-at, overlay", requests, |request| {
        live.execute_route(request, None)
    })?;
    write(out, &overlaid)?;
    if let ([router], [feed]) = (routers, feeds.as_slice()) {
        let LiveFeed::Snapshot(snapshot) = &feed.live else {
            unreachable!("made above")
        };
        // The other design: a timetable with the changes in place.
        let started = Instant::now();
        let overlay = snapshot.overlay();
        let bundle = router.bundle();
        let mut connections = bundle
            .connections
            .iter()
            .filter(|row| !overlay.hidden_runs().contains(row.run_index))
            .copied()
            .collect::<Vec<_>>();
        for (run_index, run) in overlay.runs() {
            for pair in run.calls.windows(2) {
                connections.push(netweevil_transit::TransitConnection {
                    trip_index: run.trip,
                    run_index: *run_index,
                    pickup_allowed: pair[0].pickup_allowed,
                    drop_off_allowed: pair[1].drop_off_allowed,
                    route_index: overlay.trip(run.trip).route_index,
                    from_stop_index: pair[0].stop,
                    to_stop_index: pair[1].stop,
                    departure_s: pair[0].departure_s,
                    arrival_s: pair[1].arrival_s,
                });
            }
        }
        connections.sort_by_key(|row| row.departure_s);
        let rows = connections.len() * size_of::<netweevil_transit::TransitConnection>();
        let rebuilt = PreparedTransitRouter::new(Arc::new(TransitBundle {
            connections,
            ..copy_without_connections(bundle)
        }));
        rebuilt.timetable_shape();
        println!(
            "router rebuilt in {:.0} ms; its connections alone are {rows} bytes",
            ms(started)
        );
        let plain = timed("depart-at, rebuilt", requests, |request| {
            rebuilt.execute_route(request)
        })?;
        let different = overlaid
            .iter()
            .zip(&plain)
            .filter(|(a, b)| key(a) != key(b));
        println!("{} journeys differ", different.count());
    }
    Ok(())
}

fn copy_without_connections(bundle: &TransitBundle) -> TransitBundle {
    TransitBundle {
        schema_version: bundle.schema_version,
        feed_id: bundle.feed_id.clone(),
        source_label: bundle.source_label.clone(),
        service_dates: bundle.service_dates.clone(),
        agency_timezone: bundle.agency_timezone.clone(),
        time_origin_unix_s: bundle.time_origin_unix_s,
        stops: bundle.stops.clone(),
        routes: bundle.routes.clone(),
        trips: bundle.trips.clone(),
        shapes: Vec::new(),
        connections: Vec::new(),
        transfer_rules: bundle.transfer_rules.clone(),
        import_diagnostics: Vec::new(),
        fares: None,
        details: None,
    }
}
