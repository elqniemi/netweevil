//! Traffic speeds that a scenario changes on listed edges.
//!
//! A [`TrafficOverlay`] is a list of rules over the historical and live
//! speeds. [`super::TrafficRouter::on_scenario`] binds it to the engine of a
//! changed network. Both ways to route with traffic read it: the departure
//! bucket takes the rules that hold at the departure, the time-dependent
//! engine evaluates them at every entry time.

use std::collections::HashSet;
use std::sync::Arc;

use anyhow::{Result, bail};
use chrono_tz::Tz;
use netweevil_core::{CompiledEdgeMetric, TemporalRule, TopologyBundle};
use time::{Date, OffsetDateTime};

use super::{
    HistoricalTraffic, LiveTrafficSnapshot, TrafficSpeedPolicy, speed_ratio, traffic_cost,
    unix_seconds,
};
use crate::{NetworkTimezones, in_zone, rule_active};

/// What a traffic rule does to the speed on its edges.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum TrafficEffect {
    /// This speed in place of the measured or profile speed.
    SpeedKph(f64),
    /// A factor on the speed that the earlier rules left.
    Factor(f64),
    Closed,
}

/// One rule of a [`TrafficOverlay`].
#[derive(Debug, Clone)]
pub struct TrafficRule {
    pub effect: TrafficEffect,
    /// Local times at which it holds (one of them); always when empty. The
    /// effects of these rules are not read.
    pub when: Vec<TemporalRule>,
    /// `AccessMask` bits; `0` for all modes.
    pub modes: u16,
    /// The engine's own metric has the effect already
    /// ([`crate::EdgeAdjustment`]), for requests without traffic.
    pub in_profile: bool,
}

/// Rules in the order they apply, and their edges.
#[derive(Debug, Clone, Default)]
pub struct TrafficOverlay {
    rules: Vec<TrafficRule>,
    /// `(edge, rule)`, sorted by [`Self::sort`].
    edge_rules: Vec<(u32, u32)>,
    pub holidays: HashSet<Date>,
}

impl TrafficOverlay {
    pub fn is_empty(&self) -> bool {
        self.edge_rules.is_empty()
    }

    pub fn push(&mut self, rule: TrafficRule, edges: &[u32]) -> Result<()> {
        if let TrafficEffect::SpeedKph(value) | TrafficEffect::Factor(value) = rule.effect
            && !(value.is_finite() && value > 0.0)
        {
            bail!("a traffic speed and a speed factor must be above 0");
        }
        let index = self.rules.len() as u32;
        self.rules.push(rule);
        self.edge_rules
            .extend(edges.iter().map(|&edge| (edge, index)));
        Ok(())
    }

    /// Call it after the last [`Self::push`].
    pub fn sort(&mut self) {
        self.edge_rules.sort_unstable();
    }

    /// Edges with a rule, ascending.
    pub fn edges(&self) -> Vec<u32> {
        let mut edges = self
            .edge_rules
            .iter()
            .map(|(edge, _)| *edge)
            .collect::<Vec<_>>();
        edges.dedup();
        edges
    }
}

/// An overlay for one mode on one changed network.
pub(crate) struct BoundOverlay {
    overlay: Arc<TrafficOverlay>,
    mode_bit: u16,
    zone: Option<Tz>,
    /// `(edge, highest ratio of a measured speed to the profile speed)`,
    /// sorted: edges that the scenario makes slower.
    limits: Vec<(u32, f64)>,
}

impl BoundOverlay {
    /// `old` and `new` are the profile metrics of the loaded and of the
    /// changed network, `topology` the one of the changed network; `changed`
    /// lists the edges that can differ, all when `None`.
    pub(super) fn new(
        overlay: Arc<TrafficOverlay>,
        topology: &TopologyBundle,
        mode_bit: u16,
        old: &[CompiledEdgeMetric],
        new: &[CompiledEdgeMetric],
        changed: Option<&[u32]>,
    ) -> Self {
        debug_assert!(overlay.edge_rules.is_sorted());
        let mut bound = Self {
            overlay,
            mode_bit,
            zone: topology
                .nodes
                .first()
                .and_then(|_| NetworkTimezones::new(topology).node_zone(topology, 0)),
            limits: Vec::new(),
        };
        let limit = |edge: u32| {
            let index = edge as usize;
            // A new edge has no measured speed to limit.
            let (before, after) = (
                old.get(index)?.travel_time_s()?,
                new[index].travel_time_s()?,
            );
            // The part of the change that is a traffic rule does not limit
            // a measured speed: the rule applies to it.
            let factor = bound.rules(edge).filter(|(_, rule)| rule.in_profile).fold(
                1.0,
                |factor, (_, rule)| match rule.effect {
                    TrafficEffect::Factor(value) => factor * value,
                    TrafficEffect::SpeedKph(_) => f64::INFINITY,
                    TrafficEffect::Closed => factor,
                },
            );
            (after * factor > before * (1.0 + 1e-9) && factor.is_finite())
                .then(|| (edge, 1.0 / factor))
        };
        let limits = match changed {
            Some(edges) => edges.iter().filter_map(|&edge| limit(edge)).collect(),
            None => (0..new.len() as u32).filter_map(limit).collect(),
        };
        bound.limits = limits;
        bound
    }

    fn rules(&self, edge: u32) -> impl Iterator<Item = (u32, &TrafficRule)> {
        let edges = &self.overlay.edge_rules;
        let start = edges.partition_point(|(other, _)| *other < edge);
        edges[start..]
            .iter()
            .take_while(move |(other, _)| *other == edge)
            .map(|(_, rule)| (*rule, &self.overlay.rules[*rule as usize]))
            .filter(|(_, rule)| rule.modes == 0 || rule.modes & self.mode_bit != 0)
    }

    fn limit(&self, edge: u32) -> Option<f64> {
        let position = self.limits.binary_search_by_key(&edge, |(edge, _)| *edge);
        position.ok().map(|position| self.limits[position].1)
    }

    fn local(&self, at: OffsetDateTime) -> OffsetDateTime {
        self.zone.map_or(at, |zone| in_zone(at, zone))
    }

    fn holds(&self, rule: &TrafficRule, local: OffsetDateTime) -> bool {
        rule.when.is_empty()
            || rule
                .when
                .iter()
                .any(|when| rule_active(when, local, &self.overlay.holidays))
    }

    /// Rules with time limits that hold at `at`: what distinguishes the
    /// metrics of two departures.
    pub(super) fn active_rules(&self, at: OffsetDateTime) -> Vec<u32> {
        let local = self.local(at);
        self.overlay
            .rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| !rule.when.is_empty() && self.holds(rule, local))
            .map(|(index, _)| index as u32)
            .collect()
    }

    pub(super) fn affects(&self, edge: usize) -> bool {
        self.rules(edge as u32).next().is_some()
    }

    pub(super) fn has_closure(&self, edge: usize) -> bool {
        self.rules(edge as u32)
            .any(|(_, rule)| rule.effect == TrafficEffect::Closed)
    }

    pub(super) fn closed_at(&self, edge: usize, at: OffsetDateTime) -> bool {
        let mut rules = self
            .rules(edge as u32)
            .filter(|(_, rule)| rule.effect == TrafficEffect::Closed)
            .peekable();
        if rules.peek().is_none() {
            return false;
        }
        let local = self.local(at);
        rules.any(|(_, rule)| self.holds(rule, local))
    }

    /// The ratio of the speed on an edge to its profile speed. `measured` is
    /// the ratio of the live or historical speed, `ratio` the one of a speed
    /// in km/h, `holds` tells which rules apply.
    fn ratio(
        &self,
        edge: u32,
        measured: Option<f64>,
        ratio: impl Fn(f64) -> f64,
        holds: impl Fn(u32, &TrafficRule) -> bool,
    ) -> f64 {
        let mut speed = measured.map(|measured| match self.limit(edge) {
            Some(limit) => measured.min(limit),
            None => measured,
        });
        let mut factor = 1.0;
        for (index, rule) in self.rules(edge) {
            match rule.effect {
                TrafficEffect::Closed => {}
                // The profile speed has the factor already.
                TrafficEffect::Factor(_) if rule.in_profile && speed.is_none() => {}
                _ if !holds(index, rule) => {}
                TrafficEffect::Factor(value) => factor *= value,
                TrafficEffect::SpeedKph(value) => {
                    speed = Some(ratio(value));
                    factor = 1.0;
                }
            }
        }
        speed.unwrap_or(1.0) * factor
    }

    /// [`Self::ratio`] at one instant, and when it can next change. Apart
    /// from the search loop, which is small and hot without a scenario.
    #[cold]
    #[inline(never)]
    pub(super) fn ratio_at(
        &self,
        edge: usize,
        at: OffsetDateTime,
        measured: Option<f64>,
        ratio: impl Fn(f64) -> f64,
    ) -> (f64, Option<OffsetDateTime>) {
        let local = self.local(at);
        let value = self.ratio(edge as u32, measured, ratio, |_, rule| {
            self.holds(rule, local)
        });
        (value, self.next_change(edge as u32, at, local))
    }

    /// An instant up to which the rules of an edge stay as they are at `at`.
    fn next_change(
        &self,
        edge: u32,
        at: OffsetDateTime,
        local: OffsetDateTime,
    ) -> Option<OffsetDateTime> {
        let second = f64::from(local.hour()) * 3600.0
            + f64::from(local.minute()) * 60.0
            + f64::from(local.second())
            + f64::from(local.nanosecond()) / 1e9;
        let mut next = None::<f64>;
        for (_, rule) in self.rules(edge) {
            for when in &rule.when {
                // The clocks change on a full hour, and the day at 24:00.
                let hour = (second / 3600.0).floor() * 3600.0 + 3600.0;
                let bounds = when
                    .intervals
                    .iter()
                    .flat_map(|interval| [interval.start_minute, interval.end_minute])
                    .map(|minute| f64::from(minute) * 60.0)
                    .filter(|bound| *bound > second);
                let bound = bounds.fold(hour, f64::min);
                next = Some(next.map_or(bound, |next| next.min(bound)));
            }
        }
        next.map(|next| at + time::Duration::seconds_f64(next - second))
    }

    /// Whether a rule can take an edge above `bounds`, its highest ratio to
    /// the profile speed.
    pub(super) fn exceeds(
        &self,
        bounds: &[f32],
        ratio: impl Fn(usize, f64) -> Option<f64>,
    ) -> bool {
        self.overlay.edge_rules.iter().any(|&(edge, rule)| {
            let rule = &self.overlay.rules[rule as usize];
            match rule.effect {
                TrafficEffect::Closed => false,
                TrafficEffect::Factor(factor) => factor > 1.0,
                TrafficEffect::SpeedKph(speed) => {
                    let bound = bounds.get(edge as usize).copied().unwrap_or(1.0);
                    ratio(edge as usize, speed).is_none_or(|ratio| ratio > f64::from(bound))
                }
            }
        })
    }

    /// Puts the rules of one departure into the metrics of its bucket.
    /// `base` are the profile metrics of the changed network.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn apply(
        &self,
        metrics: &mut [CompiledEdgeMetric],
        topology: &TopologyBundle,
        base: &[CompiledEdgeMetric],
        cost_time_weight: f64,
        policy: TrafficSpeedPolicy,
        active_rules: &[u32],
        measured: impl Fn(usize) -> Option<f64>,
    ) {
        let mut edges = self.overlay.edges();
        edges.extend(self.limits.iter().map(|(edge, _)| *edge));
        edges.sort_unstable();
        edges.dedup();
        let holds = |index: u32, rule: &TrafficRule| {
            rule.when.is_empty() || active_rules.binary_search(&index).is_ok()
        };
        for edge in edges {
            let index = edge as usize;
            let profile = &base[index];
            let (Some(time), Some(cost)) = (profile.travel_time_s(), profile.generalized_cost())
            else {
                continue;
            };
            if metrics[index].travel_time_s().is_none() {
                continue;
            }
            let closed = self
                .rules(edge)
                .any(|(index, rule)| rule.effect == TrafficEffect::Closed && holds(index, rule));
            if closed {
                metrics[index] = CompiledEdgeMetric::ABSENT;
                continue;
            }
            let ratio = |speed| speed_ratio(topology, profile, index, speed, policy);
            let traffic_time = time / self.ratio(edge, measured(index).map(ratio), ratio, holds);
            metrics[index] = CompiledEdgeMetric::new(
                Some(traffic_time),
                Some(traffic_cost(cost, time, traffic_time, cost_time_weight)),
            );
        }
    }

    /// Edges whose traffic speed differs from the one of the loaded network.
    pub(super) fn edges(&self) -> Vec<u32> {
        self.overlay.edges()
    }
}

/// The measured speed of an edge in a departure bucket.
pub(super) fn bucket_speed(
    historical: Option<&HistoricalTraffic>,
    bucket: Option<u32>,
    live: &LiveTrafficSnapshot,
    departure: OffsetDateTime,
    edge: usize,
) -> Option<f64> {
    let now = unix_seconds(departure);
    live.edge_entries(edge)
        .filter(|entry| entry.active_at(now))
        .find_map(|entry| entry.speed_kph)
        .or_else(|| historical?.speed_kph(edge, bucket?))
}
