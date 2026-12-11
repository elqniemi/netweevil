//! The tables of a plan result, for every tabular format.

use std::sync::Arc;

use anyhow::Result;
use arrow_array::{ArrayRef, BinaryArray, Float64Array, RecordBatch, StringArray};
use arrow_schema::{DataType, Field, Schema};
use netweevil_scenario::compare::ItemState;
use serde_json::{Map, Value};

use super::PlanResult;
use crate::output::common::Extent;
use crate::output::gpkg::SqlValue;

#[derive(Debug, Clone)]
pub(super) enum Cell {
    Text(Option<String>),
    Real(Option<f64>),
}

pub(super) struct PlanTable {
    /// Names, and whether the column holds numbers.
    pub(super) columns: Vec<(String, bool)>,
    pub(super) rows: Vec<Vec<Cell>>,
    /// Geometry on the scenario and on the baseline, for each row.
    pub(super) places: Vec<[Option<Value>; 2]>,
}

/// A name that every format takes without quotes.
fn column_name(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect()
}

fn text(value: &Value) -> Option<String> {
    match value {
        Value::Null => None,
        Value::String(text) => Some(text.clone()),
        other => Some(other.to_string()),
    }
}

pub(super) fn state_name(state: ItemState) -> &'static str {
    match state {
        ItemState::Lost => "lost",
        ItemState::Gained => "gained",
        ItemState::Changed => "changed",
    }
}

/// One row for each listed item of each scenario. With the links of a
/// simulation, the column `list` says `difference` or `edges`.
pub(super) fn differences(result: &PlanResult) -> PlanTable {
    let items = || {
        result.scenarios.iter().flat_map(|scenario| {
            let lists = scenario.lists();
            lists.flat_map(move |(list, found)| {
                found.items.iter().map(move |item| (scenario, list, item))
            })
        })
    };
    let with_list = result.has_edges();
    let mut keys = Vec::<&str>::new();
    let mut values = Vec::<&str>::new();
    for (_, _, item) in items() {
        keys.extend(item.key.keys().map(String::as_str));
        values.extend(
            item.baseline
                .keys()
                .chain(item.scenario.keys())
                .map(String::as_str),
        );
        // The lists stay short: most items repeat the names.
        for list in [&mut keys, &mut values] {
            list.sort_unstable();
            list.dedup();
        }
    }
    let mut columns = vec![("scenario".to_string(), false), ("state".into(), false)];
    if with_list {
        columns.push(("list".into(), false));
    }
    columns.extend(keys.iter().map(|name| (column_name(name), false)));
    for name in &values {
        for side in ["baseline", "scenario", "change"] {
            columns.push((format!("{side}_{}", column_name(name)), true));
        }
    }
    let (mut rows, mut places) = (Vec::new(), Vec::new());
    for (scenario, list, item) in items() {
        let mut row = vec![
            Cell::Text(Some(scenario.id.clone())),
            Cell::Text(Some(state_name(item.state).into())),
        ];
        if with_list {
            row.push(Cell::Text(Some(list.into())));
        }
        row.extend(
            keys.iter()
                .map(|name| Cell::Text(item.key.get(*name).and_then(text))),
        );
        for name in &values {
            for side in [&item.baseline, &item.scenario, &item.change] {
                row.push(Cell::Real(side.get(*name).and_then(Value::as_f64)));
            }
        }
        rows.push(row);
        places.push([item.geometry.clone(), item.baseline_geometry.clone()]);
    }
    PlanTable {
        columns,
        rows,
        places,
    }
}

/// One row for each indicator of each scenario. A simulation over several
/// seeds adds the spread of the change and its paired test.
pub(super) fn indicators(result: &PlanResult) -> PlanTable {
    let spread_columns = [
        ("seeds", true),
        ("change_sd", true),
        ("change_low_95", true),
        ("change_high_95", true),
        ("p_value", true),
        ("significant", false),
    ];
    let with_spread = !result.spread.is_empty();
    let columns = [
        ("indicator", false),
        ("category", false),
        ("population_group", false),
        ("unit", false),
        ("better", false),
        ("scenario", false),
        ("baseline", true),
        ("value", true),
        ("change", true),
        ("change_percent", true),
    ];
    let mut rows = Vec::new();
    for indicator in &result.indicators {
        let spread = result.spread.iter().find(|spread| {
            spread.name == indicator.name
                && indicator.category.is_none()
                && indicator.group.is_none()
        });
        for value in &indicator.values {
            let mut row = vec![
                Cell::Text(Some(indicator.name.clone())),
                Cell::Text(indicator.category.clone()),
                Cell::Text(indicator.group.clone()),
                Cell::Text(Some(indicator.unit.clone())),
                Cell::Text(Some(indicator.better.clone())),
                Cell::Text(Some(value.scenario.clone())),
                Cell::Real(indicator.baseline),
                Cell::Real(value.value),
                Cell::Real(value.change),
                Cell::Real(value.change_percent),
            ];
            if with_spread {
                let of = spread.and_then(|spread| {
                    let found = spread.values.iter().find(|v| v.scenario == value.scenario);
                    Some((spread.seeds, found?.change))
                });
                row.extend(match of {
                    Some((seeds, test)) => vec![
                        Cell::Real(Some(seeds as f64)),
                        Cell::Real(Some(test.sd)),
                        Cell::Real(Some(test.low_95)),
                        Cell::Real(Some(test.high_95)),
                        Cell::Real(Some(test.p_value)),
                        Cell::Text(Some(test.significant.to_string())),
                    ],
                    None => vec![
                        Cell::Real(None),
                        Cell::Real(None),
                        Cell::Real(None),
                        Cell::Real(None),
                        Cell::Real(None),
                        Cell::Text(None),
                    ],
                });
            }
            rows.push(row);
        }
    }
    let mut columns = columns
        .map(|(name, real)| (name.to_string(), real))
        .to_vec();
    if with_spread {
        columns.extend(spread_columns.map(|(name, real)| (name.to_string(), real)));
    }
    PlanTable {
        columns,
        rows,
        places: Vec::new(),
    }
}

impl PlanTable {
    pub(super) fn properties(&self, row: &[Cell]) -> Map<String, Value> {
        let values = row.iter().map(|cell| match cell {
            Cell::Text(text) => Value::from(text.clone()),
            Cell::Real(number) => Value::from(*number),
        });
        let names = self.columns.iter().map(|(name, _)| name.clone());
        names.zip(values).collect()
    }

    pub(super) fn sql_columns(&self) -> Vec<(&str, &'static str)> {
        let kind = |real: bool| if real { "DOUBLE" } else { "TEXT" };
        let columns = self.columns.iter();
        columns
            .map(|(name, real)| (name.as_str(), kind(*real)))
            .collect()
    }

    pub(super) fn sql_values(&self, row: &[Cell]) -> Vec<(&str, SqlValue)> {
        let names = self.columns.iter().map(|(name, _)| name.as_str());
        names
            .zip(row.iter().map(|cell| match cell {
                Cell::Text(text) => SqlValue::NullableText(text.clone()),
                Cell::Real(number) => SqlValue::NullableReal(*number),
            }))
            .collect()
    }

    /// A record batch. The geometry is WKB, or WKT for CSV.
    pub(super) fn to_batch(&self, geometry_as_text: bool) -> Result<RecordBatch> {
        let mut fields = Vec::new();
        let mut arrays = Vec::<ArrayRef>::new();
        for (index, (name, real)) in self.columns.iter().enumerate() {
            let cells = self.rows.iter().map(|row| &row[index]);
            if *real {
                fields.push(Field::new(name, DataType::Float64, true));
                let values = cells.map(|cell| match cell {
                    Cell::Real(number) => *number,
                    Cell::Text(_) => None,
                });
                arrays.push(Arc::new(values.collect::<Float64Array>()));
            } else {
                fields.push(Field::new(name, DataType::Utf8, true));
                let values = cells.map(|cell| match cell {
                    Cell::Text(text) => text.as_deref(),
                    Cell::Real(_) => None,
                });
                arrays.push(Arc::new(values.collect::<StringArray>()));
            }
        }
        if self.places.iter().any(|places| places[0].is_some()) {
            let places = self.places.iter().map(|places| places[0].as_ref());
            if geometry_as_text {
                fields.push(Field::new("geometry_wkt", DataType::Utf8, true));
                let values = places.map(|place| place.map(wkt));
                arrays.push(Arc::new(values.collect::<StringArray>()));
            } else {
                fields.push(netweevil_columnar::geometry_field("geometry"));
                let values = places
                    .map(|place| {
                        place
                            .map(netweevil_columnar::wkb::geojson_geometry_wkb)
                            .transpose()
                    })
                    .collect::<Result<Vec<_>>>()?;
                arrays.push(Arc::new(
                    values.iter().map(Option::as_deref).collect::<BinaryArray>(),
                ));
            }
        }
        Ok(RecordBatch::try_new(Arc::new(Schema::new(fields)), arrays)?)
    }
}

/// Well-known text of a GeoJSON geometry.
fn wkt(geometry: &Value) -> String {
    fn walk(value: &Value, text: &mut String) {
        for (index, part) in value.as_array().into_iter().flatten().enumerate() {
            if index > 0 {
                text.push(',');
            }
            if part[0].is_number() {
                text.push_str(&format!("{} {}", part[0], part[1]));
            } else {
                text.push('(');
                walk(part, text);
                text.push(')');
            }
        }
    }
    let kind = geometry["type"].as_str().unwrap_or_default();
    let place = &geometry["coordinates"];
    let mut text = format!("{} (", kind.to_uppercase());
    if place[0].is_number() {
        text.push_str(&format!("{} {}", place[0], place[1]));
    } else {
        walk(place, &mut text);
    }
    text.push(')');
    text
}

/// Calls `visit` for each position of a GeoJSON geometry.
pub(super) fn positions(geometry: &Value, visit: &mut dyn FnMut([f64; 2])) {
    fn walk(value: &Value, visit: &mut dyn FnMut([f64; 2])) {
        let Some(list) = value.as_array() else { return };
        match (
            list.first().and_then(Value::as_f64),
            list.get(1).and_then(Value::as_f64),
        ) {
            (Some(lon), Some(lat)) => visit([lon, lat]),
            _ => list.iter().for_each(|value| walk(value, visit)),
        }
    }
    walk(&geometry["coordinates"], visit);
}

pub(super) fn extent<'a>(geometries: impl Iterator<Item = &'a Value>) -> Option<Extent> {
    let mut extent = None::<Extent>;
    for geometry in geometries {
        positions(geometry, &mut |[x, y]| {
            let known = extent.get_or_insert(Extent {
                min_x: x,
                min_y: y,
                max_x: x,
                max_y: y,
            });
            known.min_x = known.min_x.min(x);
            known.min_y = known.min_y.min(y);
            known.max_x = known.max_x.max(x);
            known.max_y = known.max_y.max(y);
        });
    }
    extent
}
