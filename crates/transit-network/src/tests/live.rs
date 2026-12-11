use std::sync::Mutex;
use std::time::Duration;

use super::*;
use crate::realtime::proto::{
    Alert, EntitySelector, FeedEntity, FeedMessage, StopRelationship, StopTimeEvent,
    StopTimeUpdate, TimeRange, Translation, TripDescriptor, TripProperties, TripRelationship,
    TripUpdate,
};
use crate::realtime::{
    Conditional, LiveData, RealtimeMatcher, RealtimeSnapshot, RealtimeSource, SourceData,
    SourceResponse,
};

fn delayed(stop_id: &str, delay_s: i32) -> StopTimeUpdate {
    let event = Some(StopTimeEvent {
        delay: Some(delay_s),
        ..Default::default()
    });
    StopTimeUpdate {
        stop_id: Some(stop_id.into()),
        arrival: event,
        departure: event,
        ..Default::default()
    }
}

fn at(stop_id: &str, time_s: u32) -> StopTimeUpdate {
    let event = Some(StopTimeEvent {
        time: Some(MIDNIGHT + i64::from(time_s)),
        ..Default::default()
    });
    StopTimeUpdate {
        stop_id: Some(stop_id.into()),
        arrival: event,
        departure: event,
        ..Default::default()
    }
}

fn special(stop_id: &str, relationship: StopRelationship) -> StopTimeUpdate {
    StopTimeUpdate {
        stop_id: Some(stop_id.into()),
        relationship,
        ..Default::default()
    }
}

fn update(
    trip_id: &str,
    relationship: TripRelationship,
    stop_times: Vec<StopTimeUpdate>,
) -> TripUpdate {
    TripUpdate {
        trip: TripDescriptor {
            trip_id: Some(trip_id.into()),
            start_date: Some("20260511".into()),
            relationship,
            ..Default::default()
        },
        stop_times,
        ..Default::default()
    }
}

/// An update with delays at stops of a trip on the first day.
pub(super) fn trip_update(
    trip_id: &str,
    relationship: TripRelationship,
    delays: &[(&str, i32)],
) -> TripUpdate {
    let stops = delays.iter().map(|(stop, delay_s)| delayed(stop, *delay_s));
    update(trip_id, relationship, stops.collect())
}

fn source(updates: Vec<TripUpdate>, alerts: Vec<Alert>, time_s: u32) -> SourceData {
    let updates = updates.into_iter().map(|update| FeedEntity {
        trip_update: Some(update),
        ..Default::default()
    });
    let alerts = alerts.into_iter().map(|alert| FeedEntity {
        alert: Some(alert),
        ..Default::default()
    });
    let mut entities = updates.chain(alerts).collect::<Vec<_>>();
    for (number, entity) in entities.iter_mut().enumerate() {
        entity.id = number.to_string();
    }
    let now = MIDNIGHT + i64::from(time_s);
    let message = FeedMessage {
        version: "2.0".into(),
        timestamp: Some(now as u64),
        entities,
        ..Default::default()
    };
    let mut source = SourceData::default();
    // Through the bytes, as from a server.
    source.apply(FeedMessage::decode(&message.encode()).unwrap(), now);
    source
}

pub(super) fn snapshot(
    router: &Arc<PreparedTransitRouter>,
    edits: Option<&Arc<FeedOverlay>>,
    updates: Vec<TripUpdate>,
    time_s: u32,
) -> Arc<RealtimeSnapshot> {
    let source = source(updates, Vec::new(), time_s);
    let now = MIDNIGHT + i64::from(time_s);
    let matcher = RealtimeMatcher::new(Arc::clone(router)).unwrap();
    Arc::new(matcher.snapshot(edits, &[&source], now, 300).unwrap())
}

fn with_live(
    feeds: Vec<(&Arc<PreparedTransitRouter>, Option<Arc<RealtimeSnapshot>>)>,
    mode: TransitRealtimeMode,
    now_s: u32,
) -> NetworkView {
    let mut options = NetworkOptions::new(MIDNIGHT + i64::from(now_s));
    options.realtime = mode;
    let feeds = feeds
        .into_iter()
        .map(|(router, snapshot)| NetworkFeed {
            router: Arc::clone(router),
            edits: None,
            live: snapshot.map_or_else(
                || LiveFeed::Missing("the feed has no realtime source".into()),
                LiveFeed::Snapshot,
            ),
        })
        .collect();
    TransitNetworks::new().view(feeds, &options).unwrap()
}

/// The feed with the updates of 08:00.
fn live(router: &Arc<PreparedTransitRouter>, updates: Vec<TripUpdate>) -> NetworkView {
    let snapshot = snapshot(router, None, updates, hm(8, 0));
    with_live(
        vec![(router, Some(snapshot))],
        TransitRealtimeMode::Auto,
        hm(8, 0),
    )
}

/// A line A -> B -> C -> D with a run every ten minutes from 08:10, two
/// minutes between stops.
fn busy_line() -> Arc<PreparedTransitRouter> {
    let mut trips = Vec::new();
    let mut rows = Vec::new();
    for run in 0..4 {
        trips.push(format!("R,WEEK,T{run},D"));
        for (position, stop) in ["A", "B", "C", "D"].iter().enumerate() {
            let time = format!("08:{:02}:00", 10 + run * 10 + position * 2);
            rows.push(format!(
                "T{run},{time},{time},{stop},{}",
                position * 10 + 10
            ));
        }
    }
    load(
        "bus",
        feed(
            &[
                "A,A,53.0,6.0",
                "B,B,53.0,6.01",
                "C,C,53.0,6.02",
                "D,D,53.0,6.03",
            ],
            &["R,1,Line 1,3"],
            &lines_of(&trips),
            &lines_of(&rows),
        ),
    )
}

const SCHEDULED: TripRelationship = TripRelationship::Scheduled;

#[test]
fn a_skipped_stop_is_passed_and_the_delay_goes_on() {
    let router = busy_line();
    let updates = vec![update(
        "T0",
        SCHEDULED,
        vec![delayed("B", 60), special("C", StopRelationship::Skipped)],
    )];
    let view = live(&router, updates);
    // To C the rider needs the next run.
    let to_c = route(&view, &depart_at(hm(8, 5)));
    assert_eq!(to_c.summary.arrival_s, Some(hm(8, 24)));
    assert_eq!(rides(&to_c.legs).last().unwrap().0, "T1");
    let mut request = depart_at(hm(8, 5));
    request.destination = point("dest", 6.03);
    let to_d = route(&view, &request);
    assert_eq!(rides(&to_d.legs), [("T0", hm(8, 10), hm(8, 17))]);
    let leg = to_d.legs[1].realtime.as_deref().unwrap();
    assert_eq!(leg.arrival_delay_s, Some(60));
    assert_eq!(leg.scheduled_arrival_s, Some(hm(8, 16)));
    assert_eq!(leg.departure_delay_s, Some(0));
    assert!(to_d.realtime.unwrap().used);
}

#[test]
fn a_run_can_be_later_than_the_next_one_and_earlier_than_planned() {
    let router = busy_line();
    // T0 leaves A at 08:25, after T1.
    let late = live(&router, vec![trip_update("T0", SCHEDULED, &[("A", 900)])]);
    for request in [depart_at(hm(8, 5)), arrive_by(hm(8, 26))] {
        let result = route(&late, &request);
        assert_eq!(rides(&result.legs), [("T1", hm(8, 20), hm(8, 24))]);
    }
    let after = route(&late, &depart_at(hm(8, 22)));
    assert_eq!(rides(&after.legs), [("T0", hm(8, 25), hm(8, 29))]);
    // T1 comes to A two minutes early: a rider at 08:19 misses it.
    let early = live(&router, vec![trip_update("T1", SCHEDULED, &[("A", -120)])]);
    let result = route(&early, &depart_at(hm(8, 19)));
    assert_eq!(rides(&result.legs), [("T2", hm(8, 30), hm(8, 34))]);
    let result = route(&early, &depart_at(hm(8, 12)));
    assert_eq!(rides(&result.legs), [("T1", hm(8, 18), hm(8, 22))]);
    assert_eq!(
        result.legs[1]
            .realtime
            .as_deref()
            .unwrap()
            .departure_delay_s,
        Some(-120)
    );
}

#[test]
fn known_times_bound_the_stops_before_them_and_no_data_ends_a_delay() {
    let router = busy_line();
    let mut updates = vec![update(
        "T0",
        SCHEDULED,
        // Expected at C before its planned time at B.
        vec![at("C", hm(8, 11))],
    )];
    updates.push(update(
        "T1",
        SCHEDULED,
        vec![delayed("A", 60), special("C", StopRelationship::NoData)],
    ));
    let snapshot = snapshot(&router, None, updates, hm(8, 0));
    let times = |run: u32| {
        snapshot.overlay().runs()[&run]
            .calls
            .iter()
            .map(|call| (call.arrival_s, call.departure_s))
            .collect::<Vec<_>>()
    };
    let same = |minute: u32| (hm(8, minute), hm(8, minute));
    // The delay of C carries to D.
    assert_eq!(times(0), [same(10), same(11), same(11), same(13)]);
    // Three days, so the runs of T1 follow the three of T0.
    assert_eq!(times(3), [same(21), same(23), same(24), same(26)]);
}

#[test]
fn a_delay_breaks_one_transfer_and_makes_another_one_possible() {
    // `two_line_feed` with a later second train, and an earlier one that the
    // plan does not reach.
    let router = load(
        "rail",
        feed(
            &[
                "A,A,53.0,6.0",
                "B1,Platform 1,53.0,6.01",
                "B2,Platform 2,53.0,6.0101",
                "C,C,53.0,6.02",
            ],
            &["R1,1,Line 1,1", "R2,2,Line 2,1"],
            &["R1,WEEK,T1,B1", "R2,WEEK,E,C", "R2,WEEK,M,C", "R2,WEEK,L,C"],
            &[
                "T1,08:05:00,08:05:00,A,1",
                "T1,08:10:00,08:10:00,B1,2",
                "E,08:09:00,08:09:00,B2,1",
                "E,08:19:00,08:19:00,C,2",
                "M,08:15:00,08:15:00,B2,1",
                "M,08:25:00,08:25:00,C,2",
                "L,08:40:00,08:40:00,B2,1",
                "L,08:50:00,08:50:00,C,2",
            ],
        ),
    );
    let trips = |updates: Vec<TripUpdate>, arrive: Option<u32>| {
        let request = arrive.map_or(depart_at(hm(8, 0)), arrive_by);
        let result = route(&live(&router, updates), &request);
        rides(&result.legs)
            .iter()
            .map(|ride| ride.0.to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(trips(vec![], None), ["T1", "M"]);
    let late = || vec![trip_update("T1", SCHEDULED, &[("B1", 360)])];
    assert_eq!(trips(late(), None), ["T1", "L"]);
    assert_eq!(trips(late(), Some(hm(8, 55))), ["T1", "L"]);
    let held = || vec![trip_update("E", SCHEDULED, &[("B2", 300)])];
    assert_eq!(trips(held(), None), ["T1", "E"]);
    assert_eq!(trips(held(), Some(hm(8, 24))), ["T1", "E"]);
}

#[test]
fn cancelled_runs_are_reported_and_deleted_ones_are_not() {
    let router = busy_line();
    for (relationship, reported) in [
        (TripRelationship::Canceled, 1),
        (TripRelationship::Deleted, 0),
    ] {
        let view = live(&router, vec![trip_update("T0", relationship, &[])]);
        let result = route(&view, &depart_at(hm(8, 5)));
        assert_eq!(rides(&result.legs), [("T1", hm(8, 20), hm(8, 24))]);
        let cancelled = result.realtime.unwrap().cancellations;
        assert_eq!(cancelled.len(), reported);
        if let Some(run) = cancelled.first() {
            assert_eq!(
                (run.trip_id.as_str(), run.scheduled_departure_s),
                ("T0", hm(8, 10))
            );
        }
        // It runs on the next day.
        let tomorrow = route(&view, &route_request("2026-05-12T08:05", false));
        assert_eq!(rides(&tomorrow.legs)[0].0, "T0");
    }
}

#[test]
fn added_duplicated_and_replacement_trips_can_be_taken() {
    let router = busy_line();
    let mut added = update(
        "EXTRA",
        TripRelationship::New,
        vec![at("A", hm(8, 6)), at("C", hm(8, 9))],
    );
    added.trip.route_id = Some("R".into());
    let mut copy = update("T3", TripRelationship::Duplicated, vec![]);
    copy.properties = TripProperties {
        trip_id: Some("T3-copy".into()),
        start_date: Some("20260511".into()),
        start_time: Some("08:13:00".into()),
        ..Default::default()
    };
    let replaced = update(
        "T1",
        TripRelationship::Replacement,
        vec![at("A", hm(8, 20)), at("D", hm(8, 23)), at("C", hm(8, 27))],
    );
    let mut unknown = added.clone();
    unknown.trip.route_id = Some("R9".into());
    unknown.trip.trip_id = Some("OTHER".into());
    let updates = vec![added, copy, replaced, unknown];
    let view = live(&router, updates.clone());
    let take = |from_s: u32| {
        let result = route(&view, &depart_at(from_s));
        let ride = rides(&result.legs)[0];
        let live = result.legs[1].realtime.as_deref().unwrap();
        (ride.0.to_owned(), ride.1, ride.2, live.status)
    };
    let (new, changed) = (TransitRunStatus::Added, TransitRunStatus::Replaced);
    assert_eq!(take(hm(8, 0)), ("EXTRA".into(), hm(8, 6), hm(8, 9), new));
    assert_eq!(
        take(hm(8, 11)),
        ("T3-copy".into(), hm(8, 13), hm(8, 17), new)
    );
    assert_eq!(
        take(hm(8, 15)),
        ("T1".into(), hm(8, 20), hm(8, 27), changed)
    );
    let report = snapshot(&router, None, updates, hm(8, 0)).report().clone();
    assert_eq!((report.matched, report.added), (3, 2));
    assert_eq!(report.unmatched["unknown_route"], 1);
}

#[test]
fn an_update_without_a_date_after_midnight_is_of_the_day_before() {
    // Leaves at 24:10 of the service day and at 00:10 of the calendar day.
    let router = load(
        "night",
        feed(
            &["A,A,53.0,6.0", "C,C,53.0,6.02"],
            &["R,N,Night,3"],
            &["R,WEEK,N,C"],
            &["N,24:10:00,24:10:00,A,1", "N,24:30:00,24:30:00,C,2"],
        ),
    );
    let match_at = |stops: Vec<StopTimeUpdate>, now_s: u32| {
        let mut update = update("N", SCHEDULED, stops);
        update.trip.start_date = None;
        let snapshot = snapshot(&router, None, vec![update], now_s);
        snapshot
            .overlay()
            .runs()
            .keys()
            .copied()
            .collect::<Vec<_>>()
    };
    let day = 24 * 3600;
    // 00:15 on Tuesday: the run of Monday is on its way.
    assert_eq!(match_at(vec![delayed("A", 60)], day + hm(0, 15)), [0]);
    // 00:15 on Wednesday: the run of Tuesday.
    assert_eq!(match_at(vec![delayed("A", 60)], 2 * day + hm(0, 15)), [1]);
    // A time in the update counts more than the time of the data.
    assert_eq!(match_at(vec![at("C", 2 * day + hm(0, 32))], day), [1]);
}

#[test]
fn frequency_trips_are_matched_by_their_start_time() {
    let router = load("metro", frequency_feed());
    let at_start = |start_time: &str| {
        let mut update = trip_update("T1", SCHEDULED, &[("A", 120)]);
        update.trip.start_time = Some(start_time.into());
        let snapshot = snapshot(&router, None, vec![update], hm(8, 0));
        snapshot
            .overlay()
            .runs()
            .keys()
            .copied()
            .collect::<Vec<_>>()
    };
    assert_eq!(at_start("08:10:00"), [1]);
    // `exact_times` is 0: the nearest start counts.
    assert_eq!(at_start("08:13:00"), [1]);
    assert_eq!(at_start("09:30:00"), Vec::<u32>::new());
    let mut by_route = trip_update("", SCHEDULED, &[("A", 120)]);
    by_route.trip.trip_id = None;
    by_route.trip.route_id = Some("M".into());
    by_route.trip.start_time = Some("08:20:00".into());
    let snapshot = snapshot(&router, None, vec![by_route], hm(8, 0));
    assert_eq!(
        snapshot
            .overlay()
            .runs()
            .keys()
            .copied()
            .collect::<Vec<_>>(),
        [2]
    );
}

#[test]
fn a_run_that_clipping_shortened_keeps_its_sequence_numbers() {
    let files = {
        // T1 of a longer line whose first two stops are not in the feed.
        let mut files = line_feed();
        files.insert(
            "stop_times.txt",
            stop_times(&[
                "T1,08:10:00,08:10:30,A,30",
                "T1,08:15:00,08:15:30,B,40",
                "T1,08:20:00,08:20:00,C,50",
            ]),
        );
        files
    };
    let router = load("clipped", files);
    let by_sequence = |sequence: u32, stop_id: Option<&str>, delay_s: i32| StopTimeUpdate {
        stop_sequence: Some(sequence),
        stop_id: stop_id.map(str::to_owned),
        ..delayed("", delay_s)
    };
    let times = |stops: Vec<StopTimeUpdate>| {
        let snapshot = snapshot(
            &router,
            None,
            vec![update("T1", SCHEDULED, stops)],
            hm(8, 0),
        );
        let arrivals = snapshot.overlay().runs().get(&0).map(|run| {
            run.calls
                .iter()
                .map(|call| call.arrival_s)
                .collect::<Vec<_>>()
        });
        (arrivals, snapshot.report().unmatched_stop_updates)
    };
    // Two minutes late at a stop that was taken out, on time again at C.
    let (arrivals, missed) = times(vec![
        by_sequence(20, Some("GONE"), 120),
        by_sequence(50, Some("C"), 0),
    ]);
    assert_eq!(arrivals.unwrap(), [hm(8, 12) + 30, hm(8, 17), hm(8, 20)]);
    assert_eq!(missed, 0);
    // A number that is of another stop is not used; the stop id is.
    let (arrivals, _) = times(vec![by_sequence(30, Some("B"), 60)]);
    assert_eq!(arrivals.unwrap(), [hm(8, 10) + 30, hm(8, 16), hm(8, 21)]);
    let (arrivals, missed) = times(vec![by_sequence(30, Some("GONE"), 60)]);
    assert_eq!((arrivals, missed), (None, 1));
}

#[test]
fn old_or_missing_data_is_not_used_and_required_says_so() {
    let router = busy_line();
    let late = || vec![trip_update("T0", SCHEDULED, &[("A", 900)])];
    let made_at_8 = || Some(snapshot(&router, None, late(), hm(8, 0)));
    let request = depart_at(hm(8, 5));
    let planned = [("T0", hm(8, 10), hm(8, 14))];
    for (data, now_s, reason) in [
        (made_at_8(), hm(8, 6), "360 s old"),
        (None, hm(8, 0), "no realtime source"),
    ] {
        let auto = with_live(
            vec![(&router, data.clone())],
            TransitRealtimeMode::Auto,
            now_s,
        );
        let result = route(&auto, &request);
        assert_eq!(rides(&result.legs), planned);
        assert!(result.legs[1].realtime.is_none());
        let report = result.realtime.unwrap();
        assert!(!report.used);
        assert!(report.feeds[0].reason.as_ref().unwrap().contains(reason));
        let required = with_live(vec![(&router, data)], TransitRealtimeMode::Required, now_s);
        let error = required.execute_route(&request, None).unwrap_err();
        let error = error.downcast::<RealtimeUnavailable>().unwrap();
        assert!(error.to_string().contains(reason), "{error}");
        let area = stops_area(point("o", 6.0), request.time.clone(), short_access_modes());
        assert!(required.execute_service_area(&area, None).is_err());
    }
    let off = with_live(
        vec![(&router, made_at_8())],
        TransitRealtimeMode::Off,
        hm(8, 0),
    );
    assert!(route(&off, &request).realtime.is_none());
    let ok = with_live(
        vec![(&router, made_at_8())],
        TransitRealtimeMode::Required,
        hm(8, 1),
    );
    let area = stops_area(point("o", 6.0), request.time, short_access_modes());
    let area = ok.execute_service_area(&area, None).unwrap();
    assert_eq!(area.realtime.unwrap().feeds[0].age_s, Some(60));

    let plain = PreparedTransitRouter::new(Arc::new(import(line_feed(), 1)));
    let error = RealtimeMatcher::new(Arc::new(plain))
        .err()
        .unwrap()
        .to_string();
    assert!(
        error.contains("import the feed again with --realtime"),
        "{error}"
    );
}

#[test]
fn alerts_come_with_the_legs_they_are_about() {
    let router = busy_line();
    let alert = |informed: EntitySelector, until_s: u32| Alert {
        active_periods: vec![TimeRange {
            start: None,
            end: Some((MIDNIGHT + i64::from(until_s)) as u64),
        }],
        informed: vec![informed],
        cause: 10,
        effect: 4,
        header: vec![Translation {
            text: "Works".into(),
            language: None,
        }],
        ..Default::default()
    };
    let stop = |stop_id: &str| EntitySelector {
        stop_id: Some(stop_id.into()),
        ..Default::default()
    };
    let line = EntitySelector {
        route_id: Some("R".into()),
        ..Default::default()
    };
    let source = source(
        vec![],
        vec![
            alert(line.clone(), hm(9, 0)),
            alert(line, hm(8, 0)),
            alert(stop("C"), hm(9, 0)),
            alert(stop("B"), hm(9, 0)),
        ],
        hm(8, 0),
    );
    let matcher = RealtimeMatcher::new(Arc::clone(&router)).unwrap();
    let now = MIDNIGHT + i64::from(hm(8, 0));
    let snapshot = Arc::new(matcher.snapshot(None, &[&source], now, 300).unwrap());
    let view = with_live(
        vec![(&router, Some(snapshot))],
        TransitRealtimeMode::Auto,
        hm(8, 0),
    );
    let alerts = route(&view, &depart_at(hm(8, 5))).realtime.unwrap().alerts;
    let found = alerts
        .iter()
        .map(|alert| alert.alert_id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(found, ["0", "2"]);
    assert_eq!(alerts[0].leg_indexes, [1]);
    assert_eq!(alerts[0].cause.as_deref(), Some("construction"));
    assert_eq!(alerts[0].effect.as_deref(), Some("detour"));
}

#[test]
fn of_two_copies_of_a_run_the_live_one_counts() {
    let a = busy_line();
    // The same line in another feed, the end of the line clipped off.
    let clipped = |feed_id: &str, stops: usize| {
        let mut rows = Vec::new();
        let mut trips = Vec::new();
        for run in 0..4 {
            trips.push(format!("Q,WEEK,Q{run},D"));
            for (position, stop) in ["A", "B", "C", "D"][..stops].iter().enumerate() {
                let time = format!("08:{:02}:00", 10 + run * 10 + position * 2);
                rows.push(format!("Q{run},{time},{time},{stop},{position}"));
            }
        }
        load(
            feed_id,
            feed(
                &[
                    "A,A,53.0,6.0",
                    "B,B,53.0,6.01",
                    "C,C,53.0,6.02",
                    "D,D,53.0,6.03",
                ],
                &["Q,1,Line 1,3"],
                &lines_of(&trips),
                &lines_of(&rows),
            ),
        )
    };
    let run = |other: &Arc<PreparedTransitRouter>, updates: Vec<TripUpdate>| {
        let live = snapshot(other, None, updates, hm(8, 0));
        let view = with_live(
            vec![(&a, None), (other, Some(live))],
            TransitRealtimeMode::Auto,
            hm(8, 0),
        );
        let mut request = depart_at(hm(8, 5));
        request.destination = point("dest", 6.03);
        route(&view, &request)
    };
    let late = || vec![trip_update("Q0", SCHEDULED, &[("A", 180)])];
    let cancelled = || vec![trip_update("Q0", TripRelationship::Canceled, &[])];
    // Equal runs: "z" would lose by its name, and has the live data.
    let equal = clipped("z", 4);
    assert_eq!(
        rides(&run(&equal, late()).legs),
        [("Q0", hm(8, 13), hm(8, 19))]
    );
    assert_eq!(
        rides(&run(&equal, cancelled()).legs),
        [("Q1", hm(8, 20), hm(8, 26))]
    );
    // The longer run stays and takes the delay of the shorter one.
    let short = clipped("z", 2);
    let result = run(&short, late());
    assert_eq!(rides(&result.legs), [("T0", hm(8, 13), hm(8, 19))]);
    assert_eq!(
        result.legs[1].realtime.as_deref().unwrap().arrival_delay_s,
        Some(180)
    );
    assert_eq!(
        rides(&run(&short, cancelled()).legs),
        [("T1", hm(8, 20), hm(8, 26))]
    );
}

/// A source whose next answers a test sets.
struct Script(Mutex<Vec<anyhow::Result<SourceResponse>>>);

impl RealtimeSource for Script {
    fn fetch(&self, _: &Conditional) -> anyhow::Result<SourceResponse> {
        self.0.lock().unwrap().remove(0)
    }

    fn label(&self) -> String {
        "script".into()
    }
}

fn message(delay_s: i32, time_s: u32) -> SourceResponse {
    let source = source(
        vec![trip_update("T0", SCHEDULED, &[("A", delay_s)])],
        vec![],
        time_s,
    );
    let message = FeedMessage {
        version: "2.0".into(),
        timestamp: Some((MIDNIGHT + i64::from(time_s)) as u64),
        entities: source.entities.values().cloned().collect(),
        ..Default::default()
    };
    SourceResponse::Data {
        bytes: message.encode(),
        conditional: Conditional::default(),
    }
}

#[test]
fn polling_publishes_snapshots_and_a_broken_source_keeps_the_last_one() {
    let router = busy_line();
    let script = Arc::new(Script(Mutex::new(vec![
        Ok(message(60, hm(8, 0))),
        Err(anyhow::anyhow!("no route to host")),
        Ok(SourceResponse::NotModified),
        Ok(message(120, hm(8, 4))),
    ])));
    let live = LiveData::new(300);
    let source: Arc<dyn RealtimeSource> = script;
    let sources = || {
        let own = ("bus".to_owned(), vec![Arc::clone(&source)]);
        let other: (String, Vec<Arc<dyn RealtimeSource>>) = ("other".to_owned(), vec![]);
        [own, other].into()
    };
    live.set_sources(sources());
    let at = |time_s: u32| MIDNIGHT + i64::from(time_s);
    let poll = |time_s: u32| {
        assert_eq!(live.due(at(time_s)), [("bus".to_owned(), 0)]);
        // The next one waits until this one is done.
        assert!(live.due(at(time_s)).is_empty());
        live.poll("bus", 0, &router, Duration::from_secs(60), &|| at(time_s))
    };
    let delay = |edits: Option<&Arc<FeedOverlay>>| match live.live_feed(&router, edits, at(0)) {
        LiveFeed::Snapshot(snapshot) => {
            let run = &snapshot.overlay().runs()[&0];
            Some(run.calls[0].departure_s - hm(8, 10))
        }
        LiveFeed::Missing(_) => None,
    };
    assert_eq!(delay(None), None);
    poll(hm(8, 0)).unwrap();
    assert_eq!(delay(None), Some(60));
    assert!(live.due(at(hm(8, 0) + 59)).is_empty());
    assert!(poll(hm(8, 1) + 10).is_err());
    let status = &live.status(at(hm(8, 2)))[0];
    assert!(status.usable && status.sources[0].consecutive_failures == 1);
    assert_eq!(status.sources[0].match_rate, Some(1.0));
    assert_eq!(status.age_s, Some(120));
    assert!(
        status.sources[0]
            .last_error
            .as_ref()
            .unwrap()
            .contains("no route")
    );
    // The same data on an edited timetable.
    let edits = OverlayBuilder::new(&router).finish();
    assert_eq!(delay(Some(&edits)), Some(60));
    poll(hm(8, 5)).unwrap();
    assert_eq!(delay(None), Some(60));
    // The same sources again keep the data.
    live.set_sources(sources());
    poll(hm(8, 7)).unwrap();
    assert_eq!((delay(None), delay(Some(&edits))), (Some(120), Some(120)));
    assert!(!live.status(at(hm(8, 10)))[0].usable);
}
