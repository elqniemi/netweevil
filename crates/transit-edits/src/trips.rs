//! Changes of when trips run: headway, hours, days, single trips.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::Result;

use crate::apply::Applier;
use crate::days::{Dates, DayOrDate, clock, departures, parse_day, parse_time};
use crate::document::{
    AddTrips, CopyServiceDay, HeadwayGroup, RemoveTrips, SetHeadway, SetRoute, SetServiceHours,
    ShiftTrips, TripSelection,
};
use crate::report::Severity;
use crate::select::date_classes;
use crate::work::{FeedWork, Picked, WorkTrip};

/// Gap between trips when the timetable has only one.
const DEFAULT_GAP_S: i64 = 30 * 60;

/// New departures, each from a trip of the timetable: `(trip, departure)` to
/// its dates. Dates on which the same trip leaves at the same time are one.
#[derive(Default)]
struct Departures(BTreeMap<(usize, i64), BTreeSet<u32>>);

impl Departures {
    fn add(&mut self, template: usize, start_s: i64, dates: &Dates) {
        let on = self.0.entry((template, start_s)).or_default();
        on.extend(dates.iter());
    }

    fn write(self, work: &mut FeedWork, group: &[Picked]) {
        let mut made = Vec::with_capacity(self.0.len());
        for ((template, start_s), dates) in self.0 {
            made.push(like(
                &work.look(&group[template]),
                start_s,
                Dates::new(dates.into_iter().collect()),
            ));
        }
        for trip in made {
            work.add(trip);
        }
    }
}

/// A trip with the stops and times of another one, at another time.
fn like(template: &WorkTrip, start_s: i64, dates: Dates) -> WorkTrip {
    let mut trip = template.clone();
    trip.shift(start_s - template.start_s());
    trip.dates = dates;
    let time = clock(start_s.max(0) as u32).replace(':', "");
    trip.trip_id = format!("{}+{time}", template.trip_id);
    trip
}

/// The trip of `among` that leaves nearest to a time; the earlier of two.
fn nearest(group: &[Picked], among: &[usize], time_s: i64) -> Option<usize> {
    among
        .iter()
        .copied()
        .min_by_key(|index| (group[*index].start_s - time_s).abs())
}

impl Applier<'_> {
    pub(crate) fn set_headway(&mut self, change: &SetHeadway) -> Result<()> {
        let times = departures(&change.windows, &[])?;
        let windows = change
            .windows
            .iter()
            .map(|window| window.times())
            .collect::<Result<Vec<_>>>()?;
        let replaced = |start_s: i64| {
            windows
                .iter()
                .any(|(from, to)| (i64::from(*from)..=i64::from(*to)).contains(&start_s))
        };
        let picked = self.select_with(&change.select, false)?;
        if picked.iter().all(Vec::is_empty) {
            self.nothing_selected();
        }
        for (feed, picked) in picked.into_iter().enumerate() {
            let dates = self.selected_dates(feed, &change.select)?;
            let by_pattern = change.per == HeadwayGroup::Pattern;
            for group in self.groups(feed, picked, by_pattern).into_values() {
                let mut new = Departures::default();
                // Dates on which each trip of the group goes.
                let mut dropped = vec![BTreeSet::new(); group.len()];
                for (dates, running) in date_classes(&group, &dates) {
                    if running.is_empty() {
                        continue;
                    }
                    let mut stays = BTreeSet::new();
                    for &time_s in &times {
                        let time_s = i64::from(time_s);
                        let template =
                            nearest(&group, &running, time_s).expect("a trip runs on these dates");
                        // A trip that leaves at this time already stays as it is.
                        if group[template].start_s == time_s {
                            stays.insert(template);
                        } else {
                            new.add(template, time_s, &dates);
                        }
                    }
                    for index in running {
                        if replaced(group[index].start_s) && !stays.contains(&index) {
                            dropped[index].extend(dates.iter());
                        }
                    }
                }
                let work = &mut self.feeds[feed];
                // The new trips are written first: they copy trips that go.
                new.write(work, &group);
                for (pick, dates) in group.into_iter().zip(dropped) {
                    if !dates.is_empty() {
                        work.remove(&Picked {
                            dates: Dates::new(dates.into_iter().collect()),
                            ..pick
                        });
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn set_service_hours(&mut self, change: &SetServiceHours) -> Result<()> {
        let from_s = i64::from(parse_time(&change.start)?);
        let to_s = i64::from(parse_time(&change.end)?);
        let picked = self.select_with(&change.select, false)?;
        if picked.iter().all(Vec::is_empty) {
            self.nothing_selected();
        }
        for (feed, picked) in picked.into_iter().enumerate() {
            let dates = self.selected_dates(feed, &change.select)?;
            for group in self.groups(feed, picked, false).into_values() {
                let mut new = Departures::default();
                for (dates, running) in date_classes(&group, &dates) {
                    let inside = running
                        .into_iter()
                        .filter(|index| (from_s..=to_s).contains(&group[*index].start_s))
                        .collect::<Vec<_>>();
                    let (Some(&first), Some(&last)) = (inside.first(), inside.last()) else {
                        continue;
                    };
                    // The gap to the next trip at another time.
                    let gap = |from: usize, others: &mut dyn Iterator<Item = &usize>| {
                        let own_s = group[from].start_s;
                        let other = others.map(|index| (group[*index].start_s - own_s).abs());
                        let between = other.filter(|gap| *gap > 0).min();
                        match change.headway_min {
                            Some(minutes) => (minutes * 60.0).round().max(10.0) as i64,
                            None => between.unwrap_or(DEFAULT_GAP_S).max(60),
                        }
                    };
                    let gap_s = gap(first, &mut inside.iter());
                    let mut time_s = group[first].start_s - gap_s;
                    while time_s >= from_s {
                        new.add(first, time_s, &dates);
                        time_s -= gap_s;
                    }
                    let gap_s = gap(last, &mut inside.iter().rev());
                    let mut time_s = group[last].start_s + gap_s;
                    while time_s <= to_s {
                        new.add(last, time_s, &dates);
                        time_s += gap_s;
                    }
                }
                let work = &mut self.feeds[feed];
                new.write(work, &group);
                for pick in group {
                    if !(from_s..=to_s).contains(&pick.start_s) {
                        work.remove(&pick);
                    }
                }
            }
        }
        Ok(())
    }

    pub(crate) fn copy_service_day(&mut self, change: &CopyServiceDay) -> Result<()> {
        let picked = self.select(&change.select)?;
        for (feed, picked) in picked.into_iter().enumerate() {
            if picked.is_empty() {
                continue;
            }
            let index = self.feeds[feed].index.clone();
            let candidates = match parse_day(&change.from_day)? {
                DayOrDate::Days(days) => index.dates_on(days),
                DayOrDate::Date(date) => Dates::new(index.date(date).into_iter().collect()),
            };
            // Of several such days the one with the most trips: a holiday is
            // not the usual timetable.
            let trips_on = |date: u32| {
                picked
                    .iter()
                    .filter(|pick| pick.dates.contains(date))
                    .count()
            };
            let from = candidates
                .iter()
                .max_by_key(|date| (trips_on(*date), std::cmp::Reverse(*date)));
            let Some(from) = from else {
                let message = format!(
                    "the timetable of feed '{}' has no {}",
                    index.bundle().feed_id,
                    change.from_day
                );
                self.issue(Severity::Error, "unknown_date", message);
                continue;
            };
            let to = index
                .dates_on(change.to_days)
                .minus(&Dates::new(vec![from]));
            let work = &mut self.feeds[feed];
            for pick in picked {
                let runs = pick.dates.contains(from);
                let own = pick.dates.and(&to);
                if runs {
                    let mut copy = work.look(&pick).into_owned();
                    copy.dates = to.minus(&own);
                    work.add(copy);
                } else if !change.keep && !own.is_empty() {
                    work.remove(&Picked { dates: own, ..pick });
                }
            }
        }
        Ok(())
    }

    pub(crate) fn add_trips(&mut self, change: &AddTrips) -> Result<()> {
        let times = departures(&change.windows, &change.departures)?;
        // Any day of the route can give the stops and times.
        let pattern = TripSelection {
            days: None,
            dates: Vec::new(),
            from_date: None,
            to_date: None,
            ..change.select.clone()
        };
        let picked = self.select(&pattern)?;
        for (feed, picked) in picked.into_iter().enumerate() {
            let dates = self.selected_dates(feed, &change.select)?;
            if dates.is_empty() && !picked.is_empty() {
                self.no_effect("the timetable has none of the dates of the selection");
            }
            for group in self.groups(feed, picked, false).into_values() {
                let mut new = Departures::default();
                for (dates, running) in date_classes(&group, &dates) {
                    let all = (0..group.len()).collect::<Vec<_>>();
                    // A trip of these dates first, then one of other dates.
                    let among = if running.is_empty() { &all } else { &running };
                    for &time_s in &times {
                        let time_s = i64::from(time_s);
                        if let Some(template) = nearest(&group, among, time_s) {
                            new.add(template, time_s, &dates);
                        }
                    }
                }
                new.write(&mut self.feeds[feed], &group);
            }
        }
        Ok(())
    }

    pub(crate) fn remove_trips(&mut self, change: &RemoveTrips, whole_routes: bool) -> Result<()> {
        if whole_routes {
            let selected = self.selected_routes(&change.select);
            for (feed, routes) in selected.into_iter().enumerate() {
                let edit = self.feeds[feed].edit;
                let removed = &mut self.feeds[feed].removed_routes;
                for route in routes.into_iter().flatten() {
                    removed.entry(route).or_insert(edit);
                }
            }
        }
        let picked = self.select(&change.select)?;
        for (feed, picked) in picked.into_iter().enumerate() {
            for pick in picked {
                self.feeds[feed].remove(&pick);
            }
        }
        Ok(())
    }

    pub(crate) fn shift_trips(&mut self, change: &ShiftTrips) -> Result<()> {
        self.transform(&change.select, |_, _, mut trip| {
            trip.shift(i64::from(change.by_s));
            Some(vec![trip])
        })?;
        Ok(())
    }

    pub(crate) fn set_route(&mut self, change: &SetRoute) -> Result<()> {
        let by_route = !(change.select.route_ids.is_empty()
            && change.select.route_names.is_empty()
            && change.select.agency_ids.is_empty()
            && change.select.modes.is_empty());
        let picked = if by_route {
            Vec::new()
        } else {
            self.select(&change.select)?
        };
        let mut selected = self.selected_routes(&change.select);
        for (feed, picked) in picked.iter().enumerate() {
            let work = &self.feeds[feed];
            let routes = picked.iter().map(|pick| work.look(pick).route);
            selected[feed] = Some(routes.collect());
        }
        for (feed, routes) in selected.into_iter().enumerate() {
            for route in routes.into_iter().flatten() {
                let mut record = self.feeds[feed].route(route).clone();
                if let Some(mode) = change.mode {
                    record.mode = mode;
                }
                if let Some(name) = &change.short_name {
                    record.short_name.clone_from(name);
                }
                if let Some(name) = &change.long_name {
                    record.long_name.clone_from(name);
                }
                self.feeds[feed].change_route(route, record);
            }
        }
        Ok(())
    }

    /// Changes each trip of a selection on its own. `change` gives the trips
    /// in its place, or `None` to leave it as it is. Returns how many trips
    /// it changed.
    pub(crate) fn transform(
        &mut self,
        select: &TripSelection,
        mut change: impl FnMut(&FeedWork, usize, WorkTrip) -> Option<Vec<WorkTrip>>,
    ) -> Result<usize> {
        let picked = self.select(select)?;
        let mut count = 0;
        for (feed, picked) in picked.into_iter().enumerate() {
            for pick in picked {
                let work = &self.feeds[feed];
                let trip = work.look(&pick).into_owned();
                let Some(changed) = change(work, feed, trip) else {
                    continue;
                };
                let wrong = changed
                    .iter()
                    .find_map(|trip| crate::work::check_times(trip).err());
                if let Some(error) = wrong {
                    self.issue(Severity::Error, "times_go_back", error.to_string());
                    continue;
                }
                count += 1;
                self.feeds[feed].replace(&pick, changed);
            }
        }
        Ok(count)
    }
}
