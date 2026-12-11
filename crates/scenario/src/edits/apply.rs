//! The attribute side of network edits: what each event does to the edges,
//! the adjustments and the turn restrictions of the patch.
//!
//! An edge that a change makes and takes away again never reaches the
//! engines. It has a stand-in id above [`STAND_IN`] while the events of the
//! change run, so that later events can still copy from it.

use std::collections::BTreeMap;
use std::sync::Arc;

use netweevil_core::{
    AccessMask, Approach, ApproachControl, EDGE_FLAG_DELETED, EdgeGuidance, EdgeId, EdgeNameBundle,
    TopologyBundle, TopologyExtension, TurnRestriction, TurnRestrictionKind,
};
use netweevil_ingest::network_edit::{GroundHeights, GuidanceText};
use netweevil_query::{EdgeAdjustment, EdgeEdit};
use rustc_hash::{FxHashMap, FxHashSet};

use super::draft::{Draft, DraftEdge, Event, Guidance, Made, Piece};
use super::evaluate::{OperationReport, evaluate, find_made};
use super::ops::{CostValues, Operation, TurnRule};
use crate::street::{Evaluator, StreetChange};
use crate::{ChangeKind, Result, ScenarioError, Selector};

/// Stand-in ids count down from here.
const STAND_IN: u32 = u32::MAX - 1;

/// The geometry of all network edits of a scenario, evaluated.
#[derive(Default)]
pub(crate) struct Edited {
    base_edges: u32,
    /// Final id of each new edge, or its stand-in.
    ids: Vec<u32>,
    /// The entry of `edges` of each final id.
    finals: Vec<u32>,
    edges: Vec<DraftEdge>,
    /// Twins that edges of the dataset got.
    twins: FxHashMap<u32, u32>,
    refs: FxHashMap<String, Vec<Made>>,
    events: Vec<Vec<(usize, Event)>>,
    guidance: Vec<GuidanceText>,
    /// Nodes of the dataset that have another position.
    pub(crate) moved: Vec<u32>,
    /// Nodes that got or lost traffic lights.
    pub(crate) signals: FxHashMap<u32, bool>,
    /// OSM tags of new streets by their way id.
    pub(crate) way_tags: FxHashMap<i64, BTreeMap<String, String>>,
    /// Edges that a new street was made with, in the order of its line, and
    /// whether they run against it.
    pub(crate) way_edges: BTreeMap<i64, Vec<(u32, bool)>>,
    /// What took the place of an edge, after all changes.
    pub(crate) pieces: FxHashMap<u32, Vec<u32>>,
    pub(crate) names: Vec<String>,
    pub(crate) reports: Vec<OperationReport>,
}

/// Evaluates the geometry of `changes`. `reverse` lists edges that need an
/// opposite edge before a change runs.
pub(crate) fn edited(
    base: &Arc<TopologyBundle>,
    heights: Option<GroundHeights<'_>>,
    dataset_names: u32,
    changes: &[StreetChange],
    reverse: &[(usize, Vec<u32>)],
) -> Result<(TopologyExtension, Edited)> {
    let mut draft = Draft::new(base, heights, dataset_names);
    let mut reports = Vec::new();
    for (index, change) in changes.iter().enumerate() {
        draft.change = index;
        draft.operation = 0;
        for &edge in reverse
            .iter()
            .filter(|(at, _)| *at == index)
            .flat_map(|(_, edges)| edges)
        {
            // Two edges of one street can ask for the same thing.
            if draft.twin(edge).is_none() {
                draft.add_reverse(edge, true);
            }
        }
        let ChangeKind::NetworkEdit(edit) = &change.kind else {
            continue;
        };
        for (number, value) in edit.operations.iter().enumerate() {
            draft.operation = number + 1;
            let id = value.get("id").and_then(|id| id.as_str());
            let report = Operation::from_value(value)
                .and_then(|operation| evaluate(&mut draft, &operation, &change.origin))
                .map_err(|error| error.at_operation(&change.origin, number + 1, id))?;
            reports.push(report);
        }
    }
    let (extension, finals) = draft.finish();
    let ids = finals
        .iter()
        .enumerate()
        .map(|(index, id)| id.unwrap_or(STAND_IN - index as u32))
        .collect::<Vec<_>>();
    let finals = (0..finals.len() as u32)
        .filter(|&index| finals[index as usize].is_some())
        .collect();
    let base_edges = draft.base_edges();
    for report in &mut reports {
        let mut edges = report
            .edges
            .iter()
            .flat_map(|&edge| draft.standing_for(edge))
            .map(|edge| {
                edge.checked_sub(base_edges)
                    .map_or(edge, |new| ids[new as usize])
            })
            .collect::<Vec<_>>();
        edges.sort_unstable();
        edges.dedup();
        report.edges = edges;
        report.removed_edges.sort_unstable();
        report.removed_edges.dedup();
    }
    let mut way_edges = BTreeMap::<i64, Vec<(u32, bool)>>::new();
    for made in &draft.streets {
        let edges = made
            .edges
            .iter()
            .map(|&(edge, against)| (ids[(edge - base_edges) as usize], against));
        way_edges.entry(made.way).or_default().extend(edges);
    }
    let edited = Edited {
        moved: extension
            .moved_nodes
            .iter()
            .map(|(node, _)| *node)
            .collect(),
        signals: draft.signals().clone(),
        way_tags: draft
            .streets
            .iter()
            .map(|s| (s.way, s.tags.clone()))
            .collect(),
        way_edges,
        pieces: FxHashMap::default(),
        base_edges,
        ids,
        finals,
        twins: draft.twins().clone(),
        edges: draft.edges,
        refs: draft.refs,
        events: draft.events,
        guidance: draft.guidance,
        names: draft.names,
        reports,
    };
    Ok((extension, edited))
}

impl Edited {
    /// The id that the evaluator uses for an edge of the draft.
    fn id(&self, draft: u32) -> u32 {
        draft
            .checked_sub(self.base_edges)
            .map_or(draft, |index| self.ids[index as usize])
    }

    pub(crate) fn is_stand_in(&self, edge: u32) -> bool {
        edge > STAND_IN - self.ids.len() as u32
    }

    /// The new edge behind an id; `None` for one of the dataset.
    fn new_edge(&self, id: u32) -> Option<&DraftEdge> {
        self.new_index(id).map(|index| &self.edges[index])
    }

    /// The id that the draft gave an edge.
    pub(crate) fn draft_id(&self, id: u32) -> u32 {
        self.new_index(id)
            .map_or(id, |index| self.base_edges + index as u32)
    }

    fn new_index(&self, id: u32) -> Option<usize> {
        if self.is_stand_in(id) {
            return Some((STAND_IN - id) as usize);
        }
        if id < self.base_edges {
            return None;
        }
        let index = self.finals.get((id - self.base_edges) as usize);
        Some(*index.expect("an id above the dataset is a new edge") as usize)
    }

    /// The number of a node among the points that an operation made, when it
    /// made several.
    pub(crate) fn point_number(&self, id: &str, node: u32) -> Option<usize> {
        let place = |made: &Made| made.points.iter().position(|(own, _)| *own == Some(node));
        let found = self.refs.get(id)?.iter();
        let (points, number) = found
            .filter_map(|made| Some((made.points.len(), place(made)?)))
            .next()?;
        (points > 1).then_some(number + 1)
    }

    /// Edge names with those of the new edges.
    pub(crate) fn edge_names(&self, base: &EdgeNameBundle) -> EdgeNameBundle {
        let mut names = base.clone();
        names.names.extend(self.names.iter().cloned());
        let has_text = self
            .guidance
            .iter()
            .any(|text| *text != GuidanceText::default());
        if base.edge_guidance.is_empty() && !has_text {
            return names;
        }
        if names.guidance_records.is_empty() {
            names.guidance_records.push(EdgeGuidance::default());
        }
        names.edge_guidance.resize(self.base_edges as usize, 0);
        let records = self
            .guidance
            .iter()
            .map(|text| {
                let mut string = |value: &Option<String>| {
                    value.as_ref().map(|value| {
                        names.strings.push(value.clone());
                        names.strings.len() as u32 - 1
                    })
                };
                let record = EdgeGuidance {
                    reference: string(&text.reference),
                    turn_lanes: string(&text.turn_lanes),
                    destination: string(&text.destination),
                    destination_ref: string(&text.destination_ref),
                    destination_street: string(&text.destination_street),
                    junction_ref: string(&text.junction_ref),
                    junction_name: None,
                    exit_to: string(&text.exit_to),
                };
                if record.is_empty() {
                    return 0;
                }
                names.guidance_records.push(record);
                names.guidance_records.len() as u32 - 1
            })
            .collect::<Vec<_>>();
        for (edge, &id) in self.edges.iter().zip(&self.ids) {
            if !self.is_stand_in(id) {
                let record = match edge.guidance {
                    Guidance::Edge(edge) => names.edge_guidance[edge as usize],
                    Guidance::Text(text) => records[text as usize],
                };
                names.edge_guidance.push(record);
            }
        }
        names
    }
}

/// The state of the events so far.
#[derive(Default)]
pub(crate) struct Progress {
    /// New edges that exist now.
    present: FxHashSet<u32>,
    gone: FxHashSet<u32>,
    /// What took the place of an edge, in its direction.
    pub(crate) pieces: FxHashMap<u32, Vec<u32>>,
    stand_ins: FxHashMap<u32, EdgeEdit>,
    stand_in_costs: FxHashMap<u32, Vec<EdgeAdjustment>>,
    /// Replaced and deleted edges whose turn restrictions still name them.
    pending: FxHashMap<u32, Vec<u32>>,
    /// Nodes whose control a `signals` change set.
    pub(crate) controlled: FxHashSet<u32>,
}

impl Evaluator<'_> {
    /// The attributes of an edge, also of one that only stands in.
    pub(crate) fn edit(&mut self, edge: u32) -> &mut EdgeEdit {
        if !self.edited.is_stand_in(edge) {
            return self.builder.edge(edge);
        }
        let edited = &self.edited;
        self.progress.stand_ins.entry(edge).or_insert_with(|| {
            let edge = edited.new_edge(edge).expect("a stand-in is a new edge");
            EdgeEdit::new(edge.attributes, edge.flags, edge.rules.clone())
        })
    }

    fn costs(&self, edge: u32) -> Vec<EdgeAdjustment> {
        if self.edited.is_stand_in(edge) {
            return self
                .progress
                .stand_in_costs
                .get(&edge)
                .cloned()
                .unwrap_or_default();
        }
        self.builder.adjustments_of(edge)
    }

    pub(crate) fn adjust_edge(&mut self, adjustment: EdgeAdjustment) {
        if self.edited.is_stand_in(adjustment.edge) {
            self.progress
                .stand_in_costs
                .entry(adjustment.edge)
                .or_default()
                .push(adjustment);
        } else {
            self.builder.adjust(adjustment);
        }
    }

    /// Whether an edge exists at this point of the scenario.
    fn exists(&self, edge: u32) -> bool {
        !self.progress.gone.contains(&edge)
            && (edge < self.edited.base_edges || self.progress.present.contains(&edge))
    }

    fn now(&self, edge: u32, edges: &mut Vec<u32>) {
        match self.progress.pieces.get(&edge) {
            Some(pieces) => {
                for &piece in pieces {
                    self.now(piece, edges);
                }
            }
            None if self.exists(edge) => edges.push(edge),
            None => {}
        }
    }

    pub(crate) fn source_direction(&self, edge: u32) -> i8 {
        match self.edited.new_edge(edge) {
            Some(edge) => edge.direction,
            None => self.topology.edge_source_direction(edge as usize),
        }
    }

    /// The opposite edge of the same street, at this point of the scenario.
    pub(crate) fn twin(&self, edge: u32) -> Option<u32> {
        let (first, second) = match self.edited.new_edge(edge) {
            Some(edge) => (edge.twin, None),
            None => (
                self.edited.twins.get(&edge).copied(),
                self.base.opposite_edge(edge),
            ),
        };
        [first, second]
            .into_iter()
            .flatten()
            .map(|twin| self.edited.id(twin))
            .find(|&twin| self.exists(twin))
    }

    /// The edges that a selector chooses now. An edge that was split stands
    /// for its pieces.
    pub(crate) fn select(&self, selector: &Selector) -> Result<Vec<u32>> {
        if !self.has_edits() {
            return crate::street::select(&self.topology, self.names, selector);
        }
        let selector = self.current(selector)?;
        let mut edges = match selector {
            Some(selector) => {
                let names = self.all_names.as_deref().or(self.names);
                crate::street::select(&self.topology, names, &selector)?
            }
            None => Vec::new(),
        };
        edges.retain(|&edge| self.exists(edge));
        Ok(edges)
    }

    /// The edges of `among` that a selector chooses. Filters alone are enough
    /// here.
    pub(crate) fn select_among(&self, selector: &Selector, among: &[u32]) -> Result<Vec<u32>> {
        let mut selector = if self.has_edits() {
            match self.current(selector)? {
                Some(selector) => selector,
                None => return Ok(Vec::new()),
            }
        } else {
            selector.clone()
        };
        if selector.edges.is_empty() {
            selector.edges = among.to_vec();
        } else {
            selector.edges.retain(|edge| among.contains(edge));
            if selector.edges.is_empty() {
                return Ok(Vec::new());
            }
        }
        let names = self.all_names.as_deref().or(self.names);
        crate::street::select(&self.topology, names, &selector)
    }

    /// The nodes of a point that an operation named: `id`, or `id/number`.
    pub(crate) fn nodes_of(&self, reference: &str) -> Result<Vec<u32>> {
        if !self.has_edits() {
            return Err(ScenarioError::invalid(format!(
                "no earlier operation has the id '{reference}'"
            )));
        }
        let (made, number) = find_made(&self.edited.refs, self.index as usize, reference)?;
        if made.change > self.index as usize {
            return Err(ScenarioError::invalid(format!(
                "'{reference}' is made by a later change"
            )));
        }
        let chosen = match number {
            Some(number) => made.points.get(number - 1..number).ok_or_else(|| {
                ScenarioError::invalid(format!(
                    "'{reference}': the operation has {} points",
                    made.points.len()
                ))
            })?,
            None => &made.points,
        };
        let nodes = chosen
            .iter()
            .filter_map(|(node, _)| *node)
            .collect::<Vec<_>>();
        if nodes.is_empty() {
            return Err(ScenarioError::invalid(format!(
                "'{reference}' names no node: the point only shapes its street"
            )));
        }
        Ok(nodes)
    }

    pub(crate) fn has_edits(&self) -> bool {
        !self.edited.events.is_empty()
    }

    /// The selector with present edges in place of `edges` and `refs`.
    /// `None` when none of them exists now.
    fn current(&self, selector: &Selector) -> Result<Option<Selector>> {
        let mut selector = selector.clone();
        let mut edges = Vec::new();
        for &edge in &selector.edges {
            if edge >= self.edited.base_edges {
                return Err(ScenarioError::invalid(format!(
                    "edge {edge} is not in the dataset; name a new edge in 'refs'"
                )));
            }
            self.now(edge, &mut edges);
        }
        for reference in std::mem::take(&mut selector.refs) {
            let (made, number) = find_made(&self.edited.refs, self.index as usize, &reference)?;
            if made.change > self.index as usize {
                return Err(ScenarioError::invalid(format!(
                    "'{reference}' is made by a later change"
                )));
            }
            let chosen = match number {
                Some(number) => made.edges.get(number - 1..number).ok_or_else(|| {
                    ScenarioError::invalid(format!(
                        "'{reference}': the operation made {} edges",
                        made.edges.len()
                    ))
                })?,
                None => &made.edges,
            };
            for &edge in chosen {
                self.now(self.edited.id(edge), &mut edges);
            }
            selector.edges.push(0);
        }
        if !selector.edges.is_empty() {
            if edges.is_empty() {
                if selector.required {
                    return Err(ScenarioError::invalid(
                        "'where' is required to match and its edges are deleted",
                    ));
                }
                return Ok(None);
            }
            selector.edges = edges;
        }
        if let Some(except) = selector.except.take() {
            selector.except = self.current(&except)?.map(Box::new);
        }
        Ok(Some(selector))
    }

    /// Runs the events of change `index`. Returns the number of edges and
    /// turns that they touched.
    pub(crate) fn run_events(&mut self, index: u32, origin: &str) -> Result<(usize, usize)> {
        let Some(events) = self.edited.events.get_mut(index as usize) else {
            return Ok((0, 0));
        };
        let events = std::mem::take(events);
        let mut touched = FxHashSet::default();
        let mut turns = 0;
        for (operation, event) in &events {
            turns += self
                .event(index, event, &mut touched)
                .map_err(|error| match operation {
                    0 => error,
                    _ => error.at_operation(origin, *operation, None),
                })?;
        }
        self.settle_turns();
        self.edited.events[index as usize] = events;
        Ok((touched.len(), turns))
    }

    fn event(&mut self, index: u32, event: &Event, touched: &mut FxHashSet<u32>) -> Result<usize> {
        match event {
            Event::Create(edge) => {
                let edge = self.appear(*edge, touched);
                let rules = self
                    .edited
                    .new_edge(edge)
                    .expect("a new edge")
                    .rules
                    .clone();
                if !rules.is_empty() {
                    self.has_time_rules = true;
                    self.edit(edge).rules = rules;
                }
                let control = self.control_for(edge);
                self.edit(edge).set_approach(control);
            }
            Event::Copy {
                source,
                edge,
                closed,
            } => {
                let source = self.edited.id(*source);
                let edge = self.appear(*edge, touched);
                let control = self.control_for(edge);
                let mut copy = self.edit(source).clone();
                copy.set_approach(control);
                if *closed {
                    copy.attributes.access_mask = AccessMask::default();
                    copy.attributes.destination_only = AccessMask::default();
                    copy.attributes.conditional_access = AccessMask::default();
                }
                *self.edit(edge) = copy;
                for adjustment in self.costs(source) {
                    self.adjust_edge(EdgeAdjustment { edge, ..adjustment });
                }
            }
            Event::Replace { old, pieces } => {
                let old = self.edited.id(*old);
                let current = self.edit(old).clone();
                let costs = self.costs(old);
                let mut edges = Vec::with_capacity(pieces.len());
                for &Piece { edge, share, last } in pieces {
                    let edge = self.appear(edge, touched);
                    edges.push(edge);
                    // The piece that ends where the edge ended keeps its
                    // control.
                    let control = (!last || self.head(edge) != self.head(old))
                        .then(|| self.control_for(edge));
                    let mut copy = current.clone();
                    if let Some(duration) = &mut copy.attributes.duration_s {
                        *duration *= share;
                    }
                    if let Some(control) = control {
                        copy.set_approach(control);
                    }
                    *self.edit(edge) = copy;
                    for cost in &costs {
                        self.adjust_edge(EdgeAdjustment {
                            edge,
                            add_time_s: cost.add_time_s * share,
                            add_cost: cost.add_cost * share,
                            ..*cost
                        });
                    }
                }
                self.vanish(old, edges);
            }
            Event::Join { old, edge } => {
                let [first, second] = old.map(|edge| self.edited.id(edge));
                let edge = self.appear(*edge, touched);
                let (a, b) = (self.edit(first).clone(), self.edit(second).clone());
                let mut copy = a.clone();
                copy.attributes.duration_s =
                    match (a.attributes.duration_s, b.attributes.duration_s) {
                        (Some(a), Some(b)) => Some(a + b),
                        _ => None,
                    };
                copy.flags = b.flags;
                copy.set_approach(b.approach());
                let mut other = b;
                other.attributes.duration_s = copy.attributes.duration_s;
                if !copy.attributes.same_as(&other.attributes) || a.rules != other.rules {
                    return Err(ScenarioError::invalid(
                        "the two streets have different attributes; set them equal first",
                    ));
                }
                *self.edit(edge) = copy;
                for old in [first, second] {
                    self.vanish(old, vec![edge]);
                }
            }
            Event::Delete(edge) => {
                let edge = self.edited.id(*edge);
                touched.insert(edge);
                self.vanish(edge, Vec::new());
            }
            Event::Set { edges, values } => {
                let edges = self.ids(edges, touched);
                self.set_values(index, &edges, values)?;
            }
            Event::Cost { edges, cost } => {
                let edges = self.ids(edges, touched);
                self.add_cost(&edges, cost)?;
            }
            Event::Signal { edges, on } => {
                for edge in self.ids(edges, touched) {
                    let edit = self.edit(edge);
                    let is_signal =
                        |approach: Approach| approach.control == ApproachControl::Signal;
                    // A signal that is there keeps its plan.
                    if edit.approach().is_some_and(is_signal) != *on {
                        edit.set_approach(on.then(|| Approach::new(ApproachControl::Signal)));
                    }
                }
            }
            Event::Turn {
                action,
                from,
                to,
                modes,
            } => {
                self.settle_turns();
                let (from, to) = (self.edited.id(*from), self.edited.id(*to));
                self.turn(*action, from, to, *modes);
                return Ok(1);
            }
        }
        Ok(0)
    }

    fn head(&self, edge: u32) -> u32 {
        match self.edited.new_edge(edge) {
            Some(edge) => edge.to,
            None => self.topology.routing_edge(edge as usize).to.0,
        }
    }

    /// The control of an edge that starts to arrive at its head node. A
    /// junction that a `signals` change set gives it the approach that waits
    /// least, or else a minor one; another junction what the network says.
    fn control_for(&mut self, edge: u32) -> Option<Approach> {
        let node = self.head(edge);
        if !self.progress.controlled.contains(&node) {
            let flags = self.edited.new_edge(edge).expect("a new edge").flags;
            return EdgeEdit::new(Default::default(), flags, Vec::new()).approach();
        }
        let present = self.approaches_of(node).into_iter();
        let controls = present
            .filter(|&other| other != edge)
            .filter_map(|other| self.builder.approach(other));
        let wait = |approach: &Approach| match approach.control {
            ApproachControl::Signal => (0, approach.expected_delay_s(0)),
            _ => (1, approach.expected_delay_s(0)),
        };
        controls.min_by(|a, b| wait(a).partial_cmp(&wait(b)).expect("delays are numbers"))
    }

    /// The edges that enter a node now, rising.
    pub(crate) fn approaches_of(&self, node: u32) -> Vec<u32> {
        let mut edges = self.topology.edges_into(node).to_vec();
        if self.has_edits() {
            edges.retain(|&edge| self.exists(edge));
        }
        edges
    }

    fn ids(&self, edges: &[u32], touched: &mut FxHashSet<u32>) -> Vec<u32> {
        let mut edges = edges
            .iter()
            .map(|&edge| self.edited.id(edge))
            .collect::<Vec<_>>();
        edges.sort_unstable();
        touched.extend(&edges);
        edges
    }

    fn appear(&mut self, edge: u32, touched: &mut FxHashSet<u32>) -> u32 {
        let edge = self.edited.id(edge);
        self.progress.present.insert(edge);
        touched.insert(edge);
        edge
    }

    fn vanish(&mut self, edge: u32, pieces: Vec<u32>) {
        self.progress.gone.insert(edge);
        if !self.edited.is_stand_in(edge) {
            let edit = self.builder.edge(edge);
            edit.attributes.access_mask = AccessMask::default();
            edit.attributes.destination_only = AccessMask::default();
            edit.attributes.conditional_access = AccessMask::default();
            edit.rules.clear();
            edit.set_approach(None);
            edit.flags |= EDGE_FLAG_DELETED;
        }
        self.progress.pending.insert(edge, pieces.clone());
        if !pieces.is_empty() {
            self.progress.pieces.insert(edge, pieces);
        }
    }

    /// Adds factors, and amounts that count once for the whole street in
    /// each direction.
    fn add_cost(&mut self, edges: &[u32], cost: &CostValues) -> Result<()> {
        let factor = |value: Option<f64>| value.unwrap_or(1.0);
        let amount = |value: Option<f64>| value.unwrap_or(0.0);
        let (speed, costs) = (factor(cost.speed_factor), factor(cost.cost_factor));
        let (time, money) = (amount(cost.add_time_s), amount(cost.add_cost));
        let positive = |value: f64| value.is_finite() && value > 0.0;
        if !positive(speed) || !positive(costs) || !time.is_finite() || !money.is_finite() {
            return Err(ScenarioError::invalid(
                "'speed_factor' and 'cost_factor' must be above 0",
            ));
        }
        let length = |run: &Self, edge: u32| match run.edited.new_edge(edge) {
            Some(edge) => edge.line.measures.length_m,
            None => run.topology.routing_edge(edge as usize).length_m,
        };
        let mut totals = [0.0_f64; 2];
        let side = |run: &Self, edge: u32| usize::from(run.source_direction(edge) < 0);
        for &edge in edges {
            totals[side(self, edge)] += f64::from(length(self, edge).max(1));
        }
        for &edge in edges {
            let share = f64::from(length(self, edge).max(1)) / totals[side(self, edge)];
            self.adjust_edge(EdgeAdjustment {
                edge,
                modes: cost.modes.bits(),
                traffic_speed_kph: None,
                speed_factor: speed,
                cost_factor: costs,
                add_time_s: time * share,
                add_cost: money * share,
            });
        }
        Ok(())
    }

    fn turn(&mut self, action: TurnRule, from: u32, to: u32, modes: u16) {
        let restrictions = self.builder.turn_restrictions();
        let kind = match action {
            TurnRule::Ban => TurnRestrictionKind::NoTurn,
            TurnRule::Only => TurnRestrictionKind::OnlyTurn,
            TurnRule::Allow => {
                restrictions.retain_mut(|restriction| {
                    let path = &restriction.edge_path;
                    let starts = path.first() == Some(&EdgeId(from));
                    let ends = path.last() == Some(&EdgeId(to));
                    let lifts = match restriction.kind {
                        TurnRestrictionKind::NoTurn => starts && ends,
                        TurnRestrictionKind::OnlyTurn => starts && !ends,
                    };
                    if lifts {
                        restriction.mode_mask.0 &= !modes;
                    }
                    restriction.mode_mask.0 != 0
                });
                return;
            }
        };
        restrictions.push(TurnRestriction {
            relation_id: 0,
            kind,
            edge_path: vec![EdgeId(from), EdgeId(to)],
            mode_mask: AccessMask::new(modes),
            condition: None,
        });
    }

    /// Turn restrictions name the pieces of edges that were replaced. Those
    /// over an edge that is gone, or over streets that no longer meet, go.
    fn settle_turns(&mut self) {
        let pending = std::mem::take(&mut self.progress.pending);
        if pending.is_empty() {
            return;
        }
        fn expand(pending: &FxHashMap<u32, Vec<u32>>, edge: u32, edges: &mut Vec<u32>) {
            match pending.get(&edge) {
                Some(pieces) => pieces
                    .iter()
                    .for_each(|&piece| expand(pending, piece, edges)),
                None => edges.push(edge),
            }
        }
        let touches = |path: &[EdgeId]| path.iter().any(|edge| pending.contains_key(&edge.0));
        let known = self.builder.turn_restrictions_now();
        if !known
            .iter()
            .any(|restriction| touches(&restriction.edge_path))
        {
            return;
        }
        let (edited, topology) = (&self.edited, &self.topology);
        let ends = |edge: u32| match edited.new_edge(edge) {
            Some(edge) => (edge.from, edge.to),
            None => {
                let routing = topology.routing_edge(edge as usize);
                (routing.from.0, routing.to.0)
            }
        };
        self.builder.turn_restrictions().retain_mut(|restriction| {
            if !touches(&restriction.edge_path) {
                return true;
            }
            let last = restriction.edge_path.len() - 1;
            let mut path = Vec::new();
            for (position, edge) in restriction.edge_path.iter().enumerate() {
                let mut pieces = Vec::new();
                expand(&pending, edge.0, &mut pieces);
                if pieces.is_empty() {
                    return false;
                }
                if position == 0 {
                    pieces.drain(..pieces.len() - 1);
                }
                if position == last {
                    pieces.truncate(1);
                }
                path.extend(pieces);
            }
            path.dedup();
            let connected = path
                .windows(2)
                .all(|pair| ends(pair[0]).1 == ends(pair[1]).0);
            if path.len() < 2 || !connected {
                return false;
            }
            restriction.edge_path = path.into_iter().map(EdgeId).collect();
            true
        });
    }
}
