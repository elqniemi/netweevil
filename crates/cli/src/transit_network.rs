//! Several transit feeds in one command, the links between them, and live
//! data: `transit feed-set`, `transit links`, `transit realtime`, and the feed
//! options of the transit analyses.

use std::borrow::Cow;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand, ValueEnum};
use netweevil_feeds::CatalogReference;
use netweevil_feedstore::{FeedStore, find_catalog_feed, read_feed_manifests};
use netweevil_persist::WorkspacePaths;
use netweevil_persist::manifest::now_rfc3339;
use netweevil_transit::{
    PreparedTransitRouter, StreetTimeEstimator, TransitFeedManifest, TransitModeOptions,
    TransitRealtimeMode, TransitRouteRequest, TransitRouteResult, TransitServiceAreaRequest,
    TransitServiceAreaResult, TransitStop, TransitTransferBuildOptions,
};
use netweevil_transit_edits::{EditBrief, StreetHost, unchosen_feeds};
use netweevil_transit_network::realtime::{
    DEFAULT_MAX_AGE_S, LiveData, MIN_POLL_INTERVAL, RealtimeSourceConfig,
};
use netweevil_transit_network::{
    DuplicateRuns, FeedSelection, FeedSet, LinkCorrections, LinkTableEntry, LinkTableFeed,
    LiveFeed, NetworkFeed, NetworkOptions, NetworkStore, NetworkView, PairTable, RealtimeSources,
    TransitNetworks,
};
use netweevil_transit_patterns::TransitFeedRouter;
use time::OffsetDateTime;

use crate::transit::catalog::{OfflineArgs, load_catalog};
use crate::transit::{
    BoundStopTransferEstimator, load_transfer_profile, load_transfer_routing_engine,
    prepare_registered_transit_router, read_transit_manifest,
};
use crate::transit_edits::{EditArgs, ReadyEdits, edit_host, ready_edits, warn_notes};

/// The feeds of a transit analysis.
#[derive(Args, Debug)]
pub(crate) struct TransitFeedArgs {
    /// Id of an imported transit feed, or `catalog:<region>/<name>` for a
    /// feed of the catalogue, which is fetched on first use. Repeat it to
    /// search several feeds as one network. `catalog:<region>` gives all
    /// usable feeds of a region.
    #[arg(
        long,
        value_name = "FEED",
        required_unless_present_any = ["feed_set", "edit"],
        conflicts_with = "feed_set"
    )]
    feed: Vec<String>,
    /// Name of a feed set (`transit feed-set save`) in place of `--feed`.
    #[arg(long, value_name = "SET")]
    feed_set: Option<String>,
    /// Use live data: the sources of the feed catalogue and of `transit
    /// realtime add` are read once [default: off].
    #[arg(long, value_enum, value_name = "MODE")]
    realtime: Option<RealtimeArg>,
    /// Keep every copy of a run that several feeds have. Without it, one
    /// copy counts.
    #[arg(long)]
    keep_duplicates: bool,
    #[command(flatten)]
    edits: EditArgs,
    #[command(flatten)]
    offline: OfflineArgs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum RealtimeArg {
    /// The schedule only.
    Off,
    /// Live data where it is in time, else the schedule.
    Auto,
    /// Fail when a feed of the journey has no live data in time.
    Required,
}

impl RealtimeArg {
    pub(crate) fn mode(self) -> TransitRealtimeMode {
        match self {
            Self::Off => TransitRealtimeMode::Off,
            Self::Auto => TransitRealtimeMode::Auto,
            Self::Required => TransitRealtimeMode::Required,
        }
    }
}

/// One scheduled feed with its own router, or a joined network.
pub(crate) enum CliFeeds {
    One(TransitFeedRouter),
    Network(Box<NetworkView>),
}

/// The feeds of an analysis, ready to search.
pub(crate) struct OpenFeeds {
    feeds: CliFeeds,
    pub(crate) manifests: Vec<TransitFeedManifest>,
    /// For file names.
    pub(crate) label: String,
    /// The edits of the analysis, for its result.
    pub(crate) edits: Option<EditBrief>,
    added_stops: Vec<TransitStop>,
}

impl std::ops::Deref for OpenFeeds {
    type Target = CliFeeds;

    fn deref(&self) -> &CliFeeds {
        &self.feeds
    }
}

impl TransitFeedArgs {
    fn selection(&self) -> Result<FeedSelection> {
        Ok(FeedSelection {
            edits: self.edits.uses()?,
            feed_ids: self.feed.clone(),
            feed_set: self.feed_set.clone(),
            realtime: self.realtime.map(RealtimeArg::mode),
            duplicates: self.keep_duplicates.then_some(DuplicateRuns::Keep),
            ..FeedSelection::default()
        })
    }

    /// The feeds as a request body names them, with their ids resolved
    /// (catalogue references fetched first), for a request through the API.
    pub(crate) fn request_body(
        &self,
        paths: &WorkspacePaths,
        dates: &[&str],
    ) -> Result<(serde_json::Value, Vec<String>)> {
        let store = NetworkStore::new(paths.transit_networks_dir());
        let mut selection = self.selection()?;
        let host = edit_host(paths);
        let edits = host.store.choose(&selection.edits)?;
        let mut resolved = selection.clone();
        if let Some(of_edit) = unchosen_feeds(&selection, &edits) {
            resolved = of_edit;
        }
        let ids = resolved.resolve(
            |set| store.feeds_of_set(set),
            |name| self.offline.resolve_all(paths, &[name.to_owned()], dates),
        )?;
        if !selection.feed_ids.is_empty() {
            selection.feed_ids = ids.clone();
        }
        if let [one] = selection.feed_ids.as_slice() {
            selection.feed_id = Some(one.clone());
            selection.feed_ids.clear();
        }
        Ok((serde_json::to_value(selection)?, ids))
    }

    /// Opens the feeds for requests at `dates`; a catalogue feed that the
    /// workspace does not have for these dates is fetched first. `modes` are
    /// those of the requests.
    pub(crate) fn open(
        &self,
        paths: &WorkspacePaths,
        dates: &[&str],
        modes: Option<&TransitModeOptions>,
    ) -> Result<OpenFeeds> {
        let store = NetworkStore::new(paths.transit_networks_dir());
        let mut selection = self.selection()?;
        let host = edit_host(paths);
        let edits = host.store.choose(&selection.edits)?;
        if let Some(of_edit) = unchosen_feeds(&selection, &edits) {
            selection = of_edit;
        }
        let ids = selection.resolve(
            |set| store.feeds_of_set(set),
            |name| self.offline.resolve_all(paths, &[name.to_owned()], dates),
        )?;
        let manifests = ids
            .iter()
            .map(|feed_id| read_transit_manifest(paths, feed_id))
            .collect::<Result<Vec<_>>>()?;
        let mut ready = None;
        let feeds = if selection.is_plain(&ids) {
            CliFeeds::One(prepare_registered_transit_router(&manifests[0])?)
        } else {
            let routers = manifests
                .iter()
                .map(|manifest| {
                    prepare_registered_transit_router(manifest)?
                        .connections("several feeds, live data or edits")
                        .cloned()
                })
                .collect::<Result<Vec<_>>>()?;
            if !edits.is_empty() {
                let streets = self.edits.streets.open(paths)?;
                let streets = streets.as_ref().map(|streets| streets as &dyn StreetHost);
                let edits = ready_edits(&host, &edits, &routers, modes, streets)?;
                warn_notes(&edits.notes);
                ready = Some(edits);
            }
            let view = join(
                paths,
                &store,
                routers,
                &selection,
                self.offline,
                ready.as_ref(),
            )?;
            CliFeeds::Network(Box::new(view))
        };
        let label = match (&self.feed_set, ids.as_slice()) {
            (Some(set), _) => set.clone(),
            (None, [feed_id]) => feed_id.clone(),
            (None, _) => {
                let names = match self.feed.is_empty() {
                    true => &ids,
                    false => &self.feed,
                };
                let names = names.iter().map(|name| {
                    let name = name.strip_prefix("catalog:").unwrap_or(name);
                    name.replace('/', "_")
                });
                names.collect::<Vec<_>>().join("+")
            }
        };
        let added_stops = ready.iter().flat_map(|edits| {
            let overlays = edits
                .prepared
                .feeds
                .iter()
                .filter_map(|feed| feed.overlay.as_ref());
            overlays.flat_map(|overlay| overlay.added_stops().to_vec())
        });
        Ok(OpenFeeds {
            feeds,
            manifests,
            label,
            added_stops: added_stops.collect(),
            edits: ready.map(|edits| edits.brief),
        })
    }
}

impl OpenFeeds {
    /// The stops of all feeds, with those that edits add.
    pub(crate) fn stops(&self) -> Cow<'_, [TransitStop]> {
        let mut stops = self.feeds.stops();
        if !self.added_stops.is_empty() {
            stops.to_mut().extend_from_slice(&self.added_stops);
        }
        stops
    }
}

impl CliFeeds {
    pub(crate) fn execute_route(
        &self,
        request: &TransitRouteRequest,
        street: Option<&dyn StreetTimeEstimator>,
    ) -> Result<TransitRouteResult> {
        match self {
            Self::One(router) => router.execute_route_with_street_estimator(request, street),
            Self::Network(view) => view.execute_route(request, street),
        }
    }

    pub(crate) fn execute_service_area(
        &self,
        request: &TransitServiceAreaRequest,
        street: Option<&dyn StreetTimeEstimator>,
    ) -> Result<TransitServiceAreaResult> {
        match self {
            Self::One(router) => router.execute_service_area_with_street_estimator(request, street),
            Self::Network(view) => view.execute_service_area(request, street),
        }
    }

    /// The stops with a departure. All stops of a feed in the pattern layout.
    pub(crate) fn served_stops(&self) -> Vec<TransitStop> {
        let bundles = match self {
            Self::One(TransitFeedRouter::Connections(router)) => vec![router.bundle()],
            Self::One(TransitFeedRouter::Patterns(_)) => return self.stops().into_owned(),
            Self::Network(view) => view.network().feeds().collect(),
        };
        let mut served = Vec::new();
        for bundle in bundles {
            let mut has_departure = vec![false; bundle.stops.len()];
            for connection in &bundle.connections {
                has_departure[connection.from_stop_index as usize] = true;
            }
            let stops = bundle.stops.iter().zip(has_departure);
            served.extend(
                stops
                    .filter(|(_, served)| *served)
                    .map(|(stop, _)| stop.clone()),
            );
        }
        served
    }

    /// The stops of all feeds.
    pub(crate) fn stops(&self) -> Cow<'_, [TransitStop]> {
        match self {
            Self::One(router) => match router.stops() {
                Cow::Borrowed(bundle) => Cow::Borrowed(&bundle.stops),
                Cow::Owned(bundle) => Cow::Owned(bundle.stops),
            },
            Self::Network(view) => {
                let feeds = view.network().feeds();
                Cow::Owned(feeds.flat_map(|bundle| bundle.stops.clone()).collect())
            }
        }
    }
}

/// Joins feeds with the links of the workspace and their edits, and gets their
/// live data when the selection asks for it.
pub(crate) fn join(
    paths: &WorkspacePaths,
    store: &NetworkStore,
    routers: Vec<Arc<PreparedTransitRouter>>,
    selection: &FeedSelection,
    offline: OfflineArgs,
    edits: Option<&ReadyEdits>,
) -> Result<NetworkView> {
    let imported_at = |feed_id: &str| {
        read_transit_manifest(paths, feed_id)
            .ok()
            .map(|manifest| manifest.imported_at)
    };
    let in_network = |feed_id: &str| {
        routers
            .iter()
            .any(|router| router.bundle().feed_id == feed_id)
    };
    let mut tables = Vec::new();
    for entry in store.link_tables()? {
        if !entry.feeds.iter().all(|feed| in_network(&feed.feed_id)) {
            continue;
        }
        if entry.is_current(imported_at) {
            tables.push(store.read_link_table(&entry)?);
        } else {
            eprintln!(
                "warning: the link table of feeds '{}' and '{}' is older than a feed; run `netweevil transit links build` again",
                entry.feeds[0].feed_id, entry.feeds[1].feed_id
            );
        }
    }
    let networks = TransitNetworks::new();
    networks.set_links(store.corrections()?, tables);
    let mut options = NetworkOptions::new(now_unix_s());
    options.realtime = selection.realtime();
    options.duplicates = selection.duplicates.unwrap_or_default();
    let wanted = options.realtime != TransitRealtimeMode::Off;
    let live = (wanted && !offline.offline)
        .then(|| {
            let manifests = routers
                .iter()
                .map(|router| read_transit_manifest(paths, &router.bundle().feed_id))
                .collect::<Result<Vec<_>>>()?;
            fetch_live(paths, &manifests, &routers)
        })
        .transpose()?;
    let feeds = routers
        .into_iter()
        .enumerate()
        .map(|(index, router)| {
            let mut feed = NetworkFeed::scheduled(router);
            feed.edits = edits.and_then(|edits| edits.prepared.feeds[index].overlay.clone());
            if let Some(live) = &live {
                feed.live = live.live_feed(&feed.router, feed.edits.as_ref(), options.now_unix_s);
            } else if wanted {
                feed.live = LiveFeed::Missing("--offline allows no request for live data".into());
            }
            feed
        })
        .collect();
    let Some(edits) = edits else {
        return networks.view(feeds, &options);
    };
    let view = networks.view_with_walks(feeds, &options, edits.walks.clone())?;
    Ok(view.with_notes(edits.notes.clone()))
}

fn now_unix_s() -> i64 {
    OffsetDateTime::now_utc().unix_timestamp()
}

/// Gets every source of the feeds once, all at the same time: those of the
/// feed catalogue and those that the user added. A source that fails leaves
/// its feed without live data.
fn fetch_live(
    paths: &WorkspacePaths,
    manifests: &[TransitFeedManifest],
    routers: &[Arc<PreparedTransitRouter>],
) -> Result<LiveData> {
    let live = LiveData::new(DEFAULT_MAX_AGE_S);
    let found = FeedStore::online(paths).realtime_sources(manifests)?;
    for problem in found.problems {
        eprintln!("warning: {problem}");
    }
    live.set_sources(found.sources);
    std::thread::scope(|scope| {
        for (feed_id, index) in live.due(now_unix_s()) {
            let live = &live;
            let router = routers
                .iter()
                .find(|router| router.bundle().feed_id == feed_id)
                .expect("sources are of these feeds");
            scope.spawn(move || {
                let result = live.poll(&feed_id, index, router, MIN_POLL_INTERVAL, &now_unix_s);
                if let Err(error) = result {
                    eprintln!("warning: live data of feed '{feed_id}': {error:#}");
                }
            });
        }
    });
    Ok(live)
}

#[derive(Subcommand, Debug)]
pub(crate) enum FeedSetCommand {
    /// Save a feed set. It replaces one with the same name.
    Save {
        /// Name of the set.
        set: String,
        /// Id of an imported transit feed, or `catalog:<region>/<name>` or
        /// `catalog:<region>`, which are fetched when the set is used;
        /// repeatable.
        #[arg(long, required = true, value_name = "FEED")]
        feed: Vec<String>,
        /// Text that describes the set.
        #[arg(long, default_value = "")]
        label: String,
    },
    /// Remove a feed set. The feeds stay.
    Remove {
        /// Name of the set.
        set: String,
    },
    /// List the feed sets.
    List,
}

pub(crate) fn feed_set(paths: &WorkspacePaths, command: FeedSetCommand) -> Result<()> {
    let store = NetworkStore::new(paths.transit_networks_dir());
    match command {
        FeedSetCommand::Save { set, feed, label } => {
            let mut catalog = None;
            for name in &feed {
                let Some(reference) = CatalogReference::parse(name) else {
                    read_transit_manifest(paths, name)?;
                    continue;
                };
                // The set keeps the reference. A wrong one is found now.
                let feeds = FeedStore::offline(paths);
                let loaded = match &catalog {
                    Some(loaded) => loaded,
                    None => catalog.insert(load_catalog(&feeds)?),
                };
                feeds.feeds_of(&loaded.catalog, &reference, false)?;
            }
            let count = feed.len();
            store.put_feed_set(
                &set,
                FeedSet {
                    label,
                    feed_ids: feed,
                },
            )?;
            println!("saved feed set '{set}' with {count} names of feeds");
        }
        FeedSetCommand::Remove { set } => {
            ensure!(store.remove_feed_set(&set)?, "unknown feed set '{set}'");
            println!("removed feed set '{set}'");
        }
        FeedSetCommand::List => {
            for (id, set) in store.feed_sets()? {
                println!("{id}\t{}\t{}", set.feed_ids.join(","), set.label);
            }
        }
    }
    Ok(())
}

#[derive(Subcommand, Debug)]
pub(crate) enum LinksCommand {
    /// List the transfers between stops of different feeds and why each is
    /// there.
    List(LinksListArgs),
    /// Route the transfers between the feeds with a foot profile.
    ///
    /// Each pair of feeds has a table of its own. A table that is still
    /// current is not built again, so a new version of one feed costs only
    /// the pairs of that feed.
    Build(LinksBuildArgs),
    /// Replace the corrections: transfers to add, to time or to forbid.
    Correct {
        /// Correction file (JSON).
        corrections: PathBuf,
    },
}

/// Feeds by id or as a set.
#[derive(Args, Debug)]
pub(crate) struct FeedListArgs {
    /// Id of an imported transit feed, or `catalog:<region>/<name>` or
    /// `catalog:<region>`; repeatable.
    #[arg(
        long,
        value_name = "FEED",
        required_unless_present = "feed_set",
        conflicts_with = "feed_set"
    )]
    feed: Vec<String>,
    /// Name of a feed set in place of `--feed`.
    #[arg(long, value_name = "SET")]
    feed_set: Option<String>,
    #[command(flatten)]
    offline: OfflineArgs,
}

impl FeedListArgs {
    fn open(
        &self,
        paths: &WorkspacePaths,
        store: &NetworkStore,
    ) -> Result<Vec<Arc<PreparedTransitRouter>>> {
        let selection = FeedSelection {
            feed_ids: self.feed.clone(),
            feed_set: self.feed_set.clone(),
            ..FeedSelection::default()
        };
        let ids = selection.resolve(
            |set| store.feeds_of_set(set),
            |name| self.offline.resolve_stored_all(paths, name),
        )?;
        ensure!(ids.len() > 1, "links need at least two feeds");
        ids.iter()
            .map(|feed_id| {
                prepare_registered_transit_router(&read_transit_manifest(paths, feed_id)?)?
                    .connections("links between feeds")
                    .cloned()
            })
            .collect()
    }
}

#[derive(Args, Debug)]
pub(crate) struct LinksListArgs {
    #[command(flatten)]
    feeds: FeedListArgs,
    /// Longest transfer in metres [default: the one of transit requests].
    #[arg(long, value_name = "METRES")]
    max_transfer_distance_m: Option<f64>,
    /// Show the routed links of this transfer profile.
    #[arg(long, value_name = "PROFILE")]
    transfer_profile: Option<String>,
    /// Write all links to this CSV file instead of printing them.
    #[arg(long, value_name = "FILE")]
    out: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub(crate) struct LinksBuildArgs {
    #[command(flatten)]
    feeds: FeedListArgs,
    /// Street or indoor dataset with the stops.
    #[arg(long)]
    dataset: String,
    /// Compiled foot profile that routes the transfers.
    #[arg(long)]
    profile: PathBuf,
    /// Longest straight line between two stops that get a transfer.
    #[arg(long, default_value_t = 500.0)]
    max_transfer_distance_m: f64,
    /// Most stops of the other feed that are tried from each stop.
    #[arg(long, default_value_t = 32)]
    max_candidates_per_stop: usize,
    /// Build the tables that are still current too.
    #[arg(long)]
    rebuild: bool,
}

pub(crate) fn links(paths: &WorkspacePaths, command: LinksCommand) -> Result<()> {
    let store = NetworkStore::new(paths.transit_networks_dir());
    match command {
        LinksCommand::List(args) => list_links(paths, &store, args),
        LinksCommand::Build(args) => build_links(paths, &store, args),
        LinksCommand::Correct { corrections } => {
            let corrections = LinkCorrections::load(&corrections)?;
            store.write_corrections(&corrections)?;
            println!(
                "{} link corrections written to {}",
                corrections.links.len(),
                store.corrections_path().display()
            );
            Ok(())
        }
    }
}

fn csv_field(text: &str) -> Cow<'_, str> {
    if text.contains([',', '"', '\n', '\r']) {
        Cow::Owned(format!("\"{}\"", text.replace('"', "\"\"")))
    } else {
        Cow::Borrowed(text)
    }
}

fn list_links(paths: &WorkspacePaths, store: &NetworkStore, args: LinksListArgs) -> Result<()> {
    let routers = args.feeds.open(paths, store)?;
    let view = join(
        paths,
        store,
        routers,
        &FeedSelection::default(),
        args.feeds.offline,
        None,
    )?;
    let mut modes = TransitModeOptions {
        transfer_profile_id: args.transfer_profile,
        ..TransitModeOptions::default()
    };
    if let Some(distance_m) = args.max_transfer_distance_m {
        modes.max_transfer_distance_m = distance_m;
    }
    let (links, problems) = view.stop_links(&modes)?;
    for problem in &problems {
        eprintln!("note: {problem}");
    }
    let mut table = String::from(
        "from_feed_id,from_stop_id,from_name,to_feed_id,to_stop_id,to_name,distance_m,time_s,reason\n",
    );
    for link in &links {
        let reason = serde_json::to_value(link.reason)?;
        let fields = [
            &link.from.feed_id,
            &link.from.stop_id,
            &link.from_name,
            &link.to.feed_id,
            &link.to.stop_id,
            &link.to_name,
        ];
        for field in fields {
            table.push_str(&csv_field(field));
            table.push(',');
        }
        table.push_str(&format!(
            "{:.1},{},{}\n",
            link.distance_m,
            link.time_s,
            reason.as_str().unwrap_or_default()
        ));
    }
    match args.out {
        Some(path) => {
            fs::write(&path, table).with_context(|| format!("writing {}", path.display()))?;
            println!("{} links written to {}", links.len(), path.display());
        }
        None => {
            for line in table.lines() {
                println!("{line}");
            }
        }
    }
    Ok(())
}

fn build_links(paths: &WorkspacePaths, store: &NetworkStore, args: LinksBuildArgs) -> Result<()> {
    let routers = args.feeds.open(paths, store)?;
    let profile = load_transfer_profile(&args.profile)?;
    let profile_id = profile.profile.id.clone();
    let profile_value = serde_json::to_value(&profile)?;
    let imported_at = |feed_id: &str| {
        read_transit_manifest(paths, feed_id)
            .ok()
            .map(|manifest| manifest.imported_at)
    };
    let known = store.link_tables()?;
    // Loaded for the first pair that needs it.
    let mut engine = None;
    for (index, b) in routers.iter().enumerate() {
        for a in &routers[..index] {
            let (mut a, mut b) = (a.bundle(), b.bundle());
            if a.feed_id > b.feed_id {
                std::mem::swap(&mut a, &mut b);
            }
            let current = known.iter().any(|entry| {
                entry.dataset_id == args.dataset
                    && entry.profile_id == profile_id
                    && entry.profile == profile_value
                    && entry.max_transfer_distance_m == args.max_transfer_distance_m
                    && [&entry.feeds[0].feed_id, &entry.feeds[1].feed_id]
                        == [&a.feed_id, &b.feed_id]
                    && entry.is_current(imported_at)
            });
            if current && !args.rebuild {
                println!("'{}' and '{}': current", a.feed_id, b.feed_id);
                continue;
            }
            let engine = match &engine {
                Some(engine) => Arc::clone(engine),
                None => {
                    let loaded = Arc::new(load_transfer_routing_engine(
                        paths,
                        &args.dataset,
                        &profile,
                    )?);
                    Arc::clone(engine.insert(loaded))
                }
            };
            let started = std::time::Instant::now();
            let options = TransitTransferBuildOptions {
                dataset_id: args.dataset.clone(),
                profile_id: profile_id.clone(),
                max_transfer_distance_m: args.max_transfer_distance_m,
                max_candidates_per_stop: args.max_candidates_per_stop,
            };
            let table = PairTable::build(a, b, &options, |stops| {
                BoundStopTransferEstimator::new(engine, &stops.stops)
            })?;
            let feed = |feed_id: &String| -> Result<LinkTableFeed> {
                Ok(LinkTableFeed {
                    feed_id: feed_id.clone(),
                    imported_at: read_transit_manifest(paths, feed_id)?.imported_at,
                })
            };
            let entry = LinkTableEntry {
                dataset_id: args.dataset.clone(),
                profile_id: profile_id.clone(),
                profile: profile_value.clone(),
                feeds: [feed(&a.feed_id)?, feed(&b.feed_id)?],
                file: String::new(),
                created_at: now_rfc3339()?,
                link_count: table.table().len() as u64,
                max_transfer_distance_m: args.max_transfer_distance_m,
            };
            store.put_link_table(entry, &table)?;
            println!(
                "'{}' and '{}': {} directed links in {:.1}s",
                a.feed_id,
                b.feed_id,
                table.table().len(),
                started.elapsed().as_secs_f64()
            );
        }
    }
    Ok(())
}

#[derive(Subcommand, Debug)]
pub(crate) enum RealtimeCommand {
    /// Add a GTFS Realtime address to a feed, for trip updates or alerts.
    ///
    /// The addresses are kept in `.netweevil/transit-networks/`, in a file
    /// that other users of the machine cannot read.
    Add {
        /// Id of an imported transit feed.
        feed: String,
        /// HTTP or HTTPS address of a GTFS Realtime message.
        url: String,
        /// Header to send, as `Name: value`; repeatable. For an API key.
        #[arg(long = "header", value_name = "HEADER")]
        headers: Vec<String>,
    },
    /// Remove the addresses of a feed.
    Remove {
        /// Id of the transit feed.
        feed: String,
        /// Remove only this address.
        url: Option<String>,
    },
    /// List the addresses, without keys.
    List,
    /// Get the sources of a feed once and print how they fit the timetable.
    Check {
        /// Id of an imported transit feed.
        feed: String,
    },
}

fn parse_header(raw: &str) -> Result<(String, String)> {
    let (name, value) = raw
        .split_once(':')
        .filter(|(name, _)| !name.trim().is_empty())
        .context("a --header is `Name: value`")?;
    Ok((name.trim().to_owned(), value.trim().to_owned()))
}

/// The id of a feed that the workspace has, from an id or a catalogue
/// reference.
fn stored_feed(paths: &WorkspacePaths, feed: String) -> Result<String> {
    let id = match CatalogReference::parse(&feed) {
        None => return Ok(feed),
        Some(CatalogReference::Feed(id)) => id,
        Some(CatalogReference::Region(_)) => bail!("'{feed}' is a region; name one feed"),
    };
    let manifest = find_catalog_feed(paths, &id)?.with_context(|| {
        format!(
            "{feed} is not in the workspace; get it with `netweevil transit fetch {id} --import`"
        )
    })?;
    Ok(manifest.feed_id)
}

/// The sources that stored feeds have from the catalogue.
fn list_catalog_sources(paths: &WorkspacePaths, own: &RealtimeSources) -> Result<()> {
    let manifests = read_feed_manifests(paths)?;
    if manifests.iter().all(|manifest| manifest.origin.is_none()) {
        return Ok(());
    }
    let loaded = load_catalog(&FeedStore::offline(paths))?;
    for manifest in &manifests {
        let Some(origin) = &manifest.origin else {
            continue;
        };
        for source in loaded.catalog.realtime_sources(&origin.catalog_id) {
            let url = source.endpoint.url.as_deref();
            let added = own
                .feeds
                .get(&manifest.feed_id)
                .is_some_and(|own| own.iter().any(|own| Some(own.url.as_str()) == url));
            if !source.is_usable() || added {
                continue;
            }
            let key = match source.endpoint.auth {
                Some(_) => "; needs your own key",
                None => "",
            };
            println!(
                "{}\t{}\tfrom the catalogue{key}",
                manifest.feed_id,
                url.unwrap_or("address not public")
            );
        }
    }
    Ok(())
}

pub(crate) fn realtime(paths: &WorkspacePaths, command: RealtimeCommand) -> Result<()> {
    let store = NetworkStore::new(paths.transit_networks_dir());
    let mut sources = store.realtime_sources()?;
    match command {
        RealtimeCommand::Add { feed, url, headers } => {
            let feed = stored_feed(paths, feed)?;
            let router = prepare_registered_transit_router(&read_transit_manifest(paths, &feed)?)?;
            if router.connections("realtime")?.bundle().details.is_none() {
                eprintln!(
                    "note: feed '{feed}' has no details for live data; import it again with --realtime"
                );
            }
            let mut config = RealtimeSourceConfig::new(url);
            for header in &headers {
                let (name, value) = parse_header(header)?;
                config.headers.insert(name, value);
            }
            let label = config.label();
            let own = sources.feeds.entry(feed.clone()).or_default();
            own.retain(|known| known.url != config.url);
            own.push(config);
            store.write_realtime_sources(&sources)?;
            println!("feed '{feed}' has the realtime source {label}");
        }
        RealtimeCommand::Remove { feed, url } => {
            let feed = stored_feed(paths, feed)?;
            let own = sources.feeds.entry(feed.clone()).or_default();
            let before = own.len();
            own.retain(|known| url.as_ref().is_some_and(|url| known.url != *url));
            let removed = before - own.len();
            ensure!(removed > 0, "feed '{feed}' has no such realtime source");
            if own.is_empty() {
                sources.feeds.remove(&feed);
            }
            store.write_realtime_sources(&sources)?;
            println!("removed {removed} realtime sources of feed '{feed}'");
        }
        RealtimeCommand::List => {
            for (feed_id, own) in &sources.feeds {
                for source in own {
                    let headers = source.headers.keys().cloned().collect::<Vec<_>>();
                    println!("{feed_id}\t{}\t{}", source.label(), headers.join(","));
                }
            }
            list_catalog_sources(paths, &sources)?;
        }
        RealtimeCommand::Check { feed } => {
            let feed = stored_feed(paths, feed)?;
            let manifest = read_transit_manifest(paths, &feed)?;
            let router = prepare_registered_transit_router(&manifest)?;
            let router = Arc::clone(router.connections("realtime")?);
            let live = fetch_live(paths, &[manifest], &[router])?;
            if live.feed_ids().is_empty() {
                bail!("feed '{feed}' has no realtime source; add one with `transit realtime add`");
            }
            let status = live.status(now_unix_s());
            println!("{}", serde_json::to_string_pretty(&status)?);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
