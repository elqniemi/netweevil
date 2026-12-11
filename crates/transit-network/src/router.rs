//! Requests on joined feeds: which feeds, with which live data, and what the
//! result says about both.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex, RwLock};

use anyhow::{Result, ensure};
use netweevil_transit::internals::{
    FarePricing, SearchNetwork, execute_route_on, execute_service_area_on, stop_costs_on,
};
use netweevil_transit::{
    PreparedTransitRouter, StreetTimeEstimator, TransitCancellation, TransitFareOptions,
    TransitFeedRealtime, TransitFeedUse, TransitJourneyFare, TransitLeg, TransitLegType,
    TransitModeOptions, TransitOutcome, TransitQueryTime, TransitRealtimeMode,
    TransitRealtimeReport, TransitRouteRequest, TransitRouteResult, TransitServiceAreaRequest,
    TransitServiceAreaResult, TransitStopCostRequest, TransitStopCosts, TransitStreetAccessModel,
};
use serde::{Deserialize, Serialize};

use crate::added_stop_walks::AddedStopWalks;
use crate::fares::NetworkFares;
use crate::links::{LinkCorrections, PairTable};
use crate::network::{Layer, LinkInputs, NetworkBase, PairCache, StopLink, TransitNetwork};
use crate::network_time::utc;
use crate::overlay::FeedOverlay;
use crate::realtime::{DEFAULT_MAX_AGE_S, RealtimeSnapshot};

/// One feed of a request.
#[derive(Clone)]
pub struct NetworkFeed {
    pub router: Arc<PreparedTransitRouter>,
    /// An edited timetable of the feed.
    pub edits: Option<Arc<FeedOverlay>>,
    pub live: LiveFeed,
}

impl NetworkFeed {
    pub fn scheduled(router: Arc<PreparedTransitRouter>) -> Self {
        Self {
            router,
            edits: None,
            live: LiveFeed::Missing("the feed has no realtime source".to_owned()),
        }
    }
}

#[derive(Clone)]
pub enum LiveFeed {
    Snapshot(Arc<RealtimeSnapshot>),
    /// Why there is none.
    Missing(String),
}

/// What to do with runs that several feeds have.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DuplicateRuns {
    /// Keep one copy of each.
    #[default]
    Merge,
    Keep,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NetworkOptions {
    pub realtime: TransitRealtimeMode,
    pub duplicates: DuplicateRuns,
    pub now_unix_s: i64,
    /// Older live data is not used.
    pub max_age_s: i64,
}

impl NetworkOptions {
    pub fn new(now_unix_s: i64) -> Self {
        Self {
            realtime: TransitRealtimeMode::Off,
            duplicates: DuplicateRuns::Merge,
            now_unix_s,
            max_age_s: DEFAULT_MAX_AGE_S,
        }
    }
}

/// A request with `realtime: required` whose journey uses a feed without live
/// data in time.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealtimeUnavailable {
    /// Feed ids with the reason for each.
    pub feeds: Vec<(String, String)>,
}

impl std::fmt::Display for RealtimeUnavailable {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "the request requires live data, but ")?;
        for (index, (feed_id, reason)) in self.feeds.iter().enumerate() {
            let separator = if index > 0 { "; " } else { "" };
            write!(formatter, "{separator}feed '{feed_id}': {reason}")?;
        }
        Ok(())
    }
}

impl std::error::Error for RealtimeUnavailable {}

/// A cached network and what it was made from.
struct KnownNetwork {
    base: Arc<NetworkBase>,
    overlays: Vec<(Option<Arc<FeedOverlay>>, bool)>,
    merge: bool,
    network: Arc<TransitNetwork>,
}

impl KnownNetwork {
    fn is_for(
        &self,
        base: &Arc<NetworkBase>,
        overlays: &[(Option<Arc<FeedOverlay>>, bool)],
        merge: bool,
    ) -> bool {
        let same = |a: &Option<Arc<FeedOverlay>>, b: &Option<Arc<FeedOverlay>>| match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        Arc::ptr_eq(&self.base, base)
            && self.merge == merge
            && self.overlays.len() == overlays.len()
            && self
                .overlays
                .iter()
                .zip(overlays)
                .all(|(a, b)| same(&a.0, &b.0) && a.1 == b.1)
    }
}

/// Joins prepared feeds and keeps what can be used again: the links and the
/// duplicates of each pair of feeds, and the networks of the latest requests.
#[derive(Default)]
pub struct TransitNetworks {
    pairs: Arc<PairCache>,
    inputs: RwLock<Arc<LinkInputs>>,
    bases: Mutex<Vec<Arc<NetworkBase>>>,
    networks: Mutex<Vec<KnownNetwork>>,
}

impl TransitNetworks {
    const BASES: usize = 4;
    const NETWORKS: usize = 6;

    pub fn new() -> Self {
        Self::default()
    }

    /// Sets the links between feeds that the host knows: corrections, and
    /// routed tables for transfer profiles.
    pub fn set_links(&self, corrections: LinkCorrections, tables: Vec<Arc<PairTable>>) {
        *self.inputs.write().expect("link inputs are poisoned") = Arc::new(LinkInputs {
            corrections,
            tables,
        });
        self.clear();
    }

    fn clear(&self) {
        self.networks
            .lock()
            .expect("network cache is poisoned")
            .clear();
        self.bases
            .lock()
            .expect("network cache is poisoned")
            .clear();
    }

    /// Drops what was kept for a feed that was replaced or removed. The pairs
    /// of the other feeds stay.
    pub fn forget_feed(&self, feed_id: &str) {
        let has = |base: &NetworkBase| {
            base.routers
                .iter()
                .any(|router| router.bundle().feed_id == feed_id)
        };
        self.networks
            .lock()
            .expect("network cache is poisoned")
            .retain(|known| !has(&known.base));
        self.bases
            .lock()
            .expect("network cache is poisoned")
            .retain(|base| !has(base));
        self.pairs.sweep();
    }

    fn base(&self, routers: Vec<Arc<PreparedTransitRouter>>) -> Result<Arc<NetworkBase>> {
        let mut bases = self.bases.lock().expect("network cache is poisoned");
        let known = bases.iter().position(|base| {
            base.routers.len() == routers.len()
                && base
                    .routers
                    .iter()
                    .zip(&routers)
                    .all(|(a, b)| Arc::ptr_eq(a, b))
        });
        if let Some(position) = known {
            bases[position..].rotate_left(1);
            return Ok(Arc::clone(bases.last().expect("a network was found")));
        }
        let inputs = Arc::clone(&self.inputs.read().expect("link inputs are poisoned"));
        let base = Arc::new(NetworkBase::new(routers, Arc::clone(&self.pairs), inputs)?);
        bases.push(Arc::clone(&base));
        if bases.len() > Self::BASES {
            bases.remove(0);
        }
        Ok(base)
    }

    /// The feeds of a request as one network. It is a fixed view: live data
    /// that comes later does not change it.
    pub fn view(&self, feeds: Vec<NetworkFeed>, options: &NetworkOptions) -> Result<NetworkView> {
        self.view_with_walks(feeds, options, None)
    }

    /// Like [`TransitNetworks::view`], with routed walks for the stops that
    /// the edits add.
    pub fn view_with_walks(
        &self,
        mut feeds: Vec<NetworkFeed>,
        options: &NetworkOptions,
        added_walks: Option<Arc<AddedStopWalks>>,
    ) -> Result<NetworkView> {
        feeds.sort_by(|a, b| a.router.bundle().feed_id.cmp(&b.router.bundle().feed_id));
        let base = self.base(feeds.iter().map(|feed| Arc::clone(&feed.router)).collect())?;
        let live = feeds
            .iter()
            .map(|feed| LiveState::of(feed, options))
            .collect::<Vec<_>>();
        let overlays = feeds
            .iter()
            .zip(&live)
            .map(|(feed, live)| match &live.snapshot {
                Some(snapshot) => (Some(Arc::clone(&snapshot.overlay)), true),
                None => (feed.edits.clone(), false),
            })
            .collect::<Vec<_>>();
        let merge = options.duplicates == DuplicateRuns::Merge;
        let known = {
            let networks = self.networks.lock().expect("network cache is poisoned");
            networks
                .iter()
                .find(|known| known.is_for(&base, &overlays, merge))
                .map(|known| Arc::clone(&known.network))
        };
        let network = match known {
            Some(network) => network,
            None => {
                let layers = overlays
                    .iter()
                    .map(|(overlay, live)| Layer {
                        overlay: overlay.clone(),
                        live: *live,
                    })
                    .collect();
                let name_feeds = feeds.len() > 1;
                let network = Arc::new(TransitNetwork::new(
                    Arc::clone(&base),
                    layers,
                    merge,
                    name_feeds,
                )?);
                let mut networks = self.networks.lock().expect("network cache is poisoned");
                networks.push(KnownNetwork {
                    base,
                    overlays,
                    merge,
                    network: Arc::clone(&network),
                });
                if networks.len() > Self::NETWORKS {
                    networks.remove(0);
                }
                network
            }
        };
        Ok(NetworkView {
            network,
            live,
            options: *options,
            added_walks,
            notes: Vec::new(),
        })
    }
}

/// The live data of one feed in one request.
struct LiveState {
    snapshot: Option<Arc<RealtimeSnapshot>>,
    data_time_unix_s: Option<i64>,
    age_s: Option<i64>,
    reason: Option<String>,
}

impl LiveState {
    fn of(feed: &NetworkFeed, options: &NetworkOptions) -> Self {
        let missing = |reason: &str| Self {
            snapshot: None,
            data_time_unix_s: None,
            age_s: None,
            reason: Some(reason.to_owned()),
        };
        if options.realtime == TransitRealtimeMode::Off {
            return missing("the request does not ask for live data");
        }
        let snapshot = match &feed.live {
            LiveFeed::Missing(reason) => return missing(reason),
            LiveFeed::Snapshot(snapshot) => snapshot,
        };
        let same_edits = match (&snapshot.edits, &feed.edits) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        if !snapshot.overlay.is_for(&feed.router) || !same_edits {
            return missing("the live data is not matched to this timetable yet");
        }
        let age_s = (options.now_unix_s - snapshot.data_time_unix_s).max(0);
        let old = age_s > options.max_age_s;
        Self {
            snapshot: (!old).then(|| Arc::clone(snapshot)),
            data_time_unix_s: Some(snapshot.data_time_unix_s),
            age_s: Some(age_s),
            reason: old.then(|| {
                format!(
                    "the live data is {age_s} s old; the limit is {} s",
                    options.max_age_s
                )
            }),
        }
    }
}

/// What a network tells about its feeds.
#[derive(Debug, Clone, Default)]
pub struct NetworkReport {
    /// Empty for a network of one feed.
    pub feeds: Vec<TransitFeedUse>,
    /// Present when the request asks for live data.
    pub realtime: Option<Box<TransitRealtimeReport>>,
    pub diagnostics: Vec<String>,
}

/// The network of one request with the live data it uses.
pub struct NetworkView {
    network: Arc<TransitNetwork>,
    /// In the order of the feeds of the network.
    live: Vec<LiveState>,
    options: NetworkOptions,
    added_walks: Option<Arc<AddedStopWalks>>,
    notes: Vec<String>,
}

impl NetworkView {
    /// Adds lines to the diagnostics of every result, as what is wrong with
    /// the edits of the request.
    pub fn with_notes(mut self, notes: Vec<String>) -> Self {
        self.notes.extend(notes);
        self
    }

    pub fn network(&self) -> &TransitNetwork {
        &self.network
    }

    /// Links between stops of different feeds for a request with `modes`.
    pub fn link_count(&self, modes: &TransitModeOptions) -> Result<usize> {
        self.network.base.link_count(modes)
    }

    /// The links themselves, with the reason for each, and what is wrong with
    /// the corrections. Links to stops that an overlay adds are not listed.
    pub fn stop_links(&self, modes: &TransitModeOptions) -> Result<(Vec<StopLink>, Vec<String>)> {
        self.network.stop_links(modes)
    }

    /// Memory beside the prepared feeds, about.
    pub fn bytes(&self) -> usize {
        let overlays = self
            .network
            .layers
            .iter()
            .filter_map(|layer| layer.overlay.as_ref());
        self.network.base.bytes() + overlays.map(|overlay| overlay.bytes()).sum::<usize>()
    }

    fn search<T>(
        &self,
        modes: &TransitModeOptions,
        fares: Option<&TransitFareOptions>,
        arrive_by: bool,
        bounded: bool,
        estimator: Option<&dyn StreetTimeEstimator>,
        run: impl FnOnce(&crate::network::NetworkRuntime<'_>) -> Result<T>,
    ) -> Result<T> {
        let parts = self
            .network
            .parts(modes, arrive_by, self.added_walks.as_ref())?;
        let rules = fares
            .map(|options| self.network.fare_rules(options))
            .transpose()?;
        let mut runtime = self.network.runtime(&parts, modes, estimator, bounded);
        runtime.fares = rules
            .as_deref()
            .map(|rules| NetworkFares::new(&self.network, rules))
            .transpose()?;
        run(&runtime)
    }

    pub fn execute_route(
        &self,
        request: &TransitRouteRequest,
        estimator: Option<&dyn StreetTimeEstimator>,
    ) -> Result<TransitRouteResult> {
        for (side, point) in [
            ("origin", &request.origin),
            ("destination", &request.destination),
        ] {
            ensure!(
                point.lon.is_finite() && point.lat.is_finite(),
                "transit {side} '{}' needs lon and lat",
                point.id
            );
        }
        let mut result = self.search(
            &request.modes,
            request.fares.as_ref(),
            request.time.arrive_by,
            true,
            estimator,
            |runtime| execute_route_on(runtime, request),
        )?;
        let scheduled = result.outcome == TransitOutcome::Scheduled;
        let legs = result
            .legs
            .iter()
            .chain(result.alternatives.iter().flat_map(|other| &other.legs))
            .filter(|_| scheduled);
        self.require_live(
            legs.filter(|leg| leg.leg_type == TransitLegType::Transit)
                .map(|leg| self.feed_of(leg.feed_id.as_deref()))
                .collect(),
        )?;
        self.report_feeds(&request.time, &mut result.feeds, &mut result.diagnostics)?;
        result.realtime = self.report_live(if scheduled { &result.legs } else { &[] })?;
        Ok(result)
    }

    pub fn execute_service_area(
        &self,
        request: &TransitServiceAreaRequest,
        estimator: Option<&dyn StreetTimeEstimator>,
    ) -> Result<TransitServiceAreaResult> {
        let mut result = self.search(
            &request.modes,
            None,
            request.time.arrive_by,
            false,
            estimator,
            |runtime| execute_service_area_on(runtime, request),
        )?;
        self.report_feeds(&request.time, &mut result.feeds, &mut result.diagnostics)?;
        let stops = result.stops.iter();
        let used = stops.map(|stop| self.feed_of(stop.feed_id.as_deref()));
        self.require_live_around(used.collect(), &request.time)?;
        result.realtime = self.report_live(&[])?;
        Ok(result)
    }

    /// Like [`PreparedTransitRouter::stop_costs`]; stops are numbered as in
    /// [`TransitNetwork::stop`].
    pub fn stop_costs(&self, request: &TransitStopCostRequest<'_>) -> Result<TransitStopCosts> {
        ensure!(
            request.modes.street_access == TransitStreetAccessModel::StraightLine,
            "stop costs use straight-line street access"
        );
        if let Some(options) = request.fares {
            let rules = self.network.fare_rules(options)?;
            NetworkFares::new(&self.network, &rules)?.one_currency()?;
        }
        let costs = self.search(
            request.modes,
            request.fares,
            request.time.arrive_by,
            false,
            None,
            |runtime| stop_costs_on(runtime, runtime.fares(), request),
        )?;
        if self.options.realtime == TransitRealtimeMode::Required {
            let stops = costs.points.iter().flatten();
            let used = stops.map(|stop| self.network.stop_feed(stop.stop_index));
            self.require_live_around(used.collect(), &request.time)?;
        }
        Ok(costs)
    }

    /// Which feeds have service at a time, and what is known of their live
    /// data, as a route result tells it. For callers of
    /// [`NetworkView::stop_costs`].
    pub fn report(&self, time: &TransitQueryTime) -> Result<NetworkReport> {
        let mut report = NetworkReport::default();
        self.report_feeds(time, &mut report.feeds, &mut report.diagnostics)?;
        report.realtime = self.report_live(&[])?;
        Ok(report)
    }

    /// The fare of a journey of this network, given as its legs.
    pub fn journey_fare(
        &self,
        legs: &[TransitLeg],
        modes: &TransitModeOptions,
        options: &TransitFareOptions,
    ) -> Result<TransitJourneyFare> {
        let rules = self.network.fare_rules(options)?;
        Ok(NetworkFares::new(&self.network, &rules)?.journey_fare(modes, legs))
    }

    fn feed_of(&self, feed_id: Option<&str>) -> usize {
        feed_id
            .and_then(|feed_id| self.network.feed_index(feed_id))
            .unwrap_or(0)
    }

    /// Requires the live data of the feeds of the reached stops, or of every
    /// feed in service when no stop was reached.
    fn require_live_around(
        &self,
        mut used: BTreeSet<usize>,
        time: &TransitQueryTime,
    ) -> Result<()> {
        if used.is_empty() && self.options.realtime == TransitRealtimeMode::Required {
            let unix_s = self.network.request_unix_s(&time.datetime)?;
            for feed in 0..self.live.len() {
                if self.network.in_service(feed, unix_s, time.arrive_by)? {
                    used.insert(feed);
                }
            }
        }
        self.require_live(used)
    }

    fn require_live(&self, used: BTreeSet<usize>) -> Result<()> {
        if self.options.realtime != TransitRealtimeMode::Required {
            return Ok(());
        }
        let feeds = used
            .into_iter()
            .filter(|feed| self.live[*feed].snapshot.is_none())
            .map(|feed| {
                (
                    self.network.bundle(feed).feed_id.clone(),
                    self.live[feed].reason.clone().unwrap_or_default(),
                )
            })
            .collect::<Vec<_>>();
        if feeds.is_empty() {
            Ok(())
        } else {
            Err(RealtimeUnavailable { feeds }.into())
        }
    }

    /// Tells which feeds took part, when there are several.
    fn report_feeds(
        &self,
        time: &TransitQueryTime,
        feeds: &mut Vec<TransitFeedUse>,
        diagnostics: &mut Vec<String>,
    ) -> Result<()> {
        diagnostics.extend(self.notes.iter().cloned());
        if !self.network.name_feeds {
            return Ok(());
        }
        let unix_s = self.network.request_unix_s(&time.datetime)?;
        for (feed, bundle) in self.network.feeds().enumerate() {
            let in_service = self.network.in_service(feed, unix_s, time.arrive_by)?;
            let date = |date: Option<&String>| date.cloned().unwrap_or_default();
            let (start, end) = (
                date(bundle.service_dates.first()),
                date(bundle.service_dates.last()),
            );
            if !in_service {
                diagnostics.push(format!(
                    "feed '{}' has no service at the requested time; its timetable covers {start} to {end}",
                    bundle.feed_id
                ));
            }
            let merged = &self.network.merged[feed];
            feeds.push(TransitFeedUse {
                feed_id: bundle.feed_id.clone(),
                agency_timezone: bundle.agency_timezone.clone(),
                service_start_date: start,
                service_end_date: end,
                in_service,
                merged_run_count: merged.count,
                merged_into: merged
                    .into
                    .iter()
                    .map(|feed| self.network.bundle(*feed).feed_id.clone())
                    .collect(),
            });
        }
        Ok(())
    }

    fn report_live(&self, legs: &[TransitLeg]) -> Result<Option<Box<TransitRealtimeReport>>> {
        if self.options.realtime == TransitRealtimeMode::Off {
            return Ok(None);
        }
        let mut feeds = Vec::new();
        for (bundle, live) in self.network.feeds().zip(&self.live) {
            feeds.push(TransitFeedRealtime {
                feed_id: bundle.feed_id.clone(),
                used: live.snapshot.is_some(),
                data_time: live.data_time_unix_s.map(utc).transpose()?,
                age_s: live.age_s,
                reason: live.reason.clone(),
            });
        }
        let mut alerts = Vec::new();
        for (feed, live) in self.live.iter().enumerate() {
            let Some(snapshot) = &live.snapshot else {
                continue;
            };
            let origin_unix_s = self.network.time_origin_unix_s();
            alerts.extend(snapshot.alerts.iter().filter_map(|alert| {
                let own = legs
                    .iter()
                    .enumerate()
                    .filter(|(_, leg)| self.feed_of(leg.feed_id.as_deref()) == feed);
                alert.for_legs(&snapshot.lookup, origin_unix_s, own)
            }));
        }
        Ok(Some(Box::new(TransitRealtimeReport {
            mode: self.options.realtime,
            used: self.live.iter().any(|live| live.snapshot.is_some()),
            feeds,
            cancellations: self.cancellations(legs),
            alerts,
        })))
    }

    /// Cancelled runs that leave the stop of a boarding between the time the
    /// rider is there and the departure, and go to where the rider alights.
    fn cancellations(&self, legs: &[TransitLeg]) -> Vec<TransitCancellation> {
        let mut found = BTreeMap::new();
        for (index, leg) in legs.iter().enumerate() {
            if leg.leg_type != TransitLegType::Transit {
                continue;
            }
            let feed = self.feed_of(leg.feed_id.as_deref());
            let Some(snapshot) = &self.live[feed].snapshot else {
                continue;
            };
            let lookup = &snapshot.lookup;
            let (Some(from), Some(to)) = (lookup.stop(&leg.from_id), lookup.stop(&leg.to_id))
            else {
                continue;
            };
            let shift_s = self.network.shift_s(feed);
            let there_s = index
                .checked_sub(1)
                .map_or(0, |previous| legs[previous].arrival_s)
                .saturating_sub(shift_s);
            let departure_s = leg.departure_s.saturating_sub(shift_s);
            let start = snapshot
                .cancelled
                .partition_point(|call| (call.stop, call.departure_s) < (from, there_s));
            for call in snapshot.cancelled[start..]
                .iter()
                .take_while(|call| call.stop == from && call.departure_s < departure_s)
            {
                let bundle = self.network.bundle(feed);
                let goes_there = lookup
                    .runs(call.trip)
                    .find(|run| run.run == call.run)
                    .is_some_and(|run| {
                        lookup
                            .calls(&run)
                            .iter()
                            .any(|later| later.stop == to && later.arrival_s >= call.departure_s)
                    });
                if !goes_there {
                    continue;
                }
                let trip = &bundle.trips[call.trip as usize];
                let route = &bundle.routes[trip.route_index as usize];
                let stop = &bundle.stops[from as usize];
                found.insert(
                    (call.departure_s + shift_s, feed, call.run),
                    TransitCancellation {
                        feed_id: bundle.feed_id.clone(),
                        route_id: route.route_id.clone(),
                        route_short_name: route.short_name.clone(),
                        trip_id: trip.trip_id.clone(),
                        headsign: trip.headsign.clone(),
                        stop_id: stop.stop_id.clone(),
                        stop_name: stop.name.clone(),
                        scheduled_departure_s: call.departure_s + shift_s,
                    },
                );
            }
        }
        found.into_values().collect()
    }
}
