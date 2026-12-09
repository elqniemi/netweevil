//! Benchmark driver: solves instance files and prints one line each.
//!
//! ```text
//! cargo run --release -p netweevil-vrp --example vrp_bench -- \
//!     --time 10 --threads 16 --seed 1 --round nearest X-n101-k25.vrp
//! ```
//!
//! Output columns: name, cost, feasible, iterations, seconds, seconds at
//! which the best solution was found, validator violations.

use std::path::PathBuf;

use netweevil_vrp::io::{Rounding, read_instance};
use netweevil_vrp::{SolveOptions, solve, validate};

fn main() -> anyhow::Result<()> {
    let mut options = SolveOptions::default();
    let mut rounding = Rounding::Exact;
    let mut files = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        let mut value = || args.next().expect("missing value for flag");
        match arg.as_str() {
            "--time" => options.time_limit_s = Some(value().parse()?),
            "--iterations" => options.max_iterations = Some(value().parse()?),
            "--threads" => options.threads = Some(value().parse()?),
            "--seed" => options.seed = value().parse()?,
            "--neighbours" => options.neighbours = value().parse()?,
            "--round" => {
                rounding = match value().as_str() {
                    "nearest" => Rounding::Nearest,
                    "dimacs" => Rounding::TruncateOneDecimal,
                    "exact" => Rounding::Exact,
                    "milli" => Rounding::ThreeDecimals,
                    other => anyhow::bail!("unknown rounding {other}"),
                }
            }
            _ => files.push(PathBuf::from(arg)),
        }
    }
    for file in files {
        let instance = read_instance(&file, rounding)?;
        let solution = solve(&instance.problem, &options)?;
        let violations = validate(&instance.problem, &solution);
        println!(
            "{} {:.2} {} {} {:.2} {:.2} {}",
            file.file_stem().unwrap_or_default().to_string_lossy(),
            solution.cost,
            solution.feasible,
            solution.stats.iterations,
            solution.stats.elapsed_s,
            solution.stats.best_found_at_s,
            violations.len()
        );
        for violation in violations.iter().take(5) {
            eprintln!("  violation: {violation:?}");
        }
    }
    Ok(())
}
