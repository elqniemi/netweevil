//! `netweevil transit fetch`: download feeds of the catalogue, keep the zip
//! files, and import them.

use std::io::{BufRead, IsTerminal, Write};
use std::path::PathBuf;
use std::sync::Mutex;

use anyhow::{Result, bail, ensure};
use clap::Args;
use netweevil_feeds::{CatalogFeed, FeedFilter, FeedKind};
use netweevil_feedstore::{
    FeedImport, FeedStore, FetchOptions, FetchState, FetchedFeed, ImportedFeed, MIRROR_TERMS,
    describe_failure,
};
use netweevil_fetch::format_bytes;
use netweevil_persist::WorkspacePaths;
use netweevil_transit::TransitTimetableLayout;

use super::catalog::{load_catalog, print_credit, select_feeds};
use super::{TimetableArg, TransitClipArgs, print_clip_report, read_transit_manifests};

/// Feeds whose size is asked for without `--sizes`: one request for each.
const MAX_SIZE_REQUESTS: usize = 50;

#[derive(Args, Debug)]
pub(crate) struct TransitFetchArgs {
    /// Catalogue ids such as `fi/hsl`, or a region such as `fi`.
    #[arg(required_unless_present_any = ["country", "update"])]
    feeds: Vec<String>,
    /// Every usable timetable of this country (ISO 3166-1 code).
    #[arg(long, value_name = "CODE", conflicts_with_all = ["feeds", "update"])]
    country: Option<String>,
    /// Show the feeds, their licences and sizes, and download nothing.
    #[arg(long)]
    dry_run: bool,
    /// Directory for the zip files.
    #[arg(long, default_value = "datasets")]
    out: PathBuf,
    /// Ask for newer files of the fetched feeds, and import the changed ones
    /// again with their saved options. Without ids: all fetched feeds.
    #[arg(long, conflicts_with_all = ["import", "dry_run"])]
    update: bool,
    /// Use the copy of the Transitous project when the publisher does not
    /// give the file. Read its terms first; commercial use is not allowed.
    #[arg(long)]
    mirror: bool,
    /// Download again even when the local file is current.
    #[arg(long)]
    force: bool,
    /// Download several feeds without a question.
    #[arg(long)]
    yes: bool,
    /// Ask every server for the size of its file, also for more than 50
    /// feeds.
    #[arg(long)]
    sizes: bool,
    /// Import the downloaded feeds.
    #[arg(long)]
    import: bool,
    /// Id of the imported feed [default: made from the catalogue id].
    #[arg(long, requires = "import")]
    name: Option<String>,
    /// First service date to import (YYYY-MM-DD) [default: today, or the
    /// start of the calendar with `--timetable patterns`]. With `--update`
    /// it moves the window of the imported feeds.
    #[arg(long)]
    service_start: Option<String>,
    /// Number of service days to import [default: 7].
    #[arg(long, requires = "import")]
    service_days: Option<u32>,
    /// How to store the timetable. `patterns` is for very large feeds.
    #[arg(long, value_enum, value_name = "LAYOUT", default_value_t = TimetableArg::Connections, requires = "import")]
    timetable: TimetableArg,
    /// Continue the weekly calendar after its last date. The added service
    /// days are not from the publisher.
    #[arg(long, requires = "import")]
    extend_calendar: bool,
    /// Keep the trip and stop details that live data needs [default: when the
    /// catalogue has live data for the feed].
    #[arg(long, requires = "import")]
    realtime: bool,
    /// Leave out the details that live data needs, for a smaller feed.
    #[arg(long, requires = "import", conflicts_with = "realtime")]
    no_realtime: bool,
    #[command(flatten)]
    clip: TransitClipArgs,
}

pub(crate) fn transit_fetch(paths: &WorkspacePaths, args: TransitFetchArgs) -> Result<()> {
    let store = FeedStore::online(paths);
    let loaded = load_catalog(&store)?;
    let catalog = &loaded.catalog;
    let clip = args.clip.request()?;
    ensure!(
        args.import || clip.is_empty(),
        "the region and filter options need --import"
    );
    ensure!(
        args.import || args.update || args.service_start.is_none(),
        "--service-start needs --import or --update"
    );
    if args.mirror {
        eprintln!("{MIRROR_TERMS}");
    }
    let options = FetchOptions {
        out_dir: args.out.clone(),
        mirror: args.mirror,
        force: args.force,
        progress: true,
    };
    if args.update {
        return update(
            paths,
            &store,
            catalog,
            &args.feeds,
            &options,
            args.service_start.as_deref(),
        );
    }

    let feeds = match &args.country {
        Some(country) => {
            let found = catalog.search(&FeedFilter {
                country: Some(country.clone()),
                kind: Some(FeedKind::Gtfs),
                ..FeedFilter::default()
            });
            let (feeds, left): (Vec<_>, Vec<_>) = found
                .feeds
                .into_iter()
                .filter(|feed| feed.skip.is_none())
                .partition(|feed| feed.is_usable() || args.mirror && feed.is_mirrored());
            for feed in left {
                let reason = feed.why_not_usable().unwrap_or_default();
                eprintln!("{} is left out: {reason}", feed.id);
            }
            ensure!(
                !feeds.is_empty(),
                "the feed catalogue has no usable timetable for country '{country}'"
            );
            feeds
        }
        None => select_feeds(&store, catalog, &args.feeds, args.mirror)?,
    };
    ensure!(
        args.name.is_none() || feeds.len() == 1,
        "--name is for one feed; {} feeds were selected",
        feeds.len()
    );

    let several = feeds.len() > 1;
    if several || args.dry_run {
        print_plan(&store, &feeds, args.sizes)?;
    } else if let [feed] = feeds.as_slice() {
        eprintln!("{}: {}", feed.id, licence_text(feed));
    }
    if args.dry_run {
        return Ok(());
    }
    if several && !args.yes {
        confirm(feeds.len())?;
    }

    let shown = Mutex::new(());
    let results = store.fetch_feeds(
        &feeds,
        &catalog.revision,
        &FetchOptions {
            progress: !several,
            ..options
        },
        &|index, result| {
            let _guard = shown.lock();
            let id = &feeds[index].id;
            match result {
                Ok(fetched) => {
                    eprintln!("{id}: {}", state_text(fetched));
                    for note in &fetched.notes {
                        eprintln!("{id}: {note}");
                    }
                }
                // The error of the command says it for a single feed.
                Err(_) if !several => {}
                Err(error) => eprintln!(
                    "{id}: failed: {}",
                    describe_failure(feeds[index], error, args.mirror)
                ),
            }
        },
    );
    let mut failed = Vec::new();
    for (feed, result) in feeds.iter().zip(results) {
        let fetched = match result {
            Ok(fetched) => fetched,
            Err(error) => {
                failed.push((feed.id.clone(), describe_failure(feed, &error, args.mirror)));
                continue;
            }
        };
        println!("{}", fetched.record.path);
        if !args.import {
            continue;
        }
        let import = FeedImport {
            name: args.name.clone(),
            service_start: args.service_start.clone(),
            service_days: args.service_days,
            timetable: match args.timetable {
                TimetableArg::Connections => TransitTimetableLayout::Connections,
                TimetableArg::Patterns => TransitTimetableLayout::Patterns,
            },
            clip: clip.clone(),
            extend_calendar: args.extend_calendar,
            realtime_details: match (args.realtime, args.no_realtime) {
                (true, _) => Some(true),
                (_, true) => Some(false),
                _ => None,
            },
        };
        match store.import_feed(feed, &fetched.record, &import, None) {
            Ok(imported) => print_import(&imported),
            Err(error) => {
                eprintln!("{}: the import failed: {error:#}", feed.id);
                failed.push((feed.id.clone(), format!("the import failed: {error:#}")));
            }
        }
    }
    finish(feeds.len(), &failed)
}

/// The list of failures and the error of the command, when there are any.
fn finish(count: usize, failed: &[(String, String)]) -> Result<()> {
    match failed {
        [] => Ok(()),
        [(id, error)] if count == 1 => bail!("{id}: {error}"),
        failed => {
            eprintln!("{} of {count} feeds failed:", failed.len());
            for (id, error) in failed {
                eprintln!("  {id}: {error}");
            }
            bail!("{} of {count} feeds failed", failed.len())
        }
    }
}

fn licence_text(feed: &CatalogFeed) -> String {
    match feed.license.attribution() {
        Some(credit) => format!("licence {}; credit {credit}", feed.license.summary()),
        None => format!("licence {}", feed.license.summary()),
    }
}

fn state_text(fetched: &FetchedFeed) -> String {
    let size = format_bytes(fetched.record.size_bytes as f64);
    match fetched.state {
        FetchState::Downloaded => format!("downloaded {size}"),
        FetchState::Unchanged | FetchState::NotDue => format!("current ({size})"),
    }
}

fn print_plan(store: &FeedStore, feeds: &[&CatalogFeed], all_sizes: bool) -> Result<()> {
    let sizes = if all_sizes || feeds.len() <= MAX_SIZE_REQUESTS {
        store.download_sizes(feeds)
    } else {
        eprintln!(
            "{} feeds: their sizes are not asked for without --sizes",
            feeds.len()
        );
        vec![None; feeds.len()]
    };
    for (feed, size) in feeds.iter().zip(&sizes) {
        println!(
            "{}\t{}\t{}\t{}",
            feed.id,
            match size {
                Some(size) => format_bytes(*size as f64),
                None => "size unknown".to_string(),
            },
            feed.license.summary(),
            match &feed.endpoint.auth {
                Some(_) => "needs key",
                None => "",
            }
        );
    }
    let known = sizes.iter().flatten().count();
    println!(
        "{} feeds, {} known in total; {} of unknown size",
        feeds.len(),
        format_bytes(sizes.iter().flatten().sum::<u64>() as f64),
        feeds.len() - known
    );
    Ok(())
}

fn confirm(count: usize) -> Result<()> {
    if !std::io::stdin().is_terminal() || !std::io::stderr().is_terminal() {
        bail!("{count} feeds were selected; add --yes to download them all");
    }
    eprint!("Download {count} feeds? [y/N] ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    ensure!(
        matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes"),
        "nothing was downloaded"
    );
    Ok(())
}

fn print_import(imported: &ImportedFeed) {
    let manifest = &imported.manifest;
    if let Some(report) = &imported.clip {
        print_clip_report(report);
    }
    println!(
        "imported transit feed '{}' with {} stops, {} routes, {} trips for {} service days from {}",
        manifest.feed_id,
        manifest.stop_count,
        manifest.route_count,
        manifest.trip_count,
        manifest.service_days,
        manifest.service_start_date
    );
    for note in &imported.notes {
        println!("note: {note}");
    }
    for rebuild in &imported.rebuild {
        println!("rebuild: {rebuild}");
    }
    print_credit(manifest);
}

fn update(
    paths: &WorkspacePaths,
    store: &FeedStore,
    catalog: &netweevil_feeds::Catalog,
    names: &[String],
    options: &FetchOptions,
    service_start: Option<&str>,
) -> Result<()> {
    let ids = if names.is_empty() {
        let mut ids = store
            .downloaded_feeds()?
            .into_iter()
            .map(|record| record.catalog_id)
            .chain(
                read_transit_manifests(paths)?
                    .into_iter()
                    .filter_map(|manifest| Some(manifest.origin?.catalog_id)),
            )
            .collect::<Vec<_>>();
        ids.sort();
        ids.dedup();
        ids
    } else {
        select_feeds(store, catalog, names, options.mirror)?
            .into_iter()
            .map(|feed| feed.id.clone())
            .collect()
    };
    if ids.is_empty() {
        println!("no feed was fetched yet");
        return Ok(());
    }
    let mut failed = Vec::new();
    for id in &ids {
        let result = store.update_feed(catalog, id, options, service_start, &|line| {
            eprintln!("{id}: {line}");
        });
        match result {
            Ok((state, updated)) => {
                println!(
                    "{id}: {}",
                    match state {
                        FetchState::Downloaded => "a newer file was downloaded",
                        FetchState::Unchanged | FetchState::NotDue => "current",
                    }
                );
                for feed in updated {
                    match &feed.imported {
                        Some(imported) => print_import(imported),
                        None => println!("'{}' is up to date", feed.feed_id),
                    }
                }
            }
            Err(error) => {
                let text = format!("{error:#}");
                if ids.len() > 1 {
                    eprintln!("{id}: failed: {text}");
                }
                failed.push((id.clone(), text));
            }
        }
    }
    finish(ids.len(), &failed)
}
