# Datasets

A dataset is an imported road or path network in the workspace. This guide
shows how to import OSM, Overture Maps and GeoPackage sources. It also shows
how to prepare routing-only OSM extracts and how to update an OSM dataset
with change files.

## Prerequisites

- A source file:
    - an OSM `.osm.pbf` extract;
    - an Overture Maps transportation GeoParquet file or a directory of them;
    - one or more GeoPackages with a mapping file.
- Optional: `osmium` to filter OSM extracts.
- Optional: boundaries and a DEM. See
  [Regions and elevation](regions-and-elevation.md).

`datasets/README.md` has download commands for the example sources.

## Download an OSM extract

`netweevil dataset fetch` downloads an OSM extract from
[Geofabrik](https://download.geofabrik.de/) or from a URL.

1. Find the region. A region is a Geofabrik path, a region id or a region
   name:

    ```bash
    netweevil dataset fetch --list nether
    ```

    The output has one line for each region: id, name and parent region.

2. Download the extract:

    ```bash
    netweevil dataset fetch europe/netherlands
    ```

    The command writes `datasets/netherlands-latest.osm.pbf` and prints its
    path on stdout. Progress goes to stderr.

3. Optional: download and import in one command:

    ```bash
    netweevil dataset fetch netherlands --import
    ```

    The dataset id is the last part of the region (`netherlands`). Use
    `--name` to set a different id.

| Flag | Default | Meaning |
| --- | --- | --- |
| `<REGION>` | none | Geofabrik path (`europe/germany/berlin`), region id (`us/georgia`) or region name (`finland`) |
| `--url` | none | Direct `.osm.pbf` URL, used instead of a region |
| `--list [FILTER]` | none | Print the Geofabrik regions whose id or name contains `FILTER` |
| `--out` | `datasets` | Directory for the file |
| `--import` | off | Import the file after the download |
| `--name` | from the region | Id of the imported dataset |
| `--force` | off | Download the file again |

A path that starts with a continent (`europe/...`, `asia/...`) maps directly
to `https://download.geofabrik.de/<path>-latest.osm.pbf`. Other values are
looked up in the Geofabrik region index. If a name matches more than one
region (`georgia`), or no region, the command fails and shows the candidates.

The download goes to `<file>.part` first. The command renames the file when
the download is complete and its md5 sum agrees with the `.md5` file on the
server. If the download stops, run the same command again: it continues from
the end of the `.part` file when the server accepts range requests. If the
local file has the same length and md5 sum as the remote file, the command
does not download it again.

## Import a dataset

=== "CLI"

    1. Import the source:

        ```bash
        cargo run -p netweevil-cli -- dataset import \
          datasets/groningen-260508-routing.osm.pbf \
          --name groningen_2026_05
        ```

    2. Compile a profile for the dataset:

        ```bash
        cargo run -p netweevil-cli -- profile validate \
          examples/profiles/car_research_v1.yml

        cargo run -p netweevil-cli -- profile compile \
          --dataset groningen_2026_05 \
          --profile examples/profiles/car_research_v1.yml
        ```

    3. List the datasets with `netweevil dataset list`.

=== "HTTP"

    See [Import through the API](#import-through-the-api).

| Flag | Default | Meaning |
| --- | --- | --- |
| `<SOURCES>...` | required | One or more OSM extracts, an Overture GeoParquet file or directory, or GeoPackages |
| `--name` | required | Id of the new dataset |
| `--format` | from the path | `osm-pbf`, `overture` or `gpkg` |
| `--mapping` | none | GeoPackage field and semantic mapping (YAML or JSON) |
| `--admin-boundaries` | none | Boundaries file. See [Regions and elevation](regions-and-elevation.md#administrative-areas) |
| `--dem` | none | DEM to sample. See [Regions and elevation](regions-and-elevation.md#elevation) |
| `--dem-crs` | none | DEM CRS |
| `--dem-vertical-datum` | none | Vertical datum label |
| `--compact[=MODE]` | off | Remove shape nodes. `tolerance` (the default mode) or `junction`. See [Compact a dataset](#compact-a-dataset) |
| `--tolerance-m` | 1.0 | Tolerance of `--compact` in metres, from 0 to 100 |
| `--road-classes` | all | OSM only. Import only the ways of these road classes, with their links: a comma-separated list of `motorway`, `trunk`, `primary`, `secondary`, `tertiary`, `residential`, `service`, `track`, `path` and `ferry`. See [Import several extracts and only the main roads](#import-several-extracts-and-only-the-main-roads) |
| `--skip-memory-check` | off | Import an OSM extract although it is estimated to need more memory than the machine has. See [Continent-scale routing](continent-scale.md#the-memory-check) |

Each import assigns IANA time zones. Boundaries add driving sides, border
crossings and regional profile rules. A DEM adds grades, elevation profiles
and `/v1/height`.

### Import several extracts and only the main roads

`dataset import` takes several OSM extracts and makes one dataset of them. The
extracts must not overlap: an object that two extracts contain is imported
twice. Country extracts of Geofabrik do not overlap. Roads that cross a
border connect, because both extracts have the node at the border with the
same id.

`--road-classes` keeps the ways of the given road classes and leaves the
others out. A link road (`motorway_link`) belongs to the class of its road.
No `osmium` step is needed.

```bash
netweevil dataset import \
  datasets/netherlands-latest.osm.pbf \
  datasets/germany-latest.osm.pbf \
  datasets/poland-latest.osm.pbf \
  --name nl_de_pl \
  --road-classes motorway,trunk,primary,secondary \
  --compact=junction
```

This import of 8.4 GB of extracts takes 2 minutes and 2.0 GB of memory. See
[Heavy transport](heavy-transport.md#build-the-network).

- The memory check counts the classes of `--road-classes`. Its estimate for a
  filter is rough, because the share of each class differs between regions.
- A point snaps to the roads that the dataset has. With main roads only, use a
  larger `snap.max_distance_m` (2,000 m in the guide).
- Short pieces of main road that only smaller roads connect are cut off from
  the rest of the network.
- `dataset update` does not take a dataset of several extracts or with
  `--road-classes`. Import it again.

### What an OSM import reads

The importer uses:

- routable `way` objects with `highway=*`;
- ferry `way` objects with `route=ferry` or `ferry=*`;
- turn-restriction `relation` objects with `type=restriction`;
- traffic-signal `node` objects with `highway=traffic_signals`;
- the referenced nodes and relation members that keep the topology valid.

OSM imports also keep vehicle restrictions (see
[Routing](routing.md#vehicle-dimensions-weight-and-hazardous-goods)) and
`:conditional` tags (see
[Multilayer and temporal routing](multilayer-temporal-routing.md#osm-conditional-tags)).

### Bundle format

Imports write `.bin` bundles in the sectioned format (`NWSECB09`): raw
arrays that the engine maps and reads in place, and encoded sections for
small and rarely read data. See
[Bundle format](../concepts/state-layout.md#bundle-format). The reader
rejects a bundle in another format with a message to re-import. Bundles of
builds before this format need a new import and a new compile.

Each profile change compiles a new metric bundle. To remove old files:

1. List what `cache prune` removes:

    ```bash
    cargo run -p netweevil-cli -- cache prune --dry-run
    ```

2. Remove the files:

    ```bash
    cargo run -p netweevil-cli -- cache prune
    ```

A compiled profile is stale in these conditions:

- its dataset was removed or re-imported;
- its bundle is missing or in an old format;
- a newer compile of the same profile id exists.

Stale profiles recompile on demand. `cache prune` also removes
bundle files that no manifest references. It does not touch transit bundles.
`cache list` lists the datasets, compiled profiles and transit feeds.

## Prepare a routing-only OSM extract

A full extract contains many objects that routing does not use. The import
skips them, but it still decodes them; a filtered extract imports faster.

1. Write the filter expressions:

    ```bash
    cat > netweevil-routing-filters.txt <<'EOF'
    w/highway
    w/route=ferry
    w/ferry
    r/type=restriction
    n/highway=traffic_signals
    EOF
    ```

2. Filter the extract with `osmium`:

    ```bash
    osmium tags-filter \
      --expressions=netweevil-routing-filters.txt \
      --remove-tags \
      source.osm.pbf \
      -o routing-only.osm.pbf \
      -O
    ```

!!! warning
    Do not pass `-R` or `--omit-referenced`. NetWeevil needs the referenced
    topology objects.

## Import Overture Maps data

`dataset import` accepts Overture Maps transportation-theme GeoParquet: a
single `.parquet` or `.geoparquet` file, or a directory of them. The importer
reads only segment files. It skips connector files in the same directory. The
format comes from the path. Use `--format overture` or `--format osm-pbf` to
force it.

```bash
cargo run -p netweevil-cli -- dataset import \
  datasets/overture-groningen-segments.parquet \
  --name groningen_overture
```

The importer reads road-subtype segments and maps these fields:

| Overture field | Use |
| --- | --- |
| `class`, `subclass` | Highway classification, including `link` ramps |
| `connectors` | Graph nodes. Segments split into connector-to-connector chunks, so linearly scoped rules apply per chunk |
| `access_restrictions` | Access per mode and direction. Heading-scoped denials become one-ways. Time- or vehicle-conditional rules are skipped |
| `speed_limits` | Posted limits per direction. mph is converted to km/h |
| `road_surface`, `road_flags` | Surface. Segments under construction and abandoned segments are dropped |
| `prohibited_transitions` | Turn restrictions |
| `lanes` | Lane counts per direction, on releases that still carry the column |
| `is_bridge`, `is_tunnel` | Structures that are not draped on a DEM |

### Posted speed limits

Posted speed limits combine with profile speeds by the profile's
`speeds.posted_limits` setting:

| Value | Behavior |
| --- | --- |
| `prefer` | The posted limit replaces the profile speed where the data has one |
| `cap` (default) | Travel is never faster than the posted limit. Lower profile speeds win |
| `ignore` | Profile speeds only |

Lane counts feed the traffic simulation. Both work for OSM sources through
the `maxspeed` and `lanes` tags.

## Import GeoPackages

GeoPackage imports need `--format gpkg` and a `--mapping` file. Inputs must
already be in WGS84 longitude and latitude with Z in metres. See
[Multilayer and temporal routing](multilayer-temporal-routing.md#map-and-import-geopackages)
for the mapping roles, the preparation contract and `dataset audit`.

!!! note
    GeoPackage imports keep their surveyed heights. They reject `--dem`.

## Import through the API

The web console uses the workspace endpoints. All writes stay under
`.netweevil/`.

1. Upload each file with `POST /v1/workspace/uploads?name=<file>`. The raw
   body streams to `.netweevil/uploads/`.
2. Start the import with `POST /v1/workspace/datasets/import`.
3. Follow the job with `GET /v1/workspace/jobs/{id}`.

| Field | Meaning |
| --- | --- |
| `sources` | Upload names. Several Overture parquet files can be combined |
| `name` | Id of the new dataset |
| `format` | `osm_pbf`, `overture_parquet` or `geo_package`. Detected when absent |
| `mapping` | Upload name of a GeoPackage mapping |
| `admin_boundaries` | Upload name of a boundaries file |
| `dem` | `{source, crs?, vertical_datum?}`. `source` is an upload name |
| `compaction` | `{mode?, tolerance_m?, enabled?}`. See [Compact a dataset](#compact-a-dataset) |

!!! note
    All file fields are upload names in `.netweevil/uploads/`, never server
    paths. Import other files with the CLI.

`DELETE /v1/workspace/datasets/{id}` removes a dataset.
`DELETE /v1/workspace/uploads/{name}` removes an upload.

## Compact a dataset

A NetWeevil network has a node at every vertex of every source way, and an
edge between each pair of consecutive vertices. Most of these nodes only
give a road its shape. `--compact` leaves out the shape nodes whose removal
moves the geometry by at most a tolerance. The edges on both sides of a
removed node become one edge.

The result is an ordinary dataset with fewer nodes and edges. The topology,
the CCH and every compiled profile get smaller on disk and in the memory of
`api serve`. No query code and no bundle format differs.

=== "CLI"

    ```bash
    cargo run -p netweevil-cli -- dataset import \
      datasets/groningen-latest.osm.pbf \
      --name groningen_compact --compact --tolerance-m 1.0
    ```

    `dataset fetch --import` takes the same two flags. The import prints
    what it removed. `dataset list` marks a compacted dataset.

=== "HTTP"

    Add `compaction` to the import request.
    `examples/api/dataset_import_compact.json` is this request body:

    ```json
    {
      "sources": ["groningen-latest.osm.pbf"],
      "name": "groningen_compact",
      "compaction": {"tolerance_m": 1.0}
    }
    ```

    `GET /v1/workspace` reports `compaction` for a compacted dataset.

The tolerance is a distance in metres from 0 to 100. The default is 1.0. A
tolerance of 0 removes only the nodes that lie exactly on the line between
their neighbours, which are few. The option works for OSM PBF, Overture and
GeoPackage sources.

### What stays the same

Compaction keeps these nodes at their source position:

- every node that more than one way uses, or one way uses twice (junctions);
- the ends of every way;
- traffic signals, motorway junctions and the via nodes of turn restrictions;
- every node of a service road and of a ferry, because profiles charge
  `preferences.service_penalty_s` and `ferry.boarding_cost_s` once for each
  edge;
- the node next to a junction when its removal changes the class of a turn
  there (straight, left, right or U-turn), which the turn penalties read;
- the nodes next to the junction of a turn restriction, where a route makes
  the U-turn that gets it around the restriction;
- both ends of a segment shorter than half a metre.

These values also stay:

- the connections between the kept nodes, the direction and the access of
  every edge, and the turn restrictions;
- the attributes of every edge (way id, name, class, speed limit, lanes,
  surface, conditional tags), because a merged edge is inside one way;
- the length of the network. A merged edge has the sum of the whole-metre
  lengths of its segments, and the sums of their ascent, descent and
  duration;
- the distance, the travel time and the generalized cost of a route between
  two kept nodes, for a profile without a slope model.

### What changes

- The node count, the edge count, and the node and edge ids.
- The geometry between two kept nodes. It moves by at most the tolerance:
  each removed node is within the tolerance of the edge that replaces it,
  in three dimensions when the source has heights. Route geometries,
  isochrone polygons and exports follow the simplified geometry.
- Where two ways cross without a shared node (a bridge over a road), the
  simplified edges cross in the same way as the source. A removal that
  makes two edges cross that did not, or the reverse, is not done.
- Snapping. A point snaps to the simplified geometry. Two bounds hold for
  every point: the snap distance differs from that of the uncompacted
  network by at most the tolerance, and the snapped position is within the
  tolerance of the source geometry. The snapped position itself can move
  further than the tolerance. Seen from a point far from a road, the
  nearest place on an edge slides along the edge when the edge turns
  slightly, and between two roads at nearly the same distance the nearer
  one can change. Points within 25 m of the network moved by less than the
  tolerance in the measurement below.
- A route that starts or ends part-way along an edge. The share of the edge
  it uses comes from the simplified geometry, so its cost changes by a
  small amount.
- A U-turn at a node in the middle of a way. The uncompacted network allows
  a U-turn at every node. In a compacted network the route makes it at the
  nearest kept node.
- Grades and the slope model, in a dataset with a DEM or source heights. A
  merged edge has the summed ascent and descent and the steepest grade of
  its segments. A profile with a slope model computes the speed from these
  totals, so travel times change. No test bounds this change.
- `dataset audit` compares a GeoPackage dataset with its source files, and
  reports the removed nodes of a compacted dataset as geometry drift.

### Change the compaction of an OSM dataset

An OSM import keeps the removed nodes in its
[source snapshot](#source-snapshot). `dataset compact` rebuilds the dataset
from the snapshot at another tolerance, without the extract:

```bash
cargo run -p netweevil-cli -- dataset compact \
  --dataset groningen_compact --tolerance-m 5.0

cargo run -p netweevil-cli -- dataset compact \
  --dataset groningen_compact --restore
```

`--restore` rebuilds the dataset with every source node. Over HTTP, send
`POST /v1/workspace/datasets/{id}/update` with only `compaction`
(`{"compaction": {"tolerance_m": 5.0}}` or
`{"compaction": {"enabled": false}}`). The rebuild orders the CCH again.
Recompile the profiles afterwards.

`dataset update` keeps the compaction of the dataset: it applies the changes
to all source nodes and compacts the result at the recorded tolerance.
Overture and GeoPackage datasets have no source snapshot. Import them again
to change their compaction.

### Junction mode

`--compact=junction` removes every node that only gives a way its shape,
at any distance from the line. An edge runs from one kept node to the
next. The shape between them is a polyline, stored once for both
directions of the edge and simplified to the tolerance. `--compact`
without a value, and `--compact=tolerance`, are the mode described above.

=== "CLI"

    ```bash
    cargo run -p netweevil-cli -- dataset import \
      datasets/groningen-latest.osm.pbf \
      --name groningen_junction --compact=junction --tolerance-m 1.0

    cargo run -p netweevil-cli -- dataset compact \
      --dataset groningen_junction --mode junction --tolerance-m 5.0
    ```

=== "HTTP"

    `examples/api/dataset_import_junction.json` is this request body:

    ```json
    {
      "sources": ["groningen-latest.osm.pbf"],
      "name": "groningen_junction",
      "compaction": {"mode": "junction", "tolerance_m": 1.0}
    }
    ```

    `mode` is `tolerance` (the default) or `junction`. The update request
    takes the same object.

The node and edge counts do not depend on the tolerance. The tolerance sets
only how many points the polylines hold. The nodes in the list under
[What stays the same](#what-stays-the-same) stay nodes, with these
differences:

- The node next to a junction that decides a turn class becomes a polyline
  point. The turn class reads the first and the last piece of the polyline.
- The polyline keeps every source point within 30 m of each end of an
  edge. Turn classes and guidance headings near a junction are those of the
  uncompacted network.
- The node where a way turns back on itself (a heading change of 160
  degrees or more over 20 m, a hairpin) stays a node, so guidance gives its
  instruction there.
- A way from a node back to the same node keeps two inner nodes, and one of
  two ways between the same two nodes keeps one. No edge runs from a node to
  itself and no two edges of one direction join the same two nodes.

What a junction dataset keeps:

- Each edge has the sum of the whole-metre lengths, ascent, descent and
  duration of the source segments it replaces, and the same access,
  attributes and turn restrictions.
- A route between two kept nodes has the cost of the uncompacted network,
  within the rounding of the search (see
  [Rounding error](../concepts/routing-engine.md#rounding-error)).
- A point snaps onto the polyline. The snap distance differs from that of
  the uncompacted network by at most the tolerance.
- A position on an edge is a share of its length. Each polyline point
  stores the share of the source length that lies before it, so a route
  that starts or ends part-way along an edge is charged for the source
  length up to the snapped place. Between two polyline points the place of
  a removed node moves along the edge by at most the value the import
  prints as "largest shift along an edge". It is at most the tolerance in
  the datasets measured here.
- Route geometries, isochrones, vector tiles, `/v1/network`, guidance,
  annotations, avoid areas, betweenness, H3 summaries, transit access, the
  simulation and the SUMO export read the polyline. No operation refuses a
  junction dataset.

What differs from the uncompacted network:

- A route between coordinates differs in distance by at most
  `2 * (2 * tolerance + largest shift) + 0.04` metres while both ends snap
  to the same place of the same road. Between two roads at nearly the same
  distance the nearer one can change, as in tolerance mode.
- A U-turn in the middle of a way is made at the next kept node, which is
  the next junction, way end or hairpin.
- A service area in the default `overlap` boundary mode counts every edge
  that crosses the limit as a whole. The edges are longer, so the polygon
  is larger. Use `cut_at_boundary` for areas that match the uncompacted
  network.
- Cost-model zones and H3 edge counts place an edge at its middle. A long
  edge that crosses a zone border is inside or outside as a whole.
- A profile with a slope model computes one speed for the whole edge from
  the summed ascent and descent, as in tolerance mode.
- The height profile of a transit walk leg has one value for each edge.
- The MATSim export writes links without geometry. Their lengths are exact.
- Polyline points are stored as 1e-7 degrees, about 1 cm.
- Guidance text can differ where the uncompacted network has an edge
  shorter than 30 m between a junction and a shape node. Guidance treats
  such an edge as part of the junction.

`dataset update` keeps the mode and the tolerance of the dataset.

#### Check a junction dataset

`bench verify junction` compares a junction dataset with the uncompacted
import of the same source. See
[Verify a junction dataset](benchmarking.md#verify-a-junction-dataset).

#### Measured on Groningen, junction mode

One run for each value, with `examples/profiles/car_research_v3.yml`, on a
machine that ran other work (load average 3 to 7). Differences of 10 to 20
percent in the times are noise. The first two columns were measured with
an earlier build of the same change. The bundle sizes and the resident
memory are from the mapped bundle format. The import rows are from
2026-12-11, medians of 3 imports, taken before that format.

| | No compaction | Tolerance 1 m | Junction 1 m | Junction 5 m |
| --- | --- | --- | --- | --- |
| Nodes | 504,584 | 355,264 | 207,169 | 207,169 |
| Directed edges | 1,040,431 | 755,695 | 473,011 | 473,011 |
| CCH shortcuts | 5,225,305 | 4,459,709 | 3,635,752 | 3,635,752 |
| Polyline points | 0 | 0 | 250,378 | 219,000 |
| Topology bundle (MB) | 78.85 | 57.22 | 41.93 | 41.43 |
| Acceleration bundle (MB) | 66.75 | 53.08 | 39.13 | 39.13 |
| Metric bundle of the profile (MB) | 105.57 | 80.85 | 58.29 | 58.29 |
| Source bundle (MB) | 2.24 | 3.07 | 3.72 | 3.72 |
| Names bundle (MB) | 0.08 | 0.08 | 0.08 | 0.08 |
| All bundles (MB) | 253.48 | 194.28 | 143.13 | 142.63 |
| Resident memory of `api serve` after load (MB) | 29.6 | 29.9 | 29.7 | 29.7 |
| Resident memory after 2,000 locates (MB) | 134.2 | 105.3 | 84.7 | 84.3 |
| Import time (s) | 7.07 | 7.03 | 5.18 | 5.27 |
| Peak memory of the import (MB) | 288 | 291 | 290 | 289 |
| `/v1/locate`, mean of 2,000 points (ms) | 0.575 | 0.721 | 0.585 | 0.409 |
| Route, mean of 2,000 (ms) | 0.46 | 0.41 | 0.34 | 0.31 |
| Route with geometry, mean (ms) | 0.46 | 0.43 | 0.34 | 0.32 |
| 200 x 200 matrix, mean of 5 (ms) | 250 | 219 | 186 | 186 |

`bench verify junction` against the uncompacted dataset, 2,000 random
junction pairs, 2,000 coordinate pairs within 30 m of junctions, 200
guidance routes and 20 service areas of 300 s:

| | Car, 1 m | Car, 5 m | Bicycle, 1 m | Pedestrian, 1 m |
| --- | --- | --- | --- | --- |
| Edges that are not the sum of their source segments | 0 | 0 | 0 | 0 |
| Largest distance between polyline and source (m) | 1.000 | 5.000 | 1.000 | 1.000 |
| Largest shift along an edge (m) | 1.000 | 4.738 | 1.000 | 1.000 |
| Junction pairs routed on both | 1,956 | 1,956 | 1,934 | 1,937 |
| Of them with another cost | 0 | 0 | 0 | 0 |
| Largest cost difference between junctions | 0.0034 | 0.0034 | 0.228 | 5.34 |
| Junction pairs routed on the junction dataset only | 5 | 5 | 5 | 4 |
| Coordinate pairs routed on both | 1,954 | 1,979 | 1,927 | 1,941 |
| Bound for coordinate routes (m) | 6.04 | 29.52 | 6.04 | 6.04 |
| Coordinate routes beyond the bound | 0 | 0 | 0 | 0 |
| Coordinate routes with an end on another road | 0 | 0 | 1 | 1 |
| Guidance: same text / other text | 193 / 0 | 193 / 0 | 192 / 1 | 193 / 4 |
| Service area, `cut_at_boundary`: mean / largest area difference (%) | 0.06 / 0.65 | 0.11 / 0.65 | 0.26 / 1.41 | 0.69 / 3.30 |
| Service area, `overlap`: mean / largest area difference (%) | 8.4 / 32.4 | 8.3 / 32.1 | 17.4 / 106.9 | 22.3 / 77.7 |

The car run at 5 m also read `examples/perf/groningen_routes.csv` (25
routes). The profiles are `car_research_v3`,
`bicycle_cycle_path_preferred_v1` and `pedestrian_research_v1`.

- A cost counts as another cost when it differs by more than 0.01 plus
  1/2048 for each edge of the two routes. The largest differences of the
  bicycle and pedestrian runs are at junctions the profile cannot use: the
  point snaps to the nearest usable edge, 65 and 47 such pairs. They are
  held to the bound for coordinate routes. One of them snaps to another
  road.
- The pairs routed on the junction dataset only have an end whose eight
  nearest snap candidates in the uncompacted network are all on a part
  that the other end cannot reach. The junction dataset has fewer nodes,
  so its candidates reach further. No pair routed on the uncompacted
  dataset only.
- Of the 2,000 routes of a corpus made on the uncompacted dataset, `bench
  run` routes all at 1 m and all but 3 at 5 m. The 3 have an end that snaps
  to another road.

### Measured on Groningen

The values are for the Geofabrik Groningen extract (504,584 nodes and
1,040,431 directed edges without compaction).

Sizes and memory, with `examples/profiles/car_research_v3.yml`. The column
"Before" is the uncompacted dataset in the previous bundle format
(`NWSECB08`), which compressed its arrays and decoded them at load. The
other columns use the current format, which the engine reads in place (see
[Bundle format](../concepts/state-layout.md#bundle-format)). Its files are
larger and its process memory is smaller.

| | Before | No compaction | 0 m | 1 m | 5 m |
| --- | --- | --- | --- | --- | --- |
| Nodes | 504,584 | 504,584 | 504,553 | 355,264 | 273,319 |
| Directed edges | 1,040,431 | 1,040,431 | 1,040,372 | 755,695 | 598,470 |
| CCH shortcuts | 5,225,305 | 5,225,305 | 5,224,529 | 4,459,709 | 4,023,886 |
| Topology bundle (MB) | 6.30 | 78.85 | 78.84 | 57.22 | 45.29 |
| Acceleration bundle (MB) | 66.75 | 66.75 | 66.74 | 53.08 | 45.44 |
| Metric bundle of the profile (MB) | 31.12 | 105.57 | 105.56 | 80.85 | 68.31 |
| Source bundle (MB) | 2.24 | 2.24 | 2.24 | 3.07 | 3.45 |
| All bundles (MB) | 106.49 | 253.48 | 253.46 | 194.28 | 162.56 |
| Resident memory of `api serve` after load (MB) | 260.4 | 29.6 | 29.5 | 29.9 | 29.4 |
| Resident memory after 2,000 locates and 400 routes (MB) | 371.4 | 292.0 | 292.2 | 234.0 | 202.9 |

Each memory value is the median of 3 runs; the column "Before" is one run.
The points of the runs in the two formats differ. Resident memory has two
parts: process memory, and pages of the mapped bundles. Of the resident
memory of the uncompacted dataset after load, 6 MB is process memory; it
was 209 MB. After the requests, 58 MB is process memory. The rest is file
pages. They count only where requests touched them, the kernel can drop
them, and processes that serve the same dataset share them.

Speed, with `examples/profiles/car_north_nl_2026_05.yml`. These values are
from before the mapped bundle format and were not measured again. Times
are medians of 3 imports and 5 benchmark runs, taken in turn on a machine
that ran other work at the same time, so differences of 10 to 20 percent
are noise. The import rows are from 2026-12-11.

| | No compaction | 0 m | 1 m | 5 m |
| --- | --- | --- | --- | --- |
| Import time (s) | 7.07 | 7.32 | 7.03 | 6.71 |
| Peak memory of the import (MB) | 288 | 291 | 291 | 290 |
| Route, mean (ms) | 0.451 | 0.406 | 0.431 | 0.340 |
| Route with geometry, mean (ms) | 0.398 | 0.422 | 0.349 | 0.326 |
| 200 x 200 matrix (ms) | 591 | 621 | 578 | 487 |

Snapping, for 2,000 random points in the bounding box of the province, of
which 1,277 snap within 500 m (car profile, `/v1/locate`):

| | 0 m | 1 m | 5 m |
| --- | --- | --- | --- |
| Points that snap in one dataset only | 0 | 0 | 0 |
| Largest change of the snap distance (m) | 0.00 | 0.97 | 4.81 |
| Snapped position within the tolerance | 1,277 | 1,190 | 1,185 |
| The same, of the 225 points within 25 m of the network | 225 | 225 | 224 |
| Movement of the snapped position, 95th percentile (m) | 0.00 | 1.53 | 6.68 |
| Movement of the snapped position, largest (m) | 0.00 | 887 | 887 |

The point that moves 887 m is 459 m from two roads on opposite sides.

Route costs:

- Between nodes that the 1 m and the 5 m build both keep, 869 routable
  pairs of 2,000 random pairs have the same distance, travel time and
  generalized cost as without compaction, at 1 m and at 5 m (exact engine,
  measured before the layout change). The ignored test
  `real_extract_routes_between_kept_nodes_do_not_change` in `crates/ingest`
  repeats this for any extract.
- 400 random coordinate pairs between the points above, 386 of them
  routable without compaction. At 0 m all 386 have the same distance,
  travel time and cost. At 1 m the median relative cost difference is
  0.0003 percent, the 95th percentile 2.6 percent and the largest 8.7
  percent. At 5 m these are 0.006, 4.6 and 43.7 percent. Three more pairs
  are routable at 1 m and at 5 m.
- The larger differences are not from the edge costs. In the cases that
  were inspected, the route without compaction passes its destination,
  makes a U-turn at the next shape node and comes back. With compaction the
  next node is further away. Of 331 routes whose two ends snap to the same
  place at 1 m, 43 differ by more than 1 cost unit.

## Update an OSM dataset

An OSM PBF import keeps the source objects that updates need. Apply OSM
change files (Geofabrik daily diffs, OSM replication diffs) instead of a full
re-import.

```mermaid
flowchart LR
    A[Source snapshot<br/>+ previous topology] --> B[Apply change files in order<br/>or scan a newer extract]
    B --> C[Rebuild the topology<br/>with the import code]
    C --> D{Fill growth above<br/>--max-fill-growth?}
    D -->|no, or --reorder never| E[Patch the previous CCH order]
    D -->|yes, or --reorder always| F[Full nested dissection]
    E & F --> G[Contract the CCH]
    G --> H[Write new bundles]
    H --> I[Recompile profiles<br/>or reload the API]
```

=== "CLI"

    1. Apply the change files:

        ```bash
        cargo run -p netweevil-cli -- dataset update \
          --dataset groningen_2026_05 \
          --diff groningen-updates/000/002/735.osc.gz groningen-updates/000/002/736.osc.gz
        ```

        Alternatively, rebuild from a newer extract of the same area:

        ```bash
        cargo run -p netweevil-cli -- dataset update \
          --dataset groningen_2026_05 --source groningen-latest-routing.osm.pbf
        ```

    2. Recompile the profiles, or send `POST /v1/workspace/reload` to a
       running API.

=== "HTTP"

    1. Upload the change files or the new extract.
    2. Send `POST /v1/workspace/datasets/{id}/update` with
       `{diffs: [...]}` or `{source: "<pbf>"}`. Optional fields are
       `reorder` (`auto`, `always`, `never`) and `max_fill_growth`.

    The job runs `dataset update`. When the dataset is loaded, the API loads
    the updated build next to the running one. It swaps it in when it is
    ready. The previous runtime serves requests until the swap.

| Flag | Default | Meaning |
| --- | --- | --- |
| `--dataset` | required | Id of an imported OSM dataset |
| `--diff` | none | osmChange file (`.osc` or `.osc.gz`). Repeat to apply several in order |
| `--source` | none | A newer `.osm.pbf` extract of the same area, instead of change files |
| `--reorder` | `auto` | `auto`, `always` or `never` |
| `--max-fill-growth` | 1.1 | Fill growth above which `--reorder auto` reorders |

`POST /v1/workspace/reload` reloads the loaded selection from disk, for
example after a CLI `dataset update`. It recompiles the profiles that were
compiled for the previous topology. The previous runtime serves requests
until the swap. The reload carries the live traffic state over.

### Source snapshot

An OSM import reads the extract in three passes, each decoded on all cores:
the relations, then the ways, then only the nodes that the kept ways and
relations refer to. Its memory therefore follows the routable network, not
the size of the extract. Right after the scan, before the topology and CCH
builds, it writes a source snapshot to `.netweevil/bundles/source` next to
the other bundles. The topology and name bundles are written before the CCH
build starts, so the build does not hold them.

Peak resident memory and time of `dataset import` without compaction, on 16
cores with other work on the machine. "Before" is the previous build, run
in turn with the new one. The bundles of both are the same. Groningen and
Zuid-Holland are medians of 3 imports. For the Netherlands it is one
import before and the mean of two after.

| | Directed edges | Peak before (MB) | Peak (MB) | Time before (s) | Time (s) |
| --- | --- | --- | --- | --- | --- |
| Groningen | 1,040,431 | 705 | 290 | 10.4 | 8.3 |
| Zuid-Holland | 3,803,876 | 2,076 | 677 | 45.5 | 32.4 |
| Netherlands | 27,599,162 | 11,071 | 3,635 | 334 | 237 |

The snapshot holds:

- the position of each node that a routable way, a turn restriction or an
  admin boundary way refers to. Topology nodes store only their OSM id,
  because the topology bundle already holds their coordinates;
- the routable ways as classified records. Id, node list and name are
  separate columns. The other data is interned. This includes guidance tags,
  vehicle restrictions, destination-only and conditional access, and the ids
  of their temporal rule sets;
- the turn-restriction relations, one record per kind, mode set and
  condition, and the temporal rule sets that they and the ways use;
- the traffic-signal and motorway-junction nodes, and the routable ways on
  bridges or in tunnels;
- the `boundary=administrative` relations and the node lists of their member
  ways, so updates assemble admin boundaries again;
- the numbers of nodes, ways and relations in the extract;
- the objects that change files touched since the import;
- the size and blob layout of the imported extract, and the paths of the
  boundaries file and the DEM of the import.

A change file lists only the objects that it touches. A modified way can
reference an unmodified node that no routable way used before. The update
reads such nodes (and new admin member ways) from the imported extract at
the dataset's source path, so keep that file in place while you apply change
files. The update refuses to run when it needs the extract and the file
there differs from the imported one.

!!! note
    The snapshot does not store raw tags. Changed objects arrive with all
    their tags. A classifier change requires a full re-import.

As a guide, the snapshot of the unfiltered Groningen province extract
(56 MB) is about 2 MB.

### Apply changes

The update does these steps:

1. It restores the source state from the snapshot and the previous topology.
2. It applies each change file in order. Deletions remove the object.
   Creations and modifications replace it with the newest version in the
   file, as `osmium apply-changes` does. With `--source`, it scans the new
   extract instead, which also becomes the extract later updates read from.
3. It reads the nodes and admin member ways that the changes newly refer to
   from the imported extract, and writes the new source snapshot.
4. It rebuilds the topology with the import code.

The topology is identical to a full import of `osmium apply-changes
base.osm.pbf changes...`. Rule-set ids depend on the order in which a scan
interns them. After each scan or change set, the state renumbers them as a
full import does: ways by id, forward before reverse, then restriction
relations by id. Thus the updated topology carries the same ids.

Updates read the boundaries file and the DEM again from the recorded paths.
They refuse to run when either file is missing. They resample the DEM, write
a new elevation raster, and assign time zones and admin areas again.

!!! warning
    An update applies whatever the recorded paths hold. Replace the
    boundaries file or the DEM only together with a full re-import.

### Reuse of the CCH order

The elimination order depends only on the topology. An edge state keeps its
previous rank when its identity survives: source way, OSM tail and head node,
and occurrence. Otherwise it takes an unclaimed state over the same node pair
(way splits and merges).

- A new state goes directly after its highest-ranked neighbor that already
  has a place. A state next to both sides of a separator goes into that
  separator. A state inside a cell stays there.
- States that only other new states reach go in breadth-first layers.
- Components with no reused state get a nested-dissection order and go first.

Contraction inserts each required shortcut for any order. Thus the hierarchy
stays complete and queries stay exact. Only the shortcut count depends on the
order.

Each update records the fill growth. The shortcut density of the last full
ordering predicts a shortcut count for the current edge count. The fill
growth is the actual shortcut count divided by that prediction.

- `--reorder auto` (default) reorders by nested dissection when the fill
  growth exceeds `--max-fill-growth`.
- `--reorder always` reorders each time. Use it for a scheduled full
  ordering.
- `--reorder never` always patches.

As a guide, one to two weeks of daily diffs on a province extract add less
than 1% of shortcuts relative to a fresh ordering. The recorded fill growth
follows the real excess for edits that add roads. Deletions also lower the
fresh count, so a change set with many closures underestimates it.

### Equivalence tests

`crates/ingest/src/update/tests.rs` imports a base extract and an
independently edited extract (written as PBF). It applies the change file to
the base and checks that:

- the topology bundle, edge names, topology metadata and source snapshot are
  equal to those of the full import;
- each sampled route has the same distance, time and generalized cost on the
  updated CCH engine, the exact engine of the full import and its CCH engine;
- a replacement extract with `--reorder always` gives the elimination order
  and shortcut count of the full import;
- chained change files build the same topology as one call with all files.

The synthetic edits cover:

- tag and speed changes;
- a closed road;
- a new road over new nodes;
- a moved node, a way split and a deleted node;
- a new signal;
- a new and a removed turn restriction;
- a building that becomes a road over nodes that were not in the topology.

The ingest grid completeness test also runs on a patched order.

`extract_update_matches_a_full_import` is an ignored test. It repeats the
comparison on a real extract with generated edits. It reads the extract from
`NETWEEVIL_UPDATE_TEST_PBF`. The default is
`datasets/groningen-260508-routing.osm.pbf`. Run it with a release build:

```bash
cargo test --release -p netweevil-ingest extract_update -- --ignored --nocapture
```

### Update time

An update skips the nested-dissection ordering that takes most of the import
time. As a guide, an update with one daily diff on a province extract takes a
few seconds, against tens of seconds for a full import. The update holds the
previous and the new build in memory at the same time. Thus its peak memory
is higher than that of an import.

## Related pages

- [Regions and elevation](regions-and-elevation.md).
- [Multilayer and temporal routing](multilayer-temporal-routing.md).
- [Traffic](traffic.md): traffic bundles bind to updated datasets by source
  feature id.
- [HTTP API reference](../api/reference.md) for the full schema.
