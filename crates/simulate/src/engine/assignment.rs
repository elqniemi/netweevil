//! Iterative assignment toward a dynamic user equilibrium.
//!
//! Each iteration simulates the whole demand with fixed routes. The run
//! gives the mean travel time of each link in each interval. A share of the
//! agents then asks for the fastest route under the times of the interval
//! in the middle of their trip, and takes it when it is clearly faster. The relative
//! gap is the travel time that those agents could save, as a share of the
//! travel time they had. It falls toward zero as fewer agents can gain by
//! changing route.
//!
//! The route of an agent is priced with the link times of one interval, the
//! one in the middle of its trip. Times do not change along the route, and
//! turn costs are left out of the price.

use serde::{Deserialize, Serialize};

use super::*;
use crate::fast_dispatch::RouteOverrides;
use crate::links::build_link_graph;
use crate::wall::par_map;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssignmentReport {
    pub iterations: Vec<AssignmentIteration>,
    /// The last gap is at or below `target_gap`.
    pub converged: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssignmentIteration {
    pub iteration: u32,
    pub agents: u32,
    pub arrived: u32,
    pub mean_travel_time_s: f64,
    /// Agents that compared their route with the fastest one.
    pub replanned: u32,
    /// Agents that changed route for the next iteration.
    pub switched: u32,
    /// Travel time the replanned agents could save, over the travel time
    /// they had.
    pub relative_gap: f64,
    pub wall_time_ms: u64,
}

/// A link is priced above free flow from this ratio on.
const SLOW_RATIO: f32 = 1.02;

pub(crate) async fn run_assignment(runner: SimulationRunner) -> Result<SimulationResult> {
    let config = runner
        .scenario
        .assignment
        .clone()
        .context("scenario has no assignment")?;
    let handle = runner.handle();
    let base_scenario = runner.scenario.clone();
    let profiles = runner.profiles.clone();
    let profile_order = runner.profile_order.clone();
    let network = runner.network.clone();
    let topology = profiles
        .values()
        .next()
        .context("no profile loaded")?
        .topology_arc();
    let context = runner.context.clone();
    drop(runner);
    let links = build_link_graph(&network);
    let seed = base_scenario.scenario.seed;
    let interval_s = config.interval_s;

    // Free-flow time of each link for its fastest fleet.
    let link_freeflow: Vec<f32> = (0..links.link_count())
        .map(|link| {
            links
                .edges(link as u32)
                .iter()
                .map(|edge| {
                    let speed = network
                        .fleet_freeflow_mps
                        .iter()
                        .map(|speeds| speeds[*edge as usize])
                        .fold(0.0f32, f32::max);
                    if speed > 0.0 {
                        network.edge_length_m[*edge as usize] / speed
                    } else {
                        0.0
                    }
                })
                .sum()
        })
        .collect();

    let mut overrides: Arc<RouteOverrides> = Arc::new(Vec::new());
    let mut iterations: Vec<AssignmentIteration> = Vec::new();
    let mut converged = false;
    let mut last: Option<SimulationResult> = None;
    for iteration in 0..config.max_iterations {
        let mut scenario = base_scenario.clone();
        scenario.assignment = None;
        scenario.output.link_intervals = true;
        scenario.output.edge_stats_interval_s = interval_s;
        let mut runner = SimulationRunner::new(scenario, topology.clone(), profiles.clone())?
            .with_handle(&handle)
            .with_context(context.clone())
            .with_queue_options(QueueRunOptions {
                overrides: Some(overrides.clone()),
                collect_plans: true,
                message_prefix: match iterations.last() {
                    Some(previous) => format!(
                        "assignment iteration {}/{} (last gap {:.4}): ",
                        iteration + 1,
                        config.max_iterations,
                        previous.relative_gap
                    ),
                    None => format!(
                        "assignment iteration {}/{}: ",
                        iteration + 1,
                        config.max_iterations
                    ),
                },
                // Routes stay fixed inside an iteration.
                no_reroute_draws: true,
            });
        let mut result = runner.run_once().await?;
        let plans = runner.take_plans();
        let fleets: Vec<(usize, bool)> = runner
            .fleets
            .iter()
            .map(|fleet| (fleet.speed_table, fleet.config.ride_hailing.is_some()))
            .collect();
        drop(runner);
        let wall_time_ms = result.summary.wall_time_ms;
        let simulated_s = result.summary.simulated_s;
        let arrived = result.summary.agents_arrived;
        let travel_time_sum: f64 = plans
            .iter()
            .filter(|plan| plan.arrive_s.is_finite())
            .map(|plan| plan.arrive_s - plan.depart_s)
            .sum();
        let mut entry = AssignmentIteration {
            iteration: iteration + 1,
            agents: result.summary.agents_total,
            arrived,
            mean_travel_time_s: if arrived > 0 {
                travel_time_sum / arrived as f64
            } else {
                0.0
            },
            replanned: 0,
            switched: 0,
            relative_gap: 0.0,
            wall_time_ms,
        };
        if result.summary.cancelled {
            iterations.push(entry);
            last = Some(result);
            break;
        }

        // Cost multiplier of each slow link in each interval.
        let intervals = result.link_intervals.take().unwrap_or_default();
        let multipliers: Vec<FxHashMap<u32, f32>> = intervals
            .intervals
            .iter()
            .map(|interval| {
                let mut slow = FxHashMap::default();
                for index in 0..interval.link.len() {
                    let link = interval.link[index];
                    let freeflow = link_freeflow[link as usize];
                    let ratio = if freeflow > 0.0 && interval.exited[index] > 0 {
                        interval.mean_travel_time_s[index] / freeflow
                    } else {
                        1.0
                    };
                    if ratio > SLOW_RATIO {
                        slow.insert(link, ratio);
                    }
                }
                slow
            })
            .collect();
        result.link_intervals = base_scenario.output.link_intervals.then_some(intervals);

        // The agents that reconsider their route, by speed table and
        // interval.
        let share = if config.replan_share > 0.0 {
            config.replan_share
        } else {
            1.0 / (iteration as f64 + 2.0)
        };
        let mut groups: BTreeMap<(usize, usize), Vec<usize>> = BTreeMap::new();
        for (index, plan) in plans.iter().enumerate() {
            let (table, ride) = fleets[plan.fleet as usize];
            if ride || plan.edges.len() < 2 || multipliers.is_empty() {
                continue;
            }
            let mut rng = SimRng::derive(
                seed ^ 0xA551_6E00,
                ((iteration as u64) << 40) ^ plan.plan_id as u64,
            );
            if !rng.chance(share) {
                continue;
            }
            // The interval in the middle of the trip prices the route.
            let end_s = if plan.arrive_s.is_finite() {
                plan.arrive_s
            } else {
                simulated_s
            };
            let middle_s = plan.depart_s + 0.5 * (end_s - plan.depart_s).max(0.0);
            let bin =
                ((middle_s / interval_s).floor().max(0.0) as usize).min(multipliers.len() - 1);
            groups.entry((table, bin)).or_default().push(index);
        }

        let mut new_routes: Vec<Option<Arc<[u32]>>> = vec![None; plans.len()];
        let mut cost_before = 0.0f64;
        let mut cost_saved = 0.0f64;
        for ((table, bin), members) in groups {
            let slow = &multipliers[bin];
            let base = &profiles[&profile_order[table]];
            let engine = if slow.is_empty() {
                base.clone()
            } else {
                derived_engine(base, |edge| {
                    slow.get(&links.edge_link[edge]).copied().unwrap_or(1.0) as f64
                })?
            };
            let speeds = &network.fleet_freeflow_mps[table];
            let cost = |edges: &[u32]| -> f64 {
                edges
                    .iter()
                    .map(|edge| {
                        let edge = *edge as usize;
                        if speeds[edge] <= 0.0 {
                            return 0.0;
                        }
                        let time = (network.edge_length_m[edge] / speeds[edge]) as f64;
                        time * slow.get(&links.edge_link[edge]).copied().unwrap_or(1.0) as f64
                    })
                    .sum()
            };
            let outcomes: Vec<(f64, f64, Option<Vec<u32>>)> = par_map(&members, |&index| {
                let old = &plans[index].edges;
                let old_cost = cost(old);
                if slow.is_empty() {
                    // Free flow in this interval: the route in use stands.
                    return (old_cost, old_cost, None);
                }
                match engine.edge_path_between_edges(old[0], old[old.len() - 1]) {
                    Ok(Some(path)) => {
                        let new_cost = cost(&path);
                        (old_cost, new_cost.min(old_cost), Some(path))
                    }
                    _ => (old_cost, old_cost, None),
                }
            });
            for (&index, (old_cost, new_cost, path)) in members.iter().zip(outcomes) {
                entry.replanned += 1;
                cost_before += old_cost;
                cost_saved += old_cost - new_cost;
                if let Some(path) = path
                    && new_cost < old_cost * (1.0 - config.switch_threshold)
                {
                    new_routes[index] = Some(Arc::from(path));
                }
            }
        }
        entry.relative_gap = if cost_before > 0.0 {
            cost_saved / cost_before
        } else {
            0.0
        };
        converged = entry.relative_gap <= config.target_gap;
        let last_iteration = converged || iteration + 1 == config.max_iterations;
        if !last_iteration {
            let size = plans
                .iter()
                .map(|plan| plan.plan_id as usize + 1)
                .max()
                .unwrap_or(0);
            let mut next: RouteOverrides = vec![None; size];
            for (plan, new_route) in plans.iter().zip(new_routes) {
                entry.switched += u32::from(new_route.is_some());
                next[plan.plan_id as usize] = Some(new_route.unwrap_or_else(|| plan.edges.clone()));
            }
            overrides = Arc::new(next);
        }
        iterations.push(entry);
        last = Some(result);
        if last_iteration {
            break;
        }
    }

    let mut result = last.context("assignment ran no iteration")?;
    result.scenario = base_scenario;
    result.assignment = Some(AssignmentReport {
        iterations,
        converged,
    });
    Ok(result)
}
