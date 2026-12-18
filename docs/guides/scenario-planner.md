# Scenario planner

This guide shows how to describe changes to streets, traffic, demand and
places, run an analysis on them, compare several scenarios and make a report. The design and
all members of the documents are in
[Scenarios and plans](../concepts/scenarios.md).

```mermaid
flowchart LR
    P[Parts] --> S[Scenarios]
    S --> L[Plan]
    L --> R[Run one analysis or many]
    R --> C[Baseline, each scenario, differences, indicators]
    C --> O[Report and exports]
```

A scenario never changes the dataset. A closed bridge takes some milliseconds
to apply, because only the closed streets change in the prepared engine.

## Prerequisites

- An imported dataset. The examples use Groningen. See [Datasets](datasets.md).
- A profile file. The examples use `examples/profiles/car_research_v1.yml`.

## Close a bridge

The file `examples/scenarios/herebrug_closed.yml` closes a bridge by its name:

```yaml
schema: netweevil.scenario/1
id: herebrug_closed
label: Herebrug closed
changes:
  - id: bridge
    kind: close
    where: {names: [Herebrug], required: true}
    except_modes: [foot]
```

1. Look at what the scenario changes:

    ```bash
    netweevil scenario resolve examples/scenarios/herebrug_closed.yml \
      --dataset groningen --profile examples/profiles/car_research_v1.yml
    ```

2. Run an analysis on the changed network. `--scenario` takes a file or the id
   of a stored scenario:

    ```bash
    netweevil analyze route --dataset groningen \
      --profile examples/profiles/car_research_v1.yml \
      --request examples/requests/route.json \
      --scenario examples/scenarios/herebrug_closed.yml
    ```

3. With the API, put the scenario next to `request`:

    ```json
    {
      "profile_id": "car_research_v1",
      "request": {"route_id": "r1", "origin": {}, "destination": {}},
      "scenario": "herebrug_closed"
    }
    ```

The member `scenario` of the response gives the number of changed edges, the
conflicts and the warnings. A scenario can also be in the request as a whole
document. Then it does not have to be stored.

## Set a speed limit

A part holds changes that belong together, with parameters. The file
`examples/scenarios/city_speed_part.yml` lowers the speed limit of city
streets inside an area:

```yaml
schema: netweevil.part/1
id: city_speed
parameters:
  limit: {default: 30, unit: km/h, min: 10, max: 50}
changes:
  - id: streets
    kind: set_edges
    where:
      area: {type: Polygon, coordinates: [...]}
      highway: [secondary, tertiary, unclassified, residential]
      max_speed_kph: {above: 30}
    set: {max_speed_kph: "${limit}"}
```

`where` chooses streets. Its members are combined with *and*. A scenario uses
the part by its id, and can give another limit:

```json
{"schema": "netweevil.scenario/1", "id": "city_20",
 "parts": [{"part": "city_speed", "parameters": {"limit": 20}}]}
```

## Build a new bridge

The file `examples/scenarios/new_bridge.yml` adds a bridge over the Van
Starkenborghkanaal, between the Kraanvogelstraat and the Ulgersmaweg:

```yaml
schema: netweevil.scenario/1
id: new_bridge
changes:
  - id: bridge
    kind: network_edit
    operations:
      - id: deck
        op: add_edge
        points: [[6.58736, 53.23043], [6.58817, 53.23086], [6.58911, 53.23136]]
        name: Kraanvogelbrug
        structure: bridge
        set: {highway: residential, max_speed_kph: 30, lanes: 1, surface: asphalt}
```

The ends of a new street join the junction or the street within 10 metres.
The report of `scenario resolve` tells where each end went. Use the scenario
as any other one:

```bash
netweevil scenario resolve examples/scenarios/new_bridge.yml \
  --dataset groningen --profile examples/profiles/car_research_v1.yml
netweevil analyze route --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --request route.json --scenario examples/scenarios/new_bridge.yml
```

With `route.json` for a trip across the canal:

```json
{"route_id": "canal",
 "origin": {"id": "a", "lon": 6.5868, "lat": 53.2298},
 "destination": {"id": "b", "lon": 6.5900, "lat": 53.2325}}
```

| Profile | Without the bridge | With the bridge |
| --- | --- | --- |
| `car_research_v1` | 263 s, 2012 m | 98 s, 814 m |
| `cycling_north_nl_2026_05` | 262 s, 1257 m | 167 s, 814 m |

Operations also split, move, reshape, reconnect and delete streets, change
attributes, and ban or allow turns. See
[Network edits](../concepts/scenarios.md#network-edits) for all of them.

## Edit with undo and history

An edit log keeps each edit with the state before it. Put the operations of
one action in a file, as a list:

```json
[{"id": "deck", "op": "add_edge", "name": "Kraanvogelbrug",
  "points": [[6.58736, 53.23043], [6.58911, 53.23136]],
  "structure": "bridge",
  "set": {"highway": "residential", "max_speed_kph": 30}}]
```

1. Add the operations to a log. The first call makes the log:

    ```bash
    netweevil edits change canal --operations bridge.json --comment "First idea" \
      --dataset groningen --profile examples/profiles/car_research_v1.yml
    ```

2. Go through the history. All commands but `history` and `show` also take
   `--dataset` and `--profile`:

    | Task | Command |
    | --- | --- |
    | Take back the last change, and put it back | `netweevil edits undo canal …`, `netweevil edits redo canal …` |
    | List all changes | `netweevil edits history canal` |
    | Name the present state | `netweevil edits name canal --name option-a …` |
    | Return to a state | `netweevil edits goto canal --state option-a …` |
    | Compare a state with the dataset | `netweevil edits compare canal …` |
    | Compare two states | `netweevil edits compare canal --from 1 --to option-a …` |

3. Use a state of the log in a scenario. Without `state` it is the newest:

    ```json
    {"schema": "netweevil.scenario/1", "id": "option_a", "changes": [
      {"kind": "network_edit", "edits": "canal", "state": "option-a"}]}
    ```

### Exchange edits with other tools

```bash
netweevil edits export canal --out canal.osc --dataset groningen \
  --profile examples/profiles/car_research_v1.yml
netweevil edits import canal_copy --file canal.osc --dataset groningen \
  --profile examples/profiles/car_research_v1.yml
```

The name of the file chooses the format: `.osc` for osmChange, `.geojson` for
GeoJSON. An import adds one entry to the log, so one undo takes it back.

### Put edits into the dataset

```bash
netweevil edits apply canal --dataset groningen \
  --profile examples/profiles/car_research_v1.yml
netweevil dataset states groningen
netweevil dataset restore groningen --state 1
```

`apply` changes the dataset for all later requests. The state before is kept,
and `dataset restore` brings it back. Compile the profiles again after a
restore (`netweevil profile compile`). The edits stay in the history of the
log: `edits goto` makes them hold again.

### Edit from a map editor

The API has one call for each action. All calls are under
`/v1/planner/edits/{id}`:

| Call | Use |
| --- | --- |
| `POST …/snap` | Nodes and streets near the cursor, in the present state |
| `POST …/changes` | One user action. `dry_run` checks it without storing |
| `POST …/undo`, `…/redo`, `…/goto`, `…/names` | History |
| `GET …/history`, `…/state`, `…/compare` | Lists for the interface. `compare?format=geojson` draws the differences |
| `GET …/file`, `POST …/file` | Change files |
| `POST …/apply` | Puts the edits into the dataset, as a job |

```bash
curl -X POST http://127.0.0.1:8080/v1/planner/edits/canal/changes \
  -H 'content-type: application/json' -d '{
    "expected_version": 1,
    "operations": [{"op": "set_edge", "edge": {"ref": "deck"},
                    "set": {"max_speed_kph": 50}}]}'
```

The answer has the new `version`, the `difference` from the state before,
and `can_undo` and `can_redo`. A mistake answers `400` with
`"code": "invalid_edit"` and the `operation_id`. To draw the edited network,
give the map tiles a scenario that uses the log:
`/v1/tiles/{z}/{x}/{y}.mvt?scenario=option_a`.

## Compare scenarios in a plan

The file `examples/scenarios/groningen_plan.yml` compares the closed bridge,
the speed limit, both together, and two other limits. It names two analyses: a
matrix between six places, and the area within ten minutes of the hospital.

1. Store the three documents:

    ```bash
    netweevil scenario save examples/scenarios/herebrug_closed.yml
    netweevil scenario save examples/scenarios/city_speed_part.yml
    netweevil scenario save examples/scenarios/groningen_plan.yml
    ```

2. Run the plan:

    ```bash
    netweevil plan run groningen_works --dataset groningen \
      --profile examples/profiles/car_research_v1.yml
    ```

    The command prints the indicators and writes one JSON file for each
    analysis. On an extract of 504,584 nodes it gave these mean travel times
    between the six places:

    | Scenario | Mean travel time | Change |
    | --- | --- | --- |
    | Baseline | 385.8 s | |
    | `herebrug_closed` | 387.2 s | +1.4 s |
    | `speed_30` | 445.0 s | +59.2 s |
    | `both` | 446.4 s | +60.6 s |
    | `limit-20` | 501.4 s | +115.6 s |
    | `limit-40` | 409.1 s | +23.3 s |

3. Run another analysis with the same plan. Each analysis command takes
   `--plan`:

    ```bash
    netweevil analyze od --dataset groningen \
      --profile examples/profiles/car_research_v1.yml \
      --pairs examples/requests/od_pairs.csv --plan groningen_works
    ```

With the API, send `plan` in place of `scenario`. `plan_options` makes the
answer smaller: `{"responses": false}` leaves out the full response of each
scenario, and `max_differences` limits the list of changed items.

## Change traffic, people and places

One scenario can hold changes for several engines. Each analysis takes its
share.

| Aim | Change |
| --- | --- |
| Half the speed around a building site | `{"kind": "traffic", "where": {"near": {"lon": 6.5705, "lat": 53.2095, "radius_m": 700}}, "factor": 0.5}` |
| 25 km/h in the morning peak | `{"kind": "traffic", "where": {"names": ["Hereweg"]}, "speed_kph": [{"days": ["weekdays"], "hours": ["07:00-09:00"], "value": 25}]}` |
| An incident from 8 to 10 | `{"kind": "traffic", "where": {"features": [7372849]}, "closed": true, "when": {"hours": ["08:00-10:00"]}}` |
| 10 % more people | `{"kind": "demand", "layer": "origins", "factor": 1.1}` |
| A new neighbourhood | `{"kind": "demand", "layer": "origins", "add": [{"id": "new", "lon": 6.58, "lat": 53.19, "weight": 400}]}` |
| A fifth of the demand moves | `{"kind": "demand", "move": [{"from": {"ids": ["north"]}, "to": {"ids": ["south"]}, "share": 0.2}]}` |
| A clinic closes | `{"kind": "places", "remove": ["clinic"]}` |
| A candidate site for location-allocation | `{"kind": "places", "layer": "candidates", "add": [{"id": "site_9", "lon": 6.56, "lat": 53.22}]}` |
| A lift is out of order | `{"kind": "indoor", "site_id": "station", "operations": [{"elements": ["lift_2"]}]}` |

Items have the form that they have in the request of the analysis. `layer` names
the list in the request, a category of an accessibility request, or a stored H3
layer. The stored layer does not change. The member `not_applicable` of the
response lists changes that found no data in the request. See
[Demand and places](../concepts/scenarios.md#demand-and-places) for the lists of
each analysis.

## Change the timetable

A `transit` change applies [timetable edits](transit-edits.md) for the
transit analyses: `transit-route`, `transit-batch`, `transit-directions`,
`transit-service-area`, and `location-allocation` with a transit mode. A
`feeds` change chooses the feeds. Street analyses leave both out.

| Aim | Change |
| --- | --- |
| The stored edit `lelylijn` in the variant `direct` | `{"kind": "transit", "edits": ["lelylijn:direct"]}` |
| A fixed version of an edit | `{"kind": "transit", "edits": ["lelylijn@3"]}` |
| An edit written in place | `{"kind": "transit", "edits": [{"edit": {"base": {"feed_ids": ["gtfs_nl"]}, "changes": [...]}}]}` |
| A scenario of the GTFS editor | `{"kind": "transit", "document": "tram"}` |
| Another fare model | `{"kind": "transit", "fares": {"fare_model": {...}}}` |
| A saved feed set | `{"kind": "feeds", "feed_set": "north"}` |
| One more feed | `{"kind": "feeds", "add": ["flixbus"]}` |

The result of a transit request with a scenario is the result of the same
request with the edits in `edits`. With `modes.street_access: network`, the
walks to and from the stops use the streets of the scenario. A feed with
routed transfers gets the transfers of the changed streets.

```bash
netweevil transit edit save examples/transit-edits/lelylijn.json
curl -s localhost:8080/v1/transit-route -H 'content-type: application/json' -d '{
  "feed_id": "gtfs_nl",
  "request": {"route_id": "r1",
    "origin": {"id": "a", "lon": 6.5646, "lat": 53.2107},
    "destination": {"id": "b", "lon": 5.4731, "lat": 52.508},
    "time": {"datetime": "2026-12-14T07:30:00"}},
  "scenario": {"id": "direct", "changes": [{"kind": "transit", "edits": ["lelylijn:direct"]}]}
}'
```

In the CLI, `analyze transit-route` and `analyze transit-batch` take
`--scenario` and `--plan`. They need `--street-dataset` and
`--street-profile`, because the scenario runs on a street network:

```bash
netweevil analyze transit-batch --feed gtfs_nl --requests journeys.json \
  --street-dataset groningen --street-profile examples/profiles/pedestrian_research_v1.yml \
  --plan examples/scenarios/lelylijn_plan.json --out lelylijn.json
```

A plan with a timetable change gets three more indicators: `vehicles_needed`,
`service_km` and `vehicle_hours`. They count the routes that any scenario
changes, on the date of the request. Fares are indicators by currency.

### Example: the Lelylijn

`examples/scenarios/lelylijn_plan.json` compares the two alignments of the
Lelylijn, three headways of bus line 1 in Groningen, and the direct alignment
with a closed Herebrug. Sweeps make the scenarios: `variant` and
`headway_min` take the parameters `${alignment}` and `${headway}`.

```bash
netweevil transit import gtfs-nl.zip --name gtfs_nl --service-start 2026-12-14 --service-days 2
netweevil transit edit save examples/transit-edits/lelylijn.json
netweevil scenario save examples/scenarios/herebrug_closed.yml
netweevil plan run examples/scenarios/lelylijn_plan.json --dataset groningen \
  --profile examples/profiles/pedestrian_research_v1.yml --transit-feed gtfs_nl \
  --report lelylijn.html
```

The national feed used for this run contained 56,667 stops and 135,769 trips
over 14–15 December 2026. All five journeys were reachable on the morning
of 14 December. The Groningen–Lelystad request allows three hours because
the baseline includes a replacement bus from Zwolle.

| Scenario | Groningen to Lelystad (min) | Mean of five journeys (min) | Vehicles needed |
| --- | ---: | ---: | ---: |
| Baseline | 141.0 | 62.8 | 9 |
| Via Heerenveen | 77.4 | 40.0 | 13 |
| Direct | 77.3 | 40.0 | 13 |
| Direct with Herebrug closed | 77.3 | 40.0 | 13 |
| Line 1 every 5 minutes | 141.0 | 62.8 | 26 |
| Line 1 every 10 minutes | 141.0 | 62.8 | 14 |
| Line 1 every 15 minutes | 141.0 | 62.8 | 10 |

Vehicle counts cover the routes changed by any scenario. None of the five
baseline journeys used line 1, and changing its frequency did not improve
their arrival times. These figures depend on this timetable and the assumed
railway speeds and stops. The example does not model changes in demand.

## Make a report

The file `examples/scenarios/groningen_report_plan.yml` holds two scenarios and
three analyses: a route, a catchment with people, and a matrix with people and
places. It needs no stored documents.

1. Run the plan with a report and exports:

    ```bash
    netweevil plan run examples/scenarios/groningen_report_plan.yml \
      --dataset groningen --profile examples/profiles/car_research_v1.yml \
      --report report.html --out results --export gpkg --export csv
    ```

2. Open `report.html` in a browser. It has the indicators, charts, maps of the
   differences, the changes of each scenario, and what you need to run the plan
   again.

3. Make another file from a result later. This needs no dataset:

    ```bash
    netweevil plan report results/route.json results/travel_times.json --out short.html
    netweevil plan export results/travel_times.json --out indicators.csv --table indicators
    ```

The extension of `--out` selects the format: `.geojson`, `.gpkg`, `.csv`,
`.parquet`, `.arrow` or `.html`. A result lists at most 1000 differences for each
scenario. `--max-differences` of `plan run` changes this.

The weights in the request give the indicators of people: `weight` and `groups`
on origins, `weight` on destinations, `trips` on OD pairs, and `population` next
to the `request` of a service area. See
[Indicators](../concepts/scenarios.md#indicators).

### A report with a simulation

The file `examples/scenarios/groningen_simulation_plan.yml` adds a simulation
of the evening peak to a route, a catchment and a matrix. Each analysis has a
`label`; the report shows it as the title of the analysis.

```yaml
- id: evening_peak
  label: Evening peak, trips out of the south of the city
  analysis: simulation/run
  request:
    seeds: 3
    simulation: {...}
```

1. Run it like the plan above:

    ```bash
    netweevil plan run examples/scenarios/groningen_simulation_plan.yml \
      --dataset groningen --profile examples/profiles/car_research_v1.yml \
      --report report.html --out results --export gpkg
    ```

2. The simulation has the same parts in the report and the exports as the
   other analyses: indicators of travel time, delay, vehicle kilometres,
   speed on the links and emissions; a table of the spread over the seeds with
   a 95 % interval and a p-value for each change; and a map of the links with
   the largest change in traffic. New streets of a scenario are on the map
   with their own geometry.

3. In the exports, the differences have a column `list`: `difference` for the
   agents and `edges` for the links. The indicators table has the columns of
   the spread (`seeds`, `change_sd`, `change_low_95`, `change_high_95`,
   `p_value`, `significant`) when the plan ran more than one seed.

## Run a long plan as a job

```bash
curl -X POST http://127.0.0.1:8080/v1/plans/run \
  -H 'content-type: application/json' -d '{"plan": "groningen_works"}'
```

The answer has a `job_id`. `GET /v1/workspace/jobs/{job_id}` shows the
progress for each scenario. `DELETE /v1/workspace/jobs/{job_id}` cancels the
job. The result of the job names a `run_id`;
`GET /v1/plans/runs/{run_id}/{analysis_id}` returns the result of an analysis.

| Request | Answer |
| --- | --- |
| `GET /v1/plans/runs/{run_id}` | The analyses of the run |
| `GET /v1/plans/runs/{run_id}?format=html` | One report of all analyses |
| `GET /v1/plans/runs/{run_id}/{analysis_id}?format=gpkg` | An export: `geojson`, `gpkg`, `csv`, `parquet` or `arrow` |
| `…?format=csv&table=indicators` | The indicators in place of the differences |

Each result has a member `rerun`. Without its member `base`, it is a body of
`POST /v1/plans/run` that gives the same result on the same dataset.

The first answer also has the `run_id`. `GET /v1/plans/runs/{run_id}` lists
the simulations that have finished while the others run. A job that was
cancelled, or that stopped with the service, goes on from there:

```bash
curl -X POST http://127.0.0.1:8080/v1/plans/run \
  -H 'content-type: application/json' -d '{"resume": "<run_id>"}'
netweevil plan run --resume <run_id> --dataset groningen \
  --profile examples/profiles/car_research_v1.yml
```

## Change signals and speeds, and simulate

The file `examples/scenarios/signal_speed_plan.yml` compares four scenarios
inside the ring road of Groningen: a speed limit of 30 km/h, longer signal
cycles with priority for buses, both together, and 20 percent more trips. Its
two analyses are a matrix and a simulation of the peak with three seeds. The
signal scenario is:

```yaml
- id: signals
  label: Longer cycles, and priority for buses
  changes:
    - id: cycles
      kind: signals
      where: {area: *city}
      plan: {cycle_s: 90, green_share: 0.45}
      priority: {modes: [bus], early_green_s: 10, extension_s: 10}
```

1. Run the plan:

    ```bash
    netweevil plan run examples/scenarios/signal_speed_plan.yml \
      --dataset groningen --profile examples/profiles/car_research_v1.yml
    ```

2. Read the output. The same agents run in every scenario, so that the change
   is the effect of the scenario and not of the draws. With several seeds, each
   figure has a 95 % interval and a p-value:

    ```text
    mean_delay_s [s]: baseline 171.63, speed_30 +16.54, signals +13.35, both +34.37, growth +3.71
    mean_delay_s over 3 seeds, scenario 'signals': +13.35, 95% from +7.16 to +19.55, p = 0.011
    ```

3. Look at the streets. In the result file, `edges` of each scenario lists the
   links with the largest change in traffic, and `difference` lists the agents.

Other uses of `signals`:

```yaml
# Take the signals away at one junction.
- {kind: signals, where: {near: {lon: 6.5820, lat: 53.2160, radius_m: 30}}, remove: true}
# Make roundabouts of the junctions of car streets there.
- {kind: signals, where: {near: {lon: 6.5820, lat: 53.2160, radius_m: 30}, modes: [car]}, control: roundabout}
# A plan with two phases: the main road, then all others.
- kind: signals
  where: {near: {lon: 6.5820, lat: 53.2160, radius_m: 30}, modes: [car]}
  control: signals
  plan:
    phases:
      - {green_s: 40, clearance_s: 4, approaches: {road_class: [primary, secondary]}}
      - {green_s: 20, clearance_s: 4}
```

Signals also work at a junction that the scenario builds. Give the operation
an `id`, and name it in the `signals` change:

```yaml
- kind: network_edit
  operations:
    - {id: cut, op: split_edge, edge: {lon: 6.5820, lat: 53.2160}, share: 0.5}
    - {id: road, op: add_edge, points: [{ref: cut}, [6.5835, 53.2150]], set: {highway: residential}}
- kind: signals
  where: {nodes: [cut]}
  control: signals
```

A simulation of this scenario uses the new street and stops at the signal. A
street that the scenario removes has no traffic. In `edges`, the links of new
streets are `gained` and those of removed streets are `lost`.

[Scenarios and plans](../concepts/scenarios.md#signals-and-junction-control)
describes the members and how routing and the simulation use them. To run one
simulation document on a scenario or a plan, see
[Simulation](simulation.md#run-scenarios-and-seeds).

## Limit a change in time

`when` limits a change to dates, days and hours:

```json
{"kind": "close", "where": {"names": ["Herebrug"]},
 "when": {"from": "2026-05-04", "until": "2026-05-15",
          "days": ["weekdays"], "hours": ["07:00-09:00"]}}
```

- A request with a `departure_time` follows the limits during the trip.
- `"at": "2026-05-04T08:00:00"` in the scenario fixes one moment for any
  request. This is faster, and works for each kind of change.
- A request without a time leaves the change out and lists it under
  `inactive`.

A plan with `phases` compares the stages of a building project: each phase is
a scenario at a date.

## Share and update documents

| Task | Command |
| --- | --- |
| List the stored documents | `netweevil scenario list` |
| Write a plan and all it uses to one file | `netweevil scenario export groningen_works --kind plan --out works.json` |
| Store the documents of such a file | `netweevil scenario import works.json` |
| Compare a document with an updated dataset | `netweevil scenario check groningen_works --kind plan --dataset … --profile …` |
| Follow edge ids to the updated dataset | add `--migrate` |
| Store only if nobody saved in between | `netweevil scenario save … --expected-version 3` |

`netweevil dataset update` checks the stored documents that were made on the
dataset and names the changes that do not match any more. `--migrate-scenarios`
stores new versions of the documents that name edges by id. Restoring a
dataset state, `edits apply` and `dataset compact` give the same check; the
answer of the job has it in `planner`.

A document that names edges or nodes by id and was made on another build of
the dataset does not run. The answer is `409` with the name of the document
and the command that moves it. A document from another build that names no
ids runs, and the answer names it under `warnings`.

Select streets by name, feature id or area when you can. Edge ids change with
each import. `--kind edits` does the same for edit logs. A document that uses them needs `--dataset` and `--profile` when
you store it, so that `check --migrate` can find the edges again.

## Open older documents

`netweevil scenario convert` makes a planner document from a street overlay, a
`scenario-batch` request, an `experiment` study, simulation documents or a
scenario of the GTFS editor. The older commands and endpoints still work. A
GTFS editor scenario becomes a scenario with one `transit` change that holds
it as a timetable edit.

```bash
netweevil scenario convert batch.json --profile-id car_research_v1 --out plan.json
netweevil plan run plan.json --dataset groningen \
  --profile examples/profiles/car_research_v1.yml
```

With simulation documents, the first is the baseline. Each `--variant` becomes
a scenario that holds only the differences:

```bash
netweevil scenario convert base.yml --variant more_cars.yml --out plan.json
```

## Limits

- Routed links between feeds (`transit links build`) keep the streets of the
  dataset in a scenario. Transfers inside a feed, access and egress use the
  scenario streets.
- Requests that do not take a scenario answer `501` with the code
  `not_supported_yet`. The same holds for a street analysis with a change of
  another kind.
- `edits apply` and osmChange files need a dataset that was imported from OSM
  data. Costs on a street have no place in OSM data.
- Edge ids of new streets change with each edit. Name a street by the `id` of
  its operation.
- A fleet that `spawn_fleet` adds to a simulation of a scenario must use a
  profile that the fleets of the request already use.
- With traffic data, a higher speed limit does not change a measured speed. Use
  a `traffic` change for the speed that you expect. See
  [Traffic](../concepts/scenarios.md#traffic).
- `analyze route-batch` takes `--scenario`, not `--plan`. Its routes are
  separate requests, each with its own options, and a plan compares one
  response for each analysis. Use `analyze od --plan` for many routes with the
  same options, or a plan with one `route` analysis for each request.
- `analyze location-allocation` uses `--network-scenario`. Its `--scenario`
  names a demand scenario.
- A scenario builds its network before the first request. To close a bridge
  and route again at once, or to close each bridge of a route in turn, use
  the closures of [Heavy transport](heavy-transport.md#close-roads). They need
  no scenario and no build.

## Related pages

- [Scenarios and plans](../concepts/scenarios.md).
- [Batch analysis](batch-analysis.md#run-a-scenario-batch).
- [Time-dependent routing](multilayer-temporal-routing.md).
