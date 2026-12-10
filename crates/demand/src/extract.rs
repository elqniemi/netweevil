//! Layers from OSM PBF extracts and Overture GeoParquet: presets and tag
//! filters select features, a weight rule turns each into a number.

use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail};
use netweevil_ingest::{OsmFeatureGeometry, OsmFeatureQuery, OsmTagFilter, scan_osm_features};
use rayon::prelude::*;
use serde_json::Value;

use crate::geometry::PolygonIndex;
use crate::read::{osm_polygons, parquet_files};
use crate::{Geometry, Polygon};

/// Ready-made layers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Preset {
    Residential,
    Activity,
    Schools,
    Healthcare,
    Retail,
    Parking,
    Charging,
    Parks,
    Green,
    Water,
    Landuse,
    Pedestrian,
    LowEmission,
}

/// Which geometries a layer keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    /// Points, lines (at their mean position) and areas.
    Any,
    /// Areas only, for environment layers and zones.
    Areas,
}

/// How a feature becomes a number.
#[derive(Debug, Clone, PartialEq)]
pub enum WeightRule {
    /// 1 per feature.
    Count,
    /// Area in square metres; points and lines weigh 0.
    Area,
    /// Footprint area times levels.
    FloorArea,
    /// Residential floor area of buildings; residential land without
    /// buildings as a fallback.
    Residential,
    /// Floor area of non-residential buildings, plus a fixed floor area
    /// for each POI outside them.
    Activity,
    /// The numeric value of a tag; features without it weigh 1.
    Tag(String),
}

impl WeightRule {
    /// Parses `count`, `area`, `floor-area` or `tag:KEY`.
    pub fn parse(text: &str) -> Result<Self> {
        Ok(match text.trim() {
            "count" => Self::Count,
            "area" => Self::Area,
            "floor-area" | "floor_area" => Self::FloorArea,
            other => match other.strip_prefix("tag:") {
                Some(key) if !key.trim().is_empty() => Self::Tag(key.trim().to_string()),
                _ => bail!("unknown weight '{other}'; use count, area, floor-area or tag:KEY"),
            },
        })
    }
}

/// One layer to extract.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerSpec {
    /// Layer name: the cell-layer column and the `layer` of each row.
    pub name: String,
    /// A feature belongs to the layer when it matches any filter.
    pub filters: Vec<OsmTagFilter>,
    pub weight: WeightRule,
    pub shape: Shape,
}

fn filters(texts: &[&str]) -> Vec<OsmTagFilter> {
    texts
        .iter()
        .map(|text| OsmTagFilter::parse(text).expect("preset filters are valid"))
        .collect()
}

/// Building values treated as homes.
const RESIDENTIAL_BUILDINGS: &[&str] = &[
    "residential",
    "house",
    "detached",
    "semidetached_house",
    "terrace",
    "apartments",
    "bungalow",
    "dormitory",
    "farm",
    "houseboat",
    "static_caravan",
    "cabin",
    "duplex",
    "townhouse",
];

/// Building values treated as workplaces and destinations.
const ACTIVITY_BUILDINGS: &[&str] = &[
    "commercial",
    "retail",
    "office",
    "industrial",
    "warehouse",
    "supermarket",
    "kiosk",
    "school",
    "kindergarten",
    "university",
    "college",
    "hospital",
    "public",
    "civic",
    "government",
    "hotel",
    "train_station",
    "transportation",
    "sports_hall",
    "sports_centre",
    "manufacture",
    "fire_station",
    "service",
];

/// Keys of tags that mark a POI or a non-residential use.
const ACTIVITY_KEYS: &[&str] = &[
    "amenity",
    "shop",
    "office",
    "craft",
    "healthcare",
    "tourism",
    "overture:category",
];

/// `amenity` values that are street furniture, not destinations.
const MINOR_AMENITIES: &[&str] = &[
    "bench",
    "waste_basket",
    "waste_disposal",
    "recycling",
    "bicycle_parking",
    "motorcycle_parking",
    "parking",
    "parking_space",
    "parking_entrance",
    "post_box",
    "vending_machine",
    "telephone",
    "drinking_water",
    "toilets",
    "shelter",
    "fountain",
    "clock",
    "hunting_stand",
    "bbq",
    "grit_bin",
    "charging_station",
    "loading_dock",
    "letter_box",
];

impl Preset {
    pub const ALL: [Preset; 13] = [
        Preset::Residential,
        Preset::Activity,
        Preset::Schools,
        Preset::Healthcare,
        Preset::Retail,
        Preset::Parking,
        Preset::Charging,
        Preset::Parks,
        Preset::Green,
        Preset::Water,
        Preset::Landuse,
        Preset::Pedestrian,
        Preset::LowEmission,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Preset::Residential => "residential",
            Preset::Activity => "activity",
            Preset::Schools => "schools",
            Preset::Healthcare => "healthcare",
            Preset::Retail => "retail",
            Preset::Parking => "parking",
            Preset::Charging => "charging",
            Preset::Parks => "parks",
            Preset::Green => "green",
            Preset::Water => "water",
            Preset::Landuse => "landuse",
            Preset::Pedestrian => "pedestrian",
            Preset::LowEmission => "low_emission",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Preset::Residential => {
                "Residential floor area (m2) of buildings; residential land without buildings as a fallback"
            }
            Preset::Activity => {
                "Floor area (m2) of non-residential buildings plus a fixed area per POI (amenity, shop, office, craft, healthcare, tourism)"
            }
            Preset::Schools => "Schools, kindergartens, colleges and universities, 1 per site",
            Preset::Healthcare => {
                "Hospitals, clinics, doctors, dentists and pharmacies, 1 per site"
            }
            Preset::Retail => "Supermarkets, convenience and department stores, malls, 1 per site",
            Preset::Parking => "Car parks, 1 per site",
            Preset::Charging => "Charging stations, 1 per site",
            Preset::Parks => "Parks, gardens, playgrounds and nature reserves, area (m2)",
            Preset::Green => "Forest, grass, meadow, heath and other green land, area (m2)",
            Preset::Water => "Water bodies, area (m2)",
            Preset::Landuse => "All landuse polygons, area (m2), with the landuse value as class",
            Preset::Pedestrian => "Pedestrian areas and squares, area (m2)",
            Preset::LowEmission => "Low-emission zones, area (m2)",
        }
    }

    pub fn parse(text: &str) -> Result<Self> {
        let text = text.trim().replace('-', "_");
        Self::ALL
            .into_iter()
            .find(|preset| preset.name() == text)
            .with_context(|| {
                format!(
                    "unknown preset '{text}'; use one of {}",
                    Self::ALL.map(Preset::name).join(", ")
                )
            })
    }

    pub fn spec(self) -> LayerSpec {
        let (filter_texts, weight, shape): (&[&str], _, _) = match self {
            Preset::Residential => (
                &["building", "landuse=residential"],
                WeightRule::Residential,
                Shape::Any,
            ),
            Preset::Activity => (
                &[
                    "building",
                    "amenity",
                    "shop",
                    "office",
                    "craft",
                    "healthcare",
                    "tourism",
                    "overture:category",
                ],
                WeightRule::Activity,
                Shape::Any,
            ),
            Preset::Schools => (
                &[
                    "amenity=school,kindergarten,college,university",
                    "overture:category=school,elementary_school,middle_school,high_school,preschool,kindergarten,college_university,private_school,public_school",
                ],
                WeightRule::Count,
                Shape::Any,
            ),
            Preset::Healthcare => (
                &[
                    "amenity=hospital,clinic,doctors,dentist,pharmacy",
                    "healthcare=hospital,clinic,doctor,dentist,pharmacy,centre",
                    "overture:category=hospital,doctor,dentist,pharmacy,medical_center,urgent_care_clinic,family_practice,general_dentistry",
                ],
                WeightRule::Count,
                Shape::Any,
            ),
            Preset::Retail => (
                &[
                    "shop=supermarket,convenience,department_store,mall,general,variety_store",
                    "overture:category=supermarket,grocery_store,convenience_store,department_store,shopping_center",
                ],
                WeightRule::Count,
                Shape::Any,
            ),
            Preset::Parking => (
                &["amenity=parking", "overture:category=parking"],
                WeightRule::Count,
                Shape::Any,
            ),
            Preset::Charging => (
                &[
                    "amenity=charging_station",
                    "overture:category=ev_charging_station",
                ],
                WeightRule::Count,
                Shape::Any,
            ),
            Preset::Parks => (
                &[
                    "leisure=park,garden,playground,nature_reserve",
                    "landuse=recreation_ground,village_green",
                ],
                WeightRule::Area,
                Shape::Areas,
            ),
            Preset::Green => (
                &[
                    "landuse=forest,grass,meadow,orchard,allotments,village_green,recreation_ground",
                    "natural=wood,scrub,heath,grassland,wetland",
                    "leisure=park,garden,nature_reserve",
                ],
                WeightRule::Area,
                Shape::Areas,
            ),
            Preset::Water => (
                &[
                    "natural=water",
                    "waterway=riverbank,dock",
                    "landuse=reservoir,basin",
                ],
                WeightRule::Area,
                Shape::Areas,
            ),
            Preset::Landuse => (&["landuse"], WeightRule::Area, Shape::Areas),
            Preset::Pedestrian => (
                &[
                    "highway=pedestrian",
                    "area:highway=pedestrian",
                    "place=square",
                ],
                WeightRule::Area,
                Shape::Areas,
            ),
            Preset::LowEmission => (
                &["boundary=low_emission_zone"],
                WeightRule::Area,
                Shape::Areas,
            ),
        };
        LayerSpec {
            name: self.name().to_string(),
            filters: filters(filter_texts),
            weight,
            shape,
        }
    }
}

/// Parameters of the building and POI weights.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractOptions {
    /// Levels of a building without `building:levels` or `height`.
    /// Apartments default to three times this.
    pub default_levels: f64,
    /// Storey height that converts `height` into levels.
    pub level_height_m: f64,
    /// Smaller buildings, such as sheds, are left out.
    pub min_building_area_m2: f64,
    /// Share of the floor area of a `building=yes` without a
    /// non-residential tag that counts as residential.
    pub unknown_building_share: f64,
    /// Floor area that one POI outside an activity building adds.
    pub poi_floor_area_m2: f64,
    /// Floor area per square metre of residential land without buildings.
    pub landuse_floor_ratio: f64,
}

impl Default for ExtractOptions {
    fn default() -> Self {
        Self {
            default_levels: 1.0,
            level_height_m: 3.0,
            min_building_area_m2: 20.0,
            unknown_building_share: 0.5,
            poi_floor_area_m2: 100.0,
            landuse_floor_ratio: 0.3,
        }
    }
}

/// One feature of one layer.
#[derive(Debug, Clone, PartialEq)]
pub struct ExtractedFeature {
    /// Index of the layer in the request.
    pub layer: usize,
    /// `way/123`, `node/5`, `relation/9` or `overture:<id>`.
    pub id: String,
    /// The value of the tag that selected the feature, such as `house`,
    /// `school` or `park`.
    pub class: String,
    pub name: Option<String>,
    pub geometry: Geometry,
    pub weight: f64,
    /// Footprint times levels, for buildings.
    pub floor_area_m2: Option<f64>,
    pub levels: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExtractReport {
    /// Features read from the source that matched any layer.
    pub source_features: usize,
    /// Per layer: name, feature count and weight total.
    pub layers: Vec<(String, usize, f64)>,
    /// Multipolygons left out because a member is missing from the extract.
    pub incomplete_relations: usize,
    pub read_seconds: f64,
    pub total_seconds: f64,
}

/// A source feature with its tags.
struct Tagged {
    id: String,
    tags: Vec<(String, String)>,
    geometry: Geometry,
}

impl Tagged {
    fn tag(&self, key: &str) -> Option<&str> {
        self.tags
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, value)| value.as_str())
    }

    fn matches(&self, filter: &OsmTagFilter) -> bool {
        filter.matches(self.tag(&filter.key))
    }
}

/// Reads `source` (an OSM `.pbf`, or Overture GeoParquet files or a
/// directory of them) once and extracts every layer.
pub fn extract(
    source: &Path,
    layers: &[LayerSpec],
    options: &ExtractOptions,
) -> Result<(Vec<ExtractedFeature>, ExtractReport)> {
    if layers.is_empty() {
        bail!("at least one preset or tag filter is required");
    }
    let started = Instant::now();
    let is_pbf = source
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.to_ascii_lowercase().ends_with(".pbf"));
    let mut report = ExtractReport::default();
    let tagged = if is_pbf {
        let mut keep = [
            "name",
            "building",
            "building:levels",
            "height",
            "landuse",
            "area",
        ]
        .iter()
        .chain(ACTIVITY_KEYS)
        .map(|key| key.to_string())
        .collect::<Vec<_>>();
        for layer in layers {
            if let WeightRule::Tag(key) = &layer.weight {
                keep.push(key.clone());
            }
        }
        let query = OsmFeatureQuery {
            filters: layers
                .iter()
                .flat_map(|layer| layer.filters.iter().cloned())
                .filter(|filter| !filter.key.starts_with("overture:"))
                .collect(),
            keep_tags: keep,
        };
        let scan = scan_osm_features(source, &query)?;
        report.incomplete_relations = scan.incomplete_relations.len();
        scan.features
            .into_par_iter()
            .map(|feature| Tagged {
                id: feature.id,
                tags: feature.tags,
                geometry: match feature.geometry {
                    OsmFeatureGeometry::Point(lon, lat) => Geometry::Points(vec![[lon, lat]]),
                    OsmFeatureGeometry::Line(line) => {
                        Geometry::Line(line.into_iter().map(|(x, y)| [x, y]).collect())
                    }
                    OsmFeatureGeometry::Area { outer, inner } => {
                        Geometry::Polygons(osm_polygons(outer, inner))
                    }
                },
            })
            .collect::<Vec<_>>()
    } else {
        read_overture(source, layers)?
    };
    report.read_seconds = started.elapsed().as_secs_f64();
    report.source_features = tagged.len();

    let extracted = build_layers(&tagged, layers, options, &mut report);
    report.total_seconds = started.elapsed().as_secs_f64();
    Ok((extracted, report))
}

fn build_layers(
    tagged: &[Tagged],
    layers: &[LayerSpec],
    options: &ExtractOptions,
    report: &mut ExtractReport,
) -> Vec<ExtractedFeature> {
    let mut extracted = Vec::new();
    for (index, layer) in layers.iter().enumerate() {
        let mut features = tagged
            .par_iter()
            .filter(|feature| layer.filters.iter().any(|filter| feature.matches(filter)))
            .filter_map(|feature| classify(index, layer, feature, options))
            .collect::<Vec<_>>();
        match layer.weight {
            WeightRule::Residential => apply_residential_fallback(&mut features),
            WeightRule::Activity => drop_pois_inside_buildings(&mut features),
            _ => {}
        }
        features.retain(|(feature, _)| feature.weight > 0.0 || layer.weight == WeightRule::Area);
        report.layers.push((
            layer.name.clone(),
            features.len(),
            features.iter().map(|(feature, _)| feature.weight).sum(),
        ));
        extracted.extend(features.into_iter().map(|(feature, _)| feature));
    }
    extracted
}

/// What a feature is within its layer, beyond its weight.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Role {
    Plain,
    /// A building counted in the layer.
    Building,
    /// Residential land waiting for the fallback check.
    LanduseFallback,
    /// A POI that a building of the layer may already count.
    Poi,
}

fn first_number(text: &str) -> Option<f64> {
    let text = text.trim();
    let end = text
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(text.len());
    text[..end]
        .parse::<f64>()
        .ok()
        .filter(|value| value.is_finite() && *value > 0.0)
}

fn building_levels(feature: &Tagged, options: &ExtractOptions) -> f64 {
    if let Some(levels) = feature.tag("building:levels").and_then(first_number) {
        return levels;
    }
    if let Some(height) = feature.tag("height").and_then(first_number) {
        return (height / options.level_height_m).round().max(1.0);
    }
    match feature.tag("building") {
        Some("apartments") => options.default_levels * 3.0,
        _ => options.default_levels,
    }
}

fn has_activity_tag(feature: &Tagged) -> bool {
    ACTIVITY_KEYS.iter().any(|key| {
        feature.tag(key).is_some_and(|value| {
            value != "no" && !(*key == "amenity" && MINOR_AMENITIES.contains(&value))
        })
    })
}

fn classify(
    layer_index: usize,
    layer: &LayerSpec,
    feature: &Tagged,
    options: &ExtractOptions,
) -> Option<(ExtractedFeature, Role)> {
    let geometry = match (&feature.geometry, layer.shape) {
        (Geometry::Polygons(_), _) => feature.geometry.clone(),
        (_, Shape::Areas) => return None,
        (Geometry::Line(line), Shape::Any) => {
            Geometry::Points(vec![crate::geometry::vertex_mean(line)])
        }
        (Geometry::Points(_), Shape::Any) => feature.geometry.clone(),
    };
    if geometry.is_empty() {
        return None;
    }
    let class = layer
        .filters
        .iter()
        .find(|filter| feature.matches(filter))
        .and_then(|filter| feature.tag(&filter.key))
        .unwrap_or_default()
        .to_string();
    let area = geometry.area_m2();
    let building = feature.tag("building").filter(|value| *value != "no");
    let mut floor_area = None;
    let mut levels = None;
    let mut role = Role::Plain;
    let floor = |levels_out: &mut Option<f64>| {
        let count = building_levels(feature, options);
        *levels_out = Some(count);
        area * count
    };
    let weight = match &layer.weight {
        WeightRule::Count => 1.0,
        WeightRule::Area => area,
        WeightRule::FloorArea => {
            let value = floor(&mut levels);
            floor_area = Some(value);
            value
        }
        WeightRule::Tag(key) => feature.tag(key).and_then(first_number).unwrap_or(1.0),
        WeightRule::Residential => match building {
            Some(kind) => {
                let share = if RESIDENTIAL_BUILDINGS.contains(&kind) {
                    1.0
                } else if kind == "yes" && !has_activity_tag(feature) {
                    options.unknown_building_share
                } else {
                    0.0
                };
                if share <= 0.0 || area < options.min_building_area_m2 {
                    return None;
                }
                let value = floor(&mut levels);
                floor_area = Some(value);
                role = Role::Building;
                value * share
            }
            None if feature.tag("landuse") == Some("residential") && area > 0.0 => {
                role = Role::LanduseFallback;
                area * options.landuse_floor_ratio
            }
            None => return None,
        },
        WeightRule::Activity => match building {
            Some(kind)
                if ACTIVITY_BUILDINGS.contains(&kind)
                    || (kind == "yes" && has_activity_tag(feature)) =>
            {
                if area < options.min_building_area_m2 {
                    return None;
                }
                let value = floor(&mut levels);
                floor_area = Some(value);
                role = Role::Building;
                value
            }
            Some(_) if !has_activity_tag(feature) => return None,
            _ if has_activity_tag(feature) => {
                role = Role::Poi;
                options.poi_floor_area_m2
            }
            _ => return None,
        },
    };
    let class = match role {
        Role::Building => building.unwrap_or_default().to_string(),
        Role::Poi => ACTIVITY_KEYS
            .iter()
            .find_map(|key| feature.tag(key))
            .unwrap_or_default()
            .to_string(),
        Role::LanduseFallback => "landuse".to_string(),
        Role::Plain => class,
    };
    Some((
        ExtractedFeature {
            layer: layer_index,
            id: feature.id.clone(),
            class,
            name: feature.tag("name").map(str::to_string),
            geometry,
            weight,
            floor_area_m2: floor_area,
            levels,
        },
        role,
    ))
}

fn polygons_of(feature: &ExtractedFeature) -> &[Polygon] {
    match &feature.geometry {
        Geometry::Polygons(polygons) => polygons,
        _ => &[],
    }
}

/// Keeps residential land only where no residential building lies.
fn apply_residential_fallback(features: &mut Vec<(ExtractedFeature, Role)>) {
    let land = features
        .iter()
        .enumerate()
        .filter(|(_, (_, role))| *role == Role::LanduseFallback)
        .flat_map(|(index, (feature, _))| polygons_of(feature).iter().map(move |p| (index, p)))
        .collect::<Vec<_>>();
    if land.is_empty() {
        return;
    }
    let index = PolygonIndex::new(land);
    let covered = features
        .par_iter()
        .filter(|(_, role)| *role == Role::Building)
        .filter_map(|(feature, _)| index.find(feature.geometry.representative_point()?))
        .collect::<rustc_hash::FxHashSet<_>>();
    let mut position = 0;
    features.retain(|_| {
        let keep = !covered.contains(&position);
        position += 1;
        keep
    });
}

/// Drops POIs inside a building that the layer counts already.
fn drop_pois_inside_buildings(features: &mut Vec<(ExtractedFeature, Role)>) {
    let buildings = features
        .iter()
        .enumerate()
        .filter(|(_, (_, role))| *role == Role::Building)
        .flat_map(|(index, (feature, _))| polygons_of(feature).iter().map(move |p| (index, p)))
        .collect::<Vec<_>>();
    if buildings.is_empty() {
        return;
    }
    let index = PolygonIndex::new(buildings);
    let inside = features
        .par_iter()
        .map(|(feature, role)| {
            *role == Role::Poi
                && feature
                    .geometry
                    .representative_point()
                    .and_then(|point| index.find(point))
                    .is_some()
        })
        .collect::<Vec<_>>();
    let mut position = 0;
    features.retain(|_| {
        let keep = !inside[position];
        position += 1;
        keep
    });
}

// --- Overture -----------------------------------------------------------------

/// The Overture theme type of a file, from its `type=` partition or its
/// columns.
fn overture_type(path: &Path, columns: &serde_json::Map<String, Value>) -> &'static str {
    let text = path.to_string_lossy();
    for kind in [
        "building_part",
        "building",
        "place",
        "land_use",
        "water",
        "land",
    ] {
        if text.contains(&format!("type={kind}/")) || text.contains(&format!("type={kind}\\")) {
            return kind;
        }
    }
    if columns.contains_key("categories.primary") {
        "place"
    } else if columns.contains_key("num_floors")
        || columns.contains_key("roof_shape")
        || columns.contains_key("has_parts")
    {
        "building"
    } else {
        "other"
    }
}

fn text_of(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        Value::Bool(flag) => Some(flag.to_string()),
        _ => None,
    }
}

/// Reads Overture buildings, places, land use and water as tagged features.
/// Each row keeps its scalar columns as tags and gets OSM-style aliases:
/// `building`, `building:levels`, `height` and `name` for buildings,
/// `overture:category` for places, `landuse` (and `leisure=park`,
/// `area:highway=pedestrian`) for land use, `natural=water` for water.
fn read_overture(source: &Path, layers: &[LayerSpec]) -> Result<Vec<Tagged>> {
    let mut features = Vec::new();
    for file in parquet_files(source)? {
        crate::read::geoparquet_rows(&file, |geometry, properties| {
            let Some(geometry) = geometry else {
                return Ok(());
            };
            let kind = overture_type(&file, &properties);
            let get = |key: &str| properties.get(key).and_then(text_of);
            let mut tags = properties
                .iter()
                .filter_map(|(key, value)| Some((key.clone(), text_of(value)?)))
                .collect::<Vec<_>>();
            let mut alias = |key: &str, value: Option<String>| {
                if let Some(value) = value {
                    tags.push((key.to_string(), value));
                }
            };
            alias("name", get("names.primary"));
            match kind {
                "building" | "building_part" => {
                    alias(
                        "building",
                        Some(
                            get("class")
                                .or_else(|| get("subtype"))
                                .unwrap_or("yes".into()),
                        ),
                    );
                    alias("building:levels", get("num_floors"));
                }
                "place" => alias("overture:category", get("categories.primary")),
                "land_use" => {
                    alias("landuse", get("class"));
                    let subtype = get("subtype");
                    if subtype.as_deref() == Some("park") || get("class").as_deref() == Some("park")
                    {
                        alias("leisure", Some("park".into()));
                    }
                    if subtype.as_deref() == Some("pedestrian") {
                        alias("area:highway", Some("pedestrian".into()));
                    }
                }
                "water" => alias("natural", Some("water".into())),
                "land" => alias("natural", get("class")),
                _ => {}
            }
            let feature = Tagged {
                id: format!(
                    "overture:{}",
                    get("id").unwrap_or_else(|| features.len().to_string())
                ),
                tags,
                geometry,
            };
            if layers
                .iter()
                .any(|layer| layer.filters.iter().any(|filter| feature.matches(filter)))
            {
                features.push(feature);
            }
            Ok(())
        })
        .with_context(|| format!("reading Overture file {}", file.display()))?;
    }
    Ok(features)
}

// --- Outputs ------------------------------------------------------------------

impl ExtractedFeature {
    fn properties(&self, layer: &str) -> serde_json::Map<String, Value> {
        let mut properties = serde_json::Map::new();
        properties.insert("layer".into(), Value::String(layer.to_string()));
        properties.insert("class".into(), Value::String(self.class.clone()));
        if let Some(name) = &self.name {
            properties.insert("name".into(), Value::String(name.clone()));
        }
        if let Some(floor) = self.floor_area_m2 {
            properties.insert("floor_area_m2".into(), serde_json::json!(round2(floor)));
        }
        if let Some(levels) = self.levels {
            properties.insert("levels".into(), serde_json::json!(levels));
        }
        properties
    }

    /// The feature with `layer`, `class`, `name`, `weight` and the building
    /// values as properties.
    pub fn to_feature(&self, layer: &str) -> crate::Feature {
        let mut properties = self.properties(layer);
        properties.insert("weight".into(), serde_json::json!(self.weight));
        crate::Feature {
            id: self.id.clone(),
            geometry: self.geometry.clone(),
            properties,
        }
    }
}

fn round2(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

/// Weighted points of extracted features. Areas become their centroid;
/// with `split`, areas of floor-area and area layers larger than two cells
/// of that resolution become the centres of the cells they overlap, each
/// with its area share, so large residential land is not one point.
pub fn extracted_points(
    features: &[ExtractedFeature],
    layers: &[LayerSpec],
    split: Option<h3o::Resolution>,
) -> Vec<crate::WeightedPoint> {
    features
        .par_iter()
        .flat_map_iter(|feature| {
            let layer = &layers[feature.layer];
            let properties = feature.properties(&layer.name);
            let splittable = !matches!(layer.weight, WeightRule::Count | WeightRule::Tag(_));
            let split_cells = split
                .filter(|resolution| {
                    splittable && feature.geometry.area_m2() > 2.0 * resolution.area_m2()
                })
                .map(|resolution| {
                    crate::distribute_to_cells(
                        [(&feature.geometry, feature.weight)],
                        resolution,
                        crate::CellMeasure::Value,
                    )
                });
            let points: Vec<crate::WeightedPoint> = match split_cells {
                Some(cells) => cells
                    .into_iter()
                    .map(|(cell, weight)| {
                        let [lon, lat] = netweevil_h3::cell_center(cell);
                        crate::WeightedPoint {
                            id: format!("{}@{cell}", feature.id),
                            lon,
                            lat,
                            weight,
                            properties: properties.clone(),
                        }
                    })
                    .collect(),
                None => feature
                    .geometry
                    .representative_point()
                    .map(|[lon, lat]| crate::WeightedPoint {
                        id: feature.id.clone(),
                        lon,
                        lat,
                        weight: feature.weight,
                        properties,
                    })
                    .into_iter()
                    .collect(),
            };
            points
        })
        .collect()
}

/// One row per cell with one column per layer. Areas split their weight
/// over the cells they overlap by area share; points add to their cell.
pub fn extracted_cells(
    features: &[ExtractedFeature],
    layer_count: usize,
    resolution: h3o::Resolution,
) -> Vec<crate::write::CellRow> {
    let mut rows = std::collections::BTreeMap::<h3o::CellIndex, Vec<Option<f64>>>::new();
    for layer in 0..layer_count {
        let cells = crate::distribute_to_cells(
            features
                .par_iter()
                .filter(|feature| feature.layer == layer)
                .map(|feature| (&feature.geometry, feature.weight))
                .collect::<Vec<_>>(),
            resolution,
            crate::CellMeasure::Value,
        );
        for (cell, value) in cells {
            let row = rows.entry(cell).or_insert_with(|| vec![None; layer_count]);
            row[layer] = Some(row[layer].unwrap_or(0.0) + value);
        }
    }
    rows.into_iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Polygon;

    /// A square of `side` metres with its south-west corner at a position
    /// in Groningen, `dx`/`dy` metres east and north of 6.56, 53.21.
    pub(crate) fn square(dx: f64, dy: f64, side: f64) -> Geometry {
        let lon = |x: f64| 6.56 + x / (111_195.0 * 53.21_f64.to_radians().cos());
        let lat = |y: f64| 53.21 + y / 111_195.0;
        Geometry::Polygons(vec![Polygon::new(
            vec![
                [lon(dx), lat(dy)],
                [lon(dx + side), lat(dy)],
                [lon(dx + side), lat(dy + side)],
                [lon(dx), lat(dy + side)],
            ],
            Vec::new(),
        )])
    }

    fn tagged(id: &str, tags: &[(&str, &str)], geometry: Geometry) -> Tagged {
        Tagged {
            id: id.into(),
            tags: tags
                .iter()
                .map(|(key, value)| (key.to_string(), value.to_string()))
                .collect(),
            geometry,
        }
    }

    fn point(dx: f64, dy: f64) -> Geometry {
        let Geometry::Polygons(polygons) = square(dx, dy, 0.0) else {
            unreachable!()
        };
        Geometry::Points(vec![polygons[0].exterior[0]])
    }

    fn run(features: &[Tagged], presets: &[Preset]) -> (Vec<ExtractedFeature>, ExtractReport) {
        let mut report = ExtractReport::default();
        let layers = presets
            .iter()
            .map(|preset| preset.spec())
            .collect::<Vec<_>>();
        let extracted = build_layers(features, &layers, &ExtractOptions::default(), &mut report);
        (extracted, report)
    }

    fn fixture() -> Vec<Tagged> {
        vec![
            // A 10 x 10 m house with two levels: 200 m2.
            tagged(
                "way/1",
                &[("building", "house"), ("building:levels", "2")],
                square(0.0, 0.0, 10.0),
            ),
            // Apartments, 20 x 20 m, 12 m high: four levels, 1600 m2.
            tagged(
                "way/2",
                &[("building", "apartments"), ("height", "12 m")],
                square(100.0, 0.0, 20.0),
            ),
            // An untagged building counts half: 10 x 10 m, one level, 50 m2.
            tagged("way/3", &[("building", "yes")], square(200.0, 0.0, 10.0)),
            // A shed below the minimum area.
            tagged("way/4", &[("building", "shed")], square(300.0, 0.0, 3.0)),
            // A 30 x 30 m office, three levels: 2700 m2 of activity.
            tagged(
                "way/5",
                &[("building", "office"), ("building:levels", "3")],
                square(400.0, 0.0, 30.0),
            ),
            // A shop inside the office, and a cafe outside any building.
            tagged("node/6", &[("shop", "bakery")], point(410.0, 10.0)),
            tagged(
                "node/7",
                &[("amenity", "cafe"), ("name", "Het Hoekje")],
                point(600.0, 600.0),
            ),
            // A bench is not a destination.
            tagged("node/8", &[("amenity", "bench")], point(650.0, 600.0)),
            // A school node and a school area.
            tagged("node/9", &[("amenity", "school")], point(700.0, 0.0)),
            tagged(
                "way/10",
                &[("amenity", "kindergarten")],
                square(800.0, 0.0, 40.0),
            ),
            // Residential land with the house inside, and empty residential land.
            tagged(
                "way/11",
                &[("landuse", "residential")],
                square(-50.0, -50.0, 400.0),
            ),
            tagged(
                "way/12",
                &[("landuse", "residential")],
                square(2000.0, 2000.0, 100.0),
            ),
            // A 100 x 100 m park and a charging point.
            tagged("way/13", &[("leisure", "park")], square(3000.0, 0.0, 100.0)),
            tagged(
                "node/14",
                &[("amenity", "charging_station")],
                point(3000.0, 500.0),
            ),
            tagged(
                "relation/15",
                &[("boundary", "low_emission_zone")],
                square(-1000.0, -1000.0, 3000.0),
            ),
        ]
    }

    fn weights(extracted: &[ExtractedFeature], layer: usize) -> Vec<(String, f64)> {
        extracted
            .iter()
            .filter(|feature| feature.layer == layer)
            .map(|feature| (feature.id.clone(), (feature.weight * 10.0).round() / 10.0))
            .collect()
    }

    #[test]
    fn residential_preset_weighs_floor_area() {
        let (extracted, report) = run(&fixture(), &[Preset::Residential]);
        // 100 x 100 m of empty residential land at a floor ratio of 0.3.
        let land = 100.0 * 100.0 * 0.3;
        let got = weights(&extracted, 0);
        let expected = [
            ("way/1", 200.0),
            ("way/2", 1600.0),
            ("way/3", 50.0),
            ("way/12", land),
        ];
        assert_eq!(got.len(), expected.len(), "{got:?}");
        for ((id, weight), (want_id, want)) in got.iter().zip(expected) {
            assert_eq!(id, want_id);
            assert!(
                (weight - want).abs() / want < 0.01,
                "{id}: {weight} vs {want}"
            );
        }
        assert_eq!(extracted[1].levels, Some(4.0));
        assert_eq!(extracted[1].class, "apartments");
        assert_eq!(report.layers[0].1, 4);
    }

    #[test]
    fn activity_preset_counts_buildings_and_pois_once() {
        let (extracted, _) = run(&fixture(), &[Preset::Activity]);
        let got = weights(&extracted, 0);
        let ids = got.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>();
        // The bakery is inside the office; the bench is no destination.
        assert_eq!(ids, ["way/5", "node/7", "node/9", "way/10"]);
        assert!((got[0].1 - 2700.0).abs() < 30.0);
        assert_eq!(got[1].1, 100.0);
        assert_eq!(extracted[1].name.as_deref(), Some("Het Hoekje"));
        assert_eq!(extracted[1].class, "cafe");
    }

    #[test]
    fn candidate_and_environment_presets() {
        let (extracted, report) = run(
            &fixture(),
            &[
                Preset::Schools,
                Preset::Charging,
                Preset::Parks,
                Preset::LowEmission,
            ],
        );
        assert_eq!(
            weights(&extracted, 0),
            [("node/9".into(), 1.0), ("way/10".into(), 1.0)]
        );
        assert_eq!(extracted[1].class, "kindergarten");
        assert_eq!(weights(&extracted, 1), [("node/14".into(), 1.0)]);
        let park = weights(&extracted, 2);
        assert_eq!(park.len(), 1);
        assert!((park[0].1 - 10_000.0).abs() < 100.0);
        assert_eq!(report.layers[3].1, 1);
        assert!(Preset::parse("low-emission").is_ok());
        assert!(Preset::parse("hospitals").is_err());
    }

    #[test]
    fn custom_filters_and_weight_rules() {
        let layer = LayerSpec {
            name: "parking".into(),
            filters: vec![OsmTagFilter::parse("amenity=parking").unwrap()],
            weight: WeightRule::parse("tag:capacity").unwrap(),
            shape: Shape::Any,
        };
        let features = [
            tagged(
                "node/1",
                &[("amenity", "parking"), ("capacity", "120")],
                point(0.0, 0.0),
            ),
            tagged("node/2", &[("amenity", "parking")], point(10.0, 0.0)),
            tagged(
                "node/3",
                &[("amenity", "parking"), ("capacity", "fee")],
                point(20.0, 0.0),
            ),
        ];
        let mut report = ExtractReport::default();
        let extracted = build_layers(&features, &[layer], &ExtractOptions::default(), &mut report);
        assert_eq!(
            extracted
                .iter()
                .map(|feature| feature.weight)
                .collect::<Vec<_>>(),
            [120.0, 1.0, 1.0]
        );
        assert!(WeightRule::parse("volume").is_err());
        assert!(WeightRule::parse("tag:").is_err());
    }

    #[test]
    fn splits_large_areas_into_cell_points_keeping_the_total() {
        let (extracted, _) = run(&fixture(), &[Preset::Residential]);
        let layers = [Preset::Residential.spec()];
        let resolution = h3o::Resolution::Eleven;
        let points = extracted_points(&extracted, &layers, Some(resolution));
        let total = extracted.iter().map(|feature| feature.weight).sum::<f64>();
        let split = points.iter().map(|point| point.weight).sum::<f64>();
        assert!((total - split).abs() < 1e-6 * total);
        assert!(
            points
                .iter()
                .filter(|point| point.id.starts_with("way/12@"))
                .count()
                >= 1
        );
        let cells = extracted_cells(&extracted, 1, h3o::Resolution::Nine);
        let in_cells = cells
            .iter()
            .map(|(_, values)| values[0].unwrap_or(0.0))
            .sum::<f64>();
        assert!((total - in_cells).abs() < 1e-6 * total);
    }
}
