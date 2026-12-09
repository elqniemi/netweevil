//! The result and the formats it is written in.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use netweevil_h3::{CellIndex, CellLayer};
use netweevil_vrp::io::vroom::plan_to_vroom;
use netweevil_vrp::io::{
    Instance, Plan, StopType, plan_geojson, write_stops_csv, write_vrplib_solution,
};
use netweevil_vrp::{VrpProblem, VrpSolution};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::request::Minimize;

/// What the costs of the plan are.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ObjectiveReport {
    pub minimize: String,
    /// Unit of `cost`, of vehicle `fixed_cost` and of prizes.
    pub unit: String,
}

impl ObjectiveReport {
    pub(crate) fn of(minimize: Minimize) -> Self {
        let (minimize, unit) = match minimize {
            Minimize::Time => ("time", "seconds of travel time"),
            Minimize::Distance => ("distance", "metres"),
            Minimize::Money => ("money", "money of the cost model"),
            Minimize::Generalized => (
                "generalized",
                "seconds of travel time plus money at the value of time",
            ),
            Minimize::Cost => ("cost", "the routing objective of the profile or cost model"),
        };
        Self {
            minimize: minimize.to_owned(),
            unit: unit.to_owned(),
        }
    }
}

/// How the matrices of one street profile and cost model were built.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MatrixReport {
    pub profile_id: String,
    /// Whether the legs are routed and priced under a cost model.
    pub cost_model: bool,
    /// The traffic the travel times hold, when any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub traffic: Option<String>,
    /// The matrices have `locations` squared cells.
    pub locations: usize,
    /// Positions without a way to or from any other position.
    pub unreachable_locations: usize,
    /// Further duration matrices for later departures.
    pub time_slices: usize,
    pub build_ms: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Timings {
    pub resolve_ms: f64,
    pub matrices_ms: f64,
    pub solve_ms: f64,
    pub geometry_ms: f64,
    pub total_ms: f64,
}

/// A plan with how it came about. The plan's members (`feasible`,
/// `summary`, `routes`, `unassigned`, `stats`) are at the top level of
/// the JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VrpResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis_id: Option<String>,
    pub objective: ObjectiveReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub departure_time: Option<String>,
    /// Distinct positions: the side of the matrices.
    pub locations: usize,
    pub jobs: usize,
    pub shipments: usize,
    pub vehicles: usize,
    #[serde(flatten)]
    pub plan: Plan,
    pub matrices: Vec<MatrixReport>,
    pub warnings: Vec<String>,
    pub timings: Timings,
}

/// A result with the solver problem it answers.
#[derive(Debug, Clone)]
pub struct VrpOutcome {
    pub result: VrpResult,
    pub problem: VrpProblem,
    pub solution: VrpSolution,
    /// Position per matrix location: `(lon, lat)` on a network, the
    /// file's own coordinates for a benchmark instance.
    pub coordinates: Vec<(f64, f64)>,
    pub(crate) client_cells: Vec<Option<(CellIndex, f64)>>,
}

/// A format a plan is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum OutputFormat {
    /// The full [`VrpResult`].
    #[default]
    Json,
    /// VROOM's solution JSON.
    Vroom,
    /// Routes, stops and unassigned jobs as features.
    Geojson,
    /// One row per stop.
    Csv,
    /// CVRPLIB solution text.
    Sol,
}

impl OutputFormat {
    pub const NAMES: &'static str = "json, vroom, geojson, csv, sol";

    pub fn parse(name: &str) -> Option<Self> {
        Some(match name.to_ascii_lowercase().as_str() {
            "json" | "netweevil" => Self::Json,
            "vroom" => Self::Vroom,
            "geojson" => Self::Geojson,
            "csv" => Self::Csv,
            "sol" | "vrplib" => Self::Sol,
            _ => return None,
        })
    }

    /// The format a file name asks for by its extension.
    pub fn of_extension(extension: &str) -> Option<Self> {
        Some(match extension.to_ascii_lowercase().as_str() {
            "json" => Self::Json,
            "geojson" => Self::Geojson,
            "csv" => Self::Csv,
            "sol" => Self::Sol,
            _ => return None,
        })
    }

    /// The name `parse` reads.
    pub fn name(self) -> &'static str {
        match self {
            Self::Json => "json",
            Self::Vroom => "vroom",
            Self::Geojson => "geojson",
            Self::Csv => "csv",
            Self::Sol => "sol",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Json | Self::Vroom => "application/json",
            Self::Geojson => "application/geo+json",
            Self::Csv => "text/csv; charset=utf-8",
            Self::Sol => "text/plain; charset=utf-8",
        }
    }
}

/// A plan in one of its formats.
#[derive(Debug, Clone, PartialEq)]
pub enum Rendered {
    Json(Value),
    Text(String),
}

impl VrpOutcome {
    /// The solver problem with its matrices and positions, for
    /// `write_vrplib` and `write_solomon`.
    pub fn instance(&self) -> Instance {
        Instance {
            name: self
                .result
                .analysis_id
                .clone()
                .unwrap_or_else(|| "netweevil".to_owned()),
            problem: self.problem.clone(),
            coordinates: self.coordinates.clone(),
        }
    }

    /// Routes as lines, stops and unassigned jobs as points, with the
    /// result's summary, warnings and timings as foreign members.
    pub fn geojson(&self) -> Value {
        let mut collection = plan_geojson(&self.result.plan);
        collection["analysis_id"] = serde_json::json!(self.result.analysis_id);
        collection["objective"] = serde_json::json!(self.result.objective);
        collection["warnings"] = serde_json::json!(self.result.warnings);
        collection["timings"] = serde_json::json!(self.result.timings);
        collection
    }

    /// The plan in VROOM's solution shape.
    pub fn vroom(&self) -> Value {
        let mut value = plan_to_vroom(&self.result.plan);
        let timings = &self.result.timings;
        value["summary"]["computing_times"] = serde_json::json!({
            "loading": (timings.resolve_ms + timings.matrices_ms).round() as i64,
            "solving": timings.solve_ms.round() as i64,
            "routing": timings.geometry_ms.round() as i64,
        });
        value
    }

    pub fn stops_csv(&self) -> String {
        write_stops_csv(&self.result.plan)
    }

    /// CVRPLIB solution text; `Cost` is the plan's objective.
    pub fn vrplib_solution(&self) -> String {
        write_vrplib_solution(
            &self.problem,
            &self.result.plan,
            self.result.plan.summary.cost,
        )
    }

    pub fn render(&self, format: OutputFormat) -> Result<Rendered> {
        Ok(match format {
            OutputFormat::Json => Rendered::Json(serde_json::to_value(&self.result)?),
            OutputFormat::Vroom => Rendered::Json(self.vroom()),
            OutputFormat::Geojson => Rendered::Json(self.geojson()),
            OutputFormat::Csv => Rendered::Text(self.stops_csv()),
            OutputFormat::Sol => Rendered::Text(self.vrplib_solution()),
        })
    }

    /// The plan per cell, for jobs that came from a cell layer: `amount`
    /// (what the cell asked for), `served`, `unserved`, `route` (number
    /// of the route that serves the cell, the first when several do),
    /// `sequence` (position on that route) and `arrival_s` (earliest
    /// arrival).
    pub fn cell_layer(&self, layer_id: &str) -> Result<CellLayer> {
        #[derive(Default)]
        struct Cell {
            amount: f64,
            served: f64,
            visit: Option<(usize, usize, f64)>,
        }
        let mut cells = BTreeMap::<CellIndex, Cell>::new();
        for (cell, amount) in self.client_cells.iter().flatten() {
            cells.entry(*cell).or_default().amount += amount;
        }
        ensure!(
            !cells.is_empty(),
            "no job came from a cell layer, so there is no layer to store"
        );
        for (number, route) in self.result.plan.routes.iter().enumerate() {
            for (sequence, stop) in route.stops.iter().enumerate() {
                if stop.kind != StopType::Job {
                    continue;
                }
                let Some((cell, amount)) = stop
                    .job
                    .and_then(|job| self.client_cells.get(job).copied().flatten())
                else {
                    continue;
                };
                let entry = cells.entry(cell).or_default();
                entry.served += amount;
                let earlier = entry
                    .visit
                    .is_none_or(|(_, _, arrival)| stop.arrival_s < arrival);
                if earlier {
                    entry.visit = Some((number + 1, sequence, stop.arrival_s));
                }
            }
        }
        let mut layer = CellLayer::new(layer_id)?;
        layer.label = "Vehicle routing".into();
        layer.description = format!(
            "Plan of {} routes over {} demand cells",
            self.result.plan.routes.len(),
            cells.len()
        );
        layer.columns = [
            "amount",
            "served",
            "unserved",
            "route",
            "sequence",
            "arrival_s",
        ]
        .map(String::from)
        .to_vec();
        for (cell, entry) in cells {
            layer.cells.insert(
                cell,
                vec![
                    Some(entry.amount),
                    Some(entry.served),
                    Some((entry.amount - entry.served).max(0.0)),
                    entry.visit.map(|visit| visit.0 as f64),
                    entry.visit.map(|visit| visit.1 as f64),
                    entry.visit.map(|visit| visit.2),
                ],
            );
        }
        layer.validate()?;
        Ok(layer)
    }
}
