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
    /// Timetable edits on top of the feeds, the first one lowest.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub edits: Vec<EditUse>,
}

/// One timetable edit of a request: the text `<edit>[@<version>][:<variant>]`,
/// or an object that names a stored edit (`edit_id`) or carries one (`edit`).
/// `netweevil-transit-edits` reads and applies the documents.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "EditUseForm", into = "EditUseForm")]
pub struct EditUse {
    pub source: EditSource,
    pub variant: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditSource {
    Stored {
        edit_id: String,
        /// The latest one when absent.
        version: Option<u32>,
    },
    /// A whole document.
    Inline(Box<serde_json::Value>),
}

#[derive(Serialize, Deserialize)]
#[serde(untagged)]
enum EditUseForm {
    Name(String),
    Fields(EditUseFields),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct EditUseFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    edit_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    edit: Option<Box<serde_json::Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    variant: Option<String>,
}

impl EditUse {
    /// A whole document, with the variant to use.
    pub fn inline(edit: serde_json::Value, variant: Option<String>) -> Self {
        Self {
            source: EditSource::Inline(Box::new(edit)),
            variant,
        }
    }
}

impl std::str::FromStr for EditUse {
    type Err = anyhow::Error;

    /// Reads `<edit>[@<version>][:<variant>]`.
    fn from_str(raw: &str) -> Result<Self> {
        let (name, variant) = match raw.trim().split_once(':') {
            Some((name, variant)) => (name, Some(variant.trim().to_owned())),
            None => (raw.trim(), None),
        };
        let (edit_id, version) = match name.split_once('@') {
            Some((edit_id, version)) => {
                let version = version.trim().parse().ok().filter(|version| *version > 0);
                let version =
                    version.with_context(|| format!("'{raw}' has no version number after '@'"))?;
                (edit_id, Some(version))
            }
            None => (name, None),
        };
        ensure!(
            !edit_id.trim().is_empty() && variant.as_deref() != Some(""),
            "'{raw}' is not `<edit>[@<version>][:<variant>]`"
        );
        Ok(Self {
            source: EditSource::Stored {
                edit_id: edit_id.trim().to_owned(),
                version,
            },
            variant,
        })
    }
}

impl TryFrom<EditUseForm> for EditUse {
    type Error = anyhow::Error;

    fn try_from(form: EditUseForm) -> Result<Self> {
        let fields = match form {
            EditUseForm::Name(name) => return name.parse(),
            EditUseForm::Fields(fields) => fields,
        };
        let source = match (fields.edit_id, fields.edit) {
            (Some(edit_id), None) => EditSource::Stored {
                edit_id,
                version: fields.version,
            },
            (None, Some(edit)) => {
                ensure!(
                    fields.version.is_none(),
                    "`version` goes with `edit_id`, not with `edit`"
                );
                EditSource::Inline(edit)
            }
            _ => bail!("an edit of a request needs `edit_id` or `edit`"),
        };
        Ok(Self {
            source,
            variant: fields.variant,
        })
    }
}

impl From<EditUse> for EditUseForm {
    fn from(edit: EditUse) -> Self {
        let (edit_id, version, document) = match edit.source {
            EditSource::Stored { edit_id, version } => (Some(edit_id), version, None),
            EditSource::Inline(document) => (None, None, Some(document)),
        };
        Self::Fields(EditUseFields {
            edit_id,
            version,
            edit: document,
            variant: edit.variant,
        })
    }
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

    /// One feed without live data and edits: the request needs no joined
    /// network.
    pub fn is_plain(&self, feed_ids: &[String]) -> bool {
        feed_ids.len() == 1 && self.realtime() == TransitRealtimeMode::Off && self.edits.is_empty()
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
        assert!(!selection(r#"{"feed_id": "a", "edits": ["x"]}"#).is_plain(&one));
    }

    #[test]
    fn an_edit_is_named_as_text_or_as_an_object() {
        let edits = |raw: &str| serde_json::from_str::<Vec<EditUse>>(raw);
        let named =
            edits(r#"["line@3:fast", {"edit_id": "line", "version": 3, "variant": "fast"}]"#)
                .unwrap();
        assert_eq!(named[0], named[1]);
        let again = serde_json::to_string(&named).unwrap();
        assert_eq!(edits(&again).unwrap(), named);
        assert!(matches!(
            edits(r#"[{"edit": {"changes": []}}]"#).unwrap()[0].source,
            EditSource::Inline(_)
        ));
        for wrong in [
            r#"["line@x"]"#,
            r#"[":fast"]"#,
            r#"[{"variant": "fast"}]"#,
            r#"[{"edit_id": "a", "edit": {}}]"#,
        ] {
            assert!(edits(wrong).is_err(), "{wrong}");
        }
    }
}
