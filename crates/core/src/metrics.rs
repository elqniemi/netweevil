use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

use crate::{
    CacheBundleId, Column, CompiledRoutingGraph, RoutingGraphArrays, TemporalRuleSet, TravelMode,
    VehicleParams,
};

/// Schema version of [`CompiledProfileBundle`]. Readers accept this value
/// only, so bumping it also makes cached bundles recompile; bump it when
/// compilation semantics change.
pub const COMPILED_PROFILE_BUNDLE_SCHEMA_VERSION: u32 = 14;

/// Schema version of [`CompiledAcceleration`] customization data.
pub const COMPILED_ACCELERATION_SCHEMA_VERSION: u32 = 6;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default)]
pub struct CompiledTurnCostConfig {
    pub left_penalty_s: f64,
    pub right_penalty_s: f64,
    pub uturn_penalty_s: f64,
    pub traffic_signal_penalty_s: f64,
    pub roundabout_entry_penalty_s: f64,
    pub cost_time_weight: f64,
    /// Generalized-cost penalty for entering an edge whose access is
    /// destination-only for the profile's mode from one that is not.
    pub destination_only_penalty_s: f64,
}

impl CompiledTurnCostConfig {
    /// The values as bits, for exact comparison.
    pub(crate) fn bits(&self) -> [u64; 7] {
        [
            self.left_penalty_s,
            self.right_penalty_s,
            self.uturn_penalty_s,
            self.traffic_signal_penalty_s,
            self.roundabout_entry_penalty_s,
            self.cost_time_weight,
            self.destination_only_penalty_s,
        ]
        .map(f64::to_bits)
    }
}

/// Metrics of one edge, at the edge's index in
/// [`CompiledProfileBundle::edge_metrics`]: travel time in seconds and
/// generalized cost, with `NaN` marking an absent value. Both keep full
/// `f64` precision because searches, reports and CCH customization sum
/// them exactly.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[repr(C)]
pub struct CompiledEdgeMetric {
    travel_time_s: f64,
    generalized_cost: f64,
}

// SAFETY: both fields are `f64`, for which all-zero bytes are valid.
unsafe impl bytemuck::Zeroable for CompiledEdgeMetric {}
// SAFETY: two `repr(C)` `f64` fields leave no padding, and every bit
// pattern is a valid value.
unsafe impl bytemuck::Pod for CompiledEdgeMetric {}

impl Default for CompiledEdgeMetric {
    fn default() -> Self {
        Self::ABSENT
    }
}

impl CompiledEdgeMetric {
    /// An edge without travel time or cost.
    pub const ABSENT: Self = Self {
        travel_time_s: f64::NAN,
        generalized_cost: f64::NAN,
    };

    /// A `NaN` value reads back as absent.
    pub fn new(travel_time_s: Option<f64>, generalized_cost: Option<f64>) -> Self {
        Self {
            travel_time_s: travel_time_s.unwrap_or(f64::NAN),
            generalized_cost: generalized_cost.unwrap_or(f64::NAN),
        }
    }

    pub fn travel_time_s(&self) -> Option<f64> {
        (!self.travel_time_s.is_nan()).then_some(self.travel_time_s)
    }

    pub fn generalized_cost(&self) -> Option<f64> {
        (!self.generalized_cost.is_nan()).then_some(self.generalized_cost)
    }

    pub fn set_travel_time_s(&mut self, travel_time_s: Option<f64>) {
        self.travel_time_s = travel_time_s.unwrap_or(f64::NAN);
    }

    pub fn set_generalized_cost(&mut self, generalized_cost: Option<f64>) {
        self.generalized_cost = generalized_cost.unwrap_or(f64::NAN);
    }
}

/// One named, edge-aligned accounting column emitted by profile
/// compilation. Values are stored separately from the scalar objective so a
/// shortest path can report its complete cost vector without changing the
/// fast static search representation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledCostComponent {
    pub name: String,
    /// Contribution of this component to generalized cost.
    pub weight: f64,
    /// Per-edge values aligned with [`CompiledProfileBundle::edge_metrics`].
    pub edge_values: Column<f32>,
    /// Components based on `travel_time` scale with a temporal speed factor
    /// (but not with waiting before an edge opens).
    pub scales_with_travel_time: bool,
    /// Optional continuous temporal overlay multiplied into the value.
    pub overlay_name: Option<String>,
    /// When true, multiply by `1 - overlay` instead of `overlay`.
    pub invert_overlay: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledTemporalProfile {
    pub allow_wait: bool,
    pub max_wait_s: f64,
    /// Dataset edge schedules resolved for this profile.
    pub rules: CompiledTemporalRules,
}

impl Default for CompiledTemporalProfile {
    fn default() -> Self {
        Self {
            allow_wait: false,
            max_wait_s: default_max_wait_s(),
            rules: CompiledTemporalRules::default(),
        }
    }
}

/// Per-profile replacements for dataset edge schedules that carry
/// posted-speed rules ([`crate::TemporalEffect::MaxSpeed`]): rules of other
/// modes are dropped and posted speeds become the profile's speed factors.
/// Other edges use their dataset rule set. Sparse, sorted by edge index.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CompiledTemporalRules {
    pub rule_sets: Vec<TemporalRuleSet>,
    pub edges: Vec<u32>,
    pub edge_rule_sets: Vec<u32>,
}

impl CompiledTemporalRules {
    pub fn is_empty(&self) -> bool {
        self.edges.is_empty()
    }

    pub fn for_edge(&self, edge_index: usize) -> Option<&TemporalRuleSet> {
        let position = self.edges.binary_search(&(edge_index as u32)).ok()?;
        self.rule_sets
            .get(*self.edge_rule_sets.get(position)? as usize)
    }

    pub fn validate(&self, edge_count: usize) -> Result<(), String> {
        if self.edges.len() != self.edge_rule_sets.len() {
            return Err("compiled temporal rule columns differ in length".to_string());
        }
        if self.edges.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err("compiled temporal rule edges are not strictly sorted".to_string());
        }
        if self
            .edges
            .last()
            .is_some_and(|edge| *edge as usize >= edge_count)
        {
            return Err("compiled temporal rules reference a missing edge".to_string());
        }
        if self
            .edge_rule_sets
            .iter()
            .any(|id| *id as usize >= self.rule_sets.len())
        {
            return Err("compiled temporal rules reference a missing rule set".to_string());
        }
        Ok(())
    }
}

fn default_max_wait_s() -> f64 {
    3_600.0
}

/// Fixed-point CCH weights use 1/1024 of the objective unit. Binary scaling
/// keeps decoded sums exact. MAX is inaccessible; MAX-1 is finite overflow.
/// Positive weights occupy at least one tick so rounding cannot create free
/// physical traversals. Exact zero remains available for coincident connectors.
pub const CCH_WEIGHT_SCALE: f64 = 1024.0;
pub const CCH_WEIGHT_INFINITY: u32 = u32::MAX;
pub const CCH_WEIGHT_OVERFLOW: u32 = u32::MAX - 1;

pub fn encode_cch_weight(weight: f64) -> u32 {
    if !weight.is_finite() {
        return CCH_WEIGHT_INFINITY;
    }
    let scaled = (weight.max(0.0) * CCH_WEIGHT_SCALE).round();
    if scaled >= CCH_WEIGHT_OVERFLOW as f64 {
        CCH_WEIGHT_OVERFLOW
    } else {
        (scaled as u32).max(u32::from(weight > 0.0))
    }
}

pub fn decode_cch_weight(weight: u32) -> f64 {
    if weight >= CCH_WEIGHT_OVERFLOW {
        f64::INFINITY
    } else {
        weight as f64 / CCH_WEIGHT_SCALE
    }
}

pub fn add_cch_weights(left: u32, right: u32) -> u32 {
    if left == CCH_WEIGHT_INFINITY || right == CCH_WEIGHT_INFINITY {
        CCH_WEIGHT_INFINITY
    } else {
        left.saturating_add(right).min(CCH_WEIGHT_OVERFLOW)
    }
}

/// Up to three fixed-point metrics per arc, aligned with the arc positions
/// of [`crate::DatasetAccelerationBundle`] (upward weights with
/// `upward_head`, downward weights with `downward_tail`). Path unpacking
/// finds a matching lower triangle in the shared topology.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledAcceleration {
    pub schema_version: u32,
    pub source_acceleration_bundle_id: CacheBundleId,
    /// [`crate::DatasetAccelerationBundle::hierarchy_key`] of the hierarchy
    /// the weights were customized on.
    pub source_hierarchy_key: u64,
    pub algorithm: String,
    pub upward_weight: Column<u32>,
    pub downward_weight: Column<u32>,
    /// Travel-time weight sets (seconds, time-based turn penalties) over the
    /// same arcs, used for fixed-point one-to-all sweeps on time-limited
    /// isochrones. Empty when the compiled profile carries no such weights,
    /// in which case time-limited searches run plain Dijkstra.
    pub time_upward_weight: Column<u32>,
    pub time_downward_weight: Column<u32>,
    /// Distance weight sets (metres, no turn costs) over the same arcs, for
    /// distance-limited isochrones. Empty when the compiled profile carries
    /// no such weights, in which case distance-limited searches run plain
    /// Dijkstra.
    pub distance_upward_weight: Column<u32>,
    pub distance_downward_weight: Column<u32>,
    /// Weight sets of the lower-bound customization over the same arcs:
    /// every transition cost rounded down. Restriction-aware searches take
    /// their potentials from them. Empty when the compiled profile carries
    /// none, in which case an engine customizes them on first use. Not part
    /// of the serialized form.
    #[serde(skip)]
    pub lower_bound_upward_weight: Column<u32>,
    #[serde(skip)]
    pub lower_bound_downward_weight: Column<u32>,
    /// Whether a cost weight is [`CCH_WEIGHT_OVERFLOW`], which makes the
    /// weights unusable. `None` when nobody has looked; bundle writers
    /// record it, so that readers need not scan the weights.
    #[serde(skip)]
    pub cost_weights_overflow: Option<bool>,
}

impl CompiledAcceleration {
    /// Whether a cost weight overflows, from
    /// [`Self::cost_weights_overflow`] or else by a scan.
    pub fn has_cost_weight_overflow(&self) -> bool {
        self.cost_weights_overflow.unwrap_or_else(|| {
            self.upward_weight.contains(&CCH_WEIGHT_OVERFLOW)
                || self.downward_weight.contains(&CCH_WEIGHT_OVERFLOW)
        })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompiledProfileBundle {
    pub schema_version: u32,
    pub profile_id: String,
    /// Identifies these metrics among the bundles of one process, for caches
    /// of structures derived from them. Each compile or read gets a fresh
    /// key; it is not persisted.
    #[serde(skip, default = "fresh_metric_key")]
    pub metric_key: String,
    pub mode: TravelMode,
    pub turn_costs: CompiledTurnCostConfig,
    pub components: Vec<CompiledCostComponent>,
    pub temporal: CompiledTemporalProfile,
    pub source_topology_bundle_id: CacheBundleId,
    pub acceleration: Option<CompiledAcceleration>,
    pub edge_metrics: Column<CompiledEdgeMetric>,
    /// Edges the profile's vehicle excludes, with the metrics they would
    /// otherwise have, so requests with other vehicle parameters can
    /// re-enable them.
    #[serde(default)]
    pub vehicle: CompiledVehicleExclusions,
    /// The search arrays of these metrics, when they were built ahead of
    /// the engine. Read them with [`Self::routing_graph`], which refuses
    /// them once the metrics have changed.
    #[serde(skip)]
    pub stored_routing_graph: Option<Arc<CompiledRoutingGraph>>,
}

impl CompiledProfileBundle {
    /// Attaches the search arrays computed from these metrics.
    pub fn attach_routing_graph(&mut self, arrays: RoutingGraphArrays) {
        // Changing a shared column moves it, which tells changed metrics
        // from the ones the arrays belong to.
        self.edge_metrics = std::mem::take(&mut self.edge_metrics).into_shared();
        self.stored_routing_graph = Some(Arc::new(CompiledRoutingGraph::new(
            arrays,
            self.mode,
            self.turn_costs,
            self.edge_metrics.clone(),
        )));
    }

    /// The attached search arrays, or `None` when there are none or the
    /// edge metrics, the turn costs or the mode changed since they were
    /// attached.
    pub fn routing_graph(&self) -> Option<&RoutingGraphArrays> {
        self.stored_routing_graph
            .as_deref()
            .filter(|graph| graph.belongs_to(self.mode, &self.turn_costs, &self.edge_metrics))
            .map(CompiledRoutingGraph::arrays)
    }
}

/// A [`CompiledProfileBundle::metric_key`] no other bundle of this process
/// carries.
pub fn fresh_metric_key() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    format!("metrics-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

/// The profile's vehicle and the edges its physical restrictions exclude
/// although the profile could otherwise traverse them, each with the metric
/// and cost component values it would have. Excluded edges carry no metric
/// in [`CompiledProfileBundle::edge_metrics`] and zero component values, as
/// any untraversable edge does; this table lets a request whose vehicle
/// passes some of them restore their metrics without recompiling.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
pub struct CompiledVehicleExclusions {
    /// The profile's `vehicle` block; request vehicles override its fields.
    pub vehicle: Option<VehicleParams>,
    /// Excluded edge indexes, strictly increasing.
    pub edges: Vec<u32>,
    pub travel_time_s: Vec<f64>,
    pub generalized_cost: Vec<f64>,
    /// `component_values[c][i]` is the value of component `c` of
    /// [`CompiledProfileBundle::components`] on `edges[i]`.
    pub component_values: Vec<Vec<f32>>,
}

impl CompiledVehicleExclusions {
    pub fn is_empty(&self) -> bool {
        self.edges.is_empty()
    }

    /// Position of `edge_index` in [`Self::edges`].
    pub fn position(&self, edge_index: usize) -> Option<usize> {
        let edge = u32::try_from(edge_index).ok()?;
        self.edges.binary_search(&edge).ok()
    }

    pub fn validate(&self, edge_count: usize, component_count: usize) -> Result<(), String> {
        let len = self.edges.len();
        if self.travel_time_s.len() != len
            || self.generalized_cost.len() != len
            || self.component_values.len() != component_count
            || self
                .component_values
                .iter()
                .any(|values| values.len() != len)
        {
            return Err("vehicle exclusion columns differ in length".to_string());
        }
        if self.edges.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err("vehicle exclusion edges are not strictly sorted".to_string());
        }
        if self
            .edges
            .last()
            .is_some_and(|edge| *edge as usize >= edge_count)
        {
            return Err("vehicle exclusions reference a missing edge".to_string());
        }
        if let Some(vehicle) = &self.vehicle {
            vehicle.validate()?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
