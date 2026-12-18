use std::collections::{BTreeMap, HashMap};

use anyhow::{Context, Result, bail};
use netweevil_core::progress;
use netweevil_core::{CompiledProfileBundle, TopologyBundle};

use crate::*;
use rayon::prelude::*;

pub(crate) fn execute_accessibility_with_graph(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    request: &AccessibilityRequest,
) -> Result<AccessibilityResult> {
    validate_execution_inputs(topology, metrics)?;
    let temporal_runtime = if request.origins.temporal.is_temporal() {
        if request.origins.temporal.arrive_by.is_some() {
            bail!("time-dependent accessibility supports departure_time, not arrive_by");
        }
        let departure = request
            .origins
            .temporal
            .departure_time
            .as_deref()
            .context("temporal accessibility requires departure_time")?;
        let context = crate::temporal::context_from_request(&request.origins.temporal)?;
        let origin = request
            .origins
            .points
            .first()
            .context("temporal accessibility requires at least one origin")?;
        let departure = crate::temporal::parse_request_time_at(
            topology, &context, departure, origin.lon, origin.lat,
        )?;
        Some((context, departure))
    } else {
        None
    };
    if let Some((context, _)) = &temporal_runtime {
        crate::temporal::validate_speed_factor_wait_policy(topology, metrics, context)?;
    }
    let temporal_routing_graph;
    let routing_graph =
        if temporal_runtime.is_some() && !routing_graph.includes_temporal_materialized_directions {
            temporal_routing_graph = build_temporal_routing_graph(topology, metrics)?;
            &temporal_routing_graph
        } else {
            routing_graph
        };
    if request.origins.points.is_empty() {
        bail!("accessibility origins must contain at least one point");
    }
    if request.categories.is_empty() {
        bail!("accessibility request must contain at least one destination category");
    }
    if request.max_travel_time_s <= 0.0 {
        bail!("accessibility max_travel_time_s must be positive");
    }

    let mut thresholds = request.thresholds_s.clone();
    thresholds.retain(|threshold| threshold.is_finite() && *threshold > 0.0);
    thresholds.sort_by(|left, right| left.total_cmp(right));
    thresholds.dedup_by(|left, right| (*left - *right).abs() <= f64::EPSILON);
    if thresholds.is_empty() {
        thresholds.push(request.max_travel_time_s);
    }

    let search_distance_m = request
        .origins
        .connectivity
        .max_hop_distance_m
        .unwrap_or(request.origins.snap.max_distance_m)
        .max(request.origins.snap.max_distance_m);
    let mut snap_cache = HashMap::new();
    let search_snap = SnapOptions {
        max_distance_m: search_distance_m,
        ..request.origins.snap.clone()
    };
    let snap_stage = progress::stage(
        SNAP_STAGE,
        (request.origins.points.len()
            + request
                .categories
                .iter()
                .map(|category| category.destinations.points.len())
                .sum::<usize>()) as u64,
    );
    let mut origin_candidate_sets = Vec::with_capacity(request.origins.points.len());
    for origin in &request.origins.points {
        snap_stage.check()?;
        origin_candidate_sets.push(cached_snap_candidates(
            &mut snap_cache,
            topology,
            routing_graph,
            origin,
            &search_snap,
            true,
        ));
        snap_stage.advance(1);
    }
    let (origin_refs, unique_origin_candidates) = intern_candidate_sets(origin_candidate_sets);

    let mut destination_sets = Vec::with_capacity(request.categories.len());
    for category in &request.categories {
        // One cache per category: the snap options differ between them.
        let mut snap_cache = HashMap::new();
        let mut snaps = Vec::with_capacity(category.destinations.points.len());
        for point in &category.destinations.points {
            snap_stage.check()?;
            snaps.push(cached_snap_candidates(
                &mut snap_cache,
                topology,
                routing_graph,
                point,
                &category.destinations.snap,
                false,
            ));
            snap_stage.advance(1);
        }
        let snapped_count = snaps.iter().filter(|snap| snap.is_ok()).count();
        destination_sets.push(CategoryDestinationSnaps {
            category_id: category.category_id.clone(),
            points: category.destinations.points.clone(),
            snaps,
            snapped_count,
        });
    }
    drop(snap_stage);

    let build_expansion = |origin_set_id: usize, origin: &LabeledPoint| {
        if let Some((context, departure)) = temporal_runtime.as_ref() {
            build_temporal_service_area_expansion(
                topology,
                metrics,
                routing_graph,
                origin,
                &unique_origin_candidates[origin_set_id],
                request.origins.snap.max_distance_m,
                &request.origins.connectivity,
                *departure,
                request.max_travel_time_s,
                context,
            )
        } else {
            build_service_area_expansion(
                topology,
                metrics,
                routing_graph,
                origin,
                &unique_origin_candidates[origin_set_id],
                request.origins.snap.max_distance_m,
                &request.origins.connectivity,
                ServiceAreaMetricKind::TravelTimeS,
                request.max_travel_time_s,
            )
        }
        .map_err(|error| {
            analysis_failure(&error).cloned().unwrap_or_else(|| {
                AnalysisFailure::new(error.to_string(), AnalysisOutcome::Unreachable, Vec::new())
            })
        })
    };
    let reached_rows = |expansion: &ServiceAreaOriginExpansion| OriginRows {
        rows: destination_sets
            .iter()
            .map(|category| {
                accessibility_row_for_category(
                    topology,
                    metrics,
                    routing_graph,
                    expansion,
                    category,
                    &thresholds,
                    request.max_travel_time_s,
                    temporal_runtime.as_ref(),
                )
            })
            .collect(),
        diagnostics: expansion.diagnostics.clone(),
        warnings: expansion.warnings.clone(),
        skipped: false,
    };
    let failed_rows =
        |origin: &LabeledPoint, outcome: AnalysisOutcome, error: &AnalysisFailure| OriginRows {
            rows: destination_sets
                .iter()
                .map(|category| {
                    failed_accessibility_row(
                        origin,
                        category,
                        &thresholds,
                        outcome,
                        Some(error.message.clone()),
                        error.diagnostics.clone(),
                    )
                })
                .collect(),
            diagnostics: error.diagnostics.clone(),
            warnings: Vec::new(),
            skipped: true,
        };

    let budget = crate::low_memory::resolve_budget(
        std::iter::once(request.origins.temporal.memory_budget).chain(
            request
                .categories
                .iter()
                .map(|category| category.destinations.temporal.memory_budget),
        ),
    )?;
    let origin_rows = if let Some(budget) = budget {
        // Low-memory mode: the origins that share a snap are one group. The
        // groups are worked through in tile order; a group's expansion is
        // dropped as soon as its rows are built, so the run holds one
        // expansion per worker instead of one per origin.
        let mut groups = vec![Vec::new(); unique_origin_candidates.len()];
        for (index, origin_ref) in origin_refs.iter().enumerate() {
            if let Ok(origin_set_id) = origin_ref {
                groups[*origin_set_id].push(index);
            }
        }
        let group_points = groups
            .iter()
            .map(|group| {
                let origin = &request.origins.points[group[0]];
                (origin.lon, origin.lat)
            })
            .collect::<Vec<_>>();
        let order = crate::low_memory::tile_order(&group_points);
        let plan = crate::low_memory::BudgetPlan::new(
            budget,
            crate::low_memory::expansion_worker_bytes(topology.edge_count()),
        );
        let gate = crate::low_memory::ByteGate::new(plan.block_bytes);
        let stage = progress::stage("accessibility origins", request.origins.points.len() as u64);
        let built = plan.map_in_order(order.len(), |position| {
            let origin_set_id = order[position] as usize;
            let group = &groups[origin_set_id];
            if stage.is_cancelled() {
                return Vec::new();
            }
            let mut pass = gate.enter();
            // The first origin of a group stands for it, as in the default
            // mode.
            let expansion = build_expansion(origin_set_id, &request.origins.points[group[0]]);
            if let Ok(expansion) = &expansion {
                pass.resize(expansion.heap_bytes());
            }
            let group_rows = group
                .iter()
                .map(|&index| {
                    let rows = match &expansion {
                        Ok(expansion) => reached_rows(expansion),
                        Err(error) => {
                            failed_rows(&request.origins.points[index], error.outcome, error)
                        }
                    };
                    stage.advance(1);
                    rows
                })
                .collect::<Vec<_>>();
            if (position + 1).is_multiple_of(crate::low_memory::SCRATCH_RELEASE_INTERVAL) {
                crate::low_memory::release_search_scratch(topology.edge_count());
            }
            group_rows
        });
        stage.check()?;
        let mut by_origin = (0..request.origins.points.len())
            .map(|_| None)
            .collect::<Vec<_>>();
        for (position, group_rows) in built.into_iter().enumerate() {
            let group = &groups[order[position] as usize];
            for (&index, rows) in group.iter().zip(group_rows) {
                by_origin[index] = Some(rows);
            }
        }
        request
            .origins
            .points
            .iter()
            .zip(&origin_refs)
            .zip(by_origin)
            .map(|((origin, origin_ref), rows)| match (origin_ref, rows) {
                (Err(error), _) => {
                    stage.advance(1);
                    failed_rows(origin, AnalysisOutcome::Unreachable, error)
                }
                (Ok(_), Some(rows)) => rows,
                (Ok(_), None) => unreachable!("every snapped origin belongs to a group"),
            })
            .collect::<Vec<_>>()
    } else {
        // Expansions are independent per unique snapped origin; build them in
        // parallel up front and share them afterwards instead of cloning the
        // per-edge cost arrays per origin.
        let mut expansion_jobs: Vec<(usize, &LabeledPoint)> = Vec::new();
        let mut seen_expansions = std::collections::HashSet::new();
        for (origin, origin_ref) in request.origins.points.iter().zip(&origin_refs) {
            let Ok(origin_set_id) = origin_ref else {
                continue;
            };
            if seen_expansions.insert(*origin_set_id) {
                expansion_jobs.push((*origin_set_id, origin));
            }
        }
        let expansion_stage = progress::stage("accessibility origins", expansion_jobs.len() as u64);
        let expansion_cache: HashMap<
            usize,
            std::result::Result<ServiceAreaOriginExpansion, AnalysisFailure>,
        > = expansion_jobs
            .into_par_iter()
            .map(|(origin_set_id, origin)| {
                // A cancelled run drops the expansions; the failure is a
                // stand-in.
                if expansion_stage.is_cancelled() {
                    let cancelled = AnalysisFailure::new(
                        progress::Cancelled.to_string(),
                        AnalysisOutcome::Unreachable,
                        Vec::new(),
                    );
                    return (origin_set_id, Err(cancelled));
                }
                let expansion = build_expansion(origin_set_id, origin);
                expansion_stage.advance(1);
                (origin_set_id, expansion)
            })
            .collect();
        expansion_stage.check()?;
        drop(expansion_stage);

        let rows_stage = progress::stage("accessibility rows", request.origins.points.len() as u64);
        let mut origin_rows = Vec::with_capacity(request.origins.points.len());
        for (origin, origin_ref) in request.origins.points.iter().zip(&origin_refs) {
            rows_stage.check()?;
            let _origin_done = UnitDone(&rows_stage);
            origin_rows.push(match origin_ref {
                Err(error) => failed_rows(origin, AnalysisOutcome::Unreachable, error),
                Ok(origin_set_id) => match expansion_cache
                    .get(origin_set_id)
                    .expect("expansion precomputed for every snapped origin")
                {
                    Ok(expansion) => reached_rows(expansion),
                    Err(error) => failed_rows(origin, error.outcome, error),
                },
            });
        }
        origin_rows
    };

    let mut rows = Vec::new();
    let mut diagnostics = Vec::new();
    let mut warnings = Vec::new();
    let mut skipped_origin_count = 0_usize;
    for origin in origin_rows {
        skipped_origin_count += usize::from(origin.skipped);
        rows.extend(origin.rows);
        diagnostics.extend(origin.diagnostics);
        warnings.extend(origin.warnings);
    }

    let succeeded_count = rows
        .iter()
        .filter(|row| matches!(row.status, BatchItemStatus::Succeeded))
        .count();
    let failed_count = rows
        .iter()
        .filter(|row| matches!(row.status, BatchItemStatus::Failed))
        .count();
    let destination_count = destination_sets
        .iter()
        .map(|category| category.points.len())
        .sum();

    Ok(AccessibilityResult {
        departure_time: request.origins.temporal.departure_time.clone(),
        arrive_by: request.origins.temporal.arrive_by.clone(),
        scenario_id: temporal_runtime
            .as_ref()
            .and_then(|(context, _)| context.scenario_id.clone()),
        origin_count: request.origins.points.len(),
        category_count: request.categories.len(),
        destination_count,
        max_travel_time_s: request.max_travel_time_s,
        thresholds_s: thresholds,
        impedance: AccessibilityImpedance::TravelTime,
        row_count: rows.len(),
        succeeded_count,
        failed_count,
        skipped_origin_count,
        rows,
        diagnostics,
        warnings,
    })
}

/// What one origin adds to the result.
struct OriginRows {
    rows: Vec<AccessibilityCategoryResult>,
    diagnostics: Vec<AnalysisDiagnostic>,
    warnings: Vec<String>,
    skipped: bool,
}

#[derive(Debug, Clone)]
struct CategoryDestinationSnaps {
    category_id: String,
    points: Vec<LabeledPoint>,
    snaps: Vec<std::result::Result<Vec<SnappedPoint>, AnalysisFailure>>,
    snapped_count: usize,
}

fn failed_accessibility_row(
    origin: &LabeledPoint,
    category: &CategoryDestinationSnaps,
    thresholds: &[f64],
    outcome: AnalysisOutcome,
    error: Option<String>,
    diagnostics: Vec<AnalysisDiagnostic>,
) -> AccessibilityCategoryResult {
    AccessibilityCategoryResult {
        origin_id: origin.id.clone(),
        category_id: category.category_id.clone(),
        status: BatchItemStatus::Failed,
        outcome,
        fallback_used: false,
        origin_component_id: None,
        origin_hop_distance_m: None,
        origin_snap_distance_m: None,
        destination_count: category.points.len(),
        snapped_destination_count: category.snapped_count,
        nearest_destination_id: None,
        nearest_travel_time_s: None,
        nearest_destination_snap_distance_m: None,
        counts_within_threshold_s: empty_accessibility_counts(thresholds),
        diagnostics,
        error,
    }
}

fn accessibility_row_for_category(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    expansion: &ServiceAreaOriginExpansion,
    category: &CategoryDestinationSnaps,
    thresholds: &[f64],
    max_travel_time_s: f64,
    temporal_runtime: Option<&(crate::temporal::TemporalContext, time::OffsetDateTime)>,
) -> AccessibilityCategoryResult {
    let mut counts = empty_accessibility_counts(thresholds);
    let mut nearest_destination_id = None;
    let mut nearest_travel_time_s = f64::INFINITY;
    let mut nearest_snap_distance_m = None;

    for (destination, snap_result) in category.points.iter().zip(&category.snaps) {
        let Ok(candidates) = snap_result else {
            continue;
        };
        let mut best_destination_time = f64::INFINITY;
        let mut best_destination_snap_distance = None;
        for candidate in candidates {
            let Some(travel_time_s) = travel_time_to_destination(
                topology,
                metrics,
                routing_graph,
                expansion,
                candidate,
                temporal_runtime,
            ) else {
                continue;
            };
            if travel_time_s + f64::EPSILON < best_destination_time {
                best_destination_time = travel_time_s;
                best_destination_snap_distance = Some(candidate.snap_distance_m);
            }
        }
        if !best_destination_time.is_finite() || best_destination_time > max_travel_time_s {
            continue;
        }
        for threshold in thresholds {
            if best_destination_time <= *threshold + f64::EPSILON {
                let key = accessibility_threshold_key(*threshold);
                *counts.entry(key).or_insert(0) += 1;
            }
        }
        if best_destination_time + f64::EPSILON < nearest_travel_time_s {
            nearest_destination_id = Some(destination.id.clone());
            nearest_travel_time_s = best_destination_time;
            nearest_snap_distance_m = best_destination_snap_distance;
        }
    }

    let found = nearest_destination_id.is_some();
    AccessibilityCategoryResult {
        origin_id: expansion.origin_id.clone(),
        category_id: category.category_id.clone(),
        status: if found {
            BatchItemStatus::Succeeded
        } else {
            BatchItemStatus::Failed
        },
        outcome: if found {
            AnalysisOutcome::Legal
        } else {
            AnalysisOutcome::Unreachable
        },
        fallback_used: expansion.fallback_used,
        origin_component_id: expansion.representative_origin.component_id,
        origin_hop_distance_m: expansion.origin_hop_distance_m,
        origin_snap_distance_m: Some(expansion.representative_origin.snap_distance_m),
        destination_count: category.points.len(),
        snapped_destination_count: category.snapped_count,
        nearest_destination_id,
        nearest_travel_time_s: found.then_some(nearest_travel_time_s),
        nearest_destination_snap_distance_m: nearest_snap_distance_m,
        counts_within_threshold_s: counts,
        diagnostics: Vec::new(),
        error: (!found).then(|| {
            format!(
                "No '{}' destination was reachable within {:.0} seconds.",
                category.category_id, max_travel_time_s
            )
        }),
    }
}

fn empty_accessibility_counts(thresholds: &[f64]) -> BTreeMap<String, usize> {
    thresholds
        .iter()
        .map(|threshold| (accessibility_threshold_key(*threshold), 0_usize))
        .collect()
}

pub(crate) fn accessibility_threshold_key(threshold_s: f64) -> String {
    if (threshold_s.fract()).abs() <= f64::EPSILON {
        format!("{threshold_s:.0}")
    } else {
        threshold_s.to_string()
    }
}

fn travel_time_to_destination(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    expansion: &ServiceAreaOriginExpansion,
    destination: &SnappedPoint,
    temporal_runtime: Option<&(crate::temporal::TemporalContext, time::OffsetDateTime)>,
) -> Option<f64> {
    if let (Some(edge_id), Some(fraction)) = (
        destination.snapped_edge_id,
        destination.snapped_edge_fraction,
    ) {
        let edge_index = edge_id as usize;
        let start_fraction = expansion.edge_start_fractions[edge_index];
        if fraction + f64::EPSILON < start_fraction {
            return None;
        }
        let before_cost = expansion.edge_before_costs[edge_index];
        if !before_cost.is_finite() {
            return None;
        }
        let remaining_fraction = fraction - start_fraction;
        if let Some((context, departure)) = temporal_runtime {
            // Temporal expansions store `before_cost` after any wait on this
            // edge, so this reconstructs the exact edge-entry instant chosen
            // by the expansion. Re-evaluating only the destination fraction
            // preserves edge-entry speed/rule semantics instead of mixing a
            // temporal prefix with the compiled static edge time.
            let entry_time = *departure + time::Duration::seconds_f64(before_cost);
            let edge_cost = crate::temporal::evaluate_edge_at(
                topology,
                metrics,
                context,
                edge_index,
                entry_time,
                remaining_fraction,
            )?;
            return Some(before_cost + edge_cost.wait_s + edge_cost.travel_time_s);
        }
        let edge_cost = service_area_edge_cost(
            topology,
            metrics,
            edge_index,
            ServiceAreaMetricKind::TravelTimeS,
        )?;
        return Some(before_cost + edge_cost * remaining_fraction);
    }

    routing_graph
        .incoming_edges(destination.snapped_node_id as usize)
        .iter()
        .filter_map(|edge_index| expansion.edge_end_costs.get(*edge_index as usize).copied())
        .filter(|cost| cost.is_finite())
        .min_by(|left, right| left.total_cmp(right))
}

pub fn execute_accessibility(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    request: &AccessibilityRequest,
) -> Result<AccessibilityResult> {
    ensure_no_avoid(
        std::iter::once(&request.origins.temporal.avoid).chain(
            request
                .categories
                .iter()
                .map(|category| &category.destinations.temporal.avoid),
        ),
    )?;
    crate::vehicle::ensure_no_vehicle(
        std::iter::once(request.origins.temporal.vehicle.as_ref()).chain(
            request
                .categories
                .iter()
                .map(|category| category.destinations.temporal.vehicle.as_ref()),
        ),
    )?;
    if has_failure_modes(&request.origins.fallback) {
        validate_execution_inputs(topology, metrics)?;
        let degraded =
            cached_failure_mode_bundle(topology, metrics, &request.origins.fallback, None)?;
        return execute_accessibility_with_graph(
            &degraded.topology,
            degraded.metrics.as_ref(),
            &degraded.routing_graph,
            request,
        );
    }
    validate_execution_inputs(topology, metrics)?;
    let routing_graph = build_routing_graph(topology, metrics)?;
    execute_accessibility_with_graph(topology, metrics, &routing_graph, request)
}
