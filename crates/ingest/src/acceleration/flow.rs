//! Minimum vertex cuts for inertial-flow separators.

use anyhow::Result;

use super::dissection::{Cell, CutBound, Projection, ROLE_INNER, ROLE_SINK, ROLE_SOURCE, Split};
use crate::topology::checked_u32;

// Rows are short, so positions within a row are stored in one byte. Rows
// longer than that fall back to searching, or to their own order.

/// Vertex-capacity flow network of one cell, shared by all projection
/// directions and read straight from the cell adjacency.
///
/// Every cell node is split into an entry flow node `2 * local` and an exit
/// flow node `2 * local + 1` joined by an internal unit arc, so every finite
/// minimum cut is a vertex separator. Every cell arc `v -> w` runs from the
/// exit of `v` to the entry of `w` with infinite capacity. Each of these
/// arcs and its residual reverse form one link: cell arc `k` is link `k`, and
/// the internal arc of node `v` is link `heads.len() + v`.
pub(super) struct FlowGraph<'a> {
    cell: &'a Cell,
    /// Position of the opposite cell arc `w -> v` in the row of `w`, for
    /// every cell arc `v -> w`; [`FAR_POSITION`] when it does not fit.
    back: Vec<u8>,
}

/// Marks positions from which on a row is searched instead.
const FAR_POSITION: u8 = u8::MAX;

fn entry(node: usize) -> usize {
    2 * node
}

fn exit(node: usize) -> usize {
    2 * node + 1
}

fn is_exit(flow_node: usize) -> bool {
    flow_node % 2 == 1
}

impl<'a> FlowGraph<'a> {
    pub(super) fn new(cell: &'a Cell) -> Result<Self> {
        checked_u32(cell.heads.len() + cell.len(), "flow network links")?;
        // Rows are sorted and the adjacency is symmetric, so the lower
        // neighbours of `w` are met in ascending order while scanning the
        // nodes in ascending order.
        let mut back = vec![0_u8; cell.heads.len()];
        let position_of = |arc: usize, row: usize| {
            u8::try_from(arc - cell.first_out[row] as usize).unwrap_or(FAR_POSITION)
        };
        let mut cursor = cell.first_out[..cell.len()].to_vec();
        for node in 0..cell.len() {
            for arc in cell.first_out[node] as usize..cell.first_out[node + 1] as usize {
                let neighbour = cell.heads[arc] as usize;
                if neighbour > node {
                    let opposite = cursor[neighbour] as usize;
                    cursor[neighbour] += 1;
                    debug_assert_eq!(cell.heads[opposite] as usize, node);
                    back[arc] = position_of(opposite, neighbour);
                    back[opposite] = position_of(arc, node);
                }
            }
        }
        Ok(Self { cell, back })
    }

    /// Index of the opposite arc `head -> node` of the cell arc `arc`, which
    /// is `node -> head`.
    fn opposite(&self, arc: usize, node: usize, head: usize) -> usize {
        let first = self.cell.first_out[head] as usize;
        match self.back[arc] {
            FAR_POSITION => {
                first
                    + self
                        .cell
                        .neighbours(head)
                        .binary_search(&(node as u32))
                        .expect("cell adjacency is symmetric")
            }
            position => first + usize::from(position),
        }
    }

    fn internal_link(&self, node: usize) -> u32 {
        (self.cell.heads.len() + node) as u32
    }
}

impl FlowGraph<'_> {
    fn link_count(&self, flow_node: usize) -> usize {
        let node = flow_node / 2;
        (self.cell.first_out[node + 1] - self.cell.first_out[node]) as usize + 1
    }

    /// The `index`-th flow node adjacent to `flow_node` and the link to it:
    /// first the other half of the same cell node, then one per cell arc.
    fn link_at(&self, flow_node: usize, index: usize) -> (usize, u32) {
        let node = flow_node / 2;
        if index == 0 {
            return (flow_node ^ 1, self.internal_link(node));
        }
        let arc = self.cell.first_out[node] as usize + index - 1;
        let neighbour = self.cell.heads[arc] as usize;
        if is_exit(flow_node) {
            (entry(neighbour), arc as u32)
        } else {
            (exit(neighbour), self.opposite(arc, node, neighbour) as u32)
        }
    }
}

/// Residual state of one direction's max flow over a shared [`FlowGraph`].
///
/// The flow nodes of source and sink cell nodes act as one contracted
/// terminal each. Every arc carries at most one unit: an internal arc
/// because of its capacity, a cell arc because its tail exit or its head
/// entry passes at most one unit on.
struct FlowState<'a> {
    graph: &'a FlowGraph<'a>,
    role: &'a [u8],
    /// Flow through the internal arc of every cell node.
    through: BitSet,
    /// Flow on every cell arc.
    flow: BitSet,
}

impl<'a> FlowState<'a> {
    /// Returns `None` when a source node touches a sink node, in which case
    /// no vertex separator exists for this assignment.
    fn new(graph: &'a FlowGraph<'a>, role: &'a [u8]) -> Option<Self> {
        let cell = graph.cell;
        for node in 0..cell.len() {
            if role[node] == ROLE_SOURCE
                && cell
                    .neighbours(node)
                    .iter()
                    .any(|&neighbour| role[neighbour as usize] == ROLE_SINK)
            {
                return None;
            }
        }
        Some(Self {
            graph,
            role,
            through: BitSet::new(cell.len()),
            flow: BitSet::new(cell.heads.len()),
        })
    }

    /// Whether `link` has residual capacity leaving `from`.
    fn residual(&self, link: u32, from: usize) -> bool {
        let link = link as usize;
        let cell_arcs = self.graph.cell.heads.len();
        if link >= cell_arcs {
            // Entry to exit while unused, exit to entry while used.
            self.through.contains(link - cell_arcs) == is_exit(from)
        } else {
            // Exit to entry is unbounded; entry to exit undoes flow.
            is_exit(from) || self.flow.contains(link)
        }
    }

    /// Pushes one unit over `link` leaving `from`.
    fn push(&mut self, link: u32, from: usize) {
        debug_assert!(self.residual(link, from), "augmenting arcs keep capacity");
        let link = link as usize;
        let cell_arcs = self.graph.cell.heads.len();
        if link >= cell_arcs {
            self.through.set(link - cell_arcs, !is_exit(from));
        } else {
            debug_assert!(
                self.flow.contains(link) != is_exit(from),
                "cell arcs carry at most one unit"
            );
            self.flow.set(link, is_exit(from));
        }
    }
}

/// One flow node on the depth-first search stack, the link the search took
/// to reach it and the position of its next untried link in
/// [`NeighbourOrder`].
struct Frame {
    flow_node: u32,
    link: u32,
    next: u32,
}

/// A set of small integers as one bit each.
pub(super) struct BitSet {
    words: Vec<u64>,
}

impl BitSet {
    fn new(len: usize) -> Self {
        Self {
            words: vec![0; len.div_ceil(64)],
        }
    }

    fn clear(&mut self) {
        self.words.fill(0);
    }

    fn contains(&self, index: usize) -> bool {
        self.words[index / 64] & (1 << (index % 64)) != 0
    }

    fn set(&mut self, index: usize, present: bool) {
        let word = &mut self.words[index / 64];
        let bit = 1 << (index % 64);
        *word = if present { *word | bit } else { *word & !bit };
    }

    /// Adds `index` and returns whether it was absent.
    fn insert(&mut self, index: usize) -> bool {
        let word = &mut self.words[index / 64];
        let bit = 1 << (index % 64);
        let absent = *word & bit == 0;
        *word |= bit;
        absent
    }
}

/// The cell arcs of every row sorted by the neighbour's projection,
/// farthest first, as positions within the row. Rows too long for 8-bit
/// positions keep their own order; the order only steers the search, the
/// cut it finds is the same.
struct NeighbourOrder {
    position: Vec<u8>,
}

impl NeighbourOrder {
    fn new(cell: &Cell, projection: Projection<'_>) -> Self {
        let mut position = vec![0_u8; cell.heads.len()];
        for node in 0..cell.len() {
            let row = cell.neighbours(node);
            let Ok(degree) = u8::try_from(row.len()) else {
                continue;
            };
            let slots =
                &mut position[cell.first_out[node] as usize..cell.first_out[node + 1] as usize];
            for (slot, index) in slots.iter_mut().zip(0..degree) {
                *slot = index;
            }
            slots.sort_by(|&left, &right| {
                projection
                    .at(row[right as usize] as usize)
                    .total_cmp(&projection.at(row[left as usize] as usize))
            });
        }
        Self { position }
    }

    /// The link index [`FlowGraph::link_at`] takes for the `rank`-th link to
    /// try from `flow_node`: the internal link first, then the cell arcs.
    fn link_index(&self, cell: &Cell, flow_node: usize, rank: usize) -> usize {
        if rank == 0 {
            return 0;
        }
        let node = flow_node / 2;
        let degree = (cell.first_out[node + 1] - cell.first_out[node]) as usize;
        if degree > usize::from(u8::MAX) {
            return rank;
        }
        usize::from(self.position[cell.first_out[node] as usize + rank - 1]) + 1
    }
}

/// Computes a maximum flow from the source set to the sink set and returns,
/// per flow node, whether the source set reaches it in the final residual
/// network: the source side of the minimum cut closest to the source, which
/// every maximum flow leaves the same.
///
/// Augmenting paths come from depth-first searches that try the neighbours
/// farthest along `projection` (towards the sink) first. Within a phase,
/// visited flow nodes stay visited, so one sweep finds many paths; the first
/// phase that finds none has visited exactly the residual reach.
///
/// Returns `None` once `bound` rejects the flow pushed so far: the minimum
/// cut is at least that flow, so it can no longer win.
fn max_flow(
    state: &mut FlowState<'_>,
    projection: Projection<'_>,
    bound: CutBound<'_>,
) -> Option<BitSet> {
    if !bound.admits(0) {
        return None;
    }
    let graph = state.graph;
    let cell = graph.cell;
    let role = state.role;
    // Source exits that touch inner nodes, nearest to the sink first.
    let mut sources = (0..cell.len())
        .filter(|&node| {
            role[node] == ROLE_SOURCE
                && cell
                    .neighbours(node)
                    .iter()
                    .any(|&neighbour| role[neighbour as usize] == ROLE_INNER)
        })
        .map(exit)
        .collect::<Vec<_>>();
    sources.sort_by(|&left, &right| projection.at(right / 2).total_cmp(&projection.at(left / 2)));
    let order = NeighbourOrder::new(cell, projection);

    let mut visited = BitSet::new(2 * cell.len());
    let mut stack = Vec::<Frame>::new();
    let mut flow = 0_u32;
    loop {
        visited.clear();
        let phase_flow = flow;
        for &source in &sources {
            stack.clear();
            stack.push(Frame {
                flow_node: source as u32,
                link: 0,
                next: 0,
            });
            while let Some(top) = stack.last_mut() {
                let flow_node = top.flow_node as usize;
                if top.next as usize == graph.link_count(flow_node) {
                    stack.pop();
                    continue;
                }
                let (neighbour, link) = graph.link_at(
                    flow_node,
                    order.link_index(cell, flow_node, top.next as usize),
                );
                top.next += 1;
                if !state.residual(link, flow_node) {
                    continue;
                }
                match role[neighbour / 2] {
                    ROLE_SOURCE => continue,
                    ROLE_SINK => {
                        state.push(link, flow_node);
                        for frame in 1..stack.len() {
                            state.push(stack[frame].link, stack[frame - 1].flow_node as usize);
                        }
                        flow += 1;
                        if !bound.admits(flow) {
                            return None;
                        }
                        // Resume below the first arc the push saturated.
                        let saturated = (1..stack.len()).find(|&frame| {
                            !state.residual(stack[frame].link, stack[frame - 1].flow_node as usize)
                        });
                        if let Some(frame) = saturated {
                            stack.truncate(frame);
                        }
                        continue;
                    }
                    _ => {}
                }
                if !visited.insert(neighbour) {
                    continue;
                }
                stack.push(Frame {
                    flow_node: neighbour as u32,
                    link,
                    next: 0,
                });
            }
        }
        if flow == phase_flow {
            return Some(visited);
        }
    }
}

/// A minimum vertex cut of a cell for one source/sink assignment.
pub(super) struct Cut {
    role: Vec<u8>,
    /// Flow nodes on the source side.
    in_source: BitSet,
    /// Number of cell nodes in the separator.
    pub(super) size: u32,
}

impl Cut {
    fn in_separator(&self, node: usize) -> bool {
        self.role[node] == ROLE_INNER
            && self.in_source.contains(entry(node))
            && !self.in_source.contains(exit(node))
    }

    /// The two sides and the separator as lists of cell nodes.
    pub(super) fn into_split(self) -> Split {
        let mut split = Split {
            side_a: Vec::new(),
            side_b: Vec::new(),
            separator: Vec::with_capacity(self.size as usize),
        };
        for (node, &role) in self.role.iter().enumerate() {
            let part = if self.in_separator(node) {
                &mut split.separator
            } else if role == ROLE_SOURCE
                || role == ROLE_INNER && self.in_source.contains(exit(node))
            {
                &mut split.side_a
            } else {
                &mut split.side_b
            };
            part.push(node as u32);
        }
        split
    }
}

/// Cuts a cell along one source/sink assignment with a minimum vertex cut.
pub(super) fn flow_cut(
    graph: &FlowGraph<'_>,
    role: Vec<u8>,
    projection: Projection<'_>,
    bound: CutBound<'_>,
) -> Option<Cut> {
    let mut state = FlowState::new(graph, &role)?;
    let in_source = max_flow(&mut state, projection, bound)?;
    drop(state);
    let mut cut = Cut {
        role,
        in_source,
        size: 0,
    };
    cut.size = (0..cut.role.len())
        .filter(|&node| cut.in_separator(node))
        .count() as u32;
    Some(cut)
}
