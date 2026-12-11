//! The vehicles and the vehicle kilometres that lines need, before and after
//! edits.

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};
use netweevil_transit::TransitMode;
use serde::{Deserialize, Serialize};

use crate::apply::EditedFeeds;
use crate::course::trip_length_m;
use crate::days::{Dates, parse_date};
use crate::index::folded;
use crate::running::distance_m;
use crate::work::{FeedWork, WorkTrip};

/// Time at the end of a line before the vehicle can leave again.
const DEFAULT_LAYOVER_S: u32 = 300;
/// How much longer the way of an empty vehicle is than the straight line.
const EMPTY_DETOUR: f64 = 1.3;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FleetOptions {
    /// The date of the figures for each route. Without it: the date with the
    /// most vehicles after the edits.
    pub date: Option<String>,
    /// Shortest time at the end of a line, in seconds [default: 300].
    pub layover_s: Option<u32>,
    /// Every route of the feeds, not only those that the edits change.
    pub all_routes: bool,
}

/// What the trips of one date need.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct FleetFigures {
    pub trip_count: u64,
    /// Vehicles that the trips need when each stays on its route. After a trip
    /// and the layover a vehicle takes the next trip from where it is, or
    /// drives empty to another end of the line.
    pub vehicle_count: u64,
    /// Most trips under way at the same time.
    pub trips_at_peak: u64,
    /// Kilometres with passengers, along the way of each trip.
    pub vehicle_km: f64,
    /// Kilometres between two trips of a vehicle, as an estimate. The ways
    /// from and to the depot are not in it.
    pub empty_km: f64,
    /// Time from the first to the last stop of each trip.
    pub vehicle_hours: f64,
}

impl FleetFigures {
    fn plus(self, other: Self) -> Self {
        Self {
            trip_count: self.trip_count + other.trip_count,
            vehicle_count: self.vehicle_count + other.vehicle_count,
            // Routes have their peaks at different times: an upper bound is of
            // no use, so a total over routes is counted on its own.
            trips_at_peak: self.trips_at_peak.max(other.trips_at_peak),
            vehicle_km: self.vehicle_km + other.vehicle_km,
            empty_km: self.empty_km + other.empty_km,
            vehicle_hours: self.vehicle_hours + other.vehicle_hours,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RouteFleet {
    pub feed_id: String,
    pub route_id: String,
    pub short_name: String,
    pub long_name: String,
    pub mode: TransitMode,
    pub before: FleetFigures,
    pub after: FleetFigures,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DayFleet {
    pub date: String,
    pub before: FleetFigures,
    pub after: FleetFigures,
}

/// Vehicles and vehicle kilometres of the routes that edits change.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FleetReport {
    /// The date of `routes` and `total`.
    pub date: String,
    pub layover_s: u32,
    pub routes: Vec<RouteFleet>,
    pub before: FleetFigures,
    pub after: FleetFigures,
    /// The routes together on each date of the timetable.
    pub days: Vec<DayFleet>,
}

/// One trip on one side of the comparison.
struct Ride {
    from: u32,
    from_at: [f64; 2],
    to: u32,
    to_at: [f64; 2],
    start_s: i64,
    end_s: i64,
    km: f64,
    dates: Dates,
}

/// Most rides at one time.
fn at_peak<'a>(rides: impl Iterator<Item = &'a Ride>) -> u64 {
    let mut events = rides
        .flat_map(|ride| [(ride.start_s, 1), (ride.end_s, -1)])
        .collect::<Vec<_>>();
    // At the same second an arrival is before a departure.
    events.sort_unstable();
    let (mut now, mut most) = (0_i64, 0_i64);
    for (_, step) in events {
        now += step;
        most = most.max(now);
    }
    most as u64
}

/// Vehicles for the rides, in order of departure, and their empty kilometres.
/// A ride takes the vehicle that has the shortest way to its first stop, and of
/// several the one that waits the longest. It is a simple rule: a plan that
/// looks ahead can need fewer vehicles.
fn vehicles(rides: &[&Ride], layover_s: i64) -> (u64, f64) {
    // The last ride of each vehicle.
    let mut last = Vec::<&Ride>::new();
    let mut empty_km = 0.0;
    for ride in rides {
        let free = last.iter().enumerate().filter_map(|(number, before)| {
            let ready_s = before.end_s + layover_s;
            if ready_s > ride.start_s {
                return None;
            }
            let km = match before.to == ride.from {
                true => 0.0,
                false => distance_m(before.to_at, ride.from_at) / 1000.0 * EMPTY_DETOUR,
            };
            // An empty vehicle is as fast as on its last trip.
            let hours = (before.end_s - before.start_s).max(60) as f64 / 3600.0;
            let empty_s = km / (before.km / hours).max(5.0) * 3600.0;
            (ready_s as f64 + empty_s <= ride.start_s as f64).then_some((number, km, ready_s))
        });
        let nearest = free.min_by(|a, b| a.1.total_cmp(&b.1).then(a.2.cmp(&b.2)));
        match nearest {
            Some((number, km, _)) => {
                empty_km += km;
                last[number] = ride;
            }
            None => last.push(ride),
        }
    }
    (last.len() as u64, empty_km)
}

fn figures(rides: &[Ride], date: u32, layover_s: i64) -> FleetFigures {
    let today = rides
        .iter()
        .filter(|ride| ride.dates.contains(date))
        .collect::<Vec<_>>();
    let (vehicle_count, empty_km) = vehicles(&today, layover_s);
    FleetFigures {
        trip_count: today.len() as u64,
        vehicle_count,
        empty_km,
        trips_at_peak: at_peak(today.iter().copied()),
        vehicle_km: today.iter().map(|ride| ride.km).sum(),
        vehicle_hours: today
            .iter()
            .map(|ride| (ride.end_s - ride.start_s) as f64)
            .sum::<f64>()
            / 3600.0,
    }
}

/// The rides of one route, before and after.
struct RouteRides {
    feed: usize,
    route: u32,
    before: Vec<Ride>,
    after: Vec<Ride>,
}

fn rides_of(work: &FeedWork, feed: usize, route: u32, places: &mut Places) -> RouteRides {
    let (mut before, mut after) = (Vec::new(), Vec::new());
    let mut lengths = HashMap::<(Option<u32>, Vec<u32>), f64>::new();
    let mut ride = |trip: &WorkTrip, dates: Dates| {
        let stops = trip.calls.iter().map(|call| call.stop).collect::<Vec<_>>();
        let (from, to) = (stops[0], stops[stops.len() - 1]);
        let metres = match &trip.course {
            crate::work::Course::Base(shape) => *lengths
                .entry((*shape, stops))
                .or_insert_with(|| trip_length_m(work, trip)),
            crate::work::Course::Ways(_) => trip_length_m(work, trip),
        };
        Ride {
            from: places.of(work, from),
            from_at: work.place(from),
            to: places.of(work, to),
            to_at: work.place(to),
            start_s: trip.start_s(),
            end_s: trip.end_s(),
            km: metres / 1000.0,
            dates,
        }
    };
    if work.is_base_route(route) {
        for &trip in work.index.trips_of(route) {
            for slot in work.index.slots(trip) {
                let all = Dates::new(slot.runs.iter().map(|run| run.0).collect());
                let left = work.left(trip, &slot);
                let record = work.base_trip(trip, &slot, Dates::default());
                if record.calls.len() < 2 {
                    continue;
                }
                let was = ride(&record, all);
                if !left.is_empty() {
                    after.push(Ride { dates: left, ..was });
                }
                before.push(was);
            }
        }
    }
    for (_, trip) in work.work_trips_of(route) {
        after.push(ride(trip, trip.dates.clone()));
    }
    for rides in [&mut before, &mut after] {
        rides.sort_by_key(|ride| (ride.start_s, ride.end_s, ride.from));
    }
    RouteRides {
        feed,
        route,
        before,
        after,
    }
}

/// Numbers for the places where lines end. The stops of one place have one.
#[derive(Default)]
struct Places {
    by_stop: HashMap<u32, u32>,
    by_name: HashMap<String, Vec<(u32, [f64; 2])>>,
}

impl Places {
    fn of(&mut self, work: &FeedWork, stop: u32) -> u32 {
        if let Some(place) = self.by_stop.get(&stop) {
            return *place;
        }
        let known = self
            .by_name
            .entry(folded(&work.stop(stop).name))
            .or_default();
        let here = work.place(stop);
        let near = known
            .iter()
            .find(|(_, place)| distance_m(*place, here) <= 600.0);
        let place = match near {
            Some((place, _)) => *place,
            None => {
                known.push((stop, here));
                stop
            }
        };
        self.by_stop.insert(stop, place);
        place
    }
}

impl EditedFeeds {
    /// Vehicles and vehicle kilometres of the changed routes, before and
    /// after.
    pub fn fleet(&self, options: &FleetOptions) -> Result<FleetReport> {
        let layover_s = options.layover_s.unwrap_or(DEFAULT_LAYOVER_S);
        let mut all = Vec::new();
        for (feed, work) in self.feeds.iter().enumerate() {
            let mut routes = work.touched_routes.clone();
            routes.extend(work.work_trips().map(|trip| trip.route));
            if options.all_routes {
                routes.extend(0..work.route_count());
            }
            let mut places = Places::default();
            let rides = routes
                .into_iter()
                .map(|route| rides_of(work, feed, route, &mut places));
            all.extend(rides);
        }
        let mut report = FleetReport {
            layover_s,
            ..FleetReport::default()
        };
        let layover_s = i64::from(layover_s);
        let mut dates = BTreeMap::new();
        for (feed, work) in self.feeds.iter().enumerate() {
            for (number, date) in work.index.dates.iter().enumerate() {
                let numbers = dates
                    .entry(*date)
                    .or_insert_with(|| vec![None; self.feeds.len()]);
                numbers[feed] = Some(number as u32);
            }
        }
        for (date, numbers) in &dates {
            let side = |after: bool| {
                let mut total = FleetFigures::default();
                let mut together = Vec::new();
                for route in &all {
                    let Some(date) = numbers[route.feed] else {
                        continue;
                    };
                    let rides = if after { &route.after } else { &route.before };
                    total = total.plus(figures(rides, date, layover_s));
                    together.extend(rides.iter().filter(|ride| ride.dates.contains(date)));
                }
                total.trips_at_peak = at_peak(together.into_iter());
                total
            };
            report.days.push(DayFleet {
                date: date.to_string(),
                before: side(false),
                after: side(true),
            });
        }
        let day = match &options.date {
            Some(date) => {
                let date = parse_date(date)?.to_string();
                let day = report.days.iter().find(|day| day.date == date);
                day.with_context(|| format!("the timetable has no date {date}"))?
            }
            None => {
                let most = |day: &&DayFleet| {
                    (
                        day.after.vehicle_count,
                        day.after.trip_count,
                        std::cmp::Reverse(day.date.clone()),
                    )
                };
                match report.days.iter().max_by_key(most) {
                    Some(day) => day,
                    None => return Ok(report),
                }
            }
        };
        (report.date, report.before, report.after) = (day.date.clone(), day.before, day.after);
        let numbers = &dates[&parse_date(&report.date)?];
        for route in &all {
            let Some(date) = numbers[route.feed] else {
                continue;
            };
            let work = &self.feeds[route.feed];
            let record = work.route(route.route);
            report.routes.push(RouteFleet {
                feed_id: work.feed_id().to_owned(),
                route_id: record.route_id.clone(),
                short_name: record.short_name.clone(),
                long_name: record.long_name.clone(),
                mode: record.mode,
                before: figures(&route.before, date, layover_s),
                after: figures(&route.after, date, layover_s),
            });
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_vehicle_turns_after_its_layover() {
        let ride = |from, to, start_min: i64| Ride {
            from,
            from_at: [6.0 + f64::from(from) / 10.0, 53.0],
            to,
            to_at: [6.0 + f64::from(to) / 10.0, 53.0],
            start_s: start_min * 60,
            end_s: (start_min + 25) * 60,
            km: 10.0,
            dates: Dates::new(vec![0]),
        };
        // Every 30 minutes both ways, 25 minutes of driving.
        let rides = (0..4)
            .flat_map(|n| [ride(1, 2, n * 30), ride(2, 1, n * 30)])
            .collect::<Vec<_>>();
        let with = |layover_s| figures(&rides, 0, layover_s);
        assert_eq!(with(300).vehicle_count, 2);
        assert_eq!(with(301).vehicle_count, 4);
        assert_eq!(with(300).empty_km, 0.0);
        assert_eq!(with(300).trips_at_peak, 2);
        assert_eq!(with(300).vehicle_km, 80.0);
        assert_eq!(figures(&rides, 1, 300).trip_count, 0);
        // One way only: the empty way back is 8.7 km at 24 km/h.
        let one_way = (0..4).map(|n| ride(1, 2, n * 30)).collect::<Vec<_>>();
        let one_way = figures(&one_way, 0, 300);
        assert_eq!(one_way.vehicle_count, 2);
        assert!((one_way.empty_km - 2.0 * 8.7).abs() < 0.1, "{one_way:?}");
    }
}
