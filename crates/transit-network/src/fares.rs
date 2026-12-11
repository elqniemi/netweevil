//! Fares of journeys over several feeds.
//!
//! Each ride is priced by the rules of its feed. A rider holds one open
//! ticket for each feed; the tickets do not affect each other, unless the fare
//! model of the request says that its ticket is valid across feeds.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use anyhow::{Result, bail, ensure};
use netweevil_transit::internals::{
    FareContext, FareEngine, FarePricing, FareScratch, FareState, FareStep, Money, Ride,
    RidePricing, StepDetail, from_milli, haversine_m, ride_of_leg, street_distance_m, to_milli,
};
use netweevil_transit::{
    AccessMode, FARE_NONE, TransitBundle, TransitCurrencyFare, TransitFareAttribute,
    TransitFareComponent, TransitFareComponentKind, TransitFareLegRule, TransitFareOptions,
    TransitFareProduct, TransitFareRule, TransitFareSource, TransitFares, TransitFaresV1,
    TransitJourneyFare, TransitLeg, TransitLegType, TransitModeOptions,
};

use crate::network::TransitNetwork;
use crate::numbers::Numbering;
use crate::overlay::{FeedOverlay, NONE};

/// Open tickets a label holds at the same time.
const OPEN_TICKETS: usize = 4;
/// The group of tickets that are valid across feeds.
const SHARED: u16 = u16::MAX;

/// The fare rules of a request for all feeds of a network.
pub(crate) struct FareRules {
    /// `None` for a feed without fare data: its rides count as free.
    engines: Vec<Option<FareEngine>>,
    /// `None` when the feeds have different currencies.
    currency: Option<String>,
    cap: Option<Money>,
}

impl FareRules {
    fn compile(network: &TransitNetwork, options: &TransitFareOptions) -> Result<Self> {
        let known = network
            .feeds()
            .map(|bundle| bundle.feed_id.as_str())
            .collect::<BTreeSet<_>>();
        for feed_id in options.feeds.keys() {
            ensure!(
                known.contains(feed_id.as_str()),
                "fares.feeds names feed '{feed_id}', which the request does not use"
            );
        }
        let mut engines = Vec::new();
        // Names of the model that a feed does not have.
        let mut unknown = None::<BTreeSet<String>>;
        for feed in 0..network.feed_count() {
            let bundle = network.bundle(feed);
            let own = options.for_feed(&bundle.feed_id);
            let priced = network
                .overlay(feed)
                .is_some_and(|overlay| !overlay.fares.route_prices.is_empty());
            // An edit can bring the only prices that a feed has.
            if !has_rules(bundle, &own) && !(priced && own.source == TransitFareSource::Auto) {
                engines.push(None);
                continue;
            }
            let extended;
            let overlay = network.overlay(feed).filter(|overlay| {
                !overlay.stops.is_empty()
                    || !overlay.routes.is_empty()
                    || !overlay.changed_routes.is_empty()
            });
            let bundle = match overlay {
                None => bundle,
                Some(_) => {
                    extended = extended_bundle(network, feed);
                    &extended
                }
            };
            let mut missing = Vec::new();
            let engine = FareEngine::compile_among(bundle, &own, Some(&mut missing))?;
            if engine.is_custom() {
                let missing = missing.into_iter().collect::<BTreeSet<_>>();
                unknown = Some(match unknown {
                    None => missing,
                    Some(unknown) => unknown.intersection(&missing).cloned().collect(),
                });
            }
            engines.push(Some(engine));
        }
        if let Some(problem) = unknown.as_ref().and_then(BTreeSet::first) {
            bail!("{problem} in every feed of the request");
        }
        let currencies = engines
            .iter()
            .flatten()
            .map(|engine| engine.currency.as_str())
            .collect::<BTreeSet<_>>();
        ensure!(
            !currencies.is_empty(),
            "no feed of the request has fare data; give a fare model in fares.model"
        );
        let currency = (currencies.len() == 1)
            .then(|| currencies.first().map(|currency| (*currency).to_owned()))
            .flatten();
        let one_needed = [
            (options.optimize.is_some(), "fares.optimize"),
            (options.cap.is_some(), "fares.cap"),
            (!options.street.is_empty(), "fares.street"),
        ];
        if currency.is_none()
            && let Some((_, name)) = one_needed.iter().find(|(needed, _)| *needed)
        {
            bail!(
                "{name} compares amounts, and the feeds have fares in {}; give fares.currency and fares.exchange_rates",
                currencies.into_iter().collect::<Vec<_>>().join(", ")
            );
        }
        Ok(Self {
            currency,
            cap: options.cap.map(to_milli),
            engines,
        })
    }

    fn group(&self, feed: usize) -> u16 {
        match &self.engines[feed] {
            Some(engine) if engine.crosses_feeds() => SHARED,
            _ => feed as u16,
        }
    }

    fn group_engine(&self, group: u16) -> Option<&FareEngine> {
        if group == SHARED {
            self.engines
                .iter()
                .flatten()
                .find(|engine| engine.crosses_feeds())
        } else {
            self.engines[usize::from(group)].as_ref()
        }
    }

    fn capped(&self, fare: Money) -> Money {
        self.cap.map_or(fare, |cap| fare.min(cap))
    }
}

fn has_rules(bundle: &TransitBundle, options: &TransitFareOptions) -> bool {
    let fares = bundle.fares.as_ref();
    match options.source {
        TransitFareSource::Auto => {
            options.model.is_some() || fares.is_some_and(|fares| fares.has_fare_rules())
        }
        TransitFareSource::Custom => true,
        TransitFareSource::GtfsV1 => fares.is_some_and(|fares| fares.v1.is_some()),
        TransitFareSource::GtfsV2 => fares.is_some_and(|fares| fares.v2.is_some()),
    }
}

/// Gives added routes and stops the fare data that the overlay names for
/// them. `fares` has a place for each route and stop.
pub(crate) fn add_overlay_fares(
    fares: &mut TransitFares,
    overlay: &FeedOverlay,
    route_count: usize,
) {
    let copy = |values: &mut Vec<u32>, to: u32, from: u32| {
        if let Some(value) = values.get(from as usize).copied()
            && let Some(place) = values.get_mut(to as usize)
        {
            *place = value;
        }
    };
    for (&route, &like) in &overlay.fares.routes_like {
        copy(&mut fares.route_agency, route, like);
        if let Some(v2) = &mut fares.v2 {
            copy(&mut v2.route_network, route, like);
        }
    }
    for (&stop, &like) in &overlay.fares.stops_like {
        copy(&mut fares.stop_zone, stop, like);
        if let Some(v2) = &mut fares.v2
            && let Some(areas) = v2.stop_areas.get(like as usize).cloned()
            && let Some(place) = v2.stop_areas.get_mut(stop as usize)
        {
            *place = areas;
        }
    }
    if overlay.fares.route_prices.is_empty() {
        return;
    }
    if !fares.has_fare_rules() {
        fares.v1 = Some(TransitFaresV1::default());
        fares.route_agency.resize(route_count, FARE_NONE);
    }
    for (&route, price) in &overlay.fares.route_prices {
        let id = format!("edit:{}", overlay.route(route).route_id);
        if let Some(v1) = &mut fares.v1 {
            let fare = v1.fares.len() as u32;
            v1.fares.push(TransitFareAttribute {
                fare_id: id.clone(),
                amount: to_milli(price.amount),
                currency: price.currency.clone(),
                payment_method: 0,
                transfers: Some(0),
                transfer_duration_s: None,
                agency: None,
            });
            v1.rules.push(TransitFareRule {
                fare,
                route: Some(route),
                origin_zone: None,
                destination_zone: None,
                contains_zone: None,
            });
        }
        if let Some(v2) = &mut fares.v2 {
            let network = v2.networks.len() as u32;
            v2.networks.push(id.clone());
            if let Some(place) = v2.route_network.get_mut(route as usize) {
                *place = network;
            }
            v2.products.push(TransitFareProduct {
                product_id: id.clone(),
                name: String::new(),
                amount: to_milli(price.amount),
                currency: price.currency.clone(),
                fare_media_id: None,
                rider_category_id: None,
            });
            v2.leg_rules.push(TransitFareLegRule {
                leg_group: None,
                network: Some(network),
                from_area: None,
                to_area: None,
                product_id: id,
                from_timeframe: None,
                to_timeframe: None,
                rule_priority: None,
                transfer_only: false,
            });
        }
    }
}

/// The routes, stops and fares of a feed with those of its overlay.
fn extended_bundle(network: &TransitNetwork, feed: usize) -> TransitBundle {
    let bundle = network.bundle(feed);
    let mut routes = bundle.routes.clone();
    let mut stops = bundle.stops.clone();
    if let Some(overlay) = network.overlay(feed) {
        for (route, changed) in &overlay.changed_routes {
            routes[*route as usize] = changed.clone();
        }
        routes.extend(overlay.routes.iter().cloned());
        stops.extend(overlay.stops.iter().cloned());
    }
    let mut fares = bundle
        .fares
        .clone()
        .map(|fares| fares.resized(stops.len(), routes.len()));
    if let Some(overlay) = network.overlay(feed).filter(|o| !o.fares.is_empty()) {
        add_overlay_fares(fares.get_or_insert_default(), overlay, routes.len());
    }
    TransitBundle {
        schema_version: bundle.schema_version,
        feed_id: bundle.feed_id.clone(),
        source_label: String::new(),
        service_dates: Vec::new(),
        agency_timezone: bundle.agency_timezone.clone(),
        time_origin_unix_s: bundle.time_origin_unix_s,
        fares,
        stops,
        routes,
        trips: Vec::new(),
        shapes: Vec::new(),
        connections: Vec::new(),
        transfer_rules: Vec::new(),
        import_diagnostics: Vec::new(),
        details: None,
    }
}

impl TransitNetwork {
    /// The fare rules for `options`, kept for the next request that has the
    /// same ones.
    pub(crate) fn fare_rules(&self, options: &TransitFareOptions) -> Result<Arc<FareRules>> {
        let mut rules_only = options.clone();
        // Whether there is an objective matters, not which one.
        if let Some(optimize) = &mut rules_only.optimize {
            *optimize = Default::default();
        }
        let key = serde_json::to_string(&rules_only)?;
        let mut cache = self.fare_rules.lock().expect("fare rule cache is poisoned");
        if let Some((known, rules)) = cache.as_ref()
            && *known == key
        {
            return Ok(Arc::clone(rules));
        }
        let rules = Arc::new(FareRules::compile(self, options)?);
        *cache = Some((key, Arc::clone(&rules)));
        Ok(rules)
    }
}

/// The open tickets of a rider, the latest used first. Group numbers are plus
/// one; zero is an empty place.
#[derive(Debug, Clone, Copy, Default)]
pub struct Tickets([(u16, FareState); OPEN_TICKETS]);

impl Tickets {
    fn key(group: u16) -> u16 {
        // Feeds are fewer than `SHARED`, so the sum does not wrap for them.
        if group == SHARED { SHARED } else { group + 1 }
    }

    fn group_of(key: u16) -> u16 {
        if key == SHARED { SHARED } else { key - 1 }
    }

    fn get(&self, group: u16) -> FareState {
        self.open(Self::key(group)).unwrap_or_default()
    }

    fn open(&self, key: u16) -> Option<FareState> {
        self.0
            .iter()
            .find(|(known, _)| *known == key)
            .map(|(_, state)| *state)
    }

    fn iter(&self) -> impl Iterator<Item = (u16, &FareState)> {
        self.0
            .iter()
            .filter(|(key, _)| *key != 0)
            .map(|(key, state)| (*key, state))
    }

    /// The tickets after a ride that leaves `state` open. The ticket used
    /// longest ago goes when there is no place.
    fn with(&self, group: u16, state: FareState) -> Self {
        let key = Self::key(group);
        let mut tickets = [(0, FareState::default()); OPEN_TICKETS];
        let mut places = tickets.iter_mut();
        if state.key != 0
            && let Some(place) = places.next()
        {
            *place = (key, state);
        }
        for (place, kept) in places.zip(self.0.iter().filter(|(known, _)| *known != key)) {
            *place = *kept;
        }
        Self(tickets)
    }
}

/// The fare rules of a request on its network.
pub struct NetworkFares<'a> {
    network: &'a TransitNetwork,
    rules: &'a FareRules,
    feeds: Vec<Option<FareContext<'a>>>,
    /// Positions of the stop sequences of all feeds, those without overtaking
    /// runs first.
    slots: Numbering,
}

impl<'a> NetworkFares<'a> {
    pub(crate) fn new(network: &'a TransitNetwork, rules: &'a FareRules) -> Result<Self> {
        let feeds = network
            .base
            .routers
            .iter()
            .zip(&rules.engines)
            .map(|(router, engine)| {
                Some(FareContext {
                    engine: engine.as_ref()?,
                    index: router.fare_index(),
                    bundle: router.bundle(),
                    departures: router.departure_index(),
                })
            })
            .collect();
        let sizes = network
            .base
            .routers
            .iter()
            .map(|router| {
                let index = router.fare_index();
                (
                    index.slot_count as u32,
                    (index.slot_m.len() - index.slot_count) as u32,
                )
            })
            .collect::<Vec<_>>();
        let slots = Numbering::new(sizes.into_iter())
            .ok_or_else(|| anyhow::anyhow!("the timetables of the feeds are too large"))?;
        Ok(Self {
            network,
            rules,
            feeds,
            slots,
        })
    }

    /// Fails when the fares of two feeds cannot be added.
    pub(crate) fn one_currency(&self) -> Result<()> {
        ensure!(
            self.rules.currency.is_some(),
            "the feeds have fares in different currencies; give fares.currency and fares.exchange_rates"
        );
        Ok(())
    }

    fn engine(&self, feed: usize) -> Option<&'a FareEngine> {
        self.rules.engines[feed].as_ref()
    }

    /// The ride with the numbers and the clock of its feed. A model of the
    /// request keeps the clock of the network, which its tickets share.
    fn local_ride(&self, ride: &Ride) -> (usize, Ride) {
        let (feed, route) = if ride.route == NONE {
            (self.network.stop_feed(ride.board_stop), NONE)
        } else {
            self.network.local_route(ride.route)
        };
        let shift_s = self.shift_s(feed);
        (
            feed,
            Ride {
                route,
                board_stop: self.network.local_stop(ride.board_stop).1,
                alight_stop: self.network.local_stop(ride.alight_stop).1,
                departure_s: ride.departure_s.saturating_sub(shift_s),
                arrival_s: ride.arrival_s.saturating_sub(shift_s),
                ..*ride
            },
        )
    }

    fn shift_s(&self, feed: usize) -> u32 {
        match self.engine(feed) {
            Some(engine) if engine.is_custom() => 0,
            _ => self.network.shift_s(feed),
        }
    }

    /// The ride of a leg, with the numbers of its feed.
    fn ride_of(&self, feed: usize, fares: &FareContext<'_>, leg: &TransitLeg) -> Ride {
        let shift_s = self.network.shift_s(feed);
        let run = self
            .network
            .overlay(feed)
            .and_then(|overlay| Some((overlay, overlay.runs().get(&leg.run_index?)?)));
        let mut ride = match run {
            Some((overlay, run)) => {
                let engine = fares.engine;
                let departure_s = leg.departure_s.saturating_sub(shift_s);
                let arrival_s = leg.arrival_s.saturating_sub(shift_s);
                let board = run.calls.iter().position(|call| {
                    call.departure_s == departure_s
                        && overlay.stop(call.stop).stop_id == leg.from_id
                });
                let board = board.unwrap_or(0);
                let alight = run.calls[board + 1..]
                    .iter()
                    .position(|call| {
                        call.arrival_s == arrival_s && overlay.stop(call.stop).stop_id == leg.to_id
                    })
                    .map_or(run.calls.len() - 1, |calls| board + 1 + calls);
                let calls = &run.calls[board..=alight];
                Ride {
                    route: overlay.trip(run.trip).route_index,
                    board_stop: calls[0].stop,
                    alight_stop: run.calls[alight].stop,
                    departure_s,
                    arrival_s,
                    zones: calls
                        .iter()
                        .fold(0, |zones, call| zones | engine.stop_zone_bit(call.stop)),
                    distance_m: calls
                        .windows(2)
                        .map(|pair| {
                            let (a, b) = (overlay.stop(pair[0].stop), overlay.stop(pair[1].stop));
                            haversine_m(a.lon, a.lat, b.lon, b.lat)
                        })
                        .sum(),
                }
            }
            None => {
                let mut leg = TransitLeg {
                    geometry: Vec::new(),
                    network_path: None,
                    ..leg.clone()
                };
                leg.departure_s = leg.departure_s.saturating_sub(shift_s);
                leg.arrival_s = leg.arrival_s.saturating_sub(shift_s);
                ride_of_leg(fares.bundle, fares.departures, fares, &leg)
            }
        };
        if fares.engine.is_custom() {
            ride.departure_s += shift_s;
            ride.arrival_s += shift_s;
        }
        ride
    }
}

impl RidePricing for NetworkFares<'_> {
    fn stop_zone_bit(&self, stop_index: u32) -> u64 {
        self.zone_bit(stop_index)
    }

    fn price(&self, rides: &[Ride]) -> (Money, bool) {
        let mut groups = BTreeMap::<u16, (Vec<Ride>, Vec<usize>)>::new();
        let mut priced = true;
        for ride in rides {
            let (feed, ride) = self.local_ride(ride);
            if self.engine(feed).is_none() {
                priced = false;
                continue;
            }
            let group = groups.entry(self.rules.group(feed)).or_default();
            group.0.push(ride);
            group.1.push(feed);
        }
        let mut sum = 0;
        for (rides, feeds) in groups.values() {
            let (total, steps) = FareEngine::price_rides_with(rides, |ride| {
                self.engine(feeds[ride]).expect("the group has an engine")
            });
            sum += total;
            priced &= steps.iter().all(|step| step.detail != StepDetail::Unpriced);
        }
        (self.rules.capped(sum), priced)
    }

    fn currency(&self) -> &str {
        self.rules.currency.as_deref().unwrap_or_default()
    }

    fn source(&self) -> TransitFareSource {
        let mut sources = self
            .rules
            .engines
            .iter()
            .flatten()
            .map(|engine| engine.source);
        let first = sources.next().unwrap_or_default();
        if sources.all(|source| source == first) {
            first
        } else {
            TransitFareSource::Auto
        }
    }
}

impl FarePricing for NetworkFares<'_> {
    type Tickets = Tickets;
    /// The lookups of each feed, and the steps of one engine.
    type Scratch = (BTreeMap<usize, FareScratch>, Vec<FareStep>);

    fn needs_distance(&self) -> bool {
        self.rules
            .engines
            .iter()
            .flatten()
            .any(|engine| engine.needs_distance)
    }

    fn needs_zones(&self) -> bool {
        self.rules
            .engines
            .iter()
            .flatten()
            .any(FareEngine::needs_zones)
    }

    #[inline]
    fn zone_bit(&self, stop_index: u32) -> u64 {
        let (feed, stop) = self.network.local_stop(stop_index);
        self.engine(feed)
            .map_or(0, |engine| engine.stop_zone_bit(stop))
    }

    fn board_class(&self, stop_index: u32) -> Option<u32> {
        const CLASS_BITS: u32 = 20;
        const NO_ZONE: u32 = (1 << CLASS_BITS) - 1;
        let (feed, stop) = self.network.local_stop(stop_index);
        let class = match self.engine(feed)?.board_class(stop)? {
            FARE_NONE => NO_ZONE,
            class if class < NO_ZONE => class,
            _ => return None,
        };
        (feed < 1 << (32 - CLASS_BITS)).then_some((feed as u32) << CLASS_BITS | class)
    }

    fn transitions(
        &self,
        tickets: &Tickets,
        ride: &Ride,
        horizon_s: u32,
        (scratches, steps): &mut Self::Scratch,
        out: &mut Vec<FareStep<Tickets>>,
    ) {
        out.clear();
        let (feed, ride) = self.local_ride(ride);
        let Some(engine) = self.engine(feed) else {
            out.push(FareStep {
                state: *tickets,
                delta: 0,
                detail: StepDetail::Unpriced,
                time_free: true,
            });
            return;
        };
        let group = self.rules.group(feed);
        engine.transitions(
            &tickets.get(group),
            &ride,
            horizon_s.saturating_sub(self.shift_s(feed)),
            scratches.entry(feed).or_default(),
            steps,
        );
        out.extend(steps.iter().map(|step| FareStep {
            state: tickets.with(group, step.state),
            delta: step.delta,
            detail: step.detail,
            time_free: step.time_free,
        }));
    }

    /// The tickets of different groups do not affect each other, so the rules
    /// of one group decide when only its ticket differs.
    fn dominates(&self, a: &Tickets, cost_a: Money, b: &Tickets, cost_b: Money) -> bool {
        if cost_a > cost_b {
            return false;
        }
        let mut differing = None;
        for (key, state_b) in b.iter() {
            let state_a = a.open(key).unwrap_or_default();
            if state_a == *state_b {
                continue;
            }
            if differing.replace((key, state_a, *state_b)).is_some() {
                return false;
            }
        }
        differing.is_none_or(|(key, state_a, state_b)| {
            self.rules
                .group_engine(Tickets::group_of(key))
                .is_some_and(|engine| engine.dominates(&state_a, cost_a, &state_b, cost_b))
        })
    }

    fn floor(&self, tickets: &Tickets, paid: Money) -> Money {
        let refundable = tickets
            .iter()
            .filter_map(|(key, state)| {
                let engine = self.rules.group_engine(Tickets::group_of(key))?;
                Some(engine.refundable(state))
            })
            .sum::<Money>();
        self.rules.capped(paid - refundable)
    }

    fn capped(&self, fare: Money) -> Money {
        self.rules.capped(fare)
    }

    fn time_varying_in(&self, from_s: u32, to_s: u32) -> bool {
        self.rules.engines.iter().enumerate().any(|(feed, engine)| {
            let shift_s = self.shift_s(feed);
            engine.as_ref().is_some_and(|engine| {
                engine.time_varying_in(from_s.saturating_sub(shift_s), to_s.saturating_sub(shift_s))
            })
        })
    }

    fn has_street_costs(&self) -> bool {
        self.rules
            .engines
            .iter()
            .flatten()
            .any(FareEngine::has_street_costs)
    }

    fn street_cost(&self, mode: AccessMode, time_s: u32, distance_m: f64) -> Money {
        // All feeds have the street costs of the request.
        self.rules
            .engines
            .iter()
            .flatten()
            .next()
            .map_or(0, |engine| engine.street_cost(mode, time_s, distance_m))
    }

    fn is_specific_origin(&self, stop_index: u32) -> bool {
        let (feed, stop) = self.network.local_stop(stop_index);
        self.network.base.routers[feed]
            .fare_index()
            .specific_origins
            .contains(&stop)
    }

    #[inline]
    fn slot(&self, connection_index: u32) -> u32 {
        let (feed, local) = self.network.local_connection(connection_index);
        match self.network.base.routers[feed]
            .fare_index()
            .slot
            .get(local as usize)
        {
            Some(&slot) if slot != NONE => self.slots.global(feed, slot),
            _ => NONE,
        }
    }

    fn slot_count(&self) -> usize {
        self.slots.base_len() as usize
    }

    #[inline]
    fn slot_m(&self, slot: u32) -> Option<f64> {
        if slot >= self.slots.len() {
            return None;
        }
        let (feed, local) = self.slots.local(slot);
        self.network.base.routers[feed]
            .fare_index()
            .slot_m
            .get(local as usize)
            .copied()
    }

    fn stop_slots(&self, stop_index: u32) -> u32 {
        let (feed, local) = self.network.local_stop(stop_index);
        if self
            .network
            .overlay(feed)
            .is_some_and(|overlay| overlay.touches(local))
        {
            return NONE;
        }
        self.network.base.routers[feed]
            .fare_index()
            .stop_slots
            .get(local as usize)
            .copied()
            .unwrap_or(NONE)
    }

    fn journey_fare(&self, modes: &TransitModeOptions, legs: &[TransitLeg]) -> TransitJourneyFare {
        let mut groups = BTreeMap::<u16, (Vec<(usize, Ride)>, Vec<usize>)>::new();
        let mut components = Vec::new();
        let mut complete = true;
        let mut street_cost = 0;
        let line = |kind, amount: Money, leg_indexes| TransitFareComponent {
            kind,
            amount: from_milli(amount),
            leg_indexes,
            fare_id: None,
            name: None,
            leg_group_id: None,
            transfer_from_leg_index: None,
            feed_id: None,
            currency: None,
        };
        let feed_name = |feed: usize| {
            self.network
                .name_feeds
                .then(|| self.network.bundle(feed).feed_id.clone())
        };
        for (index, leg) in legs.iter().enumerate() {
            match leg.leg_type {
                TransitLegType::Transit => {
                    let feed = leg
                        .feed_id
                        .as_deref()
                        .and_then(|feed_id| self.network.feed_index(feed_id))
                        .unwrap_or(0);
                    let Some(fares) = &self.feeds[feed] else {
                        complete = false;
                        components.push(TransitFareComponent {
                            feed_id: feed_name(feed),
                            ..line(TransitFareComponentKind::Unpriced, 0, vec![index])
                        });
                        continue;
                    };
                    let group = groups.entry(self.rules.group(feed)).or_default();
                    group.0.push((index, self.ride_of(feed, fares, leg)));
                    group.1.push(feed);
                }
                TransitLegType::Access | TransitLegType::Egress if self.has_street_costs() => {
                    let mode = leg.street_mode.unwrap_or_default();
                    let time_s = leg.arrival_s.saturating_sub(leg.departure_s);
                    let path_m = leg.network_path.as_ref().and_then(|path| path.distance_m);
                    let distance_m = street_distance_m(mode, time_s, path_m, modes);
                    let amount = self.street_cost(mode, time_s, distance_m);
                    if amount != 0 {
                        street_cost += amount;
                        components.push(TransitFareComponent {
                            name: Some(mode.label().to_string()),
                            ..line(TransitFareComponentKind::Street, amount, vec![index])
                        });
                    }
                }
                _ => {}
            }
        }
        let mixed = self.rules.currency.is_none();
        let mut by_currency = BTreeMap::<&str, Money>::new();
        for (rides, feeds) in groups.values() {
            let engine = |ride: usize| self.engine(feeds[ride]).expect("the group has an engine");
            let (total, priced, lines) = FareEngine::ticket_lines(rides, |ride| {
                (
                    engine(ride),
                    self.network.bundle(feeds[ride]).fares.as_ref(),
                )
            });
            complete &= priced;
            let currency = engine(0).currency.as_str();
            *by_currency.entry(currency).or_default() += total;
            components.extend(lines.into_iter().map(|mut line| {
                let feed = rides
                    .iter()
                    .position(|(leg, _)| Some(leg) == line.leg_indexes.first())
                    .map(|ride| feeds[ride]);
                line.feed_id = feed.and_then(feed_name);
                line.currency = mixed.then(|| currency.to_owned());
                line
            }));
        }
        components.sort_by_key(|line| line.leg_indexes.first().copied());
        // A journey in one currency has one sum, also when the request could
        // have had several.
        let several = by_currency.len() > 1;
        let sum = by_currency.values().sum::<Money>();
        let fare = self.rules.capped(sum);
        if fare < sum {
            let rides = groups
                .values()
                .flat_map(|(rides, _)| rides.iter().map(|ride| ride.0));
            let mut leg_indexes = rides.collect::<Vec<_>>();
            leg_indexes.sort_unstable();
            components.push(line(TransitFareComponentKind::Cap, fare - sum, leg_indexes));
        }
        let amount = |value: Money| if several { f64::NAN } else { from_milli(value) };
        let currency = match by_currency.first_key_value() {
            Some((currency, _)) if !several => (*currency).to_owned(),
            _ => self.rules.currency.clone().unwrap_or_default(),
        };
        TransitJourneyFare {
            currency,
            fare: amount(fare),
            street_cost: from_milli(street_cost),
            total: amount(fare + street_cost),
            complete,
            source: self.source(),
            components,
            generalized_cost: None,
            roles: Vec::new(),
            by_currency: if several {
                by_currency
                    .into_iter()
                    .map(|(currency, fare)| TransitCurrencyFare {
                        currency: currency.to_owned(),
                        fare: from_milli(fare),
                    })
                    .collect()
            } else {
                Vec::new()
            },
        }
    }
}
