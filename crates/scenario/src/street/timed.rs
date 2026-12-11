//! Conflicts between changes with time limits.
//!
//! The time rules of an edge have no order: a closure beats an opening, and
//! speed limits that hold at the same time would both count. So two changes
//! that set one property of an edge at overlapping times are looked at here.
//! A change with time limits on top of one without them is an exception, not
//! a conflict.

use netweevil_core::{MinuteInterval, PUBLIC_HOLIDAY, TemporalEffect, TemporalRule};
use time::{Date, Duration, OffsetDateTime};

use super::{Evaluator, Property};
use crate::{Result, ScenarioError, When};

/// What a change sets on an edge within time limits.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) enum TimedValue {
    MaxSpeed(u32),
    TrafficSpeed(u32),
    /// Modes, and whether they may use the edge.
    Access(u16, bool),
    /// Modes, and whether the direction is the one of the source geometry.
    Direction(u16, bool),
}

/// One value that a change set, kept for each edge.
#[derive(Debug, Clone)]
pub(super) struct TimedWrite {
    index: u32,
    value: TimedValue,
    /// Position of the time limits in [`Evaluator::limits`].
    limits: usize,
}

impl Evaluator<'_> {
    /// Notes the value of a change and looks for conflicts. False when
    /// another change set the same already at the same times.
    pub(super) fn write_timed(
        &mut self,
        index: u32,
        edge: u32,
        value: TimedValue,
        when: &When,
    ) -> Result<bool> {
        let limits = match self.limits.iter().rposition(|known| known == when) {
            Some(position) => position,
            None => {
                self.limits.push(when.clone());
                self.limits.len() - 1
            }
        };
        let earlier = self.timed.get(&edge).cloned().unwrap_or_default();
        for other in earlier.iter().filter(|other| other.index != index) {
            let same = value == other.value;
            if same && limits == other.limits {
                return Ok(false);
            }
            let property = match value {
                // Two limits that hold together both slow the edge.
                TimedValue::MaxSpeed(_) if same => Property::MaxSpeed,
                _ => match value.differs(other.value) {
                    Some(property) => property,
                    None => continue,
                },
            };
            if !self.overlapping(other.limits, limits)? {
                continue;
            }
            let (winner, loser) = match (property, value) {
                (Property::MaxSpeed, _) | (Property::Direction, _) => {
                    return Err(ScenarioError::ConflictingChanges(format!(
                        "another change sets '{}' on edge {edge} at overlapping times, \
                         and the rules of an edge have no order; separate the times or give the \
                         scenario 'at'",
                        property.name()
                    )));
                }
                // The rules of an edge have no order: closed wins.
                (Property::Access(_), TimedValue::Access(_, true)) => (other.index, index),
                _ => (index, other.index),
            };
            *self.conflicts.entry((winner, loser, property)).or_default() += 1;
        }
        self.timed.entry(edge).or_default().push(TimedWrite {
            index,
            value,
            limits,
        });
        Ok(true)
    }

    fn overlapping(&mut self, left: usize, right: usize) -> Result<bool> {
        let key = (left.min(right), left.max(right));
        if let Some(known) = self.overlaps.get(&key) {
            return Ok(*known);
        }
        let found = self.limits[left].overlaps(&self.limits[right])?;
        self.overlaps.insert(key, found);
        Ok(found)
    }
}

impl TimedValue {
    /// The property that two values set differently.
    fn differs(self, other: Self) -> Option<Property> {
        match (self, other) {
            (Self::MaxSpeed(left), Self::MaxSpeed(right)) => {
                (left != right).then_some(Property::MaxSpeed)
            }
            (Self::TrafficSpeed(left), Self::TrafficSpeed(right)) => {
                (left != right).then_some(Property::TrafficSpeed)
            }
            (Self::Access(left, yes), Self::Access(right, other)) => {
                let both = left & right;
                (both != 0 && yes != other).then(|| Property::Access(both.trailing_zeros() as u8))
            }
            (Self::Direction(left, forward), Self::Direction(right, other)) => {
                (left & right != 0 && forward != other).then_some(Property::Direction)
            }
            _ => None,
        }
    }
}

impl When {
    /// Whether some minute belongs to both.
    pub(crate) fn overlaps(&self, other: &Self) -> Result<bool> {
        let left = self.rules(TemporalEffect::Closed, 0)?;
        let right = other.rules(TemporalEffect::Closed, 0)?;
        Ok(left
            .iter()
            .any(|left| right.iter().any(|right| rules_overlap(left, right))))
    }
}

fn rules_overlap(left: &TemporalRule, right: &TemporalRule) -> bool {
    let shared = left.day_mask & right.day_mask;
    // Any day can be a holiday; only holidays in common is rare enough to
    // count as an overlap without looking further.
    if shared == PUBLIC_HOLIDAY {
        return true;
    }
    let bounds = |rule: &TemporalRule| {
        let date = |date: netweevil_core::CalendarDate| {
            let month = time::Month::try_from(date.month).ok()?;
            Date::from_calendar_date(date.year?, month, date.day).ok()
        };
        rule.dates
            .and_then(|dates| Some((date(dates.start)?, date(dates.end)?)))
    };
    let (first, last) = match (bounds(left), bounds(right)) {
        (Some(a), Some(b)) => (a.0.max(b.0), a.1.min(b.1)),
        (Some(dates), None) | (None, Some(dates)) => dates,
        // Some Monday; every week is alike.
        (None, None) => {
            let monday = Date::from_ordinal_date(2024, 1).expect("a date");
            (monday, monday + Duration::days(7))
        }
    };
    // A period after midnight belongs to the day before. All weeks of a long
    // period are alike.
    let start = first.previous_day().unwrap_or(first);
    let days = ((last - start).whole_days() + 2).clamp(0, 10);
    let segments = |rule: &TemporalRule| {
        let whole = [MinuteInterval {
            start_minute: 0,
            end_minute: 1440,
        }];
        let mut found = Vec::new();
        for day in 0..days {
            let Some(date) = start.checked_add(Duration::days(day)) else {
                continue;
            };
            let intervals = if rule.intervals.is_empty() {
                &whole[..]
            } else {
                &rule.intervals[..]
            };
            for interval in intervals {
                let only = TemporalRule {
                    intervals: Vec::new(),
                    ..rule.clone()
                };
                let noon = OffsetDateTime::new_utc(date, time::Time::MIDNIGHT);
                if netweevil_query::rule_active(&only, noon, &Default::default()) {
                    let (from, mut until) = (
                        i64::from(interval.start_minute),
                        i64::from(interval.end_minute),
                    );
                    if until < from {
                        until += 1440;
                    }
                    found.push((day * 1440 + from, day * 1440 + until));
                }
            }
        }
        found
    };
    let right = segments(right);
    segments(left)
        .iter()
        .any(|a| right.iter().any(|b| a.0 < b.1 && b.0 < a.1))
}
