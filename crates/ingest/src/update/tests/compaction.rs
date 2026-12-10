//! Compacted imports, their updates and their routes.

use super::*;
use crate::{CompactionMode, CompactionOptions};
use netweevil_persist::manifest::DatasetCompaction;

/// [`osm_grid`] with three shape nodes on every block of every street, up
/// to about 2 m off the straight line.
fn wiggly_grid() -> Vec<OsmObj> {
    // Offsets across the street in 1e-7 degrees: a centimetre or less per
    // unit.
    const OFFSETS: [i32; 7] = [0, 30, -180, 5, 60, -40, 250];
    let mut positions = std::collections::HashMap::new();
    for object in osm_grid() {
        if let OsmObj::Node(node) = object {
            positions.insert(node.id.0, (node.decimicro_lon, node.decimicro_lat));
        }
    }
    let mut shape_nodes = Vec::new();
    let mut objects = Vec::new();
    for object in osm_grid() {
        let OsmObj::Way(mut way) = object else {
            objects.push(object);
            continue;
        };
        if !(100..300).contains(&way.id.0) {
            objects.push(OsmObj::Way(way));
            continue;
        }
        let mut nodes = vec![way.nodes[0]];
        for pair in way.nodes.clone().windows(2) {
            let (from, to) = (positions[&pair[0].0], positions[&pair[1].0]);
            for step in 1..=3 {
                let id = 50_000 + shape_nodes.len() as i64;
                let offset = OFFSETS[shape_nodes.len() % OFFSETS.len()];
                let along = |from: i32, to: i32| from + (to - from) * step / 4;
                // Row ways run east: offset north. Column ways the reverse.
                let (lon, lat) = if from.1 == to.1 {
                    (along(from.0, to.0), from.1 + offset)
                } else {
                    (from.0 + offset, along(from.1, to.1))
                };
                shape_nodes.push(osm_node_at(id, lon, lat));
                nodes.push(osmpbfreader::NodeId(id));
            }
            nodes.push(pair[1]);
        }
        way.nodes = nodes;
        objects.push(OsmObj::Way(way));
    }
    // Nodes come first in an extract.
    let first_way = objects
        .iter()
        .position(|object| matches!(object, OsmObj::Way(_)))
        .expect("the grid has ways");
    objects.splice(first_way..first_way, shape_nodes);
    objects
}

fn import_compacted(
    paths: &WorkspacePaths,
    source: &Path,
    name: &str,
    tolerance_m: Option<f64>,
) -> DatasetManifest {
    import_dataset(
        paths,
        &[source.to_path_buf()],
        DatasetImportOptions {
            name: name.to_string(),
            source: source.display().to_string(),
            compaction: tolerance_m.map(|tolerance_m| CompactionOptions {
                tolerance_m,
                ..Default::default()
            }),
            ..Default::default()
        },
        |_| {},
    )
    .expect("dataset imports")
}

fn compaction(manifest: &DatasetManifest) -> &DatasetCompaction {
    manifest
        .compaction
        .as_ref()
        .expect("compaction is recorded")
}

/// Pairs of grid junctions, spread so every junction is an origin and a
/// destination.
fn junction_pairs() -> Vec<(Point, Point)> {
    let points = (0..GRID_SIDE)
        .flat_map(|row| {
            (0..GRID_SIDE).map(move |col| (6.5 + col as f64 * 0.001, 53.2 + row as f64 * 0.001))
        })
        .collect::<Vec<_>>();
    let mut pairs = Vec::new();
    for (from, &origin) in points.iter().enumerate() {
        for (to, &destination) in points.iter().enumerate() {
            if (to + points.len() - from) % 5 == 1 {
                pairs.push((origin, destination));
            }
        }
    }
    pairs
}

#[test]
fn compacted_imports_route_between_junctions_like_the_full_import() {
    let dir = TempDir::new("compact-routes");
    let paths = WorkspacePaths::discover(dir.path()).expect("workspace");
    let source = dir.join("wiggly.osm.pbf");
    write_pbf(&source, &wiggly_grid());

    let full = import_compacted(&paths, &source, "full", None);
    assert!(full.compaction.is_none());
    let full_meta = full.topology_meta.as_ref().unwrap();
    let profile = car_profile();
    let full_engines = engines(&full, &profile);
    let pairs = junction_pairs();

    let mut previous_nodes = full_meta.node_count;
    for (name, tolerance_m) in [("t0", 0.0), ("t1", 1.0), ("t5", 5.0)] {
        let compacted = import_compacted(&paths, &source, name, Some(tolerance_m));
        let summary = compaction(&compacted);
        let meta = compacted.topology_meta.as_ref().unwrap();
        assert_eq!(summary.tolerance_m, tolerance_m);
        assert_eq!(summary.source_node_count, full_meta.node_count);
        assert_eq!(summary.source_edge_count, full_meta.edge_count);
        assert_eq!(
            summary.removed_node_count,
            full_meta.node_count - meta.node_count
        );
        assert_eq!(
            summary.removed_edge_count,
            full_meta.edge_count - meta.edge_count
        );
        assert!(summary.max_deviation_m <= tolerance_m);
        assert!(meta.node_count <= previous_nodes);
        previous_nodes = meta.node_count;
        // The junctions and their restrictions stay.
        assert!(meta.node_count >= (GRID_SIDE * GRID_SIDE) as u64);
        assert_eq!(meta.turn_count, full_meta.turn_count);
        assert_eq!(
            meta.connected_components.as_ref().unwrap().component_count,
            full_meta
                .connected_components
                .as_ref()
                .unwrap()
                .component_count
        );

        // The snapshot lists exactly the nodes the topology keeps, and
        // holds the removed ones with the other source nodes.
        let snapshot: OsmSourceSnapshot =
            read_source_snapshot_bundle(&compacted.source_snapshot_bundle.as_ref().unwrap().path)
                .expect("snapshot reads");
        assert_eq!(snapshot.topology_node_ids.len() as u64, meta.node_count);
        OsmSourceState::from_snapshot(snapshot, &topology(&compacted))
            .expect("the snapshot restores the source state");

        // Distance, travel time and cost between junctions do not change,
        // with and without the CCH.
        let compacted_engines = engines(&compacted, &profile);
        let routable = assert_same_routes(&full_engines.exact, &compacted_engines.exact, &pairs);
        assert!(routable > 500, "{routable} routable pairs");
        assert_same_routes(
            &compacted_engines.exact,
            &compacted_engines.accelerated,
            &pairs,
        );
    }
    // No shape node is further off than 5 m. The ones left are next to the
    // junction of a turn restriction.
    let junctions = (GRID_SIDE * GRID_SIDE) as u64;
    assert!(
        (junctions..=junctions + 16).contains(&previous_nodes),
        "{previous_nodes} nodes"
    );
}

#[test]
fn junction_imports_route_between_junctions_like_the_full_import() {
    let dir = TempDir::new("junction-routes");
    let paths = WorkspacePaths::discover(dir.path()).expect("workspace");
    let source = dir.join("wiggly.osm.pbf");
    write_pbf(&source, &wiggly_grid());

    let full = import_compacted(&paths, &source, "full", None);
    let full_meta = full.topology_meta.as_ref().unwrap();
    let profile = car_profile();
    let full_engines = engines(&full, &profile);
    let pairs = junction_pairs();

    let mut node_counts = Vec::new();
    for (name, tolerance_m) in [("j0", 0.0), ("j1", 1.0), ("j5", 5.0)] {
        let junction = import_dataset(
            &paths,
            std::slice::from_ref(&source),
            DatasetImportOptions {
                name: name.to_string(),
                source: source.display().to_string(),
                compaction: Some(CompactionOptions {
                    tolerance_m,
                    mode: CompactionMode::Junction,
                }),
                ..Default::default()
            },
            |_| {},
        )
        .expect("dataset imports");
        let summary = compaction(&junction);
        let meta = junction.topology_meta.as_ref().unwrap();
        assert_eq!(summary.mode, CompactionMode::Junction);
        assert_eq!(summary.tolerance_m, tolerance_m);
        assert_eq!(
            summary.removed_node_count,
            full_meta.node_count - meta.node_count
        );
        assert!(summary.max_deviation_m <= tolerance_m);
        assert!(summary.max_along_shift_m <= tolerance_m);
        assert_eq!(meta.turn_count, full_meta.turn_count);
        node_counts.push(meta.node_count);

        // The bundle on disk holds the polylines.
        let bundle = topology(&junction);
        assert!(bundle.has_edge_shapes());
        assert_eq!(
            bundle.edge_layers.shapes.point_count() as u64,
            summary.shape_point_count
        );

        // The snapshot restores the source state of a junction dataset.
        let snapshot: OsmSourceSnapshot =
            read_source_snapshot_bundle(&junction.source_snapshot_bundle.as_ref().unwrap().path)
                .expect("snapshot reads");
        assert_eq!(snapshot.topology_node_ids.len() as u64, meta.node_count);
        OsmSourceState::from_snapshot(snapshot, &bundle)
            .expect("the snapshot restores the source state");

        // Distance, travel time and cost between junctions do not change,
        // with and without the CCH.
        let junction_engines = engines(&junction, &profile);
        let routable = assert_same_routes(&full_engines.exact, &junction_engines.exact, &pairs);
        assert!(routable > 500, "{routable} routable pairs");
        assert_same_routes(
            &junction_engines.exact,
            &junction_engines.accelerated,
            &pairs,
        );
    }
    // The graph does not depend on the tolerance: only the polylines do.
    assert!(node_counts.windows(2).all(|pair| pair[0] == pair[1]));
    let junctions = (GRID_SIDE * GRID_SIDE) as u64;
    assert!(
        (junctions..=junctions + 16).contains(&node_counts[0]),
        "{} nodes",
        node_counts[0]
    );
}

#[test]
fn updates_keep_the_compaction_of_the_dataset() {
    let dir = TempDir::new("compact-update");
    let paths = WorkspacePaths::discover(dir.path()).expect("workspace");
    let fixture = write_fixture(&dir, &wiggly_grid(), &osm_grid_edits());
    let imported = import_compacted(&paths, &fixture.base, "city", Some(1.0));
    let full = import_compacted(&paths, &fixture.edited, "city_full", Some(1.0));
    assert!(compaction(&imported).removed_node_count > 0);

    let updated = update(
        &paths,
        "city",
        DatasetUpdateInput::OsmChanges(vec![fixture.change.clone()]),
        ReorderPolicy::Never,
    )
    .manifest;
    assert_same_topology(&dir, &updated, &full);
    assert_eq!(updated.compaction, full.compaction);

    // A replacement extract is compacted the same way.
    let replaced = update(
        &paths,
        "city",
        DatasetUpdateInput::Source(fixture.base.clone()),
        ReorderPolicy::Never,
    )
    .manifest;
    assert_same_topology(&dir, &replaced, &imported);
    assert_eq!(replaced.compaction, imported.compaction);
}

#[test]
fn updates_keep_the_junction_compaction_of_the_dataset() {
    let dir = TempDir::new("junction-update");
    let paths = WorkspacePaths::discover(dir.path()).expect("workspace");
    let fixture = write_fixture(&dir, &wiggly_grid(), &osm_grid_edits());
    let import = |source: &Path, name: &str| {
        import_dataset(
            &paths,
            &[source.to_path_buf()],
            DatasetImportOptions {
                name: name.to_string(),
                source: source.display().to_string(),
                compaction: Some(CompactionOptions {
                    tolerance_m: 1.0,
                    mode: CompactionMode::Junction,
                }),
                ..Default::default()
            },
            |_| {},
        )
        .expect("dataset imports")
    };
    let imported = import(&fixture.base, "city");
    let full = import(&fixture.edited, "city_full");
    assert_eq!(compaction(&imported).mode, CompactionMode::Junction);
    assert!(compaction(&imported).shape_point_count > 0);

    // An update gives the topology and the polylines a fresh import of
    // the edited source has.
    let updated = update(
        &paths,
        "city",
        DatasetUpdateInput::OsmChanges(vec![fixture.change.clone()]),
        ReorderPolicy::Never,
    )
    .manifest;
    assert_same_topology(&dir, &updated, &full);
    assert_eq!(updated.compaction, full.compaction);
}

#[test]
fn a_dataset_is_recompacted_from_its_source_snapshot() {
    let dir = TempDir::new("compact-again");
    let paths = WorkspacePaths::discover(dir.path()).expect("workspace");
    let source = dir.join("wiggly.osm.pbf");
    write_pbf(&source, &wiggly_grid());
    import_compacted(&paths, &source, "city", Some(1.0));
    let coarse = import_compacted(&paths, &source, "coarse", Some(5.0));
    let full = import_compacted(&paths, &source, "full", None);

    let recompacted = update(
        &paths,
        "city",
        DatasetUpdateInput::Compaction(Some(CompactionOptions {
            tolerance_m: 5.0,
            ..Default::default()
        })),
        ReorderPolicy::Always,
    )
    .manifest;
    assert_same_topology(&dir, &recompacted, &coarse);
    assert_eq!(recompacted.compaction, coarse.compaction);
    assert_eq!(recompacted.last_update.as_ref().unwrap().kind, "compaction");

    // The snapshot still holds every source node.
    let restored = update(
        &paths,
        "city",
        DatasetUpdateInput::Compaction(None),
        ReorderPolicy::Always,
    )
    .manifest;
    assert_same_topology(&dir, &restored, &full);
    assert!(restored.compaction.is_none());

    let error = update_dataset(
        &paths,
        DatasetUpdateOptions {
            dataset_id: "city".to_string(),
            input: DatasetUpdateInput::Compaction(Some(CompactionOptions {
                tolerance_m: -1.0,
                ..Default::default()
            })),
            reorder: ReorderPolicy::Always,
        },
        |_| {},
    )
    .unwrap_err();
    assert!(error.to_string().contains("compaction tolerance"));
}

#[test]
fn a_network_built_from_bytes_in_memory_is_the_imported_one() {
    let dir = TempDir::new("compact-memory");
    let paths = WorkspacePaths::discover(dir.path()).expect("workspace");
    let source = dir.join("wiggly.osm.pbf");
    write_pbf(&source, &wiggly_grid());
    let bytes = std::fs::read(&source).expect("extract reads");
    let encoded = |mut bundle: TopologyBundle, name: &str| {
        bundle.source_path.clear();
        let path = dir.join(name);
        netweevil_persist::write_topology_bundle(&path, &bundle).expect("topology writes");
        std::fs::read(path).expect("topology reads back")
    };

    for (name, compaction) in [
        ("plain", None),
        (
            "compact",
            Some(CompactionOptions {
                tolerance_m: 1.0,
                ..Default::default()
            }),
        ),
    ] {
        let imported = import_compacted(
            &paths,
            &source,
            name,
            compaction.map(|options| options.tolerance_m),
        );
        let built = crate::build_network_from_pbf_bytes(
            bytes.clone(),
            &crate::NetworkBuildOptions {
                compaction,
                acceleration: true,
            },
            |_| {},
        )
        .expect("network builds from bytes");
        assert!(
            encoded(built.topology.clone(), "memory.bin")
                == encoded(topology(&imported), "file.bin")
        );
        assert_eq!(built.compaction, imported.compaction);
        assert_eq!(
            serde_json::to_value(&built.meta).unwrap(),
            serde_json::to_value(&imported.topology_meta).unwrap()
        );
        // The in-memory network routes without touching the workspace.
        let acceleration = built.acceleration.expect("the CCH was requested");
        assert_eq!(
            acceleration.source_topology_bundle_id.0,
            crate::MEMORY_TOPOLOGY_BUNDLE_ID
        );
        let metrics = netweevil_profile::compile_profile_bundle(
            &car_profile(),
            &built.topology,
            acceleration.source_topology_bundle_id.clone(),
        )
        .expect("profile compiles");
        let engine = PreparedRoutingEngine::new(Arc::new(built.topology), Arc::new(metrics), None)
            .expect("engine builds");
        let imported_engines = engines(&imported, &car_profile());
        assert!(assert_same_routes(&engine, &imported_engines.exact, &junction_pairs()) > 500);
    }
}

/// Routes between nodes that every build keeps, on a real extract.
///
/// Not part of the default run: it needs an extract. Run it with
/// `NETWEEVIL_COMPACTION_PBF=<extract.osm.pbf> cargo test --release -p
/// netweevil-ingest real_extract -- --ignored --nocapture`.
/// `NETWEEVIL_COMPACTION_PROFILE` names another profile than
/// `examples/profiles/car_north_nl_2026_05.yml`.
#[test]
#[ignore = "needs NETWEEVIL_COMPACTION_PBF"]
fn real_extract_routes_between_kept_nodes_do_not_change() {
    let source = PathBuf::from(
        std::env::var("NETWEEVIL_COMPACTION_PBF").expect("NETWEEVIL_COMPACTION_PBF is set"),
    );
    let profile = load_profile(std::env::var("NETWEEVIL_COMPACTION_PROFILE").map_or_else(
        |_| {
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../examples/profiles/car_north_nl_2026_05.yml")
        },
        PathBuf::from,
    ))
    .expect("profile loads");
    let dir = TempDir::new("compact-real");
    let paths = WorkspacePaths::discover(dir.path()).expect("workspace");

    let full = import_compacted(&paths, &source, "full", None);
    let fine = import_compacted(&paths, &source, "fine", Some(1.0));
    let coarse = import_compacted(&paths, &source, "coarse", Some(5.0));
    let key = |node: &netweevil_core::TopologyNode| (node.lon().to_bits(), node.lat().to_bits());
    let fine_nodes = topology(&fine)
        .nodes
        .iter()
        .map(key)
        .collect::<std::collections::HashSet<_>>();
    // Nodes of the coarse build that the fine build also keeps, in a
    // fixed pseudo-random order.
    let shared = topology(&coarse)
        .nodes
        .iter()
        .filter(|node| fine_nodes.contains(&key(node)))
        .map(|node| (node.lon(), node.lat()))
        .collect::<Vec<_>>();
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut next = || {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        shared[(state >> 33) as usize % shared.len()]
    };
    let pairs = (0..2000).map(|_| (next(), next())).collect::<Vec<_>>();

    // A snap radius of a centimetre: every point is a node, so no route
    // starts or ends part-way along an edge.
    let route = |engine: &PreparedRoutingEngine, origin: Point, destination: Point| {
        let request: RouteRequest = serde_json::from_value(serde_json::json!({
            "route_id": "kept",
            "origin": {"id": "origin", "lon": origin.0, "lat": origin.1},
            "destination": {"id": "destination", "lon": destination.0, "lat": destination.1},
            "snap": {"max_distance_m": 0.01},
        }))
        .expect("route request parses");
        engine.execute_route(&request).ok().map(|route| {
            (
                route.summary.total_distance_m,
                route.summary.total_travel_time_s,
                route.summary.total_generalized_cost,
            )
        })
    };
    let full_engine = engines(&full, &profile).exact;
    let expected = pairs
        .iter()
        .map(|&(origin, destination)| route(&full_engine, origin, destination))
        .collect::<Vec<_>>();
    drop(full_engine);
    let mut failed = false;
    for (name, manifest) in [("1 m", &fine), ("5 m", &coarse)] {
        let engine = engines(manifest, &profile).exact;
        let (mut routable, mut worst_cost, mut worst_time, mut worst_distance) =
            (0, 0.0_f64, 0.0_f64, 0_u64);
        for (&(origin, destination), expected) in pairs.iter().zip(&expected) {
            let found = route(&engine, origin, destination);
            assert_eq!(found.is_some(), expected.is_some());
            let (Some(found), Some(expected)) = (found, *expected) else {
                continue;
            };
            routable += 1;
            worst_distance = worst_distance.max(found.0.abs_diff(expected.0));
            worst_time = worst_time.max((found.1 - expected.1).abs());
            worst_cost = worst_cost.max((found.2 - expected.2).abs());
            if found.0 != expected.0 || (found.2 - expected.2).abs() > 1.0e-6 {
                eprintln!("  {origin:?} -> {destination:?}: {expected:?} became {found:?}");
            }
        }
        eprintln!(
            "{name}: {routable} of {} pairs routable; largest difference: {worst_distance} m, \
             {worst_time:.9} s, cost {worst_cost:.9}",
            pairs.len()
        );
        assert!(routable > pairs.len() / 4);
        failed |= worst_distance != 0 || worst_time > 1.0e-6 || worst_cost > 1.0e-6;
    }
    assert!(!failed, "routes between kept nodes changed");
}
