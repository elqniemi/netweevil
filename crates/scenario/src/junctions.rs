//! The `signals` change: signal plans, transit priority and other control of
//! junctions.
//!
//! [`apply`] writes an [`Approach`] to the network patch for each edge that
//! enters a chosen junction. Routing costs and both simulation engines read
//! these approaches from the patched topology.

use netweevil_core::{
    Approach, ApproachControl, DEFAULT_SIGNAL_CYCLE_S, DEFAULT_SIGNAL_GREEN_SHARE, RoadClass,
    SignalPriority, SignalTiming, TopologyBundle,
};
use netweevil_query::{
    NetworkPatchBuilder, distance_to_segment_m, point_in_polygons, select_edges,
};
use rustc_hash::{FxHashMap, FxHashSet};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{ModeList, Result, ScenarioError, Selector, select};

/// Control of junctions. A member that is absent leaves what is there.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalsChange {
    #[serde(rename = "where")]
    pub junctions: JunctionSelector,
    /// Only these approaches of the junctions change; all when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approaches: Option<Selector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub control: Option<JunctionControl>,
    /// The approaches with the right of way, for `priority` and `stop`. The
    /// approaches of the highest road class when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub major: Option<Selector>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<SignalPlan>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<TransitPriority>,
    /// Mean delay of the approaches for routing, in place of the one that
    /// follows from the control.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delay_s: Option<f64>,
    /// The same as `control: none`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub remove: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JunctionControl {
    Signals,
    /// The major approaches go, the others give way.
    Priority,
    /// The major approaches go, the others stop.
    Stop,
    AllWayStop,
    Roundabout,
    None,
}

/// A fixed plan: one green per cycle, or phases.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalPlan {
    /// 60 when absent, or the sum of the phases.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cycle_s: Option<f64>,
    /// Green part of the cycle of every approach; 0.55 when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub green_share: Option<f64>,
    /// Time of the start of a cycle, in seconds from the start of the
    /// simulation. Drawn from the seed when absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offset_s: Option<f64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub phases: Vec<SignalPhase>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SignalPhase {
    pub green_s: f64,
    /// All red after the green.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clearance_s: Option<f64>,
    /// The approaches with green; those that no other phase names when
    /// absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approaches: Option<Selector>,
}

/// Longer greens for some modes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransitPriority {
    /// Buses when absent.
    #[serde(default, skip_serializing_if = "ModeList::is_empty")]
    pub modes: ModeList,
    #[serde(default = "ten")]
    pub early_green_s: f64,
    #[serde(default = "ten")]
    pub extension_s: f64,
}

fn ten() -> f64 {
    10.0
}

/// Chooses junctions: node ids, or the members of an edge selector, which
/// choose the junctions that a chosen edge enters.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Map<String, Value>", into = "Map<String, Value>")]
pub struct JunctionSelector {
    pub nodes: Vec<u32>,
    pub edges: Option<Selector>,
}

impl TryFrom<Map<String, Value>> for JunctionSelector {
    type Error = serde_json::Error;

    fn try_from(mut members: Map<String, Value>) -> std::result::Result<Self, Self::Error> {
        let nodes = members
            .remove("nodes")
            .map(serde_json::from_value)
            .transpose()?
            .unwrap_or_default();
        let edges = (!members.is_empty())
            .then(|| serde_json::from_value(Value::Object(members)))
            .transpose()?;
        Ok(Self { nodes, edges })
    }
}

impl From<JunctionSelector> for Map<String, Value> {
    fn from(selector: JunctionSelector) -> Self {
        let mut members = match serde_json::to_value(&selector.edges) {
            Ok(Value::Object(members)) => members,
            _ => Map::new(),
        };
        if !selector.nodes.is_empty() {
            members.insert("nodes".into(), selector.nodes.into());
        }
        members
    }
}

/// What a `signals` change did: the changed approaches, each with a number
/// that is equal for equal control.
pub(crate) struct Applied {
    pub(crate) approaches: Vec<(u32, u32)>,
    pub(crate) junctions: usize,
}

pub(crate) fn apply(
    builder: &mut NetworkPatchBuilder,
    names: Option<&[String]>,
    change: &SignalsChange,
) -> Result<Applied> {
    check(change)?;
    let topology = builder.topology().clone();
    let control = if change.remove {
        Some(JunctionControl::None)
    } else {
        change.control
    };
    let mut by_node = approaches_by_node(&topology, names, &change.junctions)?;
    by_node.retain(|(node, approaches)| {
        let controlled = || {
            approaches
                .iter()
                .any(|&edge| builder.approach(edge).is_some())
        };
        match control {
            Some(JunctionControl::None) => controlled(),
            Some(_) => {
                change.junctions.nodes.contains(node)
                    || controlled()
                    || neighbours(&topology, approaches) >= 3
            }
            None => approaches.iter().any(|&edge| {
                builder
                    .approach(edge)
                    .is_some_and(|approach| approach.control == ApproachControl::Signal)
            }),
        }
    });

    let mut applied = Applied {
        approaches: Vec::new(),
        junctions: 0,
    };
    for (node, all) in by_node {
        let of_junction = |selector: &Selector| choose(&topology, names, selector, &all);
        let changed = match &change.approaches {
            Some(selector) => of_junction(selector)?,
            None => all.clone(),
        };
        if changed.is_empty() {
            continue;
        }
        applied.junctions += 1;
        let major = match (control, &change.major) {
            (Some(JunctionControl::Priority | JunctionControl::Stop), Some(selector)) => {
                of_junction(selector)?
            }
            (Some(JunctionControl::Priority | JunctionControl::Stop), None) => {
                highest_class(&topology, &all)
            }
            _ => Vec::new(),
        };
        let timings = change
            .plan
            .as_ref()
            .map(|plan| timings(&topology, names, plan, node, &all))
            .transpose()?;
        for edge in changed {
            let minor = !major.contains(&edge);
            let mut approach = match control {
                None => builder.approach(edge),
                Some(JunctionControl::Signals) => Some(ApproachControl::Signal).map(Approach::new),
                Some(JunctionControl::Priority) => {
                    minor.then(|| Approach::new(ApproachControl::GiveWay))
                }
                Some(JunctionControl::Stop) => minor.then(|| Approach::new(ApproachControl::Stop)),
                Some(JunctionControl::AllWayStop) => Some(Approach::new(ApproachControl::Stop)),
                Some(JunctionControl::Roundabout) => {
                    Some(Approach::new(ApproachControl::Roundabout))
                }
                Some(JunctionControl::None) => None,
            };
            if let Some(approach) = &mut approach {
                if approach.control == ApproachControl::Signal {
                    if let Some(timings) = &timings {
                        approach.timing = Some(timings[&edge].clone());
                    }
                    if let Some(priority) = &change.priority {
                        approach.priority = Some(SignalPriority {
                            modes: priority.modes.bits_or(netweevil_core::AccessMask::BUS),
                            early_green_s: priority.early_green_s,
                            extension_s: priority.extension_s,
                        });
                    }
                }
                if change.delay_s.is_some() {
                    approach.delay_s = change.delay_s;
                }
            }
            let content = format!("{approach:?}");
            let hash = twox_hash::XxHash3_128::oneshot(content.as_bytes()) as u32;
            builder.set_approach(edge, approach);
            applied.approaches.push((edge, hash));
        }
    }
    Ok(applied)
}

fn check(change: &SignalsChange) -> Result<()> {
    let says_nothing = change.control.is_none()
        && change.plan.is_none()
        && change.priority.is_none()
        && change.delay_s.is_none()
        && !change.remove;
    if says_nothing {
        return Err(ScenarioError::invalid(
            "a 'signals' change needs 'control', 'plan', 'priority', 'delay_s' or 'remove'",
        ));
    }
    let signals = matches!(change.control, None | Some(JunctionControl::Signals));
    if (change.plan.is_some() || change.priority.is_some()) && (change.remove || !signals) {
        return Err(ScenarioError::invalid(
            "'plan' and 'priority' need signals: use control 'signals'",
        ));
    }
    let not_negative = |value: f64| value.is_finite() && value >= 0.0;
    if let Some(plan) = &change.plan {
        let positive = |value: f64| value.is_finite() && value > 0.0;
        if plan
            .cycle_s
            .is_some_and(|cycle| !(positive(cycle) && cycle >= 1.0))
            || plan
                .green_share
                .is_some_and(|share| !positive(share) || share > 1.0)
            || plan.offset_s.is_some_and(|offset| !offset.is_finite())
            || plan.phases.iter().any(|phase| {
                !positive(phase.green_s) || !not_negative(phase.clearance_s.unwrap_or(0.0))
            })
        {
            return Err(ScenarioError::invalid(
                "a plan needs 'cycle_s' from 1 on, 'green_share' above 0 and up to 1, and phases with 'green_s' above 0",
            ));
        }
        if !plan.phases.is_empty() && plan.green_share.is_some() {
            return Err(ScenarioError::invalid(
                "a plan has 'green_share' or 'phases', not both",
            ));
        }
    }
    let priority = change.priority.as_ref();
    if priority.is_some_and(|p| !not_negative(p.early_green_s) || !not_negative(p.extension_s))
        || change.delay_s.is_some_and(|delay| !not_negative(delay))
    {
        return Err(ScenarioError::invalid(
            "'early_green_s', 'extension_s' and 'delay_s' cannot be negative",
        ));
    }
    Ok(())
}

/// The chosen nodes and the edges that enter each, both rising.
fn approaches_by_node(
    topology: &TopologyBundle,
    names: Option<&[String]>,
    selector: &JunctionSelector,
) -> Result<Vec<(u32, Vec<u32>)>> {
    if let Some(unknown) = selector
        .nodes
        .iter()
        .find(|node| **node as usize >= topology.nodes.len())
    {
        return Err(ScenarioError::invalid(format!(
            "node {unknown} is not in the dataset"
        )));
    }
    let mut nodes = selector.nodes.iter().copied().collect::<FxHashSet<_>>();
    if let Some(edges) = &selector.edges {
        // A place chooses the junctions inside it, not those at the far end
        // of an edge that touches it.
        let areas = [&edges.area, &edges.within].map(|area| area.as_ref().map(|a| a.polygons()));
        let inside = |node: u32| {
            let point = &topology.nodes[node as usize];
            let point = [point.lon(), point.lat()];
            areas
                .iter()
                .flatten()
                .all(|polygons| point_in_polygons(point, polygons))
                && edges.near.as_ref().is_none_or(|near| {
                    distance_to_segment_m([near.lon, near.lat], point, point) <= near.radius_m
                })
        };
        let mut edges = edges.clone();
        if let Some(within) = edges.within.take() {
            edges.area.get_or_insert(within);
        }
        nodes.extend(
            select(topology, names, &edges)?
                .into_iter()
                .map(|edge| topology.routing_edge(edge as usize).to.0)
                .filter(|&node| inside(node)),
        );
    } else if nodes.is_empty() {
        return Err(ScenarioError::invalid(
            "'where' of a 'signals' change needs 'nodes', 'near', 'area' or another selector",
        ));
    }
    let mut by_node = FxHashMap::<u32, Vec<u32>>::default();
    let target = |edge: usize| topology.routing_edge(edge).to.0;
    for edge in select_edges(topology, |edge| nodes.contains(&target(edge))) {
        by_node.entry(target(edge as usize)).or_default().push(edge);
    }
    let mut by_node = by_node.into_iter().collect::<Vec<_>>();
    by_node.sort_unstable();
    Ok(by_node)
}

/// The approaches that a selector chooses. Filters alone are enough here.
fn choose(
    topology: &TopologyBundle,
    names: Option<&[String]>,
    selector: &Selector,
    approaches: &[u32],
) -> Result<Vec<u32>> {
    let mut selector = selector.clone();
    if selector.edges.is_empty() {
        selector.edges = approaches.to_vec();
    } else {
        selector.edges.retain(|edge| approaches.contains(edge));
        if selector.edges.is_empty() {
            return Ok(Vec::new());
        }
    }
    select(topology, names, &selector)
}

fn neighbours(topology: &TopologyBundle, approaches: &[u32]) -> usize {
    approaches
        .iter()
        .map(|&edge| topology.routing_edge(edge as usize).from.0)
        .collect::<FxHashSet<_>>()
        .len()
}

/// The approaches of the highest road class; none when all have the same.
fn highest_class(topology: &TopologyBundle, approaches: &[u32]) -> Vec<u32> {
    let rank = |edge: u32| match topology.edge_profile(edge as usize).road_class {
        RoadClass::Motorway => 0,
        RoadClass::Trunk => 1,
        RoadClass::Primary => 2,
        RoadClass::Secondary => 3,
        RoadClass::Tertiary => 4,
        RoadClass::Residential | RoadClass::Unknown => 5,
        RoadClass::Service => 6,
        RoadClass::Track | RoadClass::Ferry => 7,
        RoadClass::Path => 8,
    };
    let highest = approaches.iter().map(|&edge| rank(edge)).min();
    let major = approaches
        .iter()
        .copied()
        .filter(|&edge| Some(rank(edge)) == highest)
        .collect::<Vec<_>>();
    if major.len() == approaches.len() {
        Vec::new()
    } else {
        major
    }
}

/// The timing of each approach of a junction.
fn timings(
    topology: &TopologyBundle,
    names: Option<&[String]>,
    plan: &SignalPlan,
    node: u32,
    approaches: &[u32],
) -> Result<FxHashMap<u32, SignalTiming>> {
    if plan.phases.is_empty() {
        let mut timing = SignalTiming::simple(
            plan.cycle_s.unwrap_or(DEFAULT_SIGNAL_CYCLE_S),
            plan.green_share.unwrap_or(DEFAULT_SIGNAL_GREEN_SHARE),
        );
        timing.offset_s = plan.offset_s;
        return Ok(approaches
            .iter()
            .map(|&edge| (edge, timing.clone()))
            .collect());
    }
    let named = plan
        .phases
        .iter()
        .map(|phase| {
            phase
                .approaches
                .as_ref()
                .map(|selector| choose(topology, names, selector, approaches))
                .transpose()
        })
        .collect::<Result<Vec<_>>>()?;
    let rest = approaches
        .iter()
        .copied()
        .filter(|edge| !named.iter().flatten().any(|list| list.contains(edge)))
        .collect::<Vec<_>>();
    if !rest.is_empty() && named.iter().all(Option::is_some) {
        return Err(ScenarioError::invalid(format!(
            "{} approaches of node {node} have no phase, for example edge {}; leave out 'approaches' in one phase to give it the others",
            rest.len(),
            rest[0]
        )));
    }
    let mut greens = FxHashMap::<u32, Vec<(f64, f64)>>::default();
    let mut start = 0.0;
    for (phase, named) in plan.phases.iter().zip(named) {
        let end = start + phase.green_s;
        for edge in named.unwrap_or_else(|| rest.clone()) {
            let windows = greens.entry(edge).or_default();
            match windows.last_mut() {
                Some(last) if last.1 == start => last.1 = end,
                _ => windows.push((start, end)),
            }
        }
        start = end + phase.clearance_s.unwrap_or(0.0);
    }
    let cycle_s = plan.cycle_s.unwrap_or(start);
    if cycle_s < start - 1e-9 {
        return Err(ScenarioError::invalid(format!(
            "the phases take {start} s, and 'cycle_s' is {cycle_s}"
        )));
    }
    Ok(greens
        .into_iter()
        .map(|(edge, green)| {
            let timing = SignalTiming {
                cycle_s,
                green,
                offset_s: plan.offset_s,
                group: Some(node),
            };
            (edge, timing)
        })
        .collect())
}
