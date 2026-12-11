use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;

use clap::Parser;
use netweevil_transit::TransitOutcome;
use netweevil_transit_network::realtime::proto::{
    FeedEntity, FeedMessage, StopTimeEvent, StopTimeUpdate, TripDescriptor, TripUpdate,
};

use super::*;
use crate::transit::{TransitCommand, transit_import};

struct Workspace(WorkspacePaths);

impl Workspace {
    fn new(name: &str) -> Self {
        let root =
            std::env::temp_dir().join(format!("netweevil-cli-{name}-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let paths = WorkspacePaths::discover(&root).unwrap();
        paths.ensure().unwrap();
        Self(paths)
    }

    fn run(&self, args: &[&str]) -> Result<()> {
        let args = ["netweevil", "transit"].iter().chain(args);
        let crate::Command::Transit { command } = crate::Cli::try_parse_from(args)?.command else {
            bail!("not a transit command");
        };
        match command {
            TransitCommand::Import(args) => transit_import(&self.0, args),
            TransitCommand::Edit { command } => crate::transit_edits::edit(&self.0, command),
            TransitCommand::FeedSet { command } => feed_set(&self.0, command),
            TransitCommand::Links { command } => links(&self.0, command),
            TransitCommand::Realtime { command } => realtime(&self.0, command),
            _ => bail!("not a command of this test"),
        }
    }

    /// Imports a feed with one trip at 08:`minute` between two stops.
    fn import(&self, feed_id: &str, stops: [(&str, f64); 2], minute: u32) {
        let dir = self.0.root.join(format!("gtfs-{feed_id}"));
        fs::create_dir_all(&dir).unwrap();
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
            fs::write(dir.join(name), text).unwrap();
        }
        let dir = dir.display().to_string();
        let start = "2026-12-14";
        self.run(&[
            "import",
            &dir,
            "--name",
            feed_id,
            "--service-start",
            start,
            "--service-days",
            "1",
            "--realtime",
        ])
        .unwrap();
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0.root).ok();
    }
}

#[derive(Parser)]
struct Feeds {
    #[command(flatten)]
    feeds: TransitFeedArgs,
}

fn feeds(args: &[&str]) -> TransitFeedArgs {
    Feeds::parse_from(["x"].iter().chain(args)).feeds
}

fn journey() -> TransitRouteRequest {
    serde_json::from_value(serde_json::json!({
        "route_id": "q",
        "origin": {"id": "o", "lon": 6.0, "lat": 53.0},
        "destination": {"id": "d", "lon": 6.04, "lat": 53.0},
        "time": {"datetime": "2026-12-14T08:00:00"},
    }))
    .unwrap()
}

#[test]
fn feed_sets_links_and_live_data_reach_the_analysis() {
    let workspace = Workspace::new("transit-network");
    workspace.import("east", [("A", 6.0), ("B", 6.02)], 5);
    workspace.import("west", [("C", 6.0201), ("D", 6.04)], 20);

    // One feed keeps its own router; two are one network.
    let one = feeds(&["--feed", "east"])
        .open(&workspace.0, &[], None)
        .unwrap();
    assert!(matches!(*one, CliFeeds::One(_)));
    assert_eq!(one.label, "east");
    workspace
        .run(&[
            "feed-set", "save", "both", "--feed", "east", "--feed", "west",
        ])
        .unwrap();
    let both = feeds(&["--feed-set", "both"]);
    let network = both.open(&workspace.0, &[], None).unwrap();
    assert_eq!(network.label, "both");
    assert_eq!(network.stops().len(), 4);
    let result = network.execute_route(&journey(), None).unwrap();
    assert_eq!(result.outcome, TransitOutcome::Scheduled);
    assert_eq!(result.feeds.len(), 2);
    assert!(
        workspace
            .run(&["feed-set", "save", "bad", "--feed", "north"])
            .is_err()
    );

    // A correction forbids the only link.
    let csv = workspace.0.root.join("links.csv").display().to_string();
    let list = ["links", "list", "--feed-set", "both", "--out", &csv];
    workspace.run(&list).unwrap();
    assert_eq!(fs::read_to_string(&csv).unwrap().lines().count(), 3);
    let corrections = workspace.0.root.join("corrections.json");
    fs::write(
        &corrections,
        r#"{"schema_version": 1, "links": [{"from": {"feed_id": "east", "stop_id": "B"},
            "to": {"feed_id": "west", "stop_id": "C"}, "forbidden": true, "both_ways": true}]}"#,
    )
    .unwrap();
    workspace
        .run(&["links", "correct", &corrections.display().to_string()])
        .unwrap();
    workspace.run(&list).unwrap();
    assert_eq!(fs::read_to_string(&csv).unwrap().lines().count(), 1);

    // `required` fails without a source and uses one that answers.
    let required = feeds(&["--feed", "east", "--realtime", "required"]);
    let request = TransitRouteRequest {
        destination: serde_json::from_value(
            serde_json::json!({"id": "b", "lon": 6.02, "lat": 53.0}),
        )
        .unwrap(),
        ..journey()
    };
    let answer = |feeds: &TransitFeedArgs| {
        feeds
            .open(&workspace.0, &[], None)
            .and_then(|feeds| feeds.execute_route(&request, None))
    };
    assert!(answer(&required).is_err());
    let late = Some(StopTimeEvent {
        delay: Some(180),
        ..Default::default()
    });
    let message = FeedMessage {
        version: "2.0".into(),
        timestamp: Some(now_unix_s() as u64),
        entities: vec![FeedEntity {
            id: "1".into(),
            trip_update: Some(TripUpdate {
                trip: TripDescriptor {
                    trip_id: Some("t".into()),
                    start_date: Some("20261214".into()),
                    ..Default::default()
                },
                stop_times: vec![StopTimeUpdate {
                    stop_sequence: Some(1),
                    arrival: late,
                    departure: late,
                    ..Default::default()
                }],
                ..Default::default()
            }),
            ..Default::default()
        }],
        ..Default::default()
    }
    .encode();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/updates.pb", listener.local_addr().unwrap());
    let server = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let (mut request, mut line) = (String::new(), String::new());
        while reader.read_line(&mut line).unwrap() > 2 {
            request.push_str(&line.to_lowercase());
            line.clear();
        }
        let length = message.len();
        let head =
            format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n");
        stream.write_all(head.as_bytes()).unwrap();
        stream.write_all(&message).unwrap();
        request
    });
    workspace
        .run(&["realtime", "add", "east", &url, "--header", "X-Key: secret"])
        .unwrap();
    let scheduled = answer(&feeds(&["--feed", "east"])).unwrap();
    let live = answer(&required).unwrap();
    assert_eq!(
        live.summary.arrival_s.unwrap(),
        scheduled.summary.arrival_s.unwrap() + 180
    );
    assert!(server.join().unwrap().contains("x-key: secret"));
    workspace.run(&["realtime", "remove", "east"]).unwrap();
    assert!(workspace.run(&["realtime", "check", "east"]).is_err());
}

#[test]
fn an_edit_is_stored_used_and_built() {
    let workspace = Workspace::new("transit-edits");
    workspace.import("east", [("A", 6.0), ("B", 6.02)], 5);
    let file = |name: &str| workspace.0.root.join(name).display().to_string();
    let document = file("edit.json");
    fs::write(
        &document,
        r#"{"base": {"feed_ids": ["east"]}, "changes": [{"op": "extend_line",
            "select": {"route_ids": ["r"]}, "at_stop_id": "B",
            "stops": [{"stop_id": "E", "name": "East end", "lon": 6.04, "lat": 53.0, "travel_s": 120}]
        }]}"#,
    )
    .unwrap();
    let edit = |args: &[&str]| workspace.run(&[&["edit"], args].concat());
    assert!(edit(&["save", &document]).is_err(), "the edit has no id");
    edit(&["save", &document, "--id", "longer"]).unwrap();
    edit(&["list"]).unwrap();
    edit(&["show", "longer@1"]).unwrap();
    edit(&["check", "longer", "--map", &file("map.geojson")]).unwrap();
    edit(&["fleet", &document]).unwrap();
    edit(&["export", "longer", "--out", &file("edited.zip")]).unwrap();
    edit(&["build", "longer", "--output-feed", "east_longer"]).unwrap();
    edit(&["build", "longer", "--output-feed", "east"]).unwrap_err();
    edit(&[
        "compare",
        "east",
        "east_longer",
        "--out",
        &file("again.json"),
    ])
    .unwrap();

    let arrival = |args: &[&str]| {
        let feeds = feeds(args).open(&workspace.0, &[], None).unwrap();
        let result = feeds.execute_route(&journey(), None).unwrap();
        (result.summary.arrival_s, feeds.stops().len())
    };
    let stored = arrival(&["--edit", "longer"]);
    assert!(stored.0.is_some());
    assert_eq!(stored.1, 3);
    assert_eq!(stored, arrival(&["--feed", "east", "--edit", &document]));
    assert_eq!(stored, arrival(&["--feed", "east_longer"]));
    assert_eq!(stored, arrival(&["--edit", &file("again.json")]));
    edit(&["remove", "longer"]).unwrap();
}
