//! The `traffic` changes of a scenario.
//!
//! Every rule goes into a [`TrafficOverlay`] over the measured speeds. A rule
//! without time limits changes the profile metric too, so that requests
//! without a departure time meet it.

use netweevil_core::{AccessMask, TopologyBundle};
use netweevil_query::{
    EdgeAdjustment, LiveTrafficDirection, TrafficEffect, TrafficOverlay, TrafficRule, select_edges,
};
use rustc_hash::FxHashMap;
use time::OffsetDateTime;

use super::{Evaluator, Property, TimedValue};
use crate::time::{Holidays, parse_holidays};
use crate::{
    AccessValue, LivePolicy, Result, ScenarioError, TrafficChange, TrafficPeriod, TrafficValue,
    When,
};

/// What a scenario changes about traffic, for every motorized profile.
#[derive(Debug, Clone, Default)]
pub struct TrafficState {
    pub overlay: TrafficOverlay,
    /// Traffic set in place of the loaded one.
    pub set: Option<String>,
    pub ignore_live: bool,
}

impl TrafficState {
    pub fn is_empty(&self) -> bool {
        self.overlay.is_empty() && self.set.is_none() && !self.ignore_live
    }
}

impl TrafficChange {
    /// Some value counts only at some times of the week.
    pub fn has_periods(&self) -> bool {
        [&self.speed_kph, &self.factor]
            .iter()
            .any(|value| matches!(value, Some(TrafficValue::Periods(_))))
    }

    /// The change at one moment; `None` when nothing of it holds then.
    pub(super) fn at(&self, moment: OffsetDateTime, holidays: &Holidays) -> Result<Option<Self>> {
        let mut fixed = self.clone();
        for value in [&mut fixed.speed_kph, &mut fixed.factor] {
            if let Some(TrafficValue::Periods(periods)) = value {
                let mut found = None;
                for period in periods.iter() {
                    if period.when().holds_at(moment, holidays)? {
                        found = Some(TrafficValue::Always(period.value));
                    }
                }
                *value = found;
            }
        }
        let idle = fixed.speed_kph.is_none()
            && fixed.factor.is_none()
            && !fixed.closed
            && fixed.updates.is_empty()
            && fixed.live.is_none()
            && fixed.set.is_none();
        Ok((!idle).then_some(fixed))
    }
}

impl Evaluator<'_> {
    pub(super) fn traffic(
        &mut self,
        index: u32,
        change: &TrafficChange,
        when: Option<&When>,
        holidays: &[String],
    ) -> Result<usize> {
        let sets_speed = change.speed_kph.is_some() || change.factor.is_some() || change.closed;
        if change.speed_kph.is_some() && change.factor.is_some() {
            return Err(ScenarioError::invalid(
                "a 'traffic' change takes 'speed_kph' or 'factor', not both",
            ));
        }
        if change.closed && (change.speed_kph.is_some() || change.factor.is_some()) {
            return Err(ScenarioError::invalid(
                "'closed' takes no 'speed_kph' and no 'factor'",
            ));
        }
        let needs_where = change.speed_kph.is_some() || change.closed;
        if needs_where && change.selector.is_none() || !sets_speed && change.selector.is_some() {
            return Err(ScenarioError::invalid(
                "'speed_kph' and 'closed' need 'where', and 'where' needs one of them or 'factor'",
            ));
        }
        if !sets_speed && change.updates.is_empty() && change.live.is_none() && change.set.is_none()
        {
            return Err(ScenarioError::invalid(
                "a 'traffic' change needs speed_kph, factor, closed, updates, live or set",
            ));
        }
        if when.is_some() && (change.live.is_some() || change.set.is_some()) {
            return Err(super::needs_moment("live and set"));
        }
        if let Some(live) = change.live {
            self.traffic.ignore_live = live == LivePolicy::Ignore;
        }
        if let Some(set) = &change.set {
            self.traffic.set = Some(set.clone());
        }
        if when.is_some() || change.has_periods() {
            self.traffic.overlay.holidays = parse_holidays(holidays)?;
        }
        let modes = change.modes.bits_or(AccessMask::MOTOR_VEHICLES) & AccessMask::MOTOR_VEHICLES;
        if modes == 0 {
            return Err(ScenarioError::invalid(
                "traffic binds motor vehicles only; use an 'adjust' change for other modes",
            ));
        }
        let mut count = 0;
        if sets_speed {
            let edges = match &change.selector {
                Some(selector) => self.select(selector)?,
                // A factor on the whole network.
                None => (0..self.topology.edge_count() as u32).collect(),
            };
            count += edges.len();
            let values = |value: &TrafficValue| match value {
                TrafficValue::Always(value) => vec![(None, *value)],
                TrafficValue::Periods(periods) => periods
                    .iter()
                    .map(|period: &TrafficPeriod| (Some(period.when()), period.value))
                    .collect::<Vec<_>>(),
            };
            if change.closed {
                self.traffic_rule(index, TrafficEffect::Closed, modes, &edges, when, None)?;
            }
            for (period, speed) in change.speed_kph.iter().flat_map(values) {
                let effect = TrafficEffect::SpeedKph(speed);
                self.traffic_rule(index, effect, modes, &edges, when, period.as_ref())?;
            }
            for (period, factor) in change.factor.iter().flat_map(values) {
                let effect = TrafficEffect::Factor(factor);
                self.traffic_rule(index, effect, modes, &edges, when, period.as_ref())?;
            }
        }
        if !change.updates.is_empty() {
            let edges = edges_by_feature(&self.topology, change);
            for update in &change.updates {
                let effect = match (update.closed, update.speed_kph) {
                    (true, None) => TrafficEffect::Closed,
                    (false, Some(speed)) => TrafficEffect::SpeedKph(speed),
                    _ => {
                        return Err(ScenarioError::invalid(format!(
                            "the update of feature {} needs 'closed': true or 'speed_kph'",
                            update.feature_id
                        )));
                    }
                };
                let found = edges
                    .get(&update.feature_id)
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter(|&edge| {
                        let backward = self.topology.edge_source_direction(edge as usize) < 0;
                        match update.direction {
                            LiveTrafficDirection::Both => true,
                            LiveTrafficDirection::Forward => !backward,
                            LiveTrafficDirection::Backward => backward,
                        }
                    })
                    .collect::<Vec<_>>();
                if found.is_empty() {
                    self.warnings.push(format!(
                        "a traffic update names the feature {}, which has no edge in the dataset",
                        update.feature_id
                    ));
                }
                count += found.len();
                self.traffic_rule(index, effect, modes, &found, when, None)?;
            }
        }
        Ok(count)
    }

    fn traffic_rule(
        &mut self,
        index: u32,
        effect: TrafficEffect,
        modes: u16,
        edges: &[u32],
        when: Option<&When>,
        period: Option<&When>,
    ) -> Result<()> {
        if edges.is_empty() {
            return Ok(());
        }
        let limits = match (when, period) {
            (Some(when), Some(period)) => {
                if !when.days.is_empty() || !when.hours.is_empty() {
                    return Err(ScenarioError::invalid(
                        "'when' takes only 'from' and 'until' next to a list of times",
                    ));
                }
                Some(When {
                    from: when.from.clone(),
                    until: when.until.clone(),
                    ..period.clone()
                })
            }
            (when, period) => when.or(period).cloned(),
        };
        let rules = limits
            .as_ref()
            .map(|limits| limits.rules(netweevil_core::TemporalEffect::Closed, 0))
            .transpose()?
            .unwrap_or_default();
        let in_profile = limits.is_none();
        for &edge in edges {
            match (effect, &limits) {
                (TrafficEffect::Closed, None) => {
                    self.set_access(index, edge, modes, AccessValue::No);
                }
                (TrafficEffect::SpeedKph(speed), None) => {
                    self.write(
                        index,
                        edge,
                        Property::TrafficSpeed,
                        (speed as f32).to_bits(),
                    );
                    self.builder.adjust(EdgeAdjustment {
                        modes,
                        traffic_speed_kph: Some(speed),
                        ..EdgeAdjustment::neutral(edge)
                    });
                }
                (TrafficEffect::Factor(factor), None) => self.builder.adjust(EdgeAdjustment {
                    modes,
                    speed_factor: factor,
                    ..EdgeAdjustment::neutral(edge)
                }),
                (TrafficEffect::SpeedKph(speed), Some(limits)) => {
                    let value = TimedValue::TrafficSpeed((speed as f32).to_bits());
                    self.write_timed(index, edge, value, limits)?;
                }
                _ => {}
            }
        }
        let rule = TrafficRule {
            effect,
            when: rules,
            modes,
            in_profile,
        };
        self.traffic
            .overlay
            .push(rule, edges)
            .map_err(|error| ScenarioError::invalid(error.to_string()))
    }
}

fn edges_by_feature(topology: &TopologyBundle, change: &TrafficChange) -> FxHashMap<i64, Vec<u32>> {
    let mut edges = change
        .updates
        .iter()
        .map(|update| (update.feature_id, Vec::new()))
        .collect::<FxHashMap<i64, Vec<u32>>>();
    for edge in select_edges(topology, |edge| {
        edges.contains_key(&topology.edge_source_way_id(edge))
    }) {
        let feature = topology.edge_source_way_id(edge as usize);
        edges.entry(feature).or_default().push(edge);
    }
    edges
}
