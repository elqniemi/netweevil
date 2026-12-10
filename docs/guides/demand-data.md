# Demand data

This guide shows how to make the inputs that the analyses need from OSM,
Overture or your own data: demand points, candidate sites, cell layers and
zones. The commands are in `netweevil demand`.

| Analysis | Input | Command |
| --- | --- | --- |
| Location-allocation | Demand points (`--demand`) or a cell layer column (`--demand-layer`) | `demand extract`, `demand distribute` |
| Location-allocation | Candidate sites (`--candidates`) | `demand extract` with a candidate preset |
| Simulation | `points` or `cell_layer` demand, `zones` | `demand extract`, `demand distribute`, `demand zones` |
| Cost models | `zones` with polygons or cells, layer zones | `demand zones`, `--layer` |
| Matrix, accessibility | Point sets (`id,lon,lat`) | `demand extract`, `demand distribute` |
| H3 cells | Cell tables and stored layers | `--cells-out`, `--layer` |

```mermaid
flowchart LR
    O[OSM PBF or Overture] -->|demand extract| P[Weighted points<br/>id, lon, lat, weight]
    O -->|demand extract| A[Polygons GeoJSON]
    O -->|demand extract --layer| L[Cell layer columns]
    C[Custom points or polygons<br/>GeoJSON, CSV, GeoPackage, GeoParquet] -->|demand distribute| P
    C -->|demand distribute --layer| L
    P -->|--targets| D[Dasymetric points]
    A -->|demand zones| Z[Cost-model or scenario zones]
    C -->|demand zones| Z
    P --> LA[Location-allocation]
    L --> LA
    L --> S[Simulation demand]
    Z --> CM[Cost model]
    Z --> S
```

## Extract layers from OSM

`netweevil demand extract` reads an OSM extract once and makes one layer for
each preset or tag filter.

```bash
netweevil demand extract datasets/groningen-latest.osm.pbf \
  --preset residential --preset activity --preset schools --preset parks \
  --out '.netweevil/demand/{layer}.csv' \
  --resolution 9 --layer groningen
```

`netweevil demand presets` lists the presets and their tag filters:

| Preset | Features | Weight |
| --- | --- | --- |
| `residential` | Residential buildings, and residential land without buildings | Residential floor area in m² |
| `activity` | Non-residential buildings and POIs (`amenity`, `shop`, `office`, `craft`, `healthcare`, `tourism`) | Floor area in m² |
| `schools` | `amenity=school,kindergarten,college,university` | 1 per site |
| `healthcare` | Hospitals, clinics, doctors, dentists, pharmacies | 1 per site |
| `retail` | Supermarkets, convenience and department stores, malls | 1 per site |
| `parking` | `amenity=parking` | 1 per site |
| `charging` | `amenity=charging_station` | 1 per site |
| `parks` | Parks, gardens, playgrounds, nature reserves | Area in m² |
| `green` | Forest, grass, meadow, heath and other green land | Area in m² |
| `water` | Water bodies | Area in m² |
| `landuse` | All `landuse` polygons, with the value as `class` | Area in m² |
| `pedestrian` | Pedestrian areas and squares | Area in m² |
| `low_emission` | `boundary=low_emission_zone` | Area in m² |

The environment presets (`parks` to `low_emission`) keep areas only.

### Residential and activity weights

The floor area of a building is its footprint times its levels. The levels
come from `building:levels`, else from `height` divided by 3 m, else from
`--default-levels` (1; apartments 3).

| Building | Residential share | Activity |
| --- | --- | --- |
| `house`, `apartments`, `residential`, `terrace`, `detached` and other homes | 1 | No |
| `commercial`, `retail`, `office`, `industrial`, `school`, `hospital` and other workplaces | 0 | Yes |
| `yes` with an `amenity`, `shop`, `office` or similar tag | 0 | Yes |
| `yes` without such a tag | `--unknown-building-share` (0.5) | No |

Buildings smaller than `--min-building-area` (20 m²) are left out.
Residential land (`landuse=residential`) without a residential building
inside counts as its area times `--landuse-floor-ratio` (0.3). A POI that
is not inside an activity building adds `--poi-floor-area` (100 m²). Street
furniture such as benches and bicycle parking does not count.

To get people instead of floor area, divide by a floor area for each person
or scale the layer to a known total:

```bash
--per residential=45            # 45 m² for each resident
--total residential=596000      # the population of the province
```

### Custom tag filters

`--filter` makes a layer from any tags. A feature that matches one filter
is in the layer:

```bash
netweevil demand extract datasets/groningen-latest.osm.pbf \
  --filter amenity=parking --filter parking=multi-storey,underground \
  --name car_parks --weight tag:capacity --out car_parks.csv
```

| Flag | Meaning |
| --- | --- |
| `--filter key` | Any value except `no` |
| `--filter key=v1,v2` | One of the values |
| `--name` | Layer name (default `custom`) |
| `--weight` | `count` (default), `area`, `floor-area` or `tag:KEY`. With `tag:KEY`, features without a number in the tag weigh 1 |
| `--areas-only` | Keep areas only |

### Outputs

| Flag | Output |
| --- | --- |
| `--out` | Weighted points: `.csv`, `.geojson` or `.json`. With `{layer}` in the path, one file for each layer |
| `--polygons-out` | The areas as GeoJSON, with `layer`, `class`, `name` and `weight` |
| `--resolution` with `--cells-out` | A cell table with one column for each layer |
| `--resolution` with `--layer` | Stores one column for each layer in a [cell layer](h3-cells.md#cell-layers) |

A point table has the columns `id,lon,lat,weight,class,layer,name` and, for
buildings, `floor_area_m2` and `levels`. An area is at its centroid. An area
of a weighted layer that is larger than two cells of `--split-resolution`
(10) becomes one point at the centre of each cell it covers, with its area
share. Thus large residential land does not become one point.

In cells, an area splits its weight between the cells it overlaps by area
share. A point adds its weight to its cell. The command prints the totals
of the features and of the cells; they are equal.

### Overture

`demand extract` also reads Overture GeoParquet: a file or a directory of
the `buildings`, `places` or `base` themes. The presets apply through these
aliases:

| Overture type | Tags |
| --- | --- |
| `building` | `building` (the `class`, or `yes`), `building:levels` (`num_floors`), `height`, `name` |
| `place` | `overture:category` (`categories.primary`), `name` |
| `land_use` | `landuse` (the `class`); `leisure=park` and `area:highway=pedestrian` for those subtypes |
| `water` | `natural=water` |

Every scalar column is also a tag, for example `subtype` or `class`.

```bash
netweevil demand extract overture/theme=buildings --preset residential \
  --resolution 9 --layer city
```

### Speed

The command decodes each part of the PBF once, in parallel: relations, then
ways, then nodes. On the Groningen province extract (57 MB, 5.7 million
nodes) with `residential`, `activity` and `schools`, reading takes about
2.1 s and the whole extraction about 2.3 s (16 cores, shared machine). The
process uses about 640 MB. `--polygons-out` of all buildings adds time and
memory for the GeoJSON.

## Distribute custom data

`netweevil demand distribute` reads points or polygons and a value column,
and writes points or cells.

| Format | Geometry |
| --- | --- |
| `.geojson`, `.json` | Point, MultiPoint, Polygon, MultiPolygon. Lines are skipped |
| `.csv` | Longitude and latitude columns (`lon`, `lng`, `longitude`, `x` / `lat`, `latitude`, `y`), or a WKT column (`wkt`, `geometry`, `geom`). The delimiter is `,`, `;` or a tab. Decimal commas are read |
| `.gpkg` | One feature table (`--table` when the file has more) |
| `.parquet` | GeoParquet with WKB geometry |

Convert Shapefile, FlatGeobuf and other formats to GeoPackage first, for
example with `ogr2ogr -f GPKG out.gpkg in.shp`.

Coordinates are WGS84. A GeoPackage uses the CRS that it declares. For
other files in a projected CRS, give `--crs`, for example `--crs EPSG:28992`
for Dutch Rijksdriehoek data. The built-in codes are those of
[DEM import](regions-and-elevation.md); give a `+proj=` definition for
other systems.

Empty and negative values are skipped and counted. Census data often use
negative numbers for values that are kept secret. A value that is not a
number is an error.

### Polygons to cells

```bash
netweevil demand distribute buurten.gpkg --value aantal_inwoners \
  --resolution 9 --layer city --column population
```

Each polygon splits its value between the cells it overlaps, in proportion
to the overlap area. The sum of the cells is the sum of the values.
`--measure` changes what a polygon adds:

| `--measure` | Cell value |
| --- | --- |
| `value` (default) | The value of the polygon times its area share |
| `area` | The overlap area in m² |
| `share` | The overlap as a share of the cell area, at most 1 |

`share` makes an environment column, for example the share of each cell
that is park or water.

### Polygons to points (dasymetric)

With `--targets`, the value of each polygon goes to the target points
inside it, in proportion to `--target-weight`. Buildings from
`demand extract --preset residential` are good targets:

```bash
netweevil demand distribute examples/demand/groningen_districts.geojson \
  --value population \
  --targets .netweevil/demand/residential.csv --target-weight weight \
  --out .netweevil/demand/population_points.csv
```

The result has one point for each building in a polygon, with the share of
the population and the `zone` it came from. A polygon without a building
keeps its value at its centroid. Thus the total does not change. Without
`--targets`, each polygon becomes one point at its centroid, and points
keep their value.

`POST /v1/demand/distribute` does the same with GeoJSON in the request
body. `examples/api/demand_distribute.json` is a request body.

## Zones

`netweevil demand zones` turns polygons into the `zones` of a cost model or
of a simulation scenario. `--fields` is merged into each cost-model zone,
or is the `effect` of each simulation zone. `--into` adds the zones to a
model or scenario file.

```bash
# A charge for the centre, in a copy of an existing model.
netweevil demand zones examples/demand/groningen_centre_zone.geojson \
  --for cost-model --fields '{"entry_charge": 4.0, "per_km": 0.5}' \
  --into examples/cost_models/city_zone.json --out centre_model.json

# Pedestrian areas from OSM closed to cars in a simulation, as cells.
netweevil demand extract datasets/groningen-latest.osm.pbf \
  --preset pedestrian --polygons-out pedestrian.geojson
netweevil demand zones pedestrian.geojson --for simulation \
  --fields '{"kind": "no_access", "modes": ["car"]}' \
  --resolution 10 --min-share 0.3 --id pedestrian \
  --into examples/requests/simulation_scenario.yml --out scenario_pedestrian.yml
```

Without `--resolution`, each polygon is one zone with the id
`<--id>_<feature id>`. A cost-model zone keeps the holes of the polygon. A
simulation zone has the outer ring only. With `--resolution`, the zone is
the set of cells that the polygons cover to at least `--min-share`. For a
cost model, each cell has its covered share as weight; use `value_as` in
`--fields` to make the share a per-cell value.

## End to end: Groningen

These commands make residential demand and school candidates from the
Groningen extract and choose ten school sites:

```bash
netweevil dataset import --name groningen datasets/groningen-latest.osm.pbf
netweevil profile compile --dataset groningen --profile examples/profiles/car_research_v1.yml

netweevil demand extract datasets/groningen-latest.osm.pbf \
  --preset residential --preset schools --preset healthcare \
  --out '.netweevil/demand/{layer}.csv' --resolution 9 --layer groningen

netweevil analyze location-allocation --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --demand-layer groningen --demand-column residential \
  --candidates .netweevil/demand/schools.csv \
  --mode car_research_v1:1800 --problem p-median --facilities 10 \
  --out schools.geojson
```

With population from districts on buildings as point demand:

```bash
netweevil demand distribute examples/demand/groningen_districts.geojson \
  --value population --targets .netweevil/demand/residential.csv \
  --target-weight weight --out .netweevil/demand/population_points.csv

netweevil analyze location-allocation --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --demand .netweevil/demand/population_points.csv \
  --candidates .netweevil/demand/healthcare.csv \
  --mode car_research_v1:900 --problem max-coverage --coverage 300 \
  --facilities 5 --out healthcare.csv
```

The districts in `examples/demand/` are synthetic. Their numbers are not
census data.

The same layer gives a simulation fleet its origins:

```yaml
demand:
  origins: {kind: cell_layer, layer_id: groningen, column: residential}
```

## Related pages

- [H3 cells](h3-cells.md)
- [Cost models](cost-models.md)
- [Simulation](simulation.md)
- [CLI reference](../cli/reference.md)
