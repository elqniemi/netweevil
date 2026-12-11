//! Finds what a change names: routes, stops and trips of the feeds.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use anyhow::{Result, ensure};
use netweevil_transit::GtfsRegion;

use crate::apply::Applier;
use crate::days::{Dates, parse_date, parse_time};
use crate::document::{AreaRule, AreaSelection, BaseFeed, TripSelection};
use crate::index::folded;
use crate::report::Severity;
use crate::running::distance_m;
use crate::work::{FeedWork, Picked, Source};

/// A stop of a stored edit that has another id now is looked for this near.
const SAME_STOP_M: f64 = 400.0;

impl AreaSelection {
    pub(crate) fn region(&self) -> Result<GtfsRegion> {
        let buffer_m = self.buffer_m.unwrap_or(0.0);
        ensure!(
            self.bbox.is_some() != self.geojson.is_some(),
            "an area needs `bbox` or `geojson`, and not both"
        );
        match (&self.bbox, &self.geojson) {
            (Some(bbox), _) => GtfsRegion::bbox(*bbox, buffer_m),
            (_, Some(geojson)) => GtfsRegion::geojson(geojson, buffer_m),
            _ => unreachable!("one of them is there"),
        }
    }
}

/// The trips that a change treats together.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum GroupKey {
    Direction(u32, u32),
    /// Trips without a direction: those that end at stops with one name.
    Towards(u32, String),
    Pattern(u32, Vec<u32>),
}

impl Applier<'_> {
    fn base_feed(&self, feed: usize) -> Option<&BaseFeed> {
        let feed_id = self.feeds[feed].feed_id();
        let feeds = &self.layer().edit.base.feeds;
        feeds.iter().find(|base| base.feed_id == feed_id)
    }

    /// The number of a route in a feed. A route that the edit knew under this
    /// id by other names is found by its names.
    pub(crate) fn find_route(&mut self, feed: usize, route_id: &str) -> Option<u32> {
        let work = &self.feeds[feed];
        let found = work.find_route(route_id);
        let Some(known) = self
            .base_feed(feed)
            .and_then(|base| base.routes.get(route_id))
        else {
            return found;
        };
        let names = |short: &str, long: &str| (folded(short), folded(long));
        let wanted = names(&known.short_name, &known.long_name);
        if let Some(route) = found {
            let record = work.route(route);
            let (short, long) = names(&record.short_name, &record.long_name);
            if !work.is_base_route(route) || short == wanted.0 || long == wanted.1 {
                return found;
            }
        }
        let work = &self.feeds[feed];
        let bundle = work.index.bundle();
        let alike = |exact: bool| {
            let routes = bundle.routes.iter().zip(0_u32..);
            let mut like = routes.filter(|(route, index)| {
                let (short, long) = names(&route.short_name, &route.long_name);
                route.mode == known.mode
                    && short == wanted.0
                    && (!exact || long == wanted.1)
                    && known
                        .agency_id
                        .as_deref()
                        .is_none_or(|agency| work.index.agency_of(*index) == Some(agency))
            });
            let first = like.next().map(|(_, index)| index);
            first.filter(|_| like.next().is_none())
        };
        let by_name = alike(true).or_else(|| {
            let has_short_name = !wanted.0.is_empty();
            has_short_name.then(|| alike(false)).flatten()
        });
        let label = if known.short_name.is_empty() {
            known.long_name.clone()
        } else {
            known.short_name.clone()
        };
        match (by_name, found) {
            (Some(route), _) => {
                let now = bundle.routes[route as usize].route_id.clone();
                self.issue(
                    Severity::Info,
                    "route_matched_by_name",
                    format!("route '{route_id}' ({label}) has the id '{now}' in this timetable"),
                )
                .about_route(feed, &now);
                Some(route)
            }
            (None, Some(route)) => {
                let record = bundle.routes[route as usize].clone();
                self.issue(
                    Severity::Warning,
                    "route_renamed",
                    format!(
                        "route '{route_id}' was '{label}' and is now '{}' ({})",
                        record.short_name, record.long_name
                    ),
                )
                .about_route(feed, route_id);
                found
            }
            (None, None) => None,
        }
    }

    /// The stops of a feed that a stop id names. Without `exact` these are all
    /// stops of the same place.
    pub(crate) fn stop_set(&mut self, feed: usize, stop_id: &str, exact: bool) -> BTreeSet<u32> {
        let work = &self.feeds[feed];
        let own = self.scoped_stop(feed, stop_id);
        let mut found = match own {
            Some(stop) => vec![stop],
            None => work.index.named(stop_id),
        };
        if found.is_empty() {
            found = self.renamed_stop(feed, stop_id).into_iter().collect();
        }
        if !exact {
            let index = &self.feeds[feed].index;
            let base = index.bundle().stops.len() as u32;
            let places = found.iter().filter(|stop| **stop < base);
            let places = places
                .flat_map(|stop| index.same_place(*stop))
                .collect::<Vec<_>>();
            found.extend(places);
            // Copies of these stops that edits moved.
            let moved = found
                .iter()
                .filter_map(|stop| self.moved.get(&(feed, *stop)));
            let moved = moved.copied().collect::<Vec<_>>();
            found.extend(moved);
        }
        found.into_iter().collect()
    }

    /// A stop that the edit knew under this id, by its name and place.
    pub(crate) fn renamed_stop(&mut self, feed: usize, stop_id: &str) -> Option<u32> {
        let known = self.base_feed(feed)?.stops.get(stop_id)?.clone();
        let index = &self.feeds[feed].index;
        let place = [known.lon, known.lat];
        let distance = |stop: &u32| {
            let stop = &index.bundle().stops[*stop as usize];
            distance_m(place, [stop.lon, stop.lat])
        };
        let like = index.stops_like(&known.name, known.lon, known.lat);
        let found = like
            .into_iter()
            .filter(|stop| distance(stop) <= SAME_STOP_M)
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))?;
        let now = index.bundle().stops[found as usize].stop_id.clone();
        self.issue(
            Severity::Info,
            "stop_matched_by_name",
            format!(
                "stop '{stop_id}' ({}) has the id '{now}' in this timetable",
                known.name
            ),
        )
        .about_stop(feed, &now);
        Some(found)
    }

    /// The stops that ids name, per feed. An id that no feed has is an issue.
    pub(crate) fn stop_sets(&mut self, stop_ids: &[String], exact: bool) -> Vec<BTreeSet<u32>> {
        let mut sets = vec![BTreeSet::new(); self.feeds.len()];
        for stop_id in stop_ids {
            let mut known = false;
            for (feed, set) in sets.iter_mut().enumerate() {
                let found = self.stop_set(feed, stop_id, exact);
                known |= !found.is_empty();
                set.extend(found);
            }
            if !known {
                self.unknown_stop(stop_id);
            }
        }
        sets
    }

    /// The dates that a selection holds in a feed.
    pub(crate) fn selected_dates(&self, feed: usize, select: &TripSelection) -> Result<Dates> {
        let index = &self.feeds[feed].index;
        let days = select.days;
        let single = select
            .dates
            .iter()
            .map(|date| parse_date(date))
            .collect::<Result<Vec<_>>>()?;
        let from = select.from_date.as_deref().map(parse_date).transpose()?;
        let to = select.to_date.as_deref().map(parse_date).transpose()?;
        Ok(index.dates_where(|date| {
            days.is_none_or(|days| days.contains(date))
                && (single.is_empty() || single.contains(&date))
                && from.is_none_or(|from| date >= from)
                && to.is_none_or(|to| date <= to)
        }))
    }

    /// The routes that a selection names, per feed. `None` when it names none
    /// and so holds every route.
    pub(crate) fn selected_routes(&mut self, select: &TripSelection) -> Vec<Option<BTreeSet<u32>>> {
        let by_route = !(select.route_ids.is_empty()
            && select.route_names.is_empty()
            && select.agency_ids.is_empty()
            && select.modes.is_empty());
        let mut sets = vec![None; self.feeds.len()];
        if !by_route {
            return sets;
        }
        let in_selection = |feed: &FeedWork| {
            select.feed_ids.is_empty() || select.feed_ids.iter().any(|id| id == feed.feed_id())
        };
        let mut named = vec![BTreeSet::new(); self.feeds.len()];
        for route_id in &select.route_ids {
            let mut known = false;
            for (feed, named) in named.iter_mut().enumerate() {
                if in_selection(&self.feeds[feed])
                    && let Some(route) = self.find_route(feed, route_id)
                {
                    known = true;
                    named.insert(route);
                    self.check_removed_route(feed, route);
                }
            }
            if !known {
                self.issue(
                    Severity::Error,
                    "unknown_route",
                    format!("no feed of the request has route '{route_id}'"),
                )
                .route_id = Some(route_id.clone());
            }
        }
        let wanted_names = select
            .route_names
            .iter()
            .map(|name| folded(name))
            .collect::<Vec<_>>();
        let (mut seen_names, mut seen_agencies) = (BTreeSet::new(), BTreeSet::new());
        for (feed, set) in sets.iter_mut().enumerate() {
            let work = &self.feeds[feed];
            if !in_selection(work) {
                *set = Some(BTreeSet::new());
                continue;
            }
            let routes = (0..work.route_count()).filter(|&index| {
                let route = work.route(index);
                if !select.route_ids.is_empty() && !named[feed].contains(&index)
                    || !select.modes.is_empty() && !select.modes.contains(&route.mode)
                {
                    return false;
                }
                if !select.agency_ids.is_empty() {
                    let agency = work.agency_of(index);
                    let wanted = select
                        .agency_ids
                        .iter()
                        .find(|id| agency == Some(id.as_str()));
                    let Some(wanted) = wanted else { return false };
                    seen_agencies.insert(wanted.clone());
                }
                if !wanted_names.is_empty() {
                    let name = folded(&route.short_name);
                    let Some(wanted) = wanted_names.iter().position(|wanted| *wanted == name)
                    else {
                        return false;
                    };
                    seen_names.insert(wanted);
                }
                true
            });
            *set = Some(routes.collect());
        }
        for (index, name) in select.route_names.iter().enumerate() {
            if !seen_names.contains(&index) {
                self.issue(
                    Severity::Error,
                    "unknown_route_name",
                    format!("the selection has no route with the short name '{name}'"),
                );
            }
        }
        for agency in &select.agency_ids {
            if !seen_agencies.contains(agency) {
                self.issue(
                    Severity::Error,
                    "unknown_agency",
                    format!("the selection has no route of agency '{agency}'"),
                );
            }
        }
        sets
    }

    /// The trips of a selection, per feed. Reports a selection without any.
    pub(crate) fn select(&mut self, select: &TripSelection) -> Result<Vec<Vec<Picked>>> {
        self.select_with(select, true)
    }

    /// `all_day`: the trips at every time of the day, whatever the selection
    /// says of times.
    pub(crate) fn select_with(
        &mut self,
        select: &TripSelection,
        use_times: bool,
    ) -> Result<Vec<Vec<Picked>>> {
        let routes = self.selected_routes(select);
        let at_stops =
            (!select.stop_ids.is_empty()).then(|| self.stop_sets(&select.stop_ids, false));
        let region = select
            .area
            .as_ref()
            .map(AreaSelection::region)
            .transpose()?;
        let rule = select
            .area
            .as_ref()
            .map_or(AreaRule::Any, |area| area.stops);
        let time = |raw: &Option<String>| raw.as_deref().map(parse_time).transpose();
        let from_s = time(&select.from_time)?.filter(|_| use_times);
        let to_s = time(&select.to_time)?.filter(|_| use_times);
        let in_time = |start_s: i64| {
            from_s.is_none_or(|from_s| start_s >= i64::from(from_s))
                && to_s.is_none_or(|to_s| start_s < i64::from(to_s))
        };
        let mut seen_trips = BTreeSet::new();
        let mut no_direction = false;
        let mut picked = Vec::new();
        for (feed, routes) in routes.into_iter().enumerate() {
            let mut own = Vec::new();
            let work = &self.feeds[feed];
            if !select.feed_ids.is_empty() && !select.feed_ids.iter().any(|id| id == work.feed_id())
            {
                picked.push(own);
                continue;
            }
            let dates = self.selected_dates(feed, select)?;
            let index = &work.index;
            let bundle = index.bundle();
            let area_stops = region.as_ref().map(|region| {
                
                (0..bundle.stops.len() as u32 + work.stops.len() as u32)
                    .filter(|stop| {
                        let [lon, lat] = work.place(*stop);
                        region.contains(lon, lat)
                    })
                    .collect::<BTreeSet<_>>()
            });
            // The base trips that can be meant, as few as the selection tells.
            let calling = [
                at_stops.as_ref().map(|sets| &sets[feed]),
                area_stops.as_ref(),
            ]
            .into_iter()
            .flatten()
            .map(|stops| trips_calling(work, stops))
            .reduce(|a, b| a.intersection(&b).copied().collect());
            let by_id = (!select.trip_ids.is_empty()).then(|| {
                let found = select.trip_ids.iter().filter_map(|trip_id| {
                    let trip = index.trip(trip_id)?;
                    seen_trips.insert(trip_id.clone());
                    Some(trip)
                });
                found.collect::<BTreeSet<_>>()
            });
            let on_route =
                |route: u32| routes.as_ref().is_none_or(|routes| routes.contains(&route));
            let trips = match (by_id, calling, &routes) {
                (Some(trips), calling, _) => trips
                    .into_iter()
                    .filter(|trip| calling.as_ref().is_none_or(|c| c.contains(trip)))
                    .collect::<Vec<_>>(),
                (None, Some(calling), _) => calling.into_iter().collect(),
                (None, None, Some(routes)) => {
                    let base = routes.iter().filter(|route| work.is_base_route(**route));
                    base.flat_map(|route| index.trips_of(*route))
                        .copied()
                        .collect()
                }
                (None, None, None) => (0..bundle.trips.len() as u32).collect(),
            };
            let area_holds = |stops: &mut dyn Iterator<Item = u32>| {
                let Some(area) = &area_stops else { return true };
                let (mut inside, mut all) = (0_usize, 0_usize);
                for stop in stops {
                    all += 1;
                    inside += usize::from(area.contains(&stop));
                }
                match rule {
                    AreaRule::Any => inside > 0,
                    AreaRule::Most => inside * 2 >= all,
                    AreaRule::All => inside == all,
                }
            };
            let mut direction_holds = |direction: Option<u32>| {
                no_direction |= !select.directions.is_empty() && direction.is_none();
                select.directions.is_empty()
                    || direction.is_some_and(|direction| select.directions.contains(&direction))
            };
            for trip in trips {
                if !on_route(bundle.trips[trip as usize].route_index)
                    || !direction_holds(index.direction(trip))
                {
                    continue;
                }
                let mut holds = None;
                for slot in index.slots(trip) {
                    if !in_time(i64::from(slot.start_s)) {
                        continue;
                    }
                    let left = work.left(trip, &slot).and(&dates);
                    if left.is_empty() {
                        continue;
                    }
                    let in_area = *holds.get_or_insert_with(|| {
                        area_stops.is_none()
                            || area_holds(
                                &mut index.calls(trip, &slot).into_iter().map(|call| call.stop),
                            )
                    });
                    if in_area {
                        own.push(Picked {
                            dates: left,
                            start_s: i64::from(slot.start_s),
                            source: Source::Base(trip, slot),
                        });
                    }
                }
            }
            let stops = at_stops.as_ref().map(|sets| &sets[feed]);
            for route in 0..work.route_count() {
                if !on_route(route) {
                    continue;
                }
                for (number, trip) in work.work_trips_of(route) {
                    let named = select.trip_ids.is_empty()
                        || select.trip_ids.contains(&trip.trip_id) && {
                            seen_trips.insert(trip.trip_id.clone());
                            true
                        };
                    let calls = || trip.calls.iter().map(|call| call.stop);
                    let left = trip.dates.and(&dates);
                    if named
                        && !left.is_empty()
                        && in_time(trip.start_s())
                        && direction_holds(trip.direction)
                        && stops.is_none_or(|stops| calls().any(|stop| stops.contains(&stop)))
                        && area_holds(&mut calls())
                    {
                        own.push(Picked {
                            source: Source::Work(number),
                            dates: left,
                            start_s: trip.start_s(),
                        });
                    }
                }
            }
            picked.push(own);
        }
        for trip_id in &select.trip_ids {
            if !seen_trips.contains(trip_id) {
                self.issue(
                    Severity::Error,
                    "unknown_trip",
                    format!("no feed of the request has trip '{trip_id}'"),
                );
            }
        }
        if no_direction {
            self.issue(
                Severity::Warning,
                "no_direction",
                "a feed does not say the direction of its trips; import it with `--realtime` when it has direction_id".into(),
            );
        }
        if use_times && picked.iter().all(Vec::is_empty) {
            self.nothing_selected();
        }
        Ok(picked)
    }

    /// The trips of one feed in groups, each in order of departure.
    pub(crate) fn groups(
        &self,
        feed: usize,
        picked: Vec<Picked>,
        by_pattern: bool,
    ) -> BTreeMap<GroupKey, Vec<Picked>> {
        let work = &self.feeds[feed];
        let mut groups = BTreeMap::<_, Vec<Picked>>::new();
        let mut last_stop_names = HashMap::new();
        for pick in picked {
            let trip = match &pick.source {
                Source::Base(trip, _) if !by_pattern => {
                    let direction = work.index.direction(*trip);
                    let route = work.index.bundle().trips[*trip as usize].route_index;
                    direction.map(|direction| GroupKey::Direction(route, direction))
                }
                _ => None,
            };
            let key = trip.unwrap_or_else(|| {
                let trip = work.look(&pick);
                let last = trip.calls.last().map_or(0, |call| call.stop);
                match trip.direction {
                    _ if by_pattern => GroupKey::Pattern(
                        trip.route,
                        trip.calls.iter().map(|call| call.stop).collect(),
                    ),
                    Some(direction) => GroupKey::Direction(trip.route, direction),
                    None => {
                        let name = last_stop_names
                            .entry(last)
                            .or_insert_with(|| folded(&work.stop(last).name));
                        GroupKey::Towards(trip.route, name.clone())
                    }
                }
            });
            groups.entry(key).or_default().push(pick);
        }
        for group in groups.values_mut() {
            group.sort_by_key(|pick| pick.start_s);
        }
        groups
    }
}

/// Base trips with a call at one of the stops.
fn trips_calling(work: &FeedWork, stops: &BTreeSet<u32>) -> BTreeSet<u32> {
    let bundle = work.index.bundle();
    let mut wanted = vec![false; bundle.stops.len()];
    for stop in stops {
        if let Some(place) = wanted.get_mut(*stop as usize) {
            *place = true;
        }
    }
    let mut calling = work.index.trips_from(
        stops
            .iter()
            .copied()
            .filter(|stop| (*stop as usize) < wanted.len()),
    );
    // Trips that end there: no list of departures has them.
    let next = &work.index.router.departure_index().next_connection;
    let last = bundle.connections.iter().zip(next);
    calling.extend(
        last.filter(|(connection, next)| {
            **next == crate::index::NONE && wanted[connection.to_stop_index as usize]
        })
        .map(|(connection, _)| connection.trip_index),
    );
    calling
}

/// Classes of dates on which the same trips of a group run, with the
/// positions of these trips.
pub(crate) fn date_classes(group: &[Picked], dates: &Dates) -> Vec<(Dates, Vec<usize>)> {
    let mut classes = BTreeMap::<Vec<usize>, Vec<u32>>::new();
    for date in dates.iter() {
        let running = group.iter().enumerate();
        let running = running.filter(|(_, pick)| pick.dates.contains(date));
        let running = running.map(|(index, _)| index).collect::<Vec<_>>();
        classes.entry(running).or_default().push(date);
    }
    classes
        .into_iter()
        .map(|(running, dates)| (Dates::new(dates), running))
        .collect()
}
