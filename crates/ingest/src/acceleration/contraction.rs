//! Contraction of the edge-state graph in a fixed elimination order.
//!
//! Contracting state `v` inserts a shortcut `x -> y` for every pair of arcs
//! `x -> v` and `v -> y` whose other endpoints outrank `v`. Every arc is
//! owned by its lower-ranked endpoint, and an owner's row is final once the
//! owner is contracted, since only lower-ranked states add arcs to it.
//!
//! Contracting `v` only adds arcs between neighbours of `v` that outrank it.
//! In the undirected fill-in, which contains every directed arc, all of them
//! are ancestors of `v` in the elimination tree, so states that are not
//! ancestors of one another never touch each other's rows. Small subtrees of
//! the elimination tree are contracted one per task. The few states above
//! them are grouped by height (the longest tree path down to a leaf) and
//! contracted lowest height first, the states of one height in parallel.
//! Rows are sets, so the result does not depend on the order in which arcs
//! reach them.
//!
//! States are addressed by rank throughout. A contracted row sorted by rank
//! is then already a row of the finished hierarchy, so contracted rows are
//! copied once, into their final arrays, and released as they are copied.

use std::sync::{Mutex, MutexGuard, PoisonError};

use anyhow::{Result, bail};
use netweevil_core::CsrOffsets;
use rayon::prelude::*;

use super::states::{SharedCounts, StateGraph};
use crate::import::{DatasetImportProgress, DatasetImportStage, PercentReporter};

/// Subtree tasks per thread, so that uneven subtrees still balance.
const SUBTREES_PER_THREAD: usize = 8;
/// Subtrees up to this size are always one task.
const MIN_SUBTREE_STATES: usize = 1024;
/// Number of incoming-outgoing pairs from which a top state generates its
/// shortcuts in parallel.
const PARALLEL_PAIRS: usize = 1 << 14;
/// Pending rows shorter than this grow without dropping repeated keys.
const COMPACT_MIN_KEYS: usize = 32;
/// Deferred shortcuts of a worker below which repeated ones stay.
const COMPACT_MIN_DEFERRED: usize = 1 << 14;
/// Arcs per chunk of contracted rows.
const CHUNK_ARCS: usize = 1 << 18;
/// Marks a state without elimination-tree parent or ancestor.
const NO_STATE: u32 = u32::MAX;
/// Edge states are addressed by 31-bit ids so that an arc key fits 32 bits.
const MAX_EDGE_STATES: usize = 1 << 31;
/// Marks the [`Schedule::slot`] of a top state.
const TOP: u32 = 1 << 31;

/// The contracted rows of every state as the hierarchy stores them: ranks
/// throughout, rows by the arc's lower-ranked endpoint and sorted.
pub(super) struct Contraction {
    pub(super) base_arc_count: u64,
    pub(super) shortcut_arc_count: u64,
    /// Upward arcs by tail rank.
    pub(super) upward_first_out: CsrOffsets,
    pub(super) upward_head: Vec<u32>,
    /// Downward arcs by head rank.
    pub(super) downward_first_in: CsrOffsets,
    pub(super) downward_tail: Vec<u32>,
}

/// An arc seen from its owner: `(other_endpoint << 1) | outgoing`.
fn key(other: u32, outgoing: bool) -> u32 {
    (other << 1) | u32::from(outgoing)
}

/// Shortcuts handed to a state that is not contracted yet, as unsorted and
/// possibly repeated keys.
type PendingRow = Vec<u32>;

fn lock(row: &Mutex<PendingRow>) -> MutexGuard<'_, PendingRow> {
    row.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Appends `keys` to a pending row, dropping repeated keys first when the
/// row would otherwise grow its allocation.
fn append(row: &mut PendingRow, keys: impl ExactSizeIterator<Item = u32>) {
    if row.len() >= COMPACT_MIN_KEYS && row.len() + keys.len() > row.capacity() {
        row.sort_unstable();
        row.dedup();
    }
    row.extend(keys);
}

/// Contracts every edge state of `graph` in `edge_order`
/// (`edge_rank[edge_order[rank]] == rank`).
pub(super) fn contract(
    graph: &StateGraph,
    edge_order: &[u32],
    edge_rank: &[u32],
    progress: &mut impl FnMut(DatasetImportProgress),
) -> Result<Contraction> {
    let subtree_limit = (edge_rank.len() / (rayon::current_num_threads() * SUBTREES_PER_THREAD))
        .max(MIN_SUBTREE_STATES);
    contract_with_subtree_limit(graph, edge_order, edge_rank, subtree_limit, progress)
}

/// [`contract`] with subtrees of at most `subtree_limit` states as tasks.
pub(super) fn contract_with_subtree_limit(
    graph: &StateGraph,
    edge_order: &[u32],
    edge_rank: &[u32],
    subtree_limit: usize,
    progress: &mut impl FnMut(DatasetImportProgress),
) -> Result<Contraction> {
    let edge_count = edge_rank.len();
    if edge_count > MAX_EDGE_STATES {
        bail!("{edge_count} edge states exceed the {MAX_EDGE_STATES} a hierarchy addresses");
    }
    let ranked = RankedStates {
        graph,
        edge_order,
        edge_rank,
    };
    let schedule = Schedule::new(&ranked, subtree_limit);
    let contractor = Contractor {
        ranked,
        slot: &schedule.slot,
        top: (0..schedule.top.states.len())
            .map(|_| Mutex::new(Vec::new()))
            .collect(),
        outgoing_count: SharedCounts::zeroed(edge_count + 1),
        incoming_count: SharedCounts::zeroed(edge_count + 1),
    };

    let mut chunks = Vec::new();
    let workers = (0..schedule.subtrees.len())
        .into_par_iter()
        .fold(Worker::default, |mut worker, subtree| {
            contractor.contract_subtree(schedule.subtrees.group(subtree), &mut worker);
            worker
        })
        .map(Worker::finish)
        .collect::<Vec<_>>();
    contractor.finish_phase(workers, &mut chunks);

    let mut contracted = schedule.subtrees.states.len();
    let mut reporter = PercentReporter::starting_at_zero();
    for height in 0..schedule.top.len() {
        let states = schedule.top.group(height);
        let workers = states
            .par_iter()
            .fold(Worker::default, |mut worker, &state| {
                contractor.contract_top(state, &mut worker);
                worker
            })
            .map(Worker::finish)
            .collect::<Vec<_>>();
        contractor.finish_phase(workers, &mut chunks);
        contracted += states.len();
        reporter.emit_if_needed(
            contracted as u64,
            edge_count as u64,
            DatasetImportStage::BuildAcceleration,
            progress,
            |percent| format!("Building CCH {percent:.0}% ({contracted}/{edge_count} edge states)"),
        );
    }
    let Contractor {
        outgoing_count,
        incoming_count,
        ..
    } = contractor;
    drop(schedule);

    let base_arc_count = graph.arc_count();
    let upward_first_out = CsrOffsets::from_shifted_counts(outgoing_count.into_vec());
    let downward_first_in = CsrOffsets::from_shifted_counts(incoming_count.into_vec());
    let upward_head = gather_rows(&upward_first_out, &mut chunks, |chunk| &mut chunk.outgoing);
    let downward_tail = gather_rows(&downward_first_in, &mut chunks, |chunk| &mut chunk.incoming);
    let total_arc_count = upward_head.len() as u64 + downward_tail.len() as u64;
    Ok(Contraction {
        base_arc_count,
        shortcut_arc_count: total_arc_count - base_arc_count,
        upward_first_out,
        upward_head,
        downward_first_in,
        downward_tail,
    })
}

/// The transition graph with its states addressed by rank.
#[derive(Clone, Copy)]
struct RankedStates<'a> {
    graph: &'a StateGraph,
    edge_order: &'a [u32],
    edge_rank: &'a [u32],
}

impl RankedStates<'_> {
    fn len(&self) -> usize {
        self.edge_order.len()
    }

    fn ranks<'a>(&'a self, edges: &'a [u32]) -> impl Iterator<Item = u32> + 'a {
        edges.iter().map(|&edge| self.edge_rank[edge as usize])
    }

    /// Appends the keys of the base arcs between `state` and the states
    /// above it.
    fn extend_with_base_arcs(&self, state: u32, keys: &mut Vec<u32>) {
        let edge = self.edge_order[state as usize] as usize;
        keys.extend(
            self.ranks(self.graph.successors(edge))
                .filter(|&head| head > state)
                .map(|head| key(head, true)),
        );
        keys.extend(
            self.ranks(self.graph.predecessors(edge))
                .filter(|&tail| tail > state)
                .map(|tail| key(tail, false)),
        );
    }

    /// Base neighbours of `state` below it; a neighbour connected both ways
    /// appears twice.
    fn lower_neighbours(&self, state: u32) -> impl Iterator<Item = u32> + '_ {
        let edge = self.edge_order[state as usize] as usize;
        self.ranks(self.graph.successors(edge))
            .chain(self.ranks(self.graph.predecessors(edge)))
            .filter(move |&neighbour| neighbour < state)
    }
}

/// Shared state of the contraction.
struct Contractor<'a> {
    ranked: RankedStates<'a>,
    /// [`Schedule::slot`].
    slot: &'a [u32],
    /// Pending rows of the top states.
    top: Vec<Mutex<PendingRow>>,
    /// Row lengths of contracted states, at the state's rank plus one.
    outgoing_count: SharedCounts,
    incoming_count: SharedCounts,
}

/// Contracted rows of `states`, back to back.
#[derive(Default)]
struct RowChunk {
    states: Vec<u32>,
    outgoing: Vec<u32>,
    incoming: Vec<u32>,
}

impl RowChunk {
    fn shrink_to_fit(&mut self) {
        self.states.shrink_to_fit();
        self.outgoing.shrink_to_fit();
        self.incoming.shrink_to_fit();
    }
}

/// Contraction state of one thread.
#[derive(Default)]
struct Worker {
    owned: Vec<u32>,
    /// Higher-ranked neighbours of the state being contracted, sorted.
    incoming: Vec<u32>,
    outgoing: Vec<u32>,
    /// Pending rows of the subtree being contracted.
    rows: Vec<PendingRow>,
    chunk: RowChunk,
    full_chunks: Vec<RowChunk>,
    /// `(top slot << 32) | key` shortcuts owned by top states, handed over
    /// at the end of the subtree phase so that threads do not queue on the
    /// few rows they all reach.
    deferred: Vec<u64>,
    /// Length at which repeated deferred shortcuts are dropped next.
    deferred_limit: usize,
}

/// What a worker leaves behind: contracted rows and the deferred shortcuts,
/// sorted and without repetition.
struct Finished {
    chunks: Vec<RowChunk>,
    deferred: Vec<u64>,
}

impl Worker {
    /// Keeps the results and releases everything else, as soon as the
    /// worker has no states left.
    fn finish(mut self) -> Finished {
        let mut chunks = self.full_chunks;
        if !self.chunk.states.is_empty() {
            self.chunk.shrink_to_fit();
            chunks.push(self.chunk);
        }
        self.deferred.sort_unstable();
        self.deferred.dedup();
        self.deferred.shrink_to_fit();
        Finished {
            chunks,
            deferred: self.deferred,
        }
    }

    /// Drops repeated deferred shortcuts whenever they have doubled.
    fn compact_deferred(&mut self) {
        if self.deferred.len() >= self.deferred_limit.max(COMPACT_MIN_DEFERRED) {
            self.deferred.sort_unstable();
            self.deferred.dedup();
            self.deferred_limit = 2 * self.deferred.len();
        }
    }
}

impl Contractor<'_> {
    /// Sorts the keys in `worker.owned` into the final row of `state` and
    /// stores it.
    fn finish_row(&self, state: u32, worker: &mut Worker) {
        worker.owned.sort_unstable();
        worker.owned.dedup();
        worker.incoming.clear();
        worker.outgoing.clear();
        for &owned_key in &worker.owned {
            let other = owned_key >> 1;
            if owned_key & 1 == 1 {
                worker.outgoing.push(other);
            } else {
                worker.incoming.push(other);
            }
        }
        self.outgoing_count
            .set(state as usize + 1, worker.outgoing.len() as u32);
        self.incoming_count
            .set(state as usize + 1, worker.incoming.len() as u32);
        let chunk = &mut worker.chunk;
        chunk.states.push(state);
        chunk.outgoing.extend_from_slice(&worker.outgoing);
        chunk.incoming.extend_from_slice(&worker.incoming);
        if chunk.outgoing.len() + chunk.incoming.len() >= CHUNK_ARCS {
            let mut full = std::mem::take(chunk);
            full.shrink_to_fit();
            worker.full_chunks.push(full);
        }
    }

    /// Contracts one subtree, whose `states` are listed in rank order. Its
    /// shortcuts belong to states of the same subtree or to top states.
    fn contract_subtree(&self, states: &[u32], worker: &mut Worker) {
        if worker.rows.len() < states.len() {
            worker.rows.resize_with(states.len(), Vec::new);
        }
        for (position, &state) in states.iter().enumerate() {
            worker.owned.clear();
            self.ranked.extend_with_base_arcs(state, &mut worker.owned);
            worker
                .owned
                .append(&mut std::mem::take(&mut worker.rows[position]));
            self.finish_row(state, worker);
            let Worker {
                incoming,
                outgoing,
                rows,
                deferred,
                ..
            } = &mut *worker;
            let mut hand_over = |owner: u32, others: &[u32], outgoing: bool| {
                let slot = self.slot[owner as usize];
                let keys = others.iter().map(|&other| key(other, outgoing));
                if slot & TOP != 0 {
                    let owner = u64::from(slot & !TOP) << 32;
                    deferred.extend(keys.map(|owned_key| owner | u64::from(owned_key)));
                } else {
                    append(&mut rows[slot as usize], keys);
                }
            };
            for index in 0..incoming.len() {
                let (tail, heads) = shortcuts_owned_by(incoming, outgoing, index);
                if !heads.is_empty() {
                    hand_over(tail, heads, true);
                }
            }
            for index in 0..outgoing.len() {
                let (head, tails) = shortcuts_owned_by(outgoing, incoming, index);
                if !tails.is_empty() {
                    hand_over(head, tails, false);
                }
            }
            worker.compact_deferred();
        }
    }

    /// Contracts a top state. Its shortcuts go straight to their owners,
    /// which are top states too; those of a state with many neighbours are
    /// generated in parallel.
    fn contract_top(&self, state: u32, worker: &mut Worker) {
        worker.owned.clear();
        self.ranked.extend_with_base_arcs(state, &mut worker.owned);
        let row = &self.top[(self.slot[state as usize] & !TOP) as usize];
        worker.owned.append(&mut std::mem::take(&mut *lock(row)));
        self.finish_row(state, worker);
        let (incoming, outgoing) = (&worker.incoming, &worker.outgoing);
        let hand_over = |owners: &[u32], others: &[u32], index: usize, outgoing: bool| {
            let (owner, others) = shortcuts_owned_by(owners, others, index);
            if !others.is_empty() {
                let row = &self.top[(self.slot[owner as usize] & !TOP) as usize];
                append(
                    &mut lock(row),
                    others.iter().map(|&other| key(other, outgoing)),
                );
            }
        };
        if incoming.len() * outgoing.len() < PARALLEL_PAIRS {
            (0..incoming.len()).for_each(|index| hand_over(incoming, outgoing, index, true));
            (0..outgoing.len()).for_each(|index| hand_over(outgoing, incoming, index, false));
        } else {
            (0..incoming.len())
                .into_par_iter()
                .for_each(|index| hand_over(incoming, outgoing, index, true));
            (0..outgoing.len())
                .into_par_iter()
                .for_each(|index| hand_over(outgoing, incoming, index, false));
        }
    }

    /// Moves the workers' rows to `chunks` and their deferred shortcuts to
    /// the owners' rows.
    fn finish_phase(&self, finished: Vec<Finished>, chunks: &mut Vec<RowChunk>) {
        let finished = finished
            .into_par_iter()
            .map(|Finished { chunks, deferred }| {
                for group in deferred.chunk_by(|left, right| left >> 32 == right >> 32) {
                    append(
                        &mut lock(&self.top[(group[0] >> 32) as usize]),
                        group.iter().map(|&arc| arc as u32),
                    );
                }
                chunks
            })
            .collect::<Vec<_>>();
        chunks.extend(finished.into_iter().flatten());
    }
}

/// The `index`-th of `owners` and the states of `others` it owns shortcuts
/// with: those that rank higher. Both lists are sorted.
fn shortcuts_owned_by<'a>(owners: &[u32], others: &'a [u32], index: usize) -> (u32, &'a [u32]) {
    let owner = owners[index];
    let higher = others.partition_point(|&other| other <= owner);
    (owner, &others[higher..])
}

/// Copies one side of every chunk's rows to their place in a CSR array,
/// releasing each chunk's copy as soon as it is placed.
fn gather_rows(
    first: &CsrOffsets,
    chunks: &mut [RowChunk],
    side: impl Fn(&mut RowChunk) -> &mut Vec<u32>,
) -> Vec<u32> {
    let mut entries = vec![0_u32; first.at(first.len() - 1)];
    for chunk in chunks {
        let rows = std::mem::take(side(chunk));
        let mut start = 0;
        for &state in &chunk.states {
            let slots = &mut entries[first.range(state as usize)];
            let end = start + slots.len();
            slots.copy_from_slice(&rows[start..end]);
            start = end;
        }
    }
    entries
}

/// States split into groups, each listed in rank order.
struct Groups {
    states: Vec<u32>,
    first: Vec<usize>,
}

impl Groups {
    /// Groups the states by `group` id ([`NO_STATE`] for none).
    fn new(group: &[u32], group_count: usize) -> Self {
        let mut first = vec![0_usize; group_count + 1];
        for &id in group {
            if id != NO_STATE {
                first[id as usize + 1] += 1;
            }
        }
        for id in 0..group_count {
            first[id + 1] += first[id];
        }
        let mut cursor = first[..group_count].to_vec();
        let mut states = vec![0_u32; first[group_count]];
        for (state, &id) in group.iter().enumerate() {
            if id != NO_STATE {
                states[cursor[id as usize]] = state as u32;
                cursor[id as usize] += 1;
            }
        }
        Self { states, first }
    }

    fn len(&self) -> usize {
        self.first.len() - 1
    }

    fn group(&self, id: usize) -> &[u32] {
        &self.states[self.first[id]..self.first[id + 1]]
    }
}

/// Contraction schedule from the elimination tree of the undirected base
/// graph: subtrees small enough for one task each, and the remaining top
/// states by height.
struct Schedule {
    subtrees: Groups,
    top: Groups,
    /// Where the pending row of each state is: its position in its subtree,
    /// or its position among the top states marked with [`TOP`].
    slot: Vec<u32>,
}

impl Schedule {
    fn new(ranked: &RankedStates<'_>, limit: usize) -> Self {
        let edge_count = ranked.len();
        let parent = elimination_tree(ranked);

        // Children rank below their parent, so rank order settles every
        // subtree size and height before it is propagated.
        let mut size = vec![1_u32; edge_count];
        for state in 0..edge_count {
            let up = parent[state];
            if up != NO_STATE {
                size[up as usize] += size[state];
            }
        }
        // Subtree of each state, numbered from the highest root down.
        let mut subtree_count = 0_u32;
        let mut subtree = size;
        for state in (0..edge_count).rev() {
            let up = parent[state];
            subtree[state] = if subtree[state] as usize > limit {
                NO_STATE
            } else if up != NO_STATE && subtree[up as usize] != NO_STATE {
                subtree[up as usize]
            } else {
                subtree_count += 1;
                subtree_count - 1
            };
        }
        let mut height = vec![0_u32; edge_count];
        for state in 0..edge_count {
            let up = parent[state];
            if up != NO_STATE {
                height[up as usize] = height[up as usize].max(height[state] + 1);
            }
        }
        drop(parent);
        for (state_height, &subtree) in height.iter_mut().zip(&subtree) {
            if subtree != NO_STATE {
                *state_height = NO_STATE;
            }
        }
        let subtrees = Groups::new(&subtree, subtree_count as usize);
        drop(subtree);
        let height_count = height
            .iter()
            .filter(|&&state_height| state_height != NO_STATE)
            .max()
            .map_or(0, |&highest| highest as usize + 1);
        let top = Groups::new(&height, height_count);
        let mut slot = height;
        for subtree in 0..subtrees.len() {
            for (position, &state) in subtrees.group(subtree).iter().enumerate() {
                slot[state as usize] = position as u32;
            }
        }
        for (position, &state) in top.states.iter().enumerate() {
            slot[state as usize] = position as u32 | TOP;
        }
        Self {
            subtrees,
            top,
            slot,
        }
    }
}

/// Elimination-tree parent of every state in the undirected base graph, by
/// Liu's algorithm: path-compressed ancestors find the root of every lower
/// neighbour's current subtree.
fn elimination_tree(ranked: &RankedStates<'_>) -> Vec<u32> {
    let edge_count = ranked.len();
    let mut parent = vec![NO_STATE; edge_count];
    let mut ancestor = vec![NO_STATE; edge_count];
    for state in 0..edge_count as u32 {
        for neighbour in ranked.lower_neighbours(state) {
            let mut walk = neighbour as usize;
            loop {
                let next = ancestor[walk];
                if next == state {
                    break;
                }
                ancestor[walk] = state;
                if next == NO_STATE {
                    parent[walk] = state;
                    break;
                }
                walk = next as usize;
            }
        }
    }
    parent
}
