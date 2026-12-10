//! `netweevil bench verify`: result-identity checks of one engine path
//! against another on a real dataset. Each check exits with an error when
//! any result differs, so it can gate a change.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use clap::{Args, Subcommand, ValueEnum};
use netweevil_core::{MinuteInterval, TemporalEffect, TemporalRule, TopologyBundle};
use netweevil_persist::{WorkspacePaths, write_json};
use netweevil_profile::ReturnGeometry;
use netweevil_query::{
    CostMatrixRequest, LabeledPoint, PreparedRoutingEngine, RouteRequest, RouteResult,
    ScenarioFeatureOverride, ScenarioOverlay, SparseCostRequest, TrafficMode, TrafficRouter,
    everyday_mask, hierarchy_route_search_count, parse_datetime, with_exhaustive_label_search,
    with_separate_orientation_searches, with_tail_frame_snap_projection,
};
use serde::Serialize;

use super::{
    Bucket, CorpusRow, EngineChoice, SplitMix64, haversine_m, load_engine, offset_point,
    percentile, read_corpus, route_request, snap_options,
};
use crate::traffic::load_traffic_service;

#[derive(Subcommand, Debug)]
pub(crate) enum BenchVerifyCommand {
    /// Compare the sparse cutoff matrix with the dense cost matrix, cell
    /// by cell.
    SparseMatrix(VerifySparseMatrixArgs),
    /// Compare time-dependent routes of the default engine with the
    /// exhaustive label search, route by route.
    Timed(VerifyTimedArgs),
    /// Compare static routes of the orientation query with one hierarchy
    /// search per pair of snap orientations, result by result, and time
    /// both.
    Static(VerifyStaticArgs),
    /// Compare static routes that snap in the frame of the point with
    /// routes that snap in the frame of each edge's tail node (the earlier
    /// rule), and the accelerated engine with the exact one. Fails when a
    /// route got costlier or the engines disagree.
    SnapFrame(VerifySnapFrameArgs),
    /// Compare a dataset imported with `--compact=junction` with the
    /// uncompacted import of the same source: junction topology, edge sums,
    /// polyline distance, route costs between junctions, routes between
    /// coordinates, guidance text and service areas.
    Junction(super::verify_junction::VerifyJunctionArgs),
}

#[derive(Args, Debug)]
pub(crate) struct VerifySparseMatrixArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Number of row points (the streamed side).
    #[arg(long, default_value_t = 20_000)]
    rows: usize,
    /// Number of column points (the indexed side).
    #[arg(long, default_value_t = 500)]
    columns: usize,
    /// Keep pairs whose best path takes at most this long, in seconds.
    #[arg(long)]
    max_time_s: Option<f64>,
    /// Keep pairs whose optimized cost is at most this.
    #[arg(long)]
    max_cost: Option<f64>,
    /// Keep pairs whose best path is at most this long, in metres.
    #[arg(long)]
    max_distance_m: Option<f64>,
    /// Route from the columns to the rows instead of from the rows to the
    /// columns.
    #[arg(long)]
    columns_are_origins: bool,
    /// Largest distance of a sampled point from its network node, in
    /// metres.
    #[arg(long, default_value_t = 150.0)]
    jitter_m: f64,
    /// Seed of the point sample.
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Print at most this many differing pairs.
    #[arg(long, default_value_t = 20)]
    show: usize,
    /// Write the machine-readable report here.
    #[arg(long)]
    json: Option<PathBuf>,
}

/// Points near uniformly sampled network nodes.
pub(super) fn sample_points(
    topology: &TopologyBundle,
    random: &mut SplitMix64,
    prefix: &str,
    count: usize,
    jitter_m: f64,
) -> Vec<LabeledPoint> {
    (0..count)
        .map(|index| {
            let node = &topology.nodes[(random.next_u64() % topology.nodes.len() as u64) as usize];
            let (lon, lat) = offset_point(
                (node.lon(), node.lat()),
                random.next_range(0.0, std::f64::consts::TAU),
                random.next_range(0.0, jitter_m.max(0.0)),
            );
            LabeledPoint {
                id: format!("{prefix}{index}"),
                lon,
                lat,
                z: None,
            }
        })
        .collect()
}

#[derive(Debug, Serialize)]
struct DifferingPair {
    row: usize,
    column: usize,
    row_point: (f64, f64),
    column_point: (f64, f64),
    /// Cost, time and distance; `None` when the pair is absent.
    dense: Option<(f64, f64, f64)>,
    sparse: Option<(f64, f64, f64)>,
}

#[derive(Debug, Serialize)]
struct SparseMatrixReport {
    dataset: String,
    profile_id: String,
    rows: usize,
    columns: usize,
    rows_are_origins: bool,
    max_time_s: Option<f64>,
    max_cost: Option<f64>,
    max_distance_m: Option<f64>,
    seed: u64,
    /// Pairs within the limits in the dense matrix.
    dense_pairs: usize,
    sparse_pairs: usize,
    /// Pairs in one matrix only.
    missing_in_sparse: usize,
    extra_in_sparse: usize,
    /// Pairs in both whose cost, time or distance differ.
    value_mismatches: usize,
    irregular_rows: usize,
    irregular_columns: usize,
    explicit_cells: usize,
    sparse_ms: f64,
    dense_ms: f64,
    examples: Vec<DifferingPair>,
}

fn verify_sparse_matrix(paths: &WorkspacePaths, args: VerifySparseMatrixArgs) -> Result<()> {
    let loaded = load_engine(
        paths,
        &args.dataset,
        &args.profile,
        EngineChoice::Accelerated,
    )?;
    let engine = &loaded.engine;
    let mut random = SplitMix64::new(args.seed);
    let rows = sample_points(
        engine.topology(),
        &mut random,
        "r",
        args.rows,
        args.jitter_m,
    );
    let columns = sample_points(
        engine.topology(),
        &mut random,
        "c",
        args.columns,
        args.jitter_m,
    );
    let rows_are_origins = !args.columns_are_origins;

    let started = Instant::now();
    let sparse = engine.sparse_cost_matrix(&SparseCostRequest {
        rows: &rows,
        columns: &columns,
        rows_are_origins,
        snap: snap_options(),
        cost_model: None,
        max_cost: args.max_cost,
        max_time_s: args.max_time_s,
        max_distance_m: args.max_distance_m,
    })?;
    let sparse_ms = started.elapsed().as_secs_f64() * 1000.0;

    let mut report = SparseMatrixReport {
        dataset: args.dataset.clone(),
        profile_id: loaded.profile_id.clone(),
        rows: rows.len(),
        columns: columns.len(),
        rows_are_origins,
        max_time_s: args.max_time_s,
        max_cost: args.max_cost,
        max_distance_m: args.max_distance_m,
        seed: args.seed,
        dense_pairs: 0,
        sparse_pairs: sparse.len(),
        missing_in_sparse: 0,
        extra_in_sparse: 0,
        value_mismatches: 0,
        irregular_rows: sparse.stats.irregular_rows,
        irregular_columns: sparse.stats.irregular_columns,
        explicit_cells: sparse.stats.explicit_cells,
        sparse_ms,
        dense_ms: 0.0,
        examples: Vec::new(),
    };

    // The dense matrix in row blocks, to bound memory.
    const BLOCK_CELLS: usize = 1 << 21;
    let block = (BLOCK_CELLS / columns.len().max(1)).max(1);
    let close =
        |sparse: f32, dense: f64| (f64::from(sparse) - dense).abs() <= 1e-4 * dense.abs().max(1.0);
    let started = Instant::now();
    for (chunk_index, chunk) in rows.chunks(block).enumerate() {
        let (origins, destinations) = if rows_are_origins {
            (chunk, columns.as_slice())
        } else {
            (columns.as_slice(), chunk)
        };
        let dense = engine.cost_matrix(&CostMatrixRequest {
            origins,
            destinations,
            snap: snap_options(),
            cost_model: None,
        })?;
        for local_row in 0..chunk.len() {
            let row = chunk_index * block + local_row;
            let range = sparse.row(row);
            for (column, column_point) in columns.iter().enumerate() {
                let index = if rows_are_origins {
                    dense.index(local_row, column)
                } else {
                    dense.index(column, local_row)
                };
                let values = (
                    dense.cost[index],
                    dense.time_s[index],
                    dense.distance_m[index],
                );
                let limits = [
                    (args.max_cost, values.0),
                    (args.max_time_s, values.1),
                    (args.max_distance_m, values.2),
                ];
                let within = values.0.is_finite()
                    && limits
                        .iter()
                        .all(|(limit, value)| limit.is_none_or(|limit| *value <= limit));
                // A value at a limit may fall on either side after
                // rounding.
                let at_limit = limits.iter().any(|(limit, value)| {
                    limit.is_some_and(|limit| (value - limit).abs() <= 1e-4 * limit.max(1.0))
                });
                let at = sparse.column[range.clone()]
                    .binary_search(&(column as u32))
                    .ok()
                    .map(|at| range.start + at);
                report.dense_pairs += usize::from(within);
                let sparse_values = at.map(|at| {
                    (
                        f64::from(sparse.cost[at]),
                        f64::from(sparse.time_s[at]),
                        f64::from(sparse.distance_m[at]),
                    )
                });
                let differs = match at {
                    Some(_) if !within && !at_limit => {
                        report.extra_in_sparse += 1;
                        true
                    }
                    None if within && !at_limit => {
                        report.missing_in_sparse += 1;
                        true
                    }
                    Some(at)
                        if !(close(sparse.cost[at], values.0)
                            && close(sparse.time_s[at], values.1)
                            && close(sparse.distance_m[at], values.2)) =>
                    {
                        report.value_mismatches += 1;
                        true
                    }
                    _ => false,
                };
                if differs && report.examples.len() < args.show {
                    report.examples.push(DifferingPair {
                        row,
                        column,
                        row_point: (rows[row].lon, rows[row].lat),
                        column_point: (column_point.lon, column_point.lat),
                        dense: values.0.is_finite().then_some(values),
                        sparse: sparse_values,
                    });
                }
            }
        }
    }
    report.dense_ms = started.elapsed().as_secs_f64() * 1000.0;

    println!(
        "sparse matrix check: {} / {}",
        report.dataset, report.profile_id
    );
    println!(
        "  size               {} x {} ({})",
        report.rows,
        report.columns,
        if rows_are_origins {
            "rows to columns"
        } else {
            "columns to rows"
        }
    );
    println!(
        "  pairs within limit {} dense, {} sparse",
        report.dense_pairs, report.sparse_pairs
    );
    println!(
        "  irregular points   {} rows, {} columns; {} cells routed one by one",
        report.irregular_rows, report.irregular_columns, report.explicit_cells
    );
    println!(
        "  time               {:.0} ms sparse, {:.0} ms dense",
        report.sparse_ms, report.dense_ms
    );
    println!(
        "  differences        {} missing, {} extra, {} with other values",
        report.missing_in_sparse, report.extra_in_sparse, report.value_mismatches
    );
    for pair in &report.examples {
        println!(
            "    row {} ({:.6}, {:.6}) column {} ({:.6}, {:.6}): dense {:?}, sparse {:?}",
            pair.row,
            pair.row_point.0,
            pair.row_point.1,
            pair.column,
            pair.column_point.0,
            pair.column_point.1,
            pair.dense,
            pair.sparse
        );
    }
    if let Some(path) = &args.json {
        write_json(path, &report)?;
        println!("report written to {}", path.display());
    }
    let differences = report.missing_in_sparse + report.extra_in_sparse + report.value_mismatches;
    if differences > 0 {
        bail!("{differences} pairs differ between the sparse and the dense matrix");
    }
    Ok(())
}

/// What a timed request adds to its departure time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, ValueEnum, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(crate) enum TimedVariant {
    /// Only `departure_time`: the schedules and conditional restrictions of
    /// the dataset apply.
    Plain,
    /// A scenario that closes features of the static route for a window
    /// around the departure.
    Closure,
    /// A scenario that closes features of the static route for good.
    Blocked,
    /// A scenario that slows features of the static route down.
    Slow,
    /// The departure date as a public holiday.
    Holiday,
    /// Traffic speeds integrated along every edge (needs `--traffic`).
    Traffic,
    /// `traffic` together with `closure`.
    TrafficClosure,
}

impl TimedVariant {
    fn uses_traffic(self) -> bool {
        matches!(self, Self::Traffic | Self::TrafficClosure)
    }
}

#[derive(Args, Debug)]
pub(crate) struct VerifyTimedArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Id of an imported historical traffic set, for the traffic variants.
    #[arg(long)]
    traffic: Option<String>,
    /// Route corpora (CSV) from `bench corpus`; may be given several times.
    #[arg(long)]
    corpus: Vec<PathBuf>,
    /// Number of random pairs added to the corpus rows.
    #[arg(long, default_value_t = 1000)]
    random: usize,
    /// Share of the random pairs that start next to an edge with a
    /// schedule or at a time-conditional turn restriction of the dataset.
    #[arg(long, default_value_t = 0.3)]
    conditional_share: f64,
    /// Shortest straight-line distance of a random pair, in metres.
    #[arg(long, default_value_t = 100.0)]
    min_distance_m: f64,
    /// Longest straight-line distance of a pair, in metres. Corpus rows
    /// beyond it are skipped: the exhaustive search of a long route takes
    /// minutes.
    #[arg(long, default_value_t = 3000.0)]
    max_distance_m: f64,
    /// Departures; each pair takes one in turn.
    #[arg(long, value_delimiter = ',', default_values_t = [
        "2026-10-05T08:15:00+02:00".to_string(),
        "2026-10-05T12:30:00+02:00".to_string(),
        "2026-10-05T17:30:00+02:00".to_string(),
        "2026-10-04T03:00:00+02:00".to_string(),
        "2026-10-03T22:45:00+02:00".to_string(),
    ])]
    departures: Vec<String>,
    /// Request kinds; each pair takes one in turn. The default is every
    /// kind the inputs allow.
    #[arg(long, value_enum, value_delimiter = ',')]
    variants: Vec<TimedVariant>,
    /// Seed of the random pairs and of the scenarios.
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Number of threads.
    #[arg(long, default_value_t = 4)]
    concurrency: usize,
    /// Largest accepted relative difference of the generalized cost.
    #[arg(long, default_value_t = 1e-9)]
    tolerance: f64,
    /// Run only the requests with these ids, as a report names them.
    #[arg(long, value_delimiter = ',')]
    only: Vec<String>,
    /// Print at most this many differing routes.
    #[arg(long, default_value_t = 20)]
    show: usize,
    /// Write the machine-readable report here.
    #[arg(long)]
    json: Option<PathBuf>,
}

struct TimedTask {
    row: CorpusRow,
    departure: String,
    variant: TimedVariant,
    seed: u64,
}

#[derive(Debug, Clone, Serialize)]
struct TimedRoute {
    cost: f64,
    travel_time_s: f64,
    distance_m: u64,
    arrival: Option<String>,
    origin_edge: Option<u32>,
    origin_node: u32,
    destination_edge: Option<u32>,
    destination_node: u32,
    edges: usize,
}

impl TimedRoute {
    fn of(result: &RouteResult) -> Self {
        Self {
            cost: result.summary.total_generalized_cost,
            travel_time_s: result.summary.total_travel_time_s,
            distance_m: result.summary.total_distance_m,
            arrival: result.summary.arrival_time.clone(),
            origin_edge: result.origin.snapped_edge_id,
            origin_node: result.origin.snapped_node_id,
            destination_edge: result.destination.snapped_edge_id,
            destination_node: result.destination.snapped_node_id,
            edges: result.summary.segment_count,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
struct TimedDifference {
    id: String,
    variant: TimedVariant,
    departure: String,
    origin: (f64, f64),
    destination: (f64, f64),
    /// Closed, blocked or slowed features of the scenario.
    scenario_features: Vec<i64>,
    /// `(start, end)` minute of the closure window.
    window: Option<(u16, u16)>,
    default: Result<TimedRoute, String>,
    exhaustive: Result<TimedRoute, String>,
    relative_cost_difference: Option<f64>,
}

struct TimedSample {
    variant: TimedVariant,
    goal_directed: bool,
    routed: bool,
    /// Same cost, other snap candidates, travel time or distance.
    other_path: bool,
    /// The exhaustive search stopped at its label guard; the default
    /// engine returned a route.
    label_guard: bool,
    default_ms: f64,
    exhaustive_ms: f64,
    difference: Option<TimedDifference>,
}

#[derive(Debug, Default, Serialize)]
struct VariantCount {
    requests: usize,
    /// Both engines returned a route.
    routed: usize,
    /// Both engines failed with the same error.
    failed: usize,
    /// The default engine answered with the goal-directed search.
    goal_directed: usize,
    /// Routes of equal cost whose snap candidates, travel time or distance
    /// differ.
    equal_cost_other_path: usize,
    /// The exhaustive search stopped at `max_labels_per_state` where the
    /// default engine returned a route. There is no cost to compare.
    exhaustive_label_guard: usize,
    differences: usize,
}

#[derive(Debug, Serialize)]
struct EngineLatency {
    mean_ms: f64,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
}

fn engine_latency(mut samples: Vec<f64>) -> EngineLatency {
    samples.sort_by(f64::total_cmp);
    EngineLatency {
        mean_ms: samples.iter().sum::<f64>() / samples.len().max(1) as f64,
        p50_ms: percentile(&samples, 0.5),
        p95_ms: percentile(&samples, 0.95),
        max_ms: samples.last().copied().unwrap_or_default(),
    }
}

#[derive(Debug, Serialize)]
struct TimedReport {
    dataset: String,
    profile_id: String,
    traffic_id: Option<String>,
    seed: u64,
    max_distance_m: f64,
    requests: usize,
    differences: usize,
    variants: BTreeMap<String, VariantCount>,
    default_engine: EngineLatency,
    exhaustive_engine: EngineLatency,
    examples: Vec<TimedDifference>,
}

/// Edges where the time-dependent rules of the dataset bind `engine`'s
/// mode: edges with a schedule, and the first edges of time-conditional
/// turn restrictions.
fn conditional_edges(engine: &PreparedRoutingEngine) -> Vec<usize> {
    let topology = engine.topology();
    let mode_bit = engine.metrics().mode.access_bit();
    let usable = |edge: usize| {
        engine.metrics().edge_metrics[edge]
            .generalized_cost()
            .is_some()
    };
    let mut edges = (0..topology.edge_count())
        .filter(|&edge| topology.routing_edge(edge).temporal_rule_id().is_some() && usable(edge))
        .collect::<Vec<_>>();
    edges.extend(
        topology
            .turn_restrictions
            .iter()
            .filter(|restriction| {
                restriction.condition.is_some() && restriction.mode_mask.contains(mode_bit)
            })
            .filter_map(|restriction| restriction.edge_path.first())
            .map(|edge| edge.0 as usize)
            .filter(|&edge| usable(edge)),
    );
    edges.sort_unstable();
    edges.dedup();
    edges
}

/// Random pairs: from a network node, or from the start of an edge of
/// `conditional`, to a point at a random bearing and distance.
fn random_rows(
    engine: &PreparedRoutingEngine,
    random: &mut SplitMix64,
    args: &VerifyTimedArgs,
    conditional: &[usize],
) -> Vec<CorpusRow> {
    let topology = engine.topology();
    (0..args.random)
        .map(|index| {
            let near_conditional =
                !conditional.is_empty() && random.next_unit() < args.conditional_share;
            let node = if near_conditional {
                let edge = conditional[(random.next_u64() % conditional.len() as u64) as usize];
                topology.routing_edge(edge).from.0 as usize
            } else {
                (random.next_u64() % topology.nodes.len() as u64) as usize
            };
            let node = &topology.nodes[node];
            let tau = std::f64::consts::TAU;
            let source = offset_point(
                (node.lon(), node.lat()),
                random.next_range(0.0, tau),
                random.next_range(0.0, if near_conditional { 60.0 } else { 30.0 }),
            );
            // Pairs next to a conditional edge stay short, so that the
            // edge is likely on their route.
            let longest = if near_conditional {
                args.max_distance_m.min(800.0)
            } else {
                args.max_distance_m
            };
            let target = offset_point(
                source,
                random.next_range(0.0, tau),
                random.next_range(args.min_distance_m.min(longest), longest),
            );
            CorpusRow {
                id: format!(
                    "{}{index}",
                    if near_conditional {
                        "conditional"
                    } else {
                        "random"
                    }
                ),
                source_lon: source.0,
                source_lat: source.1,
                target_lon: target.0,
                target_lat: target.1,
                bucket: Bucket::Short,
            }
        })
        .collect()
}

/// A scenario on features in the middle of the static route of `request`.
fn scenario_for(
    engine: &PreparedRoutingEngine,
    request: &RouteRequest,
    variant: TimedVariant,
    departure: &str,
    random: &mut SplitMix64,
) -> Result<Option<(ScenarioOverlay, Option<(u16, u16)>)>> {
    let mut static_request = request.clone();
    static_request.temporal = Default::default();
    static_request.returns.segment_rows = true;
    let Ok(route) = engine.execute_route(&static_request) else {
        return Ok(None);
    };
    let mut features = Vec::<i64>::new();
    for segment in route.segments.iter().flatten() {
        if features.last() != Some(&segment.source_way_id) {
            features.push(segment.source_way_id);
        }
    }
    if features.is_empty() {
        return Ok(None);
    }
    // Mostly features past the start, where a closure forces a detour or a
    // wait; now and then the first or the last feature.
    let count = 1 + (random.next_u64() % 3) as usize;
    let mut chosen = Vec::new();
    for _ in 0..count {
        let position = if features.len() > 2 && random.next_unit() < 0.85 {
            1 + (random.next_u64() % (features.len() as u64 - 2)) as usize
        } else {
            (random.next_u64() % features.len() as u64) as usize
        };
        if !chosen.contains(&features[position]) {
            chosen.push(features[position]);
        }
    }
    let at = parse_datetime(departure)?;
    let minute = u16::from(at.hour()) * 60 + u16::from(at.minute());
    let lead = [0_u16, 0, 1, 3, 10][(random.next_u64() % 5) as usize];
    let length = [2_u16, 5, 12, 30, 90][(random.next_u64() % 5) as usize];
    let start = minute.saturating_sub(lead);
    let end = (minute + length).min(1440);
    let window = matches!(
        variant,
        TimedVariant::Closure | TimedVariant::TrafficClosure
    )
    .then_some((start, end));
    let features = chosen
        .into_iter()
        .map(|source_feature_id| ScenarioFeatureOverride {
            source_feature_id,
            force_closed: variant == TimedVariant::Blocked,
            force_open: false,
            replace_rules: false,
            rules: window
                .map(|(start_minute, end_minute)| {
                    TemporalRule::new(
                        everyday_mask(),
                        vec![MinuteInterval {
                            start_minute,
                            end_minute,
                        }],
                        TemporalEffect::Closed,
                    )
                })
                .into_iter()
                .collect(),
            speed_factor: (variant == TimedVariant::Slow).then_some(0.35),
        })
        .collect();
    Ok(Some((
        ScenarioOverlay {
            id: Some("bench-verify".to_string()),
            features,
        },
        window,
    )))
}

fn run_timed_task(
    engine: &PreparedRoutingEngine,
    router: Option<&TrafficRouter>,
    task: &TimedTask,
    tolerance: f64,
) -> Result<TimedSample> {
    let mut random = SplitMix64::new(task.seed);
    let mut request = route_request(&task.row, ReturnGeometry::None);
    request.temporal.departure_time = Some(task.departure.clone());
    request.temporal.traffic = if task.variant.uses_traffic() {
        TrafficMode::TimeDependent
    } else {
        TrafficMode::Off
    };
    let mut window = None;
    match task.variant {
        TimedVariant::Plain | TimedVariant::Traffic => {}
        TimedVariant::Holiday => {
            request.temporal.holidays = vec![task.departure[..10].to_string()];
        }
        TimedVariant::Closure
        | TimedVariant::Blocked
        | TimedVariant::Slow
        | TimedVariant::TrafficClosure => {
            if let Some((scenario, closed)) =
                scenario_for(engine, &request, task.variant, &task.departure, &mut random)?
            {
                request.temporal.scenario = Some(scenario);
                window = closed;
            }
        }
    }
    let execute = || -> Result<RouteResult> {
        match router.filter(|_| task.variant.uses_traffic()) {
            Some(router) => router
                .execute_route(&request, None)?
                .map(|(result, _)| result)
                .context("traffic does not apply to the request"),
            None => engine.execute_route(&request),
        }
    };
    let started = Instant::now();
    let default = execute();
    let default_ms = started.elapsed().as_secs_f64() * 1000.0;
    let started = Instant::now();
    let exhaustive = with_exhaustive_label_search(execute);
    let exhaustive_ms = started.elapsed().as_secs_f64() * 1000.0;

    let goal_directed = default.as_ref().is_ok_and(|result| {
        result
            .warnings
            .iter()
            .any(|warning| warning.contains("goal-directed"))
    });
    let describe = |result: &Result<RouteResult>| match result {
        Ok(result) => Ok(TimedRoute::of(result)),
        Err(error) => Err(format!("{error:#}")),
    };
    let (default, exhaustive) = (describe(&default), describe(&exhaustive));
    let mut relative_cost_difference = None;
    let mut other_path = false;
    let differs = match (&default, &exhaustive) {
        (Ok(default), Ok(exhaustive)) => {
            let difference = (default.cost - exhaustive.cost).abs()
                / default.cost.abs().max(exhaustive.cost.abs()).max(1.0);
            relative_cost_difference = Some(difference);
            other_path = default.origin_edge != exhaustive.origin_edge
                || default.origin_node != exhaustive.origin_node
                || default.destination_edge != exhaustive.destination_edge
                || default.destination_node != exhaustive.destination_node
                || default.distance_m != exhaustive.distance_m
                || (default.travel_time_s - exhaustive.travel_time_s).abs() > 1e-6;
            difference > tolerance
        }
        (Err(default), Err(exhaustive)) => default != exhaustive,
        _ => true,
    };
    let label_guard = default.is_ok()
        && exhaustive
            .as_ref()
            .is_err_and(|error| error.contains("exceeded max_labels_per_state"));
    let differs = differs && !label_guard;
    let routed = default.is_ok() && exhaustive.is_ok();
    Ok(TimedSample {
        variant: task.variant,
        goal_directed,
        routed,
        other_path: other_path && !differs,
        label_guard,
        default_ms,
        exhaustive_ms,
        difference: differs.then(|| TimedDifference {
            id: task.row.id.clone(),
            variant: task.variant,
            departure: task.departure.clone(),
            origin: (task.row.source_lon, task.row.source_lat),
            destination: (task.row.target_lon, task.row.target_lat),
            scenario_features: request
                .temporal
                .scenario
                .iter()
                .flat_map(|scenario| &scenario.features)
                .map(|feature| feature.source_feature_id)
                .collect(),
            window,
            default,
            exhaustive,
            relative_cost_difference,
        }),
    })
}

fn verify_timed(paths: &WorkspacePaths, args: VerifyTimedArgs) -> Result<()> {
    if args.departures.is_empty() {
        bail!("no departures");
    }
    for departure in &args.departures {
        parse_datetime(departure)?;
    }
    // With traffic the router owns the engine; the other variants run on
    // the same engine with `traffic: off`.
    let (engine, router, profile_id): (Arc<PreparedRoutingEngine>, _, String) = match &args.traffic
    {
        Some(traffic) => {
            let (service, _, profile_id) =
                load_traffic_service(paths, &args.dataset, &args.profile, Some(traffic), 8)?;
            let router = service
                .router(&profile_id)
                .context("profile has no traffic router")?;
            (router.base_engine().clone(), Some(router), profile_id)
        }
        None => {
            let loaded = load_engine(
                paths,
                &args.dataset,
                &args.profile,
                EngineChoice::Accelerated,
            )?;
            (Arc::new(loaded.engine), None, loaded.profile_id)
        }
    };
    let variants = if args.variants.is_empty() {
        let mut variants = vec![
            TimedVariant::Plain,
            TimedVariant::Closure,
            TimedVariant::Blocked,
            TimedVariant::Slow,
            TimedVariant::Holiday,
        ];
        if router.is_some() {
            variants.extend([TimedVariant::Traffic, TimedVariant::TrafficClosure]);
            // Half of the requests with traffic.
            variants.extend([
                TimedVariant::Traffic,
                TimedVariant::TrafficClosure,
                TimedVariant::Traffic,
            ]);
        }
        variants
    } else {
        args.variants.clone()
    };
    if router.is_none() && variants.iter().any(|variant| variant.uses_traffic()) {
        bail!("the traffic variants need --traffic");
    }

    let mut rows = Vec::new();
    let mut skipped_long = 0;
    for path in &args.corpus {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("corpus");
        for mut row in read_corpus(path)? {
            let straight = haversine_m(
                (row.source_lon, row.source_lat),
                (row.target_lon, row.target_lat),
            );
            if straight > args.max_distance_m {
                skipped_long += 1;
                continue;
            }
            row.id = format!("{stem}:{}", row.id);
            rows.push(row);
        }
    }
    let mut random = SplitMix64::new(args.seed);
    let conditional = conditional_edges(&engine);
    rows.extend(random_rows(&engine, &mut random, &args, &conditional));
    let tasks = rows
        .into_iter()
        .enumerate()
        .map(|(index, row)| TimedTask {
            row,
            departure: args.departures[index % args.departures.len()].clone(),
            // Co-prime strides, so that every variant meets every departure.
            variant: variants[(index / args.departures.len() + index) % variants.len()],
            seed: random.next_u64(),
        })
        .filter(|task: &TimedTask| args.only.is_empty() || args.only.contains(&task.row.id))
        .collect::<Vec<_>>();
    eprintln!(
        "[verify] {} requests ({} corpus rows beyond {} m skipped, {} conditional edges)",
        tasks.len(),
        skipped_long,
        args.max_distance_m,
        conditional.len()
    );

    let cursor = AtomicUsize::new(0);
    let progress_step = (tasks.len() / 20).max(1);
    let samples = std::thread::scope(|scope| {
        let handles = (0..args.concurrency.max(1))
            .map(|_| {
                scope.spawn(|| {
                    let mut local = Vec::new();
                    loop {
                        let index = cursor.fetch_add(1, Ordering::Relaxed);
                        let Some(task) = tasks.get(index) else {
                            break;
                        };
                        local.push((
                            index,
                            run_timed_task(&engine, router.as_deref(), task, args.tolerance),
                        ));
                        if (index + 1).is_multiple_of(progress_step) {
                            eprintln!("[verify] {}/{} requests", index + 1, tasks.len());
                        }
                    }
                    local
                })
            })
            .collect::<Vec<_>>();
        handles
            .into_iter()
            .flat_map(|handle| handle.join().expect("verification thread panicked"))
            .collect::<Vec<_>>()
    });
    let mut ordered = samples;
    ordered.sort_by_key(|(index, _)| *index);

    let mut counts = BTreeMap::<String, VariantCount>::new();
    let mut examples = Vec::new();
    let (mut default_ms, mut exhaustive_ms) = (Vec::new(), Vec::new());
    let mut differences = 0;
    for (_, sample) in ordered {
        let sample = sample?;
        let name = sample
            .variant
            .to_possible_value()
            .expect("variant has a name")
            .get_name()
            .to_string();
        let count = counts.entry(name).or_default();
        count.requests += 1;
        count.routed += usize::from(sample.routed);
        count.failed +=
            usize::from(!sample.routed && !sample.label_guard && sample.difference.is_none());
        count.exhaustive_label_guard += usize::from(sample.label_guard);
        count.goal_directed += usize::from(sample.goal_directed);
        count.equal_cost_other_path += usize::from(sample.other_path);
        default_ms.push(sample.default_ms);
        exhaustive_ms.push(sample.exhaustive_ms);
        if let Some(difference) = sample.difference {
            count.differences += 1;
            differences += 1;
            if examples.len() < args.show {
                examples.push(difference);
            }
        }
    }
    let report = TimedReport {
        dataset: args.dataset.clone(),
        profile_id,
        traffic_id: args.traffic.clone(),
        seed: args.seed,
        max_distance_m: args.max_distance_m,
        requests: tasks.len(),
        differences,
        variants: counts,
        default_engine: engine_latency(default_ms),
        exhaustive_engine: engine_latency(exhaustive_ms),
        examples,
    };

    println!(
        "timed route check: {} / {}{}",
        report.dataset,
        report.profile_id,
        report
            .traffic_id
            .as_ref()
            .map(|traffic| format!(" / {traffic}"))
            .unwrap_or_default()
    );
    println!(
        "  {:<16} {:>8} {:>8} {:>8} {:>14} {:>11} {:>12} {:>11}",
        "variant",
        "requests",
        "routed",
        "failed",
        "goal-directed",
        "other path",
        "label guard",
        "differences"
    );
    for (name, count) in &report.variants {
        println!(
            "  {:<16} {:>8} {:>8} {:>8} {:>14} {:>11} {:>12} {:>11}",
            name,
            count.requests,
            count.routed,
            count.failed,
            count.goal_directed,
            count.equal_cost_other_path,
            count.exhaustive_label_guard,
            count.differences
        );
    }
    for (label, latency) in [
        ("default engine", &report.default_engine),
        ("exhaustive engine", &report.exhaustive_engine),
    ] {
        println!(
            "  {label:<18} mean {:.2} ms   p50 {:.2} ms   p95 {:.1} ms   max {:.0} ms",
            latency.mean_ms, latency.p50_ms, latency.p95_ms, latency.max_ms
        );
    }
    println!(
        "  differences        {} of {} requests",
        report.differences, report.requests
    );
    for example in &report.examples {
        println!(
            "    {} {:?} at {} ({:.6}, {:.6}) -> ({:.6}, {:.6}) features {:?} window {:?}",
            example.id,
            example.variant,
            example.departure,
            example.origin.0,
            example.origin.1,
            example.destination.0,
            example.destination.1,
            example.scenario_features,
            example.window
        );
        println!("      default    {:?}", example.default);
        println!("      exhaustive {:?}", example.exhaustive);
    }
    if let Some(path) = &args.json {
        write_json(path, &report)?;
        println!("report written to {}", path.display());
    }
    if report.differences > 0 {
        bail!(
            "{} timed routes differ between the default engine and the exhaustive label search",
            report.differences
        );
    }
    Ok(())
}

#[derive(Args, Debug)]
pub(crate) struct VerifyStaticArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Route corpora (CSV) from `bench corpus`; may be given several times.
    #[arg(long)]
    corpus: Vec<PathBuf>,
    /// Number of random pairs added to the corpus rows. Both ends are
    /// points near uniformly sampled network nodes.
    #[arg(long, default_value_t = 3000)]
    random: usize,
    /// Largest distance of a random point from its network node, in metres.
    #[arg(long, default_value_t = 30.0)]
    jitter_m: f64,
    /// Seed of the random pairs.
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Timed passes over all pairs per engine path, after the pass that
    /// compares the results. The passes of the two paths alternate.
    #[arg(long, default_value_t = 5)]
    repetitions: usize,
    /// Print at most this many differing routes.
    #[arg(long, default_value_t = 10)]
    show: usize,
    /// Write the report as JSON to this path.
    #[arg(long)]
    json: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct StaticPathTiming {
    /// Hierarchy searches per route.
    searches_per_route: f64,
    /// Median over the passes of the time of one pass over all pairs.
    pass_ms: f64,
    /// Every pass.
    passes_ms: Vec<f64>,
    /// Median over the routes of the median time of a route.
    route_p50_ms: f64,
    route_p95_ms: f64,
}

#[derive(Debug, Serialize)]
struct StaticReport {
    dataset: String,
    profile_id: String,
    seed: u64,
    requests: usize,
    routed: usize,
    failed: usize,
    differences: usize,
    orientation_query: StaticPathTiming,
    separate_searches: StaticPathTiming,
    examples: Vec<String>,
}

/// A route result, or its error, as JSON: every field of the result
/// counts, the geometry and the edge path included.
fn route_json(result: Result<RouteResult>) -> (bool, String) {
    match result {
        Ok(result) => (
            true,
            serde_json::to_string(&result).expect("route result serializes"),
        ),
        Err(error) => (false, format!("{error:#}")),
    }
}

fn median(values: &[f64]) -> f64 {
    let mut sorted = values.to_vec();
    sorted.sort_by(f64::total_cmp);
    percentile(&sorted, 0.5)
}

fn static_timing(
    searches: u64,
    requests: usize,
    passes: Vec<f64>,
    routes: &[Vec<f64>],
) -> StaticPathTiming {
    let mut medians = routes.iter().map(|times| median(times)).collect::<Vec<_>>();
    medians.sort_by(f64::total_cmp);
    StaticPathTiming {
        searches_per_route: searches as f64 / requests.max(1) as f64,
        pass_ms: median(&passes),
        passes_ms: passes,
        route_p50_ms: percentile(&medians, 0.5),
        route_p95_ms: percentile(&medians, 0.95),
    }
}

fn verify_static(paths: &WorkspacePaths, args: VerifyStaticArgs) -> Result<()> {
    let loaded = load_engine(
        paths,
        &args.dataset,
        &args.profile,
        EngineChoice::Accelerated,
    )?;
    let engine = loaded.engine;
    let mut rows = Vec::new();
    for path in &args.corpus {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("corpus");
        for mut row in read_corpus(path)? {
            row.id = format!("{stem}:{}", row.id);
            rows.push(row);
        }
    }
    let mut random = SplitMix64::new(args.seed);
    let sources = sample_points(
        engine.topology(),
        &mut random,
        "o",
        args.random,
        args.jitter_m,
    );
    let targets = sample_points(
        engine.topology(),
        &mut random,
        "d",
        args.random,
        args.jitter_m,
    );
    for (index, (source, target)) in sources.iter().zip(&targets).enumerate() {
        rows.push(CorpusRow {
            id: format!("random{index}"),
            source_lon: source.lon,
            source_lat: source.lat,
            target_lon: target.lon,
            target_lat: target.lat,
            bucket: Bucket::Short,
        });
    }
    let requests = rows
        .iter()
        .map(|row| route_request(row, ReturnGeometry::Full))
        .collect::<Vec<_>>();
    eprintln!("[verify] {} requests", requests.len());

    // The comparison pass, which also counts the hierarchy searches.
    let (mut routed, mut failed, mut differences) = (0, 0, 0);
    let (mut joint_searches, mut separate_searches) = (0, 0);
    let mut examples = Vec::new();
    for request in &requests {
        let before = hierarchy_route_search_count();
        let joint = route_json(engine.execute_route(request));
        let between = hierarchy_route_search_count();
        let separate = route_json(with_separate_orientation_searches(|| {
            engine.execute_route(request)
        }));
        joint_searches += between - before;
        separate_searches += hierarchy_route_search_count() - between;
        routed += usize::from(joint.0 && separate.0);
        failed += usize::from(!joint.0 && !separate.0);
        if joint != separate {
            differences += 1;
            if examples.len() < args.show {
                examples.push(format!(
                    "{} ({:.6}, {:.6}) -> ({:.6}, {:.6})",
                    request.route_id,
                    request.origin.lon,
                    request.origin.lat,
                    request.destination.lon,
                    request.destination.lat
                ));
            }
        }
    }

    // Timed passes without geometry, the two paths in turn.
    let timed = rows
        .iter()
        .map(|row| route_request(row, ReturnGeometry::None))
        .collect::<Vec<_>>();
    let mut passes = [Vec::new(), Vec::new()];
    let mut route_times = [vec![Vec::new(); timed.len()], vec![Vec::new(); timed.len()]];
    for _ in 0..args.repetitions {
        for path in 0..2 {
            let pass = Instant::now();
            for (index, request) in timed.iter().enumerate() {
                let started = Instant::now();
                let result = if path == 0 {
                    engine.execute_route(request)
                } else {
                    with_separate_orientation_searches(|| engine.execute_route(request))
                };
                std::hint::black_box(&result);
                route_times[path][index].push(started.elapsed().as_secs_f64() * 1000.0);
            }
            passes[path].push(pass.elapsed().as_secs_f64() * 1000.0);
        }
    }
    let [joint_passes, separate_passes] = passes;
    let report = StaticReport {
        dataset: args.dataset.clone(),
        profile_id: loaded.profile_id,
        seed: args.seed,
        requests: requests.len(),
        routed,
        failed,
        differences,
        orientation_query: static_timing(
            joint_searches,
            requests.len(),
            joint_passes,
            &route_times[0],
        ),
        separate_searches: static_timing(
            separate_searches,
            requests.len(),
            separate_passes,
            &route_times[1],
        ),
        examples,
    };
    println!(
        "static route check: {} / {}",
        report.dataset, report.profile_id
    );
    println!(
        "  requests {}   routed {}   failed alike {}   differences {}",
        report.requests, report.routed, report.failed, report.differences
    );
    for (label, timing) in [
        ("orientation query", &report.orientation_query),
        ("separate searches", &report.separate_searches),
    ] {
        println!(
            "  {label:<18} {:.3} searches per route   pass {:.1} ms (median of {})   route p50 {:.4} ms   p95 {:.4} ms",
            timing.searches_per_route,
            timing.pass_ms,
            timing.passes_ms.len(),
            timing.route_p50_ms,
            timing.route_p95_ms
        );
    }
    for example in &report.examples {
        println!("    differs: {example}");
    }
    if let Some(path) = &args.json {
        write_json(path, &report)?;
        println!("report written to {}", path.display());
    }
    if report.differences > 0 {
        bail!(
            "{} static routes differ between the orientation query and separate searches",
            report.differences
        );
    }
    Ok(())
}

#[derive(Args, Debug)]
pub(crate) struct VerifySnapFrameArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Route corpora (CSV) from `bench corpus`; may be given several times.
    #[arg(long)]
    corpus: Vec<PathBuf>,
    /// Number of random pairs added to the corpus rows.
    #[arg(long, default_value_t = 2000)]
    random: usize,
    /// Largest distance of a random point from its network node, in metres.
    #[arg(long, default_value_t = 30.0)]
    jitter_m: f64,
    /// Seed of the random pairs.
    #[arg(long, default_value_t = 1)]
    seed: u64,
    /// Cost differences up to this count as equal. The two frames place a
    /// snapped point millimetres apart, which changes the cost of the
    /// first and last edge by that share.
    #[arg(long, default_value_t = 0.01)]
    noise_cost: f64,
    /// Print at most this many routes per group.
    #[arg(long, default_value_t = 10)]
    show: usize,
    /// Write the report as JSON to this path.
    #[arg(long)]
    json: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct SnapFrameReport {
    dataset: String,
    profile_id: String,
    seed: u64,
    requests: usize,
    /// Routed in both frames.
    routed: usize,
    /// Without a route in both frames.
    failed: usize,
    /// Routed in one frame only.
    routed_in_one_frame: usize,
    /// Routes with the same edge path in both frames.
    same_path: usize,
    /// Largest cost difference among the routes with the same edge path.
    same_path_max_cost_difference: f64,
    /// Routes with another edge path whose cost is equal within the noise.
    changed_equal: usize,
    /// Routes with another edge path that got cheaper by more than the noise.
    changed_cheaper: usize,
    /// Largest cost saved by one route.
    largest_saving: f64,
    /// Sum of the cost saved.
    total_saving: f64,
    /// Routes that got costlier by more than the noise.
    costlier: usize,
    /// Routes of the accelerated and the exact engine (frame of the point)
    /// whose costs differ by more than 1e-6 of the cost, or that one engine
    /// alone finds.
    engine_differences: usize,
    examples: Vec<String>,
}

fn route_cost(result: &Result<RouteResult>) -> Option<f64> {
    result
        .as_ref()
        .ok()
        .map(|route| route.summary.total_generalized_cost)
}

fn engines_differ(left: Option<f64>, right: Option<f64>) -> bool {
    match (left, right) {
        (Some(left), Some(right)) => (left - right).abs() > 1.0e-6 * left.abs().max(1.0),
        (None, None) => false,
        _ => true,
    }
}

fn verify_snap_frame(paths: &WorkspacePaths, args: VerifySnapFrameArgs) -> Result<()> {
    let loaded = load_engine(
        paths,
        &args.dataset,
        &args.profile,
        EngineChoice::Accelerated,
    )?;
    let exact = load_engine(paths, &args.dataset, &args.profile, EngineChoice::Exact)?.engine;
    let engine = loaded.engine;
    let mut rows = Vec::new();
    for path in &args.corpus {
        let stem = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or("corpus");
        for mut row in read_corpus(path)? {
            row.id = format!("{stem}:{}", row.id);
            rows.push(row);
        }
    }
    let mut random = SplitMix64::new(args.seed);
    let sources = sample_points(
        engine.topology(),
        &mut random,
        "o",
        args.random,
        args.jitter_m,
    );
    let targets = sample_points(
        engine.topology(),
        &mut random,
        "d",
        args.random,
        args.jitter_m,
    );
    for (index, (source, target)) in sources.iter().zip(&targets).enumerate() {
        rows.push(CorpusRow {
            id: format!("random{index}"),
            source_lon: source.lon,
            source_lat: source.lat,
            target_lon: target.lon,
            target_lat: target.lat,
            bucket: Bucket::Short,
        });
    }
    eprintln!("[verify] {} requests", rows.len());

    let mut report = SnapFrameReport {
        dataset: args.dataset.clone(),
        profile_id: loaded.profile_id,
        seed: args.seed,
        requests: rows.len(),
        routed: 0,
        failed: 0,
        routed_in_one_frame: 0,
        same_path: 0,
        same_path_max_cost_difference: 0.0,
        changed_equal: 0,
        changed_cheaper: 0,
        largest_saving: 0.0,
        total_saving: 0.0,
        costlier: 0,
        engine_differences: 0,
        examples: Vec::new(),
    };
    for row in &rows {
        let request = route_request(row, ReturnGeometry::Full);
        let describe = |what: &str, detail: String| {
            format!(
                "{what}: {} ({:.6}, {:.6}) -> ({:.6}, {:.6}) {detail}",
                request.route_id,
                request.origin.lon,
                request.origin.lat,
                request.destination.lon,
                request.destination.lat
            )
        };
        let now = engine.execute_route(&request);
        let now_exact = exact.execute_route(&request);
        let before = with_tail_frame_snap_projection(|| engine.execute_route(&request));
        if engines_differ(route_cost(&now), route_cost(&now_exact)) {
            report.engine_differences += 1;
            if report.examples.len() < args.show * 3 {
                report.examples.push(describe(
                    "engines differ",
                    format!(
                        "accelerated {:?} exact {:?}",
                        route_cost(&now),
                        route_cost(&now_exact)
                    ),
                ));
            }
        }
        match (&now, &before) {
            (Ok(now), Ok(before)) => {
                report.routed += 1;
                let difference =
                    now.summary.total_generalized_cost - before.summary.total_generalized_cost;
                if now.edge_path == before.edge_path {
                    report.same_path += 1;
                    report.same_path_max_cost_difference =
                        report.same_path_max_cost_difference.max(difference.abs());
                }
                if difference > args.noise_cost {
                    report.costlier += 1;
                    if report.examples.len() < args.show * 3 {
                        report
                            .examples
                            .push(describe("costlier", format!("by {difference:.6}")));
                    }
                } else if now.edge_path != before.edge_path {
                    if difference < -args.noise_cost {
                        report.changed_cheaper += 1;
                        report.total_saving -= difference;
                        report.largest_saving = report.largest_saving.max(-difference);
                        if report.changed_cheaper <= args.show {
                            report
                                .examples
                                .push(describe("cheaper", format!("by {:.3}", -difference)));
                        }
                    } else {
                        report.changed_equal += 1;
                    }
                }
            }
            (Err(_), Err(_)) => report.failed += 1,
            _ => {
                report.routed_in_one_frame += 1;
                report.examples.push(describe(
                    "routed in one frame only",
                    format!("now {} before {}", now.is_ok(), before.is_ok()),
                ));
            }
        }
    }
    println!(
        "snap frame check: {} / {}",
        report.dataset, report.profile_id
    );
    println!(
        "  requests {}   routed {}   failed alike {}   routed in one frame only {}",
        report.requests, report.routed, report.failed, report.routed_in_one_frame
    );
    println!(
        "  same path {} (largest cost difference {:.6})   other path, equal cost {}   cheaper {} (largest saving {:.3}, total {:.3})   costlier {}",
        report.same_path,
        report.same_path_max_cost_difference,
        report.changed_equal,
        report.changed_cheaper,
        report.largest_saving,
        report.total_saving,
        report.costlier
    );
    println!(
        "  accelerated and exact differ on {} routes",
        report.engine_differences
    );
    for example in &report.examples {
        println!("    {example}");
    }
    if let Some(path) = &args.json {
        write_json(path, &report)?;
        println!("report written to {}", path.display());
    }
    if report.costlier > 0 || report.routed_in_one_frame > 0 {
        bail!(
            "{} routes got costlier and {} are routed in one frame only",
            report.costlier,
            report.routed_in_one_frame
        );
    }
    if report.engine_differences > 0 {
        bail!(
            "the accelerated and the exact engine differ on {} routes",
            report.engine_differences
        );
    }
    Ok(())
}

pub(crate) fn bench_verify(paths: &WorkspacePaths, command: BenchVerifyCommand) -> Result<()> {
    match command {
        BenchVerifyCommand::SparseMatrix(args) => verify_sparse_matrix(paths, args),
        BenchVerifyCommand::Timed(args) => verify_timed(paths, args),
        BenchVerifyCommand::Static(args) => verify_static(paths, args),
        BenchVerifyCommand::SnapFrame(args) => verify_snap_frame(paths, args),
        BenchVerifyCommand::Junction(args) => super::verify_junction::verify_junction(paths, args),
    }
}
