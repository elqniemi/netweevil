//! Where live data comes from, and the state of one source.

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use super::proto::{FeedEntity, FeedMessage};

/// One GTFS Realtime URL of a feed.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RealtimeSourceConfig {
    pub url: String,
    /// Sent with each request, as for an API key.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
}

impl std::fmt::Debug for RealtimeSourceConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Header values and query strings can hold keys.
        formatter
            .debug_struct("RealtimeSourceConfig")
            .field("url", &self.label())
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .finish()
    }
}

impl RealtimeSourceConfig {
    pub fn new(url: impl Into<String>) -> Self {
        Self {
            url: url.into(),
            headers: BTreeMap::new(),
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.url.starts_with("http://") || self.url.starts_with("https://"),
            "the realtime source '{}' is not an http or https URL",
            self.label()
        );
        Ok(())
    }

    /// The URL without user names, passwords and its query, for messages.
    pub fn label(&self) -> String {
        let url = self.url.split(['?', '#']).next().unwrap_or_default();
        match url.split_once("://") {
            Some((scheme, rest)) => {
                let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
                let host = host.rsplit('@').next().unwrap_or_default();
                format!("{scheme}://{host}{path}")
            }
            None => url.to_owned(),
        }
    }
}

/// What a server said about a copy, to ask for a newer one only.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Conditional {
    pub etag: Option<String>,
    pub last_modified: Option<String>,
}

#[derive(Debug)]
pub enum SourceResponse {
    NotModified,
    Data {
        bytes: Vec<u8>,
        conditional: Conditional,
    },
}

/// The error of a server that says when to ask again. A source gives it, with
/// or without context, and the poller does not ask before that.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TryLater {
    pub status: u16,
    pub wait: Duration,
}

impl std::fmt::Display for TryLater {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            formatter,
            "the server answers with HTTP {} and asks to wait {} s",
            self.status,
            self.wait.as_secs()
        )
    }
}

impl std::error::Error for TryLater {}

/// Gives the bytes of one source. [`super::HttpSource`] does it over the
/// transport of the host.
pub trait RealtimeSource: Send + Sync {
    /// Gets the data, unless it is still the copy that `known` describes.
    fn fetch(&self, known: &Conditional) -> Result<SourceResponse>;
    /// A name for messages, without secrets.
    fn label(&self) -> String;
}

/// The entities of one source after its latest message.
#[derive(Debug, Clone, Default)]
pub struct SourceData {
    pub(crate) entities: BTreeMap<String, FeedEntity>,
    /// When the producer made the data.
    pub(crate) data_time_unix_s: i64,
}

impl SourceData {
    /// Takes the next message. A full message replaces what was there; a
    /// differential one adds, changes and deletes entities by their id.
    pub fn apply(&mut self, message: FeedMessage, now_unix_s: i64) {
        if !message.differential {
            self.entities.clear();
        }
        for mut entity in message.entities {
            if message.differential {
                if entity.is_deleted {
                    self.entities.remove(&entity.id);
                    continue;
                }
            } else {
                // Ids are unique in the specification, not in all data.
                let mut copy = 1;
                let id = entity.id.clone();
                while self.entities.contains_key(&entity.id) {
                    entity.id = format!("{id}\u{0}{copy}");
                    copy += 1;
                }
            }
            self.entities.insert(entity.id.clone(), entity);
        }
        // A producer whose clock is ahead must not keep old data alive.
        self.data_time_unix_s = message
            .timestamp
            .and_then(|time| i64::try_from(time).ok())
            .map_or(now_unix_s, |time| time.min(now_unix_s));
    }

    pub fn data_time_unix_s(&self) -> i64 {
        self.data_time_unix_s
    }

    pub fn entity_count(&self) -> usize {
        self.entities.len()
    }

    pub(crate) fn has_trip_updates(&self) -> bool {
        self.entities
            .values()
            .any(|entity| entity.trip_update.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(differential: bool, timestamp: u64, ids: &[(&str, bool)]) -> FeedMessage {
        FeedMessage {
            version: "2.0".into(),
            differential,
            timestamp: Some(timestamp),
            entities: ids
                .iter()
                .map(|(id, is_deleted)| FeedEntity {
                    id: (*id).into(),
                    is_deleted: *is_deleted,
                    ..Default::default()
                })
                .collect(),
        }
    }

    #[test]
    fn differential_messages_change_the_set_and_full_ones_replace_it() {
        let mut data = SourceData::default();
        let ids = |data: &SourceData| data.entities.keys().cloned().collect::<Vec<_>>();
        data.apply(message(false, 100, &[("a", false), ("b", false)]), 110);
        data.apply(message(true, 105, &[("a", true), ("c", false)]), 110);
        assert_eq!(ids(&data), ["b", "c"]);
        assert_eq!(data.data_time_unix_s(), 105);
        data.apply(message(false, 900, &[("d", false), ("d", false)]), 120);
        assert_eq!(ids(&data), ["d", "d\u{0}1"]);
        // The time of the producer is in the future.
        assert_eq!(data.data_time_unix_s(), 120);
    }

    #[test]
    fn labels_hide_keys() {
        let source = RealtimeSourceConfig::new("https://me:secret@example.org/tu.pb?key=abc");
        assert_eq!(source.label(), "https://example.org/tu.pb");
        assert!(!format!("{source:?}").contains("secret"));
        assert!(
            RealtimeSourceConfig::new("file:///etc/passwd")
                .validate()
                .is_err()
        );
    }
}
