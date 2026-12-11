//! `catalog:fi/hsl` in place of a feed id: finds the feed in the workspace,
//! or downloads and imports it.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use netweevil_feeds::{Catalog, CatalogFeed, CatalogReference};
use netweevil_persist::WorkspacePaths;
use netweevil_transit::{TransitFeedManifest, TransitTimetableLayout};
use time::{Date, Duration};

use crate::FeedStore;
use crate::download::{FetchOptions, describe_failure};
use crate::import::{FeedImport, parse_date, read_feed_manifests, service_window_contains, today};

/// Days of a new window. It starts one day before the requested date,
/// because a trip after midnight belongs to the service day before.
const WINDOW_DAYS: i64 = 8;
/// A window grows with the dates that are asked for up to this length, and
/// then moves.
const LONGEST_WINDOW_DAYS: i64 = 21;
/// Days between the first and the last request of one command.
const LONGEST_REQUEST_DAYS: i64 = 62;

#[derive(Debug, Clone)]
pub struct ResolveOptions {
    /// The day that the feed must have.
    pub date: Date,
    /// The last day, when a command asks for several.
    pub until: Date,
    pub mirror: bool,
    pub progress: bool,
}

impl ResolveOptions {
    /// `date` is the start of a local date and time, or of a date.
    pub fn at(date: &str) -> Result<Self> {
        Self::between(&[date])
    }

    /// For the first and the last day of several dates; today for none.
    pub fn between<T: AsRef<str>>(dates: &[T]) -> Result<Self> {
        let dates = dates
            .iter()
            .map(|date| {
                let date = date.as_ref();
                parse_date(date.get(..10).unwrap_or(date))
            })
            .collect::<Result<Vec<_>>>()?;
        let date = dates.iter().min().copied().unwrap_or_else(today);
        let until = dates.iter().max().copied().unwrap_or(date);
        ensure!(
            (until - date).whole_days() < LONGEST_REQUEST_DAYS,
            "the requests span the days from {date} to {until}; a catalogue feed is imported for at most {LONGEST_REQUEST_DAYS} days, so import it yourself with `netweevil transit fetch --import`"
        );
        Ok(Self {
            date,
            until,
            mirror: false,
            progress: false,
        })
    }

    fn covered_by(&self, manifest: &TransitFeedManifest) -> bool {
        service_window_contains(manifest, self.date)
            && service_window_contains(manifest, self.until)
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedFeed {
    pub catalog_id: String,
    /// Id in the workspace.
    pub feed_id: String,
    /// False when the stored feed had the day already.
    pub imported: bool,
}

fn is_clipped(manifest: &TransitFeedManifest) -> bool {
    let origin = manifest.origin.as_ref();
    origin.is_some_and(|origin| origin.clip.is_some())
}

/// The stored feed for a catalogue id. A whole feed wins over a clipped
/// one, and the default name over one that the user gave.
pub fn find_catalog_feed(
    paths: &WorkspacePaths,
    catalog_id: &str,
) -> Result<Option<TransitFeedManifest>> {
    Ok(read_feed_manifests(paths)?
        .into_iter()
        .filter(|manifest| {
            let origin = manifest.origin.as_ref();
            origin.is_some_and(|origin| origin.catalog_id == catalog_id)
        })
        .min_by_key(preference))
}

/// The stored feeds of a region, one for each catalogue feed, in the order of
/// the catalogue ids. The choice is that of [`find_catalog_feed`].
pub fn stored_region_feeds<'a>(
    manifests: impl IntoIterator<Item = &'a TransitFeedManifest>,
    region: &str,
) -> Vec<&'a TransitFeedManifest> {
    let mut feeds = BTreeMap::<&str, &TransitFeedManifest>::new();
    for manifest in manifests {
        let Some(origin) = &manifest.origin else {
            continue;
        };
        let id = origin.catalog_id.as_str();
        if id.split_once('/').is_none_or(|(known, _)| known != region) {
            continue;
        }
        let known = feeds.entry(id).or_insert(manifest);
        if preference(manifest) < preference(known) {
            *known = manifest;
        }
    }
    feeds.into_values().collect()
}

/// The stored feed with the lowest value stands for its catalogue feed.
fn preference(manifest: &TransitFeedManifest) -> (bool, bool) {
    let origin = manifest.origin.as_ref();
    let other_name = origin.is_some_and(|origin| {
        manifest.feed_id != netweevil_feeds::local_feed_id(&origin.catalog_id)
    });
    (is_clipped(manifest), other_name)
}

impl FeedStore {
    /// The feeds that a reference names, without a download.
    pub fn feeds_of<'a>(
        &self,
        catalog: &'a Catalog,
        reference: &CatalogReference,
        mirror: bool,
    ) -> Result<Vec<&'a CatalogFeed>> {
        match reference {
            CatalogReference::Feed(id) => Ok(vec![catalog.require_feed(id)?]),
            CatalogReference::Region(region) => {
                let feeds = catalog.region_feeds(region, mirror)?;
                if feeds.is_empty() {
                    bail!("the feed catalogue has no usable timetable for region '{region}'");
                }
                Ok(feeds)
            }
        }
    }

    /// The workspace id for a command that reads one feed. A plain feed id
    /// passes through unchanged.
    pub fn resolve_one(
        &self,
        feed: &str,
        options: &ResolveOptions,
        progress: &dyn Fn(&str),
    ) -> Result<String> {
        let Some(reference) = CatalogReference::parse(feed) else {
            return Ok(feed.to_string());
        };
        let loaded = self.catalog()?;
        if let Some(note) = &loaded.note {
            progress(note);
        }
        let feeds = self.feeds_of(&loaded.catalog, &reference, options.mirror)?;
        let [feed] = feeds.as_slice() else {
            let ids = feeds
                .iter()
                .take(12)
                .map(|feed| format!("catalog:{}", feed.id));
            bail!(
                "'{feed}' names {} feeds, and this command reads one feed; use one of {}{}",
                feeds.len(),
                ids.collect::<Vec<_>>().join(", "),
                if feeds.len() > 12 { ", …" } else { "" }
            );
        };
        Ok(self
            .resolve_feed(&loaded.catalog, feed, options, progress)?
            .feed_id)
    }

    /// The workspace ids for a command that takes several feeds. A feed that
    /// fails does not stop the others.
    pub fn resolve_all(
        &self,
        feed: &str,
        options: &ResolveOptions,
        progress: &dyn Fn(&str),
    ) -> Result<Vec<(String, Result<String>)>> {
        let Some(reference) = CatalogReference::parse(feed) else {
            return Ok(vec![(feed.to_string(), Ok(feed.to_string()))]);
        };
        let loaded = self.catalog()?;
        if let Some(note) = &loaded.note {
            progress(note);
        }
        let feeds = self.feeds_of(&loaded.catalog, &reference, options.mirror)?;
        if feeds.len() > 1 {
            progress(&format!("{feed} names {} feeds", feeds.len()));
        }
        Ok(feeds
            .into_iter()
            .map(|feed| {
                let resolved = self.resolve_feed(&loaded.catalog, feed, options, progress);
                (feed.id.clone(), resolved.map(|resolved| resolved.feed_id))
            })
            .collect())
    }

    /// Finds the stored feed when it has the day. Otherwise the feed is
    /// downloaded when that is needed, and imported for a window around the
    /// day.
    pub fn resolve_feed(
        &self,
        catalog: &Catalog,
        feed: &CatalogFeed,
        options: &ResolveOptions,
        progress: &dyn Fn(&str),
    ) -> Result<ResolvedFeed> {
        let stored = find_catalog_feed(&self.paths, &feed.id)?;
        if let Some(manifest) = &stored
            && options.covered_by(manifest)
        {
            return Ok(ResolvedFeed {
                catalog_id: feed.id.clone(),
                feed_id: manifest.feed_id.clone(),
                imported: false,
            });
        }
        let record = if self.is_offline() {
            self.download_record(&feed.id)
                .filter(|record| record.has_file())
                .with_context(|| match &stored {
                    Some(manifest) => format!(
                        "feed '{}' has no service on {} (it has {} days from {}), and its file is not there any more; run the command without --offline",
                        manifest.feed_id, options.date, manifest.service_days, manifest.service_start_date
                    ),
                    None => format!(
                        "catalog:{0} is not in the workspace, and --offline allows no download; run `netweevil transit fetch {0} --import`",
                        feed.id
                    ),
                })?
        } else {
            progress(&format!(
                "{}: {}; licence: {}{}",
                feed.id,
                if stored.is_some() {
                    "the stored feed does not have the day, so the download is checked"
                } else {
                    "first use, so it is downloaded and imported"
                },
                feed.license.summary(),
                match feed.license.attribution() {
                    Some(credit) => format!("; credit: {credit}"),
                    None => String::new(),
                }
            ));
            // A file that the user fetched stays where it is.
            let out_dir = self
                .download_record(&feed.id)
                .and_then(|record| {
                    let parent = std::path::Path::new(&record.path).parent()?;
                    parent.is_dir().then(|| parent.to_path_buf())
                })
                .unwrap_or_else(|| self.files_dir());
            let fetched = self
                .fetch_feed(
                    feed,
                    &catalog.revision,
                    &FetchOptions {
                        out_dir,
                        mirror: options.mirror,
                        force: false,
                        progress: options.progress,
                    },
                )
                .map_err(|error| {
                    let text = describe_failure(feed, &error, options.mirror);
                    error.context(text)
                })?;
            for note in &fetched.notes {
                progress(&format!("{}: {note}", feed.id));
            }
            fetched.record
        };

        let mut import = match &stored {
            Some(manifest) => Self::saved_import(manifest)?,
            None => FeedImport::default(),
        };
        if import.timetable == TransitTimetableLayout::Connections || import.service_start.is_some()
        {
            let (start, days) = window(options.date, options.until, stored.as_ref());
            import.service_start = Some(start.to_string());
            import.service_days = Some(days);
            progress(&format!(
                "{}: importing {days} service days from {start}",
                feed.id
            ));
        }
        let imported = self.import_feed(feed, &record, &import, None)?;
        if !options.covered_by(&imported.manifest) {
            bail!(
                "feed '{}' has no service on {}; its timetable has {} days from {}",
                imported.manifest.feed_id,
                options.date,
                imported.manifest.service_days,
                imported.manifest.service_start_date
            );
        }
        for note in imported.notes.iter().chain(&imported.rebuild) {
            progress(&format!("{}: {note}", feed.id));
        }
        Ok(ResolvedFeed {
            catalog_id: feed.id.clone(),
            feed_id: imported.manifest.feed_id,
            imported: true,
        })
    }
}

/// The window for a day: around it, and together with the stored window when
/// both fit in a short one, so that two dates do not replace each other.
fn window(date: Date, until: Date, stored: Option<&TransitFeedManifest>) -> (Date, u32) {
    let start = date - Duration::days(1);
    let end = (start + Duration::days(WINDOW_DAYS)).max(until + Duration::days(2));
    if let Some(manifest) = stored
        && let Ok(old_start) = parse_date(&manifest.service_start_date)
    {
        let old_end = old_start + Duration::days(i64::from(manifest.service_days));
        let days = (end.max(old_end) - start.min(old_start)).whole_days();
        if days <= LONGEST_WINDOW_DAYS {
            return (start.min(old_start), days as u32);
        }
    }
    (start, (end - start).whole_days() as u32)
}
