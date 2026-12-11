//! Reads the DMFR files of the Transitland Atlas (CC-BY-4.0).

use std::collections::BTreeMap;

use serde_json::Value;

use crate::model::RealtimeEntity;
use crate::model::{AuthPart, AuthPlace, CatalogDiagnostic, FeedAuth, FeedKind, FeedLicense};

#[derive(Debug, Clone, Default)]
pub(crate) struct AtlasRecord {
    pub(crate) kind: FeedKind,
    /// Of a timetable, or of the first file of a GBFS system.
    pub(crate) url: Option<String>,
    pub(crate) realtime: Vec<(RealtimeEntity, String)>,
    pub(crate) auth: Option<FeedAuth>,
    pub(crate) license: FeedLicense,
    pub(crate) operators: Vec<String>,
}

fn text(value: &Value, field: &str) -> Option<String> {
    value
        .get(field)?
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

/// The records of all files by Onestop ID. The first of two equal ids
/// counts.
pub(crate) fn parse_atlas(
    files: &BTreeMap<String, String>,
    diagnostics: &mut Vec<CatalogDiagnostic>,
) -> BTreeMap<String, AtlasRecord> {
    let mut records = BTreeMap::new();
    let mut report = |at: String, message: String| {
        diagnostics.push(CatalogDiagnostic { at, message });
    };
    for (file, content) in files {
        let document: Value = match serde_json::from_str(content) {
            Ok(document) => document,
            Err(error) => {
                report(file.clone(), format!("not valid JSON: {error}"));
                continue;
            }
        };
        let feeds = document.get("feeds").and_then(Value::as_array);
        for (index, feed) in feeds.into_iter().flatten().enumerate() {
            let Some(id) = text(feed, "id") else {
                report(format!("{file}#{index}"), "has no id".to_string());
                continue;
            };
            if records.contains_key(&id) {
                report(
                    id,
                    format!("{file} repeats the record; the first one counts"),
                );
                continue;
            }
            records.insert(id.clone(), record(&id, feed, &document, &mut report));
        }
    }
    records
}

fn record(
    id: &str,
    feed: &Value,
    document: &Value,
    report: &mut impl FnMut(String, String),
) -> AtlasRecord {
    let spec = text(feed, "spec").unwrap_or_else(|| "gtfs".to_string());
    let kind = FeedKind::parse(&spec).unwrap_or_else(|| {
        report(id.to_string(), format!("unknown spec `{spec}`"));
        FeedKind::Unknown
    });
    let urls = feed.get("urls").cloned().unwrap_or_default();
    let realtime = [
        (RealtimeEntity::TripUpdates, "realtime_trip_updates"),
        (RealtimeEntity::Alerts, "realtime_alerts"),
        (
            RealtimeEntity::VehiclePositions,
            "realtime_vehicle_positions",
        ),
    ]
    .into_iter()
    .filter_map(|(entity, field)| Some((entity, text(&urls, field)?)))
    .collect();
    let auth = feed.get("authorization").and_then(|value| {
        let kind = text(value, "type").unwrap_or_default();
        let name = text(value, "param_name");
        let (place, name) = match (kind.as_str(), name) {
            ("header", name) => (
                AuthPlace::Header,
                name.unwrap_or_else(|| "Authorization".to_string()),
            ),
            ("query_param", Some(name)) => (AuthPlace::Query, name),
            ("basic_auth", _) => (AuthPlace::Basic, "user:password".to_string()),
            ("replace_url" | "path_segment", _) => (AuthPlace::Url, "url".to_string()),
            (other, _) => {
                report(id.to_string(), format!("unknown authorization `{other}`"));
                return None;
            }
        };
        Some(FeedAuth {
            parts: vec![AuthPart { place, name }],
            info_url: text(value, "info_url"),
        })
    });
    let license = feed
        .get("license")
        .map_or_else(FeedLicense::default, |value| FeedLicense {
            spdx: text(value, "spdx_identifier"),
            url: text(value, "url"),
            attribution_text: text(value, "attribution_text"),
            ..FeedLicense::default()
        });
    AtlasRecord {
        kind,
        url: text(&urls, "static_current").or_else(|| text(&urls, "gbfs_auto_discovery")),
        realtime,
        auth,
        license,
        operators: operators(id, feed, document),
    }
}

/// The operators inside the feed record, or those of the file that name the
/// feed.
fn operators(id: &str, feed: &Value, document: &Value) -> Vec<String> {
    let nested = feed.get("operators").and_then(Value::as_array);
    let shared = document
        .get("operators")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|operator| {
            operator
                .get("associated_feeds")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .any(|feed| text(feed, "feed_onestop_id").as_deref() == Some(id))
        });
    let mut names = nested
        .into_iter()
        .flatten()
        .chain(shared)
        .filter_map(|operator| text(operator, "name"))
        .collect::<Vec<_>>();
    names.dedup();
    names
}
