# Points from GIS files

This guide shows how to take the origins, destinations, stops and
origin-destination (OD) pairs of an analysis from a GIS file.

## Formats

| Format | Extensions | Notes |
| --- | --- | --- |
| GeoPackage | `.gpkg` | Name the layer when the file has more than one. The layer declares its CRS. |
| GeoJSON | `.geojson` | WGS84 unless you name a CRS. |
| GeoParquet | `.parquet`, `.geoparquet` | WKB geometry column. |
| CSV | `.csv` | Columns `lon`, `lng`, `longitude` or `x` and `lat`, `latitude` or `y`, or a WKT column (`wkt`, `geometry`, `geom`). |

Shapefile, FlatGeobuf and KML are not read directly. Convert them first:
`ogr2ogr -f GPKG stops.gpkg stops.shp`. The QGIS plugin reads every format
that QGIS reads.

## How features become points

- A point feature gives one point.
- A multipoint gives one point for each part. The parts after the first get
  `:2`, `:3` and so on after the id.
- A polygon gives its centroid. A line gives the mean of its vertices.
- A feature without a geometry is skipped.

The reader tells how many features it changed or skipped. The CLI prints
these lines as warnings. The API sends them in `warnings`.

The id of a point is the value of the id column that you name. Without one,
the id is the feature id, the `fid` or `id` attribute, or the row number.
The reader warns when two features have the same id.

Coordinates in a projected CRS are transformed to WGS84. A GeoPackage layer
declares its CRS. For the other formats, name the CRS when it is not WGS84,
for example `EPSG:28992`.

## OD pairs from lines

A file of OD pairs holds one line for each pair. The first vertex of the line
is the origin. The last vertex is the destination. The pair id is the id of
the feature. The point ids are `<pair id>:source` and `<pair id>:target`, as
in an OD CSV table.

## Command line

`analyze matrix`, `analyze accessibility` and `analyze od` take a GIS file
where they take a point set or a pairs file. `analyze service-area` takes the
origins with `--origins`; they replace the origins of the request file.

```bash
netweevil analyze matrix \
  --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --origins city.gpkg --origins-layer homes \
  --destinations city.gpkg --destinations-layer shops \
  --id-column name \
  --out matrix.parquet

netweevil analyze service-area \
  --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --request reach.json \
  --origins stops.geojson

netweevil analyze od \
  --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --pairs trips.gpkg --pairs-layer trips
```

| Option | Commands | Use |
| --- | --- | --- |
| `--origins-layer`, `--destinations-layer` | `matrix`, `accessibility`, `service-area` (origins) | Layer of a GeoPackage with more than one. |
| `--pairs-layer` | `od` | Layer of a GeoPackage with more than one. |
| `--id-column` | all four | Attribute with the ids. |
| `--crs` | all four | CRS of a file that does not declare one. |

A CSV file with the columns `id,lon,lat` is read as before. Any other CSV
goes to the GIS reader, which also knows `x` and `y`, WKT and `--crs`.

## Request documents

A request file (JSON or YAML) can name a point file in place of a list of
points. The CLI reads the file and puts its points into the request. Relative
paths start at the folder of the request file.

| Member | Fills | Value |
| --- | --- | --- |
| `points_file` | `points` of a point set | list of `{id, lon, lat}` |
| `origins_file`, `destinations_file` | `origins`, `destinations` | list of `{id, lon, lat}` |
| `stops_file`, `waypoints_file` | `stops`, `waypoints` | list of `{point: {id, lon, lat}}` |
| `origin_file`, `destination_file` | `origin`, `destination` | one point |
| `pairs_file` | `pairs` | one pair for each line |

The value is a path, or an object with `path` and the optional members
`layer`, `id_column` and `crs`.

A service-area request with origins from a GeoPackage layer:

```json
{
  "analysis_id": "stops-10-min",
  "origins_file": {"path": "city.gpkg", "layer": "stops", "id_column": "name"},
  "thresholds": [{"limit": 600, "metric": "travel_time_s"}]
}
```

A route between two points of one file. `origin_file` and `destination_file`
take the one point of a file, or the point with the given `id`:

```json
{
  "route_id": "home-to-work",
  "origin_file": {"path": "places.geojson", "id_column": "name", "id": "home"},
  "destination_file": {"path": "places.geojson", "id_column": "name", "id": "work"}
}
```

A list member and its file member can both be present. The points of the
file come after the points of the list.

The HTTP API does not open paths that a request names. Requests to the API
hold the points themselves.

## HTTP API

`POST /v1/points/read` reads a file from the request body and sends its
points. A client that has a file and cannot read its format uses it; the web
console does. The service does not keep the file.

```bash
curl -s -X POST \
  'http://127.0.0.1:8080/v1/points/read?filename=city.gpkg&layer=stops&id_column=name' \
  -H 'content-type: application/octet-stream' \
  --data-binary @city.gpkg
```

```json
{
  "format": "geopackage",
  "count": 2,
  "points": [
    {"id": "grote markt", "lon": 6.5675, "lat": 53.2189, "properties": {"fid": 1, "name": "grote markt"}},
    {"id": "station", "lon": 6.5631, "lat": 53.2117, "properties": {"fid": 2, "name": "station"}}
  ],
  "warnings": []
}
```

The query parameters are `filename` (required; its extension selects the
format), `layer`, `id_column`, `crs` and `properties` (`false` leaves the
attributes out). The body limit is 256 MB.

## Related

- [Batch analysis](batch-analysis.md) for the analyses that take point sets.
- [Demand data](demand-data.md) for weighted points and polygons.
- [QGIS plugin](../tools/qgis-plugin.md) and
  [Web console](../tools/web-console.md) for loading points in the tools.
