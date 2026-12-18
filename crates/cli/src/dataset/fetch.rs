//! `netweevil dataset fetch`: download an OSM extract from Geofabrik (or any
//! `.osm.pbf` URL) with resume and md5 verification, then optionally import it.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow, bail};
use clap::Args;
use netweevil_fetch::{
    FetchStatus, HttpTransport, NativeTransport, Timeouts, fetch_file, fetch_text,
    file_name_from_url,
};
use netweevil_persist::WorkspacePaths;
use serde::Deserialize;

use super::{DatasetImportArgs, dataset_import};

const GEOFABRIK_BASE: &str = "https://download.geofabrik.de";
const GEOFABRIK_INDEX: &str = "https://download.geofabrik.de/index-v1-nogeom.json";
/// Top-level Geofabrik regions; a slash path starting with one of these maps
/// straight to a download URL.
const GEOFABRIK_ROOTS: &[&str] = &[
    "africa",
    "antarctica",
    "asia",
    "australia-oceania",
    "central-america",
    "europe",
    "north-america",
    "russia",
    "south-america",
];
const USER_AGENT: &str = concat!("netweevil/", env!("CARGO_PKG_VERSION"));

#[derive(Args, Debug)]
#[command(group(
    clap::ArgGroup::new("target").required(true).args(["region", "url", "list"])
))]
pub(crate) struct DatasetFetchArgs {
    /// Geofabrik region: a path such as `europe/netherlands` or
    /// `europe/germany/berlin`, or a region id or name such as `netherlands`
    /// looked up in the Geofabrik index.
    #[arg(conflicts_with_all = ["url", "list"])]
    region: Option<String>,
    /// Direct `.osm.pbf` URL to download instead of a Geofabrik region.
    #[arg(long, conflicts_with = "list")]
    url: Option<String>,
    /// Print the Geofabrik region ids (id, name, parent), optionally
    /// filtered by a substring of the id or name.
    #[arg(long, value_name = "FILTER", num_args = 0..=1, default_missing_value = "")]
    list: Option<String>,
    /// Directory for the downloaded file.
    #[arg(long, default_value = "datasets")]
    out: PathBuf,
    /// Import the downloaded file as a dataset.
    #[arg(long, conflicts_with = "list")]
    import: bool,
    /// Id of the imported dataset; derived from the region or file name when
    /// omitted.
    #[arg(long, requires = "import")]
    name: Option<String>,
    /// Download again even when the local file is current.
    #[arg(long, conflicts_with = "list")]
    force: bool,
}

pub(crate) fn dataset_fetch(paths: &WorkspacePaths, args: DatasetFetchArgs) -> Result<()> {
    let transport = http_transport();
    if let Some(filter) = args.list.as_deref() {
        let regions = load_index(&transport)?;
        for region in filter_regions(&regions, filter) {
            println!(
                "{}\t{}\t{}",
                region.id,
                region.name,
                region.parent.as_deref().unwrap_or("")
            );
        }
        return Ok(());
    }

    let target = match (&args.region, &args.url) {
        (_, Some(url)) => FetchTarget::from_url(url)?,
        (Some(region), None) => {
            let query = region.trim().trim_matches('/').to_ascii_lowercase();
            if is_region_path(&query) {
                FetchTarget::from_region_path(&query)
            } else {
                resolve_region_name(&load_index(&transport)?, &query)?
            }
        }
        (None, None) => bail!("give a region, --url or --list"),
    };

    let outcome = fetch_file(&transport, &target.url, &args.out, args.force, true)?;
    match outcome.status {
        FetchStatus::Current => eprintln!("{} is current", outcome.path.display()),
        FetchStatus::Downloaded => eprintln!("downloaded {}", outcome.path.display()),
    }
    println!("{}", outcome.path.display());

    if args.import {
        let name = args.name.unwrap_or(target.dataset_name);
        dataset_import(
            paths,
            DatasetImportArgs {
                sources: vec![outcome.path],
                name,
                format: None,
                mapping: None,
                admin_boundaries: None,
                dem: None,
                dem_crs: None,
                dem_vertical_datum: None,
                compact: None,
                tolerance_m: netweevil_ingest::DEFAULT_COMPACTION_TOLERANCE_M,
                skip_memory_check: false,
                road_classes: Vec::new(),
            },
        )?;
    }
    Ok(())
}

fn http_transport() -> NativeTransport {
    NativeTransport::new(USER_AGENT, Timeouts::default())
}

/// What to download and the default dataset id for it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct FetchTarget {
    url: String,
    dataset_name: String,
}

impl FetchTarget {
    fn from_region_path(path: &str) -> Self {
        Self {
            url: region_path_url(path),
            dataset_name: last_segment(path).to_string(),
        }
    }

    fn from_url(url: &str) -> Result<Self> {
        let file = file_name_from_url(url)?;
        Ok(Self {
            url: url.to_string(),
            dataset_name: dataset_name_from_file(&file),
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
struct RegionIndex {
    features: Vec<RegionFeature>,
}

#[derive(Debug, Clone, Deserialize)]
struct RegionFeature {
    properties: Region,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
struct Region {
    id: String,
    name: String,
    #[serde(default)]
    parent: Option<String>,
    urls: RegionUrls,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
struct RegionUrls {
    #[serde(default)]
    pbf: Option<String>,
}

fn load_index(transport: &dyn HttpTransport) -> Result<Vec<Region>> {
    let (status, text) = fetch_text(transport, GEOFABRIK_INDEX, 64 << 20)?;
    if status != 200 {
        bail!("{GEOFABRIK_INDEX} returned HTTP {status}");
    }
    parse_index(&text)
}

fn parse_index(text: &str) -> Result<Vec<Region>> {
    let index: RegionIndex =
        serde_json::from_str(text).context("parsing the Geofabrik region index")?;
    Ok(index
        .features
        .into_iter()
        .map(|feature| feature.properties)
        .collect())
}

/// A slash path under a top-level Geofabrik region, or a top-level region
/// itself, resolves without the index.
fn is_region_path(query: &str) -> bool {
    let root = query.split('/').next().unwrap_or_default();
    GEOFABRIK_ROOTS.contains(&root) && (query.contains('/') || query == root)
}

fn region_path_url(path: &str) -> String {
    format!("{GEOFABRIK_BASE}/{path}-latest.osm.pbf")
}

fn last_segment(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn normalized_name(name: &str) -> String {
    name.trim().to_ascii_lowercase().replace(' ', "-")
}

fn region_matches(region: &Region, query: &str) -> bool {
    region.id == query
        || region.name.to_ascii_lowercase() == query
        || normalized_name(&region.name) == query
}

fn resolve_region_name(regions: &[Region], query: &str) -> Result<FetchTarget> {
    let query = query.trim().to_ascii_lowercase();
    let matches = regions
        .iter()
        .filter(|region| region_matches(region, &query))
        .collect::<Vec<_>>();
    match matches.as_slice() {
        [region] => {
            let url = region
                .urls
                .pbf
                .clone()
                .ok_or_else(|| anyhow!("region '{}' has no .osm.pbf download", region.id))?;
            Ok(FetchTarget {
                url,
                dataset_name: last_segment(&region.id).to_string(),
            })
        }
        [] => {
            let suggestions = closest_regions(regions, &query, 5);
            if suggestions.is_empty() {
                bail!("unknown region '{query}'");
            }
            bail!(
                "unknown region '{query}'; closest matches: {}",
                describe_regions(&suggestions)
            )
        }
        several => bail!(
            "region '{query}' is ambiguous; use one of: {}",
            describe_regions(several)
        ),
    }
}

fn describe_regions(regions: &[&Region]) -> String {
    regions
        .iter()
        .map(|region| match region.parent.as_deref() {
            Some(parent) => format!("{} ({}, in {parent})", region.id, region.name),
            None => format!("{} ({})", region.id, region.name),
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// Regions ranked by substring match first, then by edit distance of the id
/// or name to the query.
fn closest_regions<'a>(regions: &'a [Region], query: &str, limit: usize) -> Vec<&'a Region> {
    let mut scored = regions
        .iter()
        .map(|region| {
            let name = normalized_name(&region.name);
            let contains = region.id.contains(query) || name.contains(query);
            let distance = edit_distance(&region.id, query)
                .min(edit_distance(last_segment(&region.id), query))
                .min(edit_distance(&name, query));
            (!contains, distance, region)
        })
        .filter(|(not_contains, distance, _)| {
            !*not_contains || *distance <= query.chars().count().div_ceil(3).max(2)
        })
        .collect::<Vec<_>>();
    scored.sort_by(|a, b| (a.0, a.1, &a.2.id).cmp(&(b.0, b.1, &b.2.id)));
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, region)| region)
        .collect()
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

fn filter_regions<'a>(regions: &'a [Region], filter: &str) -> Vec<&'a Region> {
    let filter = filter.trim().to_ascii_lowercase();
    let mut selected = regions
        .iter()
        .filter(|region| {
            filter.is_empty()
                || region.id.contains(&filter)
                || region.name.to_ascii_lowercase().contains(&filter)
        })
        .collect::<Vec<_>>();
    selected.sort_by(|a, b| a.id.cmp(&b.id));
    selected
}

fn dataset_name_from_file(file: &str) -> String {
    let stem = file
        .strip_suffix(".osm.pbf")
        .or_else(|| file.strip_suffix(".pbf"))
        .unwrap_or(file);
    stem.strip_suffix("-latest").unwrap_or(stem).to_string()
}

#[cfg(test)]
mod tests;
