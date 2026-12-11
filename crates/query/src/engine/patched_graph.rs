//! The search graph of a network patch, made from the graph of the base.
//!
//! Closed edges and banned turns leave their adjacency rows: the later
//! entries of a row move up and the row ends earlier. So every search sees
//! the rows that a fresh build would give, and no search has to test for
//! closed edges. Opened edges, new edges and allowed turns need longer rows:
//! such a row moves behind the others and gets its entry in order there.

use std::sync::Arc;

use anyhow::Result;
use netweevil_core::{Column, CompiledProfileBundle, PrivateCopy, TopologyBundle};

use crate::*;

/// An adjacency with variable row ends, opened for changes.
struct Rows<'a> {
    base_first: &'a Column<u32>,
    /// Row starts, once a row moved or rows were added.
    first: Option<PrivateCopy<u32>>,
    end: PrivateCopy<u32>,
    items: PrivateCopy<u32>,
}

/// Where a row was and where it is after [`Rows::grow`].
struct Grown {
    old: std::ops::Range<usize>,
    /// The old entries and one free place behind them.
    new: std::ops::Range<usize>,
}

impl<'a> Rows<'a> {
    /// Opens the adjacency `(first, end, items)` with `added` more rows, all
    /// empty, and room for `room` more items in rows that move.
    fn new(
        first: &'a Column<u32>,
        end: &Column<u32>,
        items: &Column<u32>,
        added: usize,
        room: usize,
    ) -> Self {
        let mut rows = Self {
            base_first: first,
            first: None,
            end: end.private_copy_with_room(added),
            items: items.private_copy_with_room(room),
        };
        if added > 0 {
            let start = items.len() as u32;
            let mut first = first.private_copy_with_room(added);
            // The value behind the last row becomes the first added one.
            let last = first.len() - 1;
            first[last] = start;
            first.extend_from_slice(&vec![start; added]);
            rows.first = Some(first);
            rows.end.extend_from_slice(&vec![start; added]);
        }
        rows
    }

    fn range(&self, row: usize) -> std::ops::Range<usize> {
        let first = match &self.first {
            Some(first) => first[row],
            None => self.base_first[row],
        };
        first as usize..self.end[row] as usize
    }

    /// Removes `item` from `row`.
    fn remove(&mut self, row: usize, item: u32) {
        let range = self.range(row);
        let Some(position) = range.clone().find(|&index| self.items[index] == item) else {
            return;
        };
        self.items.copy_within(position + 1..range.end, position);
        self.end[row] -= 1;
    }

    /// Gives `row` one free place at its end.
    fn grow(&mut self, row: usize) -> Grown {
        let old = self.range(row);
        let mut start = old.start;
        if old.end != self.items.len() {
            start = self.items.len();
            let entries = self.items[old.clone()].to_vec();
            self.items.extend_from_slice(&entries);
            let base = self.base_first;
            self.first.get_or_insert_with(|| base.private_copy())[row] = start as u32;
        }
        self.items.push(u32::MAX);
        self.end[row] = self.items.len() as u32;
        Grown {
            old,
            new: start..self.items.len(),
        }
    }

    /// Adds `item` to `row`, whose items ascend.
    fn insert(&mut self, row: usize, item: u32) {
        let range = self.range(row);
        if self.items[range].contains(&item) {
            return;
        }
        let new = self.grow(row).new;
        let place = new
            .clone()
            .take(new.len() - 1)
            .find(|&index| self.items[index] > item)
            .unwrap_or(new.end - 1);
        self.items.copy_within(place..new.end - 1, place + 1);
        self.items[place] = item;
    }

    fn freeze(self) -> FrozenRows {
        FrozenRows {
            first: match self.first {
                Some(first) => first.freeze(),
                None => self.base_first.clone(),
            },
            end: self.end.freeze(),
            items: self.items.freeze(),
        }
    }
}

struct FrozenRows {
    first: Column<u32>,
    end: Column<u32>,
    items: Column<u32>,
}

/// `column` with room for `room` values, followed by `values`.
fn extended<T: bytemuck::Pod + Send + Sync>(
    column: &Column<T>,
    room: usize,
    value: T,
    count: usize,
) -> PrivateCopy<T> {
    let mut copy = column.private_copy_with_room(room.max(count));
    copy.extend_from_slice(&vec![value; count]);
    copy
}

impl RoutingGraph {
    /// This graph with the closures, openings, bans and costs of `changes`,
    /// for the changed `topology` and `metrics`, and the bytes that it
    /// copied. It has no hierarchy; the caller attaches one. `None` when the
    /// turn table has no room for a new turn time.
    pub(super) fn patched(
        &self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        changes: &GraphChanges,
    ) -> Option<(Self, usize)> {
        let mode_bit = metrics.mode.access_bit();
        let new_edges = topology.edge_count() - self.edge_costs.len();
        let new_nodes = topology.nodes.len() + 1 - self.first_out.len();
        // Address space for the rows that move: a row holds a few entries,
        // and an opened edge lengthens the rows of its neighbours.
        let opens = changes.opened.len() + changes.allowed.len();
        let room = if opens == 0 { 0 } else { opens * 256 + 4096 };
        let mut edge_costs = extended(&self.edge_costs, 0, f64::INFINITY, new_edges);
        for &edge in &changes.changed {
            edge_costs[edge as usize] =
                static_edge_cost(topology, metrics, edge as usize, mode_bit);
        }
        let mut outgoing = Rows::new(
            &self.first_out,
            &self.row_end,
            &self.edge_order,
            new_nodes,
            room,
        );
        let mut incoming = Rows::new(
            &self.incoming_first_out,
            &self.incoming_end,
            &self.incoming_edge_order,
            new_nodes,
            room,
        );
        for &edge in &changes.closed {
            let routing = topology.routing_edge(edge as usize);
            outgoing.remove(routing.from.0 as usize, edge);
            incoming.remove(routing.to.0 as usize, edge);
        }

        let mut transitions = Transitions {
            forward: Rows::new(
                &self.transition_first_out,
                &self.transition_end,
                &self.transition_edges,
                new_edges,
                room,
            ),
            reverse: Rows::new(
                &self.reverse_transition_first_out,
                &self.reverse_transition_end,
                &self.reverse_transition_edges,
                new_edges,
                room,
            ),
            costs: self.transition_costs.private_copy_with_room(room),
            classes: self
                .turn_seconds
                .as_ref()
                .map(|table| table.classes.private_copy_with_room(room)),
            reverse_forward: self.reverse_transition_forward.private_copy_with_room(room),
        };
        for &edge in &changes.closed {
            let edge = edge as usize;
            while let Some(slot) = transitions.forward.range(edge).next_back() {
                transitions.remove(edge, slot);
            }
            while let Some(reverse) = transitions.reverse.range(edge).next_back() {
                let from = transitions.reverse.items[reverse] as usize;
                let slot = transitions.reverse_forward[reverse] as usize;
                transitions.remove(from, slot);
            }
        }
        for &(from, to) in &changes.banned {
            let from = from as usize;
            while let Some(slot) = transitions
                .forward
                .range(from)
                .find(|&slot| transitions.forward.items[slot] == to)
            {
                transitions.remove(from, slot);
            }
        }

        let forbidden = |from: u32, to: u32| changes.forbidden.binary_search(&(from, to)).is_ok();
        for &edge in &changes.opened {
            let routing = topology.routing_edge(edge as usize);
            outgoing.insert(routing.from.0 as usize, edge);
            incoming.insert(routing.to.0 as usize, edge);
        }
        for &edge in &changes.opened {
            let routing = topology.routing_edge(edge as usize);
            let before = incoming.items[incoming.range(routing.from.0 as usize)].to_vec();
            let after = outgoing.items[outgoing.range(routing.to.0 as usize)].to_vec();
            for (from, to) in before
                .into_iter()
                .map(|from| (from, edge))
                .chain(after.into_iter().map(|to| (edge, to)))
            {
                if !forbidden(from, to) {
                    transitions.insert(from as usize, to);
                }
            }
        }
        for &(from, to) in &changes.allowed {
            let open = |edge: u32| edge_costs[edge as usize].is_finite();
            let meet =
                topology.routing_edge(from as usize).to == topology.routing_edge(to as usize).from;
            if open(from) && open(to) && meet {
                transitions.insert(from as usize, to);
            }
        }

        let mut turn_values = self
            .turn_seconds
            .as_ref()
            .map(|table| table.values.clone())
            .unwrap_or_default();
        let weight = metrics.turn_costs.cost_time_weight;
        let mut recost = |transitions: &mut Transitions<'_>, from: usize, slot: usize| {
            let next = transitions.forward.items[slot] as usize;
            let seconds = turn_penalty_seconds(topology, metrics, from, next);
            transitions.costs[slot] = edge_costs[next]
                + (seconds * weight + transition_access_cost(topology, metrics, from, next));
            if let Some(classes) = &mut transitions.classes {
                classes[slot] = turn_class_of(&mut turn_values, seconds)?;
            }
            Some(())
        };
        for &edge in &changes.changed {
            let edge = edge as usize;
            for slot in transitions.forward.range(edge) {
                recost(&mut transitions, edge, slot)?;
            }
            for reverse in transitions.reverse.range(edge) {
                let from = transitions.reverse.items[reverse] as usize;
                let slot = transitions.reverse_forward[reverse] as usize;
                recost(&mut transitions, from, slot)?;
            }
        }
        for &(from, to) in &changes.allowed {
            let slot = transitions
                .forward
                .range(from as usize)
                .find(|&slot| transitions.forward.items[slot] == to);
            if let Some(slot) = slot {
                recost(&mut transitions, from as usize, slot)?;
            }
        }

        // Mapped arrays cost the pages that were written, at most a few for
        // each change; arrays on the heap were copied.
        let pages = (changes.changed.len() * 24 + (changes.banned.len() + opens) * 8) * 4096;
        let copied = |mapped: bool, bytes: usize| if mapped { pages.min(bytes) } else { bytes };
        let private_bytes = copied(edge_costs.is_mapped(), edge_costs.len() * 8)
            + copied(
                transitions.costs.is_mapped(),
                transitions.costs.len() * 8 + transitions.forward.items.len() * 13,
            );
        let edge_spatial_index = changes.spatial_index(&self.edge_spatial_index, topology);
        let Transitions {
            forward,
            reverse,
            costs,
            classes,
            reverse_forward,
        } = transitions;
        let (outgoing, incoming) = (outgoing.freeze(), incoming.freeze());
        let (forward, reverse) = (forward.freeze(), reverse.freeze());
        let graph = Self {
            edge_spatial_index,
            first_out: outgoing.first,
            row_end: outgoing.end,
            edge_order: outgoing.items,
            incoming_first_out: incoming.first,
            incoming_end: incoming.end,
            incoming_edge_order: incoming.items,
            edge_costs: edge_costs.freeze(),
            transition_first_out: forward.first,
            transition_end: forward.end,
            transition_edges: forward.items,
            transition_costs: costs.freeze(),
            reverse_transition_first_out: reverse.first,
            reverse_transition_end: reverse.end,
            full_rows: false,
            reverse_transition_edges: reverse.items,
            reverse_transition_forward: reverse_forward.freeze(),
            turn_seconds: classes.map(|classes| {
                Arc::new(TransitionTurnSeconds {
                    values: turn_values,
                    classes: classes.freeze(),
                })
            }),
            acceleration: None,
            ..self.clone()
        };
        Some((graph, private_bytes))
    }

    /// Like [`Self::patched`] with arrays built for the changed network, for
    /// patches that open edges or turns.
    pub(super) fn rebuilt_for_patch(
        &self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        changes: &GraphChanges,
    ) -> Result<(Self, usize)> {
        let restrictions = StaticRestrictions::collect(
            topology,
            metrics.mode.access_bit(),
            RoutingGraphBuildOptions::default(),
        );
        let arrays = build_search_arrays(topology, metrics, false, restrictions.pairs)?;
        let private_bytes =
            arrays.edge_costs.values.len() * 24 + arrays.transition_edges.values.len() * 21;
        let first_out = arrays.first_out.values.into_shared();
        let incoming_first_out = arrays.incoming_first_out.values.into_shared();
        let transition_first_out = arrays.transition_first_out.values.into_shared();
        let reverse_transition_first_out = arrays.reverse_transition_first_out.values.into_shared();
        let classes = arrays.turn_second_classes.values.into_shared();
        let graph = Self {
            edge_spatial_index: changes.spatial_index(&self.edge_spatial_index, topology),
            row_end: row_ends(&first_out),
            first_out,
            edge_order: arrays.edge_order.values.into_shared(),
            incoming_end: row_ends(&incoming_first_out),
            incoming_first_out,
            incoming_edge_order: arrays.incoming_edge_order.values.into_shared(),
            edge_costs: arrays.edge_costs.values.into_shared(),
            transition_end: row_ends(&transition_first_out),
            transition_first_out,
            turn_seconds: (classes.len() == arrays.transition_edges.values.len()).then(|| {
                Arc::new(TransitionTurnSeconds {
                    values: arrays.turn_second_values,
                    classes,
                })
            }),
            transition_edges: arrays.transition_edges.values.into_shared(),
            transition_costs: arrays.transition_costs.values.into_shared(),
            reverse_transition_end: row_ends(&reverse_transition_first_out),
            full_rows: true,
            reverse_transition_first_out,
            reverse_transition_edges: arrays.reverse_transition_edges.values.into_shared(),
            reverse_transition_forward: arrays.reverse_transition_forward.values.into_shared(),
            acceleration: None,
            ..self.clone()
        };
        Ok((graph, private_bytes))
    }

    pub(super) fn set_restriction_sequences(&mut self, sequences: &[Vec<usize>]) {
        let reversed = sequences
            .iter()
            .map(|sequence| sequence.iter().rev().copied().collect::<Vec<_>>())
            .collect::<Vec<_>>();
        self.automaton = Arc::new(RestrictionAutomaton::build(sequences));
        self.reverse_automaton = Arc::new(RestrictionAutomaton::build(&reversed));
    }
}

/// Forward and reverse transitions, kept consistent while some leave and
/// others join.
struct Transitions<'a> {
    forward: Rows<'a>,
    reverse: Rows<'a>,
    costs: PrivateCopy<f64>,
    classes: Option<PrivateCopy<u8>>,
    /// Forward slot of each reverse slot.
    reverse_forward: PrivateCopy<u32>,
}

impl Transitions<'_> {
    /// The reverse slot of the forward transition at `slot`.
    fn reverse_slot(&self, slot: usize) -> usize {
        self.reverse
            .range(self.forward.items[slot] as usize)
            .find(|&reverse| self.reverse_forward[reverse] as usize == slot)
            .expect("every transition has a reverse entry")
    }

    /// Removes the transition at `slot` of the row of `from`.
    fn remove(&mut self, from: usize, slot: usize) {
        let next = self.forward.items[slot] as usize;
        let reverse = self.reverse_slot(slot);
        let reverse_end = self.reverse.range(next).end;
        self.reverse
            .items
            .copy_within(reverse + 1..reverse_end, reverse);
        self.reverse_forward
            .copy_within(reverse + 1..reverse_end, reverse);
        self.reverse.end[next] -= 1;

        let end = self.forward.range(from).end;
        for later in slot + 1..end {
            let reverse = self.reverse_slot(later);
            self.reverse_forward[reverse] = later as u32 - 1;
        }
        self.forward.items.copy_within(slot + 1..end, slot);
        self.costs.copy_within(slot + 1..end, slot);
        if let Some(classes) = &mut self.classes {
            classes.copy_within(slot + 1..end, slot);
        }
        self.forward.end[from] -= 1;
    }

    /// Adds the transition from `from` to `next`, with a cost and class that
    /// the caller sets, unless there is one.
    fn insert(&mut self, from: usize, next: u32) {
        let row = self.forward.range(from);
        if self.forward.items[row].contains(&next) {
            return;
        }
        // The forward row gets a place at its end, and moves if it must.
        // Its transitions are found through their old slots, which still
        // hold their edges.
        let old = self.forward.range(from);
        let reverse = old
            .clone()
            .map(|slot| self.reverse_slot(slot))
            .collect::<Vec<_>>();
        let grown = self.forward.grow(from);
        if grown.old.start != grown.new.start {
            let costs = self.costs[grown.old.clone()].to_vec();
            self.costs.extend_from_slice(&costs);
            if let Some(classes) = &mut self.classes {
                let row = classes[grown.old.clone()].to_vec();
                classes.extend_from_slice(&row);
            }
        }
        self.costs.push(f64::INFINITY);
        if let Some(classes) = &mut self.classes {
            classes.push(0);
        }
        let (start, last) = (grown.new.start, grown.new.end - 1);
        let place = (start..last)
            .find(|&slot| self.forward.items[slot] > next)
            .unwrap_or(last);
        for (offset, &reverse) in reverse.iter().enumerate() {
            let slot = start + offset;
            self.reverse_forward[reverse] = (slot + usize::from(slot >= place)) as u32;
        }
        self.forward.items.copy_within(place..last, place + 1);
        self.costs.copy_within(place..last, place + 1);
        if let Some(classes) = &mut self.classes {
            classes.copy_within(place..last, place + 1);
        }
        self.forward.items[place] = next;

        let grown = self.reverse.grow(next as usize);
        if grown.old.start != grown.new.start {
            let row = self.reverse_forward[grown.old.clone()].to_vec();
            self.reverse_forward.extend_from_slice(&row);
        }
        self.reverse_forward.push(0);
        let (start, last) = (grown.new.start, grown.new.end - 1);
        let slot = (start..last)
            .find(|&slot| self.reverse.items[slot] > from as u32)
            .unwrap_or(last);
        self.reverse.items.copy_within(slot..last, slot + 1);
        self.reverse_forward.copy_within(slot..last, slot + 1);
        self.reverse.items[slot] = from as u32;
        self.reverse_forward[slot] = place as u32;
    }
}
