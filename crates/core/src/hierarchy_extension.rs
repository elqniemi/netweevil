//! A hierarchy with states for edges that were added to the network.
//!
//! New states take the highest ranks. So they are the middle of no lower
//! triangle of two imported states, every arc of the imported hierarchy
//! keeps its meaning, and the only new arcs are those into and out of the
//! new states: from each state that a search towards the new edge can climb
//! to, and to each state that a search from it can climb to. A climb visits
//! few states whatever the size of the dataset. Adjacency rows that get an
//! entry move behind the others, and everything else stays in the shared
//! memory of the base arrays.

use std::collections::BTreeSet;
use std::ops::Range;
use std::sync::Arc;

use crate::{CCH_WEIGHT_INFINITY, Column, CsrOffsets, DatasetAccelerationBundle, PrivateCopy};

/// The upward and downward weights of a hierarchy.
pub type ArcWeightColumns = (PrivateCopy<u32>, PrivateCopy<u32>);

/// A hierarchy extended by new states, and where its arcs come from.
#[derive(Debug)]
pub struct HierarchyExtension {
    /// The extended hierarchy. Weights follow from those of the base with
    /// [`Self::weights`].
    pub hierarchy: Arc<DatasetAccelerationBundle>,
    /// Rank, and edge, of the first new state.
    pub first_state: u32,
    /// Per new state the ranks of imported states with an arc into it,
    /// ascending.
    pub incoming: Vec<Vec<u32>>,
    /// Per new state the ranks of imported states that it has an arc to,
    /// ascending.
    pub outgoing: Vec<Vec<u32>>,
    upward: MovedRows,
    downward: MovedRows,
}

/// Rows that moved to the end of an arc array, in their order there: where
/// each was, and how many entries it got.
#[derive(Debug, Default)]
struct MovedRows {
    rows: Vec<(Range<usize>, usize)>,
    /// Length of the changed arc array.
    len: usize,
}

impl MovedRows {
    /// The weights of the base in their changed places.
    fn weights(&self, base: &Column<u32>) -> PrivateCopy<u32> {
        let mut weights = base.private_copy_with_room(self.len - base.len());
        for (range, added) in &self.rows {
            weights.extend_from_slice(&base[range.clone()]);
            weights.extend_from_slice(&vec![CCH_WEIGHT_INFINITY; *added]);
        }
        weights.extend_from_slice(&vec![CCH_WEIGHT_INFINITY; self.len - weights.len()]);
        weights
    }
}

impl HierarchyExtension {
    /// Adds a state for each of `new_edges` to `base`: the imported edges
    /// that can lead into it and the imported edges it can lead into. New
    /// edges are numbered on from the states of `base`. `None` when there
    /// are too many arcs for 32-bit row offsets.
    pub fn new(
        base: &Arc<DatasetAccelerationBundle>,
        new_edges: &[(Vec<u32>, Vec<u32>)],
    ) -> Option<Self> {
        let states = base.state_count();
        let count = new_edges.len();
        // The states of a climb from some edges, along upward arcs or
        // against downward ones.
        let climb = |edges: &[u32], forward: bool| {
            let mut queue = edges
                .iter()
                .map(|&edge| base.edge_rank[edge as usize])
                .collect::<BTreeSet<_>>();
            let mut ranks = Vec::new();
            while let Some(rank) = queue.pop_first() {
                ranks.push(rank);
                let higher = if forward {
                    &base.upward_head[base.upward_range(rank as usize)]
                } else {
                    &base.downward_tail[base.downward_range(rank as usize)]
                };
                queue.extend(higher);
            }
            ranks
        };
        let incoming = new_edges
            .iter()
            .map(|(before, _)| climb(before, false))
            .collect::<Vec<_>>();
        let outgoing = new_edges
            .iter()
            .map(|(_, after)| climb(after, true))
            .collect::<Vec<_>>();

        let state_of = |offset: usize| (states + offset) as u32;
        let new_ranks = (0..count).map(state_of).collect::<Vec<_>>();
        let extended = |column: &Column<u32>| {
            let mut column = column.private_copy_with_room(count);
            column.extend_from_slice(&new_ranks);
            column.freeze()
        };
        // Rows by imported state: the new states at the other end.
        let rows = |first: &CsrOffsets, items: &Column<u32>, spaces: &[Vec<u32>]| {
            let mut added = spaces
                .iter()
                .enumerate()
                .flat_map(|(offset, ranks)| ranks.iter().map(move |&rank| (rank, state_of(offset))))
                .collect::<Vec<_>>();
            added.sort_unstable();
            let (mut starts, mut ends) = split_offsets(first, states)?;
            let row_len = added
                .chunk_by(|left, right| left.0 == right.0)
                .map(|row| first.range(row[0].0 as usize).len() + row.len())
                .sum::<usize>();
            let room = row_len + count * count;
            u32::try_from(items.len() + room).ok()?;
            let mut items = items.private_copy_with_room(room);
            let mut moved = MovedRows::default();
            for row in added.chunk_by(|left, right| left.0 == right.0) {
                let state = row[0].0 as usize;
                let range = first.range(state);
                starts[state] = items.len() as u32;
                let old = items[range.clone()].to_vec();
                items.extend_from_slice(&old);
                for &(_, new) in row {
                    items.push(new);
                }
                ends[state] = items.len() as u32;
                moved.rows.push((range, row.len()));
            }
            // Every pair of new states has an arc in both directions.
            starts[states] = items.len() as u32;
            for offset in 0..count {
                items.extend_from_slice(&new_ranks[offset + 1..]);
                starts.push(items.len() as u32);
                ends.push(items.len() as u32);
            }
            moved.len = items.len();
            let offsets = CsrOffsets::Split {
                first: starts.freeze(),
                end: ends.freeze(),
            };
            Some((offsets, items.freeze(), moved))
        };
        let (upward_first_out, upward_head, upward) =
            rows(&base.upward_first_out, &base.upward_head, &incoming)?;
        let (downward_first_in, downward_tail, downward) =
            rows(&base.downward_first_in, &base.downward_tail, &outgoing)?;

        let lower = outgoing.iter().map(Vec::len).sum::<usize>() + count * count;
        u32::try_from(base.downward_head.len() + lower).ok()?;
        let mut downward_head = base.downward_head.private_copy_with_room(lower);
        let (mut starts, mut ends) = split_offsets(&base.downward_first_out, states)?;
        for (offset, space) in outgoing.iter().enumerate() {
            // Heads of a row are ordered by their edge.
            let mut heads = space.clone();
            heads.sort_unstable_by_key(|&rank| base.edge_order[rank as usize]);
            heads.extend_from_slice(&new_ranks[..offset]);
            starts[states + offset] = downward_head.len() as u32;
            downward_head.extend_from_slice(&heads);
            starts.push(downward_head.len() as u32);
            ends.push(downward_head.len() as u32);
        }

        let mut key = base.hierarchy_key;
        for (before, after) in new_edges {
            for list in [before, after] {
                for value in std::iter::once(list.len() as u32).chain(list.iter().copied()) {
                    key = (key ^ u64::from(value))
                        .wrapping_mul(0x9e37_79b9_7f4a_7c15)
                        .rotate_left(29);
                }
            }
        }
        Some(Self {
            hierarchy: Arc::new(DatasetAccelerationBundle {
                schema_version: base.schema_version,
                source_topology_bundle_id: base.source_topology_bundle_id.clone(),
                algorithm: base.algorithm.clone(),
                stats: base.stats.clone(),
                hierarchy_key: key,
                edge_order: extended(&base.edge_order),
                edge_rank: extended(&base.edge_rank),
                upward_first_out,
                upward_head,
                downward_first_in,
                downward_tail,
                downward_first_out: CsrOffsets::Split {
                    first: starts.freeze(),
                    end: ends.freeze(),
                },
                downward_head: downward_head.freeze(),
            }),
            first_state: states as u32,
            incoming,
            outgoing,
            upward,
            downward,
        })
    }

    /// Weights of the base hierarchy as weights of the extended one, with
    /// every new arc infinite.
    pub fn weights(&self, upward: &Column<u32>, downward: &Column<u32>) -> ArcWeightColumns {
        (self.upward.weights(upward), self.downward.weights(downward))
    }
}

/// Row starts, with one value more than rows, and row ends of `offsets`.
fn split_offsets(
    offsets: &CsrOffsets,
    rows: usize,
) -> Option<(PrivateCopy<u32>, PrivateCopy<u32>)> {
    const ROOM: usize = 4096;
    match offsets {
        CsrOffsets::Narrow(first) => Some((
            first.private_copy_with_room(ROOM),
            first.view(1..rows + 1).private_copy_with_room(ROOM),
        )),
        CsrOffsets::Split { first, end } => Some((
            first.private_copy_with_room(ROOM),
            end.private_copy_with_room(ROOM),
        )),
        CsrOffsets::Wide(_) => None,
    }
}
