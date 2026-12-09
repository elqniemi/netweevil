//! Compacted imports, their updates and their routes.

use super::*;
use crate::CompactionOptions;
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
            compaction: tolerance_m.map(|tolerance_m| CompactionOptions { tolerance_m }),
            ..Default::default()
        },
        |_| {},
    )
    .expect("dataset imports")
}

fn compaction(manifest: &DatasetManifest) -> &DatasetCompaction {
    manifest.compaction.as_ref().expect("compaction is recorded")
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
    // The 5 m build removed every shape node: none is further off.
    assert_eq!(previous_nodes, (GRID_SIDE * GRID_SIDE) as u64);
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
        DatasetUpdateInput::Compaction(Some(CompactionOptions { tolerance_m: 5.0 })),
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
            input: DatasetUpdateInput::Compaction(Some(CompactionOptions { tolerance_m: -1.0 })),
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
        ("compact", Some(CompactionOptions { tolerance_m: 1.0 })),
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
        assert!(encoded(built.topology.clone(), "memory.bin") == encoded(topology(&imported), "file.bin"));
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
