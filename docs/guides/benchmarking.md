# Benchmarking

`netweevil bench` measures routing throughput and latency in the process or
over HTTP. It also compares two runs. It reads compiled bundles and does not
change them.

## Prerequisites

- An imported dataset and a compiled profile.
- For HTTP benchmarks: a running server. Use a release build for
  measurements.

## Make a route corpus

A corpus is a CSV file of origin-destination pairs. `bench corpus` makes a
deterministic corpus:

1. It samples coordinates inside the topology bounds, or inside `--bbox`.
2. It snaps both ends with the engine's own snapping.
3. It keeps a pair only when both ends snap and share a connected component.
4. It sorts pairs into straight-line distance buckets: `short` (< 5 km),
   `medium` (5–30 km) and `long` (> 30 km).

The buckets keep one route length from dominating the aggregate. A seeded
SplitMix64 generator drives the sampling. The same `--seed`, dataset and
profile give the same file.

```bash
netweevil bench corpus \
  --dataset north_nl_2026_05_10 \
  --profile examples/profiles/car_north_nl_2026_05.yml \
  --count 1000 --seed 42 \
  --out examples/perf/north_nl_routes.csv
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--count` | 1000 | Number of routes |
| `--seed` | 42 | Random seed |
| `--bbox` | topology bounds | `min_lon,min_lat,max_lon,max_lat` |

### Corpus format

```text
id,source_lon,source_lat,target_lon,target_lat,bucket
```

`bucket` is optional. When it is absent, the reader derives it from the
straight-line distance. Ids must be unique. Coordinates must be finite WGS84
longitude and latitude.

!!! note
    A corpus belongs to the dataset that it was sampled from. Coordinates
    outside the coverage of a dataset do not snap. They count as failures.

### Checked-in corpora

| File | Area | Notes |
| --- | --- | --- |
| `examples/perf/north_nl_routes.csv` | Northern Netherlands | 1000 pairs, seed 42, short, medium and long |
| `examples/perf/ile_de_france_routes.csv` | Île-de-France | Medium and long car routes |
| `examples/perf/groningen_routes.csv` | Groningen | Short urban routes |
| `examples/perf/paris_routes.csv` | Paris | Short urban routes |

## Measure in the process

`bench run` measures a workload against one shared engine. `--concurrency`
uses scoped threads over that engine. Thus the numbers show the engine under
load, not N independent processes.

```bash
netweevil bench run \
  --dataset north_nl_2026_05_10 \
  --profile examples/profiles/car_north_nl_2026_05.yml \
  --corpus examples/perf/north_nl_routes.csv \
  --engine accelerated \
  --workload route \
  --concurrency 16 --warmup 50 \
  --json /tmp/route-c16.json
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--engine` | `accelerated` | `accelerated` uses the CCH bundle. `exact` searches the exact graph |
| `--workload` | `route` | See the workload table |
| `--concurrency` | 1 | Requests at the same time |
| `--warmup` | 0 | Untimed requests before the measurement |
| `--iterations` | 1 | Passes over the corpus |
| `--limit` | none | Uses only the first N rows |
| `--matrix-size` | 100 | Side length of the `matrix` workload |
| `--threshold-s` | 900 | Time limit of the `service-area` workload |
| `--service-area-output` | `network` | `network` (summary without geometry) or `polygon` (isochrone polygons with geometry) |
| `--barebones` | off | Runs the route workloads as [barebones routes](routing.md#barebones-routes). `route-geometry` then asks for a 6-digit polyline |
| `--json` | none | Writes the report |

| Workload | Meaning |
| --- | --- |
| `route` | Point-to-point routes, summaries only |
| `route-geometry` | Point-to-point routes with full geometry |
| `matrix` | One N×N matrix over the first `--matrix-size` corpus origins |
| `service-area` | One service area per corpus row at `--threshold-s` |

Route workloads request summaries only. Thus the timings measure the search,
not geometry serialization. Use `route-geometry` to measure the geometry
path.

A `--barebones` report keeps the workload name. Thus `bench compare` can
compare it with a full-route report of the same corpus.

`--engine exact` ignores the CCH acceleration bundle. Use it to see what the
acceleration gives. Use `--limit` when the exact engine is slow.

Each run reports the request count, failures, wall time, throughput,
p50/p90/p95/p99/max latency, cold engine-load time and peak RSS (`VmHWM`).
It breaks these down per distance bucket.

## Measure a running server

```bash
netweevil bench http --url http://127.0.0.1:8080 \
  --corpus examples/perf/north_nl_routes.csv \
  --backend netweevil --concurrency 16 --json /tmp/http-c16.json

netweevil bench http --url http://127.0.0.1:5000 \
  --corpus examples/perf/north_nl_routes.csv \
  --backend osrm --osrm-profile driving --concurrency 16 --json /tmp/osrm-c16.json

netweevil bench http --url http://127.0.0.1:8002 \
  --corpus examples/perf/north_nl_routes.csv \
  --backend valhalla --valhalla-costing auto --concurrency 16 --json /tmp/valhalla-c16.json
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--url` | `http://127.0.0.1:8080` | Base URL of the server |
| `--backend` | `netweevil` | `netweevil` (`POST /v1/route`), `netweevil-barebones` (`POST /v1/route/barebones`), `osrm` or `valhalla` |
| `--geometry` | off | NetWeevil backends only. Asks for `full` geometry, or a 6-digit polyline from the barebones route. The report workload is then `route-geometry` |
| `--profile-id` | server default | `profile_id` for the NetWeevil API |
| `--osrm-profile` | `driving` | OSRM profile path segment |
| `--valhalla-costing` | `auto` | Valhalla costing model |
| `--concurrency`, `--warmup`, `--iterations`, `--limit` | as `bench run` | As for `bench run` |
| `--request-interval-ms` | 0 | Minimum interval between request starts. Requires `--concurrency 1` |
| `--timeout-s` | 300 | Timeout per request |
| `--json` | none | Writes the report |

- The `osrm` backend calls
  `GET /route/v1/{profile}/{lon},{lat};{lon},{lat}?overview=false&radiuses=500;500`.
  It reads `routes[0].duration` and `routes[0].distance`.
- The `valhalla` backend posts to `/route`. It requests OSRM output with no
  shape or directions, and reads the same fields. Its location search cutoff
  is 500 metres.
- HTTP status failures count separately from routing failures. Thus a broken
  server does not look like a fast one.
- The client has no TLS. Use plain `http://` endpoints.
- HTTP requests identify the client as NetWeevil.

!!! warning
    For a remote endpoint, obey its usage policy. For example,
    `--request-interval-ms 1100` with `--concurrency 1` spaces request starts
    by at least 1.1 seconds. The reported latency excludes this delay.
    Throughput includes it and thus measures the imposed rate.

## Measure bulk requests: JSON against Arrow

`bench bulk` sends one bulk request to a running server through the JSON
endpoint and through the [Arrow endpoint](../api/arrow.md), and compares the
values that both return.

```bash
netweevil bench bulk --url http://127.0.0.1:8080 \
  --corpus /tmp/corpus.csv --workload matrix --size 1000 --iterations 5
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--workload` | none | `matrix` (`size` x `size`), `routes` (`size` barebones routes), `od` (`size` pairs) or `service-area` (polygons of `size` origins) |
| `--size` | 1000 | Matrix side, pair count or origin count. The corpus must have that many rows |
| `--backends` | `json,arrow` | Interfaces to measure, in this order in each iteration |
| `--iterations` | 3 | Repetitions. The report gives the median, minimum and maximum |
| `--threshold-s` | 600 | Travel-time limit of the `service-area` workload |
| `--profile-id` | server default | `profile_id` for the API |
| `--json` | none | Writes the report |

- A time runs from the start of the request to the moment the client holds
  the values as arrays. Thus JSON decoding counts.
- The JSON backend splits a request that is above a limit of the JSON
  endpoint (4,000,000 matrix cells, a 2 MB request body) into several
  requests. The `requests` column shows how many.
- `data MiB` is the size of the response bodies for JSON, and the memory of
  the decoded arrays for Arrow.
- After the timing the tool compares the values of every backend with the
  first one: which pairs have a result, the largest relative difference of
  times and costs, the largest difference of distances, and the geometries
  of service areas.

## Compare two reports

Compare two reports from the same corpus. The output shows latency per bucket
next to route-quality agreement. Thus you can see a speed gain that changes
the routes.

```bash
netweevil bench compare --baseline /tmp/http-c16.json --candidate /tmp/osrm-c16.json
```

The comparison rejects reports whose selected rows or workload settings
differ, including the matrix size and the service-area threshold.

## Report contents

JSON reports carry:

- the selected corpus coordinates, ids and distance buckets;
- the git commit, dataset, profile, engine and all settings;
- one record per request: `id`, `ok`, `latency_ms`, `duration_s`,
  `distance_m` and the NetWeevil `generalized_cost`.

Matrix records also include succeeded, failed and ignored cell counts. A
successful matrix request can contain unreachable cells.

Reports require the current schema. Make them again after a schema change.
Store reports under `.netweevil/reports/` or outside the checkout.

## Benchmark trip optimization

`bench trip` measures trip optimization on real stop matrices. For each size,
the first N corpus origins that can reach each other form a roundtrip. It
reports the matrix time and the default solve. It also reports the gap to
three references:

- Held–Karp, for small sizes;
- the best of several longer seeded runs;
- the assignment lower bound.

```bash
netweevil bench trip --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --corpus /tmp/groningen-2000.csv --sizes 10,50,200,1000 --json /tmp/trip.json
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--sizes` | `10,50,200,1000` | Stop counts |
| `--reference-runs` | 8 | Seeded reference runs for large sizes |
| `--reference-factor` | 5 | Iteration multiplier of each reference run |
| `--bound-max-size` | 1000 | Skips the O(n³) assignment bound above this size |

See [Trip optimization](trip-optimization.md#quality).

## Benchmark transit

`bench transit` measures transit routes (depart-at and arrive-by) and service
areas between stops that a seed picks. The same feeds and options give the
same requests.

```bash
netweevil bench transit --feed ovapi_groningen \
  --datetime 2026-12-14T08:00:00 --json transit.json
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--feed`, `--feed-set`, `--realtime` | one is required | The feeds, as in `analyze transit-route` |
| `--count` | 100 | Number of routes of each kind |
| `--service-areas` | 20 | Number of service areas |
| `--search-window-s` | 14400 | Search window of the routes |
| `--max-travel-time-s` | 3600 | Longest journey of a service area |
| `--repeat` | 3 | Runs of each request; the fastest counts |
| `--seed` | 1 | Seed of the requests |

Each row has a digest of the results. Two builds that answer the same give
the same digest.

## Benchmark traffic

`bench traffic` measures bucket customization, live swaps and route latency
with traffic.

```bash
netweevil bench traffic --dataset groningen \
  --profile examples/profiles/car_north_nl_2026_05.yml \
  --traffic groningen_synthetic --corpus examples/perf/groningen_routes.csv --verify-exact
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--departures` | four times on 4 and 5 October 2026 | Departures whose buckets are customized and routed |
| `--live-batches` | `1,100,1000` | Live batch sizes, alternating closures and slowdowns |
| `--verify-exact` | off | Compares bucket routes with the exact engine on the same metric |
| `--time-dependent-routes` | 0 | Corpus routes to time with the exact time-dependent engine |
| `--passes` | 5 | Passes over the corpus per measurement |
| `--json` | none | Writes the report |

## Compare with a local OSRM

`scripts/fetch_osrm_benchmark.py` downloads the pinned official OSRM Linux
amd64 image. It verifies the manifest and layer hashes. It extracts only the
binaries and Lua profiles. It needs Python 3.11 or later and no container
daemon. The default output directory is `/tmp/netweevil-osrm-image`. Use
`--out` to choose another.

1. Fetch OSRM and prepare the extract:

    ```bash
    python3 scripts/fetch_osrm_benchmark.py --out .netweevil/benchmarks/osrm-image
    OSRM=.netweevil/benchmarks/osrm-image
    DATA=.netweevil/benchmarks/osrm-data
    mkdir -p "$DATA"

    "$OSRM/usr/local/bin/osrm-extract" -t 2 -p "$OSRM/opt/car.lua" \
      -o "$DATA/north_nl.osrm" datasets/north_nl_2026_05_10_routing.osm.pbf
    "$OSRM/usr/local/bin/osrm-partition" -t 2 "$DATA/north_nl.osrm"
    "$OSRM/usr/local/bin/osrm-customize" -t 2 "$DATA/north_nl.osrm"
    ```

2. Start OSRM:

    ```bash
    "$OSRM/usr/local/bin/osrm-routed" --algorithm mld \
      --ip 127.0.0.1 --port 15001 --threads 1 "$DATA/north_nl.osrm"
    ```

3. Start NetWeevil on the same extract in another terminal.
4. Run both HTTP benchmarks one after the other on an idle machine:

    ```bash
    netweevil bench http --backend osrm --url http://127.0.0.1:15001 \
      --corpus examples/perf/north_nl_routes.csv --concurrency 1 --warmup 20 --iterations 3 \
      --json .netweevil/reports/bench/osrm-mld-http-c1.json
    netweevil bench http --backend netweevil --url http://127.0.0.1:8080 \
      --profile-id car_north_nl_2026_05 \
      --corpus examples/perf/north_nl_routes.csv --concurrency 1 --warmup 20 --iterations 3 \
      --json .netweevil/reports/bench/netweevil-http-c1.json
    netweevil bench compare \
      --baseline .netweevil/reports/bench/osrm-mld-http-c1.json \
      --candidate .netweevil/reports/bench/netweevil-http-c1.json
    ```

!!! note
    The stock OSRM `car.lua` and the NetWeevil profile use different speeds,
    turn penalties and access rules. The same PBF does not give the same
    graph or route costs. `bench compare` counts failed requests in latency
    comparisons and reports route agreement separately. Filter both reports
    to their common successful ids before you compare successful-route
    latency.

## Verify accelerated results

Two scripts check that accelerated HTTP results agree with exact CLI routing.

`scripts/verify_route_corpus.py` checks full route reconstruction from a
running server: segment chain, edge path, geometry, no fallback and no
violations. It compares against an exact `bench run` report over the same
corpus:

```bash
netweevil bench run --dataset north_nl_2026_05_10 \
  --profile examples/profiles/car_north_nl_2026_05.yml \
  --corpus examples/perf/north_nl_routes.csv --engine exact \
  --json .netweevil/reports/bench/exact.json

python3 scripts/verify_route_corpus.py --url http://127.0.0.1:8080 \
  --corpus examples/perf/north_nl_routes.csv \
  --exact .netweevil/reports/bench/exact.json \
  --json .netweevil/reports/bench/route-validation.json
```

`scripts/verify_matrix.py` requests a square matrix over the first `--size`
corpus points from `/v1/matrix`. It compares each cell with an exact
`bench run` of the local CLI (`--binary`, default
`target/release/netweevil`):

```bash
python3 scripts/verify_matrix.py --url http://127.0.0.1:8080 \
  --corpus examples/perf/north_nl_routes.csv --size 20 \
  --dataset north_nl_2026_05_10 --profile examples/profiles/car_north_nl_2026_05.yml \
  --json .netweevil/reports/bench/matrix-validation.json
```

For request-defined profiles, see
[Request-defined profiles](request-profiles.md#benchmark-request-profiles).

`bench cost-model` measures routing under a cost model. See
[Cost models](cost-models.md#speed).

## Verify engine paths in the process

`bench verify` runs two engine paths that must agree on an imported dataset
and compares each result. Each check prints its counts and exits with an
error when a result differs.

| Command | Compares | With |
| --- | --- | --- |
| `bench verify sparse-matrix` | Sparse cutoff matrix | Dense cost matrix with the same cutoffs, pair by pair |
| `bench verify timed` | Default engine for routes with `departure_time` | Exhaustive label search, route by route |
| `bench verify static` | Static routes with one query for all snap orientations | One hierarchy search for each pair of orientations |
| `bench verify snap-frame` | Static routes that snap in the frame of the point | The same routes with the earlier snap projection, and the exact engine |

```bash
netweevil bench verify sparse-matrix --dataset groningen \
  --profile examples/profiles/car_research_v3.yml \
  --rows 20000 --columns 500 --max-time-s 900

netweevil bench verify timed --dataset groningen \
  --profile examples/profiles/car_research_v3.yml --traffic groningen_synthetic \
  --corpus examples/perf/groningen_routes.csv --random 200 --max-distance-m 1500 \
  --json .netweevil/reports/verify/timed.json

netweevil bench verify static --dataset groningen \
  --profile examples/profiles/car_research_v3.yml \
  --corpus examples/perf/groningen_routes.csv --random 3000
```

`verify snap-frame` routes each pair twice: with the snap projection in the
frame of the point, and in the frame of the tail node of each edge, which
was the rule before. In the earlier frame the two directions of a two-way
edge got snapped positions millimetres apart. Routing took them for two
places and kept one direction, so a route could pass its destination and
come back from the next node. The check fails when a route got costlier by
more than `--noise-cost`, when a pair has a route in one frame only, or when
the accelerated and the exact engine give different costs. On Groningen
with `car_research_v3`, 2,025 pairs (25 corpus rows and 2,000 random pairs):
1,946 routed, 1,721 with the same path (cost differences up to 0.008), 3
with another path at the same cost, 222 cheaper (the largest saving is
221.9 cost units), 0 costlier, 0 engine differences.

`verify sparse-matrix` samples points near network nodes. It reports the
pairs that only one matrix has and the pairs with other values.

`verify timed` takes corpus rows and random pairs. A share of the random
pairs starts next to an edge with a schedule or at a time-conditional turn
restriction. Each pair gets one departure and one variant:

| Variant | Request |
| --- | --- |
| `plain` | Only `departure_time` |
| `closure` | A scenario that closes features of the static route for a window around the departure |
| `blocked` | A scenario that closes features of the static route for good |
| `slow` | A scenario that slows features of the static route down |
| `holiday` | The departure date as a public holiday |
| `traffic` | Traffic speeds integrated along each edge (needs `--traffic`) |
| `traffic-closure` | `traffic` together with `closure` |

The table of the output gives, for each variant, the requests, the routes
from the goal-directed search, the routes of equal cost with another path,
and the differences. The column `label guard` counts requests that the
exhaustive search stopped at `max_labels_per_state` while the default
engine returned a route. These have no cost to compare and are not
differences.

!!! note
    The exhaustive search takes seconds to minutes for a route of some
    kilometres. Keep `--max-distance-m` small. Corpus rows beyond it are
    skipped.

`verify static` compares the complete route result, with geometry and edge
path, as JSON. It then times both paths in alternating passes on one thread
and reports the hierarchy searches for each route.

## Verify a junction dataset

`bench verify junction` compares a dataset imported with
`--compact=junction` with the uncompacted import of the same source. Both
need the profile compiled.

```bash
netweevil bench verify junction \
  --dataset groningen_junction --reference groningen \
  --profile examples/profiles/car_research_v3.yml \
  --corpus examples/perf/groningen_routes.csv \
  --json junction_check.json
```

| Flag | Default | Meaning |
| --- | --- | --- |
| `--random` | 2000 | Random pairs of junctions, and as many pairs of coordinates near them |
| `--jitter-m` | 30 | Largest distance of a coordinate from its junction |
| `--seed` | 1 | Random seed |
| `--corpus` | none | Route corpus to add to the coordinate pairs. Repeat for more |
| `--guidance` | 200 | Junction pairs whose instruction text is compared |
| `--service-areas` | 20 | Service areas compared, in both boundary modes |
| `--service-area-s` | 300 | Limit of the service areas in seconds |
| `--noise-cost` | 0.01 | Cost difference that counts as equal |
| `--show` | 5 | Examples printed for each kind of difference |

The command exits with an error when:

- a node has no node of the reference at its place, an edge is not a chain
  of reference edges, a reference edge is replaced by no edge or by more
  than one, or the turns out of an edge differ;
- the length, ascent, travel time or cost of an edge is not the sum over
  its chain;
- a polyline is further than the tolerance plus 0.02 m from its chain;
- a route between two junctions differs in cost by more than `--noise-cost`
  plus 1/2048 for each edge of the two routes;
- a pair routes on the reference only;
- a route between coordinates differs in distance by more than
  `2 * (2 * tolerance + largest shift along an edge) + 0.04` metres while
  both ends snap within half of that of the same place.

It reports without failing: pairs that route on the junction dataset only,
routes with an end that snaps to another place, junctions the profile
cannot snap to (held to the coordinate bound), guidance text differences
and service area differences. The datasets guide has the
[values for Groningen](datasets.md#measured-on-groningen-junction-mode).

## Related pages

- [Routing](routing.md#response-speed).
- [Trip optimization](trip-optimization.md).
- [Traffic](traffic.md).
