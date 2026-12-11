//! Days of the week, dates of the service window, and times of day.

use std::fmt;

use anyhow::{Context, Result, bail, ensure};
use netweevil_transit::editor::parse_clock;
use netweevil_transit::internals::parse_iso_date;
use serde::de::{SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use time::Date;

use crate::document::HeadwayWindow;

const NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];

/// Days of the week, from Monday. A document has them as a list of names
/// (`["mon", "tue"]`), as `"weekdays"`, `"weekend"` or `"daily"`, or as seven
/// true or false values.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Days(pub [bool; 7]);

impl Days {
    pub const DAILY: Self = Self([true; 7]);

    pub fn contains(&self, date: Date) -> bool {
        self.0[usize::from(date.weekday().number_days_from_monday())]
    }

    fn named(name: &str) -> Option<Self> {
        let name = name.trim().to_ascii_lowercase();
        let week = |range: std::ops::Range<usize>| {
            let mut days = [false; 7];
            days[range].fill(true);
            Some(Self(days))
        };
        match name.as_str() {
            "daily" | "all" => week(0..7),
            "weekdays" => week(0..5),
            "weekend" | "weekends" => week(5..7),
            _ => {
                const FULL: [&str; 7] = [
                    "monday",
                    "tuesday",
                    "wednesday",
                    "thursday",
                    "friday",
                    "saturday",
                    "sunday",
                ];
                let day = (0..7).find(|day| name == NAMES[*day] || name == FULL[*day])?;
                week(day..day + 1)
            }
        }
    }
}

impl Serialize for Days {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq((0..7).filter(|day| self.0[*day]).map(|day| NAMES[day]))
    }
}

impl<'de> Deserialize<'de> for Days {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Reader;

        impl<'de> Visitor<'de> for Reader {
            type Value = Days;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(
                    "names of days such as [\"mon\", \"tue\"], \"weekdays\", \"weekend\" or \"daily\"",
                )
            }

            fn visit_str<E: serde::de::Error>(self, name: &str) -> Result<Days, E> {
                Days::named(name).ok_or_else(|| E::custom(format!("'{name}' is not a day")))
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Days, A::Error> {
                use serde::de::Error;

                #[derive(Deserialize)]
                #[serde(untagged)]
                enum Item {
                    Flag(bool),
                    Name(String),
                }
                let mut days = [false; 7];
                let mut flags = 0;
                let mut names = false;
                while let Some(item) = items.next_element()? {
                    match item {
                        Item::Flag(flag) if !names && flags < 7 => {
                            days[flags] = flag;
                            flags += 1;
                        }
                        Item::Name(name) if flags == 0 => {
                            names = true;
                            let named = Days::named(&name).ok_or_else(|| {
                                A::Error::custom(format!("'{name}' is not a day"))
                            })?;
                            for (day, named) in days.iter_mut().zip(named.0) {
                                *day |= named;
                            }
                        }
                        _ => return Err(A::Error::custom("days are names, or seven flags")),
                    }
                }
                if flags != 0 && flags != 7 {
                    return Err(A::Error::custom("days need seven flags from Monday on"));
                }
                if !days.contains(&true) {
                    return Err(A::Error::custom("the list of days is empty"));
                }
                Ok(Days(days))
            }
        }
        deserializer.deserialize_any(Reader)
    }
}

pub(crate) fn parse_date(raw: &str) -> Result<Date> {
    parse_iso_date(raw).with_context(|| format!("'{raw}' is not a date (YYYY-MM-DD)"))
}

/// Seconds of the service day.
pub(crate) fn parse_time(raw: &str) -> Result<u32> {
    let seconds = parse_clock(raw)?;
    ensure!(seconds <= 72 * 3600, "'{raw}' is more than three days");
    Ok(seconds)
}

pub(crate) enum DayOrDate {
    Days(Days),
    Date(Date),
}

pub(crate) fn parse_day(raw: &str) -> Result<DayOrDate> {
    if let Some(days) = Days::named(raw).filter(|days| days.0.iter().filter(|d| **d).count() == 1) {
        return Ok(DayOrDate::Days(days));
    }
    match parse_date(raw) {
        Ok(date) => Ok(DayOrDate::Date(date)),
        Err(_) => bail!("'{raw}' is not a day of the week or a date"),
    }
}

impl HeadwayWindow {
    /// Start and end in seconds of the service day.
    pub(crate) fn times(&self) -> Result<(u32, u32)> {
        Ok((parse_time(&self.start)?, parse_time(&self.end)?))
    }

    pub(crate) fn departures(&self) -> Result<impl Iterator<Item = u32> + use<>> {
        let (start_s, end_s) = self.times()?;
        let headway_s = self.headway_min * 60.0;
        ensure!(headway_s >= 1.0, "a headway is above 0");
        let count = (f64::from(end_s.saturating_sub(start_s)) / headway_s + 1e-6).floor() as u32;
        Ok((0..=count).map(move |n| start_s + (f64::from(n) * headway_s).round() as u32))
    }
}

/// All departures of windows and single times, in order, each once.
pub(crate) fn departures(windows: &[HeadwayWindow], single: &[String]) -> Result<Vec<u32>> {
    let mut times = Vec::new();
    for window in windows {
        times.extend(window.departures()?);
    }
    for time in single {
        times.push(parse_time(time)?);
    }
    times.sort_unstable();
    times.dedup();
    Ok(times)
}

/// `HH:MM:SS`, with hours over 24 after midnight.
pub(crate) fn clock(seconds: u32) -> String {
    format!(
        "{:02}:{:02}:{:02}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60
    )
}

/// A set of dates of the service window, as their positions in it, in order.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct Dates(Vec<u32>);

impl Dates {
    pub(crate) fn new(mut positions: Vec<u32>) -> Self {
        positions.sort_unstable();
        positions.dedup();
        Self(positions)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.0.iter().copied()
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(crate) fn contains(&self, date: u32) -> bool {
        self.0.binary_search(&date).is_ok()
    }

    pub(crate) fn and(&self, other: &Self) -> Self {
        Self(self.iter().filter(|date| other.contains(*date)).collect())
    }

    pub(crate) fn minus(&self, other: &Self) -> Self {
        Self(self.iter().filter(|date| !other.contains(*date)).collect())
    }

    pub(crate) fn or(&self, other: &Self) -> Self {
        Self::new(self.iter().chain(other.iter()).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_are_read_from_names_words_and_flags() {
        let days = |raw: &str| serde_json::from_str::<Days>(raw).map(|days| days.0);
        let week = [true, true, true, true, true, false, false];
        assert_eq!(days(r#""weekdays""#).unwrap(), week);
        assert_eq!(
            days(r#"["mon", "tue", "wed", "thu", "Friday"]"#).unwrap(),
            week
        );
        assert_eq!(
            days("[true, true, true, true, true, false, false]").unwrap(),
            week
        );
        for wrong in ["[]", r#"["moon"]"#, "[true]"] {
            assert!(days(wrong).is_err(), "{wrong}");
        }
        assert_eq!(
            serde_json::to_string(&Days(week)).unwrap(),
            r#"["mon","tue","wed","thu","fri"]"#
        );
    }

    #[test]
    fn a_window_has_a_departure_at_its_end_when_it_fits() {
        let window = |headway_min| HeadwayWindow {
            start: "07:00".into(),
            end: "08:00".into(),
            headway_min,
        };
        let times = departures(&[window(20.0), window(30.0)], &["07:00".into()]).unwrap();
        assert_eq!(times, [25200, 26400, 27000, 27600, 28800]);
        assert_eq!(window(7.5).departures().unwrap().count(), 9);
        assert_eq!(window(25.0).departures().unwrap().last(), Some(28200));
    }
}
