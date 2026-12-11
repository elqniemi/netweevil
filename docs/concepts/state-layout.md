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
    ├── gtfs_scenarios/
    │   ├── <scenario_id>.json         # GTFS editor scenario
    │   └── <scenario_id>.gtfs.zip     # Exported scenario
    ├── traffic/
    │   └── <traffic_id>.json          # Historical traffic manifest
    ├── cell_layers/
    │   └── <layer_id>.json            # H3 cell layer
    ├── indoor_sites/
    │   └── <site_id>.json             # Indoor site manifest
    ├── terrain/                       # Prepared DEM tiles that the API serves
    ├── runs/
    │   ├── <run_id>.json              # Run manifest
    │   └── <run_id>-result.json       # Result when --out is not given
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
| `bundles/metrics/` | `profile compile` | The per-edge metrics of a compiled profile. |
| `transit_feeds/`, `bundles/transit/` | `transit import`, `transit transfers build` | Transit feed manifests, timetables and transfer tables. |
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
an edge. Its topology bundle has the tag `topology_v3` and three more
sections: for each edge a polyline row and a direction bit, the offsets of
the rows, and the points. A point is a longitude and a latitude in 1e-7
degrees, the share of the edge length before it, and a height. Both
directions of an edge share one row. A dataset without polylines is written
as `topology_v2`.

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

The metric bundle contains only per-edge metrics. It does not contain CCH
weights. An engine calculates the CCH weights when it loads the profile.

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
`NWSECB08`. Most sections use lossless column encodings and deflate
compression. The arrays that searches read directly (the CCH hierarchy and
the customized weights) are raw sections: uncompressed, aligned, and read in
place from the memory-mapped file. These pages are file-backed. Processes
that load the same bundle share them, and the operating system can drop them
under memory pressure.

A bundle stores no array that the reader can rebuild from the others, and
no value wider than it needs:

- Node coordinates are deltas of whole 1e-7 degrees when every coordinate
  is such a value, as in OSM data. This is exact and takes about 2 bytes for
  each coordinate. Other coordinates are stored as 64-bit values.
- The topology bundle leaves out the list of edges at each node and the
  list of edges that follow each edge. Both follow from the two end nodes
  of each edge. The reader rebuilds them at load and holds them as process
  memory. A topology whose lists differ from the rebuilt ones stores them.
- The acceleration bundle stores the three row-offset arrays of the CCH as
  32-bit values while the arc count is below 2^32, and as 64-bit values
  above. Customized weights name the hierarchy by a key that does not
  depend on the width.
- Ascent and descent of each edge are constant columns in a dataset without
  heights, and the loaded dataset holds no array for them. The component
  of an edge is that of its first node, and is stored only when it differs.

Each bundle starts with a tag that names its layout. The reader accepts the
tags `topology` and `acceleration` of earlier builds (stored adjacency
lists, 64-bit offsets) next to the current `topology_v2`, `topology_v3`
(junction datasets) and `acceleration_v2`, so a dataset that an earlier build imported loads
without a re-import. A new import writes the current layout. On the
Groningen extract the current layout takes 106 MB for all bundles of an
uncompacted dataset with one profile. The earlier layout took 139 MB.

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
manifest refers to. It does not remove transit bundles.

To remove all state, delete the `.netweevil/` directory. The next command
creates the directory again.

!!! note
    The repository `.gitignore` file excludes `/.netweevil/`. Do not commit
    the state directory.
