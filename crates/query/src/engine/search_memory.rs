//! How searches hold their per-state labels.
//!
//! A dense label array has one entry per edge state. Its pages are committed
//! only when a search writes to them, but the address space is reserved for
//! the whole network and a pooled array keeps every page it ever touched.
//! On a network much larger than memory neither holds: the reservation of
//! one array can exceed what the system grants a single allocation, and the
//! touched pages add up over many searches. Sparse labels are allocated in
//! pages when a search first writes to them and are freed once a scratch
//! holds more than a fixed amount, so the memory of a search follows the
//! states it labels, not the size of the network.

use std::sync::atomic::{AtomicU8, Ordering};

/// How a search holds its per-state labels and unpacking witnesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SearchMemory {
    /// Dense below [`SPARSE_SEARCH_STATES`] edge states, sparse from there
    /// on.
    #[default]
    Auto,
    /// One array entry per state, whatever the size of the network.
    Dense,
    /// Pages of labels allocated on first write, whatever the size of the
    /// network.
    Sparse,
}

impl SearchMemory {
    /// The name of the setting: `auto`, `dense` or `sparse`.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Dense => "dense",
            Self::Sparse => "sparse",
        }
    }
}

impl std::str::FromStr for SearchMemory {
    type Err = String;

    fn from_str(name: &str) -> Result<Self, Self::Err> {
        [Self::Auto, Self::Dense, Self::Sparse]
            .into_iter()
            .find(|mode| mode.as_str() == name)
            .ok_or_else(|| format!("'{name}' is not one of auto, dense, sparse"))
    }
}

/// Edge states from which [`SearchMemory::Auto`] holds labels sparsely:
/// about 2.4 times the Netherlands. Below it a dense array of the widest
/// label stays under 4 GiB of address space.
pub const SPARSE_SEARCH_STATES: usize = 1 << 26;

const AUTO: u8 = 0;
const DENSE: u8 = 1;
const SPARSE: u8 = 2;

static MODE: AtomicU8 = AtomicU8::new(AUTO);

/// Sets how every later search of this process holds its labels. Results do
/// not depend on the setting.
pub fn set_search_memory(mode: SearchMemory) {
    let value = match mode {
        SearchMemory::Auto => AUTO,
        SearchMemory::Dense => DENSE,
        SearchMemory::Sparse => SPARSE,
    };
    MODE.store(value, Ordering::Relaxed);
}

/// The setting of [`set_search_memory`].
pub fn search_memory() -> SearchMemory {
    match MODE.load(Ordering::Relaxed) {
        DENSE => SearchMemory::Dense,
        SPARSE => SearchMemory::Sparse,
        _ => SearchMemory::Auto,
    }
}

/// Runs `run` with the setting `mode` and restores the previous one. Tests
/// that set the mode take turns; a test that runs beside them sees either
/// setting, which changes no result.
#[cfg(test)]
pub(crate) fn with_search_memory<R>(mode: SearchMemory, run: impl FnOnce() -> R) -> R {
    static TURN: std::sync::Mutex<()> = std::sync::Mutex::new(());
    struct Restore(SearchMemory);
    impl Drop for Restore {
        fn drop(&mut self) {
            set_search_memory(self.0);
        }
    }
    let _turn = TURN
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let _restore = Restore(search_memory());
    set_search_memory(mode);
    run()
}

/// Whether a label array of `states` entries is held sparsely.
#[inline]
pub(crate) fn sparse_labels(states: usize) -> bool {
    match MODE.load(Ordering::Relaxed) {
        DENSE => false,
        SPARSE => true,
        _ => states >= SPARSE_SEARCH_STATES,
    }
}

/// Whether the unpacking witnesses of a hierarchy of `states` edge states,
/// with `arcs` arcs in its larger direction, are kept in a bounded cache
/// instead of one entry per arc. The dense table stores arc positions in 32
/// bits, so a hierarchy with more arcs in one direction always uses the
/// cache.
pub(crate) fn sparse_unpack(states: usize, arcs: usize) -> bool {
    arcs as u64 > u64::from(u32::MAX) || sparse_labels(states)
}
