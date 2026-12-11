# Scenarios and plans

This page is the design of the scenario planner. It defines the documents,
the kinds of change, how each engine evaluates a scenario, and what a plan
returns. For the steps, see
[Scenario planner](../guides/scenario-planner.md).

The status column of each table says what works now:

- **Works**: evaluated by the engines that the table names.
- **Stored**: the document is accepted, stored, versioned, exported and
  checked. An analysis that the change affects returns the error
  `not_supported_yet`.

## Terms

| Term | Meaning |
| --- | --- |
| Base | The imported dataset, its profiles and feeds. A scenario never changes it. |
| Change | One instruction: close these edges, lower this speed limit. |
| Part | A named list of changes that belong together, such as one road work. A part has parameters and variants. |
| Scenario | A list of parts and own changes, on the base or on another scenario. |
| Plan | A baseline, scenarios, sweeps and phases to compare, and optionally the analyses to run. |

The model follows what transport planners know. Visum applies modifications
to a base version in a stated order. Conveyal Analysis switches
modifications on per scenario. Aimsun keeps geometry configurations and
attribute overrides apart from the base network. MATSim and SUMO change a
network at given times. NetWeevil adds three things: the same
documents for every analysis, sharing of prepared state between scenarios,
and differences by identity.

## Documents

Each document is plain JSON (YAML in files for the CLI). Each has a `schema`
member. Unknown members are errors, so that a typing mistake does not
change a study in silence.

### Common members

| Member | Meaning |
| --- | --- |
| `schema` | `netweevil.part/1`, `netweevil.scenario/1` or `netweevil.plan/1` |
| `id` | Letters, digits, `-`, `_` and `.`; at most 80 characters |
| `label`, `description` | Free text |
| `version` | Set by the store: 1, 2, 3, … |
| `author`, `created_at`, `comment` | Who saved this version, when, and why |
| `base` | The dataset the document was made on: `dataset_id`, `topology`, and `anchors` (see [Base updates](#base-updates)) |

### Part

```json
{
  "schema": "netweevil.part/1",
  "id": "slow-centre",
  "label": "Lower speed limit in the centre",
  "parameters": {"limit": {"default": 30, "unit": "km/h"}},
  "changes": [
    {"id": "limit", "kind": "set_edges",
     "where": {"area": {"type": "Polygon", "coordinates": []},
               "max_speed_kph": {"above": 30}},
     "set": {"max_speed_kph": "${limit}"}}
  ],
  "variants": {"strict": {"parameters": {"limit": 20}}}
}
```

A string that is exactly `"${name}"` takes the value of the parameter with
its type. Inside a longer string the value is inserted as text. A variant
gives parameter values, and can replace the change list with `changes`.

### Scenario

```json
{
  "schema": "netweevil.scenario/1",
  "id": "bridge-works",
  "based_on": "year-2030",
  "parts": ["bridge-closed", {"part": "slow-centre@2", "variant": "strict",
                              "parameters": {"limit": 25}}],
  "changes": [],
  "at": "2026-05-04T08:00:00"
}
```

- `based_on` names one scenario. Chains are allowed; a cycle is an error.
- A part entry is a reference or an object with `part`, `variant`,
  `parameters` and `enabled`.
- A reference is `id` (the latest version) or `id@version`.
- `at` fixes the moment for which time limits are evaluated.
- `parameters` of a scenario are passed to all its parts and own changes. The
  value that is given furthest outside wins: the request or the plan, then the
  scenario, then the part entry, the variant, and the default.
- A given parameter that no change uses is an error.
- `holidays` lists dates for the day name `holidays`.

### Plan

```json
{
  "schema": "netweevil.plan/1",
  "id": "bridge-study",
  "baseline": null,
  "scenarios": ["bridge-works", {"scenario": "bridge-works",
                "id": "with-30", "parameters": {"limit": 30}}],
  "sweeps": [{"id": "limit", "scenario": "slow-centre-only",
              "parameters": {"limit": [20, 30, 40]}}],
  "phases": [{"id": "phase-1", "label": "Deck removed",
              "date": "2026-05-04", "scenario": "bridge-works"}],
  "analyses": [{"id": "commute", "analysis": "matrix", "request": {}}],
  "conflicts": "last_wins"
}
```

- `baseline` is the base when absent, or any scenario.
- A sweep makes one scenario for each combination of its parameter values.
- A phase is a scenario at a date. The date is its `at`, unless the phase
  gives `at`.
- `analyses` holds request bodies. `netweevil plan run` runs them all.
- A plan expands to at most 200 scenarios.

### Versions and storage

Documents are files:

```text
.netweevil/planner/parts/<id>/<version>.json
.netweevil/planner/scenarios/<id>/<version>.json
.netweevil/planner/plans/<id>/<version>.json
```

A saved version never changes. A save writes the next version. A save can
give `expected_version`; when another person saved in between, the store
returns a conflict. A delete removes all versions. It refuses when another
document refers to the document, unless it is forced.

The model works through a small store interface. The browser app can keep the
documents in memory. An analysis request can also hold the whole document
inline, with no store.

### Export and import

An export is one file with schema `netweevil.planner-bundle/1`. It holds the
document and everything it refers to, at the versions it uses, and the base
with its anchors. An import writes the documents. A document that exists with
the same content is kept. A document that exists with other content gets a new
version, and the references inside the imported documents follow it.

## Changes

Every change has these members:

| Member | Meaning |
| --- | --- |
| `id` | Name of the change in its part; a number when absent |
| `kind` | The kind of change, from the tables below |
| `note` | Free text |
| `when` | Time limits, see [Time](#time) |
| `where` | The street edges, see [Selectors](#selectors) |

### Street kinds

| Kind | Members | Status |
| --- | --- | --- |
| `close` | `where`, `modes` (default: all), `except_modes` | Works |
| `set_edges` | `where`, `set`: `max_speed_kph`, `highway`, `surface`, `smoothness`, `lanes`, `toll`, `access` by mode (`yes`, `no`, `destination`), `direction` (`forward`, `backward`, `both`) with `direction_modes` (default: vehicles) | Works |
| `adjust` | `where`, `modes`, `speed_factor`, `cost_factor`, `add_time_s`, `add_cost` | Works |
| `turns` | `action` (`ban`, `allow`), `from`, `to`, `via` (`lon`, `lat`, `radius_m`), `modes`, `relations` | Works |
| `schedule` | `where`, `rules`, `replace`, `open`: raw temporal rules on edges | Works |
| `profile` | `profile_id` (default: all), `overrides` | Works |

`direction: both` needs an edge in the other direction in the dataset. When
the import made none, the change is an error. A `network_edit` change will add
such an edge.

The result of a `speed_factor` can differ in its last digits from a dataset
that has the new speed as an attribute.

### Traffic, demand, places and indoor kinds

| Kind | Members | Counts for | Status |
| --- | --- | --- | --- |
| `traffic` | `where`, `modes` (default: motor vehicles), one of `speed_kph`, `factor`, `closed`; `updates` (live states by feature); `live` (`keep`, `ignore`); `set` (id of a traffic set) | Street analyses, and every analysis that uses street times | Works |
| `demand` | `layer`, `column`, `where`, `to`, `factor`, `weight`, `add`, `remove`, `move`, `mode_share` | The points, trips and cells of the request | Works |
| `places` | `layer`, `column`, `add`, `remove`, `set` | The destinations, candidates, vehicles and depots of the request | Works |
| `indoor` | `site_id`, `operations`: `elements` or `spaces`, `wait_s`, `reason` | Indoor and door-to-door routes, and transfers through a site | Works |

#### Traffic

`speed_kph` and `factor` take a number, or a list of
`{"days": [...], "hours": [...], "value": 25}` for a time of the week.

- A number without `when` counts for every request. It changes the profile
  time of the edges.
- A value with a time, or a change with `when`, needs a departure time or `at`.
- The changes apply in order. A speed replaces the measured speed and all
  factors before it. A factor multiplies what is there.
- `speed_kph` and `closed` need `where`. A `factor` without `where` counts for
  the whole network.
- A request with departure buckets takes the values that hold at the departure.
  The exact time-dependent search takes the value at the entry of each edge.
- `set` takes an imported traffic set in place of the loaded one, for the whole
  request.
- `updates` add to the live states of the server, or replace them with
  `"live": "ignore"`.

Scenarios do not build a bucket engine of their own. The time bucket of the
loaded network is patched at the changed edges, as the plain engine is.

#### Demand and places

These changes do not touch the network. The planner changes the data of the
request before the handler runs. Each analysis names its lists:

| Analysis | `demand` | `places` |
| --- | --- | --- |
| Matrix, accessibility, betweenness | `origins` | `destinations`, or the id of an accessibility category |
| OD | `pairs` | |
| Service area | `population` | `origins` |
| Location-allocation | `demand` | `candidates`, and the existing sites |
| Vehicle routing | `jobs`, `shipments` | `depots`, `vehicles` |
| Dispatch | `requests` | `vehicles` |
| H3 surge | `demand` | `supply` |

- `layer` names one of these lists, a category, or a stored H3 layer that the
  request reads. The list must be of the kind of the change: a `demand` change
  never adds an origin to a service area. Without `layer`, a change counts for every list of its kind
  that has the items.
- An `add` goes to the first list that fits. Where this is not clear, it is an
  error that asks for `layer`.
- `where` chooses items by `ids`, `area`, `near` or `cells`.
- `factor` scales the weight, the population groups and the fields of an item.
  `move` takes a share of the weight of some items and gives it to others, in
  proportion to what they have.
- `mode_share` counts for the demand points of location-allocation only. Other
  analyses give a warning.
- A stored H3 layer changes in memory, for the scenario only.
- A change that finds no data in the request is listed in `not_applicable`.
- Two changes of one item are not a conflict. They apply in order.

#### Indoor

An operation closes elements (doors, lifts, stairs, edges) or whole spaces. With
`wait_s` the elements stay open and take longer. The operations go into the
search as closures of the query. The indoor graph is not built again, so the
cost follows the size of the change. With closures, the costs from the
entrances of a site use one search for each entrance.

### Kinds for later work

| Kind | Members | Affects | Status |
| --- | --- | --- | --- |
| `network_edit` | `operations`: `add_node`, `add_edge`, `split_edge`, `move_node`, `reshape_edge`, `delete_edge`, `add_reverse` | street, transit, simulation | Stored |
| `signals` | `where` (nodes), `plan`: `cycle_s`, `phases`, `offset_s`; or `remove`, `add` with `control` (`signals`, `priority`, `roundabout`, `stop`) | street, simulation | Stored |
| `transit` | `feed_id`, `operations` (stops, lines, trips, frequencies) or `document` (a GTFS editor document id) | transit, door to door | Stored |
| `feeds` | `add`, `remove`, `replace`: the set of feeds in use | transit, door to door | Stored |
| `simulation` | `overrides`: members of a simulation scenario | simulation | Stored |

A change that does not affect the engine of a request is left out and listed
in the response under `not_applicable`. Thus one scenario can hold streets,
timetable and demand, and each analysis takes its share.

### Selectors

A selector chooses directed street edges. Its members are combined with
*and*; values in a list are combined with *or*.

| Member | Chooses |
| --- | --- |
| `edges` | Edge ids of the base. They are only stable for one build of the dataset |
| `features` | Source feature ids (OSM way ids) |
| `area` | A GeoJSON Polygon or MultiPolygon. An edge is in the area when a part of it is |
| `within` | As `area`, but the whole edge must be inside |
| `near` | `lon`, `lat`, `radius_m` (default 25) |
| `highway` | `highway` classes, such as `residential` |
| `road_class` | Road classes, such as `primary` |
| `surface` | Surface classes |
| `names` | Street names, without regard to case |
| `modes` | Edges that one of the modes can use |
| `max_speed_kph` | `above`, `below` on the posted limit |
| `attributes` | Source attributes and their values |
| `direction` | `forward`, `backward` relative to the source geometry |
| `except` | A selector of edges to leave out |

A selector needs `edges`, `features`, `area`, `within`, `near`, `names`,
`attributes`, or `all: true`. The other members only filter. A selector that matches no edge is a warning in the report of
the scenario. It is an error when `required` is true.

### Order and conflicts

The changes of a scenario apply in one order:

1. the changes of `based_on`, in their order;
2. the parts, in list order, each in change order;
3. the own changes of the scenario.

The last value of a property wins. Factors of `adjust` changes multiply.
A closed edge stays closed, also when a later change sets its speed. A later
`set_edges` with `access` opens it.

A conflict is two changes that set the same property of the same edge for
the same modes to different values. The report lists for each pair of changes
the property, the number of edges, and the change that wins. With
`"conflicts": "error"` a conflict stops the analysis.

Two changes with time limits conflict when they set the same property at times
that overlap:

| Property | Result |
| --- | --- |
| Access | A closure wins. The report lists the conflict |
| Traffic speed | The later change wins. The report lists the conflict |
| Speed limit, direction | The error `conflicting_changes`, because the engine cannot order the rules |

A change with a time limit on top of one without is an exception, not a
conflict.

### Time

`when` holds `from` and `until` (a date, or a date and time), `days` (`mon` …
`sun`, `weekdays`, `weekend`, `holidays`) and `hours` (`["07:00-09:00"]`).
Times are local times of the street.

- **A request with a departure time** uses the time-dependent engine. Closures,
  speed limits, speed factors and one-way rules become time rules of the edges.
  The engine applies a rule at the moment that the vehicle enters the edge.
- **`at`** (of the scenario, or the date of a phase) fixes one moment. A
  change that is active then applies to the whole analysis, without a
  time-dependent search. Other changes do not apply. `at` wins when a request
  has a departure time too.
- **A request without any time** leaves out changes with time limits and
  lists them under `inactive`.

A date without a time in `at` means 12:00. `hours` limits for other properties
(surface, class, turns, cost factors) need `at`; with a departure time only
they are an error.

## Evaluation by the street engines

A prepared street engine has three layers: the topology, the metric of a
profile, and the hierarchy with its weights. A scenario changes few values in
each. The engine of a scenario is therefore made from the engine of the base:

1. The selectors choose edges. Edge ids are direct. All other
   selectors read the edge columns once, in parallel.
2. The attributes of these edges change in a patched topology.
3. The profile is compiled again for these edges only, with the same code
   that compiles a whole dataset. Factors apply to the result.
4. The search arrays get the new costs in place. A closed edge and a banned
   turn get an infinite cost. The searches treat this as a missing edge.
5. The hierarchy weights that depend on a changed edge are calculated again,
   in rank order. All other weights are kept. The result equals a full
   customization.
6. Travel-time and distance weights for service areas are patched in the same
   way at the first service area of the scenario.

The result of a scenario equals the result on a dataset that has the same
change. Tests compare the two.

### Shared memory

The arrays of the base are mapped files. A scenario makes a private mapping
of the same file. The kernel copies only the 4 KB pages that the scenario
writes. Time and memory thus follow the size of the change, not the size of
the dataset. Arrays that are not in a file are copied; this is the case in
the browser app.

Three cases need more work, in proportion to the dataset:

| Case | Work |
| --- | --- |
| A change opens an edge or allows a turn that the base does not have | The search arrays are built again; the hierarchy is still patched |
| A change touches more than 1 of 200 edges | The hierarchy is customized in full, in parallel |
| A `profile` change | The profile is compiled for the whole dataset |

### Requests without a scenario

A request body without the members `scenario` and `plan` goes to the same
handler as before. The only added work is a search for these two words in the
body.

### Prepared states

The API keeps the prepared state of recent scenarios.

- **Key**: the resolved changes that apply, with their order, selectors and
  moment. Two scenarios with equal changes share one state, whatever their
  ids are. A scenario without effective changes is the base itself.
- **Scope**: the loaded dataset. An import or update starts with an empty
  cache.
- **Limits**: `NETWEEVIL_SCENARIO_CACHE_ENTRIES` (default 16) and
  `NETWEEVIL_SCENARIO_CACHE_MB` (default 2048). The browser app has 3 entries
  and 256 MB. The state used longest ago leaves first. A request that still
  uses a state keeps it until it ends.
- **Locks**: each key has its own slot. Two requests for one new scenario
  share one preparation. Requests for other scenarios, and requests without
  a scenario, do not wait.
- **Profiles**: a state prepares an engine for a profile when the first
  request uses the profile.

### Traffic

Historical and live speeds apply on the engine of the scenario. A closed edge
stays closed. A measured speed replaces the profile speed of cars, taxis and
motorcycles, with one exception: where a scenario makes an edge slower than on
the base, the measured speed is at most the speed of the scenario. The reason is
that a speed was measured under the old limit.

- A lower limit thus has an effect also where speeds are measured.
- A higher limit does not change a measured speed. Nobody measured what drivers
  do under it. Use a `traffic` change to set the speed that you expect.
- A limit with a time multiplies the measured speed.

A scenario whose time limits stay in the rules of the edges uses the
exact time-dependent search.

### Other engines

| Engine | How a scenario will apply | Status |
| --- | --- | --- |
| Transit | Street changes through the engines of access and egress, with new transfer tables for changed areas; timetable changes as a patched feed, shared by line | Not supported yet |
| Door to door | The street and indoor shares of the scenario; the transit share is missing | Works without transit changes |
| Indoor | Closures of the query | Works |
| Location-allocation with a transit mode | Demand and candidates of the scenario; street changes need the transit share | Works for demand and places |
| Simulation | The patched topology and engines as the network of the run; signals, demand and traffic from their own changes | Not supported yet |

## Requests

Every street analysis of the API takes two members at the top level of the
request body, next to `request` and `profile_id`:

| Member | Value |
| --- | --- |
| `scenario` | A reference (`"bridge-works"`, `"bridge-works@2"`); an object with `scenario`, `parameters` and `at`; an inline scenario document; or an overlay document with `features` |
| `plan` | A reference, or an inline plan document |
| `plan_options` | `responses` (default true), `max_differences` (default 1000 for each scenario), `conflicts`, `geometry` (default false; true for a plan run), `thresholds_s` (for the opportunities of a matrix, default 900 and 1800) |

A request gives one of the two. `GET` endpoints and Arrow endpoints take
references in the query: `?scenario=` and `?plan=`. In the CLI they are
`--scenario` and `--plan`, with a reference or a file. `analyze
location-allocation` uses `--network-scenario`, because its `--scenario`
names a demand scenario.

`request.scenario` inside a request is the older overlay member. It keeps its
meaning: an overlay for the time-dependent engine.

### One scenario

The response is the response of the endpoint with one more member,
`scenario`: the id and version, the key, the number of changed edges, the
conflicts, and the lists `inactive`, `not_applicable` and `warnings`. The
header `x-netweevil-scenario` of each response has `id`, `version`, `key`,
`changed_edges`, `cached` and `prepare_ms`. Responses that are not JSON have
only the header.

A point on a closed street snaps to the nearest open street, as it does on a
dataset with this street closed.

### One plan

Every analysis returns the same shape:

```json
{
  "plan": {"id": "bridge-study", "version": 3, "analysis": "matrix"},
  "baseline": {"id": "baseline", "status": 200, "response": {}},
  "scenarios": [
    {"id": "bridge-works", "label": "", "status": 200, "response": {},
     "scenario": {}, 
     "difference": {
       "compared": 100, "changed": 14, "unchanged": 86,
       "gained": 0, "lost": 2,
       "items": [{"key": {"origin_id": "a", "destination_id": "b"},
                  "state": "changed",
                  "baseline": {"travel_time_s": 300},
                  "scenario": {"travel_time_s": 420},
                  "change": {"travel_time_s": 120}}],
       "items_omitted": 0}}
  ],
  "indicators": [
    {"name": "mean_travel_time_s", "unit": "s", "better": "lower",
     "baseline": 412.0,
     "values": [{"scenario": "bridge-works", "value": 431.5,
                 "change": 19.5, "change_percent": 4.73}]}
  ]
}
```

- `response` holds the bytes that the endpoint returns without a plan. It is
  absent with `"responses": false`.
- Items are matched by identity: route id, origin and destination, origin and
  threshold, edge, facility, job. The order in a response has no meaning.
- `gained` counts items that only the scenario reaches, `lost` counts items
  that only the baseline reaches. A failed route counts as not reached.
- `items` lists lost items first, then gained items, then the largest
  changes. `max_differences` limits the list.
- `baseline` and `value` of an indicator summarize all items that each side
  reaches. `change` compares only the items that both reach. Thus a lost
  destination does not look like a faster network.
- A scenario that fails has a `status` and an `error`, the error body of the
  endpoint. The other scenarios still have their result.
- A mistake in the request itself, such as a missing member, returns the
  error of the endpoint and no plan.

A plan needs the JSON response of an endpoint. Other values of `format`,
`async` and `store_layer` are errors.

An Arrow endpoint returns one stream for a plan. The rows of the baseline come
first, then the rows of each scenario, with the scenario id in a first column
`scenario`.

The response of the baseline equals the response without a plan, byte for
byte, except for fields that say how long the work took. Three analyses have
them: trip (`matrix_ms`, `solve_ms`, `legs_ms`), vehicle routing (`timings`,
`build_ms`, `elapsed_s`, `best_found_at_s`) and location-allocation (`timings`
and the `*_ms` fields of a mode). A solver with a time limit can also find
another solution in each run.

### Indicators

Plain indicators count every item one time. Weighted indicators count people,
trips and opportunities. The weights are in the request, so a `demand` or
`places` change shows in them. The analyses do not read these members for
their result.

| Analysis | Weights in the request | Indicators |
| --- | --- | --- |
| All | | Mean travel time, distance, generalized cost and money; reached items |
| Accessibility | `weight` and `groups` of origins, `weight` of destinations | `people_within_<t>_s`, `places_within_<t>_s`, `people_mean_travel_time_s`, `people_gained`, `people_lost`, `equity_gap_s` |
| Matrix | The same | `opportunities_within_<t>_s`, `people_mean_travel_time_s`, `equity_gap_<t>_s` |
| OD | `trips` (or `weight`) and `groups` of a pair | `trips_served`, `vehicle_km`, `vehicle_hours`, `delay_h`, `time_saved_h`, `trip_mean_travel_time_s`, `trips_gained`, `trips_lost`, `equity_gap_s` |
| Service area | `population` next to `request`: `{"points": []}`, `{"cells": []}` or `{"layer_id": "", "column": ""}` | `people_in_catchment`, with each person one time for each threshold. The request must return polygons |
| Vehicle routing | | `vehicle_km` |

- `groups` holds weights by population group. Each indicator of people then
  has one more value for each group.
- An equity gap is the difference between the mean of the group that is best off
  and the mean of the group that is worst off. Lower is better.
- An indicator has `category` (a category of places, a threshold) and `group`
  where they apply.

Traffic simulation and transit have no indicators yet. Their names are in
`netweevil_scenario::weighted::reserved`.

### Charts, geometry and a second run

- `charts` holds the numbers of two charts: the change of each indicator in
  percent, and how the changes of single items spread.
- `geometry` of a listed item is GeoJSON: the route, the place, the line
  between two places, or the area. `baseline_geometry` is there when the item
  moved.
- `rerun` holds `analysis`, `request`, `plan` (every change written out) and
  `plan_options`. These four are a body of `POST /v1/plans/run`. `rerun.base`
  names the software, the dataset build, the compiled profiles and the traffic
  set of this run. An Arrow result has the
  same text in the schema metadata `netweevil.rerun`.

### Reports and exports

A report is one HTML page without scripts. An export is a table for other
programs. Both read the result of a plan only, so they need no dataset.

| Format | Content |
| --- | --- |
| `html` | Scenarios, indicators, charts, difference maps, largest differences, changes, conflicts, warnings, and the data for a second run |
| `geojson` | One feature for each listed item. An item that moved has a second one with `side: baseline`. The indicators are a member of the collection |
| `gpkg` | The tables `indicators` and `differences`, and the layers `differences_point`, `differences_line` and `differences_polygon` |
| `csv` | One table. The geometry is WKT |
| `parquet`, `arrow` | One table. The geometry is WKB, and the Parquet file is GeoParquet |

The table `differences` has the columns `scenario`, `state`, the members of the
key, and for each value `baseline_<name>`, `scenario_<name>` and
`change_<name>`. The table `indicators` has one row for each indicator and
scenario.

### Jobs

`POST /v1/plans/run` runs one analysis of a plan as a job, for plans that take
long. Without `analysis`, it runs all analyses of the plan. The job reports
progress per scenario. `DELETE /v1/workspace/jobs/{id}` cancels it; scenarios
that have not started do not start. The results are in `.netweevil/runs/`, and
`GET /v1/plans/runs/{run_id}/{analysis_id}` returns them. `format` gives a
report or an export. `GET /v1/plans/runs/{run_id}?format=html` gives one report
of all analyses.

## Base updates

A document keeps `base`: the dataset id, the topology bundle, and an anchor
for each edge id it names. An anchor is the source feature, the direction and
the two end points. `POST /v1/planner/check` compares a document with the
loaded dataset and reports for each change: the edges it matches now, edge
ids that moved, and features that are gone. With `migrate` it returns the
document with edge ids found again by their anchors. Selectors by feature,
area and class need no migration.

| Kind | Check |
| --- | --- |
| Street kinds, `traffic` | The edges of `where`, and the features of `updates` |
| `demand`, `places` | Always `ok`. They count on the data of a request |
| `indoor` | The elements and spaces that the site does not have |
| `signals`, `network_edit`, `transit`, `feeds`, `simulation` | `not_supported_yet` |

An update of a dataset (`netweevil dataset update`, or `POST
/v1/workspace/datasets/{id}/update`) checks the newest version of each stored
document that was made on the dataset, and every version that these name. The
result lists the changes that do not match any more. With
`migrate_scenarios`, the documents that name edges by id get a new version, with
the ids and the base of the new build, and
references to the migrated version (`id@3`) move with it. An older version that
another document names is reported but not migrated: its copy would become the
newest version.

## Older documents

| Document | In the planner |
| --- | --- |
| Overlay (`features` with `force_closed`, `rules`, `speed_factor`) | A scenario with `close`, `schedule` and `adjust` changes |
| `POST /v1/scenario-batch` | A plan with one scenario per overlay and one analysis per request |
| `netweevil experiment run` study file | A plan with one analysis per study scenario |
| GTFS editor document | A `transit` change with `document` |
| Simulation scenario | A `simulation` change; the endpoint keeps its own documents |

The older endpoints, requests and commands keep working with the same results.
`netweevil scenario convert` and `POST /v1/planner/convert` open an older
document as a planner document.

## Adding a kind of change or an engine

The code has these parts:

| Place | Contents |
| --- | --- |
| `crates/scenario/src/model.rs` | Documents, `ChangeKind` and its `affects` |
| `crates/scenario/src/resolve.rs` | References, parameters, sweeps and phases to a flat list: `ResolvedScenario`, `ResolvedPlan` |
| `crates/scenario/src/street.rs` | The street share: `StreetChanges` (what applies, and the key) and `StreetState` (the network patch) |
| `crates/scenario/src/store.rs` | `PlannerStore`, with the stores `FileStore`, `MemoryStore` and `EmptyStore` |
| `crates/scenario/src/street/traffic.rs` | The traffic share: rules for `TrafficOverlay` and `TrafficRouter::on_scenario` |
| `crates/scenario/src/street/timed.rs` | Conflicts of changes with time limits |
| `crates/scenario/src/data.rs` | The data share: `DataChanges` rewrites a request, changes cell layers and gives indoor closures |
| `crates/scenario/src/compare.rs` | `Analysis`, result tables, differences and plain indicators |
| `crates/scenario/src/weighted.rs` | Indicators of people, trips and opportunities, and the reserved names |
| `crates/scenario/src/charts.rs` | Chart data |
| `crates/report/src/plan.rs` | `PlanResult`, `render_plan_html` and `write_plan` |
| `crates/query/src/engine/network_patch.rs` | `NetworkPatchBuilder` and `PreparedRoutingEngine::with_network_patch` |
| `crates/api/src/planner/network.rs` | `ScenarioNetwork`, the prepared state, and `ScenarioCache` |
| `crates/api/src/planner/mod.rs` | `planned`, `not_planned`, and the choice of the profiles to prepare |
| `crates/api/src/planner/data.rs` | `ScenarioData`: the layers and sites of a scenario, read through `ApiState` |
| `crates/api/src/planner/plan.rs` | The run of a plan |
| `crates/api/src/planner/results.rs` | Stored results, reports and exports |
| `crates/api/src/planner/updates.rs` | The check after an update of a dataset |

To add a street change:

1. Give the arm of `ChangeKind` its members. The arms of the later kinds exist.
2. Add it to `is_street_kind` and to `Evaluator::apply` in `street.rs`. It
   writes to the `NetworkPatchBuilder`. An arm that an evaluator cannot apply
   returns `ScenarioError::not_supported`.

To add an engine:

1. Write the share of the engine next to `street.rs`: a type that sorts the
   changes and gives a key, and a type with the prepared state.
2. Add the state to `ScenarioNetwork`, and the key to the key of the cache.
3. Add the analysis to `Analysis`, with its `engines`, its path and its rows
   in `compare.rs`, and to `endpoint` in `planner/mod.rs`.
4. Replace `not_planned(...)` by `planned(...)` for the route in
   `crates/api/src/lib.rs`.

## Related pages

- [Scenario planner](../guides/scenario-planner.md).
- [Reports and experiments](../guides/reports-and-experiments.md).
- [Routing engine](routing-engine.md).
- [State directory](state-layout.md).
- [Time-dependent routing](../guides/multilayer-temporal-routing.md).
