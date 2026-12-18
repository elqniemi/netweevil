use std::collections::{BTreeMap, BinaryHeap, HashMap};

use anyhow::{Context, Result, bail};
use netweevil_core::progress;
use netweevil_core::{CompiledProfileBundle, TopologyBundle};

use crate::*;
use rayon::prelude::*;

mod inbound;
mod labels;
mod merged;
mod seeded;
use labels::{EdgeLabelBuilder, SparseEdgeValues};
use rustc_hash::FxHashMap;
pub use seeded::ServiceAreaSeed;
pub(crate) use seeded::execute_seeded_service_area_with_graph;

pub fn execute_service_area(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    request: &ServiceAreaRequest,
) -> Result<ServiceAreaResult> {
    ensure_no_avoid([&request.temporal.avoid])?;
    ensure_no_cost_model([&request.temporal])?;
    crate::vehicle::ensure_no_vehicle([request.temporal.vehicle.as_ref()])?;
    validate_execution_inputs(topology, metrics)?;
    let routing_graph = build_routing_graph(topology, metrics)?;
    execute_service_area_with_graph(topology, metrics, &routing_graph, request)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ServiceAreaMetricKind {
    DistanceM,
    TravelTimeS,
}

impl From<ServiceAreaThresholdMetric> for ServiceAreaMetricKind {
    fn from(value: ServiceAreaThresholdMetric) -> Self {
        match value {
            ServiceAreaThresholdMetric::DistanceM => Self::DistanceM,
            // Money and generalized-cost bounds reach the kernels as travel
            // time on an impedance engine (see `impedance`).
            ServiceAreaThresholdMetric::TravelTimeS
            | ServiceAreaThresholdMetric::Money
            | ServiceAreaThresholdMetric::GeneralizedCost => Self::TravelTimeS,
        }
    }
}

#[derive(Debug, Clone)]
struct ReachableEdgeInterval {
    edge_index: usize,
    start_fraction: f64,
    end_fraction: f64,
    start_cost: f64,
    end_cost: f64,
    midpoint_cost: f64,
    start_components: BTreeMap<String, f64>,
    end_components: BTreeMap<String, f64>,
}

#[derive(Debug, Clone)]
struct ServiceAreaEdgeComponentRange {
    /// Component totals on the winning path immediately before traversing
    /// the reachable span of this edge.
    before: Vec<f64>,
    /// Component totals at the end of that edge span.
    end: Vec<f64>,
}

#[derive(Debug, Clone)]
pub(crate) struct ServiceAreaOriginExpansion {
    pub(crate) origin_id: String,
    pub(crate) representative_origin: SnappedPoint,
    pub(crate) fallback_used: bool,
    pub(crate) origin_hop_distance_m: Option<f64>,
    /// Labels measure the cost to reach the point instead of from it; see
    /// `inbound` for their mirrored meaning.
    pub(crate) inbound: bool,
    pub(crate) edge_before_costs: SparseEdgeValues,
    pub(crate) edge_end_costs: SparseEdgeValues,
    pub(crate) edge_start_fractions: SparseEdgeValues,
    /// Sparse component labels for reached edges. The vectors are aligned
    /// with `CompiledProfileBundle::components`.
    edge_component_ranges: HashMap<usize, ServiceAreaEdgeComponentRange>,
    /// Edges reached by the expansion, so downstream consumers iterate the
    /// reachable ball instead of every edge in the dataset.
    pub(crate) reached_edges: Vec<u32>,
    pub(crate) diagnostics: Vec<AnalysisDiagnostic>,
    pub(crate) warnings: Vec<String>,
}

impl ServiceAreaOriginExpansion {
    /// About how many bytes the labels take, for the accounting of the
    /// low-memory mode.
    pub(crate) fn heap_bytes(&self) -> u64 {
        // A reached edge has its id, three values and a position entry.
        // With cost components it also has a map entry and two vectors.
        let range_bytes = self
            .edge_component_ranges
            .values()
            .next()
            .map_or(0, |range| 112 + 8 * (range.before.len() + range.end.len()));
        (self.reached_edges.len() * 48 + self.edge_component_ranges.len() * range_bytes) as u64
    }
}

#[derive(Debug, Clone)]
struct ServiceAreaOriginBand {
    origin_id: String,
    facilities_reachable: Option<u32>,
    origin_component_id: Option<u32>,
    fallback_used: bool,
    origin_hop_distance_m: Option<f64>,
    threshold_id: Option<String>,
    band_start_limit: Option<f64>,
    threshold_limit: f64,
    threshold_metric: ServiceAreaThresholdMetric,
    segments: Vec<ReachableEdgeInterval>,
}

#[derive(Debug, Clone)]
struct ServiceAreaOriginResolution {
    seed_candidates: Vec<SnappedPoint>,
    representative_origin: SnappedPoint,
    fallback_used: bool,
    origin_hop_distance_m: Option<f64>,
    diagnostics: Vec<AnalysisDiagnostic>,
    warnings: Vec<String>,
}

pub(crate) fn execute_service_area_with_graph(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    request: &ServiceAreaRequest,
) -> Result<ServiceAreaResult> {
    let inbound = matches!(request.direction, ServiceAreaDirection::Inbound);
    if inbound && request.temporal.is_temporal() {
        bail!("inbound service areas are static; remove departure_time/arrive_by");
    }
    let temporal_runtime = if request.temporal.is_temporal() {
        if request.temporal.arrive_by.is_some() {
            bail!("time-dependent service areas support departure_time, not arrive_by");
        }
        let departure = request
            .temporal
            .departure_time
            .as_deref()
            .context("a temporal service area requires departure_time")?;
        let context = crate::temporal::context_from_request(&request.temporal)?;
        let origin = request
            .origins
            .first()
            .context("a service area requires at least one origin")?;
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
    let search_distance_m = request
        .connectivity
        .max_hop_distance_m
        .unwrap_or(request.snap.max_distance_m)
        .max(request.snap.max_distance_m);
    let thresholds_by_metric = thresholds_for_service_area(request);
    if temporal_runtime.is_some()
        && thresholds_by_metric
            .iter()
            .any(|(metric, _)| !matches!(metric, ServiceAreaMetricKind::TravelTimeS))
    {
        bail!("time-dependent service areas currently require travel_time_s thresholds");
    }
    let mut snap_cache = HashMap::new();
    let search_snap = SnapOptions {
        max_distance_m: search_distance_m,
        ..request.snap.clone()
    };
    let snap_stage = progress::stage(SNAP_STAGE, request.origins.len() as u64);
    let mut origin_candidate_sets = Vec::with_capacity(request.origins.len());
    for origin in &request.origins {
        snap_stage.check()?;
        origin_candidate_sets.push(cached_snap_candidates(
            &mut snap_cache,
            topology,
            routing_graph,
            origin,
            &search_snap,
            !inbound,
        ));
        snap_stage.advance(1);
    }
    drop(snap_stage);
    let (origin_refs, unique_origin_candidates) = intern_candidate_sets(origin_candidate_sets);

    let build_expansion = |origin_set_id: usize,
                           metric_kind: ServiceAreaMetricKind,
                           origin: &LabeledPoint| {
        let max_threshold = thresholds_by_metric
            .iter()
            .find(|(kind, _)| *kind == metric_kind)
            .and_then(|(_, thresholds)| thresholds.last())
            .map(|threshold| threshold.limit)
            .unwrap_or_default();
        if let Some((context, departure)) = temporal_runtime.as_ref() {
            build_temporal_service_area_expansion(
                topology,
                metrics,
                routing_graph,
                origin,
                &unique_origin_candidates[origin_set_id],
                request.snap.max_distance_m,
                &request.connectivity,
                *departure,
                max_threshold,
                context,
            )
        } else if inbound {
            inbound::build_inbound_service_area_expansion(
                topology,
                metrics,
                routing_graph,
                origin,
                &unique_origin_candidates[origin_set_id],
                request.snap.max_distance_m,
                &request.connectivity,
                metric_kind,
                max_threshold,
            )
        } else {
            build_service_area_expansion(
                topology,
                metrics,
                routing_graph,
                origin,
                &unique_origin_candidates[origin_set_id],
                request.snap.max_distance_m,
                &request.connectivity,
                metric_kind,
                max_threshold,
            )
        }
        .map_err(|error| {
            analysis_failure(&error).cloned().unwrap_or_else(|| {
                AnalysisFailure::new(error.to_string(), AnalysisOutcome::Unreachable, Vec::new())
            })
        })
    };
    // An origin without a legal snap is ignored or ends the request.
    let unsnapped_origin = |origin: &LabeledPoint, error: &AnalysisFailure| {
        if matches!(
            request.connectivity.disconnected,
            DisconnectedNetworkMode::IgnoreUnreachable
        ) {
            return Ok(OriginAreas {
                skipped: true,
                diagnostics: error.diagnostics.clone(),
                warnings: vec![format!(
                    "Service-area origin '{}' was ignored because it had no legal snap candidate within policy.",
                    origin.id
                )],
                ..OriginAreas::default()
            });
        }
        Err(anyhow::Error::new(error.clone()))
            .with_context(|| format!("executing service-area origin '{}'", origin.id))
    };

    let budget = crate::low_memory::resolve_budget([request.temporal.memory_budget])?;
    // With overlapping areas every origin's output is its own, so the
    // low-memory mode builds it per origin and keeps no bands.
    let output_per_origin = budget.is_some()
        && matches!(
            request.multi_origin_mode,
            ServiceAreaMultiOriginMode::Overlap
        );
    // With merged areas the low-memory mode folds each origin's bands into
    // the union as they are built, and keeps no bands either.
    let merged_bands = (budget.is_some()
        && matches!(request.multi_origin_mode, ServiceAreaMultiOriginMode::Merge))
    .then(|| std::sync::Mutex::new(merged::MergedBands::default()));
    let mut origin_areas = Vec::with_capacity(request.origins.len());
    if let Some(budget) = budget {
        // Low-memory mode: the origins that share a snap are one group. The
        // groups are worked through in tile order and a group's expansions
        // are dropped as soon as its bands are built, so the run holds the
        // expansions of one group per worker instead of all of them.
        let mut groups = vec![Vec::new(); unique_origin_candidates.len()];
        for (index, origin_ref) in origin_refs.iter().enumerate() {
            if let Ok(origin_set_id) = origin_ref {
                groups[*origin_set_id].push(index);
            }
        }
        let group_points = groups
            .iter()
            .map(|group| {
                let origin = &request.origins[group[0]];
                (origin.lon, origin.lat)
            })
            .collect::<Vec<_>>();
        let order = crate::low_memory::tile_order(&group_points);
        let plan = crate::low_memory::BudgetPlan::new(
            budget,
            crate::low_memory::expansion_worker_bytes(topology.edge_count()),
        );
        let gate = crate::low_memory::ByteGate::new(plan.block_bytes);
        let totals = ServiceAreaOutputTotals::default();
        let stage = progress::stage("service areas", request.origins.len() as u64);
        let built = plan.map_in_order(order.len(), |position| {
            let origin_set_id = order[position] as usize;
            let group = &groups[origin_set_id];
            if stage.is_cancelled() {
                return Vec::new();
            }
            let mut pass = gate.enter();
            // The first origin of a group stands for it, as in the default
            // mode.
            let expansions = thresholds_by_metric
                .iter()
                .map(|(metric_kind, _)| {
                    let expansion =
                        build_expansion(origin_set_id, *metric_kind, &request.origins[group[0]]);
                    (*metric_kind, expansion)
                })
                .collect::<Vec<_>>();
            pass.resize(
                expansions
                    .iter()
                    .filter_map(|(_, expansion)| expansion.as_ref().ok())
                    .map(ServiceAreaOriginExpansion::heap_bytes)
                    .sum(),
            );
            let group_areas = group
                .iter()
                .map(|&index| {
                    let _origin_done = UnitDone(&stage);
                    let mut areas = service_area_origin_bands(
                        topology,
                        metrics,
                        request,
                        &request.origins[index],
                        &thresholds_by_metric,
                        |metric_kind| {
                            expansions
                                .iter()
                                .find(|(kind, _)| *kind == metric_kind)
                                .map(|(_, expansion)| expansion)
                                .expect("an expansion per metric of the request")
                        },
                    )?;
                    if output_per_origin {
                        areas.counts = service_area_output_counts(request, &areas.bands);
                        // Past a limit the request fails once every origin
                        // is counted; its output is not built.
                        if totals.add_within_limits(request, areas.counts) {
                            (areas.segments, areas.features) =
                                service_area_band_output(topology, metrics, request, &areas.bands)?;
                        }
                        areas.bands = Vec::new();
                    }
                    if let Some(merged_bands) = &merged_bands {
                        merged_bands
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .add(index, std::mem::take(&mut areas.bands));
                    }
                    Ok(areas)
                })
                .collect::<Vec<Result<OriginAreas>>>();
            if (position + 1).is_multiple_of(crate::low_memory::SCRATCH_RELEASE_INTERVAL) {
                crate::low_memory::release_search_scratch(topology.edge_count());
            }
            group_areas
        });
        stage.check()?;
        let mut by_origin = (0..request.origins.len()).map(|_| None).collect::<Vec<_>>();
        for (position, group_areas) in built.into_iter().enumerate() {
            let group = &groups[order[position] as usize];
            for (&index, areas) in group.iter().zip(group_areas) {
                by_origin[index] = Some(areas);
            }
        }
        // The first failing origin in request order ends the request, as in
        // the default mode.
        for ((origin, origin_ref), areas) in request.origins.iter().zip(&origin_refs).zip(by_origin)
        {
            origin_areas.push(match (origin_ref, areas) {
                (Err(error), _) => {
                    stage.advance(1);
                    unsnapped_origin(origin, error)?
                }
                (Ok(_), Some(areas)) => areas?,
                (Ok(_), None) => unreachable!("every snapped origin belongs to a group"),
            });
        }
    } else {
        // Expansions are independent per unique (origin, metric) pair; build
        // them in parallel up front and share them afterwards instead of
        // cloning the per-edge cost arrays per origin.
        let mut expansion_jobs: Vec<((usize, ServiceAreaMetricKind), &LabeledPoint)> = Vec::new();
        let mut seen_expansions = std::collections::HashSet::new();
        for (origin, origin_ref) in request.origins.iter().zip(&origin_refs) {
            let Ok(origin_set_id) = origin_ref else {
                continue;
            };
            for (metric_kind, _) in &thresholds_by_metric {
                if seen_expansions.insert((*origin_set_id, *metric_kind)) {
                    expansion_jobs.push(((*origin_set_id, *metric_kind), origin));
                }
            }
        }
        let expansion_stage = progress::stage("service areas", expansion_jobs.len() as u64);
        let expansion_cache: HashMap<
            (usize, ServiceAreaMetricKind),
            std::result::Result<ServiceAreaOriginExpansion, AnalysisFailure>,
        > = expansion_jobs
            .into_par_iter()
            .map(|((origin_set_id, metric_kind), origin)| {
                // A cancelled run drops the expansions; the failure is a
                // stand-in.
                if expansion_stage.is_cancelled() {
                    let cancelled = AnalysisFailure::new(
                        progress::Cancelled.to_string(),
                        AnalysisOutcome::Unreachable,
                        Vec::new(),
                    );
                    return ((origin_set_id, metric_kind), Err(cancelled));
                }
                let expansion = build_expansion(origin_set_id, metric_kind, origin);
                expansion_stage.advance(1);
                ((origin_set_id, metric_kind), expansion)
            })
            .collect();
        expansion_stage.check()?;
        drop(expansion_stage);

        let bands_stage = progress::stage("service area bands", request.origins.len() as u64);
        for (origin, origin_ref) in request.origins.iter().zip(&origin_refs) {
            bands_stage.check()?;
            let _origin_done = UnitDone(&bands_stage);
            origin_areas.push(match origin_ref {
                Err(error) => unsnapped_origin(origin, error)?,
                Ok(origin_set_id) => service_area_origin_bands(
                    topology,
                    metrics,
                    request,
                    origin,
                    &thresholds_by_metric,
                    |metric_kind| {
                        expansion_cache
                            .get(&(*origin_set_id, metric_kind))
                            .expect("expansion precomputed for every snapped origin/metric")
                    },
                )?,
            });
        }
    }

    let mut diagnostics = Vec::new();
    let mut warnings = Vec::new();
    let mut threshold_summaries = Vec::new();
    let mut origin_bands = Vec::new();
    let mut processed_origin_count = 0_usize;
    let mut skipped_origin_count = 0_usize;
    let mut fallback_origin_count = 0_usize;
    let mut counts = ServiceAreaOutputCounts::default();
    let mut segments = Vec::new();
    let mut features = Vec::new();
    for areas in origin_areas {
        if areas.processed {
            processed_origin_count += 1;
        } else if areas.skipped {
            skipped_origin_count += 1;
        }
        fallback_origin_count += areas.fallback_count;
        diagnostics.extend(areas.diagnostics);
        warnings.extend(areas.warnings);
        threshold_summaries.extend(areas.summaries);
        origin_bands.extend(areas.bands);
        counts = counts.plus(areas.counts);
        segments.extend(areas.segments);
        features.extend(areas.features);
    }
    if output_per_origin {
        ensure_service_area_output_counts(request, counts)?;
    } else {
        let origin_bands = match request.multi_origin_mode {
            ServiceAreaMultiOriginMode::Overlap => origin_bands,
            ServiceAreaMultiOriginMode::Merge => match merged_bands {
                Some(merged_bands) => merged_bands
                    .into_inner()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .finish(),
                None => merge_service_area_bands(origin_bands),
            },
            ServiceAreaMultiOriginMode::Cut => cut_service_area_bands(origin_bands),
            ServiceAreaMultiOriginMode::Count => count_service_area_bands(origin_bands),
        };
        if matches!(request.multi_origin_mode, ServiceAreaMultiOriginMode::Merge)
            && processed_origin_count > 1
            && !metrics.components.is_empty()
        {
            warnings.push(
                "Merged multi-origin service-area segments omit cumulative component vectors because the union has no single origin path; use multi_origin_mode=overlap or cut for path-owned labels."
                    .to_string(),
            );
        }

        if matches!(request.multi_origin_mode, ServiceAreaMultiOriginMode::Count)
            && !metrics.components.is_empty()
        {
            warnings.push(
                "Counted service-area segments omit cumulative component vectors because a counted span has no single origin path; use multi_origin_mode=overlap or cut for path-owned labels."
                    .to_string(),
            );
        }

        ensure_service_area_output_limits(request, &origin_bands)?;
        (segments, features) = service_area_band_output(topology, metrics, request, &origin_bands)?;
    }

    let diagnostics = if request.returns.diagnostics {
        diagnostics
    } else {
        Vec::new()
    };

    Ok(ServiceAreaResult {
        analysis_id: request.analysis_id.clone(),
        departure_time: request.temporal.departure_time.clone(),
        scenario_id: temporal_runtime
            .as_ref()
            .and_then(|(context, _)| context.scenario_id.clone()),
        outcome: service_area_result_outcome(
            processed_origin_count,
            skipped_origin_count,
            fallback_origin_count,
        ),
        output_mode: request.output_mode,
        band_mode: request.band_mode,
        boundary_mode: request.boundary_mode,
        multi_origin_mode: request.multi_origin_mode,
        direction: request.direction,
        origin_count: request.origins.len(),
        processed_origin_count,
        skipped_origin_count,
        fallback_origin_count,
        threshold_count: request.thresholds.len(),
        features,
        summaries: threshold_summaries,
        segments,
        diagnostics,
        warnings,
    })
}

/// What one origin adds to a service-area result.
#[derive(Default)]
struct OriginAreas {
    bands: Vec<ServiceAreaOriginBand>,
    summaries: Vec<ServiceAreaThresholdSummary>,
    diagnostics: Vec<AnalysisDiagnostic>,
    warnings: Vec<String>,
    /// An expansion of the origin succeeded.
    processed: bool,
    /// An expansion of the origin failed and the request ignores that.
    skipped: bool,
    fallback_count: usize,
    /// Output of the bands, when the low-memory mode built it per origin;
    /// `bands` is then empty.
    counts: ServiceAreaOutputCounts,
    segments: Vec<ServiceAreaSegment>,
    features: Vec<ServiceAreaFeature>,
}

/// The bands of one snapped origin, from its expansion per metric.
fn service_area_origin_bands<'e>(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    request: &ServiceAreaRequest,
    origin: &LabeledPoint,
    thresholds_by_metric: &[(ServiceAreaMetricKind, Vec<&ServiceAreaThreshold>)],
    expansion_of: impl Fn(
        ServiceAreaMetricKind,
    ) -> &'e std::result::Result<ServiceAreaOriginExpansion, AnalysisFailure>,
) -> Result<OriginAreas> {
    let mut areas = OriginAreas::default();
    for (metric_kind, thresholds) in thresholds_by_metric {
        let expansion = match expansion_of(*metric_kind) {
            Ok(expansion) => expansion,
            Err(error)
                if matches!(
                    request.connectivity.disconnected,
                    DisconnectedNetworkMode::IgnoreUnreachable
                ) =>
            {
                areas.skipped = true;
                areas.diagnostics.extend(error.diagnostics.clone());
                areas.warnings.push(format!(
                    "Service-area origin '{}' was ignored because it could not be reached under the current connectivity policy.",
                    origin.id
                ));
                continue;
            }
            Err(error) => {
                return Err(anyhow::Error::new(error.clone()))
                    .with_context(|| format!("executing service-area origin '{}'", origin.id));
            }
        };

        areas.processed = true;
        if expansion.fallback_used {
            areas.fallback_count += 1;
        }
        areas.diagnostics.extend(expansion.diagnostics.clone());
        areas.warnings.extend(expansion.warnings.clone());

        if matches!(request.band_mode, ServiceAreaBandMode::Unbanded) {
            if let Some(threshold) = thresholds.last() {
                let segments = service_area_intervals_for_threshold(
                    topology,
                    metrics,
                    expansion,
                    *metric_kind,
                    threshold.limit,
                    request.boundary_mode,
                );

                if request.returns.per_threshold_summary {
                    let (reachable_network_length_m, reachable_edge_count) =
                        summarize_service_area_segments(
                            topology,
                            &segments,
                            request.returns.attributes,
                        );
                    areas.summaries.push(ServiceAreaThresholdSummary {
                        origin_id: Some(expansion.origin_id.clone()),
                        band_start_limit: None,
                        threshold_id: None,
                        threshold_limit: threshold.limit,
                        threshold_metric: threshold.metric,
                        fallback_used: expansion.fallback_used,
                        origin_component_id: expansion.representative_origin.component_id,
                        origin_hop_distance_m: expansion.origin_hop_distance_m,
                        reachable_network_length_m,
                        reachable_edge_count,
                    });
                }

                areas.bands.push(ServiceAreaOriginBand {
                    origin_id: expansion.origin_id.clone(),
                    facilities_reachable: None,
                    origin_component_id: expansion.representative_origin.component_id,
                    fallback_used: expansion.fallback_used,
                    origin_hop_distance_m: expansion.origin_hop_distance_m,
                    threshold_id: None,
                    band_start_limit: None,
                    threshold_limit: threshold.limit,
                    threshold_metric: threshold.metric,
                    segments,
                });
            }
        } else {
            let mut previous_limit = None;
            for threshold in thresholds {
                let cumulative = service_area_intervals_for_threshold(
                    topology,
                    metrics,
                    expansion,
                    *metric_kind,
                    threshold.limit,
                    request.boundary_mode,
                );
                let segments = if matches!(request.band_mode, ServiceAreaBandMode::Ring) {
                    let previous = previous_limit.map(|limit| {
                        service_area_intervals_for_threshold(
                            topology,
                            metrics,
                            expansion,
                            *metric_kind,
                            limit,
                            request.boundary_mode,
                        )
                    });
                    difference_service_area_intervals(cumulative, previous.unwrap_or_default())
                } else {
                    cumulative
                };

                if request.returns.per_threshold_summary {
                    let (reachable_network_length_m, reachable_edge_count) =
                        summarize_service_area_segments(
                            topology,
                            &segments,
                            request.returns.attributes,
                        );
                    areas.summaries.push(ServiceAreaThresholdSummary {
                        origin_id: Some(expansion.origin_id.clone()),
                        band_start_limit: previous_limit,
                        threshold_id: threshold.id.clone(),
                        threshold_limit: threshold.limit,
                        threshold_metric: threshold.metric,
                        fallback_used: expansion.fallback_used,
                        origin_component_id: expansion.representative_origin.component_id,
                        origin_hop_distance_m: expansion.origin_hop_distance_m,
                        reachable_network_length_m,
                        reachable_edge_count,
                    });
                }

                areas.bands.push(ServiceAreaOriginBand {
                    origin_id: expansion.origin_id.clone(),
                    facilities_reachable: None,
                    origin_component_id: expansion.representative_origin.component_id,
                    fallback_used: expansion.fallback_used,
                    origin_hop_distance_m: expansion.origin_hop_distance_m,
                    threshold_id: threshold.id.clone(),
                    band_start_limit: previous_limit,
                    threshold_limit: threshold.limit,
                    threshold_metric: threshold.metric,
                    segments,
                });
                previous_limit = Some(threshold.limit);
            }
        }
    }

    Ok(areas)
}

/// The segments and features of `bands`, as the result lists them.
fn service_area_band_output(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    request: &ServiceAreaRequest,
    bands: &[ServiceAreaOriginBand],
) -> std::result::Result<(Vec<ServiceAreaSegment>, Vec<ServiceAreaFeature>), progress::Cancelled> {
    let segments =
        if request.returns.segments || matches!(request.band_mode, ServiceAreaBandMode::Unbanded) {
            build_service_area_segments(topology, metrics, request, bands)
        } else {
            Vec::new()
        };
    let features = if request.returns.geometry || request.returns.attributes {
        build_service_area_features(topology, metrics, request, bands)?
    } else {
        Vec::new()
    };
    Ok((segments, features))
}

/// The sizes that the output limits of a request bound; zero for a part
/// that the request does not return.
#[derive(Debug, Clone, Copy, Default)]
struct ServiceAreaOutputCounts {
    segments: usize,
    features: usize,
    geometry_points: usize,
}

impl ServiceAreaOutputCounts {
    fn plus(self, other: Self) -> Self {
        Self {
            segments: self.segments.saturating_add(other.segments),
            features: self.features.saturating_add(other.features),
            geometry_points: self.geometry_points.saturating_add(other.geometry_points),
        }
    }
}

/// Running output sizes of the origins that the low-memory mode has built.
#[derive(Default)]
struct ServiceAreaOutputTotals(std::sync::Mutex<ServiceAreaOutputCounts>);

impl ServiceAreaOutputTotals {
    /// Adds the sizes of one origin and says whether the totals are still
    /// within the limits of `request`.
    fn add_within_limits(
        &self,
        request: &ServiceAreaRequest,
        counts: ServiceAreaOutputCounts,
    ) -> bool {
        let mut totals = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *totals = totals.plus(counts);
        ensure_service_area_output_counts(request, *totals).is_ok()
    }
}

fn service_area_output_counts(
    request: &ServiceAreaRequest,
    bands: &[ServiceAreaOriginBand],
) -> ServiceAreaOutputCounts {
    let source_segment_count = bands.iter().map(|band| band.segments.len()).sum::<usize>();
    ServiceAreaOutputCounts {
        segments: if request.returns.segments
            || matches!(request.band_mode, ServiceAreaBandMode::Unbanded)
        {
            source_segment_count
        } else {
            0
        },
        features: if request.returns.geometry || request.returns.attributes {
            estimate_service_area_feature_count(request, bands)
        } else {
            0
        },
        geometry_points: if request.returns.geometry {
            estimate_service_area_geometry_points(request, bands)
        } else {
            0
        },
    }
}

fn ensure_service_area_output_limits(
    request: &ServiceAreaRequest,
    bands: &[ServiceAreaOriginBand],
) -> Result<()> {
    ensure_service_area_output_counts(request, service_area_output_counts(request, bands))
}

fn ensure_service_area_output_counts(
    request: &ServiceAreaRequest,
    counts: ServiceAreaOutputCounts,
) -> Result<()> {
    ensure_service_area_limit(
        counts.segments,
        request.returns.max_segments,
        "segments",
        "disable returns.segments, avoid band_mode=none, reduce thresholds/origins, or raise returns.max_segments explicitly",
    )?;
    ensure_service_area_limit(
        counts.features,
        request.returns.max_features,
        "features",
        "request polygon-only output, reduce thresholds/origins, avoid band_mode=none, or raise returns.max_features explicitly",
    )?;
    ensure_service_area_limit(
        counts.geometry_points,
        request.returns.max_geometry_points,
        "geometry_points",
        "request polygon-only output, disable returns.geometry, reduce thresholds/origins, or raise returns.max_geometry_points explicitly",
    )
}

fn ensure_service_area_limit(
    count: usize,
    max_count: usize,
    label: &str,
    advice: &str,
) -> Result<()> {
    if count > max_count {
        bail!(
            "service-area output would contain {} {} but returns.max_{} is {}; {}",
            count,
            label,
            label,
            max_count,
            advice
        );
    }
    Ok(())
}

fn estimate_service_area_feature_count(
    request: &ServiceAreaRequest,
    bands: &[ServiceAreaOriginBand],
) -> usize {
    if matches!(request.band_mode, ServiceAreaBandMode::Unbanded) {
        if matches!(
            request.output_mode,
            ServiceAreaOutputMode::Network | ServiceAreaOutputMode::Both
        ) {
            return bands.iter().map(|band| band.segments.len()).sum();
        }
        return 0;
    }

    bands
        .iter()
        .map(|_| {
            let mut count = 0_usize;
            if matches!(
                request.output_mode,
                ServiceAreaOutputMode::Network | ServiceAreaOutputMode::Both
            ) {
                count += 1;
            }
            if matches!(
                request.output_mode,
                ServiceAreaOutputMode::Polygon | ServiceAreaOutputMode::Both
            ) {
                count += 1;
            }
            count
        })
        .sum()
}

fn estimate_service_area_geometry_points(
    request: &ServiceAreaRequest,
    bands: &[ServiceAreaOriginBand],
) -> usize {
    let source_segment_count = bands.iter().map(|band| band.segments.len()).sum::<usize>();
    let mut point_count = 0_usize;

    if matches!(request.band_mode, ServiceAreaBandMode::Unbanded) {
        if matches!(
            request.output_mode,
            ServiceAreaOutputMode::Network | ServiceAreaOutputMode::Both
        ) {
            point_count = point_count.saturating_add(source_segment_count.saturating_mul(2));
        }
    } else {
        for band in bands {
            if matches!(
                request.output_mode,
                ServiceAreaOutputMode::Network | ServiceAreaOutputMode::Both
            ) {
                point_count = point_count.saturating_add(band.segments.len().saturating_mul(2));
            }
            if matches!(
                request.output_mode,
                ServiceAreaOutputMode::Polygon | ServiceAreaOutputMode::Both
            ) {
                point_count = point_count.saturating_add(band.segments.len().saturating_mul(4) + 1);
            }
        }
    }

    if request.returns.segments || matches!(request.band_mode, ServiceAreaBandMode::Unbanded) {
        point_count = point_count.saturating_add(source_segment_count.saturating_mul(2));
    }

    point_count
}

fn thresholds_for_service_area(
    request: &ServiceAreaRequest,
) -> Vec<(ServiceAreaMetricKind, Vec<&ServiceAreaThreshold>)> {
    let mut distance = request
        .thresholds
        .iter()
        .filter(|threshold| matches!(threshold.metric, ServiceAreaThresholdMetric::DistanceM))
        .collect::<Vec<_>>();
    let mut time = request
        .thresholds
        .iter()
        .filter(|threshold| matches!(threshold.metric, ServiceAreaThresholdMetric::TravelTimeS))
        .collect::<Vec<_>>();
    distance.sort_by(|left, right| left.limit.total_cmp(&right.limit));
    time.sort_by(|left, right| left.limit.total_cmp(&right.limit));

    let mut groups = Vec::new();
    if !distance.is_empty() {
        groups.push((ServiceAreaMetricKind::DistanceM, distance));
    }
    if !time.is_empty() {
        groups.push((ServiceAreaMetricKind::TravelTimeS, time));
    }
    groups
}

pub(crate) fn build_service_area_expansion(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    point: &LabeledPoint,
    candidates: &[SnappedPoint],
    snap_max_distance_m: f64,
    connectivity: &ConnectivityPolicy,
    metric_kind: ServiceAreaMetricKind,
    max_cost: f64,
) -> Result<ServiceAreaOriginExpansion> {
    build_service_area_expansion_with_settle_limit(
        topology,
        metrics,
        routing_graph,
        point,
        candidates,
        snap_max_distance_m,
        connectivity,
        metric_kind,
        max_cost,
        default_phast_settle_limit(topology.edge_count()),
    )
}

/// Exact FIFO one-to-many expansion for departure-time service areas. The
/// settled key retains the restriction-automaton state; per-edge output
/// keeps the best arrival across states for the existing isochrone renderer.
pub(crate) fn build_temporal_service_area_expansion(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    point: &LabeledPoint,
    candidates: &[SnappedPoint],
    snap_max_distance_m: f64,
    connectivity: &ConnectivityPolicy,
    departure: time::OffsetDateTime,
    max_cost: f64,
    context: &TemporalContext,
) -> Result<ServiceAreaOriginExpansion> {
    let resolution =
        resolve_service_area_origin(point, candidates, snap_max_distance_m, connectivity)?;
    let mut labels = EdgeLabelBuilder::new(topology.edge_count());
    let mut dist = HashMap::<SearchStateKey, f64>::new();
    let mut state_components = HashMap::<SearchStateKey, Vec<f64>>::new();
    let track_components = !metrics.components.is_empty();
    let mut heap = BinaryHeap::new();

    for candidate in &resolution.seed_candidates {
        let seeds = if let (Some(edge_id), Some(fraction)) =
            (candidate.snapped_edge_id, candidate.snapped_edge_fraction)
        {
            vec![(edge_id as usize, 1.0 - fraction, fraction)]
        } else {
            routing_graph
                .outgoing_edges(candidate.snapped_node_id as usize)
                .iter()
                .map(|edge| (*edge as usize, 1.0, 0.0))
                .collect()
        };
        for (edge_index, fraction, start_fraction) in seeds {
            let Some(edge_cost) = crate::temporal::evaluate_edge_at(
                topology, metrics, context, edge_index, departure, fraction,
            ) else {
                continue;
            };
            let before = edge_cost.wait_s;
            if before > max_cost {
                continue;
            }
            let end = before + edge_cost.travel_time_s;
            let automaton_state = routing_graph.automaton.transition(0, edge_index);
            let key = SearchStateKey {
                edge_index,
                automaton_state,
            };
            if end + f64::EPSILON >= dist.get(&key).copied().unwrap_or(f64::INFINITY) {
                continue;
            }
            dist.insert(key, end);
            let before_components = zero_component_vector(metrics);
            let end_components = component_vector_from_map(metrics, &edge_cost.components);
            if track_components {
                state_components.insert(key, end_components.clone());
            }
            labels.update(
                edge_index,
                before,
                end,
                start_fraction,
                before_components,
                end_components,
            );
            if end <= max_cost {
                heap.push(State {
                    edge_index,
                    automaton_state,
                    cost: end,
                    score: end,
                });
            }
        }
    }

    while let Some(State {
        edge_index,
        automaton_state,
        cost,
        ..
    }) = heap.pop()
    {
        let key = SearchStateKey {
            edge_index,
            automaton_state,
        };
        if cost > dist.get(&key).copied().unwrap_or(f64::INFINITY) || cost > max_cost {
            continue;
        }
        let path_components = if track_components {
            let Some(components) = state_components.get(&key).cloned() else {
                continue;
            };
            components
        } else {
            Vec::new()
        };
        for transition_index in routing_graph.transition_range(edge_index) {
            let next_edge = routing_graph.transition_edges[transition_index] as usize;
            let at_junction = departure + time::Duration::seconds_f64(cost);
            if !routing_graph
                .automaton
                .is_transition_allowed(automaton_state, next_edge)
                || crate::temporal::turn_restricted_at(
                    topology,
                    metrics,
                    context,
                    &routing_graph.conditional_turns,
                    edge_index,
                    next_edge,
                    at_junction,
                )
            {
                continue;
            }
            let turn_time_s = turn_penalty_seconds(topology, metrics, edge_index, next_edge);
            let requested_entry = departure + time::Duration::seconds_f64(cost + turn_time_s);
            let Some(edge_cost) = crate::temporal::evaluate_edge_at(
                topology,
                metrics,
                context,
                next_edge,
                requested_entry,
                1.0,
            ) else {
                continue;
            };
            let before = cost + turn_time_s + edge_cost.wait_s;
            if before > max_cost {
                continue;
            }
            let end = before + edge_cost.travel_time_s;
            let next_state = routing_graph
                .automaton
                .transition(automaton_state, next_edge);
            let next_key = SearchStateKey {
                edge_index: next_edge,
                automaton_state: next_state,
            };
            if end + f64::EPSILON >= dist.get(&next_key).copied().unwrap_or(f64::INFINITY) {
                continue;
            }
            dist.insert(next_key, end);
            let before_components = path_components.clone();
            let mut end_components = before_components.clone();
            add_component_vector(
                &mut end_components,
                &component_vector_from_map(metrics, &edge_cost.components),
            );
            if track_components {
                state_components.insert(next_key, end_components.clone());
            }
            labels.update(
                next_edge,
                before,
                end,
                0.0,
                before_components,
                end_components,
            );
            if end <= max_cost {
                heap.push(State {
                    edge_index: next_edge,
                    automaton_state: next_state,
                    cost: end,
                    score: end,
                });
            }
        }
    }

    let mut warnings = resolution.warnings;
    warnings.push(
        "Time-dependent service-area expansion used exact FIFO Dijkstra; static PHAST/CCH acceleration was intentionally bypassed."
            .to_string(),
    );
    let (
        reached_edges,
        edge_before_costs,
        edge_end_costs,
        edge_start_fractions,
        edge_component_ranges,
    ) = labels.finish();
    Ok(ServiceAreaOriginExpansion {
        origin_id: point.id.clone(),
        representative_origin: resolution.representative_origin,
        fallback_used: resolution.fallback_used,
        origin_hop_distance_m: resolution.origin_hop_distance_m,
        inbound: false,
        edge_before_costs,
        edge_end_costs,
        edge_start_fractions,
        edge_component_ranges,
        reached_edges,
        diagnostics: resolution.diagnostics,
        warnings,
    })
}

/// Bounded Dijkstra beats a full hierarchy sweep while the reachable ball is
/// small; once the ball grows past a fraction of the graph, the linear PHAST
/// sweep wins. This limit switches from original floating-point distances
/// to quantized hierarchy distances, whose rounding can affect boundaries.
fn default_phast_settle_limit(edge_count: usize) -> usize {
    (edge_count / 8).max(10_000)
}

pub(crate) fn build_service_area_expansion_with_settle_limit(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    point: &LabeledPoint,
    candidates: &[SnappedPoint],
    snap_max_distance_m: f64,
    connectivity: &ConnectivityPolicy,
    metric_kind: ServiceAreaMetricKind,
    max_cost: f64,
    phast_settle_limit: usize,
) -> Result<ServiceAreaOriginExpansion> {
    let resolution =
        resolve_service_area_origin(point, candidates, snap_max_distance_m, connectivity)?;
    let edge_count = topology.edge_count();
    let mut labels = EdgeLabelBuilder::new(edge_count);
    let track_components = !metrics.components.is_empty();
    let turn_seconds = match metric_kind {
        ServiceAreaMetricKind::TravelTimeS => routing_graph.transition_turn_seconds(),
        ServiceAreaMetricKind::DistanceM => None,
    };
    let turn_cost = |transition_index: usize, edge_index: usize, next_edge: usize| match (
        metric_kind,
        turn_seconds,
    ) {
        (ServiceAreaMetricKind::DistanceM, _) => 0.0,
        (_, Some(table)) => table.get(transition_index),
        (_, None) => service_area_turn_cost(topology, metrics, edge_index, next_edge, metric_kind),
    };

    if routing_graph.has_restriction_sequences() {
        // Product-graph Dijkstra: automaton state zero (almost every state)
        // uses the pooled per-edge label array; states inside a
        // restriction prefix use a small hash map.
        SINGLE_SOURCE_SEARCH_SCRATCH.with(|scratch| {
            scratch.prepare(edge_count);
            let mut heap = take_radix_heap();
            let mut restricted_dist = FxHashMap::<(u32, u32), f64>::default();
            let mut state_components = HashMap::<SearchStateKey, Vec<f64>>::new();
            let known = |scratch: &SingleSourceEdgeSearchScratch,
                         restricted_dist: &FxHashMap<(u32, u32), f64>,
                         edge_index: usize,
                         automaton_state: usize| {
                if automaton_state == 0 {
                    scratch.cost(edge_index)
                } else {
                    restricted_dist
                        .get(&(edge_index as u32, automaton_state as u32))
                        .copied()
                        .unwrap_or(f64::INFINITY)
                }
            };
            let improve = |scratch: &mut SingleSourceEdgeSearchScratch,
                           restricted_dist: &mut FxHashMap<(u32, u32), f64>,
                           edge_index: usize,
                           automaton_state: usize,
                           cost: f64| {
                if automaton_state == 0 {
                    scratch.update(edge_index, cost, NO_PREVIOUS_EDGE)
                } else {
                    let slot = restricted_dist
                        .entry((edge_index as u32, automaton_state as u32))
                        .or_insert(f64::INFINITY);
                    if cost + f64::EPSILON >= *slot {
                        return false;
                    }
                    *slot = cost;
                    true
                }
            };
            for candidate in &resolution.seed_candidates {
                for seed in service_area_seed_specs(
                    routing_graph,
                    topology,
                    metrics,
                    candidate,
                    metric_kind,
                ) {
                    let automaton_state = routing_graph.automaton.transition(0, seed.edge_index);
                    if seed.before_cost > max_cost
                        || !improve(
                            scratch,
                            &mut restricted_dist,
                            seed.edge_index,
                            automaton_state,
                            seed.end_cost,
                        )
                    {
                        continue;
                    }
                    let end_components = static_component_vector(
                        metrics,
                        seed.edge_index,
                        1.0 - seed.start_fraction,
                    );
                    if track_components {
                        state_components.insert(
                            SearchStateKey {
                                edge_index: seed.edge_index,
                                automaton_state,
                            },
                            end_components.clone(),
                        );
                    }
                    labels.update(
                        seed.edge_index,
                        seed.before_cost,
                        seed.end_cost,
                        seed.start_fraction,
                        zero_component_vector(metrics),
                        end_components,
                    );
                    if seed.end_cost <= max_cost {
                        heap.push(
                            seed.end_cost,
                            heap_payload(seed.edge_index, automaton_state),
                        );
                    }
                }
            }

            while let Some((cost, payload)) = heap.pop() {
                let (edge_index, automaton_state) = heap_state(payload);
                if cost > known(scratch, &restricted_dist, edge_index, automaton_state)
                    || cost > max_cost
                {
                    continue;
                }
                let path_components = if track_components {
                    let Some(components) = state_components
                        .get(&SearchStateKey {
                            edge_index,
                            automaton_state,
                        })
                        .cloned()
                    else {
                        continue;
                    };
                    components
                } else {
                    Vec::new()
                };

                for transition_index in routing_graph.transition_range(edge_index) {
                    let next_edge = routing_graph.transition_edges[transition_index] as usize;
                    if !routing_graph
                        .automaton
                        .is_transition_allowed(automaton_state, next_edge)
                    {
                        continue;
                    }
                    let Some(edge_cost) =
                        service_area_edge_cost(topology, metrics, next_edge, metric_kind)
                    else {
                        continue;
                    };
                    let next_before = cost + turn_cost(transition_index, edge_index, next_edge);
                    if next_before > max_cost {
                        continue;
                    }
                    let next_end = next_before + edge_cost;
                    let next_state = routing_graph
                        .automaton
                        .transition(automaton_state, next_edge);
                    if !improve(
                        scratch,
                        &mut restricted_dist,
                        next_edge,
                        next_state,
                        next_end,
                    ) {
                        continue;
                    }
                    let (before_components, end_components) = if track_components {
                        let mut end_components = path_components.clone();
                        add_component_vector(
                            &mut end_components,
                            &static_component_vector(metrics, next_edge, 1.0),
                        );
                        state_components.insert(
                            SearchStateKey {
                                edge_index: next_edge,
                                automaton_state: next_state,
                            },
                            end_components.clone(),
                        );
                        (path_components.clone(), end_components)
                    } else {
                        (Vec::new(), Vec::new())
                    };
                    labels.update(
                        next_edge,
                        next_before,
                        next_end,
                        0.0,
                        before_components,
                        end_components,
                    );
                    if next_end <= max_cost {
                        heap.push(next_end, heap_payload(next_edge, next_state));
                    }
                }
            }
            return_radix_heap(heap);
        });
    } else {
        // Components are checked first so a component-bearing profile never
        // customizes deferred PHAST weights it will not use.
        let phast_ready = metrics.components.is_empty()
            && routing_graph
                .acceleration
                .as_ref()
                .is_some_and(|acceleration| {
                    acceleration.metric_weights(metric_kind, topology).is_some()
                });
        // CCH/PHAST stores only scalar customized weights. Without unpacking
        // every winning hierarchy path it cannot recover an exact additive
        // component label, so component-bearing profiles remain on the exact
        // threshold-bounded edge Dijkstra.
        let settle_limit = if phast_ready && metrics.components.is_empty() {
            phast_settle_limit
        } else {
            usize::MAX
        };
        let aborted = SINGLE_SOURCE_SEARCH_SCRATCH.with(|scratch| {
            scratch.prepare(edge_count);
            let mut heap = take_radix_heap();
            let mut path_components = HashMap::<usize, Vec<f64>>::new();
            let mut settled = 0_usize;
            for candidate in &resolution.seed_candidates {
                for seed in service_area_seed_specs(
                    routing_graph,
                    topology,
                    metrics,
                    candidate,
                    metric_kind,
                ) {
                    if seed.before_cost > max_cost {
                        continue;
                    }
                    if !scratch.update(seed.edge_index, seed.end_cost, NO_PREVIOUS_EDGE) {
                        continue;
                    }
                    let end_components = static_component_vector(
                        metrics,
                        seed.edge_index,
                        1.0 - seed.start_fraction,
                    );
                    if track_components {
                        path_components.insert(seed.edge_index, end_components.clone());
                    }
                    labels.update(
                        seed.edge_index,
                        seed.before_cost,
                        seed.end_cost,
                        seed.start_fraction,
                        zero_component_vector(metrics),
                        end_components,
                    );
                    if seed.end_cost <= max_cost {
                        heap.push(seed.end_cost, heap_payload(seed.edge_index, 0));
                    }
                }
            }

            while let Some((cost, payload)) = heap.pop() {
                let (edge_index, _) = heap_state(payload);
                if cost > scratch.cost(edge_index) {
                    continue;
                }
                if cost > max_cost {
                    continue;
                }
                settled += 1;
                if settled > settle_limit {
                    return_radix_heap(heap);
                    return true;
                }
                let current_components = if track_components {
                    path_components
                        .get(&edge_index)
                        .cloned()
                        .unwrap_or_else(|| zero_component_vector(metrics))
                } else {
                    Vec::new()
                };

                for transition_index in routing_graph.transition_range(edge_index) {
                    let next_edge = routing_graph.transition_edges[transition_index] as usize;
                    let Some(edge_cost) =
                        service_area_edge_cost(topology, metrics, next_edge, metric_kind)
                    else {
                        continue;
                    };
                    let next_before = cost + turn_cost(transition_index, edge_index, next_edge);
                    if next_before > max_cost {
                        continue;
                    }
                    let next_end = next_before + edge_cost;
                    if !scratch.update(next_edge, next_end, edge_index as u32) {
                        continue;
                    }
                    let (before_components, end_components) = if track_components {
                        let mut end_components = current_components.clone();
                        add_component_vector(
                            &mut end_components,
                            &static_component_vector(metrics, next_edge, 1.0),
                        );
                        path_components.insert(next_edge, end_components.clone());
                        (current_components.clone(), end_components)
                    } else {
                        (Vec::new(), Vec::new())
                    };
                    labels.update(
                        next_edge,
                        next_before,
                        next_end,
                        0.0,
                        before_components,
                        end_components,
                    );
                    if next_end <= max_cost {
                        heap.push(next_end, heap_payload(next_edge, 0));
                    }
                }
            }
            return_radix_heap(heap);
            false
        });

        if aborted {
            // The reachable ball outgrew the Dijkstra sweet spot: reset the
            // partial recording and redo the expansion with the exact
            // hierarchy sweep instead.
            labels.clear();
            phast_service_area_expansion(
                topology,
                metrics,
                routing_graph,
                &resolution.seed_candidates,
                metric_kind,
                max_cost,
                &mut labels,
            );
        }
    }

    let mut warnings = resolution.warnings;
    if phast_ready_for_metric(routing_graph, metric_kind) && !metrics.components.is_empty() {
        warnings.push(
            "Service-area component vectors used exact threshold-bounded Dijkstra; PHAST was intentionally bypassed because its scalar labels cannot reconstruct additive component vectors."
                .to_string(),
        );
    }
    let (reached_edges, edge_before_costs, edge_end_costs, edge_start_fractions, ranges) =
        labels.finish();
    Ok(ServiceAreaOriginExpansion {
        origin_id: point.id.clone(),
        representative_origin: resolution.representative_origin,
        fallback_used: resolution.fallback_used,
        origin_hop_distance_m: resolution.origin_hop_distance_m,
        inbound: false,
        edge_before_costs,
        edge_end_costs,
        edge_start_fractions,
        edge_component_ranges: ranges,
        reached_edges,
        diagnostics: resolution.diagnostics,
        warnings,
    })
}

thread_local! {
    static SERVICE_AREA_HEAP: std::cell::RefCell<RadixHeap> =
        std::cell::RefCell::new(RadixHeap::default());
}

fn take_radix_heap() -> RadixHeap {
    let mut heap = SERVICE_AREA_HEAP.with(|heap| std::mem::take(&mut *heap.borrow_mut()));
    heap.clear();
    heap
}

fn return_radix_heap(heap: RadixHeap) {
    SERVICE_AREA_HEAP.with(|slot| *slot.borrow_mut() = heap);
}

fn heap_payload(edge_index: usize, automaton_state: usize) -> u64 {
    ((automaton_state as u64) << 32) | edge_index as u64
}

fn heap_state(payload: u64) -> (usize, usize) {
    (
        (payload & u64::from(u32::MAX)) as usize,
        (payload >> 32) as usize,
    )
}

/// Distance labels of the PHAST service-area sweeps, pooled across
/// requests. The sweeps read every state but write only the reached ones,
/// which the touched list resets.
#[derive(Default)]
pub(crate) struct PhastScratch {
    dist: CostArray,
    touched: Vec<u32>,
}

pub(crate) static PHAST_SCRATCH: ScratchPool<PhastScratch> = ScratchPool::new();

impl PhastScratch {
    pub(crate) fn prepare(&mut self, edge_count: usize) {
        let release = release_after(self.dist.len(), self.touched.len());
        self.dist.reset(edge_count, &self.touched, release);
        reset_touched(&mut self.touched, release);
    }

    #[inline]
    pub(crate) fn get(&self, edge_index: usize) -> f64 {
        self.dist.get(edge_index)
    }

    /// Lowers the distance of `edge_index` to `cost` if strictly smaller.
    #[inline]
    pub(crate) fn lower(&mut self, edge_index: usize, cost: f64) -> bool {
        #[allow(clippy::neg_cmp_op_on_partial_ord)]
        if !(cost < self.dist.get(edge_index)) {
            return false;
        }
        if self.dist.is_unreached(edge_index) {
            self.touched.push(edge_index as u32);
        }
        self.dist.set(edge_index, cost);
        true
    }
}

/// Bounded one-to-all search over the quantized service-area metric.
/// Upward Dijkstra and a rank-descending downward sweep produce distances
/// without unpacking paths. Rounding can move labels across the budget.
/// States beyond `max_cost` are kept for partially reachable edges but do
/// not propagate. Nonnegative weights make this cutoff sound within the
/// quantized metric.
fn phast_service_area_expansion(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    seed_candidates: &[SnappedPoint],
    metric_kind: ServiceAreaMetricKind,
    max_cost: f64,
    labels: &mut EdgeLabelBuilder,
) {
    let acceleration = routing_graph
        .acceleration
        .as_ref()
        .expect("PHAST expansion requires acceleration");
    let (upward_weight, downward_weight) = acceleration
        .metric_weights(metric_kind, topology)
        .expect("PHAST expansion requires per-metric weights");
    let edge_count = routing_graph.edge_costs.len();

    PHAST_SCRATCH.with(|dist| {
        dist.prepare(edge_count);
        let mut heap = BinaryHeap::new();
        for candidate in seed_candidates {
            for seed in
                service_area_seed_specs(routing_graph, topology, metrics, candidate, metric_kind)
            {
                if seed.before_cost > max_cost {
                    continue;
                }
                labels.update(
                    seed.edge_index,
                    seed.before_cost,
                    seed.end_cost,
                    seed.start_fraction,
                    Vec::new(),
                    Vec::new(),
                );
                if dist.lower(seed.edge_index, seed.end_cost) {
                    heap.push(State {
                        edge_index: seed.edge_index,
                        automaton_state: 0,
                        cost: seed.end_cost,
                        score: seed.end_cost,
                    });
                }
            }
        }

        // Upward phase: settle the hierarchy states reachable through upward
        // arcs only.
        while let Some(State {
            edge_index, cost, ..
        }) = heap.pop()
        {
            if cost > dist.get(edge_index) {
                continue;
            }
            if cost > max_cost {
                continue;
            }
            let source = acceleration.source.as_ref();
            for slot in source.upward_range(source.edge_rank[edge_index] as usize) {
                let next_edge = source.edge_order[source.upward_head[slot] as usize] as usize;
                let next_cost = cost + netweevil_core::decode_cch_weight(upward_weight[slot]);
                if dist.lower(next_edge, next_cost) {
                    heap.push(State {
                        edge_index: next_edge,
                        automaton_state: 0,
                        cost: next_cost,
                        score: next_cost,
                    });
                }
            }
        }

        // Downward sweep in descending rank order: every downward arc into a
        // state comes from a higher-ranked state whose distance is final.
        let source = acceleration.source.as_ref();
        for rank in (0..source.state_count()).rev() {
            let state = source.edge_order[rank] as usize;
            for slot in source.downward_range(rank) {
                let tail = source.edge_order[source.downward_tail[slot] as usize] as usize;
                let cost = dist.get(tail);
                if !cost.is_finite() || cost > max_cost {
                    continue;
                }
                let next_cost = cost + netweevil_core::decode_cch_weight(downward_weight[slot]);
                dist.lower(state, next_cost);
            }
        }

        for edge_index in 0..edge_count {
            let end_cost = dist.get(edge_index);
            if !end_cost.is_finite() {
                continue;
            }
            let Some(edge_cost) =
                service_area_edge_cost(topology, metrics, edge_index, metric_kind)
            else {
                continue;
            };
            let before_cost = (end_cost - edge_cost).max(0.0);
            if before_cost > max_cost {
                continue;
            }
            labels.update(
                edge_index,
                before_cost,
                end_cost,
                0.0,
                Vec::new(),
                Vec::new(),
            );
        }
    });
}

#[derive(Debug, Clone, Copy)]
struct ServiceAreaSeedSpec {
    edge_index: usize,
    before_cost: f64,
    end_cost: f64,
    start_fraction: f64,
}

fn service_area_seed_specs(
    routing_graph: &RoutingGraph,
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    candidate: &SnappedPoint,
    metric_kind: ServiceAreaMetricKind,
) -> Vec<ServiceAreaSeedSpec> {
    if let (Some(edge_id), Some(fraction)) =
        (candidate.snapped_edge_id, candidate.snapped_edge_fraction)
    {
        let edge_index = edge_id as usize;
        let Some(full_cost) = service_area_edge_cost(topology, metrics, edge_index, metric_kind)
        else {
            return Vec::new();
        };
        let remaining = full_cost * (1.0 - fraction);
        if remaining <= f64::EPSILON {
            return Vec::new();
        }
        return vec![ServiceAreaSeedSpec {
            edge_index,
            before_cost: 0.0,
            end_cost: remaining,
            start_fraction: fraction,
        }];
    }

    routing_graph
        .outgoing_edges(candidate.snapped_node_id as usize)
        .iter()
        .filter_map(|&edge_index| {
            let edge_index = edge_index as usize;
            service_area_edge_cost(topology, metrics, edge_index, metric_kind).and_then(|cost| {
                (cost > f64::EPSILON).then_some(ServiceAreaSeedSpec {
                    edge_index,
                    before_cost: 0.0,
                    end_cost: cost,
                    start_fraction: 0.0,
                })
            })
        })
        .collect()
}

fn zero_component_vector(metrics: &CompiledProfileBundle) -> Vec<f64> {
    vec![0.0; metrics.components.len()]
}

fn static_component_vector(
    metrics: &CompiledProfileBundle,
    edge_index: usize,
    factor: f64,
) -> Vec<f64> {
    metrics
        .components
        .iter()
        .map(|component| {
            let overlay_multiplier =
                if component.overlay_name.is_some() && !component.invert_overlay {
                    0.0
                } else {
                    1.0
                };
            f64::from(*component.edge_values.get(edge_index).unwrap_or(&0.0))
                * factor
                * overlay_multiplier
        })
        .collect()
}

fn component_vector_from_map(
    metrics: &CompiledProfileBundle,
    components: &BTreeMap<String, f64>,
) -> Vec<f64> {
    metrics
        .components
        .iter()
        .map(|component| components.get(&component.name).copied().unwrap_or_default())
        .collect()
}

fn add_component_vector(target: &mut [f64], increment: &[f64]) {
    for (target, increment) in target.iter_mut().zip(increment) {
        *target += increment;
    }
}

fn component_map(metrics: &CompiledProfileBundle, values: &[f64]) -> BTreeMap<String, f64> {
    metrics
        .components
        .iter()
        .zip(values)
        .map(|(component, value)| (component.name.clone(), *value))
        .collect()
}

fn phast_ready_for_metric(
    routing_graph: &RoutingGraph,
    metric_kind: ServiceAreaMetricKind,
) -> bool {
    routing_graph
        .acceleration
        .as_ref()
        .is_some_and(|acceleration| acceleration.has_metric_weights(metric_kind))
}

fn resolve_service_area_origin(
    point: &LabeledPoint,
    candidates: &[SnappedPoint],
    snap_max_distance_m: f64,
    connectivity: &ConnectivityPolicy,
) -> Result<ServiceAreaOriginResolution> {
    let mut warnings = Vec::new();
    let max_hop_distance_m = connectivity
        .max_hop_distance_m
        .unwrap_or(snap_max_distance_m);

    let nearest_candidates = |limit_m: f64| -> Vec<SnappedPoint> {
        let min_distance = candidates
            .iter()
            .filter(|candidate| candidate.snap_distance_m <= limit_m)
            .map(|candidate| candidate.snap_distance_m)
            .min_by(|left, right| left.total_cmp(right));
        candidates
            .iter()
            .filter(|candidate| {
                min_distance.is_some_and(|distance| {
                    candidate.snap_distance_m <= limit_m
                        && (candidate.snap_distance_m - distance).abs() <= 1e-6
                })
            })
            .cloned()
            .collect()
    };

    let strict_candidates = nearest_candidates(snap_max_distance_m);
    let hop_candidates = nearest_candidates(max_hop_distance_m);

    let seed_candidates = match connectivity.disconnected {
        DisconnectedNetworkMode::Strict
        | DisconnectedNetworkMode::IgnoreUnreachable
        | DisconnectedNetworkMode::HopDestinationToNearestReachableComponent => {
            if matches!(
                connectivity.disconnected,
                DisconnectedNetworkMode::HopDestinationToNearestReachableComponent
            ) {
                warnings.push(
                    "connectivity.disconnected=hop_destination_to_nearest_reachable_component has no effect for service-area origins; strict origin snapping was used.".to_string(),
                );
            }
            strict_candidates
        }
        DisconnectedNetworkMode::HopOriginToNearestReachableComponent
        | DisconnectedNetworkMode::HopEitherEnd => {
            if !strict_candidates.is_empty() {
                strict_candidates
            } else {
                hop_candidates
            }
        }
    };

    let Some(representative_origin) = seed_candidates
        .iter()
        .min_by(|left, right| left.snap_distance_m.total_cmp(&right.snap_distance_m))
        .cloned()
    else {
        return Err(route_snap_failure(point, snap_max_distance_m).into());
    };

    let fallback_used = representative_origin.snap_distance_m > snap_max_distance_m;
    let origin_hop_distance_m = fallback_used.then_some(representative_origin.snap_distance_m);
    let mut diagnostics = Vec::new();
    if fallback_used {
        diagnostics.push(AnalysisDiagnostic {
            code: AnalysisDiagnosticCode::FallbackUsed,
            severity: AnalysisDiagnosticSeverity::Warning,
            message: format!(
                "Connectivity fallback hopped service-area origin '{}' {:.1} m to reach component {}.",
                point.id,
                representative_origin.snap_distance_m,
                representative_origin.component_id.unwrap_or_default()
            ),
            point_ids: vec![point.id.clone()],
            component_ids: representative_origin.component_id.into_iter().collect(),
            suggested_actions: vec![],
        });
        warnings.push(format!(
            "Service-area connectivity fallback used a non-network origin hop of {:.1} m for '{}'.",
            representative_origin.snap_distance_m, point.id
        ));
    }

    Ok(ServiceAreaOriginResolution {
        seed_candidates,
        representative_origin,
        fallback_used,
        origin_hop_distance_m,
        diagnostics,
        warnings,
    })
}

pub(crate) fn service_area_edge_cost(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    edge_index: usize,
    metric_kind: ServiceAreaMetricKind,
) -> Option<f64> {
    match metric_kind {
        ServiceAreaMetricKind::DistanceM => Some(topology.routing_edge(edge_index).length_m as f64),
        ServiceAreaMetricKind::TravelTimeS => metrics.edge_metrics[edge_index].travel_time_s(),
    }
}

pub(crate) fn service_area_turn_cost(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    previous_edge_index: usize,
    next_edge_index: usize,
    metric_kind: ServiceAreaMetricKind,
) -> f64 {
    match metric_kind {
        ServiceAreaMetricKind::DistanceM => 0.0,
        ServiceAreaMetricKind::TravelTimeS => {
            turn_penalty_seconds(topology, metrics, previous_edge_index, next_edge_index)
        }
    }
}

fn service_area_intervals_for_threshold(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    expansion: &ServiceAreaOriginExpansion,
    metric_kind: ServiceAreaMetricKind,
    threshold_limit: f64,
    boundary_mode: ServiceAreaBoundaryMode,
) -> Vec<ReachableEdgeInterval> {
    if expansion.inbound {
        return inbound_intervals_for_threshold(
            topology,
            metrics,
            expansion,
            metric_kind,
            threshold_limit,
            boundary_mode,
        );
    }
    let mut segments = Vec::new();
    for (position, &edge_index) in expansion.reached_edges.iter().enumerate() {
        let edge_index = edge_index as usize;
        let before_cost = expansion.edge_before_costs.at(position);
        let end_cost = expansion.edge_end_costs.at(position);
        if !before_cost.is_finite() || !end_cost.is_finite() || threshold_limit <= before_cost {
            continue;
        }
        let start_fraction = expansion.edge_start_fractions.at(position);
        let mut end_fraction = 1.0_f64;
        if matches!(boundary_mode, ServiceAreaBoundaryMode::CutAtBoundary)
            && threshold_limit + f64::EPSILON < end_cost
        {
            let remaining_cost = end_cost - before_cost;
            if remaining_cost <= f64::EPSILON {
                continue;
            }
            let progress = ((threshold_limit - before_cost) / remaining_cost).clamp(0.0, 1.0);
            end_fraction = start_fraction + (1.0 - start_fraction) * progress;
        }
        if end_fraction <= start_fraction + f64::EPSILON {
            continue;
        }
        let midpoint_fraction = (start_fraction + end_fraction) / 2.0;
        let midpoint_progress = if start_fraction >= 1.0 - f64::EPSILON {
            1.0
        } else {
            ((midpoint_fraction - start_fraction) / (1.0 - start_fraction)).clamp(0.0, 1.0)
        };
        let full_edge_cost =
            service_area_edge_cost(topology, metrics, edge_index, metric_kind).unwrap_or_default();
        // The start point sits at progress 0 of the remaining edge span by
        // definition (the generic `(f - start_fraction) / (1 - start_fraction)`
        // formula evaluated at `f = start_fraction`).
        let start_progress = if start_fraction >= 1.0 - f64::EPSILON {
            1.0
        } else {
            0.0
        };
        let end_progress = if start_fraction >= 1.0 - f64::EPSILON {
            1.0
        } else {
            ((end_fraction - start_fraction) / (1.0 - start_fraction)).clamp(0.0, 1.0)
        };
        let start_cost = before_cost + full_edge_cost * (1.0 - start_fraction) * start_progress;
        let end_cost = before_cost + full_edge_cost * (1.0 - start_fraction) * end_progress;
        let midpoint_cost =
            before_cost + full_edge_cost * (1.0 - start_fraction) * midpoint_progress;
        let component_range = expansion.edge_component_ranges.get(&edge_index);
        let before_components = component_range
            .map(|range| range.before.as_slice())
            .unwrap_or(&[]);
        let end_components = component_range
            .map(|range| range.end.as_slice())
            .unwrap_or(&[]);
        let interpolate_components = |progress: f64| {
            let values = before_components
                .iter()
                .zip(end_components)
                .map(|(before, end)| before + (end - before) * progress)
                .collect::<Vec<_>>();
            component_map(metrics, &values)
        };
        segments.push(ReachableEdgeInterval {
            edge_index,
            start_fraction,
            end_fraction,
            start_cost,
            end_cost,
            midpoint_cost,
            start_components: interpolate_components(start_progress),
            end_components: interpolate_components(end_progress),
        });
    }
    normalize_service_area_segments(segments)
}

/// Inbound spans end at the anchor-side fraction `limit` with cost `near`
/// and grow toward fraction 0, where the cost is `far`.
fn inbound_intervals_for_threshold(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    expansion: &ServiceAreaOriginExpansion,
    metric_kind: ServiceAreaMetricKind,
    threshold_limit: f64,
    boundary_mode: ServiceAreaBoundaryMode,
) -> Vec<ReachableEdgeInterval> {
    let mut segments = Vec::new();
    for (position, &edge_index) in expansion.reached_edges.iter().enumerate() {
        let edge_index = edge_index as usize;
        let near = expansion.edge_before_costs.at(position);
        let far = expansion.edge_end_costs.at(position);
        let limit = expansion.edge_start_fractions.at(position);
        if !near.is_finite() || !far.is_finite() || threshold_limit <= near {
            continue;
        }
        let full_edge_cost =
            service_area_edge_cost(topology, metrics, edge_index, metric_kind).unwrap_or_default();
        let cost_at = |fraction: f64| near + full_edge_cost * (limit - fraction);
        let mut start_fraction = 0.0_f64;
        if matches!(boundary_mode, ServiceAreaBoundaryMode::CutAtBoundary)
            && threshold_limit + f64::EPSILON < far
        {
            if full_edge_cost <= f64::EPSILON {
                continue;
            }
            start_fraction = (limit - (threshold_limit - near) / full_edge_cost).clamp(0.0, limit);
        }
        if limit <= start_fraction + f64::EPSILON {
            continue;
        }
        segments.push(ReachableEdgeInterval {
            edge_index,
            start_fraction,
            end_fraction: limit,
            start_cost: cost_at(start_fraction),
            end_cost: near,
            midpoint_cost: cost_at((start_fraction + limit) / 2.0),
            start_components: BTreeMap::new(),
            end_components: BTreeMap::new(),
        });
    }
    normalize_service_area_segments(segments)
}

/// Removes the spans of `previous` from `current` edge by edge. Costs and
/// component vectors of cut ends are interpolated linearly along the span,
/// which holds for both outbound and inbound labels.
fn difference_service_area_intervals(
    current: Vec<ReachableEdgeInterval>,
    previous: Vec<ReachableEdgeInterval>,
) -> Vec<ReachableEdgeInterval> {
    let mut previous_by_edge = BTreeMap::<usize, Vec<(f64, f64)>>::new();
    for interval in previous {
        previous_by_edge
            .entry(interval.edge_index)
            .or_default()
            .push((interval.start_fraction, interval.end_fraction));
    }

    let mut ring = Vec::new();
    for interval in current {
        let mut pieces = vec![(interval.start_fraction, interval.end_fraction)];
        if let Some(cuts) = previous_by_edge.get(&interval.edge_index) {
            for &(cut_start, cut_end) in cuts {
                pieces = pieces
                    .into_iter()
                    .flat_map(|(start, end)| {
                        [(start, end.min(cut_start)), (start.max(cut_end), end)]
                    })
                    .filter(|(start, end)| end > &(start + f64::EPSILON))
                    .collect();
            }
        }
        let span = interval.end_fraction - interval.start_fraction;
        let at = |fraction: f64| {
            if span <= f64::EPSILON {
                0.0
            } else {
                ((fraction - interval.start_fraction) / span).clamp(0.0, 1.0)
            }
        };
        let cost_at = |fraction: f64| {
            interval.start_cost + (interval.end_cost - interval.start_cost) * at(fraction)
        };
        let components_at = |fraction: f64| {
            let progress = at(fraction);
            interval
                .start_components
                .iter()
                .map(|(name, &start)| {
                    let end = interval.end_components.get(name).copied().unwrap_or(start);
                    (name.clone(), start + (end - start) * progress)
                })
                .collect::<BTreeMap<_, _>>()
        };
        for (start, end) in pieces {
            ring.push(ReachableEdgeInterval {
                edge_index: interval.edge_index,
                start_fraction: start,
                end_fraction: end,
                start_cost: cost_at(start),
                end_cost: cost_at(end),
                midpoint_cost: cost_at((start + end) / 2.0),
                start_components: components_at(start),
                end_components: components_at(end),
            });
        }
    }

    normalize_service_area_segments(ring)
}

fn normalize_service_area_segments(
    mut segments: Vec<ReachableEdgeInterval>,
) -> Vec<ReachableEdgeInterval> {
    segments.sort_by(|left, right| {
        left.edge_index
            .cmp(&right.edge_index)
            .then_with(|| left.start_fraction.total_cmp(&right.start_fraction))
            .then_with(|| left.end_fraction.total_cmp(&right.end_fraction))
    });

    let mut merged: Vec<ReachableEdgeInterval> = Vec::new();
    for segment in segments {
        if let Some(previous) = merged.last_mut()
            && previous.edge_index == segment.edge_index
            && segment.start_fraction <= previous.end_fraction + 1e-9
        {
            if segment.end_fraction > previous.end_fraction {
                previous.end_fraction = segment.end_fraction;
                previous.end_cost = segment.end_cost;
                previous.end_components = segment.end_components.clone();
            }
            previous.midpoint_cost = previous.midpoint_cost.min(segment.midpoint_cost);
            continue;
        }
        merged.push(segment);
    }
    merged
}

fn summarize_service_area_segments(
    topology: &TopologyBundle,
    segments: &[ReachableEdgeInterval],
    include_attributes: bool,
) -> (Option<f64>, Option<u64>) {
    if !include_attributes {
        return (None, None);
    }
    let length = segments
        .iter()
        .map(|segment| {
            topology.routing_edge(segment.edge_index).length_m as f64
                * (segment.end_fraction - segment.start_fraction)
        })
        .sum::<f64>();
    let edge_count = segments
        .iter()
        .map(|segment| segment.edge_index)
        .collect::<std::collections::BTreeSet<_>>()
        .len() as u64;
    (Some(length), Some(edge_count))
}

fn merge_service_area_bands(bands: Vec<ServiceAreaOriginBand>) -> Vec<ServiceAreaOriginBand> {
    let mut merged = BTreeMap::<
        (
            Option<String>,
            Option<String>,
            u64,
            ServiceAreaThresholdMetric,
        ),
        Vec<ServiceAreaOriginBand>,
    >::new();
    for band in bands {
        let key = (
            band.threshold_id.clone(),
            band.band_start_limit
                .map(f64::to_bits)
                .map(|bits| bits.to_string()),
            band.threshold_limit.to_bits(),
            band.threshold_metric,
        );
        merged.entry(key).or_default().push(band);
    }

    merged
        .into_values()
        .map(|group| {
            let has_multiple_origins = group
                .iter()
                .map(|band| &band.origin_id)
                .collect::<std::collections::BTreeSet<_>>()
                .len()
                > 1;
            let mut segments = Vec::new();
            let mut fallback_used = false;
            let mut origin_hop_distance_m = None;
            let threshold_id = group[0].threshold_id.clone();
            let band_start_limit = group[0].band_start_limit;
            let threshold_limit = group[0].threshold_limit;
            let threshold_metric = group[0].threshold_metric;
            for band in group {
                fallback_used |= band.fallback_used;
                origin_hop_distance_m = origin_hop_distance_m.or(band.origin_hop_distance_m);
                segments.extend(band.segments);
            }
            let mut segments = normalize_service_area_segments(segments);
            if has_multiple_origins {
                // A union band intentionally erases origin/path ownership.
                // There is no single cumulative vector for its segments.
                for segment in &mut segments {
                    segment.start_components.clear();
                    segment.end_components.clear();
                }
            }
            ServiceAreaOriginBand {
                origin_id: String::new(),
                facilities_reachable: None,
                origin_component_id: None,
                fallback_used,
                origin_hop_distance_m,
                threshold_id,
                band_start_limit,
                threshold_limit,
                threshold_metric,
                segments,
            }
        })
        .collect()
}

fn cut_service_area_bands(bands: Vec<ServiceAreaOriginBand>) -> Vec<ServiceAreaOriginBand> {
    let mut groups = BTreeMap::<
        (
            Option<String>,
            Option<String>,
            u64,
            ServiceAreaThresholdMetric,
        ),
        Vec<ServiceAreaOriginBand>,
    >::new();
    for band in bands {
        let key = (
            band.threshold_id.clone(),
            band.band_start_limit
                .map(f64::to_bits)
                .map(|bits| bits.to_string()),
            band.threshold_limit.to_bits(),
            band.threshold_metric,
        );
        groups.entry(key).or_default().push(band);
    }

    let mut cut = Vec::new();
    for group in groups.into_values() {
        let mut per_origin = BTreeMap::<String, ServiceAreaOriginBand>::new();
        let mut winners = BTreeMap::<usize, (String, ReachableEdgeInterval)>::new();

        for band in group {
            let entry =
                per_origin
                    .entry(band.origin_id.clone())
                    .or_insert_with(|| ServiceAreaOriginBand {
                        origin_id: band.origin_id.clone(),
                        facilities_reachable: band.facilities_reachable,
                        origin_component_id: band.origin_component_id,
                        fallback_used: band.fallback_used,
                        origin_hop_distance_m: band.origin_hop_distance_m,
                        threshold_id: band.threshold_id.clone(),
                        band_start_limit: band.band_start_limit,
                        threshold_limit: band.threshold_limit,
                        threshold_metric: band.threshold_metric,
                        segments: Vec::new(),
                    });
            entry.fallback_used |= band.fallback_used;
            entry.origin_hop_distance_m =
                entry.origin_hop_distance_m.or(band.origin_hop_distance_m);

            for segment in band.segments {
                let winner = winners
                    .entry(segment.edge_index)
                    .or_insert_with(|| (band.origin_id.clone(), segment.clone()));
                if segment.midpoint_cost + f64::EPSILON < winner.1.midpoint_cost
                    || ((segment.midpoint_cost - winner.1.midpoint_cost).abs() <= 1e-9
                        && band.origin_id < winner.0)
                {
                    *winner = (band.origin_id.clone(), segment.clone());
                }
            }
        }

        for (edge_index, (origin_id, winner_segment)) in winners {
            if let Some(band) = per_origin.get_mut(&origin_id) {
                band.segments.push(ReachableEdgeInterval {
                    edge_index,
                    ..winner_segment
                });
            }
        }

        cut.extend(per_origin.into_values().map(|mut band| {
            band.segments = normalize_service_area_segments(band.segments);
            band
        }));
    }

    cut
}

/// Splits the reachable spans of all origins wherever the reach of one
/// origin starts or ends, and puts each piece into one band per number of
/// origins that reach it. A piece takes the lowest cost of those origins.
/// It has no single origin path, so it has no component vectors.
fn count_service_area_bands(bands: Vec<ServiceAreaOriginBand>) -> Vec<ServiceAreaOriginBand> {
    const EPSILON: f64 = 1e-9;
    let mut groups = BTreeMap::<
        (
            Option<String>,
            Option<String>,
            u64,
            ServiceAreaThresholdMetric,
        ),
        Vec<ServiceAreaOriginBand>,
    >::new();
    for band in bands {
        let key = (
            band.threshold_id.clone(),
            band.band_start_limit
                .map(f64::to_bits)
                .map(|bits| bits.to_string()),
            band.threshold_limit.to_bits(),
            band.threshold_metric,
        );
        groups.entry(key).or_default().push(band);
    }

    let mut counted = Vec::new();
    for group in groups.into_values() {
        let fallback_used = group.iter().any(|band| band.fallback_used);
        let mut spans_by_edge = BTreeMap::<usize, Vec<(&str, &ReachableEdgeInterval)>>::new();
        for band in &group {
            for span in &band.segments {
                spans_by_edge
                    .entry(span.edge_index)
                    .or_default()
                    .push((band.origin_id.as_str(), span));
            }
        }

        let mut pieces_by_count = BTreeMap::<u32, Vec<ReachableEdgeInterval>>::new();
        for (edge_index, spans) in spans_by_edge {
            let mut breaks = spans
                .iter()
                .flat_map(|(_, span)| [span.start_fraction, span.end_fraction])
                .collect::<Vec<_>>();
            breaks.sort_by(f64::total_cmp);
            breaks.dedup_by(|next, previous| *next - *previous <= EPSILON);
            for pair in breaks.windows(2) {
                let (start, end) = (pair[0], pair[1]);
                let covering = spans
                    .iter()
                    .filter(|(_, span)| {
                        span.start_fraction <= start + EPSILON && span.end_fraction >= end - EPSILON
                    })
                    .collect::<Vec<_>>();
                let count = covering
                    .iter()
                    .map(|(origin_id, _)| *origin_id)
                    .collect::<std::collections::BTreeSet<_>>()
                    .len() as u32;
                if count == 0 {
                    continue;
                }
                let lowest_cost = |fraction: f64| {
                    covering
                        .iter()
                        .map(|(_, span)| span_cost_at(span, fraction))
                        .fold(f64::INFINITY, f64::min)
                };
                pieces_by_count
                    .entry(count)
                    .or_default()
                    .push(ReachableEdgeInterval {
                        edge_index,
                        start_fraction: start,
                        end_fraction: end,
                        start_cost: lowest_cost(start),
                        end_cost: lowest_cost(end),
                        midpoint_cost: lowest_cost((start + end) / 2.0),
                        start_components: BTreeMap::new(),
                        end_components: BTreeMap::new(),
                    });
            }
        }

        let first = &group[0];
        counted.extend(
            pieces_by_count
                .into_iter()
                .map(|(count, pieces)| ServiceAreaOriginBand {
                    origin_id: String::new(),
                    facilities_reachable: Some(count),
                    origin_component_id: None,
                    fallback_used,
                    origin_hop_distance_m: None,
                    threshold_id: first.threshold_id.clone(),
                    band_start_limit: first.band_start_limit,
                    threshold_limit: first.threshold_limit,
                    threshold_metric: first.threshold_metric,
                    segments: normalize_service_area_segments(pieces),
                }),
        );
    }

    counted
}

/// The cost at `fraction` of the edge, linear between the ends of the span.
fn span_cost_at(span: &ReachableEdgeInterval, fraction: f64) -> f64 {
    let length = span.end_fraction - span.start_fraction;
    if length <= 0.0 {
        return span.start_cost;
    }
    span.start_cost + (span.end_cost - span.start_cost) * (fraction - span.start_fraction) / length
}

fn build_service_area_features(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    request: &ServiceAreaRequest,
    bands: &[ServiceAreaOriginBand],
) -> std::result::Result<Vec<ServiceAreaFeature>, progress::Cancelled> {
    let mut features = Vec::new();
    let stage = progress::stage("service area features", bands.len() as u64);
    for band in bands {
        stage.check()?;
        let _band_done = UnitDone(&stage);
        if matches!(request.band_mode, ServiceAreaBandMode::Unbanded) {
            if matches!(
                request.output_mode,
                ServiceAreaOutputMode::Network | ServiceAreaOutputMode::Both
            ) {
                features.extend(
                    service_area_segments_for_band(topology, metrics, request, band)
                        .into_iter()
                        .map(|segment| ServiceAreaFeature {
                            // A band of the count mode has the count of
                            // every one of its segments.
                            facilities_reachable: band.facilities_reachable,
                            ..service_area_segment_feature(segment)
                        }),
                );
            }
            continue;
        }

        let (reachable_network_length_m, reachable_edge_count) =
            summarize_service_area_segments(topology, &band.segments, request.returns.attributes);
        let origin_id = (!band.origin_id.is_empty()).then_some(band.origin_id.clone());

        if matches!(
            request.output_mode,
            ServiceAreaOutputMode::Network | ServiceAreaOutputMode::Both
        ) {
            features.push(ServiceAreaFeature {
                origin_id: origin_id.clone(),
                facilities_reachable: band.facilities_reachable,
                band_start_limit: band.band_start_limit,
                threshold_id: band.threshold_id.clone(),
                threshold_limit: band.threshold_limit,
                threshold_metric: band.threshold_metric,
                geometry_type: ServiceAreaGeometryType::Network,
                fallback_used: band.fallback_used,
                origin_component_id: band.origin_component_id,
                origin_hop_distance_m: band.origin_hop_distance_m,
                reachable_network_length_m,
                reachable_edge_count,
                edge_id: None,
                edge_index: None,
                source_way_id: None,
                from_node_id: None,
                to_node_id: None,
                start_fraction: None,
                end_fraction: None,
                start_cost: None,
                end_cost: None,
                segment_distance_m: None,
                segment_travel_time_s: None,
                start_components: BTreeMap::new(),
                end_components: BTreeMap::new(),
                geometry: request
                    .returns
                    .geometry
                    .then(|| service_area_network_geometry(topology, &band.segments)),
            });
        }

        if matches!(
            request.output_mode,
            ServiceAreaOutputMode::Polygon | ServiceAreaOutputMode::Both
        ) {
            features.push(ServiceAreaFeature {
                origin_id,
                facilities_reachable: band.facilities_reachable,
                band_start_limit: band.band_start_limit,
                threshold_id: band.threshold_id.clone(),
                threshold_limit: band.threshold_limit,
                threshold_metric: band.threshold_metric,
                geometry_type: ServiceAreaGeometryType::Polygon,
                fallback_used: band.fallback_used,
                origin_component_id: band.origin_component_id,
                origin_hop_distance_m: band.origin_hop_distance_m,
                reachable_network_length_m,
                reachable_edge_count,
                edge_id: None,
                edge_index: None,
                source_way_id: None,
                from_node_id: None,
                to_node_id: None,
                start_fraction: None,
                end_fraction: None,
                start_cost: None,
                end_cost: None,
                segment_distance_m: None,
                segment_travel_time_s: None,
                start_components: BTreeMap::new(),
                end_components: BTreeMap::new(),
                geometry: request.returns.geometry.then(|| {
                    service_area_polygon_geometry(topology, &band.segments, &request.polygon)
                }),
            });
        }
    }

    Ok(features)
}

fn build_service_area_segments(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    request: &ServiceAreaRequest,
    bands: &[ServiceAreaOriginBand],
) -> Vec<ServiceAreaSegment> {
    bands
        .iter()
        .flat_map(|band| service_area_segments_for_band(topology, metrics, request, band))
        .collect()
}

fn service_area_segments_for_band(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    request: &ServiceAreaRequest,
    band: &ServiceAreaOriginBand,
) -> Vec<ServiceAreaSegment> {
    band.segments
        .iter()
        .map(|segment| {
            let edge = topology.routing_edge(segment.edge_index);
            let full_distance_m = edge.length_m as f64;
            let segment_distance_m =
                full_distance_m * (segment.end_fraction - segment.start_fraction);
            let segment_travel_time_s = metrics.edge_metrics[segment.edge_index]
                .travel_time_s()
                .map(|time_s| time_s * (segment.end_fraction - segment.start_fraction));
            ServiceAreaSegment {
                origin_id: (!band.origin_id.is_empty()).then_some(band.origin_id.clone()),
                band_start_limit: band.band_start_limit,
                threshold_id: band.threshold_id.clone(),
                threshold_limit: band.threshold_limit,
                threshold_metric: band.threshold_metric,
                edge_id: segment.edge_index as u32,
                edge_index: segment.edge_index as u32,
                source_way_id: topology.edge_source_way_id(segment.edge_index),
                from_node_id: edge.from.0,
                to_node_id: edge.to.0,
                start_fraction: segment.start_fraction,
                end_fraction: segment.end_fraction,
                start_cost: segment.start_cost,
                end_cost: segment.end_cost,
                segment_distance_m,
                segment_travel_time_s,
                fallback_used: band.fallback_used,
                origin_component_id: band.origin_component_id,
                origin_hop_distance_m: band.origin_hop_distance_m,
                start_components: segment.start_components.clone(),
                end_components: segment.end_components.clone(),
                geometry: request.returns.geometry.then(|| {
                    service_area_network_geometry(topology, std::slice::from_ref(segment))
                }),
            }
        })
        .collect()
}

fn service_area_segment_feature(segment: ServiceAreaSegment) -> ServiceAreaFeature {
    ServiceAreaFeature {
        origin_id: segment.origin_id,
        facilities_reachable: None,
        band_start_limit: segment.band_start_limit,
        threshold_id: segment.threshold_id,
        threshold_limit: segment.threshold_limit,
        threshold_metric: segment.threshold_metric,
        geometry_type: ServiceAreaGeometryType::Segment,
        fallback_used: segment.fallback_used,
        origin_component_id: segment.origin_component_id,
        origin_hop_distance_m: segment.origin_hop_distance_m,
        reachable_network_length_m: Some(segment.segment_distance_m),
        reachable_edge_count: Some(1),
        edge_id: Some(segment.edge_id),
        edge_index: Some(segment.edge_index),
        source_way_id: Some(segment.source_way_id),
        from_node_id: Some(segment.from_node_id),
        to_node_id: Some(segment.to_node_id),
        start_fraction: Some(segment.start_fraction),
        end_fraction: Some(segment.end_fraction),
        start_cost: Some(segment.start_cost),
        end_cost: Some(segment.end_cost),
        segment_distance_m: Some(segment.segment_distance_m),
        segment_travel_time_s: segment.segment_travel_time_s,
        start_components: segment.start_components,
        end_components: segment.end_components,
        geometry: segment.geometry,
    }
}

fn service_area_result_outcome(
    processed_origin_count: usize,
    skipped_origin_count: usize,
    fallback_origin_count: usize,
) -> AnalysisOutcome {
    if processed_origin_count == 0 {
        AnalysisOutcome::Unreachable
    } else if skipped_origin_count > 0 {
        AnalysisOutcome::Partial
    } else if fallback_origin_count > 0 {
        AnalysisOutcome::Degraded
    } else {
        AnalysisOutcome::Legal
    }
}

fn service_area_network_geometry(
    topology: &TopologyBundle,
    segments: &[ReachableEdgeInterval],
) -> serde_json::Value {
    let coordinates = segments
        .iter()
        .map(|segment| service_area_segment_coords(topology, segment))
        .collect::<Vec<_>>();
    serde_json::json!({
        "type": "MultiLineString",
        "coordinates": coordinates,
    })
}

fn service_area_polygon_geometry(
    topology: &TopologyBundle,
    segments: &[ReachableEdgeInterval],
    options: &ServiceAreaPolygonOptions,
) -> serde_json::Value {
    // Trace a concave boundary around the reachable network on a metric
    // grid instead of a convex hull: the polygon hugs the roads that are
    // actually reachable, and enclosed unreachable pockets (water,
    // restricted areas, missing network) become holes.
    let cell_size_m = options
        .cell_size_m
        .unwrap_or(25.0 * options.hull_aggressiveness.max(0.25))
        .max(10.0);
    let cleanup = crate::isochrone_polygon::RingCleanup {
        simplification_tolerance_m: options.simplification_tolerance_m.unwrap_or(0.0),
        denoise: options.denoise.unwrap_or(0.0),
        min_part_area_m2: options.min_part_area_m2.unwrap_or(0.0),
        min_hole_area_m2: options.min_hole_area_m2.unwrap_or(0.0),
    };

    let subsegments = segments
        .iter()
        .flat_map(|segment| {
            // One straight piece per pair of consecutive points.
            let coords = service_area_segment_coords_2d(topology, segment);
            coords
                .windows(2)
                .map(|piece| (piece[0], piece[1]))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let polygons =
        crate::isochrone_polygon::trace_reachable_polygons(&subsegments, cell_size_m, &cleanup);

    if polygons.is_empty() {
        return serde_json::json!({
            "type": "MultiPolygon",
            "coordinates": Vec::<Vec<Vec<[f64; 2]>>>::new(),
        });
    }

    let rings_of = |polygon: &crate::isochrone_polygon::TracedPolygon| -> Vec<Vec<[f64; 2]>> {
        let mut rings = vec![polygon.exterior.clone()];
        rings.extend(polygon.holes.iter().cloned());
        rings
    };

    if polygons.len() == 1 {
        serde_json::json!({
            "type": "Polygon",
            "coordinates": rings_of(&polygons[0]),
        })
    } else {
        serde_json::json!({
            "type": "MultiPolygon",
            "coordinates": polygons.iter().map(rings_of).collect::<Vec<_>>(),
        })
    }
}

fn service_area_segment_coords(
    topology: &TopologyBundle,
    segment: &ReachableEdgeInterval,
) -> Vec<[f64; 3]> {
    // The reached part of the edge along its polyline; a straight edge
    // gives the two interpolated ends.
    let mut coords = Vec::with_capacity(2);
    topology.push_edge_geometry(
        segment.edge_index,
        segment.start_fraction,
        segment.end_fraction,
        true,
        true,
        &mut coords,
    );
    coords
}

fn service_area_segment_coords_2d(
    topology: &TopologyBundle,
    segment: &ReachableEdgeInterval,
) -> Vec<[f64; 2]> {
    service_area_segment_coords(topology, segment)
        .into_iter()
        .map(|[lon, lat, _]| [lon, lat])
        .collect()
}
