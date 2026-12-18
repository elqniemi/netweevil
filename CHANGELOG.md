# Changelog

All notable changes to NetWeevil are in this file.

## Unreleased

### Fixed

- Web console: a reload restores the saved state again: the tool, the points,
  the form values and the width of the sidebar. Since the change to design
  tokens the console started from its defaults on every load.
- QGIS plugin: QGIS no longer freezes while an analysis runs (#8). Requests,
  downloads and the reading of results run on a background thread. One
  analysis runs at a time and the run buttons are disabled until it ends.
- Transit routes now prefer fewer transfers at equal door-to-door times.
  When those also tie, depart-after searches prefer a shorter final street
  leg and arrive-by searches prefer a shorter initial street leg.

- Multi-feed fare searches retain tickets across more than four fare groups.
- Exact traffic routing skips redundant traversal calculations on edges with
  fixed speed factors. Timed closures and variable rules still use the wait search.
- The Lelylijn example resolves both parameter sweeps and allows enough time for
  the baseline journey to Lelystad.
- Routes on a hierarchy with more than 2^32 arcs in one direction no longer
  cut off the positions of the arcs when they unpack a route.
- `cache prune` no longer counts the bundles of a copied or moved workspace as
  unreferenced.

### Added

- Routes on a network with closed roads, for the planning of a heavy
  transport. `analyze resilient-route` finds the best route and up to 15
  alternatives that share little of their length. A closure set closes roads
  by structure, OSM way, name, point, line, area or rule (`closures` in the
  request, `--close` and `--closures`). Nothing is built for a closure, so a
  rerun costs the searches only.
  `analyze bottlenecks` closes each bridge and tunnel of the best route in
  turn and reports the extra time, the extra distance or `no_route` for each,
  for one pair or for every pair of a list of origins and destinations, up to
  400 pairs. `analyze structures` writes the bridges and tunnels as GeoJSON
  with a status (`open`, `closed`, `not_passable`, `no_access`) and the limits
  of OSM; a selector picks them by route, distance to a route, kind, road
  class, length, limit, area, name or status.
  Certainty scores (`certainty` in the request, `--scores`) give each route
  the product of the relative scores of its ways. `time_per_halving_s` weighs
  it against the cost of the route, `min_score` closes the ways below a
  floor, and `alternatives.method: tradeoff` gives the fastest route, the
  most certain route and routes between them.
  The HTTP API has the analyses as `POST /v1/resilience/routes`,
  `/v1/resilience/bottlenecks` and `/v1/resilience/structures`, and keeps a
  closure set and a set of scores for the requests that follow
  (`/v1/resilience/closures`, `/v1/resilience/certainty`). The web console
  has a **Bottlenecks** tool.
  When the roads nearest to a point are a piece that the profile cannot
  leave, these analyses use the nearest road within the snap distance that
  is not cut off, and the result has a warning.
  On the roads from motorway to secondary of the Netherlands, Germany and
  Poland, five routes from Rotterdam to Warsaw took 2.3 s in a running API
  and 2.8 to 3.0 s after a closure. The sweep of the 546 structures of the
  best route took 1.8 s, and the sweep of 100 pairs 36 to 44 s. See the guide
  "Heavy transport".
- `dataset import` takes several OSM extracts and makes one dataset of them.
  `--road-classes` keeps only the named road classes and their link roads
  while it reads, and the memory estimate follows it. The edges of bridge and
  tunnel ways carry a flag each; a dataset that an older version imported has
  none, and the analyses above then find no structures. `dataset update` does
  not take a dataset of several extracts or with `--road-classes`.
- The profile `examples/profiles/truck_heavy_60t_v1.yml`: the truck profile
  with a vehicle of 60 t and 4.20 m height. `examples/heavy-transport/` has
  the requests of the guide.
- Progress and cancellation for long analyses. An analysis request with the
  header `X-NetWeevil-Progress: <token>` reports its stage, its count and its
  elapsed time on `GET /v1/progress/{token}`. `DELETE /v1/progress/{token}`
  asks the analysis to stop; its request then answers with status 409. An
  analysis with a token also stops when its client closes the connection.
  The commands under `analyze`, `plan` and `experiment` show a progress line
  on stderr (`--progress auto`, `on` or `off`). The handle behind both is
  `netweevil_core::progress`. See the guide "Progress and cancellation".
- Points of an analysis from GIS files. `analyze od`, `matrix`,
  `accessibility` and `service-area` read their points from GeoJSON, CSV,
  GeoPackage and GeoParquet files (`--pairs`, `--origins`, `--destinations`
  and `--destination`, with `--origins-layer`, `--destinations-layer`,
  `--pairs-layer`, `--id-column` and `--crs`). Request documents of the
  command line name a file in place of a point list: `origins_file`,
  `destinations_file`, `points_file`, `stops_file`, `waypoints_file`,
  `origin_file`, `destination_file` and `pairs_file`. A file in another
  coordinate system is reprojected. A line gives a pair from its first to its
  last vertex; an area gives its centre, with a warning.
  `POST /v1/points/read` reads an uploaded file and returns its points, for
  clients that have no GIS reader. See the guide "Points from GIS files".
- Low-memory mode for the batch analyses. `analyze matrix`, `od`,
  `accessibility` and `service-area` take `--memory-budget <SIZE>` (`512MB`,
  `2GB` or a number of bytes, at least `64MB`). Request documents and the
  HTTP API take the field `memory_budget`, and `NETWEEVIL_MEMORY_BUDGET` sets
  it for every request that carries none. With a budget the engine works
  through the request in blocks of neighbouring points and gives the same
  result. A matrix or OD batch written to a `.csv` file is written block by
  block, in block order, without route geometry unless the request asks for
  it; such a matrix can have more than 4,000,000 cells. The budget does not
  count the mapped network files or a result that is built in one piece. A
  1000 × 1000 matrix of the Netherlands took 62 s and 1.9 GB of allocated
  memory with `--memory-budget 1GB`, against 44 s and 5.8 GB in the default
  mode. See the guide "Low-memory mode".
- Routing on a data set that is much larger than memory. From 2^26 directed
  edges a search holds its labels in pages that it allocates on first write
  and frees after the search, and the unpacking of routes keeps its triangles
  in a cache of at most 40 MB. `NETWEEVIL_SEARCH_MEMORY` (`auto`, `dense`,
  `sparse`) selects the form for a process. Results do not depend on it. On
  the Netherlands with `sparse`, 1000 routes used 0.08 GB of heap in place of
  1.3 GB, and an engine with 7.7 GB of files ran 300 routes under a memory
  limit of 760 MiB. See the guide "Continent-scale routing".
- `profile compile` and the profile compiles of the API store the
  lower-bound weights of the hierarchy in the compiled profile for a network
  of 2^26 directed edges or more, or with
  `NETWEEVIL_SEARCH_MEMORY=sparse`. The engine then reads them from the file
  on the first route that a multi-edge turn restriction blocks. Without them
  it builds them in memory, as before. The bundle format version is the same.
- A workspace can be copied or moved to another machine. When the absolute
  path of a bundle in a manifest names no file, the bundle is read from the
  same place below the `.netweevil` directory of the current workspace.
- `dataset import` of an OSM extract and `profile compile` estimate their
  peak memory before they start and compare it with the memory of the machine
  or of its control group (Linux). They stop with both numbers when the low
  estimate does not fit, and warn when only the high estimate does not fit.
  `--skip-memory-check` or `NETWEEVIL_MEMORY_CHECK=off` turns the check off.
  Imports through the API make the same check.
- `execute_matrix_blocks` and `execute_od_blocks` hand finished blocks of a
  matrix or OD batch to a sink. `netweevil_report::MatrixCsvStream` and
  `OdCsvStream` write them as CSV.
- QGIS plugin: a progress row below the tabs shows the stage, the amount done,
  the percentage and the elapsed time of the running analysis, then the
  download of the answer. **Cancel** stops the request and asks the API to
  stop the analysis. With an API that has no progress endpoint, the bar shows
  work in progress without an amount.
- QGIS plugin: every tab that takes points reads them from a layer of the
  project or from a file that QGIS opens (GeoPackage, GeoJSON, Shapefile,
  FlatGeobuf, KML, CSV with coordinate or WKT columns). The file is not added
  to the project. An ID field can be chosen. Lines and polygons give one point
  each, and the plugin says how many features it reduced or skipped.
- QGIS plugin: OD pairs can come from the lines of a layer or file. Each line
  is one pair from its first vertex to its last vertex.
- Web console: a progress bar shows the stage, the amount done, the share and
  the elapsed time of a running analysis. **Cancel** and the Escape key ask
  the API to stop it. The progress polls are not part of the performance
  readout.
- Web console: the analysis forms load their points from GeoJSON, CSV,
  GeoPackage and GeoParquet files through `POST /v1/points/read`: single
  points, start and end pairs from two files matched by id or by order, the
  stops of a route with waypoints, and the tables of the vehicle routing and
  location-allocation forms.
- Browser app: points come from GeoPackage and GeoParquet files too, and
  routes can be loaded from a file.
- QGIS plugin: the Service Area tab takes any number of origins (the limit of
  500 lines is gone) and has a **Max geometry points** field for
  `returns.max_geometry_points` of road and transit service areas. **Add
  Selected Features** adds a large selection in one step. A request that gets
  no answer in time names the **Timeout seconds** setting. Contributed by
  Jan Köper (#7).
- Service areas take `multi_origin_mode: count`. The result has one band for
  each number of origins that reach a part of the network, with that number
  in the new `facilities_reachable` column. Parts that only one facility
  reaches show which facilities cannot close without leaving a gap. The QGIS
  Service Area tab offers it as "Count" and colours the areas by that number.
  Contributed by Jan Köper (#9).

- Run scenario plans and read their results from the Python package. The QGIS
  Python console can start a plan, check its job and load a comparison layer.

- Scenario planner for transit. A `transit` change applies timetable edits
  (stored, with a version and a variant, or written in place), a GTFS editor
  scenario or other fare members; a `feeds` change adds and removes feeds or
  names a feed set. `/v1/transit-route`, the new `/v1/transit-batch`,
  `/v1/transit-directions`, `/v1/transit-service-area` and location-allocation
  with a transit mode take `scenario` and `plan`; so do `analyze
  transit-route` and `analyze transit-batch`. Street changes of a scenario
  reach access and egress walks and the routed transfers of a feed. Plans
  compare journeys by route and stops by origin, with fares by currency and
  the vehicles, kilometres and hours of the edits. Documents record the
  feeds and edit versions they use, and `POST /v1/planner/check` reports
  re-imported feeds and newer edits. Exports of planner documents carry the
  timetable edits they name. `netweevil plan run --transit-feed` loads
  feeds for a plan.
- Scenario planner for the street analyses. Parts, scenarios and plans are
  versioned documents under `.netweevil/planner/`. A change closes streets,
  sets attributes (speed limit, class, surface, access by mode, direction),
  adds factors or costs, bans or allows turns, or changes a profile. Streets
  are chosen by edge, source feature, area, name, class or attribute, with
  time limits and modes. Each street analysis takes `scenario` or `plan` in
  the request (`--scenario`, `--plan` on the command line), also the Arrow
  endpoints. A plan returns the baseline, each scenario, the differences by
  identity and indicators. See the guide "Scenario planner".
- Scenario planner: network edits. A `network_edit` change adds, splits,
  moves, reshapes, reconnects and deletes streets and junctions, adds the
  other direction of a one-way street, sets attributes, costs and turn
  restrictions, and links entrances of indoor sites. Every street analysis,
  the map tiles and the edge list use the changed network at once, without an
  import. See "Network edits" on the page "Scenarios and plans".
- Edit logs keep each edit with the state before it: undo, redo, named
  states and the comparison of two states. They read and write osmChange and
  GeoJSON. `netweevil edits` and `/v1/planner/edits/{id}/…` have one
  operation for each action of a map editor.
- `netweevil edits apply` puts the edits into the dataset through its update.
  The state before is kept: `netweevil dataset states`, `netweevil dataset
  restore`, and the same under `/v1/workspace/datasets/{dataset_id}/states`.
- Scenario planner: `direction: both` works on streets that have one
  direction in the dataset.
- `netweevil scenario` (list, show, save, delete, export, import, check,
  resolve, convert) and `netweevil plan run`. The API has the same under
  `/v1/planner`, and `POST /v1/plans/run` runs a plan as a job.
- Scenario planner: signals and junction control. The change `signals` sets
  plans (cycle, green share, phases, offset), priority for transit, stop,
  give-way and roundabout control, and adds or removes signals. Routing and
  both simulation engines use the same table.
- Scenario planner: simulations. `POST /v1/simulation/run`, `POST
  /v1/simulation`, simulation sessions and `simulate run` take `scenario`,
  `plan` and several seeds. All scenarios run with the same agents. A plan
  gives the differences of agents and links, and with several seeds the
  spread and a paired test. The change `simulation` sets fleets, zones,
  demand and settings. Runs without a scenario have the same results as
  before.
- Scenario planner: network edits and signals work together. A `signals`
  change can name a junction that an edit made (`"nodes": ["cut"]`), and the
  control of a junction follows later edits of its streets. Simulations with
  both engines use new streets and leave removed ones. `scenario check
  --migrate` also moves the node ids of `signals` changes.
- `POST /v1/plans/run` takes `resume` and returns the `run_id`. `GET
  /v1/plans/runs/{run_id}` lists the finished simulations of a run, and
  `netweevil plan run --resume` continues one.
- Scenario planner: changes of `traffic` (speeds, factors and incidents by time
  of the week, live states, another traffic set), `demand` (people, trips, jobs,
  H3 layers), `places` (destinations, candidates, depots, vehicles) and `indoor`
  (closed lifts, doors and spaces). Location-allocation, vehicle routing,
  dispatch, H3 surge, indoor and door-to-door routes take scenarios. Nothing is
  built again for these changes.
- Scenario planner: indicators of people, trips, opportunities, vehicle
  kilometres, delay and equity by population group, from weights in the request.
  A plan result also has chart data, geometries of the differences, and what a
  second run needs.
- `netweevil plan report` and `netweevil plan export`, and `plan run --report
  --out --export`: a report as one HTML page with charts and difference maps, and
  tables as GeoJSON, GeoPackage, CSV, Parquet and Arrow. The API gives the same
  with `format` at `GET /v1/plans/runs/{run_id}/{analysis_id}`, and lists a run
  at `GET /v1/plans/runs/{run_id}`.
- An update of a dataset checks the stored scenarios, parts and plans and names
  the changes that do not match any more. `--migrate-scenarios` (API:
  `migrate_scenarios`) stores new versions with the new edge ids. References to a
  migrated version follow it.
- Scenario planner: a simulation in a plan gives the same report and exports
  as the other analyses: indicators of travel time, delay, vehicle kilometres,
  link speed and emissions, the spread over the seeds, and maps of agents and
  links, also on new streets. An analysis of a plan can have a `label`, which
  the report shows. Example: `examples/scenarios/groningen_simulation_plan.yml`.
- Scenario planner: all kinds of change of the street side and of the data side
  work together. A `traffic` change applies on a network with new and removed
  streets and signals; location-allocation takes a new street with changes of
  demand and candidates.
- Restoring a dataset state, `edits apply` and `dataset compact` check the
  stored planner documents like an update does. A document that names edges or
  nodes of another build of the dataset is refused with `409`; one that names
  no ids runs with a warning.
- `DELETE /v1/workspace/jobs/{job_id}` cancels the job of a plan. Jobs have
  the new state `cancelled`.
- Overlay files, `scenario-batch` requests and `experiment` studies convert
  to planner documents. The older endpoints and commands give the same
  results as before.
- Transit feed catalogue: the program knows about 2,980 public feeds from the
  Transitous feed list, the Transitland Atlas and the Mobility Database.
  `transit catalog list`, `show` and `update` search it; `transit fetch`
  downloads feeds with resume, conditional requests and a check of the
  archive, imports them with `--import`, and refreshes them with `--update`.
  The commands that take `--feed`, and `api serve --transit-feed`, accept
  `catalog:<region>/<name>` and fetch the feed on first use; `--offline`
  forbids that. Keys come from the environment or a credentials file.
- API: `GET /v1/transit-catalog`, `GET
  /v1/transit-catalog/feeds/{region}/{name}` and `POST
  /v1/transit-catalog/import`. Transit results of a catalogue feed have a
  `credit` with the licence and the attribution.
- Transit: journeys over several feeds. `feed_ids` or `feed_set` in
  `POST /v1/transit-route`, `/v1/transit-directions`,
  `/v1/transit-service-area` and the transit modes of location-allocation,
  and a repeated `--feed` in `analyze transit-route`, `transit-batch` and
  `location-allocation`, search the feeds as one network. Legs and stops name
  their feed. Transfers between feeds have a reason, can be routed on a
  street dataset (`transit links build`) and corrected (`transit links
  correct`, `PUT /v1/transit-links/corrections`). Runs that several feeds
  have count one time. Each ride has the fares of its feed, and several
  currencies are reported separately. A request with one `feed_id` gives the
  same bytes as before.
- Transit: live data from GTFS Realtime trip updates and alerts, with the
  request field `realtime` (`off`, `auto`, `required`) and the CLI flag
  `--realtime`. Results have expected and scheduled times, cancellations,
  alerts and the age of the data. `transit realtime add` sets the sources,
  `api serve --transit-realtime` reads them in the background, and
  `GET /v1/transit-realtime` shows their state. Import a feed with
  `--realtime` (`realtime_details` in the API) to use it; older imports keep
  working with the schedule.
- Transit: the feed catalogue, several feeds and live data work together.
  `catalog:<region>/<name>` and `catalog:<region>` are accepted in
  `feed_ids`, feed sets and a repeated `--feed`. A catalogue feed gets its
  GTFS Realtime sources from the catalogue, with your own keys, for
  `--realtime` and `api serve --transit-realtime`. `transit fetch --import`
  and the import job keep the details for live data when the catalogue has
  live data for the feed; `--no-realtime` (`realtime_details: false`) leaves
  them out. Results over several feeds have `credits`, with the licence and
  the attribution of each feed.
- Transit: timetable edits. An edit is a small document that changes the
  timetable on top of one or several feeds, without an import: headways by
  time of day, service days and hours, running and dwell times, stops that
  are added, removed, moved or closed, lines that are extended, cut, split,
  joined or rerouted, single trips, names and modes, and new lines along
  streets or rail. Changes select trips by route, agency, mode, area and
  time. Edits have versions and variants, and several edits stack with a
  report of their conflicts. Transit routes, directions, service areas and
  location-allocation take `edits`, and the analyses take `--edit`.
  `transit edit` and `/v1/transit-edits` store, check and report edits
  (vehicles and vehicle kilometres), show them as GeoJSON, export the result
  or only the changes as GTFS, make an edit from two feeds or from a GTFS
  scenario, and build a feed of its own. A request without an edit gives the
  same bytes as before. See the guide "Edit a timetable".
- `netweevil bench transit`: latency and a result digest of transit routes
  and service areas.
- Web console and browser app: a transit feeds panel. It searches the feed
  catalogue, shows the licence before a download, imports feeds as a job
  with progress, lists loaded feeds with their origin and credit, keeps
  named feed sets, shows the links between feeds on the map with their
  corrections, shows the status of live sources, and credits the three
  catalogues. The transit tools choose several feeds or a feed set, keep or
  merge runs that several feeds have, and set live data to `off`, `auto` or
  `required`; their results show the feeds used, planned and expected times,
  cancelled runs, alerts and credits. Requests have the new fields only when
  these choices are changed.
- Browser app: the catalogue loads as a static file on first use. The page
  downloads feeds from the publisher's server into the browser's storage and
  imports them, and reads live data from the page. Keys stay in the
  browser's storage and go only to the publisher's host. When a server
  refuses requests from other sites, the panel offers a file that you
  downloaded or `scripts/feed_proxy.py`, a proxy that you run on your own
  computer.
- Timetable editor in the web console and the browser app, for the edit
  documents of `/v1/transit-edits`. New lines are drawn on the map, copied
  from a route (also as an express copy) or read from GeoJSON; the 22
  operations change existing service, with trips chosen by mode, line,
  agency, map area, days and times. Variants show together on the map, and
  stored edits stack in a given order. The engine checks the edit while it
  is typed, and the issues show at the change that causes them. The editor
  counts vehicles and vehicle kilometres, routes a journey with and without
  the edit, stores versions (a conflict offers to reload, overwrite or save
  a copy), exports the edit and GTFS, imports edits, GTFS editor scenarios
  and the difference of two feeds, and builds a separate feed. Transit
  route, directions, reach and the transit modes of location-allocation
  have a field for the edits; it offers the edits made for the chosen feed,
  feeds or feed set. One request can carry a feed set, edits and live data
  together. Requests without an edit do not change.
- API: `POST /v1/workspace/rail-tracks` takes an optional `source`, an
  upload with the OSM file of the dataset, for the browser app, which does
  not keep the file after the import.
- Web console and browser app: a profile creator. It has a form for every
  part of a profile, next to the YAML, and either side can be edited. It
  starts from a template, an existing profile, an empty one or a YAML file,
  shows each problem the engine finds at its field, and compares a route
  with the profile it started from before anything is saved. Profiles are
  saved, duplicated, downloaded, deleted and loaded from the same panel. It
  takes the place of the YAML text box in Setup.
- `POST /v1/workspace/profile-check` checks the YAML of a profile without
  saving it. The response lists every problem with the path of its field,
  the normalised document and the attributes of the loaded dataset.
- Transit: a second timetable layout for very large feeds and long
  calendars. `transit import --timetable patterns`, or `timetable:
  patterns` in `POST /v1/workspace/transit/import` and the console, stores
  each trip one time for the whole calendar and reads the timetable in
  place from the file. Routes, service areas, stop bindings and transfer
  tables work with it; fares, alternative journeys, location-allocation and
  the GTFS editor need the default layout, which does not change. The
  transit guide has the feature table and measured numbers.
- Browser app: the import form of a timetable has the same choice under
  "Service days". The whole national feed of the Netherlands, 369 days,
  imports with a peak of 421 MB and takes 149 MB when loaded.
- Web console: a Vehicle routing tool and a Location-allocation tool in a
  new Planning group. Both run as jobs with progress, draw the result on the
  map and have a summary with one row for each route or site. Vehicle
  routing reads jobs from map clicks, CSV or GeoJSON files and cell layers,
  and imports VROOM problems. Location-allocation reads demand and
  candidates from map clicks, files and cell layers, and draws the trade-off
  curve.
- Web console: cost-model inputs for route, waypoints, OD pairs, matrix and
  trip, money and generalized-cost thresholds for service areas, and the
  impedance of accessibility. Setup has the compaction option of an import
  and shows its effect. Cells has **Import polygons**
  (`POST /v1/demand/distribute`).
- Web console: form editors for the parts of a request that were JSON text.
  Vehicle routing has tables for depots, vehicle types, jobs, shipments and
  jobs from cell layers, with rows from map clicks, pasted spreadsheet rows
  and files; **Open a problem file** fills them from a VROOM problem.
  Location-allocation has its demand, candidates, existing sites, travel
  modes, combination rule and scenarios in one form, and each goal shows only
  its own parameters. The cost model, closed and slowed roads, timed values
  per road, places to avoid, limits on cost components, trade-off routes,
  attribute filters, profile changes and the roads of a scenario batch have
  forms too. Each form has a JSON view of the same document and names a wrong
  value next to its field. The forms are the ones of the browser app
  (`web/src/editors`), copied by `scripts/sync_editors.sh`; a test in each
  app fails when the copies differ.
- QGIS plugin: a Vehicle Routing tab and a Location-Allocation tab. They
  read point layers of the project, run the request as a job and load the
  result as memory layers.
- `POST /v1/vrp` and `POST /v1/location-allocation` take `exports` in the
  envelope. The JSON response then has the other formats of the same result,
  so one job returns the result and its files.
- Vehicle routing: a vehicle type without `capacity` has no load limit, as
  the guide says. It had capacity 0 when jobs had amounts, so every job was
  unassigned. The progress of a `/v1/vrp` job now moves between the rounds
  of the search.
- Demand and environment layers from OSM, Overture and custom data:
  `netweevil demand extract`, `demand distribute`, `demand zones` and
  `demand presets`, the crate `netweevil-demand` and
  `POST /v1/demand/distribute`. `demand extract` reads an OSM PBF or
  Overture GeoParquet once and builds layers from presets (residential
  floor area of buildings, activity from non-residential buildings and
  POIs, schools, healthcare, retail, parking, charging, parks, green,
  water, landuse, pedestrian areas, low-emission zones) or from tag
  filters. `demand distribute` reads points and polygons from GeoJSON, CSV
  (coordinates or WKT), GeoPackage or GeoParquet, in WGS84 or a projected
  CRS, and distributes a value column onto H3 cells by area share or onto
  target points such as buildings. The distributed total equals the source
  total. The outputs are weighted point tables, cell tables, stored cell
  layer columns, and zones for cost models and simulation scenarios. See
  the guide "Demand data".
- Location-allocation: `POST /v1/location-allocation` and `analyze
  location-allocation` choose facility sites for weighted demand over street
  and transit modes. The problems are p-median, maximal coverage, set
  covering, p-center, fixed-cost facility location, attendance and market
  share, with capacities, required sites, competitors, coverage
  requirements, equity and scenarios. See the guide "Location-allocation".
- Location-allocation reads and writes point tables. Demand and candidates
  come from CSV (coordinates or WKT), GeoJSON or, on the CLI, GeoPackage.
  The tables `sites`, `allocation`, `demand` and `candidates` of a solution
  go to GeoJSON and CSV (`?format=geojson|csv&table=...`, `--table`,
  `--write TABLE=FILE`) and to a GeoPackage (`--out result.gpkg`).
- Transit modes of location-allocation can price each journey with fare
  rules: `fares` takes the fare options of a transit route request (GTFS
  Fares V2 or V1 of the feed, or a fare model). The money of a pair is the
  fare of its fastest journey. The reduced `fare` (`flat`, `per_boarding`)
  stays for feeds without fare data.
- GTFS import of a part of a feed. `netweevil transit import` takes
  `--clip-dataset`, `--clip-admin-area`, `--bbox`, `--polygon`, `--buffer-m`,
  `--trips touching|inside|whole`, `--outside-stops`, `--agency`,
  `--route-type` and `--route`. `POST /v1/workspace/transit/import` and the
  MCP tool `import_transit_feed` take the same options in `clip`. The filter
  reads the feed as streams and keeps stops, stations, pathways, calendars,
  shapes, transfers, frequencies, fares and translations consistent. The
  console has the box "Keep only the area of dataset" in the transit step.
- `netweevil transit clip` writes the filtered feed as a GTFS zip file. It
  replaces `scripts/clip_gtfs.py`, which is removed.
- Vehicle routing on the street network. `POST /v1/vrp` and
  `netweevil analyze vrp` assign jobs and shipments to a fleet and order the
  stops of each route. The service builds travel time, distance and money
  matrices for each street profile and cost model of the fleet.
  `objective.minimize` is `time`, `distance`, `money`, `generalized` or
  `cost`. Routes report stop times, loads, distance, duration and money;
  unassigned jobs have a reason; `output.geometry` adds the paths. Jobs can
  come from H3 cell layers (`job_layers`), and the plan can be stored as a
  cell layer. With `departure_time`, the API uses the traffic at that
  instant. `"async": true` runs the request as a job. See the guide
  "Vehicle routing".
- Vehicle routing interchange formats. Input: NetWeevil requests, VROOM
  problems, VRPLIB/TSPLIB instances and Solomon instances
  (`--input-format`). Output: JSON, VROOM solutions, GeoJSON, CSV of stops
  and CVRPLIB solutions (`--output-format`, `?format=`).
  `analyze vrp --export-problem` writes the solved problem as a VRPLIB or
  Solomon instance.
- A fleet file with depots, vehicle types and vehicles.
  `analyze vrp --fleet` and `h3 dispatch --fleet` read the same file.
- The multi-trip search of the vehicle routing solver moves reloads along
  a route, changes their depot, moves and swaps whole trips, and exchanges
  route tails of routes with reloads.
- `scripts/benchmark_vrp_pyvrp.py` compares the vehicle routing solver with
  PyVRP on standard instances at equal wall time.

- Network compaction, as an import option. `dataset import --compact
  [--tolerance-m 1.0]` (API: `compaction: {"tolerance_m": 1.0}` in the
  import request) leaves out the nodes inside a way whose removal moves the
  geometry by at most the tolerance, for OSM PBF, Overture and GeoPackage
  sources. Junctions, turn restrictions, edge lengths and durations stay, so
  the distance, time and cost of a route between kept nodes do not change.
  The topology, the CCH and every compiled profile get smaller on disk and
  in memory. `dataset compact` (API: `compaction` in the update request)
  rebuilds an OSM dataset at another tolerance or restores its nodes, and
  `dataset update` keeps the compaction of a dataset. The dataset manifest
  records it as `compaction`. Imports without the option do not change. See
  "Compact a dataset" in the datasets guide.
- Junction compaction, a second compaction mode. `dataset import
  --compact=junction [--tolerance-m 1.0]` and `dataset compact --mode
  junction` (API: `compaction: {"mode": "junction", "tolerance_m": 1.0}`)
  remove every node that only gives a way its shape. An edge runs from
  junction to junction and keeps its shape as a polyline that both
  directions share, simplified to the tolerance. Edge lengths, ascents and
  durations are the sums of the source segments, so routes between
  junctions keep their cost. Snapping, route geometry, guidance, service
  areas, tiles, `/v1/network`, transit access and the simulation read the
  polyline. On the Groningen extract the dataset has 207,169 nodes and
  473,011 directed edges (504,584 and 1,040,431 without compaction) and
  all bundles with one car profile take 68 MB (106 MB without). `bench
  verify junction` compares a junction dataset with the uncompacted import.
  See "Junction mode" in the datasets guide.
- `netweevil_ingest::build_network_from_pbf_bytes` builds the topology, the
  edge names and the CCH from an OSM PBF extract held in memory, without a
  workspace or files.
- Browser app. `scripts/build_web.sh` builds a static site (`web/dist`) that
  runs the engine in the page as a WebAssembly module: nothing is installed
  and no server computes anything. It imports OpenStreetMap extracts and
  GTFS feeds the user opens, keeps them in the browser's private storage,
  and runs routes, directions, matrices, service areas, accessibility, trips,
  H3 summaries, transit routing, vehicle routing, location-allocation and
  simulation. Imports and analyses are checked against a memory limit
  before they start, and a job that runs out of memory stops alone. Results
  for the same data and request equal the native ones. See the guide
  "Browser app" for hosting, limits and what the browser build leaves out.
- Browser app, second pass. Request documents are edited as a form or as
  JSON, in sync and checked while typing: the vehicle routing problem, the
  location-allocation request, the cost model on every analysis that takes
  one, scenarios, avoid areas, timed values, constraints, snap filters,
  profile changes, live traffic updates and GTFS scenarios. Tables take
  rows by typing, pasting, files (CSV, GeoJSON, GeoPackage, GeoParquet) and
  map clicks. New panels: live traffic and traffic sets, demand from map
  data and from own areas or points, indoor sites with indoor and
  door-to-door routes, cell layers with painting, the GTFS editor, heights
  with a height file at import, storage (sizes, delete, persistent
  storage). A GTFS import keeps only the area of the dataset by default.
  A matrix, an OD batch, an accessibility run, a service area with
  overlapping origins and an area sequence are shared among the workers
  that hold the dataset. The memory limit is tested on the device and can
  be set to any number of gigabytes. Imports show their steps and leave
  nothing behind when interrupted. VRPLIB and Solomon files are solved on
  their own distances; plans export as VROOM, CSV, GeoJSON and `.sol`, and
  OD, routes, service areas, accessibility and snapping as Parquet, Arrow
  and CSV. See the guide "Browser app" for what is still left out.
- Overture GeoParquet files compressed with Snappy or Zstandard are read
  (`netweevil-ingest` now builds the two codecs); before, only
  uncompressed files were. The WebAssembly build reads a Parquet file into
  memory first, because a WASI file handle cannot be cloned.
- Browser app: a browser that lacks WebAssembly, workers or private file
  storage gets a notice that names each missing feature, what the app uses
  it for and what to do. The storage is asked for at the start, so a
  private window of Safari or Firefox, which has the function and refuses
  the call, gets the notice and no longer a start that fails with the
  browser's own message. The browser tests pass in Chromium, Firefox and
  WebKit (29 of 30 each; the Overture test needs a file). They print the
  browser's console and page errors when a test fails, WebKit runs with a
  profile folder, and the workflow runs one job per browser under
  `xvfb-run`, caches the engine module and the browsers, and uploads the
  Playwright report of a failed job. A test covers the junction compaction
  level of the import form.
- Browser app: GeoPackage networks import with their mapping file (the
  module now contains SQLite, built with the WASI SDK); the import form
  offers compaction (1 m or 5 m); vehicle routing sends the request of
  `POST /v1/vrp`, with cost model, objective and departure time, and takes
  VROOM problems; results download as GeoPackage, Parquet and CSV, a matrix
  as Parquet or an Arrow stream, and run reports as HTML or Markdown; the
  memory limit can be set up to 128 GB, which lets more workers hold the
  dataset; a browser without WebGL shows a notice in place of the map. The
  module has operations for traffic sets, indoor sites and demand
  extraction that the app has no forms for yet.
  `.github/workflows/web.yml` builds the module and runs the browser tests.
- Arrow tables next to the JSON API. `POST /v1/arrow/matrix`,
  `/v1/arrow/routes`, `/v1/arrow/od`, `/v1/arrow/service-area`,
  `/v1/arrow/accessibility` and `/v1/arrow/snap` run the same analyses as
  the JSON endpoints and return the same values as an Arrow IPC stream, a
  Parquet file (`format=parquet`, GeoParquet with a geometry) or CSV
  (`format=csv`). The matrix endpoint has no cell limit, sends the matrix in
  blocks, and stops when the client closes the connection. Measured on a
  Groningen import on a loaded machine, a 1,000 x 1,000 matrix took 1.6 s
  instead of 8.7 s and a 2,000 x 2,000 matrix 5.9 s instead of 42 s; route
  and OD batches, whose time is the routing itself, gained 1.0 to 1.2
  times. See "Arrow tables"
  in the API pages for the method and all numbers.
- Python bindings: the `netweevil` package in `bindings/python` (PyO3,
  built with maturin, `abi3` wheel for CPython 3.9 and later).
  `netweevil.open` runs the engine in the Python process and
  `netweevil.connect` is a client of a server with the same methods. Bulk
  methods take NumPy arrays and return Arrow tables (Arrow PyCapsule
  interface) or matrices that NumPy views without a copy; every call
  releases the GIL. Matrices and tables are written as Parquet, CSV, Arrow
  IPC and OMX. See the guide "Python".
- `netweevil bench bulk` measures a matrix, a route batch, an OD batch or
  service areas through the JSON and the Arrow endpoint of a running server
  and compares the values.
- The crates `netweevil-columnar` (results as Arrow record batches) and
  `netweevil-client` (client of the JSON and Arrow endpoints), and
  `netweevil_api::embed::Service`, the API without a listener.
- A second simulation engine and analysis tools for the agent-based
  simulation. `time.engine: queue` (CLI: `simulate run --engine queue`)
  processes events on link queues and not ticks over all agents. The tick
  engine stays the default, and results of scenarios without the new fields
  do not change. With the queue engine come a warm-up period
  (`time.warmup_s`), link results per interval (`output.link_intervals`),
  CO2 and fuel (`output.emissions`), rerouting rounds on live link times,
  and iterative assignment with a relative gap (`assignment`). Both engines
  take explicit trips (`demand.trips`), OD matrices over zones
  (`demand.od_matrix`) and departure profiles (`departures.kind: profile`).
  The two engines do not give the same travel times; the guide states the
  difference.
- Simulation interchange. `simulate run --export` and `simulate export`
  write MATSim networks, plans and events, SUMO node, edge, route, trip,
  edge-data and FCD files, CSV tables of links, trajectories, trips and
  counts, link GeoJSON, and the simulated speeds as a traffic source for
  `traffic import`. `simulate run --trips` reads trips from CSV, MATSim
  plans or SUMO route and trip files, and `--od-matrix` reads an OD matrix
  CSV. `GET /v1/simulation/{id}/links` and `GET /v1/simulation/{id}/export`
  serve the same data.
- Simulation comparison and calibration. `simulate compare` and
  `GET /v1/simulation/{id}/compare/{other_id}` report the deltas of two
  runs. `simulate run --counts` and `POST /v1/simulation/{id}/counts`
  compare a run with observed link counts (GEH, RMSE). `simulate calibrate`
  scales the demand until the run matches the counts. See the guide
  "Agent-based traffic simulation".
- Approximate time-dependent routes, as an option. The request field
  `approximation: {"epsilon": 0.05}` (CLI: `--approximation-epsilon`) lets
  routes, OD pairs and matrix cells with `departure_time` use a
  goal-directed search. The generalized cost is at most `(1 + epsilon)`
  times the optimum, and `epsilon: 0` gives the optimal cost. The route
  result reports `approximation.applied`, the bound and the method. When the
  bound cannot hold for a request, the route is exact and `reason` says why.
  Results without the field do not change. See the guide "Multilayer and
  temporal routing".
- Barebones routes. `POST /v1/route/barebones` returns only the status,
  travel time, distance, generalized cost and an optional encoded polyline,
  with the same values as `POST /v1/route`. `POST /v1/route/barebones/batch`
  routes many pairs in parallel and returns flat arrays.
  `analyze route --barebones`, `bench run --barebones` and
  `bench http --backend netweevil-barebones` use them. See "Barebones
  routes" in the routing guide.
- Cost models for street routing: `cost_model` in route, directions, route
  batch, OD, matrix, betweenness and dispatch requests. A model has a start
  fee, rates per kilometre and per minute, a toll rate, a value of time and
  cost zones (polygons, H3 cells, stored cell layer columns or a surge
  balance) with objective and fare factors, surcharges and entry charges.
  `optimize` selects `fastest`, `cheapest` or `generalized`. Results report
  `money` and, with `breakdown`, its parts. The hierarchy is customized for
  each model and cached, so the results are exact. Requests without a model
  do not change. See the guide "Cost models".
    - `--cost-model FILE` on `analyze route|directions|route-batch|od|matrix|betweenness`
      and `h3 dispatch`.
    - `PreparedRoutingEngine::cost_matrix` returns cost, time, distance and
      money of all pairs as flat arrays. `netweevil bench cost-model`
      measures preparation, route and matrix times under a model.
- H3 cells as a spatial layer. The new `netweevil-h3` crate holds cell sets
  with mixed resolutions (the finest cell applies), point aggregation,
  resampling and area coverage. Cells resolve at import or setup time and do
  not change the speed of requests. See the guide "H3 cells".
    - `netweevil h3 aggregate|pois|network|cover|points|resample` builds cell
      tables from point CSVs, tagged OSM objects and datasets, and converts
      them to point sets for analyses. Outputs are CSV, GeoJSON or JSON.
    - Traffic sources take `cell_assignments` and `cell_assignments_csv`:
      a speed pattern for the motorized features in a cell, with optional
      `road_classes`. `traffic import` resolves them to feature assignments.
    - `POST /v1/traffic/live` takes `cell_updates` to close or slow the
      features in a set of cells.
    - Simulation fleets take `kind: cells` demand (weighted cells, such as
      population), and zones take `cells` as an alternative to `polygon`.
    - `GET /v1/h3/network` and `POST /v1/h3/aggregate` give the network of
      the loaded dataset and aggregated points per cell.
- Cell layers: stored tables with named columns and one value per H3 cell,
  under `.netweevil/cell_layers/`. `netweevil h3 layer import` fills a layer
  from cell tables and point tables with one aggregation per column (sum,
  mean, min, max, count, last), and later imports add columns.
  `h3 layer paint` sets, adds to, scales or clears a column on cells, a
  bounding box or a polygon. `h3 layer list|show|export|remove` manage the
  layers. The API has `GET|POST /v1/h3/layers`,
  `GET|DELETE /v1/h3/layers/{layer_id}` and
  `POST /v1/h3/layers/{layer_id}/paint`. The web console has a Cells tool
  that shows a layer, paints cells with the pointer and imports CSV files.
- Surge: `netweevil h3 surge` and `POST /v1/h3/surge` calculate the balance
  of demand and supply per cell with smoothing over adjacent cells, a price
  multiplier per cell and an optional plan that moves surplus supply to
  cells with a shortage.
- Dispatch: `netweevil h3 dispatch` and `POST /v1/dispatch` assign ride
  requests to vehicles by network travel time from one matrix request, with
  an optimal or greedy assignment, vehicle types, a pickup time limit, H3
  candidate rings, trip times, surge multipliers and fares.
- Simulation: fleets take `vehicle_types` (share, PCU, speed cap and speed
  factor per class) with results per class. A fleet with `ride_hailing`
  serves ride requests with a vehicle pool: each vehicle drives to the
  pickup and then to the dropoff, surge periods follow requests and free
  vehicles per cell, and a price elasticity drops requests under surge.
  `kind: cell_layer` takes endpoint weights from a stored layer column.

- `netweevil dataset fetch <REGION>` downloads an OSM extract from Geofabrik.
  `<REGION>` is a Geofabrik path (`europe/netherlands`), a region id or a
  region name; `--url` takes any `.osm.pbf` URL and `--list [FILTER]` prints
  the regions. The download continues a partial file with a range request,
  checks the Geofabrik `.md5` file and skips a file that is current.
  `--import` imports the file as a dataset in the same command.
- The `netweevil-indoor` crate routes on walkable surfaces (a navigation
  mesh), on node/edge networks, and on both, indoors and outdoors across
  levels. It compiles an input document of surfaces, edges, nodes, portals,
  barriers, verticals and POIs into one graph, and gives routes, costs from
  one point to many, multi-stop trips, closures, access groups and
  reachability checks. A profile `mode` (`mixed`, `edges_only`,
  `surfaces_only`) limits the element kinds that a route uses. The concepts
  page "Indoor and surface routing" describes the model.
- Indoor sites: `netweevil indoor import|list|show|remove` stores an indoor
  site (engine input, compiled graph, anchor and entrances) under
  `.netweevil/indoor_sites/` and `.netweevil/bundles/indoor/`. Sources are
  engine input JSON in local metres (`--anchor lon,lat`), in WGS84
  (`"crs": "EPSG:4326"`) or in a projected CRS (`--crs`), and OSM `.osm.pbf`
  or `.osm` files with Simple Indoor Tagging (`--bbox`). A local tangent
  plane at the anchor converts between site metres and WGS84.
- `netweevil analyze indoor-route` and `POST /v1/indoor/route` route inside a
  site between points given as `{lon, lat, level}`, `{poi}` (id, name or
  ref) or `{space}`, with an indoor profile and mode; results are in WGS84.
  `GET /v1/indoor/sites`, `GET /v1/indoor/sites/{site_id}` and
  `GET /v1/indoor/sites/{site_id}/geojson?level=` list sites and show them on
  a map. The new `netweevil-site` crate holds the site storage, runtime and
  routes. See the guide "Indoor routing" and `examples/indoor/`.
- Door-to-door routes: `POST /v1/door-to-door/route` and
  `netweevil analyze door-to-door` route between street points and indoor
  points (`{site_id, lon, lat, level}`, `{site_id, poi}`, `{site_id, space}`;
  a point with a level and no site is in the site that contains it). The
  route joins an indoor leg, a street leg and an indoor leg at the pair of
  entrances with the least total travel time: up to 8 entrances per side,
  compared with one many-to-many street query. The street leg uses a
  compiled street profile; the indoor legs use an indoor profile and mode.
- Transit journeys start and end indoors: transit route requests accept
  `site_id`, `level`, `poi` and `space` on the origin and the destination
  (with `modes.street_access: network`). Access and egress are priced over
  the site entrances, and the itinerary has new `indoor` legs
  (`TransitLegType::Indoor`) before the access leg and after the egress leg,
  with `summary.indoor_time_s`. `TransitStreetPath.indoor` carries the
  indoor part from the host estimator. The API takes `indoor.profile` next
  to `request`; `analyze transit-route` takes `--indoor-profile`.
- Web console: **Indoor route** and **Door to door** tools with a site and
  level picker that shows the site's level on the map.
- A Model Context Protocol server for AI agents. `netweevil mcp serve`
  serves it on stdio, and `api serve` serves it at `POST /mcp` (Streamable
  HTTP) with the engine state of the API. It has task-level tools for
  routes, matrices, service areas, transit, trip order, location-allocation,
  trace matching, H3 cells, simulations and imports, and it has resources
  and prompts. The server is read-only by default: `--allow-write`
  (`--mcp-allow-write` on `api serve`) offers the tools that change the
  workspace. The HTTP endpoint checks the `Origin` and `Host` headers and
  takes an optional bearer token (`--mcp-token`). The new crate is
  `netweevil-mcp`. See the guide "AI agents".
- MCP tools for the new endpoints. `solve_vrp` takes a vehicle routing
  problem inline or from a file, returns the routes, the totals and the
  unassigned jobs with the reason, and can run as a job.
  `distribute_demand` spreads census values over buildings or H3 cells.
  `route`, `optimize_trip`, `service_area` and `accessibility` take a cost
  model; the last two take money and generalized cost limits.
  `import_dataset` takes `compaction`. The tool list is shorter.
- `docs/llms.txt` and `docs/llms-full.txt`: the documentation for language
  models. `scripts/gen_llms_txt.py` generates them. The API serves them at
  `GET /llms.txt` and `GET /llms-full.txt`.
- An agent skill in `agents/skills/netweevil/` and an evaluation script for
  the MCP server in `agents/eval/`.
- CLI: the global option `--output json`. A command then prints one JSON
  document on stdout with `ok`, `command`, `messages`, `files` and, for a
  JSON result file of at most 1 MB, `result`. On failure the document has
  `error` and `causes`. Exit codes are 0 (success), 1 (failure) and 2 (wrong
  arguments).

- Cost models on more requests. `POST /v1/trip`, `POST /v1/waypoints` and
  `analyze trip` accept `cost_model`: the stop order minimizes the objective
  of the model, each leg reports `money`, and the result has
  `money_start_fee` and `total_money`. `POST /v1/match` reports the money of
  each matching in `components`. Service-area thresholds accept the metrics
  `money` and `generalized_cost`, and accessibility requests accept
  `impedance: money | generalized_cost` (CLI: `--impedance`). `analyze
  service-area` and `analyze accessibility` take `--cost-model`. Requests
  where a model has no defined effect are rejected with a message that
  names the alternative: a model with time or distance thresholds, a model
  with accessibility by travel time, and a model in a service area
  sequence. See the cost models guide (`docs/guides/cost-models.md`).

- `netweevil bench verify` compares two engine paths on an imported
  dataset and fails when a result differs: `sparse-matrix` (sparse cutoff
  matrix against the dense matrix), `timed` (default engine for routes with
  `departure_time` against the exhaustive label search) and `static` (one
  query for all snap orientations against one search for each pair). See
  "Verify engine paths in the process" in the benchmarking guide.

### Fixed

- Browser app: a large GTFS feed cut to the area of the street network is
  imported. The form allowed it, but the import was then judged as if the
  whole feed was kept and was refused. The memory estimate now follows the
  service days and the clipping. An import that runs out of memory next to a
  loaded dataset starts again with the dataset set aside, and the messages
  name what makes a timetable import smaller.
- Parallel requests no longer stop for good when they need an engine part
  that is built on first use. A service-area request with several origins
  could hang: one worker built the weights of the profile, and while it
  waited for a part of that work it started another origin that waited for
  the same weights. The same held for batches that need an engine for
  avoided edges, a vehicle, a cost model, live traffic, time-dependent
  bounds or a fallback. These builds now run on threads of their own.

- Web console: Setup, Load did not tick the profiles that `api serve` was
  started with under **Also load these profiles** when their paths were
  written in another way than the console lists them (a relative path on
  the command line). A run that was not sent, or whose every request failed,
  showed empty Summary, Table and JSON tabs; it now shows the error and the
  diagnostics of the API.
- A route no longer passes a destination on a two-way edge and comes back
  from the next node. Snapping projected a point onto each direction of the
  edge in the frame of that direction's tail node, so the two snapped
  positions were millimetres apart and routing compared only one direction.
  The projection now uses the frame of the point, which gives both
  directions one position, and the route takes the cheaper direction at
  both ends. On Groningen 222 of 1,946 random car routes got cheaper and
  none got costlier. `netweevil bench verify snap-frame` repeats the
  comparison. Snapped positions move by millimetres.
- The same pass-and-return route also happened when the list of snap
  candidates of a point, the nearest 8, ended between the two directions of
  one edge. This needs seven nearer candidates, for example the nodes of a
  part of the network the route cannot use. The list now keeps the other
  direction of its last edge.
- `POST /v1/demand/distribute` returned the target weight in place of the
  distributed weight when the targets had a property `weight`. The same
  was true for `.json` point files of `demand distribute`.
- The MCP tool `call_api` stored a cell layer on a read-only server when
  the body had `store_layer`.
- Location-allocation: a capacitated `minimize_cost` problem with an
  `impedance_cost` other than 1 compared the capacities with scaled weights
  and reported scaled loads. The capacities now apply to the demand weight.
- Sparse cutoff matrices lost rare pairs. A column point whose nearest
  attachment passed the reach test was indexed with that attachment only.
  A row point on a network part that the nearest attachment cannot reach
  then missed the routes through the farther attachments of the column
  point. On the Groningen extract (car, 900 s, 20,000 by 500 points) the
  sparse and the dense matrix now have the same pairs and values.
- Time-dependent routes between two points on one edge had a cost that was
  too low.
- Pareto and constrained searches route between the snap candidates of the
  plain route.
- Snapping missed the nearest usable position in some places. The snapper
  kept the 32 nearest nodes within the search radius and tested afterwards
  whether a route can leave or reach them. Where more than 32 nodes that
  the profile cannot use were nearer than the end of a usable edge, the
  point snapped to a place further away, or not at all. Every node within
  the radius is now tested. On the Groningen extract (car profile, 2,000
  random points) 86 points get other candidates, 19 of them another first
  candidate, and 8 points snap that did not before. Each new candidate
  list is at least as near as the old one, entry by entry. On a dataset
  compacted at 1 m the snap distance now differs from the uncompacted one
  by at most the tolerance for every point; before, 9 of 1,268 points
  differed by more, by 174 m at most.
- Simulation: a vehicle larger than the storage of an edge can enter the
  edge when no vehicle is on it. Before, a fleet with a PCU above 1 (trucks
  and buses by default) stopped for the rest of the run at the first edge
  shorter than 7.5 m per PCU, and each vehicle stopped at an edge whose
  capacity factor left less than one vehicle of storage.

- Traffic routes with a `cost_model` report `money` again, and the
  time-dependent traffic search minimizes the objective of the model.
  Before, both traffic searches dropped the money of the route, and the
  time-dependent search used the objective of the profile.

### Changed

- Licence: NetWeevil is now available under the Common Public Attribution
  License 1.0 (CPAL-1.0) in place of the MIT license or the Apache License
  2.0. A product or service with a graphical user interface that is built on
  NetWeevil must show the attribution: "Powered by NetWeevil", "Copyright (c)
  2026 Elmeri Niemi", the logo and the address of the repository. Changes to
  the files of NetWeevil stay under the same licence, also when people use
  them over a network. The QGIS plugin stays under the MIT license. Earlier
  versions stay available under their licences. See `LICENSE`, `NOTICE` and
  the page "Licence and attribution".
- Web console and browser app: the attribution of the map shows the
  attribution of NetWeevil.
- The analyses that take point lists accept request bodies up to 256 MB
  (matrix, OD, service area, accessibility, batches, map matching, vehicle
  routing, location-allocation and scenario batches). The limit was 2 MB,
  which a service area of about 30,000 origins reached.
- QGIS plugin: **Timeout seconds** is now the longest time without a sign of
  life from the API. An analysis that reports progress can run longer. An API
  that reports no progress has this long to answer.
- QGIS plugin: layer lists for points show every layer with a geometry, not
  only point layers. Ids added to the origin list and the stop list are made
  unique.
- QGIS plugin: the log shows at most 500 messages of one result.
- Browser app: the progress bar shows from the start of a run, with the
  elapsed time and the stage and amount that the engine reports.
- `dataset import` from OSM needs about a third of the memory and less time.
  The Netherlands extract peaks at 3.6 GB instead of 11.1 GB and takes 237 s
  instead of 334 s. The bundles are the same. Topology, names and elevation
  are written before the CCH build starts and are removed again when it
  fails. Imports in the browser app peak at about 40 percent of the memory
  they needed, and the import form's estimate follows.
- `profile compile` needs 10 to 15 percent less memory. The metric bundle is
  the same.
- Transit: a GTFS import streams the tables and takes less memory and time.
  A feed of the Netherlands (7 service days) went from 2,865 to 745 MB at
  its peak and from 23 to 11 s. A loaded timetable takes less memory, and
  loading it no longer reads the bundle into memory first. In the browser
  app the same feed imports whole, with a peak of 755 MB; it ran out of
  memory before. Bundles and results are unchanged; feeds do not have to be
  imported again.
- Transit: a journey over several feeds, or with live data or an edited
  timetable, costs about as much as one over a single feed. Median of a
  journey over Groningen in three feeds: 0.46 ms (one feed: 0.32 ms); over
  the Netherlands and two more feeds: 1.74 ms (one feed: 1.42 ms); over the
  Netherlands with 24,122 late runs: 1.66 ms (rebuilt timetable: 1.44 ms).
  The first journey over several feeds builds a list of walks, which took
  97 ms and 31 MB in the second case. Searches on one feed take 3 to 25
  percent less time. Results do not change. See "Scale" in the transit feeds
  concept page.
- Transit: the live data poller waits as long as a server asks for with
  `Retry-After`, up to one day.
- API: activating a dataset again keeps the transit feeds whose files did
  not change, instead of reading them again.
- A dataset and its compiled profiles load without decoding. Topology
  bundles store the street network, and compiled profiles store the edge
  metrics and the search arrays (adjacency, turns, costs, snapping tree),
  in the layout of the engine. The engine reads them in place from the
  mapped files. With a car profile the engine load takes 7 ms instead of
  1.34 s on the Groningen extract, and 0.03 s instead of 53 s on the
  Netherlands extract (27.6 million directed edges). A process holds only
  the pages its requests read. Results do not change. `profile compile`
  builds the search arrays on all cores. Topology bundles take 79 MB
  instead of 6 MB on Groningen and metric bundles 106 MB instead of
  31 MB. The bundle format is `NWSECB09`. **Bundles of earlier builds do
  not load: import datasets and compile profiles again.** See "Bundle
  format" in the state layout concept page.

- Topology and acceleration bundles are smaller. The acceleration bundle
  stores the row offsets of the CCH as 32-bit values while the arc count
  allows (new type `CsrOffsets` in `netweevil-core`), and the topology
  bundle leaves out the adjacency lists that follow from the end nodes of
  the edges. A loaded dataset holds no ascent and descent arrays when it
  has no heights, and no edge component array when it equals the node
  components. On the Groningen extract all bundles of an uncompacted
  dataset with one profile take 106 MB, was 139 MB; compacted at 1 m they
  take 87 MB, was 111 MB. The resident memory of `api serve` after load is
  260 MB, was 272 MB. The entry above replaces the topology part of this
  layout. `netweevil_persist::bundle_section_sizes` and the example
  `bundle_sizes` report the size of each section. See "Bundle format" in
  the state layout concept page.

- Sparse cost matrices with a travel-time limit find the candidate pairs
  with a reach pass on the hierarchy instead of a full totals pass. On the
  Groningen dataset, 100,000 demand points and 2,000 candidates by car with
  a 900 s cutoff, the pass took 2.9 s instead of 12.7 s and the layer 18.8 s
  instead of 29.3 s (medians of 3 runs on a loaded machine). The pairs of
  a matrix do not change.
- Routes with `departure_time` use the goal-directed label search by
  default when the roads that the search evaluates do not change while the
  route is under way. Otherwise the exhaustive label search runs, as
  before. The costs are those of the exhaustive search. A request that the
  exhaustive search stopped at `max_labels_per_state` can now return a
  route. `approximation.epsilon: 0` acts the same way and reports
  `applied: false` with the reason when the exhaustive search ran. With a
  larger `epsilon`, a route on roads that change under way has no
  `max_cost_ratio`. See "Which search a route uses" in the guide
  "Multilayer and temporal routing".
- Static routes answer all pairs of snap orientations with one hierarchy
  query. Before, each pair had its own search. The results do not change.
- Route summaries of profiles with cost components total each component
  without a string copy per edge and component. The results do not change.
- Simulation: point and zone demand no longer copy the weights for each
  sampled endpoint.
- Web console: quieter layout. Panels use spacing and rules instead of
  boxes; status labels appear only for errors, warnings and running jobs.
  The header shows the dataset name, which opens the dataset details and the
  API address. The request timings line appears after the first request.
  Summary labels are plain words instead of field names, and the endpoint
  moved into the **Request** section. **Live** is now **Run on change**,
  **+ Add** is **Add route**, and the Setup steps are **Folders** and
  **Load**. Table headers and clickable rows work with the keyboard. The
  layout works at phone widths.
- Web console: design pass. One set of design tokens for colour, type,
  spacing, radius, elevation and motion. A dark theme next to the light one:
  the header button selects **System**, **Light** or **Dark**. The basemap
  selector has **Auto**, which follows the theme, and the dark basemap is
  now OpenFreeMap Dark (the CARTO tiles showed a key notice). Result colours
  follow the basemap: ordered ramps and a fixed set of six categorical
  colours for each tone. The run button stays visible when the form scrolls.
  The export buttons are one **Download** menu, and the JSON or GeoJSON
  selector moved into the **Request** section. Tables show all rows (the
  limit of 300 is gone) and draw only the rows in view. The panel width can
  be changed by a drag of its edge. Menus, the style panel, the dataset
  details and Setup close on Escape, and Setup keeps the focus inside the
  dialog. Setup, the request timings, the simulation panel and the GTFS
  editor load on first use.
- Run reports (`netweevil report render --out *.html`) use system fonts,
  plain sections and a dark scheme, and keep monospace for identifiers and
  paths.
- QGIS plugin: plainer labels and tooltips; the connection dot shows only
  while not connected.
- API: single routes, directions, waypoint routes and trips run on the
  thread of the request without a `block_in_place` call per request. On a
  Groningen import the median `/v1/route` latency fell from 0.67 ms to
  0.56 ms (in-process 0.29 ms; an empty `/healthz` round trip takes
  0.18 ms).
- API: `/v1/matrix` and `/v1/od` write the JSON body on all cores and free
  the per-cell results in parallel. A 1,000 x 1,000 matrix (541 MB of JSON)
  fell from 5.3 s to 3.8 s. The response bytes do not change.
- API: GeoJSON line coordinates of routes, OD pairs and matrix cells are
  written as text and not as a value tree. A 40 x 40 matrix with
  geometry (44 MB of GeoJSON) fell from 1.5 s to 0.9 s, and the median
  route GeoJSON response from 1.3 ms to 1.0 ms. The response bytes do not
  change.
- Transit: the cost-aware search settles most label comparisons from the
  arrival time, the boardings and the cost of a label, and computes the
  length of each connection once per feed for `per_km` fares. On the
  Groningen feed the p99 of 1,000 `pareto` requests fell from 63 ms to
  39 ms. The journeys do not change.

- CLI: log lines go to stderr in every mode. Before, they went to stdout.
## 0.4.0-alpha - 2026-10-28

### Breaking changes

- The `netweevil-manifest` crate is now the `manifest` module of
  `netweevil-persist`. Use `netweevil_persist::manifest` in place of
  `netweevil_manifest`.
- `GET /readyz` is a readiness probe. It returns `{"status": "ready"}` with the
  dataset id and the default profile id when a dataset is loaded. In setup mode
  it returns `{"status": "setup"}` with HTTP 503. Before, it returned the
  `/v1/service` body. Use `GET /v1/service` for service information.
- Travel modes no longer accept the serde aliases `transit` (use `bus`),
  `truck` (use `hgv`), and `motor_scooter` and `scooter` (use `moped`).
- Traffic updates and traffic CSV files no longer accept `way_id`. Use
  `feature_id`.
- Transit access and egress legs no longer use the coordinate-only street-time
  estimate as a fallback. In network street-access mode, a stop that the
  street network cannot reach is unreachable from the point.
- The Hong Kong scripts take the source folder from `--source-dir` or
  `NETWEEVIL_HK_SOURCE_DIR`. The `--analysis-repo` option and the search in
  sibling folders are removed.
- NetWeevil no longer computes SHA-256 hashes of profiles or
  sources. A run is reproducible from its dataset and profile document; the
  profile id and dataset id identify them in outputs. Existing `.netweevil/`
  state must be re-imported: dataset, transit feed and traffic imports,
  compiled profiles and transfer tables all use new schemas.
  - API: `profile_hash` is gone from `service` in route, OD, matrix,
    service-area, trip, waypoint, locate and trace-matching responses, from
    GeoJSON feature properties, and from `/v1/service` and `/v1/profiles`
    profile entries. `dataset.source_sha256` is gone from `/v1/service`, the
    reload summary and the dataset update response.
  - Manifests: `DatasetManifest.source_sha256`,
    `last_update.previous_source_sha256`,
    `methods_summary.locked_profile_hash`, the transit feed's
    `source_sha256` and `stop_binding_sha256`, the traffic manifest's
    `source_sha256`, and the DEM and admin-boundary `sha256` provenance in
    topology bundles are removed. Run reports list the profile id instead of
    a locked profile hash.
  - Compiled profile manifests store the profile document they were compiled
    from (`profile`) and are reused only for an identical document. Compile
    ids are `<dataset>-<profile_id>`; recompiling a changed profile replaces
    its bundle.
  - Dataset imports no longer read the source an extra time to hash it.
    Every import and update writes bundles with fresh ids. `dataset update`
    no longer rejects an unchanged replacement extract, and it checks that
    the recorded boundaries file and DEM still exist instead of comparing
    their contents.
  - Transit transfer tables record the profile document they were routed
    with (`profile` in the feed's `transfer_tables`); the API rejects a
    table whose profile document differs from the loaded one. Transit
    bundles are written to `transit-<feed_id>.bin` and transfer tables to
    `transfers-<feed>-<dataset>-<profile_id>.bin`.
  - Benchmark reports (schema 3) carry the selected corpus rows
    (`settings.selected_corpus`) in place of `corpus_sha256`; comparison
    requires identical rows.
  - `netweevil profile validate` and `netweevil dataset import` no longer
    print hashes.
### Added

- The API serves its OpenAPI 3.1 document at `GET /openapi.yaml` and a Swagger
  UI page at `GET /docs`. The document is also in `docs/api/openapi.yaml`. A
  test makes sure that the document and the router agree.
- Each CLI command and common option has help text (`netweevil <command>
  --help`).
- The `docs/` folder is a MkDocs (Material) site, published at
  <https://elqniemi.github.io/netweevil/>. The README is a short landing page
  and the reference content is in the guides.

### Other changes

- `netweevil analyze directions` returns turn-by-turn directions from the
  CLI. It reads a route request or a `/v1/directions` body, takes
  `--language`, `--units`, `--driving-side` and `--facility-attribute`, and
  writes the API `result` JSON with a `directions` run manifest.
- Route failure modes pick the cheapest orientation of the snapped
  attachment on cost plus illegal-movement penalties. Before, the first
  routable orientation won, so a penalized forbidden U-turn could replace a
  cheaper legal route.
- `fallback.max_illegal_distance_m` and `max_illegal_turns` no longer fail a
  request whose cheapest penalized route breaks them. The cheapest
  orientation and route within the limits is returned, and the request fails
  only when none exists. Alternatives over a limit are dropped.
- Profiles: `preferences.max_grade` excludes edges whose steepest DEM grade
  in the travel direction is above a limit, either one rise/run value or
  separate `uphill`/`downhill` limits.
- `returns.admin_areas` and `returns.elevation` also annotate waypoint legs
  (`/v1/waypoints`) and alternative routes, each from its own path.
- Directions: two same-side turns joined by a short connector (a cycle path
  hairpin) are one sharp turn, not a U-turn. Walking and cycling jogs that
  barely change the heading get no step.
- Inbound service areas (`"direction": "inbound"`): positions that reach the
  origins within the thresholds, from a backward search with turn costs and
  restrictions (backward PHAST for large areas).
- Isochrone polygons: `denoise`, `min_part_area_m2` and `min_hole_area_m2`
  drop small parts and holes; `simplification_tolerance_m` is now
  Douglas-Peucker generalization.
- `POST /v1/locate` takes `count` and returns the nearest road segments with
  edge attributes; points without a match return empty lists.
- `POST /v1/expansion` returns the settled edges of a route or service-area
  search as GeoJSON.
- `GET /v1/tiles/{z}/{x}/{y}.mvt` serves the profile's routable network as
  vector tiles; the console map can overlay them.
- `netweevil dataset update` applies OSM change files (`.osc`, `.osc.gz`) or
  a newer extract to an imported OSM dataset without nested-dissection
  ordering: the topology equals a full import of the changed extract and the
  CCH is contracted with the previous elimination order. Updates report fill
  growth against the last full ordering and reorder from scratch past
  `--max-fill-growth` or with `--reorder always`. OSM PBF imports keep a
  source snapshot under `.netweevil/bundles/source` for this and read the
  extract in one pass; datasets imported earlier need a re-import to update.
  The API applies updates with `POST /v1/workspace/datasets/{id}/update`
  and reloads changed datasets with `POST /v1/workspace/reload`, swapping
  the runtime once the new build is loaded. Cached compiled profiles are
  only reused for the topology they were compiled against, and bundle and
  manifest files are replaced atomically.
- Directions: `POST /v1/directions` takes `directions_options` (`language`,
  `units`, `driving_side`, `facility_attribute`) and returns maneuvers in
  English, Dutch, German, French, Finnish or Traditional Chinese (Hong Kong)
  with forks, ramps, exits, merges, U-turns, ferries, stairs, escalators and
  lifts, arrival side, lane guidance from `turn:lanes`, signposts from
  `destination*`, `junction:ref` and `exit_to`, and verbal pre-alert, alert and
  post-transition text. Time-dependent routes are supported. The edge-name
  bundle now uses the sectioned format and carries these tags, so datasets
  must be re-imported.
- `netweevil bootstrap` and argument-less `api serve` start in setup mode and
  serve the web console, which is embedded in the executable when
  `frontend/dist` exists at build time. `bootstrap` opens the browser
  (`--no-open` to skip). `scripts/start.sh`, `scripts/start.cmd` and
  `scripts/package_release.sh` give one-step starts; `docker compose up`
  starts in setup mode. The console's Setup flow uploads or references
  OSM/Overture extracts and GTFS zips, imports them as background jobs,
  creates profiles from built-in car/bicycle/pedestrian templates, and loads a
  dataset/profile/feed selection without restarting; the selection is saved to
  `.netweevil/workspace.json`. Every folder under `.netweevil/` is listed with
  its purpose in the console and the bootstrap banner.
- GTFS editor: scenario documents (`.netweevil/gtfs_scenarios/`) describe new
  lines drawn on the map (or copied from existing route patterns as express
  variants) with headway-based timetables. A scenario builds into a separate
  feed on top of an imported feed or from scratch, loads on the fly, can be
  reverted, and exports as a GTFS zip. Base feeds are never modified.
- Network explorer (`POST /v1/network/edges`): edges in the map view with
  source attributes and per-profile speed, time, cost and access, with a
  second profile for side-by-side deltas.
- Transit feeds can be added to and removed from a running API.
- Road snapping uses a prepared edge index, including the interiors of long
  edges. Snap caches preserve point IDs and full coordinate precision.
- CCH and restriction-aware Dijkstra stopping account for partial-edge
  destination costs. Matrix searches validate restrictions and reuse an exact
  frontier across destinations from the same origin.
- `POST /v1/locate` exposes profile-aware, directional snap candidates.
- Transit distinguishes each dated/frequency vehicle run, enforces scheduled
  pickup/drop-off rules, and preserves repeated-stop connection sequences.
  Geometric transfers cover the complete requested radius and honor transfer
  slack in both directions. Transit bundles require re-importing.
- Transit departure indexes use connection references and continuation links.
- Benchmarking supports Valhalla alongside NetWeevil and OSRM. Reports
  record the selected corpus rows and require the current schema.
- OD and point-set files use canonical longitude/latitude columns and object
  documents. Report exports and the QGIS plugin use the same names.
- Unused helpers, compatibility readers, settings migrations and manifest
  reexports have been removed.
