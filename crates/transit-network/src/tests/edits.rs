use super::live::{snapshot, trip_update};
use super::*;
use crate::realtime::proto::TripRelationship;

#[test]
fn an_edit_adds_a_stop_a_line_and_runs_and_live_data_comes_on_top() {
    let router = load("feed", line_feed());
    let lookup = RunLookup::new(Arc::clone(&router)).unwrap();
    let run = lookup.runs(lookup.trip("T1").unwrap()).next().unwrap();
    let calls = lookup.calls(&run);
    assert_eq!(
        calls
            .iter()
            .map(|call| (call.stop, call.arrival_s, call.departure_s))
            .collect::<Vec<_>>(),
        [
            (0, hm(8, 10) + 30, hm(8, 10) + 30),
            (1, hm(8, 15), hm(8, 15) + 30),
            (2, hm(8, 20), hm(8, 20)),
        ]
    );

    let mut builder = OverlayBuilder::new(&router);
    // A new stop 130 m from C, and a ferry from B to it.
    let quay = builder.add_stop(TransitStop {
        stop_id: "Q".into(),
        name: "Quay".into(),
        lon: 6.022,
        lat: 53.0,
        binding: None,
    });
    let ferry = builder.add_route(TransitRoute {
        route_id: "F".into(),
        short_name: "F".into(),
        long_name: "Ferry".into(),
        mode: TransitMode::Ferry,
    });
    let trip = builder
        .add_trip(TransitTrip {
            trip_id: "F1".into(),
            route_index: ferry,
            headsign: "Quay".into(),
            shape_index: None,
        })
        .unwrap();
    builder
        .add_run(NewRun {
            trip,
            calls: vec![
                RunCall::new(1, hm(8, 19), hm(8, 19)),
                RunCall::new(quay, hm(8, 20), hm(8, 20)),
            ],
            status: None,
        })
        .unwrap();
    // The bus ends at B.
    builder
        .replace_run(
            run.run,
            NewRun {
                trip: run.trip,
                calls: calls[..2].to_vec(),
                status: None,
            },
        )
        .unwrap();
    let edits = builder.finish();
    assert_eq!(edits.runs().len(), 2);

    let feed = |live| NetworkFeed {
        router: Arc::clone(&router),
        edits: Some(Arc::clone(&edits)),
        live,
    };
    let networks = TransitNetworks::new();
    let mut options = NetworkOptions::new(MIDNIGHT + i64::from(hm(8, 0)));
    let mut request = depart_at(hm(8, 0));
    request.modes.max_egress_distance_m = 200.0;
    let no_source = LiveFeed::Missing(String::new());
    let view = networks
        .view(vec![feed(no_source.clone())], &options)
        .unwrap();
    let planned = [
        ("T1", hm(8, 10) + 30, hm(8, 15)),
        ("F1", hm(8, 19), hm(8, 20)),
    ];
    assert_eq!(rides(&route(&view, &request).legs), planned);
    let mut back = arrive_by(hm(8, 30));
    back.modes = request.modes.clone();
    assert_eq!(rides(&route(&view, &back).legs), planned);
    // The walk between the new stop and C works both ways.
    let mut to_quay = request.clone();
    to_quay.origin = point("origin", 6.02);
    to_quay.modes.max_transfer_distance_m = 200.0;
    assert!(view.execute_route(&to_quay, None).is_ok());
    // The next day has the line as it was.
    let tomorrow = route(&view, &route_request("2026-05-12T08:00", false));
    assert_eq!(rides(&tomorrow.legs).len(), 1);

    // Live data delays the edited bus, so the ferry leaves without it.
    options.realtime = TransitRealtimeMode::Auto;
    let live = |delay_s| {
        let update = trip_update("T1", TripRelationship::Scheduled, &[("B", delay_s)]);
        let snapshot = snapshot(&router, Some(&edits), vec![update], hm(8, 0));
        networks
            .view(vec![feed(LiveFeed::Snapshot(snapshot))], &options)
            .unwrap()
    };
    let result = route(&live(60), &request);
    assert_eq!(
        rides(&result.legs),
        [
            ("T1", hm(8, 10) + 30, hm(8, 16)),
            ("F1", hm(8, 19), hm(8, 20))
        ]
    );
    let leg = result.legs[1].realtime.as_deref().unwrap();
    assert_eq!(leg.status, TransitRunStatus::Live);
    assert_eq!(leg.scheduled_arrival_s, Some(hm(8, 15)));
    // The ferry is only in the edit.
    let ferry = result
        .legs
        .iter()
        .find(|leg| leg.trip_id.as_deref() == Some("F1"));
    assert_eq!(
        ferry.unwrap().realtime.as_deref().unwrap().status,
        TransitRunStatus::NoData
    );
    assert_ne!(
        route(&live(180), &request).outcome,
        TransitOutcome::Scheduled
    );
}

#[test]
fn an_overlay_refuses_what_cannot_run() {
    let router = load("feed", line_feed());
    let mut builder = OverlayBuilder::new(&router);
    let mut add = |calls: &[(u32, u32)]| {
        builder.add_run(NewRun {
            trip: 0,
            calls: calls
                .iter()
                .map(|(stop, s)| RunCall::new(*stop, *s, *s))
                .collect(),
            status: None,
        })
    };
    assert!(add(&[(0, 100)]).is_err());
    assert!(add(&[(0, 100), (1, 90)]).is_err());
    assert!(add(&[(0, 100), (9, 110)]).is_err());
    assert!(add(&[(0, 100), (1, 100)]).is_ok());
    let other = load("feed", line_feed());
    assert!(OverlayBuilder::on(&other, &OverlayBuilder::new(&router).finish()).is_err());
}
