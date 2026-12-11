# Historical and live traffic

This guide shows how to route motor vehicles with time-of-week historical
speeds and with live speed or closure updates. Requests with a
`departure_time` use the traffic data. Requests without a time use the
free-flow speeds of the profile.

```mermaid
flowchart LR
    A[Traffic source<br/>YAML/JSON + CSV] -->|traffic import| B[Traffic bundle<br/>keyed by source feature id]
    B -->|api serve --traffic| C[Bucket engines<br/>CCH customized per time-of-week bucket]
    D[POST /v1/traffic/live] --> E[Background worker]
    E -->|merge, customize, publish| C
    F[Timed request] --> G{traffic mode}
    G -->|auto / historical| C
    G -->|time_dependent| H[Exact time-dependent engine]
    C --> I[Route on bucket metric,<br/>integrate ETA along the path]
    H --> J[Result with service.traffic]
    I --> J
```

## Prerequisites

- An imported dataset.
- A profile of a motorized mode: car, taxi, motorcycle, moped, HGV or bus.
- A traffic source document, or `traffic synthesize` to make test data.

## Write a traffic source

A traffic source is a YAML or JSON document. Patterns are weekly speed
profiles. Assignments bind a pattern to a directed source feature. The
feature id is the OSM way id for OSM imports, and the mapped feature id
otherwise.

```yaml
traffic_id: groningen_synthetic
timezone: Europe/Amsterdam   # IANA zone of the time-of-week buckets
bucket_minutes: 15           # must divide 60, so clock changes fall on boundaries
patterns:
  - id: arterial_peak
    # One day of buckets (repeated Monday to Sunday) or a full week from
    # Monday 00:00. 0 means "no observation": the profile speed applies.
    speeds_kph: [50, 50, ...]
    weekend_speeds_kph: [50, 50, ...]   # optional, with a one-day profile
assignments:
  - {feature_id: 4463602, direction: both, pattern: arterial_peak}
assignments_csv: assignments.csv        # feature_id,direction,pattern_id
patterns_csv: patterns.csv              # pattern_id,speeds_kph (space separated)
```

| Field | Meaning |
| --- | --- |
| `traffic_id` | Id of the traffic set. `--name` on import replaces it |
| `timezone` | IANA time zone of the buckets |
| `bucket_minutes` | Bucket width in minutes. Must divide 60 |
| `patterns[]` | `{id, speeds_kph, weekend_speeds_kph?}` |
| `patterns_csv` | CSV with `pattern_id,speeds_kph`, relative to the document |
| `assignments[]` | `{feature_id, direction, pattern}` |
| `assignments_csv` | CSV with `feature_id,direction` and `pattern_id` or `speeds_kph`, relative to the document |
| `cell_assignments[]` | `{cell, pattern, road_classes?}`. See [Assign patterns by H3 cell](#assign-patterns-by-h3-cell) |
| `cell_assignments_csv` | CSV with `cell,pattern_id` and an optional `road_classes` column, relative to the document |

`direction` is `forward`, `backward` or `both`, relative to the source
geometry. An assignment CSV can have a `speeds_kph` column instead of
`pattern_id` for per-segment data. The bundle stores identical speed vectors
once.

!!! note
    Assignments and live updates use `feature_id`. There is no `way_id`
    alias.

### Assign patterns by H3 cell

When you have speeds for areas and not for roads, assign a pattern to
[H3 cells](h3-cells.md). A cell assignment applies to the features of the
dataset that motor vehicles can use and that are in the cell.

```yaml
cell_assignments:
  # Main roads of a region (resolution 6).
  - {cell: 86196d85fffffff, pattern: arterial_peak, road_classes: [primary, secondary]}
  # All other roads of the same region.
  - {cell: 86196d85fffffff, pattern: region_peak}
  # One neighbourhood (resolution 8) is slower.
  - {cell: 88196d85ebfffff, pattern: centre_peak}
cell_assignments_csv: cells.csv   # cell,pattern_id[,road_classes]
```

| Rule | Behavior |
| --- | --- |
| Cells of different resolutions overlap | The finest cell applies |
| A cell has more than one assignment | The first assignment that includes the road class of the edge applies. Put an assignment without `road_classes` last |
| A feature is in more than one cell | The feature gets the pattern that covers most of its length |
| A feature has an entry in `assignments` | The feature assignment applies, not the cell |

`road_classes` takes `motorway`, `trunk`, `primary`, `secondary`,
`tertiary`, `residential`, `service` and `track`. In the CSV, separate the
classes with spaces.

`traffic import` resolves the cells to feature assignments for the dataset.
The bundle contains only feature assignments. Thus cells do not change the
speed of requests. Import the source again after you import a new version of
the dataset.

`examples/traffic/groningen_cells.yml` is a source that uses cells only.

## Import traffic

1. Import the source for a dataset:

    ```bash
    netweevil traffic import examples/traffic/groningen_synthetic.yml --dataset groningen
    ```

2. List the traffic sets:

    ```bash
    netweevil traffic list
    ```

The import reports how many directed features and edges of the dataset
match. It writes the bundle to
`.netweevil/bundles/traffic/traffic-<id>.bin` and a manifest under
`.netweevil/traffic/`. The bundle uses the sectioned format: patterns as
delta varints, feature ids as gaps. Its key is the source feature id. Thus it
binds to a re-imported or updated dataset at load time.

### Make synthetic test data

`examples/traffic/groningen_synthetic.yml` is synthetic test data, not
observations. It has road-class free-flow speeds with weekday morning and
evening dips, a milder weekend and four speed variants per class. This
command made it:

```bash
netweevil traffic synthesize --dataset groningen --name groningen_synthetic \
  --out examples/traffic/groningen_synthetic.yml
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--dataset`, `--name`, `--out` | required | Dataset, traffic set id and output document. Assignments go to `<stem>_assignments.csv` |
| `--timezone` | `Europe/Amsterdam` | IANA time zone of the patterns |
| `--bucket-minutes` | 15 | Bucket length |
| `--classes` | `motorway,trunk,primary,secondary` | Road classes that get patterns. Also `tertiary`, `residential`, `service` |
| `--variants` | 4 | Speed-scale variants per road class |

## Serve with traffic

1. Start the API with a traffic set:

    ```bash
    netweevil api serve --dataset groningen \
      --default-profile examples/profiles/car_north_nl_2026_05.yml \
      --traffic groningen_synthetic
    ```

2. Send a route with a `departure_time`, for example
   `examples/api/route_traffic.json`.

The API saves the selection in `.netweevil/workspace.json` (`traffic`). The
console activation request accepts a `traffic` field. Without `--traffic`,
live updates still work on top of the profile speeds.

## How speeds change costs

An observed speed `v` changes the profile time `t` of an edge:

| Profile mode | New time `t'` |
| --- | --- |
| Car, taxi, motorcycle | `length / v` |
| HGV, bus, moped | `max(t, length / v)`. These modes keep their own limits |
| Bicycle, foot | No change |

Ferries ignore traffic. The generalized cost changes by
`time_weight * (t' - t)`, with a floor at zero. This is the same rule that
the exact temporal engine uses for `SpeedFactor` schedules.

## Request field `traffic`

The `traffic` field, next to `departure_time`, selects the behavior:

| `traffic` | Behavior |
| --- | --- |
| `auto` (default) | Departure-bucket CCH with the live updates valid at departure |
| `historical` | Departure-bucket CCH. Ignores live updates |
| `time_dependent` | Exact time-dependent label-setting with traffic (routes only) |
| `off` | Ignores traffic |

Without loaded traffic data, all modes behave like `off`.

### Departure-bucket routing

The engine chooses the route on the CCH customized for the time-of-week
bucket of the departure, plus the live entries valid at that instant. The
route is exact for that metric. Equivalence tests compare it with the exact
engine on the same per-edge metric.

The engine then integrates the arrival time, the entry and exit times of each
segment, and the cost along the chosen path. It uses the speed in force at
each instant, across bucket boundaries and live expiries. The integration is
FIFO: a later entry to an edge never exits earlier.

Imported time rules (opening hours, closures) apply during the integration.
If the path is closed at a later entry time, the request falls back to the
exact time-dependent engine.

!!! note
    This is not full time-dependent optimality. A trip that crosses into a
    slower bucket can have a better alternative that the departure metric
    cannot see. The response reports `bucket_boundaries_crossed`. Zero means
    that the departure metric held for the full trip. With 15-minute buckets
    on a province network, peak ETAs differ from the bucket metric's own
    travel time by a few percent on average.

### Exact time-dependent routing

`traffic: time_dependent`, `arrive_by`, scenarios and overlays use the exact
label-setting engine. It integrates traffic speeds along each edge, including
live closures. A traveller can wait out a closure when the profile allows
waiting. Live expiries round up to whole minutes for that reason. The engine
is optimal for the full time-dependent cost, but slow: seconds to tens of
seconds per route on a province network.

The request field `approximation` makes this search goal-directed and
permits a bounded excess cost. See
[Approximate time-dependent routes](multilayer-temporal-routing.md#approximate-time-dependent-routes).
With traffic, the lower bound uses the highest historical speed of each
edge in the time-of-week buckets that the trip can meet. In a sharp peak
the real speeds are far below that bound. Then a small `epsilon` saves
little, and `epsilon` values of 0.25 to 1 are necessary for fast answers.
A live speed above the historical speeds of its edge makes the request
exact. The default mode `auto` does not use the field: its answer stays the
route for the traffic speeds at the departure time, and the result reports
`applied: false` without a `max_cost_ratio`.

Full time-dependent CCH variants (time-dependent CCH, CATCHUp) would close
that gap. They store piecewise-linear functions per arc. Per-bucket scalar
customizations use the existing hierarchy and exactness tests without
change.

### Batches

OD batches, matrices and service areas with a `departure_time` run on the
departure-bucket engine. Their costs and times come from the bucket metric.
The engine does not integrate them over the trip.

!!! warning
    Time-dependent batches with traffic are not supported. Set
    `traffic: off` to use the exact temporal engine without traffic.

### Combinations

| Combination | Result |
| --- | --- |
| Component constraints and Pareto routes | Error |
| Failure-mode fallbacks | Error |
| Engine modes other than `auto` | Error |
| Request-defined profiles | Traffic ignored |
| `/v1/directions` | Traffic ignored |
| Holiday calendar | Affects imported rules, not the speed buckets |

## Engines and caching

Each motorized profile keeps a least-recently-used cache of customized
engines. Set `NETWEEVIL_TRAFFIC_CACHE_ENTRIES` to an integer from 1 to 64 to
change the size. The default is 4.

- Buckets whose speed columns are identical across all patterns share one
  engine. The Groningen example has 30 distinct metrics in its 672 buckets.
- Concurrent requests for an uncached bucket wait for one customization.
- Engines that differ from the profile only in speeds share the adjacency,
  spatial index and hierarchy arrays of the profile engine. A live closure
  changes the adjacency and builds a full graph.

As a guide, on a province network, one bucket engine takes a few hundred
milliseconds to prepare. It uses about 200 MiB of memory. The first request
in a new bucket pays the customization. Later requests take a few
milliseconds.

## Live updates

=== "HTTP"

    ```bash
    curl -X POST 'http://127.0.0.1:8080/v1/traffic/live?wait=true' \
      -H 'content-type: application/json' \
      -d '{"updates": [
            {"feature_id": 4463602, "closed": true, "ttl_s": 1800},
            {"feature_id": 6348460, "direction": "forward", "speed_kph": 12, "expires_at": "2026-10-05T09:00:00+02:00"}
          ]}'
    curl -X DELETE 'http://127.0.0.1:8080/v1/traffic/live?wait=true'
    curl http://127.0.0.1:8080/v1/traffic
    ```

=== "HTTP, by H3 cell"

    ```bash
    curl -X POST 'http://127.0.0.1:8080/v1/traffic/live?wait=true' \
      -H 'content-type: application/json' \
      -d @examples/api/traffic_live_cells.json
    ```

=== "CLI"

    `netweevil traffic route` runs one traffic-aware route. `--live` applies
    a JSON list of live updates before routing.

    ```bash
    netweevil traffic route --dataset groningen \
      --profile examples/profiles/car_north_nl_2026_05.yml \
      --traffic groningen_synthetic \
      --request examples/api/route_traffic.json \
      --departure-time 2026-10-05T17:30:00+02:00 \
      --mode time-dependent \
      --live updates.json
    ```

    `--live-at` sets the receipt time of the live updates (default: now).
    `--mode` replaces the `traffic` field of the request. `--out` writes the
    JSON result.

### Update fields

| Field | Default | Meaning |
| --- | --- | --- |
| `feature_id` | required | Source feature id |
| `direction` | `both` | `forward`, `backward` or `both` |
| `speed_kph` | none | Observed speed. Replaces the historical and profile speed |
| `closed` | `false` | The feature is impassable while the update is valid |
| `clear` | `false` | Removes the live state of the feature |
| `expires_at` | none | RFC 3339 expiry |
| `ttl_s` | 900 | Validity after receipt, when `expires_at` is absent |

Each update sets exactly one of `closed: true`, `speed_kph` or `clear: true`.
Validity starts at receipt. Set `"replace": true` on the batch to replace all
live entries. Otherwise, updates merge, and later updates win per directed
feature. The API rejects an invalid batch with HTTP 400 before it queues the
batch. `DELETE /v1/traffic/live` removes all live entries.

`examples/api/traffic_live_updates.json` slows one way and closes another.

### Live updates by H3 cell

A batch can contain `cell_updates`. Each entry applies one update to all
features in a set of [H3 cells](h3-cells.md) that motor vehicles can use.
Use it for an area closure, a flood, an event or a slow zone.

```json
{
  "cell_updates": [
    {"cells": ["87196d85effffff"], "road_classes": ["residential", "service"], "speed_kph": 15},
    {"cells": ["88196d85ebfffff", "88196d85e9fffff"], "closed": true, "ttl_s": 3600}
  ]
}
```

| Field | Default | Meaning |
| --- | --- | --- |
| `cells` | required | H3 cell ids. The resolutions can be different |
| `road_classes` | all | Road classes that the update covers |
| `speed_kph`, `closed`, `clear`, `expires_at`, `ttl_s` | | Same as for a feature update |

A feature is in a cell when the midpoint of one of its edges is in the cell.
The service changes the cell updates into feature updates when it receives
the batch. It applies them in the order of the list, thus a later entry wins
for a feature that is in two entries. Put the entry for the larger area
first. The service applies `updates` last, thus an entry in `updates` for
the same feature wins. `GET /v1/traffic` counts the features, not the cells.

`examples/api/traffic_live_cells.json` slows the minor roads of a district
and closes two cells in it.

### Publication

One background worker applies the batches:

1. It merges the queued batches.
2. It customizes the engine of each motorized profile for the current bucket
   with the new live state.
3. It publishes the new snapshot.

Requests that run during that time keep the previous snapshot and engines.
No request waits for the customization. Without `?wait=true`, the endpoint
answers `202 Accepted`. With `?wait=true`, it answers after publication.

The same worker prepares engines about 60 s before each bucket boundary and
live expiry. Thus the first request after the boundary finds a ready engine.
A workspace reload (`/v1/workspace/reload`, dataset updates) carries the live
state over to the new runtime.

## Traffic in a scenario

A `traffic` change of the [scenario planner](scenario-planner.md) changes speeds
for one request or one plan. The server keeps its traffic data, and no import is
needed:

```json
{"id": "detour", "changes": [
  {"kind": "traffic", "where": {"names": ["Hereweg"]}, "factor": 0.6},
  {"kind": "traffic", "where": {"features": [7372849]}, "closed": true,
   "when": {"hours": ["08:00-10:00"]}}
]}
```

- `speed_kph` replaces the measured speed, `factor` multiplies it, and `closed`
  is an incident. Values can differ by time of the week.
- `updates` takes the states of `POST /v1/traffic/live` for this scenario only.
  `"live": "ignore"` leaves out the live states of the server.
- `set` uses another imported traffic set.
- A lower speed limit of a scenario holds for measured speeds too. A higher one
  does not change them.

See [Traffic](../concepts/scenarios.md#traffic-demand-places-and-indoor-kinds)
for the rules.

## Result

Responses of traffic-aware analyses carry `service.traffic`. It reports:

- the engine and the departure bucket;
- the live version and the live entries applied;
- the cache hit or miss and the preparation time;
- the bucket boundaries crossed.

## Benchmark traffic

```bash
netweevil bench traffic --dataset groningen \
  --profile examples/profiles/car_north_nl_2026_05.yml \
  --traffic groningen_synthetic --corpus examples/perf/groningen_routes.csv --verify-exact
```

See [Benchmarking](benchmarking.md#benchmark-traffic) for the flags.

## Related pages

- [Routing](routing.md).
- [Multilayer and temporal routing](multilayer-temporal-routing.md) for
  scenarios and time rules.
- [Simulation](simulation.md) for agent-based congestion.
- [HTTP API reference](../api/reference.md) for the full schema.
