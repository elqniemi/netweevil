//! Runs that two feeds both have.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};

use anyhow::Result;
use netweevil_transit::{PreparedTransitRouter, TransitConnection, TransitMode, TransitRunStatus};

use crate::links::{folded, same_place};
use crate::network::{Layer, NetworkBase};
use crate::overlay::{NewRun, OverlayBuilder, RunSet, calls_from};

/// Times of one vehicle may be rounded differently.
const MAX_DIFFERENCE_S: i64 = 60;
/// How far apart the stops of one place can be.
const PLACE_SEARCH_M: f64 = 1_000.0;
const NONE: u32 = u32::MAX;

/// One vehicle that feeds `a` and `b` both have.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RunPair {
    pub(crate) run_a: u32,
    pub(crate) run_b: u32,
    /// First connection of each run.
    pub(crate) head_a: u32,
    pub(crate) head_b: u32,
    pub(crate) extent: Extent,
}

/// Which run has more of the trip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Extent {
    Equal,
    /// `a` begins this many connections before `b` and contains it.
    AContains(u32),
    BContains(u32),
}

/// A feed as the search for pairs reads it.
struct Side<'a> {
    router: &'a PreparedTransitRouter,
    /// Added to a time for the instant it stands for.
    origin_s: i64,
    route_keys: Vec<Option<u32>>,
    run_heads: Vec<u32>,
}

impl<'a> Side<'a> {
    fn new(router: &'a PreparedTransitRouter, route_keys: Vec<Option<u32>>) -> Self {
        Self {
            router,
            origin_s: router.bundle().time_origin_unix_s,
            route_keys,
            run_heads: run_heads(router),
        }
    }

    fn connection(&self, index: u32) -> Option<&TransitConnection> {
        self.router.bundle().connections.get(index as usize)
    }

    fn next(&self, index: u32) -> u32 {
        self.router.departure_index().next_connection[index as usize]
    }

    /// First connections of the runs on routes that both feeds have.
    fn heads(&self) -> impl Iterator<Item = u32> + '_ {
        self.run_heads.iter().copied().filter(|head| {
            self.connection(*head).is_some_and(|connection| {
                self.route_keys[connection.route_index as usize].is_some()
            })
        })
    }
}

/// The first connection of each run.
fn run_heads(router: &PreparedTransitRouter) -> Vec<u32> {
    let next = &router.departure_index().next_connection;
    let mut follows = vec![false; next.len()];
    for &index in next {
        if let Some(flag) = follows.get_mut(index as usize) {
            *flag = true;
        }
    }
    let mut heads = vec![NONE; router.timetable_shape().run_count];
    for (index, connection) in router.bundle().connections.iter().enumerate() {
        let head = &mut heads[connection.run_index as usize];
        if !follows[index] && *head == NONE {
            *head = index as u32;
        }
    }
    heads
}

/// Finds the runs of `a` that `b` has too. Each run is in at most one pair.
pub(crate) fn run_pairs(a: &PreparedTransitRouter, b: &PreparedTransitRouter) -> Vec<RunPair> {
    let names = |router: &PreparedTransitRouter| {
        router
            .bundle()
            .routes
            .iter()
            .map(|route| {
                let name = if route.short_name.trim().is_empty() {
                    &route.long_name
                } else {
                    &route.short_name
                };
                (route.mode, folded(name))
            })
            .collect::<Vec<_>>()
    };
    let (names_a, names_b) = (names(a), names(b));
    let in_b = names_b.iter().collect::<HashSet<_>>();
    let mut keys = HashMap::<&(TransitMode, String), u32>::new();
    for name in &names_a {
        if !name.1.is_empty() && in_b.contains(name) {
            let next = keys.len() as u32;
            keys.entry(name).or_insert(next);
        }
    }
    if keys.is_empty() {
        return Vec::new();
    }
    let route_keys = |names: &[(TransitMode, String)]| {
        names.iter().map(|name| keys.get(name).copied()).collect()
    };
    let (a, b) = (
        Side::new(a, route_keys(&names_a)),
        Side::new(b, route_keys(&names_b)),
    );
    let mut places = Places::default();
    let mut taken = (HashSet::new(), HashSet::new());
    let mut pairs = Vec::new();
    // A run that starts inside a run of the other feed, or at the same stop.
    for head_b in b.heads() {
        if let Some(found) = containing(&a, &b, head_b, &taken.0, &mut places.of_b) {
            let pair = RunPair {
                run_a: found.run,
                run_b: b.connection(head_b).map_or(NONE, |c| c.run_index),
                head_a: found.head,
                head_b,
                extent: found.extent(),
            };
            taken.0.insert(pair.run_a);
            taken.1.insert(pair.run_b);
            pairs.push(pair);
        }
    }
    for head_a in a.heads() {
        let run_a = a.connection(head_a).map_or(NONE, |c| c.run_index);
        if taken.0.contains(&run_a) {
            continue;
        }
        if let Some(found) = containing(&b, &a, head_a, &taken.1, &mut places.of_a) {
            taken.1.insert(found.run);
            pairs.push(RunPair {
                run_a,
                run_b: found.run,
                head_a,
                head_b: found.head,
                extent: match found.extent() {
                    Extent::AContains(offset) => Extent::BContains(offset),
                    other => other,
                },
            });
        }
    }
    pairs.sort_unstable_by_key(|pair| (pair.run_a, pair.run_b));
    pairs
}

/// For a stop of one feed, the stops of the other feed at the same place.
#[derive(Default)]
struct Places {
    of_a: HashMap<u32, Vec<u32>>,
    of_b: HashMap<u32, Vec<u32>>,
}

struct Container {
    run: u32,
    head: u32,
    /// Connections before the shorter run starts.
    before: u32,
    /// The container goes on after the shorter run ends.
    longer: bool,
}

impl Container {
    fn extent(&self) -> Extent {
        if self.before == 0 && !self.longer {
            Extent::Equal
        } else {
            Extent::AContains(self.before)
        }
    }
}

/// The run of `outer` that has every call of the run of `inner` that begins
/// with `head`.
fn containing(
    outer: &Side<'_>,
    inner: &Side<'_>,
    head: u32,
    taken: &HashSet<u32>,
    places: &mut HashMap<u32, Vec<u32>>,
) -> Option<Container> {
    let first = inner.connection(head)?;
    let key = inner.route_keys[first.route_index as usize]?;
    let shift_s = inner.origin_s - outer.origin_s;
    let departure_s = i64::from(first.departure_s) + shift_s;
    let here = places.entry(first.from_stop_index).or_insert_with(|| {
        let stop = &inner.router.bundle().stops[first.from_stop_index as usize];
        let bundle = outer.router.bundle();
        let mut stops = outer
            .router
            .stop_spatial_index()
            .nearby_stops(bundle, stop.lon, stop.lat, PLACE_SEARCH_M)
            .into_iter()
            .map(|near| near.stop_index)
            .filter(|near| {
                same_place(
                    (inner.router.bundle(), first.from_stop_index),
                    (bundle, *near),
                )
            })
            .collect::<Vec<_>>();
        stops.sort_unstable();
        stops
    });
    let departures = &outer.router.departure_index().by_stop;
    let mut best = None::<(i64, u32, u32, bool)>;
    for &stop in here.iter() {
        let row = departures.get(stop as usize).unwrap_or_default();
        let time = |index: &u32| {
            outer
                .connection(*index)
                .map_or(0, |c| i64::from(c.departure_s))
        };
        let start = row.partition_point(|index| time(index) < departure_s - MAX_DIFFERENCE_S);
        for &index in row[start..]
            .iter()
            .take_while(|index| time(index) <= departure_s + MAX_DIFFERENCE_S)
        {
            let connection = outer.connection(index)?;
            if outer.route_keys[connection.route_index as usize] != Some(key)
                || taken.contains(&connection.run_index)
            {
                continue;
            }
            if let Some((difference_s, longer)) = aligned(outer, inner, index, head, shift_s)
                && best.is_none_or(|(known_s, known, ..)| {
                    (difference_s, connection.run_index)
                        < (
                            known_s,
                            outer.connection(known).map_or(NONE, |c| c.run_index),
                        )
                })
            {
                best = Some((difference_s, index, connection.run_index, longer));
            }
        }
    }
    let (_, at, run, longer) = best?;
    let head = outer.run_heads[run as usize];
    let mut before = 0;
    let mut cursor = head;
    while cursor != at {
        // A break in the links of the run: the parts are not one trip.
        outer.connection(cursor)?;
        cursor = outer.next(cursor);
        before += 1;
    }
    Some(Container {
        run,
        head,
        before,
        longer,
    })
}

/// Compares two runs from a shared stop on, until the inner one ends. Gives
/// the sum of the time differences and whether the outer run goes on.
fn aligned(
    outer: &Side<'_>,
    inner: &Side<'_>,
    mut outer_index: u32,
    mut inner_index: u32,
    shift_s: i64,
) -> Option<(i64, bool)> {
    let mut sum_s = 0;
    loop {
        let (left, right) = (
            outer.connection(outer_index)?,
            inner.connection(inner_index)?,
        );
        for (a, b) in [
            (left.departure_s, right.departure_s),
            (left.arrival_s, right.arrival_s),
        ] {
            let difference_s = (i64::from(b) + shift_s - i64::from(a)).abs();
            if difference_s > MAX_DIFFERENCE_S {
                return None;
            }
            sum_s += difference_s;
        }
        if !same_place(
            (outer.router.bundle(), left.to_stop_index),
            (inner.router.bundle(), right.to_stop_index),
        ) {
            return None;
        }
        outer_index = outer.next(outer_index);
        inner_index = inner.next(inner_index);
        if inner_index == NONE {
            return Some((sum_s, outer_index != NONE));
        }
        if outer_index == NONE {
            return None;
        }
    }
}

/// The runs of one feed that are left out because other feeds have them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Merged {
    pub(crate) count: u64,
    /// The feeds that have them, as positions in the network.
    pub(crate) into: BTreeSet<usize>,
}

/// What live data says about a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Known {
    Nothing,
    Times,
    Cancelled,
}

fn known(layer: &Layer, run: u32) -> Known {
    let Some(overlay) = layer.overlay.as_deref().filter(|_| layer.live) else {
        return Known::Nothing;
    };
    match overlay.runs().get(&run) {
        Some(changed) if changed.status.is_some() => Known::Times,
        Some(_) => Known::Nothing,
        None if overlay.hidden_runs().contains(run) => Known::Cancelled,
        None => Known::Nothing,
    }
}

/// Leaves one copy of each run that several feeds have. Of two equal runs the
/// one with live data stays, then the one of a feed with live data, of the
/// feed with fewer stops, of the first feed id. Of two runs where one has
/// more stops, the longer one stays and takes over the live data of the
/// other. A run that live data of one feed cancels goes in all feeds.
pub(crate) fn merge(base: &NetworkBase, layers: &mut [Layer]) -> Result<Vec<Merged>> {
    let feeds = base.routers.len();
    let mut merged = vec![Merged::default(); feeds];
    let mut hidden = vec![RunSet::default(); feeds];
    // Live times that a longer run takes over: (feed, its run, new calls).
    let mut carried = vec![Vec::<(u32, NewRun)>::new(); feeds];
    let rank = |feed: usize, run: u32| {
        (
            known(&layers[feed], run),
            layers[feed].live,
            Reverse(base.routers[feed].bundle().stops.len()),
            Reverse(feed),
        )
    };
    let edited = |feed: usize, run: u32| {
        // An edit changed the run: it is no longer the same vehicle.
        layers[feed]
            .overlay
            .as_deref()
            .is_some_and(|overlay| !layers[feed].live && overlay.hidden_runs().contains(run))
    };
    for b in 0..feeds {
        for a in 0..b {
            for pair in base.pairs.runs(&base.routers[a], &base.routers[b]).iter() {
                if hidden[a].contains(pair.run_a)
                    || hidden[b].contains(pair.run_b)
                    || edited(a, pair.run_a)
                    || edited(b, pair.run_b)
                {
                    continue;
                }
                let sides = [(a, pair.run_a, pair.head_a), (b, pair.run_b, pair.head_b)];
                let (kept, left) = match pair.extent {
                    Extent::Equal if rank(a, pair.run_a) >= rank(b, pair.run_b) => (0, 1),
                    Extent::AContains(_) => (0, 1),
                    Extent::Equal | Extent::BContains(_) => (1, 0),
                };
                let (mut kept, mut left) = (sides[kept], sides[left]);
                if let Extent::AContains(before) | Extent::BContains(before) = pair.extent
                    && known(&layers[kept.0], kept.1) == Known::Nothing
                {
                    match known(&layers[left.0], left.1) {
                        Known::Nothing => {}
                        // The vehicle does not run, wherever it goes.
                        Known::Cancelled => std::mem::swap(&mut kept, &mut left),
                        Known::Times => {
                            match carry(base, layers, left, kept, before as usize) {
                                Some(run) => carried[kept.0].push((kept.1, run)),
                                // It goes another way: the live one counts.
                                None => std::mem::swap(&mut kept, &mut left),
                            }
                        }
                    }
                }
                hidden[left.0].insert(left.1);
                merged[left.0].count += 1;
                merged[left.0].into.insert(kept.0);
            }
        }
    }
    for (feed, layer) in layers.iter_mut().enumerate() {
        let router = &base.routers[feed];
        if !carried[feed].is_empty() || !hidden[feed].is_empty() {
            let mut builder = match layer.overlay.as_deref() {
                Some(overlay) => OverlayBuilder::on(router, overlay)?,
                None => OverlayBuilder::new(router),
            };
            for (run, changed) in carried[feed].drain(..) {
                if !hidden[feed].contains(run) {
                    builder.replace_run(run, changed)?;
                }
            }
            for run in hidden[feed].iter() {
                builder.remove_run(run);
            }
            layer.overlay = Some(builder.finish());
        }
    }
    Ok(merged)
}

type Side3 = (usize, u32, u32);

/// The longer run with the live times of the shorter one.
fn carry(
    base: &NetworkBase,
    layers: &[Layer],
    (from_feed, from_run, from_head): Side3,
    (to_feed, _, to_head): Side3,
    before: usize,
) -> Option<NewRun> {
    let live = layers[from_feed]
        .overlay
        .as_deref()?
        .runs()
        .get(&from_run)?;
    if live.status != Some(TransitRunStatus::Live) {
        return None;
    }
    let planned = calls_from(&base.routers[from_feed], from_head);
    let mut calls = calls_from(&base.routers[to_feed], to_head);
    let trip = base.routers[to_feed]
        .bundle()
        .connections
        .get(to_head as usize)?
        .trip_index;
    let mut live_calls = live.calls.iter().peekable();
    let mut skipped = HashSet::new();
    let mut delay_s = 0_i64;
    let late = |time_s: u32, delay_s: i64| {
        u32::try_from((i64::from(time_s) + delay_s).max(0)).unwrap_or(time_s)
    };
    let mut first = None;
    for (index, call) in calls.iter_mut().enumerate().skip(before) {
        if let Some(plan) = planned.get(index - before) {
            let Some(known) = live_calls.next_if(|known| known.scheduled == plan.scheduled) else {
                skipped.insert(index);
                continue;
            };
            first.get_or_insert(index);
            let difference =
                |expected_s: u32, planned_s: u32| i64::from(expected_s) - i64::from(planned_s);
            call.arrival_s = late(call.arrival_s, difference(known.arrival_s, plan.arrival_s));
            delay_s = difference(known.departure_s, plan.departure_s);
        } else {
            call.arrival_s = late(call.arrival_s, delay_s);
        }
        call.departure_s = late(call.departure_s, delay_s).max(call.arrival_s);
    }
    // The stops before the shorter run keep their plan, unless the vehicle
    // is early.
    let mut limit_s = u32::MAX;
    for call in calls[..=first?].iter_mut().rev() {
        call.departure_s = call.departure_s.min(limit_s);
        call.arrival_s = call.arrival_s.min(call.departure_s);
        limit_s = call.arrival_s;
    }
    let mut time_s = 0;
    let mut kept = Vec::with_capacity(calls.len());
    for (index, mut call) in calls.into_iter().enumerate() {
        if skipped.contains(&index) {
            continue;
        }
        call.arrival_s = call.arrival_s.max(time_s);
        call.departure_s = call.departure_s.max(call.arrival_s);
        time_s = call.departure_s;
        kept.push(call);
    }
    (kept.len() >= 2).then_some(NewRun {
        trip,
        calls: kept,
        status: Some(TransitRunStatus::Live),
    })
}
