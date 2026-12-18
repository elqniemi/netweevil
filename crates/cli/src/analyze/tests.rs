use clap::Parser;

use super::*;

fn parse_analyze(args: &[&str]) -> AnalyzeCommand {
    let cli = crate::Cli::try_parse_from(["netweevil", "analyze"].iter().chain(args))
        .unwrap_or_else(|error| panic!("{args:?} should parse: {error}"));
    let crate::Command::Analyze { command } = cli.command else {
        panic!("expected analyze command");
    };
    command
}

fn repository() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

#[test]
fn parses_repeatable_temporal_analyze_overrides() {
    let AnalyzeCommand::Route(args) = parse_analyze(&[
        "route",
        "--dataset",
        "hk-pedestrian",
        "--profile",
        "pedestrian.yml",
        "--request",
        "route.json",
        "--departure-time",
        "2026-07-10T09:55:00+08:00",
        "--scenario",
        "central.yml",
        "--holiday-calendar",
        "holidays.yml",
        "--overlay",
        "shade.csv",
        "--overlay",
        "heat.csv",
    ]) else {
        panic!("expected analyze route command");
    };
    let temporal = args.temporal;
    assert_eq!(
        temporal.departure_time.as_deref(),
        Some("2026-07-10T09:55:00+08:00")
    );
    assert_eq!(
        temporal.planner.scenario.as_deref(),
        Some(Path::new("central.yml"))
    );
    assert_eq!(
        temporal.holiday_calendar.as_deref(),
        Some(Path::new("holidays.yml"))
    );
    assert_eq!(
        temporal.overlays,
        [PathBuf::from("shade.csv"), PathBuf::from("heat.csv")]
    );
}

#[test]
fn temporal_overrides_inline_local_files_and_preserve_unmentioned_fields() {
    let directory = std::env::temp_dir().join(format!(
        "netweevil-cli-temporal-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&directory).unwrap();
    let scenario_path = directory.join("cli-scenario.yml");
    std::fs::write(&scenario_path, "id: cli_scenario\nfeatures: []\n").unwrap();
    let overlay_path = directory.join("cli-overlay.csv");
    std::fs::write(
        &overlay_path,
        "feature_id,t_start,t_end,shade\n7,2026-07-10T08:00:00Z,2026-07-10T09:00:00Z,0.5\n",
    )
    .unwrap();
    let request_overlay = netweevil_query::TemporalOverlayDocument {
        id: Some("request".into()),
        rows: Vec::new(),
    };
    let mut temporal = TemporalRequestOptions {
        departure_time: Some("2026-07-10T08:00:00+08:00".to_string()),
        holidays: vec!["2026-12-25".to_string()],
        overlays: vec![request_overlay.clone()],
        ..TemporalRequestOptions::default()
    };
    let applied = TemporalOverrideArgs {
        planner: PlannerArgs {
            scenario: Some(scenario_path),
            plan: None,
        },
        overlays: vec![overlay_path],
        ..TemporalOverrideArgs::default()
    }
    .apply_to(&mut temporal);
    let _ = std::fs::remove_dir_all(&directory);
    applied.expect("local files load");

    assert_eq!(
        temporal.departure_time.as_deref(),
        Some("2026-07-10T08:00:00+08:00")
    );
    assert_eq!(
        temporal
            .scenario
            .and_then(|scenario| scenario.id)
            .as_deref(),
        Some("cli_scenario")
    );
    assert_eq!(temporal.holidays, ["2026-12-25"]);
    assert_eq!(temporal.overlays.len(), 2);
    assert_eq!(temporal.overlays[0], request_overlay);
    let row = &temporal.overlays[1].rows[0];
    assert_eq!(row.feature_id, 7);
    assert_eq!(row.values.get("shade"), Some(&0.5));
}

#[test]
fn parses_transit_network_street_inputs() {
    for (subcommand, request_flag) in [
        ("transit-route", "--request"),
        ("transit-batch", "--requests"),
    ] {
        let (dataset, profile) = match parse_analyze(&[
            subcommand,
            "--feed",
            "hk-mtr",
            request_flag,
            "transit.json",
            "--street-dataset",
            "hk-pedestrian",
            "--street-profile",
            "step-free.yml",
        ]) {
            AnalyzeCommand::TransitRoute(args) => (args.street_dataset, args.street_profile),
            AnalyzeCommand::TransitBatch(args) => (args.street_dataset, args.street_profile),
            _ => panic!("expected {subcommand} command"),
        };
        assert_eq!(dataset.as_deref(), Some("hk-pedestrian"), "{subcommand}");
        assert_eq!(
            profile.as_deref(),
            Some(Path::new("step-free.yml")),
            "{subcommand}"
        );
    }
}

#[test]
fn cli_network_street_estimator_rejects_non_walk_modes() {
    let mut request =
        load_transit_request(repository().join("examples/requests/transit_openov_groningen.json"))
            .expect("transit request loads");
    request.modes.street_access = TransitStreetAccessModel::Network;
    assert!(
        validate_network_street_access_modes(&request).expect("walk-only network modes are valid")
    );

    request.modes.access = vec![AccessMode::Bicycle];
    request.modes.egress = vec![AccessMode::Bicycle];
    assert!(validate_network_street_access_modes(&request).is_err());
}

#[test]
fn hong_kong_escalator_fixture_uses_materialized_source_feature() {
    let mapping = netweevil_ingest::load_gpkg_mapping(
        repository().join("examples/ingest/hong_kong_pedestrian_mapping.yml"),
    )
    .expect("Hong Kong mapping loads");
    assert_eq!(mapping.materialize_both_directions_for.len(), 33);
    assert!(
        mapping
            .materialize_both_directions_for
            .contains(&250_009_423)
    );

    let scenario = netweevil_query::load_scenario_overlay(
        repository().join("examples/scenarios/hong_kong_central_escalator_example.yml"),
    )
    .expect("Central-Mid-Levels scenario loads");
    assert_eq!(scenario.features.len(), 1);
    assert_eq!(scenario.features[0].source_feature_id, 250_009_423);
    assert!(scenario.features[0].replace_rules);
}

/// Example request documents name local files that the loaders inline, so
/// the executed requests carry content only.
#[test]
fn example_requests_inline_their_referenced_files() {
    let requests = repository().join("examples/requests");
    let route =
        netweevil_query::load_route_request(requests.join("hong_kong_example_temporal_route.json"))
            .expect("temporal route example loads");
    assert!(route.temporal.scenario.is_some());
    assert!(!route.temporal.holidays.is_empty());
    assert!(!route.temporal.overlays[0].rows.is_empty());
    netweevil_query::load_betweenness_request(requests.join("hong_kong_example_betweenness.json"))
        .expect("betweenness example loads");
    netweevil_query::load_service_area_sequence_request(
        requests.join("hong_kong_example_service_area_sequence.json"),
    )
    .expect("service-area sequence example loads");
    let batch = netweevil_query::load_scenario_batch_request(
        requests.join("hong_kong_example_scenario_batch.yml"),
    )
    .expect("scenario batch example loads");
    assert_eq!(batch.scenarios.len(), 2);
}

#[test]
fn directions_flags_override_the_api_shaped_request_file() {
    let AnalyzeCommand::Directions(args) = parse_analyze(&[
        "directions",
        "--dataset",
        "north-nl",
        "--profile",
        "car.yml",
        "--request",
        "directions.json",
        "--units",
        "imperial",
        "--driving-side",
        "left",
        "--facility-attribute",
        "indoor_kind",
    ]) else {
        panic!("expected analyze directions command");
    };
    let mut document =
        load_directions_request(&repository().join("examples/api/north_nl_directions.json"))
            .expect("API directions payload loads");
    assert_eq!(document.request.route_id, "groningen_directions");
    args.apply_to(&mut document.directions_options);

    // The file's language stays; the flags replace units, side and attribute.
    let options = document.directions_options;
    assert_eq!(options.language.as_deref(), Some("nl"));
    assert_eq!(options.units, DistanceUnits::Imperial);
    assert_eq!(options.driving_side, Some(DrivingSide::Left));
    assert_eq!(options.facility_attribute.as_deref(), Some("indoor_kind"));

    // A bare route request reads as a directions request with default options.
    let bare = load_directions_request(&repository().join("examples/requests/route.json"))
        .expect("bare route request loads");
    assert_eq!(bare.directions_options, DirectionsOptions::default());
}

#[test]
fn directions_run_writes_the_api_result_and_a_run_manifest() {
    let root = std::env::temp_dir().join(format!(
        "netweevil-cli-directions-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let paths = WorkspacePaths::discover(&root).expect("workspace");
    publish_street_dataset(&paths, "street");
    let profile_path = repository().join("examples/profiles/car_research_v1.yml");
    crate::profile::profile_compile(&paths, "street", &profile_path).expect("profile compiles");
    let request_path = root.join("directions.json");
    std::fs::write(
        &request_path,
        serde_json::json!({
            "request": {
                "route_id": "cli-directions",
                "origin": {"id": "a", "lon": 6.5, "lat": 53.2},
                "destination": {"id": "b", "lon": 6.503, "lat": 53.2},
                "snap": {"max_distance_m": 50.0}
            },
            "directions_options": {"language": "fi", "units": "imperial"}
        })
        .to_string(),
    )
    .unwrap();
    let AnalyzeCommand::Directions(args) = parse_analyze(&[
        "directions",
        "--dataset",
        "street",
        "--profile",
        profile_path.to_str().unwrap(),
        "--request",
        request_path.to_str().unwrap(),
        "--language",
        "nl",
        "--driving-side",
        "left",
    ]) else {
        panic!("expected analyze directions command");
    };
    let profile = load_profile(&profile_path).unwrap();
    let read_json = |path: &Path| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    let outcome = run_directions_analysis(&paths, &profile, &args).map(|run| {
        let (_, stored) = run.expect("one analysis");
        (
            read_json(&stored.result_path),
            read_json(&stored.manifest_path),
        )
    });
    let _ = std::fs::remove_dir_all(&root);
    let (result, manifest) = outcome.expect("directions run succeeds");

    // The result has the `/v1/directions` result shape.
    assert_eq!(result["language"], "nl");
    assert_eq!(result["units"], "imperial");
    assert_eq!(result["driving_side"], "left");
    assert_eq!(result["driving_side_origin"], "request");
    assert_eq!(result["route"]["route_id"], "cli-directions");
    let maneuvers = result["maneuvers"].as_array().unwrap();
    assert_eq!(maneuvers.first().unwrap()["kind"], "depart");
    assert_eq!(maneuvers.last().unwrap()["kind"], "arrive");

    assert_eq!(manifest["run_kind"], "directions");
    assert_eq!(manifest["dataset_id"], "street");
    assert_eq!(
        manifest["effective_request"]["directions_options"]["language"],
        "nl"
    );
}

#[test]
fn location_allocation_run_merges_flags_into_the_request_and_writes_every_format() {
    let root = std::env::temp_dir().join(format!(
        "netweevil-cli-siting-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let paths = WorkspacePaths::discover(&root).expect("workspace");
    publish_street_dataset(&paths, "street");
    let profile_path = repository().join("examples/profiles/car_research_v1.yml");
    crate::profile::profile_compile(&paths, "street", &profile_path).expect("profile compiles");
    let demand_path = root.join("demand.csv");
    std::fs::write(
        &demand_path,
        "id,lon,lat,weight,segment,elderly\n\
         west,6.5001,53.2,4,\"car\",1\n\
         mid,6.5022,53.2,1,car,0\n\
         east,6.5044,53.2,2,car,3\n",
    )
    .unwrap();
    let candidates_path = root.join("sites.geojson");
    std::fs::write(
        &candidates_path,
        serde_json::json!({"type": "FeatureCollection", "features": [
            {"type": "Feature", "properties": {"id": "w", "capacity": 10},
             "geometry": {"type": "Point", "coordinates": [6.5002, 53.2]}},
            {"type": "Feature", "properties": {"id": "e"},
             "geometry": {"type": "Point", "coordinates": [6.5043, 53.2]}}
        ]})
        .to_string(),
    )
    .unwrap();
    // The file asks for two facilities by p-center; the flags replace both.
    let request_path = root.join("siting.json");
    std::fs::write(
        &request_path,
        serde_json::json!({"request": {
            "analysis_id": "cli-siting",
            "demand": {"type": "points", "points": []},
            "candidates": {"type": "demand"},
            "problem": {"objective": {"type": "minimize_max_impedance"}, "facilities": 2},
            "scenarios": [{"name": "elderly", "weight_field": "elderly"}]
        }})
        .to_string(),
    )
    .unwrap();
    let read_json = |path: &Path| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    let run = |out: &str, extra: &[&str]| {
        let out = root.join(out);
        let mut args = vec![
            "location-allocation",
            "--dataset",
            "street",
            "--profile",
            profile_path.to_str().unwrap(),
            "--mode",
            "car_research_v1:600",
            "--problem",
            "p-median",
            "--facilities",
            "1",
            "--out",
            out.to_str().unwrap(),
        ];
        // The exported demand table has no `elderly` field for the
        // scenario of the request file.
        if !extra.contains(&"--demand") {
            args.extend([
                "--request",
                request_path.to_str().unwrap(),
                "--demand",
                demand_path.to_str().unwrap(),
                "--candidates",
                candidates_path.to_str().unwrap(),
            ]);
        }
        args.extend(extra);
        let AnalyzeCommand::LocationAllocation(args) = parse_analyze(&args) else {
            panic!("expected analyze location-allocation command");
        };
        location_allocation::run_location_allocation_analysis(&paths, &args)
            .map(|(_, stored)| stored)
    };
    let outcome = (|| -> Result<_> {
        let json = run("result.json", &[])?;
        let geojson = run("result.geojson", &["--scenario", "elderly"])?;
        let csv = run("result.csv", &["--direction", "from-facility"])?;
        // Every table to a GeoPackage, one of them also to CSV; the
        // GeoPackage then feeds the next run as demand and candidates.
        let sites_csv = root.join("sites.csv");
        let write = format!("sites={}", sites_csv.display());
        let package = run("result.gpkg", &["--write", &write])?;
        let demand_layer = format!("{}:demand", package.result_path.display());
        let candidate_layer = format!("{}:candidates", package.result_path.display());
        let again = run(
            "again.geojson",
            &[
                "--demand",
                &demand_layer,
                "--candidates",
                &candidate_layer,
                "--table",
                "candidates",
            ],
        )?;
        let again = read_json(&again.result_path);
        anyhow::ensure!(
            std::fs::read_to_string(&sites_csv)?.starts_with("id,lon,lat,candidate,required,"),
            "sites table"
        );
        let chosen = again["features"]
            .as_array()
            .map(|features| {
                features
                    .iter()
                    .filter(|feature| feature["properties"]["chosen"] == true)
                    .map(|feature| feature["properties"]["id"].clone())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        anyhow::ensure!(
            again["features"].as_array().map(Vec::len) == Some(2) && chosen == ["w"],
            "candidates table of the GeoPackage run: {again}"
        );
        anyhow::ensure!(
            run("result.json", &["--table", "sites"]).is_err(),
            "a table of a .json result is refused"
        );
        Ok((
            read_json(&json.result_path),
            read_json(&json.manifest_path),
            read_json(&geojson.result_path),
            std::fs::read_to_string(&csv.result_path)?,
            run("result.txt", &[]).is_err(),
            run("result.json", &["--mode", "bike"])
                .unwrap_err()
                .to_string(),
        ))
    })();
    let _ = std::fs::remove_dir_all(&root);
    let (result, manifest, geojson, csv, bad_extension, bad_mode) =
        outcome.expect("location-allocation runs succeed");

    assert_eq!(result["analysis_id"], "cli-siting");
    assert_eq!(result["demand_count"], 3);
    assert_eq!(result["candidate_count"], 2);
    assert_eq!(result["modes"][0]["cutoff_s"], 600.0);
    assert_eq!(
        result["solution"]["objective"]["name"],
        "weighted_impedance"
    );
    // The heavy western demand wins the single facility.
    assert_eq!(result["sites"][0]["id"], "w");
    assert_eq!(result["scenarios"][0]["name"], "elderly");
    assert_eq!(manifest["run_kind"], "location_allocation");
    assert_eq!(manifest["dataset_id"], "street");
    assert_eq!(manifest["effective_request"]["problem"]["facilities"], 1);
    assert_eq!(
        manifest["effective_request"]["modes"][0]["profile_id"],
        "car_research_v1"
    );
    assert!(manifest["effective_request"]["demand"]["file"].is_string());

    // The elderly scenario picks the eastern site.
    let features = geojson["features"].as_array().unwrap();
    assert_eq!(features[0]["properties"]["kind"], "facility");
    assert_eq!(features[0]["properties"]["id"], "e");
    assert_eq!(csv.lines().count(), 4);
    assert!(csv.lines().nth(1).unwrap().starts_with("west,"));
    assert!(bad_extension);
    assert!(bad_mode.contains("neither a --profile id"), "{bad_mode}");
}

/// Writes a two-way, 300 m "Hoofdstraat" over four nodes as dataset `id`.
fn publish_street_dataset(paths: &WorkspacePaths, id: &str) {
    use netweevil_core::{
        AccessMask, CacheBundleId, DirectedEdge, EdgeBasedTopology, EdgeId, NO_FEATURE_ROW, NodeId,
        NodeSpatialIndex, RoadClass, SurfaceClass, TOPOLOGY_BUNDLE_SCHEMA_VERSION,
        TopologyEdgeLayers, TopologyNode,
    };
    use netweevil_persist::manifest::{BundleRef, DatasetManifest};

    let nodes = (0..4)
        .map(|node| TopologyNode::new(6.5 + f64::from(node) * 0.0015, 53.2, 0.0))
        .collect::<Vec<_>>();
    let edges = (0..3)
        .flat_map(|node| [(node, node + 1), (node + 1, node)])
        .enumerate()
        .map(|(index, (from, to))| DirectedEdge {
            edge_id: EdgeId(index as u32),
            from: NodeId(from),
            to: NodeId(to),
            source_way_id: 1,
            length_m: 100,
            ascent_m: 0.0,
            descent_m: 0.0,
            feature_row: NO_FEATURE_ROW,
            source_direction: if from < to { 1 } else { -1 },
            temporal_rule_id: None,
            duration_s: None,
            road_class: RoadClass::Residential,
            surface: SurfaceClass::Asphalt,
            smoothness: Default::default(),
            access_mask: AccessMask::new(AccessMask::CAR),
            is_toll: false,
            max_speed_kph: None,
            lanes: None,
            name_index: Some(0),
            flags: 0,
        })
        .collect::<Vec<_>>();
    let topology = TopologyBundle {
        schema_version: TOPOLOGY_BUNDLE_SCHEMA_VERSION,
        source_path: "street".into(),
        edge_based_topology: EdgeBasedTopology::build(nodes.len(), edges.len(), |index| {
            (edges[index].from.0, edges[index].to.0)
        }),
        spatial_index: NodeSpatialIndex::build(&nodes),
        node_component_ids: vec![0; nodes.len()].into(),
        edge_component_ids: vec![0; edges.len()].into(),
        nodes: nodes.into(),
        edge_layers: TopologyEdgeLayers::from_directed_edges(&edges),
        turn_restrictions: Vec::new(),
        names: Vec::new(),
        feature_attributes: Default::default(),
        temporal_rule_sets: Vec::new(),
        elevation: Default::default(),
        regions: Default::default(),
    };
    let bundle_ref = |dir: &Path, name: String| BundleRef {
        path: dir.join(format!("{name}.bin")).display().to_string(),
        bundle_id: CacheBundleId::new(name),
    };
    let topology_ref = bundle_ref(&paths.topology_bundles_dir, format!("topology-{id}"));
    netweevil_persist::write_topology_bundle(&topology_ref.path, &topology).unwrap();
    let names_ref = bundle_ref(&paths.edge_name_bundles_dir, format!("names-{id}"));
    netweevil_persist::write_edge_name_bundle(
        &names_ref.path,
        &EdgeNameBundle::from_names(vec!["Hoofdstraat".into()]),
    )
    .unwrap();
    let mut manifest: DatasetManifest = serde_json::from_value(serde_json::json!({
        "dataset_id": id,
        "label": id,
        "source_path": "street.osm.pbf",
        "source_size_bytes": 0,
        "imported_at": "2026-10-01T00:00:00Z",
        "build_stage": "topology_ready",
    }))
    .unwrap();
    manifest.topology_bundle = Some(topology_ref);
    manifest.edge_name_bundle = Some(names_ref);
    netweevil_persist::write_dataset_manifest(paths, &manifest).unwrap();
}

#[test]
fn vrp_run_reads_and_writes_every_format() {
    let root = std::env::temp_dir().join(format!(
        "netweevil-cli-vrp-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let paths = WorkspacePaths::discover(&root).expect("workspace");
    publish_street_dataset(&paths, "street");
    let profile_path = repository().join("examples/profiles/car_research_v1.yml");
    crate::profile::profile_compile(&paths, "street", &profile_path).expect("profile compiles");
    let fleet_path = root.join("fleet.json");
    std::fs::write(
        &fleet_path,
        serde_json::json!({
            "depots": [{"id": "hub", "lon": 6.5, "lat": 53.2}],
            "vehicle_types": [{"type_id": "van", "depot": "hub", "count": 2, "capacity": [3]}],
            "vehicles": []
        })
        .to_string(),
    )
    .unwrap();
    let jobs_path = root.join("jobs.csv");
    std::fs::write(
        &jobs_path,
        "id,lon,lat,delivery,service_s,earliest_s,latest_s\n\
         near,6.5015,53.2,1,30,,\n\
         mid,6.5030,53.2,1,30,0,3600\n\
         far,6.5045,53.2,2,30,,\n",
    )
    .unwrap();
    // The file asks for distance; the flag replaces it.
    let request_path = root.join("vrp.json");
    std::fs::write(
        &request_path,
        serde_json::json!({"request": {
            "analysis_id": "cli-vrp",
            "fleet": {"vehicle_types": [{"type_id": "none"}]},
            "objective": {"minimize": "distance"},
            "options": {"seed": 1, "threads": 1, "max_iterations": 100}
        }})
        .to_string(),
    )
    .unwrap();
    let read_json = |path: &Path| -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    let parse = |args: &[&str]| {
        let AnalyzeCommand::Vrp(args) = parse_analyze(args) else {
            panic!("expected analyze vrp command");
        };
        args
    };
    let run = |out: &str, extra: &[&str]| {
        let out = root.join(out);
        let mut args = vec![
            "vrp",
            "--dataset",
            "street",
            "--profile",
            profile_path.to_str().unwrap(),
            "--request",
            request_path.to_str().unwrap(),
            "--fleet",
            fleet_path.to_str().unwrap(),
            "--jobs",
            jobs_path.to_str().unwrap(),
            "--out",
            out.to_str().unwrap(),
        ];
        args.extend(extra);
        vrp::run_vrp_analysis(&paths, &parse(&args)).map(|(_, stored)| stored)
    };
    let problem_path = root.join("problem.vrp");
    let outcome = (|| -> Result<_> {
        let json = run(
            "result.json",
            &[
                "--minimize",
                "time",
                "--geometry",
                "--export-problem",
                problem_path.to_str().unwrap(),
            ],
        )?;
        let geojson = run("result.geojson", &[])?;
        let csv = run("result.csv", &[])?;
        let sol = run("result.sol", &[])?;
        let vroom = run("vroom.json", &["--output-format", "vroom"])?;
        // The exported problem is solved again without the network,
        // from the routes just written.
        let again = root.join("again.sol");
        let (replayed, _) = vrp::run_vrp_analysis(
            &paths,
            &parse(&[
                "vrp",
                "--request",
                problem_path.to_str().unwrap(),
                "--initial-solution",
                sol.result_path.to_str().unwrap(),
                "--max-iterations",
                "50",
                "--threads",
                "1",
                "--out",
                again.to_str().unwrap(),
            ]),
        )?;
        // The VROOM answer is a problem's worth of ids; a VROOM problem
        // runs on the same network.
        let vroom_problem = root.join("vroom-problem.json");
        std::fs::write(
            &vroom_problem,
            serde_json::json!({
                "vehicles": [{"id": 1, "start": [6.5, 53.2], "end": [6.5, 53.2]}],
                "jobs": [{"id": 5, "location": [6.5030, 53.2]}, {"id": 6, "location": [6.5015, 53.2]}]
            })
            .to_string(),
        )?;
        let (from_vroom, _) = vrp::run_vrp_analysis(
            &paths,
            &parse(&[
                "vrp",
                "--dataset",
                "street",
                "--profile",
                profile_path.to_str().unwrap(),
                "--input",
                vroom_problem.to_str().unwrap(),
                "--max-iterations",
                "50",
                "--out",
                root.join("from-vroom.json").to_str().unwrap(),
                "--output-format",
                "vroom",
            ]),
        )?;
        Ok((
            read_json(&json.result_path),
            read_json(&json.manifest_path),
            read_json(&geojson.result_path),
            std::fs::read_to_string(&csv.result_path)?,
            std::fs::read_to_string(&sol.result_path)?,
            read_json(&vroom.result_path),
            std::fs::read_to_string(&problem_path)?,
            replayed,
            std::fs::read_to_string(&again)?,
            from_vroom,
            read_json(&root.join("from-vroom.json")),
            run("result.txt", &[]).is_err(),
            run("result.json", &["--minimize", "money"])
                .unwrap_err()
                .to_string(),
        ))
    })();
    let _ = std::fs::remove_dir_all(&root);
    let (
        result,
        manifest,
        geojson,
        csv,
        sol,
        vroom,
        problem,
        replayed,
        again,
        from_vroom,
        vroom_answer,
        bad_extension,
        bad_objective,
    ) = outcome.expect("vehicle routing runs succeed");

    assert_eq!(result["analysis_id"], "cli-vrp");
    assert_eq!(result["objective"]["minimize"], "time");
    assert_eq!(result["feasible"], true, "{result}");
    assert_eq!(result["jobs"], 3);
    assert_eq!(result["vehicles"], 2);
    // Capacity 3 for demand 4: two routes.
    assert_eq!(result["routes"].as_array().unwrap().len(), 2);
    assert!(result["routes"][0]["geometry"].is_array());
    assert_eq!(manifest["run_kind"], "vehicle_routing");
    assert_eq!(manifest["dataset_id"], "street");
    assert_eq!(
        manifest["effective_request"]["fleet"]["depots"][0]["id"],
        "hub"
    );
    assert!(manifest["effective_request"]["jobs"]["file"].is_string());

    let features = geojson["features"].as_array().unwrap();
    assert_eq!(
        features
            .iter()
            .filter(|feature| feature["properties"]["feature_type"] == "route")
            .count(),
        2
    );
    assert!(csv.starts_with("route,vehicle,"));
    assert!(csv.contains(",far,"));
    assert_eq!(
        sol.lines()
            .filter(|line| line.starts_with("Route #"))
            .count(),
        2
    );
    assert_eq!(vroom["code"], 0);
    assert_eq!(vroom["routes"].as_array().unwrap().len(), 2);
    assert!(problem.contains("EDGE_WEIGHT_FORMAT"), "{problem}");
    let cost = result["summary"]["cost"].as_f64().unwrap();
    assert!((replayed.result.plan.summary.cost - cost).abs() < 0.01 * cost.max(1.0));
    assert!(again.lines().last().unwrap().starts_with("Cost "));
    assert!(from_vroom.result.plan.feasible);
    assert_eq!(vroom_answer["routes"][0]["vehicle"], 1);
    assert_eq!(vroom_answer["summary"]["unassigned"], 0);
    assert!(bad_extension);
    assert!(bad_objective.contains("cost_model"), "{bad_objective}");
}

#[test]
fn vrp_fixture_example_runs() {
    let root = std::env::temp_dir().join(format!(
        "netweevil-cli-vrp-example-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let paths = WorkspacePaths::discover(&root).expect("workspace");
    publish_street_dataset(&paths, "street");
    let profile_path = repository().join("examples/profiles/car_research_v1.yml");
    crate::profile::profile_compile(&paths, "street", &profile_path).expect("profile compiles");
    let request_path = repository().join("examples/requests/vrp_fixture.json");
    let AnalyzeCommand::Vrp(args) = parse_analyze(&[
        "vrp",
        "--dataset",
        "street",
        "--profile",
        profile_path.to_str().unwrap(),
        "--request",
        request_path.to_str().unwrap(),
    ]) else {
        panic!("expected analyze vrp command");
    };
    let outcome = vrp::run_vrp_analysis(&paths, &args);
    let _ = std::fs::remove_dir_all(&root);
    let (outcome, stored) = outcome.expect("the example runs");
    let plan = &outcome.result.plan;
    assert!(plan.feasible);
    assert_eq!(plan.routes.len(), 2);
    assert_eq!(plan.summary.unassigned, 0);
    // Without --out the result goes to the runs directory as JSON.
    assert!(
        stored
            .result_path
            .to_string_lossy()
            .ends_with("-result.json")
    );

    // The larger examples parse as requests, and the fleet file as a fleet.
    for name in ["requests/vrp_groningen.json", "api/vrp.json"] {
        let mut value: serde_json::Value = serde_json::from_str(
            &std::fs::read_to_string(repository().join("examples").join(name)).unwrap(),
        )
        .unwrap();
        if let Some(inner) = value.get_mut("request") {
            value = inner.take();
        }
        serde_json::from_value::<netweevil_fleetplan::VrpRequest>(value)
            .unwrap_or_else(|error| panic!("{name}: {error}"));
    }
    let fleet =
        vrp::read_fleet(&repository().join("examples/requests/vrp_fleet_groningen.json")).unwrap();
    serde_json::from_value::<netweevil_fleetplan::Fleet>(fleet).expect("fleet file");
    let vroom = std::fs::read_to_string(repository().join("examples/api/vrp_vroom.json")).unwrap();
    netweevil_fleetplan::vrp::io::vroom::parse_vroom(&vroom).expect("VROOM example");
}

#[test]
fn point_file_flags_reach_the_reader() {
    let AnalyzeCommand::Matrix(args) = parse_analyze(&[
        "matrix",
        "--dataset",
        "groningen",
        "--profile",
        "car.yml",
        "--origins",
        "city.gpkg",
        "--origins-layer",
        "homes",
        "--destinations",
        "city.gpkg",
        "--destinations-layer",
        "shops",
        "--id-column",
        "name",
        "--crs",
        "EPSG:28992",
    ]) else {
        panic!("expected analyze matrix command");
    };
    let origins = args.points.file(&args.origins, args.origins_layer.as_ref());
    assert_eq!(origins.layer.as_deref(), Some("homes"));
    assert_eq!(origins.id_column.as_deref(), Some("name"));
    assert_eq!(origins.crs.as_deref(), Some("EPSG:28992"));
    let destinations = args
        .points
        .file(&args.destinations, args.destinations_layer.as_ref());
    assert_eq!(destinations.layer.as_deref(), Some("shops"));

    let AnalyzeCommand::ServiceArea(args) = parse_analyze(&[
        "service-area",
        "--dataset",
        "groningen",
        "--profile",
        "car.yml",
        "--request",
        "reach.json",
        "--origins",
        "stops.geojson",
    ]) else {
        panic!("expected analyze service-area command");
    };
    assert_eq!(args.origins.as_deref(), Some(Path::new("stops.geojson")));
    let AnalyzeCommand::Od(args) = parse_analyze(&[
        "od",
        "--dataset",
        "groningen",
        "--profile",
        "car.yml",
        "--pairs",
        "trips.gpkg",
        "--pairs-layer",
        "trips",
    ]) else {
        panic!("expected analyze od command");
    };
    assert_eq!(args.pairs_layer.as_deref(), Some("trips"));
}

#[test]
fn gis_readers_give_points_and_pairs_of_a_geojson_file() {
    let folder = std::env::temp_dir().join(format!("netweevil-cli-points-{}", std::process::id()));
    fs::create_dir_all(&folder).unwrap();
    let path = folder.join("city.geojson");
    let document = serde_json::json!({"type": "FeatureCollection", "features": [
        {"type": "Feature", "properties": {"name": "home"},
         "geometry": {"type": "Point", "coordinates": [6.55, 53.21]}},
        {"type": "Feature", "properties": {"name": "commute"},
         "geometry": {"type": "LineString", "coordinates": [[6.55, 53.21], [6.57, 53.22]]}}
    ]});
    fs::write(&path, document.to_string()).unwrap();
    let reference = netweevil_query::PointFileReference {
        id_column: Some("name".into()),
        ..netweevil_query::PointFileReference::new(&path)
    };
    let points = (GIS_POINT_FILE_READERS.points)(&reference).unwrap();
    assert_eq!(points.len(), 2);
    assert_eq!((points[0].id.as_str(), points[0].lon), ("home", 6.55));
    let pairs = (GIS_POINT_FILE_READERS.pairs)(&reference).unwrap();
    assert_eq!(pairs.len(), 1);
    assert_eq!(pairs[0].pair_id, "commute");
    assert_eq!(pairs[0].origin.id, "commute:source");
    assert_eq!(
        (pairs[0].destination.lon, pairs[0].destination.lat),
        (6.57, 53.22)
    );
    let _ = fs::remove_dir_all(&folder);
}

#[test]
fn batch_commands_take_a_memory_budget() {
    let budget = Some("512MB".parse::<netweevil_query::MemoryBudget>().unwrap());
    let common = ["--dataset", "nl", "--profile", "car.yml"];
    let parse = |subcommand: &[&str]| {
        let mut args = subcommand.to_vec();
        args.extend(common);
        args.extend(["--memory-budget", "512MB"]);
        parse_analyze(&args)
    };
    let AnalyzeCommand::Matrix(args) =
        parse(&["matrix", "--origins", "o.gpkg", "--destinations", "d.gpkg"])
    else {
        panic!("expected the matrix command");
    };
    assert_eq!(args.memory_budget, budget);
    let AnalyzeCommand::Od(args) = parse(&["od", "--pairs", "pairs.csv"]) else {
        panic!("expected the od command");
    };
    assert_eq!(args.memory_budget, budget);
    let AnalyzeCommand::Accessibility(args) = parse(&[
        "accessibility",
        "--origins",
        "o.gpkg",
        "--destination",
        "shops=shops.gpkg",
    ]) else {
        panic!("expected the accessibility command");
    };
    assert_eq!(args.memory_budget, budget);
    let AnalyzeCommand::ServiceArea(args) = parse(&["service-area", "--request", "areas.json"])
    else {
        panic!("expected the service-area command");
    };
    assert_eq!(args.memory_budget, budget);

    // A size that is not one is refused when the command line is read.
    let error = crate::Cli::try_parse_from([
        "netweevil",
        "analyze",
        "od",
        "--dataset",
        "nl",
        "--profile",
        "car.yml",
        "--pairs",
        "pairs.csv",
        "--memory-budget",
        "plenty",
    ])
    .unwrap_err();
    assert!(error.to_string().contains("512MB or 2GB"), "{error}");
}

#[test]
fn a_memory_budget_writes_csv_block_by_block_without_forced_geometry() {
    let budget = Some("512MB".parse::<netweevil_query::MemoryBudget>().unwrap());
    let (csv, json, gpkg) = (Path::new("m.CSV"), Path::new("m.json"), Path::new("m.gpkg"));
    // Without a budget a CSV or GIS file makes the request return routes.
    assert!(output_forces_geometry(Some(csv), None));
    assert!(output_forces_geometry(Some(gpkg), None));
    assert!(!output_forces_geometry(Some(json), None));
    assert!(!output_forces_geometry(None, None));
    // Under a budget the CSV rows keep the geometry setting of the request.
    assert!(!output_forces_geometry(Some(csv), budget));
    assert!(output_forces_geometry(Some(gpkg), budget));

    // Only a CSV file of a request without a cost model is written in blocks.
    assert_eq!(block_wise_csv(Some(csv), budget, false), Some(csv));
    assert_eq!(block_wise_csv(Some(csv), budget, true), None);
    assert_eq!(block_wise_csv(Some(json), budget, false), None);
    assert_eq!(block_wise_csv(Some(gpkg), budget, false), None);
    assert_eq!(block_wise_csv(None, budget, false), None);
    assert_eq!(block_wise_csv(Some(csv), None, false), None);
}
