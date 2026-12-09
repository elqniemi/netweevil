//! Result types.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocationAllocationResult {
    /// Mode names; allocations refer to modes by index into this list.
    pub modes: Vec<String>,
    pub solution: Solution,
    /// One solution per request scenario, in order.
    pub scenarios: Vec<ScenarioSolution>,
    /// Time to validate and fuse the cost layers.
    pub prepare_ms: f64,
    pub total_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioSolution {
    pub name: String,
    pub solution: Solution,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SolveStatus {
    /// Proven optimal: by exhaustive search or a closed bound.
    Optimal,
    /// A local optimum; `objective.gap` says how far it can be from the
    /// optimum when a bound exists.
    Feasible,
    /// A required coverage or target cannot be met by the solution found;
    /// the best effort is reported.
    Infeasible,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sense {
    Minimize,
    Maximize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ObjectiveValue {
    /// What `value` measures, for example `weighted_impedance`.
    pub name: String,
    pub sense: Sense,
    pub value: f64,
    /// Proven limit on the optimum: a lower bound when minimizing, an
    /// upper bound when maximizing.
    pub bound: Option<f64>,
    /// `|value - bound|` relative to the larger magnitude; 0 is optimal.
    pub gap: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Solution {
    pub status: SolveStatus,
    pub objective: ObjectiveValue,
    /// Chosen candidate indices, ascending, required sites included.
    pub chosen: Vec<u32>,
    pub facilities: Vec<FacilityResult>,
    pub summary: Summary,
    /// One entry per demand point, per mode class under fixed shares, and
    /// per split under capacities. Empty when not requested.
    pub allocation: Vec<Allocation>,
    /// Trade-off over facility counts, when requested.
    pub curve: Vec<CurvePoint>,
    pub search: SearchStats,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FacilityResult {
    pub candidate: u32,
    pub id: Option<String>,
    pub required: bool,
    /// Demand weight allocated (expected captured weight in market share
    /// problems).
    pub weight: f64,
    /// Allocation entries assigned.
    pub demand_count: usize,
    pub capacity: Option<f64>,
    /// `weight / capacity`.
    pub utilization: Option<f64>,
    pub mean_impedance: Option<f64>,
    pub max_impedance: Option<f64>,
    /// Allocated weight by mode, indexed like the result's `modes`.
    pub mode_weight: Vec<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Allocation {
    pub demand: u32,
    /// Candidate index of the serving facility; `None` is unserved.
    pub facility: Option<u32>,
    /// Mode used: the cheapest under `best`, the class mode under
    /// `shares`, the most likely under `logsum`.
    pub mode: Option<u8>,
    /// Demand weight of the entry.
    pub weight: f64,
    /// Fused impedance to the facility.
    pub impedance: Option<f64>,
    /// Travel time by `mode`.
    pub time_s: Option<f64>,
    pub distance_m: Option<f64>,
    /// Whether the objective's coverage rule holds for the entry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub covered: Option<bool>,
    /// Share of the weight captured, in market share problems.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Summary {
    pub total_weight: f64,
    /// Weight allocated to a facility.
    pub served_weight: f64,
    /// Weight no chosen facility reaches or has room for.
    pub unserved_weight: f64,
    /// Weight no candidate at all reaches within the supplied costs.
    pub unreachable_weight: f64,
    /// Weight meeting the coverage rule, for coverage objectives.
    pub covered_weight: Option<f64>,
    /// Weight captured from competitors, for market share objectives.
    pub captured_weight: Option<f64>,
    /// Weighted mean over served demand.
    pub mean_impedance: Option<f64>,
    pub max_impedance: Option<f64>,
    /// Weighted impedance percentiles over served demand.
    pub percentiles: Vec<Percentile>,
    /// Cumulative share of the total weight served within each impedance.
    pub coverage_curve: Vec<CoveragePoint>,
    pub mode_split: Vec<ModeShare>,
    pub segments: Vec<SegmentStats>,
    /// Gini coefficient of the impedance over served demand weight.
    pub gini: Option<f64>,
    /// Demand weight violating each `require_coverage` rule.
    pub required_coverage_violations: Vec<f64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct Percentile {
    pub percentile: f64,
    pub impedance: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct CoveragePoint {
    pub impedance: f64,
    pub share: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModeShare {
    pub mode: String,
    pub weight: f64,
    /// Share of the served weight.
    pub share: f64,
    pub mean_time_s: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SegmentStats {
    pub segment: Option<String>,
    pub weight: f64,
    pub served_weight: f64,
    pub covered_weight: Option<f64>,
    pub mean_impedance: Option<f64>,
    pub max_impedance: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurvePoint {
    pub facilities: usize,
    pub objective: f64,
    pub bound: Option<f64>,
    pub gap: Option<f64>,
    pub chosen: Vec<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SearchStats {
    /// Starts whose local optimum was computed.
    pub starts: usize,
    /// Improving moves applied over all starts.
    pub moves: usize,
    pub bound_iterations: usize,
    /// Branch-and-bound nodes or enumerated subsets.
    pub exact_nodes: u64,
    pub solve_ms: f64,
}
