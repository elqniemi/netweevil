use axum::response::IntoResponse;

use super::*;
use netweevil_core::{
    AccessMask, BuildStage, CacheBundleId, DatasetId, DirectedEdge, EdgeBasedTopology, EdgeId,
    NO_FEATURE_ROW, NodeId, NodeSpatialIndex, RoadClass, SurfaceClass,
    TOPOLOGY_BUNDLE_SCHEMA_VERSION, TopologyBundle, TopologyEdgeLayers, TopologyNode,
};
use netweevil_persist::manifest::{BundleRef, DatasetManifest};
use netweevil_persist::{write_dataset_manifest, write_topology_bundle};
use netweevil_transit_patterns::TransitFeedRouter;

fn temp_workspace() -> WorkspacePaths {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    WorkspacePaths::discover(std::env::temp_dir().join(format!("netweevil-ws-test-{unique}")))
        .unwrap()
}

/// Request fields that name files resolve only inside the state directory
/// (uploads, saved profiles) or the example profiles; server paths, `..`
/// traversal and path-shaped ids are rejected before any file is opened.
#[test]
fn workspace_requests_cannot_reach_files_outside_the_state_directory() {
    let paths = temp_workspace();
    let outside = paths.root.join("outside.yml");
    fs::write(&outside, "profile: {}\n").unwrap();
    fs::write(paths.uploads_dir.join("city.osm.pbf"), b"pbf").unwrap();
    fs::write(paths.profiles_dir.join("car.yml"), "profile: {}\n").unwrap();

    assert_eq!(
        resolve_upload(&paths, "city.osm.pbf").unwrap(),
        paths.uploads_dir.join("city.osm.pbf")
    );
    let outside_text = outside.display().to_string();
    for source in [
        outside_text.as_str(),
        "../outside.yml",
        "uploads/../../outside.yml",
        "/etc/hosts",
    ] {
        assert!(resolve_upload(&paths, source).is_err(), "{source}");
    }

    let saved = paths.profiles_dir.join("car.yml").canonicalize().unwrap();
    assert_eq!(resolve_profile_source(&paths, "car.yml").unwrap(), saved);
    assert_eq!(
        resolve_profile_source(&paths, &saved.display().to_string()).unwrap(),
        saved
    );
    let traversal = paths.profiles_dir.join("../../outside.yml");
    for profile in [
        outside_text.as_str(),
        traversal.to_str().unwrap(),
        "../outside.yml",
        "/etc/hosts",
    ] {
        assert!(
            resolve_profile_source(&paths, profile).is_err(),
            "{profile}"
        );
    }

    for id in ["../uploads/evil", "/etc/passwd", "a/b", ""] {
        assert!(!is_identifier(id), "{id}");
    }
    assert!(remove_dataset(&paths, "../../outside").is_err());
    remove_workspace_file(&paths, &paths.state_dir.join("../outside.yml"));
    assert!(
        outside.exists(),
        "files outside .netweevil are never deleted"
    );
    let _ = fs::remove_dir_all(&paths.root);
}

/// Two-way residential street over `node_count` nodes 100 m apart.
fn street(node_count: u32) -> TopologyBundle {
    let mut edges = Vec::new();
    for node in 0..node_count - 1 {
        for (from, to) in [(node, node + 1), (node + 1, node)] {
            edges.push(DirectedEdge {
                edge_id: EdgeId(edges.len() as u32),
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
                name_index: None,
                flags: 0,
            });
        }
    }
    let nodes = (0..node_count)
        .map(|node| TopologyNode::new(6.5 + f64::from(node) * 0.0015, 53.2, 0.0))
        .collect::<Vec<_>>();
    TopologyBundle {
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
    }
}

/// Writes `topology` as the current build of dataset `city`.
fn publish(paths: &WorkspacePaths, topology: &TopologyBundle, build: &str) {
    let bundle_id = CacheBundleId::new(format!("topology-city-{build}"));
    let path = paths
        .topology_bundles_dir
        .join(format!("{}.bin", bundle_id.0));
    write_topology_bundle(&path, topology).expect("topology writes");
    let manifest: DatasetManifest = serde_json::from_value(json!({
        "dataset_id": "city",
        "label": "city",
        "source_path": "city.osm.pbf",
        "source_size_bytes": 0,
        "imported_at": "2026-10-01T00:00:00Z",
        "build_stage": BuildStage::TopologyReady,
    }))
    .expect("manifest parses");
    write_dataset_manifest(
        paths,
        &DatasetManifest {
            dataset_id: DatasetId::new("city"),
            topology_bundle: Some(BundleRef {
                bundle_id,
                path: path.display().to_string(),
            }),
            ..manifest
        },
    )
    .expect("manifest writes");
}

#[test]
fn reload_swaps_in_an_updated_build_and_recompiles_stale_profiles() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("netweevil-api-reload-{unique}"));
    let paths = WorkspacePaths::discover(&root).expect("workspace");
    let selection = WorkspaceConfig {
        dataset_id: "city".to_string(),
        default_profile: concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/profiles/car_research_v1.yml"
        )
        .to_string(),
        ..Default::default()
    };
    publish(&paths, &street(3), "first");
    let workspace = Workspace::new(paths.clone(), None);
    reload_runtime(&workspace, &selection, |_| {}).expect("first build loads");
    let serving = workspace.runtime().expect("runtime loaded");

    publish(&paths, &street(5), "second");
    let summary = reload_runtime(&workspace, &selection, |_| {}).expect("second build loads");

    assert_eq!(summary["topology_bundle_id"], "topology-city-second");
    let reloaded = workspace.runtime().expect("runtime swapped");
    assert_eq!(reloaded.topology.nodes.len(), 5);
    // A request that held the previous runtime keeps a consistent view.
    assert_eq!(serving.topology.nodes.len(), 3);
    let profile = &reloaded.profiles[&reloaded.default_profile_id];
    assert_eq!(
        profile.manifest.topology_bundle_id,
        Some(CacheBundleId::new("topology-city-second"))
    );
    assert_eq!(profile.manifest.edge_count, Some(8));
    let compiled = read_compiled_profile_manifests(&paths).expect("compiled manifests read");
    assert_eq!(compiled.len(), 1);
    assert_eq!(
        compiled[0].topology_bundle_id,
        Some(CacheBundleId::new("topology-city-second"))
    );
    std::fs::remove_dir_all(root).expect("temporary workspace removed");
}

/// Every profile template, and the copies of the vehicle templates under
/// `examples/profiles`, parses, declares the mode it is listed under, and
/// compiles to a profile that can use a street open to every mode.
#[test]
fn profile_templates_and_their_examples_compile() {
    let mut topology = street(3);
    topology.edge_layers.update_profile_rows(|profile| {
        profile.access_mask = AccessMask::new(AccessMask::ALL);
    });
    let example_dir =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/profiles");
    let examples = [
        ("truck", "truck_hgv_v1.yml"),
        ("bus", "bus_city_v1.yml"),
        ("taxi", "taxi_v1.yml"),
        ("motorcycle", "motorcycle_v1.yml"),
        ("moped", "moped_v1.yml"),
    ];
    let templates = PROFILE_TEMPLATES.iter().map(|template| {
        (
            template.template_id,
            template.mode,
            template.yaml.to_string(),
        )
    });
    let example_profiles = examples.iter().map(|&(template_id, file)| {
        let template = PROFILE_TEMPLATES
            .iter()
            .find(|template| template.template_id == template_id)
            .expect("example has a template");
        let yaml = fs::read_to_string(example_dir.join(file)).expect("example profile reads");
        (file, template.mode, yaml)
    });
    for (name, mode, yaml) in templates.chain(example_profiles) {
        let profile: ProfileDocument =
            serde_yaml::from_str(&yaml).unwrap_or_else(|error| panic!("{name} parses: {error}"));
        profile
            .validate()
            .unwrap_or_else(|error| panic!("{name} validates: {error}"));
        assert_eq!(
            serde_json::to_value(profile.profile.mode).unwrap(),
            json!(mode),
            "{name}"
        );
        let compiled = netweevil_profile::compile_profile_bundle(
            &profile,
            &topology,
            CacheBundleId::new("street"),
        )
        .unwrap_or_else(|error| panic!("{name} compiles: {error}"));
        assert!(
            compiled
                .edge_metrics
                .iter()
                .all(|metric| metric.generalized_cost().is_some()),
            "{name} cannot use the street"
        );
    }
}

fn write_gtfs_dir(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    for (name, text) in [
        (
            "agency.txt",
            "agency_id,agency_name,agency_url,agency_timezone\nA,Fixture,https://example.test,Europe/Amsterdam\n",
        ),
        (
            "stops.txt",
            "stop_id,stop_name,stop_lat,stop_lon\nA,Alpha,53.0,6.0\nB,Beta,53.0,6.02\n",
        ),
        (
            "routes.txt",
            "route_id,route_short_name,route_long_name,route_type\nR,1,Line 1,3\n",
        ),
        (
            "trips.txt",
            "route_id,service_id,trip_id,trip_headsign\nR,WEEK,T1,Beta\n",
        ),
        (
            "calendar.txt",
            "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\nWEEK,1,1,1,1,1,1,1,20260501,20260831\n",
        ),
        (
            "stop_times.txt",
            "trip_id,arrival_time,departure_time,stop_id,stop_sequence\nT1,08:10:00,08:10:00,A,1\nT1,08:20:00,08:20:00,B,2\n",
        ),
    ] {
        fs::write(dir.join(name), text).unwrap();
    }
}

/// A feed imported with `timetable: patterns` covers the whole calendar,
/// answers routes and service areas, and refuses what only the other layout
/// has.
#[tokio::test]
async fn pattern_feeds_are_imported_loaded_and_dispatched() {
    use crate::transit::{transit_route_handler, transit_service_area_handler};

    let paths = temp_workspace();
    let source = paths.uploads_dir.join("feed");
    write_gtfs_dir(&source);
    let (manifest, _) = import_pattern_feed(
        &paths,
        &source,
        &PatternImportOptions {
            name: "wide".into(),
            ..PatternImportOptions::default()
        },
        "feed",
    )
    .unwrap();
    assert_eq!(manifest.service_days, 123);
    assert!(manifest.bundle_path.ends_with("transit-wide.patterns"));
    let stored: Value = read_json(paths.transit_feeds_dir.join("wide.json")).unwrap();
    assert_eq!(stored["timetable"], "patterns");

    let refusal = crate::gtfs_editor::base_manifest(&paths, "wide").unwrap_err();
    assert!(
        refusal.to_string().contains("default timetable"),
        "{refusal}"
    );

    let state = crate::traffic::tests::state();
    let runtime = state.runtime().unwrap_or_else(|_| panic!("a runtime"));
    let load = |known: Option<&crate::state::LoadedTransitFeed>| {
        crate::state::load_transit_feed(&paths, "test", &Default::default(), "wide", known).unwrap()
    };
    let first = load(None);
    let again = load(Some(&first));
    let (TransitFeedRouter::Patterns(left), TransitFeedRouter::Patterns(right)) =
        (&first.router, &again.router)
    else {
        panic!("a pattern feed");
    };
    assert!(Arc::ptr_eq(left, right), "an unchanged feed is shared");
    runtime.insert_transit_feed(again);
    let request = json!({"feed_id": "wide", "request": {
        "route_id": "late",
        "origin": {"id": "o", "lon": 6.0, "lat": 53.0},
        "destination": {"id": "d", "lon": 6.02, "lat": 53.0},
        "time": {"datetime": "2026-08-30T08:00:00"},
        "modes": {"max_access_distance_m": 100.0, "max_egress_distance_m": 100.0}
    }});
    let route = |payload: &Value| {
        transit_route_handler(
            State(state.clone()),
            Json(serde_json::from_value(payload.clone()).unwrap()),
        )
    };
    let Ok(Json(response)) = route(&request).await else {
        panic!("the route fails");
    };
    let response = serde_json::to_value(response).unwrap();
    assert_eq!(
        response["service"]["route_engine"],
        "trip_pattern_rounds_street_transit"
    );
    assert_eq!(response["result"]["outcome"], "scheduled");

    let mut alternatives = request.clone();
    alternatives["request"]["alternatives"] = json!({"max_routes": 3});
    let error = route(&alternatives).await.err().expect("a refusal");
    let response = error.into_response();
    assert_eq!(response.status(), axum::http::StatusCode::BAD_REQUEST);
    let message = crate::traffic::tests::body(response).await["error"].to_string();
    assert!(message.contains("alternatives.max_routes"), "{message}");
    assert!(message.contains("default timetable"), "{message}");

    let area = json!({"feed_id": "wide", "request": {
        "analysis_id": "area",
        "origins": [request["request"]["origin"]],
        "time": request["request"]["time"],
        "modes": request["request"]["modes"],
        "max_travel_time_s": 3600,
        "returns": {"include_stop_segments": false}
    }});
    let response = transit_service_area_handler(
        State(state.clone()),
        Query(serde_json::from_value(json!({})).unwrap()),
        Json(serde_json::from_value(area).unwrap()),
    )
    .await
    .unwrap_or_else(|_| panic!("the service area fails"));
    let response = crate::traffic::tests::body(response).await;
    assert_eq!(response["result"]["stops"].as_array().unwrap().len(), 2);

    let _ = fs::remove_dir_all(&paths.root);
}

#[tokio::test]
async fn the_default_timetable_needs_a_first_service_date() {
    let state = crate::traffic::tests::state();
    let payload = json!({"source": "feed.zip", "name": "no_such_feed_yet"});
    let error =
        import_transit_handler(State(state), Json(serde_json::from_value(payload).unwrap()))
            .await
            .err()
            .expect("a refusal");
    let response = crate::traffic::tests::body(error.into_response()).await;
    assert!(response["error"].to_string().contains("service_start"));
}

/// Imports a feed with one trip of `stops` stops and registers it as `bus`.
fn publish_feed(paths: &WorkspacePaths, stops: usize, imported_at: &str) {
    let gtfs = paths.root.join("gtfs");
    std::fs::create_dir_all(&gtfs).expect("feed directory");
    let mut stop_rows = String::from("stop_id,stop_name,stop_lat,stop_lon\n");
    let mut time_rows = String::from("trip_id,arrival_time,departure_time,stop_id,stop_sequence\n");
    for stop in 0..stops {
        stop_rows.push_str(&format!("s{stop},Stop {stop},53.2,6.{stop}\n"));
        time_rows.push_str(&format!("t,08:0{stop}:00,08:0{stop}:00,s{stop},{stop}\n"));
    }
    for (name, text) in [
        (
            "agency.txt",
            "agency_name,agency_url,agency_timezone\nA,https://example.org,Europe/Amsterdam\n",
        ),
        ("stops.txt", stop_rows.as_str()),
        ("routes.txt", "route_id,route_type\nr,3\n"),
        ("trips.txt", "route_id,service_id,trip_id\nr,day,t\n"),
        ("stop_times.txt", time_rows.as_str()),
        (
            "calendar_dates.txt",
            "service_id,date,exception_type\nday,20261214,1\n",
        ),
    ] {
        std::fs::write(gtfs.join(name), text).expect("feed table");
    }
    let bundle = netweevil_transit::import_gtfs(
        &gtfs,
        netweevil_transit::TransitImportOptions {
            name: "bus".into(),
            source_label: "bus".into(),
            service_start_date: "2026-12-14".into(),
            service_days: 1,
            realtime_details: false,
        },
    )
    .expect("feed imports");
    let bundle_path = paths.transit_bundles_dir.join("bus.bin");
    netweevil_transit::write_transit_bundle(&bundle_path, &bundle).expect("bundle writes");
    assert_eq!(
        netweevil_transit::read_transit_bundle_stops(&bundle_path)
            .expect("stops read")
            .len(),
        stops
    );
    std::fs::create_dir_all(&paths.transit_feeds_dir).expect("manifest directory");
    std::fs::write(
        paths.transit_feeds_dir.join("bus.json"),
        json!({
            "feed_id": "bus",
            "label": "bus",
            "source_path": gtfs.display().to_string(),
            "imported_at": imported_at,
            "service_start_date": "2026-12-14",
            "service_days": 1,
            "agency_timezone": bundle.agency_timezone,
            "time_origin_unix_s": bundle.time_origin_unix_s,
            "stop_count": stops,
            "route_count": 1,
            "trip_count": 1,
            "connection_count": stops - 1,
            "bundle_path": bundle_path.display().to_string(),
        })
        .to_string(),
    )
    .expect("feed manifest");
}

#[test]
fn reload_shares_an_unchanged_transit_feed_and_reads_a_new_one() {
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let root = std::env::temp_dir().join(format!("netweevil-api-feeds-{unique}"));
    let paths = WorkspacePaths::discover(&root).expect("workspace");
    let selection = WorkspaceConfig {
        dataset_id: "city".to_string(),
        default_profile: concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../examples/profiles/car_research_v1.yml"
        )
        .to_string(),
        transit_feeds: vec!["bus".to_string()],
        ..Default::default()
    };
    publish(&paths, &street(3), "first");
    publish_feed(&paths, 3, "2026-12-11T00:00:00Z");
    let workspace = Workspace::new(paths.clone(), None);
    let loaded_router = || {
        reload_runtime(&workspace, &selection, |_| {}).expect("workspace loads");
        let runtime = workspace.runtime().expect("runtime loaded");
        let feed = runtime.transit_feed("bus").expect("feed loaded");
        Arc::clone(feed.router.connections("this test").expect("default"))
    };
    let first = loaded_router();
    let second = loaded_router();
    assert!(Arc::ptr_eq(&first, &second));

    publish_feed(&paths, 4, "2026-12-11T00:00:01Z");
    let third = loaded_router();
    assert!(!Arc::ptr_eq(&second, &third));
    assert_eq!(third.bundle().stops.len(), 4);
    std::fs::remove_dir_all(root).expect("temporary workspace removed");
}
