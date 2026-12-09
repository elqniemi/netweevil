//! `netweevil demand`: demand, candidate-site and environment layers from
//! OSM, Overture and custom point and polygon data.

use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use clap::{Args, Subcommand};
use netweevil_demand::write::{
    self, CellRow, ZoneTarget, cell_zone, polygon_zones, store_layer, with_zones,
};
use netweevil_demand::{
    CellMeasure, DistributeOptions, Distributed, ExtractOptions, LayerSpec, Preset, ReadOptions,
    Shape, WeightRule, WeightedPoint, distribute, extract, extracted_cells, extracted_points,
    parse_named_number, read_features, targets_from_features,
};
use netweevil_h3::parse_resolution;
use netweevil_ingest::OsmTagFilter;
use netweevil_persist::WorkspacePaths;
use serde_json::Value;

#[derive(Subcommand, Debug)]
pub(crate) enum DemandCommand {
    /// List the presets of `demand extract`.
    Presets,
    /// Extract demand, candidate sites and environment layers from an OSM
    /// PBF or Overture GeoParquet in one read.
    Extract(DemandExtractArgs),
    /// Distribute the values of custom points or polygons onto H3 cells or
    /// onto points, keeping the total.
    Distribute(DemandDistributeArgs),
    /// Turn polygons into cost-model or simulation zones.
    Zones(DemandZonesArgs),
}

#[derive(Args, Debug)]
pub(crate) struct DemandExtractArgs {
    /// OSM `.osm.pbf` extract, or an Overture GeoParquet file or directory
    /// (buildings, places, base land use or water).
    source: PathBuf,
    /// A preset layer; repeat it for several layers. See `demand presets`.
    #[arg(long = "preset", value_name = "PRESET")]
    presets: Vec<String>,
    /// Tag filter `key` or `key=value1,value2` of a custom layer; repeat it.
    /// A feature that matches any filter belongs to the layer.
    #[arg(long = "filter", value_name = "TAG")]
    filters: Vec<String>,
    /// Name of the custom layer.
    #[arg(long, default_value = "custom", requires = "filters")]
    name: String,
    /// Weight of the custom layer: `count`, `area`, `floor-area` or
    /// `tag:KEY`.
    #[arg(long, default_value = "count", requires = "filters")]
    weight: String,
    /// Only areas in the custom layer, for zones and environment layers.
    #[arg(long, requires = "filters")]
    areas_only: bool,
    /// Weighted points (`.csv`, `.geojson` or `.json`): one per feature, at
    /// the centroid of areas, with `layer`, `class` and `name`. A path with
    /// `{layer}` writes one file per layer.
    #[arg(long)]
    out: Option<PathBuf>,
    /// The area features as GeoJSON polygons, for `demand zones` or QGIS.
    #[arg(long)]
    polygons_out: Option<PathBuf>,
    /// H3 resolution of `--cells-out` and `--layer`.
    #[arg(long)]
    resolution: Option<u8>,
    /// Cell table (`.csv`, `.geojson` or `.json`) with one column per layer.
    /// Areas split their weight over cells by area share.
    #[arg(long, requires = "resolution")]
    cells_out: Option<PathBuf>,
    /// Store the cells as columns of this cell layer, named after the
    /// layers.
    #[arg(long, requires = "resolution")]
    layer: Option<String>,
    /// Areas of weighted layers larger than two cells of this resolution
    /// become points at the cells they cover in `--out`. 0 keeps one point
    /// per area.
    #[arg(long, default_value_t = 10)]
    split_resolution: u8,
    /// Divides the weights of a layer by a floor area per unit, such as
    /// `residential=45` for 45 m2 per resident. Repeat it per layer.
    #[arg(long = "per", value_name = "LAYER=M2")]
    per: Vec<String>,
    /// Scales the weights of a layer to a known total, such as
    /// `residential=590000` residents. Repeat it per layer.
    #[arg(long = "total", value_name = "LAYER=TOTAL")]
    totals: Vec<String>,
    /// Levels of a building without `building:levels` or `height`.
    #[arg(long, default_value_t = 1.0)]
    default_levels: f64,
    /// Buildings with a smaller footprint (m2) are left out.
    #[arg(long, default_value_t = 20.0)]
    min_building_area: f64,
    /// Residential share of a `building=yes` without a non-residential tag.
    #[arg(long, default_value_t = 0.5)]
    unknown_building_share: f64,
    /// Floor area (m2) of one POI outside an activity building.
    #[arg(long, default_value_t = 100.0)]
    poi_floor_area: f64,
    /// Floor area per m2 of residential land without buildings.
    #[arg(long, default_value_t = 0.3)]
    landuse_floor_ratio: f64,
}

#[derive(Args, Debug)]
pub(crate) struct ReadArgs {
    /// CRS of the data, `EPSG:<code>` or a `+proj=` definition. GeoPackage
    /// layers default to their own CRS, other files to WGS84.
    #[arg(long)]
    crs: Option<String>,
    /// GeoPackage table, when the file has more than one.
    #[arg(long)]
    table: Option<String>,
    /// Column used as the feature id.
    #[arg(long)]
    id_column: Option<String>,
    /// CSV longitude column (detected: lon, lng, longitude, x).
    #[arg(long)]
    lon_column: Option<String>,
    /// CSV latitude column (detected: lat, latitude, y).
    #[arg(long)]
    lat_column: Option<String>,
    /// CSV column with WKT geometry (detected: wkt, geometry, geom).
    #[arg(long)]
    wkt_column: Option<String>,
}

impl ReadArgs {
    fn options(&self) -> ReadOptions {
        ReadOptions {
            crs: self.crs.clone(),
            table: self.table.clone(),
            id_column: self.id_column.clone(),
            lon_column: self.lon_column.clone(),
            lat_column: self.lat_column.clone(),
            wkt_column: self.wkt_column.clone(),
        }
    }
}

#[derive(Args, Debug)]
pub(crate) struct DemandDistributeArgs {
    /// Points or polygons: `.geojson`, `.csv` (lon/lat or WKT), `.gpkg` or
    /// `.parquet`.
    input: PathBuf,
    #[command(flatten)]
    read: ReadArgs,
    /// Column with the value, such as a population; 1 per feature without
    /// it. Empty and negative values are skipped.
    #[arg(long)]
    value: Option<String>,
    /// Points that receive the polygon values in proportion to
    /// `--target-weight`, such as buildings from `demand extract`
    /// (dasymetric distribution). Read like the input, in WGS84.
    #[arg(long)]
    targets: Option<PathBuf>,
    /// Weight column of the targets; equal shares without it.
    #[arg(long, requires = "targets")]
    target_weight: Option<String>,
    /// Weighted points (`.csv`, `.geojson` or `.json`). Polygons without
    /// targets become their centroid.
    #[arg(long)]
    out: Option<PathBuf>,
    /// H3 resolution of `--cells-out` and `--layer`.
    #[arg(long)]
    resolution: Option<u8>,
    /// What a polygon adds to a cell: `value` (by area share), `area` (m2
    /// of overlap) or `share` (covered share of the cell, at most 1).
    #[arg(long, default_value = "value")]
    measure: String,
    /// Cell table (`.csv`, `.geojson` or `.json`).
    #[arg(long, requires = "resolution")]
    cells_out: Option<PathBuf>,
    /// Store the cells in this cell layer.
    #[arg(long, requires = "resolution")]
    layer: Option<String>,
    /// Layer column; the value column, or `weight`, by default.
    #[arg(long)]
    column: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum ZoneFor {
    /// `zones` of a cost model (`--cost-model`).
    CostModel,
    /// `zones` of a simulation scenario.
    Simulation,
}

#[derive(Args, Debug)]
pub(crate) struct DemandZonesArgs {
    /// Polygons: `.geojson`, `.csv` with WKT, `.gpkg` or `.parquet`.
    input: PathBuf,
    #[command(flatten)]
    read: ReadArgs,
    /// The document the zones are for.
    #[arg(long = "for", value_enum, default_value = "cost-model")]
    target: ZoneFor,
    /// JSON object merged into each cost-model zone, such as
    /// `{"cost_factor": 1.5}`, or the `effect` of each simulation zone,
    /// such as `{"kind": "speed_factor", "factor": 0.5}`.
    #[arg(long)]
    fields: String,
    /// One zone of the cells of this resolution that the polygons cover,
    /// instead of one zone per polygon.
    #[arg(long)]
    resolution: Option<u8>,
    /// Smallest covered share of a cell that puts it in the zone.
    #[arg(long, default_value_t = 0.5, requires = "resolution")]
    min_share: f64,
    /// Id of the cell zone, and the prefix of polygon zone ids
    /// (`<ID>_<feature id>`).
    #[arg(long, default_value = "zone")]
    id: String,
    /// Cost model or scenario (JSON or YAML) to add the zones to.
    #[arg(long)]
    into: Option<PathBuf>,
    /// Output document (`.json`, `.yml` or `.yaml`).
    #[arg(long)]
    out: PathBuf,
}

pub(crate) fn demand_command(paths: &WorkspacePaths, command: DemandCommand) -> Result<()> {
    match command {
        DemandCommand::Presets => {
            for preset in Preset::ALL {
                let spec = preset.spec();
                let filters = spec
                    .filters
                    .iter()
                    .map(|filter| match filter.values.as_slice() {
                        [] => filter.key.clone(),
                        values => format!("{}={}", filter.key, values.join(",")),
                    })
                    .collect::<Vec<_>>();
                println!("{:<13} {}", preset.name(), preset.description());
                println!("{:<13} filters: {}", "", filters.join(" | "));
            }
            Ok(())
        }
        DemandCommand::Extract(args) => demand_extract(paths, args),
        DemandCommand::Distribute(args) => demand_distribute(paths, args),
        DemandCommand::Zones(args) => demand_zones(args),
    }
}

fn layer_specs(args: &DemandExtractArgs) -> Result<Vec<LayerSpec>> {
    let mut layers = args
        .presets
        .iter()
        .map(|preset| Preset::parse(preset).map(Preset::spec))
        .collect::<Result<Vec<_>>>()?;
    if !args.filters.is_empty() {
        layers.push(LayerSpec {
            name: args.name.clone(),
            filters: args
                .filters
                .iter()
                .map(|filter| OsmTagFilter::parse(filter))
                .collect::<Result<_>>()?,
            weight: WeightRule::parse(&args.weight)?,
            shape: if args.areas_only {
                Shape::Areas
            } else {
                Shape::Any
            },
        });
    }
    if layers.is_empty() {
        bail!(
            "give at least one --preset or --filter; `netweevil demand presets` lists the presets"
        );
    }
    let mut names = std::collections::BTreeSet::new();
    for layer in &layers {
        ensure!(
            names.insert(layer.name.clone()),
            "layer '{}' is given twice",
            layer.name
        );
    }
    Ok(layers)
}

fn demand_extract(paths: &WorkspacePaths, args: DemandExtractArgs) -> Result<()> {
    let layers = layer_specs(&args)?;
    if args.out.is_none()
        && args.polygons_out.is_none()
        && args.cells_out.is_none()
        && args.layer.is_none()
    {
        bail!("give at least one output: --out, --polygons-out, --cells-out or --layer");
    }
    let resolution = args.resolution.map(parse_resolution).transpose()?;
    let split = match args.split_resolution {
        0 => None,
        value => Some(parse_resolution(value)?),
    };
    let options = ExtractOptions {
        default_levels: args.default_levels,
        min_building_area_m2: args.min_building_area,
        unknown_building_share: args.unknown_building_share,
        poi_floor_area_m2: args.poi_floor_area,
        landuse_floor_ratio: args.landuse_floor_ratio,
        ..ExtractOptions::default()
    };
    let (mut features, report) = extract(&args.source, &layers, &options)?;

    let layer_index = |name: &str| {
        layers
            .iter()
            .position(|layer| layer.name == name)
            .with_context(|| format!("no layer '{name}' in this extraction"))
    };
    for text in &args.per {
        let (name, per) = parse_named_number(text)?;
        ensure!(per > 0.0, "--per {text}: the area must be positive");
        let index = layer_index(&name)?;
        for feature in features.iter_mut().filter(|feature| feature.layer == index) {
            feature.weight /= per;
        }
    }
    for text in &args.totals {
        let (name, total) = parse_named_number(text)?;
        let index = layer_index(&name)?;
        let sum = features
            .iter()
            .filter(|feature| feature.layer == index)
            .map(|feature| feature.weight)
            .sum::<f64>();
        ensure!(
            sum > 0.0,
            "--total {text}: the layer has no weight to scale"
        );
        for feature in features.iter_mut().filter(|feature| feature.layer == index) {
            feature.weight *= total / sum;
        }
    }

    println!(
        "read {} matching features from {} in {:.2} s ({} incomplete multipolygons left out)",
        report.source_features,
        args.source.display(),
        report.read_seconds,
        report.incomplete_relations
    );
    for (index, layer) in layers.iter().enumerate() {
        let (count, total) = features
            .iter()
            .filter(|feature| feature.layer == index)
            .fold((0, 0.0), |(count, total), feature| {
                (count + 1, total + feature.weight)
            });
        println!(
            "  {:<14} {count:>8} features, weight {total:.1}",
            layer.name
        );
    }

    if let Some(out) = &args.out {
        let points = extracted_points(&features, &layers, split);
        let pattern = out.to_string_lossy();
        if pattern.contains("{layer}") {
            for layer in &layers {
                let path = PathBuf::from(pattern.replace("{layer}", &layer.name));
                let subset = points
                    .iter()
                    .filter(|point| {
                        point.properties.get("layer") == Some(&Value::from(layer.name.as_str()))
                    })
                    .cloned()
                    .collect::<Vec<_>>();
                write_points_checked(&path, &subset)?;
            }
        } else {
            write_points_checked(out, &points)?;
        }
    }
    if let Some(out) = &args.polygons_out {
        let polygons = features
            .iter()
            .filter(|feature| matches!(feature.geometry, netweevil_demand::Geometry::Polygons(_)))
            .map(|feature| feature.to_feature(&layers[feature.layer].name))
            .collect::<Vec<_>>();
        write::write_file_json(out, &write::polygons_geojson(&polygons))?;
        println!("wrote {} polygons to {}", polygons.len(), out.display());
    }
    if let Some(resolution) = resolution {
        let rows = extracted_cells(&features, layers.len(), resolution);
        let columns = layers
            .iter()
            .map(|layer| layer.name.clone())
            .collect::<Vec<_>>();
        print_cell_totals(&columns, &rows);
        if let Some(out) = &args.cells_out {
            write::write_cells(out, &columns, &rows)?;
            println!("wrote {} cells to {}", rows.len(), out.display());
        }
        if let Some(layer_id) = &args.layer {
            let layer = store_layer(&paths.cell_layers_dir, layer_id, &columns, &rows)?;
            println!(
                "stored columns {} in cell layer '{}' ({} cells)",
                columns.join(", "),
                layer.layer_id,
                layer.cells.len()
            );
        }
    }
    println!("done in {:.2} s", report.total_seconds);
    Ok(())
}

fn print_cell_totals(columns: &[String], rows: &[CellRow]) {
    for (index, column) in columns.iter().enumerate() {
        let total = rows
            .iter()
            .filter_map(|(_, values)| values[index])
            .sum::<f64>();
        println!("  cells {column:<14} total {total:.1}");
    }
}

fn demand_distribute(paths: &WorkspacePaths, args: DemandDistributeArgs) -> Result<()> {
    if args.out.is_none() && args.cells_out.is_none() && args.layer.is_none() {
        bail!("give at least one output: --out, --cells-out or --layer");
    }
    ensure!(
        args.out.is_none() || args.resolution.is_none(),
        "--out writes points and --resolution writes cells; run the command once for each"
    );
    let features = read_features(&args.input, &args.read.options())?;
    let targets = match &args.targets {
        Some(path) => {
            let features = read_features(path, &ReadOptions::default())?;
            Some(targets_from_features(
                &features,
                args.target_weight.as_deref(),
            )?)
        }
        None => None,
    };
    let options = DistributeOptions {
        value_column: args.value.as_deref(),
        targets: targets.as_deref(),
        resolution: args.resolution.map(parse_resolution).transpose()?,
        measure: args.measure.parse::<CellMeasure>()?,
    };
    let (result, report) = distribute(&features, &options)?;
    println!(
        "{} features ({} skipped): source total {:.4}, distributed total {:.4}",
        report.features, report.skipped, report.source_total, report.output_total
    );
    if targets.is_some() {
        println!(
            "{} polygons without targets kept at their centroid, {} targets outside every polygon",
            report.polygons_without_targets, report.targets_outside
        );
    }
    match result {
        Distributed::Points(points) => {
            let out = args.out.as_ref().context("give --out for points")?;
            write_points_checked(out, &points)?;
        }
        Distributed::Cells(cells) => {
            let column = args
                .column
                .clone()
                .or_else(|| args.value.clone())
                .unwrap_or_else(|| "weight".to_string());
            let columns = vec![column];
            let rows = cells
                .into_iter()
                .map(|(cell, value)| (cell, vec![Some(value)]))
                .collect::<Vec<_>>();
            if let Some(out) = &args.cells_out {
                write::write_cells(out, &columns, &rows)?;
                println!("wrote {} cells to {}", rows.len(), out.display());
            }
            if let Some(layer_id) = &args.layer {
                let layer = store_layer(&paths.cell_layers_dir, layer_id, &columns, &rows)?;
                println!(
                    "stored column {} in cell layer '{}' ({} cells)",
                    columns[0],
                    layer.layer_id,
                    layer.cells.len()
                );
            }
        }
    }
    Ok(())
}

fn write_points_checked(out: &std::path::Path, points: &[WeightedPoint]) -> Result<()> {
    write::write_points(out, points)?;
    println!("wrote {} points to {}", points.len(), out.display());
    Ok(())
}

fn demand_zones(args: DemandZonesArgs) -> Result<()> {
    let fields = match serde_json::from_str::<Value>(&args.fields)
        .context("--fields must be a JSON object")?
    {
        Value::Object(fields) => fields,
        _ => bail!("--fields must be a JSON object"),
    };
    let target = match args.target {
        ZoneFor::CostModel => ZoneTarget::CostModel,
        ZoneFor::Simulation => ZoneTarget::Simulation,
    };
    let features = read_features(&args.input, &args.read.options())?;
    let zones = match args.resolution {
        None => {
            let key = match target {
                ZoneTarget::CostModel => "id",
                ZoneTarget::Simulation => "zone_id",
            };
            let mut zones = polygon_zones(&features, target, &fields);
            for zone in &mut zones {
                if let Some(Value::String(id)) = zone.get_mut(key) {
                    *id = format!("{}_{id}", args.id);
                }
            }
            zones
        }
        Some(resolution) => {
            let options = DistributeOptions {
                resolution: Some(parse_resolution(resolution)?),
                measure: CellMeasure::Share,
                ..DistributeOptions::default()
            };
            let (Distributed::Cells(cells), _) = distribute(&features, &options)? else {
                unreachable!("a resolution gives cells");
            };
            let cells = cells
                .into_iter()
                .filter(|(_, share)| *share >= args.min_share)
                .collect::<Vec<_>>();
            ensure!(
                !cells.is_empty(),
                "no cell is covered to at least {} by the polygons",
                args.min_share
            );
            vec![cell_zone(&args.id, &cells, target, &fields)]
        }
    };
    ensure!(
        !zones.is_empty(),
        "{} has no polygons",
        args.input.display()
    );
    let base = args.into.as_deref().map(write::read_document).transpose()?;
    let count = zones.len();
    let document = with_zones(base, zones)?;
    write::write_document(&args.out, &document)?;
    println!("wrote {count} zones to {}", args.out.display());
    Ok(())
}
