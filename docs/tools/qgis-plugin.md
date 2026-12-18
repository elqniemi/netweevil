# QGIS plugin

The NetWeevil QGIS plugin sends requests to a running NetWeevil HTTP API. It
loads the results into the QGIS project as layers.

The plugin does not contain the routing engine and does not run the CLI. It
sends JSON requests and reads JSON or GeoJSON results.

## Compatibility

The plugin supports QGIS 3.28 to 4.99:

- QGIS 3.28 and later 3.x versions (Qt 5),
- QGIS 4.x (Qt 6).

The metadata sets `supportsQt6`. The module `netweevil_qgis/compat.py`
contains all Qt and QGIS version differences.

## Install the plugin

### Install from a ZIP file

1. Go to the repository root.
2. Make the plugin package:

    ```bash
    scripts/package_qgis_plugin.sh
    ```

    The script reads `version` from `qgis_plugin/netweevil_qgis/metadata.txt`.
    It writes `dist/netweevil_qgis-<version>.zip`.

3. In QGIS, open **Plugins → Manage and Install Plugins → Install from ZIP**.
4. Select `dist/netweevil_qgis-<version>.zip`.
5. Click **Install Plugin**.
6. Enable **netweevil** in the plugin list.

### Link the source for development

Make a symbolic link from the QGIS profile to the plugin source. Use `QGIS4`
in place of `QGIS3` for QGIS 4.

macOS:

```bash
mkdir -p "$HOME/Library/Application Support/QGIS/QGIS3/profiles/default/python/plugins"
ln -s "$(pwd)/qgis_plugin/netweevil_qgis" \
  "$HOME/Library/Application Support/QGIS/QGIS3/profiles/default/python/plugins/netweevil_qgis"
```

Linux:

```bash
mkdir -p "$HOME/.local/share/QGIS/QGIS3/profiles/default/python/plugins"
ln -s "$(pwd)/qgis_plugin/netweevil_qgis" \
  "$HOME/.local/share/QGIS/QGIS3/profiles/default/python/plugins/netweevil_qgis"
```

Windows PowerShell:

```powershell
New-Item -ItemType Directory -Force "$env:APPDATA\QGIS\QGIS3\profiles\default\python\plugins"
cmd /c mklink /D "$env:APPDATA\QGIS\QGIS3\profiles\default\python\plugins\netweevil_qgis" "C:\path\to\netweevil\qgis_plugin\netweevil_qgis"
```

Restart QGIS after you make the link.

## Start the API

1. Start the API with the dataset and the profiles that you need:

    ```bash
    netweevil api serve \
      --dataset groningen_2026_05 \
      --default-profile examples/profiles/car_research_v1.yml \
      --profile examples/profiles/pedestrian_research_v1.yml \
      --transit-feed openov_groningen \
      --bind 127.0.0.1:8080
    ```

2. Remove `--transit-feed` if you do not need transit analyses.

From a source checkout, use `cargo run -p netweevil-cli -- api serve ...`.

## Connect

1. Click the netweevil button on the toolbar. The dock opens.
2. Make sure that the API URL in the connection bar is correct. The default is
   `http://127.0.0.1:8080`.
3. Click **Connect**. The plugin also connects automatically when the dock
   opens and before each run.
4. Read the status line. It shows the dataset, the number of profiles and the
   number of transit feeds.
5. Select a profile in the connection bar, or keep the service default.
6. Optional: set **Workspace root** in the Settings tab.

The plugin uses the workspace root to resolve relative paths, for example
`.netweevil/runs/...`. Set it to the folder in which the API runs. This keeps
the QGIS outputs with the other workspace files. The default is your home
folder.

The connection check uses a short timeout. An API that is not available does
not stop QGIS for the full analysis timeout.

The **Timeout seconds** setting applies to analyses. See [Timeout](#timeout).

## Tabs

The dock has a connection bar at the top: API URL, **Connect**, a status
indicator and the active profile. The tabs are below the bar.

| Tab | Purpose |
|---|---|
| Route | Street route between two points |
| Transit | Walk access and scheduled GTFS transit route |
| Service Area | Reachable network or polygons around one or more origins |
| OD / Matrix | Origin-destination pairs and travel matrices |
| Trip | Best visit order of many stops, with service times and time windows |
| Vehicle Routing | Routes of a fleet for the jobs of a point layer |
| Location-Allocation | Sites chosen from candidates for weighted demand points |
| Simulation | Agent-based traffic simulation with playback |
| Runs | Load saved results again without a new request |
| Settings | Workspace root, timeout, saved file format and dataset information |

Each tab shows the points and inputs first. Advanced options are in sections
that you can expand.

Unsafe degraded-routing modes are off by default. The plugin does not save
them between sessions. They show in red when they are on. The plugin asks for
confirmation before it sends a request with them. The plugin saves all other
connection and analysis settings between sessions.

## Progress and Cancel

The plugin sends each request from a background thread. You can use QGIS
while the API calculates, while the answer downloads and while the plugin
reads the answer.

The progress row is below the tabs. It has a bar, a text and a **Cancel**
button.

- While the API calculates, the text shows the analysis, the stage, the
  amount that is done and the time since the start. An example is
  `Matrix: matrix rows, 1,200 of 5,000 (24.0 %) · 12 s`.
- While the answer downloads, the text shows the downloaded size. The bar
  starts again at zero for the download.
- Then the text shows `reading the result` and `loading the layers`.
- After the request, the text shows how the request ended and how long it
  took.

One analysis runs at a time. The run buttons are off until it ends.

**Cancel** stops the running request. The plugin asks the API to stop the
analysis and closes the connection. The plugin loads no result.

The plugin also cancels the running request when you close the dock or turn
off the plugin.

QGIS makes the layers of a result in the window thread. For a large result,
the window can stop for a short time while the text shows
`loading the layers`.

A running simulation shows its progress in the same row. Use the controls of
the Simulation tab to pause or cancel a simulation.

### Older API versions

The plugin works with an API that has no progress endpoint (`/v1/progress`).

- The bar shows that work is in progress, without an amount.
- The text shows `waiting for the server` and the time since the start.
- **Cancel** closes the connection. Such an API can continue the analysis to
  its end.

### Timeout

**Timeout seconds** (Settings tab, 30 by default) is the longest time without
a sign of life from the API. These are the signs of life:

- The API accepts the connection.
- A part of the answer arrives.
- The API answers a progress request with the state of this analysis.

An analysis that reports progress can run longer than the timeout. An API that
reports no progress has the full timeout to answer. This applies to an older
API. Raise the value for a long analysis on such an API.

A request that gets no sign of life within the timeout fails with a message
that names the setting.

Vehicle routing and location-allocation run as jobs on the API. A job can run
for any length of time. The request fails when the plugin cannot read the
state of the job for the timeout.

## Workflows

### Route

1. In the Route tab, click **Pick On Map** under Start.
2. Click the map. Click the button again to stop picking.
3. Do steps 1 and 2 for End.
4. Optional: click **From Selected Feature** to use the selected feature of
   the active layer. Click **From Layer or File...** to use the first feature
   of a layer or file. **Start + End From Layer or File...** sets the two
   points in one step. See
   [Points from layers and files](#points-from-layers-and-files).
5. Click **Run Route**.

The plugin loads the route as a group of layers and tables: the route, segment
rows, hop segments, violations, and road type and surface breakdowns.

Two options add more data:

- **Countries/states, border crossings, and timezones** (`returns.admin_areas`)
  adds a `regions` line layer.
- **Elevation profile, ascent, and descent** (`returns.elevation`) adds an
  `elevation_profile` table.

The route id increases after each run, so a new run does not overwrite a
result. The **Returned Route Detail** and **Connectivity + Fallback** sections
contain the advanced request fields.

### Transit

Start the API with one or more `--transit-feed <feed_id>` options.

1. In the Transit tab, select a loaded feed.
2. Type a departure time, for example `2026-05-11T08:30:00+02:00`.
3. Pick an origin and a destination on the map, or use a selected feature, a
   layer or a file. The buttons are the same as in the Route tab.
4. Optional: change the modes and the access and transfer limits in
   **Modes and Limits**.
5. Click **Run Transit Route**.

The plugin saves the JSON result. It loads a route summary and layers for
legs, stops and stop segments. Access, egress, transfer and transit legs have
different styles.

### Service area

1. In the Service Area tab, add origins with **Pick On Map**,
   **Add Selected Features**, **Add From Layer or File...**,
   **Use Route Start** or **Use Route Start + End**.
2. Type the thresholds, for example `300, 600`.
3. Select the unit: **Distance (m)** or **Travel time (s)**.
4. Select the street network options, or set **Mode** to **Transit feed**. The
   tab shows only the controls of the selected mode.
5. Click **Run Service Area**.

**Direction** selects outbound areas (travel from the origins) or inbound areas
(travel to the origins, static only).

The origin list has no length limit. **Add Selected Features** adds a whole
selection in one step. **Add From Layer or File...** adds all features of a
layer or file in one step. **Reuse Last Origins** and the saved settings keep
lists of up to 2,000 origins; a longer list is used for the run and not kept.

**Max geometry points** is the most geometry points the API may return, for
road and transit service areas (`returns.max_geometry_points`, 1,000,000 by
default). The API refuses a larger result. Raise the value for many origins or
long thresholds, or select **Polygon** output to get fewer points.

**Polygon generation** has these fields. The plugin does not send empty
fields.

- **Denoise (0-1)** removes small parts.
- **Min part area m2** removes parts below this area.
- **Min hole area m2** fills holes below this area.
- **Cell size m** sets the tracing grid.

The plugin loads the result as layers grouped by threshold and geometry type.

### Trip

1. In the Trip tab, add 2 to 2000 stops. Use one of these methods:
    - **Pick On Map**. Each click adds a stop until you click the button again.
    - **Add Selected Features**.
    - **Add From Layer or File...**. The plugin adds nothing if the stops do
      not all fit in the limit of 2000.
    - **Use Route Start + End**.
    - Set **Source** to **Layer or file**. The plugin then reads the stops
      from the layer for each run.
2. Select a mode: round trip, fixed start or end, fixed endpoints, or open.
3. Type a departure time in seconds or as `H:MM[:SS]`.
4. Type a default service time.
5. Select if late arrivals are permitted.
6. Click **Run Trip**.

Stop lines use the format `id,lon,lat[,service_s[,earliest_s[,latest_s]]]`.
The plugin reads layer fields with the names `service_s`, `earliest_s` and
`latest_s`.

The plugin sends the request to `/v1/trip` and loads these layers:

- `visits`: points with labels in visit order. Late stops are red.
- `legs`: lines with from stop, to stop, distance and time.
- `trip_summary`: a table with one row.

The log shows the visit order, totals, time window status and the optimizer
method, proof flags, costs and times.

### Vehicle routing

1. In the Vehicle Routing tab, select the depot layer and the job layer. Each
   is a layer of the project, or a file that you open with **File...**. The
   vehicles start and end at the first depot.
2. Optional: select the fields with the delivery amount, the service time and
   the time window of each job. The plugin selects fields with the names
   `delivery`, `service_s`, `earliest_s` and `latest_s`.
3. Type the number of vehicles, the capacity and the shift.
4. Select what to minimize and type the time limit of the search.
5. Click **Plan Routes**.

The plugin sends the request to `/v1/vrp` as a job and shows the progress of
the search. It loads these memory layers in a group:

- `routes`: one line for each route, in its own colour, with stops, load,
  distance, duration and money.
- `stops`: points with labels in visit order and the arrival times.
- `unassigned`: jobs that are not in a route, with the reason.

**Advanced JSON** takes a JSON object that the plugin merges into the request.
Objects merge by key. Lists and values replace what the form sets. Use it for
more vehicle types, shipments, breaks or a cost model, for example
`{"fleet": {"vehicle_types": [...]}}`. The objectives money and generalized
cost need a `cost_model` on each vehicle type.

### Location-allocation

1. In the Location-Allocation tab, select the demand layer and its weight
   field. The layer is a layer of the project, or a file that you open with
   **File...**.
2. Select the candidate layer, or turn on **Use the demand points as
   candidates**. The capacity and fixed cost fields are optional.
3. Select the problem: p-median, maximal coverage, p-center, set covering, or
   fixed costs plus travel. Type the number of sites and the other values that
   the problem takes.
4. Type the travel cutoff in seconds and select the direction.
5. Click **Choose Sites**.

The plugin sends the request to `/v1/location-allocation` as a job. It loads
these memory layers in a group:

- `sites`: the chosen sites with a number, the demand weight they serve and
  the mean and largest impedance.
- `allocation`: one line from each demand point to its site, in the colour of
  the site.

The log shows the status, the objective, the served demand and the trade-off
curve when the request has one. **Advanced JSON** is merged into the request,
for example `{"problem": {"curve": {"min": 1, "max": 6}}}` or a `modes` list
with transit.

Memory layers are not saved with the project. Export a layer to keep it. The
plugin saves the response JSON to the response path of the tab.

### OD and matrix

- OD: set **Source** to **Pairs file (CSV or JSON)** and set **Pairs file** to
  a pairs document. Or set **Source** to **Lines of a layer or file** and
  select a line layer. Click **Run OD**.
- Matrix: set the **Source** of the origins and of the destinations. **Layer
  or file read by QGIS** takes a layer of the project or a file that you open
  with **File...**. **Point-set CSV or JSON file** takes a file in the format
  below. Click **Run Matrix**.

With **Lines of a layer or file**, each line is one pair. The pair goes from
the first vertex of the line to the last vertex. The plugin skips features
that are not lines. **ID field** gives the id of each pair. The plugin does
not make pairs from two point layers that have the same ids. Use a pairs file
for such data.

OD CSV files use the columns `id,source_lon,source_lat,target_lon,target_lat`.
The columns `source_z,target_z` are optional. Point CSV files use `id,lon,lat`.
The column `z` (metres) is optional. JSON files contain `pairs` or `points`.
The plugin reads CSV files and sends their contents to the API as JSON.

### Simulation

1. Add one or more fleets: profile, agent count, origin and destination
   distributions, departure curve and behavior. The distribution **Weighted
   points from a layer or file** reads the points of a layer of the project,
   or of a file that you open with **File...**.
2. Optional: add polygon zones (no access, speed or capacity factors, high
   traffic, spawn or attract).
3. Click **Run Simulation**.
4. Optional: control the run. You can pause, resume, cancel, change the speed
   factor, add fleets, and add or remove zones.
5. Use the playback slider or **Play** to see the agents.
6. Load congestion windows, busy segments, or a temporal layer for the QGIS
   Temporal Controller.

### Saved runs

1. In the Runs tab, select a file from the runs folder, or browse to a file.
2. Keep **Kind** at **Auto detect**.
3. Click **Load Run**.

The plugin reads API result JSON, GeoJSON, CLI result JSON and run manifests
with a status of succeeded.

## Points from layers and files

Each tab that takes points can read them from a layer of the project or from
a file. QGIS opens the file. The plugin does not add the file to the project
and does not send the file to the API.

| Tab | Points | Control |
|---|---|---|
| Route | Start, End | **From Layer or File...**, **Start + End From Layer or File...** |
| Transit | Origin, Destination | **From Layer or File...**, **Origin + Destination From Layer or File...** |
| Service Area | Origins | **Add From Layer or File...** |
| Trip | Stops | **Add From Layer or File...**, or **Source** set to **Layer or file** |
| OD / Matrix | Matrix origins and destinations | Layer list with **File...** |
| OD / Matrix | OD pairs | **Source** set to **Lines of a layer or file** |
| Vehicle Routing | Depots and jobs | Layer list with **File...** |
| Location-Allocation | Demand points and candidates | Layer list with **File...** |
| Simulation | Weighted origin and destination points | Layer list with **File...** |

The Route tab has no input for via points.

### Select the source

A button with the text **From Layer or File...** opens a dialog with these
inputs:

- **Layer**: a layer of the project that has a geometry. The dialog starts
  with the active layer.
- **File...**: opens a file and adds it to the layer list of the dialog.
- **ID field**: the field with the id of each point. `(auto)` uses the first
  of the fields `id`, `name`, `label` and `fid` that has a value. Upper case
  and lower case are the same in these names.
- **Use selected features only**: this is on when the layer has selected
  features.

The tabs with a layer list have the same **File...** button next to the list.
The Simulation tab uses the selected features of a layer that has a selection.

The buttons use the features as follows:

- A route or transit point comes from the first feature.
- **Start + End From Layer or File...** uses the first feature and the last
  feature. If the source has only one line, the plugin uses the two ends of
  the line.
- **Add From Layer or File...** adds all features to the end of the list.
- **From Selected Feature** and **Add Selected Features** use the selected
  features of the active layer without a dialog.

A feature without an id gets an id from its feature number. In the origin
list, the stop list and the OD pairs, the plugin adds a number to an id that
is there already, for example `depot_2`.

### File formats

**File...** opens the vector formats that QGIS reads through OGR. Examples are
GeoPackage, GeoJSON, Shapefile, FlatGeobuf and KML.

- If a file has more than one layer with a geometry, the plugin asks which
  layer to use.
- A file layer stays in its layer list until you open a different file in
  that list. The plugin does not open the file again in the next QGIS
  session. It saves only the folder of the file.

The plugin reads CSV files (`.csv`, `.tsv`, `.txt`) as follows:

- The first row has the column names.
- The delimiter is a comma, a semicolon, a tab or a vertical bar.
- The coordinate columns have the names `lon` and `lat`, `longitude` and
  `latitude`, `x` and `y`, or `easting` and `northing`. The names `lng`,
  `long`, `xcoord`, `x_coord`, `ycoord` and `y_coord` are also possible.
- If there are no coordinate columns, the plugin reads a WKT column with the
  name `wkt`, `geom`, `geometry`, `the_geom`, `wkt_geom` or `geom_wkt`. All
  rows must have the same kind of geometry as the first row: points, lines or
  polygons. The plugin skips the other rows.
- A number can have a decimal comma if the delimiter is not a comma.
- The other columns are fields. You can select one of them as the ID field.
- The plugin skips rows without coordinates that it can read.

### Coordinate reference systems

The plugin transforms the points from the CRS of the layer to WGS84
(EPSG:4326).

Some files do not name a CRS. An example is a CSV file with the columns `x`
and `y`.

- If all coordinates fit longitude and latitude in degrees, the plugin reads
  them as EPSG:4326. The message of the load says so.
- If not, the plugin asks you for the CRS, for example `EPSG:3067`.

CSV columns with the names `lon`, `lng`, `long` or `longitude` and `lat` or
`latitude` are always EPSG:4326.

### Lines and polygons

The layer lists show all layers that have a geometry. A feature that is not
one point gives one point:

- A line or a polygon gives a point that is on it. If QGIS finds no such
  point, the plugin uses the centroid.
- A multi-point with more than one point gives its first point.

The plugin tells you how many features it reduced to one point. It also tells
you how many features it skipped because they have no geometry that it can
use. The message is in the status text of the tab when you set a point or add
points to a list. It is in the log when the plugin reads a layer for a run.

### Large layers

The plugin reads the features in the QGIS window thread. For 5,000 features
or more, it shows a dialog with the progress and a **Cancel** button if the
read takes longer than a moment. You cannot use the QGIS window during the
read.

The plugin writes all points to a list in one step. The origin list of the
Service Area tab has no length limit. The saved settings keep lists of up to
2,000 origins. A trip has at most 2000 stops.

## Notes

- The plugin transforms map points and layer features from their CRS to WGS84
  before it sends them.
- Route and transit requests always use JSON results. This keeps segment rows,
  breakdown tables and legs available.
- The **Saved OD/Matrix/Area format** setting changes only the file format of
  saved batch results.
- Saved results keep the `service` metadata of the API result.

## License

The QGIS plugin is available under the MIT license. The plugin folder
contains a `LICENSE` file, so each ZIP package contains the license text.

## Run a scenario plan from the QGIS Python console

Open the plugin, connect to the API, and save a plan such as
[`groningen_works`](../guides/scenario-planner.md) in that workspace.
Start the job in the QGIS Python console.

```python
from qgis.utils import plugins
dock = plugins["netweevil_qgis"].dock
job = dock.run_plan("groningen_works")
```

Check progress with `dock.plan_job(job["job_id"])`. Once its `state` is
`done`, load a comparison by the analysis ID in the plan.

```python
layer = dock.load_plan_result(job["run_id"], "travel_times")
```

The layer uses the API's GeoJSON export. A comparison without spatial
features appears as a table. Pass an inline plan dictionary to
`run_plan` to try a plan without saving it first.
