# Cost models

A cost model adds money to street routing. It gives rates per kilometre and
per minute, a start fee, toll rates and cost zones. A request with a model
can find the fastest route and report its money, find the cheapest route, or
minimize time cost plus money.

A request without `cost_model` is not affected. Its results and its speed do
not change.

## Prerequisites

- An imported dataset and a compiled profile. See
  [Datasets](datasets.md).
- For zones from stored cell layers: a cell layer. See
  [H3 cells](h3-cells.md#cell-layers).

## Route with a cost model

Put the model in a file and give it to an analysis:

```bash
netweevil analyze route --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --request examples/requests/route.json \
  --cost-model examples/cost_models/city_zone.json
```

`--cost-model` is available for `analyze route`, `directions`,
`route-batch`, `od`, `matrix`, `betweenness`, `trip`, `service-area` and
`accessibility`, and for `h3 dispatch`. The file is JSON or YAML. The flag
replaces the `cost_model` field of the request.

In the API, `cost_model` is a field of the request, at the same level as
`avoid` and `vehicle`:

```json
{
  "profile_id": "car_research_v1",
  "request": {
    "route_id": "groningen_cost_model",
    "origin": {"id": "origin", "lon": 6.5362, "lat": 53.2405},
    "destination": {"id": "destination", "lon": 6.5903, "lat": 53.2101},
    "cost_model": {
      "optimize": "generalized",
      "start_fee": 2.5,
      "per_km": 1.4,
      "per_minute": 0.3,
      "value_of_time_per_hour": 18.0,
      "breakdown": true,
      "zones": [
        {
          "id": "center",
          "polygon": [[[6.555, 53.212], [6.575, 53.212], [6.575, 53.225],
                       [6.555, 53.225], [6.555, 53.212]]],
          "entry_charge": 4.0,
          "per_km": 0.5
        }
      ]
    }
  }
}
```

`examples/api/route_cost_model.json` is this request body.

## Model fields

| Field | Default | Meaning |
| --- | --- | --- |
| `optimize` | `fastest` | The objective. See [Objectives](#objectives) |
| `currency` | none | Label of the money unit. It is not interpreted |
| `start_fee` | 0 | Money due once per trip |
| `per_km` | 0 | Money per kilometre |
| `per_minute` | 0 | Money per minute of travel time. Turn and signal delays count |
| `toll_per_km` | 0 | Money per kilometre on toll edges, added to `per_km` |
| `value_of_time_per_hour` | none | Money that one hour of generalized cost is worth. `generalized` requires it |
| `zones` | none | Cost zones. See [Zones](#zones) |
| `breakdown` | `false` | Reports the parts of the money |

## Objectives

| `optimize` | The route minimizes |
| --- | --- |
| `fastest` | The generalized cost of the profile, as without a model. The model only adds the money to the result. A zone `cost_factor` still applies |
| `cheapest` | Money |
| `generalized` | Generalized cost at `value_of_time_per_hour`, plus money |

All three objectives are exact. The engine customizes the hierarchy for the
objective, so route, OD and matrix requests keep the speed of the hierarchy.

## Zones

A zone is an area with its own weights and charges. Exactly one of these
fields gives the area:

| Field | Area |
| --- | --- |
| `polygon` | GeoJSON polygon coordinates: an outer ring and optional holes |
| `cells` | H3 cells `{cell, weight}` of one or more resolutions |
| `layer` | A stored cell layer: `{layer_id, column?}` |
| `surge` | A surge balance: `{demand, supply, config}`. See [Surge](h3-cells.md#surge-balance-demand-and-supply) |

An edge is in a zone when its midpoint is in the zone. A position belongs to
the finest cell that covers it.

| Field | Default | Meaning |
| --- | --- | --- |
| `cost_factor` | 1 | Multiplies the routing objective of the edges in the zone. Time and money in the result do not change. A value below 1 makes the zone attractive |
| `fare_factor` | 1 | Multiplies the `per_km` and `per_minute` money of the model in the zone, and the `start_fee` of an origin in the zone |
| `per_km` | 0 | Money per kilometre in the zone, added to the rate of the model |
| `per_minute` | 0 | Money per minute in the zone, added to the rate of the model |
| `entry_charge` | 0 | Money for each crossing into the zone |
| `value_as` | none | The field that the values of the cells replace |

Zones that overlap multiply their factors and add their charges.

### Values per cell

With `value_as`, each cell gives its own value for one field. The weight of
an inline cell, or the value in the layer column, replaces that field:

```json
{"id": "parking_pressure",
 "layer": {"layer_id": "city", "column": "pressure"},
 "value_as": "cost_factor"}
```

Without `column`, all cells of the layer are in the zone and the fields of
the zone apply. The CLI and the API read the layer when the request
arrives. The routing engine gets cells only.

### Surge as a zone

A surge zone makes the surge multiplier of each cell its `fare_factor`:

```json
{"id": "surge",
 "surge": {"demand": [{"cell": "881fa4a6c9fffff", "weight": 12}],
           "supply": [{"cell": "881fa4a6c9fffff", "weight": 3}],
           "config": {"resolution": 8}}}
```

The multiplier then applies to the distance and time driven in each cell,
and to the start fee of an origin in a surge cell. With `cheapest` or
`generalized`, the route can avoid expensive cells.

### Entry charges

An entry charge applies to each edge that starts outside the zone and ends
inside. A trip that starts in the zone pays no charge. A trip that leaves
the zone and enters again pays twice. When a trip ends on the first edge
into the zone, it pays the part of the charge for the part of the edge it
drives.

## Money in the results

Results report money as cost components:

| Component | Meaning |
| --- | --- |
| `money` | Total money, start fee included |
| `money_start_fee` | Start fee. With `breakdown` |
| `money_distance` | `per_km` money, zone factors included. With `breakdown` |
| `money_time` | `per_minute` money. With `breakdown` |
| `money_toll` | Toll money. With `breakdown` |
| `money_zone.<id>` | Surcharges and entry charges of one zone. With `breakdown` |

The parts sum to `money`. Route summaries, route alternatives, OD pairs and
matrix cells have the components. Segment rows have the money of each
segment, without the start fee.

`total_generalized_cost` is the optimized objective. For `fastest` it is
the generalized cost of the profile. For `generalized` it is in seconds of
generalized cost, with money converted at the value of time. For `cheapest`
it is money in an internal scale. Use the `money` component for money.

## Trips and waypoint routes

A trip (`POST /v1/trip`, `analyze trip`) and a waypoint route
(`POST /v1/waypoints`) accept `cost_model`. In a trip request it is a field
next to `stops`. In a waypoint request it is a field next to `waypoints`.

- The order of the stops minimizes the objective of the model. With
  `cheapest`, the trip has the least money.
- Each leg has the `money` component of its route, without the start fee.
- The result has `money_start_fee` and `total_money`. The start fee is due
  once, at the first stop. `total_money` is the start fee plus the money of
  the legs.

```bash
netweevil analyze trip --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --request examples/requests/trip_cost_model_groningen.json
```

In GeoJSON output, the feature collection has the members
`money_start_fee` and `total_money`.

With `per_minute`, the money of a trip counts the travel time of the legs.
Service time and waiting for a time window are free.

## Matched traces

A trace match (`POST /v1/match`) accepts `cost_model`. The model does not
change the match: the observations decide the path. Each matching gets
`components` with the money of the matched path, as for a route. The start
fee is that of the first matched observation. The travel times are those
of the profile, not the times between the observations.

## Service areas by money or generalized cost

A service-area threshold can bound money or generalized cost:

| `metric` | `limit` is | Needs `cost_model` |
| --- | --- | --- |
| `money` | Money of the path from the origin, without the start fee | Yes |
| `generalized_cost` | The objective of the model. Without a model, the generalized cost of the profile | No |

```bash
netweevil analyze service-area --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --request examples/requests/service_area_money.json
```

The request above gives the network that 5 and 10 units of money reach:

```json
{"thresholds": [{"id": "five_euro", "limit": 5.0, "metric": "money"},
                {"id": "ten_euro", "limit": 10.0, "metric": "money"}],
 "cost_model": {"start_fee": 2.5, "per_km": 1.4, "per_minute": 0.3}}
```

- The start fee is not part of the bound. To include it, subtract it from
  the limits.
- With `generalized_cost` and the objective `cheapest`, the limit is in the
  internal money scale of the model. Use `money` for a money bound.
- In the result, the `cost_from_origin` and `cost_to_destination` of a
  segment are in the unit of the threshold. `segment_travel_time_s` stays in
  seconds.
- All thresholds of one request must have the same metric when one of them
  is `money` or `generalized_cost`.
- The model must charge the network: `per_km`, `per_minute`, `toll_per_km`
  or a zone charge. A model with only a `start_fee` is rejected for `money`.

The API rejects these requests with a message that says why:

- A `cost_model` with `travel_time_s` or `distance_m` thresholds. The model
  cannot change those areas.
- A `money` or `generalized_cost` threshold with `departure_time`,
  `arrive_by`, a scenario or overlays. These bounds are static.
- A `generalized_cost` threshold on a profile with
  `destination_only_penalty_s`. Use `money` or `travel_time_s`.
- A `cost_model` in a service area sequence.

Search expansion (`POST /v1/expansion`) supports `travel_time_s` and
`distance_m` only.

## Accessibility by money or generalized cost

An accessibility request has the field `impedance`:

| `impedance` | `thresholds_s` and `max_travel_time_s` are |
| --- | --- |
| `travel_time` (default) | Seconds |
| `money` | Money under the `cost_model`, without the start fee |
| `generalized_cost` | The objective of the `cost_model`, or the generalized cost of the profile |

```bash
netweevil analyze accessibility --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --origins examples/requests/matrix_origins.csv \
  --destination shops=examples/requests/matrix_destinations.csv \
  --impedance money --thresholds-s 5,10 --max-travel-time-s 15 \
  --cost-model examples/cost_models/city_zone.json
```

`examples/api/accessibility_money.json` is a request body for
`POST /v1/accessibility`. Put the `cost_model` in the origin point set.

The field names do not change with the impedance. With `money`,
`thresholds_s`, `max_travel_time_s` and `nearest_travel_time_s` hold money.
The result has `impedance` when it is not `travel_time`.

The same limits as for service areas apply: the request must be static, and
`generalized_cost` is not available with `destination_only_penalty_s`. A
`cost_model` with the impedance `travel_time` is rejected.

## Timed, scenario and traffic requests

A route request can combine `cost_model` with `departure_time`, a scenario,
overlays, `approximation` and traffic. The tests cover these cases for
single routes:

| Request | With a cost model |
| --- | --- |
| `departure_time` without time-dependent data | Same route, objective and money as the static request |
| Scenario or overlay | The search minimizes the objective of the model on the changed network. Closures hold. Distance money follows the route. Time money uses the travel time of the route |
| `approximation: {epsilon}` | The bound holds on the objective of the model: the objective of the route is at most `1 + epsilon` times the optimum |
| Traffic (`traffic` profile of `api serve`) | The route minimizes the objective at the traffic travel times. `per_minute` money uses the traffic travel time |

Zone rates per minute are an exception. See [Limits](#limits).

## Pareto routes and budgets

`pareto` and `constraints` work with the money that edges accrue. Its
component name is `money_edges`:

```json
{"cost_model": {"per_km": 1.4, "toll_per_km": 0.2},
 "pareto": {"component": "money_edges", "max_routes": 8}}
```

The result has the routes that are not dominated in objective and edge
money. `money_edges` excludes the start fee and the base `per_minute`
money, which depend only on the trip and its travel time. Each route of
the result reports its total `money`. `money_edges` is not available with
`breakdown`.

## Dispatch pricing

`POST /v1/dispatch` and `h3 dispatch` accept `cost_model`. The trips then
route under the model. The metered money of each trip is its fare before
the vehicle type factor, the minimum fare and the surge multiplier of the
pickup:

```bash
netweevil h3 dispatch --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --request examples/requests/dispatch_cost_model_groningen.json
```

`--cost-model FILE` replaces the model of the request. With a `cost_model`,
the `base_fare`, `per_km` and `per_minute` of `pricing` must be zero.
Without a `cost_model`, `pricing` works as before: its rates are a cost
model without zones. `examples/api/dispatch_cost_model.json` is a request
body for the API.

## Supported requests

| Request | Cost model |
| --- | --- |
| Route, directions, route batch | Yes |
| OD pairs, matrix | Yes. Each pair or cell has `money` |
| Trip, waypoints | Yes. Each leg has `money`. The result has `money_start_fee` and `total_money` |
| Trace matching | Yes. Each matching has `components`. The match does not change |
| Service area | With `money` or `generalized_cost` thresholds. Rejected with `travel_time_s` or `distance_m` thresholds |
| Accessibility | With `impedance: money` or `generalized_cost`. Rejected with `travel_time` |
| Betweenness | Yes. The paths minimize the objective. No money is reported |
| Dispatch | Yes |
| Service area sequence | Rejected |

A request vehicle that changes the usable edges applies first. An avoid set
and a cost model can be in one request.

## Speed

The first request with a model customizes the hierarchy for it. On a
network of 1.8 million edges this takes about 0.5 to 0.9 s with 16 threads.
The prepared engine keeps the four most recent models per profile. Later
requests with the same model have the speed of requests without a model.
The cache key is the model document, so two models that differ in one
value are two entries.

`netweevil bench cost-model` measures the preparation time, the route
latency and the matrix time with and without a model:

```bash
netweevil bench cost-model --dataset north_nl_2026_05_10 \
  --profile examples/profiles/car_north_nl_2026_05.yml \
  --corpus examples/perf/north_nl_routes.csv \
  --cost-model examples/cost_models/city_zone.json --matrix-size 300
```

## Rust API

`PreparedRoutingEngine::cost_matrix` returns the optimized cost, the travel
time, the distance and the money of all pairs as flat arrays:

```rust
let matrix = engine.cost_matrix(&CostMatrixRequest {
    origins: &origins,
    destinations: &destinations,
    snap: SnapOptions::default(),
    cost_model: Some(&model),
})?;
let money = matrix.money.as_ref().unwrap()[matrix.index(row, column)];
```

It does not build a result object for each cell. `cost_model_engine`
returns the cached engine of a model. `ResolvedCostModel::min_cost_scale`
is a lower bound of the ratio between the objective of the model and the
generalized cost of the profile, for searches that need a lower bound.

## Limits

- Turn and signal delays pay the base `per_minute` rate. A zone
  `fare_factor` or `per_minute` applies to the travel time on the edges
  only.
- An edge belongs to a zone as a whole, by its midpoint.
- Zones have no time of day. In a timed request, the zone money per minute
  uses the static travel times of the profile.
- Money per edge is stored in single precision. Totals are exact to about
  six significant digits.
- Money and generalized-cost bounds of service areas and accessibility are
  static. They take no `departure_time`, scenario or overlay.
- These bounds use the fixed-point weights of the hierarchy. Money is
  scaled so that the rounding per edge is as fine as for travel times
  (1/1024 s).

## Related pages

- [Routing](routing.md).
- [Batch analysis](batch-analysis.md).
- [H3 cells](h3-cells.md).
- [Benchmarking](benchmarking.md).
