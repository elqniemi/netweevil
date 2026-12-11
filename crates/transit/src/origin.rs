//! Where the file of an imported feed came from.

use serde::{Deserialize, Serialize};

fn is_false(value: &bool) -> bool {
    !*value
}

/// Who answered the download.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransitFeedDownloadSource {
    /// The address of the publisher.
    #[default]
    Publisher,
    /// The copy of the Transitous project, which is already filtered.
    TransitousMirror,
}

impl TransitFeedDownloadSource {
    pub fn title(self) -> &'static str {
        match self {
            Self::Publisher => "publisher",
            Self::TransitousMirror => "Transitous mirror",
        }
    }
}

/// Who to credit for results from a feed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitFeedCredit {
    pub catalog_id: String,
    /// `unknown` when the catalogue does not have it.
    pub license: String,
    /// The text to show with results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
}

/// The credit of one feed of several.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransitNamedCredit {
    /// Id in the workspace.
    pub feed_id: String,
    #[serde(flatten)]
    pub credit: TransitFeedCredit,
}

impl crate::TransitFeedManifest {
    /// Who to credit; only for a feed of the feed catalogue.
    pub fn named_credit(&self) -> Option<TransitNamedCredit> {
        Some(TransitNamedCredit {
            feed_id: self.feed_id.clone(),
            credit: self.origin.as_ref()?.credit(),
        })
    }
}

impl std::fmt::Display for TransitFeedCredit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "{}", self.catalog_id)?;
        if let Some(attribution) = &self.attribution {
            write!(formatter, ", {attribution}")?;
        }
        write!(formatter, " (licence: {})", self.license)
    }
}

impl TransitFeedOrigin {
    pub fn credit(&self) -> TransitFeedCredit {
        TransitFeedCredit {
            catalog_id: self.catalog_id.clone(),
            license: self.license.clone(),
            attribution: self.attribution.clone(),
        }
    }
}

/// The catalogue entry, the download, the licence and the import options of
/// a feed that came from the feed catalogue. It has no key: `url` is the
/// address without one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct TransitFeedOrigin {
    /// `<region>/<name>` in the catalogue.
    pub catalog_id: String,
    pub catalog_revision: String,
    pub url: String,
    #[serde(default)]
    pub source: TransitFeedDownloadSource,
    /// RFC 3339.
    pub downloaded_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_modified: Option<String>,
    /// Of the GTFS zip that was imported.
    pub sha256: String,
    pub size_bytes: u64,
    /// `unknown` when the catalogue does not have it.
    pub license: String,
    /// The text to show with results.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    /// Import options of the feed list that were applied.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub applied_options: Vec<String>,
    /// Import options of the feed list that were not applied, and why.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub other_options: Vec<String>,
    /// The region and filters of the import, as the `clip` object of the API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub clip: Option<serde_json::Value>,
    /// The user asked to continue the calendar after its last date.
    #[serde(default, skip_serializing_if = "is_false")]
    pub extend_calendar: bool,
    /// The import took every date of the calendar, and not a window that the
    /// user gave.
    #[serde(default, skip_serializing_if = "is_false")]
    pub whole_calendar: bool,
    /// What the user chose for the details that live data needs; absent when
    /// the catalogue decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realtime_details: Option<bool>,
}

#[cfg(test)]
mod tests {
    /// A manifest from before the feed catalogue loads, and is written with
    /// the same fields.
    #[test]
    fn a_manifest_without_an_origin_stays_as_it_was() {
        let old = serde_json::json!({
            "feed_id": "nl", "label": "nl", "source_path": "nl.zip",
            "imported_at": "2026-05-01T10:00:00Z", "service_start_date": "2026-05-11",
            "service_days": 7, "agency_timezone": "Europe/Amsterdam",
            "time_origin_unix_s": 1_778_450_400, "stop_count": 2, "route_count": 1,
            "trip_count": 3, "connection_count": 4, "bundle_path": "nl.bin",
            "bound_stop_count": 0,
        });
        let manifest: crate::TransitFeedManifest = serde_json::from_value(old.clone()).unwrap();
        assert!(manifest.origin.is_none());
        assert_eq!(serde_json::to_value(&manifest).unwrap(), old);
    }
}
