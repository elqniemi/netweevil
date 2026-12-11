//! The licence list of the Transitous mirror, and the address of its files.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::model::{Attribution, CatalogDiagnostic, FeedLicense};

pub const MIRROR_BASE_URL: &str = "https://api.transitous.org/gtfs/";

/// The address of a file of the mirror at `base`, which is
/// [`MIRROR_BASE_URL`].
pub fn mirror_url(base: &str, file: &str) -> String {
    let mut url = base.to_string();
    for byte in file.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'~') {
            url.push(char::from(byte));
        } else {
            url.push_str(&format!("%{byte:02X}"));
        }
    }
    url
}

/// What the list says about one timetable.
#[derive(Debug, Clone, Default)]
pub(crate) struct MirrorEntry {
    pub(crate) human_name: Option<String>,
    pub(crate) operators: Vec<String>,
    pub(crate) license: FeedLicense,
}

#[derive(Debug, Default)]
pub(crate) struct MirrorList {
    pub(crate) by_file: BTreeMap<String, MirrorEntry>,
    /// Name of the region by file prefix.
    pub(crate) region_names: BTreeMap<String, String>,
}

fn text(value: &Value, field: &str) -> Option<String> {
    value
        .get(field)?
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
}

fn credit(value: &Value) -> Option<Attribution> {
    Some(Attribution {
        name: text(value, "name")?,
        // Some feeds have a mail address in this field.
        url: text(value, "url").filter(|url| url.starts_with("http")),
    })
}

/// Contact addresses of the list stay out of the catalogue.
pub(crate) fn parse_mirror_list(
    json: &str,
    diagnostics: &mut Vec<CatalogDiagnostic>,
) -> MirrorList {
    let mut list = MirrorList::default();
    let document: Value = match serde_json::from_str(json) {
        Ok(document) => document,
        Err(error) => {
            diagnostics.push(CatalogDiagnostic {
                at: "license.json".to_string(),
                message: format!("not valid JSON: {error}"),
            });
            return list;
        }
    };
    for entry in document.as_array().into_iter().flatten() {
        // Sources without a file are not timetables.
        let Some(file) = text(entry, "filename") else {
            continue;
        };
        if let (Some((region, _)), Some(name)) = (
            file.split_once('_'),
            text(entry, "subdivision_name").or_else(|| text(entry, "region_name")),
        ) {
            list.region_names.entry(region.to_string()).or_insert(name);
        }
        let mirror = MirrorEntry {
            human_name: text(entry, "human_name"),
            operators: entry
                .get("operators")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
            license: FeedLicense {
                spdx: text(entry, "spdx_license_identifier"),
                url: text(entry, "license_url"),
                publisher: entry.get("publisher").and_then(credit),
                attribution_text: text(entry, "attribution_text"),
                attributions: entry
                    .get("attributions")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(credit)
                    .collect(),
            },
        };
        // The first entry is the file that the mirror has.
        list.by_file.entry(file).or_insert(mirror);
    }
    list
}
