# State directory

NetWeevil writes all its state to one directory: `.netweevil/`. The state
directory is in the workspace. The workspace is the current directory of
the `netweevil` command. NetWeevil does not change source files.

The crate `netweevil-persist` defines the layout. The type
`WorkspacePaths` contains each path.

!!! tip
    `netweevil bootstrap` prints each directory of the state directory and
    its purpose. `GET /v1/workspace` sends the same list.

## Tree

```text
<workspace>/
└── .netweevil/
    ├── workspace.json                 # Selection that api serve loads without arguments
    ├── uploads/                       # Files uploaded through the web console
    ├── profiles/                      # Profiles written in the web console (YAML)
    ├── datasets/
    │   └── <dataset_id>.json          # Dataset manifest
    ├── compiled_profiles/
    │   └── <dataset_id>-<profile_id>.json   # Compiled profile manifest
    ├── transit_feeds/
    │   └── <feed_id>.json             # Transit feed manifest
    ├── transit_catalog/
    │   ├── catalog.json.gz            # Feed catalogue of transit catalog update
    │   ├── sources.json               # Revisions of its sources
    │   ├── credentials.toml           # Your keys, readable only by you
    │   ├── downloads/<feed_id>.json   # Download record of a catalogue feed
    │   └── files/<feed_id>.gtfs.zip   # Files for catalog: references and API jobs
    ├── transit-networks/
    │   ├── feed-sets.json             # Named feed sets
    │   ├── realtime-sources.json      # GTFS Realtime sources, readable only by you
    │   ├── link-corrections.json      # Corrections of the links between feeds
    │   ├── link-tables.json           # Index of the routed link tables
    │   └── links-<dataset>-<profile>-<feed>-<feed>.bin  # Routed walks between two feeds
    ├── transit_edits/
    │   └── <edit_id>/<version>.json   # Timetable edit, one file for each version
    ├── gtfs_scenarios/
    │   ├── <scenario_id>.json         # GTFS editor scenario
    │   └── <scenario_id>.gtfs.zip     # Exported scenario
    ├── planner/                       # Scenario planner, one file per version
    │   ├── parts/<id>/<version>.json
    │   ├── scenarios/<id>/<version>.json
    │   ├── plans/<id>/<version>.json
    │   ├── edits/<id>/<version>.json  # Edit log, one file per entry
    │   └── changes/<name>.osc         # Edits that were applied to a dataset
    ├── dataset_states/
    │   └── <dataset_id>/<n>.json      # Manifest of an earlier state
    ├── traffic/
    │   └── <traffic_id>.json          # Historical traffic manifest
    ├── cell_layers/
    │   └── <layer_id>.json            # H3 cell layer
    ├── indoor_sites/
    │   └── <site_id>.json             # Indoor site manifest
    ├── terrain/                       # Prepared DEM tiles that the API serves
    ├── runs/
    │   ├── <run_id>.json              # Run manifest
    │   ├── <run_id>-result.json       # Result when --out is not given
    │   └── plan-<plan_id>-<time>/     # Results of a plan job, one file per analysis
    ├── reports/                       # Rendered reports
    └── bundles/
        ├── topology/      topology-<dataset_id>-<build>.bin
        ├── names/         edge-names-<dataset_id>-<build>.bin
        ├── acceleration/  acceleration-<dataset_id>-<build>.bin
        ├── elevation/     elevation-<dataset_id>-<build>.bin
        ├── source/        source-<dataset_id>-<build>.bin
        ├── metrics/       metric-<dataset_id>-<profile_id>.bin
        ├── transit/       transit-<feed_id>.bin or transit-<feed_id>.patterns, transfers-<feed_id>-<dataset_id>-<profile_id>.bin
        ├── traffic/       traffic-<traffic_id>.bin
        ├── tracks/        <dataset_id>.bin
        └── indoor/        <site_id>/input.json, <site_id>/graph.bin
```

`<build>` is a random 12-character id. Each import of a dataset gets a new
build id.

## Manifests and bundles

NetWeevil keeps two types of files:

- A **manifest** is a JSON file. It describes one item and refers to its
  bundles by path and bundle id.
- A **bundle** is a binary `.bin` file. It contains the large arrays of one
  item.

```mermaid
flowchart LR
    dm["datasets/&lt;dataset_id&gt;.json"]
    cm["compiled_profiles/&lt;dataset_id&gt;-&lt;profile_id&gt;.json"]
    rm["runs/&lt;run_id&gt;.json"]
    top[(topology bundle)]
    names[(edge-name bundle)]
    acc[(acceleration bundle)]
    elev[(elevation bundle)]
    src[(source bundle)]
    met[(metric bundle)]
    res[result file]

    dm --> top
    dm --> names
    dm --> acc
    dm -. with --dem .-> elev
    dm -. OSM only .-> src
    cm --> met
    cm -. topology bundle id .-> top
    rm --> res
    rm -. compiled profile bundle id .-> met
```

| Directory | Written by | Contents |
| --------- | ---------- | -------- |
| `datasets/` | `dataset import`, `dataset update` | One dataset manifest for each dataset. |
| `bundles/topology/` | `dataset import` | Nodes, directed edges, edge attributes and turn restrictions. |
| `bundles/names/` | `dataset import` | Street names, route numbers, lanes and signposts. The engine reads them only when a request needs them. |
| `bundles/acceleration/` | `dataset import` | The edge order and the CCH shortcut structure. See [Routing engine](routing-engine.md). |
| `bundles/elevation/` | `dataset import --dem` | The cropped DEM raster for height queries. |
| `bundles/source/` | `dataset import` (OSM PBF only) | The OSM source objects that `dataset update` applies change files to. |
| `compiled_profiles/` | `profile compile` | One manifest for each pair of dataset and profile. It contains the full profile document. |
| `bundles/metrics/` | `profile compile` | The per-edge metrics, the CCH weights and the search arrays of a compiled profile. |
| `transit_feeds/`, `bundles/transit/` | `transit import`, `transit transfers build` | Transit feed manifests, timetables and transfer tables. |
| `transit_catalog/` | `transit catalog update`, `transit fetch`, `catalog:` references | The updated feed catalogue, download records and downloaded files. `transit fetch` keeps its zip files in `datasets/` of the workspace. See [Transit feed catalogue](../guides/transit-catalogue.md). |
| `transit-networks/` | `transit feed-set`, `transit realtime add`, `transit links correct`, `transit links build`, the feed sets and links of the API | Feed sets, live data sources, link corrections and routed link tables for journeys over several feeds. Each file is absent until it is needed. See [Transit feeds](transit-feeds.md). |
| `transit_edits/` | `transit edit save`, `PUT /v1/transit-edits/{edit_id}` | Timetable edits. A stored version does not change. See [Timetable edits](transit-edits.md#storage). |
| `bundles/tracks/` | `transit edit tracks` | Rail tracks of a dataset, for new lines that follow rail. |
| `traffic/`, `bundles/traffic/` | `traffic import` | Historical traffic speeds. |
| `cell_layers/` | `h3 layer import`, `h3 layer paint`, the Cells tool | H3 cell layers: one JSON file for each layer with named columns and one value for each cell. |
| `indoor_sites/`, `bundles/indoor/` | `indoor import` | Indoor site manifests (anchor, levels, entrances), engine inputs in local metres and compiled indoor graphs. |
| `runs/` | `analyze`, `experiment`, `simulate` | Run manifests and result files. |
| `reports/` | `report render` | Rendered reports. |
| `uploads/`, `profiles/`, `gtfs_scenarios/` | The web console | Uploaded files, profiles and GTFS editor scenarios. |
| `workspace.json` | `api serve` with arguments, the web console | The selected dataset, profiles, transit feeds and traffic set. |

A dataset imported with `--compact` has a `compaction` object in its
manifest: the tolerance in metres, the node and edge counts of the source,
the counts removed, the nodes kept by the crossing and turn rules, and the
largest deviation. Its topology, acceleration and metric bundles are in the
same format as those of other datasets. They hold fewer nodes and edges. Its
source bundle also holds the removed nodes, so `dataset update` and
`dataset compact` can rebuild the dataset. A manifest without `compaction`
describes a dataset with every source node. See
[Compact a dataset](../guides/datasets.md#compact-a-dataset).

A dataset imported with `--compact=junction` has `"mode": "junction"` in
that object, with the number of polyline points and the largest shift along
an edge. Its topology bundle has for each edge a polyline row and a
direction bit, the offsets of the rows, and the points. A point is a longitude and a latitude in 1e-7
degrees, the share of the edge length before it, and a height. Both
directions of an edge share one row. These sections are empty in a dataset
without polylines.

## Transit feeds of the catalogue

The manifest of a feed from the [feed catalogue](../guides/transit-catalogue.md)
has an object `origin`:

| Field | Contents |
| --- | --- |
| `catalog_id`, `catalog_revision` | The id in the catalogue and the revisions of the sources |
| `url`, `source` | The address without keys. `source` is `publisher` or `transitous_mirror` |
| `downloaded_at`, `etag`, `last_modified`, `sha256`, `size_bytes` | The download |
| `license`, `attribution` | The licence, or `unknown`, and the text to show with results |
| `applied_options`, `other_options` | Options of the feed list that the import applied, and those that it did not apply |
| `clip`, `extend_calendar`, `whole_calendar` | Options of the import, for `transit fetch --update` |

A manifest without `origin` describes a feed from a local file.

## Transit timetables

The field `timetable` of a transit feed manifest names the layout of its
timetable file. A manifest without the field is in the default layout.

| `timetable` | File | Use |
| --- | --- | --- |
| absent | `transit-<feed_id>.bin` | The loader reads the whole file and expands it to one record for each ride and service date. |
| `patterns` | `transit-<feed_id>.patterns` | The loader maps the file. Queries read the arrays in place. |

A `.patterns` file starts with the bytes `NWTRPT01`. Then follow the length
of the header, the number of arrays, the offset and length of each array,
the header and the arrays. Each array starts at a multiple of 64 bytes. The
arrays hold:

- The stops, a grid of the stops, and the walks of up to 500 m between
  stops.
- The patterns: the route, the stops with their pickup and drop-off flags,
  and the trips in order of departure. The trips of a pattern never overtake
  each other.
- The trips: the start time in seconds of the service day, the number of a
  travel-time profile, and the number of a set of service dates. Trips with
  equal travel times share a profile. Trips that run on the same dates share
  a set.
- The profiles: the arrival and departure at each call, in seconds after
  the start of the trip.
- For each stop, the patterns that call there.
- The transfer rules, routes, trip ids, headsigns and shapes.

Times are 32-bit numbers. Trips of the national feed of the Netherlands last
up to 69,900 seconds, which is more than a 16-bit number can hold.

To change the layout of a feed, import it again with the same name. The
import removes the file of the other layout. See
[Choose a timetable layout](../guides/transit.md#choose-a-timetable-layout).

## Compiled profiles

A compiled profile manifest has the id `<dataset_id>-<profile_id>`. It
contains:

- The dataset id and the profile id.
- The full profile document.
- The topology bundle id of the dataset at compile time.
- The path of the metric bundle.

The metric bundle contains everything that the engine reads for the
profile:

- The travel time and the cost of each edge, and the cost components.
- The CCH weights.
- The search arrays: the edges at each node that the profile can use, the
  cost of each edge, the allowed turns from edge to edge with their costs
  and times, the same turns in reverse, and the snapping tree.

An engine reads these arrays in place. It calculates them only for metrics
made in memory, such as traffic, avoid sets and request vehicles.

`netweevil analyze` finds the compiled profile that has the same dataset id
and the same profile document as the command. If the profile document
changes, compile the profile again.

## Run manifests

The CLI writes a run manifest for each analysis to `runs/<run_id>.json`.
The `run_id` is a UUID. A run manifest contains:

- The run kind and the status.
- The dataset id, the profile id and the compiled profile bundle id.
- The path of the request file and the effective request.
- The path of the result file.
- The software version and the engine description.

The engine is deterministic. The dataset source extract, the profile
document and the effective request are sufficient to calculate the same
result again.

## Bundle format

All bundles use one sectioned binary format with the magic number
`NWSECB09`. A bundle has two kinds of sections:

- **Raw sections** hold the arrays that queries read, as the engine reads
  them: uncompressed, little-endian and aligned to 64 bytes. The engine maps
  the file and uses these arrays in place. A load does not decode, copy or
  scan them.
- **Encoded sections** hold small tables and data that queries rarely read:
  names, turn restrictions, schedules, source attributes and the source
  snapshot. They use lossless column encodings and deflate compression.

| Bundle | Raw arrays |
| --- | --- |
| Topology | Nodes, edges and their attribute columns, the edges at each node, the edges that follow each edge, the grid of nodes, components, areas, time zones, grades, edge polylines |
| Acceleration | The CCH hierarchy |
| Metric | Edge metrics, cost components, CCH weights, the search arrays of the profile |

The mapped pages are file-backed. A process holds in memory only the pages
that its requests read. Processes that load the same bundle share them, and
the operating system can drop them under memory pressure.

The files are thus larger than compressed ones, and a load is short. On the
Groningen extract the bundles of a dataset with one profile take 253 MB, and
the engine loads them in 7 ms. The earlier format took 106 MB and 1.34 s.
On the Netherlands extract (27.6 million directed edges) they take 6.79 GB
and load in 0.03 s. The earlier format took 3.05 GB and 53 s. These times
are with the files in the page cache. The first requests read pages of the
files, so they are slower than later ones.

Some columns are left out when they say nothing: the heights of a dataset
without heights, the source attribute rows of a dataset without source
attributes, and the component of each edge when it is that of its first
node. The row offsets of the CCH are 32-bit while the arc count is below
2^32, and 64-bit above.

The process that writes a bundle checks its arrays: each index refers to an
existing item, and each offset array ascends. A reader checks the array
lengths and the ends of the offset arrays. It does not read the arrays to
check them. Facts that need a scan, such as a CCH weight that overflows, are
in the header of the bundle.

Two profiles on one dataset often have equal search arrays, for example the
same usable edges. The header has a fingerprint of each array. An engine
that loads both profiles uses one copy.

The example `bundle_sizes` of the crate `netweevil-persist` prints the size
of each section of a bundle and of each array once loaded:

```bash
cargo run --release -p netweevil-persist --example bundle_sizes -- \
  .netweevil/bundles/topology/topology-<dataset_id>-<build>.bin \
  .netweevil/bundles/acceleration/acceleration-<dataset_id>-<build>.bin
```

!!! note
    A running process keeps its mapped bundles open. Imports and compiles
    write a new file and rename it into place, so they never change a file
    that a process reads.

!!! warning
    NetWeevil reads only the current bundle format. A bundle in a different
    format causes an error with a re-import instruction. Import the dataset
    again and compile the profiles again.

## Clean the state directory

Each profile change makes a new metric bundle. Each import makes new dataset
bundles. To remove the files that no manifest uses:

1.  List the files that the command removes:

    ```bash
    netweevil cache prune --dry-run
    ```

2.  Remove the files:

    ```bash
    netweevil cache prune
    ```

`cache prune` removes stale compiled profiles and bundle files that no
manifest refers to. It keeps the bundles of saved dataset states, and it does
not remove transit bundles.

To remove all state, delete the `.netweevil/` directory. The next command
creates the directory again.

!!! note
    The repository `.gitignore` file excludes `/.netweevil/`. Do not commit
    the state directory.
