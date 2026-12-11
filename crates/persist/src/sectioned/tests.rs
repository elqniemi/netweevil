use super::*;
use netweevil_core::{NodeId, RoutingEdge, TopologyNode};

fn edge_layers() -> TopologyEdgeLayers {
    let mut layers = TopologyEdgeLayers::with_capacity(2);
    for (from, to, temporal_rule_id, source_direction, name_index) in
        [(0, 1, None, 0, 0), (1, 0, Some(3), -1, u32::MAX)]
    {
        layers.routing.push(RoutingEdge::new(
            NodeId(from),
            NodeId(to),
            100,
            temporal_rule_id,
            0,
        ));
        layers.source_way_ids.push(42);
        layers.ascent_m.push(0.0);
        layers.descent_m.push(0.0);
        layers.feature_rows.push(netweevil_core::NO_FEATURE_ROW);
        layers.source_directions.push(source_direction);
        let row = layers.intern_profile(EdgeProfileAttributes::default());
        layers.push_profile_row_index(row);
        layers.name_indexes.push(name_index);
    }
    layers
}

fn topology() -> TopologyBundle {
    let mut bundle = TopologyBundle {
        schema_version: TOPOLOGY_BUNDLE_SCHEMA_VERSION,
        source_path: "city.osm.pbf".to_string(),
        nodes: vec![
            TopologyNode::new(1_141_000_000_f64 * 1e-7, 223_000_000_f64 * 1e-7, f64::NAN),
            TopologyNode::new(114.2, 22.4, f64::NAN),
        ]
        .into(),
        edge_layers: edge_layers(),
        turn_restrictions: Vec::new(),
        names: Vec::new(),
        edge_based_topology: EdgeBasedTopology::default(),
        spatial_index: None,
        node_component_ids: vec![0, 0].into(),
        edge_component_ids: vec![0, 0].into(),
        feature_attributes: FeatureAttributeTable::default(),
        temporal_rule_sets: Vec::new(),
        regions: Default::default(),
        elevation: Default::default(),
    };
    bundle.edge_based_topology = EdgeBasedTopology::build(2, 2, |index| {
        let edge = bundle.edge_layers.routing[index];
        (edge.from.0, edge.to.0)
    });
    bundle.spatial_index = NodeSpatialIndex::build(&bundle.nodes);
    bundle
}

fn shared(bytes: Vec<u8>) -> BundleBytes {
    let mut aligned = AlignedBytes::zeroed(bytes.len()).expect("buffer fits in memory");
    aligned.copy_from_slice(&bytes);
    std::sync::Arc::new(aligned)
}

fn topology_bytes(bundle: &TopologyBundle) -> Vec<u8> {
    let mut writer = SectionWriter::in_memory();
    encode_topology(&mut writer, bundle).unwrap();
    writer.into_bytes()
}

#[test]
fn topology_round_trips() {
    let bundle = topology();
    let read = read_topology_sectioned(&shared(topology_bytes(&bundle)), Path::new("t.bin"))
        .expect("current topology reads");
    assert_eq!(read.edge_based_topology, bundle.edge_based_topology);
    assert_eq!(read.spatial_index, bundle.spatial_index);
    assert_eq!(
        read.nodes[0].lon().to_bits(),
        bundle.nodes[0].lon().to_bits()
    );
    assert_eq!(
        read.nodes[1].lat().to_bits(),
        bundle.nodes[1].lat().to_bits()
    );
    assert!(read.nodes[1].z().is_nan());
    assert_eq!(read.routing_edge(1).temporal_rule_id(), Some(3));
    assert_eq!(read.routing_edge(0).temporal_rule_id(), None);
    assert_eq!(read.edge_source_direction(1), -1);
    assert_eq!(read.edge_name_index(0), Some(0));
    assert_eq!(read.edge_name_index(1), None);
    assert_eq!(read.edge_source_way_id(1), 42);
    assert_eq!(read.edge_layers.profile_rows().len(), 1);

    // Arrays are stored verbatim, whatever other columns would give.
    let mut edited = bundle.clone();
    edited
        .edge_based_topology
        .edge_transition_edges
        .make_mut()
        .reverse();
    edited.edge_component_ids = vec![5, 6].into();
    if let Some(index) = edited.spatial_index.as_mut() {
        index.cell_width_deg *= 2.0;
    }
    let read = read_topology_sectioned(&shared(topology_bytes(&edited)), Path::new("t.bin"))
        .expect("explicit structures read");
    assert_eq!(read.edge_based_topology, edited.edge_based_topology);
    assert_eq!(read.edge_component_ids, vec![5, 6]);
    assert_eq!(read.spatial_index, edited.spatial_index);
}

#[test]
fn large_sections_deflate_and_round_trip() {
    // Spans three deflate chunks.
    let compressible: Vec<u8> = (0..2_500_000_u32).map(|value| (value % 7) as u8).collect();
    let small = vec![1_u8, 2, 3];
    let mut writer = SectionWriter::in_memory();
    writer.write_section(compressible.clone()).unwrap();
    writer.write_section(small.clone()).unwrap();
    let mut bytes = writer.into_bytes();
    assert!(
        bytes.len() < compressible.len() / 4,
        "large section is deflated"
    );
    let mut reader = SectionReader::new(&bytes, Path::new("b.bin")).unwrap();
    assert_eq!(&*reader.next_section().unwrap(), compressible.as_slice());
    assert_eq!(&*reader.next_section().unwrap(), small.as_slice());
    assert!(reader.next_section().is_err());

    let header = MAGIC_LEN;
    bytes.truncate(bytes.len() - 4);
    assert!(SectionReader::new(&bytes, Path::new("b.bin")).is_err());
    bytes[header + 9] ^= 0xff;
    assert!(SectionReader::new(&bytes[..header + 40], Path::new("b.bin")).is_err());
}

#[test]
fn rejects_an_unrecognized_magic_or_schema() {
    let mut bytes = topology_bytes(&topology());
    bytes[..8].copy_from_slice(b"INVALID!");
    let error = read_topology_sectioned(&shared(bytes), Path::new("topology.bin"))
        .expect_err("an unrecognized magic is rejected");
    assert!(
        error.to_string().contains("re-import the dataset"),
        "{error}"
    );

    let mut stale = topology();
    stale.schema_version -= 1;
    let error = read_topology_sectioned(&shared(topology_bytes(&stale)), Path::new("topology.bin"))
        .expect_err("a mismatched schema version is rejected");
    assert!(
        error.to_string().contains("re-import the dataset"),
        "{error}"
    );
}

#[test]
fn elevation_raster_tiles_load_individually() {
    use netweevil_core::{DemFormat, DemSourceInfo, RasterCrs, RasterGrid};
    let grid = RasterGrid {
        columns: 5,
        rows: 3,
        min_x: 0.0,
        max_y: 30.0,
        cell_width: 10.0,
        cell_height: 10.0,
    };
    let header = ElevationRasterHeader {
        schema_version: ELEVATION_RASTER_SCHEMA_VERSION,
        source: DemSourceInfo {
            path: "dem.asc".to_string(),
            format: DemFormat::AsciiGrid,
            crs: RasterCrs::Geographic,
            vertical_datum: None,
            grid,
        },
        grid,
        tile_size: 2,
    };
    assert_eq!((header.tile_columns(), header.tile_rows()), (3, 2));
    assert_eq!(header.tile_dimensions(2), (1, 2));
    assert_eq!(header.tile_dimensions(5), (1, 1));
    assert_eq!(header.cell_tile(4, 2), (5, 0));
    assert_eq!(header.cell_tile(3, 1), (1, 3));
    // Cell (column, row) holds `row * 10 + column + 0.5`, except one nodata cell.
    let tiles = (0..header.tile_count())
        .map(|tile| {
            let (columns, rows) = header.tile_dimensions(tile);
            let (first_column, first_row) = ((tile % 3) * 2, (tile / 3) * 2);
            (0..rows)
                .flat_map(|row| {
                    (0..columns).map(move |column| {
                        let (column, row) = (first_column + column, first_row + row);
                        if (column, row) == (1, 1) {
                            f64::NAN
                        } else {
                            (row * 10 + column) as f64 + 0.5
                        }
                    })
                })
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let dir = std::env::temp_dir().join(format!("netweevil-elevation-{}", std::process::id()));
    let path = dir.join("raster.bin");
    write_elevation_raster_sectioned(&path, &header, &tiles).unwrap();
    let reader = ElevationRasterReader::open(&path).unwrap();
    assert_eq!(reader.header(), &header);
    let (tile, offset) = header.cell_tile(3, 1);
    assert_eq!(reader.tile(tile).unwrap()[offset], 13.5);
    let (tile, offset) = header.cell_tile(1, 1);
    assert!(reader.tile(tile).unwrap()[offset].is_nan());
    assert_eq!(reader.tile(5).unwrap(), vec![24.5]);
    assert!(reader.tile(6).is_err());
    assert!(write_elevation_raster_sectioned(&path, &header, &tiles[1..]).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn file_writer_streams_the_same_bytes_and_cleans_up_when_dropped() {
    let dir = std::env::temp_dir().join(format!("netweevil-stream-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("topology.bin");
    write_topology_sectioned(&path, &topology()).expect("topology writes");
    assert_eq!(std::fs::read(&path).unwrap(), topology_bytes(&topology()));

    let dropped = dir.join("dropped.bin");
    let mut writer = SectionWriter::create(&dropped).unwrap();
    writer.write_section(vec![1, 2, 3]).unwrap();
    drop(writer);
    let leftovers = std::fs::read_dir(&dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with("dropped"))
        .count();
    assert_eq!(leftovers, 0, "an unfinished bundle leaves no file");
    std::fs::remove_dir_all(&dir).unwrap();
}

/// Every array a query reads borrows the bundle bytes: nothing is decoded
/// or copied at load.
#[test]
fn topology_arrays_are_views_of_the_file() {
    use netweevil_core::{EdgeShapesBuilder, ShapePoint};
    let mut bundle = topology();
    bundle.edge_layers.ascent_m = vec![0.0, 1.5].into();
    bundle.edge_layers.descent_m = vec![1.5, 0.0].into();
    bundle.edge_layers.feature_rows = vec![3, 4].into();
    bundle.edge_component_ids = vec![5, 6].into();
    bundle.regions.node_admin_area = vec![0, 1].into();
    bundle.regions.node_timezone = vec![1, 0].into();
    bundle.elevation.edge_max_uphill_permille = vec![7, 8].into();
    bundle.elevation.edge_max_downhill_permille = vec![8, 7].into();
    let mut builder = EdgeShapesBuilder::new();
    let row = builder.push_row(&[ShapePoint {
        lon: 114.15,
        lat: 22.35,
        z: 2.0,
        share: 0.5,
    }]);
    builder.set_edge(0, row, false);
    bundle.edge_layers.shapes = builder.finish();

    let file = shared(topology_bytes(&bundle));
    let range = file.bytes().as_ptr_range();
    let read = read_topology_sectioned(&file, Path::new("t.bin")).expect("topology reads");
    fn bytes<T: bytemuck::Pod>(values: &[T]) -> &[u8] {
        assert!(!values.is_empty());
        bytemuck::cast_slice(values)
    }
    let layers = &read.edge_layers;
    let adjacency = &read.edge_based_topology;
    let index = read.spatial_index.as_ref().unwrap();
    let (edge_rows, first_point, lon, lat, share, z) = layers.shapes.columns();
    for (name, array) in [
        ("nodes", bytes(&read.nodes)),
        ("cells", bytes(&index.cells)),
        ("cell nodes", bytes(&index.node_ids)),
        ("routing", bytes(&layers.routing)),
        ("way ids", bytes(&layers.source_way_ids)),
        ("ascents", bytes(&layers.ascent_m)),
        ("descents", bytes(&layers.descent_m)),
        ("feature rows", bytes(&layers.feature_rows)),
        ("directions", bytes(&layers.source_directions)),
        ("profile rows", bytes(layers.profile_row_index())),
        ("names", bytes(&layers.name_indexes)),
        ("node edges", bytes(&adjacency.node_first_out)),
        ("edge order", bytes(&adjacency.node_edge_order)),
        ("transitions", bytes(&adjacency.edge_transition_first_out)),
        ("next edges", bytes(&adjacency.edge_transition_edges)),
        ("node components", bytes(&read.node_component_ids)),
        ("edge components", bytes(&read.edge_component_ids)),
        ("areas", bytes(&read.regions.node_admin_area)),
        ("timezones", bytes(&read.regions.node_timezone)),
        ("uphill", bytes(&read.elevation.edge_max_uphill_permille)),
        (
            "downhill",
            bytes(&read.elevation.edge_max_downhill_permille),
        ),
        ("shape rows", bytes(edge_rows)),
        ("shape points", bytes(first_point)),
        ("shape longitudes", bytes(lon)),
        ("shape latitudes", bytes(lat)),
        ("shape shares", bytes(share)),
        ("shape heights", bytes(z)),
    ] {
        assert!(range.contains(&array.as_ptr()), "{name} were copied");
        assert_eq!(
            (array.as_ptr() as usize - range.start as usize) % RAW_ALIGNMENT,
            0,
            "{name} are not aligned"
        );
    }
    assert_eq!(layers.routing, bundle.edge_layers.routing);
    assert_eq!(layers.ascent_m, vec![0.0, 1.5]);
    assert_eq!(read.edge_descent_m(0), 1.5);
    assert_eq!(read.edge_component_ids, vec![5, 6]);
    assert_eq!(read.regions.node_timezone, vec![1, 0]);
    assert_eq!(topology_bytes(&read), topology_bytes(&bundle));
}

/// Readers do not look at the arrays, so writers refuse arrays that would
/// send a reader out of bounds.
#[test]
fn inconsistent_topologies_are_not_written() {
    type Damage = fn(&mut TopologyBundle);
    let cases: [(&str, Damage); 5] = [
        ("edge head", |bundle| {
            bundle.edge_layers.routing[0].to = NodeId(9);
        }),
        ("transition", |bundle| {
            bundle.edge_based_topology.edge_transition_edges[0] = 9;
        }),
        ("descending offsets", |bundle| {
            bundle.edge_based_topology.node_first_out[1] = 7;
        }),
        ("indexed node", |bundle| {
            bundle.spatial_index.as_mut().unwrap().node_ids[0] = 9;
        }),
        ("edge components", |bundle| {
            bundle.edge_component_ids = vec![1].into();
        }),
    ];
    for (name, damage) in cases {
        let mut bundle = topology();
        damage(&mut bundle);
        let mut writer = SectionWriter::in_memory();
        assert!(encode_topology(&mut writer, &bundle).is_err(), "{name}");
    }
}

#[test]
fn columns_with_one_value_for_every_edge_are_left_empty() {
    // No heights: the elevation columns are zero and stay empty once read.
    let bundle = topology();
    let read = read_topology_sectioned(&shared(topology_bytes(&bundle)), Path::new("t.bin"))
        .expect("topology reads");
    assert!(read.edge_layers.ascent_m.is_empty() && read.edge_layers.descent_m.is_empty());
    assert_eq!((read.edge_ascent_m(1), read.edge_descent_m(1)), (0.0, 0.0));
    assert_eq!(read.edge(1).ascent_m, 0.0);
    read.edge_layers
        .validate()
        .expect("empty columns are valid");
    assert!(read.edge_layers.feature_rows.is_empty());
    assert_eq!(read.edge(1).feature_row, NO_FEATURE_ROW);
    // Edge components equal to those of the tail nodes are left out.
    assert!(read.edge_component_ids.is_empty());
    assert_eq!(read.edge_component_id(0), Some(0));
    assert_eq!(read.edge_component_id(2), None);
    // Writing the slim bundle again gives the same file.
    assert_eq!(topology_bytes(&read), topology_bytes(&bundle));

    // An appended edge without heights keeps the columns empty; one with
    // heights fills them for every edge.
    let mut layers = read.edge_layers.clone();
    let mut edge = read.edge(0);
    layers.push_directed_edge(&edge);
    assert!(layers.ascent_m.is_empty());
    layers.validate().expect("still valid");
    edge.ascent_m = 2.0;
    layers.push_directed_edge(&edge);
    assert_eq!(layers.ascent_m, vec![0.0, 0.0, 0.0, 2.0]);
    assert_eq!(layers.descent_m, vec![0.0; 4]);
    layers.validate().expect("filled columns are valid");
}

fn acceleration() -> DatasetAccelerationBundle {
    DatasetAccelerationBundle::from_arcs(
        CacheBundleId::new("t"),
        Default::default(),
        vec![2, 0, 1],
        &[(2, 1), (2, 0), (0, 1)],
        &[(1, 2), (1, 0), (0, 2)],
    )
    .expect("valid hierarchy")
}

#[test]
fn acceleration_offsets_are_stored_in_32_bits() {
    let bundle = acceleration();
    let mut writer = SectionWriter::in_memory();
    encode_acceleration(&mut writer, &bundle).unwrap();
    let read = read_acceleration_sectioned(&shared(writer.into_bytes()), Path::new("a.bin"))
        .expect("acceleration bundle reads");
    assert!(read.upward_first_out.is_narrow());
    assert_eq!(read.upward_first_out, bundle.upward_first_out);
    assert_eq!(read.downward_first_in, bundle.downward_first_in);
    assert_eq!(read.downward_first_out, bundle.downward_first_out);
    assert_eq!(read.upward_head, bundle.upward_head);
    assert_eq!(read.downward_tail, bundle.downward_tail);
    assert_eq!(read.downward_head, bundle.downward_head);
    assert_eq!(read.hierarchy_key, bundle.hierarchy_key);
    assert_eq!(read.compute_hierarchy_key(), bundle.hierarchy_key);

    // Offsets past 32 bits keep the 64-bit layout.
    let mut wide = acceleration();
    wide.upward_first_out = CsrOffsets::Wide(wide.upward_first_out.to_vec().into());
    let mut writer = SectionWriter::in_memory();
    encode_acceleration(&mut writer, &wide).unwrap();
    let read = read_acceleration_sectioned(&shared(writer.into_bytes()), Path::new("a.bin"))
        .expect("wide offsets read");
    assert!(!read.upward_first_out.is_narrow() && !read.downward_first_in.is_narrow());
    assert_eq!(read.upward_first_out, bundle.upward_first_out);
}

#[test]
fn bundle_section_sizes_list_every_section() {
    let bundle = acceleration();
    let path = std::env::temp_dir().join(format!(
        "netweevil-section-sizes-{}-{:?}.bin",
        std::process::id(),
        std::thread::current().id()
    ));
    write_acceleration_sectioned(&path, &bundle).unwrap();
    let sections = bundle_section_sizes(&path).unwrap();
    std::fs::remove_file(&path).ok();
    // Tag, header, width flag and eight raw arrays.
    assert_eq!(sections.len(), 11);
    assert_eq!(sections.iter().filter(|section| section.raw).count(), 8);
    assert_eq!(sections[3].stored_bytes, 12);
    assert_eq!(sections[5].stored_bytes, 16, "four 32-bit offsets");
    assert!(sections.iter().all(|s| s.stored_bytes == s.inflated_bytes));
}

#[test]
fn edge_shapes_round_trip() {
    use netweevil_core::{EdgeShapesBuilder, ShapePoint};
    let plain = topology();
    let plain_bytes = topology_bytes(&plain);
    let mut shaped = topology();
    let mut builder = EdgeShapesBuilder::new();
    let row = builder.push_row(&[
        ShapePoint {
            lon: 6.5001234,
            lat: 53.2004321,
            z: 2.5,
            share: 0.25,
        },
        ShapePoint {
            lon: 6.5002,
            lat: 53.2005,
            z: f64::NAN,
            share: 0.75,
        },
    ]);
    builder.set_edge(0, row, false);
    builder.set_edge(1, row, true);
    shaped.edge_layers.shapes = builder.finish();

    let bytes = topology_bytes(&shaped);
    let read = read_topology_sectioned(&shared(bytes.clone()), Path::new("t.bin"))
        .expect("topology with edge shapes reads");
    assert_eq!(
        format!("{:?}", read.edge_layers.shapes),
        format!("{:?}", shaped.edge_layers.shapes)
    );
    let points = read.edge_points(1).collect::<Vec<_>>();
    assert_eq!(points.len(), 4);
    assert_eq!((points[2].lon, points[2].lat), (6.5001234, 53.2004321));
    assert_eq!(points[2].z, 2.5);
    assert!(points[1].z.is_nan());
    assert_eq!(topology_bytes(&read), bytes);

    // A topology without shapes is written as before, and reads without
    // them.
    let read = read_topology_sectioned(&shared(plain_bytes.clone()), Path::new("t.bin")).unwrap();
    assert!(!read.has_edge_shapes());
    assert_eq!(topology_bytes(&read), plain_bytes);
}
