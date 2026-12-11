//! Several feeds, with their overlays, as one timetable.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::iter::Peekable;
use std::ops::Deref;
use std::sync::{Arc, Mutex, Weak};

use anyhow::{Context, Result, bail, ensure};
use netweevil_transit::internals::{
    ArrivalEstimate, ReverseTransferWalk, SearchNetwork, SearchParts, StopCandidate,
    StreetCandidate, TransitRuntime, haversine_m, in_service_window, request_unix_s,
};
use netweevil_transit::{
    PreparedTransitRouter, StreetTimeEstimator, TransitBundle, TransitConnection,
    TransitLegRealtime, TransitLinkReason, TransitModeOptions, TransitRoute, TransitRunStatus,
    TransitShape, TransitStop, TransitStreetPath, TransitTimeContext, TransitTrip,
};

use crate::bounds::{NetworkReach, NetworkReached};
use crate::duplicates::{Merged, RunPair, merge, run_pairs};
use crate::fares::{FareRules, NetworkFares};
use serde::Serialize;

use crate::links::{
    LinkCorrections, LinkRows, LinkStop, PairLinks, PairSource, PairTable, folded, link_reason,
};
use crate::numbers::Numbering;
use crate::overlay::{FeedOverlay, NONE, RunSet};
use crate::walks::AddedStopWalks;

/// A connection with the numbers of the network.
pub struct NetworkConnection(TransitConnection);

impl Deref for NetworkConnection {
    type Target = TransitConnection;

    #[inline]
    fn deref(&self) -> &TransitConnection {
        &self.0
    }
}

type PairKey = (usize, usize);

#[derive(Default)]
struct PairEntry {
    feeds: Option<(Weak<PreparedTransitRouter>, Weak<PreparedTransitRouter>)>,
    /// `(radius bits, links)`, the latest last.
    links: Vec<(u64, Arc<PairLinks>)>,
    runs: Option<Arc<Vec<RunPair>>>,
}

/// What was computed for pairs of feeds. A change of one feed leaves the
/// pairs of the other feeds as they are.
#[derive(Default)]
pub(crate) struct PairCache {
    pairs: Mutex<HashMap<PairKey, PairEntry>>,
}

impl PairCache {
    const RADII: usize = 3;

    fn with<T>(
        &self,
        a: &Arc<PreparedTransitRouter>,
        b: &Arc<PreparedTransitRouter>,
        read: impl FnOnce(&mut PairEntry) -> T,
    ) -> T {
        let mut pairs = self.pairs.lock().expect("feed pair cache is poisoned");
        let key = (Arc::as_ptr(a) as usize, Arc::as_ptr(b) as usize);
        let entry = pairs.entry(key).or_default();
        let current = entry.feeds.as_ref().is_some_and(|(known_a, known_b)| {
            std::ptr::eq(known_a.as_ptr(), Arc::as_ptr(a))
                && std::ptr::eq(known_b.as_ptr(), Arc::as_ptr(b))
                && known_a.strong_count() > 0
                && known_b.strong_count() > 0
        });
        if !current {
            *entry = PairEntry {
                feeds: Some((Arc::downgrade(a), Arc::downgrade(b))),
                ..PairEntry::default()
            };
        }
        read(entry)
    }

    fn links(
        &self,
        a: &Arc<PreparedTransitRouter>,
        b: &Arc<PreparedTransitRouter>,
        radius_m: f64,
    ) -> Arc<PairLinks> {
        let key = radius_m.to_bits();
        let known = self.with(a, b, |entry| {
            let position = entry.links.iter().position(|known| known.0 == key)?;
            Some(Arc::clone(&entry.links[position].1))
        });
        known.unwrap_or_else(|| {
            let links = Arc::new(PairLinks::build(a, b, radius_m));
            self.with(a, b, |entry| {
                entry.links.push((key, Arc::clone(&links)));
                if entry.links.len() > Self::RADII {
                    entry.links.remove(0);
                }
            });
            links
        })
    }

    pub(crate) fn runs(
        &self,
        a: &Arc<PreparedTransitRouter>,
        b: &Arc<PreparedTransitRouter>,
    ) -> Arc<Vec<RunPair>> {
        if let Some(runs) = self.with(a, b, |entry| entry.runs.clone()) {
            return runs;
        }
        let runs = Arc::new(run_pairs(a, b));
        self.with(a, b, |entry| entry.runs = Some(Arc::clone(&runs)));
        runs
    }

    /// Forgets the pairs of feeds that are gone.
    pub(crate) fn sweep(&self) {
        self.pairs
            .lock()
            .expect("feed pair cache is poisoned")
            .retain(|_, entry| {
                entry
                    .feeds
                    .as_ref()
                    .is_some_and(|(a, b)| a.strong_count() > 0 && b.strong_count() > 0)
            });
    }
}

/// Links between feeds that the host gives.
#[derive(Default)]
pub(crate) struct LinkInputs {
    pub(crate) corrections: LinkCorrections,
    pub(crate) tables: Vec<Arc<PairTable>>,
}

type LinkSet = (Arc<LinkRows>, Arc<Vec<String>>);

/// The part of a network that only depends on the prepared feeds. Live data
/// and edits come on top without a change here.
pub(crate) struct NetworkBase {
    pub(crate) routers: Vec<Arc<PreparedTransitRouter>>,
    /// Seconds between the origin of the network and that of each feed.
    shifts_s: Vec<u32>,
    origin_unix_s: i64,
    stops: Numbering,
    stop_feed: Vec<u16>,
    connections_sorted: bool,
    pub(crate) pairs: Arc<PairCache>,
    inputs: Arc<LinkInputs>,
    /// `(profile or radius, links)`, the latest last.
    links: Mutex<Vec<(String, LinkSet)>>,
}

impl NetworkBase {
    const LINK_SETS: usize = 4;

    /// `routers` in order of their feed ids.
    pub(crate) fn new(
        routers: Vec<Arc<PreparedTransitRouter>>,
        pairs: Arc<PairCache>,
        inputs: Arc<LinkInputs>,
    ) -> Result<Self> {
        ensure!(!routers.is_empty(), "the request names no feed");
        ensure!(
            routers.len() < usize::from(u16::MAX),
            "too many feeds in one network"
        );
        for pair in routers.windows(2) {
            let (a, b) = (&pair[0].bundle().feed_id, &pair[1].bundle().feed_id);
            ensure!(a < b, "the request names feed '{a}' more than one time");
        }
        let origin_unix_s = routers
            .iter()
            .map(|router| router.bundle().time_origin_unix_s)
            .min()
            .unwrap_or_default();
        let shifts_s = routers
            .iter()
            .map(|router| {
                let shift_s = router.bundle().time_origin_unix_s - origin_unix_s;
                // Keeps every time of every feed below the highest number.
                u32::try_from(shift_s)
                    .ok()
                    .filter(|shift_s| *shift_s < u32::MAX / 2)
            })
            .collect::<Option<Vec<_>>>()
            .context("the service windows of the feeds are too far apart")?;
        let stops = Numbering::new(
            routers
                .iter()
                .map(|router| (router.bundle().stops.len() as u32, 0)),
        )
        .context("the feeds have too many stops")?;
        let stop_feed = routers
            .iter()
            .enumerate()
            .flat_map(|(feed, router)| {
                std::iter::repeat_n(feed as u16, router.bundle().stops.len())
            })
            .collect();
        Ok(Self {
            connections_sorted: routers
                .iter()
                .all(|router| router.timetable_shape().connections_sorted),
            routers,
            shifts_s,
            origin_unix_s,
            stops,
            stop_feed,
            pairs,
            inputs,
            links: Mutex::new(Vec::new()),
        })
    }

    fn links(&self, modes: &TransitModeOptions) -> Result<LinkSet> {
        let key = match &modes.transfer_profile_id {
            Some(profile_id) => format!("profile {profile_id}"),
            None => format!("radius {:016x}", modes.max_transfer_distance_m.to_bits()),
        };
        {
            let mut links = self.links.lock().expect("link cache is poisoned");
            if let Some(position) = links.iter().position(|(known, _)| *known == key) {
                links[position..].rotate_left(1);
                return Ok(links.last().expect("a link set was found").1.clone());
            }
        }
        let bundles = self
            .routers
            .iter()
            .map(|router| router.bundle())
            .collect::<Vec<_>>();
        let feed_of = |feed_id: &str| bundles.iter().position(|bundle| bundle.feed_id == feed_id);
        let pairs = match modes.transfer_profile_id.as_deref() {
            Some(profile_id) => self
                .inputs
                .tables
                .iter()
                .filter(|pair| pair.table().profile_id == profile_id)
                .filter_map(|pair| {
                    let [a, b] = pair.feed_ids();
                    Some((
                        feed_of(a)?,
                        feed_of(b)?,
                        PairSource::Routed(Arc::clone(pair)),
                    ))
                })
                .collect(),
            None => {
                let mut pairs = Vec::new();
                for (b, router_b) in self.routers.iter().enumerate() {
                    for (a, router_a) in self.routers[..b].iter().enumerate() {
                        let links =
                            self.pairs
                                .links(router_a, router_b, modes.max_transfer_distance_m);
                        pairs.push((a, b, PairSource::Straight(links)));
                    }
                }
                pairs
            }
        };
        let (rows, mut problems) =
            LinkRows::build(&bundles, &self.stops, &pairs, &self.inputs.corrections)?;
        if let Some(profile_id) = modes.transfer_profile_id.as_deref()
            && self.routers.len() > 1
            && pairs.is_empty()
        {
            problems.push(format!(
                "no link table between the feeds for transfer profile '{profile_id}'; build one to transfer between feeds"
            ));
        }
        let set = (Arc::new(rows), Arc::new(problems));
        let mut links = self.links.lock().expect("link cache is poisoned");
        links.push((key, set.clone()));
        if links.len() > Self::LINK_SETS {
            links.remove(0);
        }
        Ok(set)
    }

    /// Memory beside the prepared feeds, about.
    pub(crate) fn bytes(&self) -> usize {
        let links = self.links.lock().expect("link cache is poisoned");
        self.stop_feed.len() * 2 + links.iter().map(|(_, set)| set.0.bytes()).sum::<usize>()
    }

    pub(crate) fn link_count(&self, modes: &TransitModeOptions) -> Result<usize> {
        Ok(self.links(modes)?.0.len())
    }
}

/// What lies on top of one prepared feed.
#[derive(Clone, Default)]
pub(crate) struct Layer {
    /// Changes of live data and edits, and the runs that another feed has.
    pub(crate) overlay: Option<Arc<FeedOverlay>>,
    /// The overlay has live data in time.
    pub(crate) live: bool,
}

impl Layer {
    /// Base runs that are gone.
    pub(crate) fn hidden(&self) -> Option<&RunSet> {
        let overlay = self.overlay.as_deref()?;
        (!overlay.hidden.is_empty()).then_some(&*overlay.hidden)
    }
}

/// What to add to the numbers and times of the base timetable of a feed.
#[derive(Clone, Copy)]
pub(crate) struct FeedStart {
    trip: u32,
    run: u32,
    route: u32,
    stop: u32,
    connection: u32,
    shift_s: u32,
}

impl FeedStart {
    /// A connection of the base with the numbers of the network.
    #[inline]
    pub(crate) fn adopt(&self, connection: &TransitConnection) -> NetworkConnection {
        NetworkConnection(TransitConnection {
            trip_index: self.trip + connection.trip_index,
            run_index: self.run + connection.run_index,
            route_index: self.route + connection.route_index,
            from_stop_index: self.stop + connection.from_stop_index,
            to_stop_index: self.stop + connection.to_stop_index,
            departure_s: connection.departure_s + self.shift_s,
            arrival_s: connection.arrival_s + self.shift_s,
            ..*connection
        })
    }
}

/// A link between stops of two feeds.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StopLink {
    pub from: LinkStop,
    pub from_name: String,
    pub to: LinkStop,
    pub to_name: String,
    pub distance_m: f64,
    /// Walking time, without the transfer slack.
    pub time_s: u32,
    pub reason: TransitLinkReason,
}

/// Joined feeds with their overlays: an immutable view that a search reads.
pub struct TransitNetwork {
    pub(crate) base: Arc<NetworkBase>,
    pub(crate) layers: Vec<Layer>,
    pub(crate) stops: Numbering,
    routes: Numbering,
    trips: Numbering,
    shapes: Numbering,
    runs: Numbering,
    connections: Numbering,
    added_stop_feed: Vec<u16>,
    starts: Vec<FeedStart>,
    /// Per feed, its runs that other feeds have.
    pub(crate) merged: Vec<Merged>,
    pub(crate) max_ride_s: u32,
    /// Results name the feed of each stop and leg.
    pub(crate) name_feeds: bool,
    pub(crate) fare_rules: Mutex<Option<(String, Arc<FareRules>)>>,
}

impl TransitNetwork {
    pub(crate) fn new(
        base: Arc<NetworkBase>,
        mut layers: Vec<Layer>,
        merge_duplicates: bool,
        name_feeds: bool,
    ) -> Result<Self> {
        for (router, layer) in base.routers.iter().zip(&layers) {
            if let Some(overlay) = &layer.overlay {
                ensure!(
                    overlay.is_for(router),
                    "the overlay of feed '{}' was built on another import of the feed",
                    overlay.feed_id()
                );
            }
        }
        let merged = if merge_duplicates && base.routers.len() > 1 {
            merge(&base, &mut layers)?
        } else {
            vec![Merged::default(); base.routers.len()]
        };
        let numbering = |count: &dyn Fn(&TransitBundle, &PreparedTransitRouter) -> usize,
                         added: &dyn Fn(&FeedOverlay) -> usize| {
            let sizes = base
                .routers
                .iter()
                .zip(&layers)
                .map(|(router, layer)| {
                    (
                        count(router.bundle(), router) as u32,
                        layer.overlay.as_deref().map_or(0, added) as u32,
                    )
                })
                .collect::<Vec<_>>();
            Numbering::new(sizes.into_iter()).context("the timetables of the feeds are too large")
        };
        let mut network = Self {
            starts: Vec::new(),
            stops: numbering(&|bundle, _| bundle.stops.len(), &|overlay| {
                overlay.stops.len()
            })?,
            routes: numbering(&|bundle, _| bundle.routes.len(), &|overlay| {
                overlay.routes.len()
            })?,
            trips: numbering(&|bundle, _| bundle.trips.len(), &|overlay| {
                overlay.trips.len()
            })?,
            shapes: numbering(&|bundle, _| bundle.shapes.len(), &|overlay| {
                overlay.shapes.len()
            })?,
            runs: numbering(
                &|_, router| router.timetable_shape().run_count,
                &|overlay| overlay.added_run_count() as usize,
            )?,
            connections: numbering(&|bundle, _| bundle.connections.len(), &|overlay| {
                overlay.connections.len()
            })?,
            added_stop_feed: layers
                .iter()
                .enumerate()
                .flat_map(|(feed, layer)| {
                    let added = layer
                        .overlay
                        .as_deref()
                        .map_or(0, |overlay| overlay.stops.len());
                    std::iter::repeat_n(feed as u16, added)
                })
                .collect(),
            max_ride_s: base
                .routers
                .iter()
                .zip(&layers)
                .map(|(router, layer)| {
                    let added = layer
                        .overlay
                        .as_deref()
                        .map_or(0, |overlay| overlay.max_ride_s);
                    router.timetable_shape().max_ride_s.max(added)
                })
                .max()
                .unwrap_or_default(),
            base,
            layers,
            merged,
            name_feeds,
            fare_rules: Mutex::new(None),
        };
        network.starts = (0..network.feed_count())
            .map(|feed| {
                let start = |numbers: &Numbering| numbers.first(feed);
                FeedStart {
                    trip: start(&network.trips),
                    run: start(&network.runs),
                    route: start(&network.routes),
                    stop: start(&network.stops),
                    connection: start(&network.connections),
                    shift_s: network.shift_s(feed),
                }
            })
            .collect();
        Ok(network)
    }

    #[inline]
    pub(crate) fn start(&self, feed: usize) -> &FeedStart {
        &self.starts[feed]
    }

    pub fn feed_count(&self) -> usize {
        self.base.routers.len()
    }

    /// The feeds in the order of their ids.
    pub fn feeds(&self) -> impl Iterator<Item = &TransitBundle> {
        self.base.routers.iter().map(|router| router.bundle())
    }

    pub(crate) fn bundle(&self, feed: usize) -> &TransitBundle {
        self.base.routers[feed].bundle()
    }

    pub(crate) fn overlay(&self, feed: usize) -> Option<&FeedOverlay> {
        self.layers[feed].overlay.as_deref()
    }

    pub(crate) fn feed_index(&self, feed_id: &str) -> Option<usize> {
        self.feeds().position(|bundle| bundle.feed_id == feed_id)
    }

    /// Origin of all times of this network.
    pub fn time_origin_unix_s(&self) -> i64 {
        self.base.origin_unix_s
    }

    pub(crate) fn shift_s(&self, feed: usize) -> u32 {
        self.base.shifts_s[feed]
    }

    /// Stops of all feeds; their numbers are the positions in this list.
    pub fn stop_count(&self) -> usize {
        self.stops.len() as usize
    }

    #[inline]
    pub(crate) fn stop_feed(&self, stop: u32) -> usize {
        usize::from(match stop.checked_sub(self.stops.base_len()) {
            None => self.base.stop_feed[stop as usize],
            Some(added) => self.added_stop_feed[added as usize],
        })
    }

    /// A stop by its number.
    pub fn stop(&self, stop: u32) -> &TransitStop {
        let (feed, local) = self.stops.local(stop);
        match self.overlay(feed) {
            Some(overlay) => overlay.stop(local),
            None => &self.bundle(feed).stops[local as usize],
        }
    }

    /// A stop by its id, the added ones included. Without a feed id, the first
    /// feed that has one.
    pub fn find_stop(&self, feed_id: Option<&str>, stop_id: &str) -> Option<&TransitStop> {
        let feeds = match feed_id {
            Some(feed_id) => {
                let feed = self.feed_index(feed_id)?;
                feed..feed + 1
            }
            None => 0..self.feed_count(),
        };
        feeds
            .flat_map(|feed| {
                let added = self.overlay(feed).map_or(&[][..], FeedOverlay::added_stops);
                self.bundle(feed).stops.iter().chain(added)
            })
            .find(|stop| stop.stop_id == stop_id)
    }

    /// The feed of a stop and its number there, unless an overlay added it.
    fn feed_stop(&self, stop: u32) -> (usize, Option<u32>) {
        let (feed, local) = self.local_stop(stop);
        let in_base = (local as usize) < self.bundle(feed).stops.len();
        (feed, in_base.then_some(local))
    }

    fn link_reason(
        &self,
        links: &LinkRows,
        from_stop: u32,
        to_stop: u32,
    ) -> Option<TransitLinkReason> {
        let (from_feed, from) = self.feed_stop(from_stop);
        let (to_feed, to) = self.feed_stop(to_stop);
        if from_feed == to_feed {
            return None;
        }
        if links.is_corrected(from_stop, to_stop) {
            return Some(TransitLinkReason::Correction);
        }
        if let (Some(from), Some(to)) = (from, to) {
            return Some(link_reason(
                (self.bundle(from_feed), from),
                (self.bundle(to_feed), to),
            ));
        }
        let same_name = folded(&self.stop(from_stop).name) == folded(&self.stop(to_stop).name);
        Some(if same_name {
            TransitLinkReason::SameName
        } else {
            TransitLinkReason::Nearby
        })
    }

    /// The links between stops of different feeds, with the reason for each,
    /// and what is wrong with the corrections.
    pub(crate) fn stop_links(
        &self,
        modes: &TransitModeOptions,
    ) -> Result<(Vec<StopLink>, Vec<String>)> {
        let (rows, problems) = self.base.links(modes)?;
        let end = |stop: u32| LinkStop {
            feed_id: self.stop_feed_id(stop).to_owned(),
            stop_id: self.stop(stop).stop_id.clone(),
        };
        let mut links = Vec::new();
        for from in 0..self.stops.base_len() {
            for walk in rows.leaving(from) {
                let Some(reason) = self.link_reason(&rows, from, walk.stop_index) else {
                    continue;
                };
                links.push(StopLink {
                    from: end(from),
                    from_name: self.stop(from).name.clone(),
                    to: end(walk.stop_index),
                    to_name: self.stop(walk.stop_index).name.clone(),
                    distance_m: walk.distance_m,
                    time_s: walk.walk_s(modes.walk_speed_kph),
                    reason,
                });
            }
        }
        Ok((links, problems.to_vec()))
    }

    /// The feed of a stop.
    pub fn stop_feed_id(&self, stop: u32) -> &str {
        &self.bundle(self.stop_feed(stop)).feed_id
    }

    #[inline]
    pub(crate) fn local_stop(&self, stop: u32) -> (usize, u32) {
        self.stops.local(stop)
    }

    #[inline]
    pub(crate) fn local_route(&self, route: u32) -> (usize, u32) {
        self.routes.local(route)
    }

    #[inline]
    pub(crate) fn local_run(&self, run: u32) -> (usize, u32) {
        self.runs.local(run)
    }

    #[inline]
    pub(crate) fn local_connection(&self, connection: u32) -> (usize, u32) {
        self.connections.local(connection)
    }

    #[inline]
    pub(crate) fn global_connection(&self, feed: usize, local: u32) -> u32 {
        self.connections.global(feed, local)
    }

    pub(crate) fn base_connection_count(&self, feed: usize) -> u32 {
        self.bundle(feed).connections.len() as u32
    }

    /// A connection of a feed or its overlay with the numbers of the network.
    #[inline]
    pub(crate) fn adopt(&self, feed: usize, connection: &TransitConnection) -> NetworkConnection {
        let shift_s = self.base.shifts_s[feed];
        NetworkConnection(TransitConnection {
            trip_index: self.trips.global(feed, connection.trip_index),
            run_index: self.runs.global(feed, connection.run_index),
            route_index: self.routes.global(feed, connection.route_index),
            from_stop_index: self.stops.global(feed, connection.from_stop_index),
            to_stop_index: self.stops.global(feed, connection.to_stop_index),
            departure_s: connection.departure_s.saturating_add(shift_s),
            arrival_s: connection.arrival_s.saturating_add(shift_s),
            ..*connection
        })
    }

    /// The connection of a feed as the feed has it.
    #[inline]
    pub(crate) fn feed_connection(&self, feed: usize, local: u32) -> Option<&TransitConnection> {
        let connections = &self.bundle(feed).connections;
        match local.checked_sub(connections.len() as u32) {
            None => connections.get(local as usize),
            Some(added) => self.overlay(feed)?.connections.get(added as usize),
        }
    }

    pub(crate) fn run_count(&self) -> usize {
        self.runs.len() as usize
    }

    pub(crate) fn connections_sorted(&self) -> bool {
        self.base.connections_sorted
    }

    /// The instant of a request time. Fails when the time means different
    /// moments in the time zones of the feeds.
    pub fn request_unix_s(&self, raw: &str) -> Result<i64> {
        let mut zones = BTreeSet::new();
        let mut instant = None;
        for bundle in self.feeds() {
            if !zones.insert(bundle.agency_timezone.as_str()) {
                continue;
            }
            let unix_s = request_unix_s(&bundle.agency_timezone, raw)?;
            if *instant.get_or_insert(unix_s) != unix_s {
                let zones = self
                    .feeds()
                    .map(|bundle| bundle.agency_timezone.as_str())
                    .collect::<BTreeSet<_>>();
                bail!(
                    "transit datetime '{raw}' names different moments in the time zones of the feeds ({}); give it with a UTC offset",
                    zones.into_iter().collect::<Vec<_>>().join(", ")
                );
            }
        }
        instant.context("the network has no feeds")
    }

    /// Whether a feed has departures within a day after `unix_s`, or before
    /// it for a search back in time.
    pub(crate) fn in_service(&self, feed: usize, unix_s: i64, arrive_by: bool) -> Result<bool> {
        const DAY_S: i64 = 24 * 3600;
        let bundle = self.bundle(feed);
        if !in_service_window(bundle, unix_s)? {
            return Ok(false);
        }
        let at_s = unix_s - bundle.time_origin_unix_s;
        let (from_s, to_s) = if arrive_by {
            (at_s - DAY_S, at_s)
        } else {
            (at_s, at_s + DAY_S)
        };
        let within = |connections: &[TransitConnection]| {
            let first = connections.partition_point(|row| i64::from(row.departure_s) < from_s);
            connections
                .get(first)
                .is_some_and(|row| i64::from(row.departure_s) <= to_s)
        };
        Ok(within(&bundle.connections)
            || self
                .overlay(feed)
                .is_some_and(|overlay| within(&overlay.connections)))
    }

    /// Walks between added stops and everything near them.
    fn added_walks(&self, modes: &TransitModeOptions) -> HashMap<u32, Vec<StopCandidate>> {
        let mut walks = HashMap::<u32, Vec<StopCandidate>>::new();
        let added = self.stops.base_len()..self.stops.len();
        for stop in added.clone() {
            let here = self.stop(stop);
            let row = walks.entry(stop).or_default();
            row.push(StopCandidate::straight_line(stop, 0.0));
            // With a transfer profile the walks are routed: see `parts`.
            if modes.transfer_profile_id.is_some() {
                continue;
            }
            let mut near = Vec::new();
            for (feed, router) in self.base.routers.iter().enumerate() {
                let found = router.stop_spatial_index().nearby_stops(
                    router.bundle(),
                    here.lon,
                    here.lat,
                    modes.max_transfer_distance_m,
                );
                near.extend(
                    found
                        .into_iter()
                        .map(|walk| (self.stops.global(feed, walk.stop_index), walk.distance_m)),
                );
            }
            for other in added.clone().filter(|other| *other != stop) {
                let there = self.stop(other);
                let distance_m = haversine_m(here.lon, here.lat, there.lon, there.lat);
                if distance_m <= modes.max_transfer_distance_m {
                    near.push((other, distance_m));
                }
            }
            row.extend(
                near.iter()
                    .map(|(other, m)| StopCandidate::straight_line(*other, *m)),
            );
            for (other, distance_m) in near {
                if other < self.stops.base_len() {
                    walks
                        .entry(other)
                        .or_default()
                        .push(StopCandidate::straight_line(stop, distance_m));
                }
            }
        }
        for row in walks.values_mut() {
            row.sort_by(|left, right| {
                left.distance_m
                    .total_cmp(&right.distance_m)
                    .then_with(|| left.stop_index.cmp(&right.stop_index))
            });
        }
        walks
    }

    /// What one request takes from the feeds beside their timetables.
    pub(crate) fn parts(
        &self,
        modes: &TransitModeOptions,
        arrive_by: bool,
        routed: Option<&Arc<AddedStopWalks>>,
    ) -> Result<NetworkParts> {
        let feeds = self
            .base
            .routers
            .iter()
            .map(|router| {
                router
                    .search_parts(modes, arrive_by)
                    .with_context(|| format!("feed '{}'", router.bundle().feed_id))
            })
            .collect::<Result<Vec<_>>>()?;
        let (links, problems) = self.base.links(modes)?;
        let mut added_walks = self.added_walks(modes);
        let routed_walks =
            routed.filter(|walks| modes.transfer_profile_id.as_deref() == Some(walks.profile_id()));
        let added_walks_back = routed_walks.map(|walks| walks.add_to(self, &mut added_walks));
        let routed_walks = routed_walks.cloned();
        Ok(NetworkParts {
            feeds,
            links,
            problems,
            added_walks,
            added_walks_back,
            routed_walks,
        })
    }

    pub(crate) fn runtime<'a>(
        &'a self,
        parts: &'a NetworkParts,
        modes: &TransitModeOptions,
        estimator: Option<&'a dyn StreetTimeEstimator>,
        bounded: bool,
    ) -> NetworkRuntime<'a> {
        let feeds = self
            .base
            .routers
            .iter()
            .zip(&parts.feeds)
            .map(|(router, parts)| {
                let runtime = router.runtime(parts, modes, estimator);
                if bounded {
                    router.bounded(parts, runtime)
                } else {
                    runtime
                }
            })
            .collect();
        NetworkRuntime {
            network: self,
            feeds,
            parts,
            route_allowed: (0..self.routes.len())
                .map(|route| modes.transit.contains(&self.route(route).mode))
                .collect(),
            estimator,
            bounded: bounded && self.connections_sorted(),
            fares: None,
        }
    }

    pub(crate) fn route(&self, route: u32) -> &TransitRoute {
        let (feed, local) = self.routes.local(route);
        match self.overlay(feed) {
            Some(overlay) => overlay.route(local),
            None => &self.bundle(feed).routes[local as usize],
        }
    }

    /// Service windows for a message.
    pub(crate) fn windows(&self) -> String {
        self.feeds()
            .map(|bundle| {
                let date = |date: Option<&String>| date.map_or("?", String::as_str).to_owned();
                format!(
                    "'{}' {} to {}",
                    bundle.feed_id,
                    date(bundle.service_dates.first()),
                    date(bundle.service_dates.last())
                )
            })
            .collect::<Vec<_>>()
            .join(", ")
    }
}

pub(crate) struct NetworkParts {
    feeds: Vec<SearchParts>,
    links: Arc<LinkRows>,
    problems: Arc<Vec<String>>,
    added_walks: HashMap<u32, Vec<StopCandidate>>,
    /// The same walks by the stop where they end. Absent for straight lines,
    /// which are the same both ways.
    added_walks_back: Option<HashMap<u32, Vec<StopCandidate>>>,
    /// The paths of the walks to and from added stops.
    routed_walks: Option<Arc<AddedStopWalks>>,
}

/// A network as one request sees it.
pub struct NetworkRuntime<'a> {
    pub(crate) network: &'a TransitNetwork,
    pub(crate) feeds: Vec<TransitRuntime<'a>>,
    parts: &'a NetworkParts,
    route_allowed: Vec<bool>,
    estimator: Option<&'a dyn StreetTimeEstimator>,
    bounded: bool,
    pub(crate) fares: Option<NetworkFares<'a>>,
}

/// Two sorted iterators as one. `later(a, b)` tells that `a` comes after `b`;
/// otherwise the item of the first iterator goes first.
struct InOrder<A: Iterator, B: Iterator, F> {
    first: Peekable<A>,
    second: Peekable<B>,
    later: F,
}

fn merged<T, A, B, F>(first: A, second: B, later: F) -> InOrder<A, B, F>
where
    A: Iterator<Item = T>,
    B: Iterator<Item = T>,
    F: Fn(&T, &T) -> bool,
{
    InOrder {
        first: first.peekable(),
        second: second.peekable(),
        later,
    }
}

impl<T, A, B, F> Iterator for InOrder<A, B, F>
where
    A: Iterator<Item = T>,
    B: Iterator<Item = T>,
    F: Fn(&T, &T) -> bool,
{
    type Item = T;

    #[inline]
    fn next(&mut self) -> Option<T> {
        match (self.first.peek(), self.second.peek()) {
            (Some(first), Some(second)) if (self.later)(first, second) => self.second.next(),
            (Some(_), _) => self.first.next(),
            (None, _) => self.second.next(),
        }
    }
}

fn farther(a: &StopCandidate, b: &StopCandidate) -> bool {
    a.distance_m > b.distance_m
}

impl<'a> NetworkRuntime<'a> {
    fn added_walks(&self, stop: u32) -> &[StopCandidate] {
        if self.parts.added_walks.is_empty() {
            return &[];
        }
        self.parts.added_walks.get(&stop).map_or(&[], Vec::as_slice)
    }

    /// Walks of added stops that end at `stop`; `stop_index` is the start.
    fn added_walks_to(&self, stop: u32) -> &[StopCandidate] {
        match &self.parts.added_walks_back {
            Some(rows) => rows.get(&stop).map_or(&[], Vec::as_slice),
            None => self.added_walks(stop),
        }
    }

    /// Visits `(stop, seconds)` for the walks that start at `stop`, in no
    /// useful order.
    #[inline]
    pub(crate) fn walks_from(
        &self,
        stop: u32,
        modes: &TransitModeOptions,
        mut visit: impl FnMut(u32, u32),
    ) {
        let max_m = modes.max_transfer_distance_m;
        let (feed, local) = self.network.feed_stop(stop);
        if let Some(local) = local {
            let first = self.network.stops.first(feed);
            for walk in self.feeds[feed].transfers_from(local, max_m) {
                visit(first + walk.stop_index, walk.walk_s(modes.walk_speed_kph));
            }
        }
        for rows in [self.parts.links.leaving(stop), self.added_walks(stop)] {
            for walk in rows.iter().take_while(|walk| walk.distance_m <= max_m) {
                visit(walk.stop_index, walk.walk_s(modes.walk_speed_kph));
            }
        }
    }

    /// Visits `(stop, seconds)` for the walks that end at `stop`.
    pub(crate) fn walks_to(
        &self,
        stop: u32,
        modes: &TransitModeOptions,
        mut visit: impl FnMut(u32, u32),
    ) {
        let (feed, local) = self.network.feed_stop(stop);
        if let (Some(local), Some(bounds)) = (local, &self.feeds[feed].search_bounds) {
            bounds.walks.for_each(local, modes, |from, walk_s| {
                visit(self.network.stops.global(feed, from), walk_s);
            });
        }
        for walk in self
            .parts
            .links
            .reaching(stop)
            .iter()
            .chain(self.added_walks_to(stop))
        {
            if walk.distance_m <= modes.max_transfer_distance_m && walk.stop_index != stop {
                visit(walk.stop_index, walk.walk_s(modes.walk_speed_kph));
            }
        }
    }

    /// Whether the transfer rules of the feed can apply at a stop.
    fn rule_context(&self, connection_index: u32, arriving: bool) -> u32 {
        let (feed, local) = self.network.local_connection(connection_index);
        let Some(connection) = self.network.feed_connection(feed, local) else {
            return NONE;
        };
        let rules = &self.feeds[feed].departures_by_stop.transfer_rules;
        let applies = if arriving {
            rules.has_origin(connection.to_stop_index)
        } else {
            rules.has_destination(connection.from_stop_index)
        };
        if applies { connection_index } else { NONE }
    }

    fn overlay_connection(&self, connection_index: u32) -> Option<(usize, &'a FeedOverlay, usize)> {
        let network: &'a TransitNetwork = self.network;
        let (feed, local) = network.local_connection(connection_index);
        let added = local.checked_sub(network.base_connection_count(feed))?;
        Some((
            feed,
            network.layers[feed].overlay.as_deref()?,
            added as usize,
        ))
    }
}

impl<'a> SearchNetwork for NetworkRuntime<'a> {
    type Connection<'b>
        = NetworkConnection
    where
        Self: 'b;
    type Reachable = NetworkReach<'a>;
    type Reached = NetworkReached<'a>;
    type Fares = NetworkFares<'a>;

    fn stop_count(&self) -> usize {
        self.network.stop_count()
    }

    #[inline]
    fn stop(&self, stop_index: u32) -> &TransitStop {
        self.network.stop(stop_index)
    }

    fn route(&self, route_index: u32) -> &TransitRoute {
        self.network.route(route_index)
    }

    fn trip(&self, trip_index: u32) -> &TransitTrip {
        let (feed, local) = self.network.trips.local(trip_index);
        match self.network.overlay(feed) {
            Some(overlay) => overlay.trip(local),
            None => &self.network.bundle(feed).trips[local as usize],
        }
    }

    fn trip_shape(&self, trip_index: u32) -> Option<(u32, &TransitShape)> {
        let (feed, _) = self.network.trips.local(trip_index);
        let local = self.trip(trip_index).shape_index?;
        let shape = match self.network.overlay(feed) {
            Some(overlay) => overlay.shape(local),
            None => self.network.bundle(feed).shapes.get(local as usize),
        }?;
        Some((self.network.shapes.global(feed, local), shape))
    }

    #[inline]
    fn route_allowed(&self, route_index: u32) -> bool {
        self.route_allowed[route_index as usize]
    }

    #[inline]
    fn connection(&self, connection_index: u32) -> Option<NetworkConnection> {
        if connection_index >= self.network.connections.len() {
            return None;
        }
        let (feed, local) = self.network.local_connection(connection_index);
        let base = &self.feeds[feed].bundle.connections;
        if let Some(connection) = base.get(local as usize) {
            return Some(self.network.start(feed).adopt(connection));
        }
        let connection = self.network.feed_connection(feed, local)?;
        Some(self.network.adopt(feed, connection))
    }

    #[inline]
    fn next_connection(&self, connection_index: u32) -> u32 {
        if connection_index == NONE {
            return NONE;
        }
        let (feed, local) = self.network.local_connection(connection_index);
        let next = match local.checked_sub(self.network.base_connection_count(feed)) {
            None => self.feeds[feed].next_connection(local),
            Some(added) => {
                let next = self
                    .network
                    .overlay(feed)
                    .map_or(NONE, |o| o.next[added as usize]);
                if next == NONE {
                    NONE
                } else {
                    next + local - added
                }
            }
        };
        if next == NONE {
            NONE
        } else {
            self.network.global_connection(feed, next)
        }
    }

    #[inline]
    fn previous_connection(&self, connection_index: u32) -> u32 {
        if connection_index == NONE {
            return NONE;
        }
        let (feed, local) = self.network.local_connection(connection_index);
        let previous = match local.checked_sub(self.network.base_connection_count(feed)) {
            None => self.feeds[feed].previous_connection(local),
            Some(added) => {
                let previous = self
                    .network
                    .overlay(feed)
                    .map_or(NONE, |o| o.previous[added as usize]);
                if previous == NONE {
                    NONE
                } else {
                    previous + local - added
                }
            }
        };
        if previous == NONE {
            NONE
        } else {
            self.network.global_connection(feed, previous)
        }
    }

    #[inline]
    fn departures_from(
        &self,
        stop_index: u32,
        from_s: u32,
    ) -> impl Iterator<Item = (u32, NetworkConnection)> {
        let network = self.network;
        let (feed, local) = self.network.local_stop(stop_index);
        let from_s = from_s.saturating_sub(network.shift_s(feed));
        let layer = &network.layers[feed];
        let start = network.start(feed);
        let hidden = layer.hidden();
        // The row of an added stop is empty in the base.
        let base = self.feeds[feed]
            .departures_from(local, from_s)
            .filter(move |(_, row)| hidden.is_none_or(|hidden| !hidden.contains(row.run_index)))
            .map(move |(index, row)| (start.connection + index, start.adopt(row)));
        let base_count = network.base_connection_count(feed);
        let added = layer
            .overlay
            .as_deref()
            .into_iter()
            .flat_map(move |overlay| {
                overlay
                    .departures_from(local, from_s)
                    .iter()
                    .map(move |index| {
                        (
                            network.global_connection(feed, base_count + index),
                            network.adopt(feed, &overlay.connections[*index as usize]),
                        )
                    })
            });
        merged(base, added, |a, b| a.1.departure_s > b.1.departure_s)
    }

    #[inline]
    fn arrivals_until(
        &self,
        stop_index: u32,
        limit_s: u32,
    ) -> impl Iterator<Item = (u32, NetworkConnection)> {
        let network = self.network;
        let (feed, local) = self.network.local_stop(stop_index);
        let layer = &network.layers[feed];
        let start = network.start(feed);
        let hidden = layer.hidden();
        let limit_s = limit_s.checked_sub(network.shift_s(feed));
        let base = limit_s
            .into_iter()
            .flat_map(move |limit_s| self.feeds[feed].arrivals_until(local, limit_s))
            .filter(move |(_, row)| hidden.is_none_or(|hidden| !hidden.contains(row.run_index)))
            .map(move |(index, row)| (start.connection + index, start.adopt(row)));
        let base_count = network.base_connection_count(feed);
        let added = layer.overlay.as_deref().zip(limit_s).into_iter().flat_map(
            move |(overlay, limit_s)| {
                overlay
                    .arrivals_until(local, limit_s)
                    .iter()
                    .rev()
                    .map(move |index| {
                        (
                            network.global_connection(feed, base_count + index),
                            network.adopt(feed, &overlay.connections[*index as usize]),
                        )
                    })
            },
        );
        merged(base, added, |a, b| a.1.arrival_s < b.1.arrival_s)
    }

    #[inline]
    fn transfers_from(
        &self,
        stop_index: u32,
        max_distance_m: f64,
    ) -> impl Iterator<Item = StopCandidate> {
        let (feed, local) = self.network.feed_stop(stop_index);
        let own = local.into_iter().flat_map(move |local| {
            self.feeds[feed]
                .transfers_from(local, max_distance_m)
                .map(move |mut walk| {
                    walk.stop_index = self.network.stops.global(feed, walk.stop_index);
                    walk
                })
        });
        let near = move |rows: &'a [StopCandidate]| {
            rows.iter()
                .take_while(move |walk| walk.distance_m <= max_distance_m)
                .copied()
        };
        let links = near(self.parts.links.leaving(stop_index));
        let added = if self.parts.added_walks.is_empty() {
            &[]
        } else {
            self.parts
                .added_walks
                .get(&stop_index)
                .map_or(&[][..], Vec::as_slice)
        };
        merged(merged(own, links, farther), near(added), farther)
    }

    #[inline]
    fn transfers_to(
        &self,
        stop_index: u32,
        max_distance_m: f64,
        walk_speed_kph: f64,
    ) -> impl Iterator<Item = ReverseTransferWalk> {
        let (feed, local) = self.network.feed_stop(stop_index);
        let own = local.into_iter().flat_map(move |local| {
            self.feeds[feed]
                .transfers_to(local, max_distance_m, walk_speed_kph)
                .map(move |mut walk| {
                    walk.from_stop_index = self.network.stops.global(feed, walk.from_stop_index);
                    walk
                })
        });
        let links = self.parts.links.reaching(stop_index);
        own.chain(
            links
                .iter()
                .chain(self.added_walks_to(stop_index))
                .filter(move |walk| {
                    walk.distance_m <= max_distance_m && walk.stop_index != stop_index
                })
                .map(move |walk| ReverseTransferWalk {
                    from_stop_index: walk.stop_index,
                    travel_time_s: walk.walk_s(walk_speed_kph),
                    network_transfer: walk.network_transfer(),
                }),
        )
    }

    fn transfer_path(
        &self,
        from_stop_index: u32,
        to_stop_index: u32,
        network_transfer: Option<u32>,
    ) -> Result<Option<TransitStreetPath>> {
        let Some(transfer) = network_transfer else {
            return Ok(None);
        };
        if from_stop_index.max(to_stop_index) >= self.network.stops.base_len()
            && let Some(walks) = &self.parts.routed_walks
        {
            return walks.path(transfer).map(Some);
        }
        let (feed, from) = self.network.local_stop(from_stop_index);
        let (to_feed, to) = self.network.local_stop(to_stop_index);
        if feed == to_feed {
            SearchNetwork::transfer_path(&self.feeds[feed], from, to, network_transfer)
        } else {
            self.parts.links.path(transfer)
        }
    }

    #[inline]
    fn transfer_walk_context(&self, connection_index: u32) -> u32 {
        self.rule_context(connection_index, true)
    }

    #[inline]
    fn backward_transfer_context(&self, connection_index: u32) -> u32 {
        self.rule_context(connection_index, false)
    }

    fn transfer_allowed(&self, from_index: u32, to_index: u32) -> Result<bool> {
        if from_index == NONE || to_index == NONE {
            return Ok(true);
        }
        let (feed, from) = self.network.local_connection(from_index);
        let (to_feed, to) = self.network.local_connection(to_index);
        if feed != to_feed {
            return Ok(true);
        }
        let (Some(from), Some(to)) = (
            self.network.feed_connection(feed, from),
            self.network.feed_connection(feed, to),
        ) else {
            return Ok(true);
        };
        self.feeds[feed].departures_by_stop.transfer_rules.allows(
            self.network.bundle(feed),
            from,
            to,
        )
    }

    fn nearby_access_stops(&self, lon: f64, lat: f64, max_distance_m: f64) -> Vec<StopCandidate> {
        let mut near = Vec::new();
        for (feed, runtime) in self.feeds.iter().enumerate() {
            near.extend(
                runtime
                    .nearby_access_stops(lon, lat, max_distance_m)
                    .into_iter()
                    .map(|mut stop| {
                        stop.stop_index = self.network.stops.global(feed, stop.stop_index);
                        stop
                    }),
            );
        }
        for stop in self.network.stops.base_len()..self.network.stops.len() {
            let record = self.network.stop(stop);
            let distance_m = haversine_m(lon, lat, record.lon, record.lat);
            if distance_m <= max_distance_m {
                near.push(StopCandidate::straight_line(stop, distance_m));
            }
        }
        near.sort_by(|left, right| left.distance_m.total_cmp(&right.distance_m));
        near
    }

    fn street_estimator(&self) -> Option<&dyn StreetTimeEstimator> {
        self.estimator
    }

    fn request_time_seconds(&self, raw: &str) -> Result<u32> {
        let unix_s = self.network.request_unix_s(raw)?;
        let mut known = false;
        for bundle in self.network.feeds() {
            known |= in_service_window(bundle, unix_s)?;
        }
        ensure!(
            known,
            "transit datetime '{raw}' is outside the service window of every feed ({}); \
             pick a time in a window or import the feeds again with --service-start/--service-days",
            self.network.windows()
        );
        u32::try_from(unix_s - self.network.base.origin_unix_s)
            .with_context(|| format!("transit datetime '{raw}' exceeds the supported time range"))
    }

    fn time_context(&self) -> TransitTimeContext {
        TransitTimeContext {
            agency_timezone: self.network.bundle(0).agency_timezone.clone(),
            time_origin_unix_s: self.network.base.origin_unix_s,
        }
    }

    fn diagnostics(&self) -> Vec<String> {
        let several = self.network.feed_count() > 1;
        let mut seen = HashSet::new();
        self.network
            .feeds()
            .flat_map(|bundle| {
                bundle.import_diagnostics.iter().map(move |text| {
                    if several {
                        format!("feed '{}': {text}", bundle.feed_id)
                    } else {
                        text.clone()
                    }
                })
            })
            .chain(self.parts.problems.iter().cloned())
            .filter(|text| seen.insert(text.clone()))
            .collect()
    }

    fn is_bounded(&self) -> bool {
        self.bounded
    }

    fn max_ride_s(&self) -> u32 {
        self.network.max_ride_s
    }

    fn earliest_arrival_estimate(
        &self,
        access: &[StreetCandidate],
        egress: &[StreetCandidate],
        modes: &TransitModeOptions,
        departure_s: u32,
        search_end_s: u32,
    ) -> ArrivalEstimate {
        if !self.bounded {
            return ArrivalEstimate::Unknown;
        }
        crate::bounds::earliest_arrival_estimate(
            self,
            access,
            egress,
            modes,
            departure_s,
            search_end_s,
        )
    }

    fn reachability(
        &self,
        egress: &[StreetCandidate],
        modes: &TransitModeOptions,
        departure_s: u32,
        search_end_s: u32,
        min_arrival_s: u32,
        deadline_s: u32,
    ) -> Option<NetworkReach<'a>> {
        self.bounded.then_some(())?;
        crate::bounds::reachability(
            self,
            egress,
            modes,
            (departure_s, search_end_s),
            min_arrival_s,
            deadline_s,
        )
    }

    fn forward_reach(
        &self,
        access: &[StreetCandidate],
        modes: &TransitModeOptions,
        earliest_departure_s: u32,
        min_arrival_s: u32,
        deadline_s: u32,
    ) -> Option<NetworkReached<'a>> {
        self.bounded.then_some(())?;
        crate::bounds::forward_reach(
            self,
            access,
            modes,
            earliest_departure_s,
            min_arrival_s,
            deadline_s,
        )
    }

    fn fares(&self) -> Option<&NetworkFares<'a>> {
        self.fares.as_ref()
    }

    fn find_stop(&self, feed_id: Option<&str>, stop_id: &str) -> Option<&TransitStop> {
        self.network.find_stop(feed_id, stop_id)
    }

    fn stop_feed_id(&self, stop_index: u32) -> Option<&str> {
        self.network
            .name_feeds
            .then(|| self.network.stop_feed_id(stop_index))
    }

    fn link_reason(&self, from_stop: u32, to_stop: u32) -> Option<TransitLinkReason> {
        self.network
            .link_reason(&self.parts.links, from_stop, to_stop)
    }

    fn reported_run(&self, connection: &TransitConnection) -> u32 {
        self.network.local_run(connection.run_index).1
    }

    fn run_status(&self, connection: &TransitConnection) -> Option<TransitRunStatus> {
        let (feed, run) = self.network.local_run(connection.run_index);
        let status = self
            .network
            .overlay(feed)
            .and_then(|overlay| overlay.run_status(run));
        status.or_else(|| {
            self.network.layers[feed]
                .live
                .then_some(TransitRunStatus::NoData)
        })
    }

    fn leg_realtime(
        &self,
        connection_index: u32,
        connection: &TransitConnection,
    ) -> Option<TransitLegRealtime> {
        let status = self.run_status(connection)?;
        let scheduled = self.overlay_connection(connection_index).map_or(
            (NONE, NONE),
            |(feed, overlay, added)| {
                let shift_s = self.network.shift_s(feed);
                let (departure_s, arrival_s) = overlay.scheduled[added];
                let shifted = |time_s: u32| {
                    if time_s == NONE {
                        NONE
                    } else {
                        time_s + shift_s
                    }
                };
                (shifted(departure_s), shifted(arrival_s))
            },
        );
        let known = |time_s: u32| (time_s != NONE).then_some(time_s);
        let delay = |expected_s: u32, scheduled_s: u32| {
            known(scheduled_s).map(|scheduled_s| expected_s.wrapping_sub(scheduled_s) as i32)
        };
        Some(TransitLegRealtime {
            status,
            scheduled_departure_s: known(scheduled.0),
            scheduled_arrival_s: known(scheduled.1),
            departure_delay_s: delay(connection.departure_s, scheduled.0),
            arrival_delay_s: delay(connection.arrival_s, scheduled.1),
        })
    }
}
