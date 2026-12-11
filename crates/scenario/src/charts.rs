//! Chart data of a plan: numbers that a program draws without further work.

use serde::{Deserialize, Serialize};

use crate::compare::{Indicator, Table, joined_first_values};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Chart {
    pub id: String,
    /// `bar` for categories, `histogram` for bins.
    pub kind: String,
    pub title: String,
    pub unit: String,
    /// The categories of the axis; for a histogram the lower bound of each
    /// bin, and one more entry for the end of the last one.
    pub axis: Vec<String>,
    pub series: Vec<ChartSeries>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ChartSeries {
    pub scenario: String,
    pub values: Vec<Option<f64>>,
}

/// Bins on each side of zero.
const HALF: usize = 10;

/// The charts of a plan: the relative change of the indicators, and how the
/// changes of single items spread.
pub fn charts(
    indicators: &[Indicator],
    baseline: Option<&Table>,
    scenarios: &[(&str, Option<&Table>)],
) -> Vec<Chart> {
    let mut charts = Vec::new();
    let shown = indicators
        .iter()
        .filter(|found| {
            found
                .values
                .iter()
                .any(|value| value.change_percent.is_some())
        })
        .collect::<Vec<_>>();
    if !shown.is_empty() && !scenarios.is_empty() {
        charts.push(Chart {
            id: "indicators".into(),
            kind: "bar".into(),
            title: "Change against the baseline".into(),
            unit: "%".into(),
            axis: shown.iter().map(|indicator| indicator.title()).collect(),
            series: scenarios
                .iter()
                .enumerate()
                .map(|(index, (id, _))| ChartSeries {
                    scenario: id.to_string(),
                    values: shown
                        .iter()
                        .map(|found| found.values.get(index)?.change_percent)
                        .collect(),
                })
                .collect(),
        });
    }
    let Some(baseline) = baseline else {
        return charts;
    };
    let Some(measure) = baseline.measures.first() else {
        return charts;
    };
    let changes = scenarios
        .iter()
        .map(|(id, table)| {
            let changes = table.map_or_else(Vec::new, |table| {
                joined_first_values(baseline, table)
                    .into_iter()
                    .map(|(before, after)| after - before)
                    .collect::<Vec<_>>()
            });
            (*id, changes)
        })
        .collect::<Vec<_>>();
    let largest = changes
        .iter()
        .flat_map(|(_, changes)| changes)
        .fold(0.0_f64, |largest, change| largest.max(change.abs()));
    // One item is no distribution.
    if largest == 0.0 || changes.iter().all(|(_, changes)| changes.len() < 2) {
        return charts;
    }
    let width = round_up(largest / HALF as f64);
    charts.push(Chart {
        id: "distribution".into(),
        kind: "histogram".into(),
        title: format!("Items by change of {}", measure.name),
        unit: measure.unit.into(),
        axis: (0..=2 * HALF)
            .map(|bin| {
                let bound = (bin as f64 - HALF as f64) * width;
                // Without the dust of the multiplication.
                ((bound * 1e6).round() / 1e6).to_string()
            })
            .collect(),
        series: changes
            .into_iter()
            .map(|(id, changes)| {
                let mut counts = vec![0.0; 2 * HALF];
                for change in changes.iter().filter(|change| **change != 0.0) {
                    let bin = (change / width).floor() as i64 + HALF as i64;
                    counts[bin.clamp(0, 2 * HALF as i64 - 1) as usize] += 1.0;
                }
                ChartSeries {
                    scenario: id.to_string(),
                    values: counts.into_iter().map(Some).collect(),
                }
            })
            .collect(),
    });
    charts
}

/// The next number of the form 1, 2 or 5 times a power of ten.
fn round_up(value: f64) -> f64 {
    let power = 10_f64.powf(value.log10().floor());
    let step = [1.0, 2.0, 5.0]
        .into_iter()
        .find(|step| step * power >= value * (1.0 - 1e-9));
    step.unwrap_or(10.0) * power
}
