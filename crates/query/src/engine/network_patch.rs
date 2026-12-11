//! Engines for a changed network, made from the engine of the base network.
//!
//! A [`NetworkPatch`] lists what differs: attributes, flags and time rules
//! of edges, turn restrictions, factors on the metric, and with a
//! [`TopologyExtension`] new edges and nodes and edges with another shape.
//! Edge and node indexes stay those of the base, and new ones follow.
//! [`PreparedRoutingEngine::with_network_patch`] compiles the profile again
//! for the listed edges, changes the search graph in place
//! (`patched_graph`), re-customizes the hierarchy arcs that can reach a
//! change (`recustomize`) and gives new edges the highest ranks
//! (`new_states`). With many new edges it builds the hierarchy again
//! ([`NetworkPatch::set_hierarchy_builder`]). The result equals an engine
//! over a dataset with the same changes, and it costs time and memory for
//! the changes only as long as the base arrays are mapped files.

use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

use anyhow::{Result, bail};
use netweevil_core::{
    Approach, ApproachControl, CompiledEdgeMetric, CompiledProfileBundle,
    DatasetAccelerationBundle, EDGE_FLAG_JUNCTION_CONTROL, EDGE_FLAG_ROUNDABOUT,
    EDGE_FLAG_TARGET_TRAFFIC_SIGNAL, EdgeProfileAttributes, HierarchyExtension, JunctionTable,
    TemporalRule, TemporalRuleSet, TopologyBundle, TopologyExtension, TurnRestriction,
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
    /// A plan or a control at the end of the edge that a flag cannot say.
    /// [`EdgeEdit::set_approach`] keeps it and the flags together.
    junction: Option<Approach>,
}

impl EdgeEdit {
    /// An edge with nothing but a signal of the dataset at its end, if its
    /// flags say so.
    pub fn new(attributes: EdgeProfileAttributes, flags: u32, rules: Vec<TemporalRule>) -> Self {
        Self {
            attributes,
            flags,
            rules,
            junction: None,
        }
    }

    /// The control at the end of the edge: `None` when nothing is there.
    pub fn approach(&self) -> Option<Approach> {
        self.junction
            .clone()
            .or_else(|| approach_of_flags(self.flags))
    }

    /// Sets the control at the end of the edge.
    pub fn set_approach(&mut self, approach: Option<Approach>) {
        self.flags &= !(EDGE_FLAG_TARGET_TRAFFIC_SIGNAL | EDGE_FLAG_JUNCTION_CONTROL);
        let signal = |approach: &Approach| approach.control == ApproachControl::Signal;
        if approach.as_ref().is_some_and(signal) {
            self.flags |= EDGE_FLAG_TARGET_TRAFFIC_SIGNAL;
        }
        // A signal as the dataset knows it needs no entry.
        self.junction =
            approach.filter(|approach| *approach != Approach::new(ApproachControl::Signal));
        if self.junction.is_some() {
            self.flags |= EDGE_FLAG_JUNCTION_CONTROL;
        }
    }
}

fn approach_of_flags(flags: u32) -> Option<Approach> {
    (flags & EDGE_FLAG_TARGET_TRAFFIC_SIGNAL != 0).then(|| Approach::new(ApproachControl::Signal))
}

/// Collects the changes of a [`NetworkPatch`].
pub struct NetworkPatchBuilder {
    dataset: Arc<TopologyBundle>,
    /// The dataset with the extension, if there is one.
    base: Arc<TopologyBundle>,
    /// Edges whose shape, length or neighbours changed, sorted.
    reshaped: Vec<u32>,
    edits: BTreeMap<u32, EdgeEdit>,
    adjustments: Vec<EdgeAdjustment>,
    restrictions: Option<Vec<TurnRestriction>>,
}

impl NetworkPatchBuilder {
    pub fn new(base: Arc<TopologyBundle>) -> Self {
        Self {
            dataset: base.clone(),
            base,
            reshaped: Vec::new(),
            edits: BTreeMap::new(),
            adjustments: Vec::new(),
            restrictions: None,
        }
    }

    /// Collects changes on the network that `extension` makes of `base`.
    /// Edges of `extension` are edited like those of the dataset.
    pub fn extended(base: Arc<TopologyBundle>, extension: &TopologyExtension) -> Self {
        let mut builder = Self::new(base);
        if extension.is_empty() {
            return builder;
        }
        builder.base = Arc::new(builder.dataset.extended(extension));
        let mut reshaped = extension
            .remeasured
            .iter()
            .map(|(edge, _)| *edge)
            .chain(extension.shapes.edges.iter().map(|(edge, _)| *edge))
            .collect::<Vec<_>>();
        for (node, _) in &extension.moved_nodes {
            reshaped.extend_from_slice(builder.dataset.edges_from(*node));
            reshaped.extend_from_slice(builder.dataset.edges_into(*node));
        }
        reshaped.sort_unstable();
        reshaped.dedup();
        reshaped.retain(|edge| (*edge as usize) < builder.dataset.edge_count());
        builder.reshaped = reshaped;
        builder
    }

    /// The network that the changes apply to: the dataset with the
    /// extension.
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

    /// The adjustments of one edge so far.
    pub fn adjustments_of(&self, edge: u32) -> Vec<EdgeAdjustment> {
        let of_edge = |adjustment: &&EdgeAdjustment| adjustment.edge == edge;
        self.adjustments.iter().filter(of_edge).copied().collect()
    }

    /// The turn restrictions as they are now.
    pub fn turn_restrictions_now(&self) -> &[TurnRestriction] {
        self.restrictions
            .as_deref()
            .unwrap_or(&self.base.turn_restrictions)
    }

    /// The turn restrictions, for changes.
    pub fn turn_restrictions(&mut self) -> &mut Vec<TurnRestriction> {
        self.restrictions
            .get_or_insert_with(|| self.base.turn_restrictions.clone())
    }

    /// The control at the end of an edge: `None` when nothing is there.
    pub fn approach(&self, edge: u32) -> Option<Approach> {
        match self.edits.get(&edge) {
            Some(edit) => edit.approach(),
            None => approach_of_flags(self.base.routing_edge(edge as usize).flags),
        }
    }

    /// Sets the control at the end of an edge.
    pub fn set_approach(&mut self, edge: u32, approach: Option<Approach>) {
        self.edge(edge).set_approach(approach);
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
        let mut junctions = Vec::new();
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
            // An approach has a flag that no edge of the base has, so it is
            // always a change.
            junctions.extend(edit.junction.map(|approach| (edge, approach)));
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
        let mut edges = changes.iter().map(|&(edge, ..)| edge).collect::<Vec<_>>();
        edges.extend_from_slice(&self.reshaped);
        edges.extend(self.dataset.edge_count() as u32..edge_count as u32);
        edges.sort_unstable();
        edges.dedup();
        let turns_changed = restrictions.is_some();
        let topology = if changes.is_empty() && !turns_changed {
            base.clone()
        } else {
            let mut topology = TopologyBundle::clone(&base);
            if !changes.is_empty() {
                topology.edge_layers.patch_edges(&changes);
            }
            if !junctions.is_empty() {
                topology.edge_layers.junctions = Some(Arc::new(JunctionTable::new(junctions)));
            }
            topology.temporal_rule_sets.extend(rule_sets);
            if let Some(restrictions) = restrictions {
                topology.turn_restrictions = restrictions;
            }
            Arc::new(topology)
        };
        Ok(NetworkPatch {
            base: self.dataset,
            topology,
            edges,
            reshaped: self.reshaped,
            new_states: OnceLock::new(),
            hierarchy_builder: None,
            turns_changed,
            adjustments,
        })
    }
}

fn base_edit(base: &TopologyBundle, edge: u32) -> EdgeEdit {
    let routing = base.routing_edge(edge as usize);
    let rules = routing
        .temporal_rule_id()
        .and_then(|id| base.temporal_rule_sets.get(id as usize))
        .map(|set| set.rules.clone());
    EdgeEdit::new(
        base.edge_profile(edge as usize),
        routing.flags,
        rules.unwrap_or_default(),
    )
}

/// A network that differs from a dataset in listed places
/// ([`NetworkPatchBuilder`]).
pub struct NetworkPatch {
    base: Arc<TopologyBundle>,
    topology: Arc<TopologyBundle>,
    /// Edges with changed attributes, flags, rules or shape, and new edges,
    /// sorted.
    edges: Vec<u32>,
    /// Edges of the base with another shape, sorted.
    reshaped: Vec<u32>,
    turns_changed: bool,
    /// Sorted by edge.
    adjustments: Vec<EdgeAdjustment>,
    /// The hierarchy of the base, by its key, with states for the new edges.
    /// All profiles of a dataset share the hierarchy.
    new_states: OnceLock<(u64, NewStates)>,
    /// Builds a hierarchy for the extended network, see
    /// [`NetworkPatch::set_hierarchy_builder`].
    hierarchy_builder: Option<HierarchyBuilder>,
}

/// Makes the hierarchy of a network from the one of the dataset, whose
/// edges are the first ones of the network.
pub type HierarchyBuilder =
    fn(&TopologyBundle, &DatasetAccelerationBundle) -> Result<DatasetAccelerationBundle>;

/// How the hierarchy gets the new edges of a patch.
#[derive(Clone)]
enum NewStates {
    /// The patch has no new edges.
    None,
    /// They stand above the hierarchy of the dataset, whose weights serve.
    Above(Arc<HierarchyExtension>),
    /// A hierarchy of their own, whose weights are all computed.
    Rebuilt(Arc<DatasetAccelerationBundle>),
    /// There is no hierarchy for them; the searches are exact without it.
    Missing,
}

/// New edges above which a hierarchy is built for them. All new edges above
/// the hierarchy have arcs to each other, so their cost grows with the
/// square of their number, and the cost of a build with the dataset.
fn new_edges_above(edge_count: usize) -> usize {
    ((edge_count as f64).sqrt() / 2.0) as usize
}

impl NetworkPatch {
    /// The network that the changes apply to.
    pub fn base(&self) -> &Arc<TopologyBundle> {
        &self.base
    }

    /// The changed network.
    pub fn topology(&self) -> &Arc<TopologyBundle> {
        &self.topology
    }

    /// Whether the turn restrictions differ.
    pub fn turns_changed(&self) -> bool {
        self.turns_changed
    }

    /// Edges with changed attributes, flags, rules or shape, and new edges,
    /// sorted.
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
            reshaped: Vec::new(),
            turns_changed: false,
            adjustments: self.adjustments.clone(),
            new_states: OnceLock::new(),
            hierarchy_builder: None,
        }
    }

    /// Index of the first edge that the base does not have.
    pub fn first_new_edge(&self) -> u32 {
        self.base.edge_count() as u32
    }

    /// Whether the network has nodes or edges that the base does not have.
    pub fn extends_network(&self) -> bool {
        self.topology.edge_count() != self.base.edge_count()
            || self.topology.nodes.len() != self.base.nodes.len()
    }

    /// Sets what builds the hierarchy of a network with many new edges.
    /// Without it, all new edges stand above the hierarchy of the dataset.
    pub fn set_hierarchy_builder(&mut self, builder: HierarchyBuilder) {
        self.hierarchy_builder = Some(builder);
    }

    /// The hierarchy `source` of the dataset with states for the new edges.
    fn extended_hierarchy(&self, source: &Arc<DatasetAccelerationBundle>) -> NewStates {
        let new_edges = self.topology.edge_count() - self.base.edge_count();
        if new_edges == 0 {
            return NewStates::None;
        }
        let rebuild = || match self
            .hierarchy_builder
            .map(|build| build(&self.topology, source))
        {
            Some(Ok(hierarchy)) => NewStates::Rebuilt(Arc::new(hierarchy)),
            Some(Err(error)) => {
                tracing::warn!(%error, "no hierarchy for the changed network");
                NewStates::Missing
            }
            None => NewStates::Missing,
        };
        let build = || {
            if self.hierarchy_builder.is_some()
                && new_edges > new_edges_above(self.base.edge_count())
            {
                return rebuild();
            }
            let first = self.first_new_edge();
            let topology = &self.topology;
            let known = |edges: &[u32]| {
                edges
                    .iter()
                    .copied()
                    .filter(|&edge| edge < first && !topology.edge_is_deleted(edge as usize))
                    .collect::<Vec<_>>()
            };
            let links = (first as usize..topology.edge_count())
                .map(|edge| {
                    let from = topology.routing_edge(edge).from.0;
                    (
                        known(topology.edges_into(from)),
                        known(topology.edges_after(edge)),
                    )
                })
                .collect::<Vec<_>>();
            match HierarchyExtension::new(source, &links) {
                Some(extension) => NewStates::Above(Arc::new(extension)),
                // There is no room for them in the arrays.
                None => rebuild(),
            }
        };
        let (key, extension) = self
            .new_states
            .get_or_init(|| (source.hierarchy_key, build()));
        if *key == source.hierarchy_key {
            extension.clone()
        } else {
            build()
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
    /// The search arrays were built again, because many edges or turns
    /// opened.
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
            Some(patch),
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
    /// of a departure bucket on a changed network. `topology` has the edges
    /// and nodes of `self`; a network with new edges takes
    /// [`Self::with_network_patch`].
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
        if topology.edge_count() != self.topology.edge_count() {
            bail!("the changed network has other edges");
        }
        self.with_recosted_edges(
            topology,
            metrics,
            &recosted,
            turns_changed,
            None,
            limit,
            started,
        )
    }

    /// `recosted` lists the edges that can differ, with their old metric.
    /// `patch` has the new and reshaped edges, if there are any.
    #[allow(clippy::too_many_arguments)]
    fn with_recosted_edges(
        &self,
        topology: Arc<TopologyBundle>,
        metrics: Arc<CompiledProfileBundle>,
        recosted: &[(u32, CompiledEdgeMetric)],
        turns_changed: bool,
        patch: Option<&NetworkPatch>,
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
            patch.map_or(&[][..], |patch| &patch.reshaped),
        );
        let extends = patch.is_some_and(NetworkPatch::extends_network);
        let first_new_edge =
            patch.map_or(topology.edge_count() as u32, NetworkPatch::first_new_edge);
        // The arrays and the weights of the base still serve.
        let shared = changes.is_empty() && !extends;
        let mut preparation = PatchPreparation::Patched;
        let base_acceleration = base_graph.acceleration.as_ref();
        // Turns into and out of new edges belong to the new states.
        let known = changes
            .changed
            .partition_point(|&edge| edge < first_new_edge);
        let mut transitions = touched_transitions(&topology, base_graph, &changes.changed[..known]);
        transitions.extend(changes.banned.iter().chain(&changes.allowed));

        let new_states = match (base_acceleration, patch) {
            (Some(base), Some(patch)) => patch.extended_hierarchy(&base.source),
            _ => NewStates::None,
        };
        let rebuilt = matches!(new_states, NewStates::Rebuilt(_));
        let above = match &new_states {
            NewStates::Above(extension) => Some(extension.clone()),
            _ => None,
        };
        let acceleration = match (base_acceleration, &new_states) {
            (None, _) | (_, NewStates::Missing) => None,
            (Some(base), NewStates::None) if changes.is_empty() => {
                let mut graph =
                    base.patched(base.source.clone(), metrics.clone(), base.ranked.clone());
                graph.patched_from = Some(PatchedFrom {
                    base: base.clone(),
                    topology: self.topology.clone(),
                    transitions: transitions.as_slice().into(),
                    new_states: None,
                });
                Some(graph)
            }
            (Some(base), _) if !rebuilt && changes.changed.len() <= partial_limit => {
                let from = PatchedFrom {
                    base: base.clone(),
                    topology: self.topology.clone(),
                    transitions: transitions.as_slice().into(),
                    new_states: above,
                };
                // Weights that do not fit leave the engine on exact search, as
                // a full customization does.
                from.weights(&topology, &metrics, None, base.ranked.weight_columns())
                    .map(|(upward, downward)| {
                        let source = from.hierarchy().clone();
                        let ranked = RankedCch::new(source.clone(), upward, downward);
                        let mut graph = base.patched(source, metrics.clone(), ranked);
                        graph.patched_from = Some(from);
                        graph
                    })
            }
            (Some(base), new_states) => {
                preparation = PatchPreparation::Customized;
                let source = match new_states {
                    NewStates::Above(extension) => extension.hierarchy.clone(),
                    NewStates::Rebuilt(hierarchy) => hierarchy.clone(),
                    _ => base.source.clone(),
                };
                let weights =
                    customize_loaded_metrics(&topology, &metrics, Some(source.as_ref()), None);
                build_acceleration_graph(
                    metrics.clone(),
                    weights,
                    Some(source),
                    topology.edge_count(),
                )?
            }
        };

        let mut private_bytes = 0;
        let mut graph = if shared {
            preparation = PatchPreparation::Shared;
            base_graph.clone()
        } else {
            let patched = (changes.opened.len() + changes.allowed.len() <= partial_limit)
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
            PatchPreparation::Customized => {
                let arcs = |source: &DatasetAccelerationBundle| {
                    (source.upward_head.len() + source.downward_tail.len()) * 4
                };
                match &new_states {
                    // Its arcs and weights, and its offsets and order.
                    NewStates::Rebuilt(hierarchy) => {
                        arcs(hierarchy) * 5 / 2 + hierarchy.state_count() * 20
                    }
                    _ => base_acceleration.map_or(0, |base| arcs(&base.source)),
                }
            }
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
    /// Changed edges with another shape, sorted.
    pub(crate) reshaped: Vec<u32>,
    /// Every pairwise turn that is forbidden now, sorted, if an edge or a
    /// turn opens.
    pub(crate) forbidden: Vec<(u32, u32)>,
}

impl GraphChanges {
    fn between(
        (base_topology, base_graph): (&TopologyBundle, &RoutingGraph),
        (topology, metrics): (&TopologyBundle, &CompiledProfileBundle),
        recosted: &[(u32, CompiledEdgeMetric)],
        turns_changed: bool,
        reshaped_edges: &[u32],
    ) -> Self {
        let mode_bit = metrics.mode.access_bit();
        let turn_flags =
            EDGE_FLAG_ROUNDABOUT | EDGE_FLAG_TARGET_TRAFFIC_SIGNAL | EDGE_FLAG_JUNCTION_CONTROL;
        let mut changes = Self {
            changed: Vec::new(),
            closed: Vec::new(),
            opened: Vec::new(),
            banned: Vec::new(),
            allowed: Vec::new(),
            sequences_changed: false,
            reshaped: Vec::new(),
            forbidden: Vec::new(),
        };
        for &(edge, old_metric) in recosted {
            let index = edge as usize;
            let new = static_edge_cost(topology, metrics, index, mode_bit);
            if index >= base_graph.edge_costs.len() {
                if new.is_finite() {
                    changes.changed.push(edge);
                    changes.opened.push(edge);
                }
                continue;
            }
            let old = base_graph.edge_costs[index];
            let reshaped = reshaped_edges.binary_search(&edge).is_ok();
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
                || (!reshaped
                    && old.to_bits() == new.to_bits()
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
                (true, true) if reshaped => changes.reshaped.push(edge),
                _ => {}
            }
        }
        let collect = |topology| {
            let options = RoutingGraphBuildOptions::default();
            let mut restrictions = StaticRestrictions::collect(topology, mode_bit, options);
            restrictions.pairs.sort_unstable();
            restrictions.pairs.dedup();
            restrictions
        };
        if turns_changed {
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
            changes.forbidden = new.pairs;
        } else if !changes.opened.is_empty() {
            changes.forbidden = collect(topology).pairs;
        }
        changes
    }

    /// Whether no cost and no turn changed.
    fn is_empty(&self) -> bool {
        self.changed.is_empty() && self.banned.is_empty() && self.allowed.is_empty()
    }

    /// The snapping index of the base without the closed edges and with the
    /// opened and reshaped ones.
    pub(super) fn spatial_index(
        &self,
        base: &Arc<crate::edge_spatial_index::EdgeSpatialIndex>,
        topology: &TopologyBundle,
    ) -> Arc<crate::edge_spatial_index::EdgeSpatialIndex> {
        if self.closed.is_empty() && self.opened.is_empty() && self.reshaped.is_empty() {
            return base.clone();
        }
        let mut placed = [self.opened.as_slice(), &self.reshaped].concat();
        placed.sort_unstable();
        Arc::new(base.patched(topology, self.closed.clone(), placed))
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
    let new_edges = edge_count - base.edge_metrics.len();
    let mut compiled = compile_profile_edges(profile, &patch.topology, &edges)?;
    for (name, _) in &compiled.components {
        if !metrics.components.iter().any(|known| known.name == *name) {
            // A facility that no edge of the dataset had so far.
            metrics
                .components
                .push(netweevil_core::CompiledCostComponent {
                    name: name.clone(),
                    weight: 0.0,
                    edge_values: netweevil_core::Column::share(vec![0.0; edge_count - new_edges]),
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

    let closed = CompiledEdgeMetric::new(None, None);
    let mut edge_metrics = base.edge_metrics.private_copy_with_room(new_edges);
    edge_metrics.extend_from_slice(&vec![closed; new_edges]);
    let mut old = Vec::with_capacity(edges.len());
    for (&edge, &metric) in edges.iter().zip(&compiled.metrics) {
        old.push((edge, edge_metrics[edge as usize]));
        edge_metrics[edge as usize] = metric;
    }
    metrics.edge_metrics = edge_metrics.freeze();
    for (component, row) in metrics.components.iter_mut().zip(&component_rows) {
        let values = row.map(|row| compiled.components[row].1.as_slice());
        let value = |position: usize| values.map_or(0.0, |values| values[position]);
        let differs = new_edges > 0
            || edges
                .iter()
                .enumerate()
                .any(|(position, &edge)| component.edge_values[edge as usize] != value(position));
        if differs {
            let mut column = component.edge_values.private_copy_with_room(new_edges);
            column.extend_from_slice(&vec![0.0; new_edges]);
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
