# Agent-based traffic simulation

The simulation moves fleets of agents over the directed edge graph of a
dataset. Each fleet uses one compiled profile. The engine is a mesoscopic
queue model:

- Each edge has a storage capacity (the PCU that fit on it) and an outflow
  capacity (PCU per second).
- Speeds drop with density (Greenshields or BPR).
- With `no_collision`, full downstream edges block transitions (spillback).
- Edges with traffic signals gate their outflow on a fixed cycle.
- Agents in a jam can reroute with live congested costs.

A run is deterministic for a given scenario, dataset, profiles and seed. The
CLI, the API and the QGIS plugin use the same scenario schema.

```mermaid
flowchart TD
    A[Scenario file] --> B[Sample origins, destinations and departures<br/>from the seed]
    B --> C[Route the next departure window]
    C --> D[Tick: move agents along edges]
    D --> E[Update density, speeds, queues and signals]
    E --> F{Agent in a jam?}
    F -->|yes, within reroute budget| G[Reroute with congested costs]
    F -->|no| H[Record frames and edge statistics]
    G --> H
    H --> I{All arrived or duration reached?}
    I -->|no| C
    I -->|yes| J[Write result, busy segments, congestion<br/>and optional temporal GeoJSON]
```

The engine plans all agents at the start, but it routes them in windows of
departures ahead of the clock. Thus the simulation starts at once.

## Engines

`time.engine` selects one of two engines. Both use the same scenario, the
same capacities and the same signals.

| Engine | How it moves agents | Use it for |
| --- | --- | --- |
| `tick` (default) | Moves each active agent on each tick of `tick_s` | Small runs, and results equal to earlier versions |
| `queue` | Processes events on links. A link is the chain of edges between two junctions | Large runs, link results, emissions, assignment |

The queue engine gives a vehicle its running time when it enters a link.
The time comes from the density on the link (Greenshields or BPR). At the
link end the vehicle waits in a first-in-first-out queue for three
conditions: the signal is green, the outflow headway of the link has
passed, and the next link has space. A vehicle that waits longer than
`traffic.stuck_time_s` for space moves on, so that a ring of full links
cannot stop for good.

The two engines do not give the same travel times. The tick engine counts
each vehicle in the density of its own edge and lets at most one vehicle
per tick leave a short edge. On networks with many short edges this slows
vehicles that drive alone. The queue engine measures density per link and
applies the outflow headway only between vehicles. On a grid of 100 m
edges the two engines agree within 15% (a test checks it). On the Groningen
import, 30 cars that drive alone have a mean delay of 879 s with the tick
engine and 131 s with the queue engine, on trips of 34 km.

These options need the queue engine: `time.warmup_s`, `assignment`, fixed
routes of `demand.trips`, `output.link_intervals`, `output.emissions`,
`output.store_frames: false`, and the `traffic` fields
`reroute_interval_s`, `stuck_time_s`, `congestion_aware_departures` and
`route_perturbation`.

## Prerequisites

- An imported dataset.
- A compiled profile for each fleet. Each fleet's `profile_id` must match a
  profile that you pass to the CLI or that the API loads.

## Run a simulation

=== "CLI"

    1. Validate the scenario:

        ```bash
        cargo run -p netweevil-cli -- simulate validate \
          examples/requests/simulation_scenario.yml
        ```

    2. Compile each profile that the fleets use.
    3. Run the scenario:

        ```bash
        cargo run -p netweevil-cli -- simulate run \
          examples/requests/simulation_scenario.yml \
          --dataset groningen_2026_05 \
          --profile examples/profiles/car_research_v1.yml \
          --profile examples/profiles/cycling_north_nl_2026_05.yml \
          --temporal-geojson \
          --out-dir .netweevil/runs
        ```

=== "HTTP"

    1. Start the API with the profiles of the fleets.
    2. Send `{"scenario": <scenario document as JSON>}` to
       `POST /v1/simulation`. The response has the `simulation_id` and the
       status.
    3. Watch the run with the frame, edge and status endpoints, or in the
       QGIS plugin's Simulation tab.

| Flag | Default | Meaning |
| --- | --- | --- |
| `<SCENARIO>` | required | Scenario file (YAML, TOML or JSON) |
| `--dataset` | required | Dataset id |
| `--profile` | none | Profile files. Repeat for each fleet profile |
| `--out-dir` | `.netweevil/runs` | Output directory |
| `--temporal-geojson` | off | Also writes a temporal GeoJSON of agent frames for the QGIS temporal controller |
| `--min-traversals` | 1 | Smallest number of traversals for an edge in the busy-segments output |
| `--engine` | from the scenario | `tick` or `queue`. Replaces `time.engine` |
| `--trips` | none | Trips that replace the demand of a fleet: CSV, MATSim plans, or a SUMO route or trip file |
| `--keep-routes` | off | Keeps the routes of the trip file (queue engine). Without the flag the engine routes each trip |
| `--od-matrix` | none | OD matrix CSV that replaces the demand of a fleet |
| `--demand-fleet` | first fleet | Fleet that takes `--trips` or `--od-matrix` |
| `--counts` | none | Observed link counts to compare the run with |
| `--export` | none | An export file. Repeat for each format. See [Exports](#exports) |
| `--crs` | `utm` | Coordinates of MATSim files: `utm`, `wgs84` or the EPSG code of a UTM zone |
| `--export-interval-s` | 900 | Interval of the counts, SUMO edge data and traffic exports |
| `--timezone` | `UTC` | Time zone of the traffic export |
| `--summary-only` | off | Writes the result without trajectories and frames |

### Output files

For a scenario with id `<id>`, the CLI writes these files to the output
directory:

| File | Contents |
| --- | --- |
| `simulation-<id>-result.json` | Compact JSON result |
| `simulation-<id>-busy-segments.geojson` | Busy segments |
| `simulation-<id>-congestion.geojson` | Congestion |
| `simulation-<id>-temporal.geojson` | Agent frames, with `--temporal-geojson` |

The CLI also writes a run manifest. See
[Reports and experiments](reports-and-experiments.md).

## Scenario document

`examples/requests/simulation_scenario.yml` dispatches 600 cars and 300
bicycles over 30 simulated minutes. It has a slow zone in the city center and
standing background traffic in an area of the ring road.

### `scenario`

| Field | Default | Meaning |
| --- | --- | --- |
| `id` | required | Scenario id |
| `label`, `description` | empty | Text |
| `seed` | 1 | Random seed. The same seed gives an identical run |

### `time`

| Field | Default | Meaning |
| --- | --- | --- |
| `duration_s` | 3600 | Simulated horizon in seconds |
| `tick_s` | 1.0 | Engine tick. A smaller tick gives finer movement and a slower run. The queue engine does not use it |
| `stop_when_all_arrived` | `true` | Ends the run when all agents arrive |
| `engine` | `tick` | `tick` or `queue`. See [Engines](#engines) |
| `warmup_s` | 0 | Queue engine. Agents that depart before this time load the network but do not count in the summaries, the link results and the emissions |

### `fleets[]`

| Field | Meaning |
| --- | --- |
| `fleet_id` | Fleet id |
| `profile_id` | Compiled profile. The travel mode comes from the profile |
| `agent_count` | Number of agents with sampled endpoints. Default 0. Trips and OD matrix trips come on top |
| `demand` | Origins, destinations, explicit OD pairs, trips or an OD matrix |
| `departures` | Departure time distribution |
| `behavior` | Agent behavior |
| `speed` | Speed and acceleration |
| `vehicle_types` | Vehicle classes of the fleet. See [Vehicle types](#vehicle-types) |
| `ride_hailing` | Makes the fleet a ride-hailing service. See [Ride-hailing fleets](#ride-hailing-fleets) |

`demand.origins` and `demand.destinations` take a `kind`:

| `kind` | Fields | Meaning |
| --- | --- | --- |
| `random_bounds` (default) | none | Uniform inside the dataset extent |
| `random_bbox` | `bbox: [min_lon, min_lat, max_lon, max_lat]` | Uniform inside a box |
| `random_polygon` | `polygon` | Uniform inside a WGS84 outer ring |
| `points` | `points: [{lon, lat, weight?, label?}]` | Weighted choice from fixed points |
| `zones` | `zone_ids` | Inside named `spawn` or `attract` zones, weighted |
| `cells` | `cells: [{cell, weight?}]` | Weighted choice of an [H3 cell](h3-cells.md), then uniform inside the cell |
| `cell_layer` | `layer_id`, `column` | The cells and weights of one column of a stored [cell layer](h3-cells.md#cell-layers) |

With `cells`, the weights are a distribution, for example the population of
each cell for origins and the number of jobs for destinations. The cells can
have different resolutions. `netweevil h3 aggregate` with a `.json` output
writes a list that you can use as `cells`.

`demand.od_pairs` is a list of `{origin: [lon, lat], destination: [lon,
lat]}`. Explicit pairs replace origins and destinations. The engine cycles
them when there are fewer pairs than agents.

`departures` take a `kind`:

| `kind` | Fields | Meaning |
| --- | --- | --- |
| `uniform` (default `0` to `600`) | `start_s`, `end_s` | Uniform in `[start_s, end_s)` |
| `peak` | `mean_s`, `std_s` | Normal distribution around a peak, clamped at zero |
| `instant` | `at_s` | All agents at one instant |
| `poisson` | `start_s`, `rate_per_s` | Poisson arrivals |
| `profile` | `start_s` (default 0), `interval_s`, `weights` | Relative demand per interval, for example per hour of a day. Departures are uniform inside an interval |

`behavior` values are fleet means. Each agent varies them deterministically
by `heterogeneity`.

| Field | Default | Meaning |
| --- | --- | --- |
| `overtake_eagerness` | 0.4 | 0 to 1. How much of its desired speed an agent keeps in moderate congestion |
| `reroute_eagerness` | 0.3 | 0 to 1. Probability that an agent reroutes in a jam |
| `jam_speed_threshold` | 0.4 | Speed fraction of free flow that counts as a jam |
| `reroute_cooldown_s` | 120 | Minimum time between reroutes of one agent |
| `obey_traffic_signals` | `true` | Stops at red signals |
| `alternative_route_share` | 0.25 | 0 to 1. Share of agents that start on a ranked alternative route |
| `max_alternatives` | 3 | Alternatives requested at dispatch |
| `no_collision` | `true` | Enforces storage capacity, queues and spillback. Set `false` for ghost flows |
| `heterogeneity` | 0.15 | 0 to 1. Relative variation per agent |

!!! note
    An alternative search costs about ten times more than a plain route.
    With fully random demand, each agent is a unique pair. Thus a high
    `alternative_route_share` makes dispatch slow. Demand with shared
    endpoints (points, zones or OD pairs) shares this cost per unique pair.

`speed`:

| Field | Default | Meaning |
| --- | --- | --- |
| `speed_multiplier_mean` | 1.0 | Mean multiplier on profile speeds |
| `speed_multiplier_std` | 0.08 | Standard deviation of the multiplier |
| `max_speed_kph` | none | Hard speed limit |
| `acceleration_mps2` | 2.0 | For the trapezoidal position model and spawn ramp-up |
| `deceleration_mps2` | 2.5 | For the trapezoidal position model |
| `pcu` | by mode | Passenger-car units of one vehicle: car and taxi 1.0, HGV and bus 2.0, motorcycle 0.5, moped and bicycle 0.3, foot 0.1 |

### Vehicle types

`vehicle_types` divides a fleet into vehicle classes, for example compact
cars, SUVs and delivery vans. Each agent gets one class by `share`. The
routing profile of the fleet applies to all classes.

```yaml
vehicle_types:
  - { type_id: compact, share: 5.0, pcu: 0.9 }
  - { type_id: suv, share: 3.0, pcu: 1.2 }
  - { type_id: delivery_van, share: 2.0, pcu: 1.6, max_speed_kph: 80.0, speed_factor: 0.9 }
```

| Field | Default | Meaning |
| --- | --- | --- |
| `type_id` | required | Id of the class |
| `share` | 1.0 | Relative share of the vehicles of the fleet |
| `pcu` | fleet value | Passenger-car units of one vehicle. A larger vehicle uses more storage and flow capacity |
| `max_speed_kph` | fleet value | Speed limit of the vehicle |
| `speed_factor` | 1.0 | Multiplier on the desired speed |
| `request_share` | 0 | Ride-hailing only. Relative share of the requests that need this class |

The result has `vehicle_types` for each fleet: the number of dispatched and
arrived agents and the mean travel time and distance of each class. Each
trajectory has its `vehicle_type`. A fleet without `vehicle_types` runs as
before.

For classes with different access rules or speeds on the network, for
example cars and trucks, use one fleet for each routing profile.

### Ride-hailing fleets

`ride_hailing` makes a fleet a ride-hailing service. `agent_count` is then
the number of ride requests. `demand.origins` gives the pickups,
`demand.destinations` gives the dropoffs and `departures` gives the request
times.

```yaml
ride_hailing:
  vehicle_count: 40
  vehicles: { kind: random_bbox, bbox: [6.53, 53.20, 6.60, 53.24] }
  max_wait_s: 600.0
  surge:
    interval_s: 300.0
    price_elasticity: 0.5
    config: { resolution: 8, max_multiplier: 2.5 }
```

| Field | Default | Meaning |
| --- | --- | --- |
| `vehicle_count` | required | Number of vehicles |
| `vehicles` | `random_bounds` | Where the vehicles start. Takes the same kinds as `demand.origins` |
| `max_wait_s` | 600 | A request without a vehicle within this estimated wait is not served |
| `planning_speed_kph` | 25 | Speed for the estimates of pickup times and trip times in the plan |
| `surge.interval_s` | 300 | Length of one surge period |
| `surge.price_elasticity` | 0 | A request at the multiplier `m` is dropped with the probability `1 - m^-elasticity` |
| `surge.config` | defaults | The [surge settings](h3-cells.md#surge-balance-demand-and-supply) |

The engine makes the plan before the run. It serves the requests in the
order of their times. Each request gets the vehicle with the earliest
estimated arrival at the pickup. The vehicle drives to the pickup and then
to the dropoff as one agent. After the estimated end of the trip, the
vehicle is free at the dropoff.

In each surge period, the demand is the requests of the period, and the
supply is the vehicles that are free at the start of the period. With
`vehicle_types`, each vehicle has a class. With `request_share`, a request
needs a vehicle of its class.

The fleet result has `ride_hailing`:

| Field | Meaning |
| --- | --- |
| `requests`, `vehicles` | Sizes of the demand and the vehicle pool |
| `served` | Requests with a vehicle in the plan. These are the agents of the fleet |
| `unserved` | Requests without a vehicle within `max_wait_s` |
| `priced_out` | Requests dropped by the price elasticity |
| `picked_up`, `completed` | Riders picked up and trips finished in the simulated time |
| `mean_planned_wait_s`, `mean_wait_s` | Mean wait from request to pickup: estimated in the plan, and simulated with congestion |
| `mean_surge_multiplier` | Mean multiplier of the served requests |
| `surge_periods[]` | `{start_s, end_s, cells[]}` with the demand, supply, ratio and multiplier of each cell |

Each trajectory of the fleet has `request_s` and `pickup_s`.

!!! note
    The plan uses estimated times. Congestion in the run delays pickups and
    trips, but it does not change which vehicle serves which request. A
    rerouted vehicle keeps its pickup.

`examples/requests/simulation_ride_hailing.yml` is a scenario with a
ride-hailing fleet, surge and background traffic of three vehicle types.

### `zones[]`

A zone is a WGS84 polygon or a set of H3 cells, with an effect. You can draw
polygon zones in QGIS or write zones in the scenario file.

| Field | Meaning |
| --- | --- |
| `zone_id` | Zone id |
| `label` | Text |
| `polygon` | Outer ring as `[lon, lat]` pairs, open or closed |
| `cells` | H3 cell ids, as an alternative to `polygon`. The resolutions can be different |
| `effect` | See the effect kinds |

| Effect `kind` | Fields | Meaning |
| --- | --- | --- |
| `no_access` | `modes` | Closes edges inside for the listed modes. An empty list closes them for all modes |
| `speed_factor` | `factor` | Multiplies edge speeds inside |
| `capacity_factor` | `factor` | Multiplies storage and flow capacity inside, for example lane closures |
| `high_traffic` | `background_load` | Standing background traffic as a fraction (0 to 1) of storage capacity |
| `spawn` | `weight` | Origin sampling zone for `zones` demand |
| `attract` | `weight` | Destination sampling zone for `zones` demand |

### `traffic`

| Field | Default | Meaning |
| --- | --- | --- |
| `model` | `greenshields` | `greenshields`: `v = v_free * max(min_speed_factor, 1 - density_ratio)`. `bpr`: `v = v_free / (1 + alpha * density_ratio^beta)` |
| `bpr_alpha`, `bpr_beta` | 1.0, 4.0 | BPR parameters |
| `min_speed_factor` | 0.05 | Lowest congested speed as a fraction of free flow |
| `background_load` | 0.0 | Standing load on every edge, 0 to 1 of storage |
| `signal_cycle_s` | 60 | Signal cycle length. A `signals` change of a scenario gives single junctions a plan |
| `signal_green_share` | 0.55 | Green share of the cycle |
| `reroute_budget_per_s` | 80 | Largest number of reroutes per simulated second |
| `reroute_interval_s` | 300 | Queue engine. Time between rerouting rounds |
| `stuck_time_s` | 120 | Queue engine. A vehicle that waits this long for space ahead moves on. 0 turns the release off |
| `congestion_aware_departures` | `false` | Queue engine. Routes of new departures use the link times of the last rerouting round |
| `route_perturbation` | 0.3 | Queue engine. Relative spread of the edge costs for agents on an alternative route |

In the queue engine, rerouting runs in rounds. An agent becomes a candidate
when it enters a link in a jam or stands at the head of a blocked queue.
In each round, a candidate whose remaining route takes at least 1.2 times
its free-flow time asks for a new route under the live link times. It takes
the new route when that route is at least 5% faster. One customized routing
engine serves all candidates of a round. A round with fewer than 8 such
candidates builds no engine, unless a closure forces a reroute; the agents
can become candidates again on their next link. The engine of the last
round serves again while all link times stay within 10% of that round.

### `output`

| Field | Default | Meaning |
| --- | --- | --- |
| `frame_interval_s` | 5.0 | Interval between agent-position frames |
| `frame_max_agents` | 20,000 | Agents per frame. A deterministic stride sample applies above this count |
| `edge_stats_interval_s` | 60 | Width of the congestion bins |
| `store_trajectories` | `true` | Keeps full agent trajectories in the result |
| `position_model` | `linear` | `linear` or `trapezoidal` (smooth acceleration for playback) |
| `store_frames` | `true` | Queue engine. `false` keeps no agent positions |
| `link_intervals` | `false` | Queue engine. Keeps the link results per `edge_stats_interval_s` |
| `emissions` | `false` | Queue engine. Estimates CO2 and fuel |

For runs with many agents, set `store_trajectories: false` and
`store_frames: false`, or pass `--summary-only`. The trajectories of a
million trips need several gigabytes.

## Demand from trips and OD matrices

`demand.trips` lists explicit trips. Each trip has `depart_s`, `origin` and
`destination` as `[lon, lat]`, and optionally an `id` and a `route` of
directed edge ids. The queue engine drives a given route as it is. The CLI
flag `--trips` reads trips from a file.

`demand.od_matrix` gives trips between scenario zones. The endpoints are
uniform inside the zone polygons or cells. A fraction of a trip becomes a
trip with that probability.

```yaml
demand:
  od_matrix:
    scale: 1.0
    entries:
      - { origin: north, destination: centre, trips: 2500 }
      - { origin: centre, destination: south, trips: 600, start_s: 3600, end_s: 10800 }
```

| Field | Meaning |
| --- | --- |
| `entries[].origin`, `destination` | `zone_id` of a scenario zone. Any zone effect works |
| `entries[].trips` | Number of trips |
| `entries[].start_s`, `end_s` | Departure period of the entry. Without a period, `departures` of the fleet applies |
| `scale` | Multiplier on every `trips` value, for example from a calibration |

A fleet takes `trips` or `od_matrix`, not both. The CSV form of a matrix
has the columns `origin,destination,trips` and optionally `start_s,end_s`.
See `examples/requests/simulation_od_matrix.csv` and
`examples/requests/simulation_trips.csv`.

## Link results and emissions

With `output.link_intervals: true`, the queue engine keeps these values for
each link with traffic in each interval of `edge_stats_interval_s`:

| Value | Meaning |
| --- | --- |
| `entered`, `exited` | Vehicles that entered and left the link |
| `flow_veh_h` | `exited` per hour |
| `density_pcu_km` | Mean PCU on the link per kilometre |
| `mean_travel_time_s`, `speed_kph` | Mean time and speed of the vehicles that left the link |
| `max_queue` | Longest queue at the link end, in vehicles |
| `co2_g` | CO2 of the vehicles that left the link, with `output.emissions` |

The result has them as `link_intervals`. The exports `links-csv` and
`links-geojson` and the endpoint `GET /v1/simulation/{id}/links` give them
as tables and lines. The result of a queue run also has `network`: vehicle
kilometres, vehicle hours, delay hours, mean speed, the number of events
and the number of stuck releases.

With `output.emissions: true`, the engine estimates fuel and CO2 from the
mean speed of each link traversal. The curve is
`fuel per km = a / v + b + c * v^2`, with the lowest value near 65 km/h for
cars. Cars and taxis use a petrol car curve, HGV and bus use a scaled
diesel curve, and bicycles and pedestrians emit nothing. This is an
average-speed model. It does not see acceleration, gradients or the engine
of a vehicle. Use it to compare scenarios, not as an inventory.

## Iterative assignment

`assignment` repeats the run to move the route choice toward a dynamic
user equilibrium. Each iteration simulates all agents with fixed routes.
Then a share of the agents asks for the fastest route under the link times
of that run, in the interval in the middle of its trip. An agent changes
route when the new route is faster by more than `switch_threshold`.

| Field | Default | Meaning |
| --- | --- | --- |
| `max_iterations` | 10 | Largest number of runs |
| `target_gap` | 0.02 | The iterations stop at or below this relative gap |
| `interval_s` | 900 | Width of the link time intervals |
| `replan_share` | 0 | Share of the agents that reconsider their route in each iteration. 0 uses `1 / (iteration + 1)`, the method of successive averages |
| `switch_threshold` | 0.02 | Smallest relative gain for a change of route |

The relative gap of an iteration is the travel time that the replanned
agents could save, over the travel time that they had. The result has
`assignment.iterations[]` with the gap, the mean travel time and the number
of agents that changed route, and `assignment.converged`. The other parts
of the result are those of the last iteration.

The price of a route uses the link times of one interval and no turn
costs. Thus the gap is an estimate, and a small gap does not prove an
equilibrium. Rerouting inside a run is off during an assignment. Set
`alternative_route_share: 0` so that the assignment alone chooses routes.
`examples/requests/simulation_queue_assignment.yml` is a full scenario.

## Exports

`simulate run --export <format>` writes files next to the result.
`simulate export <result.json> --dataset ... --profile ... --export <format>`
writes them from the result of an earlier run. Link ids and edge ids in all
files are the directed edge ids of the dataset. Thus a file that NetWeevil
wrote can be read back against the same dataset import.

| `--export` | File | Contents |
| --- | --- | --- |
| `links-csv` | `-links.csv` | Link results per interval (queue engine) |
| `links-geojson` | `-links.geojson` | One line per link with totals and the slowest interval (queue engine) |
| `trajectories-csv` | `-trajectories.csv` | `agent_id,fleet_id,seq,edge_id,enter_s,exit_s` |
| `trips-csv` | `-trips.csv` | The trips with the driven routes |
| `counts-csv` | `-counts.csv` | `edge_id,start_s,end_s,count`: vehicles that entered each edge per interval |
| `matsim-network` | `-matsim-network.xml` | MATSim `network.xml` of the first fleet's profile |
| `matsim-plans` | `-matsim-plans.xml` | MATSim plans (`population_v6`), one person per agent with the driven route |
| `matsim-events` | `-matsim-events.xml.gz` | MATSim events in time order |
| `sumo-network` | `-sumo.nod.xml`, `-sumo.edg.xml` | SUMO plain node and edge files |
| `sumo-routes` | `-sumo.rou.xml` | SUMO vehicles with their edges |
| `sumo-trips` | `-sumo.trips.xml` | SUMO trips with `fromLonLat` and `toLonLat` |
| `sumo-edge-data` | `-sumo-edgedata.xml` | SUMO `meandata` per interval |
| `sumo-fcd` | `-sumo-fcd.xml` | SUMO floating car data from the frames, with longitude and latitude |
| `traffic` | `-traffic.json`, `-traffic-assignments.csv` | Simulated speeds as a traffic source |

All exports but the network files, the link files and `sumo-fcd` need
`output.store_trajectories: true`.

### MATSim

The network has one link per directed edge and one node per dataset node.
`freespeed` is the profile speed, `capacity` is the outflow capacity in
vehicles per hour, and `permlanes` comes from the storage capacity.
Coordinates are in the UTM zone of the dataset by default. The file names
its coordinate system in the `coordinateReferenceSystem` attribute.

```bash
netweevil simulate run scenario.yml --dataset groningen_2026_05 \
  --profile examples/profiles/car_research_v1.yml --engine queue \
  --export matsim-network --export matsim-plans --export matsim-events
```

`--trips plans.xml` reads MATSim plans. Each leg between two activities of
the selected plan of a person becomes a trip. The departure is the
`end_time` of the activity before the leg, or the `dep_time` of the leg.
Activities need `x` and `y`. Coordinates use the coordinate system that the
file names, or `--crs`. With `--keep-routes`, a route of numeric link ids
becomes the fixed route of the trip. `--counts events.xml.gz` reads MATSim
events and counts the `entered link` events per edge and interval.

Limits: the import reads `EPSG:4326` and UTM zones on WGS84 only. Link ids
of files from another network do not match the dataset. Import such plans
without `--keep-routes`, so that the engine routes between the activity
coordinates. The events export has the event types `actend`, `departure`,
`PersonEntersVehicle`, `vehicle enters traffic`, `left link`,
`entered link`, `vehicle leaves traffic`, `PersonLeavesVehicle`, `arrival`
and `actstart`. NetWeevil does not run MATSim, and these files were not
loaded into MATSim in the tests.

### SUMO

`sumo-network` writes plain node and edge files with longitude and latitude
as coordinates. Build a SUMO network from them with:

```bash
netconvert --node-files simulation-<id>-sumo.nod.xml \
  --edge-files simulation-<id>-sumo.edg.xml --proj.utm -o net.net.xml
```

`--trips` reads a SUMO route or trip file: `vehicle` with a `route`
(inline or by id), `trip` with `from` and `to` edges or with `fromLonLat`
and `toLonLat`, and `flow` with `number`, `vehsPerHour`, `period` or
`probability`. Edge ids must be directed edge ids of the dataset. A trip
between two edges runs between the midpoints of the edges.
`--counts edgedata.xml` reads SUMO edge data and uses `entered` plus
`departed` of each edge and interval.

Limits: NetWeevil does not write a `net.xml`; `netconvert` makes it. The
export has no lanes, connections or signal programs. Departures such as
`triggered` are not read. These files were not loaded into SUMO in the
tests.

### Simulated speeds as a traffic source

The `traffic` export writes a [traffic source](traffic.md) with the mean
simulated speed of each source feature and direction per time-of-day
bucket. Time 0 of the run is midnight in `--timezone`. A bucket without a
vehicle stays 0, so the profile speed applies there. The first and the last
edge of each trip do not count.

```bash
netweevil simulate run scenario.yml --dataset groningen_2026_05 \
  --profile examples/profiles/car_research_v1.yml --engine queue --export traffic
netweevil traffic import .netweevil/runs/simulation-<id>-traffic.json \
  --dataset groningen_2026_05
```

Routing requests with a `departure_time` then use the simulated speeds.

## Run scenarios and seeds

A simulation document runs on a scenario or a plan of the
[scenario planner](scenario-planner.md). Closures, speeds, turns and signals
of the scenario apply to the network. A change of the kind `simulation`
changes the document: fleets, zones, demand and settings.

```bash
netweevil simulate run examples/requests/simulation_scenario.yml \
  --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --profile examples/profiles/cycling_north_nl_2026_05.yml \
  --scenario examples/scenarios/herebrug_closed.yml \
  --engine queue --seeds 5 --export matsim-plans --out-dir runs/herebrug
```

| Option | Meaning |
| --- | --- |
| `--scenario`, `--plan` | A document file or the id of a stored document |
| `--seeds` | A number of seeds, counted from `scenario.seed`, or a list such as `1,2,3` |
| `--keep-results` | Also writes the full result, the busy segments and the congestion of each run |
| `--export` | Writes the export for each scenario and seed |

The output directory has `analysis.json` (the comparison),
`<scenario>-<seed>.run.json` for each run, and the exports as
`<scenario>-<seed>.<format>.<extension>`. A run record has the figures, the
agents with travel time, delay and distance, and the links with traversals and
mean time.

All scenarios have the same seeds and the same agents. The comparison matches
agents by fleet and number, and links by edge id. With several seeds it gives
the mean, the standard deviation and a paired test. See
[Scenarios and plans](../concepts/scenarios.md#simulation) for the details and
for the difference between the two engines.

With the API, `POST /v1/simulation/run` runs a document to its end:

```json
{
  "simulation": {"scenario": {"id": "peak", "seed": 42}, "fleets": []},
  "seeds": 5,
  "plan": "groningen_works"
}
```

`POST /v1/plans/run` runs the same as a job, with
`"analysis": "simulation/run"` and the body in `request`. The job can be
cancelled and resumed, and `exports` in the request writes files. To watch and
control the runs, send `simulation` with `scenario` or `plan` to
`POST /v1/simulation`. It starts one simulation for each scenario and seed, at
most 32.

`--counts`, `--temporal-geojson` and simulation calibration work on runs
without a scenario only.

## Compare two runs

```bash
netweevil simulate compare base-result.json other-result.json --out comparison.json
```

The command prints each measure of the base run and the other run with the
delta and the delta in percent: agents, arrivals, mean travel time, mean
delay, mean distance and reroutes, and for queue runs vehicle kilometres,
vehicle hours, delay hours, mean speed, CO2 and fuel. It also compares the
fleets with the same `fleet_id`. The JSON has the `--edges` (default 200)
edges with the largest change in traversals.
`GET /v1/simulation/{id}/compare/{other_id}` gives the same comparison for
two runs of the API, as JSON or as GeoJSON lines of the edges.

## Compare with counts and calibrate demand

Observed counts are a CSV with the columns `edge_id,count` and optionally
`start_s,end_s`. A row without a period covers the whole run. The edge id
is the directed edge id. `GET /v1/locate` and the debug edge layers show
it. Counts also come from SUMO edge data or MATSim events.

```bash
netweevil simulate run scenario.yml --dataset groningen_2026_05 \
  --profile examples/profiles/car_research_v1.yml --counts counts.csv
```

The run prints the totals, the RMSE, the mean GEH statistic and the share
of counts with GEH below 5, and writes
`simulation-<id>-counts-comparison.csv`. The simulated count of an edge is
the number of vehicles that entered it in the period. The comparison needs
`output.store_trajectories: true`.

```bash
netweevil simulate calibrate scenario.yml --dataset groningen_2026_05 \
  --profile examples/profiles/car_research_v1.yml \
  --counts counts.csv --iterations 5 --out calibrated.json
```

`calibrate` runs the scenario, multiplies the demand by the ratio of the
observed total to the simulated total, and repeats. It stops when the
ratio is within `--tolerance` (default 0.02) of 1 or after `--iterations`
runs. The multiplier applies to `agent_count` and to `od_matrix.scale` of
every fleet. Explicit trips stay. The command writes the scenario with the
calibrated demand as JSON. This is one multiplier for all demand. It does
not change the pattern of the OD matrix.

## Simulation API

| Endpoint | Purpose |
| --- | --- |
| `GET /v1/simulation` | Lists simulations |
| `POST /v1/simulation` | Starts a simulation from `{scenario}`, or one for each scenario and seed of a plan |
| `POST /v1/simulation/run` | Runs a simulation with scenarios and seeds to its end |
| `GET /v1/simulation/{simulation_id}` | Status |
| `DELETE /v1/simulation/{simulation_id}` | Removes a simulation |
| `POST /v1/simulation/{simulation_id}/control` | Sends a control command |
| `GET /v1/simulation/{simulation_id}/frames` | Agent frames |
| `GET /v1/simulation/{simulation_id}/edges` | Edge statistics |
| `GET /v1/simulation/{simulation_id}/temporal` | Temporal GeoJSON |
| `GET /v1/simulation/{simulation_id}/agents/{agent_id}` | One agent |
| `GET /v1/simulation/{simulation_id}/links` | Link results of a queue run, `format=geojson` or `csv` |
| `GET /v1/simulation/{simulation_id}/export` | A finished run for MATSim, SUMO or as a table |
| `GET /v1/simulation/{simulation_id}/compare/{other_id}` | Deltas of another run against this run |
| `POST /v1/simulation/{simulation_id}/counts` | Comparison with observed link counts |

### Control commands

Send one command as `{"command": "<name>", ...}`. Commands work while a
simulation runs or is paused.

| `command` | Fields | Effect |
| --- | --- | --- |
| `pause` | none | Pauses the run |
| `resume` | none | Resumes the run |
| `step` | `seconds` | Runs a paused simulation for that much simulated time and pauses it again. A step is at least one time step long. `resume` during a step lets the run go on |
| `cancel` | none | Cancels the run |
| `set_global_speed_factor` | `factor` | Scales all edge speeds, for example for weather. `1.0` restores normal speeds |
| `add_zone` | `zone` | Adds a zone. It takes effect on the next tick |
| `remove_zone` | `zone_id` | Removes a zone |
| `spawn_fleet` | `fleet` | Dispatches an extra fleet. Departure times are relative to the current simulation time |

### Query parameters

| Endpoint | Parameters |
| --- | --- |
| `frames` | `start_s`, `end_s`, `max_agents`, `format` (`json` columnar by default, or `geojson` for the last frame only) |
| `edges` | `start_s`, `end_s`, `min_occupancy` (mean PCU), `mode` (`bins` by default, or `summary` for busy segments of the full run), `min_traversals` |
| `temporal` | `start_s`, `end_s`, `max_agents`, `base_datetime` (reference instant of frame timestamps, default `2026-01-01T00:00:00`) |
| `links` | `format` (`geojson` by default, or `csv`) |
| `export` | `format` (`matsim-network`, `matsim-plans`, `matsim-events`, `sumo-nodes`, `sumo-edges`, `sumo-routes`, `sumo-trips`, `sumo-edge-data`, `sumo-fcd`, `trajectories-csv`, `trips-csv`, `counts-csv` or `traffic`), `crs`, `interval_s`, `timezone` |
| `compare/{other_id}` | `edges` (default 200), `format` (`json` by default, or `geojson`) |

`counts` takes `{"counts": [{"edge", "start_s", "end_s", "count"}]}`. See
`examples/api/simulation_counts.json`. The export `traffic` sends a JSON
object with the traffic source `document` and its `assignments_csv`.

After a queue run completes, the status response has `summary.network`,
and `summary.emissions` and `summary.assignment` when the scenario asks for
them. During an assignment, `status.message` names the iteration and the
last gap, and `cancel` stops the iterations. `examples/api/simulation_queue.json`
starts a queue run.

The run state is `pending`, `dispatching`, `running`, `paused`, `completed`,
`cancelled` or `failed`.

## Related pages

- [Traffic](traffic.md) for historical and live speeds in routing.
- [Reports and experiments](reports-and-experiments.md).
- [HTTP API reference](../api/reference.md) for the full schema.
