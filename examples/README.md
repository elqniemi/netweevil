# Examples

This folder contains profiles, requests and other input files for NetWeevil.
Most examples use the Groningen dataset `groningen_2026_05`. Follow
[`datasets/README.md`](../datasets/README.md) to download the source files.
Follow the [Quickstart](../README.md#quickstart) to import the dataset.

Run all commands from the repository root. In a source checkout, use
`cargo run --release -p netweevil-cli --` in place of `netweevil`.

## Folders

| Folder | Contents | Documentation |
|---|---|---|
| [`profiles/`](profiles/) | Routing profiles for car, bicycle, pedestrian, truck, bus, taxi, motorcycle, moped and emergency vehicles | [Profiles](../docs/concepts/profiles.md) |
| [`requests/`](requests/) | CLI requests: routes, OD pairs, matrices, service areas, transit, trips and a simulation scenario | [Routing](../docs/guides/routing.md) |
| [`api/`](api/) | HTTP API request bodies | [`api/README.md`](api/README.md) |
| [`hong-kong/`](hong-kong/) | API requests for the Hong Kong 3D walking and transit tutorial | [`hong-kong/README.md`](hong-kong/README.md) |
| [`demand/`](demand/) | Synthetic district populations (GeoJSON, CSV with WKT) and a centre zone polygon for `demand distribute` and `demand zones` | [Demand data](../docs/guides/demand-data.md) |
| [`ingest/`](ingest/) | GeoPackage mapping files for `dataset import --mapping` | [Datasets](../docs/guides/datasets.md) |
| [`scenarios/`](scenarios/) | Scenario planner documents for Groningen (a closed bridge, a new bridge, a speed limit, a plan, a plan with signals and a simulation, a plan with a report, and a plan that runs a route, a catchment, a matrix and a simulation), and feature-state overlays for `--scenario` | [Scenario planner](../docs/guides/scenario-planner.md), [Multilayer temporal routing](../docs/guides/multilayer-temporal-routing.md) |
| [`heavy-transport/`](heavy-transport/) | Requests for a 60 t vehicle from Rotterdam to Warsaw: alternatives, closures, a bottleneck sweep, a structure inventory and made-up certainty scores | [Heavy transport](../docs/guides/heavy-transport.md) |
| [`temporal/`](temporal/) | A holiday calendar and a time-dependent overlay CSV | [Multilayer temporal routing](../docs/guides/multilayer-temporal-routing.md) |
| [`traffic/`](traffic/) | Synthetic historical speed sets for Groningen, by road and by H3 cell | [Traffic](../docs/guides/traffic.md) |
| [`transit/`](transit/) | Stop binding tables for `transit bindings apply` and `--stop-bindings` | [Transit](../docs/guides/transit.md) |
| [`transit-edits/`](transit-edits/) | Timetable edits: a railway from Lelystad to Groningen in two variants (on a Dutch feed `gtfs_nl`), and the trains between Helsinki and Turku on a new line (on the feed `fi/digitraffic`, imported as `vr`). Alignments, speeds and timetables are assumptions | [Edit a timetable](../docs/guides/transit-edits.md) |
| [`experiments/`](experiments/) | A study file for `experiment run` | [Reports and experiments](../docs/guides/reports-and-experiments.md) |
| [`perf/`](perf/) | Route corpora for `netweevil bench` | [`perf/README.md`](perf/README.md) |

## Run the examples

### Route

```bash
netweevil profile compile --dataset groningen_2026_05 \
  --profile examples/profiles/car_research_v1.yml
netweevil analyze route --dataset groningen_2026_05 \
  --profile examples/profiles/car_research_v1.yml \
  --request examples/requests/route.json \
  --out .netweevil/runs/route.geojson
```

Use the same command with `route_alternatives.json`,
`route_degraded_fallback.json` or `route_disconnected_strict.json` to see
alternatives and the connectivity options.

### Location-allocation

`requests/location_allocation/` has 40 demand points (`demand.csv`) and 9
candidate sites (`candidates.geojson`) around the city of Groningen.

```bash
netweevil analyze location-allocation --dataset groningen_2026_05 \
  --profile examples/profiles/car_north_nl_2026_05.yml \
  --demand examples/requests/location_allocation/demand.csv \
  --candidates examples/requests/location_allocation/candidates.geojson \
  --mode car_north_nl_2026_05:1800 \
  --problem p-median --facilities 4 \
  --out .netweevil/runs/clinics.gpkg
```

The `api/location_allocation_*.json` files have the same points inline. See
the guide "Location-allocation".

### OD pairs and matrices

```bash
netweevil analyze od --dataset groningen_2026_05 \
  --profile examples/profiles/car_research_v1.yml \
  --pairs examples/requests/od_pairs.csv
netweevil analyze matrix --dataset groningen_2026_05 \
  --profile examples/profiles/car_research_v1.yml \
  --origins examples/requests/matrix_origins.csv \
  --destinations examples/requests/matrix_destinations.csv
```

The CSV and JSON versions of each file contain the same points.

### Service areas

```bash
netweevil analyze service-area --dataset groningen_2026_05 \
  --profile examples/profiles/car_research_v1.yml \
  --request examples/requests/service_area.json
```

`service_area_inbound.json` and `service_area_multi_origin.json` show inbound
areas and areas from more than one origin.
`service_area_money.json` bounds the area with money: its thresholds have the
metric `money` and the request has a `cost_model`.

### Trip

```bash
netweevil analyze trip --dataset groningen_2026_05 \
  --profile examples/profiles/car_research_v1.yml \
  --request examples/requests/trip_groningen.json \
  --out .netweevil/runs/trip.geojson
```

`trip_cost_model_groningen.json` has a `cost_model` with the objective
`cheapest`. The order then has the least money, and the result reports
`total_money`.

### Vehicle routing

```bash
netweevil analyze vrp --dataset groningen_2026_05 \
  --profile examples/profiles/car_research_v1.yml \
  --request examples/requests/vrp_groningen.json \
  --out .netweevil/runs/vrp.geojson
```

`vrp_groningen.json` has 24 jobs, one shipment and three vehicles at two
depots, and minimizes money under a cost model. `vrp_fleet_groningen.json`
is a fleet file with vehicles at their positions; give it with `--fleet` to
`analyze vrp` or to `h3 dispatch`. `vrp_fixture.json` is a request of three
jobs that the tests run on a fixture street.

### Transit

The transit requests use the OpenOV feed. Import the feed with
`netweevil transit import`, then run `analyze transit-route` with
`transit_openov_groningen.json`. `transit_fares_groningen.json` adds a fare
model and asks for the journeys that trade arrival time against cost. The
[transit guide](../docs/guides/transit.md) gives the full procedure.

### Simulation

```bash
netweevil simulate run examples/requests/simulation_scenario.yml \
  --dataset groningen_2026_05 \
  --profile examples/profiles/car_research_v1.yml \
  --profile examples/profiles/cycling_north_nl_2026_05.yml \
  --temporal-geojson
```

`requests/simulation_queue_assignment.yml` uses the queue engine with an OD
matrix, link results, emissions and iterative assignment:

```bash
netweevil simulate run examples/requests/simulation_queue_assignment.yml \
  --dataset groningen_2026_05 \
  --profile examples/profiles/car_research_v1.yml \
  --export links-csv --export matsim-events
```

`requests/simulation_od_matrix.csv` and `requests/simulation_trips.csv` are
demand tables for `--od-matrix` and `--trips`.

### Traffic

```bash
netweevil traffic import --dataset groningen_2026_05 \
  examples/traffic/groningen_synthetic.yml
```

### Experiment

```bash
netweevil experiment run examples/experiments/baseline_sweep.yml
```

Paths in the study file are relative to the study file.

## Hong Kong example files

The files with `hong_kong_example` in their name use the shape of the Hong
Kong data. Their coordinates and feature IDs are for illustration. They do not
run without changes. The [Hong Kong tutorial](../docs/guides/hong-kong-tutorial.md)
and [`hong-kong/`](hong-kong/) contain requests that run on the real data.
