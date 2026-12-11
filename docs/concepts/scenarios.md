# Scenarios and plans

This page is the design of the scenario planner. It defines the documents,
the kinds of change, how each engine evaluates a scenario, and what a plan
returns. For the steps, see
[Scenario planner](../guides/scenario-planner.md).

The status column of each table says what works now:

- **Works**: evaluated by the street engines, and by the simulation where the
  table says so.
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
| `signals` | See [Signals and junction control](#signals-and-junction-control) | Works, also in the simulation |
| `simulation` | See [Simulation changes](#simulation-changes) | Works, only in the simulation |

`direction: both` needs an edge in the other direction in the dataset. When
the import made none, the change is an error. A `network_edit` change will add
such an edge.

The result of a `speed_factor` can differ in its last digits from a dataset
that has the new speed as an attribute.

### Signals and junction control

`signals` changes the control of junctions. Routing costs and both simulation
engines read it from one table of the patched topology.

| Member | Meaning |
| --- | --- |
| `where` | The junctions: `nodes` (node ids of the base), or the members of a [selector](#selectors). With a selector, the junctions are those that a chosen edge enters. With `area`, `within` and `near` they are those inside the place |
| `approaches` | A selector. Only these approaches (edges that enter the junction) change |
| `control` | `signals`, `priority`, `stop`, `all_way_stop`, `roundabout` or `none` |
| `major` | With `priority` and `stop`: a selector of the approaches that do not wait. Default: the approaches of the highest road class, or none when all have the same class |
| `plan` | `cycle_s`, `green_share`, `offset_s`, or `phases`: a list of `green_s`, `clearance_s` and `approaches` |
| `priority` | `modes` (default `[bus]`), `early_green_s` (default 10), `extension_s` (default 10) |
| `delay_s` | The mean delay for routing, in place of the calculated one. The simulation uses it as the hold of approaches without signals |
| `remove` | `true` takes the control away |

Without `control` and with a plan or a priority, the change applies to the
junctions that have signals. With another `control`, a selector also chooses
junctions without control, when three or more streets meet there.

How the engines use the table:

| Engine | Use |
| --- | --- |
| Routing | The time of an approach is in the ratio of its expected wait to the wait at a default signal. The profile gives the time of a default signal (`turns.traffic_signal_penalty_s`). A profile with the value 0 stays at 0 |
| Simulation, signals | The approach opens and closes with the plan. With `phases`, the approaches of a junction share one clock. With `green_share` alone, each approach has its own start of the cycle, drawn from the seed, unless `offset_s` gives it |
| Simulation, priority for transit | A vehicle of one of the `modes` passes in the time `early_green_s` before the green and `extension_s` after it. The other approaches do not lose green time. In the queue engine only the first vehicle of a link benefits |
| Simulation, other control | Each vehicle holds for a fixed time: 8 s at a stop, 4 s at a give-way approach, 5 s at a roundabout. The capacity of the approach is 0.5, 0.7 and 0.75 of the link. Gaps in the other flow are not modelled |

The default signal has a cycle of 60 s and a green share of 0.55. Its expected
wait is 6.1 s. A plan in a `signals` change thus changes both the routes and
the simulation. The settings `traffic.signal_cycle_s` and
`traffic.signal_green_share` of a simulation document change only the
simulation, and only signals without an own plan.

### Simulation changes

`simulation` changes the simulation document. It has no `where`.

| Member | Meaning |
| --- | --- |
| `fleets`, `zones` | An object by `fleet_id` or `zone_id`. Its members replace those of the fleet or zone; a new id adds one; `null` removes one. A list replaces all |
| `demand_factor` | Multiplies the number of agents, and the trips of OD matrices, of every fleet. Listed trips and ride-hailing fleets stay as they are |
| `time`, `traffic`, `output`, `assignment` | Members to replace. `null` removes a member |

An unknown member is an error. A `simulation` change with time limits needs
`at`.

### Kinds for later work

| Kind | Members | Affects | Status |
| --- | --- | --- | --- |
| `network_edit` | `operations`: `add_node`, `add_edge`, `split_edge`, `move_node`, `reshape_edge`, `delete_edge`, `add_reverse` | street, transit, simulation | Stored |
| `traffic` | `where`, `speed_kph` or `factor` by time of week, or `set` (id of a traffic set) | street, simulation | Stored |
| `demand` | `layer`, `factor`, `add`, `move`, `mode_share` | siting, fleet, simulation | Stored |
| `places` | `layer`, `add`, `remove`, `set`: facilities, depots, candidates | siting, fleet, accessibility | Stored |
| `transit` | `feed_id`, `operations` (stops, lines, trips, frequencies) or `document` (a GTFS editor document id) | transit, door to door | Stored |
| `feeds` | `add`, `remove`, `replace`: the set of feeds in use | transit, door to door | Stored |
| `indoor` | `site_id`, `operations`: close doors, lifts, stairs, corridors | indoor, door to door | Stored |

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
`"conflicts": "error"` a conflict stops the analysis. Changes with time
limits that go to the time-dependent engine are not checked for conflicts.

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
motorcycles. For these modes a lower speed limit has an effect only on edges
without a measured speed. Send `"traffic": "off"` to study a speed limit
alone. A scenario whose time limits stay in the rules of the edges uses the
exact time-dependent search.

### Simulation

The network of a simulation is the patched topology of the scenario, with
the engines of the fleets' profiles. Closures, speeds, turns and junction
control apply from this one state.

- **Same inputs.** Every scenario of a plan runs with the document, the seeds
  and the settings of the request. Only `simulation` changes make them
  different.
- **Same agents.** The baseline is the reference of the runs. A
  fleet that the baseline has keeps its random numbers, also when a scenario
  adds or removes other fleets. Origins and destinations are drawn on the
  network of the baseline. Thus agent 12 of a fleet makes the same trip
  in every scenario. A larger OD matrix moves agents between its entries.
- **An empty scenario equals the baseline**, byte for byte. Scenarios with
  equal runs share them.
- **A run alone equals the run in a plan** with an unchanged baseline.
- **Figures** are means over the seeds. `difference` matches agents by
  seed, fleet and number. `edges` matches links by edge id.
- **`spread`** has one entry for each figure when there is more than one
  seed: mean, standard deviation, and a paired t test of scenario and
  baseline, seed by seed. A change is `significant` when its p-value is below
  0.05. The p-values of links are not corrected for the number of links. Some
  links have a low value by chance.
- **Reproduction.** Each result has `reproduction`: the software version, the
  dataset and its topology, the hashes of the profiles, the seeds, the
  simulation document after the changes, and the network changes with their
  parameter values. Send the last two as `simulation` and as the `changes` of a
  scenario to run it again. When the scenario adds or removes fleets, run the
  plan again, because the random numbers come from its baseline. The member
  `scenario` has the id and the version of the scenario.

The tick engine takes random events from one sequence for all agents. After
the first difference between two networks, the sequence differs for all. The
queue engine has a sequence for each agent. It is the better choice to
compare small changes.

**Equal results on every platform.** Thread order, map order and the order of
sums do not affect a run. The functions `exp`, `ln`, `pow`, `sin` and `cos` of
the platform can differ in the last digit. Runs of the planner therefore
use functions in software. Runs without the planner keep those of the
platform, so that their results do not change. Such a run can differ in the
last digits from the same run in a plan. Four places still use the platform:
the snapping of points, the lower bound of the route search, the projection
of the exports, and H3 cells. They have not been compared between platforms.

### Other engines

| Engine | How a scenario will apply | Status |
| --- | --- | --- |
| Transit | Street changes through the engines of access and egress, with new transfer tables for changed areas; timetable changes as a patched feed, shared by line | Not supported yet |
| Door to door, indoor | The street, transit and indoor shares of the scenario | Not supported yet |
| Location-allocation with a transit mode | Needs the transit share | Not supported yet |

## Requests

Every street analysis of the API, and `POST /v1/simulation/run`, takes two members at the top level of the
request body, next to `request` and `profile_id`:

| Member | Value |
| --- | --- |
| `scenario` | A reference (`"bridge-works"`, `"bridge-works@2"`); an object with `scenario`, `parameters` and `at`; an inline scenario document; or an overlay document with `features` |
| `plan` | A reference, or an inline plan document |
| `plan_options` | `responses` (default true), `max_differences` (default 1000 for each scenario), `conflicts` |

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

For `simulation/run`, a scenario also has `edges` (the links, in the shape of
`difference`) and the result has `spread`. See [Simulation](#simulation).

### Jobs

`POST /v1/plans/run` runs one analysis of a plan as a job, for plans that take
long. Without `analysis`, it runs all analyses of the plan. The job reports
progress per scenario. `DELETE /v1/workspace/jobs/{id}` cancels it; scenarios
that have not started do not start. The results are in `.netweevil/runs/`, and
`GET /v1/plans/runs/{run_id}/{analysis_id}` returns them.

Each simulation is stored when it ends. `GET /v1/plans/runs/{run_id}` lists
the finished simulations with their figures while the job runs. A run that
was cancelled or that stopped with the service goes on with
`{"resume": "<run_id>"}`. It calculates only what is missing. The dataset and
the documents must be unchanged.

## Base updates

A document keeps `base`: the dataset id, the topology bundle, and an anchor
for each edge id it names. An anchor is the source feature, the direction and
the two end points. `POST /v1/planner/check` compares a document with the
loaded dataset and reports for each change: the edges it matches now, edge
ids that moved, and features that are gone. With `migrate` it returns the
document with edge ids found again by their anchors. Selectors by feature,
area and class need no migration.

## Older documents

| Document | In the planner |
| --- | --- |
| Overlay (`features` with `force_closed`, `rules`, `speed_factor`) | A scenario with `close`, `schedule` and `adjust` changes |
| `POST /v1/scenario-batch` | A plan with one scenario per overlay and one analysis per request |
| `netweevil experiment run` study file | A plan with one analysis per study scenario |
| GTFS editor document | A `transit` change with `document` |
| Simulation scenarios | A plan with the analysis `simulation/run`. The first document is the baseline, each other document is a scenario with a `simulation` change |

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
| `crates/scenario/src/junctions.rs` | The `signals` change: choice of junctions, plans and priority |
| `crates/scenario/src/simulation.rs` | The `simulation` change, link differences and the spread over seeds |
| `crates/core/src/junction.rs` | `JunctionTable`, the control of junctions that routing and simulation read |
| `crates/scenario/src/compare.rs` | `Analysis`, result tables, differences and indicators |
| `crates/query/src/engine/network_patch.rs` | `NetworkPatchBuilder` and `PreparedRoutingEngine::with_network_patch` |
| `crates/api/src/planner/network.rs` | `ScenarioNetwork`, the prepared state, and `ScenarioCache` |
| `crates/api/src/planner/mod.rs` | `planned`, `not_planned`, and the choice of the profiles to prepare |
| `crates/api/src/planner/plan.rs` | The run of a plan |
| `crates/api/src/planner/simulation.rs` | Simulations of a plan: seeds, shared runs, files and resume |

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
- [Routing engine](routing-engine.md).
- [State directory](state-layout.md).
- [Time-dependent routing](../guides/multilayer-temporal-routing.md).
