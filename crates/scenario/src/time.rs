//! Time limits of changes as time rules of edges, and their state at one
//! moment.

use std::collections::HashSet;

use netweevil_core::{
    CalendarDate, DateRange, EVERY_DAY, FRIDAY, MONDAY, MinuteInterval, PUBLIC_HOLIDAY, SATURDAY,
    SUNDAY, THURSDAY, TUESDAY, TemporalEffect, TemporalRule, TopologyBundle, WEDNESDAY,
};
use netweevil_query::{NetworkTimezones, in_zone, parse_datetime, rule_active};
use time::macros::format_description;
use time::{Date, OffsetDateTime, PrimitiveDateTime, Time};

use crate::{DayName, Result, ScenarioError, When};

/// Public holidays.
pub(crate) type Holidays = HashSet<Date>;

const DAY_END: u16 = 24 * 60;

/// A local date, with a time of day when the text has one.
fn parse_local(raw: &str) -> Result<(Date, Option<Time>)> {
    let raw = raw.trim();
    let wrong = || {
        ScenarioError::invalid(format!(
            "'{raw}' is not a date (YYYY-MM-DD) or a local time (YYYY-MM-DDTHH:MM)"
        ))
    };
    let (date, time) = match raw.split_once(['T', ' ']) {
        Some((date, time)) => (date, Some(time)),
        None => (raw, None),
    };
    let date =
        Date::parse(date, format_description!("[year]-[month]-[day]")).map_err(|_| wrong())?;
    let time = time
        .map(|time| {
            Time::parse(time, format_description!("[hour]:[minute]:[second]"))
                .or_else(|_| Time::parse(time, format_description!("[hour]:[minute]")))
                .map_err(|_| wrong())
        })
        .transpose()?;
    Ok((date, time))
}

/// The moment of `at` on the clock of the dataset's streets. The result
/// carries the offset zero: only its date and time of day have a meaning.
pub(crate) fn parse_moment(raw: &str, topology: &TopologyBundle) -> Result<OffsetDateTime> {
    if let Ok(instant) = parse_datetime(raw) {
        let zone = topology
            .nodes
            .first()
            .and_then(|_| NetworkTimezones::new(topology).node_zone(topology, 0));
        let local = zone.map_or(instant, |zone| in_zone(instant, zone));
        return Ok(PrimitiveDateTime::new(local.date(), local.time()).assume_utc());
    }
    let (date, time) = parse_local(raw)?;
    let noon = Time::from_hms(12, 0, 0).expect("noon is a time");
    Ok(PrimitiveDateTime::new(date, time.unwrap_or(noon)).assume_utc())
}

pub(crate) fn parse_holidays(holidays: &[String]) -> Result<HashSet<Date>> {
    holidays.iter().map(|raw| Ok(parse_local(raw)?.0)).collect()
}

fn minute_of_day(raw: &str) -> Option<u16> {
    let (hour, minute) = raw.trim().split_once(':')?;
    let (hour, minute) = (hour.parse::<u16>().ok()?, minute.parse::<u16>().ok()?);
    let total = hour * 60 + minute;
    (minute < 60 && total <= DAY_END).then_some(total)
}

fn calendar_date(date: Date) -> CalendarDate {
    CalendarDate {
        year: Some(date.year()),
        month: date.month().into(),
        day: date.day(),
    }
}

impl When {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Rules that apply `effect` within these limits. A period that starts
    /// or ends during a day gives a rule of its own for that day.
    pub fn rules(&self, effect: TemporalEffect, modes: u16) -> Result<Vec<TemporalRule>> {
        let mut day_mask = 0;
        for day in &self.days {
            day_mask |= match day {
                DayName::Mon => MONDAY,
                DayName::Tue => TUESDAY,
                DayName::Wed => WEDNESDAY,
                DayName::Thu => THURSDAY,
                DayName::Fri => FRIDAY,
                DayName::Sat => SATURDAY,
                DayName::Sun => SUNDAY,
                DayName::Weekdays => MONDAY | TUESDAY | WEDNESDAY | THURSDAY | FRIDAY,
                DayName::Weekend => SATURDAY | SUNDAY,
                DayName::Holidays => PUBLIC_HOLIDAY,
            };
        }
        if day_mask == 0 {
            day_mask = EVERY_DAY;
        }
        let intervals = self
            .hours
            .iter()
            .map(|raw| {
                let parts = raw.split_once('-');
                let parsed = parts
                    .and_then(|(start, end)| Some((minute_of_day(start)?, minute_of_day(end)?)));
                match parsed {
                    Some((start_minute, end_minute)) if start_minute != end_minute => {
                        Ok(MinuteInterval {
                            start_minute,
                            end_minute,
                        })
                    }
                    _ => Err(ScenarioError::invalid(format!(
                        "'{raw}' is not a period such as '07:00-09:00'"
                    ))),
                }
            })
            .collect::<Result<Vec<_>>>()?;
        let rule = |dates: Option<(Date, Date)>, intervals: Vec<MinuteInterval>| TemporalRule {
            modes,
            dates: dates.map(|(start, end)| DateRange {
                start: calendar_date(start),
                end: calendar_date(end),
            }),
            ..TemporalRule::new(day_mask, intervals, effect)
        };
        if self.from.is_none() && self.until.is_none() {
            return Ok(vec![rule(None, intervals)]);
        }

        let (first, start) = match &self.from {
            Some(raw) => parse_local(raw)?,
            None => (Date::from_ordinal_date(1, 1).expect("a date"), None),
        };
        let (last, end) = match &self.until {
            Some(raw) => parse_local(raw)?,
            None => (Date::from_ordinal_date(9999, 365).expect("a date"), None),
        };
        let minute = |time: Time| u16::from(time.hour()) * 60 + u16::from(time.minute());
        let start = start.map(minute).filter(|minute| *minute > 0);
        let end = end.map(minute);
        if (first, start.unwrap_or(0)) >= (last, end.unwrap_or(DAY_END)) {
            return Err(ScenarioError::invalid("'from' must be before 'until'"));
        }
        if start.is_none() && end.is_none() {
            return Ok(vec![rule(Some((first, last)), intervals)]);
        }
        if intervals.iter().any(|i| i.start_minute > i.end_minute) {
            return Err(ScenarioError::invalid(
                "'hours' that pass midnight need 'from' and 'until' without a time of day",
            ));
        }
        // The hours of one day, cut to the part within the period.
        let cut = |from: u16, until: u16| -> Vec<MinuteInterval> {
            let whole = [MinuteInterval {
                start_minute: 0,
                end_minute: DAY_END,
            }];
            let hours = if intervals.is_empty() {
                &whole[..]
            } else {
                &intervals[..]
            };
            hours
                .iter()
                .map(|hours| MinuteInterval {
                    start_minute: hours.start_minute.max(from),
                    end_minute: hours.end_minute.min(until),
                })
                .filter(|hours| hours.start_minute < hours.end_minute)
                .collect()
        };
        let mut rules = Vec::new();
        let mut add_day = |day: Date, from: u16, until: u16| {
            let hours = cut(from, until);
            if !hours.is_empty() {
                rules.push(rule(Some((day, day)), hours));
            }
        };
        if first == last {
            add_day(first, start.unwrap_or(0), end.unwrap_or(DAY_END));
            return Ok(rules);
        }
        let mut middle = (first, last);
        if let Some(start) = start {
            add_day(first, start, DAY_END);
            middle.0 = first.next_day().unwrap_or(last);
        }
        if let Some(end) = end {
            add_day(last, 0, end);
            middle.1 = last.previous_day().unwrap_or(first);
        }
        if middle.0 <= middle.1 {
            rules.push(rule(Some(middle), intervals));
        }
        Ok(rules)
    }

    /// Whether the limits hold at a moment of [`parse_moment`].
    pub(crate) fn holds_at(
        &self,
        moment: OffsetDateTime,
        holidays: &HashSet<Date>,
    ) -> Result<bool> {
        Ok(self
            .rules(TemporalEffect::Closed, 0)?
            .iter()
            .any(|rule| rule_active(rule, moment, holidays)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn periods_with_times_cover_exactly_their_minutes() {
        let when = When {
            from: Some("2026-05-04T22:00".into()),
            until: Some("2026-05-06T06:00".into()),
            ..Default::default()
        };
        let holidays = HashSet::new();
        let holds = |raw: &str| {
            let (date, time) = parse_local(raw).unwrap();
            let moment = PrimitiveDateTime::new(date, time.unwrap()).assume_utc();
            when.holds_at(moment, &holidays).unwrap()
        };
        assert!(!holds("2026-05-04T21:59"));
        assert!(holds("2026-05-04T22:00"));
        assert!(holds("2026-05-05T12:00"));
        assert!(holds("2026-05-06T05:59"));
        assert!(!holds("2026-05-06T06:00"));
    }
}
