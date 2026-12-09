# Browser app

The browser app runs NetWeevil in a browser tab. Nothing is installed and no
server computes anything: the page loads the engine as a WebAssembly module
and runs it on the files you open. The files stay on your computer.

It is a separate program from the [web console](../tools/web-console.md). The
console is the interface of a running `netweevil api serve`; the browser app
has no server behind it.

## Build and host

```bash
rustup target add wasm32-wasip1
scripts/build_web.sh
```

The script builds the engine (`web/public/engine/netweevil.wasm`) and then
the site in `web/dist`. The site is static files. Any web server can host
it, at the root of a domain or under a path. It needs HTTPS or `localhost`,
because browsers offer private storage and service workers only there.

To try it locally:

```bash
pnpm --dir web preview      # serves web/dist on http://localhost:5183/
```

After the first visit the page, its scripts and the engine are stored by a
service worker, so the app opens without a connection. The background map
tiles come from other sites and are not stored; without a connection the
results are drawn on a plain background.

### Response headers

No special headers are needed.

Browsers make shared memory between threads available only to pages that
are "cross-origin isolated", which a host turns on with two response
headers:

```text
Cross-Origin-Opener-Policy: same-origin
Cross-Origin-Embedder-Policy: credentialless
```

Many static hosts cannot set these, so the app does not depend on them. It
uses several workers, each with its own copy of the engine and its own
memory, instead of threads that share one memory. With the headers present
the app behaves the same; `NETWEEVIL_ISOLATE=1 pnpm --dir web dev` serves it
that way for testing, and `ISOLATE` in `web/public/sw.js` makes the service
worker add the headers on a host that cannot.

## Use

1. Open the page and drop an OpenStreetMap extract (`.osm.pbf`) on it, or
   choose "Use the sample area" (the centre of Groningen, 0.4 MB).
2. Check the name, the area and the travel profiles, then choose Import. The
   form shows the memory the import is expected to need.
3. Pick an analysis from the list or with the search (Ctrl+K), click the map
   to place points, and run it. Routes update as you drag their points.
4. Read the result on the map and in the panel below it. Export gives the
   map layers as GeoJSON, the rows as CSV and the reply as JSON. For a
   route, OD pairs, a matrix, a service area, an area sequence and
   betweenness it also writes the result table as GeoPackage, Parquet or
   CSV, the same files as `netweevil analyze --out`. A matrix can be
   downloaded as Parquet or as an Arrow stream from `/v1/arrow/matrix`.
   "Run report" renders the report of `netweevil report` for the shown
   result as HTML or Markdown and stores the run in the workspace.

A GTFS feed (`.zip`) is added the same way and enables the transit
analyses. A GeoPackage network (`.gpkg`) is imported together with its
mapping file (`.yml`, see [Datasets](datasets.md)); the form asks for it.
The Detail option of the import form compacts the network
(`compaction.tolerance_m` of the import request, 1 m or 5 m). Points for a matrix, a service area or vehicle routing can be
loaded from a CSV or GeoJSON file.

The link button copies an address that holds the chosen analysis, its
points and its options. It opens the same view on a computer that has the
same dataset imported under the same name. The address does not contain the
data.

### What it runs

Route, directions, waypoints, trip, locate, OD pairs, matrix,
accessibility, service area, area sequence, betweenness, scenario batch,
the network explorer, H3 network summary and point aggregation, transit
route, transit directions and transit service area, vehicle routing,
location-allocation and simulation. Vehicle routing sends the request of
`POST /v1/vrp`: one depot and vehicle type from the form, with a cost
model, an objective (time, distance, money, generalized, cost) and a
departure time; the "Full problem" field takes a whole request or a VROOM
problem, which covers shipments, breaks, reloads, skills and several
depots. The options are those of the API; each
form shows the common ones and keeps the rest in groups that open on
request. Every form can also show and edit the request as JSON.

### Where the data is kept

Imported datasets, feeds, profiles and large results are written to the
browser's private storage for the site (the origin private file system).
They are still there after the tab closes. Other sites cannot read them,
and nothing is sent anywhere. The Data panel lists what is stored and
deletes it. Clearing the site's data in the browser removes everything.

## Memory

A WebAssembly module can address at most 4 GB, and a browser tab on a
laptop often has less to give. The app treats memory as a limit to plan for.

- **The limit.** By default the app allows itself half of the memory the
  browser reports for the device, at least 1 GB, and one task at most
  4 GB. Browsers report at most 8 GB whatever the computer has, so the
  automatic limit is at most 4 GB. Settings changes the limit, up to
  128 GB. A limit above 4 GB does not make one task larger; it lets more
  workers hold the loaded dataset side by side (see "How it is built").
- **A check before starting.** An import shows the memory it is expected to
  need while running and once loaded. If that is more than the limit, the
  Import button is disabled and the form says so.
- **Ways down.** "Only a drawn area" cuts a rectangle out of the extract
  before importing it, and the import then needs memory for that rectangle
  only. Compact detail removes the nodes that only shape a line: with
  `api serve` on the Groningen extract a loaded dataset held 76 percent
  (1 m) and 64 percent (5 m) of the uncompacted one
  ([Datasets](datasets.md)); the form scales its loaded estimate by these
  shares. The peak of the import itself is not reduced, and the shares
  were not measured in the browser. Fewer travel profiles reduce what a
  loaded dataset holds. A GTFS import reads only the chosen service days.
- **Large matrices** are computed in parts. A matrix above 40,000 cells is
  written to a CSV file in storage part by part, so the whole result is
  never in memory; the panel shows the first rows and offers the file.
- **Running out.** Each import and each heavy analysis runs in its own
  worker with its own memory ceiling. If it needs more, that worker stops.
  The page, the loaded dataset and other jobs are not affected. The job
  list then says what ran out and what to change.

The estimate for an OpenStreetMap import is linear in the size of the
file and was calibrated on one extract (see the measurements below), with a
margin of about a third. To check it for another region, import the file
and compare the form's estimate with the peak the job list shows.

## How it is built

`crates/wasm` compiles the engine and the HTTP API for `wasm32-wasip1`. The
page does not open sockets: it passes each request to the API's router
inside the module and gets the reply back, so the browser app and the
server answer the same requests with the same code. File access goes
through a small WASI layer in `web/src/engine` that maps the workspace
folder to the browser's private storage.

One worker holds the loaded dataset and does all writing. Further workers
load the same dataset read-only and share batches of requests; their
number follows the processor cores and the memory limit, and idle ones are
ended after 45 seconds. Imports and heavy analyses get a worker of their
own that is discarded afterwards.

`web/` is the interface: React, TypeScript, Vite and MapLibre.

```bash
pnpm --dir web dev          # development server on port 5183
pnpm --dir web typecheck
pnpm --dir web test         # unit tests
pnpm --dir web e2e          # browser tests with the sample extract
```

The browser tests need the engine module (`scripts/build_web.sh --engine`)
and a browser (`pnpm --dir web exec playwright install chromium`; the
configuration also has Firefox and WebKit projects, chosen with
`--project`). `.github/workflows/web.yml` builds the module, runs the type
check, the unit tests and the browser tests in the three browsers.

Building the module needs the WASI SDK, because SQLite (GeoPackage) is C
code: set `WASI_SDK_PATH`, or unpack the SDK to `/opt/wasi-sdk` or
`~/.local/opt/wasi-sdk*`. The script stops with a message when it is
missing.

Operations that the HTTP API does not have go through the module's `nw_op`
entry (`crates/wasm/src/ops.rs`): run reports, result files, traffic sets
(import, synthesis, list, delete), indoor sites (import, list, delete) and
demand extraction from OSM or Overture with custom point and polygon
files. They do what the matching CLI commands do.

## Not available in the browser

- **Forms for part of what the module can do.** The module answers these,
  and the app has no interface for them yet: live traffic
  (`/v1/traffic/live`), traffic sets and departure-time routing, demand
  extraction and `POST /v1/demand/distribute`, indoor sites and
  door-to-door routing, the GTFS scenario editor, cell layers and the cell
  painter, the height tool, DEM upload and terrain. They can be called from
  the browser's console through `netweevil.engine()`.
- **Overture sources.** The Parquet reader is compiled in, but an Overture
  import has not been run in the browser.
- **Threads inside one task.** The module is single-threaded. A single
  import, or a single large request, uses one core; batches of route
  requests use several workers. A matrix, an accessibility run or the
  matrices of vehicle routing and location-allocation are not split across
  workers. Native builds use all cores inside one request too.
- **Memory-mapped files.** Bundles are read into memory, so a loaded
  dataset counts fully against the limit. Native builds map the files.
- **Datasets that need more than 4 GB** in one task.
- **Interactive simulation.** A simulation runs to its end and is then
  played back. Pausing a running simulation, stepping it and changing it
  while it runs need the server.
- **Anything that fetches from the network**: tile servers, remote DEM
  downloads, feed downloads by URL.
- **Clipping a GTFS feed to the area of the dataset.** A national feed is
  imported whole, for the chosen service days.
- **VRPLIB problems** as input of vehicle routing. VROOM problems are
  taken; the plan can be requested as VROOM, CSV, GeoJSON or `.sol` from
  `POST /v1/vrp?format=` in the console of the browser.

### Browsers

The app needs WebAssembly, workers, the origin private file system with
synchronous access in workers, and WebGL for the map.

| Browser | State |
| --- | --- |
| Chromium 159 | All browser tests pass (11 of 11), against the built site. |
| Firefox 159 | Engine start, import, vehicle routing, location-allocation, GeoPackage import and the memory refusal pass (6 tests). The tests that click the map were not run: the headless Firefox of the test machine has no WebGL. Where WebGL is missing the app shows a notice in place of the map and keeps working. |
| WebKit | Not run. Playwright's WebKit did not start on the test machine (no EGL display without system packages). The workflow in `.github/workflows/web.yml` installs the system packages and runs it. |

### Threads and 64-bit memory: what was evaluated

**Threads** (`wasm32-wasip1-threads` with a shared memory, for pages that
are cross-origin isolated). The parallel sections of the import and of
bundle reading compute in memory and do their file access on the calling
thread, so a thread pool that has no file access would do. Two things are
missing. The C build of SQLite (`libsqlite3-sys`) failed for this target
with the WASI SDK 34 in the one attempt made, and the cause was not
looked into. The host side, which starts a worker per thread on
`wasi.thread-spawn`, is not written. The module therefore stays
single-threaded, and the worker pool is the only parallel path.

**64-bit memory.** Chromium 159 and Firefox 159 accept a 64-bit memory,
with a maximum of 16 GiB (262,144 pages; Chromium refuses a larger
maximum), and Chromium grew one to 15 GiB in 1 GiB steps on a 62 GB
machine. WebKit was not probed. The engine was not built for it: the
stable Rust toolchain and the WASI SDK 34 have no 64-bit WASI target, and
`wasm64-unknown-unknown` is a tier 3 target that needs a nightly compiler
with a rebuilt standard library and has no file system layer. The cost in
speed was not measured. Until a toolchain exists, more than 4 GB is used
through structure: each worker has its own memory of up to 4 GB, and the
limit in Settings decides how many of them hold the dataset.

## Measurements

These figures are from the first version of the app, before SQLite and the
operations of `crates/wasm/src/ops.rs` were added to the module; they were
not repeated. The module as the compiler makes it is now 38.0 MB.

Measured on 2026-12-09 with the Groningen extract from Geofabrik (56.8 MB;
504,584 nodes and 1,040,431 directed edges after import) and one car
profile, in headless Chromium on a 16-core Linux machine. The machine was
heavily loaded by other work at the time (load average about 50), so the
absolute times are pessimistic; the comparison was run under the same load.
"Native" is the same API called in-process by a release build
(`crates/wasm/examples/nw_run.rs`).

| | Browser | Native |
| --- | --- | --- |
| Import | 43.8 to 45.4 s (four runs); peak memory 430 to 449 MB | 22.0 s (one run); peak resident memory 759 MB |
| Load the dataset | 3.1 s; 483 MB held | 0.8 to 0.9 s (three runs) |
| Route, median of 40 random pairs, warm | 0.6 ms | 0.5 ms (0.48, 0.54, 0.67 in three runs) |
| Matrix, 30 x 30 | 63 to 106 ms | 55 ms |
| Service area, 3 thresholds up to 15 min | 165 to 262 ms | 164 ms |
| Accessibility, 10 origins, 200 destinations | 455 to 460 ms | 245 ms |
| Waypoints, 3 stops | 82 to 96 ms | 81 ms |

The browser figures for the single analyses are the time inside the engine
for one request each in two or three sessions; the native ones are the
median of five repeats after one warm-up. The browser's timer resolves
0.1 ms without cross-origin isolation.

For the 40 random routes, distance, travel time and generalized cost were
equal to the native values in all 40, to the last digit.

Other figures from the same sessions: a 300 x 300 matrix written to a file
took 2.6 to 2.7 s (90,000 cells, 5.5 MB of CSV); importing the Groningen GTFS
feed (19.4 MB) for one service day took 3.4 to 4.6 s with a peak of 283 MB; a
transit route took 28 to 55 ms; vehicle routing for 20 stops ran for its
5 s time limit. A simulation of 500 vehicles for 1,800 simulated seconds
took 32 s when the vehicles were placed within the city and about 2 minutes
(116 s and 123 s) when they were placed across a wider area. With a 256 MB limit the form refused the Groningen import;
forced to start, the import stopped after 10.6 s with the out-of-memory
message while the page kept working, and the same file imported with a
drawn area of the city centre (35,441 nodes) in 15 s with a peak of 52 MB.

Running the page cross-origin isolated changed none of these figures
beyond their run-to-run spread.

### Sizes

| Part | Size | Compressed (gzip) |
| --- | --- | --- |
| Engine module, after `wasm-opt -O3` | 21.8 MB | 7.9 MB |
| Engine module, as the compiler made it | 28.8 MB | not measured |
| Map library | 1,054 kB | 285 kB |
| App script | 435 kB | 135 kB |
| Styles | 96 kB | 15 kB |
| Sample extract | 0.4 MB | already compressed |

The whole site is 23.8 MB on disk. `wasm-opt` made the module a quarter
smaller and did not change the timings beyond their spread: the import took
43.8 s with it and 44.6 to 45.4 s without. The build script took 20 min 48 s
on the loaded machine, most of it in `wasm-opt`; `NETWEEVIL_SKIP_WASM_OPT=1`
skips that step during development.

