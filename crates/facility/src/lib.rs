//! Location-allocation: where to put facilities, and who uses which, over
//! multimodal travel costs.
//!
//! The crate is a pure solver. The caller supplies demand points,
//! candidate sites and one cost layer per travel mode (travel time and
//! optionally distance from every demand point to the candidates it can
//! reach, dense or sparse); no geometry or routing happens here.
//!
//! Modes are fused into one effective impedance per pair by a
//! [`ModeCombination`]: the cheapest mode, fixed mode shares (each share
//! is allocated on its own), or a logit logsum, with per-mode generalized
//! cost weights, penalties, cutoffs and availability by demand segment.
//! Coverage can instead be stated per mode ("within 15 min by transit or
//! 10 min on foot") through [`CoverageRule::Modes`].
//!
//! Problems ([`Objective`]): minimize impedance (p-median), maximize
//! coverage (MCLP, with backup levels), maximize attendance, minimize the
//! maximum impedance (p-center), maximize market share against
//! competitors (Huff), minimize fixed plus travel cost, and the fewest
//! facilities for a coverage, mean impedance or market share target.
//! Capacities, budgets, required sites, required coverage, equity across
//! segments or modes and a trade-off curve over facility counts combine
//! with them as documented on [`Problem`].
//!
//! Solutions carry a proven bound and gap where one exists: a Lagrangian
//! bound for the min-sum problems, a marginal-gain bound for market share,
//! an independent-set bound for p-center, and exhaustive search on small
//! instances. Results are deterministic for a seed on any thread count.
//!
//! ```
//! use netweevil_facility::*;
//!
//! // Three demand points, two candidate sites, times in seconds.
//! let request = LocationAllocationRequest {
//!     demand: vec![DemandPoint::default(); 3],
//!     candidates: vec![CandidateSite::default(); 2],
//!     layers: vec![ModeLayer {
//!         mode: "walk".into(),
//!         costs: CostMatrix::dense([60.0, 600.0, 300.0, 300.0, 900.0, 120.0]),
//!     }],
//!     combine: ModeCombination::default(),
//!     problem: Problem::with_facilities(
//!         Objective::MinimizeImpedance {
//!             transform: ImpedanceTransform::Linear,
//!             unserved_impedance: None,
//!         },
//!         1,
//!     ),
//!     scenarios: Vec::new(),
//!     options: SolveOptions::default(),
//! };
//! let result = solve(&request).unwrap();
//! assert_eq!(result.solution.chosen, vec![1]);
//! assert_eq!(result.solution.objective.value, 1020.0);
//! ```

mod additive;
mod build;
mod capacity;
mod center;
mod equity;
mod fuse;
mod minsum;
mod model;
mod report;
mod result;
mod solve;
mod sparse;
mod target;
mod transport;

use std::time::Instant;

use anyhow::{Context, Result};
use rayon::prelude::*;

pub use fuse::Prepared;
pub use model::*;
pub use result::*;

/// Solves the request's problem and every scenario over one fusion of the
/// cost layers.
pub fn solve(request: &LocationAllocationRequest) -> Result<LocationAllocationResult> {
    // Wasm without threads cannot build a pool; the solve runs on the caller.
    let threads = if cfg!(all(target_family = "wasm", not(target_feature = "atomics"))) {
        None
    } else {
        request.options.threads
    };
    match threads {
        Some(threads) => rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .build()
            .context("building the solver thread pool")?
            .install(|| solve_here(request)),
        None => solve_here(request),
    }
}

fn solve_here(request: &LocationAllocationRequest) -> Result<LocationAllocationResult> {
    let started = Instant::now();
    let prepared = Prepared::new(
        &request.demand,
        &request.candidates,
        &request.layers,
        &request.combine,
    )?;
    let solution = prepared.solve(&request.problem, None, &request.options)?;
    let scenarios = request
        .scenarios
        .par_iter()
        .map(|scenario| {
            let problem = scenario.problem.as_ref().unwrap_or(&request.problem);
            let solution = prepared
                .solve(problem, scenario.weights.as_deref(), &request.options)
                .with_context(|| format!("scenario '{}'", scenario.name))?;
            Ok(ScenarioSolution {
                name: scenario.name.clone(),
                solution,
            })
        })
        .collect::<Result<_>>()?;
    Ok(LocationAllocationResult {
        modes: prepared.modes().to_vec(),
        solution,
        scenarios,
        prepare_ms: prepared.prepare_ms(),
        total_ms: started.elapsed().as_secs_f64() * 1000.0,
    })
}
