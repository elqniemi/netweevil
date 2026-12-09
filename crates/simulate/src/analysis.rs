//! Analyses of finished runs: comparison of two runs, comparison with
//! observed link counts, and simulated speeds as a traffic source.

use std::collections::{BTreeMap, HashMap};
use std::fmt::Write as _;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::interchange::LinkCount;
use crate::network::SimNetwork;
use crate::output::{AgentTrajectory, SimulationResult};

/// One measure in two runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MetricDelta {
    pub name: String,
    pub unit: String,
    pub base: f64,
    pub other: f64,
    /// `other - base`.
    pub delta: f64,
    /// The delta as a percentage of `base`; absent when `base` is 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delta_pct: Option<f64>,
}

impl MetricDelta {
    fn new(name: &str, unit: &str, base: f64, other: f64) -> Self {
        Self {
            name: name.to_string(),
            unit: unit.to_string(),
            base,
            other,
            delta: other - base,
            delta_pct: (base != 0.0).then(|| (other - base) / base * 100.0),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FleetDelta {
    pub fleet_id: String,
    pub metrics: Vec<MetricDelta>,
}

/// Traffic of one directed edge in two runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EdgeDelta {
    pub edge: u32,
    pub base_traversals: u32,
    pub other_traversals: u32,
    pub delta_traversals: i64,
    /// Mean time on the edge; 0 without traversals.
    pub base_mean_time_s: f64,
    pub other_mean_time_s: f64,
}

/// Differences between a base run and another run of the same dataset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ResultComparison {
    pub base_id: String,
    pub other_id: String,
    pub metrics: Vec<MetricDelta>,
    pub fleets: Vec<FleetDelta>,
    /// Edges with a change in traversals, largest change first.
    pub edges: Vec<EdgeDelta>,
    /// Edges with a change, before the list was cut to the largest ones.
    pub edges_changed: u32,
}

fn weighted_mean(result: &SimulationResult, value: impl Fn(usize) -> Option<f64>) -> f64 {
    let (mut sum, mut weight) = (0.0, 0.0);
    for (index, fleet) in result.fleets.iter().enumerate() {
        if let Some(value) = value(index) {
            sum += value * fleet.arrived as f64;
            weight += fleet.arrived as f64;
        }
    }
    if weight > 0.0 { sum / weight } else { 0.0 }
}

/// Compares two runs. `max_edges` limits the edge list to the edges with
/// the largest change in traversals; 0 leaves the list out.
pub fn compare_results(
    base: &SimulationResult,
    other: &SimulationResult,
    max_edges: usize,
) -> ResultComparison {
    let mut metrics = vec![
        MetricDelta::new(
            "agents_total",
            "agents",
            base.summary.agents_total as f64,
            other.summary.agents_total as f64,
        ),
        MetricDelta::new(
            "agents_arrived",
            "agents",
            base.summary.agents_arrived as f64,
            other.summary.agents_arrived as f64,
        ),
        MetricDelta::new(
            "agents_unfinished",
            "agents",
            base.summary.agents_unfinished as f64,
            other.summary.agents_unfinished as f64,
        ),
        MetricDelta::new(
            "mean_travel_time_s",
            "s",
            weighted_mean(base, |fleet| base.fleets[fleet].mean_travel_time_s),
            weighted_mean(other, |fleet| other.fleets[fleet].mean_travel_time_s),
        ),
        MetricDelta::new(
            "mean_delay_s",
            "s",
            weighted_mean(base, |fleet| base.fleets[fleet].mean_delay_s),
            weighted_mean(other, |fleet| other.fleets[fleet].mean_delay_s),
        ),
        MetricDelta::new(
            "mean_distance_m",
            "m",
            weighted_mean(base, |fleet| base.fleets[fleet].mean_distance_m),
            weighted_mean(other, |fleet| other.fleets[fleet].mean_distance_m),
        ),
        MetricDelta::new(
            "total_reroutes",
            "reroutes",
            base.summary.total_reroutes as f64,
            other.summary.total_reroutes as f64,
        ),
    ];
    if let (Some(base), Some(other)) = (&base.network, &other.network) {
        metrics.push(MetricDelta::new(
            "vehicle_km",
            "km",
            base.vehicle_km,
            other.vehicle_km,
        ));
        metrics.push(MetricDelta::new(
            "vehicle_hours",
            "h",
            base.vehicle_hours,
            other.vehicle_hours,
        ));
        metrics.push(MetricDelta::new(
            "delay_hours",
            "h",
            base.delay_hours,
            other.delay_hours,
        ));
        metrics.push(MetricDelta::new(
            "mean_speed_kph",
            "km/h",
            base.mean_speed_kph,
            other.mean_speed_kph,
        ));
    }
    if let (Some(base), Some(other)) = (&base.emissions, &other.emissions) {
        metrics.push(MetricDelta::new("co2_kg", "kg", base.co2_kg, other.co2_kg));
        metrics.push(MetricDelta::new("fuel_l", "l", base.fuel_l, other.fuel_l));
    }

    let mut fleets = Vec::new();
    for base_fleet in &base.fleets {
        let Some(other_fleet) = other
            .fleets
            .iter()
            .find(|fleet| fleet.fleet_id == base_fleet.fleet_id)
        else {
            continue;
        };
        fleets.push(FleetDelta {
            fleet_id: base_fleet.fleet_id.clone(),
            metrics: vec![
                MetricDelta::new(
                    "dispatched",
                    "agents",
                    base_fleet.dispatched as f64,
                    other_fleet.dispatched as f64,
                ),
                MetricDelta::new(
                    "arrived",
                    "agents",
                    base_fleet.arrived as f64,
                    other_fleet.arrived as f64,
                ),
                MetricDelta::new(
                    "mean_travel_time_s",
                    "s",
                    base_fleet.mean_travel_time_s.unwrap_or(0.0),
                    other_fleet.mean_travel_time_s.unwrap_or(0.0),
                ),
                MetricDelta::new(
                    "mean_delay_s",
                    "s",
                    base_fleet.mean_delay_s.unwrap_or(0.0),
                    other_fleet.mean_delay_s.unwrap_or(0.0),
                ),
                MetricDelta::new(
                    "mean_distance_m",
                    "m",
                    base_fleet.mean_distance_m.unwrap_or(0.0),
                    other_fleet.mean_distance_m.unwrap_or(0.0),
                ),
            ],
        });
    }

    let mut edges: BTreeMap<u32, EdgeDelta> = BTreeMap::new();
    let mean = |seconds: f32, traversals: u32| {
        if traversals > 0 {
            seconds as f64 / traversals as f64
        } else {
            0.0
        }
    };
    if max_edges > 0 {
        for usage in &base.edge_usage {
            edges.insert(
                usage.edge,
                EdgeDelta {
                    edge: usage.edge,
                    base_traversals: usage.traversals,
                    other_traversals: 0,
                    delta_traversals: -(usage.traversals as i64),
                    base_mean_time_s: mean(usage.vehicle_seconds, usage.traversals),
                    other_mean_time_s: 0.0,
                },
            );
        }
        for usage in &other.edge_usage {
            let entry = edges.entry(usage.edge).or_insert(EdgeDelta {
                edge: usage.edge,
                base_traversals: 0,
                other_traversals: 0,
                delta_traversals: 0,
                base_mean_time_s: 0.0,
                other_mean_time_s: 0.0,
            });
            entry.other_traversals = usage.traversals;
            entry.other_mean_time_s = mean(usage.vehicle_seconds, usage.traversals);
            entry.delta_traversals = usage.traversals as i64 - entry.base_traversals as i64;
        }
    }
    let mut edges: Vec<EdgeDelta> = edges
        .into_values()
        .filter(|edge| edge.delta_traversals != 0)
        .collect();
    let edges_changed = edges.len() as u32;
    edges.sort_by(|a, b| {
        b.delta_traversals
            .abs()
            .cmp(&a.delta_traversals.abs())
            .then(a.edge.cmp(&b.edge))
    });
    edges.truncate(max_edges);

    ResultComparison {
        base_id: base.scenario.scenario.id.clone(),
        other_id: other.scenario.scenario.id.clone(),
        metrics,
        fleets,
        edges,
        edges_changed,
    }
}

impl ResultComparison {
    /// A table of the measures, one line each.
    pub fn to_text(&self) -> String {
        let mut text = format!("base '{}' -> other '{}'\n", self.base_id, self.other_id);
        let line = |text: &mut String, indent: &str, metric: &MetricDelta| {
            let pct = metric
                .delta_pct
                .map(|pct| format!(" ({pct:+.1}%)"))
                .unwrap_or_default();
            let _ = writeln!(
                text,
                "{indent}{:<20} {:>14.2} {:>14.2} {:>+14.2}{pct} {}",
                metric.name, metric.base, metric.other, metric.delta, metric.unit
            );
        };
        for metric in &self.metrics {
            line(&mut text, "  ", metric);
        }
        for fleet in &self.fleets {
            let _ = writeln!(text, "  fleet '{}'", fleet.fleet_id);
            for metric in &fleet.metrics {
                line(&mut text, "    ", metric);
            }
        }
        let _ = writeln!(
            text,
            "  edges with a change in traversals: {}",
            self.edges_changed
        );
        text
    }

    /// One line per listed edge with the change in traversals.
    pub fn edges_to_geojson(&self, network: &SimNetwork) -> Value {
        let features: Vec<Value> = self
            .edges
            .iter()
            .filter(|edge| (edge.edge as usize) < network.edge_count())
            .map(|edge| {
                let from = network.edge_from[edge.edge as usize] as usize;
                let to = network.edge_to[edge.edge as usize] as usize;
                json!({
                    "type": "Feature",
                    "geometry": {
                        "type": "LineString",
                        "coordinates": [
                            [network.node_lon[from], network.node_lat[from]],
                            [network.node_lon[to], network.node_lat[to]],
                        ],
                    },
                    "properties": {
                        "edge": edge.edge,
                        "base_traversals": edge.base_traversals,
                        "other_traversals": edge.other_traversals,
                        "delta_traversals": edge.delta_traversals,
                        "base_mean_time_s": edge.base_mean_time_s,
                        "other_mean_time_s": edge.other_mean_time_s,
                    },
                })
            })
            .collect();
        json!({"type": "FeatureCollection", "features": features})
    }
}

/// One observed count next to the run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CountRow {
    pub edge: u32,
    pub start_s: f64,
    pub end_s: f64,
    pub observed: f64,
    pub simulated: f64,
    /// GEH statistic of the two hourly flows.
    pub geh: f64,
}

/// How well a run reproduces observed link counts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CountComparison {
    pub rows: Vec<CountRow>,
    pub observed_total: f64,
    pub simulated_total: f64,
    /// Root mean square error of the counts.
    pub rmse: f64,
    /// `rmse` as a percentage of the mean observed count.
    pub rmse_pct: f64,
    pub mean_geh: f64,
    /// Share of the counts with GEH below 5.
    pub geh_below_5_share: f64,
    /// Demand multiplier that makes the totals equal: observed over
    /// simulated. 1 when the run has no vehicle on a counted edge.
    pub suggested_scale: f64,
}

/// Compares the vehicles that entered each counted edge with the observed
/// counts. A count without an end covers the time up to `simulated_s`.
pub fn compare_counts(
    trajectories: &[AgentTrajectory],
    counts: &[LinkCount],
    simulated_s: f64,
) -> CountComparison {
    let mut entries: HashMap<u32, Vec<f32>> = counts
        .iter()
        .map(|count| (count.edge, Vec::new()))
        .collect();
    for trajectory in trajectories {
        for (edge, time) in trajectory.edges.iter().zip(&trajectory.enter_s) {
            if let Some(times) = entries.get_mut(edge) {
                times.push(*time);
            }
        }
    }
    for times in entries.values_mut() {
        times.sort_by(f32::total_cmp);
    }
    let mut rows = Vec::with_capacity(counts.len());
    let (mut observed_total, mut simulated_total) = (0.0, 0.0);
    let (mut square_sum, mut geh_sum, mut geh_good) = (0.0, 0.0, 0usize);
    for count in counts {
        let end_s = if count.end_s.is_finite() {
            count.end_s
        } else {
            simulated_s
        };
        let times = &entries[&count.edge];
        let first = times.partition_point(|time| (*time as f64) < count.start_s);
        let last = times.partition_point(|time| (*time as f64) < end_s);
        let simulated = last.saturating_sub(first) as f64;
        let hours = ((end_s - count.start_s) / 3600.0).max(1e-9);
        let (observed_h, simulated_h) = (count.count / hours, simulated / hours);
        let geh = if observed_h + simulated_h > 0.0 {
            (2.0 * (simulated_h - observed_h).powi(2) / (simulated_h + observed_h)).sqrt()
        } else {
            0.0
        };
        observed_total += count.count;
        simulated_total += simulated;
        square_sum += (simulated - count.count).powi(2);
        geh_sum += geh;
        geh_good += usize::from(geh < 5.0);
        rows.push(CountRow {
            edge: count.edge,
            start_s: count.start_s,
            end_s,
            observed: count.count,
            simulated,
            geh,
        });
    }
    let n = rows.len().max(1) as f64;
    let rmse = (square_sum / n).sqrt();
    let mean_observed = observed_total / n;
    CountComparison {
        observed_total,
        simulated_total,
        rmse,
        rmse_pct: if mean_observed > 0.0 {
            rmse / mean_observed * 100.0
        } else {
            0.0
        },
        mean_geh: geh_sum / n,
        geh_below_5_share: geh_good as f64 / n,
        suggested_scale: if simulated_total > 0.0 && observed_total > 0.0 {
            observed_total / simulated_total
        } else {
            1.0
        },
        rows,
    }
}

impl CountComparison {
    pub fn to_csv(&self) -> String {
        let mut csv = String::from("edge_id,start_s,end_s,observed,simulated,geh\n");
        for row in &self.rows {
            let _ = writeln!(
                csv,
                "{},{},{},{},{},{:.2}",
                row.edge, row.start_s, row.end_s, row.observed, row.simulated, row.geh
            );
        }
        csv
    }
}

/// Simulated speeds as a traffic source for `netweevil traffic import`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrafficSourceExport {
    /// The traffic source document. It names `assignments_csv`.
    pub document: Value,
    /// `feature_id,direction,speeds_kph` with one day of buckets per row.
    pub assignments_csv: String,
    /// Directed features with at least one observed bucket.
    pub features: u32,
}

/// Mean speeds of the run per source feature, direction and time-of-day
/// bucket. Time 0 of the run is midnight. `edge_features` gives the source
/// feature id and direction (1 forward, -1 backward) of each directed
/// edge. A bucket with fewer than `min_samples` traversals stays 0, which
/// means that the profile speed applies.
#[allow(clippy::too_many_arguments)]
pub fn traffic_source_from_trajectories(
    trajectories: &[AgentTrajectory],
    network: &SimNetwork,
    edge_features: &dyn Fn(usize) -> (i64, i8),
    traffic_id: &str,
    timezone: &str,
    bucket_minutes: u16,
    assignments_file: &str,
    min_samples: u32,
) -> TrafficSourceExport {
    let bucket_minutes = if bucket_minutes == 0 || 60 % bucket_minutes != 0 {
        15
    } else {
        bucket_minutes
    };
    let bucket_s = bucket_minutes as f64 * 60.0;
    let per_day = (24 * 60 / bucket_minutes) as usize;
    #[derive(Clone, Copy, Default)]
    struct Cell {
        length_m: f64,
        time_s: f64,
        samples: u32,
    }
    let mut features: BTreeMap<(i64, i8), Vec<Cell>> = BTreeMap::new();
    for trajectory in trajectories {
        for (index, edge) in trajectory.edges.iter().enumerate() {
            let edge = *edge as usize;
            let (Some(enter), Some(exit)) = (
                trajectory.enter_s.get(index).map(|time| *time as f64),
                crate::interchange::exit_time(trajectory, index),
            ) else {
                continue;
            };
            // The first and the last edge of a trip are driven in part.
            if index == 0 || index + 1 == trajectory.edges.len() || edge >= network.edge_count() {
                continue;
            }
            let time_s = exit - enter;
            if time_s <= 0.0 {
                continue;
            }
            let (feature, direction) = edge_features(edge);
            if direction == 0 {
                continue;
            }
            let bucket = ((enter.max(0.0) / bucket_s).floor() as usize) % per_day;
            let cell = &mut features
                .entry((feature, direction.signum()))
                .or_insert_with(|| vec![Cell::default(); per_day])[bucket];
            cell.length_m += network.edge_length_m[edge] as f64;
            cell.time_s += time_s;
            cell.samples += 1;
        }
    }
    let mut csv = String::from("feature_id,direction,speeds_kph\n");
    let mut written = 0u32;
    for ((feature, direction), cells) in &features {
        if !cells.iter().any(|cell| cell.samples >= min_samples.max(1)) {
            continue;
        }
        written += 1;
        let _ = write!(
            csv,
            "{feature},{},",
            if *direction > 0 {
                "forward"
            } else {
                "backward"
            }
        );
        for (index, cell) in cells.iter().enumerate() {
            if index > 0 {
                csv.push(' ');
            }
            if cell.samples >= min_samples.max(1) && cell.time_s > 0.0 {
                let kph = (cell.length_m / cell.time_s * 3.6).clamp(1.0, 250.0);
                let _ = write!(csv, "{kph:.1}");
            } else {
                csv.push('0');
            }
        }
        csv.push('\n');
    }
    TrafficSourceExport {
        document: json!({
            "traffic_id": traffic_id,
            "timezone": timezone,
            "bucket_minutes": bucket_minutes,
            "patterns": [],
            "assignments": [],
            "assignments_csv": assignments_file,
        }),
        assignments_csv: csv,
        features: written,
    }
}
