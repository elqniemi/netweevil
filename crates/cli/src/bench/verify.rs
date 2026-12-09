//! `netweevil bench verify`: result-identity checks of one engine path
//! against another on a real dataset. Each check exits with an error when
//! any result differs, so it can gate a change.

use std::path::PathBuf;
use std::time::Instant;

use anyhow::{Result, bail};
use clap::{Args, Subcommand};
use netweevil_core::TopologyBundle;
use netweevil_persist::{WorkspacePaths, write_json};
use netweevil_query::{CostMatrixRequest, LabeledPoint, SparseCostRequest};
use serde::Serialize;

use super::{EngineChoice, SplitMix64, load_engine, offset_point, snap_options};

#[derive(Subcommand, Debug)]
pub(crate) enum BenchVerifyCommand {
    /// Compare the sparse cutoff matrix with the dense cost matrix, cell
    /// by cell.
    SparseMatrix(VerifySparseMatrixArgs),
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
    let rows = sample_points(engine.topology(), &mut random, "r", args.rows, args.jitter_m);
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
    let close = |sparse: f32, dense: f64| {
        (f64::from(sparse) - dense).abs() <= 1e-4 * dense.abs().max(1.0)
    };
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
            for column in 0..columns.len() {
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
                        column_point: (columns[column].lon, columns[column].lat),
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

pub(crate) fn bench_verify(paths: &WorkspacePaths, command: BenchVerifyCommand) -> Result<()> {
    match command {
        BenchVerifyCommand::SparseMatrix(args) => verify_sparse_matrix(paths, args),
    }
}
