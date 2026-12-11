//! Results: the solver's solution with the geometry it does not know, and
//! exports of it.

use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use netweevil_facility::{Solution, SolveStatus};
use netweevil_h3::{CellIndex, CellLayer};
use netweevil_transit::{TransitFareSource, TransitFeedUse, TransitRealtimeReport};
use netweevil_transit_network::NetworkReport;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::request::{Direction, Impedance};
use crate::resolve::Resolved;

/// How the cost layer of one mode was built.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModeReport {
    pub name: String,
    /// `street` or `transit`.
    pub network: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub feed_id: Option<String>,
    /// The feeds of a transit mode over several feeds.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub feeds: Vec<TransitFeedUse>,
    /// The live data of a transit mode with `realtime`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub realtime: Option<Box<TransitRealtimeReport>>,
    /// What the transit network said about itself, until it is reported.
    #[serde(skip)]
    pub(crate) stop_network: Option<NetworkReport>,
    pub impedance: Impedance,
    /// Travel-time limit the layer was built with.
    pub cutoff_s: f64,
    /// Demand and candidate pairs the mode connects within its limits.
    pub pairs: usize,
    /// Points without a street network position, unreachable by the mode.
    pub unsnapped_demand: usize,
    pub unsnapped_candidates: usize,
    /// Bound on the routing objective the street searches were pruned at;
    /// absent when the profile admits none and the searches ran complete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub search_bound: Option<f64>,
    /// Street pairs a travel-time search could not rule out; the layer's
    /// pairs are among them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_pairs: Option<usize>,
    /// Finding them, and the sampled search bound.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub candidate_ms: Option<f64>,
    /// Street pairs routed one by one (within one edge, over turn
    /// restriction edges, or at points off the main network).
    pub explicit_pairs: usize,
    /// Demand and candidate points off the main street network; their
    /// pairs are routed one by one.
    pub irregular_demand: usize,
    pub irregular_candidates: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snap_ms: Option<f64>,
    /// Street layer phases: candidate searches, demand searches and
    /// joins, pairs routed one by one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scan_ms: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub explicit_ms: Option<f64>,
    /// Stop times the transit searches returned.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stop_rows: Option<usize>,
    /// Where the fares of a transit mode with `fares` came from, and
    /// their currency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fare_source: Option<TransitFareSource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fare_currency: Option<String>,
    /// Stop times whose journey has a ride that no fare rule prices; such
    /// a ride counts as free.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unpriced_stop_rows: Option<usize>,
    pub build_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SiteLocation {
    /// Candidate index, as in the solution.
    pub candidate: u32,
    pub id: String,
    pub lon: f64,
    pub lat: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PointLocation {
    pub id: String,
    pub lon: f64,
    pub lat: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScenarioResult {
    pub name: String,
    pub sites: Vec<SiteLocation>,
    pub solution: Solution,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct Timings {
    /// Reading demand and candidates.
    pub resolve_ms: f64,
    /// Building every mode's cost layer.
    pub layers_ms: f64,
    /// Fusing the layers.
    pub prepare_ms: f64,
    /// Solving the problem and its scenarios.
    pub solve_ms: f64,
    pub total_ms: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SitingResult {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub analysis_id: Option<String>,
    pub direction: Direction,
    pub demand_count: usize,
    pub candidate_count: usize,
    /// Mode names; allocations refer to modes by index into this list.
    pub mode_names: Vec<String>,
    pub modes: Vec<ModeReport>,
    /// The chosen sites of `solution`, with their positions.
    pub sites: Vec<SiteLocation>,
    pub solution: Solution,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scenarios: Vec<ScenarioResult>,
    /// The demand points allocation rows index, when requested.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub demand: Option<Vec<PointLocation>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
    pub timings: Timings,
}

/// A result with the points it was computed for, which exports need.
#[derive(Debug, Clone)]
pub struct SitingOutcome {
    pub result: SitingResult,
    pub resolved: Resolved,
}

fn status_name(status: SolveStatus) -> &'static str {
    match status {
        SolveStatus::Optimal => "optimal",
        SolveStatus::Feasible => "feasible",
        SolveStatus::Infeasible => "infeasible",
    }
}

impl SitingOutcome {
    pub(crate) fn solution_of(&self, scenario: Option<&str>) -> Result<&Solution> {
        match scenario {
            None => Ok(&self.result.solution),
            Some(name) => self
                .result
                .scenarios
                .iter()
                .find(|scenario| scenario.name == name)
                .map(|scenario| &scenario.solution)
                .ok_or_else(|| anyhow::anyhow!("no scenario '{name}'")),
        }
    }

    /// The solution as GeoJSON: one point per chosen site and, when
    /// `allocation_lines` allows, one line per allocation row from its
    /// demand point to its facility (at most `max_lines`, heaviest
    /// first).
    pub fn geojson(&self, scenario: Option<&str>, max_lines: usize) -> Result<Value> {
        let solution = self.solution_of(scenario)?;
        let modes = &self.result.mode_names;
        let mut features = Vec::new();
        for facility in &solution.facilities {
            let point = &self.resolved.candidate_points[facility.candidate as usize];
            features.push(json!({
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [point.lon, point.lat]},
                "properties": {
                    "kind": "facility",
                    "candidate": facility.candidate,
                    "id": point.id,
                    "required": facility.required,
                    "weight": facility.weight,
                    "demand_count": facility.demand_count,
                    "capacity": facility.capacity,
                    "utilization": facility.utilization,
                    "mean_impedance": facility.mean_impedance,
                    "max_impedance": facility.max_impedance,
                },
            }));
        }
        let mut rows = solution
            .allocation
            .iter()
            .filter(|row| row.facility.is_some())
            .collect::<Vec<_>>();
        if rows.len() > max_lines {
            rows.sort_by(|left, right| right.weight.total_cmp(&left.weight));
            rows.truncate(max_lines);
        }
        for row in rows {
            let demand = &self.resolved.demand_points[row.demand as usize];
            let site = &self.resolved.candidate_points[row.facility.expect("served") as usize];
            features.push(json!({
                "type": "Feature",
                "geometry": {
                    "type": "LineString",
                    "coordinates": [[demand.lon, demand.lat], [site.lon, site.lat]],
                },
                "properties": {
                    "kind": "allocation",
                    "demand": demand.id,
                    "facility": site.id,
                    "mode": row.mode.and_then(|mode| modes.get(mode as usize)),
                    "weight": row.weight,
                    "impedance": row.impedance,
                    "time_s": row.time_s,
                    "distance_m": row.distance_m,
                    "covered": row.covered,
                },
            }));
        }
        Ok(json!({
            "type": "FeatureCollection",
            "properties": {
                "analysis_id": self.result.analysis_id,
                "scenario": scenario,
                "status": status_name(solution.status),
                "objective": solution.objective.name,
                "objective_value": solution.objective.value,
            },
            "features": features,
        }))
    }

    /// The allocation as CSV, one row per allocation entry.
    pub fn allocation_csv(&self, scenario: Option<&str>) -> Result<String> {
        let solution = self.solution_of(scenario)?;
        let modes = &self.result.mode_names;
        let quote = |text: &str| {
            if text.contains([',', '"', '\n']) {
                format!("\"{}\"", text.replace('"', "\"\""))
            } else {
                text.to_string()
            }
        };
        let number = |value: Option<f64>| value.map(|value| value.to_string()).unwrap_or_default();
        let mut out = String::from(
            "demand_id,demand_lon,demand_lat,weight,facility_id,facility_lon,facility_lat,mode,impedance,time_s,distance_m,covered\n",
        );
        for row in &solution.allocation {
            let demand = &self.resolved.demand_points[row.demand as usize];
            let site = row
                .facility
                .map(|facility| &self.resolved.candidate_points[facility as usize]);
            out.push_str(&format!(
                "{},{},{},{},{},{},{},{},{},{},{},{}\n",
                quote(&demand.id),
                demand.lon,
                demand.lat,
                row.weight,
                site.map(|site| quote(&site.id)).unwrap_or_default(),
                number(site.map(|site| site.lon)),
                number(site.map(|site| site.lat)),
                row.mode
                    .and_then(|mode| modes.get(mode as usize))
                    .map(|mode| quote(mode))
                    .unwrap_or_default(),
                number(row.impedance),
                number(row.time_s),
                number(row.distance_m),
                row.covered
                    .map(|covered| covered.to_string())
                    .unwrap_or_default(),
            ));
        }
        Ok(out)
    }

    /// The allocation as a cell layer, for demand that came from cells:
    /// per cell the allocated `weight`, the weighted mean `impedance` and
    /// `time_s` of its served demand, the candidate index of the
    /// `facility` serving most of it and the `served` share.
    pub fn allocation_layer(&self, scenario: Option<&str>, layer_id: &str) -> Result<CellLayer> {
        let solution = self.solution_of(scenario)?;
        ensure!(
            !solution.allocation.is_empty(),
            "the solution carries no allocation to store"
        );
        #[derive(Default)]
        struct Cell {
            weight: f64,
            served: f64,
            impedance: f64,
            time: f64,
            timed: f64,
            by_facility: BTreeMap<u32, f64>,
        }
        let mut cells = BTreeMap::<CellIndex, Cell>::new();
        for row in &solution.allocation {
            let Some(cell) = self.resolved.demand_points[row.demand as usize].cell else {
                continue;
            };
            let cell = cells.entry(cell).or_default();
            cell.weight += row.weight;
            let Some(facility) = row.facility else {
                continue;
            };
            cell.served += row.weight;
            cell.impedance += row.weight * row.impedance.unwrap_or(0.0);
            if let Some(time) = row.time_s {
                cell.time += row.weight * time;
                cell.timed += row.weight;
            }
            *cell.by_facility.entry(facility).or_default() += row.weight;
        }
        ensure!(
            !cells.is_empty(),
            "the demand did not come from cells, so there is no layer to store"
        );
        let mut layer = CellLayer::new(layer_id)?;
        layer.label = "Location-allocation".into();
        layer.description = format!(
            "Allocation of {} demand cells to {} facilities",
            cells.len(),
            solution.chosen.len()
        );
        layer.columns = ["weight", "served", "impedance", "time_s", "facility"]
            .map(String::from)
            .to_vec();
        for (cell, values) in cells {
            let facility = values
                .by_facility
                .iter()
                .max_by(|left, right| left.1.total_cmp(right.1))
                .map(|(facility, _)| f64::from(*facility));
            layer.cells.insert(
                cell,
                vec![
                    Some(values.weight),
                    Some(if values.weight > 0.0 {
                        values.served / values.weight
                    } else {
                        0.0
                    }),
                    (values.served > 0.0).then(|| values.impedance / values.served),
                    (values.timed > 0.0).then(|| values.time / values.timed),
                    facility,
                ],
            );
        }
        layer.validate()?;
        Ok(layer)
    }
}
