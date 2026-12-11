//! Reuse of identical, immutable structures between engines.
//!
//! Profiles on one dataset often agree on which edges are traversable, so
//! their routing graphs have bit-identical adjacency arrays and the same
//! snapping index. Engines intern
//! those structures here: a new array is replaced by an equal live one, and
//! entries are weak, so nothing outlives the engines that use it. Arrays
//! built in memory are compared by their full contents (bitwise for floats);
//! arrays mapped from a compiled profile are compared by the 128-bit
//! fingerprints stored with them, so that loading does not read them.

use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use netweevil_core::{Column, KeyedColumn, TopologyBundle, WeakColumn};

use crate::edge_spatial_index::{EdgeSpatialIndex, edge_set, routable_edge_set};

/// Live interned arrays of one element type.
pub(crate) struct ArrayInterner<T: bytemuck::Pod> {
    entries: Mutex<Vec<InternedArray<T>>>,
}

struct InternedArray<T: bytemuck::Pod> {
    values: WeakColumn<T>,
    key: Option<u128>,
}

impl<T: bytemuck::Pod + Send + Sync> ArrayInterner<T> {
    pub(crate) const fn new() -> Self {
        Self {
            entries: Mutex::new(Vec::new()),
        }
    }

    /// `array` as a shared column: an existing live one with the same
    /// values, or itself, which later equal arrays will share. Arrays with
    /// a fingerprint are compared by it and their values are not read.
    pub(crate) fn intern(&self, array: KeyedColumn<T>) -> Column<T> {
        let KeyedColumn { values, key } = array;
        let values = values.into_shared();
        let mut entries = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.values.is_alive());
        let equal = |entry: &InternedArray<T>| {
            let known = entry.values.upgrade()?;
            let equal = known.len() == values.len()
                && match key {
                    Some(_) => entry.key == key,
                    None => {
                        bytemuck::cast_slice::<T, u8>(&known)
                            == bytemuck::cast_slice::<T, u8>(&values)
                    }
                };
            equal.then_some(known)
        };
        if let Some(existing) = entries.iter().find_map(equal) {
            return existing;
        }
        entries.extend(
            values
                .downgrade()
                .map(|values| InternedArray { values, key }),
        );
        values
    }
}

pub(crate) static U32_ARRAYS: ArrayInterner<u32> = ArrayInterner::new();
pub(crate) static F64_ARRAYS: ArrayInterner<f64> = ArrayInterner::new();

/// Topologies whose structures may be shared, registered by the engines
/// that hold them. A reference to a registered, live topology is the same
/// object as the registered one, so its derived structures can be reused.
static TOPOLOGIES: Mutex<Vec<Weak<TopologyBundle>>> = Mutex::new(Vec::new());

/// Spatial indexes built over registered topologies, with the edges each
/// tree holds.
static SPATIAL_INDEXES: Mutex<Vec<SpatialIndexEntry>> = Mutex::new(Vec::new());

struct SpatialIndexEntry {
    topology: Weak<TopologyBundle>,
    /// Interned `edge_order` of the graph the index was built for.
    edge_order: Option<WeakColumn<u32>>,
    /// The tree's edges as a bitset, made when another graph asks for it.
    indexed: OnceLock<Arc<[u64]>>,
    indexed_count: usize,
    index: Weak<EdgeSpatialIndex>,
}

impl SpatialIndexEntry {
    fn is_for(&self, owner: &Arc<TopologyBundle>) -> bool {
        self.topology
            .upgrade()
            .is_some_and(|known| Arc::ptr_eq(&known, owner))
    }

    fn has_edges(&self, edge_order: &Column<u32>) -> bool {
        self.edge_order
            .as_ref()
            .and_then(WeakColumn::upgrade)
            .is_some_and(|known| known.same_values_in_memory(edge_order))
    }
}

/// Lets graphs built over `topology` share structures with each other.
pub(crate) fn register_topology(topology: &Arc<TopologyBundle>) {
    let mut topologies = TOPOLOGIES.lock().unwrap_or_else(PoisonError::into_inner);
    topologies.retain(|known| known.strong_count() > 0);
    if !topologies
        .iter()
        .any(|known| std::ptr::eq(known.as_ptr(), Arc::as_ptr(topology)))
    {
        topologies.push(Arc::downgrade(topology));
    }
}

fn registered(topology: &TopologyBundle) -> Option<Arc<TopologyBundle>> {
    TOPOLOGIES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter_map(Weak::upgrade)
        .find(|known| std::ptr::eq(known.as_ref(), topology))
}

/// The spatial index of the routable edges (those with a finite
/// `edge_costs` entry, which `edge_order` lists) over `topology`. Graphs over
/// one registered topology share an index when they route on the same
/// edges, and a graph whose edges are a subset of an indexed set shares that
/// tree with a mask (the smallest such tree); `build` makes a new tree
/// otherwise.
pub(crate) fn shared_spatial_index(
    topology: &TopologyBundle,
    edge_order: &Column<u32>,
    edge_costs: &[f64],
    build: impl FnOnce() -> EdgeSpatialIndex,
) -> Arc<EdgeSpatialIndex> {
    let Some(owner) = registered(topology) else {
        return Arc::new(build());
    };
    let routable: Arc<[u64]> = routable_edge_set(edge_costs).into();
    let shared = {
        let mut entries = SPATIAL_INDEXES
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        entries.retain(|entry| entry.index.strong_count() > 0);
        let candidates = entries.iter().filter(|entry| entry.is_for(&owner));
        let mut best: Option<(&SpatialIndexEntry, Arc<EdgeSpatialIndex>)> = None;
        for entry in candidates {
            let Some(index) = entry.index.upgrade() else {
                continue;
            };
            if entry.has_edges(edge_order) {
                return index;
            }
            let indexed = entry
                .indexed
                .get_or_init(|| edge_set(topology.edge_count(), index.indexed_edges()).into());
            let covers = indexed.len() == routable.len()
                && indexed
                    .iter()
                    .zip(routable.iter())
                    .all(|(indexed, needed)| needed & !indexed == 0);
            if covers
                && best
                    .as_ref()
                    .is_none_or(|(known, _)| entry.indexed_count < known.indexed_count)
            {
                best = Some((entry, index));
            }
        }
        best.map(|(_, index)| Arc::new(index.restricted_to(routable.clone())))
    };
    if let Some(index) = shared {
        return index;
    }
    let index = Arc::new(build());
    register_spatial_index(&owner, edge_order, &index, OnceLock::from(routable));
    index
}

/// The spatial index a compiled profile stores: the one of a live graph
/// with the same edges, or the one `open` gives, which later graphs over
/// `topology` can then share.
pub(crate) fn stored_spatial_index(
    topology: &TopologyBundle,
    edge_order: &Column<u32>,
    open: impl FnOnce() -> EdgeSpatialIndex,
) -> Arc<EdgeSpatialIndex> {
    let Some(owner) = registered(topology) else {
        return Arc::new(open());
    };
    let shared = SPATIAL_INDEXES
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .iter()
        .filter(|entry| entry.is_for(&owner) && entry.has_edges(edge_order))
        .find_map(|entry| entry.index.upgrade());
    shared.unwrap_or_else(|| {
        let index = Arc::new(open());
        register_spatial_index(&owner, edge_order, &index, OnceLock::new());
        index
    })
}

fn register_spatial_index(
    owner: &Arc<TopologyBundle>,
    edge_order: &Column<u32>,
    index: &Arc<EdgeSpatialIndex>,
    indexed: OnceLock<Arc<[u64]>>,
) {
    let mut entries = SPATIAL_INDEXES
        .lock()
        .unwrap_or_else(PoisonError::into_inner);
    entries.retain(|entry| entry.index.strong_count() > 0);
    entries.push(SpatialIndexEntry {
        topology: Arc::downgrade(owner),
        edge_order: edge_order.downgrade(),
        indexed,
        indexed_count: edge_order.len(),
        index: Arc::downgrade(index),
    });
}

#[cfg(test)]
mod tests;
