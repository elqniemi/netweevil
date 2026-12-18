use super::*;
use netweevil_core::{
    CacheBundleId, CompiledAcceleration, CompiledProfileBundle, DatasetAccelerationBundle,
    TravelMode,
};
use std::sync::Arc;

/// Edges 0, 1, 2 in rank order: upward arcs 0 -> `upward_head_0` and
/// 1 -> 2, downward arc 1 -> 0.
fn hierarchy(upward_head_0: u32) -> Arc<DatasetAccelerationBundle> {
    Arc::new(
        DatasetAccelerationBundle::from_arcs(
            CacheBundleId::new("witness-test"),
            Default::default(),
            vec![0, 1, 2],
            &[(0, upward_head_0), (1, 2)],
            &[(1, 0)],
        )
        .expect("valid hierarchy"),
    )
}

/// Upward arc 1 has weight `direct_weight`; the triangle through edge 0
/// costs 2 + 4, so arc 1 unpacks through edge 0 only when that weight is 6.
fn graph(source: Arc<DatasetAccelerationBundle>, direct_weight: u32) -> AccelerationGraph {
    let metrics = Arc::new(CompiledProfileBundle {
        stored_routing_graph: None,
        schema_version: 3,
        profile_id: "witness-test".into(),
        metric_key: direct_weight.to_string(),
        mode: TravelMode::Car,
        turn_costs: Default::default(),
        components: vec![],
        temporal: Default::default(),
        source_topology_bundle_id: CacheBundleId::new("witness-test"),
        edge_metrics: vec![].into(),
        vehicle: Default::default(),
        acceleration: Some(CompiledAcceleration {
            cost_weights_overflow: None,
            source_hierarchy_key: source.hierarchy_key,
            schema_version: netweevil_core::COMPILED_ACCELERATION_SCHEMA_VERSION,
            source_acceleration_bundle_id: CacheBundleId::new("witness-test"),
            algorithm: netweevil_core::CCH_ALGORITHM.into(),
            upward_weight: vec![4, direct_weight].into(),
            downward_weight: vec![2].into(),
            time_upward_weight: vec![].into(),
            time_downward_weight: vec![].into(),
            distance_upward_weight: vec![].into(),
            distance_downward_weight: vec![].into(),
            lower_bound_upward_weight: vec![].into(),
            lower_bound_downward_weight: vec![].into(),
        }),
    });
    build_acceleration_graph(metrics, None, Some(source), 3)
        .expect("valid hierarchy")
        .expect("accelerated graph")
}

fn unpack(graph: &AccelerationGraph) -> Vec<usize> {
    let mut path = vec![1];
    push_unpacked_arc(
        graph,
        &mut UnpackStack::default(),
        HierarchyArc::between(&graph.source, 1, 2).expect("arc 1 -> 2"),
        &mut path,
    );
    path
}

#[test]
fn cached_witnesses_follow_metric_and_topology_owners() {
    let a = graph(hierarchy(2), 6);
    let b = graph(a.source.clone(), 5);
    for _ in 0..3 {
        assert_eq!(unpack(&a), [1, 0, 2]);
        assert_eq!(unpack(&a), [1, 0, 2]);
        assert_eq!(unpack(&b), [1, 2]);
    }
    let c = graph(hierarchy(1), 6);
    assert_eq!(unpack(&a), [1, 0, 2]);
    assert_eq!(unpack(&c), [1, 2]);
    drop(a);
    drop(b);
    drop(c);
    assert_eq!(unpack(&graph(hierarchy(2), 5)), [1, 2]);
}

#[test]
fn sparse_unpack_cache_names_the_triangles_of_the_dense_table() {
    use crate::engine::search_memory::{SearchMemory, with_search_memory};
    let dense = with_search_memory(SearchMemory::Dense, || graph(hierarchy(2), 6));
    let (sparse, sparse_base) = with_search_memory(SearchMemory::Sparse, || {
        (graph(hierarchy(2), 6), graph(hierarchy(2), 5))
    });
    assert!(dense.unpack.cache.is_none());
    assert_eq!(dense.unpack.upward.len(), 2 * UNPACK_ENTRY_WIDTH);
    let cache = sparse.unpack.cache.as_ref().expect("sparse table");
    assert!(sparse.unpack.upward.is_empty() && sparse.unpack.downward.is_empty());
    for _ in 0..3 {
        assert_eq!(unpack(&dense), [1, 0, 2]);
        assert_eq!(unpack(&sparse), [1, 0, 2]);
        assert_eq!(unpack(&sparse_base), [1, 2]);
    }
    // The arc 1 -> 2 and its two children, once each.
    assert_eq!(cache.len(), 3);
    let arc = HierarchyArc::between(&sparse.source, 1, 2).expect("arc 1 -> 2");
    assert_eq!(unpack_witness(&sparse, arc), unpack_witness(&dense, arc));
    assert_eq!(unpack_children(&sparse, arc), unpack_children(&dense, arc));
}

#[test]
fn unpack_cache_holds_wide_positions_and_stays_bounded() {
    let cache = UnpackCache::default();
    let arc = |position: usize, upward: bool| HierarchyArc {
        tail: if upward { 1 } else { 2 },
        head: if upward { 2 } else { 1 },
        position,
    };
    // The same position is two arcs, one per direction.
    cache.insert(arc(7, true), Some((3, 1, 2)));
    cache.insert(arc(7, false), None);
    assert_eq!(cache.get(arc(7, true)), Some(Some((3, 1, 2))));
    assert_eq!(cache.get(arc(7, false)), Some(None));
    assert_eq!(cache.get(arc(8, true)), None);

    #[cfg(target_pointer_width = "64")]
    {
        // Positions past 2^32 stay apart from their low 32 bits.
        let wide = (1_usize << 32) + 7;
        assert_eq!(cache.get(arc(wide, true)), None);
        let triangle = Some((u32::MAX - 1, (1 << 33) + 5, (1 << 40) + 9));
        cache.insert(arc(wide, true), triangle);
        assert_eq!(cache.get(arc(wide, true)), Some(triangle));
        assert_eq!(cache.get(arc(7, true)), Some(Some((3, 1, 2))));
    }

    let limit = UNPACK_CACHE_SHARDS * UNPACK_CACHE_SHARD_ENTRIES;
    for position in 100..100 + 3 * limit {
        cache.insert(arc(position, true), Some((1, position as u64, 0)));
        if position % 8191 == 0 {
            assert!(cache.len() <= limit);
        }
    }
    assert!(cache.len() <= limit);
    // A witness that was dropped is simply not there.
    let last = 100 + 3 * limit - 1;
    assert_eq!(cache.get(arc(last, true)), Some(Some((1, last as u64, 0))));
    assert!(cache.len() > limit / 4);
}

#[test]
fn ranked_rows_hold_the_weights_at_their_arc_positions() {
    let graph = graph(hierarchy(2), 6);
    let source = graph.source.as_ref();
    assert_eq!(graph.ranked.weight_vectors(), (vec![4, 6], vec![2]));
    assert_eq!(source.upward_position(1, 2), Some(1));
    assert_eq!(source.downward_position(1, 0), Some(0));
    assert_eq!(source.downward_position(2, 0), None);
    assert_eq!(graph.ranked.downward_arc(0), (1, 2));
    assert_eq!(graph.ranked.upward_row(0).collect::<Vec<_>>(), [(2, 4)]);
    assert_eq!(graph.ranked.downward_row(0).collect::<Vec<_>>(), [(1, 2)]);
}
