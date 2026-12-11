//! Routed walks to and from the stops that edits add.
//!
//! A feed has its routed transfers in a table that was built for its own
//! stops, so a transfer profile knows no walk for an added stop. The host
//! builds these few walks with the same profile and gives them to
//! [`TransitNetworks::view_with_walks`](crate::TransitNetworks::view_with_walks).

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use anyhow::Result;
use netweevil_transit::internals::{
    Csr, StopCandidate, build_packed_transfer_table_where, index_transit_transfers,
};
use netweevil_transit::{
    PackedTransitTransferTable, PreparedTransitRouter, StreetTimeEstimator, TransitBundle,
    TransitStop, TransitStreetPath, TransitTransferBuildOptions,
};

use crate::network::TransitNetwork;
use crate::overlay::FeedOverlay;

/// The name of the small bundle that holds the stops of the table.
const TABLE_FEED: &str = "added-stops";

/// Walks between added stops and the stops around them, for one profile.
pub struct AddedStopWalks {
    /// The stops of the table: feed and number in the feed.
    stops: Vec<(String, u32)>,
    walks: Csr<StopCandidate>,
    table: PackedTransitTransferTable,
    /// Added stops with stops around them, but with no way to or from any.
    cut_off: Vec<String>,
}

impl AddedStopWalks {
    /// Routes the walks. `feeds` are all feeds of the request, with their
    /// edits; `estimator` is made for the stops that it gets. `None` when no
    /// edit adds a stop.
    pub fn build<E: StreetTimeEstimator>(
        feeds: &[(Arc<PreparedTransitRouter>, Option<Arc<FeedOverlay>>)],
        options: &TransitTransferBuildOptions,
        estimator: impl FnOnce(&[TransitStop]) -> Result<E>,
    ) -> Result<Option<Self>> {
        let mut added = Vec::new();
        for (feed, (router, overlay)) in feeds.iter().enumerate() {
            let first = router.bundle().stops.len() as u32;
            let stops = overlay.iter().flat_map(|overlay| overlay.added_stops());
            added.extend(
                stops
                    .zip(first..)
                    .map(|(stop, number)| (feed, number, stop)),
            );
        }
        if added.is_empty() {
            return Ok(None);
        }
        let mut near = BTreeSet::new();
        // The id of each added stop, and whether no stop of the feeds is near.
        let mut added_ids = Vec::new();
        for (_, _, stop) in &added {
            let mut alone = true;
            for (feed, (router, _)) in feeds.iter().enumerate() {
                let found = router.stop_spatial_index().nearby_stops(
                    router.bundle(),
                    stop.lon,
                    stop.lat,
                    options.max_transfer_distance_m,
                );
                alone &= found.is_empty();
                near.extend(found.iter().map(|found| (feed, found.stop_index)));
            }
            added_ids.push((stop.stop_id.clone(), alone));
        }
        let added_count = added.len();
        let mut numbers = Vec::new();
        let mut records = Vec::new();
        let near = near.into_iter().map(|(feed, number)| {
            let stop = &feeds[feed].0.bundle().stops[number as usize];
            (feed, number, stop)
        });
        for (feed, number, stop) in added.into_iter().chain(near) {
            numbers.push((feeds[feed].0.bundle().feed_id.clone(), number));
            records.push(TransitStop {
                // Two feeds can use the same stop id.
                stop_id: format!("{feed}/{number}"),
                ..stop.clone()
            });
        }
        let estimator = estimator(&records)?;
        let bundle = stops_only(feeds[0].0.bundle(), records);
        let table = build_packed_transfer_table_where(&bundle, options, &estimator, |from, to| {
            from < added_count || to < added_count
        })?;
        let by_id = (bundle.stops.iter())
            .map(|stop| stop.stop_id.as_str())
            .zip(0_u32..)
            .collect::<HashMap<_, _>>();
        let walks = index_transit_transfers(
            TABLE_FEED,
            bundle.stops.len(),
            |id| by_id.get(id).copied(),
            &table,
        )?;
        // A walk to an added stop is there when one from it is, except on
        // one-way ways, so both directions count.
        let mut reached = vec![false; added_count];
        for (from, row) in walks.rows().enumerate() {
            for stop in [from]
                .into_iter()
                .filter(|_| !row.is_empty())
                .chain(row.iter().map(|walk| walk.stop_index as usize))
            {
                if let Some(reached) = reached.get_mut(stop) {
                    *reached = true;
                }
            }
        }
        let cut_off = (added_ids.into_iter().zip(reached))
            .filter(|((_, alone), reached)| !alone && !reached)
            .map(|((id, _), _)| id)
            .collect();
        Ok(Some(Self {
            stops: numbers,
            walks,
            table,
            cut_off,
        }))
    }

    pub fn profile_id(&self) -> &str {
        &self.table.profile_id
    }

    /// Number of directed walks.
    pub fn len(&self) -> usize {
        self.table.len()
    }

    pub fn is_empty(&self) -> bool {
        self.table.is_empty()
    }

    /// Ids of the added stops that have other stops near them but no walk to
    /// any: the profile has no connected street at their place.
    pub fn cut_off(&self) -> &[String] {
        &self.cut_off
    }

    /// Adds the walks to the rows of their stops, nearest first. Gives the
    /// same walks by the stop where they end.
    pub(crate) fn add_to(
        &self,
        network: &TransitNetwork,
        rows: &mut HashMap<u32, Vec<StopCandidate>>,
    ) -> HashMap<u32, Vec<StopCandidate>> {
        let numbers = self
            .stops
            .iter()
            .map(|(feed_id, stop)| {
                let feed = network.feed_index(feed_id)?;
                let number = network.stops.global(feed, *stop);
                (number < network.stops.len()).then_some(number)
            })
            .collect::<Vec<_>>();
        let mut changed = BTreeSet::new();
        let mut back = HashMap::<u32, Vec<StopCandidate>>::new();
        for (from, walks) in self.walks.rows().enumerate() {
            let Some(from) = numbers[from] else { continue };
            for walk in walks {
                let Some(to) = numbers[walk.stop_index as usize] else {
                    continue;
                };
                let mut there = *walk;
                there.stop_index = to;
                rows.entry(from).or_default().push(there);
                let mut back_there = *walk;
                back_there.stop_index = from;
                back.entry(to).or_default().push(back_there);
                changed.insert(from);
            }
        }
        for stop in changed {
            if let Some(row) = rows.get_mut(&stop) {
                row.sort_by(|left, right| {
                    left.distance_m
                        .total_cmp(&right.distance_m)
                        .then_with(|| left.stop_index.cmp(&right.stop_index))
                });
            }
        }
        back
    }

    pub(crate) fn path(&self, transfer: u32) -> Result<TransitStreetPath> {
        self.table.path(transfer)
    }
}

/// A bundle with stops and nothing else.
fn stops_only(like: &TransitBundle, stops: Vec<TransitStop>) -> TransitBundle {
    TransitBundle {
        schema_version: like.schema_version,
        feed_id: TABLE_FEED.to_owned(),
        source_label: String::new(),
        service_dates: Vec::new(),
        agency_timezone: like.agency_timezone.clone(),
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
    }
}
