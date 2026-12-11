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
| Edit log | Edits of the street geometry, with the state before each of them. A scenario uses a state of a log, or the log goes into the dataset. |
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
| `schema` | `netweevil.part/1`, `netweevil.scenario/1`, `netweevil.plan/1` or `netweevil.edits/1` |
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
.netweevil/planner/edits/<id>/<version>.json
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

The file also holds the stored timetable edits that `transit` changes name,
in `timetable_edits`. An import stores them first. A reference with a version
moves to the version of the edit in the workspace; a reference without one
uses the newest.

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
| `network_edit` | `operations`, or `edits` (an edit log) with `state` (a number or a name), or both; see [Network edits](#network-edits) | Works |
| `signals` | See [Signals and junction control](#signals-and-junction-control) | Works, also in the simulation |
| `simulation` | See [Simulation changes](#simulation-changes) | Works, only in the simulation |

`direction: both` on a street without an edge in the other direction adds
one, as the operation `add_reverse` of a `network_edit` change does.

The result of a `speed_factor` can differ in its last digits from a dataset
that has the new speed as an attribute.

### Signals and junction control

`signals` changes the control of junctions. Routing costs and both simulation
engines read it from one table of the patched topology.

| Member | Meaning |
| --- | --- |
| `where` | The junctions: `nodes` (node ids of the base, or the ids of operations, see [Control and network edits](#control-and-network-edits)), or the members of a [selector](#selectors). With a selector, the junctions are those that a chosen edge enters. With `area`, `within` and `near` they are those inside the place |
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

### Control and network edits

A `signals` change and a `network_edit` change work together in one scenario.
A `signals` change sees the streets that exist at its place in the order.

- `nodes` also takes the `id` of an earlier operation: a new junction, the
  junction of a split, or the node that an operation names. `"road"` stands
  for all nodes of the points of that operation, and `"road/2"` for the
  second point.
- `refs` in `where`, `approaches`, `major` and in a phase chooses the edges of
  an operation. Places, classes and names also cover new streets.

```json
[{"kind": "network_edit", "operations": [
   {"id": "cut", "op": "split_edge", "edge": 185698, "share": 0.5},
   {"id": "road", "op": "add_edge", "points": [{"ref": "cut"}, {"node": 46598}],
    "set": {"highway": "residential"}}]},
 {"kind": "signals", "where": {"nodes": ["cut"]}, "control": "signals",
  "plan": {"phases": [{"green_s": 20, "approaches": {"refs": ["road"]}},
                      {"green_s": 40}]}}]
```

The control of a junction follows a later edit of its streets:

| Edit | Control |
| --- | --- |
| A street is split | The piece that enters the junction keeps it. The new junction has none |
| A street is removed | Its approach goes out of the table |
| Two streets become one | The second one gives its control |
| A street is added to the junction, or an end of a street goes there | It gets the control of the signal approach with the shortest mean wait. Without signals, it gets the control of the approach that waits least among those that wait |
| `set_node` with `traffic_signal` | `false` takes the signals away. `true` adds a default signal where there is none |

A new approach of a junction with phases is thus green together with another
street. Put the `signals` change after the edit to give it a phase.

A plan belongs to a scenario. `apply` writes an edit log into the dataset:
the traffic lights of `add_node` and `set_node`, and not the plans. The
lights that the dataset has stay.

### Simulation changes

`simulation` changes the simulation document. It has no `where`.

| Member | Meaning |
| --- | --- |
| `fleets`, `zones` | An object by `fleet_id` or `zone_id`. Its members replace those of the fleet or zone; a new id adds one; `null` removes one. A list replaces all |
| `demand_factor` | Multiplies the number of agents, and the trips of OD matrices, of every fleet. Listed trips and ride-hailing fleets stay as they are |
| `time`, `traffic`, `output`, `assignment` | Members to replace. `null` removes a member |

An unknown member is an error. A `simulation` change with time limits needs
`at`.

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

### Transit and feeds

| Kind | Members | Affects |
| --- | --- | --- |
| `transit` | `edits`, `variant`, `feed_id` with `operations`, `document`, `fares` | Transit analyses |
| `feeds` | `feed_set`, `replace`, `add`, `remove` | Transit analyses |

The transit analyses are `transit-route`, `transit-batch`,
`transit-directions`, `transit-service-area`, and `location-allocation` with a
`transit` mode.

A `transit` change changes the timetable with
[timetable edits](transit-edits.md):

- `edits` is a list as in a request: `"<edit>[@<version>][:<variant>]"`,
  `{"edit_id": "", "version": 2, "variant": ""}`, or
  `{"edit": {...}, "variant": ""}` with the whole document.
- `variant` is the variant for the entries that name none.
- `feed_id` with `operations` is an edit of one feed, written in place:
  `operations` are the `changes` of an edit document.
- `document` is a scenario of the GTFS editor, or its id. It becomes an edit
  as `POST /v1/transit-edits/convert/scenario` makes it.
- `fares` are members of the fare model of the request (`request.fares`),
  such as `{"fare_model": {...}}` or `{"source": "custom"}`. They replace the
  members of the same name.

A `feeds` change chooses the feeds. `feed_set` names a saved feed set and
`replace` gives the list; then `remove` and `add` change it. The request
then has `feed_id` for one feed and `feed_ids` for several.

The planner writes the changes into the request: the edits of the scenario
come after those of the request, in the order of the changes. So a scenario
with a timetable change gives the result of the request with the same
`edits`, byte for byte. In `location-allocation` each `transit` mode gets
them. A batch gives each of its requests the fare members.

A change that does not affect the engine of a request is left out and listed
in the response under `not_applicable`. Thus one scenario can hold streets,
timetable and demand, and each analysis takes its share.

### Selectors

A selector chooses directed street edges. Its members are combined with
*and*; values in a list are combined with *or*.

| Member | Chooses |
| --- | --- |
| `edges` | Edge ids of the base. They are only stable for one build of the dataset |
| `refs` | Edges that an operation of an earlier network edit made: its `id`, or `id/number` for one edge |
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

A selector needs `edges`, `refs`, `features`, `area`, `within`, `near`, `names`,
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

## Network edits

A `network_edit` change holds a list of operations. One operation is one
action of a user in a map editor. The operations apply in their order, and a
later one can change what an earlier one made. Positions are WGS84 degrees,
`[lon, lat]` or an object. They are rounded to 1e-7 degrees, as in OSM.

```json
{"kind": "network_edit", "operations": [
  {"id": "deck", "op": "add_edge", "name": "Kraanvogelbrug",
   "points": [[6.58736, 53.23043], [6.58911, 53.23136]],
   "structure": "bridge",
   "set": {"highway": "residential", "max_speed_kph": 30}},
  {"op": "turn", "action": "ban", "from": {"ref": "deck"},
   "to": {"lon": 6.5893, "lat": 53.23127}}
]}
```

| `op` | Members | Effect |
| --- | --- | --- |
| `add_node` | `at`, `traffic_signal` | A junction, on a street or free |
| `add_edge` | `points`, street members, `connect` | A street, path, bridge or tunnel |
| `split_edge` | `edge`, `at` or `share` | A junction in a street |
| `move_node` | `node`, `to` | Moves a junction with its streets. `to` another node joins the two |
| `reshape_edge` | `edge`, `points` | New points between the two ends |
| `reconnect_edge` | `edge`, `end` (`from`, `to`), `to` | One end of a street goes to another junction |
| `join_nodes` | `into`, `nodes` | Several junctions become one |
| `delete_edge` | `edge`, `one_direction` | Removes a street |
| `delete_node` | `node`, `keep_street` | Removes a junction and its streets, or makes one street of two |
| `add_reverse` | `edge`, `modes`, `set` | The other direction of a one-way street |
| `set_edge` | `edge`, `one_direction`, `set`, `cost` | Attributes of a street |
| `set_node` | `node`, `traffic_signal` | Traffic lights at a junction |
| `turn` | `action` (`ban`, `only`, `allow`), `from`, `to`, `via`, `modes` | A turn restriction |
| `link_indoor` | `site_id`, `entrance`, `at`, `to`, street members | A street to the entrance of an indoor site |

Each operation can have an `id` and a `note`.

**Street members.** `name`; `set` with the values of a `set_edges` change
(`highway`, `max_speed_kph`, `surface`, `smoothness`, `lanes`, `toll`,
`access`, `direction`); `set_backward` for values of the other direction;
`tags` with OSM tags; `structure` (`ground`, `bridge`, `tunnel`); `layer`;
and `cost` with `modes`, `speed_factor`, `cost_factor`, `add_time_s` and
`add_cost`. `lanes` counts the lanes of one direction. `add_time_s` and
`add_cost` count one time for the whole street in each direction. The
capacity of a street follows from its class and its lanes.

**Places.** A place is `{"node": 46598}` (a node of the dataset),
`{"ref": "deck"}` (what an earlier operation made) or a position. An edge is
`{"edge": 185698}`, `{"ref": "deck"}` or the street nearest to a position.
A position next to `edge` or `ref` chooses the piece of a split street. Ids
of new nodes and edges change with the other edits, so documents use `ref`.

### How positions join the network

- The two ends of a new street snap. The points between them do not, unless
  they have `"snap": true`.
- A position joins the nearest node within half of `snap_m`. Otherwise it
  joins the nearest street within `snap_m`, and this street gets a junction.
  Otherwise it stays free. `snap_m` is 10 metres by default.
- Only streets that share a travel mode with the new street count.
- `connect` is `ends` (the default), `crossings` (a junction with each street
  that the line crosses at ground level) or `none`.
- A street that only crosses another street gives a warning. Bridges and
  tunnels do not.

### Checks

Each operation is checked when it applies: that the things it names exist,
that a street has two different ends, length and a usable class, that a turn
goes through a common junction, and that positions are in range. Deleted
streets take their turn restrictions with them, and split streets keep them.
Heights of new points come from the elevation model of the dataset, when it
was imported with one.

A mistake is an error with the code `invalid_edit`, the `change_id`, the
number of the `operation` from 1, and its `operation_id`. The resolve report
and each edit call return what the operations did: new nodes and edges,
removed edges, how each point snapped, and warnings.

### Edit logs

An edit log is a document of the kind `edits`. Each version is one entry
that never changes. An entry has its own operations and the list `holds`:
the earlier entries whose operations are in force. The state of an entry is
the operations of `holds`, and then its own.

| Action | The new entry |
| --- | --- |
| `edit`, `import` | Holds all that was in force, and adds operations |
| `undo` | Holds all but the last |
| `redo` | Puts back what the last undo took away |
| `goto` | Holds what an earlier entry held |
| `name` | Same state; gives an entry a name |
| `apply` | Holds nothing; the edits are in the dataset |

The state before each edit stays readable, and undo does not remove an
entry. A history takes as much space as its operations. An undo gives the
same list of operations as before the edit, so the same key, the same
prepared state and the same bytes in each response.

Two states compare by their networks: edges, nodes and turn restrictions
that are added, removed or changed, with the old and new values.

A request gives `expected_version` to be sure that nobody else made an
entry in between.

### Edits in the dataset

A scenario leaves the dataset as it is. `apply` puts a log into the dataset:

1. The edits become an OSM change file against the source data of the
   dataset.
2. The present state of the dataset is saved under
   `.netweevil/dataset_states/`. Its bundles are kept.
3. The normal update of a dataset reads the change file. Only the hierarchy
   order of changed streets is new.
4. The log gets an `apply` entry.

A saved state can be restored. The state that it replaces is saved first.
Restoring does not change the log; `goto` brings the edits back.

This needs a dataset from OSM data. A log that was made on another build of
the dataset is refused until `check` with `migrate` moves its ids.

### Change files

| Format | Export | Import |
| --- | --- | --- |
| osmChange | New and changed nodes, ways and restriction relations. New objects have negative ids | The streets and restrictions are compared with the dataset and become operations. Objects that are no streets are counted |
| GeoJSON | One feature for each operation, with its geometry and the operation in `properties` | Such a file, or any LineString features with street members or OSM tags in `properties` |

OSM data has no place for `cost`, time limits and profile changes. The
export lists them, and `apply` refuses them unless `partial` is set.

There is one difference between a scenario and a dataset with the same edits.
The engine counts no turn inside one OSM way. OSM data needs two ways where
an attribute changes inside a way, or where a new restriction ends. A dataset
from the edits can then count a turn penalty at this point that the scenario
does not count.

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

### New streets

A new street has edges that the base does not have. Their ids follow the ids
of the base, and the arrays of the base stay where they are. Removed and
split edges stay in the arrays with a flag and an infinite cost.

The hierarchy gets the new edges in one of two ways:

- **Above.** The new edges get the highest ranks. The weights of the base
  stay correct, and only arcs to and from the new edges are calculated. All
  new edges have arcs to each other, so the work grows with the square of
  their number.
- **Rebuilt.** The hierarchy is built again in the order of the base, with
  each new edge next to its neighbours, as the update of a dataset does. All
  weights are calculated. The work grows with the dataset.

The limit between the two is half the square root of the number of edges of
the dataset: 510 new edges for Groningen. Both give the same results.

Measured on the Groningen extract (1,040,431 edges, 16 threads, other work
on the machine), with new streets of 50 to 190 metres at random places in
the city. A new street gives about 4.4 edges, because it splits the streets
that it joins:

| New streets | First request | Second profile | Route | Matrix 100 × 100 | Hierarchy |
| --- | --- | --- | --- | --- | --- |
| 0 | | | 1.0 to 1.3 ms | 43 to 59 ms | |
| 1 | 52 ms | 46 ms | 1.6 ms | 61 ms | Above |
| 10 | 142 ms | 93 ms | 1.8 ms | | Above |
| 100 | 402 ms | 194 ms | 3.9 ms | 64 ms | Above |
| 300 | 1.6 s | 0.3 s | 7.2 ms | | Rebuilt |
| 1000 | 3.2 s | 0.4 s | 18 ms | 94 ms | Rebuilt |

A request reads the operations of its scenario again, about 0.011 ms for
each. This is most of the added time of a route with many edits.

With all new edges above the hierarchy, 1000 streets took 6.0 s for the first
request and 41 ms for a route. This is the reason for the second way.

| Action in an edit log | 1 street | 100 streets | 1000 streets |
| --- | --- | --- | --- |
| One more edit | 31 ms | 155 ms | 1.3 s |
| Undo | 1 ms | 4 ms | 34 ms |
| Snap to a position | 3 ms | 6 ms | 15 ms |

Each edit evaluates the whole list again. The API keeps the last four states
that were used, so an undo and a snap do not.

`apply` took 2.7 s for a new bridge. A full import of the same data took
6.9 s.

### Shared memory

The arrays of the base are mapped files. A scenario makes a private mapping
of the same file. The kernel copies only the 4 KB pages that the scenario
writes. Time and memory thus follow the size of the change, not the size of
the dataset. Arrays that are not in a file are copied; this is the case in
the browser app.

Four cases need more work, in proportion to the dataset:

| Case | Work |
| --- | --- |
| A change opens an edge or allows a turn that the base does not have | The search arrays are built again; the hierarchy is still patched |
| A change adds many edges, see [New streets](#new-streets) | The hierarchy is built again in the order of the base, and customized in full |
| A change touches more than 1 of 200 edges | The hierarchy is customized in full, in parallel |
| A `profile` change | The profile is compiled for the whole dataset |

### Requests without a scenario

A request body without the members `scenario` and `plan` goes to the same
handler as before. The only added work is a search for these two words in the
body.

300 routes and 6 matrices of 100 × 100 on the Groningen extract gave the same
bytes before and after the support for network edits, without a scenario and
with a scenario that closes a bridge. The best time per route without a
scenario, over 12 rounds in turns, was 0.59 to 0.64 ms after and 0.64 to
0.66 ms before. With the closed bridge it was 1.09 to 1.15 ms after and 1.14
to 1.18 ms before. A matrix was not slower: 44 ms after and 66 ms before at
best.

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

On a network with new streets, the speeds apply to the edges of the dataset.
New edges keep their profile speed unless a `traffic` change names them, for
example with `where: {refs: [road]}`. The departure bucket of such a network is
customized for it; the bucket of the loaded network is patched only when the
edges are the same.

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
- **Other streets.** Edges of the base have one id in all scenarios. The edges
  of a new street follow them. A new link with traffic is `gained`, and a
  removed one is `lost`. A split street is `lost`, and its pieces are `gained`.
  The ids of new edges have no meaning between two scenarios.
- **Draws of new links.** A new link or signal has random numbers of its own,
  and does not change those of the others. A piece of a split street is a new
  link. When the split street ends at a signal without a plan, the start of
  its cycle is thus another one.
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
| Transit | Timetable changes as edits of the request; street changes through the engines of access, egress and routed transfers | Works; routed links between feeds keep the base streets |
| Door to door | The street and indoor shares of the scenario. A transit route with an indoor end is the door-to-door route with transit | Works |
| Indoor | Closures of the query | Works |
| Location-allocation with a transit mode | Demand, candidates, streets and timetable of the scenario | Works |

### Transit

The base timetable is loaded one time. A scenario does not build a feed:

- A timetable change is an edit of the request. The overlays of edits are
  kept in a cache, by the edits, the feeds and the street state. Scenarios
  with equal timetable changes share one overlay, and the base feed is
  shared by all of them.
- The street changes of a scenario reach the access and egress legs with
  `modes.street_access: network`: these legs use the engines of the
  scenario network. Straight-line legs do not use streets.
- A feed with routed transfers (`transfer_profile_id`) gets new transfer
  tables on the scenario network, one time for each network. Only the stops
  near a changed edge are routed again: a stop counts when a changed edge
  is closer than its longest transfer walk at 2 m/s, or than the transfer
  distance of the table. The other stops keep their transfers. The result is
  the table of a new build for the routed stops.
- Lines of an edit that follow the streets (`follow: streets`), and the
  walks of added stops, use the scenario network. Their cache key is the
  street state: `<dataset>#scenario-<key>`.
- Routed links between feeds (`transit links build`) are made for the base
  streets. A scenario keeps them.
- `realtime` takes the live data of the base feed, as it does for a request
  with `edits`.

A plan with a timetable change adds three indicators: `vehicles_needed`,
`service_km` and `vehicle_hours`. They come from the fleet report of the
edits (`POST /v1/transit-edits/apply/fleet`) on the date of the request. Each
side counts the routes that any scenario changes: a route that a side does
not change counts as it is in the feed. Fares are indicators by currency
(`mean_fare` with `category` and `unit` the currency); amounts of two
currencies are never added.

## Requests

Every street analysis of the API, every transit analysis, and `POST
/v1/simulation/run` take two members at the top level of the request body,
next to `request` and `profile_id`:

| Member | Value |
| --- | --- |
| `scenario` | A reference (`"bridge-works"`, `"bridge-works@2"`); an object with `scenario`, `parameters` and `at`; an inline scenario document; or an overlay document with `features` |
| `plan` | A reference, or an inline plan document |
| `plan_options` | `responses` (default true), `max_differences` (default 1000 for each scenario), `conflicts`, `geometry` (default false; true for a plan run), `thresholds_s` (for the opportunities of a matrix, default 900 and 1800) |

A request gives one of the two. `GET` endpoints and Arrow endpoints take
references in the query: `?scenario=` and `?plan=`. In the CLI they are
`--scenario` and `--plan`, with a reference or a file. `analyze
location-allocation` uses `--network-scenario`, because its `--scenario`
names a demand scenario. `analyze transit-route` and `analyze transit-batch`
run with `--scenario` or `--plan` through the API in the process, on the
street dataset and the profile of `--street-dataset` and `--street-profile`.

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
| Simulation | The fleets and demand of the simulation document | `mean_travel_time_s`, `mean_delay_s`, `mean_distance_m`, `vehicle_km`, `vehicle_hours`, `delay_hours`, `mean_link_speed_kph`, `co2_kg`, `fuel_l`, `agents_unfinished`, `agents_never_departed`, `dispatch_failed`, `total_reroutes`. With more than one seed, each has an entry in `spread` |

- `groups` holds weights by population group. Each indicator of people then
  has one more value for each group.
- An equity gap is the difference between the mean of the group that is best off
  and the mean of the group that is worst off. Lower is better.
- An indicator has `category` (a category of places, a threshold) and `group`
  where they apply.

A transit route, directions or batch lists each journey by `route_id`, with
`travel_time_s`, `transfers`, `wait_time_s`, `access_egress_time_s` and a
`fare_<currency>` value for each currency of a fare. A transit service area
lists each stop by `origin_id` and `stop_id` (`<feed>:<stop>` with several
feeds), with `travel_time_s` and `transfers`. With `population`, it gives
`people_in_catchment` as a service area does. Plans with a timetable change
add the vehicle figures of [Transit](#transit).

An analysis of a plan can have a `label`. The result has it as
`plan.analysis_label`, and the report shows it in place of the endpoint.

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
| `html` | Scenarios, indicators, charts, the spread over seeds, difference maps, largest differences, changes, conflicts, warnings, and the data for a second run |
| `geojson` | One feature for each listed item. An item that moved has a second one with `side: baseline`. The indicators, and `spread` when there is one, are members of the collection |
| `gpkg` | The tables `indicators` and `differences`, and the layers `differences_point`, `differences_line` and `differences_polygon` |
| `csv` | One table. The geometry is WKT |
| `parquet`, `arrow` | One table. The geometry is WKB, and the Parquet file is GeoParquet |

The table `differences` has the columns `scenario`, `state`, the members of the
key, and for each value `baseline_<name>`, `scenario_<name>` and
`change_<name>`. The table `indicators` has one row for each indicator and
scenario.

A simulation lists two kinds of items: the agents in `difference` and the
links in `edges`. Its tables then have the column `list` after `state`, and
the report has one map for each. A link of a new street takes its geometry
from the network of its scenario. With a `spread`, the table `indicators` has
the columns `seeds`, `change_sd`, `change_low_95`, `change_high_95`, `p_value`
and `significant`.

### Jobs

`POST /v1/plans/run` runs one analysis of a plan as a job, for plans that take
long. Without `analysis`, it runs all analyses of the plan. The job reports
progress per scenario. `DELETE /v1/workspace/jobs/{id}` cancels it; scenarios
that have not started do not start. The results are in `.netweevil/runs/`, and
`GET /v1/plans/runs/{run_id}/{analysis_id}` returns them. `format` gives a
report or an export. `GET /v1/plans/runs/{run_id}?format=html` gives one report
of all analyses.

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
document with edge ids found again by their anchors. Node ids in operations
and in `signals` changes have an anchor too, their position. For an edit log, `migrate` moves the state
that holds now and stores it as a new entry. Selectors by feature,
area and class need no migration.

| Kind | Check |
| --- | --- |
| Street kinds, `traffic` | The edges of `where`, and the features of `updates` |
| `signals` | The edges of `where`, and the nodes of `where.nodes` by their position |
| `network_edit` | The edge and node ids in its operations. One missing edge breaks the change |
| `demand`, `places`, `simulation` | Always `ok`. They count on the data of a request |
| `indoor` | The elements and spaces that the site does not have |
| `transit`, `feeds` | The feeds, feed sets and stored edits it names, see below |

An update of a dataset (`netweevil dataset update`, or `POST
/v1/workspace/datasets/{id}/update`) checks the newest version of each stored
document that was made on the dataset, and every version that these name. The
result lists the changes that do not match any more. With
`migrate_scenarios`, the documents that name edges by id get a new version, with
the ids and the base of the new build, and
references to the migrated version (`id@3`) move with it. An older version that
another document names is reported but not migrated: its copy would become the
newest version.

Restoring a dataset state, applying an edit log to the dataset, and compacting
it make another build too. Their jobs and commands run the same check without
`migrate` and report it in `planner`.

A request, plan, job or simulation compares the `base` of each document that
it uses with the loaded dataset. A document of another build that names edges
or nodes by id is refused with `409`: its ids can stand for other streets now.
A document of another build that names no ids applies, with a warning. Edit
logs of another build are refused also for `compare`, `file`, `snap` and dry
runs.

A document with a `transit` or `feeds` change records in `base.transit`
the feeds with their `imported_at`, and the stored edits with the version
that a reference without a version used. The check reports in the list
`transit` of the change:

| Issue | Status |
| --- | --- |
| `feed_imported_again`: the feed has another `imported_at` | `changed` |
| `edit_newer`: a reference without a version would use a newer version | `changed` |
| `feed_missing`, `feed_set_missing`, `edit_missing` | `broken` |
| `edit_problem`: the edit does not apply to the loaded feeds: a conflict, an error of its report, or a changed base | `broken` |

`changed` means that the change applies and that results can differ from
those before. The check after an update of a dataset does not check
timetables; `POST /v1/planner/check` does.

## Older documents

| Document | In the planner |
| --- | --- |
| Overlay (`features` with `force_closed`, `rules`, `speed_factor`) | A scenario with `close`, `schedule` and `adjust` changes |
| `POST /v1/scenario-batch` | A plan with one scenario per overlay and one analysis per request |
| `netweevil experiment run` study file | A plan with one analysis per study scenario |
| GTFS editor scenario | A scenario with one `transit` change. `POST /v1/planner/convert` with `gtfs_scenario` (the document or its id) makes the edit document of the scenario; a `transit` change with `document` reads it at each run |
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
| `crates/scenario/src/edits/` | Network edits: `ops.rs` (the operations), `evaluate.rs` and `draft.rs` (the geometry), `apply.rs` (attributes and turns), `log.rs` (history), `diff.rs`, `osm_export.rs`, `osm_import.rs`, `geojson.rs`, `nearest.rs`, `dataset.rs` |
| `crates/core/src/extension.rs`, `hierarchy_extension.rs` | A topology and a hierarchy with new nodes and edges over the arrays of the base |
| `crates/scenario/src/store.rs` | `PlannerStore`, with the stores `FileStore`, `MemoryStore` and `EmptyStore` |
| `crates/scenario/src/junctions.rs` | The `signals` change: choice of junctions, plans and priority |
| `crates/scenario/src/simulation.rs` | The `simulation` change, link differences and the spread over seeds |
| `crates/core/src/junction.rs` | `JunctionTable`, the control of junctions that routing and simulation read |
| `crates/scenario/src/street/traffic.rs` | The traffic share: rules for `TrafficOverlay` and `TrafficRouter::on_scenario` |
| `crates/scenario/src/street/timed.rs` | Conflicts of changes with time limits |
| `crates/scenario/src/data.rs` | The data share: `DataChanges` rewrites a request, changes cell layers and gives indoor closures |
| `crates/scenario/src/transit.rs` | The transit share: `TransitChanges` writes edits, feeds and fares into a request |
| `crates/transit/src/fusion.rs` | `reroute_transfers_near`: routed transfers of the stops near changed edges |
| `crates/api/src/planner/transit.rs` | Feed sets, stored edits and GTFS scenarios for the transit share, the base checks of timetables, and the vehicle figures of a plan |
| `crates/scenario/src/compare.rs` | `Analysis`, result tables, differences and plain indicators |
| `crates/scenario/src/weighted.rs` | Indicators of people, trips and opportunities, and the reserved names |
| `crates/scenario/src/charts.rs` | Chart data |
| `crates/report/src/plan.rs` | `PlanResult`, `render_plan_html` and `write_plan` |
| `crates/query/src/engine/network_patch.rs` | `NetworkPatchBuilder` and `PreparedRoutingEngine::with_network_patch` |
| `crates/api/src/planner/network.rs` | `ScenarioNetwork`, the prepared state, and `ScenarioCache` |
| `crates/api/src/planner/mod.rs` | `planned`, and the choice of the profiles to prepare |
| `crates/api/src/planner/data.rs` | `ScenarioData`: the layers and sites of a scenario, read through `ApiState` |
| `crates/api/src/planner/plan.rs` | The run of a plan |
| `crates/api/src/planner/simulation.rs` | Simulations of a plan: seeds, shared runs, files and resume |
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
4. Use `planned(...)` for the route in `crates/api/src/lib.rs`.

## Related pages

- [Scenario planner](../guides/scenario-planner.md).
- [Reports and experiments](../guides/reports-and-experiments.md).
- [Routing engine](routing-engine.md).
- [State directory](state-layout.md).
- [Time-dependent routing](../guides/multilayer-temporal-routing.md).
