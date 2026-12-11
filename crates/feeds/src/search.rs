//! Finds feeds by id, by region and by filter.

use anyhow::{Result, bail, ensure};

use crate::model::{Catalog, CatalogFeed, FeedKind, RealtimeSource};

/// What a user names with `catalog:<text>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CatalogReference {
    /// `catalog:fi/hsl`
    Feed(String),
    /// `catalog:fi`: all usable timetables of a region.
    Region(String),
}

impl CatalogReference {
    /// `None` when the text does not start with `catalog:`.
    pub fn parse(text: &str) -> Option<Self> {
        let name = text.trim().strip_prefix("catalog:")?.trim();
        Some(Self::parse_name(name))
    }

    /// The same without the prefix: `fi/hsl` or `fi`.
    pub fn parse_name(name: &str) -> Self {
        let name = name.trim().trim_matches('/');
        if name.contains('/') {
            Self::Feed(name.to_string())
        } else {
            Self::Region(name.to_ascii_lowercase())
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct FeedFilter {
    /// Part of the id, the publisher, an operator or the region.
    pub text: Option<String>,
    /// ISO 3166-1 code, in any case. The regions of a country count.
    pub country: Option<String>,
    pub region: Option<String>,
    /// `[west, south, east, north]`. Only feeds with a known extent match.
    pub bbox: Option<[f64; 4]>,
    /// Only feeds with live data that NetWeevil can read.
    pub realtime: bool,
    pub kind: Option<FeedKind>,
    /// Only feeds that can be imported.
    pub usable: bool,
}

#[derive(Debug, Default)]
pub struct FeedSelection<'a> {
    pub feeds: Vec<&'a CatalogFeed>,
    /// Feeds that pass all other filters but have no known extent, so that
    /// nobody can say whether they are in the box.
    pub unknown_extent: Vec<&'a CatalogFeed>,
}

impl Catalog {
    /// The feed with this id. The case of the letters does not count when
    /// only one feed matches.
    pub fn feed(&self, id: &str) -> Option<&CatalogFeed> {
        let id = id.trim();
        self.feeds.iter().find(|feed| feed.id == id).or_else(|| {
            let wanted = id.to_lowercase();
            let mut matches = self
                .feeds
                .iter()
                .filter(|feed| feed.id.to_lowercase() == wanted);
            matches.next().filter(|_| matches.next().is_none())
        })
    }

    /// Like [`Self::feed`], with an error that names similar feeds.
    pub fn require_feed(&self, id: &str) -> Result<&CatalogFeed> {
        if let Some(feed) = self.feed(id) {
            return Ok(feed);
        }
        let similar = self.similar(id, 5);
        if similar.is_empty() {
            bail!("the feed catalogue has no feed '{id}'");
        }
        bail!(
            "the feed catalogue has no feed '{id}'; similar ones: {}",
            similar.join(", ")
        )
    }

    /// The usable timetables of a region file, in the order of the file.
    /// With `mirror`, feeds count that only the mirror can give.
    pub fn region_feeds(&self, region: &str, mirror: bool) -> Result<Vec<&CatalogFeed>> {
        let region = region.trim().to_ascii_lowercase();
        ensure!(
            self.regions.iter().any(|known| known.code == region),
            "the feed catalogue has no region '{region}'; regions are country codes such as `fi`, or parts such as `us-ca`"
        );
        Ok(self
            .feeds
            .iter()
            .filter(|feed| {
                feed.region == region && (feed.is_usable() || mirror && feed.is_mirrored())
            })
            .collect())
    }

    /// The GTFS-RT sources of a timetable, the skipped ones included; see
    /// [`RealtimeSource::is_usable`]. A request for one comes from
    /// [`crate::Credentials::request_for`] with the id of the feed.
    pub fn realtime_sources(&self, feed_id: &str) -> &[RealtimeSource] {
        self.feed(feed_id).map_or(&[], |feed| &feed.realtime)
    }

    pub fn search(&self, filter: &FeedFilter) -> FeedSelection<'_> {
        let text = filter
            .text
            .as_deref()
            .map(|text| text.trim().to_lowercase())
            .filter(|text| !text.is_empty());
        let mut selection = FeedSelection::default();
        for feed in &self.feeds {
            if filter.kind.is_some_and(|kind| feed.kind != kind)
                || filter.usable && !feed.is_usable()
                || filter.realtime && !feed.realtime.iter().any(RealtimeSource::is_usable)
                || filter
                    .region
                    .as_deref()
                    .is_some_and(|region| !feed.region.eq_ignore_ascii_case(region.trim()))
                || filter.country.as_deref().is_some_and(|country| {
                    feed.country
                        .as_deref()
                        .is_none_or(|code| !code.eq_ignore_ascii_case(country.trim()))
                })
                || text
                    .as_deref()
                    .is_some_and(|text| !self.matches_text(feed, text))
            {
                continue;
            }
            match (filter.bbox, feed.bbox) {
                (None, _) => selection.feeds.push(feed),
                (Some(wanted), Some(known)) if overlaps(wanted, known) => {
                    selection.feeds.push(feed);
                }
                (Some(_), Some(_)) => {}
                (Some(_), None) => selection.unknown_extent.push(feed),
            }
        }
        selection
    }

    fn matches_text(&self, feed: &CatalogFeed, text: &str) -> bool {
        let has = |value: &str| value.to_lowercase().contains(text);
        has(&feed.id)
            || feed.provider.as_deref().is_some_and(has)
            || feed
                .license
                .publisher
                .as_ref()
                .is_some_and(|publisher| has(&publisher.name))
            || feed.operators.iter().any(|name| has(name))
            || self
                .regions
                .iter()
                .find(|region| region.code == feed.region)
                .and_then(|region| region.name.as_deref())
                .is_some_and(has)
    }

    fn similar(&self, id: &str, limit: usize) -> Vec<&str> {
        let wanted = id.to_lowercase();
        let (region, name) = wanted.split_once('/').unwrap_or(("", &wanted));
        let mut scored = self
            .feeds
            .iter()
            .filter(|feed| feed.kind == FeedKind::Gtfs)
            .filter_map(|feed| {
                let candidate = feed.name.to_lowercase();
                let distance = edit_distance(&candidate, name);
                let contains = !name.is_empty() && candidate.contains(name);
                (contains || distance <= name.chars().count().div_ceil(3)).then_some((
                    feed.region != region,
                    !contains,
                    distance,
                    feed.id.as_str(),
                ))
            })
            .collect::<Vec<_>>();
        scored.sort_unstable();
        scored
            .into_iter()
            .take(limit)
            .map(|(_, _, _, id)| id)
            .collect()
    }
}

impl CatalogFeed {
    /// A timetable that the feed list uses and the mirror has a copy of.
    pub fn is_mirrored(&self) -> bool {
        self.kind == FeedKind::Gtfs && self.skip.is_none() && self.mirror_file.is_some()
    }
}

fn overlaps(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] <= b[2] && b[0] <= a[2] && a[1] <= b[3] && b[1] <= a[3]
}

fn edit_distance(a: &str, b: &str) -> usize {
    let b = b.chars().collect::<Vec<_>>();
    let mut row = (0..=b.len()).collect::<Vec<_>>();
    for (i, ca) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (above + 1)
                .min(row[j] + 1)
                .min(diagonal + usize::from(ca != *cb));
            diagonal = above;
        }
    }
    row[b.len()]
}
