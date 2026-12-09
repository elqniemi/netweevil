//! Many-to-many travel costs as flat arrays, for optimizers that consume a
//! cost matrix (location-allocation, vehicle routing, dispatch).

use anyhow::Result;

use crate::*;

/// A many-to-many request under an optional cost model.
#[derive(Debug, Clone)]
pub struct CostMatrixRequest<'a> {
    pub origins: &'a [LabeledPoint],
    pub destinations: &'a [LabeledPoint],
    pub snap: SnapOptions,
    /// Without a model the profile's generalized cost is optimized and no
    /// money is reported.
    pub cost_model: Option<&'a CostModel>,
}

/// Row-major `rows x columns` matrices of the best path of every origin and
/// destination pair: `index = row * columns + column`. The path minimizes
/// `cost`; the other matrices describe that same path. A pair without a
/// path is infinite in every matrix.
#[derive(Debug, Clone, PartialEq)]
pub struct CostMatrix {
    pub rows: usize,
    pub columns: usize,
    /// The optimized objective: the profile's generalized cost, or the
    /// objective of the cost model in the units of its derived metric.
    pub cost: Vec<f64>,
    /// Travel time in seconds, turn and signal delays included.
    pub time_s: Vec<f64>,
    pub distance_m: Vec<f64>,
    /// Money of the path, start fee included; `None` without a cost model.
    pub money: Option<Vec<f64>>,
}

impl CostMatrix {
    pub fn index(&self, row: usize, column: usize) -> usize {
        row * self.columns + column
    }
}

impl PreparedRoutingEngine {
    /// Cost, time, distance and money between every origin and destination
    /// under `request.cost_model`. The hierarchy customized for the model
    /// is cached on this engine, so repeated matrices under one model pay
    /// for customization once.
    pub fn cost_matrix(&self, request: &CostMatrixRequest<'_>) -> Result<CostMatrix> {
        // Only total money is reported, so models that differ in
        // `breakdown` alone share one engine.
        let engine = match request.cost_model {
            Some(model) if self.cost_model().is_none() && model.breakdown => {
                let mut model = model.clone();
                model.breakdown = false;
                Some(self.cost_model_engine(&model)?)
            }
            Some(model) if self.cost_model().is_none() => Some(self.cost_model_engine(model)?),
            _ => None,
        };
        let engine = engine.as_deref().unwrap_or(self);
        let (rows, columns) = (request.origins.len(), request.destinations.len());
        let cells = rows * columns;
        let cost_model = engine.cost_model();
        let start_fees = request
            .origins
            .iter()
            .map(|origin| cost_model.map_or(0.0, |cost| cost.start_fee_at(origin.lon, origin.lat)))
            .collect::<Vec<_>>();
        let mut matrix = CostMatrix {
            rows,
            columns,
            cost: vec![f64::INFINITY; cells],
            time_s: vec![f64::INFINITY; cells],
            distance_m: vec![f64::INFINITY; cells],
            money: cost_model.map(|_| vec![f64::INFINITY; cells]),
        };
        if let Some(totals) = engine.matrix_totals(request, cost_model)? {
            for (index, totals) in totals.iter().enumerate() {
                let Some(totals) = totals else {
                    continue;
                };
                matrix.cost[index] = totals.cost;
                matrix.time_s[index] = totals.time_s;
                matrix.distance_m[index] = totals.distance_m as f64;
                if let (Some(money), Some(cost_model)) = (matrix.money.as_mut(), cost_model) {
                    money[index] = cost_model.money_of_edges(
                        totals.component,
                        totals.time_s,
                        start_fees[index / columns],
                    );
                }
            }
            return Ok(matrix);
        }
        let point_set = |points: &[LabeledPoint]| PointSetDocument {
            points: points.to_vec(),
            snap: request.snap.clone(),
            connectivity: ConnectivityPolicy {
                disconnected: DisconnectedNetworkMode::IgnoreUnreachable,
                ..Default::default()
            },
            fallback: Default::default(),
            returns: Default::default(),
            alternatives: Default::default(),
            temporal: Default::default(),
        };
        let result = engine.execute_matrix(
            &point_set(request.origins),
            &point_set(request.destinations),
        )?;
        anyhow::ensure!(
            result.cells.len() == cells,
            "matrix returned {} cells for {rows} x {columns} points",
            result.cells.len()
        );
        for (index, cell) in result.cells.iter().enumerate() {
            let (Some(cost), Some(time_s), Some(distance_m)) = (
                cell.total_generalized_cost,
                cell.total_travel_time_s,
                cell.total_distance_m,
            ) else {
                continue;
            };
            if cell.status != BatchItemStatus::Succeeded {
                continue;
            }
            matrix.cost[index] = cost;
            matrix.time_s[index] = time_s;
            matrix.distance_m[index] = distance_m as f64;
            if let (Some(money), Some(cost_model)) = (matrix.money.as_mut(), cost_model) {
                money[index] = cost_model
                    .money(&cell.components, time_s, start_fees[index / columns])
                    .unwrap_or(f64::INFINITY);
            }
        }
        Ok(matrix)
    }
}
