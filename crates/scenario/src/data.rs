//! The demand, places and indoor share of a scenario.
//!
//! The engines take their demand and places from the request, or from stored
//! H3 layers that the request names. So this share gives each scenario its
//! own request and its own copy of those layers; no engine is made for it.
//! Closures of indoor sites go to the indoor router with each query.
//! [`DataChanges::of`] sorts the changes, [`DataChanges::apply`] makes the
//! request of one analysis.

use std::collections::BTreeMap;

use netweevil_h3::{CellLayer, CellSet, cell_at, cell_center, parse_cell};
use serde_json::{Map, Value, json};

use crate::compare::Analysis;
use crate::time::{parse_holidays, parse_moment};
use crate::{
    AppliedChange, Change, ChangeKind, DemandChange, IndoorOperation, PlaceSelector, PlacesChange,
    Removal, ResolvedScenario, Result, ScenarioError,
};

/// The `demand`, `places` and `indoor` changes of a scenario, in order.
#[derive(Debug, Clone, Default)]
pub struct DataChanges {
    changes: Vec<(String, ChangeKind)>,
    /// Changes outside their time limits at the moment `at`.
    pub inactive: Vec<String>,
    /// The content of the changes: equal keys give equal requests.
    pub key: String,
}

/// The request of one scenario.
#[derive(Debug, Clone, Default)]
pub struct DataShare {
    /// The changed body; `None` when no change belongs to the request.
    pub body: Option<Vec<u8>>,
    /// Stored layers as the scenario sees them, by id.
    pub layers: BTreeMap<String, CellLayer>,
    /// What happens inside sites, by site.
    pub indoor: BTreeMap<String, Vec<IndoorOperation>>,
    pub applied: Vec<AppliedChange>,
    pub not_applicable: Vec<String>,
    pub warnings: Vec<String>,
}

impl DataChanges {
    pub fn of(
        scenario: &ResolvedScenario,
        topology: &netweevil_core::TopologyBundle,
    ) -> Result<Self> {
        let mut result = Self::default();
        let mut key = Vec::new();
        for resolved in &scenario.changes {
            let (origin, change) = (&resolved.origin, &resolved.change);
            if !matches!(
                change.kind,
                ChangeKind::Demand(_) | ChangeKind::Places(_) | ChangeKind::Indoor(_)
            ) {
                continue;
            }
            if let Some(when) = change.when.as_ref().filter(|when| !when.is_empty()) {
                let Some(at) = &scenario.at else {
                    return Err(ScenarioError::invalid(format!(
                        "change '{origin}': time limits on '{}' need a fixed moment: give the \
                         scenario 'at'",
                        change.kind.name()
                    )));
                };
                let moment = parse_moment(at, topology)?;
                if !when.holds_at(moment, &parse_holidays(&scenario.holidays)?)? {
                    result.inactive.push(origin.clone());
                    continue;
                }
            }
            key.push(
                Change {
                    id: None,
                    note: None,
                    when: None,
                    kind: change.kind.clone(),
                }
                .to_value(),
            );
            result.changes.push((origin.clone(), change.kind.clone()));
        }
        if !key.is_empty() {
            result.key = Value::Array(key).to_string();
        }
        Ok(result)
    }

    pub fn is_empty(&self) -> bool {
        self.changes.is_empty()
    }

    /// Makes the request of the scenario from `body`. `load` reads a stored
    /// layer.
    pub fn apply(
        &self,
        analysis: Analysis,
        body: &[u8],
        load: &dyn Fn(&str) -> Result<CellLayer>,
    ) -> Result<DataShare> {
        let mut share = DataShare::default();
        if self.is_empty() {
            return Ok(share);
        }
        let Ok(mut request) = serde_json::from_slice::<Value>(body) else {
            // A table or a query: nothing in it has a name.
            share.not_applicable = self
                .changes
                .iter()
                .map(|(origin, _)| origin.clone())
                .collect();
            return Ok(share);
        };
        let mut changed = false;
        for (origin, kind) in &self.changes {
            if let ChangeKind::Indoor(change) = kind {
                if !matches!(analysis, Analysis::IndoorRoute | Analysis::DoorToDoor) {
                    share.not_applicable.push(origin.clone());
                    continue;
                }
                let operations = &change.operations;
                let count =
                    |operation: &IndoorOperation| operation.elements.len() + operation.spaces.len();
                if operations.iter().any(|operation| count(operation) == 0) {
                    return Err(ScenarioError::invalid(format!(
                        "change '{origin}': an indoor operation needs 'elements' or 'spaces'"
                    )));
                }
                share.applied.push(AppliedChange {
                    change: origin.clone(),
                    kind: kind.name(),
                    edges: 0,
                    turns: 0,
                    items: operations.iter().map(count).sum(),
                    data: vec![change.site_id.clone()],
                });
                let site = share.indoor.entry(change.site_id.clone()).or_default();
                site.extend(operations.iter().cloned());
                continue;
            }
            let edit = Edit {
                mode_shares: analysis == Analysis::LocationAllocation,
                ..Edit::of(kind)
            };
            let within = |error: ScenarioError| error.within(format!("change '{origin}'"));
            let targets = targets(analysis, &request, &edit).map_err(within)?;
            if targets.is_empty() {
                share.not_applicable.push(origin.clone());
                continue;
            }
            let mut applied = AppliedChange {
                change: origin.clone(),
                kind: kind.name(),
                edges: 0,
                turns: 0,
                items: 0,
                data: Vec::new(),
            };
            let mut unmatched = edit.named_ids();
            for (position, target) in targets.iter().enumerate() {
                // New items belong to one list.
                let adds = position == 0;
                let items = match target {
                    Target::List { path, form, .. } => {
                        changed = true;
                        let list = at_path(&mut request, path);
                        let list = list
                            .and_then(|list| {
                                if list.is_null() {
                                    *list = json!([]);
                                }
                                list.as_array_mut()
                            })
                            .ok_or_else(|| within(ScenarioError::invalid("the data is no list")))?;
                        edit.on_list(list, *form, adds, &mut unmatched)
                    }
                    Target::Layer { id, column } => {
                        if !share.layers.contains_key(id) {
                            share.layers.insert(id.clone(), load(id).map_err(within)?);
                        }
                        let layer = share.layers.get_mut(id).expect("the layer was loaded");
                        edit.on_layer(layer, column.as_deref(), adds, &mut unmatched)
                    }
                }
                .map_err(within)?;
                applied.items += items;
                applied.data.push(target.name().to_string());
            }
            for id in unmatched {
                share.warnings.push(format!(
                    "change '{origin}' names '{id}', which is not in the data"
                ));
            }
            if edit
                .demand
                .is_some_and(|change| !change.mode_share.is_empty())
                && !(edit.mode_shares && matches!(targets[0], Target::List { .. }))
            {
                share.warnings.push(format!(
                    "'mode_share' of change '{origin}' needs demand points of a \
                     location-allocation and has no effect here"
                ));
            }
            if applied.items == 0 {
                share
                    .warnings
                    .push(format!("change '{origin}' matches no item"));
            }
            share.applied.push(applied);
        }
        if changed {
            share.body = Some(request.to_string().into_bytes());
        }
        Ok(share)
    }
}

/// How the items of a list look.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Form {
    /// `{id, lon, lat, weight}`.
    Points,
    /// `{pair_id, origin, destination, trips}`.
    Pairs,
    /// `{id, lon, lat, delivery, pickup}`.
    Jobs,
    /// `{id, pickup, delivery, amount}`.
    Shipments,
    /// `{id, pickup, dropoff}`.
    Rides,
    /// `{cell, weight}`.
    Cells,
}

impl Form {
    fn id(self, item: &Value) -> Option<String> {
        let id = match self {
            Self::Pairs => &item["pair_id"],
            Self::Cells => &item["cell"],
            _ => &item["id"],
        };
        match id {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    }

    fn position(self, item: &Value) -> Option<[f64; 2]> {
        match self {
            Self::Pairs => position(&item["origin"]),
            Self::Shipments | Self::Rides => position(&item["pickup"]),
            _ => position(item),
        }
    }

    fn end(self, item: &Value) -> Option<[f64; 2]> {
        match self {
            Self::Pairs => position(&item["destination"]),
            Self::Shipments => position(&item["delivery"]),
            Self::Rides => position(&item["dropoff"]),
            _ => None,
        }
    }

    /// The members that hold the weight of an item.
    fn weight(self) -> Result<&'static [&'static str]> {
        match self {
            Self::Points | Self::Cells => Ok(&["weight"]),
            Self::Pairs => Ok(&["trips"]),
            Self::Jobs => Ok(&["delivery", "pickup"]),
            Self::Shipments => Ok(&["amount"]),
            Self::Rides => Err(ScenarioError::invalid(
                "a ride request has no weight; use 'add' and 'remove'",
            )),
        }
    }
}

/// `[lon, lat]` of a point, or the middle of a cell.
fn position(point: &Value) -> Option<[f64; 2]> {
    match (point["lon"].as_f64(), point["lat"].as_f64()) {
        (Some(lon), Some(lat)) => Some([lon, lat]),
        _ => Some(cell_center(parse_cell(point["cell"].as_str()?).ok()?)),
    }
}

enum Target {
    List {
        name: String,
        path: Vec<Step>,
        form: Form,
    },
    Layer {
        id: String,
        column: Option<String>,
    },
}

impl Target {
    fn name(&self) -> &str {
        match self {
            Self::List { name, .. } => name,
            Self::Layer { id, .. } => id,
        }
    }
}

#[derive(Debug, Clone)]
enum Step {
    Member(&'static str),
    Index(usize),
}

/// The value at a path; `None` where the request has another form.
fn at_path<'a>(value: &'a mut Value, path: &[Step]) -> Option<&'a mut Value> {
    path.iter().try_fold(value, |value, step| match step {
        Step::Member(name) => Some(value.as_object_mut()?.entry(*name).or_insert(Value::Null)),
        Step::Index(index) => value.get_mut(*index),
    })
}

fn look<'a>(value: &'a Value, path: &[Step]) -> &'a Value {
    path.iter().fold(value, |value, step| match step {
        Step::Member(name) => &value[*name],
        Step::Index(index) => &value[*index],
    })
}

/// A list that requests of an analysis have.
struct Role {
    name: String,
    path: Vec<Step>,
    form: Form,
    /// A change without `layer` counts for it.
    demand: bool,
    places: bool,
}

/// The lists of a request, with those that take a change first.
fn roles(analysis: Analysis, request: &Value) -> Vec<Role> {
    let role = |name: &str, path: &[&'static str], form, demand, places| Role {
        name: name.to_string(),
        path: path.iter().copied().map(Step::Member).collect(),
        form,
        demand,
        places,
    };
    use Form::*;
    match analysis {
        Analysis::Od | Analysis::ArrowOd => {
            vec![role("pairs", &["request", "pairs"], Pairs, true, false)]
        }
        Analysis::Matrix => vec![
            role(
                "origins",
                &["request", "origins", "points"],
                Points,
                true,
                false,
            ),
            role(
                "destinations",
                &["request", "destinations", "points"],
                Points,
                false,
                true,
            ),
        ],
        Analysis::Accessibility | Analysis::ArrowAccessibility => {
            let mut list = vec![role(
                "origins",
                &["request", "origins", "points"],
                Points,
                true,
                false,
            )];
            let categories = request["request"]["categories"].as_array();
            for (index, category) in categories.into_iter().flatten().enumerate() {
                list.push(Role {
                    name: category["category_id"].as_str().unwrap_or("").to_string(),
                    path: vec![
                        Step::Member("request"),
                        Step::Member("categories"),
                        Step::Index(index),
                        Step::Member("destinations"),
                        Step::Member("points"),
                    ],
                    form: Points,
                    demand: false,
                    places: true,
                });
            }
            list
        }
        Analysis::ServiceArea | Analysis::ServiceAreaSequence | Analysis::ArrowServiceArea => {
            let mut list = vec![role(
                "origins",
                &["request", "origins"],
                Points,
                false,
                true,
            )];
            if !request["population"].is_null() {
                // The planner counts them; the analysis does not read them.
                list.push(role("population", &["population"], Cells, true, false));
            }
            list
        }
        Analysis::Betweenness => vec![
            role("origins", &["request", "origins"], Points, true, false),
            role(
                "destinations",
                &["request", "destinations"],
                Points,
                false,
                true,
            ),
        ],
        Analysis::LocationAllocation => {
            let mut list = vec![
                role("demand", &["request", "demand"], Points, true, false),
                role(
                    "candidates",
                    &["request", "candidates"],
                    Points,
                    false,
                    true,
                ),
                role("sites", &["request", "sites"], Points, false, true),
            ];
            // Candidates that the solver makes have no list to add to.
            if !matches!(
                request["request"]["candidates"]["type"].as_str(),
                Some("points" | "layer")
            ) {
                list.remove(1);
            }
            list
        }
        Analysis::Vrp => vec![
            role("jobs", &["request", "jobs"], Jobs, true, false),
            role(
                "shipments",
                &["request", "shipments"],
                Shipments,
                true,
                false,
            ),
            role(
                "depots",
                &["request", "fleet", "depots"],
                Points,
                false,
                true,
            ),
            role(
                "vehicles",
                &["request", "fleet", "vehicles"],
                Points,
                false,
                true,
            ),
        ],
        Analysis::Dispatch => vec![
            role("requests", &["request", "requests"], Rides, true, false),
            role("vehicles", &["request", "vehicles"], Points, false, true),
        ],
        Analysis::Surge => vec![
            role("demand", &["demand"], Cells, true, false),
            role("supply", &["supply"], Cells, false, true),
        ],
        _ => Vec::new(),
    }
}

/// Objects of the request that name a stored layer: `(layer, column)`.
fn named_layers(value: &Value, found: &mut Vec<(String, Option<String>)>) {
    match value {
        Value::Object(object) => {
            if let Some(id) = object.get("layer_id").and_then(Value::as_str) {
                let column = object.get("column").and_then(Value::as_str);
                found.push((id.to_string(), column.map(str::to_string)));
            }
            object.values().for_each(|value| named_layers(value, found));
        }
        Value::Array(list) => list.iter().for_each(|value| named_layers(value, found)),
        _ => {}
    }
}

/// The data of the request that a change counts for, the list that takes new
/// items first.
fn targets(analysis: Analysis, request: &Value, edit: &Edit<'_>) -> Result<Vec<Target>> {
    let mut layers = Vec::new();
    named_layers(request, &mut layers);
    let roles = roles(analysis, request);
    let chosen = roles
        .into_iter()
        .filter(|role| {
            // The origins of a matrix are demand, those of a service area are
            // places: a name alone would add facilities with new homes.
            let fits = if edit.places {
                role.places
            } else {
                role.demand
            };
            fits && edit.layer.is_none_or(|name| role.name == name)
        })
        .collect::<Vec<_>>();
    if chosen.is_empty() {
        // A layer by its id, for what no list of the request names.
        let Some(name) = edit.layer else {
            return Ok(Vec::new());
        };
        let mut columns = layers
            .iter()
            .filter(|(id, _)| id == name)
            .map(|(_, column)| column.clone())
            .collect::<Vec<_>>();
        if columns.is_empty() {
            return Ok(Vec::new());
        }
        columns.sort();
        columns.dedup();
        let column = match (edit.column, columns.as_slice()) {
            (Some(column), _) => Some(column.to_string()),
            (None, [column]) => column.clone(),
            _ => {
                return Err(ScenarioError::invalid(format!(
                    "the request uses more than one column of the layer '{name}'; give 'column'"
                )));
            }
        };
        return Ok(vec![Target::Layer {
            id: name.to_string(),
            column,
        }]);
    }
    if analysis != Analysis::LocationAllocation && chosen.len() > 1 && edit.has_new_items() {
        let names = chosen.iter().map(|role| role.name.as_str());
        return Err(ScenarioError::invalid(format!(
            "'add' needs 'layer': one of {}",
            names.collect::<Vec<_>>().join(", ")
        )));
    }
    let mut found = Vec::new();
    for mut role in chosen {
        let data = look(request, &role.path);
        let mut form = role.form;
        if let Some(id) = data.get("layer_id").and_then(Value::as_str) {
            found.push(Target::Layer {
                id: id.to_string(),
                column: edit
                    .column
                    .or_else(|| data["column"].as_str())
                    .map(str::to_string),
            });
            continue;
        }
        if data.is_object() {
            // `{"type": "points", "points": [...]}` or `{"cells": [...]}`.
            match ["points", "cells"]
                .into_iter()
                .find(|name| data[*name].is_array())
            {
                Some(name) => {
                    role.path.push(Step::Member(name));
                    if name == "points" {
                        form = Form::Points;
                    }
                }
                None => {
                    return Err(ScenarioError::invalid(format!(
                        "'{}' of the request is no list of points and no stored layer",
                        role.name
                    )));
                }
            }
        } else if data.is_null() && !edit.has_new_items() {
            continue;
        }
        found.push(Target::List {
            name: role.name,
            path: role.path,
            form,
        });
    }
    Ok(found)
}

/// One change as edits of a list of items.
struct Edit<'a> {
    places: bool,
    layer: Option<&'a str>,
    column: Option<&'a str>,
    demand: Option<&'a DemandChange>,
    /// The engine reads shares by mode.
    mode_shares: bool,
    add: &'a [Map<String, Value>],
    remove: &'a [Removal],
    set: &'a [Map<String, Value>],
}

impl<'a> Edit<'a> {
    fn of(kind: &'a ChangeKind) -> Self {
        match kind {
            ChangeKind::Demand(change) => Self {
                places: false,
                layer: change.layer.as_deref(),
                column: change.column.as_deref(),
                demand: Some(change),
                mode_shares: false,
                add: &change.add,
                remove: &change.remove,
                set: &[],
            },
            ChangeKind::Places(change) => Self::places(change),
            _ => unreachable!("`DataChanges::of` keeps demand and places"),
        }
    }

    fn places(change: &'a PlacesChange) -> Self {
        Self {
            places: true,
            layer: change.layer.as_deref(),
            column: change.column.as_deref(),
            demand: None,
            mode_shares: false,
            add: &change.add,
            remove: &change.remove,
            set: &change.set,
        }
    }

    fn has_new_items(&self) -> bool {
        !self.add.is_empty()
    }

    /// Ids that the change names and that should be in the data.
    fn named_ids(&self) -> Vec<String> {
        let removed = self.remove.iter().filter_map(|removal| match removal {
            Removal::Id(id) => Some(id.clone()),
            Removal::Where(_) => None,
        });
        let set = self.set.iter().filter_map(item_id);
        removed.chain(set).collect()
    }

    fn on_list(
        &self,
        list: &mut Vec<Value>,
        form: Form,
        adds: bool,
        unmatched: &mut Vec<String>,
    ) -> Result<usize> {
        let mut count = 0;
        if form == Form::Points && !self.remove.is_empty() {
            // Engines name points without an id by their position; the names
            // stay when a point before them goes.
            for (index, item) in list.iter_mut().enumerate() {
                if form.id(item).is_none() && item.is_object() {
                    item["id"] = index.to_string().into();
                }
            }
        }
        let mut seen = |id: &str| unmatched.retain(|other| other != id);
        for removal in self.remove {
            let before = list.len();
            match removal {
                Removal::Id(id) => list.retain(|item| form.id(item).as_deref() != Some(id)),
                Removal::Where(selector) => {
                    let chosen = Chosen::new(selector)?;
                    list.retain(|item| !chosen.has(form, item));
                }
            }
            if let Removal::Id(id) = removal
                && list.len() < before
            {
                seen(id);
            }
            count += before - list.len();
        }
        for values in self.set {
            let id = item_id(values)
                .ok_or_else(|| ScenarioError::invalid("an item of 'set' needs 'id'"))?;
            for item in list.iter_mut() {
                if form.id(item).as_deref() == Some(&id) {
                    let item = item.as_object_mut().expect("an item with an id");
                    item.extend(values.clone());
                    seen(&id);
                    count += 1;
                }
            }
        }
        if let Some(change) = self.demand {
            count += change.weigh(list, form, self.mode_shares && form == Form::Points)?;
        }
        if adds {
            for item in self.add {
                let item = Value::Object(item.clone());
                if form.position(&item).is_none() {
                    return Err(ScenarioError::invalid(format!(
                        "a new item needs 'lon' and 'lat': {item}"
                    )));
                }
                if let Some(id) = form.id(&item)
                    && list
                        .iter()
                        .any(|other| form.id(other).as_ref() == Some(&id))
                {
                    return Err(ScenarioError::invalid(format!(
                        "the data has an item '{id}' already"
                    )));
                }
                list.push(item);
                count += 1;
            }
        }
        Ok(count)
    }

    /// The same on a column of a layer: its cells become items and go back.
    fn on_layer(
        &self,
        layer: &mut CellLayer,
        column: Option<&str>,
        adds: bool,
        unmatched: &mut Vec<String>,
    ) -> Result<usize> {
        let column = match (column, layer.columns.as_slice()) {
            (Some(column), _) => column.to_string(),
            (None, [only]) => only.clone(),
            _ => {
                return Err(ScenarioError::invalid(format!(
                    "the layer '{}' has the columns {}; give 'column'",
                    layer.layer_id,
                    layer.columns.join(", ")
                )));
            }
        };
        let wrong = |error: anyhow::Error| ScenarioError::invalid(format!("{error:#}"));
        let index = layer.ensure_column(&column).map_err(wrong)?;
        let mut items = layer
            .cells
            .iter()
            .filter_map(|(cell, values)| {
                Some(json!({"cell": cell.to_string(), "weight": values[index]?}))
            })
            .collect::<Vec<_>>();
        let resolution = layer.cells.keys().next().map(|cell| cell.resolution());
        // `value` is the name in layers, `weight` the one in lists.
        let rename = |list: &[Map<String, Value>], new: bool| -> Result<Vec<_>> {
            list.iter()
                .map(|item| {
                    let mut item = item.clone();
                    if let Some(value) = item.remove("value") {
                        item.insert("weight".into(), value);
                    }
                    if let Some(id) = item.remove("id") {
                        item.insert("cell".into(), id);
                    }
                    if !item.contains_key("cell") {
                        let point = position(&Value::Object(item.clone()));
                        let cell = point
                            .zip(resolution)
                            .and_then(|([lon, lat], resolution)| cell_at(lon, lat, resolution))
                            .ok_or_else(|| {
                                ScenarioError::invalid("an item of a layer needs 'cell'")
                            })?;
                        item.insert("cell".into(), cell.to_string().into());
                    }
                    if new && !item.get("weight").is_some_and(Value::is_number) {
                        return Err(ScenarioError::invalid("an item of a layer needs 'value'"));
                    }
                    if !new {
                        // `set` finds its item by the id.
                        item.insert("id".into(), item["cell"].clone());
                    }
                    Ok(item)
                })
                .collect()
        };
        let set = rename(self.set, false)?;
        let edit = Edit {
            set: &set,
            add: &[],
            ..*self
        };
        let mut count = edit.on_list(&mut items, Form::Cells, false, unmatched)?;
        for values in layer.cells.values_mut() {
            values[index] = None;
        }
        let width = layer.columns.len();
        let mut put = |item: &Value, sum: bool| -> Result<()> {
            let cell = item["cell"].as_str().unwrap_or_default();
            let cell = parse_cell(cell).map_err(wrong)?;
            let row = layer.cells.entry(cell).or_insert_with(|| vec![None; width]);
            let old = if sum { row[index].unwrap_or(0.0) } else { 0.0 };
            row[index] = Some(old + item["weight"].as_f64().unwrap_or(0.0));
            Ok(())
        };
        for item in &items {
            put(item, false)?;
        }
        if adds {
            for item in rename(self.add, true)? {
                put(&Value::Object(item), true)?;
                count += 1;
            }
        }
        layer
            .cells
            .retain(|_, values| values.iter().any(Option::is_some));
        Ok(count)
    }
}

fn item_id(item: &Map<String, Value>) -> Option<String> {
    ["id", "cell", "pair_id"]
        .iter()
        .find_map(|name| match item.get(*name)? {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        })
}

impl DemandChange {
    /// Applies `factor`, `weight`, `move` and `mode_share`.
    fn weigh(&self, list: &mut [Value], form: Form, mode_shares: bool) -> Result<usize> {
        let valid = |value: f64| value.is_finite() && value >= 0.0;
        if self.factor.is_some_and(|factor| !valid(factor))
            || self.weight.is_some_and(|weight| !valid(weight))
            || self
                .r#move
                .iter()
                .any(|part| !(0.0..=1.0).contains(&part.share))
        {
            return Err(ScenarioError::invalid(
                "'factor' and 'weight' must not be below 0, and 'share' is between 0 and 1",
            ));
        }
        if self.factor.is_none()
            && self.weight.is_none()
            && self.r#move.is_empty()
            && self.mode_share.is_empty()
        {
            return Ok(0);
        }
        let from = self.selector.as_ref().map(Chosen::new).transpose()?;
        let to = self.to.as_ref().map(Chosen::new).transpose()?;
        let mut count = 0;
        for item in list.iter_mut() {
            let chosen = from.as_ref().is_none_or(|from| from.has(form, item))
                && to.as_ref().is_none_or(|to| to.ends_in(form, item));
            if !chosen {
                continue;
            }
            count += 1;
            if let Some(weight) = self.weight {
                let [name] = form.weight()? else {
                    return Err(ScenarioError::invalid(
                        "'weight' needs items with one weight; use 'factor'",
                    ));
                };
                item[*name] = weight.into();
            }
            if let Some(factor) = self.factor {
                scale(item, form, factor)?;
            }
            if mode_shares && !self.mode_share.is_empty() {
                item["mode_shares"] = json!(self.mode_share);
            }
        }
        for part in &self.r#move {
            let (from, to) = (Chosen::new(&part.from)?, Chosen::new(&part.to)?);
            let [name] = form.weight()? else {
                return Err(ScenarioError::invalid("'move' needs items with one weight"));
            };
            let weight = |item: &Value| item[*name].as_f64().unwrap_or(1.0);
            let mut moved = 0.0;
            let targets = list
                .iter()
                .filter(|item| to.has(form, item) && !from.has(form, item))
                .map(weight)
                .collect::<Vec<_>>();
            if targets.is_empty() {
                return Err(ScenarioError::invalid("'to' of 'move' matches no item"));
            }
            let total = targets.iter().sum::<f64>();
            for item in list.iter_mut().filter(|item| from.has(form, item)) {
                moved += weight(item) * part.share;
                scale(item, form, 1.0 - part.share)?;
                count += 1;
            }
            for item in list
                .iter_mut()
                .filter(|item| to.has(form, item) && !from.has(form, item))
            {
                let old = weight(item);
                let share = if total > 0.0 {
                    old / total
                } else {
                    1.0 / targets.len() as f64
                };
                let new = old + moved * share;
                if old > 0.0 {
                    scale(item, form, new / old)?;
                } else {
                    item[*name] = new.into();
                }
                count += 1;
            }
        }
        Ok(count)
    }
}

/// Multiplies the weights of an item: its own, those of its population
/// groups and those by name.
fn scale(item: &mut Value, form: Form, factor: f64) -> Result<()> {
    let times = |value: &Value| value.as_f64().map(|value| Value::from(value * factor));
    for name in form.weight()? {
        match &mut item[*name] {
            Value::Array(amounts) => {
                for amount in amounts {
                    if let Some(scaled) = times(amount) {
                        *amount = scaled;
                    }
                }
            }
            // A point without a weight counts as one; a job without an
            // amount has none.
            value @ Value::Null if form != Form::Jobs && form != Form::Shipments => {
                *value = factor.into();
            }
            Value::Null => {
                item.as_object_mut().expect("an item").remove(*name);
            }
            value => {
                if let Some(scaled) = times(value) {
                    *value = scaled;
                }
            }
        }
    }
    for name in ["groups", "fields"] {
        if let Some(Value::Object(parts)) = item.get_mut(name) {
            for value in parts.values_mut() {
                if let Some(scaled) = times(value) {
                    *value = scaled;
                }
            }
        }
    }
    Ok(())
}

/// A [`PlaceSelector`] ready for tests.
struct Chosen<'a> {
    selector: &'a PlaceSelector,
    polygons: Vec<netweevil_query::PolygonRings>,
    cells: Option<CellSet>,
}

impl<'a> Chosen<'a> {
    fn new(selector: &'a PlaceSelector) -> Result<Self> {
        if *selector == PlaceSelector::default() {
            return Err(ScenarioError::invalid(
                "a selector of places needs ids, area, near or cells",
            ));
        }
        Ok(Self {
            selector,
            polygons: selector
                .area
                .as_ref()
                .map_or_else(Vec::new, |area| area.polygons()),
            cells: (!selector.cells.is_empty())
                .then(|| CellSet::parse(&selector.cells))
                .transpose()
                .map_err(|error| ScenarioError::invalid(format!("'cells': {error:#}")))?,
        })
    }

    fn has(&self, form: Form, item: &Value) -> bool {
        (self.selector.ids.is_empty()
            || form
                .id(item)
                .is_some_and(|id| self.selector.ids.contains(&id)))
            && self.holds(form.position(item))
    }

    fn ends_in(&self, form: Form, item: &Value) -> bool {
        let id = match form {
            Form::Pairs => item["destination"]["id"].as_str(),
            _ => None,
        };
        (self.selector.ids.is_empty()
            || id.is_some_and(|id| self.selector.ids.iter().any(|other| other == id)))
            && self.holds(form.end(item))
    }

    fn holds(&self, position: Option<[f64; 2]>) -> bool {
        if self.selector.area.is_none() && self.selector.near.is_none() && self.cells.is_none() {
            return true;
        }
        let Some([lon, lat]) = position else {
            return false;
        };
        (self.selector.area.is_none()
            || self.polygons.iter().any(|rings| inside(rings, [lon, lat])))
            && self.selector.near.as_ref().is_none_or(|near| {
                let point = [lon, lat];
                netweevil_query::distance_to_segment_m([near.lon, near.lat], point, point)
                    <= near.radius_m
            })
            && self
                .cells
                .as_ref()
                .is_none_or(|cells| cells.contains(lon, lat))
    }
}

/// Whether a point lies in a polygon: an outer ring and holes.
pub(crate) fn inside(rings: &[Vec<[f64; 2]>], [x, y]: [f64; 2]) -> bool {
    let mut inside = false;
    for ring in rings {
        let mut previous = match ring.last() {
            Some(last) => *last,
            None => continue,
        };
        for &point in ring {
            if (point[1] > y) != (previous[1] > y)
                && x < (previous[0] - point[0]) * (y - point[1]) / (previous[1] - point[1])
                    + point[0]
            {
                inside = !inside;
            }
            previous = point;
        }
    }
    inside
}
