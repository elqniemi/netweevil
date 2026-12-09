//! Request types: demand, candidate sites, per-mode cost layers, the rule
//! that fuses modes into one impedance, and the problem to solve.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Most mode layers one request may carry.
pub const MAX_MODES: usize = 8;

fn one() -> f64 {
    1.0
}

fn yes() -> bool {
    true
}

/// A complete location-allocation problem: who needs service, where
/// facilities may go, what travel costs between them by each mode, and what
/// to optimize.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LocationAllocationRequest {
    pub demand: Vec<DemandPoint>,
    pub candidates: Vec<CandidateSite>,
    /// One cost layer per travel mode, demand to candidate.
    pub layers: Vec<ModeLayer>,
    #[serde(default)]
    pub combine: ModeCombination,
    pub problem: Problem,
    /// Further solves over the same costs: other weight fields, other
    /// problems, or both. The fused impedance is built once and shared.
    #[serde(default)]
    pub scenarios: Vec<Scenario>,
    #[serde(default)]
    pub options: SolveOptions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DemandPoint {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    /// Demand at the point (people, visits, parcels). Capacities are in the
    /// same unit.
    #[serde(default = "one")]
    pub weight: f64,
    /// Population segment, used for mode availability, share overrides and
    /// equity groups (for example `no_car`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segment: Option<String>,
    /// Mode shares of this point under [`CombineRule::Shares`]; overrides
    /// the segment and global shares.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode_shares: Option<BTreeMap<String, f64>>,
}

impl Default for DemandPoint {
    fn default() -> Self {
        Self {
            id: None,
            weight: 1.0,
            segment: None,
            mode_shares: None,
        }
    }
}

impl DemandPoint {
    pub fn weighted(weight: f64) -> Self {
        Self {
            weight,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SiteRole {
    /// May be chosen.
    #[default]
    Candidate,
    /// Always part of the solution (an existing facility). Counts towards
    /// the facility count, costs nothing.
    Required,
    /// A rival facility: never chosen, competes for demand in market share
    /// problems and is ignored elsewhere.
    Competitor,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CandidateSite {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default)]
    pub role: SiteRole,
    /// Demand weight the site can serve; used when the problem is
    /// capacitated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub capacity: Option<f64>,
    /// Cost of opening the site, for budgets and
    /// [`Objective::MinimizeCost`].
    #[serde(default)]
    pub fixed_cost: f64,
    /// Size or appeal of the site in market share problems.
    #[serde(default = "one")]
    pub attractiveness: f64,
}

impl Default for CandidateSite {
    fn default() -> Self {
        Self {
            id: None,
            role: SiteRole::Candidate,
            capacity: None,
            fixed_cost: 0.0,
            attractiveness: 1.0,
        }
    }
}

/// Travel costs of one mode from every demand point to candidates.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeLayer {
    /// Mode name, referenced by [`ModeSpec`], shares and coverage rules.
    pub mode: String,
    pub costs: CostMatrix,
}

/// Demand-to-candidate costs. A missing pair is unreachable by the mode
/// (or beyond the cutoff the costs were computed with).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "format", rename_all = "snake_case", deny_unknown_fields)]
pub enum CostMatrix {
    /// Row-major `demand × candidates`; `null` is unreachable.
    Dense {
        time_s: Vec<Option<f32>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        distance_m: Option<Vec<Option<f32>>>,
    },
    /// Compressed rows: the candidates of demand point `i` are
    /// `candidates[offsets[i]..offsets[i + 1]]`, with parallel costs.
    Sparse {
        offsets: Vec<usize>,
        candidates: Vec<u32>,
        time_s: Vec<f32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        distance_m: Option<Vec<f32>>,
    },
}

/// Builds a [`CostMatrix::Sparse`] one demand row at a time.
#[derive(Debug, Clone, Default)]
pub struct SparseCosts {
    offsets: Vec<usize>,
    candidates: Vec<u32>,
    time_s: Vec<f32>,
    distance_m: Vec<f32>,
    with_distance: bool,
}

impl SparseCosts {
    pub fn new() -> Self {
        Self {
            offsets: vec![0],
            ..Self::default()
        }
    }

    /// A builder whose rows also carry distances.
    pub fn with_distance() -> Self {
        Self {
            offsets: vec![0],
            with_distance: true,
            ..Self::default()
        }
    }

    /// Appends the next demand row as `(candidate, time_s)` pairs.
    pub fn push_row(&mut self, entries: impl IntoIterator<Item = (u32, f32)>) {
        for (candidate, time) in entries {
            self.candidates.push(candidate);
            self.time_s.push(time);
            if self.with_distance {
                self.distance_m.push(f32::NAN);
            }
        }
        self.offsets.push(self.candidates.len());
    }

    /// Appends the next demand row as `(candidate, time_s, distance_m)`.
    pub fn push_row_with_distance(&mut self, entries: impl IntoIterator<Item = (u32, f32, f32)>) {
        self.with_distance = true;
        self.distance_m.resize(self.candidates.len(), f32::NAN);
        for (candidate, time, distance) in entries {
            self.candidates.push(candidate);
            self.time_s.push(time);
            self.distance_m.push(distance);
        }
        self.offsets.push(self.candidates.len());
    }

    pub fn rows(&self) -> usize {
        self.offsets.len().saturating_sub(1)
    }

    pub fn finish(mut self) -> CostMatrix {
        if self.offsets.is_empty() {
            self.offsets.push(0);
        }
        if self.with_distance {
            self.distance_m.resize(self.candidates.len(), f32::NAN);
        }
        CostMatrix::Sparse {
            offsets: self.offsets,
            candidates: self.candidates,
            time_s: self.time_s,
            distance_m: self.with_distance.then_some(self.distance_m),
        }
    }
}

impl CostMatrix {
    /// A dense matrix from row-major times; non-finite or negative values
    /// are unreachable.
    pub fn dense(time_s: impl IntoIterator<Item = f32>) -> Self {
        Self::Dense {
            time_s: time_s
                .into_iter()
                .map(|value| (value.is_finite() && value >= 0.0).then_some(value))
                .collect(),
            distance_m: None,
        }
    }
}

/// How mode layers become one effective impedance per demand point and
/// candidate.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeCombination {
    #[serde(default)]
    pub rule: CombineRule,
    /// Per-mode settings; modes not listed use the defaults.
    #[serde(default)]
    pub modes: Vec<ModeSpec>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum CombineRule {
    /// Everyone uses their cheapest available mode: the impedance is the
    /// minimum generalized cost.
    #[default]
    Best,
    /// Fixed mode shares. Each demand point splits into one class per mode
    /// with the share of its weight; a class travels by its mode only and
    /// is allocated on its own, so car users and walkers of one point may
    /// use different facilities. Shares of modes a segment lacks are
    /// dropped and the rest renormalized.
    Shares {
        /// Global shares by mode.
        #[serde(default)]
        shares: BTreeMap<String, f64>,
        /// Shares by segment, overriding the global ones.
        #[serde(default)]
        segment_shares: BTreeMap<String, BTreeMap<String, f64>>,
    },
    /// Multinomial-logit composite cost,
    /// `-ln(Σ exp(-scale · cost_m)) / scale`, clamped at zero. More usable
    /// modes lower the impedance; the reported mode split follows the logit
    /// probabilities.
    Logsum {
        /// Sensitivity per impedance unit (per generalized second).
        scale: f64,
    },
}

/// Generalized cost and availability of one mode. The generalized cost of
/// a pair is `time_weight · time_s + distance_weight · distance_m +
/// penalty_s`, in generalized seconds.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeSpec {
    pub mode: String,
    #[serde(default = "one")]
    pub time_weight: f64,
    /// Generalized seconds per metre; needs distances in the layer.
    #[serde(default)]
    pub distance_weight: f64,
    /// Constant added per trip (parking, waiting, mode aversion).
    #[serde(default)]
    pub penalty_s: f64,
    /// Pairs with a longer travel time are unusable by this mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cutoff_s: Option<f64>,
    /// Pairs with a longer distance are unusable by this mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_distance_m: Option<f64>,
    /// Only these segments have the mode; everyone when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub segments: Option<Vec<String>>,
    /// Segments without the mode.
    #[serde(default)]
    pub excluded_segments: Vec<String>,
}

impl ModeSpec {
    pub fn new(mode: impl Into<String>) -> Self {
        Self {
            mode: mode.into(),
            time_weight: 1.0,
            distance_weight: 0.0,
            penalty_s: 0.0,
            cutoff_s: None,
            max_distance_m: None,
            segments: None,
            excluded_segments: Vec::new(),
        }
    }
}

/// What to optimize and under which limits.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Problem {
    pub objective: Objective,
    /// Facilities in the solution, required ones included. Needed unless a
    /// budget limits the choice or the objective sets the count itself.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub facilities: Option<usize>,
    /// Limit on the summed `fixed_cost` of chosen, non-required sites.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget: Option<f64>,
    /// Respect candidate capacities: demand is allocated by a transport
    /// problem and may be split or left unserved.
    #[serde(default)]
    pub capacitated: bool,
    /// Coverage every demand point must have, whatever the objective
    /// ("nobody drives more than 20 minutes").
    #[serde(default)]
    pub require_coverage: Vec<CoverageRule>,
    /// Optimize for the worst-off group instead of the total.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equity: Option<Equity>,
    /// Also solve every facility count in the range and report the
    /// trade-off curve.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve: Option<FacilityRange>,
}

impl Problem {
    pub fn new(objective: Objective) -> Self {
        Self {
            objective,
            facilities: None,
            budget: None,
            capacitated: false,
            require_coverage: Vec::new(),
            equity: None,
            curve: None,
        }
    }

    pub fn with_facilities(objective: Objective, facilities: usize) -> Self {
        Self {
            facilities: Some(facilities),
            ..Self::new(objective)
        }
    }
}

/// Inclusive range of facility counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FacilityRange {
    pub min: usize,
    pub max: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Objective {
    /// p-median: minimize the weighted, transformed impedance to the
    /// nearest facility. A power transform with exponent 2 gives the
    /// centroid-like criterion.
    MinimizeImpedance {
        #[serde(default)]
        transform: ImpedanceTransform,
        /// Impedance charged to demand no chosen facility reaches;
        /// defaults to twice the largest impedance in the fused costs.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unserved_impedance: Option<f64>,
    },
    /// MCLP: maximize the demand weight covered.
    MaximizeCoverage {
        coverage: CoverageRule,
        /// Backup coverage: `levels[k]` is the credit for the `k + 1`-th
        /// covering facility, so `[0.0, 1.0]` counts demand covered twice
        /// and `[0.7, 0.3]` values a backup at 30 %. Absent means `[1.0]`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        levels: Option<Vec<f64>>,
    },
    /// Maximize attendance: demand weight times a decay of the impedance to
    /// the nearest facility.
    MaximizeAttendance { decay: Decay },
    /// p-center: minimize the largest impedance to the nearest facility.
    MinimizeMaxImpedance {
        /// Scale each point's impedance by its weight.
        #[serde(default)]
        weighted: bool,
    },
    /// Huff model: demand splits between chosen facilities and competitors
    /// in proportion to `attractiveness · decay(impedance)`; maximize the
    /// captured weight.
    MaximizeMarketShare {
        decay: Decay,
        /// Utility of not visiting anything, added to every denominator.
        #[serde(default)]
        outside_utility: f64,
    },
    /// Uncapacitated (or, with `capacitated`, capacitated) facility
    /// location: minimize fixed costs plus `impedance_cost` per weighted
    /// impedance unit. `facilities` is an upper limit here.
    MinimizeCost {
        #[serde(default = "one")]
        impedance_cost: f64,
        #[serde(default)]
        transform: ImpedanceTransform,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unserved_impedance: Option<f64>,
    },
    /// The fewest facilities that reach a target (LSCP and its relatives).
    /// `facilities`, when set, caps the search.
    MinimizeFacilities { target: Target },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Target {
    /// At least `share` of the demand weight is covered; 1 is the classic
    /// set covering problem.
    Coverage {
        coverage: CoverageRule,
        #[serde(default = "one")]
        share: f64,
    },
    /// The weighted mean impedance is at most `max`.
    MeanImpedance {
        max: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        unserved_impedance: Option<f64>,
    },
    /// At least `share` of the demand weight is captured from competitors.
    MarketShare {
        share: f64,
        decay: Decay,
        #[serde(default)]
        outside_utility: f64,
    },
}

/// When a facility covers a demand point.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum CoverageRule {
    /// The fused impedance is at most `max`.
    Impedance { max: f64 },
    /// Mode-specific thresholds on raw travel time and distance. Modes a
    /// segment lacks are skipped, so `all` means every mode the point has.
    /// Under fixed shares a class is covered when its own mode is within
    /// its threshold.
    Modes {
        #[serde(default)]
        require: Require,
        thresholds: Vec<ModeThreshold>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Require {
    /// Within the threshold of at least one listed mode.
    #[default]
    Any,
    /// Within the threshold of every listed mode the point has.
    All,
    /// Within the threshold of at least `count` listed modes.
    AtLeast { count: usize },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModeThreshold {
    pub mode: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_time_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_distance_m: Option<f64>,
}

impl ModeThreshold {
    pub fn time(mode: impl Into<String>, max_time_s: f64) -> Self {
        Self {
            mode: mode.into(),
            max_time_s: Some(max_time_s),
            max_distance_m: None,
        }
    }
}

/// Cost of an impedance in minimize-impedance problems.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ImpedanceTransform {
    #[default]
    Linear,
    /// `impedance ^ exponent`.
    Power { exponent: f64 },
    /// `exp(rate · impedance)`.
    Exponential { rate: f64 },
}

impl ImpedanceTransform {
    pub fn apply(&self, impedance: f64) -> f64 {
        match *self {
            Self::Linear => impedance,
            Self::Power { exponent } => impedance.powf(exponent),
            Self::Exponential { rate } => (rate * impedance).exp(),
        }
    }
}

/// Willingness to travel: 1 at zero impedance, falling towards 0.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Decay {
    /// `1 - impedance / cutoff`, zero from the cutoff on.
    Linear { cutoff: f64 },
    /// `exp(-rate · impedance)`.
    Exponential {
        rate: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cutoff: Option<f64>,
    },
    /// `(impedance / min_impedance) ^ -exponent`, 1 below `min_impedance`.
    Power {
        exponent: f64,
        #[serde(default = "one")]
        min_impedance: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cutoff: Option<f64>,
    },
    /// `exp(-(impedance / sigma)² / 2)`.
    Gaussian {
        sigma: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cutoff: Option<f64>,
    },
    /// 1 within the cutoff, 0 beyond.
    Step { cutoff: f64 },
}

impl Decay {
    pub fn apply(&self, impedance: f64) -> f64 {
        let (value, cutoff) = match *self {
            Self::Linear { cutoff } => ((1.0 - impedance / cutoff).max(0.0), Some(cutoff)),
            Self::Exponential { rate, cutoff } => ((-rate * impedance).exp(), cutoff),
            Self::Power {
                exponent,
                min_impedance,
                cutoff,
            } => {
                let ratio = (impedance / min_impedance).max(1.0);
                (ratio.powf(-exponent), cutoff)
            }
            Self::Gaussian { sigma, cutoff } => {
                let z = impedance / sigma;
                ((-0.5 * z * z).exp(), cutoff)
            }
            Self::Step { cutoff } => (1.0, Some(cutoff)),
        };
        match cutoff {
            Some(cutoff) if impedance > cutoff => 0.0,
            _ => value.clamp(0.0, 1.0),
        }
    }
}

/// Groups compared by an equity objective.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EquityGroups {
    /// Demand segments.
    #[default]
    Segment,
    /// Mode classes of [`CombineRule::Shares`].
    Mode,
}

/// Minimizes `(1 - blend) · overall mean + blend · worst group mean` of the
/// per-weight objective (impedance, uncovered share or lost attendance).
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Equity {
    #[serde(default)]
    pub groups: EquityGroups,
    /// 1 is pure minimax over groups, 0 the plain objective.
    #[serde(default = "one")]
    pub blend: f64,
}

/// One more solve over the same costs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Scenario {
    pub name: String,
    /// Demand weights replacing [`DemandPoint::weight`], one per point.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub weights: Option<Vec<f64>>,
    /// Problem replacing the request's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<Problem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SolveOptions {
    /// Seed of the randomized restarts; equal seeds give equal results on
    /// any thread count.
    #[serde(default)]
    pub seed: u64,
    /// Randomized restarts after the first local optimum; defaults to a
    /// size-dependent count. Skipped once the bound proves the incumbent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restarts: Option<usize>,
    /// Compute lower bounds and report the optimality gap.
    #[serde(default = "yes")]
    pub bounds: bool,
    /// Subgradient iterations per bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_iterations: Option<usize>,
    /// Solve small instances to proven optimality.
    #[serde(default = "yes")]
    pub exact: bool,
    /// Branch-and-bound nodes before the exact search gives up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_node_limit: Option<u64>,
    /// Worker threads; the ambient rayon pool when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub threads: Option<usize>,
    /// Report the allocation of every demand point.
    #[serde(default = "yes")]
    pub include_allocation: bool,
    /// Impedances at which the cumulative coverage curve is sampled;
    /// ten even steps up to the largest served impedance when empty.
    #[serde(default)]
    pub coverage_breaks: Vec<f64>,
}

impl Default for SolveOptions {
    fn default() -> Self {
        Self {
            seed: 0,
            restarts: None,
            bounds: true,
            bound_iterations: None,
            exact: true,
            exact_node_limit: None,
            threads: None,
            include_allocation: true,
            coverage_breaks: Vec::new(),
        }
    }
}
