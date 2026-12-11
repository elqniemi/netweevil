//! The changed lines and stops as GeoJSON, for a map that shows an edit while
//! someone works on it.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use netweevil_transit::TransitMode;
use serde::Serialize;
use serde_json::{Value, json};

use crate::apply::EditedFeeds;
use crate::days::Dates;
use crate::running::distance_m;
use crate::work::{Course, FeedWork, WorkTrip};

/// How a line or a stop of the map differs from the base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
enum MapStatus {
    Added,
    Changed,
    Removed,
}

/// One stop sequence of a route on one way.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
struct LineKey {
    route: u32,
    direction: Option<u32>,
    stops: Vec<u32>,
    shape: Option<u32>,
    /// The points of a way that is not a base shape.
    way: Vec<u64>,
}

struct MapLine {
    trip: WorkTrip,
    runs_before: u64,
    runs_after: u64,
    /// Whether a run was taken away or put here.
    touched: bool,
}

#[derive(Serialize)]
struct MapStop<'a> {
    stop_id: &'a str,
    name: &'a str,
    /// Seconds after the first departure.
    arrival_s: i64,
    departure_s: i64,
    /// Metres along the way from the first stop.
    distance_m: f64,
}

#[derive(Serialize)]
struct LineProperties<'a> {
    kind: &'static str,
    status: MapStatus,
    feed_id: &'a str,
    route_id: &'a str,
    short_name: &'a str,
    long_name: &'a str,
    mode: TransitMode,
    #[serde(skip_serializing_if = "Option::is_none")]
    color: Option<&'a str>,
    direction: Option<u32>,
    headsign: &'a str,
    /// Departures in the whole timetable.
    runs_before: u64,
    runs_after: u64,
    travel_time_s: i64,
    length_m: f64,
    stops: Vec<MapStop<'a>>,
}

impl EditedFeeds {
    /// A `FeatureCollection` with a line for each stop sequence that has other
    /// departures than before, and a point for each new or closed stop.
    pub fn geojson(&self) -> Value {
        let mut features = Vec::new();
        for work in &self.feeds {
            lines_of(work, &mut features);
            stops_of(work, &mut features);
        }
        json!({ "type": "FeatureCollection", "features": features })
    }
}

fn feature(geometry: Value, properties: impl Serialize) -> Value {
    json!({ "type": "Feature", "geometry": geometry, "properties": properties })
}

fn key_of(trip: &WorkTrip) -> LineKey {
    let (shape, way) = match &trip.course {
        Course::Base(shape) => (*shape, Vec::new()),
        Course::Ways(ways) => {
            let points = ways.iter().flatten().flat_map(|way| way.iter().flatten());
            (None, points.map(|value| value.to_bits()).collect())
        }
    };
    LineKey {
        route: trip.route,
        direction: trip.direction,
        stops: trip.calls.iter().map(|call| call.stop).collect(),
        shape,
        way,
    }
}

fn lines_of(work: &FeedWork, features: &mut Vec<Value>) {
    let mut routes = work.touched_routes.clone();
    routes.extend(work.work_trips().map(|trip| trip.route));
    let mut lines = BTreeMap::<LineKey, MapLine>::new();
    let mut add = |trip: WorkTrip, before: u64, after: u64, touched: bool| {
        if trip.calls.len() < 2 {
            return;
        }
        let line = lines.entry(key_of(&trip)).or_insert_with(|| MapLine {
            trip,
            runs_before: 0,
            runs_after: 0,
            touched: false,
        });
        line.runs_before += before;
        line.runs_after += after;
        line.touched |= touched;
    };
    for route in routes {
        if work.is_base_route(route) {
            for &trip in work.index.trips_of(route) {
                for slot in work.index.slots(trip) {
                    let left = work.left(trip, &slot).len() as u64;
                    let all = slot.runs.len() as u64;
                    let record = work.base_trip(trip, &slot, Dates::default());
                    add(record, all, left, left < all);
                }
            }
        }
        for (_, trip) in work.work_trips_of(route) {
            let runs = trip.dates.len() as u64;
            // A trip with other times only has the key of its base trip.
            add(trip.clone(), 0, runs, true);
        }
    }
    for line in lines.values().filter(|line| line.touched) {
        features.push(line_feature(work, line));
    }
}

fn line_feature(work: &FeedWork, line: &MapLine) -> Value {
    let trip = &line.trip;
    let ways = work.ways(trip);
    let lengths = work.lengths(&trip.calls, &ways);
    let mut points = Vec::<[f64; 2]>::new();
    for (pair, way) in trip.calls.windows(2).zip(&ways) {
        let straight = [work.place(pair[0].stop), work.place(pair[1].stop)];
        let way = way.as_deref().unwrap_or(&straight);
        points.extend(way.iter().copied());
    }
    points.dedup();
    if points.len() == 1 {
        points.push(points[0]);
    }
    let start_s = trip.start_s();
    let mut distance = 0.0;
    let mut stops = Vec::new();
    for (number, call) in trip.calls.iter().enumerate() {
        if number > 0 {
            distance += lengths[number - 1];
        }
        let stop = work.stop(call.stop);
        stops.push(MapStop {
            stop_id: &stop.stop_id,
            name: &stop.name,
            arrival_s: (call.arrival_s - start_s).max(0),
            departure_s: call.departure_s - start_s,
            distance_m: distance.round(),
        });
    }
    let route = work.route(trip.route);
    let properties = LineProperties {
        kind: "line",
        status: match (line.runs_before, line.runs_after) {
            (0, _) => MapStatus::Added,
            (_, 0) => MapStatus::Removed,
            _ => MapStatus::Changed,
        },
        feed_id: work.feed_id(),
        route_id: &route.route_id,
        short_name: &route.short_name,
        long_name: &route.long_name,
        mode: route.mode,
        color: work.colors.get(&trip.route).map(String::as_str),
        direction: trip.direction,
        headsign: &trip.headsign,
        runs_before: line.runs_before,
        runs_after: line.runs_after,
        travel_time_s: trip.end_s() - start_s,
        length_m: distance.round(),
        stops,
    };
    feature(
        json!({ "type": "LineString", "coordinates": points }),
        properties,
    )
}

fn stops_of(work: &FeedWork, features: &mut Vec<Value>) {
    let first_added = work.index.bundle().stops.len() as u32;
    let added = (first_added..).take(work.stops.len());
    let added = added.map(|stop| (stop, MapStatus::Added));
    let closed = work.closed_stops.keys();
    let closed = closed.map(|stop| (*stop, MapStatus::Removed));
    let served = routes_at(work);
    for (number, status) in added.chain(closed) {
        let stop = work.stop(number);
        // The base stop that it stands beside, as after a move.
        let near = match status {
            MapStatus::Added => work
                .index
                .stops_like(&stop.name, stop.lon, stop.lat)
                .into_iter()
                .map(|like| (like, distance_m(work.place(like), work.place(number))))
                .min_by(|a, b| a.1.total_cmp(&b.1)),
            _ => None,
        };
        let mut properties = json!({
            "kind": "stop",
            "status": status,
            "feed_id": work.feed_id(),
            "stop_id": stop.stop_id,
            "name": stop.name,
            "route_ids": served.get(&number).cloned().unwrap_or_default(),
        });
        if let Some((like, distance_m)) = near {
            properties["near_stop_id"] = json!(work.stop(like).stop_id);
            properties["near_stop_distance_m"] = json!(distance_m.round());
        }
        features.push(feature(
            json!({ "type": "Point", "coordinates": [stop.lon, stop.lat] }),
            properties,
        ));
    }
}

/// The routes of new and changed trips at each stop.
fn routes_at(work: &FeedWork) -> HashMap<u32, BTreeSet<&str>> {
    let mut routes = HashMap::<u32, BTreeSet<&str>>::new();
    for trip in work.work_trips() {
        for call in &trip.calls {
            let at = routes.entry(call.stop).or_default();
            at.insert(&work.route(trip.route).route_id);
        }
    }
    routes
}
