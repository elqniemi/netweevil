//! Timetable edits on the command line: `transit edit`, and `--edit` of the
//! transit analyses.

use std::collections::BTreeMap;
use std::fs;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand, ValueEnum};
use netweevil_persist::manifest::now_rfc3339;
use netweevil_persist::{WorkspacePaths, read_dataset_manifest, write_json};
use netweevil_profile::{ProfileDocument, load_profile};
use netweevil_query::PreparedRoutingEngine;
use netweevil_transit::{
    GtfsScenario, PreparedTransitRouter, TransitFeedManifest, TransitModeOptions,
    TransitTimetableLayout, TransitTransferBuildOptions, transit_import_summary,
    write_transit_bundle,
};
use netweevil_transit_edits::{
    ChosenEdit, CompareOptions, EditBrief, EditHost, EditReport, EditedFeeds, ExportContent,
    FleetFigures, FleetOptions, PreparedEdits, Severity, StreetHost, TrackNetwork, TransitEdit,
    edit_from_feeds, layers, unchosen_feeds,
};
use netweevil_transit_network::{AddedStopWalks, EditUse, FeedSelection, NetworkStore};

use crate::transit::catalog::OfflineArgs;
use crate::transit::{
    BoundStopTransferEstimator, load_transfer_routing_engine, prepare_registered_transit_router,
    read_transit_manifest,
};

const EDITS: &str = "timetable edits";

/// Edits on top of the feeds, and what they need of a street dataset.
#[derive(Args, Debug, Default)]
pub(crate) struct EditArgs {
    /// Timetable edit on top of the feeds, as `<edit>[@<version>][:<variant>]`
    /// for a stored one or as `<file>.json[:<variant>]`. Repeat it to stack
    /// edits; the first is the lowest. Without a feed the analysis uses the
    /// feeds that the edit was made for.
    #[arg(long, value_name = "EDIT")]
    pub(crate) edit: Vec<String>,
    #[command(flatten)]
    pub(crate) streets: EditStreetArgs,
}

/// The dataset for new lines that follow streets or rail, and for the routed
/// transfers of new stops.
#[derive(Args, Debug, Default)]
pub(crate) struct EditStreetArgs {
    /// Dataset whose streets and rail tracks the new lines of an edit follow.
    #[arg(long, value_name = "DATASET")]
    pub(crate) edit_dataset: Option<String>,
    /// Compiled profile for lines that follow streets, or the foot profile of
    /// the transfers at new stops; repeatable.
    #[arg(long, value_name = "FILE", requires = "edit_dataset")]
    pub(crate) edit_profile: Vec<PathBuf>,
}

/// Reads an edit of the command line: a stored one or a file.
pub(crate) fn edit_use(raw: &str) -> Result<EditUse> {
    let (name, variant) = match raw.rsplit_once(".json:") {
        Some((file, variant)) => (format!("{file}.json"), Some(variant.to_owned())),
        None => (raw.to_owned(), None),
    };
    if !name.ends_with(".json") {
        return raw.parse();
    }
    let raw = fs::read_to_string(&name).with_context(|| format!("reading edit {name}"))?;
    let document = serde_json::from_str(&raw).with_context(|| format!("parsing edit {name}"))?;
    Ok(EditUse::inline(document, variant))
}

impl EditArgs {
    pub(crate) fn uses(&self) -> Result<Vec<EditUse>> {
        self.edit.iter().map(|raw| edit_use(raw)).collect()
    }
}

pub(crate) fn edit_host(paths: &WorkspacePaths) -> EditHost {
    EditHost::new(paths.transit_edits_dir(), paths.track_bundles_dir())
}

/// The dataset of `--edit-dataset`. An engine is loaded when a line needs it.
pub(crate) struct CliStreets {
    paths: WorkspacePaths,
    dataset_id: String,
    profiles: BTreeMap<String, (ProfileDocument, OnceLock<Arc<PreparedRoutingEngine>>)>,
}

impl EditStreetArgs {
    pub(crate) fn open(&self, paths: &WorkspacePaths) -> Result<Option<CliStreets>> {
        let Some(dataset_id) = &self.edit_dataset else {
            return Ok(None);
        };
        let mut profiles = BTreeMap::new();
        for path in &self.edit_profile {
            let profile = load_profile(path)
                .with_context(|| format!("loading profile {}", path.display()))?;
            profiles.insert(profile.profile.id.clone(), (profile, OnceLock::new()));
        }
        Ok(Some(CliStreets {
            paths: paths.clone(),
            dataset_id: dataset_id.clone(),
            profiles,
        }))
    }
}

impl StreetHost for CliStreets {
    fn dataset_id(&self) -> &str {
        &self.dataset_id
    }

    fn engine(&self, profile_id: &str) -> Result<Arc<PreparedRoutingEngine>> {
        let (profile, engine) = self
            .profiles
            .get(profile_id)
            .with_context(|| format!("profile '{profile_id}' is not among the --edit-profile"))?;
        if let Some(engine) = engine.get() {
            return Ok(Arc::clone(engine));
        }
        let loaded = load_transfer_routing_engine(&self.paths, &self.dataset_id, profile)?;
        Ok(Arc::clone(engine.get_or_init(|| Arc::new(loaded))))
    }
}

/// Edits that are ready for the network of an analysis.
pub(crate) struct ReadyEdits {
    pub(crate) prepared: Arc<PreparedEdits>,
    pub(crate) walks: Option<Arc<AddedStopWalks>>,
    pub(crate) brief: EditBrief,
    pub(crate) notes: Vec<String>,
}

/// Prepares the edits of an analysis. `modes` are those of its requests: a
/// transfer profile needs walks to the new stops.
pub(crate) fn ready_edits(
    host: &EditHost,
    edits: &[ChosenEdit],
    routers: &[Arc<PreparedTransitRouter>],
    modes: Option<&TransitModeOptions>,
    streets: Option<&dyn StreetHost>,
) -> Result<ReadyEdits> {
    let prepared = host.prepare(edits, routers, streets)?;
    let brief = prepared.brief.clone();
    let mut notes = brief.notes();
    let mut walks = None;
    let transfers = modes.and_then(|modes| Some((modes, modes.transfer_profile_id.as_ref()?)));
    if let Some((modes, profile_id)) = transfers {
        let routed = streets
            .context("give the dataset of the transfer profile")
            .and_then(|streets| Ok((streets.dataset_id(), streets.engine(profile_id)?)));
        match routed {
            Ok((dataset_id, engine)) => {
                let options = TransitTransferBuildOptions {
                    dataset_id: dataset_id.to_owned(),
                    profile_id: profile_id.clone(),
                    max_transfer_distance_m: modes.max_transfer_distance_m,
                    ..TransitTransferBuildOptions::default()
                };
                walks = host.walks(&prepared, &options, |stops| {
                    BoundStopTransferEstimator::new(engine, stops)
                })?;
            }
            Err(error) => notes.push(format!(
                "the stops that edits add have no transfers: {error:#}"
            )),
        }
    }
    Ok(ReadyEdits {
        prepared,
        walks,
        brief,
        notes,
    })
}

// --- transit edit -----------------------------------------------------------

#[derive(Subcommand, Debug)]
pub(crate) enum EditCommand {
    /// Store an edit document as the next version of the edit.
    Save(EditSaveArgs),
    /// List the stored edits.
    List,
    /// Print the document of a stored edit.
    Show {
        /// Edit, as `<edit>[@<version>]`.
        edit: String,
    },
    /// Remove a stored edit with all its versions.
    Remove {
        /// Id of the edit.
        edit: String,
    },
    /// Apply edits and show what each change does, conflicts between the
    /// edits, and what the feeds no longer have.
    Check(EditCheckArgs),
    /// Compare vehicles, vehicle kilometres and vehicle hours before and
    /// after the edits.
    Fleet(EditFleetArgs),
    /// Write a feed with its edits as a GTFS zip file, or the changes only.
    Export(EditExportArgs),
    /// Store a feed with its edits as a feed of its own.
    ///
    /// Analyses do not need this step: `--edit` uses an edit as it is.
    Build(EditBuildArgs),
    /// Find the ways of new lines that follow streets or rail, and write them
    /// into the document.
    Fill(EditFillArgs),
    /// Make an edit from two imported feeds: the base and a changed one.
    Compare(EditCompareArgs),
    /// Turn a GTFS scenario of the console into an edit.
    FromScenario {
        /// Scenario document (JSON).
        scenario: PathBuf,
        /// Edit file to write.
        #[arg(long)]
        out: PathBuf,
    },
    /// Read the rail tracks of a dataset, for lines that follow rail.
    Tracks {
        /// Id of an imported dataset.
        dataset: String,
    },
}

#[derive(Args, Debug)]
pub(crate) struct EditSaveArgs {
    /// Edit document (JSON).
    file: PathBuf,
    /// Id of the edit, in place of the one in the document.
    #[arg(long)]
    id: Option<String>,
    /// Version that must be the stored one; 0 for a new edit.
    #[arg(long, value_name = "VERSION")]
    expected_version: Option<u32>,
}

/// The edits of a command, and their feeds.
#[derive(Args, Debug)]
pub(crate) struct StackArgs {
    /// Edits from the lowest to the highest, as
    /// `<edit>[@<version>][:<variant>]` or `<file>.json[:<variant>]`.
    #[arg(required = true, value_name = "EDIT")]
    edits: Vec<String>,
    /// Feed to edit, as in the analyses; repeatable [default: the feeds that
    /// the edit was made for].
    #[arg(long, value_name = "FEED", conflicts_with = "feed_set")]
    feed: Vec<String>,
    /// Name of a feed set in place of `--feed`.
    #[arg(long, value_name = "SET")]
    feed_set: Option<String>,
    #[command(flatten)]
    streets: EditStreetArgs,
    #[command(flatten)]
    offline: OfflineArgs,
}

#[derive(Args, Debug)]
pub(crate) struct EditCheckArgs {
    #[command(flatten)]
    stack: StackArgs,
    /// Write the report here (JSON).
    #[arg(long, value_name = "FILE")]
    json: Option<PathBuf>,
    /// Write the changed lines and stops here (GeoJSON).
    #[arg(long, value_name = "FILE")]
    map: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub(crate) struct EditFleetArgs {
    #[command(flatten)]
    stack: StackArgs,
    /// Day to show [default: the one that needs the most vehicles].
    #[arg(long, value_name = "YYYY-MM-DD")]
    date: Option<String>,
    /// Seconds between the arrival of a vehicle and its next trip
    /// [default: 300].
    #[arg(long, value_name = "SECONDS")]
    layover_s: Option<u32>,
    /// Count the routes that the edits do not change too.
    #[arg(long)]
    all_routes: bool,
    /// Write the report here (JSON), with the figures of every day.
    #[arg(long, value_name = "FILE")]
    json: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum ContentArg {
    /// The whole feed with the edits.
    Full,
    /// New and changed trips, the list of removed trips and the documents.
    Changes,
}

#[derive(Args, Debug)]
pub(crate) struct EditExportArgs {
    #[command(flatten)]
    stack: StackArgs,
    /// GTFS zip file to write.
    #[arg(long)]
    out: PathBuf,
    /// What to write.
    #[arg(long, value_enum, default_value = "full")]
    content: ContentArg,
    /// Feed to write, when the edits are on several.
    #[arg(long, value_name = "FEED")]
    output_of: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct EditBuildArgs {
    #[command(flatten)]
    stack: StackArgs,
    /// Id of the new feed.
    #[arg(long, value_name = "FEED")]
    output_feed: String,
    /// Feed to build from, when the edits are on several.
    #[arg(long, value_name = "FEED")]
    output_of: Option<String>,
    /// Text that describes the new feed.
    #[arg(long)]
    label: Option<String>,
}

#[derive(Args, Debug)]
pub(crate) struct EditFillArgs {
    /// Edit document (JSON).
    file: PathBuf,
    /// Edit below this one, as in the analyses; repeatable.
    #[arg(long, value_name = "EDIT")]
    below: Vec<String>,
    /// Feed to edit [default: the feeds that the edit was made for].
    #[arg(long, value_name = "FEED")]
    feed: Vec<String>,
    #[command(flatten)]
    streets: EditStreetArgs,
    #[command(flatten)]
    offline: OfflineArgs,
    /// File to write [default: the same file].
    #[arg(long)]
    out: Option<PathBuf>,
}

#[derive(Args, Debug)]
pub(crate) struct EditCompareArgs {
    /// Id of the base feed.
    base: String,
    /// Id of the changed feed.
    changed: String,
    /// Edit file to write.
    #[arg(long)]
    out: PathBuf,
    /// Id of the edit.
    #[arg(long, default_value = "")]
    id: String,
    /// Compare only this route; repeatable.
    #[arg(long, value_name = "ROUTE")]
    route: Vec<String>,
    /// Keep the routes that the changed feed does not have, for a feed with
    /// the changed lines only.
    #[arg(long)]
    keep_missing_routes: bool,
    /// Leave out the geometry of changed trips.
    #[arg(long)]
    without_paths: bool,
}

/// Edits with their feeds, as a command names them.
struct Stack {
    host: EditHost,
    edits: Vec<ChosenEdit>,
    routers: Vec<Arc<PreparedTransitRouter>>,
    streets: Option<CliStreets>,
}

fn routers_of(
    paths: &WorkspacePaths,
    selection: &FeedSelection,
    offline: OfflineArgs,
) -> Result<Vec<Arc<PreparedTransitRouter>>> {
    let store = NetworkStore::new(paths.transit_networks_dir());
    let ids = selection.resolve(
        |set| store.feeds_of_set(set),
        |name| offline.resolve_stored_all(paths, name),
    )?;
    ids.iter()
        .map(|feed_id| {
            prepare_registered_transit_router(&read_transit_manifest(paths, feed_id)?)?
                .connections(EDITS)
                .cloned()
        })
        .collect()
}

impl StackArgs {
    fn open(&self, paths: &WorkspacePaths) -> Result<Stack> {
        let host = edit_host(paths);
        let uses = self.edits.iter().map(|raw| edit_use(raw));
        let edits = host.store.choose(&uses.collect::<Result<Vec<_>>>()?)?;
        let named = FeedSelection {
            feed_ids: self.feed.clone(),
            feed_set: self.feed_set.clone(),
            ..FeedSelection::default()
        };
        let selection = unchosen_feeds(&named, &edits).unwrap_or(named);
        Ok(Stack {
            routers: routers_of(paths, &selection, self.offline)?,
            streets: self.streets.open(paths)?,
            host,
            edits,
        })
    }
}

impl Stack {
    fn streets(&self) -> Option<&dyn StreetHost> {
        self.streets.as_ref().map(|streets| streets as _)
    }

    fn apply(&self) -> Result<EditedFeeds> {
        self.host.apply(&self.edits, &self.routers, self.streets())
    }

    fn feed_id(&self, named: Option<&str>) -> Result<String> {
        let ids = self.routers.iter().map(|router| &router.bundle().feed_id);
        match (named, ids.collect::<Vec<_>>().as_slice()) {
            (Some(named), _) => Ok(named.to_owned()),
            (None, [only]) => Ok((*only).clone()),
            (None, _) => bail!("the edits are on several feeds; name one with --output-of"),
        }
    }

    fn names(&self) -> String {
        let names = self.edits.iter().map(|chosen| {
            let mut name = match chosen.edit.edit_id.as_str() {
                "" => "an unnamed edit".to_owned(),
                id => id.to_owned(),
            };
            if chosen.edit.version > 0 {
                name.push_str(&format!("@{}", chosen.edit.version));
            }
            if let Some(variant) = &chosen.variant {
                name.push_str(&format!(":{variant}"));
            }
            name
        });
        names.collect::<Vec<_>>().join(" + ")
    }
}

/// Prints the conflicts and issues of a report as warnings.
pub(crate) fn warn_notes(notes: &[String]) {
    for note in notes {
        eprintln!("warning: {note}");
    }
}

fn write_document(path: &Path, edit: &TransitEdit) -> Result<()> {
    write_json(path, edit)
}

fn read_document(path: &Path) -> Result<TransitEdit> {
    let raw = fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
    TransitEdit::parse(&raw).with_context(|| format!("edit {}", path.display()))
}

pub(crate) fn edit(paths: &WorkspacePaths, command: EditCommand) -> Result<()> {
    match command {
        EditCommand::Save(args) => save(paths, args),
        EditCommand::List => {
            for edit in edit_host(paths).store.list()? {
                let variants = edit.variants.iter().map(|variant| &*variant.variant_id);
                println!(
                    "{}@{}\t{}\t{}\t{}",
                    edit.edit_id,
                    edit.version,
                    variants.collect::<Vec<_>>().join(","),
                    edit.feed_set.unwrap_or_else(|| edit.feed_ids.join(",")),
                    edit.label
                );
            }
            Ok(())
        }
        EditCommand::Show { edit } => {
            let uses = [edit_use(&edit)?];
            // The variant does not matter for the document.
            let uses = uses.map(|mut chosen| {
                chosen.variant = None;
                chosen
            });
            let source = &uses[0].source;
            let document = match source {
                netweevil_transit_network::EditSource::Stored { edit_id, version } => {
                    edit_host(paths)
                        .store
                        .get(edit_id, *version)?
                        .with_context(|| format!("there is no edit '{edit}'"))?
                }
                netweevil_transit_network::EditSource::Inline(value) => {
                    TransitEdit::from_value(value)?
                }
            };
            println!("{}", serde_json::to_string_pretty(&document)?);
            Ok(())
        }
        EditCommand::Remove { edit } => {
            ensure!(
                edit_host(paths).store.delete(&edit)?,
                "there is no edit '{edit}'"
            );
            println!("removed edit '{edit}'");
            Ok(())
        }
        EditCommand::Check(args) => check(paths, args),
        EditCommand::Fleet(args) => fleet(paths, args),
        EditCommand::Export(args) => export(paths, args),
        EditCommand::Build(args) => build(paths, args),
        EditCommand::Fill(args) => fill(paths, args),
        EditCommand::Compare(args) => compare(paths, args),
        EditCommand::FromScenario { scenario, out } => {
            let scenario: GtfsScenario = netweevil_persist::read_json(&scenario)?;
            let base = scenario.base_feed_id.as_deref().map(|feed_id| {
                prepare_registered_transit_router(&read_transit_manifest(paths, feed_id)?)?
                    .connections(EDITS)
                    .cloned()
            });
            let edit = TransitEdit::from_scenario(&scenario, base.transpose()?.as_deref())?;
            write_document(&out, &edit)?;
            println!(
                "edit '{}' with {} changes written to {}",
                edit.edit_id,
                edit.changes.len(),
                out.display()
            );
            Ok(())
        }
        EditCommand::Tracks { dataset } => {
            let manifest = read_dataset_manifest(paths, &dataset)
                .with_context(|| format!("reading dataset manifest for '{dataset}'"))?;
            let tracks = TrackNetwork::from_osm(manifest.source_path.as_ref())?;
            let path = edit_host(paths).write_tracks(&dataset, &tracks)?;
            println!(
                "{} track points written to {}",
                tracks.point_count(),
                path.display()
            );
            Ok(())
        }
    }
}

fn save(paths: &WorkspacePaths, args: EditSaveArgs) -> Result<()> {
    let mut edit = read_document(&args.file)?;
    if let Some(id) = args.id {
        edit.edit_id = id;
    }
    ensure!(
        !edit.edit_id.is_empty(),
        "the document has no edit_id; give one with --id"
    );
    let base = FeedSelection {
        feed_ids: edit.base.feed_ids.clone(),
        feed_set: edit.base.feed_set.clone(),
        ..FeedSelection::default()
    };
    if base.feed_ids.is_empty() && base.feed_set.is_none() {
        eprintln!("note: the document names no feeds in `base`; a command has to name them");
    } else {
        // With the names of its routes and stops an edit finds them in a
        // newer import. Without the feeds it is stored as it is.
        match routers_of(paths, &base, OfflineArgs { offline: true }) {
            Ok(routers) => edit.record_base(&routers)?,
            Err(error) => eprintln!("note: the base feeds are not read: {error:#}"),
        }
    }
    let stored = edit_host(paths).store.put(edit, args.expected_version)?;
    let state = match stored.is_new_version {
        true => "stored",
        false => "is the same as",
    };
    println!(
        "{state} edit '{}@{}'",
        stored.edit.edit_id, stored.edit.version
    );
    Ok(())
}

fn print_report(report: &EditReport) {
    println!("edit\tchange\top\tchanged\tadded\tremoved\troutes");
    for change in &report.changes {
        let routes = match change.route_ids.len() {
            0..=5 => change.route_ids.join(","),
            count => format!("{count} or more"),
        };
        println!(
            "{}\t{}\t{}\t{}\t{}\t{}\t{routes}",
            change.edit_id,
            change.change,
            change.op,
            change.changed_runs,
            change.added_runs,
            change.removed_runs
        );
    }
    for edit in report.edits.iter().filter(|edit| edit.base_changed) {
        println!(
            "edit '{}' was made for another import of its feeds",
            edit.edit_id
        );
    }
    for conflict in &report.conflicts {
        println!(
            "conflict: edit '{}', change '{}': {}",
            conflict.edit_id, conflict.change, conflict.message
        );
    }
    for issue in &report.issues {
        let severity = match issue.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
            Severity::Info => "note",
        };
        let change = match &issue.change {
            Some(change) => format!(", change '{change}'"),
            None => String::new(),
        };
        println!(
            "{severity}: edit '{}'{change}: {}",
            issue.edit_id, issue.message
        );
    }
}

fn check(paths: &WorkspacePaths, args: EditCheckArgs) -> Result<()> {
    let stack = args.stack.open(paths)?;
    let mut edited = stack.apply()?;
    edited.overlays()?;
    print_report(edited.report());
    if let Some(path) = args.json {
        write_json(&path, edited.report())?;
        println!("report written to {}", path.display());
    }
    if let Some(path) = args.map {
        write_json(&path, &edited.geojson())?;
        println!("map written to {}", path.display());
    }
    Ok(())
}

fn fleet(paths: &WorkspacePaths, args: EditFleetArgs) -> Result<()> {
    let stack = args.stack.open(paths)?;
    let edited = stack.apply()?;
    warn_notes(&edited.report().brief().notes());
    let report = edited.fleet(&FleetOptions {
        date: args.date,
        layover_s: args.layover_s,
        all_routes: args.all_routes,
    })?;
    println!("{}, {} s between trips", report.date, report.layover_s);
    println!("route\tname\ttrips\tvehicles\tunder way\tvehicle km\tempty km\tvehicle hours");
    let pair = |before: FleetFigures, after: FleetFigures| {
        format!(
            "{} -> {}\t{} -> {}\t{} -> {}\t{:.0} -> {:.0}\t{:.0} -> {:.0}\t{:.1} -> {:.1}",
            before.trip_count,
            after.trip_count,
            before.vehicle_count,
            after.vehicle_count,
            before.trips_at_peak,
            after.trips_at_peak,
            before.vehicle_km,
            after.vehicle_km,
            before.empty_km,
            after.empty_km,
            before.vehicle_hours,
            after.vehicle_hours
        )
    };
    for route in &report.routes {
        println!(
            "{}\t{}\t{}",
            route.route_id,
            route.short_name,
            pair(route.before, route.after)
        );
    }
    println!("all\t\t{}", pair(report.before, report.after));
    if let Some(path) = args.json {
        write_json(&path, &report)?;
        println!("report written to {}", path.display());
    }
    Ok(())
}

fn export(paths: &WorkspacePaths, args: EditExportArgs) -> Result<()> {
    let stack = args.stack.open(paths)?;
    let edited = stack.apply()?;
    warn_notes(&edited.report().brief().notes());
    let feed_id = stack.feed_id(args.output_of.as_deref())?;
    let content = match args.content {
        ContentArg::Full => ExportContent::Full,
        ContentArg::Changes => ExportContent::Changes,
    };
    let documents = stack.edits.iter().map(|chosen| &chosen.edit);
    let file =
        fs::File::create(&args.out).with_context(|| format!("creating {}", args.out.display()))?;
    let mut file = BufWriter::new(file);
    let summary =
        edited.write_gtfs(&feed_id, content, &documents.collect::<Vec<_>>(), &mut file)?;
    file.flush()
        .with_context(|| format!("writing {}", args.out.display()))?;
    for part in &summary.left_out {
        eprintln!("note: not in the file: {part}");
    }
    println!(
        "{} trips on {} routes with {} stops written to {}",
        summary.trip_count,
        summary.route_count,
        summary.stop_count,
        args.out.display()
    );
    Ok(())
}

/// How the manifest of a built feed starts, to tell it from an import.
const BUILT: &str = "edits:";

fn build(paths: &WorkspacePaths, args: EditBuildArgs) -> Result<()> {
    let output = args.output_feed;
    ensure!(
        !output.is_empty()
            && output
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-')),
        "--output-feed '{output}' needs letters, digits, '_' and '-'"
    );
    if let Ok(before) = read_transit_manifest(paths, &output) {
        ensure!(
            before.source_path.starts_with(BUILT),
            "feed '{output}' exists and was not built from edits; choose another --output-feed"
        );
    }
    let stack = args.stack.open(paths)?;
    let feed_id = stack.feed_id(args.output_of.as_deref())?;
    let mut edited = stack.apply()?;
    warn_notes(&edited.report().brief().notes());
    let bundle = edited.build(&feed_id, &output)?;
    let names = stack.names();
    let summary = transit_import_summary(&bundle);
    let bundle_path = paths
        .transit_bundles_dir
        .join(format!("transit-{output}.bin"));
    write_transit_bundle(&bundle_path, &bundle)?;
    let manifest = TransitFeedManifest {
        feed_id: output.clone(),
        label: args
            .label
            .unwrap_or_else(|| format!("{feed_id} with {names}")),
        source_path: format!("{BUILT}{names} on {feed_id}"),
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
    write_json(
        paths.transit_feeds_dir.join(format!("{output}.json")),
        &manifest,
    )?;
    println!(
        "built feed '{output}' with {} stops, {} routes, {} trips",
        manifest.stop_count, manifest.route_count, manifest.trip_count
    );
    Ok(())
}

fn fill(paths: &WorkspacePaths, args: EditFillArgs) -> Result<()> {
    let mut edit = read_document(&args.file)?;
    let host = edit_host(paths);
    let uses = args.below.iter().map(|raw| edit_use(raw));
    let below = host.store.choose(&uses.collect::<Result<Vec<_>>>()?)?;
    let named = FeedSelection {
        feed_ids: args.feed.clone(),
        ..FeedSelection::default()
    };
    let own = ChosenEdit {
        edit: edit.clone(),
        variant: None,
    };
    let selection = unchosen_feeds(&named, &[own]).unwrap_or(named);
    let routers = routers_of(paths, &selection, args.offline)?;
    let streets = args.streets.open(paths)?;
    let streets = streets
        .as_ref()
        .context("give the dataset with --edit-dataset")?;
    let filled = host.with_finder(Some(streets), |finder| {
        let finder = finder.context("no dataset is loaded")?;
        edit.fill_ways(&layers(&below), &routers, finder)
    })?;
    for issue in &filled.issues {
        eprintln!("warning: {}", issue.message);
    }
    let out = args.out.unwrap_or(args.file);
    write_document(&out, &edit)?;
    println!(
        "{} ways with {:.1} km written to {}",
        filled.way_count,
        filled.length_m / 1_000.0,
        out.display()
    );
    Ok(())
}

fn compare(paths: &WorkspacePaths, args: EditCompareArgs) -> Result<()> {
    let router = |feed_id: &str| {
        prepare_registered_transit_router(&read_transit_manifest(paths, feed_id)?)?
            .connections(EDITS)
            .cloned()
    };
    let options = CompareOptions {
        route_ids: args.route,
        keep_missing_routes: args.keep_missing_routes,
        without_paths: args.without_paths,
    };
    let (mut edit, summary) =
        edit_from_feeds(&router(&args.base)?, &router(&args.changed)?, &options)?;
    edit.edit_id = args.id;
    edit.validate()?;
    write_document(&args.out, &edit)?;
    if let (Some(first), Some(last)) = (&summary.first_date, &summary.last_date) {
        println!("compared {first} to {last}");
    }
    println!(
        "{} departures are the same, {} added, {} removed; {} changes written to {}",
        summary.same_runs,
        summary.added_runs,
        summary.removed_runs,
        edit.changes.len(),
        args.out.display()
    );
    Ok(())
}
