use netweevil_transit::{
    AccessMode, StreetTimeEstimator, TransitTransferBuildOptions, build_transit_transfer_table,
};
use netweevil_transit_network::{NetworkFeed, NetworkOptions, TransitNetworks};

use super::*;

fn stack(layers: &[EditLayer<'_>], router: &Arc<PreparedTransitRouter>) -> EditedFeeds {
    apply(layers, std::slice::from_ref(router), None).unwrap()
}

#[test]
fn edits_stack_in_order_and_report_conflicts() {
    let named = |id: &str, changes: Value| {
        TransitEdit::from_value(&json!({"edit_id": id, "changes": changes})).unwrap()
    };
    let select = json!({"route_ids": ["1"], "directions": [0]});
    let often = named(
        "often",
        json!([{"id": "h", "op": "set_headway", "select": select,
                "windows": [{"start": "07:00", "end": "07:40", "headway_min": 20}]}]),
    );
    let slow = named(
        "slow",
        json!([{"id": "s", "op": "set_running_times", "select": select, "add_s": 60},
               {"id": "c", "op": "close_stops", "stop_ids": ["B"]}]),
    );
    let layers = [&often, &slow].map(|edit| EditLayer {
        edit,
        variant: None,
    });
    let mut edited = stack(&layers, &feed());
    let rows = timetable(&built(&mut edited), "1", MONDAY);
    assert_eq!(rows[2], "A07:20 C07:25:10-07:25:40 D07:28");
    let conflicts = &edited.report().conflicts;
    assert_eq!(conflicts[0].code, "same_trips");
    assert_eq!(
        (&*conflicts[0].edit_id, &*conflicts[0].with_edit_id),
        ("slow", "often")
    );
    // 7:20 and 7:40 on five days, and 7:20 and 7:40 and 7:00 on Sunday.
    assert_eq!(conflicts[0].run_count, 13);

    // The other way round the new trips are slower too, as copies.
    let layers = [&slow, &often].map(|edit| EditLayer {
        edit,
        variant: None,
    });
    let rows = timetable(&built(&mut stack(&layers, &feed())), "1", MONDAY);
    assert_eq!(rows[2], "A07:20 C07:25:10-07:25:40 D07:28");
}

#[test]
fn variants_share_the_changes_of_the_edit() {
    let edit = TransitEdit::from_value(&json!({
        "edit_id": "line",
        "stops": [{"stop_id": "X", "name": "X", "lon": 6.05, "lat": 53.01}],
        "changes": [
            {"id": "off", "op": "remove_routes", "select": {"route_ids": ["2"]}},
            {"id": "shift", "op": "shift_trips", "select": {"route_ids": ["1"]}, "by_s": 60}
        ],
        "default_variant": "short",
        "variants": [
            {"variant_id": "short"},
            {"variant_id": "long", "without": ["shift"], "changes": [
                {"op": "extend_line", "select": {"route_ids": ["1"]}, "at_stop_id": "D",
                 "stops": [{"stop_id": "X", "travel_s": 60}]}]}
        ]
    }))
    .unwrap();
    let rows = |variant| {
        let mut edited = stack(
            &[EditLayer {
                edit: &edit,
                variant,
            }],
            &feed(),
        );
        let bundle = built(&mut edited);
        assert!(timetable(&bundle, "2", MONDAY).is_empty());
        timetable(&bundle, "1", MONDAY).swap_remove(0)
    };
    assert_eq!(rows(None), "A07:01 B07:03-07:03:30 C07:05:30-07:06 D07:08");
    assert!(rows(Some("long")).ends_with("D07:07-07:07:20 X07:08:20"));
    let wrong = [EditLayer {
        edit: &edit,
        variant: Some("no"),
    }];
    let error = apply(&wrong, &[feed()], None).err().unwrap().to_string();
    assert!(error.contains("'short', 'long'"), "{error}");
}

#[test]
fn an_edit_on_a_newer_base_finds_renamed_ids_and_reports_the_rest() {
    let mut edit = edit(json!([
        {"id": "gone", "op": "remove_routes", "select": {"route_ids": ["2"]}},
        {"id": "one", "op": "shift_trips", "select": {"route_ids": ["1"], "trip_ids": ["a1"]}, "by_s": 60},
        {"id": "stop", "op": "close_stops", "stop_ids": ["B"], "exact_stops": true}
    ]));
    edit.record_base(&[feed()]).unwrap();
    // The stored document keeps what the edit was made for.
    let edit = TransitEdit::parse(&serde_json::to_string(&edit).unwrap()).unwrap();

    let mut files = files(
        &TRIPS
            .replace("a1;", "a1new;")
            .replace(" B ", " B9 ")
            .replace("1;", "1-2027;")
            .replace("a1-2027", "a1")
            .replace("s1-2027", "s1")
            .replace("b1-2027", "b1")
            .replace("t1-2027", "t1")
            .replace(";1-2027;", ";1;"),
    );
    let text = |name: &str| {
        files
            .get(GtfsFiles::names().into_iter().find(|n| *n == name).unwrap())
            .unwrap()
            .to_owned()
    };
    let routes = text("routes.txt").replace("\n1,AG", "\n1-2027,AG");
    let stops = text("stops.txt").replace("\nB,", "\nB9,");
    files.insert("routes.txt", routes);
    files.insert("stops.txt", stops);
    files.insert("fare_rules.txt", "fare_id,route_id\nbus,1-2027\n".into());
    let newer = prepared(build_bundle_from_files(files, options("feed")).unwrap());
    let mut edited = stack(
        &[EditLayer {
            edit: &edit,
            variant: None,
        }],
        &newer,
    );
    assert!(edited.report().edits[0].base_changed);
    assert_eq!(
        codes(edited.report()),
        [
            "base_changed",
            "route_matched_by_name",
            "unknown_trip",
            "nothing_selected",
            "stop_matched_by_name"
        ]
    );
    let bundle = built(&mut edited);
    assert_eq!(
        timetable(&bundle, "1-2027", MONDAY)[0],
        "A07:00 C07:04:30-07:05 D07:07"
    );
    assert!(timetable(&bundle, "2", MONDAY).is_empty());
}

#[test]
fn the_store_keeps_versions_and_the_cache_keeps_overlays() {
    let dir = std::env::temp_dir().join(format!("netweevil-edits-{}", std::process::id()));
    let store = EditStore::new(&dir);
    let edit = edit(json!([{"op": "shift_trips", "select": {"route_ids": ["1"]}, "by_s": 60}]));
    let first = store.put(edit.clone(), Some(0)).unwrap();
    assert_eq!((first.edit.version, first.is_new_version), (1, true));
    assert!(!store.put(first.edit.clone(), None).unwrap().is_new_version);
    let mut changed = first.edit.clone();
    changed.label = "Later".into();
    let error = store.put(changed.clone(), Some(7)).unwrap_err();
    assert_eq!(error.downcast_ref::<VersionConflict>().unwrap().stored, 1);
    assert_eq!(store.put(changed, Some(1)).unwrap().edit.version, 2);
    assert_eq!(store.list().unwrap()[0].versions, [1, 2]);
    assert_eq!(store.get("e", Some(1)).unwrap().unwrap(), first.edit);
    assert!(store.get("../e", None).is_err());
    assert!(store.delete("e").unwrap());
    assert!(store.get("e", None).unwrap().is_none());
    std::fs::remove_dir_all(&dir).unwrap();

    let cache = EditCache::new();
    let layers = [EditLayer {
        edit: &edit,
        variant: None,
    }];
    let router = feed();
    let prepare = |router: &Arc<PreparedTransitRouter>| {
        cache
            .prepare(&layers, std::slice::from_ref(router), "", None)
            .unwrap()
    };
    let once = prepare(&router);
    assert!(Arc::ptr_eq(&once, &prepare(&router)));
    assert!(!Arc::ptr_eq(&once, &prepare(&feed())));
}

#[test]
fn the_fleet_report_compares_vehicles_and_kilometres() {
    let edit = edit(json!([{
        "op": "set_headway", "select": {"route_ids": ["1"], "days": "weekdays"},
        "windows": [{"start": "07:00", "end": "09:00", "headway_min": 10}]
    }]));
    let report = apply_one(&edit).fleet(&FleetOptions::default()).unwrap();
    assert_eq!(report.routes.len(), 1);
    assert_eq!((report.before.trip_count, report.after.trip_count), (6, 26));
    // 7 minutes each way with 5 minutes at the ends: 24 minutes, so 3 buses.
    assert_eq!(report.after.vehicle_count, 4);
    assert!(
        (report.after.vehicle_km - 26.0 * 2.01).abs() < 0.3,
        "{report:?}"
    );
    assert_eq!(report.days.len(), 7);
}

#[test]
fn ways_that_follow_a_network_are_kept_in_the_document() {
    struct North;
    impl PathFinder for North {
        fn find(&self, _: &Follow, from: [f64; 2], to: [f64; 2]) -> anyhow::Result<Vec<[f64; 2]>> {
            anyhow::ensure!(to[0] < 6.045, "no way");
            Ok(vec![from, [(from[0] + to[0]) / 2.0, from[1] + 0.01], to])
        }
    }
    let mut edit = edit(json!([{
        "op": "add_line", "line_id": "N", "short_name": "N",
        "stops": [{"stop_id": "A"}, {"stop_id": "C"}, {"stop_id": "F"}],
        "running": {"follow": {"network": "streets", "profile_id": "car"}, "average_speed_kph": 36},
        "services": [{"departures": ["12:00"]}]
    }]));
    let router = [feed()];
    let found = apply(
        &[EditLayer {
            edit: &edit,
            variant: None,
        }],
        &router,
        Some(&North),
    );
    let with_finder = timetable(&built(&mut found.unwrap()), "N", MONDAY);
    let filled = edit.fill_ways(&[], &router, &North).unwrap();
    assert_eq!(
        (filled.way_count, &*filled.issues[0].code),
        (1, "no_way_found")
    );
    let ChangeAction::AddLine(line) = &mut edit.changes[0].action else {
        panic!("the change is a line")
    };
    assert_eq!(line.stops[1].path.as_ref().unwrap().len(), 3);
    line.running.follow = None;
    let kept = timetable(&built(&mut apply_one(&edit)), "N", MONDAY);
    assert_eq!(with_finder, kept);
}

#[test]
fn the_map_shows_the_lines_before_and_after() {
    let edit = edit(json!([
        {"op": "add_line", "line_id": "N", "short_name": "N", "bidirectional": false,
         "stops": [{"stop_id": "A"}, {"name": "New", "lon": 6.02, "lat": 53.01}],
         "services": [{"departures": ["12:00"]}]},
        {"op": "set_running_times", "select": {"route_ids": ["1"]}, "factor": 0.5}
    ]));
    let map = apply_one(&edit).geojson();
    let features = map["features"].as_array().unwrap();
    let of = |status: &str, kind: &str| {
        let matching = features.iter().map(|feature| &feature["properties"]);
        matching
            .filter(|found| found["status"] == status && found["kind"] == kind)
            .collect::<Vec<_>>()
    };
    let added = of("added", "line");
    assert_eq!(added.len(), 1);
    assert_eq!(added[0]["route_id"], "N");
    assert_eq!(added[0]["stops"].as_array().unwrap().len(), 2);
    assert_eq!(of("added", "stop").len(), 1);
    // Other times leave the line where it was, with as many runs.
    let changed = of("changed", "line");
    assert!(!changed.is_empty() && of("removed", "line").is_empty());
    assert!(
        changed
            .iter()
            .all(|line| line["runs_before"] == line["runs_after"])
    );
}

#[test]
fn the_examples_can_be_read() {
    for (raw, variants) in [
        (
            include_str!("../../../../examples/transit-edits/lelylijn.json"),
            2,
        ),
        (
            include_str!("../../../../examples/transit-edits/rantarata.json"),
            1,
        ),
    ] {
        assert_eq!(TransitEdit::parse(raw).unwrap().variants.len(), variants);
    }
}

/// Walks take 100 seconds, and the places north of 53.001 have no streets.
struct Streets;

impl StreetTimeEstimator for Streets {
    fn street_time_s(
        &self,
        _: AccessMode,
        _: bool,
        _: f64,
        from_lat: f64,
        _: f64,
        to_lat: f64,
    ) -> Option<u32> {
        (from_lat.max(to_lat) < 53.001).then_some(100)
    }
}

#[test]
fn new_stops_have_routed_walks_or_a_note() {
    // A bus from next to D, and one from a place without a street.
    let line = |stop_id: &str, lat: f64| {
        json!({"op": "add_line", "line_id": stop_id, "short_name": stop_id,
               "stops": [{"stop_id": stop_id, "lon": 6.031, "lat": lat},
                         {"stop_id": format!("{stop_id}2"), "lon": 6.2, "lat": 53.1}],
               "services": [{"windows": [{"start": "07:20", "end": "07:21", "headway_min": 10}]}]})
    };
    let edit = edit(json!([line("X", 53.0005), line("Y", 53.002)]));
    let options = TransitTransferBuildOptions {
        dataset_id: "streets".into(),
        profile_id: "walk".into(),
        max_transfer_distance_m: 400.0,
        max_candidates_per_stop: 8,
    };
    let bundle = feed().shared_bundle();
    let table = build_transit_transfer_table(&bundle, &options, &Streets).unwrap();
    let router =
        Arc::new(PreparedTransitRouter::new_with_transfer_tables(bundle, vec![table]).unwrap());
    let host = EditHost::new("unused", "unused");
    let chosen = [ChosenEdit {
        edit,
        variant: None,
    }];
    let edits = host
        .prepare(&chosen, std::slice::from_ref(&router), None)
        .unwrap();
    let walks = host.walks(&edits, &options, |_| Ok(Streets)).unwrap();
    let mut brief = edits.brief.clone();
    brief.report_walks(Ok(walks.as_deref()));
    assert_eq!(brief.notes().len(), 1, "{:?}", brief.notes());
    assert_eq!(brief.issues[0].stop_id.as_deref(), Some("Y"));

    let mut feed = NetworkFeed::scheduled(Arc::clone(&router));
    feed.edits = edits.feeds[0].overlay.clone();
    // The requests share a network, and each has the walks that it was given.
    let networks = TransitNetworks::new();
    let view = |walks| {
        networks
            .view_with_walks(vec![feed.clone()], &NetworkOptions::new(0), walks)
            .unwrap()
    };
    let (without, view) = (view(None), view(walks));
    for (arrive_by, time) in [(false, "06:50"), (true, "07:50")] {
        let request = json!({
            "route_id": "r",
            "origin": {"id": "o", "lon": 6.0, "lat": 53.0},
            "destination": {"id": "d", "lon": 6.2, "lat": 53.1},
            "time": {"datetime": format!("2026-05-11T{time}:00"), "arrive_by": arrive_by},
            "modes": {"transfer_profile_id": "walk"}
        });
        let request = serde_json::from_value(request).unwrap();
        let no_walks = without.execute_route(&request, None).unwrap();
        assert!(no_walks.legs.iter().all(|leg| leg.to_id != "X"));
        let result = view.execute_route(&request, None).unwrap();
        let walk = (result.legs.iter())
            .find(|leg| leg.to_id == "X")
            .unwrap_or_else(|| panic!("{result:?}"));
        assert_eq!(walk.from_id, "D");
        assert_eq!(walk.arrival_s - walk.departure_s, 100);
        assert!(walk.network_path.is_some());
    }
}
