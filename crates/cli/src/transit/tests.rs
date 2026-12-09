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
