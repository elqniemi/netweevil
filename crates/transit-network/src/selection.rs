//! The feeds of a request, as its fields name them.

use std::collections::BTreeSet;

use anyhow::{Context, Result, bail, ensure};
use netweevil_transit::TransitRealtimeMode;
use serde::{Deserialize, Serialize};

use crate::DuplicateRuns;

/// `feed_id`, `feed_ids` or `feed_set`, with the options that go with them.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedSelection {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_id: Option<String>,
    /// Several feeds, searched as one network.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feed_ids: Vec<String>,
    /// The name of a saved set of feeds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_set: Option<String>,
    /// Use of live data. Absent: the timetable as it was imported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realtime: Option<TransitRealtimeMode>,
    /// What to do with runs that several feeds have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duplicates: Option<DuplicateRuns>,
}

impl FeedSelection {
    pub fn of_feed(feed_id: impl Into<String>) -> Self {
        Self {
            feed_id: Some(feed_id.into()),
            ..Self::default()
        }
    }

    /// The feeds as they are named, with a feed set looked up by
    /// `feeds_of_set`. A name is the id of a feed, or a reference to the feed
    /// catalogue (`catalog:<region>/<name>`, `catalog:<region>`).
    pub fn names(
        &self,
        feeds_of_set: impl FnOnce(&str) -> Result<Option<Vec<String>>>,
    ) -> Result<Vec<String>> {
        let ids = match (&self.feed_id, self.feed_ids.as_slice(), &self.feed_set) {
            (Some(feed_id), [], None) => vec![feed_id.clone()],
            (None, [_, ..], None) => self.feed_ids.clone(),
            (None, [], Some(set)) => {
                feeds_of_set(set)?.with_context(|| format!("unknown feed set '{set}'"))?
            }
            (None, [], None) => bail!("name a feed with `feed_id`, `feed_ids` or `feed_set`"),
            _ => bail!("give only one of `feed_id`, `feed_ids` and `feed_set`"),
        };
        check_feed_ids(&ids)?;
        Ok(ids)
    }

    /// The ids of the feeds. `expand` gives the feeds of a reference to the
    /// feed catalogue; a feed that two names give counts once.
    pub fn resolve(
        &self,
        feeds_of_set: impl FnOnce(&str) -> Result<Option<Vec<String>>>,
        mut expand: impl FnMut(&str) -> Result<Vec<String>>,
    ) -> Result<Vec<String>> {
        let names = self.names(feeds_of_set)?;
        if !names.iter().any(|name| is_catalog_reference(name)) {
            return Ok(names);
        }
        let mut seen = BTreeSet::new();
        let mut ids = Vec::new();
        for name in names {
            let feeds = match is_catalog_reference(&name) {
                true => expand(&name)?,
                false => vec![name],
            };
            ids.extend(feeds.into_iter().filter(|id| seen.insert(id.clone())));
        }
        ensure!(!ids.is_empty(), "the list of feeds is empty");
        Ok(ids)
    }

    pub fn realtime(&self) -> TransitRealtimeMode {
        self.realtime.unwrap_or_default()
    }

    /// One feed without live data: the request needs no joined network.
    pub fn is_plain(&self, feed_ids: &[String]) -> bool {
        feed_ids.len() == 1 && self.realtime() == TransitRealtimeMode::Off
    }
}

/// Whether a name refers to the feed catalogue and not to a feed id.
pub fn is_catalog_reference(name: &str) -> bool {
    name.trim_start().starts_with("catalog:")
}

pub(crate) fn check_feed_ids(ids: &[String]) -> Result<()> {
    ensure!(!ids.is_empty(), "the list of feeds is empty");
    let mut seen = BTreeSet::new();
    for id in ids {
        ensure!(!id.is_empty(), "a feed id is empty");
        ensure!(seen.insert(id), "the list names feed '{id}' twice");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_names_its_feeds_in_one_way() {
        let selection = |raw: &str| serde_json::from_str::<FeedSelection>(raw).unwrap();
        let sets = |id: &str| Ok((id == "south").then(|| vec!["a".to_owned(), "b".to_owned()]));
        let region = |name: &str| {
            assert_eq!(name, "catalog:xx");
            Ok(vec!["xx_1".to_owned(), "a".to_owned()])
        };
        let ids = |raw: &str| selection(raw).resolve(sets, region);
        assert_eq!(
            ids(r#"{"feed_ids": ["a", "catalog:xx"]}"#).unwrap(),
            ["a", "xx_1"]
        );
        assert_eq!(ids(r#"{"feed_id": "a"}"#).unwrap(), ["a"]);
        assert_eq!(ids(r#"{"feed_ids": ["b", "a"]}"#).unwrap(), ["b", "a"]);
        assert_eq!(ids(r#"{"feed_set": "south"}"#).unwrap(), ["a", "b"]);
        for wrong in [
            "{}",
            r#"{"feed_set": "north"}"#,
            r#"{"feed_id": "a", "feed_ids": ["b"]}"#,
            r#"{"feed_ids": ["a", "a"]}"#,
        ] {
            assert!(ids(wrong).is_err(), "{wrong}");
        }
        let one = ["a".to_owned()];
        assert!(selection(r#"{"feed_id": "a", "realtime": "off"}"#).is_plain(&one));
        assert!(!selection(r#"{"feed_id": "a", "realtime": "auto"}"#).is_plain(&one));
    }
}
