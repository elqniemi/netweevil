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
`route-batch`, `od`, `matrix` and `betweenness`, and for `h3 dispatch`. The
file is JSON or YAML. The flag replaces the `cost_model` field of the
request.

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
| Betweenness | Yes. The paths minimize the objective. No money is reported |
| Dispatch | Yes |
| Accessibility, service area, service area sequence | Rejected |
| Waypoints, trace matching | Rejected |
| Trip optimization | No `cost_model` field |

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

## Related pages

- [Routing](routing.md).
- [Batch analysis](batch-analysis.md).
- [H3 cells](h3-cells.md).
- [Benchmarking](benchmarking.md).
