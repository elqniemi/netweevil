//! Reports and exports of a plan result: the JSON document that a plan run
//! gives, as a page with tables, charts and difference maps, or as tables
//! for other programs. Everything comes from the document, so it works
//! without the dataset.

mod html;
mod table;
#[cfg(test)]
mod tests;

use std::path::Path;

use anyhow::{Context, Result, bail};
use netweevil_scenario::charts::Chart;
use netweevil_scenario::compare::{Difference, Indicator};
use netweevil_scenario::simulation::Spread;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::output::gpkg::GeoPackageWriter;
pub use html::render_plan_html;
use table::{PlanTable, differences, indicators};

/// The result of one analysis of a plan. The responses are not read.
#[derive(Debug, Clone, Deserialize)]
pub struct PlanResult {
    pub plan: PlanName,
    pub baseline: ScenarioResult,
    pub scenarios: Vec<ScenarioResult>,
    #[serde(default)]
    pub indicators: Vec<Indicator>,
    #[serde(default)]
    pub charts: Vec<Chart>,
    /// The indicators of a simulation over several seeds.
    #[serde(default)]
    pub spread: Vec<Spread>,
    /// What a second run needs.
    #[serde(default)]
    pub rerun: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct PlanName {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub version: Option<u32>,
    pub analysis: String,
    /// The label of the analysis in the plan document.
    #[serde(default)]
    pub analysis_label: Option<String>,
}

impl PlanName {
    /// The label of the analysis, or the name of its endpoint.
    pub fn analysis_title(&self) -> &str {
        self.analysis_label.as_deref().unwrap_or(&self.analysis)
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct ScenarioResult {
    pub id: String,
    #[serde(default)]
    pub label: Option<String>,
    pub status: u16,
    /// The changes, conflicts and warnings.
    #[serde(default)]
    pub scenario: Value,
    #[serde(default)]
    pub difference: Option<Difference>,
    /// The links of a simulation; `difference` has its agents.
    #[serde(default)]
    pub edges: Option<Difference>,
    #[serde(default)]
    pub error: Option<Value>,
}

impl PlanResult {
    pub fn from_slice(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).context("the file is no JSON result of a plan")
    }
}

impl ScenarioResult {
    fn title(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.id)
    }

    /// The compared lists: the items of the analysis, and the links of a
    /// simulation. The name is the member of the result.
    pub fn lists(&self) -> impl Iterator<Item = (&'static str, &Difference)> {
        let items = self.difference.iter().map(|found| ("difference", found));
        items.chain(self.edges.iter().map(|found| ("edges", found)))
    }
}

impl PlanResult {
    /// Whether a scenario has a second list, the links of a simulation.
    fn has_edges(&self) -> bool {
        self.scenarios
            .iter()
            .any(|scenario| scenario.edges.is_some())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanFormat {
    Html,
    Geojson,
    Geopackage,
    Csv,
    Parquet,
    /// An Arrow IPC stream.
    Arrow,
}

impl PlanFormat {
    pub const NAMES: &str = "html, geojson, gpkg, csv, parquet or arrow";

    /// Reads a name or a file extension.
    pub fn parse(name: &str) -> Result<Self> {
        Ok(match name.to_ascii_lowercase().as_str() {
            "html" | "htm" => Self::Html,
            "geojson" => Self::Geojson,
            "gpkg" | "geopackage" => Self::Geopackage,
            "csv" => Self::Csv,
            "parquet" => Self::Parquet,
            "arrow" | "arrows" => Self::Arrow,
            _ => bail!("unknown format '{name}': use {}", Self::NAMES),
        })
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Html => "html",
            Self::Geojson => "geojson",
            Self::Geopackage => "gpkg",
            Self::Csv => "csv",
            Self::Parquet => "parquet",
            Self::Arrow => "arrow",
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Self::Html => "text/html; charset=utf-8",
            Self::Geojson => "application/geo+json",
            Self::Geopackage => "application/geopackage+sqlite3",
            Self::Csv => "text/csv; charset=utf-8",
            Self::Parquet => "application/vnd.apache.parquet",
            Self::Arrow => "application/vnd.apache.arrow.stream",
        }
    }
}

/// The table of a format that holds one. GeoJSON and GeoPackage hold both.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PlanTableKind {
    #[default]
    Differences,
    Indicators,
}

impl PlanTableKind {
    pub fn parse(name: &str) -> Result<Self> {
        match name {
            "differences" => Ok(Self::Differences),
            "indicators" => Ok(Self::Indicators),
            _ => bail!("unknown table '{name}': use differences or indicators"),
        }
    }
}

/// Writes one analysis of a plan to a file.
pub fn write_plan(
    result: &PlanResult,
    format: PlanFormat,
    kind: PlanTableKind,
    path: &Path,
) -> Result<()> {
    let writing = || format!("writing {}", path.display());
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(writing)?;
    }
    let table = || match kind {
        PlanTableKind::Differences => differences(result),
        PlanTableKind::Indicators => indicators(result),
    };
    match format {
        PlanFormat::Html => {
            let page = render_plan_html(std::slice::from_ref(result));
            std::fs::write(path, page).with_context(writing)
        }
        PlanFormat::Geojson => {
            std::fs::write(path, geojson(result).to_string()).with_context(writing)
        }
        PlanFormat::Geopackage => geopackage(result, path),
        PlanFormat::Csv | PlanFormat::Parquet | PlanFormat::Arrow => {
            let batch = table().to_batch(format == PlanFormat::Csv)?;
            let schema = batch.schema();
            let file = std::io::BufWriter::new(std::fs::File::create(path).with_context(writing)?);
            let batches = [batch];
            match format {
                PlanFormat::Csv => netweevil_columnar::write_csv(file, &batches),
                PlanFormat::Parquet => netweevil_columnar::write_parquet(file, &schema, &batches),
                _ => {
                    let stream = netweevil_columnar::encode_ipc_stream(&schema, &batches)?;
                    std::fs::write(path, stream).with_context(writing)
                }
            }
        }
    }
}

/// The listed items as features. An item that moved has a second feature
/// with `side` = `baseline`.
fn geojson(result: &PlanResult) -> Value {
    let table = differences(result);
    let mut features = Vec::new();
    for (row, places) in table.rows.iter().zip(&table.places) {
        let mut properties = table.properties(row);
        properties.insert("side".into(), "scenario".into());
        let feature = |properties: &_, geometry: &Value| json!({ "type": "Feature", "geometry": geometry, "properties": properties });
        features.push(feature(
            &properties,
            places[0].as_ref().unwrap_or(&Value::Null),
        ));
        if let Some(before) = &places[1] {
            properties.insert("side".into(), "baseline".into());
            features.push(feature(&properties, before));
        }
    }
    let mut collection = json!({
        "type": "FeatureCollection",
        "plan": {
            "id": result.plan.id, "version": result.plan.version,
            "analysis": result.plan.analysis,
        },
        "indicators": result.indicators,
        "features": features,
    });
    if let Some(label) = &result.plan.analysis_label {
        collection["plan"]["analysis_label"] = label.as_str().into();
    }
    if !result.spread.is_empty() {
        collection["spread"] = json!(result.spread);
    }
    collection
}

/// The table `indicators`, the table `differences`, and a layer
/// `differences_<point|line|polygon>` for each kind of geometry.
fn geopackage(result: &PlanResult, path: &Path) -> Result<()> {
    let mut writer = GeoPackageWriter::create(path)?;
    writer.begin_transaction()?;
    let add = |writer: &mut GeoPackageWriter, name: &str, table: &PlanTable| -> Result<()> {
        writer.create_attribute_table(name, &table.sql_columns())?;
        for row in &table.rows {
            writer.insert_row(name, &table.sql_values(row))?;
        }
        Ok(())
    };
    add(&mut writer, "indicators", &indicators(result))?;
    let table = differences(result);
    if !table.columns.is_empty() {
        add(&mut writer, "differences", &table)?;
    }
    for (suffix, kind) in [
        ("point", "Point"),
        ("line", "LineString"),
        ("polygon", "Polygon"),
    ] {
        // One layer takes the single and the multiple form.
        let of_kind = |place: &Value| {
            place["type"]
                .as_str()
                .is_some_and(|found| found.trim_start_matches("Multi") == kind)
        };
        let rows = table
            .rows
            .iter()
            .zip(&table.places)
            .filter_map(|(row, places)| Some((row, places[0].as_ref().filter(|p| of_kind(p))?)))
            .collect::<Vec<_>>();
        if rows.is_empty() {
            continue;
        }
        let name = format!("differences_{suffix}");
        let extent = table::extent(rows.iter().map(|(_, place)| *place));
        writer.create_feature_table(&name, &table.sql_columns(), "GEOMETRY", extent)?;
        for (row, place) in rows {
            let wkb = netweevil_columnar::wkb::geojson_geometry_wkb(place)?;
            writer.insert_feature_wkb(&name, &table.sql_values(row), &wkb)?;
        }
    }
    writer.commit_transaction()
}
