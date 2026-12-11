//! What edits need to know about a prepared feed: the trips of each route, the
//! runs of each trip by date, and stops by their ids and places.
//!
//! It is made once for each loaded feed. After that an edit costs what its own
//! trips cost.

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result};
use netweevil_transit::internals::{Csr, haversine_m, parse_iso_date, service_time_basis};
use netweevil_transit::{DETAIL_NONE, PreparedTransitRouter, TransitBundle};
use netweevil_transit_network::overlay::calls_from;
use time::Date;

use crate::days::{Dates, Days};

/// Stops with one name this close together are one place.
const SAME_NAME_M: f64 = 400.0;

pub(crate) const NONE: u32 = u32::MAX;

/// One call of a trip, in seconds of the service day.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Call {
    pub(crate) stop: u32,
    pub(crate) arrival_s: i64,
    pub(crate) departure_s: i64,
    pub(crate) pickup: bool,
    pub(crate) drop_off: bool,
}

/// One departure of a base trip: the trip itself, or one start of a trip in
/// `frequencies.txt`.
#[derive(Debug, Clone)]
pub(crate) struct BaseSlot {
    /// Position among the departures of the trip.
    pub(crate) slot: u32,
    /// First departure in seconds of the service day.
    pub(crate) start_s: u32,
    /// `(date, run)`, by date.
    pub(crate) runs: Vec<(u32, u32)>,
}

/// Runs of a feed that was imported without run details.
struct DerivedRuns {
    /// Per trip, `(date, start in seconds of the day, run, first connection)`.
    by_trip: Csr<(u32, u32, u32, u32)>,
}

/// A prepared feed with what edits need to know about it.
#[derive(Clone)]
pub(crate) struct FeedIndex {
    pub(crate) router: Arc<PreparedTransitRouter>,
    pub(crate) data: Arc<IndexData>,
}

impl std::ops::Deref for FeedIndex {
    type Target = IndexData;

    fn deref(&self) -> &IndexData {
        &self.data
    }
}

/// The part of a [`FeedIndex`] that does not hold the feed in memory.
pub(crate) struct IndexData {
    pub(crate) dates: Vec<Date>,
    pub(crate) day_offsets_s: Vec<u32>,
    trips_of_route: Csr<u32>,
    routes_by_id: HashMap<String, u32>,
    stops_by_id: HashMap<String, u32>,
    trips_by_id: OnceLock<HashMap<String, u32>>,
    stops_by_name: OnceLock<HashMap<String, Vec<u32>>>,
    stops_of_station: OnceLock<HashMap<String, Vec<u32>>>,
    derived: Option<DerivedRuns>,
    fingerprint: OnceLock<String>,
}

pub(crate) fn folded(name: &str) -> String {
    name.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

impl FeedIndex {
    pub(crate) fn new(router: &Arc<PreparedTransitRouter>) -> Result<Self> {
        let bundle = router.bundle();
        let dates = bundle
            .service_dates
            .iter()
            .map(|date| parse_iso_date(date))
            .collect::<Result<Vec<_>>>()?;
        let (_, day_offsets_s) = service_time_basis(&bundle.agency_timezone, &dates)
            .with_context(|| format!("feed '{}'", bundle.feed_id))?;
        let trips = bundle.trips.iter().zip(0_u32..);
        let trips_of_route = Csr::group(
            bundle.routes.len(),
            trips.map(|(trip, index)| (trip.route_index, index)),
        );
        let derived = bundle
            .details
            .is_none()
            .then(|| derive_runs(router, &day_offsets_s));
        let by_id = |ids: Vec<&String>| ids.into_iter().cloned().zip(0..).collect();
        let data = IndexData {
            dates,
            day_offsets_s,
            trips_of_route,
            routes_by_id: by_id(bundle.routes.iter().map(|route| &route.route_id).collect()),
            stops_by_id: by_id(bundle.stops.iter().map(|stop| &stop.stop_id).collect()),
            trips_by_id: OnceLock::new(),
            stops_by_name: OnceLock::new(),
            stops_of_station: OnceLock::new(),
            derived,
            fingerprint: OnceLock::new(),
        };
        Ok(Self {
            router: Arc::clone(router),
            data: Arc::new(data),
        })
    }

    pub(crate) fn bundle(&self) -> &TransitBundle {
        self.router.bundle()
    }

    /// The feed has no run details, so that a trip after midnight counts as a
    /// trip of the next day.
    pub(crate) fn dates_are_derived(&self) -> bool {
        self.derived.is_some()
    }

    pub(crate) fn trips_of(&self, route: u32) -> &[u32] {
        self.trips_of_route.get(route as usize).unwrap_or_default()
    }

    pub(crate) fn route(&self, route_id: &str) -> Option<u32> {
        self.routes_by_id.get(route_id).copied()
    }

    pub(crate) fn stop(&self, stop_id: &str) -> Option<u32> {
        self.stops_by_id.get(stop_id).copied()
    }

    pub(crate) fn trip(&self, trip_id: &str) -> Option<u32> {
        let by_id = self.trips_by_id.get_or_init(|| {
            let trips = self.bundle().trips.iter().zip(0..);
            trips
                .map(|(trip, index)| (trip.trip_id.clone(), index))
                .collect()
        });
        by_id.get(trip_id).copied()
    }

    /// Position of a date in the service window.
    pub(crate) fn date(&self, date: Date) -> Option<u32> {
        self.dates
            .binary_search(&date)
            .ok()
            .map(|index| index as u32)
    }

    pub(crate) fn dates_where(&self, keep: impl Fn(Date) -> bool) -> Dates {
        let dates = self.dates.iter().zip(0..);
        Dates::new(
            dates
                .filter(|(date, _)| keep(**date))
                .map(|(_, i)| i)
                .collect(),
        )
    }

    pub(crate) fn dates_on(&self, days: Days) -> Dates {
        self.dates_where(|date| days.contains(date))
    }

    pub(crate) fn direction(&self, trip: u32) -> Option<u32> {
        let details = self.bundle().details.as_deref()?;
        let direction = details.trips.get(trip as usize)?.direction;
        (direction != DETAIL_NONE).then_some(direction)
    }

    /// The departures of a trip, with the run of each date.
    pub(crate) fn slots(&self, trip: u32) -> Vec<BaseSlot> {
        if let Some(derived) = &self.derived {
            let mut slots = Vec::<BaseSlot>::new();
            for &(date, start_s, run, _) in derived.by_trip.get(trip as usize).unwrap_or_default() {
                let known = slots.iter_mut().find(|slot| slot.start_s == start_s);
                match known {
                    Some(slot) => slot.runs.push((date, run)),
                    None => slots.push(BaseSlot {
                        slot: slots.len() as u32,
                        start_s,
                        runs: vec![(date, run)],
                    }),
                }
            }
            return slots;
        }
        let Some(details) = self.bundle().details.as_deref() else {
            return Vec::new();
        };
        let detail = &details.trips[trip as usize];
        if details.sequences[detail.sequence as usize].is_empty() {
            return Vec::new();
        }
        let dates = &details.date_sets[detail.dates as usize];
        let starts = details.starts.get(detail.starts as usize);
        let per_date = starts.map_or(1, |starts| starts.departures.len() as u32);
        (0..per_date)
            .map(|slot| BaseSlot {
                slot,
                start_s: starts.map_or(detail.first_departure_s, |starts| {
                    starts.departures[slot as usize].0
                }),
                runs: dates
                    .iter()
                    .enumerate()
                    .map(|(position, &date)| {
                        (date, detail.first_run + position as u32 * per_date + slot)
                    })
                    .collect(),
            })
            .collect()
    }

    /// The calls of one departure of a trip.
    pub(crate) fn calls(&self, trip: u32, slot: &BaseSlot) -> Vec<Call> {
        let Some(&(date, run)) = slot.runs.first() else {
            return Vec::new();
        };
        let day_s = i64::from(self.day_offsets_s[date as usize]);
        calls_from(
            &self.router,
            self.first_connection(trip, run, date, slot.start_s),
        )
        .into_iter()
        .map(|call| Call {
            stop: call.stop,
            arrival_s: i64::from(call.arrival_s) - day_s,
            departure_s: i64::from(call.departure_s) - day_s,
            pickup: call.pickup_allowed,
            drop_off: call.drop_off_allowed,
        })
        .collect()
    }

    fn first_connection(&self, trip: u32, run: u32, date: u32, start_s: u32) -> u32 {
        if let Some(derived) = &self.derived {
            let runs = derived.by_trip.get(trip as usize).unwrap_or_default();
            return runs
                .iter()
                .find(|known| known.2 == run)
                .map_or(NONE, |known| known.3);
        }
        let bundle = self.bundle();
        let Some(details) = bundle.details.as_deref() else {
            return NONE;
        };
        let first_stop = details.trips[trip as usize].first_stop;
        let departure_s = self.day_offsets_s[date as usize].saturating_add(start_s);
        let departures = self.router.departure_index();
        let row = departures
            .by_stop
            .get(first_stop as usize)
            .unwrap_or_default();
        let time = |index: &u32| bundle.connections[*index as usize].departure_s;
        let start = row.partition_point(|index| time(index) < departure_s);
        row[start..]
            .iter()
            .copied()
            .take_while(|index| time(index) == departure_s)
            .find(|index| bundle.connections[*index as usize].run_index == run)
            .unwrap_or(NONE)
    }

    /// The trips with a departure from one of the stops.
    pub(crate) fn trips_from(&self, stops: impl IntoIterator<Item = u32>) -> BTreeSet<u32> {
        let connections = &self.bundle().connections;
        let departures = self.router.departure_index();
        stops
            .into_iter()
            .flat_map(|stop| departures.by_stop.get(stop as usize).unwrap_or_default())
            .map(|index| connections[*index as usize].trip_index)
            .collect()
    }

    /// The stops that a stop id names: the stop, or the stops of a station.
    pub(crate) fn named(&self, stop_id: &str) -> Vec<u32> {
        match self.stop(stop_id) {
            Some(stop) => vec![stop],
            None => self.station_stops(stop_id).to_vec(),
        }
    }

    /// The stop of a station with the most departures, for a line that names
    /// the station.
    pub(crate) fn busiest_of(&self, station_id: &str) -> Option<u32> {
        let departures = &self.router.departure_index().by_stop;
        let count = |stop: &u32| departures.get(*stop as usize).map_or(0, <[u32]>::len);
        let stops = self.station_stops(station_id).iter().copied();
        stops.max_by_key(|stop| (count(stop), std::cmp::Reverse(*stop)))
    }

    fn station_stops(&self, station_id: &str) -> &[u32] {
        let stations = self.stops_of_station.get_or_init(|| {
            let mut stations = HashMap::<String, Vec<u32>>::new();
            let Some(details) = self.bundle().details.as_deref() else {
                return stations;
            };
            for (stop, index) in details.stops.iter().zip(0..) {
                if let Some(station) = details.stations.get(stop.station as usize) {
                    let stops = stations.entry(station.stop_id.clone()).or_default();
                    stops.push(index);
                }
            }
            stations
        });
        stations.get(station_id).map_or(&[], Vec::as_slice)
    }

    /// The stops of the place of `stop`: those of its station, and those with
    /// its name that are near. The two directions of a line often have
    /// different stops at one place.
    pub(crate) fn same_place(&self, stop: u32) -> Vec<u32> {
        let bundle = self.bundle();
        let record = &bundle.stops[stop as usize];
        let mut stops = self.stops_like(&record.name, record.lon, record.lat);
        if let Some(details) = bundle.details.as_deref()
            && let Some(own) = details.stops.get(stop as usize)
            && let Some(station) = details.stations.get(own.station as usize)
        {
            stops.extend(self.station_stops(&station.stop_id));
        }
        stops.push(stop);
        stops.sort_unstable();
        stops.dedup();
        stops
    }

    /// Stops with this name near a place.
    pub(crate) fn stops_like(&self, name: &str, lon: f64, lat: f64) -> Vec<u32> {
        let by_name = self.stops_by_name.get_or_init(|| {
            let mut names = HashMap::<String, Vec<u32>>::new();
            for (stop, index) in self.bundle().stops.iter().zip(0..) {
                names.entry(folded(&stop.name)).or_default().push(index);
            }
            names
        });
        let name = folded(name);
        if name.is_empty() {
            return Vec::new();
        }
        let stops = by_name.get(&name).map_or(&[][..], Vec::as_slice);
        let near = |stop: &&u32| {
            let other = &self.bundle().stops[**stop as usize];
            haversine_m(lon, lat, other.lon, other.lat) <= SAME_NAME_M
        };
        stops.iter().filter(near).copied().collect()
    }

    /// Tells one import of the feed from another one.
    pub(crate) fn fingerprint(&self) -> &str {
        self.fingerprint.get_or_init(|| fingerprint(self.bundle()))
    }

    pub(crate) fn agency_of(&self, route: u32) -> Option<&str> {
        let fares = self.bundle().fares.as_ref()?;
        let agency = *fares.route_agency.get(route as usize)?;
        fares.agencies.get(agency as usize).map(String::as_str)
    }
}

/// Tells one import of a feed from another one, by its dates, its ids and its
/// number of connections.
pub fn fingerprint(bundle: &TransitBundle) -> String {
    let date = |date: Option<&String>| date.map_or("?", String::as_str).to_owned();
    // FNV-1a: the value is stored, so it must not change with the compiler.
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    let mut add = |bytes: &[u8]| {
        for byte in bytes.iter().chain(&[0]) {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(0x0100_0000_01b3);
        }
    };
    for stop in &bundle.stops {
        add(stop.stop_id.as_bytes());
    }
    for route in &bundle.routes {
        add(route.route_id.as_bytes());
    }
    for trip in &bundle.trips {
        add(trip.trip_id.as_bytes());
    }
    add(&(bundle.connections.len() as u64).to_le_bytes());
    format!(
        "{}..{}/{hash:016x}",
        date(bundle.service_dates.first()),
        date(bundle.service_dates.last()),
    )
}

/// Finds the runs of each trip in the timetable itself. A bundle without run
/// details does not say to which service date a run belongs, so each run
/// counts for the date on which it starts.
fn derive_runs(router: &PreparedTransitRouter, day_offsets_s: &[u32]) -> DerivedRuns {
    let bundle = router.bundle();
    let mut seen = vec![false; router.timetable_shape().run_count];
    let mut runs = Vec::new();
    let mut order = (0..bundle.connections.len() as u32).collect::<Vec<_>>();
    if !router.timetable_shape().connections_sorted {
        order.sort_by_key(|index| bundle.connections[*index as usize].departure_s);
    }
    let next = &router.departure_index().next_connection;
    let mut has_previous = vec![false; bundle.connections.len()];
    for &later in next.iter().filter(|later| **later != NONE) {
        has_previous[later as usize] = true;
    }
    for index in order {
        let connection = &bundle.connections[index as usize];
        let run = connection.run_index;
        if has_previous[index as usize] || std::mem::replace(&mut seen[run as usize], true) {
            continue;
        }
        let date = day_offsets_s
            .partition_point(|start| *start <= connection.departure_s)
            .saturating_sub(1);
        let start_s = connection.departure_s.saturating_sub(day_offsets_s[date]);
        runs.push((connection.trip_index, (date as u32, start_s, run, index)));
    }
    DerivedRuns {
        by_trip: Csr::group(bundle.trips.len(), runs.iter().copied()),
    }
}
