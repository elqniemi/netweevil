//! Joins the four sources to one catalogue.
//!
//! # Ids
//!
//! The id of a feed is `<region>/<name>`. Names are not unique: a region file
//! uses the same name for a timetable and its live data, and sometimes for
//! two timetables. The rule for equal names is:
//!
//! 1. GTFS-RT sources get no id. They belong to the timetable of the same
//!    name in the same file.
//! 2. The other entries of one name are ordered: timetables that the list
//!    uses, then timetables that it skips, then other kinds; entries of one
//!    group stay in the order of the file.
//! 3. The first entry gets the plain id, and all live data of the name. The
//!    next ones get `<region>/<name>~2`, `~3` and so on.
//!
//! A source of `type` `url` without a `spec` is live data, because the format
//! keeps that type for sources that are polled.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};

use crate::atlas::{AtlasRecord, parse_atlas};
use crate::mirror::{MirrorList, parse_mirror_list};
use crate::mobility_database::{MobilityDatabase, parse_mobility_database};
use crate::model::{
    AuthPart, AuthPlace, CATALOG_SCHEMA_VERSION, Catalog, CatalogDiagnostic, CatalogFeed,
    CatalogHeader, CatalogRevision, CatalogSource, Endpoint, FeedAuth, FeedKind, FeedLicense,
    FeedOptions, Provenance, RealtimeEntity, RealtimeSource, Region,
};
use crate::transitous::{RawSource, is_encrypted, parse_region_file};

/// The contents of the four sources.
#[derive(Debug, Clone, Default)]
pub struct SourceFiles {
    /// `fi.json` and its text: `feeds/*.json` of the Transitous repository.
    pub regions: BTreeMap<String, String>,
    /// `feeds/*.dmfr.json` of the Transitland Atlas.
    pub atlas: BTreeMap<String, String>,
    /// `feeds_v2.csv` of the Mobility Database.
    pub mobility_database: String,
    /// `license.json` of the Transitous mirror.
    pub licenses: String,
    pub revision: CatalogRevision,
}

struct Sources {
    atlas: BTreeMap<String, AtlasRecord>,
    mobility: MobilityDatabase,
    mirror: MirrorList,
}

/// An entry of a region file after its record is looked up.
struct Resolved {
    feed: CatalogFeed,
    realtime: Vec<RealtimeSource>,
}

/// Builds the catalogue. The result depends only on the input, so the same
/// revisions give the same bytes.
pub fn build_catalog(files: &SourceFiles) -> Result<Catalog> {
    ensure!(
        !files.regions.is_empty(),
        "the feed list has no region file"
    );
    let mut diagnostics = Vec::new();
    let sources = Sources {
        atlas: parse_atlas(&files.atlas, &mut diagnostics),
        mobility: parse_mobility_database(&files.mobility_database, &mut diagnostics)?,
        mirror: parse_mirror_list(&files.licenses, &mut diagnostics),
    };
    let mut catalog = Catalog {
        schema_version: CATALOG_SCHEMA_VERSION,
        revision: files.revision.clone(),
        ..Catalog::default()
    };
    for (file, text) in &files.regions {
        let code = file.strip_suffix(".json").unwrap_or(file).to_string();
        let region = Region {
            country: country_of(&code),
            name: sources.mirror.region_names.get(&code).cloned(),
            code,
        };
        let entries = parse_region_file(&region.code, text, &mut diagnostics)
            .into_iter()
            .map(|raw| resolve(&region, raw, &sources, &mut diagnostics))
            .collect::<Vec<_>>();
        catalog
            .feeds
            .extend(link(&region, entries, &sources, &mut diagnostics));
        catalog.regions.push(region);
    }
    ensure!(
        !catalog.feeds.is_empty(),
        "no region file of the feed list has a usable entry"
    );
    for feed in &mut catalog.feeds {
        remove_published_keys(&mut feed.endpoint);
        for source in &mut feed.realtime {
            remove_published_keys(&mut source.endpoint);
        }
    }
    catalog.diagnostics = diagnostics;
    Ok(catalog)
}

/// The country of a region file: `fi`, and `us` of `us-ca`.
fn country_of(code: &str) -> Option<String> {
    let country = code.split('-').next().unwrap_or(code);
    (country.len() == 2 && country != "eu").then(|| country.to_ascii_uppercase())
}

fn resolve(
    region: &Region,
    raw: RawSource,
    sources: &Sources,
    diagnostics: &mut Vec<CatalogDiagnostic>,
) -> Resolved {
    let at = format!("{}/{}", region.code, raw.name);
    let mut report = |message: String| {
        diagnostics.push(CatalogDiagnostic {
            at: at.clone(),
            message,
        });
    };
    let mut record = Record::default();
    let mut unusable = None;
    let mut provenance = Provenance::default();
    match raw.source_type.as_str() {
        "http" | "url" => {}
        "ftp" => unusable = Some("FTP downloads are not supported".to_string()),
        "transitland-atlas" => {
            provenance.source = CatalogSource::TransitlandAtlas;
            provenance.record = raw.atlas_id.clone();
            match raw
                .atlas_id
                .as_deref()
                .map(|id| (id, sources.atlas.get(id)))
            {
                Some((_, Some(found))) => record = Record::of_atlas(found),
                Some((id, None)) => {
                    let message = format!("the Transitland Atlas has no record `{id}`");
                    report(message.clone());
                    unusable = Some(message);
                }
                None => {
                    let message = "the entry has no `transitland-atlas-id`".to_string();
                    report(message.clone());
                    unusable = Some(message);
                }
            }
        }
        "mobility-database" => {
            provenance.source = CatalogSource::MobilityDatabase;
            provenance.record = raw.mdb_id.clone();
            let records = &sources.mobility.records;
            match raw.mdb_id.as_deref().map(|id| (id, records.get(id))) {
                Some((id, Some(found))) => {
                    record = Record::of_mobility(found);
                    if let Some(status) = &found.status
                        && !raw.skip
                    {
                        report(format!(
                            "the Mobility Database marks the record `{id}` as {status}"
                        ));
                    }
                }
                Some((id, None)) => {
                    let message = format!("the Mobility Database has no record `{id}`");
                    report(message.clone());
                    unusable = Some(message);
                }
                None => {
                    let message = "the entry has no `mdb-id`".to_string();
                    report(message.clone());
                    unusable = Some(message);
                }
            }
        }
        other => {
            let message = format!("unknown source type `{other}`");
            report(message.clone());
            unusable = Some(message);
        }
    }

    let kind = match raw.spec.as_deref() {
        Some(spec) => FeedKind::parse(spec).unwrap_or_else(|| {
            report(format!("unknown spec `{spec}`"));
            FeedKind::Unknown
        }),
        None if raw.source_type == "url" => {
            report("type `url` without a `spec`; read as live data (gtfs-rt)".to_string());
            FeedKind::GtfsRt
        }
        None => record.kind,
    };
    // GTFS-Flex has no mark of its own in the list; its entries have it in
    // the name.
    let kind = if kind == FeedKind::Gtfs && is_flex_name(&raw.name) {
        FeedKind::GtfsFlex
    } else {
        kind
    };

    let mut options = import_options(&raw, kind);
    let overridden = raw.url_override.is_some();
    provenance.url_override = overridden;
    let address = raw
        .url_override
        .clone()
        .or_else(|| raw.url.clone())
        .or_else(|| record.url.clone());
    let mut endpoint = endpoint_for(&raw, address, &mut options);
    if !raw.source_type.is_empty() && !overridden {
        add_record_auth(&raw, record.auth.take(), &mut endpoint);
    } else if raw.has_api_key && endpoint.auth.is_none() {
        endpoint.auth = Some(personal_address(None));
    }
    if let Some(method) = raw.method.as_deref().filter(|method| *method != "GET") {
        unusable.get_or_insert_with(|| format!("the server needs a {method} request"));
    }
    if let Some(function) = &raw.function {
        let page = endpoint
            .url
            .take()
            .map(|url| format!("; the publisher's address is {url}"))
            .unwrap_or_default();
        unusable.get_or_insert_with(|| {
            format!(
                "the download address comes from the script `{function}` of the feed list, \
                 which NetWeevil does not run{page}"
            )
        });
    }

    let skip = raw.skip.then(|| {
        raw.skip_reason
            .clone()
            .unwrap_or_else(|| "no reason given".to_string())
    });
    let mirror_file = format!("{}_{}.gtfs.zip", region.code, raw.name);
    let mirror = sources.mirror.by_file.get(&mirror_file);
    let license = join_licenses(
        raw.license.clone(),
        mirror.map(|entry| &entry.license),
        &record.license,
    );

    if kind == FeedKind::GtfsRt {
        let realtime = realtime_sources(&record, &endpoint, &raw.license, &skip, &provenance);
        let feed = CatalogFeed {
            region: region.code.clone(),
            name: raw.name,
            kind,
            country: region.country.clone(),
            endpoint,
            license: raw.license,
            skip,
            unusable,
            provenance,
            ..CatalogFeed::default()
        };
        return Resolved { feed, realtime };
    }

    let is_timetable = matches!(kind, FeedKind::Gtfs | FeedKind::GtfsFlex);
    if endpoint.url.is_none() && endpoint.auth.is_none() && unusable.is_none() {
        let message = "the catalogue has no download address".to_string();
        report(message.clone());
        unusable = Some(message);
    }
    let bbox = record.bbox.or_else(|| {
        let url = endpoint.url.as_deref()?;
        is_timetable
            .then(|| sources.mobility.extent_of(url))
            .flatten()
    });
    let provider = record
        .provider
        .clone()
        .or_else(|| mirror.and_then(|entry| entry.human_name.clone()))
        .map(|name| shorten(&name, 120));
    let mut operators = mirror.map_or_else(Vec::new, |entry| entry.operators.clone());
    if operators.is_empty() {
        operators.clone_from(&record.operators);
    }
    operators.retain(|name| Some(name) != provider.as_ref());
    Resolved {
        feed: CatalogFeed {
            id: String::new(),
            region: region.code.clone(),
            name: raw.name,
            kind,
            country: region.country.clone(),
            provider,
            operators: operators
                .iter()
                .take(MAX_OPERATORS)
                .map(|name| shorten(name, 60))
                .collect(),
            endpoint,
            realtime: Vec::new(),
            license,
            options: if is_timetable {
                options
            } else {
                FeedOptions::default()
            },
            skip,
            unusable,
            bbox,
            mirror_file: None,
            provenance,
        },
        realtime: Vec::new(),
    }
}

/// Names of operators kept for the search. Some national feeds have
/// hundreds.
const MAX_OPERATORS: usize = 40;

fn shorten(text: &str, limit: usize) -> String {
    if text.chars().count() <= limit {
        return text.to_string();
    }
    let mut short = text.chars().take(limit).collect::<String>();
    short.push('…');
    short
}

fn is_flex_name(name: &str) -> bool {
    name.split(|c: char| !c.is_alphanumeric())
        .any(|part| part.eq_ignore_ascii_case("flex"))
}

/// What a referenced record gives, for both catalogues.
#[derive(Default)]
struct Record {
    kind: FeedKind,
    url: Option<String>,
    realtime: Vec<(Vec<RealtimeEntity>, String)>,
    auth: Option<FeedAuth>,
    license: FeedLicense,
    provider: Option<String>,
    operators: Vec<String>,
    bbox: Option<[f64; 4]>,
}

impl Record {
    fn of_atlas(record: &AtlasRecord) -> Self {
        // One address can hold more than one kind of live data.
        let mut realtime = Vec::<(Vec<RealtimeEntity>, String)>::new();
        for (entity, url) in &record.realtime {
            match realtime.iter_mut().find(|(_, known)| known == url) {
                Some((entities, _)) => entities.push(*entity),
                None => realtime.push((vec![*entity], url.clone())),
            }
        }
        Self {
            kind: record.kind,
            url: record.url.clone(),
            realtime,
            auth: record.auth.clone(),
            license: record.license.clone(),
            provider: (record.operators.len() == 1).then(|| record.operators[0].clone()),
            operators: record.operators.clone(),
            bbox: None,
        }
    }

    fn of_mobility(record: &crate::mobility_database::MobilityRecord) -> Self {
        Self {
            kind: record.kind,
            url: record.url.clone(),
            realtime: record
                .url
                .iter()
                .map(|url| (record.entities.clone(), url.clone()))
                .collect(),
            auth: record.auth.clone(),
            license: record.license.clone(),
            provider: record.provider.clone(),
            operators: Vec::new(),
            bbox: record.bbox,
        }
    }
}

fn personal_address(info_url: Option<String>) -> FeedAuth {
    FeedAuth {
        parts: vec![AuthPart {
            place: AuthPlace::Url,
            name: "url".to_string(),
        }],
        info_url,
    }
}

/// The address and headers of an entry. Encrypted values become parts that
/// the user supplies; the encrypted text itself is dropped here, so nothing
/// after this point can send it.
fn endpoint_for(raw: &RawSource, address: Option<String>, options: &mut FeedOptions) -> Endpoint {
    let mut endpoint = Endpoint {
        min_interval_days: raw.min_interval_days.filter(|days| *days > 0),
        ..Endpoint::default()
    };
    let mut parts = Vec::new();
    for (name, value) in &raw.headers {
        if is_encrypted(value) {
            parts.push(AuthPart {
                place: AuthPlace::Header,
                name: name.clone(),
            });
        } else if name.eq_ignore_ascii_case("authorization")
            && value.to_ascii_lowercase().starts_with("basic ")
        {
            // The login of a person, even when the list shows it.
            parts.push(AuthPart {
                place: AuthPlace::Basic,
                name: "user:password".to_string(),
            });
        } else if name.eq_ignore_ascii_case("user-agent") {
            options.not_applied.push(
                "headers: the list sends another User-Agent; NetWeevil sends its own name"
                    .to_string(),
            );
        } else {
            // Some servers ask clients for their name.
            let value = if value.to_ascii_lowercase().contains("transitous") {
                "netweevil".to_string()
            } else {
                value.clone()
            };
            endpoint.headers.push(CatalogHeader {
                name: name.clone(),
                value,
            });
        }
    }
    match address {
        Some(address) if is_encrypted(&address) => {
            parts = personal_address(None).parts;
        }
        Some(address) if address.starts_with('#') => {}
        Some(address) => match address.split_once('#') {
            Some((url, inner)) if !inner.is_empty() => {
                endpoint.url = Some(url.to_string());
                endpoint.inner_file = Some(inner.to_string());
            }
            _ => endpoint.url = Some(address),
        },
        None => {}
    }
    if !parts.is_empty() {
        endpoint.auth = Some(FeedAuth {
            parts,
            info_url: None,
        });
    }
    endpoint
}

/// Some entries show the key that a maintainer of a catalogue got for their
/// own use. It is not ours to copy or to send, so it becomes a part that the
/// user supplies.
fn remove_published_keys(endpoint: &mut Endpoint) {
    let mut parts = Vec::new();
    endpoint.headers.retain(|header| {
        let is_key = is_key_header(&header.name);
        if is_key {
            parts.push(AuthPart {
                place: AuthPlace::Header,
                name: header.name.clone(),
            });
        }
        !is_key
    });
    if let Some(url) = &mut endpoint.url
        && let Some((path, query)) = url.clone().split_once('?')
    {
        let mut kept = Vec::new();
        for pair in query.split('&') {
            let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
            if is_key_parameter(name, value) {
                parts.push(AuthPart {
                    place: AuthPlace::Query,
                    name: name.to_string(),
                });
            } else {
                kept.push(pair);
            }
        }
        *url = match kept.is_empty() {
            true => path.to_string(),
            false => format!("{path}?{}", kept.join("&")),
        };
    }
    if parts.is_empty() {
        return;
    }
    let auth = endpoint.auth.get_or_insert_default();
    for part in parts {
        if !auth
            .parts
            .iter()
            .any(|known| known.name.eq_ignore_ascii_case(&part.name))
        {
            auth.parts.push(part);
        }
    }
}

fn is_key_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase().replace(['-', '_'], "");
    name == "authorization"
        || name == "cookie"
        || ["apikey", "token", "secret", "subscriptionkey"]
            .iter()
            .any(|word| name.contains(word))
}

fn is_key_parameter(name: &str, value: &str) -> bool {
    match name.to_ascii_lowercase().replace(['-', '_'], "").as_str() {
        "apikey" | "appkey" | "appid" | "accesstoken" | "subscriptionkey" | "password" => true,
        // A short value is a word of the interface, such as `key=web`.
        "key" | "token" => value.len() >= 16,
        _ => false,
    }
}

/// Adds what the referenced record says about keys. The feed list has been
/// tried against the server, so its own headers win.
fn add_record_auth(raw: &RawSource, auth: Option<FeedAuth>, endpoint: &mut Endpoint) {
    match (auth, &mut endpoint.auth) {
        (Some(auth), Some(known)) => known.info_url = auth.info_url,
        (Some(auth), None) => {
            let given = auth.parts.iter().all(|part| {
                part.place == AuthPlace::Header
                    && endpoint
                        .headers
                        .iter()
                        .any(|header| header.name.eq_ignore_ascii_case(&part.name))
            });
            if !given {
                endpoint.auth = Some(auth);
            }
        }
        (None, None) if raw.has_api_key => endpoint.auth = Some(personal_address(None)),
        (None, _) => {}
    }
}

fn import_options(raw: &RawSource, kind: FeedKind) -> FeedOptions {
    let mut options = FeedOptions {
        drop_agency_names: raw.drop_agency_names.clone(),
        keep_agency_names: raw.keep_agency_names.clone(),
        drop_shapes: raw.drop_shapes,
        extend_calendar: raw.extend_calendar,
        not_applied: Vec::new(),
    };
    if kind == FeedKind::GtfsRt {
        return options;
    }
    let mut note = |text: String| options.not_applied.push(text);
    if let Some(script) = &raw.script {
        note(format!(
            "script `{script}`: changes names or modes for display; NetWeevil does not run scripts"
        ));
    }
    if raw.fix {
        note(
            "fix: the list repairs or drops invalid rows; NetWeevil imports the feed as it is"
                .to_string(),
        );
    }
    if raw.fix_csv_quotes {
        note("fix-csv-quotes: the list repairs wrong quotes; NetWeevil does not".to_string());
    }
    if raw.drop_too_fast_trips {
        note("drop-too-fast-trips: the list drops trips with impossible speeds; NetWeevil keeps them".to_string());
    }
    if raw.display_name_options {
        note("display-name-options: changes the names of lines for display only".to_string());
    }
    if let Some(timezone) = &raw.default_timezone {
        note(format!(
            "default-timezone: the list uses {timezone} when the feed has none; NetWeevil needs the time zone in agency.txt"
        ));
    }
    if raw.ignore_tls_errors {
        note(
            "ignore-tls-errors: NetWeevil always checks the certificate of the server".to_string(),
        );
    }
    if raw.extend_calendar {
        note("extend-calendar: the list continues the calendar after its last date; NetWeevil does this only when you ask for it".to_string());
    }
    options
}

/// The licence of the list, else of the mirror, else of the referenced
/// record. Identifier and address stay together, so that two sources are
/// never mixed into one licence.
fn join_licenses(
    list: FeedLicense,
    mirror: Option<&FeedLicense>,
    record: &FeedLicense,
) -> FeedLicense {
    let empty = FeedLicense::default();
    let mirror = mirror.unwrap_or(&empty);
    let terms = [&list, mirror, record]
        .into_iter()
        .find(|license| license.spdx.is_some() || license.url.is_some())
        .unwrap_or(&empty);
    FeedLicense {
        spdx: terms.spdx.clone(),
        url: terms.url.clone(),
        publisher: list.publisher.clone().or_else(|| mirror.publisher.clone()),
        attribution_text: list
            .attribution_text
            .clone()
            .or_else(|| mirror.attribution_text.clone())
            .or_else(|| record.attribution_text.clone()),
        attributions: mirror.attributions.clone(),
    }
}

fn realtime_sources(
    record: &Record,
    endpoint: &Endpoint,
    license: &FeedLicense,
    skip: &Option<String>,
    provenance: &Provenance,
) -> Vec<RealtimeSource> {
    let source = |url: Option<String>, entities: Vec<RealtimeEntity>| RealtimeSource {
        endpoint: Endpoint {
            url,
            ..endpoint.clone()
        },
        entities,
        license: license.clone(),
        skip: skip.clone(),
        provenance: provenance.clone(),
    };
    let from_record =
        provenance.record.is_some() && !provenance.url_override && !record.realtime.is_empty();
    if from_record {
        record
            .realtime
            .iter()
            .map(|(entities, url)| source(Some(url.clone()), entities.clone()))
            .collect()
    } else {
        vec![source(endpoint.url.clone(), Vec::new())]
    }
}

/// Gives the ids and joins the live data to the timetables of one region.
fn link(
    region: &Region,
    entries: Vec<Resolved>,
    sources: &Sources,
    diagnostics: &mut Vec<CatalogDiagnostic>,
) -> Vec<CatalogFeed> {
    let is_timetable = |kind| matches!(kind, FeedKind::Gtfs | FeedKind::GtfsFlex);
    let rank = |feed: &CatalogFeed| match (is_timetable(feed.kind), feed.skip.is_some()) {
        (true, false) => 0,
        (true, true) => 1,
        _ => 2,
    };
    let mut feeds = Vec::<CatalogFeed>::new();
    let mut realtime = Vec::<Resolved>::new();
    let mut by_name = BTreeMap::<String, Vec<usize>>::new();
    for entry in entries {
        if entry.feed.kind == FeedKind::GtfsRt {
            realtime.push(entry);
        } else {
            by_name
                .entry(entry.feed.name.clone())
                .or_default()
                .push(feeds.len());
            feeds.push(entry.feed);
        }
    }
    for (name, members) in &mut by_name {
        members.sort_by_key(|index| (rank(&feeds[*index]), *index));
        for (position, index) in members.iter().enumerate() {
            let id = match position {
                0 => format!("{}/{name}", region.code),
                _ => format!("{}/{name}~{}", region.code, position + 1),
            };
            feeds[*index].id = id;
        }
        // The mirror has one file for a name.
        let file = format!("{}_{name}.gtfs.zip", region.code);
        let first = &mut feeds[members[0]];
        if is_timetable(first.kind) && sources.mirror.by_file.contains_key(&file) {
            first.mirror_file = Some(file);
        }
        let used = members
            .iter()
            .filter(|index| rank(&feeds[**index]) == 0)
            .count();
        if used > 1 {
            diagnostics.push(CatalogDiagnostic {
                at: format!("{}/{name}", region.code),
                message: format!(
                    "{used} timetables have this name; live data goes to the first one"
                ),
            });
        }
    }
    for entry in realtime {
        let target = by_name
            .get(&entry.feed.name)
            .map(|members| members[0])
            .filter(|index| is_timetable(feeds[*index].kind));
        match target {
            Some(index) => feeds[index].realtime.extend(entry.realtime),
            None => {
                let id = format!("{}/{}", region.code, entry.feed.name);
                if entry.feed.skip.is_none() {
                    diagnostics.push(CatalogDiagnostic {
                        at: id.clone(),
                        message: "live data without a timetable of the same name".to_string(),
                    });
                }
                let same = feeds
                    .iter()
                    .filter(|feed| feed.name == entry.feed.name)
                    .count();
                feeds.push(CatalogFeed {
                    id: match same {
                        0 => id,
                        _ => format!("{id}~{}", same + 1),
                    },
                    ..entry.feed
                });
            }
        }
    }
    feeds
}
