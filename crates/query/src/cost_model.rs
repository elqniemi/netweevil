//! Request-level cost models: money next to time and distance, cost zones
//! and the optimization target.
//!
//! A cost model resolves once to per-edge values. Zones (polygons, H3 cells,
//! a surge balance) are looked up for every edge at that point; no search
//! touches a zone or a cell. The result is a derived metric: the objective
//! replaces the generalized cost of each edge, and the money an edge accrues
//! becomes a cost component. The hierarchy is customized for that metric, so
//! routes, OD batches and matrices keep hierarchy speed, and every engine
//! (CCH, exact Dijkstra, temporal and component labels) honours the model
//! without special cases.
//!
//! Money of a path:
//!
//! ```text
//! start_fee * fare_factor(origin)
//!   + sum over edges of
//!       fare_factor * (per_km * km + per_minute * minutes)
//!       + toll_per_km * km                      (toll edges)
//!       + zone per_km * km + zone per_minute * minutes
//!       + zone entry_charge                     (edges that cross into a zone)
//!   + per_minute * turn and signal delay minutes
//! ```
//!
//! An entry charge is due on every edge that starts outside a zone and ends
//! inside it, so it is an edge cost like any other and stays exact in every
//! engine.

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{Context, Result, bail, ensure};
use netweevil_core::{CompiledCostComponent, CompiledProfileBundle, TopologyBundle};
use netweevil_h3::{CellMap, SurgeCell, SurgeConfig, WeightedCell, compute_surge, edge_midpoint};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};

use crate::edge_spatial_index::EdgeSpatialIndex;
use crate::*;

/// Component with the total money of a result.
pub const MONEY_COMPONENT: &str = "money";
/// Edge-accrued money of a model without breakdown: everything except the
/// start fee and the base per-minute charge, which need the origin and the
/// total travel time. Results replace it by [`MONEY_COMPONENT`]; searches
/// that bound or trade off a component (`constraints`, `pareto`) name it.
pub const MONEY_EDGES_COMPONENT: &str = "money_edges";
const MONEY_DISTANCE_COMPONENT: &str = "money_distance";
const MONEY_TIME_COMPONENT: &str = "money_time";
const MONEY_TOLL_COMPONENT: &str = "money_toll";
const MONEY_START_FEE_COMPONENT: &str = "money_start_fee";
const MONEY_ZONE_PREFIX: &str = "money_zone.";

const MAX_ZONES: usize = 256;
const MAX_ZONE_POLYGON_VERTICES: usize = 100_000;
const MAX_ZONE_CELLS: usize = 2_000_000;
const MAX_RATE: f64 = 1e6;
const MAX_FACTOR: f64 = 1_000.0;
const MIN_FACTOR: f64 = 1e-3;

/// What a request under a cost model minimizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CostObjective {
    /// The profile's generalized cost, as without a cost model. Zone
    /// `cost_factor`s still apply.
    #[default]
    Fastest,
    /// Money.
    Cheapest,
    /// The profile's generalized cost at `value_of_time_per_hour` plus
    /// money.
    Generalized,
}

/// The zone field that per-cell values replace.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ZoneValueField {
    CostFactor,
    FareFactor,
    PerKm,
    PerMinute,
    EntryCharge,
}

/// A stored cell layer as a zone. Callers with access to the layer store
/// (the API, the CLI) replace it by inline cells with
/// [`CostModel::inline_layers`] before the engine sees the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CostZoneLayer {
    pub layer_id: String,
    /// Column with the per-cell values; without one, every cell of the
    /// layer is in the zone and the zone's own fields apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<String>,
}

/// A surge balance as a zone: the multiplier of each surge cell becomes its
/// per-cell value.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CostZoneSurge {
    pub demand: Vec<WeightedCell>,
    pub supply: Vec<WeightedCell>,
    pub config: SurgeConfig,
}

/// An area with its own weights and charges. Exactly one of `polygon`,
/// `cells`, `layer` and `surge` gives the area. An edge is in the zone when
/// its midpoint is; overlapping zones multiply their factors and add their
/// charges.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CostZone {
    pub id: String,
    /// GeoJSON polygon coordinates: an outer `[lon, lat]` ring followed by
    /// optional holes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub polygon: Option<Vec<Vec<[f64; 2]>>>,
    /// H3 cells of one or more resolutions; a position belongs to the
    /// finest cell that covers it. The weight of a cell is its value when
    /// `value_as` is set.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cells: Vec<WeightedCell>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<CostZoneLayer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surge: Option<CostZoneSurge>,
    /// The field that per-cell values replace. Surge zones default to
    /// `fare_factor`; a layer column needs it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_as: Option<ZoneValueField>,
    /// Multiplies the routing objective of the zone's edges; reported time
    /// and money do not change. Below one makes the zone attractive.
    #[serde(default = "one")]
    pub cost_factor: f64,
    /// Multiplies the model's `per_km` and `per_minute` money in the zone,
    /// and its `start_fee` for an origin in the zone.
    #[serde(default = "one")]
    pub fare_factor: f64,
    /// Money per kilometre driven in the zone, added to the model's rate.
    #[serde(default)]
    pub per_km: f64,
    /// Money per minute driven in the zone, added to the model's rate.
    #[serde(default)]
    pub per_minute: f64,
    /// Money for every crossing into the zone: each edge that starts
    /// outside and ends inside. A trip that starts inside pays none.
    #[serde(default)]
    pub entry_charge: f64,
}

fn one() -> f64 {
    1.0
}

impl CostZone {
    /// An empty zone with neutral weights.
    pub fn new(id: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            polygon: None,
            cells: Vec::new(),
            layer: None,
            surge: None,
            value_as: None,
            cost_factor: 1.0,
            fare_factor: 1.0,
            per_km: 0.0,
            per_minute: 0.0,
            entry_charge: 0.0,
        }
    }

    /// The multipliers of a computed surge balance as fare factors.
    pub fn from_surge(id: impl Into<String>, cells: &[SurgeCell]) -> Self {
        Self {
            cells: cells
                .iter()
                .map(|cell| WeightedCell {
                    cell: cell.cell,
                    weight: cell.multiplier,
                })
                .collect(),
            value_as: Some(ZoneValueField::FareFactor),
            ..Self::new(id)
        }
    }
}

/// Money and zone weights of a street analysis request.
#[derive(Debug, Clone, PartialEq, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CostModel {
    pub optimize: CostObjective,
    /// Label of the money unit, for example `EUR`. Not interpreted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    /// Money due once per trip.
    pub start_fee: f64,
    /// Money per kilometre.
    pub per_km: f64,
    /// Money per minute of travel time, turn and signal delays included.
    pub per_minute: f64,
    /// Money per kilometre on toll edges, added to `per_km`.
    pub toll_per_km: f64,
    /// Money one hour of the profile's generalized cost is worth; needed
    /// by the `generalized` objective.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value_of_time_per_hour: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub zones: Vec<CostZone>,
    /// Report money per part (`money_distance`, `money_time`, `money_toll`,
    /// `money_zone.<id>`, `money_start_fee`) next to the total.
    pub breakdown: bool,
}

impl CostModel {
    /// Fare of a trip from its totals, without zones or tolls.
    pub fn flat_fare(&self, distance_m: f64, time_s: f64) -> f64 {
        self.start_fee + self.per_km * distance_m / 1000.0 + self.per_minute * time_s / 60.0
    }

    /// Replaces every stored-layer zone by inline cells. `load` returns
    /// the cells of a layer: those with a value in the column, or all cells
    /// with weight one when no column is given.
    pub fn inline_layers(
        &mut self,
        mut load: impl FnMut(&str, Option<&str>) -> Result<Vec<WeightedCell>>,
    ) -> Result<()> {
        for zone in &mut self.zones {
            let Some(layer) = zone.layer.take() else {
                continue;
            };
            ensure!(
                zone.cells.is_empty(),
                "cost zone '{}' has both cells and a layer",
                zone.id
            );
            ensure!(
                layer.column.is_none() || zone.value_as.is_some(),
                "cost zone '{}' needs value_as for layer column values",
                zone.id
            );
            zone.cells = load(&layer.layer_id, layer.column.as_deref())
                .with_context(|| format!("cost zone '{}'", zone.id))?;
            ensure!(
                !zone.cells.is_empty(),
                "cost zone '{}': layer '{}' has no cells{}",
                zone.id,
                layer.layer_id,
                layer
                    .column
                    .as_deref()
                    .map(|column| format!(" with a value in column '{column}'"))
                    .unwrap_or_default()
            );
        }
        Ok(())
    }

    /// Whether a zone still names a stored layer.
    /// [`Self::inline_layers`] over a store of cell layers: `load` returns
    /// the layer with the given id.
    pub fn inline_stored_layers(
        &mut self,
        mut load: impl FnMut(&str) -> Result<netweevil_h3::CellLayer>,
    ) -> Result<()> {
        self.inline_layers(|layer_id, column| {
            let layer = load(layer_id)?;
            match column {
                Some(column) => layer.weighted(column),
                None => Ok(layer
                    .cells
                    .keys()
                    .map(|cell| WeightedCell {
                        cell: *cell,
                        weight: 1.0,
                    })
                    .collect()),
            }
        })
    }

    pub fn has_layer_references(&self) -> bool {
        self.zones.iter().any(|zone| zone.layer.is_some())
    }

    pub fn validate(&self) -> Result<()> {
        let rate = |name: &str, value: f64| {
            ensure!(
                value.is_finite() && (0.0..=MAX_RATE).contains(&value),
                "cost_model {name} must be in [0, {MAX_RATE}]"
            );
            Ok(())
        };
        rate("start_fee", self.start_fee)?;
        rate("per_km", self.per_km)?;
        rate("per_minute", self.per_minute)?;
        rate("toll_per_km", self.toll_per_km)?;
        match (self.optimize, self.value_of_time_per_hour) {
            (_, Some(value)) => ensure!(
                value.is_finite() && value > 0.0 && value <= MAX_RATE,
                "cost_model value_of_time_per_hour must be in (0, {MAX_RATE}]"
            ),
            (CostObjective::Generalized, None) => {
                bail!("cost_model optimize 'generalized' needs value_of_time_per_hour")
            }
            _ => {}
        }
        ensure!(
            self.zones.len() <= MAX_ZONES,
            "cost_model supports at most {MAX_ZONES} zones"
        );
        let mut ids = BTreeSet::new();
        for zone in &self.zones {
            ensure!(
                !zone.id.is_empty()
                    && zone
                        .id
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'),
                "cost zone id '{}' must be non-empty ASCII letters, digits, '_' or '-'",
                zone.id
            );
            ensure!(
                ids.insert(zone.id.as_str()),
                "cost zone id '{}' is used more than once",
                zone.id
            );
            let sources = usize::from(zone.polygon.is_some())
                + usize::from(!zone.cells.is_empty())
                + usize::from(zone.layer.is_some())
                + usize::from(zone.surge.is_some());
            ensure!(
                sources == 1,
                "cost zone '{}' needs exactly one of polygon, cells, layer and surge",
                zone.id
            );
            ensure!(
                zone.polygon.is_none() || zone.value_as.is_none(),
                "cost zone '{}': value_as needs cells, a layer column or surge",
                zone.id
            );
            let factor = |name: &str, value: f64| {
                ensure!(
                    value.is_finite() && (MIN_FACTOR..=MAX_FACTOR).contains(&value),
                    "cost zone '{}' {name} must be in [{MIN_FACTOR}, {MAX_FACTOR}]",
                    zone.id
                );
                Ok(())
            };
            factor("cost_factor", zone.cost_factor)?;
            factor("fare_factor", zone.fare_factor)?;
            rate("zone per_km", zone.per_km)?;
            rate("zone per_minute", zone.per_minute)?;
            rate("zone entry_charge", zone.entry_charge)?;
            if let Some(rings) = &zone.polygon {
                ensure!(
                    !rings.is_empty(),
                    "cost zone '{}' polygon needs an outer ring",
                    zone.id
                );
                ensure!(
                    rings.iter().map(Vec::len).sum::<usize>() <= MAX_ZONE_POLYGON_VERTICES,
                    "cost zone '{}' polygon has more than {MAX_ZONE_POLYGON_VERTICES} vertices",
                    zone.id
                );
                for ring in rings {
                    ensure!(
                        ring.len() >= 3
                            && ring.iter().all(|[lon, lat]| {
                                lon.is_finite()
                                    && lat.is_finite()
                                    && (-180.0..=180.0).contains(lon)
                                    && (-90.0..=90.0).contains(lat)
                            }),
                        "cost zone '{}' polygon rings need at least three finite WGS84 vertices",
                        zone.id
                    );
                }
            }
            ensure!(
                zone.cells.len() <= MAX_ZONE_CELLS,
                "cost zone '{}' has more than {MAX_ZONE_CELLS} cells",
                zone.id
            );
            if let Some(field) = zone.value_as {
                for cell in &zone.cells {
                    validate_zone_value(&zone.id, field, cell.weight)?;
                }
            }
        }
        Ok(())
    }
}

fn validate_zone_value(zone_id: &str, field: ZoneValueField, value: f64) -> Result<()> {
    let valid = value.is_finite()
        && match field {
            ZoneValueField::CostFactor | ZoneValueField::FareFactor => {
                (MIN_FACTOR..=MAX_FACTOR).contains(&value)
            }
            ZoneValueField::PerKm | ZoneValueField::PerMinute | ZoneValueField::EntryCharge => {
                (0.0..=MAX_RATE).contains(&value)
            }
        };
    ensure!(
        valid,
        "cost zone '{zone_id}': cell value {value} is not a valid {field:?}"
    );
    Ok(())
}

/// The cost model of a request that carries runtime options on several
/// parts (both matrix sides): the one model, which every part that has one
/// must repeat.
pub(crate) fn single_cost_model<'a>(
    models: impl IntoIterator<Item = Option<&'a CostModel>>,
) -> Result<Option<&'a CostModel>> {
    let mut found: Option<&CostModel> = None;
    for model in models.into_iter().flatten() {
        match found {
            Some(known) if known != model => {
                bail!("the parts of one request must use the same cost_model")
            }
            _ => found = Some(model),
        }
    }
    Ok(found)
}

/// One-shot entry points build a plain graph per call; cost models need the
/// cached, customized engines of [`crate::PreparedRoutingEngine`].
pub(crate) fn ensure_no_cost_model<'a>(
    options: impl IntoIterator<Item = &'a TemporalRequestOptions>,
) -> Result<()> {
    ensure!(
        options
            .into_iter()
            .all(|options| options.cost_model.is_none()),
        "cost_model requires a PreparedRoutingEngine"
    );
    Ok(())
}

/// Rejects a cost model on a request that does not price paths. `hint`
/// names what does.
pub(crate) fn reject_cost_model<'a>(
    analysis: &str,
    hint: &str,
    options: impl IntoIterator<Item = &'a TemporalRequestOptions>,
) -> Result<()> {
    ensure!(
        options
            .into_iter()
            .all(|options| options.cost_model.is_none()),
        "cost_model is not supported by {analysis}; {hint}"
    );
    Ok(())
}

/// The weights of one zone at a position.
#[derive(Debug, Clone, Copy, PartialEq)]
struct ZoneRates {
    cost_factor: f64,
    fare_factor: f64,
    per_km: f64,
    per_minute: f64,
    entry_charge: f64,
}

impl ZoneRates {
    fn with_value(mut self, field: Option<ZoneValueField>, value: f64) -> Self {
        match field {
            None => {}
            Some(ZoneValueField::CostFactor) => self.cost_factor = value,
            Some(ZoneValueField::FareFactor) => self.fare_factor = value,
            Some(ZoneValueField::PerKm) => self.per_km = value,
            Some(ZoneValueField::PerMinute) => self.per_minute = value,
            Some(ZoneValueField::EntryCharge) => self.entry_charge = value,
        }
        self
    }
}

#[derive(Debug, Clone)]
enum ZoneArea {
    Polygon {
        rings: Vec<Vec<[f64; 2]>>,
        /// `[west, south, east, north]` of the outer ring.
        bbox: [f64; 4],
    },
    Cells(CellMap<f64>),
}

impl ZoneArea {
    /// The per-cell value at a position inside the area (zero for
    /// polygons), `None` outside.
    fn value_at(&self, lon: f64, lat: f64) -> Option<f64> {
        match self {
            Self::Polygon { rings, bbox } => (lon >= bbox[0]
                && lon <= bbox[2]
                && lat >= bbox[1]
                && lat <= bbox[3]
                && crate::avoid::point_in_ring([lon, lat], &rings[0])
                && !rings[1..]
                    .iter()
                    .any(|hole| crate::avoid::point_in_ring([lon, lat], hole)))
            .then_some(0.0),
            Self::Cells(cells) => cells.lookup(lon, lat).map(|(_, value)| *value),
        }
    }

    /// `[west, south, east, north]` around the area.
    fn bbox(&self) -> [f64; 4] {
        match self {
            Self::Polygon { bbox, .. } => *bbox,
            Self::Cells(cells) => {
                let mut bbox = [
                    f64::INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::NEG_INFINITY,
                ];
                for (cell, _) in cells.iter() {
                    for [lon, lat] in netweevil_h3::cell_ring(cell) {
                        bbox[0] = bbox[0].min(lon);
                        bbox[1] = bbox[1].min(lat);
                        bbox[2] = bbox[2].max(lon);
                        bbox[3] = bbox[3].max(lat);
                    }
                }
                bbox
            }
        }
    }
}

#[derive(Debug, Clone)]
struct ResolvedZone {
    id: String,
    area: ZoneArea,
    rates: ZoneRates,
    value_as: Option<ZoneValueField>,
}

impl ResolvedZone {
    fn new(zone: &CostZone) -> Result<Self> {
        let (area, value_as) = if let Some(rings) = &zone.polygon {
            let mut bbox = [
                f64::INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::NEG_INFINITY,
            ];
            for &[lon, lat] in &rings[0] {
                bbox[0] = bbox[0].min(lon);
                bbox[1] = bbox[1].min(lat);
                bbox[2] = bbox[2].max(lon);
                bbox[3] = bbox[3].max(lat);
            }
            (
                ZoneArea::Polygon {
                    rings: rings.clone(),
                    bbox,
                },
                None,
            )
        } else if let Some(surge) = &zone.surge {
            let value_as = zone.value_as.unwrap_or(ZoneValueField::FareFactor);
            let mut cells = CellMap::new();
            for cell in compute_surge(&surge.demand, &surge.supply, &surge.config)
                .with_context(|| format!("cost zone '{}' surge", zone.id))?
            {
                validate_zone_value(&zone.id, value_as, cell.multiplier)?;
                cells.insert(cell.cell, cell.multiplier);
            }
            (ZoneArea::Cells(cells), Some(value_as))
        } else if zone.layer.is_some() {
            bail!(
                "cost zone '{}' names a stored layer; this entry point takes inline cells only",
                zone.id
            );
        } else {
            let mut cells = CellMap::new();
            for cell in &zone.cells {
                cells.insert(cell.cell, cell.weight);
            }
            (ZoneArea::Cells(cells), zone.value_as)
        };
        Ok(Self {
            id: zone.id.clone(),
            area,
            rates: ZoneRates {
                cost_factor: zone.cost_factor,
                fare_factor: zone.fare_factor,
                per_km: zone.per_km,
                per_minute: zone.per_minute,
                entry_charge: zone.entry_charge,
            },
            value_as,
        })
    }

    fn rates_at(&self, lon: f64, lat: f64) -> Option<ZoneRates> {
        self.area
            .value_at(lon, lat)
            .map(|value| self.rates.with_value(self.value_as, value))
    }

    fn charges_entry(&self) -> bool {
        self.rates.entry_charge > 0.0 || self.value_as == Some(ZoneValueField::EntryCharge)
    }

    /// Whether the zone adds money of its own (surcharges or entry
    /// charges), as opposed to factors only.
    fn has_charges(&self) -> bool {
        self.rates.per_km > 0.0
            || self.rates.per_minute > 0.0
            || self.charges_entry()
            || matches!(
                self.value_as,
                Some(ZoneValueField::PerKm | ZoneValueField::PerMinute)
            )
    }
}

/// What one zone does to one edge.
#[derive(Debug, Clone, Copy)]
struct ZoneEdge {
    edge: u32,
    /// Rates when the edge's midpoint is in the zone.
    inside: Option<ZoneRates>,
    /// Entry charge when the edge crosses into the zone.
    entry_charge: f64,
}

/// A cost model resolved against the network of one engine.
#[derive(Debug, Clone)]
pub struct ResolvedCostModel {
    model: CostModel,
    zones: Vec<ResolvedZone>,
    /// Internal objective units per unit of the profile's generalized cost
    /// and per unit of money.
    time_weight: f64,
    money_weight: f64,
    min_cost_scale: f64,
    /// Edges per zone, in model order.
    zone_edge_counts: Vec<usize>,
    /// On an impedance engine (see `impedance`): travel-time units of that
    /// engine per unit of money. One elsewhere.
    pub(crate) impedance_scale: f64,
}

/// A resolved model with the metric it derives.
pub(crate) struct CostModelPlan {
    pub(crate) resolved: ResolvedCostModel,
    pub(crate) metrics: CompiledProfileBundle,
}

impl ResolvedCostModel {
    pub fn model(&self) -> &CostModel {
        &self.model
    }

    /// The largest factor `s` such that the objective of every path is at
    /// least `s` times its cost under the metric the model was resolved on.
    /// Lower bounds of that base metric (hierarchy potentials) stay lower
    /// bounds of the objective after scaling by `s`; zone discounts and a
    /// `cheapest` objective make it differ from one. The objective is in
    /// the units of the derived metric's generalized cost.
    pub fn min_cost_scale(&self) -> f64 {
        self.min_cost_scale
    }

    /// Objective units per unit of money: divide an optimized cost of a
    /// `cheapest` result by it to get money, turn penalties aside. Zero
    /// under `fastest`.
    pub fn money_weight(&self) -> f64 {
        self.money_weight
    }

    /// Number of routable edges in each zone, in model order.
    pub fn zone_edge_counts(&self) -> &[usize] {
        &self.zone_edge_counts
    }

    /// Product of the fare factors of the zones that cover a position.
    pub fn fare_factor_at(&self, lon: f64, lat: f64) -> f64 {
        self.zones
            .iter()
            .filter_map(|zone| zone.rates_at(lon, lat))
            .map(|rates| rates.fare_factor)
            .product()
    }

    /// Start fee of a trip from `(lon, lat)`.
    pub fn start_fee_at(&self, lon: f64, lat: f64) -> f64 {
        if self.model.start_fee == 0.0 {
            0.0
        } else {
            self.model.start_fee * self.fare_factor_at(lon, lat)
        }
    }

    /// Money of a path from the component totals of the derived metric,
    /// its travel time and its start fee. `None` when the totals are not
    /// those of this model (a failed or ignored result).
    pub fn money(
        &self,
        components: &BTreeMap<String, f64>,
        time_s: f64,
        start_fee: f64,
    ) -> Option<f64> {
        let time = self.model.per_minute * time_s / 60.0;
        if self.model.breakdown {
            components.get(MONEY_DISTANCE_COMPONENT)?;
            Some(
                start_fee
                    + time
                    + components
                        .iter()
                        .filter(|(name, _)| is_edge_money_component(name))
                        .map(|(_, value)| value)
                        .sum::<f64>(),
            )
        } else {
            Some(start_fee + time + components.get(MONEY_EDGES_COMPONENT)?)
        }
    }

    /// Money of a path from its edge-accrued money (the
    /// [`MONEY_EDGES_COMPONENT`] total), travel time and start fee.
    pub(crate) fn money_of_edges(&self, edges: f64, time_s: f64, start_fee: f64) -> f64 {
        start_fee + self.model.per_minute * time_s / 60.0 + edges
    }

    /// Turns the edge-accrued components of a result into reported money:
    /// the total, and with `breakdown` its parts, which sum to the total.
    /// `start_fee` is `None` for a part of a trip (a segment).
    pub(crate) fn finish_components(
        &self,
        components: &mut BTreeMap<String, f64>,
        time_s: f64,
        start_fee: Option<f64>,
    ) {
        let time = self.model.per_minute * time_s / 60.0;
        if self.model.breakdown {
            let Some(time_part) = components.get_mut(MONEY_TIME_COMPONENT) else {
                return;
            };
            *time_part += time;
            if let Some(start_fee) = start_fee {
                components.insert(MONEY_START_FEE_COMPONENT.to_string(), start_fee);
            }
            let total = components
                .iter()
                .filter(|(name, _)| {
                    is_edge_money_component(name) || *name == MONEY_START_FEE_COMPONENT
                })
                .map(|(_, value)| value)
                .sum::<f64>();
            components.insert(MONEY_COMPONENT.to_string(), total);
        } else if let Some(edges) = components.remove(MONEY_EDGES_COMPONENT) {
            components.insert(
                MONEY_COMPONENT.to_string(),
                start_fee.unwrap_or(0.0) + edges + time,
            );
        }
    }

    pub(crate) fn finish_route(&self, result: &mut RouteResult, origin: &LabeledPoint) {
        let start_fee = self.start_fee_at(origin.lon, origin.lat);
        let finish_segments = |segments: &mut Option<Vec<RouteSegment>>| {
            for segment in segments.iter_mut().flatten() {
                let time_s = segment.travel_time_s;
                self.finish_components(&mut segment.components, time_s, None);
            }
        };
        let time_s = result.summary.total_travel_time_s;
        self.finish_components(&mut result.summary.components, time_s, Some(start_fee));
        finish_segments(&mut result.segments);
        for alternative in &mut result.alternatives {
            let time_s = alternative.summary.total_travel_time_s;
            self.finish_components(&mut alternative.summary.components, time_s, Some(start_fee));
            finish_segments(&mut alternative.segments);
        }
    }

    fn finish_batch_alternatives(&self, alternatives: &mut [BatchAlternativeResult], fee: f64) {
        for alternative in alternatives {
            if let Some(time_s) = alternative.total_travel_time_s {
                self.finish_components(&mut alternative.components, time_s, Some(fee));
            }
        }
    }

    pub(crate) fn finish_od(&self, result: &mut OdResult, document: &OdPairsDocument) {
        let origins = document
            .pairs
            .iter()
            .map(|pair| (pair.pair_id.as_str(), &pair.origin))
            .collect::<rustc_hash::FxHashMap<_, _>>();
        for pair in &mut result.pairs {
            let (Some(time_s), Some(origin)) =
                (pair.total_travel_time_s, origins.get(pair.pair_id.as_str()))
            else {
                continue;
            };
            let start_fee = self.start_fee_at(origin.lon, origin.lat);
            self.finish_components(&mut pair.components, time_s, Some(start_fee));
            self.finish_batch_alternatives(&mut pair.alternatives, start_fee);
        }
    }

    /// Money of the legs of a multi-stop result. A trip is one hire: the
    /// start fee is due once, at `start`, and the legs report the money
    /// they accrue without it. Returns the start fee and the total.
    pub(crate) fn finish_legs(&self, legs: &mut [RouteResult], start: &LabeledPoint) -> (f64, f64) {
        let start_fee = self.start_fee_at(start.lon, start.lat);
        let mut total = start_fee;
        for leg in legs {
            let time_s = leg.summary.total_travel_time_s;
            self.finish_components(&mut leg.summary.components, time_s, None);
            for segment in leg.segments.iter_mut().flatten() {
                let time_s = segment.travel_time_s;
                self.finish_components(&mut segment.components, time_s, None);
            }
            total += leg
                .summary
                .components
                .get(MONEY_COMPONENT)
                .copied()
                .unwrap_or(0.0);
        }
        (start_fee, total)
    }

    pub(crate) fn finish_matrix(&self, result: &mut MatrixResult, origins: &PointSetDocument) {
        let fees = origins
            .points
            .iter()
            .map(|point| (point.id.as_str(), self.start_fee_at(point.lon, point.lat)))
            .collect::<rustc_hash::FxHashMap<_, _>>();
        for cell in &mut result.cells {
            let Some(time_s) = cell.total_travel_time_s else {
                continue;
            };
            let start_fee = fees.get(cell.origin_id.as_str()).copied().unwrap_or(0.0);
            self.finish_components(&mut cell.components, time_s, Some(start_fee));
            self.finish_batch_alternatives(&mut cell.alternatives, start_fee);
        }
    }
}

fn is_edge_money_component(name: &str) -> bool {
    matches!(
        name,
        MONEY_DISTANCE_COMPONENT | MONEY_TIME_COMPONENT | MONEY_TOLL_COMPONENT
    ) || name.starts_with(MONEY_ZONE_PREFIX)
}

/// The edges a zone affects, in ascending edge order. Candidates come from
/// the spatial index, so the work is proportional to the zone, not to the
/// network.
fn resolve_zone_edges(
    topology: &TopologyBundle,
    index: &EdgeSpatialIndex,
    zone: &ResolvedZone,
) -> Vec<ZoneEdge> {
    let bbox = zone.area.bbox();
    if !bbox.iter().all(|value| value.is_finite()) {
        return Vec::new();
    }
    let charges_entry = zone.charges_entry();
    index
        .edges_in_bbox(topology, bbox)
        .into_par_iter()
        .filter_map(|edge| {
            let (lon, lat) = edge_midpoint(topology, edge as usize);
            let inside = zone.rates_at(lon, lat);
            let entry_charge = if charges_entry {
                let routing = topology.routing_edge(edge as usize);
                let from = &topology.nodes[routing.from.0 as usize];
                let to = &topology.nodes[routing.to.0 as usize];
                match zone.rates_at(to.lon(), to.lat()) {
                    Some(rates) if zone.area.value_at(from.lon(), from.lat()).is_none() => {
                        rates.entry_charge
                    }
                    _ => 0.0,
                }
            } else {
                0.0
            };
            (inside.is_some() || entry_charge > 0.0).then_some(ZoneEdge {
                edge,
                inside,
                entry_charge,
            })
        })
        .collect()
}

/// Resolves `model` on the routable edges of `metrics` and derives the
/// metric that routes under it.
pub(crate) fn resolve_cost_model(
    topology: &TopologyBundle,
    metrics: &CompiledProfileBundle,
    index: &EdgeSpatialIndex,
    model: &CostModel,
) -> Result<CostModelPlan> {
    model.validate()?;
    let zones = model
        .zones
        .iter()
        .map(ResolvedZone::new)
        .collect::<Result<Vec<_>>>()?;
    let reserved = |name: &str| {
        name == MONEY_COMPONENT
            || name == MONEY_EDGES_COMPONENT
            || name == MONEY_START_FEE_COMPONENT
            || is_edge_money_component(name)
    };
    if let Some(component) = metrics
        .components
        .iter()
        .find(|component| reserved(&component.name))
    {
        bail!(
            "the profile component '{}' has a name that cost models reserve",
            component.name
        );
    }

    let edge_count = metrics.edge_metrics.len();
    let zone_edges = zones
        .iter()
        .map(|zone| resolve_zone_edges(topology, index, zone))
        .collect::<Vec<_>>();

    // Zone effects per edge. Every array costs one pass over the zone's
    // edges, not over the network.
    let mut cost_factor = vec![1.0_f64; edge_count];
    let mut fare_factor = vec![1.0_f64; edge_count];
    let mut has_cost_factor = false;
    for edges in &zone_edges {
        for zone_edge in edges {
            if let Some(rates) = zone_edge.inside {
                cost_factor[zone_edge.edge as usize] *= rates.cost_factor;
                fare_factor[zone_edge.edge as usize] *= rates.fare_factor;
                has_cost_factor |= rates.cost_factor != 1.0;
            }
        }
    }
    let edge = |edge_index: usize| {
        let metric = &metrics.edge_metrics[edge_index];
        let km = f64::from(topology.routing_edge(edge_index).length_m) / 1000.0;
        let minutes = metric.travel_time_s().unwrap_or(0.0) / 60.0;
        (metric.generalized_cost(), km, minutes)
    };
    // Surcharges and entry charges per zone that has any, and their sum.
    let mut zone_total = vec![0.0_f64; edge_count];
    let zone_money = zones
        .iter()
        .zip(&zone_edges)
        .map(|(zone, edges)| {
            zone.has_charges().then(|| {
                let mut money = model.breakdown.then(|| vec![0.0_f32; edge_count]);
                for zone_edge in edges {
                    let (Some(_), km, minutes) = edge(zone_edge.edge as usize) else {
                        continue;
                    };
                    let charge = zone_edge
                        .inside
                        .map_or(0.0, |rates| rates.per_km * km + rates.per_minute * minutes)
                        + zone_edge.entry_charge;
                    zone_total[zone_edge.edge as usize] += charge;
                    if let Some(money) = money.as_mut() {
                        money[zone_edge.edge as usize] = charge as f32;
                    }
                }
                money
            })
        })
        .collect::<Vec<_>>();

    // Money of one edge by part: distance, the zone-scaled share of the
    // time charge, tolls. The base per-minute charge is left out of the
    // components: results add it from the total travel time, which includes
    // turn and signal delays.
    let has_toll = model.toll_per_km > 0.0;
    let parts = |edge_index: usize, km: f64, minutes: f64| {
        let factor = fare_factor[edge_index];
        let toll = if has_toll && topology.edge_profile(edge_index).is_toll {
            model.toll_per_km * km
        } else {
            0.0
        };
        (
            model.per_km * km * factor,
            model.per_minute * minutes * (factor - 1.0),
            toll,
        )
    };
    let edge_money = |edge_index: usize, km: f64, minutes: f64| {
        let (distance, time, toll) = parts(edge_index, km, minutes);
        distance + time + toll + zone_total[edge_index]
    };

    let (time_weight, money_weight) = match model.optimize {
        CostObjective::Fastest => (1.0, 0.0),
        CostObjective::Generalized => (
            1.0,
            3600.0 / model.value_of_time_per_hour.expect("validated"),
        ),
        CostObjective::Cheapest => {
            // Hierarchy weights are fixed-point in the objective's unit.
            // Scale money so that the network costs as much as it does
            // under the profile and rounding stays as fine as there.
            let (cost, money) = (0..edge_count)
                .into_par_iter()
                .filter_map(|edge_index| {
                    let (cost, km, minutes) = edge(edge_index);
                    Some((
                        cost?,
                        edge_money(edge_index, km, minutes) + model.per_minute * minutes,
                    ))
                })
                .reduce(
                    || (0.0, 0.0),
                    |left, right| (left.0 + right.0, left.1 + right.1),
                );
            ensure!(
                money > 0.0,
                "cost_model optimize 'cheapest' needs a rate that charges the network (per_km, per_minute, toll_per_km or a zone charge)"
            );
            (0.0, if cost > 0.0 { cost / money } else { 1.0 })
        }
    };

    let base_time_weight = metrics.turn_costs.cost_time_weight;
    let turn_time_weight = time_weight * base_time_weight + money_weight * model.per_minute / 60.0;
    let objective_changed = has_cost_factor || model.optimize != CostObjective::Fastest;
    let mut derived = metrics.clone();

    // One pass over the network: the objective and the money columns.
    let column = || vec![0.0_f32; edge_count];
    let mut first = column();
    let (mut time_column, mut toll_column) = if model.breakdown {
        (column(), if has_toll { column() } else { Vec::new() })
    } else {
        (Vec::new(), Vec::new())
    };
    let mut min_cost_scale = derived
        .edge_metrics
        .par_iter_mut()
        .zip(first.par_iter_mut())
        .enumerate()
        .with_min_len(4096)
        .map(|(edge_index, (metric, first))| {
            let (Some(cost), km, minutes) = edge(edge_index) else {
                return f64::INFINITY;
            };
            let (distance, time, toll) = parts(edge_index, km, minutes);
            let money = distance + time + toll + zone_total[edge_index];
            // The distance part with a breakdown, the total without.
            *first = if model.breakdown { distance } else { money } as f32;
            if !objective_changed {
                return f64::INFINITY;
            }
            let objective = cost_factor[edge_index]
                * (time_weight * cost + money_weight * (money + model.per_minute * minutes));
            metric.set_generalized_cost(Some(objective));
            if cost > 0.0 {
                objective / cost
            } else {
                f64::INFINITY
            }
        })
        .reduce(|| f64::INFINITY, f64::min);
    if model.breakdown {
        let fill = |column: &mut [f32], part: fn((f64, f64, f64)) -> f64| {
            column
                .par_iter_mut()
                .enumerate()
                .with_min_len(4096)
                .for_each(|(edge_index, value)| {
                    if let (Some(_), km, minutes) = edge(edge_index) {
                        *value = part(parts(edge_index, km, minutes)) as f32;
                    }
                });
        };
        fill(&mut time_column, |parts| parts.1);
        if has_toll {
            fill(&mut toll_column, |parts| parts.2);
        }
    }
    if objective_changed {
        if base_time_weight > 0.0 {
            min_cost_scale = min_cost_scale.min(turn_time_weight / base_time_weight);
        }
        derived.turn_costs.cost_time_weight = turn_time_weight;
        if let Some(acceleration) = derived.acceleration.as_mut() {
            // Travel times and distances are unchanged: only the cost
            // weights are customized again.
            acceleration.upward_weight = Default::default();
            acceleration.downward_weight = Default::default();
            acceleration.cost_weights_overflow = None;
        }
    }
    if !min_cost_scale.is_finite() {
        min_cost_scale = 1.0;
    }

    let component = |name: String, values: Vec<f32>| CompiledCostComponent {
        name,
        weight: 0.0,
        edge_values: values.into(),
        scales_with_travel_time: false,
        overlay_name: None,
        invert_overlay: false,
    };
    if model.breakdown {
        derived
            .components
            .push(component(MONEY_DISTANCE_COMPONENT.to_string(), first));
        derived
            .components
            .push(component(MONEY_TIME_COMPONENT.to_string(), time_column));
        if has_toll {
            derived
                .components
                .push(component(MONEY_TOLL_COMPONENT.to_string(), toll_column));
        }
        for (zone, money) in zones.iter().zip(zone_money) {
            if let Some(Some(money)) = money {
                derived
                    .components
                    .push(component(format!("{MONEY_ZONE_PREFIX}{}", zone.id), money));
            }
        }
    } else {
        derived
            .components
            .push(component(MONEY_EDGES_COMPONENT.to_string(), first));
    }
    derived.metric_key = netweevil_core::fresh_metric_key();

    Ok(CostModelPlan {
        resolved: ResolvedCostModel {
            model: model.clone(),
            zone_edge_counts: zone_edges
                .iter()
                .map(|edges| edges.iter().filter(|edge| edge.inside.is_some()).count())
                .collect(),
            zones,
            time_weight,
            money_weight,
            min_cost_scale,
            impedance_scale: 1.0,
        },
        metrics: derived,
    })
}

impl ResolvedCostModel {
    /// Objective units per unit of the profile's generalized cost.
    pub fn time_weight(&self) -> f64 {
        self.time_weight
    }
}
