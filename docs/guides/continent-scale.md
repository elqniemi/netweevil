# Continent-scale routing

This guide shows how to route on a data set of the size of a continent on a
laptop. The files of such a data set are several times larger than the memory
of the laptop. The engine maps the files and reads the parts that a search
needs.

The import and the profile compile of a continent need more memory than a
laptop has. Run them on a larger machine and copy the workspace.

## Assumptions

| Term | Meaning in this guide |
| --- | --- |
| Laptop | 16 GiB (17 GB) of memory, 8 cores, an SSD with 300 GB free |
| Continent | The Geofabrik extract of Europe: about 30 GB of OSM PBF |
| Larger machine | A workstation or a server with the memory that [Prepare the data set](#prepare-the-data-set) gives |

The extract of Europe is 21 times the size of the extract of the Netherlands
(1.4 GB). No import of Europe was run for this guide. The measurements are
from the Netherlands and Nordrhein-Westfalen (0.9 GB). Each number for Europe
is an estimate and has the mark *est.* Sizes are in decimal units: 1 GB is
10^9 bytes.

An estimate for Europe is a range:

- The low value is the value of the Netherlands times 21. It applies if
  Europe has as many roads for each byte of extract as the Netherlands
  (19 directed edges for each kB).
- The high value is the value of Nordrhein-Westfalen times 33. It applies if
  Europe has as many roads for each byte as Nordrhein-Westfalen (30 directed
  edges for each kB).

## What runs on the laptop

| Step | Laptop | Memory for Europe (*est.*) |
| --- | --- | --- |
| `dataset import` | No | 60 to 111 GB; 39 to 87 GB with `--compact=junction` |
| `profile compile` | No | 95 to 145 GB; 55 to 85 GB with `--compact=junction` |
| Routes, small matrices and service areas | Yes | Below 1 GB of heap. The files are read from disk |
| `api serve` at rest | Yes | Below 0.1 GB of heap |

## Prepare the data set

Do these steps on the larger machine.

1. Import the extract. `--compact=junction` halves the number of edges, the
   size of the files and the memory of the next step. See
   [Compact a dataset](datasets.md#compact-a-dataset) for the effects on
   results.

    ```bash
    netweevil dataset import datasets/europe-latest.osm.pbf \
      --name europe --compact=junction
    ```

2. Compile each profile that the laptop will use:

    ```bash
    netweevil profile compile --dataset europe \
      --profile examples/profiles/car_research_v3.yml
    ```

    For a data set with 2^26 (67,108,864) directed edges or more, the compile
    also stores the lower-bound weights of the hierarchy in the compiled
    profile. The engine uses them for routes that a multi-edge turn
    restriction blocks. A smaller data set builds them in memory on the first
    such route.

    A profile that an earlier version compiled has no stored weights. Compile
    it again with this command.

    `api serve` and the workspace operations of the API store the weights
    too when they compile a profile.

3. Copy the `.netweevil` directory of the workspace to the laptop:

    ```bash
    rsync -a --info=progress2 .netweevil/ laptop:work/europe/.netweevil/
    ```

    The manifests in `.netweevil` contain absolute paths of the bundle
    files. When such a path does not exist, NetWeevil uses the file with the
    same relative path below the `.netweevil` directory of the current
    workspace. Thus the copy can have a different path from the original.

### The memory check

`dataset import` of an OSM extract and `profile compile` estimate the memory
that they need before they start. The estimate of an import comes from the
size of the extract. The estimate of a compile comes from the sizes of the
topology and hierarchy bundles. Each estimate is a range, because networks
differ in the number of roads for each byte.

The commands compare the estimate with the memory of the machine. The memory
of the machine is its RAM and swap space, or the limit of the control group
of the process if that limit is lower.

| Condition | Result |
| --- | --- |
| The low value is more than the memory | The command stops before it starts. The error gives both numbers |
| Only the high value is more than the memory | The command prints a warning and continues |
| The high value is less than the memory | No message |

This is the error for the extract of the Netherlands with a memory limit of
760 MiB:

```text
Error: this import needs about 3.0 GB to 5.4 GB of memory; this machine has
0.8 GB (the memory limit of its control group). Import on a machine with
more memory and copy the workspace, or import with `--compact=junction`,
which needs about a quarter less. `--skip-memory-check`
(NETWEEVIL_MEMORY_CHECK=off) imports anyway
```

Without the check, the operating system stops such a process after some
time and the process prints no message.

The check reads `/proc/meminfo` and the control group files of Linux. On
other systems the commands do not make the check. Imports through the API
make the same check. Overture and GeoPackage imports have no estimate.

## Route on the laptop

Use the copied workspace as any other workspace:

```bash
cd work/europe
netweevil analyze route --dataset europe \
  --profile examples/profiles/car_research_v3.yml \
  --request route.json --out route.geojson
netweevil api serve --dataset europe \
  --default-profile examples/profiles/car_research_v3.yml
```

Use the same profile file that the larger machine compiled. The CLI stops
with an error when the file differs from the compiled profile. `api serve`
compiles a changed or missing profile when it starts, and a compile does not
fit in the memory of the laptop.

### Search memory

A search keeps one cost and one link for each state that it reaches. A state
is a directed edge. The engine has two forms for this memory:

| Form | Memory | Use |
| --- | --- | --- |
| `dense` | One array entry for each state of the network. The operating system commits the entries that a search writes | Fastest. The default below 2^26 states |
| `sparse` | Pages of entries that the engine allocates when a search writes to them. The engine releases the pages after the search | The default from 2^26 states |

With `sparse` memory the engine also:

- keeps the triangles that it found while it unpacked routes in a cache of
  at most 40 MB, not in a table with 12 bytes for each hierarchy arc;
- reads the lower-bound weights from the compiled profile when the profile
  stores them.

Both forms give the same results. `sparse` is slower: on the Netherlands a
route takes 1.2 ms with `dense` and 1.7 ms with `sparse` (average of 1000
routes on one thread, pages in the cache).

`NETWEEVIL_SEARCH_MEMORY` selects the form for a process:

```bash
NETWEEVIL_SEARCH_MEMORY=sparse netweevil api serve --dataset netherlands
```

`profile compile` uses the same setting to decide if it stores lower-bound
weights.

### Profiles without lower-bound weights

When the compiled profile stores no lower-bound weights, the engine does
this on the first route that a multi-edge turn restriction blocks:

| Setting | Data set | Engine |
| --- | --- | --- |
| `auto` | Below 2^26 directed edges | Builds the weights in memory. This is the behavior of earlier versions |
| `auto` | 2^26 directed edges or more | Builds the weights in memory if they need at most half of the memory of the machine. Otherwise it searches without them and logs a warning |
| `dense` | Any | Builds the weights in memory |
| `sparse` | Any | Searches without them and logs a warning |

The warning goes to the log. Set `RUST_LOG=warn` to see it on stderr.

The weights need 8 bytes for each arc pair: 0.90 GB for the Netherlands and
19 to 26 GB for Europe (*est.*).

A search without the weights is exact but slow, and it can label a large
part of the network. On the Netherlands with `sparse` and no stored weights,
300 routes used 1.7 GB of heap and about 80 ms for each route on average.
With stored weights they used 0.05 GB and 2 ms. Do not use a continent with
a profile that has no stored weights.

### The first requests are slow

The engine reads a page of a bundle from disk when a search first needs it.
The operating system keeps the pages in its cache while memory is free.

- A route on the Netherlands reads about 230 pages when no page is in the
  cache. On a hard disk this takes 2.5 s. On an SSD the estimate is 0.03 to
  0.1 s (*est.*).
- A route takes about 1 ms when the pages are in the cache.
- A run of 60 routes with no page in the cache reached 0.15 GB of resident
  memory, with a limit of 0.80 GB and 7.7 GB of files.
- On the laptop, about 12 GB of a continent stay in the cache. Routes in
  one region stay fast. A route in a new region reads from disk again.

Do not put the workspace on a hard disk or on a network file system.

## Options

| Option | Values | Effect |
| --- | --- | --- |
| `NETWEEVIL_SEARCH_MEMORY` | `auto` (default), `dense`, `sparse` | Form of the search memory. `auto` is `sparse` from 2^26 directed edges. Applies to every command, also to `api serve` and `profile compile` |
| `--skip-memory-check` | flag of `dataset import` and `profile compile` | Start although the estimate is more than the memory of the machine |
| `NETWEEVIL_MEMORY_CHECK` | `on` (default), `off` | `off` has the effect of `--skip-memory-check` for every import and compile of the process, also for imports through the API |

## Scaling table

The Netherlands has 13,457,655 nodes, 27,599,162 directed edges and
224,529,334 hierarchy arcs. Nordrhein-Westfalen has 13,349,395 nodes,
27,126,003 directed edges and 199,646,537 hierarchy arcs. The estimate for
Europe is 285 to 435 million nodes, 585 to 885 million directed edges and
4.8 to 6.5 billion hierarchy arcs (*est.*).

### Files

The engine maps these files. They use no heap. A page uses memory only
while it is in the cache of the operating system.

| File | Contents | Bytes for each directed edge | Netherlands | Europe (*est.*) |
| --- | --- | --- | --- | --- |
| Topology bundle | Nodes (24 B each), edges (20 B), way ids (8 B), adjacency, edge transitions (4 B each), regions, snapping grid of nodes | 76 | 2.10 GB | 44 to 67 GB |
| Hierarchy bundle | CCH order and rank (8 B for each edge), offsets (12 B), arc heads and tails (12 B for each arc pair) | 69 | 1.90 GB | 40 to 57 GB |
| Compiled profile | Edge metrics (16 B), cost weights (8 B for each arc pair), search arrays (48 B), snapping tree of edges (5 B) | 99 | 2.73 GB | 58 to 96 GB |
| Lower-bound weights in the compiled profile | 8 B for each arc pair | 32 | 0.90 GB | 19 to 26 GB |
| Edge names | Name table | 0.05 | 1.4 MB | 0.03 to 0.05 GB |
| Source snapshot | Data for `dataset update` and `dataset compact` | 2 | 0.06 GB | 1.2 to 1.9 GB |
| All files, one profile | | 278 | 7.69 GB | 163 to 248 GB |
| All files with `--compact=junction` | | | 4.47 GB | 95 to 146 GB |

The values with `--compact=junction` for the Netherlands are measured
without the lower-bound weights (3.87 GB). The lower-bound weights add
0.60 GB (*est.*).

### Memory and time of the steps

Heap is memory that the operating system cannot take back. The table gives
the peak of the heap, or the peak of the resident memory where the row says
so.

| Step | Netherlands, before | Netherlands, now | Europe now (*est.*) |
| --- | --- | --- | --- |
| `dataset import`, heap | 3.5 GB | 3.5 GB | 60 to 111 GB |
| `dataset import`, time | 4 min 46 s | no change | 2 to 3 h or more |
| `dataset import --compact=junction`, resident memory | 2.8 GB | 2.8 GB | 39 to 87 GB |
| `profile compile`, heap | 3.5 GB | 3.5 GB; 4.8 GB with lower-bound weights | 95 to 145 GB with lower-bound weights |
| `profile compile`, time | 19 s | 18 s; 29 to 35 s with lower-bound weights | 12 to 20 min or more |
| `profile compile` with `--compact=junction`, heap | 2.1 GB | 2.1 GB | 55 to 85 GB with lower-bound weights |
| Engine load, heap | 17 MB | 17 MB | Below 0.1 GB |
| Engine load, time | 0.2 to 0.5 s | no change | Seconds |
| `api serve` at rest, heap | 17 MB | 17 MB | Below 0.1 GB |
| `api serve` after 200 routes, heap | 1.0 GB | 0.06 GB (`sparse`) | Below 0.5 GB |
| 1000 routes, one thread, heap | 1.3 GB | 0.08 GB (`sparse`) | Below 0.5 GB |
| 1000 routes with geometry, 8 threads, heap | 1.4 GB | 0.15 GB (`sparse`) | Below 1 GB |
| Lower-bound weights of the first restricted route | 0.90 GB of heap, 10 s | 0.90 GB of file, 0 s (`sparse`) | 19 to 26 GB of file |
| Matrix, 30 origins and 30 destinations, heap | 1.2 GB | 0.27 GB (`sparse`) | Below 1 GB |
| 20 service areas of 15 minutes, heap | 0.25 GB | 0.08 GB (`sparse`) | Below 0.5 GB |

"Now" for the import and for a compile without lower-bound weights is the
same code as before. These steps got the memory check and no change in
memory.

The dense search memory reserves address space: 24 to 56 bytes for each
state for each thread that searches, and 12 bytes for each hierarchy arc.
For Europe the second part alone is 57 to 78 GB (*est.*). Linux with its
default overcommit setting refuses one allocation of that size on a machine
with 16 GB. The sparse search memory reserves less than 0.1 bytes for each
state.

### Latency of data sets below 2^26 directed edges

These data sets use the `dense` form, as before. The table gives the latency
of this version divided by the latency of the version before it, for
`bench run` with the workloads `route` and `route-geometry`: 1000 routes,
one pinned core, the two binaries in turn, medians of 6 to 8 runs.

| Data set | Workload | Mean | Median (p50) |
| --- | --- | --- | --- |
| Zuid-Holland | `route` | 1.005 | 1.003 |
| Zuid-Holland | `route-geometry` | 0.994 | 0.989 |
| Netherlands | `route` | 1.014 | 1.015 |
| Netherlands | `route-geometry` | 1.012 | 1.011 |

Two copies of one binary give values from 0.98 to 1.00 in the same
comparison.

## Index limits

Ids and offsets in the bundles have 32 bits unless the table says otherwise.

| Index | Limit | Netherlands | Europe (*est.*) | At the limit |
| --- | --- | --- | --- | --- |
| Nodes | 2^32 | 13.5 million | 285 to 435 million | The import stops with an error |
| Directed edges, which are the states of the hierarchy | 2^31 | 27.6 million | 585 to 885 million | The import stops with an error |
| Edge transitions | 2^32 | 64.9 million | 1.4 to 2.0 billion | The import stops with an error |
| Edge transitions in both directions, in the order build | 2^32 | 130 million | 2.8 to 4.1 billion; 1.5 to 2.3 billion with `--compact=junction` | The import stops with an error |
| Hierarchy arcs in one direction | none: the offsets change to 64 bits above 2^32 | 113 million | 2.4 to 3.3 billion | Wider offsets. The dense unpack table holds arc positions in 32 bits. Therefore a hierarchy with more arcs uses the sparse search memory, also with `NETWEEVIL_SEARCH_MEMORY=dense` |
| Length of a section of a bundle file | 2^64 bytes | | | |

The plain import of Europe can be near the limit of the edge transitions in
the order build. Use `--compact=junction`.

## Measurements under a memory limit

The Netherlands is 1/21 of Europe. A memory limit of 760 MiB (0.80 GB) for
the Netherlands is in proportion to the 16 GiB of the laptop for Europe.
`systemd-run` sets the limit:

```bash
systemd-run --user --scope -p MemoryMax=760M -p MemorySwapMax=0 \
  netweevil bench run --dataset netherlands \
  --profile examples/profiles/car_research_v3.yml \
  --corpus corpus.csv --workload route --limit 300
```

The bundles of the Netherlands have 7.7 GB. That is 10 times the limit.

| Run with a limit of 760 MiB | Before | Now, with `sparse` |
| --- | --- | --- |
| Engine load and 300 routes | Stopped by the system | Completes. 54 MB of heap |
| 300 routes with geometry, 8 threads | Stopped by the system | Completes. 63 MB of heap |
| Matrix, 50 by 50 | Stopped by the system | Completes. 0.32 GB of heap |
| 20 service areas of 15 minutes | Completes. 0.25 GB of heap | Completes. 0.08 GB of heap |
| 60 routes with no page in the cache | Not run | Completes. 0.15 GB resident at the peak, 229 page reads for each route |
| `dataset import` | Stopped by the system after 18 s | Error message in 0.2 s |
| `profile compile` (data set with `--compact=junction`) | Stopped by the system after 4 s | Error message in 0.2 s |

The compiled profile of these runs stores the lower-bound weights. The
routes, the matrix and the service areas also complete with a limit of
500 MiB. Routes and service areas complete with a limit of 300 MiB.

The page cache of a process with a limit counts toward the limit only for
the pages that the process itself read from disk. The run with no page in
the cache reads all its pages itself. It shows that the mapped files do not
need to fit in the limit.

The results are equal to the results before the change, with `dense` and
with `sparse` memory, with and without the limit: 1000 routes with one
thread, 3000 routes with 8 threads, a matrix of 30 by 30 (30,406 values) and
a service area request with 3 origins (245,042 values) on the Netherlands.

## Limits

- **Import and compile.** They hold the network on the heap. The memory
  check stops them on a machine that is too small. There is no import that
  works in parts.
- **Requests that change edge costs.** Request profile overrides, vehicle
  dimensions, avoid areas, live traffic and scenarios compile new weights in
  memory: 8 bytes for each arc pair and 16 bytes for each edge. For Europe
  that is 28 to 40 GB (*est.*). These requests do not fit in the laptop.
- **Departure times.** Time-dependent routes build lower-bound weights in
  memory, also when the compiled profile stores the static ones.
- **Large matrices and large service areas.** Their memory grows with the
  number of origins and with the part of the network that they reach. A
  service area of a whole country on a continent does not fit. The
  [low-memory mode](low-memory.md) works through a large matrix, OD batch,
  accessibility request or service-area request in blocks. It was not
  measured together with the `sparse` search memory.
- **Transit feeds.** The manifest of a transit feed contains absolute paths
  that NetWeevil does not look up in a copied workspace. Import the feeds on
  the laptop.
- **Other analyses.** Betweenness, accessibility, simulation and trip
  optimization use arrays with one entry for each edge for each request.
  They were not measured for this guide.
- **Other systems.** The memory check works on Linux only.
