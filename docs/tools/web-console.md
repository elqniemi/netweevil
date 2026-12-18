# Web console

The web console is a map application for the NetWeevil HTTP API. It sends
requests to every API endpoint and shows the results on a map. It also gives a
setup flow for a new workspace.

The `netweevil` executable serves the console at `/`. The API and the console
use the same address, for example `http://127.0.0.1:8080/`.

![Car routes across Hong Kong with travel times](../assets/images/hero-hong-kong-car-routes.jpg)

The console uses Vite, React 19, TanStack Query and MapLibre GL. The basemaps
(OpenFreeMap Positron, OpenFreeMap Dark and OpenStreetMap) need no access key.
The console itself loads no fonts or scripts from the network.

## Start the console

Use one of these procedures. Each procedure starts the API and the console in
setup mode when no dataset is loaded.

### Use the start script

The start script builds the console and the executable at the first start. You
need Rust and Node.js for this build only.

1. Go to the repository root.
2. Run the start script:

    ```bash
    ./scripts/start.sh              # macOS and Linux
    scripts\start.cmd               # Windows
    ```

3. Wait for the browser to open.

The script keeps the workspace in `~/NetWeevil`. Set
`NETWEEVIL_WORKSPACE=/some/folder` to use a different folder.

### Use a prebuilt archive

1. Extract the archive.
2. Run `start-netweevil.sh` (macOS and Linux).

The workspace is `~/NetWeevil`. Maintainers make the archive with
`scripts/package_release.sh`.

### Use Docker

1. Run `docker compose up -d api`.
2. Open `http://localhost:8080/`.

The image contains the console. Files in `./datasets` are available in the
container as `/data/datasets/<file>`. Use these paths for large extracts
instead of an upload. The [Docker guide](../getting-started/docker.md) gives
more information.

### Use the executable

1. Build the console. This writes `frontend/dist`.

    ```bash
    pnpm --dir frontend install
    pnpm --dir frontend build
    ```

2. Build the executable. The build embeds `frontend/dist` when it exists.

    ```bash
    cargo build --release -p netweevil-cli
    ```

3. Go to the folder that holds the workspace.
4. Start NetWeevil with one of these commands:

    ```bash
    netweevil bootstrap             # opens the browser
    netweevil bootstrap --no-open   # does not open the browser
    netweevil api serve             # no banner, no browser
    ```

`bootstrap` prints the folders that NetWeevil writes to. An executable without
an embedded console finds `frontend/dist` when you run it in the repository.
You can also give the folder with `--console-dir <path>`.

### Connect to an API with a dataset

1. Start the API with a dataset and profiles:

    ```bash
    netweevil api serve \
      --dataset groningen_2026_05 \
      --default-profile examples/profiles/car_research_v1.yml \
      --profile examples/profiles/pedestrian_research_v1.yml
    ```

2. Open `http://127.0.0.1:8080/`.

## Set up a workspace

Choose **Data → Dataset setup** to open Setup. It opens automatically
when the API has no dataset. All files that Setup makes are in the
`.netweevil/` state directory of the workspace. NetWeevil does not change
source files.

1. Read **Folders**. It lists each folder under `.netweevil/` and its
   purpose. Uploads go to `.netweevil/uploads/`. NetWeevil reads files that you
   select by path in their location.
2. In **Street network**, upload an OSM `.osm.pbf` or Overture `.parquet`
   extract, or type a path on the machine.
3. Optional: turn on **Compact the network** and set the tolerance in
   metres. Compaction removes nodes that only shape a road. The road geometry
   moves by the tolerance at most.
4. Start the import. The import runs as a background job and shows its
   progress. The list of imported networks shows the nodes and edges that
   compaction removed.
5. In **Routing profiles**, open the [profile creator](#profile-creator) and
   start from the car, bicycle or pedestrian template.
6. Optional: change the profile.
7. Save the profiles. They are written to `.netweevil/profiles/`.
8. Optional: in **Transit**, import GTFS zip files.
9. In **Load**, select the dataset, the profiles and the feeds.
10. Load the selection. The API compiles each profile at its first load.

Setup saves the selection to `.netweevil/workspace.json`. The next
`netweevil bootstrap` or `netweevil api serve` without arguments loads it
again.

The [state layout](../concepts/state-layout.md) page describes each folder.

## Profile creator

**Data → Travel profiles** opens the profile creator. It
makes and changes [routing profiles](../concepts/profiles.md) without writing
YAML by hand. The [browser app](../guides/browser-app.md#profile-creator) has
the same panel.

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
YAML file** reads that file again, here or in the browser app; it does not
replace profiles that exist.

Profiles are files in `.netweevil/profiles/`, which the command line reads
too. The files in `examples/profiles/` are read-only here; copy one to change
it.

## Transit feeds

**Transit → Transit feeds**, or **Feed catalogue** in the transit
step of Setup, opens the transit feeds panel. The
[browser app](../guides/browser-app.md#feed-catalogue) has the same panel.

- **Catalogue** searches the [feed catalogue](../guides/transit-catalogue.md)
  by text, country, kind, the map extent, live data, and feeds that can be
  imported. A feed shows its licence (`unknown` when the catalogue does not
  have it), attribution, size when known, operators, live sources, key need
  and notes. The import form has the service window, the clip to the loaded
  dataset with its margin, and the mirror. You confirm the licence, then the
  server runs `POST /v1/transit-catalog/import` as a job. The panel shows its
  progress and errors and loads the feeds when it ends. The server reads
  keys from its environment or its key file; the panel names both.
- **Feeds and sets** lists the loaded feeds with their origin and credit, and
  saves, changes and removes named feed sets.
- **Links** shows the links between feeds on the map, coloured by the
  reason. A link can be forbidden or get another walking time, and a link
  can be added. **Save** writes the corrections.
- **Live data** shows each live source: the last success, the age of its
  data, the match rate and the last error. The server reads live data only
  when it runs with `--transit-realtime`.
- **Credits** credits the three catalogues as the notice file does, and
  lists the credit of each loaded feed.

The transit tools (route, directions, service area) have a **Feeds** choice:
the timetable of the tool, several feeds, or a feed set, and whether runs
that several feeds have are kept. **Live data** is `off`, `auto` or
`required`. A request has the new fields only when you change these choices.
Location-allocation has the same fields in its transit mode. The results
show the feeds used, the walks between feeds, the live state of each ride
with its planned and expected times, cancelled runs, alerts, and the
credits of the feeds.

## Run an analysis

1. Choose **Routes → Route** or use **Find a tool** (Ctrl+K or ⌘K).
2. Click the map to set the start or enter longitude and latitude.
3. Set the destination the same way. Use **Add stop** for a waypoint.
4. Read the result on the map and in the results panel.

Route tools (route, directions, waypoints, OD pairs, transit route and
scenario batch) share one list of start and end pairs. The pairs stay when you
change the tool.

- Drag a marker to move it.
- Right-click a marker to remove it.
- Click **Add route** to add a route. Each route has its own colour.
- Use **Scatter routes in view** to add a number of random routes for a load
  test.
- Use **Paste** to add JSON pairs or `lon,lat,lon,lat` lines.
- In the waypoints tool, each click after A and B adds a via stop.

Other tools show their own point slots. Click the map to add a point to the
highlighted slot. Tools share slots. For example, matrix origins and
accessibility origins are the same points.

### Load points from a file

The points of an analysis can come from a file: GeoJSON (`.geojson`,
`.json`), CSV (`.csv`), GeoPackage (`.gpkg`) or GeoParquet (`.parquet`,
`.geoparquet`). The console sends the file to the API
(`POST /v1/points/read`), which returns the points in WGS84. A line or an
area becomes one point, and a warning says so.

- In a point slot (matrix origins and destinations, service-area origins,
  accessibility origins and destinations, trip stops, betweenness, locate),
  click **Load from file** or drop a file on the slot. The points of the file
  replace the points of the slot. The slot shows one line, for example
  `100,000 origins from stops.gpkg`, with **Clear**, and the warnings of the
  API under it. The list shows the first 60 points.
- A slot that takes one point uses the first point of the file and says so.
- **File options** sets the layer of a GeoPackage with several tables, the
  column with the point ids, and the coordinate system of a file that does
  not name one (for example `EPSG:28992`). **Read again** reads the same file
  with the new options.
- For route tools, open **Load routes from files** under the routes. Choose a
  file of origins and a file of destinations, and match them by id or by the
  order in the files. Points without a partner are left out, and a note says
  how many. The routes from the files replace the routes of the list. A tool
  that sends one request per route (route, directions, waypoints, transit
  route) takes at most 2,000 routes; OD pairs takes all pairs in one request.
- In the waypoints tool, a single file gives the stops of the selected route:
  the first point is the start and the last the destination. A route takes at
  most 100 stops. With a file of 500 points, the first 100 are used and a note
  says so.
- The tables of the vehicle routing and location-allocation forms read
  GeoPackage and GeoParquet points the same way.

The console keeps large point sets in memory and does not render a row for
each point. Slots and route lists of more than 5,000 points are not saved in
the browser, so they are gone after a reload. **Run on change** waits while a
tool has more than 2,000 points or routes; run it with the button. The
request editor does not show a request larger than about 1 MB, and **Copy
JSON** still copies it.

**Run on change** is on by default for route tools. The console sends the
request again when an input changes, and cancels older requests. **Run** (or Enter) also
zooms to the result.

### Find a tool

Choose **Reach** for travel times, service areas and accessibility.
**Plan** includes vehicle routing, facility location and the scenario planner.
Use **Traffic** for live speeds and simulation. **Explore** includes street
inspection, heights and cell layers.

To compare a road change, set up a route, then choose **Plan → Scenario
planner**. Check the changes before comparing them with the baseline.
For less common requests, choose **Explore → All operations**. Search by
operation or path, check the inputs and run the request. This view also
includes operations that change saved data.

### Common controls

- The **Search place** box takes a place name or a `lon, lat` pair. Place search
  uses OpenStreetMap Nominatim in the dataset extent.
- **Compare profiles** under the profile selector runs the same routes with more
  profiles. Each profile has its own colour and a row in the results table.
- Open **Options** to search groups such as snapping, connectivity, fallback, returns,
  alternatives, time and request-defined profiles.
- A part of a request that is a document of its own has a form with a
  **Form** and **JSON** switch: the cost model, closed and slowed roads,
  timed values per road, places to avoid, limits on cost components,
  trade-off routes, attribute filters for snapping, changes to the profile,
  the roads of a scenario batch, and the problems of the planning tools. Both
  views edit the same document, so a change in one shows in the other. A
  value that cannot be sent is named next to its field, and the run button
  waits until it is corrected. Keys that the form has no field for are kept
  and listed under the form. The arrows button widens a large form over the
  map; Escape closes it. The request-defined profile is JSON only.
- **Request**, the last group of the form, shows the method, the endpoint and
  the request JSON. An edit of
  this JSON overrides the form until you click **Use the form** or **Reset**.
- **Copy curl** copies a shell command for the same request.
- Endpoints that support `?format=geojson` let you select JSON or GeoJSON for
  each run. The selector is in the **Request** section.
- The run button stays at the bottom of the settings when the form scrolls.
- The arrow button next to the tool title hides the settings. The arrow tab on
  the map edge hides the panel.
- Drag the right edge of the panel to change its width. With the keyboard,
  move the focus to the edge and press the Left or Right arrow key.
  Double-click the edge to go back to the default width. The console
  remembers the width.
- The dataset name in the header opens the dataset details. The API address
  is there too: click **Change** to use an API at another address.

### Theme and basemap

The console has a light and a dark theme. The button at the right end of the
header selects **System**, **Light** or **Dark**. **System** follows the
setting of the operating system. The console remembers the choice.

The basemap selector is next to it:

| Basemap | Contents |
|---|---|
| Auto | The light basemap in the light theme and the dark basemap in the dark theme. |
| Light | OpenFreeMap Positron. |
| Dark | OpenFreeMap Dark. |
| OSM | The standard OpenStreetMap tiles. |

The colours of results follow the basemap, not the theme. On a light basemap
a larger value is darker. On a dark basemap a larger value is brighter. The
legend shows the colours in use. The categorical colours (routes, legs, point
slots) are a fixed set of six that stays distinct for the common forms of
colour-vision deficiency.

### Results

The results panel has these tabs:

| Tab | Contents |
|---|---|
| Directions | Turn-by-turn steps of the directions tool. Click a step to go to it. |
| Summary | Key values. With more than one route, a table with one row for each route. |
| Table | Each row set of the result. You can sort the rows and export CSV. The table shows all rows. |
| JSON | The full result. |

A run that was not sent, or whose every request failed, has no tabs. The
header shows the error, and the diagnostics of the API are listed under it.

Use the frame button to zoom to the result. **Export** saves the response JSON, the map features as
GeoJSON, the GeoJSON from the API or the request JSON.

While a request runs, a bar moves along the top edge of the results. Before
the first run, the panel says which input is missing.

### Progress and Cancel

When a run takes longer than about half a second, a progress bar shows above
the run button. The line under the bar shows the stage, the work done and the
whole (for example `Matrix rows, 120 of 5,000, 2.4 %`) and the time since the
start. **Cancel** stops the run.

- For one request, the console asks the API for the progress a few times a
  second, and less often on a long run. It sends a random token with the
  request in the `X-NetWeevil-Progress` header and reads
  `GET /v1/progress/{token}`. These requests are not in the performance
  readout.
- For several requests (for example 20 routes), the bar shows how many have
  finished.
- Vehicle routing and location-allocation in job mode, and other jobs, show
  the stage and share of the job.
- When the API does not report progress (an older server, or a step that
  does not count its work), the bar slides and the line shows the elapsed
  time. The run goes on.

**Cancel** (or Escape) asks the API to stop the analysis
(`DELETE /v1/progress/{token}`, or `DELETE /v1/workspace/jobs/{id}` for a
job) and stops waiting for the answer. The results then say that the analysis
was cancelled. An answer of HTTP 409 with `the analysis was cancelled` is shown
the same way. A step of the analysis without a cancellation check runs to its
end on the server.

The map corner has these buttons:

- **Style**: colours, opacity, outline and line widths. A legend lists the
  bands.
- **Clear map**: removes the results and keeps the points.
- **Clear all**: removes points, routes and results (Ctrl+Shift+Backspace).

### Keyboard

| Key | Action |
|---|---|
| Enter | Run the request |
| Escape | Close the open menu, panel or dialog. Without one, cancel the run |
| Delete | Remove the last point of the active route |

### Performance readout

After the first request, a line in the bottom-right corner shows the tool,
time and size of the last request, and the number of requests. A failed
request shows its HTTP status. Click the line to see:

- a chart of recent request times,
- first-byte, download and parse times and the feature count,
- minimum, p50, mean, p95 and maximum time for each endpoint,
- a request log,
- a benchmark that repeats the last request N times at concurrency C,
- CSV and JSON export of all times.

![Search expansion of a car route in Hong Kong](../assets/images/console-search-expansion.webp)

## Street tools

### Network explorer

The network explorer colours the edges in the map view. Select one of these
sources:

- a source attribute: road class, surface, speed limit, gradient, access or
  one-way,
- a value of the selected profile: speed, travel time, cost per km or access.

Select a second profile to colour the difference: speed change, time ratio, or
access by one or both profiles. Hover an edge to see all values. When you zoom
in, the explorer runs again as the map moves.

### Trip

The trip tool puts map stops in the best visit order with `POST /v1/trip`.

1. Click the map to add stops. The console gives each stop a letter.
2. Optional: give a stop a service time and a time window (HH:MM on the trip
   clock).
3. Select a mode: round trip, fixed start, fixed end, or open trip.
4. Run the request.

The map numbers the stops in visit order. The Summary lists arrivals, waits,
lateness, and the method, proof and costs of the optimizer.

### Cost model

The route, waypoints, OD pairs, matrix and trip tools have a **Cost model**
group. Type a start fee and rates per kilometre and per minute, a toll rate
and a currency. Select what routes are chosen by: the cost of the profile
with the money only reported, money, or time and money at a value of time.
The console sends the model when a rate or a zone is set. The result then has
the money of each route.

**Zones** is a table with one row for each zone: its id, an entry charge,
rates and factors. **More settings** of a row has the area of the zone.
**Draw on the map** takes a click for each corner, and a corner can be
dragged. The area can also come from a GeoJSON file, a cell layer or a file of
H3 cells.

The service area tool takes thresholds in money or generalized cost. Select
the metric, type the thresholds in that unit, and set the rates. The
accessibility tool has the same choice in **Impedance**. The area sequence
tool takes no cost model. See [Cost models](../guides/cost-models.md).

### Live traffic

1. Click roads on the map. The console finds the nearest OSM way of each click
   with `/v1/locate`.
2. Select close, slow or clear.
3. Click **Post live updates**. The console sends
   `POST /v1/traffic/live?wait=true`.

The panel shows `GET /v1/traffic`: the historical set, the current bucket and
the live entries. Route, OD, matrix and service-area tools show a traffic
status line. The **Traffic** option under Time has the values auto,
historical, exact time-dependent (routes only) and off. It applies to requests
with a departure time.

### Bottlenecks

The **Bottlenecks** tool runs `POST /v1/resilience/bottlenecks` for the placed
start and end points. See [Heavy transport](../guides/heavy-transport.md).

1. Place a start and an end. Each more pair of points is one more pair of the
   sweep.
2. Set the number of routes and click **Run bottleneck sweep**.
3. The map shows the best route, the alternatives and the bridges and tunnels
   of the sweep. A structure is green when it is open, red when it is closed
   and ochre when the vehicle cannot use it or when no route is left without
   it. **Colour structures by** changes the colour of open structures to the
   certainty score or to the extra time.
4. The result panel lists the routes with time, distance, certainty and the
   weakest section, and the structures by extra time, longest first.
5. Click a structure on the map, or **Close** in the table. The console sends
   `POST /v1/resilience/closures` and runs the sweep again. **Reopen** opens a
   structure again.

The closures are those of the API: every client of the same API sees them.
The scores of the form go with the request. Without scores in the form, the
sweep uses the scores of `POST /v1/resilience/certainty`.

The view does not draw closures by point, line or area and does not edit
scores on the map. Send those with the API or the CLI. The table shows the
first 60 rows; the **Table** tab has all of them.

### Heights

The heights tool reads the DEM of the dataset with `POST /v1/height`. It
samples clicked points, or the line through them as a profile chart. The
Returns options of the route tool add **Regions** (country and state spans,
border crossings, timezones) and an **Elevation profile**.

![Car service area from Hong Kong Island](../assets/images/console-car-service-area.jpg)

## Planning tools

Both planning tools run as jobs. One run returns the result, the map layers
and the files of the **Export** menu.

### Vehicle routing

The vehicle routing tool assigns jobs to a fleet and orders the stops of each
route with `POST /v1/vrp`. The problem is one form with a table for each
list of the request.

1. In **Depots**, click **Map** and click the map once for each depot.
   **Done**, or Escape, ends the placing.
2. In **Jobs**, add the jobs. **Map** takes map clicks, **Add** adds an empty
   row, **Paste** takes rows copied from a spreadsheet, and **File** reads a
   CSV file or GeoJSON points. A first line with column names decides the
   order of pasted cells. The columns are the id, the place, the delivery and
   pickup amounts, the service time and a time window. **More settings** of a
   row has the rest: more time windows, the skills it needs, and whether it
   may be left out.
3. In **Vehicle types**, set the number of vehicles, the depot, the capacity
   and the shift of each type. **More settings** has the profile, the costs,
   the breaks, the limits and the cost model of the type.
4. Optional: **Shipments** carries a load from one place to another, and
   **Jobs from cell layers** makes a job of each cell of a stored layer.
5. In **Objective**, select what to minimise. **Search** has the time limit
   and the seed.
6. Click **Plan routes**.

**Open a problem file** reads a VROOM JSON problem or a request of this API
and fills the tables with it. A VROOM problem that gives matrices in place of
coordinates is sent as it is and can be edited as JSON only.

The map draws each route in its own colour and numbers the stops in visit
order. A job that is not in a route has a `!` mark. The Summary has the totals,
one row for each route (stops, load, distance, duration, money) and the
unassigned jobs with their reasons. Click a route row to show that route alone.

**Export** has the plan as GeoJSON, the stops as CSV, a VROOM solution and a
CVRPLIB `.sol` file.

### Location-allocation

The location-allocation tool chooses sites for weighted demand with
`POST /v1/location-allocation`.

1. In **Demand from**, select the points of the table or a cell layer with a
   weight column. The table takes map clicks, pasted rows and files, as the
   tables of vehicle routing do.
2. In **Candidate sites from**, select a table of points, every demand
   location, a grid over the demand area, H3 cell centres or a cell layer.
3. Optional: **Existing sites** has the sites that are already there. Each is
   kept in the solution, is a competitor, or is a candidate.
4. In **Problem**, select the goal. The form then shows the parameters of that
   goal only: the number of sites or a budget, the coverage limit, the share
   to cover, the decay or the capacities. **Trade-off curve** solves a range
   of site counts.
5. In **Travel modes**, set the profile or the transit feed and the longest
   trip of each mode. A street mode can measure money or time and money with a
   cost model.
6. Optional: set the direction, the rule that combines the modes
   (**Combining modes**) and **Scenarios**, which solve the same problem again
   with other weights or another problem.
7. Click **Choose sites**.

Demand or candidates given as CSV or GeoJSON text in the request are kept as
written. The form has no fields for them; edit them in the JSON view.

The map draws a ring around each chosen site and a line from each demand point
to its site. The Summary has the status, the demand that is served and covered,
one row for each site, the trade-off curve (objective by number of sites) and
the share of the demand within each impedance. Click a site row to show that
site and its lines alone. **Export** has the sites and lines as GeoJSON and
the sites, allocation, demand and candidates tables as CSV.

## Transit tools

### Transit route, directions and reach

Transit route and transit reach use **Allowed transit modes** checkboxes.

- A checked mode is permitted.
- **Allow all** and **Allow none** change all modes.
- An empty selection excludes all transit vehicle modes.
- New forms use the nine default modes of the API. Air and Other start
  unchecked.

**Transit directions** sends the same inputs to
`POST /v1/transit-directions`. The Summary shows walk, board, ride, alight and
transfer instructions with platforms and times in the feed timezone. Expand
**Walking instructions** to see street and facility steps. This endpoint gives
JSON only. The other transit tools also give server GeoJSON.

When custom request JSON is active, a notice shows that it overrides the form.
**Use form** removes the override.

![MTR transit route from Tsuen Wan in 3D](../assets/images/console-mtr-transit-route.jpg)

### GTFS editor

The GTFS editor makes scenarios. A scenario adds new lines to a loaded feed, or
makes a separate feed.

1. Click **+ Add line**.
2. Click stops on the map in order. A click on a feed stop (small circle) uses
   that stop. A click in a different location makes a new stop.
3. Optional: drag a stop to move it. Right-click a stop to remove it.
4. Set the speed, the dwell time, the directions, the days and the headway
   windows.
5. Optional: use **Existing routes** to copy the stop pattern of a route, or an
   express variant with fewer stops. You can also remove base routes from the
   scenario.
6. Click **Build feed**. The console writes a separate feed, loads it and
   selects it.

To compare with the original feed, select the original feed in the feed
selector. **Revert** removes the built feed. **Export GTFS** downloads the
scenario as a zip file. The editor does not change the original feed or its
zip file. Scenario documents are in `.netweevil/gtfs_scenarios/`.

### Timetable editor

**Transit → Timetables** opens the timetable editor. It makes and changes
[timetable edits](../guides/transit-edits.md): documents that change the
timetable of loaded feeds without a new import. The browser app has the same
editor.

1. Type a name, choose the feeds under **On** and click **New edit**.
2. Add changes:
    - **Frequency** adds "buses every 10 minutes from 07:00 to 19:00" for
      the trips with a stop in the part of the map on screen. Change the
      modes, lines, area, days and times under **Trips**.
    - **New line** starts a bus line and waits for clicks on the map. A
      click near a stop of the feed uses that stop; elsewhere it makes a new
      stop. Drag a stop to move it. The running times come from the speed
      profile of the mode, from an average speed or a speed profile you give,
      or from seconds typed for each stop. **Follow the streets** and
      **Follow the rails** find the way when the edit is applied; **Write
      the ways into the edit** stores it in the stops. **Read GeoJSON** takes
      a line with points for the stops.
    - **Copy a line** finds a route and one of its stop patterns. Untick
      stops for an express copy, or start a new line from the pattern.
    - **Other change** has all 22 operations, from cancelling trips to
      joining lines.
3. The arrows set the order in which the changes apply. The engine checks
   the edit while you type. Each change shows the runs it adds, removes and
   changes, and the errors and warnings that it causes.
4. **Variant** makes an alternative. Changes above the variants apply to
   all of them; **Only here** moves a change into the variant, and **Leave
   out** keeps a change out of one variant. **Copy of this one** copies a
   variant. Each variant has its own colour on the map.
5. **On top of** applies other stored edits first, in the order shown.
6. **Effect** shows the runs of each variant, **Count vehicles** (vehicles,
   trips, vehicle kilometres and hours, before and after), and **Route
   both**: the journey placed in the transit route tool, with and without
   the edit, side by side.
7. **Save** stores a new version. When someone else saved the edit in the
   meantime, the editor offers to open the stored one, to save over it, or
   to save a copy. **Versions** opens an older version.
8. **Export and more** downloads the edit as JSON, the edited feed as GTFS
   (the whole feed, or only the changed parts), builds and loads it as a
   separate feed, duplicates or deletes the edit.

The list of stored edits imports an edit, a scenario of the GTFS editor, or
the difference of two loaded feeds as an edit. **Use** and **Use in transit
tools** put an edit into the **Timetable edits** field of Transit route,
Transit directions and Transit reach; the transit modes of
Location-allocation have the same field. The field offers the edits made
for the feed, the feeds or the feed set that the tool uses; one request can
carry a feed set, edits and live data together. A request has `edits` only
when the field names an edit. Edits are stored in `.netweevil/transit_edits/`.

**Feeds**, **Timetables** and **Profiles** open in place of the tool panel.
One of them is open at a time: opening one closes the others.

## Indoor tools

**Indoor route** and **Door to door** use the indoor sites of the workspace.
Pick the site and the level at the top of the panel. The map shows the
surfaces, portals, lifts, stairs, POIs and entrances of that level. A map
point is on the shown level, unless the end has its own level. An end can
also be a POI or room name or ref.

- Indoor route calls `POST /v1/indoor/route`. It needs no dataset.
- Door to door calls `POST /v1/door-to-door/route` with the selected street
  profile. Each end is in the site or on the street. The result shows one
  line per leg: indoor, street, indoor.

See the [indoor routing guide](../guides/indoor-routing.md).

## Simulation

The simulation tool makes a scenario from the form: agents, duration,
departures, weighted destinations (optional) and a slow zone drawn on the map
(optional).

1. Fill in the form.
2. Start the simulation. The console polls its status.
3. Use the playback controls to see the agent frames and the edge congestion.
4. Optional: pause, resume, change the speed factor, or close a zone during
   the run.

## Cells

The **Cells** tool shows the H3 cell layers of the workspace. It uses the
`/v1/h3` endpoints and needs no dataset.

1. Select a layer, or type an id and click **Create** to make an empty layer.
2. Select a column. To paint a new column, type its name and click **Use**.
3. Read the map. The colour of a cell shows its value in the column, from the
   column minimum (light) to the maximum (dark) on a light basemap, and from
   dark to bright on a dark basemap. A cell without a value in the
   column has an outline only. Hover a cell to see all its values.

**CSV** downloads the layer. **Delete** removes the layer.

### Paint cells

1. Turn on **Paint**. The map does not pan while Paint is on.
2. Set the resolution (5 to 11), the operation (set, add, multiply or clear)
   and the value.
3. Select **Brush** or **Area**.
4. Paint on the map:
    - A click paints the cell under the pointer.
    - A brush drag paints each cell along the drag once.
    - An area drag paints each cell with its centre in the rectangle.

The console sends the stroke when you release the mouse button. Then it loads
the layer again. A cell without values in all columns disappears.

### Import a CSV file

1. Select the file.
2. Optional: type a layer id in **Into layer**. The default is the selected
   layer. The import adds the rows to the layer and keeps the other cells.
3. For a table with a `cell` column, keep **Points** off. For a table of
   points, turn on **Points** and set the resolution and the longitude and
   latitude columns.
4. Select the aggregation. **sum** adds the values of each numeric column.
   The other aggregations apply to each numeric column except `cell` and the
   coordinates.
5. Click **Import**.

### Import polygons

**Import polygons** makes demand from areas such as census zones. It calls
`POST /v1/demand/distribute`.

1. Select a GeoJSON file of polygons or points.
2. Optional: type a layer id in **Into layer**. The default is the selected
   layer.
3. Set the resolution of the cells.
4. Select the property with the value. Without it, each feature counts 1.
5. Click **Import**.

The value of a polygon is split over its cells by area. The layer column has
the name of the value property, or `weight`. Use the layer as demand in
location-allocation or as jobs in vehicle routing.

### Surge

Select a demand column and a supply column of the layer, and turn on
**Surge**. The console sends `POST /v1/h3/surge`. The map colours each cell
by its surge multiplier: grey at 1×, dark red at the maximum (pale
yellow on a dark basemap). Turn off
**Surge** to show the values again.

## 3D view

![3D walking route through MTR stations in Hong Kong](../assets/images/console-3d-walking-route.jpg)

Click **3D** above the map to draw edges, route legs and stops at their source
elevations. Use the Hong Kong dataset from the
[Hong Kong tutorial](../guides/hong-kong-tutorial.md) for a full example.

**Style** contains these 3D controls:

- tilt and vertical exaggeration,
- x-ray basemap opacity, which keeps underground geometry visible,
- elevation colours and an altitude slice in source metres,
- **DEM terrain**, which shows a prepared local terrain raster.

Exports keep the original XYZ coordinates when the display uses exaggeration.
The viewer does not add DEM height to network coordinates. The viewer does not
convert vertical datums. Edges without Z coordinates draw at zero and show
grey in elevation colours.

With a transit feed loaded, 3D mode shows platform surfaces and GTFS boarding
points. **Station platforms and boarding points** turns this overlay on and
off.

- Purple surfaces are surveyed platform units.
- Amber surfaces are platform floor footprints.
- Teal points are GTFS boarding locations on the pedestrian network.

**Local reference layers** loads local GeoJSON files, for example the MTR
platform and exit files of the Hong Kong tutorial. The limit is 50 MB for each
file. You must load the files again after a page reload.

**Max marker snap distance (m)** limits the gap from A or B to the street
network. The default is 50 m. A value of zero requires an exact attachment.
Dashed amber lines show these gaps. They are estimates, not routed paths. In
3D mode, A and B altitude fields constrain the snap to a source elevation.

The [terrain guide](../guides/terrain.md) tells how to prepare terrain tiles.

## Develop the console

1. Start an API on `127.0.0.1:8080`.
2. Start the development server:

    ```bash
    cd frontend
    pnpm install
    pnpm dev
    ```

3. Open `http://localhost:5173`. The development server sends `/v1` to
   `127.0.0.1:8080`.

To use a different API, set `NETWEEVIL_API=http://host:port` before
`pnpm dev`. You can also set the API base URL in the header. The API sends
permissive CORS headers.

`pnpm build` writes a static bundle to `frontend/dist/`. You can serve this
bundle from a static host. Set the API base URL in the header.

In development, `window.__netweevil` gives access to the store and run helpers
from the browser console. `window.__netweevilProfile` holds the number of
React commits and the render time since the page loaded.

The design tokens and the patterns for panels, forms, tables and empty states
are in `frontend/README.md`. Use them when you add a panel.

Run the checks before you commit a change:

```bash
pnpm --dir frontend typecheck
pnpm --dir frontend test
```
