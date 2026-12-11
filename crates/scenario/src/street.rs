//! The street share of a scenario: which changes count, which edges they
//! choose, and the network patch that applies them.
//!
//! [`StreetChanges::of`] needs no look at the network and gives the key of
//! the prepared state. [`StreetState::prepare`] does the work for a new key.

mod timed;
mod traffic;

use std::collections::BTreeMap;
use std::sync::Arc;

use netweevil_core::{
    AccessMask, EDGE_FLAG_INFERRED_BICYCLE_CONTRAFLOW, EDGE_FLAG_INFERRED_FOOT_REVERSE_ONEWAY,
    EDGE_FLAG_TEMPORAL_MATERIALIZED_DIRECTION, EdgeId, EdgeNameBundle, TemporalEffect,
    TopologyBundle, TurnRestriction, TurnRestrictionKind,
};
use netweevil_query::{
    EdgeAdjustment, NetworkPatch, NetworkPatchBuilder, edges_in_polygons, edges_near, select_edges,
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::Serialize;
use serde_json::{Map, Value};

use netweevil_ingest::network_edit::GroundHeights;
pub use traffic::TrafficState;

use crate::edits::{Edited, OperationReport, Progress, edited};
use timed::{TimedValue, TimedWrite};

use crate::time::{parse_holidays, parse_moment};
use crate::{
    AccessValue, AdjustChange, ChangeKind, CloseChange, DirectionValue, EdgeValues, Engine, Near,
    ResolvedScenario, Result, ScenarioError, ScheduleChange, Selector, SetEdgesChange, TurnAction,
    TurnsChange, When,
};

/// A change that counts for the street network.
#[derive(Debug, Clone)]
pub struct StreetChange {
    pub origin: String,
    pub kind: ChangeKind,
    /// Time limits that stay for the time-dependent engine. `None` for a
    /// change that always applies, also when `at` was evaluated.
    pub when: Option<When>,
}

/// The changes of a scenario that the street engines apply, in order.
#[derive(Debug, Clone, Default)]
pub struct StreetChanges {
    pub changes: Vec<StreetChange>,
    /// Changes outside their time limits at the moment `at`.
    pub inactive: Vec<String>,
    /// Changes that do not affect the engines of the request.
    pub not_applicable: Vec<String>,
    /// The content of the changes: equal keys give equal engines.
    pub key: String,
    /// `simulation` changes, for [`crate::simulation::apply`]. They change no
    /// engine.
    pub simulation: Vec<StreetChange>,
    /// Public holidays of the scenario.
    pub holidays: Vec<String>,
}

impl StreetChange {
    /// Only a request with a departure time sees all of it.
    pub fn is_timed(&self) -> bool {
        self.when.is_some()
            || matches!(&self.kind, ChangeKind::Traffic(traffic) if traffic.has_periods())
    }
}

impl StreetChanges {
    /// Sorts the changes of `scenario`. `engines` are the engines that the
    /// request uses; a change that affects one of them and that the street
    /// engines cannot apply is an error.
    pub fn of(
        scenario: &ResolvedScenario,
        topology: &TopologyBundle,
        engines: &[Engine],
    ) -> Result<Self> {
        let moment = scenario
            .at
            .as_deref()
            .map(|at| parse_moment(at, topology))
            .transpose()
            .map_err(|error| error.within("'at'"))?;
        let holidays = parse_holidays(&scenario.holidays)?;
        let mut result = Self::default();
        let mut key = Vec::new();
        for resolved in &scenario.changes {
            let (origin, change) = (&resolved.origin, &resolved.change);
            if matches!(
                change.kind,
                ChangeKind::Demand(_) | ChangeKind::Places(_) | ChangeKind::Indoor(_)
            ) {
                // `DataChanges` takes them.
                continue;
            }
            let affected = change
                .kind
                .affects()
                .iter()
                .find(|engine| engines.contains(engine));
            let Some(&engine) = affected else {
                result.not_applicable.push(origin.clone());
                continue;
            };
            if matches!(change.kind, ChangeKind::Transit(_) | ChangeKind::Feeds(_)) {
                // `TransitChanges` takes them.
                continue;
            }
            let of_simulation = matches!(change.kind, ChangeKind::Simulation(_));
            if !of_simulation && !is_street_kind(&change.kind) {
                let error = ScenarioError::not_supported(engine, Some(change.kind.name()), "");
                return Err(error.within(format!("change '{origin}'")));
            }
            if matches!(&change.kind, ChangeKind::NetworkEdit(edit) if edit.operations.is_empty()) {
                // An edit log whose edits are all undone: the base.
                continue;
            }
            let mut when = change.when.clone().filter(|when| !when.is_empty());
            if let (Some(limits), Some(moment)) = (&when, moment) {
                let holds = limits
                    .holds_at(moment, &holidays)
                    .map_err(|error| error.within(format!("change '{origin}'")))?;
                if !holds {
                    result.inactive.push(origin.clone());
                    continue;
                }
                when = None;
            }
            if of_simulation {
                // A simulation has no date, so a time limit needs `at`.
                if when.is_some() {
                    result.inactive.push(origin.clone());
                } else {
                    result.simulation.push(StreetChange {
                        origin: origin.clone(),
                        kind: change.kind.clone(),
                        when,
                    });
                }
                continue;
            }
            let mut kind = change.kind.clone();
            if let (ChangeKind::Traffic(traffic), Some(moment)) = (&kind, moment) {
                match traffic
                    .at(moment, &holidays)
                    .map_err(|error| error.within(format!("change '{origin}'")))?
                {
                    Some(fixed) => kind = ChangeKind::Traffic(fixed),
                    None => {
                        result.inactive.push(origin.clone());
                        continue;
                    }
                }
            }
            let content = crate::Change {
                id: None,
                note: None,
                when: when.clone(),
                kind: kind.clone(),
            };
            key.push(content.to_value());
            result.changes.push(StreetChange {
                origin: origin.clone(),
                kind,
                when,
            });
        }
        let dated = |change: &StreetChange| {
            matches!(change.kind, ChangeKind::Traffic(_)) && change.is_timed()
        };
        if !scenario.holidays.is_empty() && result.changes.iter().any(dated) {
            key.push(serde_json::json!({ "holidays": scenario.holidays }));
            result.holidays.clone_from(&scenario.holidays);
        }
        if !key.is_empty() {
            result.key = Value::Array(key).to_string();
        }
        Ok(result)
    }

    /// No change applies: the scenario is the base.
    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Changes that only a request with a departure time sees.
    pub fn timed(&self) -> impl Iterator<Item = &str> {
        self.changes
            .iter()
            .filter(|change| change.is_timed())
            .map(|change| change.origin.as_str())
    }

    /// A short name of the key.
    pub fn key_hash(&self) -> String {
        key_hash(&self.key)
    }
}

pub fn key_hash(key: &str) -> String {
    format!(
        "{:016x}",
        twox_hash::XxHash3_128::oneshot(key.as_bytes()) as u64
    )
}

fn is_street_kind(kind: &ChangeKind) -> bool {
    matches!(
        kind,
        ChangeKind::Close(_)
            | ChangeKind::SetEdges(_)
            | ChangeKind::Adjust(_)
            | ChangeKind::Turns(_)
            | ChangeKind::Schedule(_)
            | ChangeKind::Profile(_)
            | ChangeKind::NetworkEdit(_)
            | ChangeKind::Signals(_)
            | ChangeKind::Traffic(_)
    )
}

/// What one change did.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AppliedChange {
    pub change: String,
    pub kind: &'static str,
    /// Edges that the change chose.
    pub edges: usize,
    /// Turns that it banned or allowed.
    #[serde(skip_serializing_if = "is_zero")]
    pub turns: usize,
    /// Points, pairs or cells that it changed.
    #[serde(skip_serializing_if = "is_zero")]
    pub items: usize,
    /// The data that those items belong to.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub data: Vec<String>,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

/// Two changes that set one property of the same edges to different values.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Conflict {
    pub property: String,
    pub edges: usize,
    /// The change that came later and applies.
    pub winner: String,
    pub loser: String,
}

/// The changed street network of a scenario.
pub struct StreetState {
    pub patch: NetworkPatch,
    /// Changes of profiles, in order: the profile (all when `None`) and the
    /// members to replace.
    pub profiles: Vec<(Option<String>, Map<String, Value>)>,
    /// Some edge has time rules that the base does not have.
    pub has_time_rules: bool,
    pub traffic: TrafficState,
    pub applied: Vec<AppliedChange>,
    pub conflicts: Vec<Conflict>,
    pub warnings: Vec<String>,
    /// What each operation of the network edits did.
    pub operations: Vec<OperationReport>,
    pub(crate) edited: Edited,
}

/// What the evaluation of changes reads beside the network.
#[derive(Clone, Copy, Default)]
pub struct StreetContext<'a> {
    /// Street names that `TopologyBundle::edge_name_index` points into.
    /// Selectors by name and new streets with a name need them.
    pub names: Option<&'a [String]>,
    /// Ground heights, for a dataset that was imported with a DEM.
    pub heights: Option<GroundHeights<'a>>,
}

impl StreetState {
    /// Applies `changes` to the network. `names` are the street names that
    /// `TopologyBundle::edge_name_index` points into.
    pub fn prepare(
        topology: &Arc<TopologyBundle>,
        names: Option<&[String]>,
        changes: &StreetChanges,
    ) -> Result<Self> {
        let context = StreetContext {
            names,
            heights: None,
        };
        Self::prepare_with(topology, &context, changes)
    }

    /// Applies `changes` to the network.
    pub fn prepare_with(
        topology: &Arc<TopologyBundle>,
        context: &StreetContext<'_>,
        changes: &StreetChanges,
    ) -> Result<Self> {
        // A `direction` of a `set_edges` change can need edges that only its
        // selector finds. They join the geometry and the changes run again.
        let mut reverse = Vec::new();
        loop {
            let mut needed = Vec::new();
            match Self::evaluate(topology, context, changes, &reverse, &mut needed) {
                Err(_) if !needed.is_empty() && reverse.len() <= changes.changes.len() => {
                    reverse.append(&mut needed);
                }
                result => return result,
            }
        }
    }

    fn evaluate(
        base: &Arc<TopologyBundle>,
        context: &StreetContext<'_>,
        changes: &StreetChanges,
        reverse: &[(usize, Vec<u32>)],
        needed: &mut Vec<(usize, Vec<u32>)>,
    ) -> Result<Self> {
        let edits = changes
            .changes
            .iter()
            .any(|change| matches!(change.kind, ChangeKind::NetworkEdit(_)));
        let (extension, edited) = if edits || !reverse.is_empty() {
            let names = context.names.map_or(0, <[String]>::len) as u32;
            edited(base, context.heights, names, &changes.changes, reverse)?
        } else {
            Default::default()
        };
        let builder = NetworkPatchBuilder::extended(base.clone(), &extension);
        let all_names = (!edited.names.is_empty()).then(|| {
            let known = context.names.unwrap_or_default().iter();
            known.chain(&edited.names).cloned().collect::<Vec<_>>()
        });
        let mut evaluator = Evaluator {
            base: base.clone(),
            topology: builder.topology().clone(),
            names: context.names,
            all_names,
            builder,
            edited,
            progress: Progress::default(),
            index: 0,
            reverse_needed: Vec::new(),
            writes: FxHashMap::default(),
            conflicts: BTreeMap::new(),
            profiles: Vec::new(),
            has_time_rules: false,
            applied: Vec::new(),
            warnings: Vec::new(),
            traffic: TrafficState::default(),
            holidays: &changes.holidays,
            limits: Vec::new(),
            overlaps: FxHashMap::default(),
            timed: FxHashMap::default(),
        };
        for (index, change) in changes.changes.iter().enumerate() {
            evaluator.index = index as u32;
            let applied = evaluator.apply(index as u32, change);
            if !evaluator.reverse_needed.is_empty() {
                needed.push((index, std::mem::take(&mut evaluator.reverse_needed)));
            }
            applied.map_err(|error| error.within(format!("change '{}'", change.origin)))?;
        }
        evaluator.traffic.overlay.sort();
        let origin = |index: u32| changes.changes[index as usize].origin.clone();
        let mut edited = evaluator.edited;
        edited.pieces = evaluator.progress.pieces;
        let mut patch = evaluator.builder.build().map_err(ScenarioError::internal)?;
        patch.set_hierarchy_builder(netweevil_ingest::extended_acceleration);
        Ok(Self {
            patch,
            profiles: evaluator.profiles,
            has_time_rules: evaluator.has_time_rules,
            traffic: evaluator.traffic,
            applied: evaluator.applied,
            conflicts: evaluator
                .conflicts
                .into_iter()
                .map(|((winner, loser, property), edges)| Conflict {
                    property: property.name(),
                    edges,
                    winner: origin(winner),
                    loser: origin(loser),
                })
                .collect(),
            warnings: evaluator.warnings,
            operations: std::mem::take(&mut edited.reports),
            edited,
        })
    }

    /// The changed network.
    pub fn topology(&self) -> &Arc<TopologyBundle> {
        self.patch.topology()
    }

    /// The names and guidance of the changed network, or `None` when those
    /// of the dataset serve.
    pub fn edge_names(&self, dataset: &EdgeNameBundle) -> Option<EdgeNameBundle> {
        self.patch
            .extends_network()
            .then(|| self.edited.edge_names(dataset))
    }
}

/// Properties of an edge that a later change can overwrite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Property {
    MaxSpeed,
    Highway,
    Surface,
    Smoothness,
    Lanes,
    Toll,
    TrafficSpeed,
    Direction,
    /// Access of the mode with this bit number.
    Access(u8),
    /// What controls the junction at the end of the edge.
    JunctionControl,
}

impl Property {
    fn name(self) -> String {
        match self {
            Self::MaxSpeed => "max_speed_kph".into(),
            Self::Highway => "highway".into(),
            Self::Surface => "surface".into(),
            Self::Smoothness => "smoothness".into(),
            Self::Lanes => "lanes".into(),
            Self::Toll => "toll".into(),
            Self::JunctionControl => "junction_control".into(),
            Self::TrafficSpeed => "speed_kph".into(),
            Self::Direction => "direction".into(),
            Self::Access(bit) => {
                let mode = [
                    "car",
                    "bicycle",
                    "foot",
                    "bus",
                    "hgv",
                    "taxi",
                    "motorcycle",
                    "moped",
                ];
                format!("access.{}", mode[usize::from(bit)])
            }
        }
    }
}

pub(crate) struct Evaluator<'a> {
    pub(crate) base: Arc<TopologyBundle>,
    /// The dataset with the new nodes and edges of all changes.
    pub(crate) topology: Arc<TopologyBundle>,
    pub(crate) names: Option<&'a [String]>,
    /// `names` with those of new streets, when there are any.
    pub(crate) all_names: Option<Vec<String>>,
    pub(crate) builder: NetworkPatchBuilder,
    pub(crate) edited: Edited,
    pub(crate) progress: Progress,
    /// The change that runs.
    pub(crate) index: u32,
    /// Edges that need an opposite edge before the change can run.
    reverse_needed: Vec<u32>,
    /// The last change of each property and the value it set.
    writes: FxHashMap<(u32, Property), (u32, u32)>,
    /// `(winner, loser, property)` and the number of edges.
    conflicts: BTreeMap<(u32, u32, Property), usize>,
    profiles: Vec<(Option<String>, Map<String, Value>)>,
    pub(crate) has_time_rules: bool,
    applied: Vec<AppliedChange>,
    warnings: Vec<String>,
    traffic: TrafficState,
    holidays: &'a [String],
    /// Time limits that changes use, and which pairs of them overlap.
    limits: Vec<When>,
    overlaps: FxHashMap<(usize, usize), bool>,
    /// What changes with time limits set on each edge.
    timed: FxHashMap<u32, Vec<TimedWrite>>,
}

impl Evaluator<'_> {
    fn apply(&mut self, index: u32, change: &StreetChange) -> Result<()> {
        let when = change.when.as_ref();
        let (made, mut turns) = match &change.kind {
            ChangeKind::NetworkEdit(_) => {
                no_limits(when, "network_edit")?;
                self.run_events(index, &change.origin)?
            }
            _ if self.has_edits() => (self.run_events(index, &change.origin)?.0, 0),
            _ => (0, 0),
        };
        let edges = match &change.kind {
            ChangeKind::NetworkEdit(_) => made,
            ChangeKind::Close(close) => self.close(index, close, when)?,
            ChangeKind::SetEdges(set) => self.set_edges(index, set, when)?,
            ChangeKind::Adjust(adjust) => self.adjust(adjust, when)?,
            ChangeKind::Turns(turn) => {
                no_limits(when, "turns")?;
                turns = self.turns(turn)?;
                if turns == 0 {
                    self.warnings
                        .push(format!("change '{}' matches no turn", change.origin));
                }
                0
            }
            ChangeKind::Schedule(schedule) => {
                no_limits(when, "schedule")?;
                self.schedule(schedule)?
            }
            ChangeKind::Profile(profile) => {
                no_limits(when, "profile")?;
                self.profiles
                    .push((profile.profile_id.clone(), profile.overrides.clone()));
                0
            }
            ChangeKind::Signals(signals) => {
                no_limits(when, "signals")?;
                let applied = crate::junctions::apply(self, signals)?;
                if applied.junctions == 0 {
                    self.warnings
                        .push(format!("change '{}' matches no junction", change.origin));
                }
                for &(edge, value) in &applied.approaches {
                    self.write(index, edge, Property::JunctionControl, value);
                }
                applied.approaches.len()
            }
            ChangeKind::Traffic(traffic) => {
                let holidays = self.holidays;
                self.traffic(index, traffic, when, holidays)?
            }
            other => {
                return Err(ScenarioError::not_supported(
                    Engine::Street,
                    Some(other.name()),
                    "",
                ));
            }
        };
        let chooses_edges = match &change.kind {
            ChangeKind::Turns(_)
            | ChangeKind::Profile(_)
            | ChangeKind::NetworkEdit(_)
            | ChangeKind::Signals(_) => false,
            ChangeKind::Traffic(traffic) => traffic.selector.is_some(),
            _ => true,
        };
        if edges == 0 && chooses_edges {
            self.warnings
                .push(format!("change '{}' matches no edge", change.origin));
        }
        self.applied.push(AppliedChange {
            change: change.origin.clone(),
            kind: change.kind.name(),
            edges,
            turns,
            items: 0,
            data: Vec::new(),
        });
        Ok(())
    }

    /// Notes that change `index` sets a property, to find conflicts.
    fn write(&mut self, index: u32, edge: u32, property: Property, value: u32) {
        if let Some((earlier, old)) = self.writes.insert((edge, property), (index, value))
            && earlier != index
            && old != value
        {
            *self
                .conflicts
                .entry((index, earlier, property))
                .or_default() += 1;
        }
    }

    fn set_access(&mut self, index: u32, edge: u32, modes: u16, value: AccessValue) {
        for bit in 0..16_u8 {
            if modes & 1 << bit != 0 {
                self.write(index, edge, Property::Access(bit), value as u32);
            }
        }
        let edit = self.edit(edge);
        let set = |mask: &mut AccessMask, on: bool| {
            mask.0 = if on { mask.0 | modes } else { mask.0 & !modes };
        };
        set(&mut edit.attributes.access_mask, value != AccessValue::No);
        set(
            &mut edit.attributes.destination_only,
            value == AccessValue::Destination,
        );
        set(&mut edit.attributes.conditional_access, false);
        if value != AccessValue::No {
            edit.flags &= !EDGE_FLAG_TEMPORAL_MATERIALIZED_DIRECTION;
            // An inferred direction becomes a stated one.
            if modes & AccessMask::FOOT != 0 {
                edit.flags &= !EDGE_FLAG_INFERRED_FOOT_REVERSE_ONEWAY;
            }
            if modes & AccessMask::BICYCLE != 0 {
                edit.flags &= !EDGE_FLAG_INFERRED_BICYCLE_CONTRAFLOW;
            }
        }
    }

    fn add_rules(
        &mut self,
        edge: u32,
        when: &When,
        effect: TemporalEffect,
        modes: u16,
    ) -> Result<()> {
        let rules = when.rules(effect, modes)?;
        self.has_time_rules = true;
        self.edit(edge).rules.extend(rules);
        Ok(())
    }

    fn close(&mut self, index: u32, close: &CloseChange, when: Option<&When>) -> Result<usize> {
        let modes = close.modes.bits_or(AccessMask::ALL) & !close.except_modes.bits();
        let edges = self.select(&close.selector)?;
        for &edge in &edges {
            match when {
                Some(when) => {
                    let bound = if modes == AccessMask::ALL { 0 } else { modes };
                    self.write_timed(index, edge, TimedValue::Access(modes, false), when)?;
                    self.add_rules(edge, when, TemporalEffect::Closed, bound)?;
                }
                None => self.set_access(index, edge, modes, AccessValue::No),
            }
        }
        Ok(edges.len())
    }

    fn set_edges(
        &mut self,
        index: u32,
        change: &SetEdgesChange,
        when: Option<&When>,
    ) -> Result<usize> {
        let set = &change.set;
        if set
            .max_speed_kph
            .is_some_and(|speed| !speed.is_finite() || speed <= 0.0)
        {
            return Err(ScenarioError::invalid("'max_speed_kph' must be above 0"));
        }
        let edges = self.select(&change.selector)?;
        match when {
            Some(when) => self.set_edges_timed(index, &edges, set, when)?,
            None => self.set_values(index, &edges, set)?,
        }
        Ok(edges.len())
    }

    pub(crate) fn set_values(&mut self, index: u32, edges: &[u32], set: &EdgeValues) -> Result<()> {
        if set
            .max_speed_kph
            .is_some_and(|speed| !speed.is_finite() || speed <= 0.0)
        {
            return Err(ScenarioError::invalid("'max_speed_kph' must be above 0"));
        }
        for &edge in edges {
            self.set_attributes(index, edge, set);
        }
        if let Some(direction) = set.direction {
            let modes = set.direction_modes.bits_or(AccessMask::VEHICLES);
            self.set_direction(index, edges, direction, modes)?;
        }
        Ok(())
    }

    fn set_attributes(&mut self, index: u32, edge: u32, set: &EdgeValues) {
        if let Some(speed) = set.max_speed_kph {
            self.write(index, edge, Property::MaxSpeed, speed.to_bits());
            self.edit(edge).attributes.max_speed_kph = Some(speed);
        }
        if let Some(highway) = set.highway {
            self.write(index, edge, Property::Highway, highway as u32);
            let attributes = &mut self.edit(edge).attributes;
            attributes.highway = highway;
            attributes.road_class = highway.road_class();
        }
        if let Some(surface) = set.surface {
            self.write(index, edge, Property::Surface, surface as u32);
            self.edit(edge).attributes.surface = surface;
        }
        if let Some(smoothness) = set.smoothness {
            self.write(index, edge, Property::Smoothness, smoothness as u32);
            self.edit(edge).attributes.smoothness = smoothness;
        }
        if let Some(lanes) = set.lanes {
            self.write(index, edge, Property::Lanes, lanes.into());
            self.edit(edge).attributes.lanes = Some(lanes);
        }
        if let Some(toll) = set.toll {
            self.write(index, edge, Property::Toll, toll.into());
            self.edit(edge).attributes.is_toll = toll;
        }
        for (&mode, &value) in &set.access {
            self.set_access(index, edge, mode.bits(), value);
        }
    }

    /// Time limits work for what the time rules of an edge can say.
    fn set_edges_timed(
        &mut self,
        index: u32,
        edges: &[u32],
        set: &EdgeValues,
        when: &When,
    ) -> Result<()> {
        let fixed = [
            ("highway", set.highway.is_some()),
            ("surface", set.surface.is_some()),
            ("smoothness", set.smoothness.is_some()),
            ("lanes", set.lanes.is_some()),
            ("toll", set.toll.is_some()),
            (
                "access: destination",
                set.access.values().any(|v| *v == AccessValue::Destination),
            ),
            (
                "direction: both",
                set.direction == Some(DirectionValue::Both),
            ),
        ];
        if let Some((name, _)) = fixed.iter().find(|(_, given)| *given) {
            return Err(needs_moment(name));
        }
        for &edge in edges {
            if let Some(speed) = set.max_speed_kph {
                let value = TimedValue::MaxSpeed(speed.to_bits());
                if self.write_timed(index, edge, value, when)? {
                    self.add_rules(edge, when, TemporalEffect::MaxSpeed(speed), 0)?;
                }
            }
            for (&mode, &value) in &set.access {
                let timed = TimedValue::Access(mode.bits(), value != AccessValue::No);
                self.write_timed(index, edge, timed, when)?;
                if value == AccessValue::No {
                    self.add_rules(edge, when, TemporalEffect::Closed, mode.bits())?;
                    continue;
                }
                // Only the modes that the edge denies at other times.
                let attributes = &self.edit(edge).attributes;
                let denied = mode.bits() & !attributes.access_mask.0;
                if denied != 0 {
                    self.add_rules(edge, when, TemporalEffect::OpenOnly, denied)?;
                    let edit = self.edit(edge);
                    edit.attributes.conditional_access.0 |= denied;
                }
            }
            if let Some(direction) = set.direction {
                let effect = match direction {
                    DirectionValue::Forward => TemporalEffect::ForwardOnly,
                    _ => TemporalEffect::BackwardOnly,
                };
                let modes = set.direction_modes.bits_or(AccessMask::VEHICLES);
                let value = TimedValue::Direction(modes, direction == DirectionValue::Forward);
                self.write_timed(index, edge, value, when)?;
                self.add_rules(edge, when, effect, modes)?;
            }
        }
        Ok(())
    }

    /// Opens the wanted directions with the access of the other direction
    /// and closes the unwanted one.
    fn set_direction(
        &mut self,
        index: u32,
        edges: &[u32],
        direction: DirectionValue,
        modes: u16,
    ) -> Result<()> {
        let twins = self.twins(edges);
        let mut streets = edges.to_vec();
        streets.extend(twins.values());
        streets.sort_unstable();
        streets.dedup();
        let mut missing = Vec::new();
        let before = streets
            .iter()
            .map(|&edge| {
                let attributes = &self.edit(edge).attributes;
                (
                    edge,
                    (attributes.access_mask.0, attributes.destination_only.0),
                )
            })
            .collect::<FxHashMap<_, _>>();
        for &edge in &streets {
            let forward = self.source_direction(edge) >= 0;
            let wanted = match direction {
                DirectionValue::Both => true,
                DirectionValue::Forward => forward,
                DirectionValue::Backward => !forward,
            };
            if !wanted {
                let denied = modes & before[&edge].0;
                // The last direction of a street cannot go away unseen.
                if denied != 0 && !twins.contains_key(&edge) {
                    missing.push(edge);
                }
                self.set_access(index, edge, modes, AccessValue::No);
                continue;
            }
            let Some(twin) = twins.get(&edge) else {
                if direction == DirectionValue::Both {
                    missing.push(edge);
                }
                continue;
            };
            let (access, destination) = before[twin];
            let opened = modes & access & !before[&edge].0;
            let limited = opened & destination;
            if opened & !limited != 0 {
                self.set_access(index, edge, opened & !limited, AccessValue::Yes);
            }
            if limited != 0 {
                self.set_access(index, edge, limited, AccessValue::Destination);
            }
        }
        if !missing.is_empty() {
            let message = format!("{} edges have no opposite edge", missing.len());
            let edges = missing.iter().map(|&edge| self.edited.draft_id(edge));
            self.reverse_needed = edges.collect();
            return Err(ScenarioError::internal(message));
        }
        Ok(())
    }

    /// The opposite edge of each edge of `edges`, for both edges of a pair.
    fn twins(&self, edges: &[u32]) -> FxHashMap<u32, u32> {
        let mut twins = FxHashMap::default();
        for &edge in edges {
            if let Some(twin) = self.twin(edge) {
                twins.insert(edge, twin);
                twins.insert(twin, edge);
            }
        }
        twins
    }

    fn adjust(&mut self, change: &AdjustChange, when: Option<&When>) -> Result<usize> {
        let modes = change.modes.bits();
        let speed = change.speed_factor.unwrap_or(1.0);
        let cost = change.cost_factor.unwrap_or(1.0);
        let positive = |factor: f64| factor.is_finite() && factor > 0.0;
        let (time, money) = (
            change.add_time_s.unwrap_or(0.0),
            change.add_cost.unwrap_or(0.0),
        );
        if !positive(speed) || !positive(cost) || !time.is_finite() || !money.is_finite() {
            return Err(ScenarioError::invalid(
                "'speed_factor' and 'cost_factor' must be above 0; use a 'close' change to close an edge",
            ));
        }
        if when.is_some() && (change.cost_factor.is_some() || time != 0.0 || money != 0.0) {
            return Err(needs_moment("cost_factor, add_time_s and add_cost"));
        }
        let edges = self.select(&change.selector)?;
        for &edge in &edges {
            match when {
                Some(when) => {
                    self.add_rules(edge, when, TemporalEffect::SpeedFactor(speed as f32), modes)?;
                }
                None => self.adjust_edge(EdgeAdjustment {
                    edge,
                    modes,
                    traffic_speed_kph: None,
                    speed_factor: speed,
                    cost_factor: cost,
                    add_time_s: time,
                    add_cost: money,
                }),
            }
        }
        Ok(edges.len())
    }

    fn schedule(&mut self, change: &ScheduleChange) -> Result<usize> {
        let edges = self.select(&change.selector)?;
        self.has_time_rules |= !edges.is_empty();
        for &edge in &edges {
            let edit = self.edit(edge);
            if change.replace || change.open {
                edit.rules.clear();
            }
            edit.rules.extend(change.rules.iter().cloned());
            let directed = change.rules.iter().any(|rule| {
                matches!(
                    rule.effect,
                    TemporalEffect::ForwardOnly | TemporalEffect::BackwardOnly
                )
            });
            if change.open || directed {
                edit.flags &= !EDGE_FLAG_TEMPORAL_MATERIALIZED_DIRECTION;
            }
        }
        Ok(edges.len())
    }

    fn turns(&mut self, change: &TurnsChange) -> Result<usize> {
        let modes = change.modes.bits_or(AccessMask::ALL);
        let topology = self.topology.clone();
        let relations = change.relations.iter().copied().collect::<FxHashSet<_>>();
        if change.from.is_none() && change.to.is_none() && relations.is_empty() {
            return Err(ScenarioError::invalid(
                "a turn needs 'from' and 'to', or 'relations'",
            ));
        }
        if change.action == TurnAction::Ban && (change.from.is_none() || change.to.is_none()) {
            return Err(ScenarioError::invalid(
                "a banned turn needs 'from' and 'to'",
            ));
        }
        let select = |selector: &Option<Selector>| {
            selector
                .as_ref()
                .map(|selector| self.select(selector))
                .transpose()
        };
        let (from, to) = (select(&change.from)?, select(&change.to)?);
        let at_junction = |edge: u32| {
            change.via.as_ref().is_none_or(|via| {
                let node = topology.routing_edge(edge as usize).to.0 as usize;
                let node = &topology.nodes[node];
                distance_m(via, node.lon(), node.lat()) <= via.radius_m
            })
        };
        if change.action == TurnAction::Ban {
            let mut leaving = FxHashMap::<u32, Vec<u32>>::default();
            for edge in to.unwrap_or_default() {
                let node = topology.routing_edge(edge as usize).from.0;
                leaving.entry(node).or_default().push(edge);
            }
            let mut count = 0;
            let restrictions = self.builder.turn_restrictions();
            for edge in from.unwrap_or_default() {
                if !at_junction(edge) {
                    continue;
                }
                let node = topology.routing_edge(edge as usize).to.0;
                for &next in leaving.get(&node).into_iter().flatten() {
                    restrictions.push(TurnRestriction {
                        relation_id: 0,
                        kind: TurnRestrictionKind::NoTurn,
                        edge_path: vec![EdgeId(edge), EdgeId(next)],
                        mode_mask: AccessMask::new(modes),
                        condition: None,
                    });
                    count += 1;
                }
            }
            return Ok(count);
        }

        let contains = |edges: &Option<Vec<u32>>, edge: u32| {
            edges
                .as_ref()
                .is_none_or(|edges| edges.binary_search(&edge).is_ok())
        };
        let by_edges = from.is_some() || to.is_some();
        let mut count = 0;
        self.builder.turn_restrictions().retain_mut(|restriction| {
            let path = &restriction.edge_path;
            let (Some(first), Some(last)) = (path.first(), path.last()) else {
                return true;
            };
            // A mandatory turn forbids the other ones, so a turn from its
            // first edge onto another edge is allowed when it goes.
            let wanted = match restriction.kind {
                TurnRestrictionKind::NoTurn => contains(&to, last.0),
                TurnRestrictionKind::OnlyTurn => to.is_none() || !contains(&to, last.0),
            };
            let matches = relations.contains(&restriction.relation_id)
                || (by_edges && contains(&from, first.0) && wanted && at_junction(first.0));
            if !matches || restriction.mode_mask.0 & modes == 0 {
                return true;
            }
            count += 1;
            restriction.mode_mask.0 &= !modes;
            restriction.mode_mask.0 != 0
        });
        Ok(count)
    }
}

fn no_limits(when: Option<&When>, name: &str) -> Result<()> {
    when.map_or(Ok(()), |_| Err(needs_moment(name)))
}

fn needs_moment(name: &str) -> ScenarioError {
    ScenarioError::invalid(format!(
        "time limits on '{name}' need a fixed moment: give the scenario 'at'"
    ))
}

fn distance_m(via: &Near, lon: f64, lat: f64) -> f64 {
    netweevil_query::distance_to_segment_m([via.lon, via.lat], [lon, lat], [lon, lat])
}

/// The edges that a selector chooses, ascending.
pub fn select(
    topology: &TopologyBundle,
    names: Option<&[String]>,
    selector: &Selector,
) -> Result<Vec<u32>> {
    if !selector.refs.is_empty() {
        return Err(ScenarioError::invalid(
            "'refs' name edges of a 'network_edit' change, and the scenario has none",
        ));
    }
    let anchored = selector.all
        || !selector.edges.is_empty()
        || !selector.features.is_empty()
        || !selector.names.is_empty()
        || !selector.attributes.is_empty()
        || selector.area.is_some()
        || selector.within.is_some()
        || selector.near.is_some()
        || !selector.cells.is_empty();
    if !anchored {
        return Err(ScenarioError::invalid(
            "'where' needs one of edges, refs, features, area, within, near, cells, names, attributes or all: true",
        ));
    }
    if let Some(unknown) = selector
        .edges
        .iter()
        .find(|edge| **edge as usize >= topology.edge_count())
    {
        return Err(ScenarioError::invalid(format!(
            "edge {unknown} is not in the dataset"
        )));
    }
    for name in selector.attributes.keys() {
        if topology.feature_attributes.column_index(name).is_none() {
            return Err(ScenarioError::invalid(format!(
                "the dataset has no source attribute '{name}'"
            )));
        }
    }
    let name_ids = if selector.names.is_empty() {
        FxHashSet::default()
    } else {
        let names =
            names.ok_or_else(|| ScenarioError::invalid("the dataset has no street names"))?;
        let wanted = selector
            .names
            .iter()
            .map(|name| name.to_lowercase())
            .collect::<FxHashSet<_>>();
        names
            .iter()
            .enumerate()
            .filter(|(_, name)| wanted.contains(&name.to_lowercase()))
            .map(|(index, _)| index as u32)
            .collect()
    };
    let features = selector.features.iter().copied().collect::<FxHashSet<_>>();
    let modes = selector.modes.bits();
    let test = |edge: usize| {
        if !features.is_empty() && !features.contains(&topology.edge_source_way_id(edge)) {
            return false;
        }
        if !selector.names.is_empty()
            && !topology
                .edge_name_index(edge)
                .is_some_and(|name| name_ids.contains(&name))
        {
            return false;
        }
        if let Some(direction) = selector.direction
            && direction != DirectionValue::Both
            && (topology.edge_source_direction(edge) >= 0) != (direction == DirectionValue::Forward)
        {
            return false;
        }
        let profile = topology.edge_profile(edge);
        let one_of = |list: &[String], name: &str| {
            list.iter()
                .any(|value| topology.edge_attribute_matches(edge, name, value))
        };
        (selector.highway.is_empty() || selector.highway.contains(&profile.highway))
            && (selector.road_class.is_empty() || selector.road_class.contains(&profile.road_class))
            && (selector.surface.is_empty() || selector.surface.contains(&profile.surface))
            && (modes == 0 || profile.access_mask.0 & modes != 0)
            && selector.max_speed_kph.as_ref().is_none_or(|range| {
                profile.max_speed_kph.is_some_and(|speed| {
                    range.above.is_none_or(|above| speed > above)
                        && range.below.is_none_or(|below| speed < below)
                })
            })
            && selector
                .attributes
                .iter()
                .all(|(name, values)| one_of(values.as_slice(), name))
    };

    // The narrowest lists first, then the tests on what they leave.
    let mut lists = Vec::<Vec<u32>>::new();
    if !selector.edges.is_empty() {
        let mut edges = selector.edges.clone();
        edges.sort_unstable();
        edges.dedup();
        lists.push(edges);
    }
    for (area, whole) in [(&selector.area, false), (&selector.within, true)] {
        if let Some(area) = area {
            let polygons = area.polygons();
            if polygons
                .iter()
                .any(|rings| rings.first().is_none_or(|ring| ring.len() < 3))
            {
                return Err(ScenarioError::invalid(
                    "a polygon needs an outer ring with at least 3 points",
                ));
            }
            lists.push(edges_in_polygons(topology, &polygons, whole));
        }
    }
    if let Some(near) = &selector.near {
        if !(near.radius_m > 0.0 && near.lon.is_finite() && near.lat.is_finite()) {
            return Err(ScenarioError::invalid("'radius_m' must be above 0"));
        }
        lists.push(edges_near(topology, near.lon, near.lat, near.radius_m));
    }
    let cells = (!selector.cells.is_empty())
        .then(|| netweevil_h3::CellSet::parse(&selector.cells))
        .transpose()
        .map_err(|error| ScenarioError::invalid(format!("'cells': {error:#}")))?;
    let test = |edge: usize| {
        test(edge)
            && cells.as_ref().is_none_or(|cells| {
                let (lon, lat) = netweevil_h3::edge_midpoint(topology, edge);
                cells.contains(lon, lat)
            })
    };
    let mut edges = if lists.is_empty() {
        select_edges(topology, test)
    } else {
        let mut first = lists.remove(0);
        first.retain(|edge| {
            lists.iter().all(|list| list.binary_search(edge).is_ok()) && test(*edge as usize)
        });
        first
    };
    if let Some(except) = &selector.except {
        let left_out = select(topology, names, except)?;
        edges.retain(|edge| left_out.binary_search(edge).is_err());
    }
    if selector.required && edges.is_empty() {
        return Err(ScenarioError::invalid(
            "'where' is required to match and matches no edge",
        ));
    }
    Ok(edges)
}
