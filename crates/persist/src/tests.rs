use super::{
    SOURCE_SNAPSHOT_SCHEMA_VERSION, SourceSnapshot, is_current_bundle_format,
    read_acceleration_bundle, read_compiled_profile_bundle, read_edge_name_bundle,
    read_source_snapshot_bundle, read_topology_bundle, write_acceleration_bundle,
    write_compiled_profile_bundle, write_edge_name_bundle, write_source_snapshot_bundle,
    write_topology_bundle,
};
use netweevil_core::{
    AccessMask, CCH_ALGORITHM, CCH_WEIGHT_INFINITY, CCH_WEIGHT_OVERFLOW,
    COMPILED_ACCELERATION_SCHEMA_VERSION, COMPILED_PROFILE_BUNDLE_SCHEMA_VERSION, CacheBundleId,
    CompiledAcceleration, CompiledEdgeMetric, CompiledProfileBundle, CompiledTurnCostConfig,
    DatasetAccelerationBundle, DirectedEdge, EdgeGuidance, EdgeId, EdgeNameBundle,
    FeatureAttributeColumn, FeatureAttributeColumnData, FeatureAttributeDefinition,
    FeatureAttributeTable, FeatureAttributeType, MinuteInterval, NodeId, RoadClass,
    SmoothnessClass, SurfaceClass, TOPOLOGY_BUNDLE_SCHEMA_VERSION, TemporalEffect, TemporalRule,
    TemporalRuleSet, TopologyBundle, TopologyEdgeLayers, TopologyNode, TravelMode, TurnRestriction,
    TurnRestrictionKind,
};
use netweevil_core::{
    AdminArea, AdminBoundarySource, DemFormat, DemImportSummary, DemSourceInfo, NO_TIMEZONE,
    RasterCrs, RasterGrid, TopologyElevation, TopologyRegions,
};
use netweevil_core::{
    AdrTunnelCategory, CalendarDate, CompiledTemporalProfile, CompiledTemporalRules, DateRange,
    TurnRestrictionCondition, VehicleRestriction, VehicleRestrictionKind, VehicleRestrictionTable,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Temp file path that is removed on drop.
struct TempFile(PathBuf);

impl TempFile {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        Self(std::env::temp_dir().join(format!(
            "netweevil-persist-{tag}-{}-{}.bin",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        )))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn round_trips_topology_bundle_binary() {
    let forward = DirectedEdge {
        edge_id: EdgeId(0),
        from: NodeId(0),
        to: NodeId(1),
        source_way_id: 200,
        length_m: 123,
        ascent_m: 5.5,
        descent_m: 0.0,
        feature_row: 0,
        source_direction: 1,
        temporal_rule_id: Some(0),
        duration_s: None,
        road_class: RoadClass::Path,
        surface: SurfaceClass::Gravel,
        smoothness: SmoothnessClass::Bad,
        access_mask: AccessMask::new(AccessMask::FOOT),
        is_toll: false,
        max_speed_kph: None,
        lanes: None,
        name_index: Some(0),
        flags: 0,
    };
    let reverse = DirectedEdge {
        edge_id: EdgeId(1),
        from: NodeId(1),
        to: NodeId(0),
        source_way_id: 201,
        length_m: 456,
        ascent_m: 0.0,
        descent_m: 5.5,
        feature_row: 1,
        source_direction: -1,
        temporal_rule_id: None,
        duration_s: Some(45.0),
        road_class: RoadClass::Residential,
        surface: SurfaceClass::Paved,
        smoothness: SmoothnessClass::Good,
        access_mask: AccessMask::new(AccessMask::CAR | AccessMask::FOOT),
        is_toll: true,
        name_index: None,
        flags: 1,
        ..forward
    };
    let column = |name: &str, semantic_role: &str, value_type, data| FeatureAttributeColumn {
        definition: FeatureAttributeDefinition {
            name: name.to_string(),
            semantic_role: Some(semantic_role.to_string()),
            value_type,
            domain: Default::default(),
        },
        data,
    };
    let bundle = TopologyBundle {
        schema_version: TOPOLOGY_BUNDLE_SCHEMA_VERSION,
        source_path: "dataset.osm.pbf".to_string(),
        nodes: vec![
            TopologyNode::new(6.5, 53.2, 12.5),
            TopologyNode::new(6.6, 53.3, 18.0),
        ]
        .into(),
        edge_layers: {
            let mut layers = TopologyEdgeLayers::from_directed_edges(&[forward, reverse]);
            layers.vehicle_restrictions = VehicleRestrictionTable {
                restrictions: vec![
                    VehicleRestriction {
                        modes: AccessMask::new(AccessMask::VEHICLES),
                        kind: VehicleRestrictionKind::MaxHeightCm(380),
                    },
                    VehicleRestriction {
                        modes: AccessMask::new(AccessMask::HGV),
                        kind: VehicleRestrictionKind::AdrTunnel(AdrTunnelCategory::D),
                    },
                ],
                edges: vec![0, 0, 1],
                edge_restrictions: vec![0, 1, 0],
            };
            layers
        },
        turn_restrictions: vec![TurnRestriction {
            relation_id: 300,
            kind: TurnRestrictionKind::NoTurn,
            edge_path: vec![EdgeId(0)],
            mode_mask: AccessMask::new(AccessMask::FOOT),
            condition: Some(TurnRestrictionCondition {
                rule_set_id: 0,
                applies_statically: true,
            }),
        }],
        names: vec!["path name".to_string()],
        edge_based_topology: Default::default(),
        spatial_index: None,
        node_component_ids: vec![0, 0].into(),
        edge_component_ids: vec![0, 0].into(),
        feature_attributes: FeatureAttributeTable {
            row_count: 2,
            strings: vec!["outdoor".to_string(), "paid".to_string()],
            columns: vec![
                column(
                    "feature_id",
                    "feature_id",
                    FeatureAttributeType::Integer,
                    FeatureAttributeColumnData::Integer(vec![Some(200), Some(201)]),
                ),
                column(
                    "Location",
                    "indoor_location",
                    FeatureAttributeType::String,
                    FeatureAttributeColumnData::String(vec![Some(0), Some(1)]),
                ),
            ],
        },
        temporal_rule_sets: vec![TemporalRuleSet {
            rules: vec![TemporalRule {
                modes: AccessMask::HGV,
                dates: Some(DateRange {
                    start: CalendarDate {
                        year: None,
                        month: 11,
                        day: 1,
                    },
                    end: CalendarDate {
                        year: None,
                        month: 4,
                        day: 1,
                    },
                }),
                weekdays_include_holidays: true,
                ..TemporalRule::new(
                    netweevil_core::EVERY_DAY,
                    vec![MinuteInterval {
                        start_minute: 9 * 60,
                        end_minute: 18 * 60,
                    }],
                    TemporalEffect::MaxSpeed(80.0),
                )
            }],
        }],
        regions: TopologyRegions {
            admin_source: Some(AdminBoundarySource::SourceExtract),
            admin_areas: vec![
                AdminArea {
                    country_code: "NL".to_string(),
                    country_name: Some("Nederland".to_string()),
                    state_code: Some("NL-GR".to_string()),
                    state_name: Some("Groningen".to_string()),
                },
                AdminArea {
                    country_code: "DE".to_string(),
                    ..AdminArea::default()
                },
            ],
            node_admin_area: vec![0, 1].into(),
            timezones: vec!["Europe/Amsterdam".to_string(), "Europe/Berlin".to_string()],
            node_timezone: vec![0, NO_TIMEZONE].into(),
        },
        elevation: TopologyElevation {
            dem: Some(DemImportSummary {
                source: DemSourceInfo {
                    path: "dem.asc".to_string(),
                    format: DemFormat::AsciiGrid,
                    crs: RasterCrs::Proj4 {
                        definition: "+proj=tmerc".to_string(),
                        label: Some("EPSG:2326".to_string()),
                    },
                    vertical_datum: Some("HKPD".to_string()),
                    grid: RasterGrid {
                        columns: 4,
                        rows: 3,
                        min_x: 800_000.0,
                        max_y: 820_000.0,
                        cell_width: 5.0,
                        cell_height: 5.0,
                    },
                },
                sample_spacing_m: 10.0,
                sampled_node_count: 2,
                missing_node_count: 0,
                structure_node_count: 0,
            }),
            edge_max_uphill_permille: vec![45, 0].into(),
            edge_max_downhill_permille: vec![0, 45].into(),
        },
    };

    let file = TempFile::new("topology");
    write_topology_bundle(file.path(), &bundle).expect("bundle should serialize");
    let read = read_topology_bundle(file.path()).expect("bundle should deserialize");

    assert_eq!(read.schema_version, bundle.schema_version);
    assert_eq!(read.source_path, bundle.source_path);
    assert_eq!(read.nodes.len(), 2);
    assert_eq!(read.nodes[0].z(), 12.5);
    assert_eq!(read.edge_count(), 2);
    assert_eq!(read.edge_ascent_m(0), 5.5);
    assert_eq!(read.edge_descent_m(1), 5.5);
    assert_eq!(read.edge_feature_row(0), 0);
    assert_eq!(read.edge_source_direction(0), 1);
    assert_eq!(read.routing_edge(0).temporal_rule_id(), Some(0));
    assert_eq!(read.edge_profile(0).duration_s, None);
    assert_eq!(read.edge_profile(1).duration_s, Some(45.0));
    assert!(read.edge_profile(1).is_toll);
    assert!(
        read.feature_attributes
            .value_matches(1, "indoor_location", "paid")
    );
    assert_eq!(read.temporal_rule_sets, bundle.temporal_rule_sets);
    assert_eq!(
        read.edge_layers.vehicle_restrictions,
        bundle.edge_layers.vehicle_restrictions
    );
    assert_eq!(read.turn_restrictions.len(), 1);
    assert_eq!(
        read.turn_restrictions[0].condition,
        bundle.turn_restrictions[0].condition
    );
    assert_eq!(read.names, bundle.names);
    assert_eq!(read.regions, bundle.regions);
    assert_eq!(read.elevation, bundle.elevation);
    assert!(read.edge_crosses_border(0));
    assert_eq!(read.edge_timezone(1), None);
}

#[test]
fn round_trips_edge_name_bundle_with_guidance_records() {
    let bundle = EdgeNameBundle {
        names: vec!["harbor road".to_string(), "main street".to_string()],
        strings: vec!["A7".into(), "Groningen;Assen".into(), "left|through".into()],
        guidance_records: vec![
            EdgeGuidance::default(),
            EdgeGuidance {
                reference: Some(0),
                turn_lanes: Some(2),
                destination: Some(1),
                ..EdgeGuidance::default()
            },
        ],
        edge_guidance: vec![0, 1, 0, 1],
    };
    let file = TempFile::new("edge-names");
    write_edge_name_bundle(file.path(), &bundle).expect("bundle should serialize");
    assert!(is_current_bundle_format(file.path()));
    let read = read_edge_name_bundle(file.path()).expect("edge-name bundle should deserialize");
    assert_eq!(read.names, bundle.names);
    assert_eq!(read.strings, bundle.strings);
    assert_eq!(read.guidance_records, bundle.guidance_records);
    assert_eq!(read.edge_guidance, bundle.edge_guidance);
    assert_eq!(
        read.string(read.guidance(3).destination),
        Some("Groningen;Assen")
    );
}

#[test]
fn edge_name_bundle_rejects_out_of_range_guidance_indexes() {
    let bundle = EdgeNameBundle {
        guidance_records: vec![EdgeGuidance::default()],
        edge_guidance: vec![0, 3],
        ..EdgeNameBundle::default()
    };
    let file = TempFile::new("edge-names-invalid");
    assert!(write_edge_name_bundle(file.path(), &bundle).is_err());
}

#[test]
fn round_trips_acceleration_bundle_binary() {
    // Order 0, 2, 1: edge 2 has rank 1, edge 1 rank 2.
    let bundle = DatasetAccelerationBundle::from_arcs(
        CacheBundleId::new("topology-test"),
        Default::default(),
        vec![0, 2, 1],
        &[(0, 1), (2, 1)],
        &[(1, 0), (2, 0)],
    )
    .expect("valid hierarchy");
    assert_eq!(bundle.downward_tail, vec![1, 2]);
    assert_eq!(bundle.downward_head, vec![0, 0]);
    let file = TempFile::new("acceleration");
    write_acceleration_bundle(file.path(), &bundle).expect("bundle should serialize");
    let read =
        read_acceleration_bundle(file.path()).expect("acceleration bundle should deserialize");

    assert_eq!(read.schema_version, bundle.schema_version);
    assert_eq!(read.algorithm, bundle.algorithm);
    assert_eq!(read.stats, bundle.stats);
    assert!(read.upward_head.is_shared() && read.edge_order.is_shared());
    assert_eq!(read.hierarchy_key, bundle.hierarchy_key);
    assert_eq!(read.edge_order, bundle.edge_order);
    assert_eq!(read.edge_rank, bundle.edge_rank);
    assert_eq!(read.upward_first_out, bundle.upward_first_out);
    assert_eq!(read.upward_head, bundle.upward_head);
    assert_eq!(read.downward_first_in, bundle.downward_first_in);
    assert_eq!(read.downward_tail, bundle.downward_tail);
    assert_eq!(read.downward_first_out, bundle.downward_first_out);
    assert_eq!(read.downward_head, bundle.downward_head);
    assert_eq!(read.compute_hierarchy_key(), bundle.hierarchy_key);
}

#[test]
fn round_trips_source_snapshot_and_rejects_inconsistent_columns() {
    let mut snapshot = SourceSnapshot {
        schema_version: SOURCE_SNAPSHOT_SCHEMA_VERSION,
        source_topology_bundle_id: CacheBundleId::new("topology-test"),
        topology_node_ids: vec![10, 11, 12_000_000_000],
        other_node_ids: vec![7, 9],
        other_node_lon_e7: vec![65_000_000, -1_799_999_999],
        other_node_lat_e7: vec![532_000_000, 899_999_999],
        traffic_signal_node_ids: vec![11],
        way_ids: vec![100, 101],
        way_node_counts: vec![2, 3],
        way_node_ids: vec![10, 11, 11, 12_000_000_000, 10],
        way_name_indexes: vec![Some(0), None],
        names: vec!["Main Street".to_string()],
        way_attributes: vec![(1_u8, Some(30.5_f32)), (1_u8, Some(30.5_f32))],
        restrictions: vec![("no_left_turn".to_string(), 100_i64, 101_i64)],
        other_way_ids: vec![3, 99],
        other_way_node_counts: vec![2, 0],
        other_way_node_ids: vec![7, 9],
        other_relation_ids: vec![8],
        extras: vec![(11_i64, "Exit 3".to_string())],
    };
    let file = TempFile::new("source-snapshot");
    write_source_snapshot_bundle(file.path(), &snapshot).expect("snapshot should serialize");
    let read: SourceSnapshot<(u8, Option<f32>), (String, i64, i64), Vec<(i64, String)>> =
        read_source_snapshot_bundle(file.path()).expect("snapshot should deserialize");
    assert_eq!(read, snapshot);

    snapshot.way_node_counts[1] = 4;
    assert!(write_source_snapshot_bundle(file.path(), &snapshot).is_err());
}

/// Equal component columns of a profile are stored once; columns that differ
/// in any bit are not merged.
#[test]
fn compiled_profiles_store_equal_component_columns_once() {
    let component = |name: &str, values: Vec<f32>| netweevil_core::CompiledCostComponent {
        name: name.to_string(),
        weight: 1.0,
        edge_values: values.into(),
        scales_with_travel_time: false,
        overlay_name: None,
        invert_overlay: false,
    };
    let bundle = |components: Vec<netweevil_core::CompiledCostComponent>| CompiledProfileBundle {
        stored_routing_graph: None,
        vehicle: netweevil_core::CompiledVehicleExclusions {
            component_values: vec![Vec::new(); components.len()],
            ..Default::default()
        },
        schema_version: COMPILED_PROFILE_BUNDLE_SCHEMA_VERSION,
        profile_id: "columns".to_string(),
        metric_key: "abc".to_string(),
        mode: TravelMode::Foot,
        turn_costs: CompiledTurnCostConfig::default(),
        components,
        temporal: CompiledTemporalProfile::default(),
        source_topology_bundle_id: CacheBundleId::new("topology-test"),
        acceleration: None,
        edge_metrics: vec![CompiledEdgeMetric::new(Some(1.0), Some(1.0)); 3].into(),
    };
    let first = TempFile::new("columns-first");
    let second = TempFile::new("columns-second");
    write_compiled_profile_bundle(
        first.path(),
        &bundle(vec![
            component("sun", vec![0.5, 1.25, 7.0]),
            component("cover", vec![0.5, 1.25, 7.0]),
        ]),
    )
    .expect("first bundle writes");
    write_compiled_profile_bundle(
        second.path(),
        &bundle(vec![
            component("sun", vec![0.5, 1.25, 7.0]),
            component("signed", vec![-0.0, 1.25, 7.0]),
            component("zero", vec![0.0, 1.25, 7.0]),
        ]),
    )
    .expect("second bundle writes");

    let first = read_compiled_profile_bundle(first.path()).expect("first bundle reads");
    let second = read_compiled_profile_bundle(second.path()).expect("second bundle reads");
    let column =
        |bundle: &CompiledProfileBundle, index: usize| bundle.components[index].edge_values.clone();
    assert!(column(&first, 0).same_values_in_memory(&column(&first, 1)));
    assert!(!column(&second, 1).same_values_in_memory(&column(&second, 2)));
    assert_eq!(column(&second, 1)[0].to_bits(), (-0.0_f32).to_bits());
    assert_eq!(&*column(&second, 0), &[0.5, 1.25, 7.0]);
}

#[test]
fn round_trips_compiled_profile_bundle_with_turn_costs() {
    let mut bundle = CompiledProfileBundle {
        stored_routing_graph: None,
        schema_version: COMPILED_PROFILE_BUNDLE_SCHEMA_VERSION,
        profile_id: "test".to_string(),
        metric_key: "abc".to_string(),
        mode: TravelMode::Car,
        turn_costs: CompiledTurnCostConfig {
            left_penalty_s: 7.0,
            right_penalty_s: 3.0,
            uturn_penalty_s: 20.0,
            traffic_signal_penalty_s: 4.0,
            roundabout_entry_penalty_s: 2.0,
            cost_time_weight: 1.5,
            destination_only_penalty_s: 600.0,
        },
        components: Vec::new(),
        temporal: CompiledTemporalProfile {
            rules: CompiledTemporalRules {
                rule_sets: vec![TemporalRuleSet {
                    rules: vec![TemporalRule::new(
                        netweevil_core::EVERY_DAY,
                        Vec::new(),
                        TemporalEffect::SpeedFactor(1.3),
                    )],
                }],
                edges: vec![0],
                edge_rule_sets: vec![0],
            },
            ..Default::default()
        },
        source_topology_bundle_id: CacheBundleId::new("topology-test"),
        acceleration: None,
        edge_metrics: vec![
            CompiledEdgeMetric::new(Some(12.0), Some(18.0)),
            CompiledEdgeMetric::ABSENT,
        ]
        .into(),
        // Edge 1 is too low for the profile's 4 m vehicle.
        vehicle: netweevil_core::CompiledVehicleExclusions {
            vehicle: Some(netweevil_core::VehicleParams {
                height_m: Some(4.0),
                ..Default::default()
            }),
            edges: vec![1],
            travel_time_s: vec![9.5],
            generalized_cost: vec![14.25],
            component_values: Vec::new(),
        },
    };
    let file = TempFile::new("compiled-profile");

    write_compiled_profile_bundle(file.path(), &bundle).expect("bundle should serialize");
    let read = read_compiled_profile_bundle(file.path()).expect("bundle should deserialize");
    assert_eq!(read.turn_costs.left_penalty_s, 7.0);
    assert_eq!(read.turn_costs.cost_time_weight, 1.5);
    assert_eq!(read.turn_costs.destination_only_penalty_s, 600.0);
    assert_eq!(read.temporal.rules, bundle.temporal.rules);
    assert_eq!(read.vehicle, bundle.vehicle);
    assert_eq!(read.edge_metrics.len(), 2);

    // Fixed-point weights, including both sentinels, round-trip in every
    // per-metric weight set with the hierarchy key they belong to.
    let weights = vec![0, 12345, CCH_WEIGHT_OVERFLOW, CCH_WEIGHT_INFINITY];
    bundle.acceleration = Some(CompiledAcceleration {
        cost_weights_overflow: None,
        schema_version: COMPILED_ACCELERATION_SCHEMA_VERSION,
        source_acceleration_bundle_id: CacheBundleId::new("acceleration-test"),
        source_hierarchy_key: 0x1234_5678_9abc_def0,
        algorithm: CCH_ALGORITHM.into(),
        upward_weight: weights.clone().into(),
        downward_weight: weights.clone().into(),
        time_upward_weight: weights.clone().into(),
        time_downward_weight: weights.clone().into(),
        distance_upward_weight: weights.clone().into(),
        distance_downward_weight: weights.clone().into(),
        lower_bound_upward_weight: Default::default(),
        lower_bound_downward_weight: Default::default(),
    });
    write_compiled_profile_bundle(file.path(), &bundle).expect("fixed-point bundle serializes");
    let read = read_compiled_profile_bundle(file.path()).expect("fixed-point bundle reads");
    let acceleration = read.acceleration.expect("acceleration retained");
    assert_eq!(
        acceleration.source_acceleration_bundle_id.0,
        "acceleration-test"
    );
    assert_eq!(acceleration.source_hierarchy_key, 0x1234_5678_9abc_def0);
    for actual in [
        &acceleration.upward_weight,
        &acceleration.downward_weight,
        &acceleration.time_upward_weight,
        &acceleration.time_downward_weight,
        &acceleration.distance_upward_weight,
        &acceleration.distance_downward_weight,
    ] {
        assert!(actual.is_shared());
        assert_eq!(actual, &weights);
    }
    assert_eq!(read.edge_metrics[0].travel_time_s(), Some(12.0));
    assert_eq!(read.edge_metrics[0].generalized_cost(), Some(18.0));
    // A bundle without lower-bound weights reads as one without them.
    assert!(acceleration.lower_bound_upward_weight.is_empty());
    assert!(acceleration.lower_bound_downward_weight.is_empty());

    // Lower-bound weights follow everything else, so the file of a profile
    // that stores them starts with the file of the same profile without
    // them, which is all that a reader from before they existed looks at.
    let without = std::fs::read(file.path()).expect("bundle bytes");
    let lower_bounds = vec![0, 12344, 7, CCH_WEIGHT_INFINITY];
    let compiled = bundle.acceleration.as_mut().expect("acceleration");
    compiled.lower_bound_upward_weight = lower_bounds.clone().into();
    compiled.lower_bound_downward_weight = lower_bounds.clone().into();
    write_compiled_profile_bundle(file.path(), &bundle).expect("bundle with lower bounds");
    let with = std::fs::read(file.path()).expect("bundle bytes");
    assert!(with.len() > without.len());
    assert_eq!(&with[..without.len()], &without[..]);
    let read = read_compiled_profile_bundle(file.path()).expect("bundle with lower bounds reads");
    let acceleration = read.acceleration.expect("acceleration retained");
    for actual in [
        &acceleration.lower_bound_upward_weight,
        &acceleration.lower_bound_downward_weight,
    ] {
        assert!(actual.is_shared());
        assert_eq!(actual, &lower_bounds);
    }
    assert_eq!(acceleration.upward_weight, weights);

    // Sets of another length than the cost weights are not written.
    let compiled = bundle.acceleration.as_mut().expect("acceleration");
    compiled.lower_bound_downward_weight = vec![1, 2].into();
    let error = write_compiled_profile_bundle(file.path(), &bundle)
        .expect_err("inconsistent lower bounds are rejected");
    assert!(error.to_string().contains("lower-bound downward weights"));
}

#[test]
fn prune_keeps_the_newest_compile_and_referenced_bundles() {
    use crate::manifest::{BundleRef, CompiledProfileManifest, DatasetManifest};

    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("system clock should be after unix epoch")
        .as_nanos();
    let root = std::env::temp_dir().join(format!("netweevil-prune-{unique}"));
    let paths = super::WorkspacePaths::discover(&root).expect("workspace");
    let bundle = |dir: &Path, name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, b"NWSECB09").expect("bundle written");
        BundleRef {
            bundle_id: CacheBundleId::new(name),
            path: path.display().to_string(),
        }
    };
    let topology = bundle(&paths.topology_bundles_dir, "topology-a.bin");
    super::write_dataset_manifest(
        &paths,
        &DatasetManifest {
            dataset_id: netweevil_core::DatasetId::new("city"),
            label: "city".to_string(),
            source_path: "city.osm.pbf".to_string(),
            source_paths: Vec::new(),
            source_size_bytes: 1,
            source_format: Default::default(),
            imported_at: "2026-01-01T00:00:00Z".to_string(),
            build_stage: netweevil_core::BuildStage::TopologyReady,
            topology_bundle: Some(topology.clone()),
            edge_name_bundle: None,
            acceleration_bundle: None,
            elevation_bundle: None,
            topology_meta: None,
            acceleration_stats: None,
            source_snapshot_bundle: Some(bundle(&paths.source_bundles_dir, "source-a.bin")),
            acceleration_ordering: None,
            last_update: None,
            change_files: Vec::new(),
            compaction: None,
            road_classes: Vec::new(),
        },
    )
    .expect("dataset manifest");
    for (hash, created_at) in [
        ("old", "2026-01-01T00:00:00Z"),
        ("new", "2026-02-01T00:00:00Z"),
    ] {
        super::write_compiled_profile_manifest(
            &paths,
            &CompiledProfileManifest {
                compile_id: format!("city-{hash}"),
                dataset_id: netweevil_core::DatasetId::new("city"),
                profile_id: "car".to_string(),
                profile: serde_json::from_value(serde_json::json!({
                    "profile": {"id": "car", "label": "Car", "mode": "car", "defaults_pack": "test"}
                }))
                .expect("profile document"),
                defaults_pack: "test".to_string(),
                mode: TravelMode::Car,
                created_at: created_at.to_string(),
                topology_bundle_id: Some(topology.bundle_id.clone()),
                edge_count: None,
                bundle: bundle(&paths.metric_bundles_dir, &format!("metric-{hash}.bin")),
            },
        )
        .expect("compiled manifest");
    }
    bundle(&paths.acceleration_bundles_dir, "orphan.bin");
    bundle(&paths.source_bundles_dir, "source-superseded.bin");

    let preview = super::prune_bundle_cache(&paths, true).expect("dry run");
    assert_eq!(preview.compiled_manifests.len(), 1);
    assert_eq!(preview.bundle_files.len(), 3);
    assert!(paths.metric_bundles_dir.join("metric-old.bin").exists());

    let report = super::prune_bundle_cache(&paths, false).expect("prune");
    assert_eq!(report.reclaimed_bytes(), 24);
    assert!(!paths.metric_bundles_dir.join("metric-old.bin").exists());
    assert!(!paths.acceleration_bundles_dir.join("orphan.bin").exists());
    assert!(paths.metric_bundles_dir.join("metric-new.bin").exists());
    assert!(paths.topology_bundles_dir.join("topology-a.bin").exists());
    assert!(paths.source_bundles_dir.join("source-a.bin").exists());
    assert!(
        !paths
            .source_bundles_dir
            .join("source-superseded.bin")
            .exists()
    );
    assert_eq!(
        super::read_compiled_profile_manifests(&paths)
            .expect("manifests")
            .len(),
        1
    );

    // A saved state keeps its bundles and can come back. Profiles of the
    // state that it replaces go.
    let number = super::save_dataset_state(&paths, "city", "before edits").expect("state saved");
    let mut edited = super::read_dataset_manifest(&paths, "city").expect("manifest");
    edited.topology_bundle = Some(bundle(&paths.topology_bundles_dir, "topology-b.bin"));
    super::write_dataset_manifest(&paths, &edited).expect("edited manifest");
    let mut compiled = super::read_compiled_profile_manifests(&paths).expect("manifests");
    let mut compiled = compiled.remove(0);
    compiled.topology_bundle_id = Some(CacheBundleId::new("topology-b.bin"));
    super::write_compiled_profile_manifest(&paths, &compiled).expect("compiled again");
    super::prune_bundle_cache(&paths, false).expect("prune");
    let restored = super::restore_dataset_state(&paths, "city", number).expect("restored");
    assert_eq!(restored.topology_bundle, Some(topology));
    assert!(
        super::read_compiled_profile_manifests(&paths)
            .unwrap()
            .is_empty()
    );
    assert_eq!(super::dataset_states(&paths, "city").unwrap().len(), 2);
    std::fs::remove_dir_all(root).expect("temporary workspace removed");
}

#[test]
fn dataset_manifests_without_compaction_still_parse_and_write_unchanged() {
    use crate::manifest::{DatasetCompaction, DatasetManifest};

    // A manifest written before compaction existed.
    let json = serde_json::json!({
        "dataset_id": "city",
        "label": "city",
        "source_path": "city.osm.pbf",
        "source_size_bytes": 1,
        "imported_at": "2026-01-01T00:00:00Z",
        "build_stage": "topology_ready",
    });
    let mut manifest: DatasetManifest =
        serde_json::from_value(json).expect("an older manifest parses");
    assert!(manifest.compaction.is_none());
    let written = serde_json::to_value(&manifest).expect("manifest serializes");
    assert!(written.get("compaction").is_none());

    manifest.compaction = Some(DatasetCompaction {
        tolerance_m: 1.0,
        source_node_count: 10,
        source_edge_count: 18,
        candidate_node_count: 6,
        removed_node_count: 4,
        removed_edge_count: 8,
        crossing_kept_node_count: 0,
        turn_kept_node_count: 0,
        max_deviation_m: 0.7,
        mode: Default::default(),
        shape_point_count: 0,
        max_along_shift_m: 0.0,
    });
    let written = serde_json::to_value(&manifest).expect("manifest serializes");
    assert_eq!(written["compaction"]["tolerance_m"], 1.0);
    // The default mode and the junction-only values are left out.
    assert!(written["compaction"].get("mode").is_none());
    assert!(written["compaction"].get("shape_point_count").is_none());
    let read: DatasetManifest = serde_json::from_value(written).expect("manifest parses");
    assert_eq!(read.compaction, manifest.compaction);
}

/// A workspace that was prepared in one place and copied to another reads
/// its bundles from the copy, and `cache prune` keeps them.
#[test]
fn a_copied_workspace_reads_its_bundles_from_the_copy() {
    use crate::manifest::{BundleRef, CompiledProfileManifest, DatasetManifest};

    let unique = format!(
        "{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("system clock should be after unix epoch")
            .as_nanos()
    );
    let prepared_root = std::env::temp_dir().join(format!("netweevil-prepared-{unique}"));
    let copied_root = std::env::temp_dir().join(format!("netweevil-copied-{unique}"));
    let prepared = super::WorkspacePaths::discover(&prepared_root).expect("workspace");
    let bundle = |dir: &Path, name: &str| {
        let path = dir.join(name);
        std::fs::write(&path, b"NWSECB09").expect("bundle written");
        BundleRef {
            bundle_id: CacheBundleId::new(name),
            path: path.display().to_string(),
        }
    };
    let topology = bundle(&prepared.topology_bundles_dir, "topology-a.bin");
    let mut dataset: DatasetManifest = serde_json::from_value(serde_json::json!({
        "dataset_id": "city",
        "label": "city",
        "source_path": "city.osm.pbf",
        "source_size_bytes": 1,
        "imported_at": "2026-01-01T00:00:00Z",
        "build_stage": "topology_ready",
    }))
    .expect("dataset manifest");
    dataset.topology_bundle = Some(topology.clone());
    dataset.acceleration_bundle = Some(bundle(
        &prepared.acceleration_bundles_dir,
        "acceleration-a.bin",
    ));
    // A bundle that is in no copy keeps the path the manifest gives.
    dataset.elevation_bundle = Some(BundleRef {
        bundle_id: CacheBundleId::new("elevation-a.bin"),
        path: prepared
            .elevation_bundles_dir
            .join("elevation-a.bin")
            .display()
            .to_string(),
    });
    super::write_dataset_manifest(&prepared, &dataset).expect("dataset manifest");
    let compiled = CompiledProfileManifest {
        compile_id: "city-car".to_string(),
        dataset_id: netweevil_core::DatasetId::new("city"),
        profile_id: "car".to_string(),
        profile: serde_json::from_value(serde_json::json!({
            "profile": {"id": "car", "label": "Car", "mode": "car", "defaults_pack": "test"}
        }))
        .expect("profile document"),
        defaults_pack: "test".to_string(),
        mode: TravelMode::Car,
        created_at: "2026-01-01T00:00:00Z".to_string(),
        topology_bundle_id: Some(topology.bundle_id.clone()),
        edge_count: None,
        bundle: bundle(&prepared.metric_bundles_dir, "metric-a.bin"),
    };
    super::write_compiled_profile_manifest(&prepared, &compiled).expect("compiled manifest");

    // In the place of the import the stored paths are used as they are.
    let read = super::read_dataset_manifest(&prepared, "city").expect("manifest");
    assert_eq!(read.topology_bundle, dataset.topology_bundle);
    assert_eq!(read.elevation_bundle, dataset.elevation_bundle);

    std::fs::rename(&prepared_root, &copied_root).expect("workspace moved");
    let copied = super::WorkspacePaths::discover(&copied_root).expect("workspace");
    let here = |dir: &Path, name: &str| dir.join(name).display().to_string();
    for read in [
        super::read_dataset_manifest(&copied, "city").expect("manifest"),
        super::read_dataset_manifests(&copied)
            .expect("manifests")
            .remove(0),
    ] {
        assert_eq!(
            read.topology_bundle.expect("topology").path,
            here(&copied.topology_bundles_dir, "topology-a.bin")
        );
        assert_eq!(
            read.acceleration_bundle.expect("acceleration").path,
            here(&copied.acceleration_bundles_dir, "acceleration-a.bin")
        );
        assert_eq!(read.elevation_bundle, dataset.elevation_bundle);
    }
    let read = super::read_compiled_profile_manifests(&copied).expect("manifests");
    assert_eq!(
        read[0].bundle.path,
        here(&copied.metric_bundles_dir, "metric-a.bin")
    );
    let preview = super::prune_bundle_cache(&copied, true).expect("dry run");
    assert!(preview.compiled_manifests.is_empty());
    assert!(preview.bundle_files.is_empty());

    // A path of another system resolves by the names below the state
    // directory.
    let mut path = r"C:\Users\someone\work\.netweevil\bundles\metrics\metric-a.bin".to_string();
    super::relocate_bundle_path(&copied, &mut path);
    assert_eq!(path, here(&copied.metric_bundles_dir, "metric-a.bin"));
    // A path outside any workspace is left alone.
    let mut path = "/elsewhere/metric-a.bin".to_string();
    super::relocate_bundle_path(&copied, &mut path);
    assert_eq!(path, "/elsewhere/metric-a.bin");

    std::fs::remove_dir_all(copied_root).expect("temporary workspace removed");
}

/// A compiled profile with its search arrays reads back as views of the
/// file that equal the arrays built in memory, and an engine over the file
/// routes like one that builds them.
#[test]
fn compiled_profiles_carry_their_search_arrays() {
    use netweevil_query::testing::{edge, metrics, topology};
    use netweevil_query::{PreparedRoutingEngine, compile_routing_graph};

    let side = 12_u32;
    let nodes = (0..side * side)
        .map(|index| {
            (
                6.0 + f64::from(index % side) * 0.001,
                53.0 + f64::from(index / side) * 0.001,
            )
        })
        .collect::<Vec<_>>();
    let mut edges = Vec::new();
    for index in 0..side * side {
        for neighbour in [index + 1, index + side] {
            if neighbour < side * side && (neighbour == index + side || neighbour % side != 0) {
                for (from, to) in [(index, neighbour), (neighbour, index)] {
                    edges.push(edge(edges.len() as u32, from, to, i64::from(index), 70));
                }
            }
        }
    }
    let topology = topology(&nodes, &edges);
    let costs = (0..edges.len())
        .map(|edge| 5.0 + f64::from(edge as u32 % 7))
        .collect::<Vec<_>>();
    let mut bundle = metrics(&costs);
    bundle.schema_version = COMPILED_PROFILE_BUNDLE_SCHEMA_VERSION;
    bundle.turn_costs.left_penalty_s = 4.0;
    bundle.turn_costs.right_penalty_s = 2.0;
    bundle.turn_costs.uturn_penalty_s = 30.0;
    assert!(bundle.routing_graph().is_none());
    let built_engine = PreparedRoutingEngine::new(
        std::sync::Arc::new(topology.clone()),
        std::sync::Arc::new(bundle.clone()),
        None,
    )
    .expect("engine without stored arrays");
    compile_routing_graph(&topology, &mut bundle).expect("search arrays build");

    let file = TempFile::new("search-arrays");
    write_compiled_profile_bundle(file.path(), &bundle).expect("bundle writes");
    let mut read = read_compiled_profile_bundle(file.path()).expect("bundle reads");
    let built = bundle.routing_graph().expect("arrays are attached");
    let stored = read.routing_graph().expect("arrays are stored");
    assert!(stored.edge_order.values.is_shared() && stored.edge_order.key.is_some());
    assert_eq!(stored.first_out.values, built.first_out.values);
    assert_eq!(stored.edge_order.values, built.edge_order.values);
    assert_eq!(
        stored.incoming_first_out.values,
        built.incoming_first_out.values
    );
    assert_eq!(
        stored.incoming_edge_order.values,
        built.incoming_edge_order.values
    );
    assert_eq!(stored.edge_costs.values, built.edge_costs.values);
    assert_eq!(
        stored.transition_edges.values,
        built.transition_edges.values
    );
    assert_eq!(
        stored.transition_costs.values,
        built.transition_costs.values
    );
    assert_eq!(
        stored.reverse_transition_edges.values,
        built.reverse_transition_edges.values
    );
    assert_eq!(
        stored.reverse_transition_forward.values,
        built.reverse_transition_forward.values
    );
    assert_eq!(stored.tree_nodes.values, built.tree_nodes.values);
    assert_eq!(stored.tree_edges.values, built.tree_edges.values);
    assert_eq!(stored.turn_second_values, built.turn_second_values);
    assert_eq!(
        stored.turn_second_classes.values,
        built.turn_second_classes.values
    );

    // Changed metrics or turn costs do not match the stored arrays.
    let mut changed = read.clone();
    changed.edge_metrics[0] = CompiledEdgeMetric::ABSENT;
    assert!(changed.routing_graph().is_none());
    let mut changed = read.clone();
    changed.turn_costs.left_penalty_s = 5.0;
    assert!(changed.routing_graph().is_none());

    read.metric_key = bundle.metric_key.clone();
    let mapped_engine = PreparedRoutingEngine::new(
        std::sync::Arc::new(topology),
        std::sync::Arc::new(read),
        None,
    )
    .expect("engine over stored arrays");
    for (from, to) in [(0, 143), (11, 132), (70, 3), (25, 26)] {
        let request: netweevil_query::RouteRequest = serde_json::from_value(serde_json::json!({
            "route_id": format!("{from}-{to}"),
            "origin": {"id": "a", "lon": nodes[from].0, "lat": nodes[from].1},
            "destination": {"id": "b", "lon": nodes[to].0, "lat": nodes[to].1},
        }))
        .expect("request parses");
        let route = |engine: &PreparedRoutingEngine| {
            serde_json::to_value(engine.execute_route(&request).expect("route found")).unwrap()
        };
        assert_eq!(route(&mapped_engine), route(&built_engine));
    }
}
