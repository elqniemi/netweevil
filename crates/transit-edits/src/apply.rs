//! Applies a stack of edits to the feeds of a request.

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use anyhow::{Context, Result, ensure};
use netweevil_transit::{PreparedTransitRouter, TransitBundle, TransitMode, TransitStop};
use netweevil_transit_network::FeedOverlay;

use crate::document::{ChangeAction, EditStop, TransitEdit, change_name};
use crate::index::{FeedIndex, folded};
use crate::report::{AppliedEdit, ChangeEffect, EditConflict, EditIssue, EditReport, Severity};
use crate::running::{PathFinder, distance_m};
use crate::work::FeedWork;

/// Most route ids in the effect of a change.
const REPORTED_ROUTES: usize = 50;
/// A new stop has the fare zone of the nearest base stop up to here.
const FARE_STOP_M: f64 = 5_000.0;

/// One edit of a stack.
#[derive(Clone, Copy)]
pub struct EditLayer<'a> {
    pub edit: &'a TransitEdit,
    pub variant: Option<&'a str>,
}

/// The feeds of a request with their edits.
pub struct EditedFeeds {
    pub(crate) feeds: Vec<FeedWork>,
    pub(crate) report: EditReport,
    pub(crate) found: Vec<FoundWay>,
}

/// One feed with its changes, ready for a search.
#[derive(Clone)]
pub struct EditedFeed {
    pub router: Arc<PreparedTransitRouter>,
    /// `None` when no edit changes the feed.
    pub overlay: Option<Arc<FeedOverlay>>,
}

/// The stops and lines that each edit made, by the names it gave them.
#[derive(Default)]
struct Scope {
    /// Id in the document to `(feed, stop)`.
    stops: HashMap<String, (usize, u32)>,
    /// Stops of the document that no line uses yet.
    declared: HashMap<String, EditStop>,
}

pub(crate) struct Applier<'a> {
    pub(crate) feeds: Vec<FeedWork>,
    layers: Vec<EditLayer<'a>>,
    layer: usize,
    pub(crate) change: Option<String>,
    scopes: Vec<Scope>,
    pub(crate) issues: Vec<EditIssue>,
    pub(crate) conflicts: Vec<EditConflict>,
    pub(crate) finder: Option<&'a dyn PathFinder>,
    /// Stops to the place where a `move_stop` put them, per feed.
    pub(crate) moved: BTreeMap<(usize, u32), u32>,
    /// Ways that the finder gave, for a document that keeps them.
    pub(crate) found: Vec<FoundWay>,
    /// Place of the current change among those of its variant.
    number: usize,
}

/// The way to one stop of a change, as a finder gave it.
pub(crate) struct FoundWay {
    pub(crate) layer: usize,
    pub(crate) number: usize,
    /// Counts from 1. One more than the stops of a `reroute`: its last part.
    pub(crate) stop: usize,
    pub(crate) points: Vec<[f64; 2]>,
}

/// Applies the edits in order, the first one lowest. `finder` finds the ways
/// of lines that follow streets or rail and have no path yet.
pub fn apply(
    layers: &[EditLayer<'_>],
    routers: &[Arc<PreparedTransitRouter>],
    finder: Option<&dyn PathFinder>,
) -> Result<EditedFeeds> {
    let indexes = routers
        .iter()
        .map(FeedIndex::new)
        .collect::<Result<Vec<_>>>()?;
    apply_to(layers, indexes, finder)
}

pub(crate) fn apply_to(
    layers: &[EditLayer<'_>],
    indexes: Vec<FeedIndex>,
    finder: Option<&dyn PathFinder>,
) -> Result<EditedFeeds> {
    let mut applier = Applier {
        feeds: indexes.into_iter().map(FeedWork::new).collect(),
        layers: layers.to_vec(),
        layer: 0,
        change: None,
        scopes: Vec::new(),
        issues: Vec::new(),
        conflicts: Vec::new(),
        finder,
        moved: BTreeMap::new(),
        found: Vec::new(),
        number: 0,
    };
    let mut report = EditReport::default();
    for (index, layer) in layers.iter().enumerate() {
        applier.layer = index;
        applier.change = None;
        applier.scopes.push(Scope::default());
        for feed in &mut applier.feeds {
            feed.edit = index;
        }
        let name = || match layer.edit.edit_id.as_str() {
            "" => format!("edit {}", index + 1),
            id => format!("edit '{id}'"),
        };
        let variant = layer.edit.chosen_variant(layer.variant)?;
        report.edits.push(AppliedEdit {
            edit_id: layer.edit.edit_id.clone(),
            version: (layer.edit.version > 0).then_some(layer.edit.version),
            variant: variant.map(|variant| variant.variant_id.clone()),
            label: match variant {
                Some(variant) if !variant.label.is_empty() => variant.label.clone(),
                _ => layer.edit.label.clone(),
            },
            base_changed: applier.check_base(),
        });
        let parts = layer.edit.parts(layer.variant)?;
        for stop in parts.stops {
            let declared = &mut applier.scopes[index].declared;
            declared.insert(stop.stop_id.clone(), stop.clone());
        }
        applier.check_declared_stops();
        for (number, change) in parts.changes.iter().enumerate() {
            let change_id = change_name(change, number).trim_matches('\'').to_owned();
            applier.change = Some(change_id.clone());
            applier.number = number;
            applier
                .run(&change.action)
                .with_context(|| format!("{}, change '{change_id}'", name()))?;
            let effect = applier.take_effect(change_id, change.action.op());
            report.changes.push(effect);
        }
    }
    applier.change = None;
    report.issues = applier.issues;
    report.conflicts = applier.conflicts;
    Ok(EditedFeeds {
        feeds: applier.feeds,
        report,
        found: applier.found,
    })
}

impl EditedFeeds {
    pub fn report(&self) -> &EditReport {
        &self.report
    }

    /// The overlays of the feeds, in the order in which the feeds were given.
    pub fn overlays(&mut self) -> Result<Vec<EditedFeed>> {
        let mut feeds = Vec::new();
        for work in &self.feeds {
            let mut feed = EditedFeed {
                router: Arc::clone(&work.index.router),
                overlay: None,
            };
            if !work.is_unchanged() {
                let (overlay, left_out) = work
                    .overlay()
                    .with_context(|| format!("feed '{}'", work.feed_id()))?;
                feed.overlay = Some(overlay);
                if left_out > 0 {
                    self.report.issues.push(EditIssue {
                        severity: Severity::Warning,
                        code: "before_first_date".into(),
                        message: format!(
                            "{left_out} runs start before the first date of the timetable and were left out"
                        ),
                        edit_id: String::new(),
                        change: None,
                        feed_id: Some(work.feed_id().to_owned()),
                        route_id: None,
                        stop_id: None,
                    });
                }
            }
            feeds.push(feed);
        }
        Ok(feeds)
    }

    /// One feed with its changes as a feed of its own, to store and load.
    pub fn build(&mut self, feed_id: &str, output_feed_id: &str) -> Result<TransitBundle> {
        ensure!(
            feed_id != output_feed_id,
            "the built feed needs another id than '{feed_id}'"
        );
        let feeds = self.overlays()?;
        let feed = feeds
            .iter()
            .find(|feed| feed.router.bundle().feed_id == feed_id)
            .with_context(|| format!("the request has no feed '{feed_id}'"))?;
        let overlay = feed
            .overlay
            .as_ref()
            .with_context(|| format!("the edits do not change feed '{feed_id}'"))?;
        Ok(overlay.merged_bundle(output_feed_id))
    }
}

/// The issue that was just written, to say more of it.
pub(crate) struct IssueMut<'a> {
    issue: &'a mut EditIssue,
    feed_ids: Vec<String>,
}

impl IssueMut<'_> {
    pub(crate) fn about_route(self, feed: usize, route_id: &str) {
        self.issue.feed_id = self.feed_ids.get(feed).cloned();
        self.issue.route_id = Some(route_id.to_owned());
    }

    pub(crate) fn about_stop(self, feed: usize, stop_id: &str) {
        self.issue.feed_id = self.feed_ids.get(feed).cloned();
        self.issue.stop_id = Some(stop_id.to_owned());
    }
}

impl std::ops::Deref for IssueMut<'_> {
    type Target = EditIssue;

    fn deref(&self) -> &EditIssue {
        self.issue
    }
}

impl std::ops::DerefMut for IssueMut<'_> {
    fn deref_mut(&mut self) -> &mut EditIssue {
        self.issue
    }
}

impl<'a> Applier<'a> {
    pub(crate) fn keep_way(&mut self, stop: usize, points: &[[f64; 2]]) {
        self.found.push(FoundWay {
            layer: self.layer,
            number: self.number,
            stop,
            points: points.to_vec(),
        });
    }

    pub(crate) fn layer(&self) -> EditLayer<'a> {
        self.layers[self.layer]
    }

    /// Writes an issue of the current change. One that is there already is not
    /// written again.
    pub(crate) fn issue(
        &mut self,
        severity: Severity,
        code: &str,
        message: String,
    ) -> IssueMut<'_> {
        let edit_id = self.layer().edit.edit_id.clone();
        let known = self.issues.iter().position(|issue| {
            issue.code == code
                && issue.message == message
                && issue.edit_id == edit_id
                && issue.change == self.change
        });
        let position = known.unwrap_or_else(|| {
            self.issues.push(EditIssue {
                severity,
                code: code.to_owned(),
                message,
                edit_id,
                change: self.change.clone(),
                feed_id: None,
                route_id: None,
                stop_id: None,
            });
            self.issues.len() - 1
        });
        let feeds = self.feeds.iter();
        IssueMut {
            feed_ids: feeds.map(|feed| feed.feed_id().to_owned()).collect(),
            issue: &mut self.issues[position],
        }
    }

    pub(crate) fn unknown_stop(&mut self, stop_id: &str) {
        self.issue(
            Severity::Error,
            "unknown_stop",
            format!("no feed of the request and no edit has stop '{stop_id}'"),
        )
        .stop_id = Some(stop_id.to_owned());
    }

    pub(crate) fn nothing_selected(&mut self) {
        self.issue(
            Severity::Warning,
            "nothing_selected",
            "the selection holds no trip in this timetable".into(),
        );
    }

    /// The selection has trips, and none of them fits the change.
    pub(crate) fn no_effect(&mut self, why: &str) {
        self.issue(Severity::Warning, "no_effect", why.to_owned());
    }

    fn edit_name(&self, layer: usize) -> String {
        self.layers[layer].edit.edit_id.clone()
    }

    pub(crate) fn conflict(
        &mut self,
        code: &str,
        feed: usize,
        with: usize,
        message: String,
    ) -> &mut EditConflict {
        let conflict = EditConflict {
            code: code.to_owned(),
            message,
            edit_id: self.edit_name(self.layer),
            change: self.change.clone().unwrap_or_default(),
            with_edit_id: self.edit_name(with),
            feed_id: self.feeds[feed].feed_id().to_owned(),
            route_id: None,
            stop_id: None,
            run_count: 0,
        };
        self.conflicts.push(conflict);
        self.conflicts.last_mut().expect("a conflict was written")
    }

    /// A change names a route that a lower edit removed.
    pub(crate) fn check_removed_route(&mut self, feed: usize, route: u32) {
        let Some(&with) = self.feeds[feed].removed_routes.get(&route) else {
            return;
        };
        if with >= self.layer {
            return;
        }
        let route_id = self.feeds[feed].route(route).route_id.clone();
        let message = format!(
            "route '{route_id}' has no trips here, because edit '{}' removed it",
            self.edit_name(with)
        );
        self.conflict("removed_route", feed, with, message).route_id = Some(route_id);
    }

    /// New service at a stop that a lower edit closed.
    pub(crate) fn check_closed_stop(&mut self, feed: usize, stop: u32) {
        let Some(&with) = self.feeds[feed].closed_stops.get(&stop) else {
            return;
        };
        if with >= self.layer {
            return;
        }
        let stop_id = self.feeds[feed].stop(stop).stop_id.clone();
        let message = format!(
            "the change stops at '{stop_id}', which edit '{}' closed",
            self.edit_name(with)
        );
        self.conflict("closed_stop", feed, with, message).stop_id = Some(stop_id);
    }

    /// Whether a feed is another import than the one the edit was stored for.
    /// Also reports feeds that the edit was made for and the request lacks.
    fn check_base(&mut self) -> bool {
        let base = &self.layer().edit.base;
        let in_request = |feed_id: &str| self.feeds.iter().any(|feed| feed.feed_id() == feed_id);
        let missing = base
            .feed_ids
            .iter()
            .filter(|feed_id| !in_request(feed_id) && !feed_id.starts_with("catalog:"))
            .cloned()
            .collect::<Vec<_>>();
        let changed = self.feeds.iter().any(|feed| {
            let known = base
                .feeds
                .iter()
                .find(|known| known.feed_id == feed.feed_id());
            known.is_some_and(|known| known.fingerprint != feed.index.fingerprint())
        });
        if !missing.is_empty() {
            self.issue(
                Severity::Warning,
                "feed_not_in_request",
                format!(
                    "the edit was made for feed '{}', which the request does not use",
                    missing.join("', '")
                ),
            );
        }
        if changed {
            self.issue(
                Severity::Info,
                "base_changed",
                "the timetable is another import than the one the edit was stored for".into(),
            );
        }
        let derived = self
            .feeds
            .iter()
            .find(|feed| feed.index.dates_are_derived());
        if let Some(feed_id) = derived.map(|feed| feed.feed_id().to_owned()) {
            self.issue(
                Severity::Info,
                "no_run_details",
                format!(
                    "feed '{feed_id}' was imported without --realtime: directions are not known, and a trip after midnight counts for the next date"
                ),
            );
        }
        changed
    }

    /// Stops of the document whose ids are in use already.
    fn check_declared_stops(&mut self) {
        let mut ids = self.scopes[self.layer]
            .declared
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        ids.sort();
        for stop_id in ids {
            let lower = (0..self.layer).find_map(|layer| {
                let (feed, _) = self.scopes[layer].stops.get(&stop_id)?;
                Some((layer, *feed))
            });
            if let Some((with, feed)) = lower {
                let message = format!(
                    "stop '{stop_id}' is also a stop of edit '{}'; each edit uses its own",
                    self.edit_name(with)
                );
                self.conflict("same_stop_id", feed, with, message).stop_id = Some(stop_id);
            } else if let Some(feed) =
                (0..self.feeds.len()).find(|feed| self.feeds[*feed].index.stop(&stop_id).is_some())
            {
                self.issue(
                    Severity::Warning,
                    "stop_id_in_base",
                    format!("the timetable has a stop '{stop_id}' too; the edit uses its own"),
                )
                .about_stop(feed, &stop_id);
            }
        }
    }

    /// The stop of this name in a feed: one of this edit, then one of a lower
    /// edit, then one of the feed.
    pub(crate) fn scoped_stop(&self, feed: usize, stop_id: &str) -> Option<u32> {
        let own = self.scopes[..=self.layer].iter().rev().find_map(|scope| {
            let (at, stop) = scope.stops.get(stop_id)?;
            (*at == feed).then_some(*stop)
        });
        own.or_else(|| self.feeds[feed].index.stop(stop_id))
            .or_else(|| self.feeds[feed].added_stop(stop_id))
    }

    /// The position of a stop that a change names.
    pub(crate) fn stop_place(&mut self, feed_id: Option<&str>, stop_id: &str) -> Option<[f64; 2]> {
        if let Some(declared) = self.declared(stop_id) {
            return Some([declared.lon, declared.lat]);
        }
        let (feed, stop) = self.any_feed_stop(feed_id, stop_id)?;
        Some(self.feeds[feed].place(stop))
    }

    pub(crate) fn declared(&self, stop_id: &str) -> Option<&EditStop> {
        let scopes = self.scopes[..=self.layer].iter().rev();
        scopes
            .filter_map(|scope| scope.declared.get(stop_id))
            .next()
    }

    /// A stop of any feed, the one named first.
    pub(crate) fn any_feed_stop(
        &mut self,
        feed_id: Option<&str>,
        stop_id: &str,
    ) -> Option<(usize, u32)> {
        let feeds = (0..self.feeds.len())
            .filter(|feed| feed_id.is_none_or(|id| self.feeds[*feed].feed_id() == id))
            .collect::<Vec<_>>();
        let by_id = feeds
            .iter()
            .find_map(|feed| Some((*feed, self.scoped_stop(*feed, stop_id)?)));
        let of_station = || {
            let mut feeds = feeds.iter();
            feeds.find_map(|feed| Some((*feed, self.feeds[*feed].index.busiest_of(stop_id)?)))
        };
        by_id.or_else(of_station).or_else(|| {
            feeds
                .iter()
                .find_map(|feed| Some((*feed, self.renamed_stop(*feed, stop_id)?)))
        })
    }

    /// The number of a stop in the feed of a line. A stop of the document and
    /// a stop of another feed get a place in this feed at their first use.
    pub(crate) fn stop_in(
        &mut self,
        feed: usize,
        feed_id: Option<&str>,
        stop_id: &str,
    ) -> Option<u32> {
        if let Some(declared) = self.declared(stop_id).cloned() {
            let scope = (0..=self.layer)
                .rev()
                .find(|layer| self.scopes[*layer].declared.contains_key(stop_id))?;
            if let Some((at, stop)) = self.scopes[scope].stops.get(stop_id)
                && *at == feed
            {
                return Some(*stop);
            }
            let stop = self.new_stop(feed, declared, self.edit_name(scope));
            let stops = &mut self.scopes[scope].stops;
            stops.insert(stop_id.to_owned(), (feed, stop));
            return Some(stop);
        }
        let own = feed_id.is_none_or(|id| self.feeds[feed].feed_id() == id);
        if own && let Some(stop) = self.scoped_stop(feed, stop_id) {
            return Some(stop);
        }
        let (other, stop) = self.any_feed_stop(feed_id, stop_id)?;
        if other == feed {
            return Some(stop);
        }
        // The line belongs to another feed than the stop: the feed of the line
        // gets a stop at the same place, and the two are a walk of 0 m apart.
        let record = self.feeds[other].stop(stop).clone();
        let name = format!("{}/{}", self.feeds[other].feed_id(), record.stop_id);
        if let Some(known) = self.feeds[feed].added_stop(&name) {
            return Some(known);
        }
        let copy = self.feeds[feed].add_stop(TransitStop {
            stop_id: name,
            ..record
        });
        self.set_stop_fare(feed, copy, None);
        Some(copy)
    }

    /// Adds a stop of a document to a feed.
    pub(crate) fn new_stop(&mut self, feed: usize, stop: EditStop, edit_id: String) -> u32 {
        let mut stop_id = stop.stop_id.clone();
        if self.feeds[feed].has_stop(&stop_id) {
            stop_id = format!("{stop_id}@{edit_id}");
            let base = stop_id.clone();
            let mut number = 2;
            while self.feeds[feed].has_stop(&stop_id) {
                stop_id = format!("{base}~{number}");
                number += 1;
            }
        }
        let added = self.feeds[feed].add_stop(TransitStop {
            stop_id,
            name: stop.name,
            lon: stop.lon,
            lat: stop.lat,
            binding: stop.binding,
        });
        self.set_stop_fare(feed, added, stop.fare_like_stop_id.as_deref());
        added
    }

    /// Gives an added stop the fare zone of a base stop: the one that the
    /// document names, else the nearest one.
    fn set_stop_fare(&mut self, feed: usize, stop: u32, like: Option<&str>) {
        let has_fares = |work: &FeedWork| {
            let fares = work.index.bundle().fares.as_ref();
            fares.is_some_and(|fares| {
                let v2 = fares.v2.as_ref();
                !fares.zones.is_empty() || v2.is_some_and(|v2| !v2.areas.is_empty())
            })
        };
        if !has_fares(&self.feeds[feed]) {
            return;
        }
        let named = match like {
            None => None,
            Some(id) => {
                let found = self.feeds[feed].index.stop(id);
                if found.is_none() {
                    self.unknown_stop(id);
                }
                found
            }
        };
        let work = &self.feeds[feed];
        let place = work.place(stop);
        let like = named.or_else(|| {
            let router = &work.index.router;
            let near = router.stop_spatial_index().nearby_stops(
                work.index.bundle(),
                place[0],
                place[1],
                FARE_STOP_M,
            );
            let nearest = near.into_iter().min_by(|a, b| {
                a.distance_m
                    .total_cmp(&b.distance_m)
                    .then(a.stop_index.cmp(&b.stop_index))
            });
            nearest.map(|stop| stop.stop_index)
        });
        if let Some(like) = like {
            self.feeds[feed].fares.stops_like.insert(stop, like);
        }
    }

    /// The nearest base stop within a distance that a mode serves, for a stop
    /// given by its place.
    pub(crate) fn stop_near(
        &self,
        feed: usize,
        place: [f64; 2],
        within_m: f64,
        mode: TransitMode,
    ) -> Option<u32> {
        let work = &self.feeds[feed];
        let router = &work.index.router;
        let near = router.stop_spatial_index().nearby_stops(
            work.index.bundle(),
            place[0],
            place[1],
            within_m,
        );
        let distance = |stop: u32| distance_m(place, work.place(stop));
        near.into_iter()
            .map(|stop| stop.stop_index)
            .filter(|stop| {
                let trips = work.index.trips_from([*stop]);
                let routes = trips.iter().map(|trip| {
                    let route = work.index.bundle().trips[*trip as usize].route_index;
                    work.route(route)
                });
                routes.into_iter().any(|route| route.mode == mode)
            })
            .min_by(|a, b| distance(*a).total_cmp(&distance(*b)).then(a.cmp(b)))
    }

    /// Ends a change: what it did, and the conflicts with lower edits.
    fn take_effect(&mut self, change: String, op: &str) -> ChangeEffect {
        let mut total = ChangeEffect {
            edit_id: self.layer().edit.edit_id.clone(),
            change,
            op: op.to_owned(),
            ..ChangeEffect::default()
        };
        for feed in 0..self.feeds.len() {
            let effect = std::mem::take(&mut self.feeds[feed].effect);
            total.changed_runs += effect.changed_runs;
            total.added_runs += effect.added_runs;
            total.removed_runs += effect.removed_runs;
            let room = REPORTED_ROUTES.saturating_sub(total.route_ids.len());
            let ids = effect.routes.iter().take(room);
            let ids = ids.map(|route| self.feeds[feed].route(*route).route_id.clone());
            total.route_ids.extend(ids);
            for ((with, route), runs) in effect.shared {
                let route_id = self.feeds[feed].route(route).route_id.clone();
                let message = format!(
                    "edit '{}' changed {runs} runs of route '{route_id}' before; this change is on top of that",
                    self.edit_name(with)
                );
                let conflict = self.conflict("same_trips", feed, with, message);
                conflict.route_id = Some(route_id);
                conflict.run_count = runs;
            }
        }
        total
    }

    fn run(&mut self, action: &ChangeAction) -> Result<()> {
        match action {
            ChangeAction::AddLine(line) => self.add_line(line),
            ChangeAction::CopyLine(change) => self.copy_line(change),
            ChangeAction::SetHeadway(change) => self.set_headway(change),
            ChangeAction::SetServiceHours(change) => self.set_service_hours(change),
            ChangeAction::CopyServiceDay(change) => self.copy_service_day(change),
            ChangeAction::AddTrips(change) => self.add_trips(change),
            ChangeAction::RemoveTrips(change) => self.remove_trips(change, false),
            ChangeAction::RemoveRoutes(change) => self.remove_trips(change, true),
            ChangeAction::ShiftTrips(change) => self.shift_trips(change),
            ChangeAction::SetRunningTimes(change) => self.set_running_times(change),
            ChangeAction::SetDwellTimes(change) => self.set_dwell_times(change),
            ChangeAction::InsertStops(change) => self.insert_stops(change),
            ChangeAction::SkipStops(change) => self.skip_stops(change),
            ChangeAction::CloseStops(change) => self.close_stops(change),
            ChangeAction::MoveStop(change) => self.move_stop(change),
            ChangeAction::ReplaceStop(change) => self.replace_stop(change),
            ChangeAction::ExtendLine(change) => self.extend_line(change),
            ChangeAction::CutLine(change) => self.cut_line(change),
            ChangeAction::SplitLine(change) => self.split_line(change),
            ChangeAction::JoinLines(change) => self.join_lines(change),
            ChangeAction::Reroute(change) => self.reroute(change),
            ChangeAction::SetRoute(change) => self.set_route(change),
        }
    }
}

impl TransitEdit {
    /// Writes down which feeds the edit was made for, and the names of the
    /// routes and stops that it uses, so that a newer import can be compared
    /// and its other ids found.
    pub fn record_base(&mut self, routers: &[Arc<PreparedTransitRouter>]) -> Result<()> {
        use crate::document::{BaseFeed, BaseRoute, BaseStop};

        let changes = || {
            let shared = self.changes.iter();
            shared.chain(self.variants.iter().flat_map(|variant| &variant.changes))
        };
        let mut route_ids = Vec::new();
        let mut stop_ids = Vec::new();
        for change in changes() {
            for select in change.action.selections() {
                route_ids.extend(select.route_ids.iter().map(String::as_str));
                stop_ids.extend(select.stop_ids.iter().map(String::as_str));
            }
            if let ChangeAction::AddLine(line) = &change.action {
                route_ids.extend(line.route_id.as_deref());
            }
            stop_ids.extend(change.action.stop_ids());
        }
        let mut feeds = Vec::new();
        for router in routers {
            let index = FeedIndex::new(router)?;
            let bundle = index.bundle();
            let routes = route_ids.iter().filter_map(|route_id| {
                let number = index.route(route_id)?;
                let route = &bundle.routes[number as usize];
                let known = BaseRoute {
                    short_name: route.short_name.clone(),
                    long_name: route.long_name.clone(),
                    mode: route.mode,
                    agency_id: index.agency_of(number).map(str::to_owned),
                };
                Some(((*route_id).to_owned(), known))
            });
            let stops = stop_ids.iter().filter_map(|stop_id| {
                let stop = &bundle.stops[index.stop(stop_id)? as usize];
                let known = BaseStop {
                    name: stop.name.clone(),
                    lon: stop.lon,
                    lat: stop.lat,
                };
                Some(((*stop_id).to_owned(), known))
            });
            feeds.push(BaseFeed {
                feed_id: bundle.feed_id.clone(),
                fingerprint: index.fingerprint().to_owned(),
                routes: routes.collect(),
                stops: stops.collect(),
            });
        }
        // What a feed of before knew stays known: an id that this import no
        // longer has is still found by its names.
        for feed in &mut feeds {
            let before = self
                .base
                .feeds
                .iter()
                .find(|known| known.feed_id == feed.feed_id);
            let Some(before) = before else { continue };
            for (route_id, route) in &before.routes {
                if route_ids.contains(&route_id.as_str()) {
                    feed.routes
                        .entry(route_id.clone())
                        .or_insert_with(|| route.clone());
                }
            }
            for (stop_id, stop) in &before.stops {
                if stop_ids.contains(&stop_id.as_str()) {
                    feed.stops
                        .entry(stop_id.clone())
                        .or_insert_with(|| stop.clone());
                }
            }
        }
        if self.base.feed_ids.is_empty() && self.base.feed_set.is_none() {
            self.base.feed_ids = feeds.iter().map(|feed| feed.feed_id.clone()).collect();
        }
        self.base.feeds = feeds;
        Ok(())
    }
}

/// Whether two names are the same apart from case and signs.
pub(crate) fn same_name(a: &str, b: &str) -> bool {
    folded(a) == folded(b)
}
