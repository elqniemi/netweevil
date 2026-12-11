//! Edits on a small feed: bus 1 runs A-B-C-D and back, tram 2 runs D-E-F. The
//! stops are 670 m apart. The window is the week from Monday 2026-05-11.

mod exchange;
mod lines;
mod stack;
mod trips;

use std::collections::BTreeMap;
use std::sync::Arc;

use netweevil_transit::internals::{GtfsFiles, build_bundle_from_files};
use netweevil_transit::{PreparedTransitRouter, TransitBundle, TransitImportOptions};
use serde_json::{Value, json};

use crate::*;

pub(crate) const MONDAY: usize = 0;
pub(crate) const SUNDAY: usize = 6;

/// `route;service;trip;direction;start;stops`, with 2 minutes between stops
/// and half a minute at each.
const TRIPS: &str = "1;WK;a1;0;07:00;A B C D
1;WK;a2;0;07:30;A B C D
1;WK;a3;0;08:00;A B C D
1;WK;a4;0;09:00;A B C D
1;SU;s1;0;10:00;A B C D
1;WK;b1;1;07:10;D C B2 A
1;WK;b2;1;08:10;D C B2 A
2;WK;t1;0;07:10;D E F
2;WK;t2;0;08:12;D E F";

pub(crate) fn files(trips: &str) -> GtfsFiles {
    let mut stops = String::from("stop_id,stop_name,stop_lat,stop_lon,zone_id\n");
    for (index, stop) in ["A", "B", "C", "D", "E", "F"].iter().enumerate() {
        stops += &format!("{stop},Stop {stop},53.0,6.0{index},z{index}\n");
    }
    stops += "B2,Stop B,53.0003,6.01,z1\n";
    let mut trip_rows = String::from("route_id,service_id,trip_id,trip_headsign,direction_id\n");
    let mut times = String::from("trip_id,arrival_time,departure_time,stop_id,stop_sequence\n");
    for trip in trips.lines() {
        let fields = trip.split(';').collect::<Vec<_>>();
        let [route, service, trip, direction, start, calls] = fields[..] else {
            panic!("{trip}");
        };
        let calls = calls.split(' ').collect::<Vec<_>>();
        trip_rows += &format!(
            "{route},{service},{trip},{},{direction}\n",
            calls[calls.len() - 1]
        );
        let mut time_s = crate::days::parse_time(start).unwrap();
        for (index, stop) in calls.iter().enumerate() {
            let dwell_s = if index == 0 || index + 1 == calls.len() {
                0
            } else {
                30
            };
            let clock = crate::days::clock;
            times += &format!(
                "{trip},{},{},{stop},{}\n",
                clock(time_s),
                clock(time_s + dwell_s),
                index + 1
            );
            time_s += dwell_s + 120;
        }
    }
    let mut files = GtfsFiles::default();
    for (name, text) in [
        (
            "agency.txt",
            "agency_id,agency_name,agency_url,agency_timezone\nAG,Agency,https://example.invalid,Europe/Amsterdam\nTR,Tram,https://example.invalid,Europe/Amsterdam\n",
        ),
        ("stops.txt", &stops),
        (
            "routes.txt",
            "route_id,agency_id,route_short_name,route_long_name,route_type\n1,AG,1,Bus one,3\n2,TR,2,Tram two,0\n",
        ),
        (
            "calendar.txt",
            "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\nWK,1,1,1,1,1,0,0,20260101,20261231\nSU,0,0,0,0,0,0,1,20260101,20261231\n",
        ),
        ("trips.txt", &trip_rows),
        ("stop_times.txt", &times),
        (
            "fare_attributes.txt",
            "fare_id,price,currency_type,payment_method,transfers\nbus,2.00,EUR,0,0\n",
        ),
        ("fare_rules.txt", "fare_id,route_id\nbus,1\n"),
    ] {
        files.insert(name, text.to_owned());
    }
    files
}

pub(crate) fn options(feed_id: &str) -> TransitImportOptions {
    TransitImportOptions {
        name: feed_id.into(),
        source_label: "fixture".into(),
        service_start_date: "2026-05-11".into(),
        service_days: 7,
        realtime_details: true,
    }
}

pub(crate) fn prepared(bundle: TransitBundle) -> Arc<PreparedTransitRouter> {
    Arc::new(PreparedTransitRouter::new(Arc::new(bundle)))
}

pub(crate) fn feed_of(trips: &str) -> Arc<PreparedTransitRouter> {
    prepared(build_bundle_from_files(files(trips), options("feed")).unwrap())
}

pub(crate) fn feed() -> Arc<PreparedTransitRouter> {
    feed_of(TRIPS)
}

pub(crate) fn edit(changes: Value) -> TransitEdit {
    TransitEdit::from_value(&json!({"edit_id": "e", "changes": changes})).unwrap()
}

pub(crate) fn apply_one(edit: &TransitEdit) -> EditedFeeds {
    apply(
        &[EditLayer {
            edit,
            variant: None,
        }],
        &[feed()],
        None,
    )
    .unwrap()
}

/// The feed with the edits, as a feed of its own.
pub(crate) fn built(edited: &mut EditedFeeds) -> TransitBundle {
    let feed = edited.overlays().unwrap().remove(0);
    match feed.overlay {
        Some(overlay) => overlay.merged_bundle("feed"),
        None => feed.router.bundle().clone(),
    }
}

/// The trips of a route on one day as `A07:00 B07:02-07:02:30 C07:05`.
pub(crate) fn timetable(bundle: &TransitBundle, route_id: &str, day: usize) -> Vec<String> {
    let route = bundle
        .routes
        .iter()
        .position(|route| route.route_id == route_id);
    let Some(route) = route.map(|route| route as u32) else {
        return Vec::new();
    };
    let clock = |time_s: u32| {
        let text = crate::days::clock(time_s - day as u32 * 86_400);
        text.strip_suffix(":00").map_or(text.clone(), str::to_owned)
    };
    let mut runs = BTreeMap::<u32, Vec<_>>::new();
    for connection in bundle
        .connections
        .iter()
        .filter(|row| row.route_index == route)
    {
        runs.entry(connection.run_index)
            .or_default()
            .push(connection);
    }
    let mut rows = Vec::new();
    for run in runs.into_values() {
        if run[0].departure_s as usize / 86_400 != day {
            continue;
        }
        let name = |stop: u32| &bundle.stops[stop as usize].stop_id;
        let mut row = format!(
            "{}{}",
            name(run[0].from_stop_index),
            clock(run[0].departure_s)
        );
        for (index, ride) in run.iter().enumerate() {
            row += &format!(" {}{}", name(ride.to_stop_index), clock(ride.arrival_s));
            if let Some(next) = run.get(index + 1)
                && next.departure_s != ride.arrival_s
            {
                row += &format!("-{}", clock(next.departure_s));
            }
        }
        rows.push((run[0].departure_s, row));
    }
    rows.sort();
    rows.into_iter().map(|(_, row)| row).collect()
}

/// The timetable of a route after one edit.
pub(crate) fn after(changes: Value, route_id: &str, day: usize) -> Vec<String> {
    let edit = edit(changes);
    let mut edited = apply_one(&edit);
    let problems = edited
        .report()
        .issues
        .iter()
        .filter(|issue| issue.severity == Severity::Error);
    assert_eq!(problems.count(), 0, "{:?}", edited.report().issues);
    timetable(&built(&mut edited), route_id, day)
}

/// The first stops and times only.
pub(crate) fn starts(rows: &[String]) -> Vec<&str> {
    rows.iter()
        .map(|row| row.split(' ').next().unwrap())
        .collect()
}

pub(crate) fn codes(report: &EditReport) -> Vec<&str> {
    report
        .issues
        .iter()
        .map(|issue| issue.code.as_str())
        .collect()
}
