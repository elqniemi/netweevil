//! What GTFS Realtime names a vehicle run by, and what links stops between
//! feeds. A bundle keeps it only when the import asked for it.

use std::collections::HashMap;
use std::hash::Hash;

use anyhow::{Context, Result};
use csv::StringRecord;
use serde::{Deserialize, Serialize};

use crate::feed::GtfsFeed;
use crate::model::TransitTrip;

/// "None" in the index fields of this module.
pub const DETAIL_NONE: u32 = u32::MAX;

/// Trip and stop details of a bundle. Runs are numbered by trip, then by
/// service date, then by frequency start, so the first run of a trip and the
/// sizes of its lists name every run.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TransitRunDetails {
    /// Per trip of the bundle.
    pub trips: Vec<TransitTripDetail>,
    /// Lists of service dates, as positions in the bundle's `service_dates`.
    pub date_sets: Vec<Vec<u32>>,
    /// Lists of `stop_sequence` values, one value for each call.
    pub sequences: Vec<Vec<u32>>,
    /// Starts of trips in `frequencies.txt`.
    pub starts: Vec<TransitFrequencyStarts>,
    /// Per stop of the bundle.
    pub stops: Vec<TransitStopDetail>,
    pub stations: Vec<TransitStation>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TransitTripDetail {
    pub first_run: u32,
    /// Index into `date_sets`.
    pub dates: u32,
    /// Index into `sequences`.
    pub sequence: u32,
    /// First stop of the trip.
    pub first_stop: u32,
    /// First departure in seconds of the service day.
    pub first_departure_s: u32,
    /// Index into `starts`, or [`DETAIL_NONE`].
    pub starts: u32,
    /// `direction_id`, or [`DETAIL_NONE`].
    pub direction: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct TransitFrequencyStarts {
    /// `(start in seconds of the service day, headway)` of each departure.
    pub departures: Vec<(u32, u32)>,
    /// True when the departures are a schedule (`exact_times=1`).
    pub exact: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TransitStopDetail {
    /// Index into `stations`, or [`DETAIL_NONE`].
    pub station: u32,
    /// `stop_ifopt`, or a `stop_id` in the form of an IFOPT id.
    pub shared_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TransitStation {
    pub stop_id: String,
    pub name: String,
    pub shared_id: Option<String>,
}

/// One value for each different item, numbered in order of first use.
pub(crate) struct Interner<T> {
    by_item: HashMap<T, u32>,
    pub(crate) items: Vec<T>,
}

impl<T> Default for Interner<T> {
    fn default() -> Self {
        Self {
            by_item: HashMap::new(),
            items: Vec::new(),
        }
    }
}

impl<T: Eq + Hash + Clone> Interner<T> {
    pub(crate) fn add<Q>(&mut self, item: &Q) -> u32
    where
        Q: Eq + Hash + ToOwned<Owned = T> + ?Sized,
        T: std::borrow::Borrow<Q>,
    {
        if let Some(known) = self.by_item.get(item) {
            return *known;
        }
        let id = self.items.len() as u32;
        self.items.push(item.to_owned());
        self.by_item.insert(item.to_owned(), id);
        id
    }
}

/// Collects the trip half while the connections are built.
#[derive(Default)]
pub(crate) struct RunDetailsBuilder {
    /// `direction_id` of each trip.
    directions: Vec<u32>,
    trips: Vec<TransitTripDetail>,
    date_sets: Interner<Vec<u32>>,
    sequences: Interner<Vec<u32>>,
    starts: Interner<TransitFrequencyStarts>,
}

impl RunDetailsBuilder {
    pub(crate) fn new(directions: Vec<u32>) -> Self {
        Self {
            directions,
            ..Self::default()
        }
    }

    /// Adds the next trip. `calls` has the `stop_sequence` of each call.
    pub(crate) fn push(
        &mut self,
        first_run: u32,
        dates: &[u32],
        calls: &[u32],
        first_stop: u32,
        first_departure_s: u32,
        starts: Option<TransitFrequencyStarts>,
    ) {
        let direction = self.directions.get(self.trips.len()).copied();
        self.trips.push(TransitTripDetail {
            first_run,
            dates: self.date_sets.add(dates),
            sequence: self.sequences.add(calls),
            first_stop,
            first_departure_s,
            starts: starts.map_or(DETAIL_NONE, |starts| self.starts.add(&starts)),
            direction: direction.unwrap_or(DETAIL_NONE),
        });
    }

    pub(crate) fn finish(self, feed: &mut GtfsFeed) -> Result<TransitRunDetails> {
        let (stops, stations) = parse_stop_details(feed)?;
        Ok(TransitRunDetails {
            trips: self.trips,
            date_sets: self.date_sets.items,
            sequences: self.sequences.items,
            starts: self.starts.items,
            stops,
            stations,
        })
    }
}

/// `direction_id` of each trip, or [`DETAIL_NONE`]. `trips` are the trips of
/// the bundle, in file order.
pub(crate) fn parse_directions(feed: &mut GtfsFeed, trips: &[TransitTrip]) -> Result<Vec<u32>> {
    let mut table = feed.required_table("trips.txt")?;
    let id = table.required_column("trip_id")?;
    let direction = table.column("direction_id");
    let mut directions = Vec::with_capacity(trips.len());
    let mut record = StringRecord::new();
    while directions.len() < trips.len() && table.next(&mut record)? {
        if record.get(id).unwrap_or_default() != trips[directions.len()].trip_id {
            continue;
        }
        directions.push(
            direction
                .and_then(|column| record.get(column)?.trim().parse().ok())
                .unwrap_or(DETAIL_NONE),
        );
    }
    Ok(directions)
}

/// Whether an id is in the form of an IFOPT id, as `de:08111:6118:1:1`, which
/// is the same in every feed.
fn is_shared_id(id: &str) -> bool {
    let mut parts = id.split(':');
    let country = parts.next().unwrap_or_default();
    let area = parts.next().unwrap_or_default();
    country.len() == 2
        && country.bytes().all(|byte| byte.is_ascii_alphabetic())
        && !area.is_empty()
        && parts.next().is_some_and(|part| !part.is_empty())
}

/// The stops in the order of the bundle, and the stations they name.
fn parse_stop_details(
    feed: &mut GtfsFeed,
) -> Result<(Vec<TransitStopDetail>, Vec<TransitStation>)> {
    let mut table = feed.required_table("stops.txt")?;
    let id = table.required_column("stop_id")?;
    let name = table.column("stop_name");
    let location_type = table.column("location_type");
    let parent = table.column("parent_station");
    let shared = table.column("stop_ifopt");
    let mut stations = Vec::<TransitStation>::new();
    let mut stops = Vec::<(Option<String>, Option<String>)>::new();
    let mut record = StringRecord::new();
    while table.next(&mut record)? {
        let text = |column: Option<usize>| {
            column
                .and_then(|column| record.get(column))
                .map(str::trim)
                .filter(|value| !value.is_empty())
        };
        let stop_id = record.get(id).unwrap_or_default();
        if stop_id.is_empty() {
            continue;
        }
        let shared_id = text(shared)
            .or_else(|| Some(stop_id).filter(|id| is_shared_id(id)))
            .map(str::to_string);
        match text(location_type).unwrap_or("0") {
            "0" => stops.push((text(parent).map(str::to_string), shared_id)),
            "1" => stations.push(TransitStation {
                stop_id: stop_id.to_string(),
                name: text(name).unwrap_or(stop_id).to_string(),
                shared_id,
            }),
            _ => {}
        }
    }
    let by_id = stations
        .iter()
        .enumerate()
        .map(|(index, station)| (station.stop_id.as_str(), index as u32))
        .collect::<HashMap<_, _>>();
    let stops = stops
        .into_iter()
        .map(|(parent, shared_id)| TransitStopDetail {
            station: parent
                .and_then(|parent| by_id.get(parent.as_str()).copied())
                .unwrap_or(DETAIL_NONE),
            shared_id,
        })
        .collect();
    drop(by_id);
    Ok((stops, stations))
}

fn options() -> impl bincode::Options {
    // Small numbers take one byte.
    bincode::DefaultOptions::new()
}

pub(crate) fn encode(details: &TransitRunDetails) -> Result<Vec<u8>> {
    use bincode::Options;
    Ok(options().serialize(details)?)
}

/// Reads the section and checks every index in it.
pub(crate) fn decode(bytes: &[u8], stops: usize, trips: usize) -> Result<TransitRunDetails> {
    use bincode::Options;
    let details: TransitRunDetails = options()
        .deserialize(bytes)
        .context("decoding the run details")?;
    let valid = details.trips.len() == trips
        && details.stops.len() == stops
        && details.trips.iter().all(|trip| {
            let calls = details.sequences.get(trip.sequence as usize);
            details.date_sets.get(trip.dates as usize).is_some()
                && calls.is_some_and(|calls| calls.is_empty() || (trip.first_stop as usize) < stops)
                && (trip.starts == DETAIL_NONE
                    || details.starts.get(trip.starts as usize).is_some())
        })
        && details.stops.iter().all(|stop| {
            stop.station == DETAIL_NONE || details.stations.get(stop.station as usize).is_some()
        });
    anyhow::ensure!(valid, "the run details do not fit the bundle");
    Ok(details)
}

#[cfg(test)]
mod tests {
    use super::is_shared_id;

    #[test]
    fn only_ifopt_like_stop_ids_are_shared() {
        assert!(is_shared_id("de:08111:6118:1:1"));
        assert!(is_shared_id("NL:CHB:Quay"));
        assert!(!is_shared_id("stoparea:18059"));
        assert!(!is_shared_id("1234"));
        assert!(!is_shared_id("ab:"));
    }
}
