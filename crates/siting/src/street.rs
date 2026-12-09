//! Cost layers of street modes: sparse many-to-many costs within the
//! mode's cutoff, on the profile's hierarchy.

use anyhow::{Context, Result, bail, ensure};
use netweevil_facility::CostMatrix;
use netweevil_query::{
    CostModel, LabeledPoint, PreparedRoutingEngine, SnapOptions, SparseCostRequest,
};

use crate::request::{Direction, Impedance};
use crate::resolve::ResolvedPoint;
use crate::result::ModeReport;

pub(crate) struct StreetMode<'a> {
    pub(crate) cost_model: Option<&'a CostModel>,
    pub(crate) cutoff_s: f64,
    pub(crate) max_distance_m: Option<f64>,
    pub(crate) impedance: Impedance,
    pub(crate) value_of_time_per_hour: Option<f64>,
    pub(crate) snap_max_distance_m: Option<f64>,
}

fn labeled(points: &[ResolvedPoint]) -> Vec<LabeledPoint> {
    points
        .iter()
        .map(|point| LabeledPoint {
            // Ids only key per-point snap constraints, which are not used.
            id: String::new(),
            lon: point.lon,
            lat: point.lat,
            z: None,
        })
        .collect()
}

/// Demand-to-candidate costs of one street mode. Demand is the streamed
/// side and the candidates the indexed one; `direction` says which way
/// the paths run.
pub(crate) fn street_layer(
    engine: &PreparedRoutingEngine,
    demand: &[ResolvedPoint],
    candidates: &[ResolvedPoint],
    direction: Direction,
    mode: &StreetMode<'_>,
    report: &mut ModeReport,
) -> Result<CostMatrix> {
    let seconds_per_money = match mode.impedance {
        Impedance::Generalized => {
            let value = mode
                .value_of_time_per_hour
                .or(mode
                    .cost_model
                    .and_then(|model| model.value_of_time_per_hour))
                .context("a generalized impedance needs value_of_time_per_hour")?;
            ensure!(value > 0.0, "value_of_time_per_hour must be positive");
            3600.0 / value
        }
        _ => 0.0,
    };
    if matches!(mode.impedance, Impedance::Money | Impedance::Generalized)
        && mode.cost_model.is_none()
    {
        bail!("a money or generalized impedance on a street mode needs a cost_model");
    }
    let mut snap = SnapOptions::default();
    if let Some(distance) = mode.snap_max_distance_m {
        snap.max_distance_m = distance;
    }
    let rows = labeled(demand);
    let columns = labeled(candidates);
    let matrix = engine.sparse_cost_matrix(&SparseCostRequest {
        rows: &rows,
        columns: &columns,
        rows_are_origins: direction == Direction::ToFacility,
        snap,
        cost_model: mode.cost_model,
        max_cost: None,
        max_time_s: Some(mode.cutoff_s),
        max_distance_m: mode.max_distance_m,
    })?;
    report.pairs = matrix.len();
    report.unsnapped_demand = matrix.unsnapped_rows.len();
    report.unsnapped_candidates = matrix.unsnapped_columns.len();
    report.search_bound = matrix.stats.search_bound;
    report.explicit_pairs = matrix.stats.explicit_cells;
    report.snap_ms = Some(matrix.stats.snap_ms);
    report.candidate_pairs = matrix.stats.candidate_cells;
    report.candidate_ms = matrix
        .stats
        .candidate_cells
        .map(|_| matrix.stats.candidate_ms);
    report.irregular_demand = matrix.stats.irregular_rows;
    report.irregular_candidates = matrix.stats.irregular_columns;
    report.index_ms = Some(matrix.stats.bucket_ms);
    report.scan_ms = Some(matrix.stats.scan_ms);
    report.explicit_ms = Some(matrix.stats.explicit_ms);
    let time_s = match mode.impedance {
        Impedance::Time => matrix.time_s,
        Impedance::Cost => matrix.cost,
        Impedance::Money => matrix.money.context("the cost model reported no money")?,
        Impedance::Generalized => {
            let money = matrix.money.context("the cost model reported no money")?;
            matrix
                .time_s
                .iter()
                .zip(&money)
                .map(|(time, money)| time + money * seconds_per_money as f32)
                .collect()
        }
    };
    Ok(CostMatrix::Sparse {
        offsets: matrix.offsets,
        candidates: matrix.column,
        time_s,
        distance_m: Some(matrix.distance_m),
    })
}
