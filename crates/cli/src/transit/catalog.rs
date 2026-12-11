//! `netweevil transit catalog`, and the `catalog:<region>/<name>` references
//! of the commands that read a feed.

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand};
use netweevil_feeds::{
    CATALOG_CREDITS, Catalog, CatalogFeed, CatalogReference, FeedFilter, FeedKind, RealtimeSource,
    env_name,
};
use netweevil_feedstore::{
    FeedStore, LoadedCatalog, ResolveOptions, find_catalog_feed, stored_region_feeds,
};
use netweevil_fetch::format_bytes;
use netweevil_persist::WorkspacePaths;
use netweevil_transit::{TransitFeedManifest, TransitRouteRequest};
use serde_json::json;

use super::{parse_clip_bbox, read_transit_manifests};

#[derive(Subcommand, Debug)]
pub(crate) enum TransitCatalogCommand {
    /// List the feeds of the catalogue. Works without a network.
    List(CatalogListArgs),
    /// Show the address, licence, options and live data of one feed.
    Show(CatalogShowArgs),
    /// Download the current sources of the catalogue and rebuild it.
    ///
    /// The old catalogue stays in use until the new one is complete.
    Update,
}

#[derive(Args, Debug)]
pub(crate) struct CatalogListArgs {
    /// Part of the feed id, the publisher, an operator or the region name.
    filter: Option<String>,
    /// Only feeds of this country (ISO 3166-1 code, such as `FI`).
    #[arg(long, value_name = "CODE")]
    country: Option<String>,
    /// Only feeds whose known extent meets this box: `west,south,east,north`.
    #[arg(long, value_name = "W,S,E,N", value_parser = parse_clip_bbox, allow_hyphen_values = true)]
    bbox: Option<[f64; 4]>,
    /// Only feeds with live data sources.
    #[arg(long)]
    realtime: bool,
    /// Only feeds of this kind: `gtfs`, `gtfs-flex`, `gbfs`, `siri`, `netex`.
    #[arg(long, value_parser = parse_kind)]
    kind: Option<FeedKind>,
    /// Only timetables that can be downloaded and imported.
    #[arg(long)]
    usable: bool,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug)]
pub(crate) struct CatalogShowArgs {
    /// Feed id, such as `fi/hsl`.
    feed: String,
    /// Print JSON.
    #[arg(long)]
    json: bool,
}

fn parse_kind(raw: &str) -> Result<FeedKind, String> {
    FeedKind::parse(raw).ok_or_else(|| format!("'{raw}' is not a feed kind"))
}

pub(crate) fn transit_catalog(
    paths: &WorkspacePaths,
    command: TransitCatalogCommand,
) -> Result<()> {
    match command {
        TransitCatalogCommand::List(args) => list(paths, args),
        TransitCatalogCommand::Show(args) => show(paths, args),
        TransitCatalogCommand::Update => update(paths),
    }
}

/// The catalogue, with a line on stderr when the updated one is damaged.
pub(crate) fn load_catalog(store: &FeedStore) -> Result<LoadedCatalog> {
    let loaded = store.catalog()?;
    if let Some(note) = &loaded.note {
        eprintln!("warning: {note}");
    }
    Ok(loaded)
}

fn list(paths: &WorkspacePaths, args: CatalogListArgs) -> Result<()> {
    let loaded = load_catalog(&FeedStore::offline(paths))?;
    let found = loaded.catalog.search(&FeedFilter {
        text: args.filter,
        country: args.country,
        region: None,
        bbox: args.bbox,
        realtime: args.realtime,
        kind: args.kind,
        usable: args.usable,
    });
    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "revision": loaded.catalog.revision,
                "credits": CATALOG_CREDITS,
                "unknown_extent": found.unknown_extent.len(),
                "feeds": found.feeds.iter().map(|feed| public_feed(feed)).collect::<Result<Vec<_>>>()?,
            }))?
        );
        return Ok(());
    }
    for feed in &found.feeds {
        println!(
            "{}\t{}\t{}\t{}",
            feed.id,
            feed.provider.as_deref().unwrap_or("-"),
            feed.license.summary(),
            marks(feed)
        );
    }
    eprintln!("{} feeds; {}", found.feeds.len(), loaded.catalog.revision);
    if !found.unknown_extent.is_empty() {
        eprintln!(
            "{} more feeds pass the other filters but have no known extent, so they are not in this list",
            found.unknown_extent.len()
        );
    }
    eprintln!("{CATALOG_CREDITS}");
    Ok(())
}

/// Short words on what a feed has and needs.
fn marks(feed: &CatalogFeed) -> String {
    let mut marks = Vec::new();
    if feed.kind != FeedKind::Gtfs {
        marks.push(feed.kind.to_string());
    }
    if feed.realtime.iter().any(RealtimeSource::is_usable) {
        marks.push("realtime".to_string());
    }
    if feed.endpoint.auth.is_some() {
        marks.push("needs key".to_string());
    }
    if !feed.is_usable() && feed.kind == FeedKind::Gtfs {
        marks.push("not usable".to_string());
    }
    marks.join(", ")
}

/// The entry as JSON without header values.
pub(super) fn public_feed(feed: &CatalogFeed) -> Result<serde_json::Value> {
    let mut value = serde_json::to_value(feed).context("serializing the feed")?;
    let hide = |endpoint: &mut serde_json::Value| {
        for header in endpoint["headers"].as_array_mut().into_iter().flatten() {
            *header = header["name"].take();
        }
    };
    if value.get("headers").is_some() {
        hide(&mut value);
    }
    for source in value
        .get_mut("realtime")
        .and_then(|sources| sources.as_array_mut())
        .into_iter()
        .flatten()
    {
        if source.get("headers").is_some() {
            hide(source);
        }
    }
    value["kind"] = json!(feed.kind);
    value["usable"] = json!(feed.is_usable());
    Ok(value)
}

fn show(paths: &WorkspacePaths, args: CatalogShowArgs) -> Result<()> {
    let store = FeedStore::offline(paths);
    let loaded = load_catalog(&store)?;
    let id = args.feed.strip_prefix("catalog:").unwrap_or(&args.feed);
    let feed = loaded.catalog.require_feed(id)?;
    let record = store.download_record(&feed.id);
    let stored = read_transit_manifests(paths)?
        .into_iter()
        .filter(|manifest| {
            let origin = manifest.origin.as_ref();
            origin.is_some_and(|origin| origin.catalog_id == feed.id)
        })
        .collect::<Vec<_>>();
    if args.json {
        let mut value = public_feed(feed)?;
        value["revision"] = json!(loaded.catalog.revision);
        value["download"] = json!(record);
        value["feed_ids"] = json!(
            stored
                .iter()
                .map(|manifest| &manifest.feed_id)
                .collect::<Vec<_>>()
        );
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(());
    }
    println!("{}", feed.id);
    let field = |name: &str, value: &str| println!("  {name:<14}{value}");
    if let Some(provider) = &feed.provider {
        field("provider", provider);
    }
    if feed.operators.len() > 1 {
        field("operators", &feed.operators.join(", "));
    }
    field("kind", feed.kind.as_str());
    field(
        "address",
        feed.endpoint.url.as_deref().unwrap_or("not public"),
    );
    if let Some(inner) = &feed.endpoint.inner_file {
        field("file inside", inner);
    }
    field("source", &source_text(feed));
    field("licence", &feed.license.summary());
    field(
        "attribution",
        feed.license.attribution().as_deref().unwrap_or("unknown"),
    );
    if let Some(reason) = feed.why_not_usable() {
        field("not usable", &reason);
    }
    if let Some(help) = feed.key_help() {
        let parts = feed.endpoint.auth.iter().flat_map(|auth| &auth.parts);
        let names = parts.map(|part| part.name.as_str()).collect::<Vec<_>>();
        field(
            "key",
            &format!("needs your own key ({}); {help}", names.join(", ")),
        );
        let variables = match names.as_slice() {
            [_] => env_name(&feed.id, None),
            names => names
                .iter()
                .map(|name| env_name(&feed.id, Some(name)))
                .collect::<Vec<_>>()
                .join(", "),
        };
        field("key variable", &variables);
    }
    if let Some([west, south, east, north]) = feed.bbox {
        field("extent", &format!("{west},{south},{east},{north}"));
    }
    if feed.is_mirrored() {
        field(
            "mirror",
            "the Transitous mirror has a copy (only with --mirror)",
        );
    }
    let options = &feed.options;
    if !options.drop_agency_names.is_empty() {
        field("leaves out", &options.drop_agency_names.join(", "));
    }
    if !options.keep_agency_names.is_empty() {
        field("keeps only", &options.keep_agency_names.join(", "));
    }
    if options.drop_shapes {
        field("shapes", "left out");
    }
    for note in &options.not_applied {
        field("not applied", note);
    }
    for source in &feed.realtime {
        let mut text = source
            .endpoint
            .url
            .clone()
            .unwrap_or_else(|| "not public".to_string());
        if source.endpoint.auth.is_some() {
            text.push_str(" (needs your own key)");
        }
        if let Some(reason) = &source.skip {
            text.push_str(&format!(" (left out: {reason})"));
        }
        field("live data", &text);
    }
    if let Some(record) = record {
        field(
            "download",
            &format!(
                "{} ({}, {}, from the {})",
                record.path,
                format_bytes(record.size_bytes as f64),
                record.downloaded_at,
                record.source.title()
            ),
        );
    }
    for manifest in &stored {
        field(
            "imported as",
            &format!(
                "{} ({} days from {})",
                manifest.feed_id, manifest.service_days, manifest.service_start_date
            ),
        );
    }
    Ok(())
}

fn source_text(feed: &CatalogFeed) -> String {
    let provenance = &feed.provenance;
    let mut text = provenance.source.title().to_string();
    if let Some(record) = &provenance.record {
        text.push_str(&format!(", record {record}"));
    }
    if provenance.url_override {
        text.push_str(", address replaced by the Transitous feed list");
    }
    text
}

fn update(paths: &WorkspacePaths) -> Result<()> {
    let update = FeedStore::online(paths).update_catalog()?;
    if !update.changed {
        println!("the feed catalogue is current: {}", update.after);
        return Ok(());
    }
    println!(
        "feed catalogue updated: {} feeds, {}",
        update.feeds, update.after
    );
    if let Some(before) = &update.before {
        println!("before: {before}");
    }
    let names = |ids: &[String]| {
        let more = if ids.len() > 20 { ", …" } else { "" };
        format!("{}{more}", ids[..ids.len().min(20)].join(", "))
    };
    if !update.added.is_empty() {
        println!("{} new: {}", update.added.len(), names(&update.added));
    }
    if !update.removed.is_empty() {
        println!("{} gone: {}", update.removed.len(), names(&update.removed));
    }
    println!("{} changed", update.modified);
    if update.diagnostics > 0 {
        println!(
            "{} entries of the sources could not be read in full",
            update.diagnostics
        );
    }
    Ok(())
}

// --- References ---------------------------------------------------------------

/// `--offline` of the commands that accept `catalog:<region>/<name>`.
#[derive(Args, Debug, Default, Clone, Copy)]
pub(crate) struct OfflineArgs {
    /// Never use the network: a `catalog:` feed must be in the workspace, or
    /// its file must be downloaded already.
    #[arg(long)]
    pub(crate) offline: bool,
}

impl OfflineArgs {
    fn store(self, paths: &WorkspacePaths) -> FeedStore {
        if self.offline {
            FeedStore::offline(paths)
        } else {
            FeedStore::online(paths)
        }
    }

    /// The workspace id of a feed for a command that reads one feed. A
    /// catalogue feed is downloaded and imported when the workspace does not
    /// have it for these dates; without dates, for today.
    pub(crate) fn resolve_one(
        self,
        paths: &WorkspacePaths,
        feed: &str,
        dates: &[&str],
    ) -> Result<String> {
        if !is_reference(feed) {
            return Ok(feed.to_string());
        }
        let options = ResolveOptions {
            progress: true,
            ..ResolveOptions::between(dates)?
        };
        self.store(paths)
            .resolve_one(feed, &options, &|line| eprintln!("{line}"))
    }

    /// The same for a command that takes several feeds: a region gives all
    /// its usable feeds. A feed of a region that fails gives a warning; no
    /// feed at all is an error.
    pub(crate) fn resolve_all(
        self,
        paths: &WorkspacePaths,
        feeds: &[String],
        dates: &[&str],
    ) -> Result<Vec<String>> {
        let mut resolved = Vec::new();
        for feed in feeds {
            if !is_reference(feed) {
                resolved.push(feed.clone());
                continue;
            }
            let options = ResolveOptions {
                progress: true,
                ..ResolveOptions::between(dates)?
            };
            let results = self
                .store(paths)
                .resolve_all(feed, &options, &|line| eprintln!("{line}"))?;
            let (count, before) = (results.len(), resolved.len());
            for (catalog_id, result) in results {
                match result {
                    Ok(id) => resolved.push(id),
                    Err(error) if count == 1 => return Err(error),
                    Err(error) => eprintln!("warning: {catalog_id} was left out: {error:#}"),
                }
            }
            if resolved.len() == before {
                bail!("no feed of {feed} could be used");
            }
        }
        let mut seen = std::collections::HashSet::new();
        resolved.retain(|id| seen.insert(id.clone()));
        Ok(resolved)
    }

    /// For a command that changes a stored feed: the stored feed for any
    /// dates, and a new import only when there is none.
    pub(crate) fn resolve_stored(self, paths: &WorkspacePaths, feed: &str) -> Result<String> {
        if let Some(CatalogReference::Feed(id)) = CatalogReference::parse(feed)
            && let Some(manifest) = find_catalog_feed(paths, &id)?
        {
            return Ok(manifest.feed_id);
        }
        self.resolve_one(paths, feed, &[])
    }
}

impl OfflineArgs {
    /// The same for a name that can be a region: its stored feeds, or all its
    /// feeds when none is stored.
    pub(crate) fn resolve_stored_all(
        self,
        paths: &WorkspacePaths,
        name: &str,
    ) -> Result<Vec<String>> {
        let Some(CatalogReference::Region(region)) = CatalogReference::parse(name) else {
            return Ok(vec![self.resolve_stored(paths, name)?]);
        };
        let manifests = read_transit_manifests(paths)?;
        let stored = stored_region_feeds(&manifests, &region);
        if stored.is_empty() {
            return self.resolve_all(paths, &[name.to_owned()], &[]);
        }
        Ok(stored
            .into_iter()
            .map(|manifest| manifest.feed_id.clone())
            .collect())
    }
}

pub(crate) fn is_reference(feed: &str) -> bool {
    CatalogReference::parse(feed).is_some()
}

/// The local dates of transit requests.
pub(crate) fn request_dates(requests: &[TransitRouteRequest]) -> Vec<&str> {
    requests
        .iter()
        .map(|request| request.time.datetime.as_str())
        .collect()
}

/// The line that says whose data a result comes from.
pub(crate) fn print_credit(manifest: &TransitFeedManifest) {
    if let Some(origin) = &manifest.origin {
        println!("transit data: {}", origin.credit());
    }
}

/// All feeds that a list of ids and regions names, without doubles.
pub(super) fn select_feeds<'a>(
    store: &FeedStore,
    catalog: &'a Catalog,
    names: &[String],
    mirror: bool,
) -> Result<Vec<&'a CatalogFeed>> {
    let mut feeds = Vec::<&CatalogFeed>::new();
    for name in names {
        let name = name.strip_prefix("catalog:").unwrap_or(name);
        let reference = CatalogReference::parse_name(name);
        for feed in store.feeds_of(catalog, &reference, mirror)? {
            if !feeds.iter().any(|known| known.id == feed.id) {
                feeds.push(feed);
            }
        }
    }
    Ok(feeds)
}
