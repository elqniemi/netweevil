//! `analyze resilient-route`, `analyze bottlenecks` and `analyze structures`:
//! routes with closures and certainty scores, the sweep that closes each
//! bridge and tunnel of a route, and the inventory of structures.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::Args;
use netweevil_persist::WorkspacePaths;
use netweevil_profile::load_profile;
use netweevil_query::{
    BottleneckRequest, CertaintyOptions, ClosurePoint, ClosureSet, ResilienceContext,
    ResilienceRouteRequest, StructuresRequest, bottlenecks_csv, bottlenecks_geojson,
    execute_bottlenecks, execute_resilience_route, execute_structures, read_request_document,
    read_score_entries, resilience_routes_geojson, structures_geojson,
};

use super::{load_edge_name_bundle, prepared_engine};

/// The dataset and the profile of a command.
#[derive(Args, Debug)]
pub(crate) struct NetworkArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
}

/// Closures and scores from the command line. They add to those of the
/// request file.
#[derive(Args, Debug)]
pub(crate) struct OverlayArgs {
    /// Close a road: `structure:<id>`, `way:<OSM way id>`, `name:<road name
    /// or number>` or `point:<lon>,<lat>[,<radius m>]`. Repeat it for more.
    #[arg(long = "close", value_name = "SPEC")]
    close: Vec<String>,
    /// File with a closure set (JSON or YAML), as the `closures` field of a
    /// request.
    #[arg(long, value_name = "FILE")]
    closures: Option<PathBuf>,
    /// File with certainty scores: JSON (a list of entries) or CSV with a
    /// `score` column and `way_id`, `structure_id`, `name` or `lon` and
    /// `lat`.
    #[arg(long, value_name = "FILE")]
    scores: Option<PathBuf>,
    /// Cost (seconds for a fastest profile) that a route accepts to avoid
    /// halving its certainty.
    #[arg(long, value_name = "SECONDS")]
    time_per_halving: Option<f64>,
    /// Do not use ways with a score below this value.
    #[arg(long, value_name = "SCORE")]
    min_score: Option<f64>,
    /// Score of a way without an entry.
    #[arg(long, value_name = "SCORE")]
    default_score: Option<f64>,
}

impl OverlayArgs {
    fn apply(
        &self,
        closures: &mut ClosureSet,
        certainty: &mut Option<CertaintyOptions>,
    ) -> Result<()> {
        if let Some(path) = &self.closures {
            let set: ClosureSet = read_request_document(path, "closure set")?;
            closures.merge(&set);
        }
        for spec in &self.close {
            let mut set = ClosureSet::default();
            parse_close(spec, &mut set)?;
            closures.merge(&set);
        }
        if let Some(path) = &self.scores {
            certainty
                .get_or_insert_with(CertaintyOptions::default)
                .scores
                .extend(read_score_entries(path)?);
        }
        if self.time_per_halving.is_some()
            || self.min_score.is_some()
            || self.default_score.is_some()
        {
            let options = certainty.get_or_insert_with(CertaintyOptions::default);
            if let Some(value) = self.time_per_halving {
                options.time_per_halving_s = value;
            }
            if let Some(value) = self.min_score {
                options.min_score = Some(value);
            }
            if let Some(value) = self.default_score {
                options.default_score = value;
            }
        }
        Ok(())
    }
}

/// Reads one `--close` value into `set`.
fn parse_close(spec: &str, set: &mut ClosureSet) -> Result<()> {
    let (kind, value) = spec.split_once(':').with_context(|| {
        format!("--close `{spec}`: write `structure:<id>`, `way:<id>`, `name:<text>` or `point:<lon>,<lat>`")
    })?;
    match kind {
        "structure" => set.structure_ids.push(value.to_string()),
        "way" => set.way_ids.push(
            value
                .parse()
                .with_context(|| format!("--close `{spec}`: `{value}` is not a way id"))?,
        ),
        "name" => set.names.push(value.to_string()),
        "point" => {
            let numbers = value
                .split(',')
                .map(|part| part.trim().parse::<f64>())
                .collect::<Result<Vec<_>, _>>()
                .with_context(|| format!("--close `{spec}`: write `point:<lon>,<lat>`"))?;
            match numbers[..] {
                [lon, lat] => set.points.push(ClosurePoint {
                    lon,
                    lat,
                    radius_m: 25.0,
                }),
                [lon, lat, radius_m] => set.points.push(ClosurePoint { lon, lat, radius_m }),
                _ => bail!("--close `{spec}`: write `point:<lon>,<lat>[,<radius m>]`"),
            }
        }
        other => bail!(
            "--close `{spec}`: `{other}` is not a kind of closure; use structure, way, name or point"
        ),
    }
    Ok(())
}

#[derive(Args, Debug)]
pub(crate) struct ResilientRouteArgs {
    #[command(flatten)]
    network: NetworkArgs,
    /// Request file (JSON or YAML).
    #[arg(long)]
    request: PathBuf,
    #[command(flatten)]
    overlay: OverlayArgs,
    /// Number of routes, the best one included. Replaces
    /// `alternatives.max_routes` of the request.
    #[arg(long, value_name = "N")]
    routes: Option<usize>,
    /// Result file: `.json` or `.geojson`. Repeat it for both. Without it
    /// the JSON result goes to stdout.
    #[arg(long)]
    out: Vec<PathBuf>,
}

#[derive(Args, Debug)]
pub(crate) struct BottlenecksArgs {
    #[command(flatten)]
    network: NetworkArgs,
    /// Request file (JSON or YAML).
    #[arg(long)]
    request: PathBuf,
    #[command(flatten)]
    overlay: OverlayArgs,
    /// Result file: `.json`, `.csv` or `.geojson`. Repeat it for more than
    /// one. Without it the JSON result goes to stdout.
    #[arg(long)]
    out: Vec<PathBuf>,
}

#[derive(Args, Debug)]
pub(crate) struct StructuresArgs {
    #[command(flatten)]
    network: NetworkArgs,
    /// Request file (JSON or YAML). Without it: every structure of the
    /// network.
    #[arg(long)]
    request: Option<PathBuf>,
    #[command(flatten)]
    overlay: OverlayArgs,
    /// Result file: `.geojson` or `.json`. Repeat it for both. Without it
    /// the GeoJSON goes to stdout.
    #[arg(long)]
    out: Vec<PathBuf>,
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|extension| extension.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn write(path: &Path, what: &str, text: String) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
    }
    std::fs::write(path, text).with_context(|| format!("writing {}", path.display()))?;
    println!("{what} written to {}", path.display());
    Ok(())
}

/// Runs `analysis` on the engine of the command, with the names of the
/// dataset, and prints how long loading and the analysis took.
fn with_context<R>(
    paths: &WorkspacePaths,
    network: &NetworkArgs,
    analysis: impl FnOnce(&ResilienceContext<'_>) -> Result<R>,
) -> Result<R> {
    let started = Instant::now();
    let profile = load_profile(&network.profile)?;
    profile.validate()?;
    let (engine, _) = prepared_engine(paths, &network.dataset, &profile)?;
    let names = load_edge_name_bundle(paths, &network.dataset)?;
    let context = ResilienceContext::new(&engine, Some(&names));
    let loaded = Instant::now();
    let result = analysis(&context)?;
    eprintln!(
        "loaded the network in {:.2} s; the analysis took {:.2} s",
        (loaded - started).as_secs_f64(),
        loaded.elapsed().as_secs_f64()
    );
    Ok(result)
}

pub(crate) fn analyze_resilient_route(
    paths: &WorkspacePaths,
    args: ResilientRouteArgs,
) -> Result<()> {
    let mut request: ResilienceRouteRequest =
        read_request_document(&args.request, "resilient route request")?;
    args.overlay
        .apply(&mut request.closures, &mut request.certainty)?;
    if let Some(routes) = args.routes {
        request.alternatives.max_routes = routes;
    }
    let result = with_context(paths, &args.network, |context| {
        execute_resilience_route(context, &request)
    })?;
    for route in &result.routes {
        println!(
            "route {}: {:.1} km, {:.2} h, shares {:.0}% with an earlier route{}",
            route.rank,
            route.distance_m as f64 / 1000.0,
            route.travel_time_s / 3600.0,
            route.shared_share * 100.0,
            route.certainty.map_or(String::new(), |certainty| format!(
                ", certainty {certainty:.3}"
            )),
        );
    }
    if result.routes.is_empty() {
        println!("no route");
    }
    for warning in &result.warnings {
        eprintln!("warning: {warning}");
    }
    if args.out.is_empty() {
        println!("{}", serde_json::to_string_pretty(&result)?);
    }
    for out in &args.out {
        match extension(out).as_str() {
            "geojson" => write(
                out,
                "routes",
                serde_json::to_string(&resilience_routes_geojson(&result))?,
            )?,
            "json" => write(out, "route result", serde_json::to_string_pretty(&result)?)?,
            other => {
                bail!("--out: `.{other}` is not a format of this command; use .json or .geojson")
            }
        }
    }
    Ok(())
}

pub(crate) fn analyze_bottlenecks(paths: &WorkspacePaths, args: BottlenecksArgs) -> Result<()> {
    let mut request: BottleneckRequest =
        read_request_document(&args.request, "bottleneck request")?;
    args.overlay
        .apply(&mut request.closures, &mut request.certainty)?;
    for out in &args.out {
        if !matches!(extension(out).as_str(), "json" | "csv" | "geojson") {
            bail!("--out {}: use .json, .csv or .geojson", out.display());
        }
    }
    let result = with_context(paths, &args.network, |context| {
        execute_bottlenecks(context, &request)
    })?;
    println!(
        "{} pairs, {} rows, {} routes searched again in {:.1} s (baseline {:.1} s)",
        result.pairs.len(),
        result.rows.len(),
        result.rerun_count,
        result.timings.rerun_ms / 1000.0,
        result.timings.baseline_ms / 1000.0,
    );
    for pair in &result.pairs {
        match (&pair.worst_structure_id, pair.worst_extra_time_s) {
            (Some(id), Some(extra)) => println!(
                "pair {}: {} structures closed in turn, {} leave no route, worst {} (+{:.0} min)",
                pair.pair_id,
                pair.candidate_count,
                pair.no_route_count,
                id,
                extra / 60.0
            ),
            _ => println!(
                "pair {}: {} structures closed in turn, {} leave no route",
                pair.pair_id, pair.candidate_count, pair.no_route_count
            ),
        }
    }
    for warning in &result.warnings {
        eprintln!("warning: {warning}");
    }
    if args.out.is_empty() {
        println!("{}", serde_json::to_string_pretty(&result)?);
    }
    for out in &args.out {
        match extension(out).as_str() {
            "csv" => write(out, "bottleneck table", bottlenecks_csv(&result))?,
            "geojson" => write(
                out,
                "bottleneck features",
                serde_json::to_string(&bottlenecks_geojson(&result))?,
            )?,
            _ => write(
                out,
                "bottleneck result",
                serde_json::to_string_pretty(&result)?,
            )?,
        }
    }
    Ok(())
}

pub(crate) fn analyze_structures(paths: &WorkspacePaths, args: StructuresArgs) -> Result<()> {
    let mut request: StructuresRequest = match &args.request {
        Some(path) => read_request_document(path, "structures request")?,
        None => StructuresRequest::default(),
    };
    match request.route.as_mut() {
        Some(route) => args
            .overlay
            .apply(&mut request.closures, &mut route.certainty)?,
        None => {
            let mut certainty = None;
            args.overlay.apply(&mut request.closures, &mut certainty)?;
            if certainty.is_some() {
                bail!("scores need a request with `route`");
            }
        }
    }
    let result = with_context(paths, &args.network, |context| {
        execute_structures(context, &request)
    })?;
    eprintln!(
        "{} of {} structures match; {} returned",
        result.matched,
        result.total,
        result.structures.len()
    );
    for warning in &result.warnings {
        eprintln!("warning: {warning}");
    }
    if args.out.is_empty() {
        println!("{}", serde_json::to_string(&structures_geojson(&result))?);
    }
    for out in &args.out {
        match extension(out).as_str() {
            "geojson" => write(
                out,
                "structures",
                serde_json::to_string(&structures_geojson(&result))?,
            )?,
            "json" => write(
                out,
                "structure result",
                serde_json::to_string_pretty(&result)?,
            )?,
            other => {
                bail!("--out: `.{other}` is not a format of this command; use .geojson or .json")
            }
        }
    }
    Ok(())
}
