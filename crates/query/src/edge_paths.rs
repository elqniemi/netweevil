//! Edge paths without a [`RouteResult`]: the directed edges of the static
//! route between two snapped points or between two edges, and nothing else.
//!
//! The simulation routes each agent this way. A path here is the edge path
//! of [`PreparedRoutingEngine::execute_route_between_candidates`] with
//! default options; it skips the path analysis, the summary and every
//! breakdown.

use anyhow::Result;

use crate::*;

impl PreparedRoutingEngine {
    /// The edge path of the static route between two candidate sets from
    /// [`Self::snap_route_candidates`]. `None` when no legal route connects
    /// them.
    pub fn edge_path_between_candidates(
        &self,
        origin_candidates: &[SnappedPoint],
        destination_candidates: &[SnappedPoint],
    ) -> Result<Option<Vec<u32>>> {
        match route_between_candidates(
            self.topology(),
            self.metrics(),
            self.routing_graph_for_mode(EngineMode::Auto).0,
            SnapOptions::default().max_distance_m,
            &ConnectivityPolicy::default(),
            &FallbackPolicy::default(),
            origin_candidates,
            destination_candidates,
        ) {
            Ok((_, _, path, _)) => Ok(Some(
                path.edge_indexes.iter().map(|edge| *edge as u32).collect(),
            )),
            Err(error) if analysis_failure(&error).is_some() => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The cheapest edge path that starts with `from_edge` and ends with
    /// `to_edge`, both traversed in full. `None` when `to_edge` cannot be
    /// reached or an edge is closed for the profile.
    pub fn edge_path_between_edges(
        &self,
        from_edge: u32,
        to_edge: u32,
    ) -> Result<Option<Vec<u32>>> {
        let graph = self.routing_graph_for_mode(EngineMode::Auto).0;
        let (from, to) = (from_edge as usize, to_edge as usize);
        let edge_count = graph.edge_costs.len();
        if from >= edge_count
            || to >= edge_count
            || !graph.edge_costs[from].is_finite()
            || !graph.edge_costs[to].is_finite()
        {
            return Ok(None);
        }
        if from == to {
            return Ok(Some(vec![from_edge]));
        }
        // An origin seed carries the cost left on its edge, a destination
        // seed the cost not driven on its edge: none in both cases.
        let origin_seeds = [(from, 0.0)];
        let destination_seeds = [(to, 0.0)];
        let topology = self.topology();
        let pairwise = |graph: &RoutingGraph| {
            if graph.acceleration.is_some() {
                accelerated_route_query_seeded(
                    topology,
                    graph,
                    &origin_seeds,
                    &destination_seeds,
                    None,
                )
            } else {
                seeded_bidirectional_dijkstra_on_edge_transitions(
                    topology,
                    graph,
                    &origin_seeds,
                    &destination_seeds,
                    None,
                )
            }
        };
        let path = match pairwise(graph)? {
            Some(path)
                if graph.has_restriction_sequences()
                    && !path_respects_restriction_sequences(graph, &path.edge_indexes) =>
            {
                restricted_route_between_edge_seeds(
                    topology,
                    self.metrics(),
                    graph,
                    &origin_seeds,
                    &destination_seeds,
                    None,
                    &FallbackPolicy::default(),
                )?
            }
            path => path,
        };
        Ok(path.map(|path| path.edge_indexes.iter().map(|edge| *edge as u32).collect()))
    }
}
