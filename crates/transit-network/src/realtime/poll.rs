//! The live data of the loaded feeds: polls the sources, keeps what they said,
//! and publishes a snapshot per feed.
//!
//! The network code and the threads are the host's. A host asks
//! [`LiveData::due`] which sources to get, calls [`LiveData::poll`] for each
//! on a thread that may wait, and gives the feeds of a request to
//! [`LiveData::live_feed`], which never waits for a source.

use std::collections::BTreeMap;
use std::hash::{BuildHasher, Hash, RandomState};
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use netweevil_transit::PreparedTransitRouter;
use serde::Serialize;

use super::proto::FeedMessage;
use super::{
    Conditional, MatchReport, RealtimeMatcher, RealtimeSnapshot, RealtimeSource, SourceData,
    SourceResponse, TryLater,
};
use crate::network_time::utc;
use crate::overlay::FeedOverlay;
use crate::router::LiveFeed;

/// The shortest time between two requests to one source.
pub const MIN_POLL_INTERVAL: Duration = Duration::from_secs(30);
/// The longest wait after failures.
const MAX_BACK_OFF: Duration = Duration::from_secs(30 * 60);
/// The longest wait that a server can ask for.
const MAX_ASKED_WAIT: Duration = Duration::from_secs(24 * 60 * 60);
/// Snapshots on edited timetables that are kept per feed.
const EDITED_SNAPSHOTS: usize = 4;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|error| error.into_inner())
}

/// What is known of one source.
#[derive(Debug, Clone, Default, Serialize)]
pub struct SourceStatus {
    /// The address without keys.
    pub source: String,
    pub last_attempt: Option<String>,
    /// The last answer that was data, or that said the data is unchanged.
    pub last_success: Option<String>,
    /// When the producer made the data.
    pub data_time: Option<String>,
    pub age_s: Option<i64>,
    pub entity_count: usize,
    /// Bytes of the last message.
    pub byte_count: usize,
    pub fetch_ms: Option<u64>,
    pub consecutive_failures: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    pub next_attempt: Option<String>,
    /// Share of the trip updates that fit the timetable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub match_rate: Option<f64>,
    #[serde(rename = "match", skip_serializing_if = "Option::is_none")]
    pub report: Option<MatchReport>,
}

/// What is known of the live data of one feed.
#[derive(Debug, Clone, Serialize)]
pub struct LiveFeedStatus {
    pub feed_id: String,
    /// Requests with `realtime` use the data now.
    pub usable: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub data_time: Option<String>,
    pub age_s: Option<i64>,
    pub changed_run_count: usize,
    pub sources: Vec<SourceStatus>,
}

#[derive(Default)]
struct SourceState {
    data: Option<Arc<SourceData>>,
    known: Conditional,
    status: SourceStatus,
    last_attempt_unix_s: Option<i64>,
    last_success_unix_s: Option<i64>,
    next_unix_s: i64,
    in_flight: bool,
}

struct Source {
    source: Arc<dyn RealtimeSource>,
    state: Mutex<SourceState>,
}

/// A snapshot on an edited timetable and the sources it was made from.
struct EditedSnapshot {
    edits: Arc<FeedOverlay>,
    version: u64,
    live: LiveFeed,
}

#[derive(Default)]
struct Published {
    matcher: Option<Arc<RealtimeMatcher>>,
    live: Option<LiveFeed>,
    /// Grows with each new message.
    version: u64,
    edited: Vec<EditedSnapshot>,
}

struct Feed {
    sources: Vec<Source>,
    published: RwLock<Published>,
    /// Held while a snapshot is built, so that the last one is the newest.
    build: Mutex<()>,
}

/// The sources and snapshots of all feeds. A slow or broken source holds up
/// neither a request nor another feed.
pub struct LiveData {
    max_age_s: i64,
    feeds: RwLock<BTreeMap<String, Arc<Feed>>>,
}

impl LiveData {
    pub fn new(max_age_s: i64) -> Self {
        Self {
            max_age_s,
            feeds: RwLock::default(),
        }
    }

    pub fn max_age_s(&self) -> i64 {
        self.max_age_s
    }

    /// Sets the sources of each feed. A feed whose sources have the same
    /// labels keeps its data.
    pub fn set_sources(&self, sources: BTreeMap<String, Vec<Arc<dyn RealtimeSource>>>) {
        let mut feeds = self.feeds.write().unwrap_or_else(|e| e.into_inner());
        let mut next = BTreeMap::new();
        for (feed_id, sources) in sources {
            let labels = sources.iter().map(|source| source.label());
            let same = feeds.remove(&feed_id).filter(|feed| {
                let known = feed.sources.iter().map(|source| source.source.label());
                known.eq(labels)
            });
            let feed = same.unwrap_or_else(|| {
                let sources = sources.into_iter().map(|source| Source {
                    state: Mutex::new(SourceState {
                        status: SourceStatus {
                            source: source.label(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }),
                    source,
                });
                Arc::new(Feed {
                    sources: sources.collect(),
                    published: RwLock::default(),
                    build: Mutex::default(),
                })
            });
            next.insert(feed_id, feed);
        }
        *feeds = next;
    }

    fn feed(&self, feed_id: &str) -> Option<Arc<Feed>> {
        let feeds = self.feeds.read().unwrap_or_else(|e| e.into_inner());
        feeds.get(feed_id).cloned()
    }

    /// Feeds with sources.
    pub fn feed_ids(&self) -> Vec<String> {
        let feeds = self.feeds.read().unwrap_or_else(|e| e.into_inner());
        feeds.keys().cloned().collect()
    }

    /// The sources to get now, as feed id and number. Each is given once,
    /// until [`LiveData::poll`] is done with it.
    pub fn due(&self, now_unix_s: i64) -> Vec<(String, usize)> {
        let feeds = self.feeds.read().unwrap_or_else(|e| e.into_inner());
        let mut due = Vec::new();
        for (feed_id, feed) in &*feeds {
            for (index, source) in feed.sources.iter().enumerate() {
                let mut state = lock(&source.state);
                if !state.in_flight && state.next_unix_s <= now_unix_s {
                    state.in_flight = true;
                    due.push((feed_id.clone(), index));
                }
            }
        }
        due
    }

    /// One source and what is known of its last answer, for a host that
    /// makes the request itself before [`LiveData::poll`].
    pub fn source(
        &self,
        feed_id: &str,
        index: usize,
    ) -> Option<(Arc<dyn RealtimeSource>, Conditional)> {
        let feed = self.feed(feed_id)?;
        let source = feed.sources.get(index)?;
        let known = lock(&source.state).known.clone();
        Some((Arc::clone(&source.source), known))
    }

    /// Gives back a source from [`LiveData::due`] without getting it.
    pub fn release(&self, feed_id: &str, index: usize) {
        if let Some(source) = self
            .feed(feed_id)
            .as_ref()
            .and_then(|feed| feed.sources.get(index))
        {
            lock(&source.state).in_flight = false;
        }
    }

    /// Gets one source and publishes a new snapshot when it has new data.
    /// Waits for the source. The result is also in the status.
    pub fn poll(
        &self,
        feed_id: &str,
        index: usize,
        router: &Arc<PreparedTransitRouter>,
        interval: Duration,
        clock: &dyn Fn() -> i64,
    ) -> Result<()> {
        let feed = self
            .feed(feed_id)
            .with_context(|| format!("feed '{feed_id}' has no realtime source"))?;
        let source = feed
            .sources
            .get(index)
            .with_context(|| format!("feed '{feed_id}' has no realtime source {index}"))?;
        let known = lock(&source.state).known.clone();
        let started = Instant::now();
        let response = source.source.fetch(&known).and_then(|response| {
            Ok(match response {
                SourceResponse::NotModified => None,
                SourceResponse::Data { bytes, conditional } => {
                    let message = FeedMessage::decode(&bytes)
                        .context("the answer is not a GTFS Realtime message")?;
                    Some((message, bytes.len(), conditional))
                }
            })
        });
        let fetch_ms = started.elapsed().as_millis() as u64;
        let now_unix_s = clock();
        let (failed, changed) = {
            let mut state = lock(&source.state);
            let state = &mut *state;
            state.in_flight = false;
            state.last_attempt_unix_s = Some(now_unix_s);
            state.status.fetch_ms = Some(fetch_ms);
            let result = response.map(|response| {
                state.last_success_unix_s = Some(now_unix_s);
                state.status.consecutive_failures = 0;
                state.status.last_error = None;
                let changed = response.is_some();
                if let Some((message, byte_count, conditional)) = response {
                    let data = Arc::make_mut(state.data.get_or_insert_default());
                    data.apply(message, now_unix_s);
                    state.known = conditional;
                    state.status.byte_count = byte_count;
                    state.status.entity_count = data.entity_count();
                }
                changed
            });
            let failed = result.as_ref().err().map(|error| format!("{error:#}"));
            let asked = result
                .as_ref()
                .err()
                .and_then(|error| error.downcast_ref::<TryLater>())
                .map(|error| error.wait);
            if let Some(error) = &failed {
                state.status.consecutive_failures += 1;
                state.status.last_error = Some(error.clone());
            }
            let wait = next_wait(
                interval,
                state.status.consecutive_failures,
                asked,
                random_share(&(feed_id, index)),
            );
            state.next_unix_s = now_unix_s + wait.as_secs_f64().ceil() as i64;
            (failed, result.unwrap_or(false))
        };
        if changed {
            let mut published = feed.published.write().unwrap_or_else(|e| e.into_inner());
            published.version += 1;
            drop(published);
            self.publish(router, now_unix_s);
        }
        match failed {
            Some(error) => Err(anyhow::anyhow!("{}: {error}", source.source.label())),
            None => Ok(()),
        }
    }

    /// Matches the data of a feed to its timetable again, as after the
    /// timetable was replaced. Does nothing for a feed without data.
    pub fn publish(&self, router: &Arc<PreparedTransitRouter>, now_unix_s: i64) {
        let Some(feed) = self.feed(&router.bundle().feed_id) else {
            return;
        };
        let _build = lock(&feed.build);
        let Some(live) = self.build(&feed, router, None, now_unix_s) else {
            return;
        };
        let mut published = feed.published.write().unwrap_or_else(|e| e.into_inner());
        published.live = Some(live);
        let version = published.version;
        published.edited.retain(|known| known.version == version);
    }

    fn build(
        &self,
        feed: &Feed,
        router: &Arc<PreparedTransitRouter>,
        edits: Option<&Arc<FeedOverlay>>,
        now_unix_s: i64,
    ) -> Option<LiveFeed> {
        let data = feed
            .sources
            .iter()
            .filter_map(|source| lock(&source.state).data.clone())
            .collect::<Vec<_>>();
        if data.is_empty() {
            return None;
        }
        let sources = data.iter().map(Arc::as_ref).collect::<Vec<_>>();
        let snapshot = self
            .matcher(feed, router)
            .and_then(|matcher| matcher.snapshot(edits, &sources, now_unix_s, self.max_age_s));
        Some(match snapshot {
            Ok(snapshot) => LiveFeed::Snapshot(Arc::new(snapshot)),
            Err(error) => LiveFeed::Missing(format!("{error:#}")),
        })
    }

    fn matcher(
        &self,
        feed: &Feed,
        router: &Arc<PreparedTransitRouter>,
    ) -> Result<Arc<RealtimeMatcher>> {
        let known = {
            let published = feed.published.read().unwrap_or_else(|e| e.into_inner());
            published.matcher.clone()
        };
        if let Some(known) = known.filter(|known| Arc::ptr_eq(known.lookup().router(), router)) {
            return Ok(known);
        }
        let matcher = Arc::new(RealtimeMatcher::new(Arc::clone(router))?);
        let mut published = feed.published.write().unwrap_or_else(|e| e.into_inner());
        published.matcher = Some(Arc::clone(&matcher));
        Ok(matcher)
    }

    /// The live data for a request on the timetable of `router`, or on an
    /// edit of it. The first request after new data on an edited timetable
    /// matches the data to it; every other one takes what is there.
    pub fn live_feed(
        &self,
        router: &Arc<PreparedTransitRouter>,
        edits: Option<&Arc<FeedOverlay>>,
        now_unix_s: i64,
    ) -> LiveFeed {
        let Some(feed) = self.feed(&router.bundle().feed_id) else {
            return LiveFeed::Missing("the feed has no realtime source".to_owned());
        };
        let version = {
            let published = feed.published.read().unwrap_or_else(|e| e.into_inner());
            let Some(live) = &published.live else {
                let error = feed
                    .sources
                    .iter()
                    .find_map(|source| lock(&source.state).status.last_error.clone());
                return LiveFeed::Missing(match error {
                    Some(error) => format!("the realtime source gave no data yet: {error}"),
                    None => "the realtime source was not read yet".to_owned(),
                });
            };
            let Some(edits) = edits else {
                return live.clone();
            };
            let version = published.version;
            let known = published
                .edited
                .iter()
                .find(|known| known.version == version && Arc::ptr_eq(&known.edits, edits));
            if let Some(known) = known {
                return known.live.clone();
            }
            version
        };
        let Some(live) = self.build(&feed, router, edits, now_unix_s) else {
            return LiveFeed::Missing("the realtime source was not read yet".to_owned());
        };
        if let Some(edits) = edits {
            let mut published = feed.published.write().unwrap_or_else(|e| e.into_inner());
            published.edited.push(EditedSnapshot {
                edits: Arc::clone(edits),
                version,
                live: live.clone(),
            });
            if published.edited.len() > EDITED_SNAPSHOTS {
                published.edited.remove(0);
            }
        }
        live
    }

    /// The state of every feed with sources.
    pub fn status(&self, now_unix_s: i64) -> Vec<LiveFeedStatus> {
        let feeds = self.feeds.read().unwrap_or_else(|e| e.into_inner());
        feeds
            .iter()
            .map(|(feed_id, feed)| self.feed_status(feed_id, feed, now_unix_s))
            .collect()
    }

    fn feed_status(&self, feed_id: &str, feed: &Feed, now_unix_s: i64) -> LiveFeedStatus {
        let (snapshot, reason) = {
            let published = feed.published.read().unwrap_or_else(|e| e.into_inner());
            match &published.live {
                Some(LiveFeed::Snapshot(snapshot)) => (Some(Arc::clone(snapshot)), None),
                Some(LiveFeed::Missing(reason)) => (None, Some(reason.clone())),
                None => (None, Some("no data yet".to_owned())),
            }
        };
        let age_s = |time: i64| (now_unix_s - time).max(0);
        let snapshot_age_s = snapshot.as_ref().map(|live| age_s(live.data_time_unix_s()));
        let old = snapshot_age_s.is_some_and(|age_s| age_s > self.max_age_s);
        let reports = snapshot
            .as_deref()
            .map_or(&[][..], RealtimeSnapshot::source_reports);
        // The snapshot has only the sources that gave data.
        let mut reports = reports.iter();
        let time = |unix_s: i64| utc(unix_s).ok();
        let sources = feed.sources.iter().map(|source| {
            let state = lock(&source.state);
            let data_time = state.data.as_ref().map(|data| data.data_time_unix_s());
            let report = data_time.and_then(|_| reports.next().cloned()).flatten();
            SourceStatus {
                last_attempt: state.last_attempt_unix_s.and_then(time),
                last_success: state.last_success_unix_s.and_then(time),
                data_time: data_time.and_then(time),
                age_s: data_time.map(age_s),
                next_attempt: state
                    .last_attempt_unix_s
                    .and_then(|_| time(state.next_unix_s)),
                match_rate: report.as_ref().and_then(MatchReport::match_rate),
                report,
                ..state.status.clone()
            }
        });
        LiveFeedStatus {
            feed_id: feed_id.to_owned(),
            sources: sources.collect(),
            usable: snapshot.is_some() && !old,
            reason: reason
                .or_else(|| old.then(|| format!("the data is older than {} s", self.max_age_s))),
            data_time: snapshot
                .as_ref()
                .and_then(|live| time(live.data_time_unix_s())),
            age_s: snapshot_age_s,
            changed_run_count: snapshot
                .as_ref()
                .map_or(0, |live| live.overlay().runs().len()),
        }
    }
}

/// The wait before the next request: the interval, doubled with each failure
/// in a row, and up to a fifth longer or shorter so that servers do not get
/// the requests of all clients at once. It is never under the interval, nor
/// under the wait that the server asked for, up to a day.
fn next_wait(interval: Duration, failures: u32, asked: Option<Duration>, random: f64) -> Duration {
    let interval = interval.max(MIN_POLL_INTERVAL);
    if failures == 0 {
        return interval.mul_f64(1.0 + 0.1 * random);
    }
    let longest = MAX_BACK_OFF.max(interval);
    let wait = interval.saturating_mul(1 << failures.min(10)).min(longest);
    let asked = asked.unwrap_or_default().min(MAX_ASKED_WAIT);
    wait.mul_f64(0.8 + 0.4 * random)
        .max(interval)
        .max(asked.mul_f64(1.0 + 0.1 * random))
}

/// A number in 0..1 that differs between calls.
fn random_share(salt: &impl Hash) -> f64 {
    let bits = RandomState::new().hash_one(salt);
    (bits >> 11) as f64 / (1_u64 << 53) as f64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_wait_grows_with_failures_and_has_a_limit() {
        let interval = Duration::from_secs(60);
        assert_eq!(next_wait(interval, 0, None, 0.0), interval);
        assert_eq!(
            next_wait(Duration::from_secs(1), 0, None, 0.0),
            MIN_POLL_INTERVAL
        );
        assert_eq!(next_wait(interval, 1, None, 0.5), Duration::from_secs(120));
        assert_eq!(next_wait(interval, 3, None, 0.0), Duration::from_secs(384));
        assert!(next_wait(interval, 40, None, 1.0) <= MAX_BACK_OFF.mul_f64(1.2));
        // What the server asks for counts when it is longer.
        let asked = |seconds| next_wait(interval, 1, Some(Duration::from_secs(seconds)), 0.0);
        assert_eq!(asked(5), Duration::from_secs(96));
        assert_eq!(asked(7200), Duration::from_secs(7200));
        assert_eq!(asked(u64::MAX), MAX_ASKED_WAIT);
        assert!((0.0..1.0).contains(&random_share(&"feed")));
    }
}
