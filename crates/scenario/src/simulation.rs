//! The `simulation` change, and the comparison of simulation results.
//!
//! The crate does not know the simulation engines. A change is a patch of the
//! simulation document ([`apply`]), and the comparison reads the body of
//! `POST /v1/simulation/run`: agents by fleet and number, edges by id, and
//! the spread over the seeds.

use std::collections::BTreeMap;

use rustc_hash::FxHashMap;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::compare::{
    Difference, Key, Measure, Row, Table, Total, difference, indicators, mean as mean_of,
    total as total_of,
};
use crate::street::Conflict;
use crate::{Result, ScenarioError, StreetChange};

/// Members of the simulation document that a scenario changes. Objects are
/// merged member by member and `null` removes a member. `fleets` and `zones`
/// are objects by id, or a list that takes the place of the old one.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Map<String, Value>", into = "Map<String, Value>")]
pub struct SimulationChange {
    pub members: Map<String, Value>,
}

const SETTINGS: [&str; 4] = ["time", "traffic", "output", "assignment"];
/// Lists of the document and the member that names their items.
const LISTS: [(&str, &str); 2] = [("fleets", "fleet_id"), ("zones", "zone_id")];
/// Factor on the sampled demand of every fleet.
const DEMAND_FACTOR: &str = "demand_factor";

impl TryFrom<Map<String, Value>> for SimulationChange {
    type Error = String;

    fn try_from(members: Map<String, Value>) -> std::result::Result<Self, String> {
        if members.is_empty() {
            return Err("a 'simulation' change names no member".into());
        }
        for (name, value) in &members {
            let known = if LISTS.iter().any(|(list, _)| list == name) {
                value.is_object() || value.is_array()
            } else if name == DEMAND_FACTOR {
                value.as_f64().is_some_and(|factor| factor >= 0.0)
            } else if SETTINGS.contains(&name.as_str()) {
                value.is_object() || (name == "assignment" && value.is_null())
            } else {
                return Err(format!(
                    "a 'simulation' change has no member '{name}'; known are time, traffic, output, assignment, fleets, zones, demand_factor"
                ));
            };
            if !known {
                return Err(format!(
                    "'{name}' of a 'simulation' change has a wrong value"
                ));
            }
        }
        Ok(Self { members })
    }
}

impl From<SimulationChange> for Map<String, Value> {
    fn from(change: SimulationChange) -> Self {
        change.members
    }
}

/// Applies the `simulation` changes of a scenario to the document of the
/// baseline, in order. Returns the members that two changes set to different
/// values.
pub fn apply(document: &mut Value, changes: &[StreetChange]) -> Result<Vec<Conflict>> {
    let mut writes = BTreeMap::<String, (&str, Value)>::new();
    let mut conflicts = Vec::new();
    for change in changes {
        let crate::ChangeKind::Simulation(content) = &change.kind else {
            continue;
        };
        apply_one(document, &content.members)
            .map_err(|error| error.within(format!("change '{}'", change.origin)))?;
        let mut leaves = Vec::new();
        for (name, value) in &content.members {
            collect_leaves(name, value, &mut leaves);
        }
        for (path, value) in leaves {
            let new = (change.origin.as_str(), value.clone());
            if let Some((loser, old)) = writes.insert(path.clone(), new)
                && old != *value
            {
                conflicts.push(Conflict {
                    property: format!("simulation.{path}"),
                    edges: 0,
                    winner: change.origin.clone(),
                    loser: loser.to_string(),
                });
            }
        }
    }
    Ok(conflicts)
}

fn collect_leaves<'a>(path: &str, value: &'a Value, leaves: &mut Vec<(String, &'a Value)>) {
    // Factors multiply, so two of them are no conflict.
    if path == DEMAND_FACTOR {
        return;
    }
    match value {
        Value::Object(members) => {
            for (name, value) in members {
                collect_leaves(&format!("{path}.{name}"), value, leaves);
            }
        }
        value => leaves.push((path.to_string(), value)),
    }
}

fn apply_one(document: &mut Value, members: &Map<String, Value>) -> Result<()> {
    let target = document
        .as_object_mut()
        .ok_or_else(|| ScenarioError::invalid("'simulation' is not a simulation document"))?;
    for (name, patch) in members {
        if let Some((_, id_name)) = LISTS.iter().find(|(list, _)| list == name) {
            let list = target.entry(name.clone()).or_insert_with(|| json!([]));
            patch_list(list, patch, name, id_name)?;
        } else if SETTINGS.contains(&name.as_str()) {
            merge(target.entry(name.clone()).or_insert(Value::Null), patch);
            if patch.is_null() {
                target.remove(name);
            }
        }
    }
    if let Some(factor) = members.get(DEMAND_FACTOR).and_then(Value::as_f64) {
        let fleets = target.get_mut("fleets").and_then(Value::as_array_mut);
        for fleet in fleets.into_iter().flatten() {
            scale_demand(fleet, factor);
        }
    }
    Ok(())
}

/// The sampled demand of a fleet: `agent_count` and the OD matrix. Listed
/// trips stay as they are, as with `simulate calibrate`.
fn scale_demand(fleet: &mut Value, factor: f64) {
    if fleet
        .get("ride_hailing")
        .is_some_and(|ride| !ride.is_null())
    {
        return;
    }
    if let Some(count) = fleet.get("agent_count").and_then(Value::as_f64) {
        fleet["agent_count"] = ((count * factor).round() as u64).into();
    }
    if let Some(Value::Object(matrix)) = fleet.pointer_mut("/demand/od_matrix") {
        let scale = matrix.get("scale").and_then(Value::as_f64).unwrap_or(1.0);
        matrix.insert("scale".into(), (scale * factor).into());
    }
}

/// RFC 7396.
fn merge(target: &mut Value, patch: &Value) {
    let Value::Object(patch) = patch else {
        *target = patch.clone();
        return;
    };
    if !target.is_object() {
        *target = Value::Object(Map::new());
    }
    let target = target.as_object_mut().expect("an object was set above");
    for (name, value) in patch {
        if value.is_null() {
            target.remove(name);
        } else {
            merge(target.entry(name.clone()).or_insert(Value::Null), value);
        }
    }
}

fn patch_list(list: &mut Value, patch: &Value, name: &str, id_name: &str) -> Result<()> {
    let Value::Object(patch) = patch else {
        *list = patch.clone();
        return Ok(());
    };
    let items = list
        .as_array_mut()
        .ok_or_else(|| ScenarioError::invalid(format!("'{name}' is not a list")))?;
    for (id, value) in patch {
        let place = items
            .iter()
            .position(|item| item[id_name].as_str() == Some(id));
        match (place, value) {
            (Some(place), Value::Null) => {
                items.remove(place);
            }
            (None, Value::Null) => {
                return Err(ScenarioError::invalid(format!(
                    "'{name}' has no '{id}' to remove"
                )));
            }
            (Some(place), value) => merge(&mut items[place], value),
            (None, value) => {
                let mut item = Value::Null;
                merge(&mut item, value);
                item[id_name] = id.as_str().into();
                items.push(item);
            }
        }
    }
    Ok(())
}

/// The change that makes `other` of `base`, or `None` for equal documents.
/// The header with the id and the seed does not count.
pub fn change_between(base: &Value, other: &Value) -> Option<SimulationChange> {
    let mut members = Map::new();
    for name in SETTINGS {
        let patch = patch_between(&base[name], &other[name]);
        members.extend(patch.map(|patch| (name.to_string(), patch)));
    }
    for (name, id_name) in LISTS {
        let items = |document: &Value| {
            let list = document[name].as_array().into_iter().flatten();
            list.map(|item| {
                let id = item[id_name].as_str().unwrap_or_default().to_string();
                (id, item.clone())
            })
            .collect::<BTreeMap<_, _>>()
        };
        let (before, after) = (items(base), items(other));
        let mut patch = Map::new();
        for (id, _) in before.iter().filter(|(id, _)| !after.contains_key(*id)) {
            patch.insert(id.clone(), Value::Null);
        }
        for (id, item) in &after {
            let old = before.get(id).unwrap_or(&Value::Null);
            patch.extend(patch_between(old, item).map(|patch| (id.clone(), patch)));
        }
        if !patch.is_empty() {
            members.insert(name.to_string(), patch.into());
        }
    }
    (!members.is_empty()).then_some(SimulationChange { members })
}

fn patch_between(before: &Value, after: &Value) -> Option<Value> {
    if before == after {
        return None;
    }
    let (Value::Object(old), Value::Object(new)) = (before, after) else {
        return Some(after.clone());
    };
    let mut patch = Map::new();
    for name in old.keys().filter(|name| !new.contains_key(*name)) {
        patch.insert(name.clone(), Value::Null);
    }
    for (name, value) in new {
        let found = patch_between(old.get(name).unwrap_or(&Value::Null), value);
        patch.extend(found.map(|found| (name.clone(), found)));
    }
    Some(patch.into())
}

// The parts of a result that the comparison reads.

#[derive(Deserialize)]
pub struct SimulationView {
    runs: Vec<RunView>,
}

#[derive(Deserialize)]
struct RunView {
    seed: u64,
    figures: Map<String, Value>,
    fleets: Vec<FleetView>,
    agents: AgentsView,
    edges: EdgesView,
}

#[derive(Deserialize)]
struct FleetView {
    fleet_id: String,
}

#[derive(Deserialize)]
struct AgentsView {
    agent_id: Vec<u32>,
    fleet: Vec<u16>,
    travel_time_s: Vec<Option<f64>>,
    delay_s: Vec<Option<f64>>,
    distance_m: Vec<f64>,
}

#[derive(Deserialize)]
struct EdgesView {
    edge_id: Vec<u32>,
    traversals: Vec<f64>,
    mean_time_s: Vec<f64>,
}

const AGENTS: &[Measure] = &[
    mean_of("travel_time_s", "s", "mean_travel_time_s"),
    mean_of("delay_s", "s", "mean_delay_s"),
    mean_of("distance_m", "m", "mean_distance_m"),
];

const EDGES: &[Measure] = &[
    total_of("traversals", "vehicles", "", ""),
    mean_of("mean_time_s", "s", ""),
];

/// The indicators of a simulation in a plan: name, unit and better
/// direction. The first three are means over the agents that arrived, the
/// others totals of a run. With several seeds a value is the mean over the
/// seeds, and `spread` of the plan result has the spread and the paired test
/// of each one.
pub const INDICATORS: &[(&str, &str, &str)] = &[
    ("mean_travel_time_s", "s", "lower"),
    ("mean_delay_s", "s", "lower"),
    ("mean_distance_m", "m", ""),
    FIGURES[0],
    FIGURES[1],
    FIGURES[2],
    LINK_SPEED,
    FIGURES[3],
    FIGURES[4],
    FIGURES[5],
    FIGURES[6],
    FIGURES[7],
    FIGURES[8],
];

/// Vehicle kilometres over vehicle hours: the mean speed on the links,
/// weighted by the distance that vehicles drove there.
const LINK_SPEED: (&str, &str, &str) = ("mean_link_speed_kph", "km/h", "higher");

/// Figures of a run that become indicators: name, unit and better direction.
const FIGURES: [(&str, &str, &str); 9] = [
    ("vehicle_km", "km", "lower"),
    ("vehicle_hours", "h", "lower"),
    ("delay_hours", "h", "lower"),
    ("co2_kg", "kg", "lower"),
    ("fuel_l", "l", "lower"),
    ("agents_unfinished", "agents", "lower"),
    ("agents_never_departed", "agents", "lower"),
    ("dispatch_failed", "agents", "lower"),
    ("total_reroutes", "reroutes", ""),
];

impl SimulationView {
    pub fn read(body: &[u8]) -> Result<Self> {
        serde_json::from_slice(body)
            .map_err(|error| ScenarioError::internal(format!("reading a simulation: {error}")))
    }

    pub fn seeds(&self) -> usize {
        self.runs.len()
    }

    /// Agents of every seed, with the means over the seeds as totals.
    pub fn agents(&self) -> Table {
        Self::table(&self.runs.iter().collect::<Vec<_>>())
    }

    fn table(runs: &[&RunView]) -> Table {
        let rows = runs.iter().flat_map(|run| {
            let agents = &run.agents;
            agents.agent_id.iter().enumerate().map(|(index, id)| {
                let fleet = &run.fleets[usize::from(agents.fleet[index])];
                let travel_s = agents.travel_time_s[index];
                Row {
                    key: vec![
                        Key::Number(run.seed as i64),
                        fleet.fleet_id.clone().into(),
                        (*id).into(),
                    ],
                    reached: travel_s.is_some(),
                    values: vec![
                        travel_s,
                        agents.delay_s[index],
                        travel_s.map(|_| agents.distance_m[index]),
                    ],
                }
            })
        });
        let figure = |run: &RunView, name: &str| run.figures.get(name)?.as_f64();
        let mut totals = FIGURES
            .iter()
            .filter_map(|&(name, unit, better)| {
                let values = runs.iter().map(|run| figure(run, name));
                let values = values.collect::<Option<Vec<_>>>()?;
                Some(Total {
                    name,
                    unit,
                    better,
                    value: mean(&values),
                })
            })
            .collect::<Vec<_>>();
        let speeds = runs.iter().map(|run| {
            let hours = figure(run, "vehicle_hours").filter(|hours| *hours > 0.0)?;
            Some(figure(run, "vehicle_km")? / hours)
        });
        if let Some(speeds) = speeds.collect::<Option<Vec<_>>>() {
            let (name, unit, better) = LINK_SPEED;
            // After the distance and the time that give it.
            let place = totals.len().min(3);
            totals.insert(
                place,
                Total {
                    name,
                    unit,
                    better,
                    value: mean(&speeds),
                },
            );
        }
        Table {
            key: &["seed", "fleet_id", "agent_id"],
            measures: AGENTS,
            counts: Vec::new(),
            fares: Vec::new(),
            rows: rows.collect(),
            totals,
        }
    }

    /// Per edge and seed: vehicles, and the time that they needed.
    fn edges(&self) -> FxHashMap<u32, Vec<(f64, f64)>> {
        let mut edges = FxHashMap::<u32, Vec<(f64, f64)>>::default();
        for (index, run) in self.runs.iter().enumerate() {
            for (row, edge) in run.edges.edge_id.iter().enumerate() {
                let values = edges
                    .entry(*edge)
                    .or_insert_with(|| vec![(0.0, 0.0); self.runs.len()]);
                let count = run.edges.traversals[row];
                values[index] = (count, count * run.edges.mean_time_s[row]);
            }
        }
        edges
    }
}

fn edge_table(edges: &FxHashMap<u32, Vec<(f64, f64)>>) -> Table {
    let mut ids = edges.keys().copied().collect::<Vec<_>>();
    ids.sort_unstable();
    let rows = ids.into_iter().map(|edge| {
        let runs = &edges[&edge];
        let count = runs.iter().map(|run| run.0).sum::<f64>();
        let seconds = runs.iter().map(|run| run.1).sum::<f64>();
        Row {
            key: vec![edge.into()],
            reached: count > 0.0,
            values: vec![
                Some(count / runs.len() as f64),
                (count > 0.0).then(|| seconds / count),
            ],
        }
    });
    Table {
        key: &["edge_id"],
        measures: EDGES,
        rows: rows.collect(),
        ..Default::default()
    }
}

/// Edges with another number of vehicles or another travel time. Over
/// several seeds the values are means, and a listed change has the standard
/// deviation and the p value of its vehicles.
pub fn edge_difference(
    baseline: &SimulationView,
    scenario: &SimulationView,
    max_items: usize,
) -> Difference {
    let (before, after) = (baseline.edges(), scenario.edges());
    let mut result = difference(&edge_table(&before), &edge_table(&after), max_items);
    let seeds = baseline.runs.len();
    if seeds < 2 || scenario.runs.len() != seeds {
        return result;
    }
    for item in &mut result.items {
        let Some(edge) = item.key["edge_id"].as_u64() else {
            continue;
        };
        let count = |edges: &FxHashMap<u32, Vec<(f64, f64)>>, index: usize| {
            edges.get(&(edge as u32)).map_or(0.0, |runs| runs[index].0)
        };
        let changes = (0..seeds).map(|index| count(&after, index) - count(&before, index));
        let test = PairedTest::of(&changes.collect::<Vec<_>>());
        let entries = [
            ("traversals_sd", test.sd),
            ("traversals_p_value", test.p_value),
        ];
        item.change.insert("traversals".into(), test.mean.into());
        item.change
            .extend(entries.map(|(name, value)| (name.to_string(), value.into())));
    }
    result
}

/// An indicator over the seeds of a plan.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Spread {
    pub name: String,
    pub unit: String,
    pub better: String,
    pub seeds: usize,
    pub baseline: Moments,
    pub values: Vec<ScenarioSpread>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Moments {
    pub mean: f64,
    /// Standard deviation between the seeds.
    pub sd: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ScenarioSpread {
    pub scenario: String,
    #[serde(flatten)]
    pub value: Moments,
    /// Change against the run of the baseline with the same seed.
    pub change: PairedTest,
}

/// A paired t test: the same seed with and without the change.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PairedTest {
    pub mean: f64,
    pub sd: f64,
    /// Limits of the mean change with 95 % confidence.
    pub low_95: f64,
    pub high_95: f64,
    /// Chance of a mean change this large without an effect.
    pub p_value: f64,
    /// `p_value` below 0.05.
    pub significant: bool,
}

/// The spread of the indicators over the seeds. Empty with one seed, and
/// without the scenarios that have no result.
pub fn spread(
    baseline: &SimulationView,
    scenarios: &[(&str, Option<&SimulationView>)],
) -> Vec<Spread> {
    let seeds = baseline.runs.len();
    let scenarios = scenarios
        .iter()
        .filter_map(|(id, view)| Some((*id, (*view)?)))
        .filter(|(_, view)| view.runs.len() == seeds)
        .collect::<Vec<_>>();
    if seeds < 2 {
        return Vec::new();
    }
    let by_seed = (0..seeds)
        .map(|index| {
            let table = |view: &SimulationView| SimulationView::table(&[&view.runs[index]]);
            let tables = scenarios
                .iter()
                .map(|(id, view)| (*id, table(view)))
                .collect::<Vec<_>>();
            let tables = tables
                .iter()
                .map(|(id, table)| (*id, Some(table)))
                .collect::<Vec<_>>();
            indicators(&table(baseline), &tables)
        })
        .collect::<Vec<_>>();
    let mut result = Vec::new();
    for first in &by_seed[0] {
        let of_seed = by_seed
            .iter()
            .map(|list| list.iter().find(|found| found.name == first.name))
            .collect::<Option<Vec<_>>>();
        let Some(of_seed) = of_seed else { continue };
        let before = of_seed.iter().map(|found| found.baseline);
        let Some(before) = before.collect::<Option<Vec<_>>>() else {
            continue;
        };
        let values = scenarios.iter().enumerate().filter_map(|(index, (id, _))| {
            let values = of_seed.iter().map(|found| &found.values[index]);
            let after = values
                .clone()
                .map(|value| value.value)
                .collect::<Option<Vec<_>>>()?;
            let changes = values.map(|value| value.change);
            Some(ScenarioSpread {
                scenario: id.to_string(),
                value: Moments::of(&after),
                change: PairedTest::of(&changes.collect::<Option<Vec<_>>>()?),
            })
        });
        result.push(Spread {
            name: first.name.clone(),
            unit: first.unit.clone(),
            better: first.better.clone(),
            seeds,
            baseline: Moments::of(&before),
            values: values.collect(),
        });
    }
    result
}

fn mean(values: &[f64]) -> f64 {
    values.iter().sum::<f64>() / values.len().max(1) as f64
}

impl Moments {
    fn of(values: &[f64]) -> Self {
        let mean = mean(values);
        let squares = values.iter().map(|value| (value - mean) * (value - mean));
        let freedom = (values.len() as f64 - 1.0).max(1.0);
        Self {
            mean,
            sd: (squares.sum::<f64>() / freedom).sqrt(),
        }
    }
}

impl PairedTest {
    fn of(changes: &[f64]) -> Self {
        let Moments { mean, sd } = Moments::of(changes);
        let freedom = changes.len() as f64 - 1.0;
        let error = sd / (changes.len() as f64).sqrt();
        // Equal changes in all seeds leave nothing to test.
        let p_value = if mean == 0.0 {
            1.0
        } else if error == 0.0 {
            0.0
        } else {
            two_sided_p(mean / error, freedom)
        };
        let margin = if error == 0.0 {
            0.0
        } else {
            critical_t(freedom) * error
        };
        Self {
            mean,
            sd,
            low_95: mean - margin,
            high_95: mean + margin,
            p_value,
            significant: p_value < 0.05,
        }
    }
}

/// Chance that Student's t is at least as far from 0 as `t`.
fn two_sided_p(t: f64, freedom: f64) -> f64 {
    let x = freedom / (freedom + t * t);
    incomplete_beta(freedom / 2.0, 0.5, x).clamp(0.0, 1.0)
}

/// The value that t passes with a chance of 5 %.
fn critical_t(freedom: f64) -> f64 {
    let (mut low, mut high) = (0.0, 1000.0);
    for _ in 0..60 {
        let middle = (low + high) / 2.0;
        if two_sided_p(middle, freedom) > 0.05 {
            low = middle;
        } else {
            high = middle;
        }
    }
    high
}

/// The regularized incomplete beta function, by its continued fraction. The
/// functions of `libm` give the same digits on every platform.
fn incomplete_beta(a: f64, b: f64, x: f64) -> f64 {
    if x <= 0.0 || x >= 1.0 {
        return if x <= 0.0 { 0.0 } else { 1.0 };
    }
    let front = libm::exp(
        libm::lgamma(a + b) - libm::lgamma(a) - libm::lgamma(b)
            + a * libm::log(x)
            + b * libm::log(1.0 - x),
    );
    if x > (a + 1.0) / (a + b + 2.0) {
        return 1.0 - front * beta_fraction(b, a, 1.0 - x) / b;
    }
    front * beta_fraction(a, b, x) / a
}

fn beta_fraction(a: f64, b: f64, x: f64) -> f64 {
    let not_zero = |value: f64| if value.abs() < 1e-300 { 1e-300 } else { value };
    let mut c = 1.0;
    let mut d = 1.0 / not_zero(1.0 - (a + b) * x / (a + 1.0));
    let mut result = d;
    for step in 1..300 {
        let m = f64::from(step);
        let even = m * (b - m) * x / ((a + 2.0 * m - 1.0) * (a + 2.0 * m));
        let odd = -(a + m) * (a + b + m) * x / ((a + 2.0 * m) * (a + 2.0 * m + 1.0));
        let mut factor = 1.0;
        for term in [even, odd] {
            d = 1.0 / not_zero(1.0 + term * d);
            c = not_zero(1.0 + term / c);
            factor = c * d;
            result *= factor;
        }
        if (factor - 1.0).abs() < 1e-14 {
            break;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document() -> Value {
        json!({
            "scenario": {"id": "s", "seed": 1},
            "time": {"duration_s": 600, "engine": "queue"},
            "fleets": [
                {"fleet_id": "cars", "profile_id": "car", "agent_count": 100},
                {"fleet_id": "bikes", "profile_id": "bike", "agent_count": 10},
            ],
        })
    }

    fn change(members: Value) -> StreetChange {
        StreetChange {
            origin: format!("s/{}", members.as_object().unwrap().len()),
            kind: crate::ChangeKind::Simulation(serde_json::from_value(members).unwrap()),
            when: None,
        }
    }

    #[test]
    fn a_change_patches_the_document_and_back() {
        let changes = [
            change(json!({
                "traffic": {"signal_cycle_s": 90},
                "fleets": {"bikes": null, "cars": {"agent_count": 200}, "vans": {"profile_id": "car", "agent_count": 5}},
            })),
            change(json!({"traffic": {"signal_cycle_s": 80}, "demand_factor": 1.5, "zones": []})),
        ];
        let mut found = document();
        let conflicts = apply(&mut found, &changes).unwrap();
        assert_eq!(conflicts.len(), 1);
        assert_eq!(conflicts[0].property, "simulation.traffic.signal_cycle_s");
        assert_eq!(found["traffic"]["signal_cycle_s"], 80);
        assert_eq!(
            found["fleets"],
            json!([
                {"fleet_id": "cars", "profile_id": "car", "agent_count": 300},
                {"fleet_id": "vans", "profile_id": "car", "agent_count": 8},
            ])
        );
        let between = change_between(&document(), &found).unwrap();
        let mut again = document();
        apply_one(&mut again, &between.members).unwrap();
        assert_eq!(change_between(&again, &found), None);
        assert_eq!(change_between(&found, &found), None);

        let wrong = serde_json::from_value::<SimulationChange>(json!({"fleet": {}}));
        assert!(wrong.unwrap_err().to_string().contains("no member 'fleet'"));
    }

    /// Values from a table of Student's t distribution.
    #[test]
    fn the_t_test_has_the_values_of_the_tables() {
        for (freedom, critical) in [(1.0, 12.7062), (4.0, 2.7764), (9.0, 2.2622), (30.0, 2.0423)] {
            assert!((critical_t(freedom) - critical).abs() < 1e-3, "{freedom}");
        }
        let test = PairedTest::of(&[1.0, 2.0, 3.0, 4.0, 5.0]);
        assert_eq!((test.mean, test.significant), (3.0, true));
        assert!((test.p_value - 0.013_235).abs() < 1e-5, "{}", test.p_value);
        assert!((test.low_95 - 1.0368).abs() < 1e-3, "{}", test.low_95);
        assert!(!PairedTest::of(&[-1.0, 1.0, 0.5]).significant);
        assert_eq!(PairedTest::of(&[0.0, 0.0]).p_value, 1.0);
    }
}
