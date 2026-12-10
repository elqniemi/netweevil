//! `netweevil bench cost-model`: preparation (zone resolution and
//! hierarchy customization), route and matrix latency under a cost model
//! on a real dataset, next to the same workloads without one.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Context, Result};
use clap::Args;
use netweevil_persist::write_json;
use netweevil_query::{
    CostMatrixRequest, CostModel, LabeledPoint, MONEY_COMPONENT, PreparedRoutingEngine,
};
use serde::Serialize;

use super::{
    CorpusRow, EngineChoice, load_engine, percentile, point_set, read_corpus, route_request,
    snap_options,
};

#[derive(Args, Debug)]
pub(crate) struct BenchCostModelArgs {
    /// Id of an imported dataset.
    #[arg(long)]
    dataset: String,
    /// Routing profile file (YAML or TOML).
    #[arg(long)]
    profile: PathBuf,
    /// Route corpus (CSV) from `bench corpus`.
    #[arg(long)]
    corpus: PathBuf,
    /// Cost model (JSON or YAML) with inline zones.
    #[arg(long)]
    cost_model: PathBuf,
    /// Side length of the matrices, over the first corpus origins and
    /// destinations.
    #[arg(long, default_value_t = 200)]
    matrix_size: usize,
    /// Number of passes over the corpus for each route measurement.
    #[arg(long, default_value_t = 3)]
    passes: usize,
    /// Compare this many corpus routes under the model with the exact
    /// engine on the same metric.
    #[arg(long, default_value_t = 0)]
    verify_exact: usize,
    /// Write the machine-readable report here.
    #[arg(long)]
    json: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct Latency {
    count: usize,
    p50_ms: f64,
    p95_ms: f64,
    max_ms: f64,
}

fn latency(mut samples: Vec<f64>) -> Latency {
    samples.sort_by(f64::total_cmp);
    Latency {
        count: samples.len(),
        p50_ms: percentile(&samples, 0.5),
        p95_ms: percentile(&samples, 0.95),
        max_ms: samples.last().copied().unwrap_or_default(),
    }
}

#[derive(Debug, Serialize)]
struct MatrixReport {
    size: usize,
    /// `execute_matrix` (full cell records).
    matrix_ms: f64,
    matrix_with_model_ms: f64,
    /// `cost_matrix` (flat cost, time, distance and money arrays).
    cost_matrix_ms: f64,
    cost_matrix_with_model_ms: f64,
    reachable_cells: usize,
    /// Largest relative difference between the two matrix kinds.
    max_relative_difference: f64,
}

#[derive(Debug, Serialize)]
struct CostModelBenchReport {
    dataset: String,
    profile_id: String,
    edges: usize,
    zone_edge_counts: Vec<usize>,
    min_cost_scale: f64,
    /// Zone resolution, customization and graph derivation of the first
    /// request under the model.
    prepare_ms: f64,
    /// Fastest of three further models (the per-kilometre rate varied),
    /// which reuse the customization tables of the first.
    warm_prepare_ms: f64,
    /// The same call once the engine is cached.
    cached_prepare_ms: f64,
    routes: Latency,
    routes_with_model: Latency,
    routes_changed: usize,
    mean_money: f64,
    matrix: MatrixReport,
    #[serde(skip_serializing_if = "Option::is_none")]
    exact_mismatches: Option<usize>,
}

fn time_ms<T>(job: impl FnOnce() -> T) -> (T, f64) {
    let started = Instant::now();
    let value = job();
    (value, started.elapsed().as_secs_f64() * 1000.0)
}

fn relative_difference(left: f64, right: f64) -> f64 {
    if left == right {
        0.0
    } else {
        (left - right).abs() / left.abs().max(right.abs()).max(1e-9)
    }
}

fn matrix_report(
    engine: &PreparedRoutingEngine,
    rows: &[CorpusRow],
    size: usize,
    cost_model: &CostModel,
) -> Result<MatrixReport> {
    let size = size.min(rows.len());
    let labeled = |id: String, lon: f64, lat: f64| LabeledPoint {
        id,
        lon,
        lat,
        z: None,
    };
    let origins = rows[..size]
        .iter()
        .enumerate()
        .map(|(index, row)| labeled(format!("o{index}"), row.source_lon, row.source_lat))
        .collect::<Vec<_>>();
    let destinations = rows[..size]
        .iter()
        .enumerate()
        .map(|(index, row)| labeled(format!("d{index}"), row.target_lon, row.target_lat))
        .collect::<Vec<_>>();
    let documents = |with_model: bool| {
        let mut origin_set = point_set(origins.clone());
        origin_set.temporal.cost_model = with_model.then(|| cost_model.clone());
        (origin_set, point_set(destinations.clone()))
    };
    let lean = |with_model: bool| {
        engine.cost_matrix(&CostMatrixRequest {
            origins: &origins,
            destinations: &destinations,
            snap: snap_options(),
            cost_model: with_model.then_some(cost_model),
        })
    };
    let (plain_origins, plain_destinations) = documents(false);
    let (matrix, matrix_ms) =
        time_ms(|| engine.execute_matrix(&plain_origins, &plain_destinations));
    drop(matrix?);
    let (model_origins, model_destinations) = documents(true);
    let (with_model, matrix_with_model_ms) =
        time_ms(|| engine.execute_matrix(&model_origins, &model_destinations));
    let with_model = with_model?;
    let (plain_lean, cost_matrix_ms) = time_ms(|| lean(false));
    drop(plain_lean?);
    let (model_lean, cost_matrix_with_model_ms) = time_ms(|| lean(true));
    let model_lean = model_lean?;

    let money = model_lean.money.as_ref().context("money matrix")?;
    let mut max_relative_difference = 0.0_f64;
    let mut reachable_cells = 0;
    for (index, cell) in with_model.cells.iter().enumerate() {
        let (Some(cost), Some(time_s), Some(distance_m), Some(cell_money)) = (
            cell.total_generalized_cost,
            cell.total_travel_time_s,
            cell.total_distance_m,
            cell.components.get(MONEY_COMPONENT),
        ) else {
            anyhow::ensure!(
                model_lean.cost[index].is_infinite(),
                "cell {index} is unreachable in one matrix only"
            );
            continue;
        };
        reachable_cells += 1;
        for (left, right) in [
            (cost, model_lean.cost[index]),
            (time_s, model_lean.time_s[index]),
            (distance_m as f64, model_lean.distance_m[index]),
            (*cell_money, money[index]),
        ] {
            max_relative_difference = max_relative_difference.max(relative_difference(left, right));
        }
    }
    Ok(MatrixReport {
        size,
        matrix_ms,
        matrix_with_model_ms,
        cost_matrix_ms,
        cost_matrix_with_model_ms,
        reachable_cells,
        max_relative_difference,
    })
}

pub(crate) fn bench_cost_model(
    paths: &netweevil_persist::WorkspacePaths,
    args: BenchCostModelArgs,
) -> Result<()> {
    let rows = read_corpus(&args.corpus)?;
    let cost_model = netweevil_query::load_cost_model(&args.cost_model)?;
    let loaded = load_engine(
        paths,
        &args.dataset,
        &args.profile,
        EngineChoice::Accelerated,
    )?;
    let engine = &loaded.engine;

    let route = |row: &CorpusRow, with_model: bool| {
        let mut request = route_request(row, netweevil_profile::ReturnGeometry::None);
        request.temporal.cost_model = with_model.then(|| cost_model.clone());
        request
    };
    let mut plain_samples = Vec::new();
    for _ in 0..args.passes {
        for row in &rows {
            let request = route(row, false);
            let (result, ms) = time_ms(|| engine.execute_route(&request));
            if result.is_ok() {
                plain_samples.push(ms);
            }
        }
    }

    let (derived, prepare_ms) = time_ms(|| engine.cost_model_engine(&cost_model));
    let derived = derived?;
    let resolved = derived.cost_model().context("derived engine has a model")?;
    let (again, cached_prepare_ms) = time_ms(|| engine.cost_model_engine(&cost_model));
    drop(again?);
    let mut warm_prepare_ms = f64::INFINITY;
    for step in 1..=3 {
        let varied = CostModel {
            per_km: cost_model.per_km * (1.0 + 0.01 * f64::from(step)) + 0.001,
            ..cost_model.clone()
        };
        let (varied, ms) = time_ms(|| engine.cost_model_engine(&varied));
        drop(varied?);
        warm_prepare_ms = warm_prepare_ms.min(ms);
    }

    let mut model_samples = Vec::new();
    let mut money = Vec::new();
    let mut routes_changed = 0;
    for pass in 0..args.passes {
        for row in &rows {
            let request = route(row, true);
            let (result, ms) = time_ms(|| engine.execute_route(&request));
            let Ok(result) = result else {
                continue;
            };
            model_samples.push(ms);
            if pass == 0 {
                money.extend(result.summary.components.get(MONEY_COMPONENT).copied());
                if let Ok(plain) = engine.execute_route(&route(row, false)) {
                    routes_changed += usize::from(
                        plain.summary.total_distance_m != result.summary.total_distance_m
                            || plain.summary.segment_count != result.summary.segment_count,
                    );
                }
            }
        }
    }

    let exact_mismatches = (args.verify_exact > 0)
        .then(|| -> Result<usize> {
            let exact = load_engine(paths, &args.dataset, &args.profile, EngineChoice::Exact)?;
            let mut mismatches = 0;
            for row in rows.iter().take(args.verify_exact) {
                let request = route(row, true);
                let cost = |engine: &PreparedRoutingEngine| {
                    engine
                        .execute_route(&request)
                        .ok()
                        .map(|result| result.summary.total_generalized_cost)
                };
                match (cost(engine), cost(&exact.engine)) {
                    (Some(left), Some(right)) => {
                        // Hierarchy weights round to 1/1024 per transition.
                        mismatches += usize::from((left - right).abs() > 1e-3 * right.max(1.0));
                    }
                    (None, None) => {}
                    _ => mismatches += 1,
                }
            }
            Ok(mismatches)
        })
        .transpose()?;

    let report = CostModelBenchReport {
        dataset: args.dataset.clone(),
        profile_id: loaded.profile_id.clone(),
        edges: engine.topology().edge_count(),
        zone_edge_counts: resolved.zone_edge_counts().to_vec(),
        min_cost_scale: resolved.min_cost_scale(),
        prepare_ms,
        warm_prepare_ms,
        cached_prepare_ms,
        routes: latency(plain_samples),
        routes_with_model: latency(model_samples),
        routes_changed,
        mean_money: money.iter().sum::<f64>() / money.len().max(1) as f64,
        matrix: matrix_report(engine, &rows, args.matrix_size, &cost_model)?,
        exact_mismatches,
    };

    println!(
        "cost model benchmark: {} / {}",
        report.dataset, report.profile_id
    );
    println!("  edges              {}", report.edges);
    println!("  zone edges         {:?}", report.zone_edge_counts);
    println!("  min cost scale     {:.4}", report.min_cost_scale);
    println!(
        "  prepare            {:.1} ms first, {:.1} ms next model, {:.3} ms cached",
        report.prepare_ms, report.warm_prepare_ms, report.cached_prepare_ms
    );
    for (label, routes) in [
        ("routes", &report.routes),
        ("routes with model", &report.routes_with_model),
    ] {
        println!(
            "  {label:<18} p50 {:.3} ms   p95 {:.3} ms   max {:.1} ms   (n {})",
            routes.p50_ms, routes.p95_ms, routes.max_ms, routes.count
        );
    }
    println!(
        "  routes changed     {} of {}, mean money {:.2}",
        report.routes_changed,
        rows.len(),
        report.mean_money
    );
    let matrix = &report.matrix;
    println!(
        "  matrix {0}x{0}     {1:.0} ms, with model {2:.0} ms",
        matrix.size, matrix.matrix_ms, matrix.matrix_with_model_ms
    );
    println!(
        "  cost matrix        {:.0} ms, with model {:.0} ms ({} reachable cells, max difference {:.1e})",
        matrix.cost_matrix_ms,
        matrix.cost_matrix_with_model_ms,
        matrix.reachable_cells,
        matrix.max_relative_difference
    );
    if let Some(mismatches) = report.exact_mismatches {
        println!(
            "  exact check        {mismatches} mismatches in {} routes",
            args.verify_exact.min(rows.len())
        );
    }
    if let Some(path) = &args.json {
        write_json(path, &report)?;
        println!("report written to {}", path.display());
    }
    Ok(())
}
