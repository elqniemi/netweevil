# Location-allocation

Location-allocation chooses sites for facilities from a set of candidates.
It allocates weighted demand to the chosen sites over one or more travel
modes. This guide shows the problem types, the demand and candidate inputs,
street and transit layers, mode combination, capacities, equity, and the
outputs.

## Prerequisites

- An imported dataset and a compiled profile for each street mode. See
  [Datasets](datasets.md).
- For transit modes: an imported GTFS feed. See [Transit](transit.md).
- For HTTP requests: a running API that loads the profiles and the feeds.

## How it works

1. The demand is a list of weighted points. The candidates are a list of
   points where a facility can be.
2. The service builds one sparse cost layer for each travel mode. A layer
   has each demand and candidate pair within the cutoff of the mode, with
   its travel time, distance and money.
3. `combine` makes one impedance for each pair from the layers.
4. The solver chooses the sites and allocates the demand. It reports the
   objective, a bound on the optimum and the gap between them.

Pairs that are not in any layer are not connected. Demand that no chosen
site reaches is reported as unserved.

## Run a problem

=== "CLI"

    ```bash
    cargo run -p netweevil-cli -- analyze location-allocation \
      --dataset groningen_2026_05 \
      --profile examples/profiles/car_north_nl_2026_05.yml \
      --demand examples/requests/location_allocation/demand.csv \
      --candidates examples/requests/location_allocation/candidates.geojson \
      --mode car_north_nl_2026_05:1800 \
      --problem p-median --facilities 4 \
      --out .netweevil/runs/clinics.gpkg
    ```

    `--request <file>` reads a full request. The other flags replace parts
    of it. Repeat `--profile` for each street mode and `--feed` for each
    transit feed. `--mode NAME[:CUTOFF_S]` names a profile id or a
    feed id. `--mode bus+rail` is one mode over two feeds.

=== "HTTP"

    1. Put the request in the `request` field.
    2. Send it to `POST /v1/location-allocation`.

    ```bash
    curl -s -X POST http://127.0.0.1:8080/v1/location-allocation \
      -H 'content-type: application/json' \
      --data @examples/api/location_allocation_p_median.json
    ```

    The envelope is `{request, store_layer?, replace_layer?, async?}`.
    With `async: true` the response has a `job_id`. `GET
    /v1/workspace/jobs/{job_id}` has the response body in `result` when the
    job is done.

## Request fields

| Field | Default | Meaning |
| --- | --- | --- |
| `analysis_id` | none | Identifier of the result |
| `demand` | required | The demand points. See [Demand](#demand) |
| `candidates` | required | The candidate sites. See [Candidates](#candidates) |
| `sites[]` | none | Sites added to the candidates, such as open facilities and competitors |
| `modes[]` | required | 1 to 8 travel modes. See [Street layers](#street-layers) and [Transit layers](#transit-layers) |
| `direction` | `to_facility` | `to_facility`: demand travels to the site. `from_facility`: the site serves the demand |
| `combine` | best mode | How the modes make one impedance. See [Combine modes](#combine-modes) |
| `problem` | required | The objective and its limits. See [Problem types](#problem-types) |
| `scenarios[]` | none | More solves on the same layers. See [Scenarios](#scenarios) |
| `options` | defaults | Solver options. See [Solver options](#solver-options) |
| `snap_max_distance_m` | query default | The largest distance from a point to the street network |
| `output` | defaults | `allocation` (default `true`), `max_allocation_rows` (default 250000), `demand_points` (default `false`) |

## Problem types

`problem.objective.type` selects the problem.

| `type` | Problem | Parameters |
| --- | --- | --- |
| `minimize_impedance` | p-median. Minimize the weighted impedance to the nearest chosen site | `transform`, `unserved_impedance` |
| `maximize_coverage` | Maximal coverage. Maximize the covered demand weight | `coverage`, `levels` |
| `minimize_max_impedance` | p-center. Minimize the largest impedance | `weighted` |
| `minimize_facilities` | Set covering. Find the fewest sites that reach a `target` | `target` |
| `minimize_cost` | Facility location with fixed costs. Minimize the fixed costs plus `impedance_cost` for each unit of weighted impedance | `impedance_cost`, `transform`, `unserved_impedance` |
| `maximize_attendance` | Maximize attendance. The weight of a point decreases with the impedance | `decay` |
| `maximize_market_share` | Market share (Huff model) against sites with `role: competitor` | `decay`, `outside_utility` |

The CLI flag `--problem` sets `p-median`, `max-coverage`, `p-center` or
`set-cover`. Use `--request` for the other types.

The other fields of `problem`:

| Field | Default | Meaning |
| --- | --- | --- |
| `facilities` | none | The number of sites in the solution. This includes required sites. For `minimize_cost` and `minimize_facilities` it is an upper limit |
| `budget` | none | A limit on the sum of `fixed_cost` of the chosen sites. Required sites cost nothing |
| `capacitated` | `false` | Obey the `capacity` of each site. See [Capacities](#capacities) |
| `require_coverage[]` | none | Coverage rules that each demand point must meet. For `minimize_impedance`, `minimize_cost`, `maximize_coverage` without `levels` and `maximize_attendance` |
| `equity` | none | Optimize for the worst group. See [Equity](#equity) |
| `curve` | none | `{min, max}`. Also solve each facility count in the range and report the trade-off in `solution.curve` |

Give `facilities` or `budget`, except for `minimize_facilities`.

### Coverage rules

A coverage rule says when a site covers a demand point.

- `{"type": "impedance", "max": 600}` uses the combined impedance.
- `{"type": "modes", "thresholds": [{"mode": "walk", "max_time_s": 900},
  {"mode": "car", "max_time_s": 600}]}` uses limits for each mode. `require`
  is `{"type": "any"}` (default), `{"type": "all"}` or `{"type": "at_least",
  "count": 2}`. A mode that the segment of a point cannot use is ignored.

`levels` on `maximize_coverage` gives backup coverage. Item `k` is the
credit for covering site number `k + 1`. `[0, 1]` counts only demand that
two sites cover.

### Targets of `minimize_facilities`

- `{"type": "coverage", "coverage": {...}, "share": 0.9}`: cover this part
  of the demand weight. `share: 1` is the set covering problem.
- `{"type": "mean_impedance", "max": 480}`: the weighted mean impedance is
  not larger than `max`.
- `{"type": "market_share", "share": 0.3, "decay": {...}}`: capture this
  part of the demand weight.

### Decay and transform

`decay` is the willingness to travel. It is 1 at impedance 0. The types are
`linear` (`cutoff`), `exponential` (`rate`), `power` (`exponent`,
`min_impedance`), `gaussian` (`sigma`) and `step` (`cutoff`). All except
`linear` and `step` take an optional `cutoff`.

`transform` changes the cost of an impedance: `linear` (default), `power`
(`exponent`) or `exponential` (`rate`).

## Demand

`demand.type` selects the source.

| `type` | Fields | Meaning |
| --- | --- | --- |
| `points` | `points[]` | Points `{id?, lon, lat, weight?, segment?, mode_shares?, fields?}`. The default weight is 1 |
| `layer` | `layer_id`, `column` or `segments[]`, `fields[]` | A stored cell layer. Each cell with a positive weight is a demand point at the cell center. See [H3 cells](h3-cells.md) |
| `geojson` | `geojson`, `columns?` | A GeoJSON feature collection of points |
| `csv` | `csv`, `columns?` | The text of a CSV table with a header row |

`segment` is the population segment of a point, such as `no_car`. `combine`
can keep a segment from a mode. `fields` are other weights of the point. A
scenario selects one with `weight_field`.

With `layer`, `segments: [{"segment": "no_car", "column": "pop_no_car"},
...]` makes one demand point for each cell and segment.

NetWeevil does not make demand from raw data. Aggregate your points to a
point table or a cell layer first.

## Candidates

`candidates.type` selects the source.

| `type` | Fields | Meaning |
| --- | --- | --- |
| `points` | `points[]` | Sites `{id?, lon, lat, role?, capacity?, fixed_cost?, attractiveness?}` |
| `layer` | `layer_id`, `column?`, `capacity_column?`, `fixed_cost_column?`, `attractiveness_column?` | The cells of a stored layer. With `column`, only cells with a positive value |
| `demand` | none | Each demand location is a candidate |
| `grid` | `spacing_m`, `bbox?`, `polygon?` | A grid of points. Without `bbox` and `polygon`, over the bounds of the demand |
| `h3` | `resolution`, `bbox?`, `polygon?` | The centers of H3 cells |
| `geojson` | `geojson`, `columns?` | A GeoJSON feature collection of points |
| `csv` | `csv`, `columns?` | The text of a CSV table with a header row |

`role` is `candidate` (default), `required` or `competitor`. A required
site is always in the solution. A competitor is never chosen. It takes
demand in the market share problem. `grid`, `h3` and `demand` make at most
50,000 candidates.

## Point tables

The `geojson` and `csv` sources, and the CLI flags `--demand` and
`--candidates`, read point tables.

- CSV needs a header row. Positions come from a longitude and a latitude
  column (`lon`, `lng`, `longitude` or `x`; `lat`, `latitude` or `y`), or
  from a `wkt`, `geometry` or `geom` column of WKT points. QGIS writes the
  second layout with `GEOMETRY=AS_WKT`.
- GeoJSON needs `Point` features in WGS84.
- GeoPackage (CLI only) needs a point layer in WGS84 (EPSG:4326). Name the
  layer as `FILE.gpkg:LAYER`. A file with one feature table needs no name.

The attribute names are `id`, `weight`, `segment`, `capacity`,
`fixed_cost`, `attractiveness` and `role`. `columns` gives other names, for
example `{"columns": {"weight": "population", "id": "postcode"}}`. On the
CLI, `--demand-column` names the weight column of `--demand`. Each other
numeric column of a demand table becomes a weight field.

## Street layers

A street mode routes on a loaded profile.

| Field | Default | Meaning |
| --- | --- | --- |
| `type` | required | `street` |
| `name` | required | The name of the mode in `combine`, coverage rules and results |
| `profile_id` | default profile | A loaded profile |
| `cutoff_s` | the mode's `cutoff_s` in `combine`, else 1800 | Pairs with a longer travel time are not in the layer |
| `max_distance_m` | none | Pairs with a longer distance are not in the layer |
| `impedance` | `time` | `time`, `cost`, `money` or `generalized` |
| `cost_model` | none | Money rates and zones. See [Cost models](cost-models.md) |
| `value_of_time_per_hour` | the value of the cost model | Money for one hour, for `generalized` |

`cost` is the cost that the profile or the cost model optimizes. `money`
and `generalized` need a `cost_model`. The times and distances are the same
as `POST /v1/matrix` gives.

The cutoff sets the size of a layer and the time to build it. Use the
smallest cutoff that the problem permits.

## Transit layers

A transit mode uses a loaded GTFS feed.

| Field | Default | Meaning |
| --- | --- | --- |
| `type` | required | `transit` |
| `name`, `datetime` | required | `datetime` is local time, `YYYY-MM-DDTHH:MM:SS` |
| `feed_id`, `feed_ids` or `feed_set` | required | One feed, or [several feeds](transit.md#journeys-over-several-feeds) as one network |
| `realtime` | `off` | Use of [live data](transit.md#live-data): `off`, `auto` or `required` |
| `duplicates` | `merge` | `keep` searches all copies of a run that several feeds have |
| `search_window_s` | transit default | How long before the deadline or after the departure rides are searched |
| `window` | none | `{step_s, count, aggregate}`. Solve `count` times, `step_s` apart, and keep the `best` or the `mean` time of each pair |
| `modes` | defaults | Access modes, speeds, distances and transfers, as in a transit route request |
| `cutoff_s` | as for street modes | Pairs with a longer journey are not in the layer |
| `impedance` | `time` | `time`, `money` or `generalized` |
| `fare` | none | A reduced fare. See [Fares](#fares) |
| `fares` | none | Fare rules. See [Fares](#fares) |
| `value_of_time_per_hour` | none | Money for one hour. Necessary for `generalized` |

With `to_facility`, `datetime` is the latest arrival at the site. With
`from_facility`, it is the departure from the site.

The time of a pair is measured against `datetime`. With `to_facility` it
is the time from the latest possible departure to `datetime`, so it
includes the wait at the site when the vehicle arrives early. With
`from_facility` it is the time from `datetime` to the arrival, so it
includes the wait for the first vehicle. `window` with `aggregate: mean`
reduces the effect of one timetable.

The service runs one stop-level search for each candidate site. The legs
between a point and a stop are straight lines at the access speed, up to
`modes.max_access_distance_m` and `modes.max_egress_distance_m`. Only
journeys that board a vehicle are in a transit layer. Add a street mode for
trips on foot or by bicycle.

### Fares

`fares` prices each journey with the fare engine of
[transit routing](transit.md#fares-and-cost-aware-journeys). The source is
the GTFS Fares V2 or Fares V1 data of the feed, or the fare `model` in the
request. The money of a pair is the fare of its fastest journey. `cap`
applies. `optimize` and `street` are refused, because the layer keeps one
journey for each pair.

```json
"fares": {
  "model": {
    "currency": "EUR",
    "boarding_fare": 1.12,
    "per_km": 0.21,
    "transfer": {"window_s": 2100, "fare": 0.0, "pay_difference": true}
  }
}
```

The mode report of the result has `fare_source`, `fare_currency` and
`unpriced_stop_rows`. `unpriced_stop_rows` counts the site and stop pairs
that the rules could not price. Their fare is 0.

`fare` is a reduced form for feeds without fare data: `{"flat": 1.0,
"per_boarding": 0.5}`. Each journey that boards pays `flat` once and
`per_boarding` for each boarding. Use `fare` or `fares`, not both.

`money` and `generalized` on a transit mode need `fare` or `fares`.
`generalized` is the travel time plus the fare at the value of time, in
seconds.

Many feeds have no fare files. The national feed of the Netherlands from
OVapi is an example. Dutch fares depend on distance, so a fare `model` with
`boarding_fare` and `per_km` is the correct form for that feed.

## Combine modes

`combine.rule` sets how the layers make one impedance for each pair.

| `rule.type` | Meaning |
| --- | --- |
| `best` | Default. Each demand point uses its mode with the lowest generalized cost |
| `shares` | Fixed mode shares. Each demand point is divided into one class for each mode. A class travels only by its mode and gets its own site |
| `logsum` | The logsum of a multinomial logit model with `scale`. More usable modes give a lower impedance |

With `shares`, give `shares` (by mode name), `segment_shares` (by segment
and mode name) or `mode_shares` on each demand point. Shares of modes that
a segment cannot use are removed. The remaining shares are scaled to 1.

`combine.modes[]` has options for each mode:

| Field | Default | Meaning |
| --- | --- | --- |
| `mode` | required | The `name` of a mode |
| `time_weight` | 1 | Factor on the impedance |
| `distance_weight` | 0 | Generalized seconds for each metre. Street modes only |
| `penalty_s` | 0 | A constant for each trip, such as parking time |
| `cutoff_s`, `max_distance_m` | none | Pairs beyond these limits cannot use the mode |
| `segments[]` | all | Only these segments can use the mode |
| `excluded_segments[]` | none | These segments cannot use the mode |

The generalized cost of a pair by a mode is `time_weight * impedance +
distance_weight * distance_m + penalty_s`.

## Capacities

Set `capacity` on the sites and `capacitated: true` on the problem. The
allocation then obeys the capacities. A demand point can be divided between
sites, and demand can stay unserved when the capacity is too small.
`solution.facilities[]` reports `weight`, `capacity` and `utilization` for
each site. A site without `capacity` has no limit.

Capacities work with `minimize_impedance`, `minimize_cost`,
`maximize_coverage` without `levels` and `maximize_attendance`. They cannot
be used with `equity` or `require_coverage`.

## Equity

`equity` optimizes for the worst group. The solver minimizes `(1 - blend) *
overall mean + blend * mean of the worst group`.

| Field | Default | Meaning |
| --- | --- | --- |
| `groups` | `segment` | `segment` compares the demand segments. `mode` compares the mode classes of a `shares` combination |
| `blend` | 1 | 1 optimizes only the worst group. 0 is the objective without equity |

Equity works with `minimize_impedance`, `maximize_coverage` without
`levels` and `maximize_attendance`. It cannot be used with `capacitated` or
`require_coverage`.

`solution.summary.segments[]` reports the weight, the served weight and the
mean and largest impedance of each segment. `summary.gini` is the Gini
coefficient of the impedance.

## Scenarios

A scenario solves again on the same layers. This costs only the solve.

```json
"scenarios": [
  {"name": "elderly", "weight_field": "elderly"},
  {"name": "five_sites", "problem": {"objective": {"type": "minimize_impedance"}, "facilities": 5}}
]
```

`weight_field` uses a demand field as the weight. `weights` gives one
weight for each demand point. `problem` replaces the problem.

## Solver options

| Field | Default | Meaning |
| --- | --- | --- |
| `seed` | 0 | The seed of the random restarts. The same seed gives the same result for any number of threads |
| `restarts` | by problem size | Random restarts after the first local optimum |
| `bounds` | `true` | Compute a bound on the optimum and report the gap |
| `exact` | `true` | Solve small problems to a proven optimum |
| `exact_node_limit`, `bound_iterations`, `threads` | defaults | Limits of the search |
| `coverage_breaks[]` | ten steps | The impedances of `summary.coverage_curve` |

## Results

The JSON result has these parts:

| Field | Meaning |
| --- | --- |
| `modes[]` | How each layer was built: `pairs`, `cutoff_s`, `build_ms`, the number of unsnapped points and, for transit, the fare source |
| `sites[]` | The chosen sites with `candidate` (index), `id`, `lon` and `lat` |
| `solution.status` | `optimal` (proven), `feasible` (a local optimum with a gap) or `infeasible` (a requirement cannot be met; the result is the best attempt) |
| `solution.objective` | `name`, `sense`, `value`, `bound` and `gap` |
| `solution.chosen[]` | The indexes of the chosen candidates |
| `solution.facilities[]` | The load of each site: `weight`, `demand_count`, `capacity`, `utilization`, mean and largest impedance, weight by mode |
| `solution.allocation[]` | One row for each demand point: `facility`, `mode`, `weight`, `impedance`, `time_s`, `distance_m` |
| `solution.summary` | Served, unserved and covered weight, percentiles, coverage curve, mode split, segments |
| `solution.curve[]` | The trade-off of `problem.curve` |
| `scenarios[]` | `name`, `sites` and `solution` of each scenario |
| `warnings[]`, `timings` | Warnings, and the time for the layers and the solve |

`store_layer` (CLI: `--store-layer`) stores the allocation as a cell layer.
The demand must come from cells.

### Tables for GIS software

A solution has four tables.

| Table | Geometry | One row for | Columns |
| --- | --- | --- | --- |
| `sites` | Point | each chosen site | `id`, `candidate`, `required`, `weight`, `demand_count`, `capacity`, `utilization`, `mean_impedance`, `max_impedance`, `fixed_cost`, `attractiveness` |
| `allocation` | Line | each allocated demand point | `demand_id`, `facility_id`, `facility_candidate`, `mode`, `weight`, `impedance`, `time_s`, `distance_m`, `covered`, `captured` |
| `demand` | Point | each demand point | `id`, `weight`, `segment`, `facility_id`, `facility_candidate`, `mode`, `served_weight`, `impedance`, `time_s`, `distance_m` |
| `candidates` | Point | each candidate site | `id`, `candidate`, `role`, `capacity`, `fixed_cost`, `attractiveness`, `chosen` |

An allocation line goes from the demand point to its site. It is a straight
line, not a route.

=== "CLI"

    The extension of `--out` selects the format.

    | `--out` | Content |
    | --- | --- |
    | `.json` | The full result |
    | `.gpkg` | A GeoPackage with the four tables as layers |
    | `.geojson` | The chosen sites and the allocation lines. With `--table`, one table |
    | `.csv` | The allocation. With `--table`, one table. Point tables have `lon` and `lat` columns. The line table has `from_lon`, `from_lat`, `to_lon` and `to_lat` |

    `--write TABLE=FILE` writes one more table. Repeat it.

    ```bash
    cargo run -p netweevil-cli -- analyze location-allocation \
      --dataset groningen_2026_05 \
      --profile examples/profiles/car_north_nl_2026_05.yml \
      --demand examples/requests/location_allocation/demand.csv \
      --candidates examples/requests/location_allocation/candidates.geojson \
      --problem max-coverage --coverage 600 --facilities 3 \
      --out .netweevil/runs/clinics.json \
      --write sites=.netweevil/runs/clinics_sites.geojson \
      --write demand=.netweevil/runs/clinics_demand.csv
    ```

=== "HTTP"

    | Query | Response |
    | --- | --- |
    | none | The JSON result |
    | `format=geojson` | The chosen sites and the allocation lines, up to `max_lines` lines (default 50000) |
    | `format=geojson&table=<table>` | One table as GeoJSON |
    | `format=csv` | The allocation as CSV |
    | `format=csv&table=<table>` | One table as CSV |

    `scenario=<name>` selects a scenario. `format=csv` cannot be used with
    `async`. The API does not write GeoPackage files.

    The envelope member `exports` adds tables to the JSON result, for
    example `"exports": [{"format": "geojson", "max_lines": 5000},
    {"format": "csv", "table": "sites"}]`. The response then has an
    `exports` list in the same order. Each entry has its `format`, `table`
    and `scenario`, and the table in `content`. Use it with `async` to get
    the result and its tables from one job.

The `demand` and `candidates` tables are valid inputs. You can edit them in
QGIS and use them as `--demand` and `--candidates` of the next run. The
`demand` table does not have the weight fields of the input.

## Worked example

The example files have 40 demand points and 9 candidate sites around the
city of Groningen. The demand has the segments `car` and `no_car` and the
weight field `elderly`. The site `martini` is required.

1. Import a dataset and compile the profiles. See [Datasets](datasets.md).

2. Solve a p-median problem by car and write all tables.

    ```bash
    netweevil analyze location-allocation \
      --dataset groningen_2026_05 \
      --profile examples/profiles/car_north_nl_2026_05.yml \
      --demand examples/requests/location_allocation/demand.csv \
      --candidates examples/requests/location_allocation/candidates.geojson \
      --mode car_north_nl_2026_05:1800 \
      --problem p-median --facilities 4 \
      --out .netweevil/runs/clinics.gpkg
    ```

    Open `clinics.gpkg` in QGIS. The layer `sites` has the chosen sites. The
    layer `allocation` has one line for each demand point.

3. Solve a coverage problem on three modes through the API.
   `examples/api/location_allocation_coverage.json` has the modes `walk`,
   `bike` and `car`. The segment `no_car` cannot use `car`, and `car` has a
   parking penalty of 180 s. A site covers a point within 900 s on foot,
   600 s by bicycle or 600 s by car. The scenario `elderly` solves again
   with the field `elderly` as the weight.

    ```bash
    netweevil api serve --dataset groningen_2026_05 \
      --default-profile examples/profiles/car_north_nl_2026_05.yml \
      --profile examples/profiles/cycling_north_nl_2026_05.yml \
      --profile examples/profiles/pedestrian_north_nl_2026_05.yml

    curl -s -X POST 'http://127.0.0.1:8080/v1/location-allocation?format=csv&table=sites' \
      -H 'content-type: application/json' \
      --data @examples/api/location_allocation_coverage.json
    ```

4. Add a transit mode with fares.
   `examples/api/location_allocation_transit_fares.json` has a bicycle mode
   and a transit mode on the feed `ovapi_groningen`. The transit impedance
   is `generalized`: the journey time plus a distance fare at 12 EUR for
   each hour. Start the API with `--transit-feed ovapi_groningen` and send
   the file.

The other example files are `location_allocation_p_median.json` (with a
`curve` for 2 to 6 sites), `location_allocation_capacitated.json` (fixed
costs, capacities and fixed mode shares) and
`location_allocation_equity.json` (a p-median for the worst segment).

## Speed

The time is in the layers, not in the solve. A street layer with a cutoff
uses two passes. The first pass finds, on travel time only, the pairs that
can be within the cutoff. The second pass computes the cost of these pairs
on the profile. A smaller cutoff and fewer candidates give smaller layers.
The mode report has `candidate_pairs`, `pairs` and the time of each pass.

For a national GTFS feed, import only the study area. `--clip-dataset`
keeps the trips that call in the area of a street dataset. See
[Import a part of a feed](transit.md#import-a-part-of-a-feed).

```bash
netweevil transit import gtfs-nl.zip --name ovapi_groningen \
  --service-start 2026-12-14 --clip-dataset groningen
```

## See also

- [Service areas](service-areas.md)
- [Transit](transit.md)
- [Cost models](cost-models.md)
- [H3 cells](h3-cells.md)
- `POST /v1/location-allocation` in the [API reference](../api/index.md)
