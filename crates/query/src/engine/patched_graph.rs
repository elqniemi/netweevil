//! The search graph of a network patch, made from the graph of the base.
//!
//! Closed edges and banned turns leave their adjacency rows: the later
//! entries of a row move up and the row ends earlier. So every search sees
//! the rows that a fresh build would give, and no search has to test for
//! closed edges. Opened edges and allowed turns need longer rows; then the
//! arrays are built again.

use std::sync::Arc;

use anyhow::Result;
use netweevil_core::{Column, CompiledProfileBundle, PrivateCopy, TopologyBundle};

use crate::*;

/// An adjacency with variable row ends, opened for changes.
struct Rows<'a> {
    first: &'a Column<u32>,
    end: PrivateCopy<u32>,
    items: PrivateCopy<u32>,
}

impl<'a> Rows<'a> {
    fn new(first: &'a Column<u32>, end: &Column<u32>, items: &Column<u32>) -> Self {
        Self {
            first,
            end: end.private_copy(),
            items: items.private_copy(),
        }
    }

    fn range(&self, row: usize) -> std::ops::Range<usize> {
        self.first[row] as usize..self.end[row] as usize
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
}

impl RoutingGraph {
    /// This graph with the closures, bans and costs of `changes`, for the
    /// changed `topology` and `metrics`, and the bytes that it copied. It
    /// has no hierarchy; the caller attaches one. `None` when the turn table
    /// has no room for a new turn time.
    pub(super) fn patched(
        &self,
        topology: &TopologyBundle,
        metrics: &CompiledProfileBundle,
        changes: &GraphChanges,
    ) -> Option<(Self, usize)> {
        let mode_bit = metrics.mode.access_bit();
        let mut edge_costs = self.edge_costs.private_copy();
        for &edge in &changes.changed {
            edge_costs[edge as usize] =
                static_edge_cost(topology, metrics, edge as usize, mode_bit);
        }
        let mut outgoing = Rows::new(&self.first_out, &self.row_end, &self.edge_order);
        let mut incoming = Rows::new(
            &self.incoming_first_out,
            &self.incoming_end,
            &self.incoming_edge_order,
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
            ),
            reverse: Rows::new(
                &self.reverse_transition_first_out,
                &self.reverse_transition_end,
                &self.reverse_transition_edges,
            ),
            costs: self.transition_costs.private_copy(),
            classes: self
                .turn_seconds
                .as_ref()
                .map(|table| table.classes.private_copy()),
            reverse_forward: self.reverse_transition_forward.private_copy(),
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

        // Mapped arrays cost the pages that were written, at most a few for
        // each change; arrays on the heap were copied.
        let pages = (changes.changed.len() * 24 + changes.banned.len() * 8) * 4096;
        let copied = |mapped: bool, bytes: usize| if mapped { pages.min(bytes) } else { bytes };
        let private_bytes = copied(edge_costs.is_mapped(), edge_costs.len() * 8)
            + copied(
                transitions.costs.is_mapped(),
                transitions.costs.len() * 8 + transitions.forward.items.len() * 13,
            );
        let edge_spatial_index = if changes.closed.is_empty() {
            self.edge_spatial_index.clone()
        } else {
            Arc::new(
                self.edge_spatial_index
                    .patched(topology, changes.closed.clone(), Vec::new()),
            )
        };
        let Transitions {
            forward,
            reverse,
            costs,
            classes,
            reverse_forward,
        } = transitions;
        let graph = Self {
            edge_spatial_index,
            row_end: outgoing.end.freeze(),
            edge_order: outgoing.items.freeze(),
            incoming_end: incoming.end.freeze(),
            incoming_edge_order: incoming.items.freeze(),
            edge_costs: edge_costs.freeze(),
            transition_end: forward.end.freeze(),
            transition_edges: forward.items.freeze(),
            transition_costs: costs.freeze(),
            reverse_transition_end: reverse.end.freeze(),
            reverse_transition_edges: reverse.items.freeze(),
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
            edge_spatial_index: Arc::new(self.edge_spatial_index.patched(
                topology,
                changes.closed.clone(),
                changes.opened.clone(),
            )),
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

/// Forward and reverse transitions, kept consistent while some leave.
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
}
