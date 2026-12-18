//! The low-memory mode of the batch analyses.
//!
//! A request with a memory budget is worked through in blocks. The blocks
//! follow a space-filling curve over the request's points, so the searches
//! of one block start close together, share most of their search space and
//! read the same part of the mapped network files. The results of a block
//! are reduced to output rows before the next block starts, so the search
//! state and route records of one block are the most an analysis holds at a
//! time. The size of a block and the number of worker threads come from the
//! budget.
//!
//! The budget bounds what an analysis allocates for its searches: the
//! search spaces, route records and rows of a block, or the expansions that
//! are open at one time. It does not count:
//!
//! - the mapped network files, which the operating system can drop and
//!   read again;
//! - a result that the caller asks for in one piece. Only a sink
//!   (`execute_matrix_blocks`, `execute_od_blocks`) takes rows away block
//!   by block;
//! - the points of the request and their snap candidates;
//! - the bands of all origins that a service-area request with cut or
//!   counted areas combines at the end, and the union that one with merged
//!   areas builds.

use std::fmt;
use std::str::FromStr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};

use anyhow::{Context, Result, bail};
use netweevil_core::progress;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// Environment variable with the budget of every analysis whose request
/// carries none, such as `2GB`.
pub const MEMORY_BUDGET_ENV: &str = "NETWEEVIL_MEMORY_BUDGET";

/// The memory an analysis may use for its search state and for the results
/// it has not handed over yet. Setting one selects the low-memory mode.
///
/// Written as a number with a unit, such as `512MB` or `2GB`; the units are
/// binary (`1GB` is 1,073,741,824 bytes). A bare number is a byte count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MemoryBudget(u64);

impl MemoryBudget {
    /// The smallest accepted budget: below it one block of one origin does
    /// not fit on a large network.
    pub const MIN_BYTES: u64 = 64 << 20;

    /// The budget of a block-wise run whose request sets none.
    pub const DEFAULT_FOR_BLOCKS: Self = Self(1 << 30);

    pub fn from_bytes(bytes: u64) -> Result<Self> {
        if bytes < Self::MIN_BYTES {
            bail!("memory_budget must be at least 64MB");
        }
        Ok(Self(bytes))
    }

    pub fn bytes(self) -> u64 {
        self.0
    }
}

const UNITS: [(&str, u64); 5] = [
    ("TB", 1 << 40),
    ("GB", 1 << 30),
    ("MB", 1 << 20),
    ("KB", 1 << 10),
    ("B", 1),
];

impl FromStr for MemoryBudget {
    type Err = anyhow::Error;

    fn from_str(text: &str) -> Result<Self> {
        let trimmed = text.trim();
        let digits = trimmed
            .find(|character: char| !(character.is_ascii_digit() || character == '.'))
            .unwrap_or(trimmed.len());
        let (number, unit) = trimmed.split_at(digits);
        let invalid = || format!("memory_budget {text:?} is not a size such as 512MB or 2GB");
        let number: f64 = number.parse().ok().with_context(invalid)?;
        let scale = match unit.trim().to_ascii_uppercase().as_str() {
            "" | "B" => 1,
            "K" | "KB" | "KIB" => 1 << 10,
            "M" | "MB" | "MIB" => 1 << 20,
            "G" | "GB" | "GIB" => 1 << 30,
            "T" | "TB" | "TIB" => 1_u64 << 40,
            _ => return Err(anyhow::anyhow!(invalid())),
        };
        let bytes = number * scale as f64;
        if !bytes.is_finite() || bytes < 0.0 || bytes >= u64::MAX as f64 {
            return Err(anyhow::anyhow!(invalid()));
        }
        Self::from_bytes(bytes as u64)
    }
}

impl fmt::Display for MemoryBudget {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (unit, scale) = UNITS
            .into_iter()
            .find(|(_, scale)| self.0.is_multiple_of(*scale))
            .expect("every count is a multiple of one byte");
        write!(formatter, "{}{unit}", self.0 / scale)
    }
}

impl Serialize for MemoryBudget {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(self)
    }
}

impl<'de> Deserialize<'de> for MemoryBudget {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Visitor;

        impl serde::de::Visitor<'_> for Visitor {
            type Value = MemoryBudget;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a size such as \"512MB\" or \"2GB\", or a byte count")
            }

            fn visit_str<E: serde::de::Error>(self, value: &str) -> Result<Self::Value, E> {
                value.parse().map_err(E::custom)
            }

            fn visit_u64<E: serde::de::Error>(self, value: u64) -> Result<Self::Value, E> {
                MemoryBudget::from_bytes(value).map_err(E::custom)
            }

            fn visit_i64<E: serde::de::Error>(self, value: i64) -> Result<Self::Value, E> {
                let bytes = u64::try_from(value)
                    .map_err(|_| E::custom("memory_budget must not be negative"))?;
                self.visit_u64(bytes)
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// The budget an analysis runs under: the one of its request, or else the
/// process default from [`MEMORY_BUDGET_ENV`]. `None` is the default mode.
pub fn resolve_budget(
    requested: impl IntoIterator<Item = Option<MemoryBudget>>,
) -> Result<Option<MemoryBudget>> {
    budget_of(requested, std::env::var(MEMORY_BUDGET_ENV).ok().as_deref())
}

/// [`resolve_budget`] with the value of the environment variable given.
pub(crate) fn budget_of(
    requested: impl IntoIterator<Item = Option<MemoryBudget>>,
    environment: Option<&str>,
) -> Result<Option<MemoryBudget>> {
    // Several documents of one request may carry a budget; the smallest
    // one binds.
    if let Some(budget) = requested.into_iter().flatten().min() {
        return Ok(Some(budget));
    }
    match environment {
        Some(value) if !value.trim().is_empty() => value
            .parse()
            .map(Some)
            .with_context(|| format!("reading {MEMORY_BUDGET_ENV}")),
        _ => Ok(None),
    }
}

/// Position of a cell on a Hilbert curve of `1 << ORDER` cells a side.
const ORDER: u32 = 16;

fn hilbert_index(mut x: u32, mut y: u32) -> u64 {
    let side = 1_u32 << ORDER;
    let mut index = 0_u64;
    let mut step = side / 2;
    while step > 0 {
        let right = u32::from(x & step != 0);
        let up = u32::from(y & step != 0);
        index += u64::from(step) * u64::from(step) * u64::from((3 * right) ^ up);
        // Rotate the quadrant so the curve enters and leaves it correctly.
        if up == 0 {
            if right == 1 {
                x = side - 1 - x;
                y = side - 1 - y;
            }
            std::mem::swap(&mut x, &mut y);
        }
        step /= 2;
    }
    index
}

/// The position of each of `points` (`lon`, `lat`) on a Hilbert curve over
/// their bounding box. Points with close keys are close on the map.
pub(crate) fn tile_keys(points: &[(f64, f64)]) -> Vec<u64> {
    let finite = |value: f64| if value.is_finite() { value } else { 0.0 };
    let mut min = (f64::INFINITY, f64::INFINITY);
    let mut max = (f64::NEG_INFINITY, f64::NEG_INFINITY);
    for &(lon, lat) in points {
        let (lon, lat) = (finite(lon), finite(lat));
        min = (min.0.min(lon), min.1.min(lat));
        max = (max.0.max(lon), max.1.max(lat));
    }
    let cells = f64::from((1_u32 << ORDER) - 1);
    let cell = |value: f64, low: f64, high: f64| {
        if high > low {
            ((finite(value) - low) / (high - low) * cells) as u32
        } else {
            0
        }
    };
    points
        .iter()
        .map(|&(lon, lat)| hilbert_index(cell(lon, min.0, max.0), cell(lat, min.1, max.1)))
        .collect()
}

/// The indices of `points` (`lon`, `lat`) in tile order: along the curve of
/// [`tile_keys`], so that neighbours in the order are neighbours on the
/// map. Points at the same place keep their input order.
pub(crate) fn tile_order(points: &[(f64, f64)]) -> Vec<u32> {
    let keys = tile_keys(points);
    let mut order = (0..points.len() as u32).collect::<Vec<_>>();
    order.sort_by_key(|&index| (keys[index as usize], index));
    order
}

/// Share of the budget that the block being computed may fill; the rest is
/// left to the search state of the worker threads and to allocator slack.
const BLOCK_SHARE: u64 = 2;

/// How a run divides its budget.
#[derive(Debug, Clone, Copy)]
pub(crate) struct BudgetPlan {
    /// Bytes the records of one block may take.
    pub(crate) block_bytes: u64,
    /// Worker threads of the run.
    pub(crate) workers: usize,
    /// A test set the block size: blocks then hold exactly the cells that
    /// fit it, with no allowance for search state.
    pub(crate) test_sized: bool,
}

#[cfg(test)]
thread_local! {
    static TEST_BLOCK_BYTES: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Runs `work` with blocks of `block_bytes` whatever the budget, so that a
/// test splits a small request into many blocks.
#[cfg(test)]
pub(crate) fn with_block_bytes<R>(block_bytes: u64, work: impl FnOnce() -> R) -> R {
    let before = TEST_BLOCK_BYTES.with(|bytes| bytes.replace(Some(block_bytes)));
    let result = work();
    TEST_BLOCK_BYTES.with(|bytes| bytes.set(before));
    result
}

/// The block size a test set for this thread with [`with_block_bytes`].
#[cfg(test)]
fn test_block_bytes() -> Option<u64> {
    TEST_BLOCK_BYTES.with(|bytes| bytes.get())
}

#[cfg(not(test))]
fn test_block_bytes() -> Option<u64> {
    None
}

impl BudgetPlan {
    /// `worker_bytes` is what one worker thread keeps resident for its
    /// search state, whatever the block size.
    pub(crate) fn new(budget: MemoryBudget, worker_bytes: u64) -> Self {
        let block_bytes = budget.bytes() / BLOCK_SHARE;
        let test_bytes = test_block_bytes();
        let workers = (budget.bytes().saturating_sub(block_bytes) / worker_bytes.max(1)).max(1);
        Self {
            block_bytes: test_bytes.unwrap_or(block_bytes),
            workers: usize::try_from(workers)
                .unwrap_or(usize::MAX)
                .min(rayon::current_num_threads().max(1)),
            test_sized: test_bytes.is_some(),
        }
    }

    /// Calls `work` once per index below `count` on this plan's worker
    /// threads and returns the results by index. The threads take the
    /// indices in order, so the ones in work at a time are neighbours. The
    /// threads are plain ones, not a rayon pool: work that waits at a
    /// [`ByteGate`] must not be handed another item while it waits. The
    /// progress handle of the calling thread follows the work.
    pub(crate) fn map_in_order<T: Send>(
        &self,
        count: usize,
        work: impl Fn(usize) -> T + Sync,
    ) -> Vec<T> {
        let next = AtomicUsize::new(0);
        let handle = progress::current();
        let take = || {
            let mut taken = Vec::new();
            loop {
                let index = next.fetch_add(1, Ordering::Relaxed);
                if index >= count {
                    return taken;
                }
                taken.push((index, work(index)));
            }
        };
        let worker = || match &handle {
            Some(handle) => progress::scope(handle, take),
            None => take(),
        };
        let mut results = (0..count).map(|_| None).collect::<Vec<Option<T>>>();
        std::thread::scope(|scope| {
            let threads = (0..self.workers.min(count).max(1))
                .map(|_| scope.spawn(worker))
                .collect::<Vec<_>>();
            for thread in threads {
                match thread.join() {
                    Ok(taken) => {
                        for (index, result) in taken {
                            results[index] = Some(result);
                        }
                    }
                    Err(panic) => std::panic::resume_unwind(panic),
                }
            }
        });
        results
            .into_iter()
            .map(|result| result.expect("every index was taken by a worker"))
            .collect()
    }

    /// Runs `work` on a pool of this plan's worker threads. The pool is the
    /// run's own, so its threads' search state is freed when the run ends.
    /// The progress handle of the calling thread follows the work.
    pub(crate) fn run<R: Send>(&self, work: impl FnOnce() -> R + Send) -> Result<R> {
        let pool = rayon::ThreadPoolBuilder::new()
            .num_threads(self.workers)
            .thread_name(|index| format!("netweevil-low-memory-{index}"))
            .build()
            .context("starting the worker threads of the low-memory mode")?;
        let handle = progress::current();
        Ok(pool.install(|| match &handle {
            Some(handle) => progress::scope(handle, work),
            None => work(),
        }))
    }
}

/// The number of origin groups that an accessibility or service-area run
/// works through between two calls of [`release_search_scratch`].
pub(crate) const SCRATCH_RELEASE_INTERVAL: usize = 32;

/// The smallest label array that [`release_search_scratch`] drops. The
/// system allocator gives an allocation above this size its own zeroed
/// mapping and unmaps it when it is freed (32 MB is the largest threshold
/// glibc grows to). It serves a smaller one from its free lists and writes
/// the zeros itself, so dropping a small array and allocating it again
/// would make every page of it resident: more than the pages it kept.
const RELEASED_ARRAY_BYTES: u64 = 32 << 20;

/// Drops the pooled scratch of the searches that the batch analyses run, on
/// a network of `edge_count` directed edges that is large enough for it.
///
/// A label array has an entry per edge and keeps every page that a search
/// has written. Over a request that covers a large network each array grows
/// towards its full size, 24 bytes an edge and worker for the searches of
/// a matrix, which no block size accounts for. Dropped between blocks, the
/// arrays hold the pages of one block's searches. A value that a running
/// search uses stays.
pub(crate) fn release_search_scratch(edge_count: usize) {
    // The smallest label array has four bytes an edge.
    if 4 * edge_count as u64 <= RELEASED_ARRAY_BYTES {
        return;
    }
    crate::engine::ACCELERATION_SEARCH_SCRATCH.release();
    crate::engine::EDGE_SEARCH_SCRATCH.release();
    crate::engine::OVERLAY_SEARCH_CELLS.release();
    crate::engine::RESTRICTED_SEARCH_SCRATCH.release();
    crate::engine::SINGLE_SOURCE_SEARCH_SCRATCH.release();
    crate::service_area::PHAST_SCRATCH.release();
}

/// What one worker thread keeps resident for the searches of service-area
/// expansions on a network of `edge_count` directed edges: the position
/// index of the label builder (four bytes an edge) and the pages its search
/// arrays have written.
pub(crate) fn expansion_worker_bytes(edge_count: usize) -> u64 {
    4 * edge_count as u64 + (64 << 20)
}

/// Admits work while the bytes held by the admitted work fit a limit.
///
/// The origins of an analysis differ in how much of the network they
/// reach, so how many expansions fit the budget is not known up front. A
/// worker reserves the size of the largest expansion seen so far before it
/// starts one and corrects the reservation once it knows the real size. A
/// worker whose reservation does not fit waits for another to finish. One
/// worker is always admitted, so an expansion larger than the limit still
/// runs, alone.
#[derive(Debug)]
pub(crate) struct ByteGate {
    limit: u64,
    state: Mutex<GateState>,
    freed: Condvar,
}

#[derive(Debug, Default)]
struct GateState {
    held: u64,
    largest: u64,
}

/// The reservation of one admitted worker; dropping it frees the bytes.
#[derive(Debug)]
pub(crate) struct GatePass<'a> {
    gate: &'a ByteGate,
    bytes: u64,
}

impl ByteGate {
    pub(crate) fn new(limit: u64) -> Self {
        Self {
            limit,
            state: Mutex::default(),
            freed: Condvar::new(),
        }
    }

    fn state(&self) -> MutexGuard<'_, GateState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits until the largest size seen so far fits and reserves it.
    /// Before any size is known the reservation is the whole limit, so the
    /// first worker runs alone.
    pub(crate) fn enter(&self) -> GatePass<'_> {
        let mut state = self.state();
        loop {
            let wanted = match state.largest {
                0 => self.limit,
                largest => largest,
            };
            if state.held == 0 || state.held.saturating_add(wanted) <= self.limit {
                state.held = state.held.saturating_add(wanted);
                return GatePass {
                    gate: self,
                    bytes: wanted,
                };
            }
            state = self
                .freed
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner);
        }
    }
}

impl GatePass<'_> {
    /// Replaces the reservation by the size the work turned out to have.
    pub(crate) fn resize(&mut self, bytes: u64) {
        let mut state = self.gate.state();
        state.held = state.held.saturating_sub(self.bytes).saturating_add(bytes);
        state.largest = state.largest.max(bytes);
        self.bytes = bytes;
        drop(state);
        self.gate.freed.notify_all();
    }
}

impl Drop for GatePass<'_> {
    fn drop(&mut self) {
        let mut state = self.gate.state();
        state.held = state.held.saturating_sub(self.bytes);
        drop(state);
        self.gate.freed.notify_all();
    }
}
