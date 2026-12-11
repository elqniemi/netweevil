//! Fare rules compiled for one request, and the pricing of journeys.
//!
//! A journey's fare is the cheapest way to pay for its rides under the
//! rules. Pricing walks the rides in order with a small state, the "open
//! ticket": what the rider holds after a ride that can still make the next
//! ride cheaper. Each ride either buys a new ticket or continues the open
//! one, and both choices are followed, so the minimum over all sequences of
//! choices is the fare. [`FareEngine::price_rides`] takes that minimum for a
//! finished journey; the cost-aware search carries the same states in its
//! labels and compares them with [`FareEngine::dominates`], so both price a
//! journey identically.

use std::collections::{BTreeSet, HashMap};

use anyhow::{Result, anyhow, bail};

use crate::fare_model::{
    FARE_NONE, TransitFareComponent, TransitFareComponentKind, TransitFareModel,
    TransitFareOptions, TransitFareSource, TransitFares, TransitFaresV1, TransitFaresV2,
    TransitJourneyFare, from_milli, to_milli,
};
use crate::model::{AccessMode, TransitBundle};
use crate::runtime::StateMap;

/// Thousandths of a currency unit.
pub type Money = i64;

/// The open ticket after a ride. The meaning of the fields depends on the
/// fare model; `key == 0` is "no open ticket" in all of them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct FareState {
    /// Fares V1: origin zone of the open ticket, plus two. Fares V2: leg
    /// group of the last ride, plus one. Request model: 1.
    pub key: u32,
    /// Fares V1: fare classes that can still cover the ticket.
    pub set: u64,
    /// Fares V1: `contains_id` zones the ticket has passed through.
    pub zones: u64,
    /// Start of the ticket's time limit (V2: departure of the last ride).
    /// Clamped to the search horizon so that tickets which cannot expire
    /// within it compare equal. `u32::MAX` when no limit applies.
    pub anchor_a: u32,
    /// Fares V2: arrival of the last ride, clamped like `anchor_a`.
    pub anchor_b: u32,
    /// Fares V1: price of the open ticket so far. Fares V2: what the last
    /// ride added, which a "transfer product alone" rule replaces. Request
    /// model: highest ride fare paid on the ticket.
    pub open: Money,
    /// Transfers used on the ticket.
    pub count: u8,
}

/// One vehicle ride of a journey, boarding to alighting.
#[derive(Debug, Clone, Copy)]
pub struct Ride {
    pub route: u32,
    pub board_stop: u32,
    pub alight_stop: u32,
    pub departure_s: u32,
    pub arrival_s: u32,
    /// `contains_id` zones of the stops from boarding to alighting.
    pub zones: u64,
    /// Distance along the stops of the ride.
    pub distance_m: f64,
}

/// One way to pay for a ride.
#[derive(Debug, Clone, Copy)]
pub struct FareStep<S = FareState> {
    pub state: S,
    /// Change of the fare paid so far. Negative when a longer ticket is
    /// cheaper than the one it replaces.
    pub delta: Money,
    pub detail: StepDetail,
    /// A later boarding of the same ride cannot leave a better ticket.
    pub time_free: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepDetail {
    /// No fare rule matches the ride; it counts as free.
    Unpriced,
    /// A new ticket. `fare` is a fare attribute (V1) or product row (V2).
    New { fare: u32, group: u32 },
    /// The open ticket continues. `fare` is the fare that now covers the
    /// ticket (V1), or the transfer or leg product (V2), or [`FARE_NONE`].
    Continue { fare: u32, group: u32 },
}

/// Per-search memory of the engine: fare lookups that repeat for every
/// boarding of the same stop pair.
#[derive(Default)]
pub struct FareScratch {
    /// Fares V2 leg options per `(network, board stop, alight stop,
    /// departure period, arrival period)` as a range of `pool`.
    leg_cache: StateMap<(u32, u32, u32, u32, u32), (u32, u32)>,
    pool: Vec<LegOption>,
}

#[derive(Debug, Clone, Copy, Default)]
struct StreetRate {
    flat: Money,
    per_km: f64,
    per_min: f64,
}

pub struct FareEngine {
    pub currency: String,
    pub source: TransitFareSource,
    model: Model,
    cap: Option<Money>,
    street: [Option<StreetRate>; 3],
    /// Per stop, its `contains_id` zone bit (Fares V1 with contains rules).
    stop_zone_bits: Vec<u64>,
    /// Whether rides must carry their distance.
    pub needs_distance: bool,
}

enum Model {
    V1(V1),
    V2(V2),
    Custom(Custom),
}

fn street_slot(mode: AccessMode) -> usize {
    match mode {
        AccessMode::Walk => 0,
        AccessMode::Bicycle => 1,
        AccessMode::Car => 2,
    }
}

/// Start of a time limit, clamped so every ticket that stays valid until
/// `horizon_s` holds the same value. A limit check against the clamped value
/// gives the true answer for every time up to the horizon.
fn clamp_anchor(time_s: u32, shortest_limit_s: Option<u32>, horizon_s: u32) -> (u32, bool) {
    match shortest_limit_s {
        None => (u32::MAX, true),
        Some(limit_s) => {
            let saturated = horizon_s.saturating_sub(limit_s);
            (time_s.min(saturated), time_s >= saturated)
        }
    }
}

impl FareEngine {
    pub fn compile(bundle: &TransitBundle, options: &TransitFareOptions) -> Result<Self> {
        Self::compile_among(bundle, options, None)
    }

    /// The rules of one feed among several. A model of the request can name
    /// routes, agencies and zones of other feeds: names that this feed does
    /// not have go to `unknown`.
    pub fn compile_among(
        bundle: &TransitBundle,
        options: &TransitFareOptions,
        unknown: Option<&mut Vec<String>>,
    ) -> Result<Self> {
        let own;
        let options = if options.feeds.is_empty() {
            options
        } else {
            own = options.for_feed(&bundle.feed_id);
            &own
        };
        let converted = converted_fares(bundle.fares.as_ref(), options)?;
        let fares = converted.as_ref().or(bundle.fares.as_ref());
        let source = match options.source {
            TransitFareSource::Auto => {
                if options.model.is_some() {
                    TransitFareSource::Custom
                } else if fares.is_some_and(|fares| fares.v2.is_some()) {
                    TransitFareSource::GtfsV2
                } else if fares.is_some_and(|fares| fares.v1.is_some()) {
                    TransitFareSource::GtfsV1
                } else {
                    bail!(
                        "feed '{}' has no fare data; give a fare model in fares.model",
                        bundle.feed_id
                    );
                }
            }
            source => source,
        };
        let mut stop_zone_bits = Vec::new();
        let (model, currency) = match source {
            TransitFareSource::Custom => {
                let model = options
                    .model
                    .as_ref()
                    .ok_or_else(|| anyhow!("fares.source is custom but fares.model is missing"))?;
                let rate = options.rate_of(&model.currency)?;
                (
                    Model::Custom(Custom::compile(bundle, model, rate, unknown)?),
                    match (rate, &options.currency) {
                        (Some(_), Some(currency)) => currency.clone(),
                        _ => model.currency.clone(),
                    },
                )
            }
            TransitFareSource::GtfsV2 => {
                let (fares, v2) = fares
                    .and_then(|fares| Some((fares, fares.v2.as_ref()?)))
                    .ok_or_else(|| anyhow!("feed '{}' has no GTFS Fares V2", bundle.feed_id))?;
                let (v2, currency) = V2::compile(fares, v2, options)?;
                (Model::V2(v2), currency)
            }
            TransitFareSource::GtfsV1 => {
                let (fares, v1) = fares
                    .and_then(|fares| Some((fares, fares.v1.as_ref()?)))
                    .ok_or_else(|| anyhow!("feed '{}' has no GTFS Fares V1", bundle.feed_id))?;
                let (v1, currency, bits) = V1::compile(bundle, fares, v1)?;
                stop_zone_bits = bits;
                (Model::V1(v1), currency)
            }
            TransitFareSource::Auto => unreachable!("resolved above"),
        };
        let mut street = [None; 3];
        for (mode, cost) in &options.street {
            for (name, value) in [
                ("flat", cost.flat),
                ("per_km", cost.per_km),
                ("per_min", cost.per_min),
            ] {
                if !value.is_finite() || value < 0.0 {
                    bail!(
                        "fares.street.{}.{name} must be finite and non-negative",
                        mode.label()
                    );
                }
            }
            street[street_slot(*mode)] = Some(StreetRate {
                flat: to_milli(cost.flat),
                per_km: cost.per_km,
                per_min: cost.per_min,
            });
        }
        let cap = match options.cap {
            Some(cap) if !cap.is_finite() || cap < 0.0 => {
                bail!("fares.cap must be finite and non-negative")
            }
            cap => cap.map(to_milli),
        };
        let needs_distance = matches!(&model, Model::Custom(custom) if custom.per_km != 0.0);
        Ok(Self {
            currency,
            source,
            model,
            cap,
            street,
            stop_zone_bits,
            needs_distance,
        })
    }

    /// The `contains_id` zone bit of a stop; zero when zones do not matter.
    #[inline]
    pub fn stop_zone_bit(&self, stop_index: u32) -> u64 {
        self.stop_zone_bits
            .get(stop_index as usize)
            .copied()
            .unwrap_or(0)
    }

    pub fn needs_zones(&self) -> bool {
        !self.stop_zone_bits.is_empty()
    }

    /// Boarding stops with the same class are the same to every fare rule.
    /// `None` when rides also differ by the stops they pass.
    pub fn board_class(&self, stop_index: u32) -> Option<u32> {
        if self.needs_distance || self.needs_zones() {
            return None;
        }
        let class = |classes: &[u32]| classes.get(stop_index as usize).copied();
        match &self.model {
            Model::V1(model) => class(&model.stop_zone),
            Model::V2(model) => class(&model.stop_class),
            Model::Custom(model) if model.zone_fares.is_empty() => Some(0),
            Model::Custom(model) => class(&model.stop_zone),
        }
    }

    /// Every way to pay for `ride` holding `state`. `horizon_s` is the latest
    /// time a later ride can start or end; pricing a finished journey passes
    /// `u32::MAX`.
    pub fn transitions(
        &self,
        state: &FareState,
        ride: &Ride,
        horizon_s: u32,
        scratch: &mut FareScratch,
        out: &mut Vec<FareStep>,
    ) {
        out.clear();
        match &self.model {
            Model::V1(model) => model.transitions(state, ride, horizon_s, out),
            Model::V2(model) => model.transitions(state, ride, horizon_s, scratch, out),
            Model::Custom(model) => model.transitions(state, ride, horizon_s, out),
        }
        if out.is_empty() {
            out.push(FareStep {
                state: FareState::default(),
                delta: 0,
                detail: StepDetail::Unpriced,
                time_free: true,
            });
        }
    }

    /// Whether a rider holding `a` having paid `cost_a` pays no more than one
    /// holding `b` having paid `cost_b`, whatever rides follow.
    pub fn dominates(&self, a: &FareState, cost_a: Money, b: &FareState, cost_b: Money) -> bool {
        if cost_a > cost_b {
            return false;
        }
        // Any ticket is at least as good as none: a new one costs the same.
        if b.key == 0 {
            return true;
        }
        // A ticket that charges the difference to dearer rides is worth at
        // most the fare already paid on it: a rider who is that much ahead
        // buys a new ticket and stays ahead.
        if let Model::Custom(model) = &self.model
            && model.pays_difference()
            && cost_a <= cost_b - b.open
        {
            return true;
        }
        if a.count > b.count || a.anchor_a < b.anchor_a {
            return false;
        }
        if a.key != b.key {
            return match &self.model {
                Model::V1(model) => model.dominates_across(a, cost_a, b, cost_b),
                _ => false,
            };
        }
        match &self.model {
            Model::V1(_) => {
                a.set & b.set == b.set && a.zones == b.zones && cost_a - a.open <= cost_b - b.open
            }
            Model::V2(_) => a.anchor_b >= b.anchor_b && cost_a - a.open <= cost_b - b.open,
            Model::Custom(_) => cost_a - a.open <= cost_b - b.open,
        }
    }

    /// The least the fare can still become after `paid` with ticket `state`.
    pub fn floor(&self, state: &FareState, paid: Money) -> Money {
        self.capped(paid - self.refundable(state))
    }

    pub fn capped(&self, fare: Money) -> Money {
        self.cap.map_or(fare, |cap| fare.min(cap))
    }

    /// Whether fares depend on the clock somewhere in `(from_s, to_s]`,
    /// beyond ticket time limits.
    pub fn time_varying_in(&self, from_s: u32, to_s: u32) -> bool {
        match &self.model {
            Model::V2(model) => {
                let start = model
                    .timeframe_breaks
                    .partition_point(|time_s| *time_s <= from_s);
                model
                    .timeframe_breaks
                    .get(start)
                    .is_some_and(|time_s| *time_s <= to_s)
            }
            _ => false,
        }
    }

    pub fn has_street_costs(&self) -> bool {
        self.street.iter().any(Option::is_some)
    }

    pub fn street_cost(&self, mode: AccessMode, time_s: u32, distance_m: f64) -> Money {
        self.street[street_slot(mode)].map_or(0, |rate| {
            rate.flat
                + to_milli(
                    rate.per_km * distance_m / 1000.0 + rate.per_min * f64::from(time_s) / 60.0,
                )
        })
    }

    /// The cheapest way to pay for `rides`, one step per ride.
    pub fn price_rides(&self, rides: &[Ride]) -> (Money, Vec<FareStep>) {
        Self::price_rides_with(rides, |_| self)
    }

    /// The same with the engine of each ride. They are the rules of one
    /// ticket, so the rides of different feeds only go together when the
    /// same model prices them.
    pub fn price_rides_with<'e>(
        rides: &[Ride],
        engine_of: impl Fn(usize) -> &'e FareEngine,
    ) -> (Money, Vec<FareStep>) {
        struct Entry {
            state: FareState,
            cost: Money,
            previous: usize,
            step: Option<FareStep>,
        }
        let mut layers = vec![vec![Entry {
            state: FareState::default(),
            cost: 0,
            previous: 0,
            step: None,
        }]];
        let mut steps = Vec::new();
        let mut scratch = FareScratch::default();
        for (position, ride) in rides.iter().enumerate() {
            let engine = engine_of(position);
            let current = layers.last().expect("layers start non-empty");
            let mut next = Vec::<Entry>::new();
            let mut slots = HashMap::<FareState, usize>::new();
            for (index, entry) in current.iter().enumerate() {
                engine.transitions(&entry.state, ride, u32::MAX, &mut scratch, &mut steps);
                for step in &steps {
                    let cost = entry.cost + step.delta;
                    let candidate = Entry {
                        state: step.state,
                        cost,
                        previous: index,
                        step: Some(*step),
                    };
                    match slots.get(&step.state) {
                        Some(&slot) if next[slot].cost <= cost => {}
                        Some(&slot) => next[slot] = candidate,
                        None => {
                            slots.insert(step.state, next.len());
                            next.push(candidate);
                        }
                    }
                }
            }
            layers.push(next);
        }
        let last = layers.last().expect("layers start non-empty");
        let mut cursor = (0..last.len())
            .min_by_key(|index| last[*index].cost)
            .expect("every ride has at least one step");
        let total = last[cursor].cost;
        let mut chosen = Vec::with_capacity(rides.len());
        for layer in layers.iter().skip(1).rev() {
            let entry = &layer[cursor];
            chosen.push(entry.step.expect("ride layers hold steps"));
            cursor = entry.previous;
        }
        chosen.reverse();
        (total, chosen)
    }

    /// The tickets of `rides`, given with the index of their leg: the sum
    /// before a cap, whether a rule priced every ride, and one line for each
    /// payment. `rules_of` gives the rules of each ride.
    pub fn ticket_lines<'e>(
        rides: &[(usize, Ride)],
        rules_of: impl Fn(usize) -> (&'e FareEngine, Option<&'e TransitFares>),
    ) -> (Money, bool, Vec<TransitFareComponent>) {
        let only_rides = rides.iter().map(|(_, ride)| *ride).collect::<Vec<_>>();
        let (total, steps) = Self::price_rides_with(&only_rides, |ride| rules_of(ride).0);
        let mut components = Vec::<TransitFareComponent>::new();
        let mut complete = true;
        for (position, ((leg_index, _), step)) in rides.iter().zip(&steps).enumerate() {
            let (engine, fares) = rules_of(position);
            // V1 tickets cover several rides at one price; the other models
            // charge per ride.
            let grouped = matches!(engine.model, Model::V1(_));
            let (fare_id, name, leg_group_id) = engine.describe(fares, step.detail);
            match step.detail {
                StepDetail::Continue { .. } if grouped => {
                    let ticket = components
                        .last_mut()
                        .expect("a ticket continues an earlier one");
                    ticket.amount += from_milli(step.delta);
                    ticket.leg_indexes.push(*leg_index);
                    ticket.fare_id = fare_id;
                }
                detail => {
                    let kind = match detail {
                        StepDetail::Unpriced => {
                            complete = false;
                            TransitFareComponentKind::Unpriced
                        }
                        StepDetail::New { .. } => TransitFareComponentKind::Fare,
                        StepDetail::Continue { .. } => TransitFareComponentKind::Transfer,
                    };
                    components.push(TransitFareComponent {
                        kind,
                        amount: from_milli(step.delta),
                        leg_indexes: vec![*leg_index],
                        fare_id,
                        name,
                        leg_group_id,
                        transfer_from_leg_index: (kind == TransitFareComponentKind::Transfer)
                            .then(|| rides[position - 1].0),
                        feed_id: None,
                        currency: None,
                    });
                }
            }
        }
        (total, complete, components)
    }

    /// Whether open tickets carry over to the other feeds this model prices.
    pub fn crosses_feeds(&self) -> bool {
        matches!(&self.model, Model::Custom(custom)
            if custom.transfer.as_ref().is_some_and(|transfer| transfer.across_feeds))
    }

    /// Whether fares and tickets depend on times of day of the feed.
    pub fn is_custom(&self) -> bool {
        matches!(self.model, Model::Custom(_))
    }

    /// The part of the paid fare that a later ride can still take back.
    pub fn refundable(&self, state: &FareState) -> Money {
        match &self.model {
            Model::Custom(_) => 0,
            Model::V1(_) | Model::V2(_) => state.open,
        }
    }

    /// The reported fare of a journey: `rides` with the index of their leg,
    /// and street legs as `(leg index, mode, seconds, metres)`.
    pub fn journey_fare(
        &self,
        bundle: &TransitBundle,
        rides: &[(usize, Ride)],
        street_legs: &[(usize, AccessMode, u32, f64)],
    ) -> TransitJourneyFare {
        let (total, complete, mut components) =
            Self::ticket_lines(rides, |_| (self, bundle.fares.as_ref()));
        let fare = self.capped(total);
        if fare < total {
            components.push(TransitFareComponent {
                kind: TransitFareComponentKind::Cap,
                amount: from_milli(fare - total),
                leg_indexes: rides.iter().map(|(leg_index, _)| *leg_index).collect(),
                fare_id: None,
                name: None,
                leg_group_id: None,
                transfer_from_leg_index: None,
                feed_id: None,
                currency: None,
            });
        }
        let mut street_cost = 0;
        for &(leg_index, mode, time_s, distance_m) in street_legs {
            let amount = self.street_cost(mode, time_s, distance_m);
            if self.street[street_slot(mode)].is_some() {
                street_cost += amount;
                components.push(TransitFareComponent {
                    kind: TransitFareComponentKind::Street,
                    amount: from_milli(amount),
                    leg_indexes: vec![leg_index],
                    fare_id: None,
                    name: Some(mode.label().to_string()),
                    leg_group_id: None,
                    transfer_from_leg_index: None,
                    feed_id: None,
                    currency: None,
                });
            }
        }
        TransitJourneyFare {
            currency: self.currency.clone(),
            fare: from_milli(fare),
            street_cost: from_milli(street_cost),
            total: from_milli(fare + street_cost),
            complete,
            source: self.source,
            components,
            generalized_cost: None,
            roles: Vec::new(),
            by_currency: Vec::new(),
        }
    }

    /// `(fare_id, name, leg_group_id)` of a step for the fare report.
    fn describe(
        &self,
        fares: Option<&TransitFares>,
        detail: StepDetail,
    ) -> (Option<String>, Option<String>, Option<String>) {
        let (StepDetail::New { fare, group } | StepDetail::Continue { fare, group }) = detail
        else {
            return (None, None, None);
        };
        match &self.model {
            Model::V1(_) => (
                fares
                    .and_then(|fares| fares.v1.as_ref()?.fares.get(fare as usize))
                    .map(|fare| fare.fare_id.clone()),
                None,
                None,
            ),
            Model::V2(_) => {
                let v2 = fares.and_then(|fares| fares.v2.as_ref());
                let product = v2.and_then(|v2| v2.products.get(fare as usize));
                (
                    product.map(|product| product.product_id.clone()),
                    product
                        .map(|product| product.name.clone())
                        .filter(|name| !name.is_empty()),
                    v2.and_then(|v2| v2.leg_groups.get(group as usize)).cloned(),
                )
            }
            Model::Custom(_) => (None, None, None),
        }
    }
}

// ---------------------------------------------------------------------------
// Fares V1
// ---------------------------------------------------------------------------

/// Fares that share route, agency and transfer conditions. A ticket's state
/// keeps the classes that can still cover all its rides.
struct V1Class {
    transfers: Option<u8>,
    duration_s: Option<u32>,
}

#[derive(Clone, Copy)]
struct V1Entry {
    amount: Money,
    contains: u64,
    fare: u32,
}

struct V1 {
    classes: Vec<V1Class>,
    /// Per route, the classes whose fares accept it.
    route_classes: Vec<u64>,
    stop_zone: Vec<u32>,
    /// `(class, origin zone, destination zone)` to fares, cheapest first.
    /// [`FARE_NONE`] stands for "any zone".
    entries: StateMap<(u8, u32, u32), Vec<V1Entry>>,
    zone_count: usize,
    /// Per class, when no fare has `contains_id` rows and the zones are few:
    /// for origin zones `x`, `y` at `x * (zone_count + 1) + y`, the most a
    /// ticket from `x` can cost more than one from `y` to the same
    /// destination. The last index stands for "no zone".
    origin_gaps: Vec<Vec<Money>>,
}

impl V1 {
    fn compile(
        bundle: &TransitBundle,
        fares: &TransitFares,
        v1: &TransitFaresV1,
    ) -> Result<(Self, String, Vec<u64>)> {
        let currency = dominant_currency(v1.fares.iter().map(|fare| fare.currency.as_str()));
        #[derive(Default)]
        struct RuleSet {
            routes: BTreeSet<u32>,
            pairs: Vec<(u32, u32)>,
            contains: Vec<u32>,
        }
        let mut sets = Vec::new();
        sets.resize_with(v1.fares.len(), RuleSet::default);
        for rule in &v1.rules {
            let Some(set) = sets.get_mut(rule.fare as usize) else {
                continue;
            };
            if let Some(route) = rule.route {
                set.routes.insert(route);
            }
            if rule.origin_zone.is_some() || rule.destination_zone.is_some() {
                set.pairs.push((
                    rule.origin_zone.unwrap_or(FARE_NONE),
                    rule.destination_zone.unwrap_or(FARE_NONE),
                ));
            }
            if let Some(zone) = rule.contains_zone {
                set.contains.push(zone);
            }
        }
        let mut zone_bit = HashMap::<u32, u32>::new();
        let mut class_ids = HashMap::new();
        let mut classes = Vec::new();
        let mut route_classes = vec![0_u64; bundle.routes.len()];
        let mut entries = StateMap::<(u8, u32, u32), Vec<V1Entry>>::default();
        for (index, (fare, set)) in v1.fares.iter().zip(&sets).enumerate() {
            if fare.currency != currency {
                continue;
            }
            let key = (
                set.routes.iter().copied().collect::<Vec<_>>(),
                fare.agency,
                fare.transfers,
                fare.transfer_duration_s,
            );
            let class = match class_ids.get(&key) {
                Some(class) => *class,
                None => {
                    let class = classes.len();
                    if class >= 64 {
                        bail!("GTFS Fares V1 with more than 64 fare classes is not supported");
                    }
                    for (route, mask) in route_classes.iter_mut().enumerate() {
                        let route_ok =
                            set.routes.is_empty() || set.routes.contains(&(route as u32));
                        let agency_ok = fare.agency.is_none_or(|agency| {
                            fares.route_agency.get(route).copied() == Some(agency)
                        });
                        if route_ok && agency_ok {
                            *mask |= 1 << class;
                        }
                    }
                    classes.push(V1Class {
                        transfers: fare.transfers,
                        duration_s: fare.transfer_duration_s,
                    });
                    class_ids.insert(key, class);
                    class
                }
            };
            let mut contains = 0_u64;
            for zone in &set.contains {
                let next = zone_bit.len() as u32;
                let bit = *zone_bit.entry(*zone).or_insert(next);
                if bit >= 64 {
                    bail!("GTFS Fares V1 with more than 64 contains_id zones is not supported");
                }
                contains |= 1 << bit;
            }
            let entry = V1Entry {
                amount: fare.amount,
                contains,
                fare: index as u32,
            };
            if set.pairs.is_empty() {
                entries
                    .entry((class as u8, FARE_NONE, FARE_NONE))
                    .or_default()
                    .push(entry);
            }
            for &(origin, destination) in &set.pairs {
                entries
                    .entry((class as u8, origin, destination))
                    .or_default()
                    .push(entry);
            }
        }
        for list in entries.values_mut() {
            list.sort_by_key(|entry| entry.amount);
        }
        let mut stop_zone = fares.stop_zone.clone();
        stop_zone.resize(bundle.stops.len(), FARE_NONE);
        let stop_zone_bits = if zone_bit.is_empty() {
            Vec::new()
        } else {
            stop_zone
                .iter()
                .map(|zone| zone_bit.get(zone).map_or(0, |bit| 1 << bit))
                .collect()
        };
        let mut model = Self {
            classes,
            route_classes,
            stop_zone,
            entries,
            zone_count: fares.zones.len(),
            origin_gaps: Vec::new(),
        };
        if stop_zone_bits.is_empty() && model.zone_count <= 64 && model.classes.len() <= 8 {
            model.origin_gaps = (0..model.classes.len())
                .map(|class| model.origin_gaps_of(class))
                .collect();
        }
        Ok((model, currency, stop_zone_bits))
    }

    fn origin_gaps_of(&self, class: usize) -> Vec<Money> {
        let side = self.zone_count + 1;
        let zone = |index: usize| {
            if index == self.zone_count {
                FARE_NONE
            } else {
                index as u32
            }
        };
        let prices = (0..side * side)
            .map(|index| {
                self.price(1 << class, zone(index / side), zone(index % side), 0)
                    .map(|(amount, _)| amount)
            })
            .collect::<Vec<_>>();
        (0..side * side)
            .map(|index| {
                let (x, y) = (index / side, index % side);
                (0..side)
                    .filter_map(|destination| {
                        let from_y = prices[y * side + destination]?;
                        Some(
                            prices[x * side + destination]
                                .map_or(Money::MAX, |from_x| from_x - from_y),
                        )
                    })
                    .max()
                    // A ticket from `y` that can never be continued is no
                    // better than no ticket.
                    .unwrap_or(Money::MIN / 4)
            })
            .collect()
    }

    /// Whether a ticket from one origin zone is at least as good as a ticket
    /// from another, for the same single fare class.
    fn dominates_across(&self, a: &FareState, cost_a: Money, b: &FareState, cost_b: Money) -> bool {
        if a.set != b.set || a.set.count_ones() != 1 {
            return false;
        }
        let Some(gaps) = self.origin_gaps.get(a.set.trailing_zeros() as usize) else {
            return false;
        };
        // Keys are the origin zone plus two; key one is "no zone".
        let index = |key: u32| (key as usize).checked_sub(2).unwrap_or(self.zone_count);
        let gap = gaps[index(a.key) * (self.zone_count + 1) + index(b.key)];
        gap != Money::MAX && (cost_a - a.open).saturating_add(gap) <= cost_b - b.open
    }

    /// Cheapest fare of the classes in `set` for a ticket from `origin` to
    /// `destination` that passed through `zones`. A fare with `contains_id`
    /// rows applies when they name exactly the zones passed through.
    fn price(&self, set: u64, origin: u32, destination: u32, zones: u64) -> Option<(Money, u32)> {
        let mut best = None::<(Money, u32)>;
        let mut remaining = set;
        while remaining != 0 {
            let class = remaining.trailing_zeros() as u8;
            remaining &= remaining - 1;
            for key in [
                (class, origin, destination),
                (class, origin, FARE_NONE),
                (class, FARE_NONE, destination),
                (class, FARE_NONE, FARE_NONE),
            ] {
                if let Some(entry) = self.entries.get(&key).and_then(|list| {
                    list.iter()
                        .find(|entry| entry.contains == 0 || entry.contains == zones)
                }) && best.is_none_or(|(amount, _)| entry.amount < amount)
                {
                    best = Some((entry.amount, entry.fare));
                }
            }
        }
        best
    }

    /// Classes of `set` that permit one more transfer after `count`.
    fn extendable(&self, set: u64, count: u8) -> u64 {
        let mut kept = 0;
        let mut remaining = set;
        while remaining != 0 {
            let class = remaining.trailing_zeros();
            remaining &= remaining - 1;
            if self.classes[class as usize]
                .transfers
                .is_none_or(|transfers| transfers > count)
            {
                kept |= 1 << class;
            }
        }
        kept
    }

    fn shortest_duration(&self, set: u64) -> Option<u32> {
        let mut shortest = None::<u32>;
        let mut remaining = set;
        while remaining != 0 {
            let class = remaining.trailing_zeros();
            remaining &= remaining - 1;
            if let Some(duration_s) = self.classes[class as usize].duration_s {
                shortest = Some(shortest.map_or(duration_s, |known| known.min(duration_s)));
            }
        }
        shortest
    }

    fn ticket_state(
        &self,
        origin: u32,
        set: u64,
        zones: u64,
        count: u8,
        start_s: u32,
        open: Money,
        horizon_s: u32,
    ) -> (FareState, bool) {
        let set = self.extendable(set, count);
        if set == 0 {
            return (FareState::default(), true);
        }
        let (anchor_a, time_free) = clamp_anchor(start_s, self.shortest_duration(set), horizon_s);
        (
            FareState {
                // Zones start at key 2; a stop without a zone has key 1.
                key: origin.wrapping_add(2),
                set,
                zones,
                anchor_a,
                anchor_b: 0,
                open,
                count,
            },
            time_free,
        )
    }

    fn transitions(&self, state: &FareState, ride: &Ride, horizon_s: u32, out: &mut Vec<FareStep>) {
        let route_set = self
            .route_classes
            .get(ride.route as usize)
            .copied()
            .unwrap_or(0);
        let origin = self.stop_zone[ride.board_stop as usize];
        let destination = self.stop_zone[ride.alight_stop as usize];
        if let Some((amount, fare)) = self.price(route_set, origin, destination, ride.zones) {
            let (state, time_free) = self.ticket_state(
                origin,
                route_set,
                ride.zones,
                0,
                ride.departure_s,
                amount,
                horizon_s,
            );
            out.push(FareStep {
                state,
                delta: amount,
                detail: StepDetail::New {
                    fare,
                    group: FARE_NONE,
                },
                time_free,
            });
        }
        if state.key == 0 {
            return;
        }
        // Continue the open ticket: the classes that accept this route and
        // whose time limit the boarding meets.
        let mut set = 0;
        let mut remaining = state.set & route_set;
        while remaining != 0 {
            let class = remaining.trailing_zeros();
            remaining &= remaining - 1;
            if self.classes[class as usize]
                .duration_s
                .is_none_or(|duration_s| {
                    ride.departure_s.saturating_sub(state.anchor_a) <= duration_s
                })
            {
                set |= 1 << class;
            }
        }
        let ticket_origin = state.key.wrapping_sub(2);
        let zones = state.zones | ride.zones;
        let Some((amount, fare)) = self.price(set, ticket_origin, destination, zones) else {
            return;
        };
        let count = state.count.saturating_add(1);
        let (next, time_free) = self.ticket_state(
            ticket_origin,
            set,
            zones,
            count,
            state.anchor_a,
            amount,
            horizon_s,
        );
        out.push(FareStep {
            state: next,
            delta: amount - state.open,
            detail: StepDetail::Continue {
                fare,
                group: FARE_NONE,
            },
            time_free,
        });
    }
}

// ---------------------------------------------------------------------------
// Fares V2
// ---------------------------------------------------------------------------

struct V2LegRule {
    group: u32,
    /// The rule's own network, [`FARE_NONE`] when empty.
    network: u32,
    from_area: Option<u32>,
    to_area: Option<u32>,
    from_timeframe: Option<u32>,
    to_timeframe: Option<u32>,
    priority: i32,
    transfer_only: bool,
    amount: Money,
    product: u32,
}

struct V2TransferRule {
    to_group: Option<u32>,
    /// Consecutive-transfer limit of a rule between equal groups.
    count_limit: Option<i32>,
    duration_limit_s: Option<u32>,
    duration_limit_type: u8,
    fare_transfer_type: u8,
    amount: Money,
    product: u32,
}

#[derive(Default, Clone)]
struct V2Group {
    /// Shortest time limit measured from the ride's departure / arrival.
    shortest_from_departure_s: Option<u32>,
    shortest_from_arrival_s: Option<u32>,
    has_transfers: bool,
    replaces_fare: bool,
    counts: bool,
}

struct V2 {
    route_network: Vec<u32>,
    stop_areas: Vec<Vec<u32>>,
    /// Per stop, an id of its set of areas that leg rules name.
    stop_class: Vec<u32>,
    leg_rules: Vec<V2LegRule>,
    /// Leg rules per network; the last list holds rules without a network.
    rules_by_network: Vec<Vec<u32>>,
    has_rule_priority: bool,
    listed_networks: Vec<bool>,
    /// `(rule network, area)` pairs some rule names as its from / to area.
    listed_from: std::collections::HashSet<(u32, u32)>,
    listed_to: std::collections::HashSet<(u32, u32)>,
    timeframes: Vec<Vec<(u32, u32)>>,
    timeframe_breaks: Vec<u32>,
    /// Transfer rules per from-group; the last list holds rules that apply
    /// from any group.
    transfers_from: Vec<Vec<V2TransferRule>>,
    groups: Vec<V2Group>,
}

/// One priced reading of a ride: a leg group and its fare product.
#[derive(Clone, Copy)]
struct LegOption {
    group: u32,
    amount: Money,
    product: u32,
    transfer_only: bool,
}

impl V2 {
    fn compile(
        fares: &TransitFares,
        v2: &TransitFaresV2,
        options: &TransitFareOptions,
    ) -> Result<(Self, String)> {
        let currency =
            dominant_currency(v2.products.iter().map(|product| product.currency.as_str()));
        let rider = options
            .rider_category_id
            .as_ref()
            .or(v2.default_rider_category.as_ref());
        // Cheapest purchasable row per product id.
        let mut product_price = HashMap::<&str, (Money, u32)>::new();
        for (row, product) in v2.products.iter().enumerate() {
            let media_ok = match (&options.fare_media_id, &product.fare_media_id) {
                (Some(wanted), Some(media)) => wanted == media,
                _ => true,
            };
            let rider_ok = match (rider, &product.rider_category_id) {
                (Some(wanted), Some(category)) => wanted == category,
                _ => true,
            };
            if !media_ok || !rider_ok || product.currency != currency {
                continue;
            }
            let slot = product_price
                .entry(product.product_id.as_str())
                .or_insert((product.amount, row as u32));
            if product.amount < slot.0 {
                *slot = (product.amount, row as u32);
            }
        }

        let network_count = v2.networks.len();
        let mut leg_rules = Vec::new();
        let mut rules_by_network = vec![Vec::new(); network_count + 1];
        let mut listed_networks = vec![false; network_count];
        let mut listed_from = std::collections::HashSet::new();
        let mut listed_to = std::collections::HashSet::new();
        let mut used_timeframes = BTreeSet::new();
        for rule in &v2.leg_rules {
            let network = rule.network.unwrap_or(FARE_NONE);
            // Listing counts even when the product is not purchasable here.
            if let Some(network) = rule.network {
                listed_networks[network as usize] = true;
            }
            if let Some(area) = rule.from_area {
                listed_from.insert((network, area));
            }
            if let Some(area) = rule.to_area {
                listed_to.insert((network, area));
            }
            let Some(&(amount, product)) = product_price.get(rule.product_id.as_str()) else {
                continue;
            };
            used_timeframes.extend(rule.from_timeframe);
            used_timeframes.extend(rule.to_timeframe);
            rules_by_network[rule.network.map_or(network_count, |n| n as usize)]
                .push(leg_rules.len() as u32);
            leg_rules.push(V2LegRule {
                group: rule.leg_group.unwrap_or(FARE_NONE),
                network,
                from_area: rule.from_area,
                to_area: rule.to_area,
                from_timeframe: rule.from_timeframe,
                to_timeframe: rule.to_timeframe,
                priority: rule.rule_priority.unwrap_or(0),
                transfer_only: rule.transfer_only,
                amount,
                product,
            });
        }

        let named_areas = listed_from
            .iter()
            .chain(&listed_to)
            .map(|(_, area)| *area)
            .collect::<std::collections::HashSet<u32>>();
        let group_count = v2.leg_groups.len();
        let mut transfers_from = Vec::new();
        transfers_from.resize_with(group_count + 1, Vec::new);
        for rule in &v2.transfer_rules {
            let (amount, product) = match rule.product_id.as_deref() {
                None => (0, FARE_NONE),
                Some(product_id) => match product_price.get(product_id) {
                    Some(price) => *price,
                    // The transfer product is not sold to this rider.
                    None => continue,
                },
            };
            let same_group =
                rule.from_leg_group.is_some() && rule.from_leg_group == rule.to_leg_group;
            transfers_from[rule.from_leg_group.map_or(group_count, |g| g as usize)].push(
                V2TransferRule {
                    to_group: rule.to_leg_group,
                    count_limit: rule.transfer_count.filter(|_| same_group),
                    duration_limit_s: rule.duration_limit_s,
                    duration_limit_type: rule.duration_limit_type,
                    fare_transfer_type: rule.fare_transfer_type,
                    amount,
                    product,
                },
            );
        }
        let mut groups = vec![V2Group::default(); group_count];
        for (group, summary) in groups.iter_mut().enumerate() {
            for rule in transfers_from[group]
                .iter()
                .chain(&transfers_from[group_count])
            {
                summary.has_transfers = true;
                summary.replaces_fare |= rule.fare_transfer_type == 2;
                summary.counts |= rule.count_limit.is_some_and(|limit| limit >= 0);
                if let Some(limit_s) = rule.duration_limit_s {
                    let slot = if rule.duration_limit_type <= 1 {
                        &mut summary.shortest_from_departure_s
                    } else {
                        &mut summary.shortest_from_arrival_s
                    };
                    *slot = Some(slot.map_or(limit_s, |known: u32| known.min(limit_s)));
                }
            }
        }

        let timeframes = v2
            .timeframes
            .iter()
            .map(|timeframe| timeframe.intervals.clone())
            .collect::<Vec<_>>();
        let mut timeframe_breaks = used_timeframes
            .iter()
            .flat_map(|timeframe| &timeframes[*timeframe as usize])
            .flat_map(|(start, end)| [*start, *end])
            .collect::<Vec<_>>();
        timeframe_breaks.sort_unstable();
        timeframe_breaks.dedup();
        let mut route_network = v2.route_network.clone();
        route_network.resize(fares.route_agency.len().max(route_network.len()), FARE_NONE);
        Ok((
            Self {
                route_network,
                stop_class: {
                    let mut classes = HashMap::<Vec<u32>, u32>::new();
                    v2.stop_areas
                        .iter()
                        .map(|areas| {
                            let named = areas
                                .iter()
                                .copied()
                                .filter(|area| named_areas.contains(area))
                                .collect::<Vec<_>>();
                            let next = classes.len() as u32;
                            *classes.entry(named).or_insert(next)
                        })
                        .collect()
                },
                stop_areas: v2.stop_areas.clone(),
                leg_rules,
                rules_by_network,
                has_rule_priority: v2.has_rule_priority,
                listed_networks,
                listed_from,
                listed_to,
                timeframes,
                timeframe_breaks,
                transfers_from,
                groups,
            },
            currency,
        ))
    }

    fn in_timeframe(&self, timeframe: Option<u32>, time_s: u32) -> bool {
        let Some(timeframe) = timeframe else {
            return true;
        };
        let intervals = &self.timeframes[timeframe as usize];
        let after = intervals.partition_point(|(start, _)| *start <= time_s);
        after > 0 && time_s < intervals[after - 1].1
    }

    /// The leg groups a ride can be sold as, cheapest product per group.
    fn leg_options(&self, ride: &Ride, out: &mut Vec<LegOption>) {
        out.clear();
        let network = self
            .route_network
            .get(ride.route as usize)
            .copied()
            .unwrap_or(FARE_NONE);
        let no_areas = Vec::new();
        let from_areas = self
            .stop_areas
            .get(ride.board_stop as usize)
            .unwrap_or(&no_areas);
        let to_areas = self
            .stop_areas
            .get(ride.alight_stop as usize)
            .unwrap_or(&no_areas);
        let any_network = self.rules_by_network.len() - 1;
        // Without rule priorities an empty field matches what no other rule
        // names: a network no rule lists, an area no rule of that network
        // lists.
        let empty_network_ok = self.has_rule_priority
            || network == FARE_NONE
            || !self.listed_networks[network as usize];
        let own = (network != FARE_NONE).then_some(network as usize);
        let lists = own
            .into_iter()
            .chain(empty_network_ok.then_some(any_network));
        let mut best_priority = i32::MIN;
        let start = out.len();
        for list in lists {
            for &index in &self.rules_by_network[list] {
                let rule = &self.leg_rules[index as usize];
                let area_ok =
                    |wanted: Option<u32>,
                     areas: &Vec<u32>,
                     listed: &std::collections::HashSet<(u32, u32)>| {
                        match wanted {
                            Some(area) => areas.contains(&area),
                            None => {
                                self.has_rule_priority
                                    || !areas
                                        .iter()
                                        .any(|area| listed.contains(&(rule.network, *area)))
                            }
                        }
                    };
                if !area_ok(rule.from_area, from_areas, &self.listed_from)
                    || !area_ok(rule.to_area, to_areas, &self.listed_to)
                    || !self.in_timeframe(rule.from_timeframe, ride.departure_s)
                    || !self.in_timeframe(rule.to_timeframe, ride.arrival_s)
                {
                    continue;
                }
                if self.has_rule_priority {
                    if rule.priority < best_priority {
                        continue;
                    }
                    if rule.priority > best_priority {
                        best_priority = rule.priority;
                        out.truncate(start);
                    }
                }
                match out.iter_mut().find(|option| {
                    option.group == rule.group && option.transfer_only == rule.transfer_only
                }) {
                    Some(option) if option.amount <= rule.amount => {}
                    Some(option) => {
                        option.amount = rule.amount;
                        option.product = rule.product;
                    }
                    None => out.push(LegOption {
                        group: rule.group,
                        amount: rule.amount,
                        product: rule.product,
                        transfer_only: rule.transfer_only,
                    }),
                }
            }
        }
    }

    fn ride_state(
        &self,
        group: u32,
        ride: &Ride,
        count: u8,
        added: Money,
        horizon_s: u32,
    ) -> (FareState, bool) {
        let Some(summary) = self
            .groups
            .get(group as usize)
            .filter(|summary| summary.has_transfers)
        else {
            return (FareState::default(), true);
        };
        let (anchor_a, free_a) = clamp_anchor(
            ride.departure_s,
            summary.shortest_from_departure_s,
            horizon_s,
        );
        let (anchor_b, free_b) =
            clamp_anchor(ride.arrival_s, summary.shortest_from_arrival_s, horizon_s);
        (
            FareState {
                key: group + 1,
                set: 0,
                zones: 0,
                anchor_a,
                anchor_b,
                open: if summary.replaces_fare {
                    added.max(0)
                } else {
                    0
                },
                count: if summary.counts { count } else { 0 },
            },
            free_a && free_b,
        )
    }

    fn period(&self, time_s: u32) -> u32 {
        self.timeframe_breaks
            .partition_point(|break_s| *break_s <= time_s) as u32
    }

    fn transitions(
        &self,
        state: &FareState,
        ride: &Ride,
        horizon_s: u32,
        scratch: &mut FareScratch,
        out: &mut Vec<FareStep>,
    ) {
        let network = self
            .route_network
            .get(ride.route as usize)
            .copied()
            .unwrap_or(FARE_NONE);
        let key = (
            network,
            ride.board_stop,
            ride.alight_stop,
            self.period(ride.departure_s),
            self.period(ride.arrival_s),
        );
        let (start, len) = match scratch.leg_cache.get(&key) {
            Some(range) => *range,
            None => {
                let mut options = Vec::new();
                self.leg_options(ride, &mut options);
                let range = (scratch.pool.len() as u32, options.len() as u32);
                scratch.pool.extend(options);
                scratch.leg_cache.insert(key, range);
                range
            }
        };
        let options = &scratch.pool[start as usize..(start + len) as usize];
        let any_group = self.transfers_from.len() - 1;
        for option in options {
            if !option.transfer_only {
                let (next, time_free) =
                    self.ride_state(option.group, ride, 0, option.amount, horizon_s);
                out.push(FareStep {
                    state: next,
                    delta: option.amount,
                    detail: StepDetail::New {
                        fare: option.product,
                        group: option.group,
                    },
                    time_free,
                });
            }
            if state.key == 0 {
                continue;
            }
            let from_group = (state.key - 1) as usize;
            for rule in self.transfers_from[from_group]
                .iter()
                .chain(&self.transfers_from[any_group])
            {
                if rule
                    .to_group
                    .is_some_and(|to_group| to_group != option.group)
                    || (rule.to_group.is_none() && option.group == FARE_NONE)
                {
                    continue;
                }
                if rule
                    .count_limit
                    .is_some_and(|limit| limit >= 0 && i32::from(state.count) >= limit)
                {
                    continue;
                }
                if let Some(limit_s) = rule.duration_limit_s {
                    let elapsed_s = match rule.duration_limit_type {
                        0 => ride.arrival_s.saturating_sub(state.anchor_a),
                        1 => ride.departure_s.saturating_sub(state.anchor_a),
                        2 => ride.departure_s.saturating_sub(state.anchor_b),
                        _ => ride.arrival_s.saturating_sub(state.anchor_b),
                    };
                    if elapsed_s > limit_s {
                        continue;
                    }
                }
                let delta = match rule.fare_transfer_type {
                    0 => rule.amount,
                    1 => option.amount + rule.amount,
                    _ => rule.amount - state.open,
                };
                let count = if rule.count_limit.is_some() {
                    state.count.saturating_add(1)
                } else {
                    0
                };
                let (next, time_free) =
                    self.ride_state(option.group, ride, count, delta, horizon_s);
                out.push(FareStep {
                    state: next,
                    delta,
                    detail: StepDetail::Continue {
                        fare: if rule.product == FARE_NONE {
                            option.product
                        } else {
                            rule.product
                        },
                        group: option.group,
                    },
                    time_free,
                });
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Request model
// ---------------------------------------------------------------------------

struct CustomTransfer {
    window_s: u32,
    fare: Money,
    max_transfers: Option<u8>,
    pay_difference: bool,
    across_feeds: bool,
}

struct Custom {
    /// Per route: the by-route, by-agency, by-mode or boarding fare.
    route_fare: Vec<Money>,
    per_km: f64,
    stop_zone: Vec<u32>,
    zone_fares: StateMap<(u32, u32), Money>,
    transfer: Option<CustomTransfer>,
}

impl Custom {
    /// `rate` converts every amount to another currency.
    fn compile(
        bundle: &TransitBundle,
        model: &TransitFareModel,
        rate: Option<f64>,
        mut unknown: Option<&mut Vec<String>>,
    ) -> Result<Self> {
        if model.currency.trim().is_empty() {
            bail!("fares.model.currency must not be empty");
        }
        let amount = |name: &str, value: f64| -> Result<Money> {
            if !value.is_finite() || value < 0.0 {
                bail!("fares.model.{name} must be finite and non-negative");
            }
            Ok(to_milli(rate.map_or(value, |rate| value * rate)))
        };
        let mut missing = |problem: String| match unknown.as_deref_mut() {
            Some(unknown) => {
                unknown.push(problem);
                Ok(())
            }
            None => Err(anyhow!(problem)),
        };
        let fares = bundle.fares.as_ref();
        let mut route_fare =
            vec![amount("boarding_fare", model.boarding_fare)?; bundle.routes.len()];
        for (route, slot) in route_fare.iter_mut().enumerate() {
            if let Some(value) = model.by_mode.get(&bundle.routes[route].mode) {
                *slot = amount("by_mode", *value)?;
            }
        }
        for (agency_id, value) in &model.by_agency {
            let Some(agency) =
                fares.and_then(|fares| fares.agencies.iter().position(|id| id == agency_id))
            else {
                missing(format!(
                    "fares.model.by_agency: unknown agency_id '{agency_id}'"
                ))?;
                continue;
            };
            let value = amount("by_agency", *value)?;
            for (route, slot) in route_fare.iter_mut().enumerate() {
                if fares.and_then(|fares| fares.route_agency.get(route)) == Some(&(agency as u32)) {
                    *slot = value;
                }
            }
        }
        for (route_id, value) in &model.by_route {
            let Some(route) = bundle
                .routes
                .iter()
                .position(|route| &route.route_id == route_id)
            else {
                missing(format!(
                    "fares.model.by_route: unknown route_id '{route_id}'"
                ))?;
                continue;
            };
            route_fare[route] = amount("by_route", *value)?;
        }
        let mut zone_fares = StateMap::default();
        for fare in &model.zone_fares {
            let mut ends = [FARE_NONE; 2];
            let mut known = true;
            for (end, zone_id) in ends.iter_mut().zip([&fare.from_zone, &fare.to_zone]) {
                let Some(zone_id) = zone_id else {
                    continue;
                };
                match fares.and_then(|fares| fares.zones.iter().position(|id| id == zone_id)) {
                    Some(zone) => *end = zone as u32,
                    None => {
                        missing(format!(
                            "fares.model.zone_fares: unknown zone_id '{zone_id}'"
                        ))?;
                        known = false;
                    }
                }
            }
            if known {
                zone_fares.insert(
                    (ends[0], ends[1]),
                    amount("zone_fares.amount", fare.amount)?,
                );
            }
        }
        let mut stop_zone = fares
            .map(|fares| fares.stop_zone.clone())
            .unwrap_or_default();
        stop_zone.resize(bundle.stops.len(), FARE_NONE);
        if !model.per_km.is_finite() || model.per_km < 0.0 {
            bail!("fares.model.per_km must be finite and non-negative");
        }
        Ok(Self {
            route_fare,
            per_km: rate.map_or(model.per_km, |rate| model.per_km * rate),
            stop_zone,
            zone_fares,
            transfer: model
                .transfer
                .as_ref()
                .map(|transfer| -> Result<CustomTransfer> {
                    Ok(CustomTransfer {
                        window_s: transfer.window_s,
                        fare: amount("transfer.fare", transfer.fare)?,
                        max_transfers: transfer.max_transfers,
                        pay_difference: transfer.pay_difference,
                        across_feeds: transfer.across_feeds,
                    })
                })
                .transpose()?,
        })
    }

    fn pays_difference(&self) -> bool {
        self.transfer
            .as_ref()
            .is_some_and(|transfer| transfer.pay_difference)
    }

    fn ride_fare(&self, ride: &Ride) -> Money {
        let mut fare = self
            .route_fare
            .get(ride.route as usize)
            .copied()
            .unwrap_or(0);
        if !self.zone_fares.is_empty() {
            let from = self.stop_zone[ride.board_stop as usize];
            let to = self.stop_zone[ride.alight_stop as usize];
            if let Some(amount) = [
                (from, to),
                (from, FARE_NONE),
                (FARE_NONE, to),
                (FARE_NONE, FARE_NONE),
            ]
            .iter()
            .find_map(|key| self.zone_fares.get(key))
            {
                fare = *amount;
            }
        }
        fare + to_milli(self.per_km * ride.distance_m / 1000.0)
    }

    fn ticket_state(
        &self,
        start_s: u32,
        count: u8,
        highest: Money,
        horizon_s: u32,
    ) -> (FareState, bool) {
        let Some(transfer) = self.transfer.as_ref() else {
            return (FareState::default(), true);
        };
        if transfer.max_transfers.is_some_and(|max| count >= max) {
            return (FareState::default(), true);
        }
        let (anchor_a, time_free) = clamp_anchor(start_s, Some(transfer.window_s), horizon_s);
        (
            FareState {
                key: 1,
                set: 0,
                zones: 0,
                anchor_a,
                anchor_b: 0,
                open: if transfer.pay_difference { highest } else { 0 },
                count: if transfer.max_transfers.is_some() {
                    count
                } else {
                    0
                },
            },
            time_free,
        )
    }

    fn transitions(&self, state: &FareState, ride: &Ride, horizon_s: u32, out: &mut Vec<FareStep>) {
        let fare = self.ride_fare(ride);
        let (next, time_free) = self.ticket_state(ride.departure_s, 0, fare, horizon_s);
        out.push(FareStep {
            state: next,
            delta: fare,
            detail: StepDetail::New {
                fare: FARE_NONE,
                group: FARE_NONE,
            },
            time_free,
        });
        let Some(transfer) = self.transfer.as_ref().filter(|_| state.key != 0) else {
            return;
        };
        if ride.departure_s.saturating_sub(state.anchor_a) > transfer.window_s {
            return;
        }
        let difference = if transfer.pay_difference {
            (fare - state.open).max(0)
        } else {
            0
        };
        let (next, time_free) = self.ticket_state(
            state.anchor_a,
            state.count.saturating_add(1),
            state.open.max(fare),
            horizon_s,
        );
        out.push(FareStep {
            state: next,
            delta: transfer.fare + difference,
            detail: StepDetail::Continue {
                fare: FARE_NONE,
                group: FARE_NONE,
            },
            time_free,
        });
    }
}

/// The fare tables with every amount in the currency of the request. `None`
/// when nothing needs converting.
fn converted_fares(
    fares: Option<&TransitFares>,
    options: &TransitFareOptions,
) -> Result<Option<TransitFares>> {
    let (Some(fares), false) = (fares, options.exchange_rates.is_empty()) else {
        // Reports rates without a currency.
        options.rate_of("")?;
        return Ok(None);
    };
    let mut fares = fares.clone();
    let convert = |amount: &mut Money, currency: &mut String| -> Result<()> {
        if let Some(rate) = options.rate_of(currency)? {
            *amount = (*amount as f64 * rate).round() as Money;
            if let Some(wanted) = &options.currency {
                currency.clone_from(wanted);
            }
        }
        Ok(())
    };
    for fare in fares.v1.iter_mut().flat_map(|v1| &mut v1.fares) {
        convert(&mut fare.amount, &mut fare.currency)?;
    }
    for product in fares.v2.iter_mut().flat_map(|v2| &mut v2.products) {
        convert(&mut product.amount, &mut product.currency)?;
    }
    Ok(Some(fares))
}

/// The currency most rows use; rows in other currencies are left out.
fn dominant_currency<'a>(currencies: impl Iterator<Item = &'a str>) -> String {
    let mut counts = HashMap::<&str, usize>::new();
    for currency in currencies {
        *counts.entry(currency).or_default() += 1;
    }
    counts
        .into_iter()
        .max_by(|left, right| left.1.cmp(&right.1).then_with(|| right.0.cmp(left.0)))
        .map(|(currency, _)| currency.to_string())
        .unwrap_or_default()
}
