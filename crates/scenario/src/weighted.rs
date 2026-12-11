//! Indicators that count people, trips and opportunities: the weights come
//! from the request of each scenario, so a change of demand shows in them.
//!
//! The analyses ignore these members of a request: `weight` and `groups`
//! (weights by population group) of an origin, `weight` of a destination,
//! `trips` of an OD pair, and `population` next to the `request` of a
//! service area.

use std::collections::BTreeMap;

use netweevil_h3::{CellLayer, cell_center, parse_cell};
use rustc_hash::FxHashMap;
use serde::Deserialize;
use serde_json::Value;

use crate::compare::{Analysis, Indicator, IndicatorValue, Key, Row, Table};
use crate::data::inside;
use crate::{Area, Result, ScenarioError};

/// Travel times for opportunities in a matrix, which has no thresholds of
/// its own.
pub const MATRIX_THRESHOLDS_S: [f64; 2] = [900.0, 1800.0];

/// Names of the indicators of other engines. Their tables set them as
/// [`crate::compare::Table`] totals.
pub mod reserved {
    /// `(name, unit, better)` of a traffic simulation, which computes them;
    /// see [`crate::simulation::INDICATORS`].
    pub const SIMULATION_INDICATORS: &[(&str, &str, &str)] = crate::simulation::INDICATORS;
    /// `(name, unit, better)` of transit analyses beside those of their
    /// rows: the fare by currency (the unit is the currency), and the
    /// vehicles and vehicle kilometres of the routes that the timetable
    /// edits of a plan change.
    pub const TRANSIT_INDICATORS: &[(&str, &str, &str)] = &[
        ("mean_fare", "", "lower"),
        ("vehicles_needed", "", "lower"),
        ("service_km", "km", ""),
        ("vehicle_hours", "h", ""),
    ];
}

/// The weight of an item, as a whole and by population group.
#[derive(Debug, Clone, Default, Deserialize)]
struct Weight {
    #[serde(default, alias = "trips")]
    weight: Option<f64>,
    #[serde(default)]
    groups: BTreeMap<String, f64>,
}

impl Weight {
    fn is_set(&self) -> bool {
        self.weight.is_some() || !self.groups.is_empty()
    }

    /// The sum of the groups stands for a missing weight.
    fn whole(&self) -> f64 {
        self.weight.unwrap_or_else(|| {
            if self.groups.is_empty() {
                1.0
            } else {
                self.groups.values().sum()
            }
        })
    }

    /// `None` is everybody.
    fn of(&self, group: Option<&str>) -> f64 {
        match group {
            None => self.whole(),
            Some(group) => self.groups.get(group).copied().unwrap_or(0.0),
        }
    }
}

/// What the items of one request weigh.
#[derive(Debug, Clone, Default)]
pub struct Weights {
    /// By origin id or pair id.
    items: FxHashMap<String, Weight>,
    destinations: FxHashMap<String, f64>,
    /// Some item or destination states a weight.
    is_set: bool,
    /// People by threshold, within any area of a service area result.
    catchments: BTreeMap<String, Weight>,
}

impl Weights {
    /// Reads the weights from a request, and the people in the polygons of
    /// `response`. `load` reads a stored layer.
    pub fn read(
        analysis: Analysis,
        request: &[u8],
        response: &[u8],
        load: &dyn Fn(&str) -> Result<CellLayer>,
    ) -> Result<Self> {
        let mut weights = Self::default();
        let wanted = [
            &b"\"weight\""[..],
            b"\"groups\"",
            b"\"trips\"",
            b"\"population\"",
        ];
        if !wanted
            .iter()
            .any(|name| memchr::memmem::find(request, name).is_some())
        {
            return Ok(weights);
        }
        let wrong = |error: serde_json::Error| {
            ScenarioError::invalid(format!("the weights of the request: {error}"))
        };
        #[derive(Deserialize)]
        struct Item {
            #[serde(default, alias = "pair_id")]
            id: String,
            #[serde(flatten)]
            weight: Weight,
        }
        #[derive(Deserialize, Default)]
        struct Points {
            points: Vec<Item>,
        }
        #[derive(Deserialize)]
        struct Body<T> {
            request: T,
        }
        #[derive(Deserialize)]
        struct Pairs {
            pairs: Vec<Item>,
        }
        #[derive(Deserialize)]
        struct Sides {
            origins: Points,
            #[serde(default)]
            destinations: Points,
        }
        match analysis {
            Analysis::Od => {
                let body = serde_json::from_slice::<Body<Pairs>>(request).map_err(wrong)?;
                weights.add(body.request.pairs.into_iter().map(|i| (i.id, i.weight)));
            }
            Analysis::Matrix | Analysis::Accessibility => {
                let body = serde_json::from_slice::<Body<Sides>>(request).map_err(wrong)?;
                let Sides {
                    origins,
                    destinations,
                } = body.request;
                weights.add(origins.points.into_iter().map(|i| (i.id, i.weight)));
                for item in destinations.points {
                    weights.is_set |= item.weight.is_set();
                    weights.destinations.insert(item.id, item.weight.whole());
                }
            }
            Analysis::ServiceArea | Analysis::TransitServiceArea => {
                let body = serde_json::from_slice::<Value>(request).map_err(wrong)?;
                weights.catch(&population(&body["population"], load)?, response)?;
            }
            _ => {}
        }
        Ok(weights)
    }

    fn add(&mut self, items: impl Iterator<Item = (String, Weight)>) {
        self.items = items.collect();
        self.is_set |= self.items.values().any(Weight::is_set);
    }

    /// Counts people once for each threshold, however many areas hold them.
    fn catch(&mut self, people: &[([f64; 2], Weight)], response: &[u8]) -> Result<()> {
        if people.is_empty() {
            return Ok(());
        }
        #[derive(Deserialize)]
        struct View {
            result: Areas,
        }
        #[derive(Deserialize)]
        struct Areas {
            #[serde(default)]
            features: Vec<Feature>,
        }
        #[derive(Deserialize)]
        struct Feature {
            #[serde(default)]
            threshold_id: Option<String>,
            threshold_limit: f64,
            #[serde(default)]
            geometry: Option<Value>,
        }
        let view = serde_json::from_slice::<View>(response).map_err(ScenarioError::internal)?;
        let mut areas = BTreeMap::<String, Vec<(Vec<Vec<[f64; 2]>>, [f64; 4])>>::new();
        for feature in view.result.features {
            let Some(area) = feature
                .geometry
                .filter(|geometry| {
                    geometry["type"]
                        .as_str()
                        .is_some_and(|t| t.ends_with("Polygon"))
                })
                .and_then(|geometry| serde_json::from_value::<Area>(geometry).ok())
            else {
                continue;
            };
            let name = feature
                .threshold_id
                .unwrap_or_else(|| feature.threshold_limit.to_string());
            let polygons = area.polygons().into_iter().map(|rings| {
                let empty = [
                    f64::INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ];
                let bounds = rings.iter().flatten().fold(empty, |b, [x, y]| {
                    [b[0].min(*x), b[1].min(*y), b[2].max(*x), b[3].max(*y)]
                });
                (rings, bounds)
            });
            areas.entry(name).or_default().extend(polygons);
        }
        for (name, polygons) in areas {
            let caught = self.catchments.entry(name).or_default();
            caught.weight = Some(0.0);
            for (point, weight) in people {
                let [x, y] = *point;
                let holds = polygons.iter().any(|(rings, [west, south, east, north])| {
                    (*west..=*east).contains(&x)
                        && (*south..=*north).contains(&y)
                        && inside(rings, *point)
                });
                if holds {
                    caught.weight = Some(caught.whole() + weight.whole());
                    for (group, count) in &weight.groups {
                        *caught.groups.entry(group.clone()).or_default() += count;
                    }
                }
            }
        }
        Ok(())
    }

    fn weight(&self, id: &Key) -> Weight {
        match id {
            Key::Text(id) => self.items.get(id).cloned().unwrap_or_default(),
            Key::Number(_) => Weight::default(),
        }
    }

    fn groups(&self) -> Vec<Option<String>> {
        let mut groups = self
            .items
            .values()
            .flat_map(|weight| weight.groups.keys().cloned().map(Some))
            .collect::<Vec<_>>();
        groups.push(None);
        groups.sort();
        groups.dedup();
        groups
    }
}

/// `population` of a service area: points, cells, or a column of a layer.
fn population(
    value: &Value,
    load: &dyn Fn(&str) -> Result<CellLayer>,
) -> Result<Vec<([f64; 2], Weight)>> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Source {
        Layer { layer_id: String, column: String },
        Points { points: Vec<Person> },
        Cells { cells: Vec<Cell> },
    }
    #[derive(Deserialize)]
    struct Person {
        lon: f64,
        lat: f64,
        #[serde(flatten)]
        weight: Weight,
    }
    #[derive(Deserialize)]
    struct Cell {
        cell: String,
        #[serde(flatten)]
        weight: Weight,
    }
    if value.is_null() {
        return Ok(Vec::new());
    }
    let wrong = |error: String| ScenarioError::invalid(format!("'population': {error}"));
    Ok(
        match Source::deserialize(value)
            .map_err(|_| wrong("give {layer_id, column}, {points} or {cells}".into()))?
        {
            Source::Points { points } => points
                .into_iter()
                .map(|person| ([person.lon, person.lat], person.weight))
                .collect(),
            Source::Cells { cells } => cells
                .into_iter()
                .map(|cell| {
                    let index = parse_cell(&cell.cell).map_err(|e| wrong(format!("{e:#}")))?;
                    Ok((cell_center(index), cell.weight))
                })
                .collect::<Result<_>>()?,
            Source::Layer { layer_id, column } => load(&layer_id)?
                .weighted(&column)
                .map_err(|error| wrong(format!("{error:#}")))?
                .into_iter()
                .map(|cell| {
                    let weight = Weight {
                        weight: Some(cell.weight),
                        ..Default::default()
                    };
                    (cell_center(cell.cell), weight)
                })
                .collect(),
        },
    )
}

/// The result of one scenario with the weights of its request.
#[derive(Clone, Copy)]
pub struct Weighted<'a> {
    pub table: &'a Table,
    pub weights: &'a Weights,
}

#[derive(Debug, Clone)]
struct Figure {
    name: String,
    category: Option<String>,
    group: Option<String>,
    unit: &'static str,
    better: &'static str,
    value: f64,
    change: Option<f64>,
}

#[derive(Default, Clone, Copy)]
struct Mean {
    sum: f64,
    weight: f64,
}

impl Mean {
    fn add(&mut self, value: f64, weight: f64) {
        self.sum += value * weight;
        self.weight += weight;
    }

    fn get(self) -> Option<f64> {
        (self.weight > 0.0).then(|| self.sum / self.weight)
    }
}

/// Collects the figures of one category and one group.
struct Collector<'a> {
    figures: &'a mut Vec<Figure>,
    category: Option<&'a str>,
    group: Option<&'a str>,
}

impl Collector<'_> {
    fn add(
        &mut self,
        name: impl Into<String>,
        unit: &'static str,
        better: &'static str,
        value: Option<f64>,
        change: Option<f64>,
    ) {
        if let Some(value) = value {
            self.figures.push(Figure {
                name: name.into(),
                category: self.category.map(str::to_string),
                group: self.group.map(str::to_string),
                unit,
                better,
                value,
                change,
            });
        }
    }
}

fn first(row: &Row) -> Option<f64> {
    row.values
        .first()
        .copied()
        .flatten()
        .filter(|_| row.reached)
}

/// Rows of a table by their key.
fn by_key(table: &Table) -> FxHashMap<&[Key], &Row> {
    table.rows.iter().map(|row| (&row.key[..], row)).collect()
}

/// The weighted figures of a scenario. `change` is set where it counts over
/// the items that both results have; elsewhere it is the difference of the
/// values.
fn figures(
    analysis: Analysis,
    baseline: Weighted<'_>,
    side: Weighted<'_>,
    thresholds: &[f64],
) -> Vec<Figure> {
    let mut figures = Vec::new();
    match analysis {
        Analysis::Accessibility if side.weights.is_set => access(baseline, side, &mut figures),
        Analysis::Matrix if side.weights.is_set => {
            opportunities(baseline, side, thresholds, &mut figures);
        }
        Analysis::Od if side.weights.is_set => trips(baseline, side, &mut figures),
        Analysis::ServiceArea | Analysis::TransitServiceArea => {
            for (threshold, people) in &side.weights.catchments {
                let groups = people.groups.keys().map(|group| Some(group.as_str()));
                for group in std::iter::once(None).chain(groups) {
                    Collector {
                        figures: &mut figures,
                        category: Some(threshold),
                        group,
                    }
                    .add(
                        "people_in_catchment",
                        "",
                        "higher",
                        Some(people.of(group)),
                        None,
                    );
                }
            }
        }
        Analysis::Vrp => {
            let distance = side
                .table
                .totals
                .iter()
                .find(|t| t.name == "total_distance_m");
            Collector {
                figures: &mut figures,
                category: None,
                group: None,
            }
            .add(
                "vehicle_km",
                "km",
                "lower",
                distance.map(|t| t.value / 1000.0),
                None,
            );
        }
        _ => {}
    }
    figures
}

/// People who reach a category of places.
fn access(baseline: Weighted<'_>, side: Weighted<'_>, figures: &mut Vec<Figure>) {
    let old = by_key(baseline.table);
    let mut categories = side
        .table
        .rows
        .iter()
        .map(|row| &row.key[1])
        .collect::<Vec<_>>();
    categories.sort();
    categories.dedup();
    let groups = side.weights.groups();
    for category in categories {
        let Key::Text(name) = category else { continue };
        let mut means = Vec::new();
        for group in &groups {
            let group = group.as_deref();
            let mut out = Collector {
                figures,
                category: Some(name),
                group,
            };
            let rows = side
                .table
                .rows
                .iter()
                .filter(|row| row.key[1] == *category)
                .map(|row| (row, side.weights.weight(&row.key[0]).of(group)))
                .collect::<Vec<_>>();
            for (index, count) in side.table.counts.iter().enumerate() {
                let Some(limit) = count
                    .strip_prefix("destinations_within_")
                    .and_then(|rest| rest.strip_suffix("_s"))
                else {
                    continue;
                };
                let seconds = limit.parse::<f64>().unwrap_or(f64::INFINITY);
                let near = rows
                    .iter()
                    .filter(|(row, _)| first(row).is_some_and(|t| t <= seconds));
                let people = near.map(|(_, weight)| weight).sum();
                out.add(
                    format!("people_within_{limit}_s"),
                    "",
                    "higher",
                    Some(people),
                    None,
                );
                let mut mean = Mean::default();
                for (row, weight) in &rows {
                    let places = row.values.get(index + side.table.measures.len());
                    mean.add(places.copied().flatten().unwrap_or(0.0), *weight);
                }
                out.add(
                    format!("places_within_{limit}_s"),
                    "",
                    "higher",
                    mean.get(),
                    None,
                );
            }
            let (value, change) = common_mean(&rows, &old);
            out.add("people_mean_travel_time_s", "s", "lower", value, change);
            if group.is_some() {
                means.extend(value);
            }
            gained_and_lost("people", &rows, &old, &mut out);
        }
        gap("equity_gap_s", "s", &means, Some(name), figures);
    }
}

/// The weighted mean of the first value, and its change over the rows that
/// the baseline has too.
fn common_mean(rows: &[(&Row, f64)], old: &FxHashMap<&[Key], &Row>) -> (Option<f64>, Option<f64>) {
    let (mut all, mut before, mut after) = (Mean::default(), Mean::default(), Mean::default());
    for (row, weight) in rows {
        let Some(value) = first(row) else { continue };
        all.add(value, *weight);
        if let Some(known) = old.get(&row.key[..]).and_then(|row| first(row)) {
            before.add(known, *weight);
            after.add(value, *weight);
        }
    }
    let change = after
        .get()
        .zip(before.get())
        .map(|(after, before)| after - before);
    (all.get(), change)
}

fn gained_and_lost(
    what: &str,
    rows: &[(&Row, f64)],
    old: &FxHashMap<&[Key], &Row>,
    out: &mut Collector<'_>,
) {
    let (mut gained, mut lost) = (0.0, 0.0);
    for (row, weight) in rows {
        let Some(before) = old.get(&row.key[..]) else {
            continue;
        };
        match (before.reached, row.reached) {
            (false, true) => gained += weight,
            (true, false) => lost += weight,
            _ => {}
        }
    }
    out.add(format!("{what}_gained"), "", "higher", Some(gained), None);
    out.add(format!("{what}_lost"), "", "lower", Some(lost), None);
}

/// The distance between the best and the worst group.
fn gap(
    name: impl Into<String>,
    unit: &'static str,
    means: &[f64],
    category: Option<&str>,
    figures: &mut Vec<Figure>,
) {
    if means.len() < 2 {
        return;
    }
    let highest = means.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    let lowest = means.iter().copied().fold(f64::INFINITY, f64::min);
    Collector {
        figures,
        category,
        group: None,
    }
    .add(name, unit, "lower", Some(highest - lowest), None);
}

/// Weights of destinations, such as jobs, that people reach in a matrix.
fn opportunities(
    baseline: Weighted<'_>,
    side: Weighted<'_>,
    thresholds: &[f64],
    figures: &mut Vec<Figure>,
) {
    let old = by_key(baseline.table);
    let mut reached = BTreeMap::<&Key, Vec<f64>>::new();
    for row in &side.table.rows {
        let sums = reached
            .entry(&row.key[0])
            .or_insert_with(|| vec![0.0; thresholds.len()]);
        let Some(seconds) = first(row) else { continue };
        let weight = match &row.key[1] {
            Key::Text(id) => side.weights.destinations.get(id).copied().unwrap_or(1.0),
            Key::Number(_) => 1.0,
        };
        for (sum, limit) in sums.iter_mut().zip(thresholds) {
            *sum += if seconds <= *limit { weight } else { 0.0 };
        }
    }
    let mut means = vec![Vec::new(); thresholds.len()];
    for group in side.weights.groups() {
        let group = group.as_deref();
        let mut out = Collector {
            figures,
            category: None,
            group,
        };
        let weight = |origin: &Key| side.weights.weight(origin).of(group);
        for (index, limit) in thresholds.iter().enumerate() {
            let mut mean = Mean::default();
            for (origin, sums) in &reached {
                mean.add(sums[index], weight(origin));
            }
            let name = format!("opportunities_within_{limit}_s");
            out.add(name, "", "higher", mean.get(), None);
            if group.is_some() {
                means[index].extend(mean.get());
            }
        }
        let rows = side.table.rows.iter();
        let rows = rows
            .map(|row| (row, weight(&row.key[0])))
            .collect::<Vec<_>>();
        let (value, change) = common_mean(&rows, &old);
        out.add("people_mean_travel_time_s", "s", "lower", value, change);
    }
    for (limit, means) in thresholds.iter().zip(&means) {
        gap(format!("equity_gap_{limit}_s"), "", means, None, figures);
    }
}

/// Trips of an OD table.
fn trips(baseline: Weighted<'_>, side: Weighted<'_>, figures: &mut Vec<Figure>) {
    let old = by_key(baseline.table);
    let mut means = Vec::new();
    for group in side.weights.groups() {
        let group = group.as_deref();
        let mut out = Collector {
            figures,
            category: None,
            group,
        };
        let rows = side.table.rows.iter();
        let rows = rows
            .map(|row| (row, side.weights.weight(&row.key[0]).of(group)))
            .collect::<Vec<_>>();
        // Time, distance and cost, in this order.
        let sum = |column: usize, scale: f64| {
            rows.iter()
                .filter(|(row, _)| row.reached)
                .filter_map(|(row, trips)| Some(row.values.get(column).copied()?? * trips / scale))
                .sum::<f64>()
        };
        let served = rows.iter().filter(|(row, _)| row.reached);
        let served = served.map(|(_, trips)| trips).sum();
        out.add("trips_served", "", "higher", Some(served), None);
        out.add("vehicle_km", "km", "lower", Some(sum(1, 1000.0)), None);
        out.add("vehicle_hours", "h", "lower", Some(sum(0, 3600.0)), None);
        let (mut delay, mut saved) = (0.0, 0.0);
        for (row, trips) in &rows {
            let before = old.get(&row.key[..]).and_then(|row| first(row));
            if let Some((before, after)) = before.zip(first(row)) {
                let hours = (after - before) * trips / 3600.0;
                delay += hours.max(0.0);
                saved += (-hours).max(0.0);
            }
        }
        out.add("delay_h", "h", "lower", Some(delay), None);
        out.add("time_saved_h", "h", "higher", Some(saved), None);
        let (value, change) = common_mean(&rows, &old);
        out.add("trip_mean_travel_time_s", "s", "lower", value, change);
        if group.is_some() {
            means.extend(value);
        }
        gained_and_lost("trips", &rows, &old, &mut out);
    }
    gap("equity_gap_s", "s", &means, None, figures);
}

/// The weighted indicators of a plan; none when its requests have no
/// weights.
pub fn weighted_indicators(
    analysis: Analysis,
    baseline: Weighted<'_>,
    scenarios: &[(&str, Option<Weighted<'_>>)],
    thresholds: &[f64],
) -> Vec<Indicator> {
    let before = figures(analysis, baseline, baseline, thresholds);
    let after = scenarios
        .iter()
        .map(|(_, side)| side.map(|side| figures(analysis, baseline, side, thresholds)))
        .collect::<Vec<_>>();
    let same = |a: &Figure, b: &Figure| {
        (&a.name, &a.category, &a.group) == (&b.name, &b.category, &b.group)
    };
    let mut known = before.iter().collect::<Vec<_>>();
    for figure in after.iter().flatten().flatten() {
        // A group or a category that only a scenario has.
        if !known.iter().any(|other| same(other, figure)) {
            known.push(figure);
        }
    }
    known
        .into_iter()
        .map(|figure| {
            let old = before.iter().find(|other| same(other, figure));
            let old = old.map(|old| old.value);
            let values = scenarios.iter().zip(&after).map(|((id, _), figures)| {
                let found = figures
                    .as_ref()
                    .and_then(|figures| figures.iter().find(|other| same(other, figure)));
                let value = found.map(|found| found.value);
                let change = found
                    .and_then(|found| found.change)
                    .or_else(|| Some(value? - old?));
                IndicatorValue {
                    scenario: id.to_string(),
                    value,
                    change,
                    change_percent: change.zip(value).and_then(|(change, value)| {
                        let reference = value - change;
                        (reference != 0.0).then(|| change / reference.abs() * 100.0)
                    }),
                }
            });
            Indicator {
                name: figure.name.clone(),
                category: figure.category.clone(),
                group: figure.group.clone(),
                unit: figure.unit.into(),
                better: figure.better.into(),
                baseline: old,
                values: values.collect(),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn side(analysis: Analysis, request: &Value, response: &Value) -> (Table, Weights) {
        let (request, response) = (request.to_string(), response.to_string());
        let weights = Weights::read(
            analysis,
            request.as_bytes(),
            response.as_bytes(),
            &|_| unreachable!(),
        );
        let table = analysis.table(response.as_bytes()).unwrap().unwrap();
        (table, weights.unwrap())
    }

    fn indicator<'a>(list: &'a [Indicator], name: &str, group: Option<&str>) -> &'a IndicatorValue {
        let found = list
            .iter()
            .find(|found| found.name == name && found.group.as_deref() == group);
        &found
            .unwrap_or_else(|| panic!("no {name} {group:?}"))
            .values[0]
    }

    fn compare(
        analysis: Analysis,
        before: &(Table, Weights),
        after: &(Table, Weights),
    ) -> Vec<Indicator> {
        let side = |(table, weights)| Weighted { table, weights };
        weighted_indicators(
            analysis,
            side((&before.0, &before.1)),
            &[("s", Some(side((&after.0, &after.1))))],
            &[600.0],
        )
    }

    #[test]
    fn trips_give_kilometres_and_delay() {
        let request = json!({"request": {"pairs": [
            {"pair_id": "a", "trips": 100}, {"pair_id": "b", "trips": 10}
        ]}});
        let answer = |a: f64, b: Option<f64>| {
            json!({"result": {"pairs": [
                {"pair_id": "a", "status": "succeeded", "total_travel_time_s": a, "total_distance_m": 2000},
                {"pair_id": "b", "status": if b.is_some() {"succeeded"} else {"failed"},
                 "total_travel_time_s": b, "total_distance_m": 1000}
            ]}})
        };
        let before = side(Analysis::Od, &request, &answer(360.0, Some(60.0)));
        let after = side(Analysis::Od, &request, &answer(396.0, None));
        let found = compare(Analysis::Od, &before, &after);
        assert_eq!(indicator(&found, "vehicle_km", None).value, Some(200.0));
        assert_eq!(indicator(&found, "vehicle_km", None).change, Some(-10.0));
        assert_eq!(indicator(&found, "delay_h", None).value, Some(1.0));
        assert_eq!(indicator(&found, "trips_lost", None).value, Some(10.0));
        assert_eq!(
            indicator(&found, "trip_mean_travel_time_s", None).change,
            Some(36.0)
        );
    }

    #[test]
    fn jobs_and_groups_count_people() {
        let request = json!({"request": {
            "origins": {"points": [
                {"id": "o", "groups": {"low": 3, "high": 1}},
                {"id": "p", "groups": {"low": 1, "high": 3}}
            ]},
            "destinations": {"points": [{"id": "d", "weight": 500}]}
        }});
        let answer = |o: f64, p: f64| {
            json!({"result": {"cells": [
                {"origin_id": "o", "destination_id": "d", "status": "succeeded", "total_travel_time_s": o},
                {"origin_id": "p", "destination_id": "d", "status": "succeeded", "total_travel_time_s": p}
            ]}})
        };
        let before = side(Analysis::Matrix, &request, &answer(500.0, 500.0));
        let after = side(Analysis::Matrix, &request, &answer(700.0, 500.0));
        let found = compare(Analysis::Matrix, &before, &after);
        let jobs = "opportunities_within_600_s";
        assert_eq!(indicator(&found, jobs, None).value, Some(250.0));
        assert_eq!(indicator(&found, jobs, Some("low")).value, Some(125.0));
        assert_eq!(
            indicator(&found, "equity_gap_600_s", None).change,
            Some(250.0)
        );
    }

    #[test]
    fn a_catchment_counts_each_person_once() {
        let request = json!({"request": {}, "population": {"points": [
            {"lon": 0.5, "lat": 0.5, "weight": 10}, {"lon": 1.5, "lat": 0.5, "weight": 5}
        ]}});
        let square = |width: f64| {
            json!({"threshold_id": "t", "threshold_limit": 300.0, "geometry": {"type": "Polygon",
                "coordinates": [[[0.0, 0.0], [width, 0.0], [width, 1.0], [0.0, 1.0], [0.0, 0.0]]]}})
        };
        let answer = |width: f64| json!({"result": {"summaries": [], "features": [square(1.0), square(width)]}});
        let before = side(Analysis::ServiceArea, &request, &answer(1.0));
        let after = side(Analysis::ServiceArea, &request, &answer(2.0));
        let found = compare(Analysis::ServiceArea, &before, &after);
        let people = indicator(&found, "people_in_catchment", None);
        assert_eq!((people.value, people.change), (Some(15.0), Some(5.0)));
    }
}
