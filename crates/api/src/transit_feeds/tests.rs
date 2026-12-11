use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use netweevil_query::testing::{edge, topology};
use netweevil_transit::{TransitImportOptions, import_gtfs};
use netweevil_transit_network::RealtimeSources;
use netweevil_transit_network::realtime::RealtimeSourceConfig;
use netweevil_transit_network::realtime::proto::{
    FeedEntity, FeedMessage, StopTimeEvent, StopTimeUpdate, TripDescriptor, TripUpdate,
};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::*;

mod edits;

const DATE: &str = "2026-12-14";
/// 2026-12-14T00:00 in Amsterdam.
const MIDNIGHT: i64 = 1_797_202_800;

/// A feed with one trip at `hour`:05 between two stops.
fn write_feed(
    paths: &WorkspacePaths,
    feed_id: &str,
    stops: [(&str, f64); 2],
    minute: u32,
    details: bool,
) {
    let dir = paths.state_dir.join(format!("gtfs-{feed_id}"));
    std::fs::create_dir_all(&dir).unwrap();
    let [(from, from_lon), (to, to_lon)] = stops;
    let (leaves, arrives) = (
        format!("08:{minute:02}:00"),
        format!("08:{:02}:00", minute + 5),
    );
    for (name, text) in [
        ("agency.txt", "agency_id,agency_name,agency_url,agency_timezone\na,A,https://a.test,Europe/Amsterdam\n".to_owned()),
        ("stops.txt", format!("stop_id,stop_name,stop_lat,stop_lon\n{from},{from},53.0,{from_lon}\n{to},{to},53.0,{to_lon}\n")),
        ("routes.txt", "route_id,agency_id,route_short_name,route_long_name,route_type\nr,a,1,Line,3\n".to_owned()),
        ("trips.txt", "route_id,service_id,trip_id\nr,s,t\n".to_owned()),
        ("calendar.txt", "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\ns,1,1,1,1,1,1,1,20261201,20261231\n".to_owned()),
        ("stop_times.txt", format!("trip_id,arrival_time,departure_time,stop_id,stop_sequence\nt,{leaves},{leaves},{from},1\nt,{arrives},{arrives},{to},2\n")),
    ] {
        std::fs::write(dir.join(name), text).unwrap();
    }
    let options = TransitImportOptions {
        name: feed_id.into(),
        source_label: feed_id.into(),
        service_start_date: DATE.into(),
        service_days: 1,
        realtime_details: details,
    };
    let bundle = import_gtfs(&dir, options).unwrap();
    crate::workspace::write_transit_feed(paths, bundle, feed_id, &dir.display().to_string())
        .unwrap();
}

struct Api {
    state: ApiState,
    router: axum::Router,
}

impl Api {
    /// `east` runs A -> B at 08:05, `west` runs C -> D at 08:20; B and C are
    /// 7 m apart. `west` has no details for live data.
    fn new() -> Self {
        let graph = topology(
            &[(6.0, 53.0), (6.1, 53.0)],
            &[edge(0, 0, 1, 1, 6_700), edge(1, 1, 0, 1, 6_700)],
        );
        let profile = netweevil_profile::load_profile(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/profiles/car_research_v1.yml"
        ))
        .unwrap();
        let runtime = crate::state::test_support::test_service(graph, profile);
        let state = ApiState::for_test(Arc::clone(&runtime));
        let paths = &state.workspace.paths;
        write_feed(paths, "east", [("A", 6.0), ("B", 6.02)], 5, true);
        write_feed(paths, "west", [("C", 6.0201), ("D", 6.04)], 20, false);
        for feed_id in ["east", "west"] {
            let feed =
                crate::state::load_transit_feed(paths, "test", &runtime.profiles, feed_id, None);
            runtime.insert_transit_feed(feed.unwrap());
        }
        state.workspace.transit_feeds_changed();
        let router = crate::router(state.clone(), None);
        Self { state, router }
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn ok(&self, method: &str, path: &str, body: Value) -> Value {
        let (status, body) = self.call(method, path, body).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
        body
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.state.workspace.paths.root).ok();
    }
}

/// From stop A to a stop at `lon`.
fn journey(lon: f64, extra: Value) -> Value {
    let modes = json!({"max_access_distance_m": 100.0, "max_egress_distance_m": 100.0});
    let mut body = json!({"request": {
        "route_id": "r",
        "origin": {"id": "o", "lon": 6.0, "lat": 53.0},
        "destination": {"id": "d", "lon": lon, "lat": 53.0},
        "time": {"datetime": "2026-12-14T08:00:00"},
        "modes": modes,
    }});
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    body
}

#[tokio::test]
async fn several_feeds_answer_as_one_network() {
    let api = Api::new();
    let path = "/v1/transit-route";
    let set = json!({"label": "Both", "feed_ids": ["west", "east"]});
    api.ok("PUT", "/v1/transit-feed-sets/both", set).await;
    let listed = api.ok("GET", "/v1/transit-feed-sets", json!({})).await;
    assert_eq!(listed["feed_sets"]["both"]["label"], "Both");

    let by_set = api
        .ok("POST", path, journey(6.04, json!({"feed_set": "both"})))
        .await;
    let ids = json!({"feed_ids": ["east", "west"]});
    assert_eq!(
        by_set,
        api.ok("POST", path, journey(6.04, ids.clone())).await
    );
    assert_eq!(by_set["service"]["feed_ids"], json!(["east", "west"]));
    assert_eq!(by_set["result"]["summary"]["boarding_count"], 2);
    let legs = by_set["result"]["legs"].as_array().unwrap();
    assert_eq!(legs[1]["feed_id"], "east");
    assert_eq!(legs[3]["feed_id"], "west");
    assert_eq!(legs[2]["link"], "nearby");

    // One feed, with and without the new way to name it.
    let one = api
        .ok("POST", path, journey(6.02, json!({"feed_id": "east"})))
        .await;
    let also = json!({"feed_ids": ["east"], "realtime": "off"});
    assert_eq!(one, api.ok("POST", path, journey(6.02, also)).await);
    for (object, keys) in [(&one["service"], ["feed_ids"]), (&one["result"], ["feeds"])] {
        assert!(keys.iter().all(|key| object.get(key).is_none()));
    }
    assert!(one["result"]["legs"][1].get("feed_id").is_none());

    let steps = api
        .ok("POST", "/v1/transit-directions", journey(6.04, ids.clone()))
        .await;
    let boards = steps["directions"].as_array().unwrap().iter();
    let boards = boards
        .filter(|step| step["kind"] == "board")
        .collect::<Vec<_>>();
    assert_eq!(boards.len(), 2);
    assert_eq!(boards[1]["feed_id"], "west");

    let mut area = journey(6.04, ids.clone());
    area["request"] = json!({
        "analysis_id": "a",
        "origins": [{"id": "o", "lon": 6.0, "lat": 53.0}],
        "time": {"datetime": "2026-12-14T08:00:00"},
        "max_travel_time_s": 3600,
        "catchment_mode": "stops",
    });
    let area = api
        .ok("POST", "/v1/transit-service-area?format=geojson", area)
        .await;
    let far = area["features"].as_array().unwrap().iter();
    let far = far.filter(|feature| feature["properties"]["stop_id"] == "D");
    assert_eq!(
        far.map(|stop| &stop["properties"]["feed_id"])
            .collect::<Vec<_>>(),
        ["west"]
    );

    // A correction takes the transfer away; the link list says why each is there.
    let links = api.ok("POST", "/v1/transit-links", ids.clone()).await;
    assert_eq!(links["link_count"], 2);
    let corrections = json!({"schema_version": 1, "links": [{
        "from": {"feed_id": "east", "stop_id": "B"},
        "to": {"feed_id": "west", "stop_id": "C"},
        "forbidden": true,
    }]});
    api.ok("PUT", "/v1/transit-links/corrections", corrections)
        .await;
    let broken = api.ok("POST", path, journey(6.04, ids)).await;
    assert_ne!(broken["result"]["outcome"], "scheduled");

    for (extra, status) in [
        (json!({}), StatusCode::BAD_REQUEST),
        (json!({"feed_id": "north"}), StatusCode::NOT_FOUND),
        (json!({"feed_set": "none"}), StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(api.call("POST", path, journey(6.04, extra)).await.0, status);
    }
    api.ok("DELETE", "/v1/transit-feed-sets/both", json!({}))
        .await;
}

/// Serves one answer to each request and ends.
fn serve(answers: Vec<Vec<u8>>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/updates.pb", listener.local_addr().unwrap());
    std::thread::spawn(move || {
        for answer in answers {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap() > 2 {
                line.clear();
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {}\r\n\r\n",
                answer.len()
            );
            stream.write_all(head.as_bytes()).unwrap();
            stream.write_all(&answer).unwrap();
        }
    });
    url
}

/// The trip is `delay_s` late from its first stop on.
fn update(delay_s: i32) -> Vec<u8> {
    let delay = Some(StopTimeEvent {
        delay: Some(delay_s),
        ..Default::default()
    });
    let trip_update = TripUpdate {
        trip: TripDescriptor {
            trip_id: Some("t".into()),
            start_date: Some("20261214".into()),
            ..Default::default()
        },
        stop_times: vec![StopTimeUpdate {
            stop_sequence: Some(1),
            arrival: delay,
            departure: delay,
            ..Default::default()
        }],
        ..Default::default()
    };
    FeedMessage {
        version: "2.0".into(),
        timestamp: Some(now_unix_s() as u64),
        entities: vec![FeedEntity {
            id: "1".into(),
            trip_update: Some(trip_update),
            ..Default::default()
        }],
        ..Default::default()
    }
    .encode()
}

#[tokio::test(flavor = "multi_thread")]
async fn polled_live_data_is_used_and_required_fails_without_it() {
    let api = Api::new();
    let path = "/v1/transit-route";
    let east = |mode: &str| journey(6.02, json!({"feed_id": "east", "realtime": mode}));
    let before = api.ok("POST", path, east("auto")).await;
    let reason = before["result"]["realtime"]["feeds"][0]["reason"]
        .as_str()
        .unwrap();
    assert!(reason.contains("--transit-realtime"), "{reason}");
    let (status, error) = api.call("POST", path, east("required")).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{error}");

    let workspace = &api.state.workspace;
    let mut sources = RealtimeSources::default();
    for (feed_id, answer) in [("east", update(120)), ("west", update(60))] {
        let config = RealtimeSourceConfig::new(serve(vec![answer]));
        sources.feeds.insert(feed_id.into(), vec![config]);
    }
    workspace
        .transit
        .store
        .write_realtime_sources(&sources)
        .unwrap();
    start_polling(workspace, Duration::from_secs(1));
    let mut status = Value::Null;
    for _ in 0..200 {
        status = api.ok("GET", "/v1/transit-realtime", json!({})).await;
        let feeds = status["feeds"].as_array().unwrap();
        let done = |feed: &Value| !feed["sources"][0]["last_success"].is_null();
        if feeds.len() == 2 && feeds.iter().all(done) && feeds[0]["usable"] == true {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert_eq!(status["interval_s"], 30);
    assert_eq!(status["feeds"][0]["sources"][0]["match_rate"], 1.0);
    let reason = status["feeds"][1]["reason"].as_str().unwrap();
    assert!(
        reason.contains("import the feed again with --realtime"),
        "{reason}"
    );

    let live = api.ok("POST", path, east("required")).await;
    assert_eq!(live["result"]["realtime"]["used"], true);
    let leg = &live["result"]["legs"][1];
    assert_eq!(leg["realtime"]["departure_delay_s"], 120);
    let origin = live["service"]["time_origin_unix_s"].as_i64().unwrap();
    assert_eq!(
        origin + leg["departure_s"].as_i64().unwrap(),
        MIDNIGHT + (8 * 60 + 7) * 60
    );
    // The journey that uses both feeds says which leg has live data.
    let both = json!({"feed_ids": ["east", "west"], "realtime": "auto"});
    let both = api.ok("POST", path, journey(6.04, both)).await;
    assert!(both["result"]["legs"][1].get("realtime").is_some());
    assert!(both["result"]["legs"][3].get("realtime").is_none());
    let both = json!({"feed_ids": ["east", "west"], "realtime": "required"});
    let (status, error) = api.call("POST", path, journey(6.04, both)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let error = error["error"].as_str().unwrap();
    assert!(
        error.contains("'west'") && !error.contains("'east'"),
        "{error}"
    );
}

/// Catalogue references in requests and feed sets, the credit of each feed,
/// and live data from the sources of the catalogue.
#[tokio::test(flavor = "multi_thread")]
async fn catalogue_feeds_are_named_credited_and_polled() {
    use netweevil_feeds::{
        CATALOG_SCHEMA_VERSION, Catalog, CatalogFeed, Endpoint, FeedLicense, RealtimeSource,
        Region, encode_catalog,
    };
    let api = Api::new();
    let workspace = &api.state.workspace;
    let path = "/v1/transit-route";
    let feed = |name: &str, live: Option<String>| CatalogFeed {
        id: format!("xx/{name}"),
        region: "xx".into(),
        name: name.into(),
        endpoint: Endpoint {
            url: Some("https://example.test/gtfs.zip".into()),
            ..Endpoint::default()
        },
        realtime: live
            .into_iter()
            .map(|url| RealtimeSource {
                endpoint: Endpoint {
                    url: Some(url),
                    ..Endpoint::default()
                },
                ..RealtimeSource::default()
            })
            .collect(),
        license: FeedLicense {
            spdx: Some("CC-BY-4.0".into()),
            ..FeedLicense::default()
        },
        ..CatalogFeed::default()
    };
    let catalog = Catalog {
        schema_version: CATALOG_SCHEMA_VERSION,
        revision: netweevil_feeds::CatalogRevision {
            date: "2999-01-01".into(),
            ..Default::default()
        },
        regions: vec![
            Region {
                code: "xx".into(),
                ..Region::default()
            },
            Region {
                code: "yy".into(),
                ..Region::default()
            },
        ],
        feeds: vec![
            feed("east", Some(serve(vec![update(120)]))),
            feed("north", None),
            feed("west", None),
        ],
        diagnostics: Vec::new(),
    };
    let file = workspace.paths.transit_catalog_dir.join("catalog.json.gz");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(file, encode_catalog(&catalog).unwrap()).unwrap();
    let runtime = workspace.runtime().unwrap();
    for name in ["east", "west"] {
        let file = workspace
            .paths
            .transit_feeds_dir
            .join(format!("{name}.json"));
        let mut manifest: netweevil_transit::TransitFeedManifest =
            netweevil_persist::read_json(&file).unwrap();
        manifest.origin = Some(netweevil_transit::TransitFeedOrigin {
            catalog_id: format!("xx/{name}"),
            license: "CC-BY-4.0".into(),
            ..Default::default()
        });
        netweevil_persist::write_json(&file, &manifest).unwrap();
        let loaded = crate::state::load_transit_feed(
            &workspace.paths,
            "test",
            &runtime.profiles,
            name,
            None,
        );
        runtime.insert_transit_feed(loaded.unwrap());
    }
    workspace.transit_feeds_changed();

    // One feed by its id and by its catalogue id is the same request.
    let one = api
        .ok("POST", path, journey(6.02, json!({"feed_id": "east"})))
        .await;
    assert_eq!(one["service"]["credit"]["catalog_id"], "xx/east");
    let also = journey(6.02, json!({"feed_ids": ["catalog:xx/east"]}));
    assert_eq!(one, api.ok("POST", path, also).await);

    // A region and a set with references are the loaded feeds.
    let region = api
        .ok(
            "POST",
            path,
            journey(6.04, json!({"feed_ids": ["catalog:xx"]})),
        )
        .await;
    assert_eq!(region["service"]["feed_ids"], json!(["east", "west"]));
    assert_eq!(region["service"]["feeds_not_loaded"], json!(["xx/north"]));
    let credits = region["service"]["credits"].as_array().unwrap();
    assert_eq!(credits.len(), 2);
    assert_eq!(credits[1]["feed_id"], "west");
    assert_eq!(credits[1]["license"], "CC-BY-4.0");
    let set = json!({"feed_ids": ["catalog:xx/west", "east", "catalog:xx/east"]});
    api.ok("PUT", "/v1/transit-feed-sets/all", set).await;
    let by_set = api
        .ok("POST", path, journey(6.04, json!({"feed_set": "all"})))
        .await;
    assert_eq!(by_set["result"], region["result"]);
    let wrong = json!({"feed_ids": ["catalog:xx/south"]});
    let (status, _) = api.call("PUT", "/v1/transit-feed-sets/bad", wrong).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // A feed that is not loaded: 404 with the request that gets it.
    for name in ["catalog:xx/north", "catalog:yy"] {
        let names = json!({"feed_ids": ["east", name]});
        let (status, error) = api.call("POST", path, journey(6.04, names)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
        assert!(
            error.to_string().contains("/v1/transit-catalog/import"),
            "{error}"
        );
    }

    start_polling(workspace, Duration::from_secs(30));
    let live = journey(
        6.02,
        json!({"feed_id": "catalog:xx/east", "realtime": "required"}),
    );
    let mut answer = (StatusCode::OK, Value::Null);
    for _ in 0..200 {
        answer = api.call("POST", path, live.clone()).await;
        if answer.0 == StatusCode::OK {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let (status, answer) = answer;
    assert_eq!(status, StatusCode::OK, "{answer}");
    assert_eq!(answer["service"]["credit"]["catalog_id"], "xx/east");
    let leg = &answer["result"]["legs"][1];
    assert_eq!(leg["realtime"]["departure_delay_s"], 120);
}
