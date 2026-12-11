//! The search arrays of one compiled profile, in the form the routing
//! engine reads them. `profile compile` builds them once and stores them
//! with the profile's metrics, and an engine borrows them from the mapped
//! bundle.

use crate::{Column, CompiledEdgeMetric, CompiledTurnCostConfig, TravelMode};

/// One node of the edge snapping tree: a bounding box over edges.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
#[repr(C)]
pub struct EdgeTreeNode {
    /// Longitude minimum, latitude minimum, longitude maximum, latitude
    /// maximum.
    pub bounds: [f64; 4],
    /// Metres per degree of longitude at the box's highest latitude.
    pub longitude_scale: f64,
    /// A branch has `count == 0` and `first` is its left child; its right
    /// child follows immediately. A leaf refers to a range of the tree's
    /// edge ids.
    pub first: u32,
    pub count: u32,
}

// SAFETY: every field is a number, for which all-zero bytes are valid.
unsafe impl bytemuck::Zeroable for EdgeTreeNode {}
// SAFETY: `repr(C)` number fields of 32, 8, 4 and 4 bytes leave no padding,
// and every bit pattern is a valid value.
unsafe impl bytemuck::Pod for EdgeTreeNode {}

/// A column with a fingerprint of its contents, if one is known. Engines
/// use the fingerprint to find equal arrays of other profiles without
/// reading them.
#[derive(Debug, Clone, Default)]
pub struct KeyedColumn<T: bytemuck::Pod> {
    pub values: Column<T>,
    pub key: Option<u128>,
}

impl<T: bytemuck::Pod + Send + Sync> From<Vec<T>> for KeyedColumn<T> {
    fn from(values: Vec<T>) -> Self {
        Self {
            values: Column::share(values),
            key: None,
        }
    }
}

/// The arrays of the static search graph of one profile on one topology.
/// Edges the profile cannot traverse have an infinite cost and appear in
/// none of the adjacency lists.
#[derive(Debug, Clone, Default)]
pub struct RoutingGraphArrays {
    /// Traversable edges by tail node (CSR offsets over `edge_order`).
    pub first_out: KeyedColumn<u32>,
    pub edge_order: KeyedColumn<u32>,
    /// Traversable edges by head node.
    pub incoming_first_out: KeyedColumn<u32>,
    pub incoming_edge_order: KeyedColumn<u32>,
    /// Generalized cost of each edge, infinite when it is not traversable.
    pub edge_costs: KeyedColumn<f64>,
    /// Allowed edge-to-edge transitions by the edge they leave, and their
    /// costs: the turn plus the edge they enter.
    pub transition_first_out: KeyedColumn<u32>,
    pub transition_edges: KeyedColumn<u32>,
    pub transition_costs: KeyedColumn<f64>,
    /// The transitions by the edge they enter: the edge they leave and
    /// their position in `transition_edges`.
    pub reverse_transition_first_out: KeyedColumn<u32>,
    pub reverse_transition_edges: KeyedColumn<u32>,
    pub reverse_transition_forward: KeyedColumn<u32>,
    /// Edge snapping tree over the traversable edges.
    pub tree_nodes: KeyedColumn<EdgeTreeNode>,
    pub tree_edges: KeyedColumn<u32>,
    /// The distinct turn times in seconds, and for each transition its
    /// index among them. Both are empty when there are more than 256.
    pub turn_second_values: Vec<f64>,
    pub turn_second_classes: KeyedColumn<u8>,
}

impl RoutingGraphArrays {
    /// Checks the array lengths and the ends of the offset arrays against a
    /// topology, without reading the arrays.
    pub fn validate(&self, node_count: usize, edge_count: usize) -> Result<(), String> {
        let offsets = |name: &str, first: &KeyedColumn<u32>, rows: usize, items: usize| {
            let first = &first.values;
            if first.len() != rows + 1
                || first.first() != Some(&0)
                || first.last().map(|last| *last as usize) != Some(items)
            {
                return Err(format!(
                    "routing graph {name} offsets do not fit their rows"
                ));
            }
            Ok(())
        };
        let transitions = self.transition_edges.values.len();
        offsets(
            "outgoing edge",
            &self.first_out,
            node_count,
            self.edge_order.values.len(),
        )?;
        offsets(
            "incoming edge",
            &self.incoming_first_out,
            node_count,
            self.incoming_edge_order.values.len(),
        )?;
        offsets(
            "transition",
            &self.transition_first_out,
            edge_count,
            transitions,
        )?;
        offsets(
            "reverse transition",
            &self.reverse_transition_first_out,
            edge_count,
            transitions,
        )?;
        let classes = self.turn_second_classes.values.len();
        if self.edge_costs.values.len() != edge_count
            || self.transition_costs.values.len() != transitions
            || self.reverse_transition_edges.values.len() != transitions
            || self.reverse_transition_forward.values.len() != transitions
            || self.tree_edges.values.len() != self.edge_order.values.len()
            || self.tree_nodes.values.is_empty() != self.tree_edges.values.is_empty()
            || (classes != transitions && classes + self.turn_second_values.len() != 0)
        {
            return Err("routing graph arrays differ in length".to_string());
        }
        Ok(())
    }
}

/// [`RoutingGraphArrays`] with what they were computed from, so that they
/// are never used for metrics that were changed afterwards.
#[derive(Debug, Clone)]
pub struct CompiledRoutingGraph {
    arrays: RoutingGraphArrays,
    mode: TravelMode,
    turn_costs: CompiledTurnCostConfig,
    /// The edge metrics the arrays belong to. Holding them keeps their
    /// memory from being reused, so the same address means the same values.
    edge_metrics: Column<CompiledEdgeMetric>,
}

impl CompiledRoutingGraph {
    pub(crate) fn new(
        arrays: RoutingGraphArrays,
        mode: TravelMode,
        turn_costs: CompiledTurnCostConfig,
        edge_metrics: Column<CompiledEdgeMetric>,
    ) -> Self {
        debug_assert!(edge_metrics.is_shared());
        Self {
            arrays,
            mode,
            turn_costs,
            edge_metrics,
        }
    }

    pub fn arrays(&self) -> &RoutingGraphArrays {
        &self.arrays
    }

    pub(crate) fn belongs_to(
        &self,
        mode: TravelMode,
        turn_costs: &CompiledTurnCostConfig,
        edge_metrics: &Column<CompiledEdgeMetric>,
    ) -> bool {
        self.mode == mode
            && self.turn_costs.bits() == turn_costs.bits()
            && self.edge_metrics.same_values_in_memory(edge_metrics)
    }
}
