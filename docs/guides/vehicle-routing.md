# Vehicle routing

Vehicle routing assigns jobs to the vehicles of a fleet and puts the stops
of each route in order. A job is a delivery or a pickup at a position. A
shipment is a pickup at one position and a delivery at another by the same
vehicle.

`POST /v1/vrp` and `netweevil analyze vrp` use the same solver. The solver
supports:

- capacities in several load dimensions;
- time windows, service times and release times;
- skills, and jobs that only some vehicle types can serve;
- shifts, a maximum route duration, overtime and breaks;
- several depots, a different end depot and open routes;
- reloads at depots (multi-trip routes);
- optional jobs with prizes, and groups of jobs of which one is served;
- a mixed fleet with a street profile and a cost model for each vehicle
  type.

For one vehicle and one visiting order, use
[trip optimization](trip-optimization.md).

## Prerequisites

- An imported dataset and a compiled profile for each profile the fleet
  uses.
- For HTTP requests: a running API that loads the profiles.

## Plan routes

=== "CLI"

    ```bash
    cargo run -p netweevil-cli -- analyze vrp \
      --dataset groningen \
      --profile examples/profiles/car_research_v1.yml \
      --request examples/requests/vrp_groningen.json \
      --out .netweevil/runs/vrp.geojson
    ```

    The extension of `--out` selects the format: `.json`, `.geojson`,
    `.csv` or `.sol`. `--output-format` selects it by name.

=== "HTTP"

    The body is `{"request": ...}`. Add `?format=geojson` for GeoJSON.

    ```bash
    curl -X POST 'http://127.0.0.1:8080/v1/vrp' \
      -H 'Content-Type: application/json' \
      --data @examples/api/vrp.json
    ```

    Add `"async": true` to the body to run the request as a job. The
    response then has a `job_id`. `GET /v1/workspace/jobs/{job_id}` reports
    the iterations and the best cost while the search runs, and has the
    response body in `result` when the job is done.

    Add `"exports": ["geojson", "csv", "vroom", "sol"]` to the body to get
    other formats of the same plan in the JSON response. The response then
    has an `exports` object with one member for each name. Use it with
    `async`, because a job result has one format.

`examples/requests/vrp_fixture.json` is a request of three jobs on a short
street. The tests of the CLI run it.

## How the service builds the problem

1. The service collects the distinct positions of depots, listed vehicles,
   jobs and shipments.
2. For each street profile and cost model that a vehicle type uses, the
   service builds a travel time matrix, a distance matrix and, with a cost
   model, a money matrix over these positions. The values are those of
   `/v1/matrix` with the same profile and cost model. Vehicle types with
   the same profile and cost model share the matrices.
3. The solver searches for routes of low cost. `objective.minimize` sets
   the cost of a leg.
4. The result reports each route with the times, loads, distance and money
   at each stop.

A request can have at most 12,000 distinct positions.

## Request fields

| Field | Default | Meaning |
| --- | --- | --- |
| `analysis_id` | none | Identifier of the result |
| `fleet` | required | Depots, vehicle types and vehicles. See [Fleet](#fleet) |
| `jobs[]` | none | See [Jobs](#jobs) |
| `shipments[]` | none | See [Shipments](#shipments) |
| `job_layers[]` | none | Jobs from H3 cell layers. See [Jobs from cell layers](#jobs-from-cell-layers) |
| `objective` | `{minimize: time}` | See [Objective](#objective) |
| `departure_time` | none | The instant that is second 0 of the plan (RFC 3339). See [Traffic](#traffic) |
| `traffic_slices_s` | none | Later instants at which travel times are read again |
| `snap_max_distance_m` | profile default | Largest distance from a position to the network |
| `options` | defaults | See [Search options](#search-options) |
| `initial_solution[]` | none | `{vehicle, stops[]}` routes to start the search from |
| `output.geometry` | `false` | Routes every leg again and gives each route a `geometry` |
| `output.max_geometry_legs` | 20000 | Beyond this number of legs the geometry is left out |

All times are seconds on one clock. With `departure_time`, second 0 is that
instant. Without it, choose a zero, for example midnight. A window is
`{earliest_s, latest_s?}`. A vehicle that arrives early waits. Service must
start by `latest_s`.

### Fleet

A fleet has `depots`, `vehicle_types` and `vehicles`.

A depot is `{id, lon, lat, time_window?, service_s?}`. `service_s` is the
time of one reload at the depot.

`vehicles` lists vehicles at their positions:
`{id, lon, lat, vehicle_type?}`. Each one starts where it stands. This is
the shape of the vehicles of [ride dispatch](h3-cells.md).

A vehicle type has these fields:

| Field | Default | Meaning |
| --- | --- | --- |
| `type_id` | required | Name of the type |
| `count` | 1, or 0 when `vehicles` lists the type | Vehicles of the type that start at `depot` |
| `profile_id` | default profile | Street profile of the type |
| `cost_model` | none | Routes the legs under this [cost model](cost-models.md) and gives each route its money |
| `depot` | none | Depot where the counted vehicles start and end |
| `end_depot` | `depot` | Another depot to end at |
| `open_end` | `false` | The route ends at its last stop |
| `capacity` | no limit | One value for each load dimension. A list that is shorter than the loads of the jobs has capacity 0 in the other dimensions |
| `fixed_cost` | 0 | Cost of using one vehicle |
| `cost_per_hour` | 0 | Cost of one hour of route duration |
| `shift` | none | Window in which the route runs |
| `latest_start_s` | none | Latest departure from the depot |
| `max_duration_s` | none | Longest route duration |
| `max_overtime_s`, `overtime_cost_per_hour` | 0 | Time allowed after the shift, and its cost |
| `max_distance_m` | none | Longest route. Needs `minimize: distance` |
| `max_stops` | none | Most stops of a route |
| `skills` | none | Skills of the vehicles |
| `breaks[]` | none | `{earliest_s, latest_s, duration_s}` |
| `reload_depots` | none | Depots where a vehicle can reload and start another trip |
| `max_reloads` | no limit | Most reloads of a route |
| `initial_load` | none | Load on board at the start |

`fixed_cost`, `cost_per_hour`, `overtime_cost_per_hour`, prizes and
`lateness_cost` are in the unit of the objective. The result states the
unit in `objective.unit`.

Keep a fleet in its own file to use it again. `analyze vrp --fleet FILE`
replaces the fleet of the request with the file.
`h3 dispatch --fleet FILE` takes the `vehicles` of the same file. A
[simulation](simulation.md) fleet has its own file format. Use the same
`type_id` names in both files so that results can be compared by vehicle
type.

### Jobs

| Field | Default | Meaning |
| --- | --- | --- |
| `id`, `lon`, `lat` | required | Name and position |
| `delivery` | none | Amounts brought from the depot, one for each load dimension |
| `pickup` | none | Amounts taken back to the depot |
| `service_s` | 0 | Service time |
| `time_windows[]` | none | Service starts in one of the windows |
| `release_s` | 0 | The vehicle leaves the depot no earlier than this |
| `required` | `true` | A job that is not required is served when its `prize` is more than its cost |
| `prize` | 0 | Value of serving a job that is not required |
| `group` | none | Exactly one job of the jobs with the same group is served |
| `skills` | none | Skills the vehicle must have |
| `vehicle_types` | all | Types that can serve the job |
| `soft_latest_s`, `lateness_cost` | none, 0 | Service after `soft_latest_s` costs `lateness_cost` for each second |

`analyze vrp --jobs FILE` reads jobs from a CSV file or from GeoJSON points.
The columns or properties are `lon`, `lat`, `id`, `delivery`, `pickup`,
`service_s`, `earliest_s`, `latest_s`, `prize` and `group`.

### Shipments

A shipment is `{id, pickup, delivery, amount?, required?, prize?, skills?,
vehicle_types?}`. `pickup` and `delivery` are
`{lon, lat, service_s?, time_windows?}`. One vehicle does the pickup and
then the delivery.

### Jobs from cell layers

`job_layers` makes one job for each cell of a stored
[H3 cell layer](h3-cells.md). The job is at the centre of the cell.

| Field | Default | Meaning |
| --- | --- | --- |
| `layer_id` | required | The stored layer |
| `column` | none | Column with the amount to deliver. Without it each cell is one job with no amount |
| `pickup_column` | none | Column with the amount to pick up |
| `dimension` | 0 | Load dimension of the amounts |
| `max_amount` | none | A cell with more than this becomes several jobs `<cell>#1`, `<cell>#2`, ... |
| `service_s`, `service_s_per_unit` | 0 | Service time of a job and of each unit of its amount |
| `time_windows`, `required`, `skills` | as for a job | Apply to every job of the layer |
| `prize_per_unit` | 0 | Prize of a job that is not required, for each unit |
| `id_prefix` | empty | Goes before the cell index in the job id |

Cells with an amount of zero make no job. A request can make at most
200,000 jobs from layers.

`store_layer` (HTTP) or `--store-layer` (CLI) stores the plan as a cell
layer. The layer has one row for each cell with a job, and the columns
`amount`, `served`, `unserved`, `route`, `sequence` and `arrival_s`.

### Objective

| `minimize` | Cost of a leg | Needs |
| --- | --- | --- |
| `time` | Travel time in seconds | - |
| `distance` | Distance in metres | - |
| `money` | Money of the cost model | A `cost_model` on every vehicle type |
| `generalized` | Travel time plus money at the value of time, in seconds | A `cost_model` on every vehicle type |
| `cost` | The routing objective of the profile or cost model | - |

With `money` and `generalized`, the start fee of the cost model is charged
once for each vehicle that is used. `value_of_time_per_hour` replaces the
value of time of the cost model for `generalized`. `makespan_cost` adds a
cost for each second of the longest route.

Routes report `distance_m`, `duration_s` and, with a cost model, `money`
under every objective.

### Search options

| Field | Default | Meaning |
| --- | --- | --- |
| `time_limit_s` | none | Wall time of the search |
| `max_iterations` | none | Iterations for each thread |
| `max_iterations_without_improvement` | none | Stops when no thread improved for this long |
| `threads` | processors, at most 16 | Search threads |
| `seed` | 0 | Seed of the search |
| `target_cost` | none | Stops at this cost |

The search stops at the first limit it reaches. Without a limit it runs for
a default number of iterations. A search without `time_limit_s` gives the
same plan for the same request. `stats.deterministic` reports this.

## Result

| Field | Meaning |
| --- | --- |
| `feasible` | `false` when a required job or shipment is unassigned |
| `summary` | Totals: routes, distance, duration, travel time, service, waiting, money, cost |
| `routes[]` | One entry for each vehicle that is used |
| `routes[].stops[]` | The timetable. See below |
| `routes[].geometry` | `[lon, lat]` positions, with `output.geometry` |
| `unassigned[]` | `{type, id, index, location, reason}` |
| `matrices[]` | Profile, cost model, traffic, size and build time of each set of matrices |
| `stats` | Iterations, threads, time and why the search stopped |
| `timings` | Milliseconds for the matrices, the search and the geometry |
| `warnings[]` | Parts of the request that were not applied |

A stop has `type` (`start`, `job`, `pickup`, `delivery`, `reload`, `break`
or `end`), `id`, `location`, `arrival_s`, `start_s`, `departure_s`,
`waiting_s`, `service_s`, `load` (on board when the vehicle leaves), and
`distance_m`, `travel_time_s` and `money` of the route up to the stop.

The reasons for an unassigned job are `no_compatible_vehicle`, `capacity`,
`time`, `distance`, `unreachable` (no way to or from the position),
`not_profitable` (an optional job that costs more than its prize),
`group_alternative` (another job of the group is served) and
`group_unserved`.

## Formats

Input, by `--input-format` or by the content of the HTTP body:

| Format | CLI | HTTP |
| --- | --- | --- |
| NetWeevil request (`.json`, `.yml`) | `--input-format netweevil` | `{"request": ...}` |
| VROOM problem (`.json`) | `--input-format vroom` | `{"vroom": ...}` or the problem itself as the body |
| VRPLIB / TSPLIB instance (`.vrp`) | `--input-format vrplib` | - |
| Solomon instance (`.txt`) | `--input-format solomon` | - |

The CLI tells the format from the file when `--input-format` is `auto`.

Output, by `--output-format` or `?format=`:

| Format | Content |
| --- | --- |
| `json` | The full result |
| `vroom` | A VROOM solution: `code`, `summary`, `unassigned`, `routes` with `steps` |
| `geojson` | A line for each route, a point for each stop and for each unassigned job. The property `feature_type` is `route`, `stop` or `unassigned` |
| `csv` | One row for each stop, then one row for each unassigned job |
| `sol` | A CVRPLIB solution: `Route #n: ...` lines and a `Cost` line |

`analyze vrp --export-problem FILE` also writes the problem that was
solved, with its matrices, as a VRPLIB instance (`.vrp`) or a Solomon
instance (`.txt`). A VRPLIB or Solomon file cannot state every part of a
problem. The command prints a warning for each part that the file does not
state.

### VROOM problems

A VROOM problem runs on the street network. The `profile` of a vehicle
names a loaded profile. A name that is not loaded uses the default profile,
and the result has a warning. A problem with custom `matrices` uses them.

```bash
curl -X POST 'http://127.0.0.1:8080/v1/vrp' \
  -H 'Content-Type: application/json' \
  --data @examples/api/vrp_vroom.json
```

The response to a bare VROOM problem is a VROOM solution. `options.g`
asks for route geometry as an encoded polyline. To give search options,
wrap the problem: `{"vroom": {...}, "options": {"time_limit_s": 5}}`.

These parts of a VROOM problem are not applied: `max_travel_time`,
`steps`, `max_load` on breaks, and `max_distance` when the cost is travel
time. `setup` is added to the service time of every job. The `warnings` of
the result name each part of the problem that was not applied.

### Benchmark instances

A VRPLIB or Solomon instance has its own distances and needs no dataset:

```bash
cargo run --release -p netweevil-cli -- analyze vrp \
  --request X-n101-k25.vrp --round nearest \
  --time-limit 10 --out X-n101-k25.sol
```

`--round` sets how coordinates become distances: `exact`, `nearest` (the
CVRPLIB convention for the X instances) or `dimacs` (truncated to one
decimal, for Solomon and Gehring-Homberger instances).
`--initial-solution` starts the search from a `.sol` file, a CSV of stops
or a VROOM solution.

## Traffic

With `departure_time`, the API uses the travel times of the
[traffic](traffic.md) at that instant, when the workspace has traffic for
the profile. `matrices[].traffic` names the traffic set. The same travel
times apply to every leg of the plan, at any time of the day.

`traffic_slices_s` lists later instants in seconds after `departure_time`.
For each instant that falls in another traffic period, the service builds
one more travel time matrix. A leg then uses the travel times of the period
in which it starts. Each slice costs one more matrix build.

Distances and money are those of the departure time in every slice.

The CLI loads no traffic. It uses the travel times of the profile and
reports a warning when the request has `departure_time`.

## Limits

- `max_distance_m` needs `minimize: distance`. Under another objective the
  request is refused.
- Travel times do not change during a leg. Traffic applies by departure
  period only.
- Route geometry is one street route for each leg. With traffic slices the
  geometry is that of the departure time.
- A simulation fleet and a vehicle routing fleet are separate files. They
  share the `type_id` names only.

## Compare with PyVRP

`scripts/benchmark_vrp_pyvrp.py` runs the solver and PyVRP on standard
instances (CVRP X, Solomon, Gehring-Homberger and multi-trip instances) for
the same wall time and several seeds. It reports the gap of each solver to
the best-known cost for each instance. Run it on an idle machine:

```bash
scripts/benchmark_vrp_pyvrp.py --time 30 --seeds 1 2 3 --out vrp-bench.md
```

The script makes a Python environment with `uv`, downloads the instances
to `datasets/vrp-bench` and builds the solver in release mode.
