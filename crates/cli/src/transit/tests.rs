use clap::Parser;

use super::*;

fn parse_transit(args: &[&str]) -> TransitCommand {
    let cli = crate::Cli::try_parse_from(["netweevil", "transit"].iter().chain(args))
        .unwrap_or_else(|error| panic!("{args:?} should parse: {error}"));
    let crate::Command::Transit { command } = cli.command else {
        panic!("expected transit command");
    };
    command
}

#[test]
fn parses_transfer_build_command() {
    let TransitCommand::Transfers {
        command: TransitTransfersCommand::Build(args),
    } = parse_transit(&[
        "transfers",
        "build",
        "--feed",
        "hk-mtr",
        "--dataset",
        "hk-pedestrian",
        "--profile",
        "step-free.yml",
        "--max-transfer-distance-m",
        "750",
    ])
    else {
        panic!("expected transit transfers build command");
    };
    assert_eq!(args.feed, "hk-mtr");
    assert_eq!(args.dataset, "hk-pedestrian");
    assert_eq!(args.max_transfer_distance_m, 750.0);
    assert_eq!(args.max_candidates_per_stop, 32);
}

#[test]
fn parses_binding_apply_command() {
    let TransitCommand::Bindings {
        command: TransitBindingsCommand::Apply(args),
    } = parse_transit(&["bindings", "apply", "--feed", "hk-mtr", "bindings.json"])
    else {
        panic!("expected transit bindings apply command");
    };
    assert_eq!(args.feed, "hk-mtr");
    assert_eq!(args.bindings, PathBuf::from("bindings.json"));
}

#[derive(clap::Parser)]
struct FareFlags {
    #[command(flatten)]
    fares: TransitFareArgs,
}

#[test]
fn fare_flags_add_to_the_fares_of_a_request() {
    let example = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../examples/requests/transit_fares_groningen.json");
    let mut request = netweevil_transit::load_transit_request(&example).expect("example loads");
    let fares = request.fares.clone().expect("the example prices journeys");
    assert_eq!(fares.model.as_ref().unwrap().currency, "EUR");

    // No flags: the request stays as written.
    FareFlags::parse_from(["x"])
        .fares
        .apply(&mut request)
        .unwrap();
    assert_eq!(request.fares.as_ref(), Some(&fares));

    let flags = FareFlags::parse_from([
        "x",
        "--fare-objective",
        "generalized-cost",
        "--value-of-time",
        "9.5",
        "--max-cost",
        "4",
    ]);
    flags.fares.apply(&mut request).unwrap();
    let optimize = request.fares.as_ref().unwrap().optimize.as_ref().unwrap();
    assert_eq!(optimize.objective, TransitFareObjective::GeneralizedCost);
    assert_eq!(optimize.value_of_time, Some(9.5));
    assert_eq!(optimize.max_cost, Some(4.0));
    // What the flags do not name keeps the value of the request.
    assert_eq!(optimize.max_journeys, 5);

    // A plain request gains fares from the flags alone.
    request.fares = None;
    FareFlags::parse_from(["x", "--fares", "gtfs-v2"])
        .fares
        .apply(&mut request)
        .unwrap();
    let fares = request.fares.unwrap();
    assert_eq!(fares.source, TransitFareSource::GtfsV2);
    assert!(fares.optimize.is_none());
}

#[test]
fn parses_region_and_filter_flags_of_import_and_clip() {
    let TransitCommand::Import(args) = parse_transit(&[
        "import",
        "gtfs-nl.zip",
        "--name",
        "nl",
        "--service-start",
        "2026-12-14",
        "--bbox",
        "-1.5,52.8,7.3,53.6",
        "--buffer-m",
        "500",
        "--trips",
        "inside",
        "--agency",
        "ARR",
        "--agency",
        "QBUZZ",
        "--route-type",
        "3",
    ]) else {
        panic!("expected transit import command");
    };
    let request = args.clip.request().unwrap();
    assert_eq!(request.bbox, Some([-1.5, 52.8, 7.3, 53.6]));
    assert_eq!(request.buffer_m, Some(500.0));
    assert_eq!(request.trips, Some(GtfsTripPolicy::Inside));
    assert_eq!(request.agencies, ["ARR", "QBUZZ"]);
    assert_eq!(request.route_types, [3]);
    assert!(!request.is_empty());

    // Without a region or filter flag the import is the plain one.
    let TransitCommand::Import(args) = parse_transit(&[
        "import",
        "gtfs-nl.zip",
        "--name",
        "nl",
        "--service-start",
        "2026-12-14",
    ]) else {
        panic!("expected transit import command");
    };
    assert!(args.clip.request().unwrap().is_empty());

    let TransitCommand::Clip(args) = parse_transit(&[
        "clip",
        "gtfs-nl.zip",
        "--out",
        "gtfs-groningen.zip",
        "--clip-dataset",
        "groningen",
        "--clip-admin-area",
        "NL-GR",
        "--outside-stops",
        "2",
    ]) else {
        panic!("expected transit clip command");
    };
    let request = args.clip.request().unwrap();
    assert_eq!(request.dataset.as_deref(), Some("groningen"));
    assert_eq!(request.admin_area.as_deref(), Some("NL-GR"));
    assert_eq!(request.outside_stops, Some(2));
    request.validate().unwrap();

    // A margin without a region is an error, and so are two regions.
    let margin_only = TransitClipRequest {
        buffer_m: Some(100.0),
        ..TransitClipRequest::default()
    };
    assert!(margin_only.validate().is_err());
    assert!(
        crate::Cli::try_parse_from([
            "netweevil",
            "transit",
            "clip",
            "a.zip",
            "--out",
            "b.zip",
            "--bbox",
            "1,2,3,4",
            "--polygon",
            "area.geojson",
        ])
        .is_err()
    );
}

#[test]
fn fetch_options_need_what_they_belong_to() {
    let TransitCommand::Fetch(args) = parse_transit(&[
        "fetch",
        "fi/hsl",
        "--import",
        "--name",
        "hsl",
        "--service-start",
        "2026-12-14",
    ]) else {
        panic!("expected transit fetch");
    };
    assert_eq!(format!("{args:?}").matches("Some(\"hsl\")").count(), 1);
    for wrong in [
        &["fetch"][..],
        &["fetch", "fi/hsl", "--name", "hsl"],
        &["fetch", "fi/hsl", "--country", "FI"],
        &["fetch", "--update", "--dry-run"],
        &["catalog", "list", "--kind", "unknown"],
    ] {
        let args = ["netweevil", "transit"].iter().chain(wrong);
        assert!(crate::Cli::try_parse_from(args).is_err(), "{wrong:?}");
    }
}

#[test]
fn an_offline_reference_names_the_command_that_gets_the_feed() {
    let root = std::env::temp_dir().join(format!("netweevil-cli-feeds-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let paths = WorkspacePaths::discover(&root).unwrap();
    let offline = OfflineArgs { offline: true };
    let plain = offline.resolve_one(&paths, "hsl", &["not a date"]).unwrap();
    assert_eq!(plain, "hsl");
    let error = offline
        .resolve_one(&paths, "catalog:fi/hsl", &["2026-12-14T08:00:00+02:00"])
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("netweevil transit fetch fi/hsl --import"),
        "{error:#}"
    );
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn a_listed_feed_shows_header_names_without_values() {
    let feed: netweevil_feeds::CatalogFeed = serde_json::from_value(serde_json::json!({
        "id": "xx/a", "region": "xx", "name": "a", "url": "https://example.org/a.zip",
        "headers": [{"name": "X-Client", "value": "header value"}],
        "provenance": {"source": "transitous"},
        "realtime": [{
            "url": "https://example.org/rt",
            "headers": [{"name": "X-Client", "value": "header value"}],
            "provenance": {"source": "transitous"},
        }],
    }))
    .unwrap();
    let shown = catalog::public_feed(&feed).unwrap();
    assert!(!shown.to_string().contains("header value"), "{shown}");
    assert_eq!(shown["headers"][0], "X-Client");
}
