mod acceleration;
mod automaton;
mod avoid_engine;
mod cch_query;
mod cost_engine;
mod cost_requests;
mod detached;
mod exact;
mod fallback;
mod graph;
mod many_to_many;
mod network_patch;
mod new_states;
mod patched_graph;
mod radix_heap;
mod recustomize;
mod restricted_astar;
mod scratch_pool;
mod search_arrays;
mod search_memory;
mod shared_structure;
mod sparse_matrix;
mod state_heap;
mod vehicle_engine;
mod zeroed_array;

pub(crate) use acceleration::*;
pub(crate) use automaton::*;
pub(crate) use avoid_engine::*;
pub use cch_query::hierarchy_route_search_count;
pub(crate) use cch_query::*;
pub(crate) use cost_engine::*;
pub(crate) use detached::*;
pub use exact::with_separate_orientation_searches;
pub(crate) use exact::*;
pub(crate) use fallback::*;
pub(crate) use graph::*;
pub use many_to_many::SparseMatrixStats;
pub(crate) use many_to_many::*;
pub use network_patch::{
    EdgeAdjustment, EdgeEdit, NetworkPatch, NetworkPatchBuilder, PatchPreparation, PatchReport,
};
pub(crate) use network_patch::{GraphChanges, static_edge_cost};
pub(crate) use new_states::customize_new_states;
pub(crate) use radix_heap::*;
pub(crate) use recustomize::*;
pub(crate) use restricted_astar::*;
pub use restricted_astar::{compile_lower_bound_weights, stores_lower_bound_weights};
pub(crate) use scratch_pool::*;
pub use search_arrays::compile_routing_graph;
pub(crate) use search_arrays::*;
pub(crate) use search_memory::*;
pub use search_memory::{SPARSE_SEARCH_STATES, SearchMemory, search_memory, set_search_memory};
pub(crate) use shared_structure::*;
pub use sparse_matrix::{SparseCostMatrix, SparseCostRequest};
pub(crate) use state_heap::*;
pub(crate) use vehicle_engine::*;
pub(crate) use zeroed_array::*;

use std::cmp::Ordering;
use std::sync::Arc;

use anyhow::Result;
use netweevil_core::{
    CompiledProfileBundle, DatasetAccelerationBundle, EDGE_FLAG_JUNCTION_CONTROL,
    EDGE_FLAG_ROUNDABOUT, EDGE_FLAG_TARGET_TRAFFIC_SIGNAL, TopologyBundle,
};
use netweevil_profile::ReturnConfig;

use crate::*;

pub struct PreparedRoutingEngine {
    topology: Arc<TopologyBundle>,
    metrics: Arc<CompiledProfileBundle>,
    default_routing_graph: RoutingGraph,
    ignore_multi_edge_restrictions_graph: Option<RoutingGraph>,
    /// Engines for recent request avoid sets (see `avoid_engine`).
    avoid_engines: DerivedEngineCache<AvoidEngineKey>,
    /// Engines for recent request vehicles (see `vehicle_engine`), keyed by
    /// the edges they exclude.
    vehicle_engines: DerivedEngineCache<Vec<u32>>,
    /// Set on engines built for an avoid set; their metric already applies it.
    avoid_applied: bool,
    /// Engines for recent request cost models (see `cost_engine`).
    cost_engines: DerivedEngineCache<CostEngineKey>,
    /// Set on engines built for a cost model; their metric already applies it.
    cost: Option<Arc<ResolvedCostModel>>,
    /// Customization tables for metrics derived from this engine's.
    customizer: Arc<SharedCustomizer>,
    avoid_index: std::sync::OnceLock<Option<crate::edge_spatial_index::EdgeSpatialIndex>>,
    /// How the engine of a network patch was made (see `network_patch`).
    patch: Option<PatchReport>,
    /// The bridges and tunnels of the topology, found on first use.
    structures: std::sync::OnceLock<Arc<crate::resilience::StructureIndex>>,
}

impl PreparedRoutingEngine {
    pub fn new(
        topology: Arc<TopologyBundle>,
        metrics: Arc<CompiledProfileBundle>,
        acceleration: Option<Arc<DatasetAccelerationBundle>>,
    ) -> Result<Self> {
        Self::build(topology, metrics, acceleration, true, None)
    }

    /// `with_ignore_mode_graph = false` skips the graph that serves
    /// [`EngineMode::IgnoreMultiEdgeRestrictions`]; such an engine must only
    /// be asked for [`EngineMode::Auto`] work. `customized` supplies the
    /// generalized-cost weights of `metrics` when the caller already has
    /// them; otherwise they are customized here.
    fn build(
        topology: Arc<TopologyBundle>,
        metrics: Arc<CompiledProfileBundle>,
        acceleration: Option<Arc<DatasetAccelerationBundle>>,
        with_ignore_mode_graph: bool,
        customized: Option<CchWeights>,
    ) -> Result<Self> {
        validate_execution_inputs(topology.as_ref(), metrics.as_ref())?;
        register_topology(&topology);
        let weights = customized.or_else(|| {
            customize_loaded_metrics(
                topology.as_ref(),
                metrics.as_ref(),
                acceleration.as_deref(),
                None,
            )
        });
        let default_routing_graph = build_routing_graph_with_weights(
            topology.as_ref(),
            metrics.clone(),
            weights,
            acceleration.clone(),
            RoutingGraphBuildOptions::default(),
        )?;
        Ok(Self::assemble(
            topology,
            metrics,
            default_routing_graph,
            with_ignore_mode_graph,
        ))
    }

    /// An engine around a built default graph. Service-area weight sets the
    /// bundle does not carry are customized on first use.
    fn assemble(
        topology: Arc<TopologyBundle>,
        metrics: Arc<CompiledProfileBundle>,
        mut default_routing_graph: RoutingGraph,
        with_ignore_mode_graph: bool,
    ) -> Self {
        if let Some(acceleration) = default_routing_graph
            .acceleration
            .as_mut()
            .and_then(Arc::get_mut)
        {
            acceleration.deferred_metric_weights = Some(Arc::default());
        }
        let ignore_multi_edge_restrictions_graph = (with_ignore_mode_graph
            && default_routing_graph.has_restriction_sequences())
        .then(|| default_routing_graph.without_restriction_sequences());
        Self {
            topology,
            metrics,
            default_routing_graph,
            ignore_multi_edge_restrictions_graph,
            avoid_engines: DerivedEngineCache::default(),
            vehicle_engines: DerivedEngineCache::default(),
            avoid_applied: false,
            cost_engines: DerivedEngineCache::default(),
            cost: None,
            customizer: Arc::default(),
            avoid_index: std::sync::OnceLock::new(),
            patch: None,
            structures: std::sync::OnceLock::new(),
        }
    }

    /// The bridges and tunnels of the topology of this engine.
    pub fn structure_index(&self) -> Arc<crate::resilience::StructureIndex> {
        self.structures
            .get_or_init(|| {
                Arc::new(build_detached(|| {
                    crate::resilience::StructureIndex::build(self.topology())
                }))
            })
            .clone()
    }

    /// An engine over the same topology and dataset hierarchy with replaced
    /// per-edge metrics (traffic buckets, live updates). The hierarchy is
    /// customized for `metrics`, so queries stay exact for that metric. No
    /// multi-edge-restriction-ignoring graph is built: such engines serve
    /// [`EngineMode::Auto`] requests only.
    pub fn with_edge_metrics(&self, metrics: Arc<CompiledProfileBundle>) -> Result<Self> {
        self.derive_engine(metrics, false)
    }

    /// [`Self::with_edge_metrics`], optionally with the graph that serves
    /// [`EngineMode::IgnoreMultiEdgeRestrictions`] (it shares every array of
    /// the default graph). Metrics that keep the adjacency share it with
    /// this engine; closures change it, so their graph is built afresh.
    pub(crate) fn derive_engine(
        &self,
        metrics: Arc<CompiledProfileBundle>,
        with_ignore_mode_graph: bool,
    ) -> Result<Self> {
        let acceleration = self.dataset_acceleration();
        validate_execution_inputs(self.topology.as_ref(), metrics.as_ref())?;
        let mut weights = customize_loaded_metrics(
            self.topology.as_ref(),
            metrics.as_ref(),
            acceleration.as_deref(),
            Some((self.customizer.as_ref(), self.metrics.as_ref())),
        );
        // Speed-only changes keep the adjacency: share it with this engine.
        let shared = self.default_routing_graph.with_metrics(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            metrics.clone(),
            &mut weights,
        );
        let mut default_routing_graph = match shared {
            Some(graph) => graph,
            None => build_routing_graph_with_weights(
                self.topology.as_ref(),
                metrics.clone(),
                weights,
                acceleration,
                RoutingGraphBuildOptions::default(),
            )?,
        };
        if let Some(acceleration) = default_routing_graph
            .acceleration
            .as_mut()
            .and_then(Arc::get_mut)
        {
            acceleration.deferred_metric_weights = Some(Arc::default());
        }
        let ignore_multi_edge_restrictions_graph = (with_ignore_mode_graph
            && default_routing_graph.has_restriction_sequences())
        .then(|| default_routing_graph.without_restriction_sequences());
        Ok(Self {
            topology: self.topology.clone(),
            metrics,
            default_routing_graph,
            ignore_multi_edge_restrictions_graph,
            avoid_engines: DerivedEngineCache::default(),
            vehicle_engines: DerivedEngineCache::default(),
            avoid_applied: false,
            cost_engines: DerivedEngineCache::default(),
            cost: None,
            customizer: self.customizer.clone(),
            avoid_index: std::sync::OnceLock::new(),
            patch: None,
            // The topology is the same, so the structures are too.
            structures: self.structures.clone(),
        })
    }

    /// The dataset CCH topology the default graph routes on, if any.
    pub fn dataset_acceleration(&self) -> Option<Arc<DatasetAccelerationBundle>> {
        self.default_routing_graph
            .acceleration
            .as_ref()
            .map(|acceleration| acceleration.source.clone())
    }

    pub fn topology(&self) -> &TopologyBundle {
        self.topology.as_ref()
    }

    pub fn topology_arc(&self) -> Arc<TopologyBundle> {
        self.topology.clone()
    }

    pub fn metrics(&self) -> &CompiledProfileBundle {
        self.metrics.as_ref()
    }

    pub fn metrics_arc(&self) -> Arc<CompiledProfileBundle> {
        self.metrics.clone()
    }

    pub fn execute_trace_match(
        &self,
        request: &crate::TraceMatchRequest,
    ) -> Result<crate::TraceMatchResult> {
        if let Some(result) = self.execute_trace_match_with_cost_model(request)? {
            return Ok(result);
        }
        if let Some(engine) = self.temporal_target(&request.temporal, EngineMode::Auto)? {
            return engine.execute_trace_match(request);
        }
        crate::trace_matching::execute_trace_match_with_graph(
            self.topology.as_ref(),
            &self.default_routing_graph,
            request,
        )
    }

    pub fn execute_waypoints(
        &self,
        request: &crate::WaypointRequest,
    ) -> Result<crate::WaypointResult> {
        if let Some(result) = self.execute_waypoints_with_cost_model(request)? {
            return Ok(result);
        }
        if let Some(engine) = self.temporal_target(&request.temporal, EngineMode::Auto)? {
            return engine.execute_waypoints(request);
        }
        crate::waypoints::execute_waypoints_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            &self.default_routing_graph,
            request,
        )
    }

    pub fn execute_trip(&self, request: &crate::TripRequest) -> Result<crate::TripResult> {
        if let Some(result) = self.execute_trip_with_cost_model(request)? {
            return Ok(result);
        }
        if let Some(engine) = self.request_target(
            &AvoidOptions::default(),
            request.vehicle.as_ref(),
            EngineMode::Auto,
        )? {
            return engine.execute_trip(request);
        }
        crate::trip::execute_trip_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            &self.default_routing_graph,
            request,
        )
    }

    /// The directed tour instance behind a trip request: snapping and the
    /// stop matrix without solving, for benchmarking the solver.
    pub fn trip_tour_problem(
        &self,
        request: &crate::TripRequest,
    ) -> Result<crate::trip_solver::TourProblem> {
        if let Some(engine) = self.trip_cost_target(request)? {
            let mut inner = request.clone();
            inner.cost_model = None;
            return engine.trip_tour_problem(&inner);
        }
        if let Some(engine) = self.request_target(
            &AvoidOptions::default(),
            request.vehicle.as_ref(),
            EngineMode::Auto,
        )? {
            return engine.trip_tour_problem(request);
        }
        crate::trip::trip_tour_problem_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            &self.default_routing_graph,
            request,
        )
    }

    pub fn execute_route(&self, request: &RouteRequest) -> Result<RouteResult> {
        self.execute_route_with_optional_edge_names(request, None, EngineMode::Auto)
    }

    pub fn execute_route_with_edge_names(
        &self,
        request: &RouteRequest,
        edge_names: &[String],
    ) -> Result<RouteResult> {
        self.execute_route_with_optional_edge_names(request, Some(edge_names), EngineMode::Auto)
    }

    pub fn execute_route_with_mode(
        &self,
        request: &RouteRequest,
        mode: EngineMode,
    ) -> Result<RouteResult> {
        self.execute_route_with_optional_edge_names(request, None, mode)
    }

    pub fn execute_route_with_edge_names_and_mode(
        &self,
        request: &RouteRequest,
        edge_names: &[String],
        mode: EngineMode,
    ) -> Result<RouteResult> {
        self.execute_route_with_optional_edge_names(request, Some(edge_names), mode)
    }

    /// Snap a point to routable candidates on the default routing graph.
    /// Lets batch callers (e.g. simulation dispatch) snap each unique
    /// endpoint once and reuse the candidates across many route executions.
    pub fn snap_route_candidates(
        &self,
        point: &LabeledPoint,
        max_distance_m: f64,
        is_origin: bool,
    ) -> Result<Vec<SnappedPoint>> {
        snap_candidates(
            self.topology.as_ref(),
            &self.default_routing_graph,
            point,
            max_distance_m,
            is_origin,
        )
    }

    /// Snap with the full 3D and semantic-filter contract used by route
    /// requests. This is useful for transit stop bindings and other callers
    /// that need reusable candidates without executing a route.
    pub fn snap_route_candidates_with_options(
        &self,
        point: &LabeledPoint,
        options: &SnapOptions,
        is_origin: bool,
    ) -> Result<Vec<SnappedPoint>> {
        snap_candidates_with_options(
            self.topology.as_ref(),
            &self.default_routing_graph,
            point,
            options,
            is_origin,
        )
    }

    /// The `count` nearest routable road segments to `point`; see
    /// `nearest_segments`.
    pub fn nearest_segments(
        &self,
        point: &LabeledPoint,
        options: &SnapOptions,
        count: usize,
    ) -> Result<Vec<NearestSegment>> {
        nearest_segments(
            self.topology.as_ref(),
            &self.default_routing_graph,
            point,
            options,
            count,
        )
    }

    /// Settled edges of the exact search behind a route or service area,
    /// in settle order; see [`ExpansionRequest`].
    pub fn execute_expansion(&self, request: &ExpansionRequest) -> Result<ExpansionResult> {
        crate::expansion::execute_expansion_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            &self.default_routing_graph,
            request,
        )
    }

    /// Edges this profile can traverse whose extent intersects
    /// `[west, south, east, north]`, in ascending edge order.
    pub fn routable_edges_in_bbox(&self, bbox: [f64; 4]) -> Vec<u32> {
        self.default_routing_graph
            .edge_spatial_index
            .edges_in_bbox(self.topology.as_ref(), bbox)
    }

    /// Whether this profile can traverse `edge_index`.
    pub fn is_routable_edge(&self, edge_index: usize) -> bool {
        self.default_routing_graph
            .edge_costs
            .get(edge_index)
            .is_some_and(|cost| cost.is_finite())
    }

    /// Execute a route between pre-snapped candidate sets produced by
    /// [`Self::snap_route_candidates`]. Requests with failure modes or exact
    /// temporal/component labels fall back to the full snap-and-route path so
    /// their runtime graph and label semantics stay identical to
    /// [`Self::execute_route`].
    pub fn execute_route_between_candidates(
        &self,
        request: &RouteRequest,
        origin_candidates: &[SnappedPoint],
        destination_candidates: &[SnappedPoint],
    ) -> Result<RouteResult> {
        if has_failure_modes(&request.fallback)
            || request.temporal.requires_exact_labels()
            || !request.temporal.avoid.is_empty()
            || request.temporal.vehicle.is_some()
            || request.temporal.cost_model.is_some()
        {
            return self.execute_route(request);
        }
        execute_route_with_candidates(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            &self.default_routing_graph,
            &request.route_id,
            request.snap.max_distance_m,
            &request.connectivity,
            &request.fallback,
            &request.returns,
            &request.alternatives,
            origin_candidates,
            destination_candidates,
            None,
        )
    }

    fn execute_route_with_optional_edge_names(
        &self,
        request: &RouteRequest,
        edge_names: Option<&[String]>,
        mode: EngineMode,
    ) -> Result<RouteResult> {
        if let Some(options) = request.temporal.approximation.as_ref() {
            options.validate()?;
        }
        let mut route = self.route_with_optional_edge_names(request, edge_names, mode)?;
        report_exact_approximation(&request.temporal, &mut route);
        Ok(route)
    }

    fn route_with_optional_edge_names(
        &self,
        request: &RouteRequest,
        edge_names: Option<&[String]>,
        mode: EngineMode,
    ) -> Result<RouteResult> {
        if let Some(engine) = self.cost_target([&request.temporal], mode)? {
            let mut inner = request.clone();
            inner.temporal.cost_model = None;
            let mut result =
                engine.execute_route_with_optional_edge_names(&inner, edge_names, mode)?;
            if let Some(cost) = engine.cost_model() {
                cost.finish_route(&mut result, &request.origin);
            }
            return Ok(result);
        }
        match self.request_adjustment(&request.temporal.avoid, request.temporal.vehicle.as_ref())? {
            RequestAdjustment::Unchanged => {}
            RequestAdjustment::Avoid(resolved) => {
                if let Some(result) =
                    self.try_route_avoiding(request, &resolved, edge_names, mode)?
                {
                    return Ok(result);
                }
                return self
                    .avoid_engine(&resolved, mode)?
                    .execute_route_with_optional_edge_names(request, edge_names, mode);
            }
            RequestAdjustment::Engine(engine) => {
                return engine.execute_route_with_optional_edge_names(request, edge_names, mode);
            }
        }
        if has_failure_modes(&request.fallback) {
            let degraded = cached_failure_mode_bundle(
                self.topology.as_ref(),
                self.metrics.as_ref(),
                &request.fallback,
                Some(&self.default_routing_graph),
            )?;
            return execute_route_with_graph(
                &degraded.topology,
                degraded.metrics.as_ref(),
                &degraded.routing_graph,
                request,
                edge_names,
            );
        }
        let (routing_graph, _) = self.routing_graph_for_mode(mode);
        execute_route_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            routing_graph,
            request,
            edge_names,
        )
    }

    pub fn execute_od(&self, document: &OdPairsDocument) -> Result<OdResult> {
        self.execute_od_with_mode(document, EngineMode::Auto)
    }

    pub fn execute_od_with_mode(
        &self,
        document: &OdPairsDocument,
        mode: EngineMode,
    ) -> Result<OdResult> {
        self.od_with_sink(document, mode, None)
    }

    /// An OD batch in the low-memory mode whose pairs go to `sink` block by
    /// block instead of into the result, which carries the counts. The
    /// blocks follow the tile order of the origins, not the request order;
    /// each block names the pairs it holds. The request's `memory_budget`
    /// sizes the blocks; without one a block takes up to 1 GB. Requests
    /// with a cost model are not supported.
    pub fn execute_od_blocks(
        &self,
        document: &OdPairsDocument,
        sink: &mut OdSink<'_>,
    ) -> Result<OdResult> {
        self.od_with_sink(document, EngineMode::Auto, Some(sink))
    }

    fn od_with_sink(
        &self,
        document: &OdPairsDocument,
        mode: EngineMode,
        sink: Option<&mut OdSink<'_>>,
    ) -> Result<OdResult> {
        if let Some(engine) = self.cost_target([&document.temporal], mode)? {
            if sink.is_some() {
                // The money of a pair is added to the finished result.
                anyhow::bail!("block-wise OD batches do not take a cost_model");
            }
            let mut inner = document.clone();
            inner.temporal.cost_model = None;
            let mut result = engine.execute_od_with_mode(&inner, mode)?;
            if let Some(cost) = engine.cost_model() {
                cost.finish_od(&mut result, document);
            }
            return Ok(result);
        }
        if let Some(engine) = self.temporal_target(&document.temporal, mode)? {
            return engine.od_with_sink(document, mode, sink);
        }
        if has_failure_modes(&document.fallback) {
            let degraded = cached_failure_mode_bundle(
                self.topology.as_ref(),
                self.metrics.as_ref(),
                &document.fallback,
                Some(&self.default_routing_graph),
            )?;
            return execute_od_blocks_with_graph(
                &degraded.topology,
                degraded.metrics.as_ref(),
                &degraded.routing_graph,
                document,
                sink,
            );
        }
        let (routing_graph, _) = self.routing_graph_for_mode(mode);
        execute_od_blocks_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            routing_graph,
            document,
            sink,
        )
    }

    pub fn execute_matrix(
        &self,
        origins: &PointSetDocument,
        destinations: &PointSetDocument,
    ) -> Result<MatrixResult> {
        self.execute_matrix_with_mode(origins, destinations, EngineMode::Auto)
    }

    pub fn execute_matrix_with_mode(
        &self,
        origins: &PointSetDocument,
        destinations: &PointSetDocument,
        mode: EngineMode,
    ) -> Result<MatrixResult> {
        self.matrix_with_sink(origins, destinations, mode, None)
    }

    /// A matrix in the low-memory mode whose cells go to `sink` block by
    /// block instead of into the result, which carries the counts. Without
    /// a whole result in memory the cell limit of [`Self::execute_matrix`]
    /// does not apply. The blocks follow the tile order of the points, not
    /// the request order; each block names its origins and destinations.
    /// The `memory_budget` of the point sets sizes the blocks; without one
    /// a block takes up to 1 GB. Requests with a cost model are not
    /// supported.
    pub fn execute_matrix_blocks(
        &self,
        origins: &PointSetDocument,
        destinations: &PointSetDocument,
        sink: &mut MatrixSink<'_>,
    ) -> Result<MatrixResult> {
        self.matrix_with_sink(origins, destinations, EngineMode::Auto, Some(sink))
    }

    fn matrix_with_sink(
        &self,
        origins: &PointSetDocument,
        destinations: &PointSetDocument,
        mode: EngineMode,
        sink: Option<&mut MatrixSink<'_>>,
    ) -> Result<MatrixResult> {
        if let Some(engine) = self.cost_target([&origins.temporal, &destinations.temporal], mode)? {
            if sink.is_some() {
                // The money of a cell is added to the finished result.
                anyhow::bail!("block-wise matrices do not take a cost_model");
            }
            let without = |points: &PointSetDocument| PointSetDocument {
                temporal: without_cost_model(&points.temporal),
                ..points.clone()
            };
            let mut result =
                engine.execute_matrix_with_mode(&without(origins), &without(destinations), mode)?;
            if let Some(cost) = engine.cost_model() {
                cost.finish_matrix(&mut result, origins);
            }
            return Ok(result);
        }
        let avoid = AvoidOptions::union([&origins.temporal.avoid, &destinations.temporal.avoid]);
        let vehicle = crate::vehicle::single_request_vehicle([
            origins.temporal.vehicle.as_ref(),
            destinations.temporal.vehicle.as_ref(),
        ])?;
        if let Some(engine) = self.request_target(&avoid, vehicle, mode)? {
            return engine.matrix_with_sink(origins, destinations, mode, sink);
        }
        let fallback = merge_point_set_fallback_policy(&origins.fallback, &destinations.fallback);
        if has_failure_modes(&fallback) {
            let degraded = cached_failure_mode_bundle(
                self.topology.as_ref(),
                self.metrics.as_ref(),
                &fallback,
                Some(&self.default_routing_graph),
            )?;
            return execute_matrix_blocks_with_graph(
                &degraded.topology,
                degraded.metrics.as_ref(),
                &degraded.routing_graph,
                origins,
                destinations,
                sink,
            );
        }
        let (routing_graph, _) = self.routing_graph_for_mode(mode);
        execute_matrix_blocks_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            routing_graph,
            origins,
            destinations,
            sink,
        )
    }

    pub fn execute_accessibility(
        &self,
        request: &AccessibilityRequest,
    ) -> Result<AccessibilityResult> {
        self.execute_accessibility_with_mode(request, EngineMode::Auto)
    }

    pub fn execute_accessibility_with_mode(
        &self,
        request: &AccessibilityRequest,
        mode: EngineMode,
    ) -> Result<AccessibilityResult> {
        if let Some(result) = self.execute_impedance_accessibility(request, mode)? {
            return Ok(result);
        }
        reject_cost_model(
            "accessibility by travel time",
            "set impedance to money or generalized_cost",
            std::iter::once(&request.origins.temporal).chain(
                request
                    .categories
                    .iter()
                    .map(|category| &category.destinations.temporal),
            ),
        )?;
        let avoid = AvoidOptions::union(
            std::iter::once(&request.origins.temporal.avoid).chain(
                request
                    .categories
                    .iter()
                    .map(|category| &category.destinations.temporal.avoid),
            ),
        );
        let vehicle = crate::vehicle::single_request_vehicle(
            std::iter::once(request.origins.temporal.vehicle.as_ref()).chain(
                request
                    .categories
                    .iter()
                    .map(|category| category.destinations.temporal.vehicle.as_ref()),
            ),
        )?;
        if let Some(engine) = self.request_target(&avoid, vehicle, mode)? {
            return engine.execute_accessibility_with_mode(request, mode);
        }
        if has_failure_modes(&request.origins.fallback) {
            let degraded = cached_failure_mode_bundle(
                self.topology.as_ref(),
                self.metrics.as_ref(),
                &request.origins.fallback,
                Some(&self.default_routing_graph),
            )?;
            return execute_accessibility_with_graph(
                &degraded.topology,
                degraded.metrics.as_ref(),
                &degraded.routing_graph,
                request,
            );
        }
        let (routing_graph, _) = self.routing_graph_for_mode(mode);
        execute_accessibility_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            routing_graph,
            request,
        )
    }

    pub fn execute_service_area(&self, request: &ServiceAreaRequest) -> Result<ServiceAreaResult> {
        self.execute_service_area_with_mode(request, EngineMode::Auto)
    }

    /// A static street isochrone with an elapsed travel time at each snapped
    /// start. Reverse expansion follows incoming edges and reversed turn rules.
    pub fn execute_seeded_service_area(
        &self,
        origin_id: &str,
        seeds: &[ServiceAreaSeed],
        max_travel_time_s: f64,
        reverse: bool,
        returns: &ServiceAreaReturnOptions,
    ) -> Result<Vec<ServiceAreaFeature>> {
        execute_seeded_service_area_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            &self.default_routing_graph,
            origin_id,
            seeds,
            max_travel_time_s,
            reverse,
            returns,
        )
    }

    pub fn execute_service_area_sequence(
        &self,
        request: &ServiceAreaSequenceRequest,
    ) -> Result<ServiceAreaSequenceResult> {
        reject_cost_model(
            "service area sequences",
            "use a service area with money or generalized_cost thresholds",
            [&request.request.temporal],
        )?;
        if let Some(engine) = self.temporal_target(&request.request.temporal, EngineMode::Auto)? {
            return engine.execute_service_area_sequence(request);
        }
        execute_service_area_sequence_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            &self.default_routing_graph,
            request,
        )
    }

    pub fn execute_betweenness(&self, request: &BetweennessRequest) -> Result<BetweennessResult> {
        if let Some(engine) = self.cost_target([&request.temporal], EngineMode::Auto)? {
            let mut inner = request.clone();
            inner.temporal.cost_model = None;
            return engine.execute_betweenness(&inner);
        }
        if let Some(engine) = self.temporal_target(&request.temporal, EngineMode::Auto)? {
            return engine.execute_betweenness(request);
        }
        execute_betweenness_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            &self.default_routing_graph,
            request,
            false,
        )
    }

    pub(crate) fn execute_betweenness_with_pair_results(
        &self,
        request: &BetweennessRequest,
    ) -> Result<BetweennessResult> {
        if let Some(engine) = self.cost_target([&request.temporal], EngineMode::Auto)? {
            let mut inner = request.clone();
            inner.temporal.cost_model = None;
            return engine.execute_betweenness_with_pair_results(&inner);
        }
        if let Some(engine) = self.temporal_target(&request.temporal, EngineMode::Auto)? {
            return engine.execute_betweenness_with_pair_results(request);
        }
        execute_betweenness_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            &self.default_routing_graph,
            request,
            true,
        )
    }

    pub fn execute_service_area_with_mode(
        &self,
        request: &ServiceAreaRequest,
        mode: EngineMode,
    ) -> Result<ServiceAreaResult> {
        if let Some(result) = self.execute_impedance_service_area(request, mode)? {
            return Ok(result);
        }
        reject_cost_model(
            "service areas with travel_time_s or distance_m thresholds",
            "bound the area with money or generalized_cost thresholds",
            [&request.temporal],
        )?;
        if let Some(engine) = self.temporal_target(&request.temporal, mode)? {
            return engine.execute_service_area_with_mode(request, mode);
        }
        let (routing_graph, _) = self.routing_graph_for_mode(mode);
        execute_service_area_with_graph(
            self.topology.as_ref(),
            self.metrics.as_ref(),
            routing_graph,
            request,
        )
    }

    pub fn effective_engine_description(&self, mode: EngineMode) -> EffectiveEngineDescription {
        self.routing_graph_for_mode(mode).1
    }

    /// Describe the engine that a particular route request will actually
    /// execute. Temporal and component-label requests intentionally bypass
    /// static CCH acceleration even when it is available on the prepared
    /// graph.
    pub fn effective_route_engine_description(
        &self,
        request: &RouteRequest,
        mode: EngineMode,
    ) -> EffectiveEngineDescription {
        let mut description = self.effective_engine_description(mode);
        if !request.temporal.constraints.is_empty() || request.temporal.pareto.is_some() {
            description.route_engine = "component_nondominated_label_setting";
            description.acceleration = "spatial_index+edge_phantoms+turn_automaton";
        } else if request.temporal.is_temporal() {
            description.route_engine = "time_dependent_nondominated_label_setting";
            description.acceleration = "spatial_index+edge_phantoms+turn_automaton";
        }
        description
    }

    pub(crate) fn routing_graph_for_mode(
        &self,
        mode: EngineMode,
    ) -> (&RoutingGraph, EffectiveEngineDescription) {
        match mode {
            EngineMode::Auto => (
                &self.default_routing_graph,
                effective_engine_description(&self.default_routing_graph),
            ),
            EngineMode::IgnoreMultiEdgeRestrictions => {
                let graph = self
                    .ignore_multi_edge_restrictions_graph
                    .as_ref()
                    .unwrap_or(&self.default_routing_graph);
                (graph, effective_engine_description(graph))
            }
        }
    }
}

fn effective_engine_description(routing_graph: &RoutingGraph) -> EffectiveEngineDescription {
    if routing_graph.has_restriction_sequences() {
        if routing_graph.acceleration.is_some() {
            EffectiveEngineDescription {
                route_engine: "cch_with_restriction_sequence_validation",
                batch_engine: "cch_with_restriction_sequence_validation_batch_reuse",
                acceleration: "spatial_index+edge_phantoms+cch+turn_automaton_fallback",
            }
        } else {
            EffectiveEngineDescription {
                route_engine: "dijkstra_exact_multi_edge_turns",
                batch_engine: "dijkstra_exact_multi_edge_turns_batch_reuse",
                acceleration: "spatial_index+turn_automaton",
            }
        }
    } else if routing_graph.acceleration.is_some() {
        EffectiveEngineDescription {
            route_engine: "accelerated_pairwise_turns",
            batch_engine: "accelerated_pairwise_turns_batch_reuse",
            acceleration: "spatial_index+edge_phantoms+cch",
        }
    } else {
        EffectiveEngineDescription {
            route_engine: "bidirectional_exact_pairwise_turns",
            batch_engine: "bidirectional_exact_pairwise_turns_batch_reuse",
            acceleration: "spatial_index+edge_phantoms",
        }
    }
}

pub(crate) fn finalize_route_path(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    routing_graph: &RoutingGraph,
    edge_indexes: Vec<usize>,
    origin: &SnappedPoint,
    destination: &SnappedPoint,
) -> RoutePath {
    let mut total_generalized_cost = 0.0;
    let mut previous_edge_index = None;
    for (position, &edge_index) in edge_indexes.iter().enumerate() {
        let metric = &metrics.edge_metrics[edge_index];
        let factor = edge_traversal_factor(
            edge_index,
            position == 0,
            position + 1 == edge_indexes.len(),
            origin,
            destination,
        );
        total_generalized_cost += metric.generalized_cost().unwrap_or_default() * factor;
        if let Some(previous_edge_index) = previous_edge_index {
            total_generalized_cost += routing_graph.turn_seconds_between(
                topology,
                metrics,
                previous_edge_index,
                edge_index,
            ) * metrics.turn_costs.cost_time_weight
                + transition_access_cost(topology, metrics, previous_edge_index, edge_index);
        }
        previous_edge_index = Some(edge_index);
    }

    RoutePath {
        edge_indexes,
        total_generalized_cost,
    }
}

pub(crate) fn edge_traversal_factor(
    edge_index: usize,
    is_first: bool,
    is_last: bool,
    origin: &SnappedPoint,
    destination: &SnappedPoint,
) -> f64 {
    let mut start_factor = 1.0;
    let mut end_factor = 1.0;
    if is_first
        && origin.snapped_edge_id == Some(edge_index as u32)
        && origin.snapped_edge_fraction.is_some()
    {
        start_factor = 1.0 - origin.snapped_edge_fraction.unwrap_or_default();
    }
    if is_last
        && destination.snapped_edge_id == Some(edge_index as u32)
        && destination.snapped_edge_fraction.is_some()
    {
        end_factor = destination.snapped_edge_fraction.unwrap_or(1.0);
    }
    if is_first
        && is_last
        && origin.snapped_edge_id == Some(edge_index as u32)
        && destination.snapped_edge_id == Some(edge_index as u32)
    {
        return (destination.snapped_edge_fraction.unwrap_or(1.0)
            - origin.snapped_edge_fraction.unwrap_or_default())
        .clamp(0.0, 1.0);
    }
    start_factor.min(end_factor)
}

pub(crate) fn build_route_geometry(
    topology: &TopologyBundle,
    edge_indexes: &[usize],
    origin: &SnappedPoint,
    destination: &SnappedPoint,
) -> Vec<[f64; 3]> {
    let mut geometry = Vec::with_capacity(edge_indexes.len() + 2);
    geometry.push([origin.snapped_lon, origin.snapped_lat, origin.snapped_z]);
    for (position, &edge_index) in edge_indexes.iter().enumerate() {
        // The route uses the first edge from the origin's share and the
        // last edge up to the destination's share; interior points of an
        // edge polyline outside those shares are not on the route.
        let from_share = match (
            position,
            origin.snapped_edge_id,
            origin.snapped_edge_fraction,
        ) {
            (0, Some(edge), Some(fraction)) if edge as usize == edge_index => fraction,
            _ => 0.0,
        };
        let ends_on_edge = position + 1 == edge_indexes.len()
            && destination.snapped_edge_id == Some(edge_index as u32);
        let to_share = match destination.snapped_edge_fraction {
            Some(fraction) if ends_on_edge => fraction,
            _ => 1.0,
        };
        if topology.edge_has_interior(edge_index) {
            for point in topology.edge_points(edge_index) {
                if point.share > from_share && point.share < to_share && point.share < 1.0 {
                    geometry.push([point.lon, point.lat, point.z_or_zero()]);
                }
            }
        }
        if ends_on_edge {
            break;
        }
        let node = &topology.nodes[topology.routing_edge(edge_index).to.0 as usize];
        geometry.push([
            node.lon(),
            node.lat(),
            if node.z().is_finite() { node.z() } else { 0.0 },
        ]);
    }
    if geometry.last().is_none_or(|point| {
        point[0] != destination.snapped_lon || point[1] != destination.snapped_lat
    }) {
        geometry.push([
            destination.snapped_lon,
            destination.snapped_lat,
            destination.snapped_z,
        ]);
    }
    geometry
}

pub(crate) fn turn_penalty_cost(
    metrics: &CompiledProfileBundle,
    topology: &TopologyBundle,
    previous_edge_index: usize,
    next_edge_index: usize,
) -> f64 {
    turn_penalty_seconds(topology, metrics, previous_edge_index, next_edge_index)
        * metrics.turn_costs.cost_time_weight
        + transition_access_cost(topology, metrics, previous_edge_index, next_edge_index)
}

/// Generalized cost of a transition beyond its turn time: the profile's
/// penalty for entering a destination-only edge. Every search that prices
/// transitions itself adds it, so all engines agree with the hierarchy.
pub(crate) fn transition_access_cost(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    previous_edge_index: usize,
    next_edge_index: usize,
) -> f64 {
    netweevil_profile::destination_only_entry_cost(
        topology,
        &metrics.turn_costs,
        metrics.mode.access_bit(),
        previous_edge_index,
        next_edge_index,
    )
}

pub(crate) fn turn_penalty_seconds(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    previous_edge_index: usize,
    next_edge_index: usize,
) -> f64 {
    let previous = topology.routing_edge(previous_edge_index);
    let next = topology.routing_edge(next_edge_index);

    if previous.to != next.from {
        return 0.0;
    }
    // Junction control (scenarios only) reads a table. It stays out of line
    // so that the common path keeps its registers: inline, it cost the
    // time-dependent search 1.5 % of its instructions.
    if previous.flags & EDGE_FLAG_JUNCTION_CONTROL != 0 {
        return controlled_turn_penalty_seconds(
            topology,
            metrics,
            previous_edge_index,
            next_edge_index,
        );
    }
    let penalty_s = if previous.flags & EDGE_FLAG_TARGET_TRAFFIC_SIGNAL != 0 {
        metrics.turn_costs.traffic_signal_penalty_s
    } else {
        0.0
    };
    turn_penalty_after_junction(
        topology,
        metrics,
        previous_edge_index,
        next_edge_index,
        penalty_s,
    )
}

/// [`turn_penalty_seconds`] after an edge with junction control.
#[cold]
#[inline(never)]
fn controlled_turn_penalty_seconds(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    previous_edge_index: usize,
    next_edge_index: usize,
) -> f64 {
    let penalty_s = netweevil_core::junction_penalty_s(
        topology.edge_layers.junctions.as_deref(),
        topology.routing_edge(previous_edge_index).flags,
        previous_edge_index,
        metrics.mode.access_bit(),
        metrics.turn_costs.traffic_signal_penalty_s,
    );
    turn_penalty_after_junction(
        topology,
        metrics,
        previous_edge_index,
        next_edge_index,
        penalty_s,
    )
}

/// The rest of [`turn_penalty_seconds`], given the penalty of the junction.
#[inline(always)]
fn turn_penalty_after_junction(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    previous_edge_index: usize,
    next_edge_index: usize,
    mut penalty_s: f64,
) -> f64 {
    let previous = topology.routing_edge(previous_edge_index);
    let next = topology.routing_edge(next_edge_index);
    if previous.flags & EDGE_FLAG_ROUNDABOUT == 0 && next.flags & EDGE_FLAG_ROUNDABOUT != 0 {
        penalty_s += metrics.turn_costs.roundabout_entry_penalty_s;
    }

    if previous.from == next.to {
        return penalty_s + metrics.turn_costs.uturn_penalty_s;
    }

    if topology.edge_source_way_id(previous_edge_index)
        == topology.edge_source_way_id(next_edge_index)
    {
        return penalty_s;
    }

    penalty_s
        + match classify_turn(topology, previous_edge_index, next_edge_index) {
            TurnDirection::Straight => 0.0,
            TurnDirection::Left => metrics.turn_costs.left_penalty_s,
            TurnDirection::Right => metrics.turn_costs.right_penalty_s,
            TurnDirection::Uturn => metrics.turn_costs.uturn_penalty_s,
        }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TurnDirection {
    Straight,
    Left,
    Right,
    Uturn,
}

pub(crate) fn classify_turn(
    topology: &TopologyBundle,
    previous_edge_index: usize,
    next_edge_index: usize,
) -> TurnDirection {
    const STRAIGHT_THRESHOLD_RAD: f64 = 30.0_f64.to_radians();
    const UTURN_THRESHOLD_RAD: f64 = 150.0_f64.to_radians();

    // The turn is between the last piece of the edge that arrives and the
    // first piece of the edge that leaves, which for straight edges are
    // the edges themselves.
    let [from, via] = topology.edge_last_segment(previous_edge_index);
    let [_, to] = topology.edge_first_segment(next_edge_index);

    let in_x = projected_delta_x(from.lon, via.lat, via.lon);
    let in_y = projected_delta_y(from.lat, via.lat);
    let out_x = projected_delta_x(via.lon, via.lat, to.lon);
    let out_y = projected_delta_y(via.lat, to.lat);

    let in_norm = (in_x * in_x + in_y * in_y).sqrt();
    let out_norm = (out_x * out_x + out_y * out_y).sqrt();
    if in_norm <= f64::EPSILON || out_norm <= f64::EPSILON {
        return TurnDirection::Straight;
    }

    let dot = ((in_x * out_x + in_y * out_y) / (in_norm * out_norm)).clamp(-1.0, 1.0);
    let cross = in_x * out_y - in_y * out_x;
    let angle = cross.atan2(dot);
    let abs_angle = angle.abs();

    if abs_angle <= STRAIGHT_THRESHOLD_RAD {
        TurnDirection::Straight
    } else if abs_angle >= UTURN_THRESHOLD_RAD {
        TurnDirection::Uturn
    } else if angle > 0.0 {
        TurnDirection::Left
    } else {
        TurnDirection::Right
    }
}

pub(crate) fn build_breakdowns(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    edge_indexes: &[usize],
    returns: &ReturnConfig,
) -> Option<RouteBreakdowns> {
    let want_road = !returns.road_type_breakdown.is_empty();
    let want_surface = !returns.surface_breakdown.is_empty();
    if !want_road && !want_surface {
        return None;
    }

    let mut breakdowns = RouteBreakdowns::default();
    for &edge_index in edge_indexes {
        let edge = topology.edge(edge_index);
        let metric = &metrics.edge_metrics[edge_index];

        if want_road {
            let entry = breakdowns
                .road_class
                .entry(format!("{:?}", edge.road_class).to_lowercase())
                .or_default();
            fill_metric_breakdown(
                entry,
                edge.length_m as u64,
                metric.travel_time_s().unwrap_or_default(),
                returns,
                true,
            );
        }
        if want_surface {
            let entry = breakdowns
                .surface
                .entry(format!("{:?}", edge.surface).to_lowercase())
                .or_default();
            fill_metric_breakdown(
                entry,
                edge.length_m as u64,
                metric.travel_time_s().unwrap_or_default(),
                returns,
                false,
            );
        }
    }

    Some(breakdowns)
}

fn fill_metric_breakdown(
    entry: &mut MetricBreakdown,
    distance_m: u64,
    time_s: f64,
    returns: &ReturnConfig,
    road: bool,
) {
    let metrics = if road {
        &returns.road_type_breakdown
    } else {
        &returns.surface_breakdown
    };
    for metric in metrics {
        match metric {
            netweevil_profile::BreakdownMetric::DistanceM => {
                *entry.distance_m.get_or_insert(0) += distance_m;
            }
            netweevil_profile::BreakdownMetric::TimeS => {
                *entry.time_s.get_or_insert(0.0) += time_s;
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct State {
    pub(crate) edge_index: usize,
    pub(crate) automaton_state: usize,
    pub(crate) cost: f64,
    pub(crate) score: f64,
}

impl PartialEq for State {
    fn eq(&self, other: &Self) -> bool {
        self.edge_index == other.edge_index
            && self.automaton_state == other.automaton_state
            && self.score.to_bits() == other.score.to_bits()
    }
}

impl Eq for State {}

impl PartialOrd for State {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for State {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .score
            .total_cmp(&self.score)
            .then_with(|| self.cost.total_cmp(&other.cost))
            .then_with(|| self.edge_index.cmp(&other.edge_index))
            .then_with(|| self.automaton_state.cmp(&other.automaton_state))
    }
}
