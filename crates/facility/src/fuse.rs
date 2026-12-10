//! Validates cost layers and fuses them into one effective impedance per
//! demand row and candidate.
//!
//! A row is a demand point, or under fixed shares one mode class of a
//! demand point. The fused impedance is stored sparsely; the raw layers
//! stay available for mode-specific coverage rules and reporting.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::time::Instant;

use anyhow::{Result, bail, ensure};
use rayon::prelude::*;
use rustc_hash::FxHashMap;

use crate::model::*;
use crate::sparse::Csr;

/// Class of a row that is not tied to one mode.
pub(crate) const NO_CLASS: u8 = u8::MAX;

/// One mode layer in compressed rows sorted by candidate.
#[derive(Debug)]
pub(crate) struct Layer<'a> {
    off: Cow<'a, [usize]>,
    cand: Cow<'a, [u32]>,
    time: Cow<'a, [f32]>,
    dist: Option<Cow<'a, [f32]>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct ModeParams {
    time_weight: f32,
    distance_weight: f32,
    penalty: f32,
    cutoff: f32,
    max_distance: f32,
}

/// Costs of one mode for one pair. `time` is NaN when the layer has no
/// entry, `cost` is NaN when the mode is unusable for the pair.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModeCost {
    pub time: f32,
    pub dist: f32,
    pub cost: f32,
}

impl ModeCost {
    const ABSENT: Self = Self {
        time: f32::NAN,
        dist: f32::NAN,
        cost: f32::NAN,
    };

    pub fn usable(&self) -> bool {
        !self.cost.is_nan()
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) enum Rule {
    Best,
    Shares,
    Logsum(f64),
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Row {
    pub demand: u32,
    /// Mode of the class, or [`NO_CLASS`].
    pub class: u8,
    /// Share of the demand point's weight.
    pub share: f64,
}

/// Validated inputs with the fused impedance, ready to solve any number of
/// problems and weight fields.
#[derive(Debug)]
pub struct Prepared<'a> {
    pub(crate) demand: &'a [DemandPoint],
    pub(crate) candidates: &'a [CandidateSite],
    pub(crate) layers: Vec<Layer<'a>>,
    pub(crate) mode_names: Vec<String>,
    pub(crate) params: Vec<ModeParams>,
    pub(crate) segment_of: Vec<u16>,
    pub(crate) segments: Vec<Option<String>>,
    /// Mode availability, `segment × mode`.
    pub(crate) available: Vec<bool>,
    pub(crate) rule: Rule,
    pub(crate) rows: Vec<Row>,
    /// Fused impedance, row → (candidate, impedance), sorted by candidate.
    pub(crate) impedance: Csr,
    pub(crate) max_impedance: f64,
    pub(crate) prepare_ms: f64,
}

impl<'a> Prepared<'a> {
    /// Checks the inputs and fuses the mode layers under `combine`.
    pub fn new(
        demand: &'a [DemandPoint],
        candidates: &'a [CandidateSite],
        layers: &'a [ModeLayer],
        combine: &ModeCombination,
    ) -> Result<Self> {
        let started = Instant::now();
        ensure!(!demand.is_empty(), "no demand points");
        ensure!(!candidates.is_empty(), "no candidate sites");
        ensure!(
            candidates.len() < u32::MAX as usize && demand.len() < u32::MAX as usize,
            "too many points"
        );
        ensure!(!layers.is_empty(), "no cost layers");
        ensure!(
            layers.len() <= MAX_MODES,
            "at most {MAX_MODES} mode layers are supported"
        );
        for (index, point) in demand.iter().enumerate() {
            ensure!(
                point.weight.is_finite() && point.weight >= 0.0,
                "demand point {index} has an invalid weight"
            );
        }
        for (index, site) in candidates.iter().enumerate() {
            ensure!(
                site.fixed_cost.is_finite() && site.fixed_cost >= 0.0,
                "candidate {index} has an invalid fixed cost"
            );
            ensure!(
                site.attractiveness.is_finite() && site.attractiveness >= 0.0,
                "candidate {index} has an invalid attractiveness"
            );
            ensure!(
                site.capacity.is_none_or(|capacity| capacity >= 0.0),
                "candidate {index} has an invalid capacity"
            );
        }
        let mode_names: Vec<String> = layers.iter().map(|layer| layer.mode.clone()).collect();
        let mut mode_index: FxHashMap<String, usize> = FxHashMap::default();
        for (index, name) in mode_names.iter().enumerate() {
            ensure!(
                mode_index.insert(name.clone(), index).is_none(),
                "mode '{name}' has more than one layer"
            );
        }
        let layers: Vec<Layer<'a>> = layers
            .par_iter()
            .map(|layer| Layer::new(layer, demand.len(), candidates.len()))
            .collect::<Result<_>>()?;

        let mut segments: Vec<Option<String>> = vec![None];
        let mut segment_index: FxHashMap<&str, u16> = FxHashMap::default();
        let mut segment_of = Vec::with_capacity(demand.len());
        for point in demand {
            segment_of.push(match point.segment.as_deref() {
                None => 0,
                Some(name) => *segment_index.entry(name).or_insert_with(|| {
                    segments.push(Some(name.to_owned()));
                    (segments.len() - 1) as u16
                }),
            });
            ensure!(segments.len() < u16::MAX as usize, "too many segments");
        }

        let mut params = vec![
            ModeParams {
                time_weight: 1.0,
                distance_weight: 0.0,
                penalty: 0.0,
                cutoff: f32::INFINITY,
                max_distance: f32::INFINITY,
            };
            layers.len()
        ];
        let mut available = vec![true; segments.len() * layers.len()];
        for spec in &combine.modes {
            let Some(&mode) = mode_index.get(spec.mode.as_str()) else {
                bail!("mode '{}' has settings but no cost layer", spec.mode);
            };
            ensure!(
                spec.time_weight.is_finite()
                    && spec.time_weight >= 0.0
                    && spec.distance_weight.is_finite()
                    && spec.distance_weight >= 0.0
                    && spec.penalty_s.is_finite()
                    && spec.penalty_s >= 0.0,
                "mode '{}' needs non-negative weights and penalty",
                spec.mode
            );
            let needs_distance = spec.distance_weight > 0.0 || spec.max_distance_m.is_some();
            ensure!(
                !needs_distance || layers[mode].dist.is_some(),
                "mode '{}' uses distances but its layer has none",
                spec.mode
            );
            params[mode] = ModeParams {
                time_weight: spec.time_weight as f32,
                distance_weight: spec.distance_weight as f32,
                penalty: spec.penalty_s as f32,
                cutoff: spec.cutoff_s.map_or(f32::INFINITY, |cutoff| cutoff as f32),
                max_distance: spec
                    .max_distance_m
                    .map_or(f32::INFINITY, |limit| limit as f32),
            };
            for (segment, name) in segments.iter().enumerate() {
                let name = name.as_deref();
                let listed = |names: &[String]| {
                    name.is_some_and(|name| names.iter().any(|other| other == name))
                };
                let allowed = spec.segments.as_deref().is_none_or(listed);
                available[segment * layers.len() + mode] =
                    allowed && !listed(&spec.excluded_segments);
            }
        }

        let rule = match &combine.rule {
            CombineRule::Best => Rule::Best,
            CombineRule::Shares { .. } => Rule::Shares,
            CombineRule::Logsum { scale } => {
                ensure!(
                    scale.is_finite() && *scale > 0.0,
                    "the logsum scale must be positive"
                );
                Rule::Logsum(*scale)
            }
        };
        let mut prepared = Self {
            demand,
            candidates,
            layers,
            mode_names,
            params,
            segment_of,
            segments,
            available,
            rule,
            rows: Vec::new(),
            impedance: Csr::default(),
            max_impedance: 0.0,
            prepare_ms: 0.0,
        };
        prepared.rows = prepared.build_rows(&combine.rule, &mode_index)?;
        prepared.impedance = prepared.fuse();
        prepared.max_impedance = prepared
            .impedance
            .val
            .par_iter()
            .copied()
            .reduce(|| 0.0, f32::max) as f64;
        prepared.prepare_ms = started.elapsed().as_secs_f64() * 1000.0;
        Ok(prepared)
    }

    /// Mode names in layer order; result mode indices refer to this list.
    pub fn modes(&self) -> &[String] {
        &self.mode_names
    }

    /// Stored fused pairs.
    pub fn pairs(&self) -> usize {
        self.impedance.nnz()
    }

    /// Milliseconds spent validating and fusing.
    pub fn prepare_ms(&self) -> f64 {
        self.prepare_ms
    }

    pub(crate) fn mode_count(&self) -> usize {
        self.layers.len()
    }

    pub(crate) fn mode_named(&self, name: &str) -> Result<usize> {
        self.mode_names
            .iter()
            .position(|mode| mode == name)
            .ok_or_else(|| anyhow::anyhow!("unknown mode '{name}'"))
    }

    fn build_rows(&self, rule: &CombineRule, modes: &FxHashMap<String, usize>) -> Result<Vec<Row>> {
        let CombineRule::Shares {
            shares,
            segment_shares,
        } = rule
        else {
            return Ok((0..self.demand.len() as u32)
                .map(|demand| Row {
                    demand,
                    class: NO_CLASS,
                    share: 1.0,
                })
                .collect());
        };
        let count = self.mode_count();
        let resolve = |map: &BTreeMap<String, f64>| -> Result<[f64; MAX_MODES]> {
            let mut out = [0.0; MAX_MODES];
            for (name, &share) in map {
                let Some(&mode) = modes.get(name.as_str()) else {
                    bail!("mode share for '{name}', which has no cost layer");
                };
                ensure!(
                    share.is_finite() && share >= 0.0,
                    "the share of mode '{name}' is invalid"
                );
                out[mode] = share;
            }
            Ok(out)
        };
        let global = resolve(shares)?;
        let mut by_segment: Vec<[f64; MAX_MODES]> = vec![global; self.segments.len()];
        for (name, map) in segment_shares {
            if let Some(segment) = self
                .segments
                .iter()
                .position(|other| other.as_deref() == Some(name))
            {
                by_segment[segment] = resolve(map)?;
            }
        }
        let mut rows = Vec::with_capacity(self.demand.len() * 2);
        for (demand, point) in self.demand.iter().enumerate() {
            let segment = self.segment_of[demand] as usize;
            let mut split = match &point.mode_shares {
                Some(map) => resolve(map)?,
                None => by_segment[segment],
            };
            for (mode, share) in split.iter_mut().enumerate().take(count) {
                if !self.available[segment * count + mode] {
                    *share = 0.0;
                }
            }
            let total: f64 = split[..count].iter().sum();
            if total <= 0.0 {
                continue;
            }
            for (mode, &share) in split[..count].iter().enumerate() {
                if share > 0.0 {
                    rows.push(Row {
                        demand: demand as u32,
                        class: mode as u8,
                        share: share / total,
                    });
                }
            }
        }
        Ok(rows)
    }

    fn fuse(&self) -> Csr {
        Csr::build(self.rows.len(), |row, out| {
            let Row { demand, class, .. } = self.rows[row];
            self.scan(demand as usize, |candidate, costs| {
                if let Some(impedance) = self.combine(class, costs) {
                    out.push((candidate, impedance));
                }
            });
        })
    }

    /// Fused impedance of one pair from its per-mode costs.
    fn combine(&self, class: u8, costs: &[ModeCost]) -> Option<f32> {
        if class != NO_CLASS {
            let cost = costs[class as usize].cost;
            return (!cost.is_nan()).then_some(cost);
        }
        let best = costs
            .iter()
            .filter(|cost| cost.usable())
            .map(|cost| cost.cost)
            .fold(f32::INFINITY, f32::min);
        if best == f32::INFINITY {
            return None;
        }
        match self.rule {
            Rule::Logsum(scale) => {
                let sum: f64 = costs
                    .iter()
                    .filter(|cost| cost.usable())
                    .map(|cost| (-scale * (cost.cost - best) as f64).exp())
                    .sum();
                Some((best as f64 - sum.ln() / scale).max(0.0) as f32)
            }
            _ => Some(best),
        }
    }

    fn mode_cost(&self, mode: usize, segment: usize, time: f32, dist: f32) -> ModeCost {
        let params = &self.params[mode];
        let mut cost = params.time_weight * time + params.penalty;
        if params.distance_weight > 0.0 {
            cost += params.distance_weight * dist;
        }
        let usable = self.available[segment * self.mode_count() + mode]
            && time <= params.cutoff
            && (params.max_distance == f32::INFINITY || dist <= params.max_distance);
        ModeCost {
            time,
            dist,
            cost: if usable { cost } else { f32::NAN },
        }
    }

    /// Calls `visit` for every candidate any layer reaches from `demand`,
    /// ascending, with the per-mode costs of the pair.
    pub(crate) fn scan(&self, demand: usize, mut visit: impl FnMut(u32, &[ModeCost])) {
        let count = self.mode_count();
        let segment = self.segment_of[demand] as usize;
        let mut at = [0usize; MAX_MODES];
        let mut end = [0usize; MAX_MODES];
        for (mode, layer) in self.layers.iter().enumerate() {
            at[mode] = layer.off[demand];
            end[mode] = layer.off[demand + 1];
        }
        loop {
            let mut candidate = u32::MAX;
            for (mode, layer) in self.layers.iter().enumerate() {
                if at[mode] < end[mode] {
                    candidate = candidate.min(layer.cand[at[mode]]);
                }
            }
            if candidate == u32::MAX {
                return;
            }
            let mut costs = [ModeCost::ABSENT; MAX_MODES];
            for (mode, layer) in self.layers.iter().enumerate() {
                if at[mode] < end[mode] && layer.cand[at[mode]] == candidate {
                    costs[mode] = self.mode_cost(
                        mode,
                        segment,
                        layer.time[at[mode]],
                        layer.dist.as_ref().map_or(f32::NAN, |dist| dist[at[mode]]),
                    );
                    at[mode] += 1;
                }
            }
            visit(candidate, &costs[..count]);
        }
    }

    /// Per-mode costs of one pair.
    pub(crate) fn pair(&self, demand: usize, candidate: u32) -> [ModeCost; MAX_MODES] {
        let segment = self.segment_of[demand] as usize;
        let mut costs = [ModeCost::ABSENT; MAX_MODES];
        for (mode, layer) in self.layers.iter().enumerate() {
            let range = layer.off[demand]..layer.off[demand + 1];
            if let Ok(found) = layer.cand[range.clone()].binary_search(&candidate) {
                let at = range.start + found;
                costs[mode] = self.mode_cost(
                    mode,
                    segment,
                    layer.time[at],
                    layer.dist.as_ref().map_or(f32::NAN, |dist| dist[at]),
                );
            }
        }
        costs
    }

    /// Probability of each mode for a pair: the logit split under logsum,
    /// all on the cheapest mode (or the class mode) otherwise.
    pub(crate) fn mode_split(&self, class: u8, costs: &[ModeCost]) -> [f64; MAX_MODES] {
        let mut split = [0.0; MAX_MODES];
        if class != NO_CLASS {
            split[class as usize] = 1.0;
            return split;
        }
        let Some((best_mode, best)) = costs
            .iter()
            .enumerate()
            .filter(|(_, cost)| cost.usable())
            .min_by(|a, b| a.1.cost.total_cmp(&b.1.cost))
        else {
            return split;
        };
        match self.rule {
            Rule::Logsum(scale) => {
                let mut total = 0.0;
                for (mode, cost) in costs.iter().enumerate() {
                    if cost.usable() {
                        split[mode] = (-scale * (cost.cost - best.cost) as f64).exp();
                        total += split[mode];
                    }
                }
                split.iter_mut().for_each(|share| *share /= total);
            }
            _ => split[best_mode] = 1.0,
        }
        split
    }
}

impl<'a> Layer<'a> {
    fn new(layer: &'a ModeLayer, demand: usize, candidates: usize) -> Result<Self> {
        let mode = &layer.mode;
        match &layer.costs {
            CostMatrix::Dense { time_s, distance_m } => {
                ensure!(
                    time_s.len() == demand * candidates,
                    "the dense '{mode}' layer has {} cells, expected {demand} × {candidates}",
                    time_s.len()
                );
                if let Some(distance) = distance_m {
                    ensure!(
                        distance.len() == time_s.len(),
                        "the '{mode}' layer has mismatched distances"
                    );
                }
                let mut off = Vec::with_capacity(demand + 1);
                let mut cand = Vec::new();
                let mut time = Vec::new();
                let mut dist = distance_m.as_ref().map(|_| Vec::new());
                off.push(0);
                for row in 0..demand {
                    for col in 0..candidates {
                        let cell = row * candidates + col;
                        let Some(value) = time_s[cell] else { continue };
                        ensure!(
                            value.is_finite() && value >= 0.0,
                            "the '{mode}' layer has an invalid time at row {row}"
                        );
                        cand.push(col as u32);
                        time.push(value);
                        if let (Some(dist), Some(source)) = (dist.as_mut(), distance_m) {
                            dist.push(source[cell].unwrap_or(f32::NAN));
                        }
                    }
                    off.push(cand.len());
                }
                Ok(Self {
                    off: Cow::Owned(off),
                    cand: Cow::Owned(cand),
                    time: Cow::Owned(time),
                    dist: dist.map(Cow::Owned),
                })
            }
            CostMatrix::Sparse {
                offsets,
                candidates: cand,
                time_s,
                distance_m,
            } => {
                ensure!(
                    offsets.len() == demand + 1,
                    "the sparse '{mode}' layer has {} offsets, expected {}",
                    offsets.len(),
                    demand + 1
                );
                ensure!(
                    offsets[0] == 0
                        && offsets.windows(2).all(|pair| pair[0] <= pair[1])
                        && offsets[demand] == cand.len()
                        && time_s.len() == cand.len()
                        && distance_m
                            .as_ref()
                            .is_none_or(|dist| dist.len() == cand.len()),
                    "the sparse '{mode}' layer has inconsistent offsets or lengths"
                );
                ensure!(
                    cand.par_iter().all(|&col| (col as usize) < candidates),
                    "the '{mode}' layer refers to a candidate out of range"
                );
                ensure!(
                    time_s
                        .par_iter()
                        .all(|value| value.is_finite() && *value >= 0.0),
                    "the '{mode}' layer has an invalid time"
                );
                let sorted = (0..demand).into_par_iter().all(|row| {
                    cand[offsets[row]..offsets[row + 1]]
                        .windows(2)
                        .all(|pair| pair[0] < pair[1])
                });
                if sorted {
                    return Ok(Self {
                        off: Cow::Borrowed(offsets),
                        cand: Cow::Borrowed(cand),
                        time: Cow::Borrowed(time_s),
                        dist: distance_m.as_deref().map(Cow::Borrowed),
                    });
                }
                // Unsorted or repeated candidates: sort every row and keep
                // the fastest entry of a candidate.
                let mut off = Vec::with_capacity(demand + 1);
                let mut out_cand = Vec::with_capacity(cand.len());
                let mut out_time = Vec::with_capacity(cand.len());
                let mut out_dist = distance_m.as_ref().map(|_| Vec::with_capacity(cand.len()));
                off.push(0);
                let mut order: Vec<usize> = Vec::new();
                for row in 0..demand {
                    order.clear();
                    order.extend(offsets[row]..offsets[row + 1]);
                    order.sort_by(|&a, &b| {
                        cand[a].cmp(&cand[b]).then(time_s[a].total_cmp(&time_s[b]))
                    });
                    for &at in &order {
                        if out_cand.len() > *off.last().unwrap()
                            && out_cand.last() == Some(&cand[at])
                        {
                            continue;
                        }
                        out_cand.push(cand[at]);
                        out_time.push(time_s[at]);
                        if let (Some(out), Some(source)) = (out_dist.as_mut(), distance_m) {
                            out.push(source[at]);
                        }
                    }
                    off.push(out_cand.len());
                }
                Ok(Self {
                    off: Cow::Owned(off),
                    cand: Cow::Owned(out_cand),
                    time: Cow::Owned(out_time),
                    dist: out_dist.map(Cow::Owned),
                })
            }
        }
    }
}
