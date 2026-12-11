//! Engines for a changed network, made from the engine of the base network.
//!
//! A [`NetworkPatch`] lists what differs: attributes, flags and time rules
//! of edges, turn restrictions, and factors on the metric. Edge and node
//! indexes stay those of the base. [`PreparedRoutingEngine::with_network_patch`]
//! compiles the profile again for the listed edges, changes the search graph
//! in place (`patched_graph`) and re-customizes the hierarchy arcs that can
//! reach a change (`recustomize`). The result equals an engine over a dataset
//! with the same changes, and it costs time and memory for the changes only
//! as long as the base arrays are mapped files.

use std::collections::BTreeMap;
use std::sync::Arc;

use anyhow::{Result, bail};
use netweevil_core::{
    CompiledEdgeMetric, CompiledProfileBundle, EDGE_FLAG_ROUNDABOUT,
    EDGE_FLAG_TARGET_TRAFFIC_SIGNAL, EdgeProfileAttributes, TemporalRule, TemporalRuleSet,
    TopologyBundle, TurnRestriction,
};
use netweevil_profile::{ProfileDocument, compile_profile_edges};

use crate::*;

/// Patches of at most one changed edge in this many re-customize the
/// hierarchy of the base engine; larger ones customize it in full.
const RECUSTOMIZE_SHARE: usize = 200;

/// Changes of one edge's metric after the profile is compiled: first the
/// speed factor and the added time, then the cost factor and the added cost.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EdgeAdjustment {
    pub edge: u32,
    /// `AccessMask` bits of the modes it applies to; `0` for all.
    pub modes: u16,
    /// A traffic speed in place of the profile speed; cars, taxis and
    /// motorcycles drive it, other modes drive at most their own speed.
    pub traffic_speed_kph: Option<f64>,
    pub speed_factor: f64,
    pub cost_factor: f64,
    pub add_time_s: f64,
    pub add_cost: f64,
}

impl EdgeAdjustment {
    pub fn neutral(edge: u32) -> Self {
        Self {
            edge,
            modes: 0,
            traffic_speed_kph: None,
            speed_factor: 1.0,
            cost_factor: 1.0,
            add_time_s: 0.0,
            add_cost: 0.0,
        }
    }

    fn applies_to(&self, mode_bit: u16) -> bool {
        self.modes == 0 || self.modes & mode_bit != 0
    }
}

/// What a patch can change about one edge.
#[derive(Debug, Clone)]
pub struct EdgeEdit {
    pub attributes: EdgeProfileAttributes,
    /// `EDGE_FLAG_*` bits.
    pub flags: u32,
    /// The edge's time rules, as in the dataset's rule sets.
    pub rules: Vec<TemporalRule>,
}

/// Collects the changes of a [`NetworkPatch`].
pub struct NetworkPatchBuilder {
    base: Arc<TopologyBundle>,
    edits: BTreeMap<u32, EdgeEdit>,
    adjustments: Vec<EdgeAdjustment>,
    restrictions: Option<Vec<TurnRestriction>>,
}

impl NetworkPatchBuilder {
    pub fn new(base: Arc<TopologyBundle>) -> Self {
        Self {
            base,
            edits: BTreeMap::new(),
            adjustments: Vec::new(),
            restrictions: None,
        }
    }

    pub fn topology(&self) -> &Arc<TopologyBundle> {
        &self.base
    }

    /// The current state of an edge, for changes. `edge` must exist.
    pub fn edge(&mut self, edge: u32) -> &mut EdgeEdit {
        let base = &self.base;
        self.edits
            .entry(edge)
            .or_insert_with(|| base_edit(base, edge))
    }

    /// Adjustments of one edge apply in the order they are added.
    pub fn adjust(&mut self, adjustment: EdgeAdjustment) {
        self.adjustments.push(adjustment);
    }

    /// The turn restrictions, for changes.
    pub fn turn_restrictions(&mut self) -> &mut Vec<TurnRestriction> {
        self.restrictions
            .get_or_insert_with(|| self.base.turn_restrictions.clone())
    }

    pub fn build(self) -> Result<NetworkPatch> {
        let base = self.base;
        let edge_count = base.edge_count();
        for adjustment in &self.adjustments {
            let factors = [adjustment.speed_factor, adjustment.cost_factor];
            if adjustment.edge as usize >= edge_count
                || factors
                    .iter()
                    .chain(&adjustment.traffic_speed_kph)
                    .any(|f| !f.is_finite() || *f <= 0.0)
                || [adjustment.add_time_s, adjustment.add_cost]
                    .iter()
                    .any(|value| !value.is_finite())
            {
                bail!("adjustment of edge {} is out of range", adjustment.edge);
            }
        }
        let mut adjustments = self.adjustments;
        adjustments.sort_by_key(|adjustment| adjustment.edge);

        let mut rule_sets = Vec::<TemporalRuleSet>::new();
        let first_rule_set = base.temporal_rule_sets.len() as u32;
        let mut changes = Vec::new();
        for (edge, edit) in self.edits {
            if edge as usize >= edge_count {
                bail!("edge {edge} is not in the dataset");
            }
            let original = base_edit(&base, edge);
            let same_rules = original.rules == edit.rules;
            if same_rules
                && original.flags == edit.flags
                && original.attributes.same_as(&edit.attributes)
            {
                continue;
            }
            let mut routing = base.routing_edge(edge as usize);
            routing.flags = edit.flags;
            if !same_rules {
                let set = TemporalRuleSet { rules: edit.rules };
                routing.set_temporal_rule_id((!set.rules.is_empty()).then(|| {
                    let known = rule_sets.iter().position(|known| *known == set);
                    first_rule_set
                        + known.unwrap_or_else(|| {
                            rule_sets.push(set);
                            rule_sets.len() - 1
                        }) as u32
                }));
            }
            changes.push((edge, routing, edit.attributes));
        }
        let restrictions = self
            .restrictions
            .filter(|restrictions| *restrictions != base.turn_restrictions);
        let edges = changes.iter().map(|&(edge, ..)| edge).collect::<Vec<_>>();
        let turns_changed = restrictions.is_some();
        let topology = if changes.is_empty() && !turns_changed {
            base.clone()
        } else {
            let mut topology = TopologyBundle::clone(&base);
            if !changes.is_empty() {
                topology.edge_layers.patch_edges(&changes);
            }
            topology.temporal_rule_sets.extend(rule_sets);
            if let Some(restrictions) = restrictions {
                topology.turn_restrictions = restrictions;
            }
            Arc::new(topology)
        };
        Ok(NetworkPatch {
            base,
            topology,
            edges,
            turns_changed,
            adjustments,
        })
    }
}

fn base_edit(base: &TopologyBundle, edge: u32) -> EdgeEdit {
    let routing = base.routing_edge(edge as usize);
    EdgeEdit {
        attributes: base.edge_profile(edge as usize),
        flags: routing.flags,
        rules: routing
            .temporal_rule_id()
            .and_then(|id| base.temporal_rule_sets.get(id as usize))
            .map(|set| set.rules.clone())
            .unwrap_or_default(),
    }
}

/// A network that differs from a dataset in listed places
/// ([`NetworkPatchBuilder`]).
pub struct NetworkPatch {
    base: Arc<TopologyBundle>,
    topology: Arc<TopologyBundle>,
    /// Edges with changed attributes, flags or rules, sorted.
    edges: Vec<u32>,
    turns_changed: bool,
    /// Sorted by edge.
    adjustments: Vec<EdgeAdjustment>,
}

impl NetworkPatch {
    /// The changed network.
    pub fn topology(&self) -> &Arc<TopologyBundle> {
        &self.topology
    }

    /// Whether the turn restrictions differ.
    pub fn turns_changed(&self) -> bool {
        self.turns_changed
    }

    /// Edges with changed attributes, flags or rules, sorted.
    pub fn edges(&self) -> &[u32] {
        &self.edges
    }

    pub fn adjustments(&self) -> &[EdgeAdjustment] {
        &self.adjustments
    }

    pub fn is_empty(&self) -> bool {
        self.edges.is_empty() && !self.turns_changed && self.adjustments.is_empty()
    }

    /// The same factors over the changed topology, for an engine that was
    /// compiled on it (a profile that the base does not have).
    pub fn adjustments_only(&self) -> Self {
        Self {
            base: self.topology.clone(),
            topology: self.topology.clone(),
            edges: Vec::new(),
            turns_changed: false,
            adjustments: self.adjustments.clone(),
        }
    }
}

/// How an engine was made for a patch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PatchPreparation {
    /// No cost changed for the profile; the base engine's arrays serve.
    Shared,
    /// Arrays and weights were changed in place.
    Patched,
    /// The search arrays were built again, because an edge or a turn opened.
    RebuiltArrays,
    /// The hierarchy was customized in full, because many edges changed.
    Customized,
}

/// What a network patch did to one engine.
#[derive(Debug, Clone, Copy, serde::Serialize)]
pub struct PatchReport {
    pub preparation: PatchPreparation,
    /// Edges with another cost or travel time for the profile.
    pub changed_edges: usize,
    pub closed_edges: usize,
    pub opened_edges: usize,
    /// An estimate of the memory that only this engine uses.
    pub private_bytes: usize,
    pub prepare_ms: f64,
}

impl PreparedRoutingEngine {
    /// The patch this engine was made for.
    pub fn patch_report(&self) -> Option<&PatchReport> {
        self.patch.as_ref()
    }

    /// The engine of `profile` on the network of `patch`. `self` must be an
    /// engine of the same profile on the base network of the patch.
    pub fn with_network_patch(
        &self,
        profile: &ProfileDocument,
        patch: &NetworkPatch,
    ) -> Result<Self> {
        self.with_network_patch_up_to(
            profile,
            patch,
            self.topology.edge_count() / RECUSTOMIZE_SHARE,
        )
    }

    /// Small test networks would always customize in full.
    #[cfg(test)]
    fn patched_for_test(&self, profile: &ProfileDocument, patch: &NetworkPatch) -> Result<Self> {
        self.with_network_patch_up_to(profile, patch, usize::MAX)
    }

    /// Customizes the hierarchy in full when more than `partial_limit` edges
    /// change.
    fn with_network_patch_up_to(
        &self,
        profile: &ProfileDocument,
        patch: &NetworkPatch,
        partial_limit: usize,
    ) -> Result<Self> {
        let started = std::time::Instant::now();
        if !Arc::ptr_eq(&patch.base, &self.topology) {
            bail!("the network patch belongs to another dataset");
        }
        let (metrics, recosted) = patched_metrics(&self.metrics, profile, patch)?;
        self.with_recosted_edges(
            patch.topology.clone(),
            Arc::new(metrics),
            &recosted,
            patch.turns_changed,
            partial_limit,
            started,
        )
    }

    /// Whether a change of this many edges keeps most of the hierarchy.
    pub(crate) fn patches_hierarchy(&self, changed_edges: usize) -> bool {
        changed_edges <= self.topology.edge_count() / RECUSTOMIZE_SHARE
    }

    /// The engine of `metrics` on `topology`, which differ from those of
    /// `self` at `edges` (sorted) and, with `turns_changed`, in the turn
    /// restrictions. For metrics that another step made, such as the speeds
    /// of a departure bucket on a changed network.
    pub(crate) fn with_changed_edges(
        &self,
        topology: Arc<TopologyBundle>,
        metrics: Arc<CompiledProfileBundle>,
        edges: &[u32],
        turns_changed: bool,
    ) -> Result<Self> {
        let started = std::time::Instant::now();
        let recosted = edges
            .iter()
            .map(|&edge| (edge, self.metrics.edge_metrics[edge as usize]))
            .collect::<Vec<_>>();
        let limit = self.topology.edge_count() / RECUSTOMIZE_SHARE;
        self.with_recosted_edges(topology, metrics, &recosted, turns_changed, limit, started)
    }

    /// `recosted` lists the edges that can differ, with their old metric.
    fn with_recosted_edges(
        &self,
        topology: Arc<TopologyBundle>,
        metrics: Arc<CompiledProfileBundle>,
        recosted: &[(u32, CompiledEdgeMetric)],
        turns_changed: bool,
        partial_limit: usize,
        started: std::time::Instant,
    ) -> Result<Self> {
        let mode_bit = metrics.mode.access_bit();
        register_topology(&topology);

        let base_graph = &self.default_routing_graph;
        let changes = GraphChanges::between(
            (self.topology.as_ref(), base_graph),
            (topology.as_ref(), metrics.as_ref()),
            recosted,
            turns_changed,
        );
        let mut preparation = PatchPreparation::Patched;
        let base_acceleration = base_graph.acceleration.as_ref();
        let mut transitions = touched_transitions(&topology, base_graph, &changes.changed);
        transitions.extend(changes.banned.iter().chain(&changes.allowed));

        let acceleration = match base_acceleration {
            None => None,
            Some(base) if changes.is_empty() => {
                let mut graph = base.patched(metrics.clone(), base.ranked.clone(), None);
                graph.patched_from = Some(PatchedFrom {
                    base: base.clone(),
                    topology: self.topology.clone(),
                    transitions: transitions.as_slice().into(),
                });
                Some(graph)
            }
            Some(base) if changes.changed.len() <= partial_limit => {
                let weights = recustomize_transitions(
                    &topology,
                    &metrics,
                    None,
                    base.source.as_ref(),
                    base.ranked.weight_columns(),
                    &transitions,
                );
                // Weights that do not fit leave the engine on exact search, as
                // a full customization does.
                (!weights.overflow).then(|| {
                    base.patched(
                        metrics.clone(),
                        base.ranked.with_weights(weights.upward, weights.downward),
                        Some(PatchedFrom {
                            base: base.clone(),
                            topology: self.topology.clone(),
                            transitions: transitions.as_slice().into(),
                        }),
                    )
                })
            }
            Some(base) => {
                preparation = PatchPreparation::Customized;
                let weights =
                    customize_loaded_metrics(&topology, &metrics, Some(base.source.as_ref()), None);
                build_acceleration_graph(
                    metrics.clone(),
                    weights,
                    Some(base.source.clone()),
                    topology.edge_count(),
                )?
            }
        };

        let mut private_bytes = 0;
        let mut graph = if changes.is_empty() {
            preparation = PatchPreparation::Shared;
            base_graph.clone()
        } else {
            let patched = changes
                .opens_nothing()
                .then(|| base_graph.patched(&topology, &metrics, &changes))
                .flatten();
            match patched {
                Some((graph, bytes)) => {
                    private_bytes += bytes;
                    graph
                }
                None => {
                    if preparation == PatchPreparation::Patched {
                        preparation = PatchPreparation::RebuiltArrays;
                    }
                    let (graph, bytes) =
                        base_graph.rebuilt_for_patch(&topology, &metrics, &changes)?;
                    private_bytes += bytes;
                    graph
                }
            }
        };
        if changes.sequences_changed {
            let options = RoutingGraphBuildOptions::default();
            graph.set_restriction_sequences(
                &StaticRestrictions::collect(&topology, mode_bit, options).sequences,
            );
        }
        private_bytes += match preparation {
            PatchPreparation::Shared => 0,
            PatchPreparation::Customized => base_acceleration.map_or(0, |base| {
                (base.source.upward_head.len() + base.source.downward_tail.len()) * 4
            }),
            // A changed weight dirties a page; arcs of one edge lie close.
            _ => transitions.len() * 3 * 4096,
        };
        graph.acceleration = acceleration.map(Arc::new);
        let report = PatchReport {
            preparation,
            changed_edges: changes.changed.len(),
            closed_edges: changes.closed.len(),
            opened_edges: changes.opened.len(),
            private_bytes,
            prepare_ms: started.elapsed().as_secs_f64() * 1000.0,
        };
        tracing::debug!(?report, profile = %metrics.profile_id, "network patch applied");
        let mut engine = Self::assemble(topology, metrics, graph, true);
        engine.patch = Some(report);
        Ok(engine)
    }
}

/// What differs between the search graph of the base and the one of a patch.
pub(crate) struct GraphChanges {
    /// Edges whose entry cost, travel time or turn costs changed, sorted.
    pub(crate) changed: Vec<u32>,
    pub(crate) closed: Vec<u32>,
    pub(crate) opened: Vec<u32>,
    /// Pairwise turns that became forbidden or allowed.
    pub(crate) banned: Vec<(u32, u32)>,
    pub(crate) allowed: Vec<(u32, u32)>,
    pub(crate) sequences_changed: bool,
}

impl GraphChanges {
    fn between(
        (base_topology, base_graph): (&TopologyBundle, &RoutingGraph),
        (topology, metrics): (&TopologyBundle, &CompiledProfileBundle),
        recosted: &[(u32, CompiledEdgeMetric)],
        turns_changed: bool,
    ) -> Self {
        let mode_bit = metrics.mode.access_bit();
        let turn_flags = EDGE_FLAG_ROUNDABOUT | EDGE_FLAG_TARGET_TRAFFIC_SIGNAL;
        let mut changes = Self {
            changed: Vec::new(),
            closed: Vec::new(),
            opened: Vec::new(),
            banned: Vec::new(),
            allowed: Vec::new(),
            sequences_changed: false,
        };
        for &(edge, old_metric) in recosted {
            let index = edge as usize;
            let old = base_graph.edge_costs[index];
            let new = static_edge_cost(topology, metrics, index, mode_bit);
            let (old_edge, new_edge) = (
                base_topology.routing_edge(index),
                topology.routing_edge(index),
            );
            let limited = |topology: &TopologyBundle| {
                topology
                    .edge_profile(index)
                    .destination_only
                    .contains(mode_bit)
            };
            let old_time = old_metric.travel_time_s().map(f64::to_bits);
            let new_time = metrics.edge_metrics[index]
                .travel_time_s()
                .map(f64::to_bits);
            let usable = old.is_finite() || new.is_finite();
            if !usable
                || (old.to_bits() == new.to_bits()
                    && old_time == new_time
                    && limited(base_topology) == limited(topology)
                    && old_edge.flags & turn_flags == new_edge.flags & turn_flags)
            {
                continue;
            }
            changes.changed.push(edge);
            match (old.is_finite(), new.is_finite()) {
                (true, false) => changes.closed.push(edge),
                (false, true) => changes.opened.push(edge),
                _ => {}
            }
        }
        if turns_changed {
            let options = RoutingGraphBuildOptions::default();
            let collect = |topology| {
                let mut restrictions = StaticRestrictions::collect(topology, mode_bit, options);
                restrictions.pairs.sort_unstable();
                restrictions.pairs.dedup();
                restrictions
            };
            let (old, new) = (collect(base_topology), collect(topology));
            let missing = |from: &[(u32, u32)], list: &[(u32, u32)]| {
                list.iter()
                    .copied()
                    .filter(|pair| from.binary_search(pair).is_err())
                    .collect::<Vec<_>>()
            };
            changes.banned = missing(&old.pairs, &new.pairs);
            changes.allowed = missing(&new.pairs, &old.pairs);
            changes.sequences_changed = old.sequences != new.sequences;
        }
        changes
    }

    /// Whether the search arrays and the weights of the base still serve.
    fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.banned.is_empty() && self.allowed.is_empty()
    }

    fn opens_nothing(&self) -> bool {
        self.opened.is_empty() && self.allowed.is_empty()
    }
}

/// The cost of a fresh static graph for an edge; infinite when closed.
pub(crate) fn static_edge_cost(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    edge: usize,
    mode_bit: u16,
) -> f64 {
    let metric = &metrics.edge_metrics[edge];
    match (metric.generalized_cost(), metric.travel_time_s()) {
        (Some(cost), Some(_))
            if netweevil_profile::is_statically_usable(topology, edge, mode_bit) =>
        {
            cost
        }
        _ => f64::INFINITY,
    }
}

/// The metrics of `base` on the network of `patch`, and the edges that were
/// compiled again or adjusted with their old metric.
fn patched_metrics(
    base: &CompiledProfileBundle,
    profile: &ProfileDocument,
    patch: &NetworkPatch,
) -> Result<(CompiledProfileBundle, Vec<(u32, CompiledEdgeMetric)>)> {
    let mode_bit = base.mode.access_bit();
    let mut edges = patch.edges.clone();
    edges.extend(
        patch
            .adjustments
            .iter()
            .filter(|adjustment| adjustment.applies_to(mode_bit))
            .map(|adjustment| adjustment.edge),
    );
    edges.sort_unstable();
    edges.dedup();
    // What was computed from the base metrics and network does not belong to
    // the patch, also when no metric changes.
    let mut metrics = base.clone();
    metrics.stored_routing_graph = None;
    crate::vehicle::clear_acceleration_weights(&mut metrics);
    metrics.metric_key = netweevil_core::fresh_metric_key();
    if edges.is_empty() {
        return Ok((metrics, Vec::new()));
    }
    let edge_count = patch.topology.edge_count();
    let mut compiled = compile_profile_edges(profile, &patch.topology, &edges)?;
    for (name, _) in &compiled.components {
        if !metrics.components.iter().any(|known| known.name == *name) {
            // A facility that no edge of the dataset had so far.
            metrics
                .components
                .push(netweevil_core::CompiledCostComponent {
                    name: name.clone(),
                    weight: 0.0,
                    edge_values: netweevil_core::Column::share(vec![0.0; edge_count]),
                    scales_with_travel_time: false,
                    overlay_name: None,
                    invert_overlay: false,
                });
        }
    }
    let component_rows = metrics
        .components
        .iter()
        .map(|known| {
            compiled
                .components
                .iter()
                .position(|(name, _)| *name == known.name)
        })
        .collect::<Vec<_>>();

    for adjustment in &patch.adjustments {
        if !adjustment.applies_to(mode_bit) {
            continue;
        }
        let position = edges
            .binary_search(&adjustment.edge)
            .expect("adjusted edges are listed");
        // An edge that only the profile's vehicle may not use keeps its
        // values in the exclusion table.
        let excluded = compiled.vehicle.position(adjustment.edge as usize);
        let (time, cost) = match excluded {
            Some(row) => (
                Some(compiled.vehicle.travel_time_s[row]),
                Some(compiled.vehicle.generalized_cost[row]),
            ),
            None => (
                compiled.metrics[position].travel_time_s(),
                compiled.metrics[position].generalized_cost(),
            ),
        };
        let (Some(time), Some(mut cost)) = (time, cost) else {
            continue;
        };
        let speed_factor = adjustment.speed_factor
            * adjustment.traffic_speed_kph.map_or(1.0, |speed| {
                crate::traffic::profile_speed_ratio(
                    &patch.topology,
                    base.mode,
                    adjustment.edge as usize,
                    time,
                    speed,
                )
            });
        let new_time = (time / speed_factor + adjustment.add_time_s).max(0.0);
        cost += (new_time - time) * base.turn_costs.cost_time_weight;
        for (component, row) in metrics.components.iter().zip(&component_rows) {
            let Some(row) = row.filter(|_| component.scales_with_travel_time) else {
                continue;
            };
            let value = match excluded {
                Some(at) => &mut compiled.vehicle.component_values[row][at],
                None => &mut compiled.components[row].1[position],
            };
            let scaled = f64::from(*value) / speed_factor;
            let multiplier = if component.overlay_name.is_some() && !component.invert_overlay {
                0.0
            } else {
                1.0
            };
            cost += component.weight * (scaled - f64::from(*value)) * multiplier;
            *value = scaled as f32;
        }
        cost = (cost * adjustment.cost_factor + adjustment.add_cost).max(0.0);
        match excluded {
            Some(row) => {
                compiled.vehicle.travel_time_s[row] = new_time;
                compiled.vehicle.generalized_cost[row] = cost;
            }
            None => {
                compiled.metrics[position] = CompiledEdgeMetric::new(Some(new_time), Some(cost));
            }
        }
    }

    let mut edge_metrics = base.edge_metrics.private_copy();
    let mut old = Vec::with_capacity(edges.len());
    for (&edge, &metric) in edges.iter().zip(&compiled.metrics) {
        old.push((edge, edge_metrics[edge as usize]));
        edge_metrics[edge as usize] = metric;
    }
    metrics.edge_metrics = edge_metrics.freeze();
    for (component, row) in metrics.components.iter_mut().zip(&component_rows) {
        let values = row.map(|row| compiled.components[row].1.as_slice());
        let value = |position: usize| values.map_or(0.0, |values| values[position]);
        let differs = edges
            .iter()
            .enumerate()
            .any(|(position, &edge)| component.edge_values[edge as usize] != value(position));
        if differs {
            let mut column = component.edge_values.private_copy();
            for (position, &edge) in edges.iter().enumerate() {
                column[edge as usize] = value(position);
            }
            component.edge_values = column.freeze();
        }
    }
    merge_vehicle_exclusions(&mut metrics, &edges, &compiled.vehicle, &component_rows);
    merge_temporal_rules(&mut metrics, &edges, compiled.temporal);
    Ok((metrics, old))
}

fn merge_vehicle_exclusions(
    metrics: &mut CompiledProfileBundle,
    edges: &[u32],
    compiled: &netweevil_core::CompiledVehicleExclusions,
    component_rows: &[Option<usize>],
) {
    let component_count = metrics.components.len();
    let base = &metrics.vehicle;
    if compiled.is_empty()
        && base.component_values.len() == component_count
        && edges
            .iter()
            .all(|&edge| base.position(edge as usize).is_none())
    {
        return;
    }
    // `(edge, time, cost, component values)` of both tables, by edge.
    let mut rows = Vec::with_capacity(base.edges.len() + compiled.edges.len());
    for (row, &edge) in base.edges.iter().enumerate() {
        if edges.binary_search(&edge).is_err() {
            let values = (0..component_count)
                .map(|component| {
                    base.component_values
                        .get(component)
                        .map_or(0.0, |values| values[row])
                })
                .collect::<Vec<_>>();
            rows.push((
                edge,
                base.travel_time_s[row],
                base.generalized_cost[row],
                values,
            ));
        }
    }
    for (row, &edge) in compiled.edges.iter().enumerate() {
        let values = component_rows
            .iter()
            .map(|known| known.map_or(0.0, |known| compiled.component_values[known][row]))
            .collect::<Vec<_>>();
        rows.push((
            edge,
            compiled.travel_time_s[row],
            compiled.generalized_cost[row],
            values,
        ));
    }
    rows.sort_by_key(|row| row.0);
    metrics.vehicle = netweevil_core::CompiledVehicleExclusions {
        vehicle: base.vehicle,
        edges: rows.iter().map(|row| row.0).collect(),
        travel_time_s: rows.iter().map(|row| row.1).collect(),
        generalized_cost: rows.iter().map(|row| row.2).collect(),
        component_values: (0..component_count)
            .map(|component| rows.iter().map(|row| row.3[component]).collect())
            .collect(),
    };
}

fn merge_temporal_rules(
    metrics: &mut CompiledProfileBundle,
    edges: &[u32],
    compiled: netweevil_core::CompiledTemporalRules,
) {
    let rules = &mut metrics.temporal.rules;
    if compiled.is_empty()
        && edges
            .iter()
            .all(|edge| rules.edges.binary_search(edge).is_err())
    {
        return;
    }
    let first = rules.rule_sets.len() as u32;
    let mut entries = rules
        .edges
        .iter()
        .zip(&rules.edge_rule_sets)
        .filter(|(edge, _)| edges.binary_search(edge).is_err())
        .map(|(&edge, &set)| (edge, set))
        .chain(
            compiled
                .edges
                .iter()
                .zip(&compiled.edge_rule_sets)
                .map(|(&edge, &set)| (edge, first + set)),
        )
        .collect::<Vec<_>>();
    entries.sort_unstable();
    rules.rule_sets.extend(compiled.rule_sets);
    (rules.edges, rules.edge_rule_sets) = entries.into_iter().unzip();
}

#[cfg(test)]
mod tests;
