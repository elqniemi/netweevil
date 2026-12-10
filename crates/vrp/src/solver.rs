//! Entry points: compile the request, run the islands, build the result.

use std::time::{Duration, Instant};

use anyhow::{Result, ensure};

use crate::model::{SolveOptions, Stop, VrpProblem};
use crate::problem::{Kind, Problem};
use crate::search::island::{Horizon, Island};
use crate::search::state::EPS;
use crate::search::state::{VIOL_LOAD, VIOL_TIME};
use crate::search::walk::{StopKind, WalkStop, walk};
use crate::solution::{
    Activity, JobRef, Progress, RouteResult, SearchStats, StopReason, Summary, Unassigned,
    UnassignedReason, Visit, VrpSolution,
};

/// Most threads used when the request does not say.
const DEFAULT_MAX_THREADS: usize = 16;
/// Iteration budget when the request sets no limit at all.
const DEFAULT_ITERATIONS: u64 = 10_000;
/// A stagnant island adopts the best solution after this many iterations
/// without improving its own.
const MIGRATE_AFTER: u64 = 4_000;

/// Solves a problem with the given search controls.
pub fn solve(problem: &VrpProblem, options: &SolveOptions) -> Result<VrpSolution> {
    solve_with_progress(problem, options, |_| true)
}

/// Like [`solve`], reporting progress after every synchronisation round.
/// The search stops when the callback returns `false`.
pub fn solve_with_progress(
    problem: &VrpProblem,
    options: &SolveOptions,
    mut on_progress: impl FnMut(&Progress) -> bool,
) -> Result<VrpSolution> {
    let started = Instant::now();
    if let Some(limit) = options.time_limit_s {
        ensure!(
            limit.is_finite() && limit >= 0.0,
            "time limit must be finite and non-negative"
        );
    }
    let p = Problem::compile(problem, options.neighbours)?;
    let warm = warm_start(&p, options)?;
    let available = std::thread::available_parallelism().map_or(1, |count| count.get());
    let mut threads = options
        .threads
        .unwrap_or(available.min(DEFAULT_MAX_THREADS))
        .max(1);
    // Wasm without threads runs one island.
    if cfg!(all(target_family = "wasm", not(target_feature = "atomics"))) {
        threads = 1;
    }
    if p.n_act <= 2 {
        threads = 1;
    }
    let deadline = options
        .time_limit_s
        .map(|limit| started + Duration::from_secs_f64(limit));
    let unlimited = options.time_limit_s.is_none()
        && options.max_iterations.is_none()
        && options.max_iterations_without_improvement.is_none()
        && options.target_cost.is_none();
    let max_iterations = match options.max_iterations {
        Some(limit) => limit,
        None if unlimited => DEFAULT_ITERATIONS,
        None => u64::MAX,
    };
    let round_size = (200_000 / p.n_act.max(1) as u64).clamp(100, 2_000);

    let mut islands: Vec<Island> = (0..threads)
        .map(|index| Island::new(&p, options.seed, index as u64))
        .collect();
    run_parallel(&mut islands, |_, island| {
        island.construct(warm.as_deref(), started);
    });

    let mut best = Best {
        routes: Vec::new(),
        cost: f64::INFINITY,
        elapsed_s: 0.0,
        iteration: 0,
    };
    let mut done = 0u64;
    let mut rounds = 0u64;
    let mut stale = 0u64;
    let mut cancelled = false;
    let stop_reason = loop {
        let mut improved = false;
        for island in &islands {
            if island.best_cost < best.cost - EPS {
                best.cost = island.best_cost;
                best.routes.clone_from(&island.best_routes);
                best.elapsed_s = island.best_elapsed_s;
                best.iteration = total_iterations(&islands);
                improved = true;
            }
        }
        if improved {
            stale = 0;
        }
        if rounds > 0 || improved {
            let progress = Progress {
                elapsed_s: started.elapsed().as_secs_f64(),
                iterations: total_iterations(&islands),
                best_cost: best.cost.is_finite().then_some(best.cost),
                improved,
            };
            if !on_progress(&progress) {
                cancelled = true;
                break StopReason::Cancelled;
            }
        }
        if let Some(target) = options.target_cost
            && best.cost <= target
        {
            break StopReason::TargetCost;
        }
        if done >= max_iterations {
            break StopReason::MaxIterations;
        }
        if let Some(limit) = options.max_iterations_without_improvement
            && stale >= limit
        {
            break StopReason::NoImprovement;
        }
        if let Some(deadline) = deadline
            && Instant::now() >= deadline
        {
            break StopReason::TimeLimit;
        }
        let mut step = round_size.min(max_iterations - done);
        if let Some(limit) = options.max_iterations_without_improvement {
            step = step.min(limit - stale);
        }
        // Without an iteration budget the schedule follows the clock, or
        // cycles when there is no budget at all.
        let cycle = if max_iterations == u64::MAX {
            options
                .max_iterations_without_improvement
                .unwrap_or(DEFAULT_ITERATIONS)
                .max(1)
        } else {
            max_iterations
        };
        let horizon = Horizon {
            deadline,
            time_limit_s: options.time_limit_s,
            progress: if options.time_limit_s.is_some() && max_iterations == u64::MAX {
                0.0
            } else {
                (done % cycle) as f64 / cycle as f64
            },
            progress_per_iteration: if options.time_limit_s.is_some() && max_iterations == u64::MAX
            {
                0.0
            } else {
                1.0 / cycle as f64
            },
        };
        run_parallel(&mut islands, |_, island| {
            island.run(step, &horizon, started);
        });
        done += step;
        stale += step;
        rounds += 1;
        // Islands that have stopped improving continue from the best.
        if best.cost.is_finite() {
            for island in &mut islands {
                if island.since_best >= MIGRATE_AFTER && island.best_cost > best.cost + EPS {
                    island.adopt(&best.routes, started);
                }
            }
        }
    };

    let iterations = total_iterations(&islands);
    let (routes, dropped) = if best.cost.is_finite() {
        (best.routes, Vec::new())
    } else {
        // Nothing complete was found: drop what breaks limits.
        let island = &mut islands[0];
        let dropped = island.repair();
        (island.search.st.export(), dropped)
    };
    let stats = SearchStats {
        iterations,
        elapsed_s: 0.0,
        best_found_at_s: best.elapsed_s,
        best_found_at_iteration: best.iteration,
        threads,
        rounds,
        stop_reason,
        deterministic: !cancelled && stop_reason != StopReason::TimeLimit,
        simulated_moves: p.exact,
    };
    drop(islands);
    let mut solution = build_solution(&p, &routes, &dropped, stats);
    solution.stats.elapsed_s = started.elapsed().as_secs_f64();
    Ok(solution)
}

struct Best {
    routes: Vec<Vec<u32>>,
    cost: f64,
    elapsed_s: f64,
    iteration: u64,
}

fn total_iterations(islands: &[Island]) -> u64 {
    islands.iter().map(|island| island.iterations).sum()
}

/// Runs `work` on every island, each on its own thread.
fn run_parallel<'a>(islands: &mut [Island<'a>], work: impl Fn(usize, &mut Island<'a>) + Sync) {
    let Some((first, rest)) = islands.split_first_mut() else {
        return;
    };
    if rest.is_empty() {
        work(0, first);
        return;
    }
    let work = &work;
    std::thread::scope(|scope| {
        for (index, island) in rest.iter_mut().enumerate() {
            scope.spawn(move || work(index + 1, island));
        }
        work(0, first);
    });
}

/// Turns the caller's routes into node lists, one per vehicle. Stops that
/// cannot stay (duplicates, unknown indices, half a shipment, missing
/// skills, a second group member) are dropped for the solver to place.
fn warm_start(p: &Problem, options: &SolveOptions) -> Result<Option<Vec<Vec<u32>>>> {
    if options.initial_routes.is_empty() {
        return Ok(None);
    }
    let mut routes: Vec<Vec<u32>> = p
        .vehicles
        .iter()
        .map(|vt| {
            let vehicle = &p.vtypes[*vt as usize];
            vec![vehicle.start, vehicle.end]
        })
        .collect();
    let mut first_of_type = vec![0usize; p.vtypes.len()];
    let mut offset = 0;
    for (index, vehicle) in p.vtypes.iter().enumerate() {
        first_of_type[index] = offset;
        offset += vehicle.count;
    }
    let mut used = vec![0usize; p.vtypes.len()];
    let mut taken = vec![false; p.n_act];
    let mut group_taken = vec![false; p.groups.len()];
    for route in &options.initial_routes {
        ensure!(
            route.vehicle_type < p.vtypes.len(),
            "initial route names vehicle type {}, which does not exist",
            route.vehicle_type
        );
        let vehicle = &p.vtypes[route.vehicle_type];
        if used[route.vehicle_type] >= vehicle.count {
            continue;
        }
        let acts: Vec<u32> = route
            .stops
            .iter()
            .filter_map(|stop| p.act_of(*stop))
            .collect();
        let mut nodes = vec![vehicle.start];
        for (position, act) in acts.iter().copied().enumerate() {
            let job = &p.jobs[p.act_job[act as usize] as usize];
            if taken[act as usize] || job.mask & !vehicle.mask != 0 {
                continue;
            }
            let keep = match p.kind[act as usize] {
                Kind::Client => match job.group {
                    Some(group) => !std::mem::replace(&mut group_taken[group as usize], true),
                    None => true,
                },
                Kind::Pickup => {
                    acts[position + 1..].contains(&(act + 1)) && !taken[act as usize + 1]
                }
                Kind::Delivery => nodes.contains(&(act - 1)),
            };
            if keep {
                taken[act as usize] = true;
                nodes.push(act);
            }
        }
        if nodes.len() > 1 {
            nodes.push(vehicle.end);
            routes[first_of_type[route.vehicle_type] + used[route.vehicle_type]] = nodes;
            used[route.vehicle_type] += 1;
        }
    }
    Ok(Some(routes))
}

fn job_ref(p: &Problem, job: usize) -> JobRef {
    if job < p.n_clients {
        JobRef::Client(job)
    } else {
        JobRef::Shipment(job - p.n_clients)
    }
}

fn visit_of(p: &Problem, stop: &WalkStop) -> Visit {
    let activity = match stop.kind {
        StopKind::Start => Activity::Start {
            depot: p.depot_of(stop.node),
        },
        StopKind::End => Activity::End {
            depot: p.depot_of(stop.node),
        },
        StopKind::Reload => Activity::Reload {
            depot: p.depot_of(stop.node).unwrap_or(0),
        },
        StopKind::Break(index) => Activity::Break { index },
        StopKind::Visit => match p.stop_of(stop.node) {
            Stop::Client(client) => Activity::Client { client },
            Stop::Pickup(shipment) => Activity::Pickup { shipment },
            Stop::Delivery(shipment) => Activity::Delivery { shipment },
        },
    };
    Visit {
        activity,
        location: p.node_location[stop.node as usize],
        arrival: stop.arrival,
        start: stop.start,
        departure: stop.departure,
        waiting: (stop.start - stop.arrival).max(0.0),
        distance: stop.distance,
        load: stop.load[..p.user_dims].to_vec(),
    }
}

fn build_solution(
    p: &Problem,
    routes: &[Vec<u32>],
    dropped: &[(u32, u8)],
    stats: SearchStats,
) -> VrpSolution {
    let mut summary = Summary::default();
    let mut results = Vec::new();
    let mut assigned = vec![false; p.jobs.len()];
    let mut stops = Vec::new();
    let mut type_start = 0;
    let mut current_type = u32::MAX;
    for (index, nodes) in routes.iter().enumerate() {
        let vt_index = p.vehicles[index];
        if vt_index != current_type {
            current_type = vt_index;
            type_start = index;
        }
        if nodes.len() <= 2 {
            continue;
        }
        let vt = &p.vtypes[vt_index as usize];
        let out = walk(p, vt, nodes, Some(&mut stops));
        for node in nodes {
            if p.is_act(*node) {
                assigned[p.act_job[*node as usize] as usize] = true;
            }
        }
        summary.vehicles_used += 1;
        summary.distance += out.dist;
        summary.duration += out.dur;
        summary.waiting += out.wait;
        summary.overtime += out.overtime;
        summary.makespan = summary.makespan.max(out.dur);
        summary.fixed_cost += vt.fixed;
        summary.distance_cost += vt.unit_dist * out.dist;
        summary.duration_cost += vt.unit_dur * out.dur;
        summary.overtime_cost += vt.unit_over * out.overtime;
        summary.lateness_cost += out.lateness_cost;
        results.push(RouteResult {
            vehicle_type: vt_index as usize,
            vehicle: index - type_start,
            visits: stops.iter().map(|stop| visit_of(p, stop)).collect(),
            distance: out.dist,
            duration: out.dur,
            start_time: out.start_time,
            end_time: out.end_time,
            waiting: out.wait,
            overtime: out.overtime,
            trips: 1 + stops
                .iter()
                .filter(|stop| stop.kind == StopKind::Reload)
                .count(),
            cost: out.cost(vt),
        });
    }
    summary.makespan_cost = p.makespan_cost * summary.makespan;

    let mut unassigned = Vec::new();
    let mut feasible = true;
    for (index, job) in p.jobs.iter().enumerate() {
        if assigned[index] {
            continue;
        }
        let group_state = job.group.map(|group| {
            let details = &p.groups[group as usize];
            let served = details.jobs.iter().any(|member| assigned[*member as usize]);
            (served, details.required)
        });
        let was_dropped = dropped.iter().find(|entry| entry.0 as usize == index);
        let reason = if let Some((_, flags)) = was_dropped {
            if flags & VIOL_LOAD != 0 {
                UnassignedReason::Capacity
            } else if flags & VIOL_TIME != 0 {
                UnassignedReason::Time
            } else {
                UnassignedReason::Distance
            }
        } else if !job.assignable {
            UnassignedReason::NoCompatibleVehicle
        } else {
            match group_state {
                Some((true, _)) => UnassignedReason::GroupAlternative,
                Some((false, true)) => UnassignedReason::GroupUnserved,
                _ => UnassignedReason::NotProfitable,
            }
        };
        match group_state {
            Some((served, required)) => feasible &= served || !required,
            None => feasible &= !job.required,
        }
        if !job.required {
            summary.uncollected_prizes += job.prize;
        }
        unassigned.push(Unassigned {
            job: job_ref(p, index),
            reason,
        });
    }
    let cost = summary.fixed_cost
        + summary.distance_cost
        + summary.duration_cost
        + summary.overtime_cost
        + summary.lateness_cost
        + summary.makespan_cost
        + summary.uncollected_prizes;
    VrpSolution {
        feasible,
        cost,
        summary,
        routes: results,
        unassigned,
        stats,
    }
}
