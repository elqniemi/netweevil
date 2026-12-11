//! The types of the catalogue.

use serde::{Deserialize, Serialize};

/// Version of the JSON form of [`Catalog`]. A file with another version is
/// not read.
pub const CATALOG_SCHEMA_VERSION: u32 = 1;

fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Catalog {
    pub schema_version: u32,
    pub revision: CatalogRevision,
    /// The region files of the feed list, by code.
    pub regions: Vec<Region>,
    /// By region and then in the order of the region file.
    pub feeds: Vec<CatalogFeed>,
    /// What the parser could not use. An entry here never removes another
    /// entry from the catalogue.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub diagnostics: Vec<CatalogDiagnostic>,
}

/// The state of the four sources that a catalogue was built from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogRevision {
    /// Commit of the Transitous repository.
    pub transitous: String,
    /// Commit of the Transitland Atlas repository.
    pub transitland_atlas: String,
    /// Date or content hash of the Mobility Database table.
    pub mobility_database: String,
    /// Date or content hash of the licence list of the mirror.
    pub licenses: String,
    /// Date of the Transitous commit, `YYYY-MM-DD`. The newer of two
    /// catalogues is the one with the later date.
    pub date: String,
}

impl std::fmt::Display for CatalogRevision {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let short = |text: &str| text.chars().take(10).collect::<String>();
        write!(
            formatter,
            "transitous@{} atlas@{} mdb@{} licenses@{}",
            short(&self.transitous),
            short(&self.transitland_atlas),
            short(&self.mobility_database),
            short(&self.licenses)
        )
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Region {
    /// Name of the region file: `fi`, `us-ca`, `eu`.
    pub code: String,
    /// ISO 3166-1 code. `None` for an area of several countries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogDiagnostic {
    /// File and entry, such as `fi.json/hsl`.
    pub at: String,
    pub message: String,
}

#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(rename_all = "kebab-case")]
pub enum FeedKind {
    /// A timetable that NetWeevil can import.
    #[default]
    Gtfs,
    GtfsFlex,
    GtfsRt,
    Gbfs,
    Siri,
    SiriJson,
    Netex,
    /// A `spec` that this version does not know.
    Unknown,
}

impl FeedKind {
    pub const ALL: [FeedKind; 8] = [
        Self::Gtfs,
        Self::GtfsFlex,
        Self::GtfsRt,
        Self::Gbfs,
        Self::Siri,
        Self::SiriJson,
        Self::Netex,
        Self::Unknown,
    ];

    pub fn is_default(&self) -> bool {
        *self == Self::Gtfs
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Gtfs => "gtfs",
            Self::GtfsFlex => "gtfs-flex",
            Self::GtfsRt => "gtfs-rt",
            Self::Gbfs => "gbfs",
            Self::Siri => "siri",
            Self::SiriJson => "siri-json",
            Self::Netex => "netex",
            Self::Unknown => "unknown",
        }
    }

    /// The name in the sources: `gtfs-rt` and `gtfs_rt` are the same.
    pub fn parse(raw: &str) -> Option<Self> {
        let name = raw.trim().to_ascii_lowercase().replace('_', "-");
        Self::ALL
            .into_iter()
            .find(|kind| *kind != Self::Unknown && kind.as_str() == name)
    }
}

impl std::fmt::Display for FeedKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct CatalogFeed {
    /// `<region>/<name>`, unique in the catalogue. See the resolver for the
    /// rule for equal names.
    pub id: String,
    pub region: String,
    /// `name` of the region file. Not unique.
    pub name: String,
    #[serde(default, skip_serializing_if = "FeedKind::is_default")]
    pub kind: FeedKind,
    /// ISO 3166-1 code of the region.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// Who runs or publishes the service, as the sources name it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub operators: Vec<String>,
    #[serde(flatten)]
    pub endpoint: Endpoint,
    /// Live data for this feed. Only on static feeds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub realtime: Vec<RealtimeSource>,
    #[serde(default, skip_serializing_if = "FeedLicense::is_empty")]
    pub license: FeedLicense,
    #[serde(default, skip_serializing_if = "FeedOptions::is_empty")]
    pub options: FeedOptions,
    /// Why the feed list does not use the feed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip: Option<String>,
    /// Why NetWeevil cannot download the feed from its publisher.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unusable: Option<String>,
    /// `[west, south, east, north]`, from the Mobility Database.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bbox: Option<[f64; 4]>,
    /// File name of the copy on the Transitous mirror.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror_file: Option<String>,
    pub provenance: Provenance,
}

/// An address and what a request to it needs.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Endpoint {
    /// Without a key. `None` when the address itself is not public.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// File inside the downloaded archive that is the feed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inner_file: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<CatalogHeader>,
    /// What the user must supply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<FeedAuth>,
    /// Do not ask the server more often than this.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_interval_days: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogHeader {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedAuth {
    /// One value for each part.
    pub parts: Vec<AuthPart>,
    /// The page to get a key from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub info_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthPart {
    pub place: AuthPlace,
    /// Header or query parameter; `user:password` for a login and `url` for
    /// an address.
    pub name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthPlace {
    Header,
    Query,
    /// HTTP Basic login. The value is `user:password`.
    Basic,
    /// The whole address is personal.
    Url,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RealtimeSource {
    #[serde(flatten)]
    pub endpoint: Endpoint,
    /// What the source contains; empty when the catalogue does not say.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub entities: Vec<RealtimeEntity>,
    /// Licence of the live data, when the catalogue has one for it.
    #[serde(default, skip_serializing_if = "FeedLicense::is_empty")]
    pub license: FeedLicense,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip: Option<String>,
    pub provenance: Provenance,
}

impl RealtimeSource {
    /// False for a source that the feed list leaves out, and for one that
    /// only has vehicle positions.
    pub fn is_usable(&self) -> bool {
        self.skip.is_none() && !self.has_only_vehicle_positions()
    }

    /// Most entries do not say what they contain. Then the address tells,
    /// when its path names vehicle positions and nothing else: to ask for
    /// them would be a useless load for the publisher.
    fn has_only_vehicle_positions(&self) -> bool {
        if !self.entities.is_empty() {
            let mut entities = self.entities.iter();
            return entities.all(|entity| *entity == RealtimeEntity::VehiclePositions);
        }
        let url = self.endpoint.url.as_deref().unwrap_or_default();
        let path = url.split('?').next().unwrap_or_default();
        let path = path
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect::<String>()
            .to_ascii_lowercase();
        path.contains("vehicleposition")
            && !["trip", "update", "alert"]
                .iter()
                .any(|word| path.contains(word))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RealtimeEntity {
    TripUpdates,
    Alerts,
    VehiclePositions,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedLicense {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spdx: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub publisher: Option<Attribution>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attribution_text: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attributions: Vec<Attribution>,
}

impl FeedLicense {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// The licence in one line, or `unknown`. Nothing is derived from the
    /// address of a licence page.
    pub fn summary(&self) -> String {
        match (&self.spdx, &self.url) {
            (Some(spdx), Some(url)) => format!("{spdx} ({url})"),
            (Some(spdx), None) => spdx.clone(),
            (None, Some(url)) => format!("see {url}"),
            (None, None) => "unknown".to_string(),
        }
    }

    /// Who to credit, in one line.
    pub fn attribution(&self) -> Option<String> {
        if let Some(text) = &self.attribution_text {
            return Some(text.clone());
        }
        let names = self
            .publisher
            .iter()
            .chain(&self.attributions)
            .map(Attribution::to_string)
            .collect::<Vec<_>>();
        (!names.is_empty()).then(|| names.join("; "))
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attribution {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl std::fmt::Display for Attribution {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.url {
            Some(url) => write!(formatter, "{} ({url})", self.name),
            None => formatter.write_str(&self.name),
        }
    }
}

/// Import options of the feed list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedOptions {
    /// Agencies that another feed of the list covers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub drop_agency_names: Vec<String>,
    /// When not empty, only these agencies.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keep_agency_names: Vec<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub drop_shapes: bool,
    /// The list continues the calendar after its last date. NetWeevil does
    /// that only when the user asks, because it makes up service dates.
    #[serde(default, skip_serializing_if = "is_false")]
    pub extend_calendar: bool,
    /// One sentence for each option that NetWeevil does not apply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_applied: Vec<String>,
}

impl FeedOptions {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CatalogSource {
    /// The address is in the Transitous feed list itself.
    #[default]
    Transitous,
    TransitlandAtlas,
    MobilityDatabase,
}

impl CatalogSource {
    pub fn title(self) -> &'static str {
        match self {
            Self::Transitous => "Transitous feed list",
            Self::TransitlandAtlas => "Transitland Atlas",
            Self::MobilityDatabase => "Mobility Database",
        }
    }
}

/// Where an address comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provenance {
    pub source: CatalogSource,
    /// Id of the record in the Atlas or the Mobility Database.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub record: Option<String>,
    /// The feed list replaces the address of the record.
    #[serde(default, skip_serializing_if = "is_false")]
    pub url_override: bool,
}

impl CatalogFeed {
    /// True for a timetable that the feed list uses and that has a download
    /// that NetWeevil can do. The user may still need a key.
    pub fn is_usable(&self) -> bool {
        self.kind == FeedKind::Gtfs && self.skip.is_none() && self.unusable.is_none()
    }

    /// Why the feed cannot be used for routing, in one sentence.
    pub fn why_not_usable(&self) -> Option<String> {
        match self.kind {
            FeedKind::Gtfs => {}
            kind => return Some(format!("{kind} is not used for routing yet")),
        }
        if let Some(reason) = &self.skip {
            return Some(format!("the feed list leaves it out: {reason}"));
        }
        self.unusable.clone()
    }

    /// The id of the feed in the workspace when the user gives none.
    pub fn local_id(&self) -> String {
        local_feed_id(&self.id)
    }

    /// One line on the key, with the page to get one.
    pub fn key_help(&self) -> Option<String> {
        let auth = self.endpoint.auth.as_ref()?;
        let page = auth
            .info_url
            .as_deref()
            .or(self.license.url.as_deref())
            .or_else(|| {
                let publisher = self.license.publisher.as_ref()?;
                publisher.url.as_deref()
            });
        Some(match page {
            Some(page) => format!("get one at {page}"),
            None => "ask the publisher for one; the catalogue has no page for it".to_string(),
        })
    }
}

/// `fi/hsl` becomes `fi_hsl`. A name with other characters than letters,
/// digits, `_` and `-` also gets a hash, so that two names stay two ids.
pub fn local_feed_id(catalog_id: &str) -> String {
    let (region, name) = catalog_id.split_once('/').unwrap_or(("", catalog_id));
    let clean = |text: &str| {
        text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-'))
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("-")
    };
    let cleaned = clean(name);
    let mut id = format!("{}_{cleaned}", clean(region));
    if cleaned != name {
        // FNV-1a: short, and the same on every machine.
        let hash = catalog_id.bytes().fold(0x811c_9dc5_u32, |hash, byte| {
            (hash ^ u32::from(byte)).wrapping_mul(0x0100_0193)
        });
        let separator = if cleaned.is_empty() { "" } else { "_" };
        id.push_str(&format!("{separator}{hash:08x}"));
    }
    id
}
