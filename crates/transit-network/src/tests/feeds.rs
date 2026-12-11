use super::*;

/// Twelve lines over a grid of stops, as `(route, stops, first departure,
/// headway)`, with times that make many different transfers.
fn lines() -> Vec<(String, Vec<usize>, u32, u32)> {
    let side = 6;
    let mut lines = Vec::new();
    for line in 0..side {
        let across = (0..side).map(|stop| line * side + stop).collect::<Vec<_>>();
        let down = (0..side).map(|stop| stop * side + line).collect::<Vec<_>>();
        for (name, stops) in [("X", across), ("Y", down)] {
            for (direction, stops) in [
                ("a", stops.clone()),
                ("b", stops.into_iter().rev().collect()),
            ] {
                let number = lines.len() as u32;
                lines.push((
                    format!("{name}{line}{direction}"),
                    stops,
                    7 * 3600 + number * 97,
                    600 + number * 61,
                ));
            }
        }
    }
    lines
}

/// The lines that `keep` selects, with all stops.
fn grid(keep: impl Fn(usize) -> bool) -> GtfsFiles {
    let stops = (0..36)
        .map(|stop| {
            let (row, column) = (stop / 6, stop % 6);
            format!(
                "S{stop},Stop {stop},{},{}",
                53.0 + f64::from(row) * 0.009,
                6.0 + f64::from(column) * 0.014
            )
        })
        .collect::<Vec<_>>();
    let clock = |s: u32| format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60);
    let (mut routes, mut trips, mut rows) = (Vec::new(), Vec::new(), Vec::new());
    for (_, (name, stops, first_s, headway_s)) in lines()
        .into_iter()
        .enumerate()
        .filter(|(line, _)| keep(*line))
    {
        routes.push(format!("{name},{name},Line {name},3"));
        for run in 0..10 {
            trips.push(format!("{name},WEEK,{name}-{run},end"));
            for (position, stop) in stops.iter().enumerate() {
                let time = clock(first_s + run * headway_s + position as u32 * 150);
                rows.push(format!("{name}-{run},{time},{time},S{stop},{position}"));
            }
        }
    }
    let mut files = feed(&[], &[], &[], &[]);
    for (name, rows) in [
        ("stops.txt", &stops),
        ("routes.txt", &routes),
        ("trips.txt", &trips),
        ("stop_times.txt", &rows),
    ] {
        let header = files.get(name).unwrap().trim_end().to_owned();
        files.insert(name, format!("{header}\n{}\n", rows.join("\n")));
    }
    files
}

fn grid_request(number: u32, arrive_by: bool) -> TransitRouteRequest {
    let place = |id: &str, seed: u32| {
        let stop = seed % 36;
        TransitPoint {
            lat: 53.0005 + f64::from(stop / 6) * 0.009,
            ..point(id, 6.0005 + f64::from(stop % 6) * 0.014)
        }
    };
    let time = fixture_datetime(hm(if arrive_by { 8 } else { 7 }, 10) + number * 41 % 1800);
    TransitRouteRequest {
        origin: place("origin", number * 7 + 1),
        destination: place("destination", number * 23 + 14),
        returns: TransitReturnOptions {
            include_geometry: false,
            ..full_returns()
        },
        ..route_request(&time, arrive_by)
    }
}

/// A result as the rider sees it: the split feed has the same stops more than
/// once, so a change at one stop can be a walk of 0 m between two copies.
fn journey(result: &TransitRouteResult) -> (TransitOutcome, u8, Vec<(String, String, u32, u32)>) {
    (
        result.outcome,
        result.summary.boarding_count,
        result
            .legs
            .iter()
            .filter(|leg| leg.from_id != leg.to_id)
            .map(|leg| {
                (
                    leg.trip_id.clone().unwrap_or_else(|| leg.from_id.clone()),
                    leg.to_id.clone(),
                    leg.departure_s,
                    leg.arrival_s,
                )
            })
            .collect(),
    )
}

/// Fails when the view has other journeys or catchments than the whole feed.
fn assert_same_as_whole(whole: &PreparedTransitRouter, view: &NetworkView) {
    for arrive_by in [false, true] {
        for number in 0..60 {
            let request = grid_request(number, arrive_by);
            let times = |result: &TransitRouteResult| {
                let (outcome, boardings, _) = journey(result);
                (
                    outcome,
                    boardings,
                    result.summary.departure_s,
                    result.summary.arrival_s,
                )
            };
            assert_eq!(
                times(&whole.execute_route(&request).unwrap()),
                times(&route(view, &request)),
                "{request:?}"
            );
        }
        // The same catchment, stop by stop.
        let area = stops_area(
            point("origin", 6.0005),
            grid_request(3, arrive_by).time,
            TransitModeOptions::default(),
        );
        let one = whole.execute_service_area(&area).unwrap();
        let joined = view.execute_service_area(&area, None).unwrap();
        let times = |stops: &[TransitServiceAreaStop]| {
            let mut best = std::collections::BTreeMap::new();
            for stop in stops {
                let time = best.entry(stop.stop_id.clone()).or_insert(u32::MAX);
                *time = (*time).min(stop.travel_time_s);
            }
            best
        };
        assert!(one.stops.len() > 20);
        assert_eq!(times(&one.stops), times(&joined.stops));
    }
}

#[test]
fn a_split_feed_gives_the_journeys_of_the_whole_one_in_any_order() {
    let whole = load("whole", grid(|_| true));
    let parts = [0, 1, 2].map(|part| load(&format!("part{part}"), grid(|line| line % 3 == part)));
    let view = joined(&[&parts[0], &parts[1], &parts[2]]);
    let shuffled = joined(&[&parts[2], &parts[0], &parts[1]]);
    assert_same_as_whole(&whole, &view);
    let mut transfers_between_feeds = 0;
    for arrive_by in [false, true] {
        for number in 0..60 {
            let request = grid_request(number, arrive_by);
            let three = route(&view, &request);
            assert_eq!(
                serde_json::to_string(&three).unwrap(),
                serde_json::to_string(&route(&shuffled, &request)).unwrap()
            );
            transfers_between_feeds += three
                .legs
                .iter()
                .filter(|leg| leg.link == Some(TransitLinkReason::SameName))
                .count();
        }
    }
    assert!(transfers_between_feeds > 40, "{transfers_between_feeds}");
}

/// The first feed runs lines 0 to 7. Its overlay hides lines 0 to 3, which the
/// second feed runs, and adds lines 8 to 15, which serve stops that had no
/// service in the first feed.
#[test]
fn feeds_with_overlays_give_the_journeys_of_the_whole_one() {
    let whole = load("whole", grid(|_| true));
    let first = load("first", grid(|line| line < 8));
    let second = load("second", grid(|line| !(4..16).contains(&line)));
    let mut builder = OverlayBuilder::new(&first);
    let hidden = RunLookup::new(Arc::clone(&first)).unwrap();
    for (trip, number) in first.bundle().trips.iter().zip(0..) {
        if trip.trip_id.starts_with("X0") || trip.trip_id.starts_with("Y0") {
            hidden
                .runs(number)
                .for_each(|run| builder.remove_run(run.run));
        }
    }
    // All feeds have the same stops.
    let added = RunLookup::new(load("added", grid(|line| (8..16).contains(&line)))).unwrap();
    let bundle = added.router().bundle();
    let first_route = first.bundle().routes.len() as u32;
    for route in &bundle.routes {
        builder.add_route(route.clone());
    }
    for (trip, number) in bundle.trips.iter().zip(0..) {
        let mut own = trip.clone();
        own.route_index += first_route;
        let own = builder.add_trip(own).unwrap();
        for run in added.runs(number) {
            let calls = added.calls(&run);
            let status = None;
            builder
                .add_run(NewRun {
                    trip: own,
                    calls,
                    status,
                })
                .unwrap();
        }
    }
    let edited = NetworkFeed {
        router: first,
        edits: Some(builder.finish()),
        live: LiveFeed::Missing(String::new()),
    };
    let view = TransitNetworks::new()
        .view(
            vec![edited, NetworkFeed::scheduled(second)],
            &NetworkOptions::new(0),
        )
        .unwrap();
    assert_same_as_whole(&whole, &view);
}

/// `two_line_feed` as two feeds: A -> B1 in the first, B2 -> C in the second.
fn two_feeds() -> [Arc<PreparedTransitRouter>; 2] {
    [
        load(
            "east",
            feed(
                &["A,A,53.0,6.0", "B1,Centrum 1,53.0,6.01"],
                &["R1,1,Line 1,1"],
                &["R1,WEEK,T1,B"],
                &["T1,08:05:00,08:05:00,A,1", "T1,08:10:00,08:10:00,B1,2"],
            ),
        ),
        load(
            "west",
            feed(
                &["B2,Centrum 2,53.0,6.0101", "C,C,53.0,6.02"],
                &["R2,2,Line 2,1"],
                &["R2,WEEK,T1,C"],
                &["T1,08:15:00,08:15:00,B2,1", "T1,08:25:00,08:25:00,C,2"],
            ),
        ),
    ]
}

#[test]
fn results_name_the_feed_of_each_leg_and_stop() {
    let [east, west] = two_feeds();
    let view = joined(&[&west, &east]);
    let request = TransitRouteRequest {
        returns: full_returns(),
        ..depart_at(hm(8, 0))
    };
    let result = route(&view, &request);
    let feeds = |leg: &TransitLeg| {
        (
            leg.feed_id.clone(),
            leg.from_feed_id.clone(),
            leg.to_feed_id.clone(),
        )
    };
    let [east_id, west_id] = ["east", "west"].map(|id| Some(id.to_owned()));
    assert_eq!(
        result.legs.iter().map(feeds).collect::<Vec<_>>(),
        [
            (None, None, east_id.clone()),
            (east_id.clone(), east_id.clone(), east_id.clone()),
            (None, east_id, west_id.clone()),
            (west_id.clone(), west_id.clone(), west_id.clone()),
            (None, west_id, None),
        ]
    );
    assert_eq!(result.legs[2].link, Some(TransitLinkReason::Nearby));
    assert!(result.stops.iter().all(|stop| stop.feed_id.is_some()));
    assert_eq!(result.feeds.len(), 2);
    assert!(result.feeds.iter().all(|feed| feed.in_service));
    let (links, problems) = view.stop_links(&request.modes).unwrap();
    assert!(problems.is_empty());
    let links = links
        .iter()
        .map(|link| {
            (
                link.from.stop_id.as_str(),
                link.to.stop_id.as_str(),
                link.reason,
            )
        })
        .collect::<Vec<_>>();
    let near = TransitLinkReason::Nearby;
    assert_eq!(links, [("B1", "B2", near), ("B2", "B1", near)]);
    let again = TransitNetworks::new().view(scheduled(&[&east, &east]), &NetworkOptions::new(0));
    assert!(again.is_err());
}

#[test]
fn a_feed_without_service_is_reported() {
    let [east, west] = two_feeds();
    let later = load_days(
        "later",
        feed(
            &["A,A,53.0,6.0", "C,C,53.0,6.02"],
            &["R3,3,Line 3,3"],
            &["R3,WEEK,T9,C"],
            &["T9,08:01:00,08:01:00,A,1", "T9,08:02:00,08:02:00,C,2"],
        ),
        "2026-05-20",
        2,
    );
    let result = route(&joined(&[&east, &west, &later]), &depart_at(hm(8, 0)));
    assert_eq!(result.summary.boarding_count, 2);
    let in_service = |result: &TransitRouteResult| {
        result
            .feeds
            .iter()
            .map(|feed| (feed.feed_id.clone(), feed.in_service))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        in_service(&result),
        [
            ("east".to_owned(), true),
            ("later".to_owned(), false),
            ("west".to_owned(), true)
        ]
    );
    assert!(
        result
            .diagnostics
            .iter()
            .any(|text| text.contains("'later' has no service"))
    );
    // Between the two windows nothing runs; the request says why it fails.
    let between = route_request("2026-05-17T08:00", false);
    let error = joined(&[&east, &later])
        .execute_route(&between, None)
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("'east' 2026-05-11 to 2026-05-13"),
        "{error}"
    );
}

#[test]
fn feeds_of_two_time_zones_share_one_clock() {
    let [east, _] = two_feeds();
    // 07:15 in London is 08:15 in Amsterdam.
    let mut files = feed(
        &["B2,Centrum 2,53.0,6.0101", "C,C,53.0,6.02"],
        &["R2,2,Line 2,1"],
        &["R2,WEEK,T1,C"],
        &["T1,07:15:00,07:15:00,B2,1", "T1,07:25:00,07:25:00,C,2"],
    );
    let agency = files.get("agency.txt").unwrap();
    files.insert("agency.txt", agency.replace("Amsterdam", "London"));
    let view = joined(&[&east, &load("uk", files)]);
    let result = route(&view, &depart_at(hm(8, 0)));
    assert_eq!(
        rides(&result.legs),
        [("T1", hm(8, 5), hm(8, 10)), ("T1", hm(8, 15), hm(8, 25))]
    );
    let back = route(&view, &arrive_by(hm(8, 40)));
    assert_eq!(rides(&back.legs), rides(&result.legs));
    let error = view
        .execute_route(&route_request("2026-05-11T08:00", false), None)
        .unwrap_err();
    assert!(error.to_string().contains("UTC offset"), "{error}");
}

#[test]
fn corrections_add_time_and_forbid_links() {
    let [east, west] = two_feeds();
    let run = |link: &str| {
        let networks = TransitNetworks::new();
        let ends = r#""from": {"feed_id": "east", "stop_id": "B1"}, "to": {"feed_id": "west", "stop_id": "B2"}"#;
        let raw = format!(r#"{{"schema_version": 1, "links": [{{{ends}, {link}}}]}}"#);
        networks.set_links(LinkCorrections::parse(&raw).unwrap(), Vec::new());
        let view = networks
            .view(scheduled(&[&east, &west]), &NetworkOptions::new(0))
            .unwrap();
        [depart_at(hm(8, 0)), arrive_by(hm(8, 40))].map(|request| route(&view, &request))
    };
    for result in run(r#""time_s": 110"#) {
        assert_eq!(result.summary.boarding_count, 2);
        let walk = &result.legs[2];
        assert_eq!(walk.arrival_s - walk.departure_s, 110);
        assert_eq!(walk.link, Some(TransitLinkReason::Correction));
    }
    for link in [r#""time_s": 400"#, r#""forbidden": true"#] {
        for result in run(link) {
            assert_ne!(result.outcome, TransitOutcome::Scheduled, "{link}");
        }
    }
}

/// Every walk between two stops takes 100 seconds, one way only.
struct Seconds100;

impl StreetTimeEstimator for Seconds100 {
    fn street_time_s(
        &self,
        _: AccessMode,
        _: bool,
        from_lon: f64,
        _: f64,
        to_lon: f64,
        _: f64,
    ) -> Option<u32> {
        (from_lon < to_lon).then_some(100)
    }
}

#[test]
fn routed_links_come_from_a_table_for_the_pair() {
    let files = two_feeds().map(|router| router.shared_bundle());
    let options = TransitTransferBuildOptions {
        dataset_id: "streets".into(),
        profile_id: "walk".into(),
        max_transfer_distance_m: 400.0,
        max_candidates_per_stop: 8,
    };
    let [east, west] = files.clone().map(|bundle| {
        let table = build_transit_transfer_table(&bundle, &options, &Seconds100).unwrap();
        Arc::new(PreparedTransitRouter::new_with_transfer_tables(bundle, vec![table]).unwrap())
    });
    let pair = PairTable::build(&files[1], &files[0], &options, |_| Ok(Seconds100)).unwrap();
    assert_eq!(pair.feed_ids(), ["east", "west"]);
    assert_eq!(pair.table().len(), 1);
    let mut request = depart_at(hm(8, 0));
    request.modes.transfer_profile_id = Some("walk".into());
    let networks = TransitNetworks::new();
    let view = || {
        networks
            .view(scheduled(&[&east, &west]), &NetworkOptions::new(0))
            .unwrap()
    };
    let without = route(&view(), &request);
    assert_ne!(without.outcome, TransitOutcome::Scheduled);
    assert!(
        without
            .diagnostics
            .iter()
            .any(|text| text.contains("no link table"))
    );
    networks.set_links(LinkCorrections::default(), vec![Arc::new(pair)]);
    for arrive_at in [None, Some(hm(8, 40))] {
        let mut request = request.clone();
        if let Some(arrive_at) = arrive_at {
            request.time = arrive_by(arrive_at).time;
        }
        let result = route(&view(), &request);
        let walk = &result.legs[2];
        assert_eq!(walk.arrival_s - walk.departure_s, 100);
        assert_eq!(walk.network_path.as_ref().unwrap().travel_time_s, 100);
    }
}

/// A line A -> B -> C every ten minutes with the given trip ids and stops.
fn line(prefix: &str, stops: &[(&str, &str, f64)], calls: &[(usize, u32)]) -> GtfsFiles {
    let stops_text = stops
        .iter()
        .map(|(id, name, lon)| format!("{prefix}{id},{name},53.0,{lon}"))
        .collect::<Vec<_>>();
    let (mut trips, mut rows) = (Vec::new(), Vec::new());
    for run in 0..6 {
        trips.push(format!("{prefix}R,WEEK,{prefix}T{run},C"));
        for (position, (stop, minutes)) in calls.iter().enumerate() {
            let minutes = minutes + run * 10;
            let time = format!("08:{minutes:02}:00");
            rows.push(format!(
                "{prefix}T{run},{time},{time},{prefix}{},{position}",
                stops[*stop].0
            ));
        }
    }
    feed(
        &lines_of(&stops_text),
        &[&format!("{prefix}R,12,Line 12,3")],
        &lines_of(&trips),
        &lines_of(&rows),
    )
}

const STOPS: [(&str, &str, f64); 3] = [("A", "A", 6.0), ("B", "B", 6.01), ("C", "C", 6.02)];

#[test]
fn runs_that_two_feeds_have_count_once() {
    let calls = [(0, 1), (1, 4), (2, 8)];
    let national = load("national", line("n", &STOPS, &calls));
    let local = load("a-local", line("l", &STOPS, &calls));
    let mut request = depart_at(hm(8, 0));
    request.alternatives.max_routes = 4;
    let view = joined(&[&national, &local]);
    let result = route(&view, &request);
    let merged = |result: &TransitRouteResult| {
        result
            .feeds
            .iter()
            .map(|feed| feed.merged_run_count)
            .collect::<Vec<_>>()
    };
    // Six runs on each of three days.
    assert_eq!(merged(&result), [0, 18]);
    assert_eq!(result.feeds[1].merged_into, ["a-local"]);
    let departures = result
        .alternatives
        .iter()
        .map(|other| rides(&other.legs)[0])
        .collect::<Vec<_>>();
    let mut times = departures.iter().map(|ride| ride.1).collect::<Vec<_>>();
    times.dedup();
    assert_eq!(times.len(), departures.len(), "{departures:?}");
    assert!(departures.iter().all(|ride| ride.0.starts_with('l')));

    let mut options = NetworkOptions::new(0);
    options.duplicates = DuplicateRuns::Keep;
    let both = TransitNetworks::new()
        .view(scheduled(&[&national, &local]), &options)
        .unwrap();
    assert_eq!(merged(&route(&both, &request)), [0, 0]);
}

#[test]
fn of_a_clipped_run_and_the_whole_one_the_whole_one_stays() {
    let whole = load("whole", line("w", &STOPS, &[(0, 1), (1, 4), (2, 8)]));
    let clipped = load("clipped", line("c", &STOPS[..2], &[(0, 1), (1, 4)]));
    let result = route(&joined(&[&whole, &clipped]), &depart_at(hm(8, 0)));
    assert_eq!(rides(&result.legs), [("wT0", hm(8, 1), hm(8, 8))]);
    assert_eq!(result.feeds[0].merged_run_count, 18);
    // Another line name is another line.
    let mut other = line("o", &STOPS, &[(0, 1), (1, 4), (2, 8)]);
    let routes = other.get("routes.txt").unwrap().replace(",12,", ",13,");
    other.insert("routes.txt", routes);
    let result = route(
        &joined(&[&whole, &load("other", other)]),
        &depart_at(hm(8, 0)),
    );
    assert!(result.feeds.iter().all(|feed| feed.merged_run_count == 0));
}
