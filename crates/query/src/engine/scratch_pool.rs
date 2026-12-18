//! Reusable search scratch shared by every thread.

use std::sync::{Mutex, PoisonError};

/// A stack of reusable search scratch values (per-edge label arrays
/// and queues). A search borrows the most recently returned value, which is
/// also the most likely to be cache-warm, and hands it back afterwards.
///
/// Unlike a thread-local, the number of values is the peak number of
/// concurrent searches rather than the number of threads that ever ran
/// one. The API runs single routes inline on Tokio workers through
/// `block_in_place`, so successive requests land on many different OS
/// threads; thread-local scratch then kept a dense label array per thread.
pub(crate) struct ScratchPool<T> {
    free: Mutex<Vec<Box<T>>>,
}

impl<T: Default> ScratchPool<T> {
    pub(crate) const fn new() -> Self {
        Self {
            free: Mutex::new(Vec::new()),
        }
    }

    /// Runs `search` with exclusive use of one scratch value. Nested calls
    /// get distinct values. A value is dropped if `search` panics.
    pub(crate) fn with<R>(&self, search: impl FnOnce(&mut T) -> R) -> R {
        let mut scratch = self
            .free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .unwrap_or_default();
        let result = search(&mut scratch);
        self.free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(scratch);
        result
    }

    /// Takes one scratch value out of the pool, or a new one when the pool
    /// is empty, for a search that keeps it longer than one call.
    pub(crate) fn take(&self) -> Box<T> {
        self.free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop()
            .unwrap_or_default()
    }

    /// Hands back a value of [`Self::take`].
    pub(crate) fn give(&self, scratch: Box<T>) {
        self.free
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(scratch);
    }

    /// Drops the values that no search is using, except the `count` handed
    /// back last.
    pub(crate) fn keep_at_most(&self, count: usize) {
        let dropped = {
            let mut free = self.free.lock().unwrap_or_else(PoisonError::into_inner);
            let excess = free.len().saturating_sub(count);
            free.drain(..excess).collect::<Vec<_>>()
        };
        drop(dropped);
    }

    /// Drops the values that no search is using. A pooled label array
    /// keeps every page that a search has written, so over a long run on a
    /// large network each value grows towards its full array. The
    /// low-memory mode calls this between blocks to hand those pages back.
    pub(crate) fn release(&self) {
        let free = std::mem::take(&mut *self.free.lock().unwrap_or_else(PoisonError::into_inner));
        drop(free);
    }
}

/// Entries a pooled queue or hash map keeps capacity for between searches.
/// A search that grew one beyond this hands the excess back when cleared.
pub(crate) const RETAINED_SCRATCH_ENTRIES: usize = 1 << 16;

/// Empties a pooled queue, keeping at most [`RETAINED_SCRATCH_ENTRIES`]
/// of capacity.
pub(crate) fn clear_heap<T: Ord>(heap: &mut std::collections::BinaryHeap<T>) {
    heap.clear();
    heap.shrink_to(RETAINED_SCRATCH_ENTRIES);
}

/// Empties a pooled hash map, keeping at most about
/// [`RETAINED_SCRATCH_ENTRIES`] of capacity.
pub(crate) fn clear_map<K: Eq + std::hash::Hash, V, S: std::hash::BuildHasher>(
    map: &mut std::collections::HashMap<K, V, S>,
) {
    map.clear();
    map.shrink_to(RETAINED_SCRATCH_ENTRIES);
}

#[cfg(test)]
mod tests;
