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
}
