//! Walks between the stops of a network, as a search takes them.
//!
//! A route search gains nothing from a walk to a stop that no vehicle leaves,
//! and joined feeds have many of those: each feed can have its own copy of a
//! stop, and often only one of the copies has service. [`RouteWalks`] joins
//! the walks inside the feeds with the links between them and leaves the
//! useless ones out. It depends only on the prepared feeds, so live data and
//! edits use the same one; what they add is in [`ExtraWalks`]. A service area
//! reports the stops that are only reached on foot, and so takes all walks.

use std::collections::HashMap;

use netweevil_transit::PreparedTransitRouter;
use netweevil_transit::internals::{Csr, StopCandidate};
use rayon::prelude::*;

use crate::links::LinkRows;
use crate::numbers::Numbering;

/// The walks a route search can use between the stops of the prepared feeds,
/// nearest first.
pub(crate) struct RouteWalks {
    /// By start: walks to stops that a vehicle leaves.
    pub(crate) forward: Csr<StopCandidate>,
    /// By end: walks from stops where a vehicle arrives. `stop_index` is the
    /// start.
    pub(crate) reverse: Csr<StopCandidate>,
}

/// All walks between different stops of the prepared feeds, with their start.
fn all_walks<'a>(
    stops: &'a Numbering,
    inside: &'a [&'a Csr<StopCandidate>],
    links: &'a LinkRows,
    feed: usize,
) -> impl Iterator<Item = (u32, StopCandidate)> + Clone + 'a {
    let first = stops.first(feed);
    let rows = inside[feed];
    (0..rows.len() as u32).flat_map(move |stop| {
        let from = first + stop;
        let inside = rows[stop as usize].iter().map(move |walk| {
            let mut walk = *walk;
            walk.stop_index += first;
            walk
        });
        inside
            .filter(move |walk| walk.stop_index != from)
            .chain(links.leaving(from).iter().copied())
            .map(move |walk| (from, walk))
    })
}

fn sorted(mut rows: Csr<StopCandidate>) -> Csr<StopCandidate> {
    rows.for_each_row_mut(|row| row.sort_by(|a, b| a.distance_m.total_cmp(&b.distance_m)));
    rows
}

impl RouteWalks {
    /// `inside` has the walks inside each feed, in the numbers of the feed.
    pub(crate) fn build(
        routers: &[&PreparedTransitRouter],
        stops: &Numbering,
        inside: &[&Csr<StopCandidate>],
        links: &LinkRows,
    ) -> Self {
        let departs = routers
            .iter()
            .flat_map(|router| router.departure_index().by_stop.rows())
            .map(|row| !row.is_empty())
            .collect::<Vec<_>>();
        let arrives = routers
            .par_iter()
            .map(|router| router.arrival_stops())
            .collect::<Vec<_>>()
            .concat();
        let count = stops.base_len() as usize;
        let walks = (0..routers.len()).flat_map(|feed| all_walks(stops, inside, links, feed));
        let (forward, reverse) = rayon::join(
            || {
                sorted(Csr::group(
                    count,
                    walks
                        .clone()
                        .filter(|(_, walk)| departs[walk.stop_index as usize]),
                ))
            },
            || {
                sorted(Csr::group(
                    count,
                    walks
                        .clone()
                        .filter(|(from, _)| arrives[*from as usize])
                        .map(turned),
                ))
            },
        );
        Self { forward, reverse }
    }

    pub(crate) fn bytes(&self) -> usize {
        self.forward.bytes() + self.reverse.bytes()
    }
}

/// A walk by its end.
fn turned((from, mut walk): (u32, StopCandidate)) -> (u32, StopCandidate) {
    let to = walk.stop_index;
    walk.stop_index = from;
    (to, walk)
}

type WalkRows = HashMap<u32, Vec<StopCandidate>>;

/// Stops that only an overlay serves: they have no departures, or no
/// arrivals, in the prepared feed.
#[derive(Default)]
pub(crate) struct NewlyServed {
    pub(crate) departs: Vec<u32>,
    pub(crate) arrives: Vec<u32>,
}

impl NewlyServed {
    pub(crate) fn is_empty(&self) -> bool {
        self.departs.is_empty() && self.arrives.is_empty()
    }
}

/// Walks that the overlays of a network add, nearest first.
#[derive(Default)]
pub(crate) struct ExtraWalks {
    /// To and from added stops, by start.
    added: WalkRows,
    /// The same by end. Absent for straight lines, which are the same both
    /// ways.
    added_back: Option<WalkRows>,
    /// The same with the walks that [`RouteWalks`] leaves out and that the
    /// overlays make useful, by start and by end. Absent when there are none.
    route: Option<[WalkRows; 2]>,
}

impl ExtraWalks {
    pub(crate) fn new(
        added: WalkRows,
        added_back: Option<WalkRows>,
        served: &NewlyServed,
        stops: &Numbering,
        inside: &[&Csr<StopCandidate>],
        links: &LinkRows,
    ) -> Self {
        if served.is_empty() {
            return Self {
                added,
                added_back,
                route: None,
            };
        }
        let by_end = added_back.as_ref().unwrap_or(&added).clone();
        let mut route = [added.clone(), by_end];
        let marked = |list: &[u32]| {
            let mut marks = vec![false; stops.base_len() as usize];
            for stop in list {
                marks[*stop as usize] = true;
            }
            marks
        };
        let (departs, arrives) = (marked(&served.departs), marked(&served.arrives));
        for feed in 0..inside.len() {
            for (from, walk) in all_walks(stops, inside, links, feed) {
                if departs[walk.stop_index as usize] {
                    route[0].entry(from).or_default().push(walk);
                }
                if arrives[from as usize] {
                    let (to, walk) = turned((from, walk));
                    route[1].entry(to).or_default().push(walk);
                }
            }
        }
        for row in route.iter_mut().flat_map(WalkRows::values_mut) {
            row.sort_by(|a, b| a.distance_m.total_cmp(&b.distance_m));
        }
        Self {
            added,
            added_back,
            route: Some(route),
        }
    }

    /// Walks to and from added stops, by start or by end.
    pub(crate) fn of_added(&self, by_end: bool) -> &WalkRows {
        match &self.added_back {
            Some(back) if by_end => back,
            _ => &self.added,
        }
    }

    /// Rows for a route search, by start or by end.
    pub(crate) fn for_routes(&self, by_end: bool) -> &WalkRows {
        match &self.route {
            Some(route) => &route[usize::from(by_end)],
            None => self.of_added(by_end),
        }
    }
}

/// Up to three sorted rows of walks as one, nearest first. Of walks as long as
/// each other, those of the earlier row come first.
pub(crate) struct Nearest<'a> {
    /// Walks inside a feed, and what to add to their stop numbers.
    pub(crate) inside: &'a [StopCandidate],
    pub(crate) first: u32,
    pub(crate) links: &'a [StopCandidate],
    pub(crate) extra: &'a [StopCandidate],
    pub(crate) max_distance_m: f64,
}

impl Iterator for Nearest<'_> {
    type Item = StopCandidate;

    #[inline]
    fn next(&mut self) -> Option<StopCandidate> {
        let mut from = &mut self.inside;
        let mut first = self.first;
        if !self.links.is_empty() && nearer(self.links, from) {
            from = &mut self.links;
            first = 0;
        }
        if !self.extra.is_empty() && nearer(self.extra, from) {
            from = &mut self.extra;
            first = 0;
        }
        let (walk, rest) = from.split_first()?;
        if walk.distance_m > self.max_distance_m {
            return None;
        }
        *from = rest;
        let mut walk = *walk;
        walk.stop_index += first;
        Some(walk)
    }
}

/// Whether the first walk of `row` is nearer than that of `other`.
#[inline]
fn nearer(row: &[StopCandidate], other: &[StopCandidate]) -> bool {
    other
        .first()
        .is_none_or(|other| row[0].distance_m < other.distance_m)
}
