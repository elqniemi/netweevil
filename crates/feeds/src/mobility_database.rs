//! Reads the table of the Mobility Database (metadata CC0-1.0).

use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result};

use crate::model::{
    AuthPart, AuthPlace, CatalogDiagnostic, FeedAuth, FeedKind, FeedLicense, RealtimeEntity,
};

#[derive(Debug, Clone, Default)]
pub(crate) struct MobilityRecord {
    pub(crate) kind: FeedKind,
    pub(crate) url: Option<String>,
    pub(crate) entities: Vec<RealtimeEntity>,
    pub(crate) auth: Option<FeedAuth>,
    pub(crate) license: FeedLicense,
    pub(crate) provider: Option<String>,
    pub(crate) bbox: Option<[f64; 4]>,
    /// The status when it is not `active`.
    pub(crate) status: Option<String>,
}

#[derive(Debug, Default)]
pub(crate) struct MobilityDatabase {
    pub(crate) records: BTreeMap<String, MobilityRecord>,
    /// Extents by address, for feeds that another catalogue gives.
    extents: HashMap<String, [f64; 4]>,
}

/// Two addresses that differ in the scheme are the same file.
fn address_key(url: &str) -> &str {
    url.split_once("://").map_or(url, |(_, rest)| rest)
}

impl MobilityDatabase {
    pub(crate) fn extent_of(&self, url: &str) -> Option<[f64; 4]> {
        self.extents.get(address_key(url)).copied()
    }
}

pub(crate) fn parse_mobility_database(
    csv: &str,
    diagnostics: &mut Vec<CatalogDiagnostic>,
) -> Result<MobilityDatabase> {
    let mut reader = csv::ReaderBuilder::new()
        .flexible(true)
        .from_reader(csv.trim_start_matches('\u{feff}').as_bytes());
    let headers = reader
        .headers()
        .context("reading the header of the Mobility Database table")?
        .clone();
    let column = |name: &str| headers.iter().position(|header| header.trim() == name);
    let required = |name: &str| {
        column(name).with_context(|| format!("the Mobility Database table has no column `{name}`"))
    };
    let (id, url) = (required("id")?, required("urls.direct_download")?);
    let kind = required("data_type")?;
    let entity = column("entity_type");
    let provider = column("provider");
    let status = column("status");
    let license = column("urls.license");
    let auth_type = column("urls.authentication_type");
    let auth_info = column("urls.authentication_info");
    let auth_name = column("urls.api_key_parameter_name");
    let bounds = [
        "location.bounding_box.minimum_longitude",
        "location.bounding_box.minimum_latitude",
        "location.bounding_box.maximum_longitude",
        "location.bounding_box.maximum_latitude",
    ]
    .map(column);

    let mut database = MobilityDatabase::default();
    for (index, row) in reader.records().enumerate() {
        let line = format!("feeds_v2.csv#{}", index + 2);
        let row = match row {
            Ok(row) => row,
            Err(error) => {
                diagnostics.push(CatalogDiagnostic {
                    at: line,
                    message: format!("row cannot be read: {error}"),
                });
                continue;
            }
        };
        let field = |column: Option<usize>| {
            column
                .and_then(|column| row.get(column))
                .map(str::trim)
                .filter(|text| !text.is_empty())
        };
        let Some(record_id) = field(Some(id)) else {
            continue;
        };
        let auth = match field(auth_type) {
            Some("1") => field(auth_name).map(|name| (AuthPlace::Query, name.to_string())),
            Some("2") => Some((
                AuthPlace::Header,
                field(auth_name).unwrap_or("Authorization").to_string(),
            )),
            _ => None,
        }
        .map(|(place, name)| FeedAuth {
            parts: vec![AuthPart { place, name }],
            info_url: field(auth_info)
                .filter(|info| info.starts_with("http"))
                .map(str::to_string),
        });
        let bbox = extent(bounds.map(|column| field(column).and_then(|text| text.parse().ok())));
        let record = MobilityRecord {
            kind: field(Some(kind))
                .and_then(FeedKind::parse)
                .unwrap_or(FeedKind::Unknown),
            url: field(Some(url)).map(str::to_string),
            entities: field(entity)
                .into_iter()
                .flat_map(|list| list.split('|'))
                .filter_map(|code| match code.trim() {
                    "tu" => Some(RealtimeEntity::TripUpdates),
                    "sa" => Some(RealtimeEntity::Alerts),
                    "vp" => Some(RealtimeEntity::VehiclePositions),
                    _ => None,
                })
                .collect(),
            auth,
            license: FeedLicense {
                url: field(license).map(str::to_string),
                ..FeedLicense::default()
            },
            provider: field(provider).map(str::to_string),
            bbox,
            status: field(status)
                .filter(|status| *status != "active")
                .map(str::to_string),
        };
        if let (Some(url), Some(bbox), FeedKind::Gtfs) = (&record.url, bbox, record.kind) {
            database
                .extents
                .entry(address_key(url).to_string())
                .or_insert(bbox);
        }
        database.records.insert(record_id.to_string(), record);
    }
    Ok(database)
}

/// `[west, south, east, north]` when the numbers are an area on the globe.
fn extent(values: [Option<f64>; 4]) -> Option<[f64; 4]> {
    let [Some(west), Some(south), Some(east), Some(north)] = values else {
        return None;
    };
    let on_globe = (-180.0..=180.0).contains(&west)
        && (-180.0..=180.0).contains(&east)
        && (-90.0..=90.0).contains(&south)
        && (-90.0..=90.0).contains(&north);
    // About 10 m; enough to find a feed, and shorter in the snapshot.
    let round = |value: f64| (value * 1e4).round() / 1e4;
    (on_globe && west <= east && south <= north && (west, south) != (east, north))
        .then(|| [west, south, east, north].map(round))
}
