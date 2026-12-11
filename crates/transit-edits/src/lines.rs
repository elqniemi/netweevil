//! New lines: from stops, from a GeoJSON line, and as a copy of a line.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use netweevil_transit::TransitRoute;
use netweevil_transit_network::RoutePrice;
use serde_json::Value;

use crate::apply::Applier;
use crate::course::run_legs;
use crate::days::departures;
use crate::document::{CopyLine, EditLine, LineFare, LineStop, TripSelection};
use crate::index::Call;
use crate::report::Severity;
use crate::running::{Speed, Way, distance_m};
use crate::work::{Course, WorkTrip};

/// The other direction of a line: the same running times, and the same time at
/// each stop.
fn reverse_calls(forward: &[Call]) -> Vec<Call> {
    let end_s = forward.last().map_or(0, |call| call.arrival_s);
    forward
        .iter()
        .rev()
        .map(|call| Call {
            arrival_s: end_s - call.departure_s,
            departure_s: end_s - call.arrival_s,
            ..*call
        })
        .collect()
}

fn reverse_ways(ways: &[Option<Way>]) -> Vec<Option<Way>> {
    let turn = |way: &Way| way.iter().rev().copied().collect::<Way>();
    ways.iter()
        .rev()
        .map(|way| way.as_ref().map(turn))
        .collect()
}

impl Applier<'_> {
    /// Adds a route of this edit. `like` gives its agency and fares.
    pub(crate) fn new_route(
        &mut self,
        feed: usize,
        mut route: TransitRoute,
        like: Option<u32>,
    ) -> u32 {
        let line_id = route.route_id.clone();
        if let Some(taken) = self.feeds[feed].find_route(&line_id) {
            let edit_id = self.layer().edit.edit_id.clone();
            let edit_id = if edit_id.is_empty() {
                "edit".into()
            } else {
                edit_id
            };
            route.route_id = (1..)
                .map(|number| match number {
                    1 => format!("{line_id}@{edit_id}"),
                    _ => format!("{line_id}@{edit_id}~{number}"),
                })
                .find(|id| self.feeds[feed].find_route(id).is_none())
                .expect("a number is free");
            let message = format!(
                "the timetable has a route '{line_id}' already; the new line has the id '{}'",
                route.route_id
            );
            if self.feeds[feed].is_base_route(taken) {
                self.issue(Severity::Warning, "line_id_in_use", message)
                    .about_route(feed, &route.route_id);
            } else {
                let with = self.feeds[feed].edit_of_route(taken);
                let conflict = self.conflict("same_line_id", feed, with, message);
                conflict.route_id = Some(route.route_id.clone());
            }
        }
        let work = &mut self.feeds[feed];
        let number = work.add_route(&line_id, route);
        let like = like.and_then(|like| {
            if work.is_base_route(like) {
                Some(like)
            } else {
                work.fares.routes_like.get(&like).copied()
            }
        });
        if let Some(like) = like {
            work.fares.routes_like.insert(number, like);
        }
        number
    }

    /// The feed that a new line belongs to.
    fn feed_of_line(&mut self, line: &EditLine) -> Option<usize> {
        if let Some(feed_id) = &line.feed_id {
            let feed = self.feeds.iter().position(|feed| feed.feed_id() == feed_id);
            if feed.is_none() {
                self.issue(
                    Severity::Error,
                    "unknown_feed",
                    format!("the request has no feed '{feed_id}'"),
                );
            }
            return feed;
        }
        if let Some(route_id) = &line.route_id {
            let feed =
                (0..self.feeds.len()).find(|feed| self.find_route(*feed, route_id).is_some());
            if feed.is_none() {
                self.unknown_route(route_id);
            }
            return feed;
        }
        let stops = line.stops.iter().filter(|stop| stop.lon.is_none());
        let of_stop = stops.into_iter().find_map(|stop| {
            let stop_id = stop.stop_id.as_deref()?;
            if self.declared(stop_id).is_some() {
                return None;
            }
            Some(self.any_feed_stop(stop.feed_id.as_deref(), stop_id)?.0)
        });
        of_stop.or((!self.feeds.is_empty()).then_some(0))
    }

    pub(crate) fn unknown_route(&mut self, route_id: &str) {
        self.issue(
            Severity::Error,
            "unknown_route",
            format!("no feed of the request has route '{route_id}'"),
        )
        .route_id = Some(route_id.to_owned());
    }

    pub(crate) fn add_line(&mut self, line: &EditLine) -> Result<()> {
        let Some(feed) = self.feed_of_line(line) else {
            return Ok(());
        };
        let drawn = match &line.geojson {
            Some(geojson) => stops_of_geojson(geojson)
                .with_context(|| format!("the geojson of line '{}'", line.line_id))?,
            None => Vec::new(),
        };
        let stops = if line.geojson.is_some() {
            &drawn
        } else {
            &line.stops
        };
        let own_route = match &line.route_id {
            None => None,
            Some(route_id) => {
                let Some(route) = self.find_route(feed, route_id) else {
                    self.unknown_route(route_id);
                    return Ok(());
                };
                self.check_removed_route(feed, route);
                Some(route)
            }
        };
        let mode = own_route.map_or(line.mode, |route| self.feeds[feed].route(route).mode);
        let legs = self.legs(
            feed,
            stops,
            None,
            &line.running,
            mode,
            &line.line_id,
            line.use_stops_within_m,
        );
        let Some(mut legs) = legs else { return Ok(()) };
        let count = legs.len();
        legs.dedup_by_key(|leg| leg.stop);
        if legs.len() < count {
            self.issue(
                Severity::Warning,
                "stop_twice_in_a_row",
                format!(
                    "line '{}' has one stop two times in a row; it counts once",
                    line.line_id
                ),
            );
        }
        if legs.len() < 2 {
            self.issue(
                Severity::Error,
                "line_too_short",
                format!("line '{}' has fewer than two stops", line.line_id),
            );
            return Ok(());
        }
        let line_stops = legs.iter().map(|leg| leg.stop).collect::<Vec<_>>();
        let route = match own_route {
            Some(route) => route,
            None => {
                let like = self.route_like(feed, line, &line_stops);
                let route = TransitRoute {
                    route_id: line.line_id.clone(),
                    short_name: line.short_name.clone(),
                    long_name: line.long_name.clone(),
                    mode,
                };
                let route = self.new_route(feed, route, like);
                let work = &mut self.feeds[feed];
                if let Some(color) = &line.color {
                    let color = color.trim_start_matches('#').to_owned();
                    work.colors.insert(route, color);
                }
                if let Some(LineFare {
                    price: Some(price),
                    currency: Some(currency),
                    ..
                }) = &line.fare
                {
                    let price = RoutePrice {
                        amount: *price,
                        currency: currency.clone(),
                    };
                    work.fares.route_prices.insert(route, price);
                }
                route
            }
        };

        let work = &self.feeds[feed];
        let speed = Speed::of(&line.running, mode);
        let (calls, ways) = run_legs(work, legs[0].stop, 0, &legs[1..], speed);
        let mut forward = vec![Call {
            stop: legs[0].stop,
            arrival_s: 0,
            departure_s: 0,
            pickup: true,
            drop_off: true,
        }];
        forward.extend(calls);
        if let Some(last) = forward.last_mut() {
            last.departure_s = last.arrival_s;
        }
        let name = |stop: u32| work.stop(stop).name.clone();
        let mut directions = vec![(
            line.direction,
            line.headsign
                .clone()
                .unwrap_or_else(|| name(line_stops[line_stops.len() - 1])),
            forward.clone(),
            ways.clone(),
        )];
        if line.bidirectional {
            let headsign = line.reverse_headsign.clone();
            directions.push((
                1 - line.direction,
                headsign.unwrap_or_else(|| name(line_stops[0])),
                reverse_calls(&forward),
                reverse_ways(&ways),
            ));
        }
        for (number, service) in line.services.iter().enumerate() {
            let select = TripSelection {
                days: service.days,
                dates: service.dates.clone(),
                from_date: service.from_date.clone(),
                to_date: service.to_date.clone(),
                ..TripSelection::default()
            };
            let dates = self.selected_dates(feed, &select)?;
            if dates.is_empty() {
                self.issue(
                    Severity::Warning,
                    "no_service_date",
                    format!(
                        "service {} of line '{}' has no date in this timetable",
                        number + 1,
                        line.line_id
                    ),
                );
                continue;
            }
            let times = departures(&service.windows, &service.departures)?;
            for (direction, headsign, calls, ways) in &directions {
                for (index, start_s) in times.iter().enumerate() {
                    let mut trip = WorkTrip {
                        trip_id: format!(
                            "{}_s{}_d{direction}_{:04}",
                            line.line_id,
                            number + 1,
                            index + 1
                        ),
                        route,
                        headsign: headsign.clone(),
                        direction: Some(*direction),
                        dates: dates.clone(),
                        calls: calls.clone(),
                        course: Course::Ways(ways.clone()),
                        base: None,
                        edit: 0,
                    };
                    trip.shift(i64::from(*start_s));
                    self.feeds[feed].add(trip);
                }
            }
        }
        Ok(())
    }

    /// The base route whose agency and fares a new line has: the one that the
    /// document names, else the route of the same mode with the most trips at
    /// the stops of the line, else the one with the most trips.
    fn route_like(&mut self, feed: usize, line: &EditLine, stops: &[u32]) -> Option<u32> {
        let named = line
            .fare
            .as_ref()
            .and_then(|fare| fare.like_route_id.clone());
        if let Some(route_id) = named {
            let found = self.find_route(feed, &route_id);
            if found.is_none() {
                self.unknown_route(&route_id);
            }
            return found;
        }
        let index = &self.feeds[feed].index;
        let bundle = index.bundle();
        bundle.fares.as_ref()?;
        let mut trips = BTreeMap::<u32, usize>::new();
        let base_stops = bundle.stops.len() as u32;
        for trip in index.trips_from(stops.iter().copied().filter(|stop| *stop < base_stops)) {
            *trips
                .entry(bundle.trips[trip as usize].route_index)
                .or_default() += 1;
        }
        let mode = |route: &u32| bundle.routes[*route as usize].mode == line.mode;
        let most = |(route, count): &(u32, usize)| (*count, std::cmp::Reverse(*route));
        let near = trips
            .into_iter()
            .filter(|(route, _)| mode(route))
            .max_by_key(most);
        let any = || {
            let routes = (0..bundle.routes.len() as u32).filter(|route| mode(route));
            routes
                .map(|route| (route, index.trips_of(route).len()))
                .max_by_key(most)
        };
        near.or_else(any).map(|(route, _)| route)
    }

    pub(crate) fn copy_line(&mut self, change: &CopyLine) -> Result<()> {
        let picked = self.select(&change.select)?;
        let mut copied = BTreeSet::new();
        for (feed, picked) in picked.into_iter().enumerate() {
            let Some(first) = picked.first() else {
                continue;
            };
            copied.insert(feed);
            let work = &self.feeds[feed];
            let like = work.look(first).route;
            let record = work.route(like).clone();
            let route = TransitRoute {
                route_id: change.line_id.clone(),
                short_name: change.short_name.clone().unwrap_or(record.short_name),
                long_name: change.long_name.clone().unwrap_or(record.long_name),
                mode: change.mode.unwrap_or(record.mode),
            };
            let route = self.new_route(feed, route, Some(like));
            for pick in picked {
                let work = &mut self.feeds[feed];
                let mut trip = work.look(&pick).into_owned();
                trip.trip_id = format!("{}+{}", trip.trip_id, change.line_id);
                trip.route = route;
                work.add(trip);
            }
        }
        if !change.skip_stop_ids.is_empty() && !copied.is_empty() {
            let stops = self.stop_sets(&change.skip_stop_ids, false);
            let select = TripSelection::of_route(&change.line_id);
            if self.pass(&select, &stops, 0, false)? == 0 {
                self.no_effect("no trip of the copied line calls at the skipped stops");
            }
        }
        Ok(())
    }
}

/// A point of a GeoJSON line where vehicles stop.
struct DrawnStop {
    stop: LineStop,
    place: [f64; 2],
    sequence: Option<f64>,
    /// Segment of the line and the share of it before the stop.
    at: (usize, f64),
}

/// Reads a line and its stops. The line is the only `LineString`, the stops
/// are points with the fields of a `LineStop` as properties. The stops are in
/// order along the line, or in the order of `stop_sequence` when each has one.
pub(crate) fn stops_of_geojson(geojson: &Value) -> Result<Vec<LineStop>> {
    let features = match geojson.get("type").and_then(Value::as_str) {
        Some("FeatureCollection") => geojson
            .get("features")
            .and_then(Value::as_array)
            .context("the FeatureCollection has no features")?
            .iter()
            .collect::<Vec<_>>(),
        _ => bail!("a FeatureCollection is needed, with the line and its stops as points"),
    };
    let point = |value: &Value| -> Result<[f64; 2]> {
        let number = |index: usize| value.get(index).and_then(Value::as_f64);
        let (lon, lat) = number(0)
            .zip(number(1))
            .context("a position is not [lon, lat]")?;
        ensure!(
            (-180.0..=180.0).contains(&lon) && (-90.0..=90.0).contains(&lat),
            "a position is not at a longitude and latitude"
        );
        Ok([lon, lat])
    };
    let mut line = None;
    let mut stops = Vec::new();
    for feature in features {
        let geometry = feature
            .get("geometry")
            .context("a feature has no geometry")?;
        let coordinates = geometry.get("coordinates").unwrap_or(&Value::Null);
        match geometry.get("type").and_then(Value::as_str) {
            Some("LineString") => {
                ensure!(line.is_none(), "more than one LineString");
                let points = coordinates
                    .as_array()
                    .context("the LineString has no positions")?;
                let points = points.iter().map(point).collect::<Result<Vec<_>>>()?;
                ensure!(
                    points.len() >= 2,
                    "the LineString has fewer than two positions"
                );
                line = Some(points);
            }
            Some("Point") => {
                let place = point(coordinates)?;
                let properties = feature.get("properties").unwrap_or(&Value::Null);
                let text = |name: &str| {
                    let value = properties.get(name)?;
                    let value = value.as_str().map(str::trim)?;
                    (!value.is_empty()).then(|| value.to_owned())
                };
                let seconds = |name: &str| {
                    let value = properties.get(name)?.as_u64()?;
                    u32::try_from(value).ok()
                };
                let flag = |name: &str| properties.get(name).and_then(Value::as_bool) == Some(true);
                let stop_id = text("stop_id");
                // A point with an id and no name is a stop of the timetable.
                let known = stop_id.is_some() && text("name").is_none();
                stops.push(DrawnStop {
                    stop: LineStop {
                        stop_id,
                        feed_id: text("feed_id"),
                        name: text("name"),
                        lon: (!known).then_some(place[0]),
                        lat: (!known).then_some(place[1]),
                        travel_s: seconds("travel_s"),
                        dwell_s: seconds("dwell_s"),
                        path: None,
                        no_pickup: flag("no_pickup"),
                        no_drop_off: flag("no_drop_off"),
                    },
                    place,
                    sequence: properties.get("stop_sequence").and_then(Value::as_f64),
                    at: (0, 0.0),
                });
            }
            _ => bail!("a feature is neither a LineString nor a Point"),
        }
    }
    ensure!(stops.len() >= 2, "fewer than two points for stops");
    let Some(line) = line else {
        bail!("no LineString");
    };
    if stops.iter().all(|stop| stop.sequence.is_some()) {
        stops.sort_by(|a, b| a.sequence.partial_cmp(&b.sequence).expect("a number"));
        // A line can pass a place two times: each stop is after the last one.
        let mut from = (0, 0.0);
        for stop in &mut stops {
            stop.at = project(&line, stop.place, from);
            from = stop.at;
        }
    } else {
        for stop in &mut stops {
            stop.at = project(&line, stop.place, (0, 0.0));
        }
        stops.sort_by(|a, b| a.at.partial_cmp(&b.at).expect("a number"));
    }
    let point_at = |(segment, share): (usize, f64)| {
        let (from, to) = (line[segment], line[segment + 1]);
        [0, 1].map(|axis| from[axis] + (to[axis] - from[axis]) * share)
    };
    let places = stops.iter().map(|stop| stop.at).collect::<Vec<_>>();
    for (stop, pair) in stops[1..].iter_mut().zip(places.windows(2)) {
        let (from, to) = (pair[0], pair[1]);
        let mut path = vec![point_at(from)];
        path.extend_from_slice(&line[from.0 + 1..=to.0.max(from.0)]);
        path.push(point_at(to));
        path.dedup();
        if path.len() >= 2 {
            stop.stop.path = Some(path);
        }
    }
    Ok(stops.into_iter().map(|stop| stop.stop).collect())
}

/// The place on a line nearest to a point, not before `from`. Of places that
/// are as near the first one counts.
fn project(line: &[[f64; 2]], point: [f64; 2], from: (usize, f64)) -> (usize, f64) {
    let scale = point[1].to_radians().cos();
    let mut best = (f64::INFINITY, from);
    for (segment, ends) in line.windows(2).enumerate().skip(from.0) {
        let delta = [(ends[1][0] - ends[0][0]) * scale, ends[1][1] - ends[0][1]];
        let own = [(point[0] - ends[0][0]) * scale, point[1] - ends[0][1]];
        let square = delta[0] * delta[0] + delta[1] * delta[1];
        let share = if square > 0.0 {
            ((own[0] * delta[0] + own[1] * delta[1]) / square).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let share = if segment == from.0 {
            share.max(from.1)
        } else {
            share
        };
        let there = [0, 1].map(|axis| ends[0][axis] + (ends[1][axis] - ends[0][axis]) * share);
        let distance = distance_m(point, there);
        if distance + 0.01 < best.0 {
            best = (distance, (segment, share));
        }
    }
    best.1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_geojson_line_is_cut_at_its_stops() {
        let point = |lon: f64, lat: f64, properties: Value| {
            serde_json::json!({
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [lon, lat]},
                "properties": properties
            })
        };
        let line = serde_json::json!({
            "type": "FeatureCollection",
            "features": [
                point(6.02, 53.0005, serde_json::json!({"stop_id": "b"})),
                {
                    "type": "Feature",
                    "geometry": {
                        "type": "LineString",
                        "coordinates": [[6.0, 53.0], [6.01, 53.0], [6.03, 53.0]]
                    },
                    "properties": {}
                },
                point(6.0, 53.0, serde_json::json!({"name": "A"})),
                point(6.03, 53.0, serde_json::json!({"name": "C", "dwell_s": 30})),
            ]
        });
        let stops = stops_of_geojson(&line).unwrap();
        assert_eq!(stops[0].name.as_deref(), Some("A"));
        assert_eq!(stops[1].stop_id.as_deref(), Some("b"));
        assert_eq!(stops[1].lon, None);
        assert_eq!(stops[1].path.as_ref().unwrap().len(), 3);
        assert_eq!(stops[2].path.as_ref().unwrap().len(), 2);
        assert_eq!(stops[2].dwell_s, Some(30));
    }
}
