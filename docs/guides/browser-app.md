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

One task of the app has at most 4 GB of memory. `scripts/build_web.sh
--wasm64` also builds the engine with 64-bit memory
(`web/public/engine/netweevil64.wasm`), which lifts that to 16 GB; see
[64-bit memory](#64-bit-memory). It is optional. A site without the file
works the same up to 4 GB per task.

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
3. Choose a tool from the top bar or use **Find a tool** (Ctrl+K or ⌘K). Click the map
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
(`compaction.tolerance_m` of the import request, 1 m or 5 m).

The points of an analysis (matrix origins and destinations, service-area
and accessibility origins, trip stops and other point lists) can be loaded
from a CSV, GeoJSON, GeoPackage or GeoParquet file with the **File** button
of the list. The page reads CSV and GeoJSON itself, at most 50,000 points.
The engine reads GeoPackage and GeoParquet; an area becomes the centre of
its outline, and a note says how many. **File options** names the table of a
GeoPackage and the column with the point ids. A list of one point takes the
first point of the file. **Load routes from files** under the routes pairs
a file of origins with a file of destinations, by id or by order, and the
waypoints tool takes the stops of one route from a file (at most 100).

While an analysis runs, a bar shows above the run button with the time since
the start, and **Cancel** stops the run. The engine reports the stage of an
analysis and how far it is; the stages are listed in
[Progress and cancellation](progress.md#stages). A request that is shared
among workers shows the report of the worker that spoke last. An analysis
without stages slides the bar until the answer arrives. Imports, a matrix
written to a file in parts and a simulation report how far they are.

The link button copies an address that holds the chosen analysis, its
points and its options. It opens the same view on a computer that has the
same dataset imported under the same name. The address does not contain the
data.

### Find a tool

Start with **Routes → Route**. Click the map twice or enter coordinates
in longitude, latitude order. **Add stop** switches to waypoints.
Open **Options** to search for a setting. For a travel time map choose
**Reach → Service area**. Use **Transit** for timetables and feeds,
**Plan** for scenarios and fleet planning, and **Traffic** for simulation.

**Explore → All operations** lists advanced requests from the API reference.
The browser runs requests against its own workspace. Operations that need
server files or a remote connection can have different requirements in
the browser.

### What it runs

Route, directions, waypoints, trip, locate, heights, OD pairs, matrix,
accessibility, service area, area sequence, betweenness, scenario batch,
the network explorer, H3 network summary and point aggregation, cell
layers, transit route, transit directions and transit service area, the
GTFS editor, vehicle routing, location-allocation, simulation, live
traffic, indoor route and door-to-door. The options are those of the API;
each form shows the common ones and keeps the rest in groups that open on
request.

### Forms and JSON

A request document is edited as a form or as JSON. The two tabs show the
same document: a change in one is in the other, and each field is checked
as it is typed. This covers the vehicle routing problem (depots, vehicle
types, jobs, shipments and their details), the location-allocation
request, the cost model on every analysis that takes one, closed and
slowed roads of a scenario, avoid areas, timed values per road, limits on
cost components, trade-off routes, snap filters, changes to a profile,
live traffic updates and the GTFS scenario. A whole profile document given
with a request ("Inline profile document") is JSON only; the
[profile creator](#profile-creator) has forms for profiles that are saved.

Tables of places take rows by typing, by pasting from a spreadsheet, from
a file (CSV, GeoJSON, and points of a GeoPackage or GeoParquet file) and by
clicking the map; placed points can be dragged. A GeoPackage with several
tables gives the points of all of them.

Vehicle routing also reads problem files. A VROOM JSON problem fills the
form. A VRPLIB or Solomon file is solved on the distances the file defines:
the app shows its vehicle types and clients as a table that can be edited,
and the result as a table without a map, because such a file has no places
on the globe.

### Profile creator

"Create or edit profiles" in the Data panel, or "Create or edit travel
profiles" in the search, opens the profile creator. It makes and changes
[travel profiles](../concepts/profiles.md) without writing YAML by hand. The
[web console](../tools/web-console.md#profile-creator) has the same panel.

The panel starts from a template, from any profile file ("Copy and
change"), from an empty profile or from a YAML file you load. It then shows
the profile as a form, as YAML, or both. You can change either side and the
other follows. A change in the form keeps the comments of the YAML. While
the YAML has a syntax error, the form waits and the panel names the line.

1. Set the name and the id. Requests use the id, and the file gets its name.
2. In **Roads** and **Surfaces, smoothness and tolls**, set the speed or a
   speed factor per class. Clear the first box of a row to keep the profile
   off that class.
3. In **Special rules**, add rules with several conditions, such as gravel
   on tracks, or rules on other attributes.
4. Under **Add to this profile**, add the optional parts, such as turn
   penalties, ferries, vehicle size, the steepest grade or facilities. Each
   has a line that says what it does. **Remove** takes a part out again.
5. Read the problems above the form. The engine checks each change. A problem
   is also shown at its field, and a click on it opens the section. An
   attribute that the loaded dataset does not have gives a warning.
6. In **Try a route**, place a start and an end. The panel runs the edited
   profile and the profile it started from, and shows both routes on the map
   with time and distance. Nothing is saved for this. Another profile or
   template can take the place of the second one.
7. Choose **Save**, or **Save and use** to also load the profile with the
   dataset and select it in the analyses. A profile that is already loaded
   keeps its earlier version in the analyses until you choose **Save and
   use**.

A profile with a changed id is saved as a second profile. **Duplicate**,
**Download** and **Delete** are below the form. The list of profiles has
**Export all**, which writes one YAML file with all your profiles. **Load
YAML file** reads that file again, here or in the web console; it does not
replace profiles that exist.

Profiles are kept in the browser's private storage, with the datasets.
Export them to keep a copy or to move them to another computer.

### Traffic

"Live traffic" closes or slows roads for a while: click roads on the map
or type way ids. The updates are sent to every worker that holds the
dataset, and to workers that start later. The time an update stays valid
starts again on a worker that starts later.

The Data panel has "Traffic sets": import a set of speeds per road and hour
(the files of `netweevil traffic import`), or make example speeds for the
loaded network, and choose the set the dataset is loaded with. Requests
with a departure time then use it.

### Demand

"Demand from map data" in the Data panel counts homes, jobs, shops and
other places in an OpenStreetMap or Overture file, by preset or by tags of
your own, and writes weighted points and a cell layer. "From your own areas
or points" spreads a number per polygon or point (GeoJSON, CSV, GeoPackage,
GeoParquet) over cells and stores a cell layer.

### Cell layers

"Cell layers" lists the stored H3 layers, draws the chosen one, and
paints values: choose a column, a cell size, a change (set, add, multiply,
clear) and a value, and turn on **Paint**. With **Brush**, a click paints
one cell and a drag paints each cell along the drag once; the brush is one
cell wide. With **Area**, a drag paints the cells with their centre in the
rectangle. The change "clear" erases. The stroke is painted when you
release the button, and there is no undo. The map does not pan while Paint
is on; the wheel and a pinch still zoom. A finger and a pen paint too. A
CSV file of cells or points is read into a layer. The surge view of the
console is not in this app.

### GTFS editor

"GTFS editor" keeps timetable scenarios: new stops (typed or clicked on
the map), lines with their stops in order, days and frequency windows or
single departures, and routes of the base timetable to remove. "Build and
load" builds the timetable and loads it in place of its base; "GTFS zip"
downloads it.

"Lines on the map" draws a line. "Add line" starts a bus line, and each
click on the map adds a stop to its end. A click on a stop that is already
there uses that stop: a new stop, or a stop of the base timetable, which
the map shows from zoom level 9.5. Drag a new stop to move it; right-click
a stop to take it out of the line. The list of stops names, reorders and
removes them, and its plus button puts the next clicks after that stop.

With "Follow the streets" on, the way between two stops is the route of
the engine in the page, and it is found again when a stop moves. It uses a
loaded bus profile, else a car profile, else the selected one; with
several profiles loaded you can choose. Where the streets do not join two
stops the line is straight and the panel says so. Switch it off for rail
and other lines that do not run on streets. The return direction runs along the same
way in reverse, also in one-way streets.

The way is stored in the scenario as `path` of each stop. The built
timetable and the GTFS zip (`shapes.txt`) have it as the shape of the
line, and running times that are not given come from its length and the
speed of the line.

The console's express variants of existing routes are not in this app. A
line shows the colour of its `color` value, which only the JSON view sets.

### Timetable editor

"Edit timetables" in the search (Ctrl+K), or "Open the timetable editor"
in the GTFS editor, opens the timetable editor of the
[web console](../tools/web-console.md#timetable-editor). It is the same
editor: new lines drawn on the map, copies and express copies of routes, all
22 operations on existing service with trips chosen by mode, line, agency,
map area and time, variants shown together on the map, stacked edits, the
report of each change, vehicles and vehicle kilometres, and a journey with
and without the edit. "As an edit" converts a scenario of the GTFS editor.

The **Timetable edits** field of the transit tools offers the edits made
for the feed, the feeds or the feed set that the tool uses. The timetable
editor, the transit feeds panel and the profile creator open in place of the
tool panel, one at a time.

Edits are kept in this browser's storage with the dataset. Export them as
JSON to keep a copy; the list of edits imports them again. "Build and load
as a separate feed" writes the edited feed and loads it next to the others.
"Build the rail tracks" asks for the `.osm.pbf` file of the dataset, since
the browser does not keep it after the import.

### Simulation

A traffic simulation is drawn while it computes: the vehicles at their
current positions, and the streets shaded by the mean number of vehicles on
them in the last interval. The result panel shows the state, the simulated
time and the counts of each fleet, and takes these commands:

- **Pause** and **Resume**. While the run is paused, "Recorded moment"
  goes back through the frames recorded so far.
- **Step** runs a paused simulation for the given number of simulated
  seconds and pauses it again.
- **Cancel run** ends the run and keeps the result of the part that was
  computed.
- **Set speed factor** scales the speeds of all roads.
- **Close zone from map** closes the area of the zone corners to all
  traffic, and **Open the last closed zone** opens it again.

When the run ends, the report, the tables and the exports are those of a
run without a pause, and the recorded frames are played back.

A command takes effect between two slices of about 50 ms of computing, or
after the time step under way if that takes longer. Preparing the network
at the start is one piece of work and cannot be interrupted by a command.
The app runs one analysis at a time: starting another one, removing the
result or loading a dataset ends a simulation that is running or paused.
A reload of the page ends it too; a simulation under way is not stored.

### Indoor sites

The Data panel imports an indoor site (the JSON or OSM file of
`netweevil indoor import`) with its origin on the globe. "Indoor route"
routes between rooms and levels of a site, and "Door-to-door" joins a
street route to one.

### Heights

The import form takes a height file (GeoTIFF, SRTM `.hgt` or ESRI ASCII
grid). "Heights" then gives the height at clicked points or a profile
along a line. Tested with an ASCII grid; a GeoTIFF and an `.hgt` file were
not tried in the browser. The same heights are the terrain of the 3D view.

### 3D view

"3D" above the map tilts it and draws results at their elevations, as the
[web console](../tools/web-console.md#3d-view) does. Drag with the right
mouse button, or with two fingers, to turn and tilt; the compass turns the
map back to north. Switching 3D off restores the flat map and its camera
angles.

"Style" holds the controls of the view: tilt, vertical exaggeration, the
x-ray basemap for geometry below the ground, colours by elevation and an
altitude slice. "Local reference layers" opens GeoJSON files with heights,
such as platforms or exits, up to 50 MB each. They are drawn in the 3D view
only and are not kept after a reload. In 3D the ends of a route have an
altitude field, which chooses between levels at one place.

"DEM terrain" draws the ground. The terrain comes from the height file that
was imported with the dataset: the engine cuts map tiles from it in the
page, and nothing is fetched. A dataset imported without a height file has
no relief. The view then stays flat, and the panel says so; import the
dataset again with a file under "Terrain heights" to see relief. The import
keeps the heights of the area of the network, so the ground is at zero
beyond it. Along the edge the last known height is repeated.

What is drawn at which height:

- Routes and other lines on the network have the heights of the network.
  With a height file these are sampled at the import. Indoor routes and
  levels have the heights of their site.
- Points and straight lines without a height take the ground height of the
  imported file.
- Reach polygons and cells lie on the terrain while it is shown, and at
  0 m otherwise.
- Vehicles and street loads of a simulation lie on the ground. The x-ray
  basemap has no effect on them.

The first switch to 3D loads the part of the app that draws it
(970 kB, 270 kB compressed). Offline, 3D works once it has been used.

3D is meant for a graphics card. Where WebGL is drawn in software, each
frame takes 10 to 30 times as long as on the flat map: about one second
for a batch of 200 routes, and more with terrain.

### Timetables

A GTFS import has "Keep only the area of this dataset", which is on. It
keeps the stops inside the area of the loaded network plus a margin, and
the trips that serve them; the margin and what happens to trips that leave
the area are under Advanced. The tables of the zip are read row by row in
both cases. "Service days" selects the
[timetable layout](transit.md#choose-a-timetable-layout): a window of days
with all features, or the whole calendar as trip patterns, which needs much
less memory and has fewer features. The form's estimate follows the size of
the zip, the number of service days and these options. How much of the feed lies in the area is not
known before it is read: the estimate takes a quarter of the zip, or all of
it up to 32 MB.

Measured in headless Chromium on Linux with feeds of the Netherlands, from
2026-12-14, and the Groningen extract as the street network
(`web/bench/feeds.mjs`). "Added when loaded" is the growth of the memory of
the worker that holds the street network, whose import and load already left
free room in it.

| Feed | Days | Import | Peak of the import | Added when loaded | Stored |
| --- | --- | --- | --- | --- | --- |
| Groningen, 19.4 MB | 7 | 1.9 to 2.2 s | 71 MB | 28 MB | 16 MB |
| Groningen, 19.4 MB | 28 | 2.2 s | 159 MB | 115 MB | 19 MB |
| National, 275.6 MB, only the area | 7 | 18.8 s | 110 MB | 18 MB | 7 MB |
| National, 275.6 MB, only the area | 28 | 18.9 s | 176 MB | 63 MB | 9 MB |
| National, 275.6 MB | 7 | 21.6 s | 755 MB | 691 MB | 210 MB |
| National, 275.6 MB | 28 | 29.6 s | 2,066 MB | 2,295 MB | 260 MB |
| Groningen, trip patterns | 369 | 2.0 s | 47 MB | 0 MB | 12 MB |
| National, trip patterns | 369 | 21.4 s | 421 MB | 149 MB | 149 MB |
| National, trip patterns, only the area | 369 | 22.6 s | 143 MB | 0 MB | 7 MB |

An import that runs out of memory while a dataset is loaded starts again
once with the dataset set aside, so it has the whole limit. If that is not
enough, the job says which of the choices of the form make it smaller. When
the timetable is stored but does not fit next to the street network, the app
loads what was loaded before.

### Feed catalogue

"Feed catalogue" in the data panel searches the
[feed catalogue](transit-catalogue.md) and downloads feeds straight from
the publisher's server into the browser's storage. The page imports them
and loads them with the dataset. The catalogue is a file of 342 kB that
the page loads on first use: the first search or the start of live data.
The start of the app does not load it, and the engine module does not hold
it.

- The feed shows its licence, attribution, size and notes. The licence is
  shown before the download, and you confirm that you have read it.
- Browsers send a request to another site only when that site allows it
  (CORS). Many publishers do not. The panel then names the host and offers
  two other ways: pick a file that you downloaded yourself, or run the local
  proxy. See [In the browser app](transit-catalogue.md#in-the-browser-app).
- Keys that you enter are kept in the browser's storage only. The page sends
  a key only to the publisher's host. It does not follow a redirect to
  another host with a key.
- "Live data" in the transit tools reads GTFS Realtime from the page every
  30 seconds or more, while the page is visible. Each worker of the page
  gets the same data.
- "Feeds, sets, links and live data" has the loaded feeds with their origin
  and credit, named feed sets, the links between feeds on the map with
  their corrections, the status of the live sources, and the credits of the
  three catalogues.

### Exports

A plan of vehicle routing is saved as VROOM JSON, CSV, GeoJSON or `.sol`.
OD pairs, routes, service areas, accessibility and snapped points are
saved as Parquet, Arrow or CSV from the `/v1/arrow/` endpoints, like the
matrix.

### Where the data is kept

Imported datasets, feeds, profiles and large results are written to the
browser's private storage for the site (the origin private file system).
They are still there after the tab closes. Other sites cannot read them,
and nothing is sent anywhere. Clearing the site's data in the browser
removes everything.

"Storage" in the Data panel lists what is stored with its size (street
networks, timetables, traffic sets, indoor sites, cell layers, exports,
uploads and runs) and deletes it. It shows how much of the browser's
allowance is used and asks the browser to keep the data ("persistent
storage"); without that the browser may remove it when the device runs
short of space.

An import shows its steps in the job list. Its manifest is written last,
so an import that is interrupted (a closed tab, a crash) leaves no dataset
behind; the files it wrote are removed the next time the app starts, or
from Storage, which shows their size.

## Memory

The default engine module can address at most 4 GB, and a browser tab on a
laptop often has less to give. The app treats memory as a limit to plan for.

- **The limit.** One task (one worker: an import, a loaded dataset or a
  request) has at most 4 GB, because that is what a 32-bit WebAssembly
  memory can address. It has up to 16 GB when the site has the 64-bit
  engine, the browser accepts a 64-bit memory and the limit is set above
  4 GB. The automatic limit for the whole app is
  half of the memory the browser reports for the device, at least 1 GB.
  Browsers report at most 8 GB whatever the computer has, so the automatic
  limit is at most 4 GB and the automatic choice is always the default
  engine. On its first start the app also tests what the
  browser really gives: a worker asks for memory in steps and writes to
  it, and the automatic limit is never more than that. The result is kept
  for a week; "Test memory again" in Settings repeats it.
- **Setting it yourself.** "Memory limit (GB)" in Settings takes any
  number, with no upper bound, and says how much one task can hold. A
  limit above 4 GB lets more workers hold the loaded dataset side by side.
  With the 64-bit engine it also makes each task larger: a worker that may
  have more than 4 GB runs that engine, and the others run the default one.
  "Test memory again" then tries to get as much as the limit, up to 16 GB.
- **A check before starting.** An import shows the memory it is expected to
  need while running and once loaded. If that is more than the limit, the
  Import button is disabled and the form says so.
- **Ways down.** "Only a drawn area" cuts a rectangle out of the extract
  before importing it, and the import then needs memory for that rectangle
  only. Compact detail removes the nodes that only shape a line: with
  `api serve` on the Groningen extract a loaded dataset held 76 percent
  (1 m) and 64 percent (5 m) of the uncompacted one
  ([Datasets](datasets.md)); the form scales its loaded estimate by these
  shares. Compaction does not lower the peak of the import itself, and the
  shares were not measured in the browser. Fewer travel profiles reduce what a
  loaded dataset holds. A GTFS import reads only the chosen service days.
- **Large requests are shared among workers.** A matrix, an OD batch, an
  accessibility run, a service area with overlapping origins and an area
  sequence are cut into parts, the parts run on several workers that hold
  the dataset, and the replies are joined. The joined reply equals the
  reply of one worker (a browser test compares them). A matrix above
  40,000 cells is written to a CSV file in storage, each part to its own
  file and then joined, so the whole result is never in memory; the panel
  shows the first rows and offers the file.
- **A simulation keeps its worker.** A run under way, also a paused one,
  lives in the memory of one worker together with the dataset. That worker
  counts against the limit, is not ended when idle, and takes no share of
  large requests until the run finishes, is cancelled or is removed. When
  the limit allows only one worker, the simulation is held in the one that
  has the dataset, and an import that needs its memory is refused until
  the run ends.
- **After loading** a second worker loads the dataset at once, so the
  first batch does not wait for it.
- **Running out.** Each import and each heavy analysis runs in its own
  worker with its own memory ceiling. If it needs more, that worker stops.
  The page, the loaded dataset and other jobs are not affected. The job
  list then says what ran out and what to change.

### A machine with 64 GB

What the app can do there, with the limit set by hand (for example 48):

- Hold one dataset in many workers at once (each copy counts fully) and
  share large matrices, OD batches and accessibility runs among them.
- Write results larger than 4 GB in total to storage, part by part.

- With the 64-bit engine: import, load or analyse in one task of up to
  16 GB. An import runs in one worker, and each worker that answers
  requests holds the whole dataset.

What it cannot do, whatever the limit:

- Run one task that needs more than 16 GB, or more than 4 GB on a site
  without the 64-bit engine.

The share of the 64 GB that a browser gives to one tab was not measured.
The largest single task seen on a machine of that size held 11.7 GB.

The estimate for an OpenStreetMap import is linear in the size of the
file: 101 MB plus six times the file. It was set from six extracts
(see [Import memory](#import-memory)) and is at least a quarter above each
of them. To check it for another region, import the file and compare the
form's estimate with the peak the job list shows. The estimate for the
loaded dataset still rests on one extract.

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

A worker cannot read a message while a call into the module runs. A
simulation is therefore a session in the module that is advanced in slices
(`crates/api/src/simulation_session.rs`, `web/src/engine/simulation.ts`);
between two slices the worker answers the requests that arrived. The
server runs the same simulation loop without slices, on a thread.

`web/` is the interface: React, TypeScript, Vite and MapLibre.

```bash
pnpm --dir web dev          # development server on port 5183
pnpm --dir web typecheck
pnpm --dir web test         # unit tests
pnpm --dir web e2e          # browser tests with the sample extract
```

The browser tests need the engine module (`scripts/build_web.sh --engine`)
and the browsers (`pnpm --dir web exec playwright install`; `--project`
runs one of `chromium`, `firefox` and `webkit`). Two things differ between
the browsers:

- Headless Firefox has WebGL only when an X display exists. On a machine
  without one, run the tests under `xvfb-run -a`. Without WebGL the tests
  that click the map are skipped with that reason; when `CI` is set they
  fail instead.
- WebKit gives a private window no private file storage, and a Playwright
  context is a private window. The WebKit tests run in a context with a
  profile folder, which is what a normal window is.

When a test fails, the browser's console warnings and errors, the page's
errors and the engine's state are printed and attached to the report.

`.github/workflows/web.yml` builds the module once (cached by its
sources), runs the type check and the unit tests, and runs the browser
tests as one job per browser. A failed browser job uploads the Playwright
report with traces and screenshots. The same tests run on a machine
without the browsers' system packages in the Playwright container image
of the installed version:

```bash
docker run --rm --init --ipc=host -u "$(id -u):$(id -g)" -e HOME=/tmp -e CI=1 \
  -v "$PWD":"$PWD" -w "$PWD/web" mcr.microsoft.com/playwright:v1.65.2-noble \
  xvfb-run -a node node_modules/@playwright/test/cli.js test --project=firefox
```

The image has no pnpm, which the configuration uses to start the
development server: start the server outside the container and name it in
`NETWEEVIL_E2E_URL`, or put a `pnpm` script on the `PATH` that runs
`node_modules/.bin/vite`.

Building the module needs the WASI SDK, because SQLite (GeoPackage) is C
code: set `WASI_SDK_PATH`, or unpack the SDK to `/opt/wasi-sdk` or
`~/.local/opt/wasi-sdk*`. The script stops with a message when it is
missing.

Operations that the HTTP API does not have go through the module's `nw_op`
entry (`crates/wasm/src/ops.rs`): run reports, result files, traffic sets
(import, synthesis, list, delete), indoor sites (import, list, delete),
demand extraction, reading points and areas from GeoPackage and GeoParquet
files, VRPLIB and Solomon problems, plan exports, and the storage report
and clean-up. They do what the matching CLI commands do.

## Not available in the browser

- **Threads inside one task.** The module is single-threaded. A single
  import uses one core. Large requests are shared among workers (see
  Memory), but one vehicle routing or location-allocation run, a
  simulation and a betweenness run each use one core. Native builds use
  all cores inside one request.
- **Memory-mapped files.** Bundles are read into memory, so a loaded
  dataset counts fully against the limit, once per worker that holds it.
  The engine uses the arrays in that one copy of each file. Native builds
  map the files.
- **More than 16 GB in one task** (an import, a loaded dataset or a single
  request), and more than 4 GB on a site built without the 64-bit engine.
- **Some changes to a running simulation.** The app sends the speed factor
  and the closing and opening of an area (see "Simulation" above). An extra
  fleet (`spawn_fleet`) and zones with another effect than a closure
  (a speed limit, less capacity) have no control; they can be in the
  scenario from the start.
- **Anything that fetches from the network**: tile servers other than the
  base map, remote DEM downloads, feed downloads by URL. Feeds of the
  catalogue are the exception: the page downloads them when the publisher's
  server allows requests from other sites.
- **Parts of the console's 3D view.** Platform surfaces and boarding points
  of stations need a station file next to the timetable and a table that
  binds stops to the network; only the command line reads those. Platforms
  in a GeoJSON file can be opened as a local reference layer. Terrain tiles
  prepared with the scripts of the [terrain guide](terrain.md) cannot be
  loaded; the terrain is always the height file of the dataset.
- **Parts of the console's editors**: express variants of existing routes
  and the surge view of cell layers.
- **A form for a whole profile document** given with a request; it is
  JSON.
- **VRPLIB and Solomon problems on the street network.** They are solved
  on their own distances and shown as a table.
- **Overture files in the browser read whole.** A Parquet file is read
  into memory before it is scanned, so it counts against the memory of the
  import. An import of 3,976 segments of central Groningen (1 MB, from the
  `overturemaps` tool, Snappy) was run and routed on; larger files and
  the Zstandard release files were not tried in the browser.

### Browsers

The app needs WebAssembly, workers, the origin private file system with
synchronous access in workers, and WebGL for the map.

When the browser lacks WebAssembly, workers or the private file system,
the app shows a notice in place of the first screen. It names each missing
feature and what the app uses it for, and says what to do. The private
file system is asked for at the start and not only looked up, because a
private window of Safari or Firefox has the function and refuses the
call; the notice then says to open the page in a normal window. Without
WebGL the app runs and shows a notice in place of the map: points come
from CSV or GeoJSON files and results are read in the panel.

The tests were run on 2026-12-10 in the Playwright 1.65.2 container image
(`mcr.microsoft.com/playwright:v1.65.2-noble`) under `xvfb-run`, against
the development server, with the module as the compiler makes it.

| Browser | State | Tests skipped |
| --- | --- | --- |
| Chromium 159 | 29 of 30 pass. | The Overture test: it needs a file named in `NETWEEVIL_OVERTURE_FILE`. |
| Firefox 159 | 29 of 30 pass. The map needs an X display in headless mode (software WebGL through Mesa). | The Overture test, for the same reason. Without a display and without `CI` set, also the six tests that click the map. |
| WebKit (Playwright build 2388, reports Safari 27.2) | 29 of 30 pass in a context with a profile folder. In a private window the app does not run and shows the notice; one test asserts that. | The Overture test, for the same reason. |

Safari itself was not run; Playwright's WebKit on Linux stands in for it.

### Threads: what was evaluated

Threads (`wasm32-wasip1-threads` with a shared memory, for pages that
are cross-origin isolated). The parallel sections of the import and of
bundle reading compute in memory and do their file access on the calling
thread, so a thread pool that has no file access would do. Two things are
missing. The C build of SQLite (`libsqlite3-sys`) failed for this target
with the WASI SDK 34 in the one attempt made, and the cause was not
looked into, and it was not tried again. The host side, which starts a
worker per thread on `wasi.thread-spawn`, is not written. The module
therefore stays single-threaded, and the worker pool is the only parallel
path.

### 64-bit memory

`scripts/build_web.sh --wasm64` builds the engine a second time, for a
64-bit address space, and writes `web/public/engine/netweevil64.wasm`. The
default module is the same with or without it. The page asks the site
whether the file exists, and compiles it when the first worker with more
than 4 GB starts.

```bash
scripts/build_web.sh --engine --wasm64
```

No published toolchain has a 64-bit WASI target: the WASI SDK 34 and
stable Rust have only the 32-bit ones. The scripts in `scripts/wasm64`
make one:

- `build_toolchain.sh` builds the C library (wasi-libc, the commit of the
  WASI SDK 34) and prepares the Rust standard library for `wasm64-wasip1`,
  a target described in `wasm64-wasip1.json`. The result goes to
  `~/.local/opt/netweevil-wasm64` (`NETWEEVIL_WASM64_TOOLS`) and is kept.
  It needs `rustup`, the WASI SDK and `uvx`, and installs a nightly
  compiler (`nightly-2026-12-10`) when it is missing. The default
  Rust toolchain is not changed.
- `build_engine.sh` builds the engine with it. A few dependencies assume
  that WebAssembly is 32-bit; they are patched in a copy under
  `target/wasm64`, and `Cargo.lock` stays as it is.
- The calls between the engine and the page are those of WASI preview 1
  with 64-bit pointers and sizes (`web/src/engine/abi.ts`). That is a
  convention of this app, so other WASI hosts do not run the module.

The versions are pinned in `scripts/wasm64/versions.sh`. A newer compiler
or C library can need changes to the patches, which stop with an error when
the text they replace is gone.

What was seen:

- **Past 4 GB.** In Chromium, a worker on the 64-bit engine read a GeoJSON
  file of 4.5 GB in one request, held 4.5 GiB and then gave the same route
  as before (`web/e2e/memory64.spec.ts`, with `NETWEEVIL_E2E_LARGE=1`).
- **An import past 4 GB.** The area 6.5 to 7.7 E, 50.9 to 51.7 N of the
  Nordrhein-Westfalen extract (919 MB; 10.3 million directed edges) was
  imported in one worker with a peak of 4.6 GB in 20 minutes, 13 of them in
  the ordering of the edges, which runs on one thread. The worker that then
  held the dataset had 6.8 GB after the requests of the benchmark; routes
  took 3 ms and a 200 x 200 matrix 3.1 s.
- **The whole extract** (27.1 million directed edges) reached 11.7 GB and
  went through all stages of the computation in about an hour. That run was
  in a private window and failed when the result was stored (next point).
  It was not repeated in a normal window.
- **Private windows.** Chromium refuses to write one stored file beyond 2 GB
  in a private window, so a large import fails there at the end. A normal
  window wrote and read back a file of 5 GB.
- **Other browsers.** Chromium 159 and Firefox 159 accept a 64-bit memory
  of up to 16 GiB. The 64-bit engine was run only in
  Chromium; Firefox and WebKit are untested with it. A browser that refuses
  the memory gets the default engine.
- **One reply.** A browser refuses to hand a block of 4.5 GB from a worker
  to the page, so a single result of that size cannot be shown or saved.
- The 64-bit module searches text without the vector instructions that the
  default one uses, because the library for it supports only 32-bit
  WebAssembly.

The cost in speed is in [Measurements](#64-bit-engine).

## Measurements

These figures are from the first version of the app, before SQLite and the
operations of `crates/wasm/src/ops.rs` were added to the module; they were
not repeated. The module as the compiler makes it is now 39 MB (with the
Snappy and Zstandard readers for Parquet).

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
(116 s and 123 s) when they were placed across a wider area (these were
taken before a simulation ran in slices; see the next section). With a 256 MB limit the form refused the Groningen import;
forced to start, the import stopped after 10.6 s with the out-of-memory
message while the page kept working, and the same file imported with a
drawn area of the city centre (35,441 nodes) in 15 s with a peak of 52 MB.

Running the page cross-origin isolated changed none of these figures
beyond their run-to-run spread.

### Import memory

The highest memory of the import worker, in headless Chromium on
2026-12-11, one car profile, the 32-bit module without `wasm-opt`. "Before"
is a module of 2026-12-10, from before the import was changed to hold less.
Groningen is the median of three runs of each module, in turn; the others
are one run. Other work ran on the machine. The 65 replies of the benchmark
were the same with both modules.

| Extract | File, MB | Peak before, MB | Peak, MB | Import before, s | Import, s |
| --- | --- | --- | --- | --- | --- |
| Bremen | 21.3 | | 102 | | 17.3 |
| Luxembourg | 48.1 | | 283 | | 72.9 |
| Groningen | 56.8 | 424 | 176 | 43.5 | 36.1 |
| Drenthe | 64.1 | | 259 | | 64.8 |
| Berlin | 100.4 | | 549 | | 199.2 |
| Zuid-Holland | 213.4 | 1,710 | 627 | 214.9 | 184.1 |

A loaded dataset now needs more memory than its import. The import figures
in the tables above and below, and the imports past 4 GB, are from before
this change.

### Simulation in slices

500 vehicles for 1,800 simulated seconds, never paused, when the run was
one call into the module and when it runs in slices and is drawn. Headless
Chromium without a graphics processor, a module without `wasm-opt`, and
other work on the same machine, so the figures compare only with each
other. The result summaries were the same in all runs.

| Data | One call | In slices, drawn |
| --- | --- | --- |
| Groningen, three runs each, alternating | 50.3, 51.0, 51.4 s | 50.1, 53.6, 54.9 s |
| Sample area, nine runs each, median | 3.4 s | 4.5 s |
| Sample area without the map (no WebGL), eight runs each, median | 3.2 s | 3.3 s |

The second more on the sample area is the drawing of the map by the
processor. With a graphics processor it was not measured.

On Groningen, a press of Pause showed as paused after 0.2 to 0.5 s in 11
of 12 presses and after 1.1 s in the first one, early in the run. The
simulated time began to move 4 s after the start.

### 64-bit engine

The same import and the same 65 requests on one worker of each module, in
headless Chromium on 2026-12-10, both after `wasm-opt`, with the Groningen
extract and one car profile. The modules took turns for three rounds, each
in a new browser profile, on a machine with little other work. The figures
are medians; a round has 40 routes and five requests of each other kind.

| | 32-bit | 64-bit | ratio |
| --- | --- | --- | --- |
| import, s | 42.9 | 46.7 | 1.09 |
| load, s | 4.9 | 5.5 | 1.13 |
| import peak, MB | 429 | 477 | 1.11 |
| held after loading, MB | 449 | 451 | 1.01 |
| route, ms | 1.60 | 1.50 | 0.94 |
| matrix 30 x 30, ms | 72.50 | 77.10 | 1.06 |
| matrix 200 x 200, ms | 694.90 | 785.40 | 1.13 |
| service area, ms | 187.00 | 187.40 | 1.00 |
| accessibility 10 x 200, ms | 1108.30 | 1199.70 | 1.08 |
| waypoints, ms | 329.60 | 427.30 | 1.30 |

Most work is up to 13% slower with 64-bit memory, and waypoints 30%. All
replies were equal. One of the 65 is an error in both, for a place with
no road within 5 km. The comparison is `web/bench/memory64.mjs`. The figures
are not comparable with the table above, which is from an older version.

### Sizes

| Part | Size | Compressed (gzip) |
| --- | --- | --- |
| Engine module, after `wasm-opt -O3` | 35.2 MB | 12.5 MB |
| Engine module, as the compiler made it | 46.6 MB | not measured |
| 64-bit engine module, after `wasm-opt -O3` (optional) | 32.2 MB; the default module of the same source is 30.5 MB | not measured |
| Map library | 1,054 kB | 285 kB |
| App script | 682 kB | 211 kB |
| Styles | 118 kB | 19 kB |
| Sample extract | 0.4 MB | already compressed |
| Feed catalogue, loaded on first use | 342 kB | already compressed |

The engine, app and style sizes are of the build of 2026-12-11 with the
transit feeds and the timetable editor; the 64-bit row is older. The whole
site is 39.1 MB on disk. `wasm-opt` made the module a quarter
smaller and did not change the timings beyond their spread: the import took
43.8 s with it and 44.6 to 45.4 s without. The build script took 20 min 48 s
on the loaded machine, most of it in `wasm-opt`; `NETWEEVIL_SKIP_WASM_OPT=1`
skips that step during development.

The feed catalogue, downloads and live data in the page added 0.6 % to the
module: 35,016,115 to 35,215,666 bytes after `wasm-opt -O3`, 12.38 to 12.45
MB with gzip, measured on 2026-12-11. The catalogue itself is not in the
module.

