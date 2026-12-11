//! Imports a downloaded feed with the options of the feed list, and brings
//! imported feeds up to date.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail, ensure};
use netweevil_core::TopologyBundle;
use netweevil_feeds::{Catalog, CatalogFeed};
use netweevil_fetch::with_suffix;
use netweevil_persist::manifest::now_rfc3339;
use netweevil_persist::{WorkspacePaths, list_json_files, read_json, write_json};
use netweevil_transit::{
    GtfsClipReport, TransitFeedDownloadSource, TransitFeedManifest, TransitFeedOrigin,
    TransitImportOptions, TransitStopBindingTable, TransitTimetableLayout,
    apply_transit_stop_bindings, import_gtfs, import_gtfs_clipped, load_transit_stop_bindings,
    transit_import_summary, write_transit_bundle,
};
use netweevil_transit_patterns::{
    PatternImportOptions, import_gtfs_patterns, remove_other_layout_bundle,
};
use time::{Date, OffsetDateTime};

use crate::FeedStore;
use crate::clip::TransitClipRequest;
use crate::download::{DownloadRecord, FetchOptions, FetchState, describe_failure};
use crate::realtime::has_live_data;

pub const DEFAULT_SERVICE_DAYS: u32 = 7;

/// How to import a feed; the same choices as `transit import`.
#[derive(Debug, Clone, Default)]
pub struct FeedImport {
    /// Id of the feed in the workspace. `None` makes one from the catalogue
    /// id.
    pub name: Option<String>,
    /// `None` is today; with the pattern layout, the start of the calendar.
    pub service_start: Option<String>,
    pub service_days: Option<u32>,
    pub timetable: TransitTimetableLayout,
    pub clip: TransitClipRequest,
    /// Continue the calendar after its last date. Off unless the user asks.
    pub extend_calendar: bool,
    /// Keep the trip and stop details that live data needs. `None` keeps them
    /// when the catalogue has live data for the feed.
    pub realtime_details: Option<bool>,
}

#[derive(Debug)]
pub struct ImportedFeed {
    pub manifest: TransitFeedManifest,
    pub clip: Option<GtfsClipReport>,
    /// What the user should know, the options that were not applied included.
    pub notes: Vec<String>,
    /// What refers to stops of the old feed and must be built again.
    pub rebuild: Vec<String>,
}

#[derive(Debug)]
pub struct UpdatedFeed {
    pub feed_id: String,
    pub catalog_id: String,
    /// `None` when the timetable did not change.
    pub imported: Option<ImportedFeed>,
}

/// Today in UTC.
pub fn today() -> Date {
    OffsetDateTime::now_utc().date()
}

/// All feeds of the workspace, by id.
pub fn read_feed_manifests(paths: &WorkspacePaths) -> Result<Vec<TransitFeedManifest>> {
    let mut manifests = list_json_files(&paths.transit_feeds_dir)?
        .into_iter()
        .map(read_json)
        .collect::<Result<Vec<TransitFeedManifest>>>()?;
    manifests.sort_by(|a, b| a.feed_id.cmp(&b.feed_id));
    Ok(manifests)
}

pub(crate) fn parse_date(text: &str) -> Result<Date> {
    let invalid = || format!("'{text}' is not a date (YYYY-MM-DD)");
    ensure!(text.len() == 10, invalid());
    Date::parse(text, &time::format_description::well_known::Iso8601::DATE).with_context(invalid)
}

/// Whether a feed has the timetable of a day.
pub fn service_window_contains(manifest: &TransitFeedManifest, date: Date) -> bool {
    parse_date(&manifest.service_start_date).is_ok_and(|start| {
        let offset = (date - start).whole_days();
        (0..i64::from(manifest.service_days)).contains(&offset)
    })
}

/// Without this check an empty window would replace a feed that works.
fn has_trips(id: &str, trips: usize, start: &str, days: u32) -> Result<()> {
    ensure!(
        trips > 0,
        "the file of {id} has no trips in the {days} days from {start}; its calendar can have ended or not started, or the region and filter options leave nothing"
    );
    Ok(())
}

fn is_feed_id(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
}

impl FeedStore {
    fn manifest_path(&self, feed_id: &str) -> std::path::PathBuf {
        self.paths.transit_feeds_dir.join(format!("{feed_id}.json"))
    }

    pub fn manifest(&self, feed_id: &str) -> Option<TransitFeedManifest> {
        read_json(self.manifest_path(feed_id)).ok()
    }

    /// Imports the file of a download record. `loaded` is the topology of
    /// `import.clip.dataset`, when the caller has it in memory.
    pub fn import_feed(
        &self,
        feed: &CatalogFeed,
        record: &DownloadRecord,
        import: &FeedImport,
        loaded: Option<&TopologyBundle>,
    ) -> Result<ImportedFeed> {
        let name = import.name.clone().unwrap_or_else(|| feed.local_id());
        ensure!(
            is_feed_id(&name),
            "'{name}' is not a feed id; use letters, digits, `_` and `-`"
        );
        let previous = self.manifest(&name);
        if let Some(previous) = &previous
            && import.name.is_none()
            && previous
                .origin
                .as_ref()
                .is_none_or(|origin| origin.catalog_id != feed.id)
        {
            bail!(
                "the workspace has another feed with the id '{name}'; give this one a name of its own"
            );
        }

        let mut notes = Vec::new();
        let mut applied = Vec::new();
        let mut clip = import.clip.resolve(&self.paths, loaded)?;
        let listed = &feed.options;
        if record.source == TransitFeedDownloadSource::TransitousMirror {
            if !listed.drop_agency_names.is_empty()
                || !listed.keep_agency_names.is_empty()
                || listed.drop_shapes
            {
                notes.push(
                    "the import options of the feed list were not applied: the mirror has applied them to its file"
                        .to_string(),
                );
            }
        } else {
            clip.keep_agency_names = listed.keep_agency_names.clone();
            clip.drop_agency_names = listed.drop_agency_names.clone();
            clip.drop_shapes = listed.drop_shapes;
            if !listed.keep_agency_names.is_empty() {
                applied.push(format!(
                    "keep-agency-names: {}",
                    listed.keep_agency_names.join(", ")
                ));
            }
            if !listed.drop_agency_names.is_empty() {
                applied.push(format!(
                    "drop-agency-names: {}",
                    listed.drop_agency_names.join(", ")
                ));
            }
            if listed.drop_shapes {
                applied.push("drop-shapes".to_string());
            }
        }
        clip.extend_calendar = import.extend_calendar;
        if import.extend_calendar {
            applied.push("extend-calendar".to_string());
        }
        let is_plain = import.clip.is_empty() && applied.is_empty();
        let clip = (!is_plain).then_some(clip);
        notes.extend(
            listed
                .not_applied
                .iter()
                .map(|note| format!("not applied: {note}")),
        );

        let is_patterns = import.timetable == TransitTimetableLayout::Patterns;
        ensure!(
            !(is_patterns && import.realtime_details == Some(true)),
            "the details for live data need the default timetable layout; `patterns` has no live data"
        );
        let service_start = match &import.service_start {
            Some(start) => Some(parse_date(start)?.to_string()),
            None if is_patterns => None,
            None => Some(today().to_string()),
        };
        let bundle_path = self
            .paths
            .transit_bundles_dir
            .join(import.timetable.bundle_file_name(&name));
        let source = Path::new(&record.path);
        let context = || format!("importing {} from {}", feed.id, record.path);
        let bindings = previous
            .as_ref()
            .and_then(|previous| previous.stop_binding_source_path.clone());
        let mut rebuild = Vec::new();

        let (mut manifest, report, diagnostics) = if is_patterns {
            let options = PatternImportOptions {
                name: name.clone(),
                source_label: feed.id.clone(),
                service_start_date: service_start,
                service_days: import.service_days,
                clip,
            };
            let (mut timetable, report) =
                import_gtfs_patterns(source, &bundle_path, &options).with_context(context)?;
            if let Some(path) = &bindings {
                let stops = timetable
                    .stops_bundle()
                    .stops
                    .into_iter()
                    .map(|stop| stop.stop_id)
                    .collect::<HashSet<_>>();
                if let Some(table) = rebind(path, &stops, &mut notes, &mut rebuild) {
                    timetable.apply_stop_bindings(&table)?;
                }
            }
            let summary = timetable.summary();
            let manifest = summary.manifest(&name, &record.path, now_rfc3339()?, &bundle_path);
            has_trips(
                &feed.id,
                summary.trip_count,
                &summary.service_start_date,
                summary.service_days,
            )?;
            timetable.write(&bundle_path)?;
            (manifest, report, summary.diagnostics)
        } else {
            let options = TransitImportOptions {
                name: name.clone(),
                source_label: feed.id.clone(),
                service_start_date: service_start.unwrap_or_default(),
                service_days: import.service_days.unwrap_or(DEFAULT_SERVICE_DAYS),
                realtime_details: import
                    .realtime_details
                    .unwrap_or_else(|| has_live_data(feed)),
            };
            let (mut bundle, report) = match &clip {
                Some(clip) => import_gtfs_clipped(source, options, clip)
                    .map(|(bundle, report)| (bundle, Some(report)))
                    .with_context(context)?,
                None => (import_gtfs(source, options).with_context(context)?, None),
            };
            if let Some(path) = &bindings {
                let stops = bundle
                    .stops
                    .iter()
                    .map(|stop| stop.stop_id.clone())
                    .collect::<HashSet<_>>();
                if let Some(table) = rebind(path, &stops, &mut notes, &mut rebuild) {
                    apply_transit_stop_bindings(&mut bundle, &table)?;
                }
            }
            let summary = transit_import_summary(&bundle);
            has_trips(
                &feed.id,
                summary.trip_count,
                &summary.service_start_date,
                summary.service_days,
            )?;
            // A running API can read the old file until the new one is whole.
            let partial = with_suffix(&bundle_path, ".partial");
            write_transit_bundle(&partial, &bundle)?;
            fs::rename(&partial, &bundle_path)
                .with_context(|| format!("replacing {}", bundle_path.display()))?;
            let manifest = TransitFeedManifest {
                feed_id: name.clone(),
                label: String::new(),
                source_path: record.path.clone(),
                imported_at: now_rfc3339()?,
                service_start_date: summary.service_start_date.clone(),
                service_days: summary.service_days,
                agency_timezone: summary.agency_timezone.clone(),
                time_origin_unix_s: summary.time_origin_unix_s,
                stop_count: summary.stop_count as u64,
                route_count: summary.route_count as u64,
                trip_count: summary.trip_count as u64,
                connection_count: summary.connection_count as u64,
                timetable: TransitTimetableLayout::Connections,
                bundle_path: bundle_path.display().to_string(),
                stop_binding_source_path: None,
                bound_stop_count: bundle
                    .stops
                    .iter()
                    .filter(|stop| stop.binding.is_some())
                    .count() as u64,
                transfer_tables: Vec::new(),
                origin: None,
            };
            (manifest, report, summary.diagnostics)
        };
        notes.extend(diagnostics);
        notes.extend(report.iter().flat_map(|report| report.notes.clone()));

        manifest.label = match &feed.provider {
            Some(provider) => format!("{provider} ({})", feed.id),
            None => feed.id.clone(),
        };
        manifest.stop_binding_source_path = bindings.filter(|_| manifest.bound_stop_count > 0);
        let mut other_options = listed.not_applied.clone();
        if listed.extend_calendar && !import.extend_calendar {
            other_options.push("extend-calendar: only on request".to_string());
        }
        manifest.origin = Some(TransitFeedOrigin {
            catalog_id: feed.id.clone(),
            catalog_revision: record.catalog_revision.clone(),
            url: record.url.clone(),
            source: record.source,
            downloaded_at: record.downloaded_at.clone(),
            etag: record.etag.clone(),
            last_modified: record.last_modified.clone(),
            sha256: record.sha256.clone(),
            size_bytes: record.size_bytes,
            license: feed.license.summary(),
            attribution: feed.license.attribution(),
            applied_options: applied,
            other_options,
            clip: (!import.clip.is_empty())
                .then(|| serde_json::to_value(&import.clip))
                .transpose()?,
            extend_calendar: import.extend_calendar,
            whole_calendar: is_patterns && import.service_start.is_none(),
            realtime_details: import.realtime_details,
        });
        for table in previous
            .iter()
            .flat_map(|previous| &previous.transfer_tables)
        {
            rebuild.push(format!(
                "the transfer table for profile '{}' refers to the old stops and is not used any more; build it again: netweevil transit transfers build --feed {name} --dataset {} --profile <file of '{}'>",
                table.profile_id, table.dataset_id, table.profile_id
            ));
        }
        write_json(self.manifest_path(&name), &manifest)?;
        remove_other_layout_bundle(&manifest);
        Ok(ImportedFeed {
            manifest,
            clip: report,
            notes,
            rebuild,
        })
    }

    /// The import that a manifest came from.
    pub(crate) fn saved_import(manifest: &TransitFeedManifest) -> Result<FeedImport> {
        let origin = manifest.origin.as_ref();
        let clip = origin
            .and_then(|origin| origin.clip.clone())
            .map(serde_json::from_value)
            .transpose()
            .context("the saved import options cannot be read")?
            .unwrap_or_default();
        let whole = origin.is_some_and(|origin| origin.whole_calendar);
        Ok(FeedImport {
            name: Some(manifest.feed_id.clone()),
            service_start: (!whole).then(|| manifest.service_start_date.clone()),
            service_days: (!whole).then_some(manifest.service_days),
            timetable: manifest.timetable,
            clip,
            extend_calendar: origin.is_some_and(|origin| origin.extend_calendar),
            realtime_details: origin.and_then(|origin| origin.realtime_details),
        })
    }

    /// Asks for a newer file of one feed, and imports every feed of the
    /// workspace that came from it and is older than the file. The options
    /// are the saved ones; `service_start` moves the window.
    pub fn update_feed(
        &self,
        catalog: &Catalog,
        catalog_id: &str,
        options: &FetchOptions,
        service_start: Option<&str>,
        progress: &dyn Fn(&str),
    ) -> Result<(FetchState, Vec<UpdatedFeed>)> {
        let feed = catalog.require_feed(catalog_id)?;
        let manifests = read_feed_manifests(&self.paths)?
            .into_iter()
            .filter(|manifest| {
                let origin = manifest.origin.as_ref();
                origin.is_some_and(|origin| origin.catalog_id == feed.id)
            })
            .collect::<Vec<_>>();
        // The file stays where the user had it.
        let options = match self.download_record(&feed.id) {
            Some(record) => FetchOptions {
                out_dir: Path::new(&record.path)
                    .parent()
                    .unwrap_or(&options.out_dir)
                    .to_path_buf(),
                mirror: options.mirror
                    || record.source == TransitFeedDownloadSource::TransitousMirror,
                ..options.clone()
            },
            None => options.clone(),
        };
        let fetched = self
            .fetch_feed(feed, &catalog.revision, &options)
            .map_err(|error| anyhow!(describe_failure(feed, &error, options.mirror)))?;
        for note in &fetched.notes {
            progress(note);
        }
        let mut updated = Vec::new();
        for manifest in manifests {
            let moved = service_start.is_some_and(|start| start != manifest.service_start_date);
            let same = manifest
                .origin
                .as_ref()
                .is_some_and(|origin| origin.sha256 == fetched.record.sha256);
            let imported = if same && !moved {
                None
            } else {
                let mut import = Self::saved_import(&manifest)?;
                if let Some(start) = service_start {
                    import.service_start = Some(start.to_string());
                }
                progress(&format!("importing '{}' again", manifest.feed_id));
                Some(self.import_feed(feed, &fetched.record, &import, None)?)
            };
            updated.push(UpdatedFeed {
                feed_id: manifest.feed_id,
                catalog_id: feed.id.clone(),
                imported,
            });
        }
        Ok((fetched.state, updated))
    }
}

/// The saved stop bindings without those of vanished stops. A vanished stop
/// is reported and never an error: the rest of the table stays useful.
fn rebind(
    path: &str,
    stops: &HashSet<String>,
    notes: &mut Vec<String>,
    rebuild: &mut Vec<String>,
) -> Option<TransitStopBindingTable> {
    let mut table = match load_transit_stop_bindings(Path::new(path)) {
        Ok(table) => table,
        Err(error) => {
            rebuild.push(format!(
                "the stop bindings of {path} were not applied ({error:#}); apply them again with `netweevil transit bindings apply`"
            ));
            return None;
        }
    };
    let (kept, gone): (Vec<_>, Vec<_>) = table
        .bindings
        .drain(..)
        .partition(|binding| stops.contains(&binding.stop_id));
    if !gone.is_empty() {
        let names = gone
            .iter()
            .take(10)
            .map(|binding| binding.stop_id.as_str())
            .collect::<Vec<_>>();
        rebuild.push(format!(
            "{} stop bindings of {path} name stops that the new feed does not have ({}{}); bind the new stops and run `netweevil transit bindings apply`",
            gone.len(),
            names.join(", "),
            if gone.len() > names.len() { ", …" } else { "" }
        ));
    }
    if kept.is_empty() {
        return None;
    }
    notes.push(format!(
        "{} stop bindings of {path} applied again",
        kept.len()
    ));
    table.bindings = kept;
    Some(table)
}
