//! Walks between the stops of different feeds.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, ensure};
use netweevil_transit::internals::{
    Csr, StopCandidate, StopSpatialIndex, build_packed_transfer_table_where, haversine_m,
    index_transit_transfers,
};
use netweevil_transit::{
    DETAIL_NONE, PackedTransitTransferTable, PreparedTransitRouter, StreetTimeEstimator,
    TransitBundle, TransitLinkReason, TransitStreetPath, TransitTransferBuildOptions,
};
use serde::{Deserialize, Serialize};

use crate::numbers::Numbering;

pub const LINK_CORRECTIONS_SCHEMA_VERSION: u32 = 1;

/// Stops with one shared identifier can be the two ends of a large station.
const SAME_ID_MAX_M: f64 = 1_000.0;
/// Equal names farther apart than this are different places.
const SAME_NAME_MAX_M: f64 = 250.0;
/// Stops this close together are one place for the search for duplicates.
pub(crate) const SAME_PLACE_M: f64 = 100.0;
/// `network_transfer` of a link of the correction file.
const CORRECTED: u32 = u32::MAX - 1;
/// Between the feed id and the stop id in the tables between two feeds.
const FEED_SEPARATOR: char = '\u{1f}';

/// Links between feeds that a person wrote down.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkCorrections {
    pub schema_version: u32,
    pub links: Vec<LinkCorrection>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkCorrection {
    pub from: LinkStop,
    pub to: LinkStop,
    /// Walking time. Without it the link has the time of its distance.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub time_s: Option<u32>,
    /// Distance to compare with `max_transfer_distance_m`, instead of the
    /// straight line between the stops.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub distance_m: Option<f64>,
    /// No transfer between the two stops.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub forbidden: bool,
    /// The same holds from `to` to `from`.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub both_ways: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkStop {
    pub feed_id: String,
    pub stop_id: String,
}

impl Default for LinkCorrections {
    fn default() -> Self {
        Self {
            schema_version: LINK_CORRECTIONS_SCHEMA_VERSION,
            links: Vec::new(),
        }
    }
}

impl LinkCorrections {
    pub fn load(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref();
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("reading link corrections {}", path.display()))?;
        Self::parse(&raw).with_context(|| format!("in link corrections {}", path.display()))
    }

    pub fn parse(raw: &str) -> Result<Self> {
        let corrections: Self = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
        corrections.validate()?;
        Ok(corrections)
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.schema_version == LINK_CORRECTIONS_SCHEMA_VERSION,
            "unsupported schema_version {}; expected {LINK_CORRECTIONS_SCHEMA_VERSION}",
            self.schema_version
        );
        for link in &self.links {
            ensure!(
                link.from.feed_id != link.to.feed_id,
                "a link joins stops of two feeds, but '{}' and '{}' are both of feed '{}'",
                link.from.stop_id,
                link.to.stop_id,
                link.from.feed_id
            );
            ensure!(
                !link.forbidden || link.time_s.is_none() && link.distance_m.is_none(),
                "the forbidden link from '{}' to '{}' has a time or a distance",
                link.from.stop_id,
                link.to.stop_id
            );
            ensure!(
                link.distance_m.is_none_or(|m| m.is_finite() && m >= 0.0),
                "the link from '{}' to '{}' has an invalid distance_m",
                link.from.stop_id,
                link.to.stop_id
            );
        }
        Ok(())
    }
}

/// Lower case letters and digits only.
pub(crate) fn folded(name: &str) -> String {
    name.chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

struct Identity<'a> {
    shared_id: Option<&'a str>,
    station_id: Option<&'a str>,
    station_shared_id: Option<&'a str>,
}

/// An IFOPT id such as `de:08111:6115:1:2`: country, area, stop place, and
/// parts of it.
fn is_ifopt(id: &str) -> bool {
    let mut parts = id.split(':');
    parts.next().is_some_and(|country| {
        country.len() == 2 && country.bytes().all(|b| b.is_ascii_alphabetic())
    }) && parts.clone().count() >= 2
        && parts.all(|part| !part.is_empty())
}

/// The stop place of an IFOPT id.
fn stop_place(id: &str) -> Option<&str> {
    if !is_ifopt(id) {
        return None;
    }
    Some(
        id.match_indices(':')
            .nth(2)
            .map_or(id, |(end, _)| &id[..end]),
    )
}

fn identity(bundle: &TransitBundle, stop: u32) -> Identity<'_> {
    let record = &bundle.stops[stop as usize];
    let detail = bundle
        .details
        .as_deref()
        .and_then(|details| Some((details, details.stops.get(stop as usize)?)));
    let station = detail.and_then(|(details, stop)| {
        (stop.station != DETAIL_NONE)
            .then(|| details.stations.get(stop.station as usize))
            .flatten()
    });
    Identity {
        shared_id: detail
            .and_then(|(_, stop)| stop.shared_id.as_deref())
            .or_else(|| is_ifopt(&record.stop_id).then_some(record.stop_id.as_str())),
        station_id: station.map(|station| station.stop_id.as_str()),
        station_shared_id: station.and_then(|station| station.shared_id.as_deref()),
    }
}

/// Why two stops of different feeds are linked. The first reason that holds.
pub(crate) fn link_reason(
    (a, stop_a): (&TransitBundle, u32),
    (b, stop_b): (&TransitBundle, u32),
) -> TransitLinkReason {
    let (from, to) = (&a.stops[stop_a as usize], &b.stops[stop_b as usize]);
    let distance_m = haversine_m(from.lon, from.lat, to.lon, to.lat);
    let equal = |left: Option<&str>, right: Option<&str>| left.is_some() && left == right;
    if distance_m <= SAME_ID_MAX_M {
        let (left, right) = (identity(a, stop_a), identity(b, stop_b));
        if equal(left.shared_id, right.shared_id) {
            return TransitLinkReason::SameId;
        }
        let place = |identity: &Identity<'_>| {
            identity
                .station_shared_id
                .or(identity.shared_id)
                .and_then(|id| stop_place(id).map(str::to_owned))
        };
        if equal(left.station_id, right.station_id)
            || equal(place(&left).as_deref(), place(&right).as_deref())
        {
            return TransitLinkReason::SameStation;
        }
    }
    if distance_m <= SAME_NAME_MAX_M {
        let name = folded(&from.name);
        if !name.is_empty() && name == folded(&to.name) {
            return TransitLinkReason::SameName;
        }
    }
    TransitLinkReason::Nearby
}

/// Whether a vehicle that stops at both places can be the same one.
pub(crate) fn same_place(a: (&TransitBundle, u32), b: (&TransitBundle, u32)) -> bool {
    let (from, to) = (&a.0.stops[a.1 as usize], &b.0.stops[b.1 as usize]);
    haversine_m(from.lon, from.lat, to.lon, to.lat) <= SAME_PLACE_M
        || link_reason(a, b) < TransitLinkReason::Nearby
}

/// Straight-line pairs of stops of two feeds: `(stop of a, stop of b, m)`.
pub(crate) struct PairLinks(Vec<(u32, u32, f64)>);

impl PairLinks {
    pub(crate) fn build(
        a: &PreparedTransitRouter,
        b: &PreparedTransitRouter,
        max_distance_m: f64,
    ) -> Self {
        use rayon::prelude::*;

        // The larger feed has the index.
        let swap = a.bundle().stops.len() > b.bundle().stops.len();
        let (small, large) = if swap { (b, a) } else { (a, b) };
        let index = large.stop_spatial_index();
        let mut pairs = small
            .bundle()
            .stops
            .par_iter()
            .enumerate()
            .flat_map_iter(|(stop, record)| {
                index
                    .nearby_stops(large.bundle(), record.lon, record.lat, max_distance_m)
                    .into_iter()
                    .map(move |near| {
                        let (left, right) = if swap {
                            (near.stop_index, stop as u32)
                        } else {
                            (stop as u32, near.stop_index)
                        };
                        (left, right, near.distance_m)
                    })
            })
            .collect::<Vec<_>>();
        pairs.sort_unstable_by_key(|pair| (pair.0, pair.1));
        Self(pairs)
    }

    pub(crate) fn len(&self) -> usize {
        self.0.len()
    }
}

/// A table of routed walks between the stops of two feeds, both ways.
pub struct PairTable {
    feeds: [String; 2],
    table: PackedTransitTransferTable,
}

fn qualified(feed_id: &str, stop_id: &str) -> String {
    format!("{feed_id}{FEED_SEPARATOR}{stop_id}")
}

/// The stops of `a`, then those of `b`, under the ids of a link table.
fn stops_by_qualified_id(a: &TransitBundle, b: &TransitBundle) -> HashMap<String, u32> {
    [a, b]
        .into_iter()
        .flat_map(|bundle| {
            bundle
                .stops
                .iter()
                .map(|stop| qualified(&bundle.feed_id, &stop.stop_id))
        })
        .zip(0..)
        .collect()
}

/// A bundle with the stops of both feeds that have a stop of the other feed
/// within `max_distance_m`, and nothing else. Also the number of stops of `a`.
fn joined_stops(
    a: &TransitBundle,
    b: &TransitBundle,
    max_distance_m: f64,
) -> (TransitBundle, usize) {
    let near = |bundle: &TransitBundle, other: &TransitBundle| {
        let index = StopSpatialIndex::new(&other.stops);
        bundle
            .stops
            .iter()
            .filter(|stop| {
                let found = index.nearby_stops(other, stop.lon, stop.lat, max_distance_m);
                !found.is_empty()
            })
            .map(|stop| {
                let mut stop = stop.clone();
                stop.stop_id = qualified(&bundle.feed_id, &stop.stop_id);
                stop
            })
            .collect::<Vec<_>>()
    };
    let mut stops = near(a, b);
    let first = stops.len();
    stops.extend(near(b, a));
    let bundle = TransitBundle {
        schema_version: a.schema_version,
        feed_id: qualified(&a.feed_id, &b.feed_id),
        source_label: String::new(),
        service_dates: Vec::new(),
        agency_timezone: a.agency_timezone.clone(),
        time_origin_unix_s: 0,
        stops,
        routes: Vec::new(),
        trips: Vec::new(),
        shapes: Vec::new(),
        connections: Vec::new(),
        transfer_rules: Vec::new(),
        import_diagnostics: Vec::new(),
        fares: None,
        details: None,
    };
    (bundle, first)
}

impl PairTable {
    /// Routes the walks between two feeds with the router, limits and minimum
    /// times of the tables inside a feed. `estimator` gets the stops that are
    /// close to the other feed, under the ids that it is asked for later.
    pub fn build<E: StreetTimeEstimator>(
        a: &TransitBundle,
        b: &TransitBundle,
        options: &TransitTransferBuildOptions,
        estimator: impl FnOnce(&TransitBundle) -> Result<E>,
    ) -> Result<Self> {
        ensure!(a.feed_id != b.feed_id, "a link table joins two feeds");
        let (a, b) = if a.feed_id < b.feed_id {
            (a, b)
        } else {
            (b, a)
        };
        let (stops, first) = joined_stops(a, b, options.max_transfer_distance_m);
        let table =
            build_packed_transfer_table_where(&stops, options, &estimator(&stops)?, |from, to| {
                (from < first) != (to < first)
            })?;
        Ok(Self {
            feeds: [a.feed_id.clone(), b.feed_id.clone()],
            table,
        })
    }

    /// Takes a table written with `write_packed_transit_transfer_table`.
    pub fn from_table(table: PackedTransitTransferTable) -> Result<Self> {
        let (a, b) = table
            .feed_id
            .split_once(FEED_SEPARATOR)
            .context("the table is not a table between two feeds")?;
        Ok(Self {
            feeds: [a.to_owned(), b.to_owned()],
            table,
        })
    }

    pub fn table(&self) -> &PackedTransitTransferTable {
        &self.table
    }

    /// The two feeds, in order of their ids.
    pub fn feed_ids(&self) -> [&str; 2] {
        [&self.feeds[0], &self.feeds[1]]
    }
}

/// The links of one network for one radius or transfer profile: all walks
/// between the base stops of different feeds.
pub(crate) struct LinkRows {
    forward: Csr<StopCandidate>,
    /// The same walks by the stop they end at.
    reverse: OnceLock<Csr<StopCandidate>>,
    corrected: HashSet<(u32, u32)>,
    /// Routed tables with the number of their first walk.
    tables: Vec<(u32, Arc<PairTable>)>,
}

/// What the links of one pair of feeds come from.
pub(crate) enum PairSource {
    Straight(Arc<PairLinks>),
    Routed(Arc<PairTable>),
}

fn nearest_first(rows: &mut Csr<StopCandidate>) {
    rows.for_each_row_mut(|row| {
        row.sort_by(|left, right| {
            left.distance_m
                .total_cmp(&right.distance_m)
                .then_with(|| left.stop_index.cmp(&right.stop_index))
        });
    });
}

impl LinkRows {
    /// `pairs` has `(feed, feed, links)` with the lower feed first. Returns
    /// the rows and what is wrong with the corrections.
    pub(crate) fn build(
        bundles: &[&TransitBundle],
        stops: &Numbering,
        pairs: &[(usize, usize, PairSource)],
        corrections: &LinkCorrections,
    ) -> Result<(Self, Vec<String>)> {
        let mut walks = Vec::<(u32, StopCandidate)>::new();
        let mut tables = Vec::new();
        let mut first_walk = 0_u32;
        for (a, b, source) in pairs {
            match source {
                PairSource::Straight(links) => {
                    walks.reserve(links.len() * 2);
                    for &(stop_a, stop_b, distance_m) in &links.0 {
                        let (from, to) = (stops.global(*a, stop_a), stops.global(*b, stop_b));
                        walks.push((from, StopCandidate::straight_line(to, distance_m)));
                        walks.push((to, StopCandidate::straight_line(from, distance_m)));
                    }
                }
                PairSource::Routed(pair) => {
                    let first_of_b = bundles[*a].stops.len() as u32;
                    let ids = stops_by_qualified_id(bundles[*a], bundles[*b]);
                    let global = |stop: u32| match stop.checked_sub(first_of_b) {
                        None => stops.global(*a, stop),
                        Some(stop) => stops.global(*b, stop),
                    };
                    let rows = index_transit_transfers(
                        &qualified(&bundles[*a].feed_id, &bundles[*b].feed_id),
                        ids.len(),
                        |stop_id| ids.get(stop_id).copied(),
                        &pair.table,
                    )?;
                    for (from, _, walk) in rows.entries() {
                        let Some(transfer) = walk.network_transfer() else {
                            continue;
                        };
                        walks.push((
                            global(from),
                            StopCandidate::network(
                                global(walk.stop_index),
                                walk.distance_m,
                                first_walk + transfer,
                                walk.walk_s(1.0),
                            ),
                        ));
                    }
                    tables.push((first_walk, Arc::clone(pair)));
                    first_walk = u32::try_from(pair.table.len())
                        .ok()
                        .and_then(|walks| first_walk.checked_add(walks))
                        .filter(|end| *end < CORRECTED)
                        .context("the link tables have too many walks")?;
                }
            }
        }
        let (corrected, problems) = correct(bundles, stops, corrections, &mut walks);
        let mut forward = Csr::group(stops.base_len() as usize, walks.iter().copied());
        nearest_first(&mut forward);
        Ok((
            Self {
                forward,
                reverse: OnceLock::new(),
                corrected,
                tables,
            },
            problems,
        ))
    }

    /// Walks from a stop, nearest first. Empty for added stops.
    #[inline]
    pub(crate) fn leaving(&self, stop: u32) -> &[StopCandidate] {
        self.forward.get(stop as usize).unwrap_or_default()
    }

    /// Walks to a stop, nearest first; `stop_index` is where each starts.
    #[inline]
    pub(crate) fn reaching(&self, stop: u32) -> &[StopCandidate] {
        self.reverse
            .get_or_init(|| {
                let mut reverse = Csr::group(
                    self.forward.len(),
                    self.forward.entries().map(|(from, _, walk)| {
                        let mut start = *walk;
                        start.stop_index = from;
                        (walk.stop_index, start)
                    }),
                );
                nearest_first(&mut reverse);
                reverse
            })
            .get(stop as usize)
            .unwrap_or_default()
    }

    pub(crate) fn is_corrected(&self, from: u32, to: u32) -> bool {
        self.corrected.contains(&(from, to))
    }

    pub(crate) fn path(&self, transfer: u32) -> Result<Option<TransitStreetPath>> {
        if transfer == CORRECTED {
            return Ok(None);
        }
        let table = self.tables.partition_point(|(first, _)| *first <= transfer) - 1;
        let (first, pair) = &self.tables[table];
        pair.table.path(transfer - first).map(Some)
    }

    pub(crate) fn len(&self) -> usize {
        self.forward.entries().count()
    }

    pub(crate) fn bytes(&self) -> usize {
        self.forward.bytes() + self.reverse.get().map_or(0, Csr::bytes)
    }
}

/// Applies the correction file to `walks`.
fn correct(
    bundles: &[&TransitBundle],
    stops: &Numbering,
    corrections: &LinkCorrections,
    walks: &mut Vec<(u32, StopCandidate)>,
) -> (HashSet<(u32, u32)>, Vec<String>) {
    let mut corrected = HashSet::new();
    let mut problems = Vec::new();
    let named = corrections
        .links
        .iter()
        .flat_map(|link| [&link.from, &link.to])
        .collect::<HashSet<_>>();
    let mut known = HashMap::<&LinkStop, (usize, u32)>::new();
    for (feed, bundle) in bundles.iter().enumerate() {
        let mut wanted = named
            .iter()
            .filter(|stop| stop.feed_id == bundle.feed_id)
            .map(|stop| (stop.stop_id.as_str(), *stop))
            .collect::<HashMap<_, _>>();
        if wanted.is_empty() {
            continue;
        }
        for (index, record) in bundle.stops.iter().enumerate() {
            if let Some(stop) = wanted.remove(record.stop_id.as_str()) {
                known.insert(stop, (feed, index as u32));
            }
        }
        problems.extend(wanted.into_keys().map(|stop_id| {
            format!(
                "a link correction names stop '{stop_id}', which feed '{}' does not have",
                bundle.feed_id
            )
        }));
    }
    problems.sort();
    let mut added = HashMap::<(u32, u32), Option<StopCandidate>>::new();
    for link in &corrections.links {
        let (Some(&from), Some(&to)) = (known.get(&link.from), known.get(&link.to)) else {
            continue;
        };
        let record = |(feed, stop): (usize, u32)| &bundles[feed].stops[stop as usize];
        let (a, b) = (record(from), record(to));
        let distance_m = link
            .distance_m
            .unwrap_or_else(|| haversine_m(a.lon, a.lat, b.lon, b.lat));
        let walk = |to: u32| {
            (!link.forbidden).then(|| match link.time_s {
                Some(time_s) => StopCandidate::network(to, distance_m, CORRECTED, time_s),
                None => StopCandidate::straight_line(to, distance_m),
            })
        };
        let (from, to) = (stops.global(from.0, from.1), stops.global(to.0, to.1));
        added.insert((from, to), walk(to));
        if link.both_ways {
            added.insert((to, from), walk(from));
        }
    }
    if !added.is_empty() {
        walks.retain(|(from, walk)| !added.contains_key(&(*from, walk.stop_index)));
        let mut added = added.into_iter().collect::<Vec<_>>();
        added.sort_unstable_by_key(|(stops, _)| *stops);
        for ((from, to), walk) in added {
            if let Some(walk) = walk {
                corrected.insert((from, to));
                walks.push((from, walk));
            }
        }
    }
    (corrected, problems)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ifopt_ids_name_their_stop_place() {
        assert_eq!(stop_place("de:08111:6115:1:2"), Some("de:08111:6115"));
        assert_eq!(stop_place("NL:S:10000400"), Some("NL:S:10000400"));
        assert_eq!(stop_place("8011160"), None);
        assert_eq!(stop_place("de:08111"), None);
        assert_eq!(stop_place("de::1:2"), None);
        assert_eq!(folded("Groningen, Hoofdstation"), "groningenhoofdstation");
    }

    #[test]
    fn corrections_that_contradict_themselves_are_refused() {
        let parse = |link: &str| {
            LinkCorrections::parse(&format!(r#"{{"schema_version": 1, "links": [{link}]}}"#))
        };
        let ends =
            r#""from": {"feed_id": "a", "stop_id": "1"}, "to": {"feed_id": "b", "stop_id": "1"}"#;
        assert!(parse(&format!("{{{ends}, \"time_s\": 60}}")).is_ok());
        assert!(parse(&format!("{{{ends}, \"time_s\": 60, \"forbidden\": true}}")).is_err());
        let same = ends.replace("\"b\"", "\"a\"");
        assert!(parse(&format!("{{{same}}}")).is_err());
    }
}
