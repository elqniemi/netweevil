# Heavy transport

This guide plans the route of a heavy road transport: a vehicle of 60 t and
4.20 m height from Rotterdam to Warsaw. It builds one network from the OSM
extracts of the Netherlands, Germany and Poland, finds clearly different
routes, closes roads and routes again, and finds the bridges and tunnels that
the routes depend on.

The result is a plan to check, not a permit. Read
[What the data does not know](#what-the-data-does-not-know) before you use a
route.

All times in this guide are measured on one machine with 16 cores, with the
files in the page cache. Times of the CLI include the start of the process
and the load of the dataset. Sizes are in decimal units: 1 GB is 10^9 bytes.

## Prerequisites

- The NetWeevil executable. See [Installation](../getting-started/installation.md).
- The OSM extracts. `netweevil dataset fetch` downloads them from Geofabrik
  (1.4 GB, 4.9 GB and 2.1 GB):

    ```bash
    netweevil dataset fetch europe/netherlands
    netweevil dataset fetch europe/germany
    netweevil dataset fetch europe/poland
    ```

- 4 GB of free memory and 10 GB of disk for the extracts and the dataset.

The example files are in `examples/heavy-transport/`.

## Build the network

1. Import the three extracts as one dataset with the roads from motorway to
   secondary, and their links:

    ```bash
    netweevil dataset import \
      datasets/netherlands-latest.osm.pbf \
      datasets/germany-latest.osm.pbf \
      datasets/poland-latest.osm.pbf \
      --name nl_de_pl \
      --road-classes motorway,trunk,primary,secondary \
      --compact=junction
    ```

2. Compile the profile of the vehicle:

    ```bash
    netweevil profile compile --dataset nl_de_pl \
      --profile examples/profiles/truck_heavy_60t_v1.yml
    ```

No `osmium` step is needed. `--road-classes` leaves the other roads out while
the import reads the extracts. `--compact=junction` keeps the nodes where
roads meet and removes the shape nodes between them. See
[Compact a dataset](datasets.md#compact-a-dataset).

| Step | Time | Peak memory |
| --- | --- | --- |
| `dataset import` (8.4 GB of extracts) | 2 min 5 s | 2.0 GB |
| `profile compile` | 2.7 s | 1.0 GB |

The dataset has 1,629,269 nodes, 3,015,432 directed edges and 74,971 bridges
and tunnels. Its files take 1.2 GB. The import of the Netherlands alone with
the same options takes 29 s and 0.7 GB.

An import without `--road-classes` reads every road. It was not run for this
guide. [Continent-scale routing](continent-scale.md#prepare-the-data-set)
gives its memory: 11 to 24 GB for these extracts with `--compact=junction`.

## The vehicle

`examples/profiles/truck_heavy_60t_v1.yml` is the truck profile with this
vehicle:

```yaml
vehicle:
  height_m: 4.2
  weight_t: 60.0
```

The compile leaves out every road with an OSM limit that the vehicle is over:
`maxweight` below 60 t, `maxheight` below 4.20 m, and the access rules for
heavy goods vehicles. Add `width_m`, `length_m` and `axle_load_t` to use the
OSM limits for them too. See [Vehicle dimensions](routing.md#vehicle-dimensions-weight-and-hazardous-goods).

A request can carry a `vehicle` with more limits than that of the profile. The
roads that it cannot use are closed for that request. A vehicle with fewer
limits needs its own profile.

### Check on real limits

Two limits of the dataset, each routed with the 40 t, 4.00 m profile
`truck_hgv_v1.yml` and with the 60 t, 4.20 m profile:

| Limit in OSM | 40 t, 4.00 m | 60 t, 4.20 m |
| --- | --- | --- |
| Zeelandbrug (N256), `maxweight` 50 t. Zierikzee to Goes | 22.9 km, over the bridge | 50.2 km, not over the bridge |
| Elbtunnel (A 7, Hamburg), `maxheight` 4.0 m. Waltershof to Bahrenfeld | 24.6 km, through the tunnel | 31.2 km, not through the tunnel |

Of the 74,971 structures, 2,027 have a weight or height limit in OSM. For the
60 t vehicle 1,712 structures are `not_passable`.

### What the data does not know

- Most bridges have no limit in OSM. 97 % of the structures of this dataset
  have none. No limit in the data does not mean that the bridge carries 60 t.
- OSM limits are the signed limits for normal traffic. A permit for an
  exceptional transport follows the load rating of each structure, which OSM
  does not have.
- OSM has no turning radius, no swept path, no clearance under signs and
  cables, and no road works.
- The network has the roads from motorway to secondary. A site on a smaller
  road is not in it. A point snaps to the nearest main road within
  `snap.max_distance_m`.
- The data is as old as the extract.

Use the routes to find what to check with the road authorities. The
[certainty scores](#certainty-scores) are the place for what you learn from
them.

## Alternatives

`analyze resilient-route` finds the best route and alternatives that share
little of their length.

```bash
netweevil analyze resilient-route --dataset nl_de_pl \
  --profile examples/profiles/truck_heavy_60t_v1.yml \
  --request examples/heavy-transport/route_alternatives.json \
  --out routes.json --out routes.geojson
```

```json
{
  "route_id": "rotterdam_warsaw",
  "origin": {"id": "rotterdam", "lon": 4.4777, "lat": 51.9244},
  "destination": {"id": "warsaw", "lon": 21.0122, "lat": 52.2297},
  "snap": {"max_distance_m": 2000.0},
  "alternatives": {"max_routes": 5}
}
```

| Route | Distance | Time | Shared with an earlier route |
| --- | --- | --- | --- |
| best | 1,230 km | 20.8 h | |
| alternative 1 | 1,360 km | 22.3 h | 49 % |
| alternative 2 | 1,423 km | 25.0 h | 5 % |
| alternative 3 | 1,441 km | 25.5 h | 25 % |
| alternative 4 | 1,627 km | 27.7 h | 8 % |

The command takes 4 to 5 s for five routes and 2 s for one route. The same
request to a running API takes 2.3 s for five routes, 1.0 s for three and
0.04 s for one.

The engine finds an alternative with a search in which the roads of the
routes so far cost more. It keeps the result when it differs enough.

| Field of `alternatives` | Default | Meaning |
| --- | --- | --- |
| `max_routes` | 1 | Number of routes, the best one included. At most 16 |
| `method` | `penalty` | `penalty`, or `tradeoff` for [time against certainty](#time-against-certainty) |
| `max_shared_share` | 0.5 | Largest share of its length that an alternative has in common with each route before it |
| `max_cost_ratio` | 1.35 | Largest cost of an alternative relative to the best route |
| `penalty_factor` | 1.4 | Cost factor of the roads of the routes so far in the next search |
| `max_search_attempts` | 16 | Upper limit of searches |

`shared_share` of a route is its largest share with a route of a lower rank.
The alternatives of `analyze route` are another method. For this pair they
take 19 s and find one alternative. See
[Alternative routes](routing.md#alternative-routes).

## Close roads

A closure set names closed roads. Both travel directions are closed.

```json
"closures": {
  "structure_ids": ["bridge-143581562"],
  "way_ids": [102783703],
  "names": ["A 12"],
  "points": [{"lon": 6.16449, "lat": 52.23083, "radius_m": 50}],
  "lines": [{"points": [[20.1828, 52.060], [20.1828, 52.075]], "buffer_m": 30}],
  "polygons": [[[[14.5, 52.2], [14.7, 52.2], [14.7, 52.4], [14.5, 52.4], [14.5, 52.2]]]],
  "rules": [{"kinds": ["tunnel"], "road_classes": ["motorway"], "min_length_m": 2000}]
}
```

| Field | Closes |
| --- | --- |
| `structure_ids` | The bridges and tunnels with these ids. See [Structures](#structures) |
| `way_ids` | The OSM ways with these ids |
| `names` | The roads with this name or road number. Case is ignored |
| `points` | Every road within `radius_m` of the point (default 25 m) |
| `lines` | Every road within `buffer_m` of the line (default 25 m) |
| `polygons` | Every road that touches the area. GeoJSON polygon coordinates |
| `rules` | Every structure that a [selector](#select-structures) matches |

The result lists the closed structures and the entries that match no road
(`closures.unmatched`).

Give the set in the request, in a file, or on the command line:

```bash
netweevil analyze resilient-route --dataset nl_de_pl \
  --profile examples/profiles/truck_heavy_60t_v1.yml \
  --request examples/heavy-transport/route_alternatives.json \
  --close structure:bridge-143581562 \
  --closures examples/heavy-transport/closures.json \
  --out routes_closed.json
```

`--close` takes `structure:<id>`, `way:<id>`, `name:<name>` and
`point:<lon>,<lat>[,<radius m>]`.

Nothing is built for a closure. The search leaves the closed roads out. So
the time of a rerun is the time of the routes:

| Rerun with the A 12 bridge over the Oder closed | CLI | Running API |
| --- | --- | --- |
| Best route | 2.4 s | 0.4 to 0.5 s |
| Best route and four alternatives | 4.6 to 5.1 s | 2.8 to 3.0 s |

The times of the CLI are the same for a closure by way id, structure id,
name, point, line, area and rule. With the bridge closed the best route takes
23.0 h in place of 20.8 h.

## Bottlenecks

`analyze bottlenecks` finds the best route, closes each bridge and tunnel of
it alone, and routes again each time.

```bash
netweevil analyze bottlenecks --dataset nl_de_pl \
  --profile examples/profiles/truck_heavy_60t_v1.yml \
  --request examples/heavy-transport/bottlenecks.json \
  --out bottlenecks.json --out bottlenecks.csv --out bottlenecks.geojson
```

The result has one row for each structure:

| Field | Meaning |
| --- | --- |
| `pair_id` | The pair of the row |
| `structure_id`, `kind`, `name`, `ref`, `way_ids`, `length_m`, `road_class` | The structure |
| `on_routes` | Ranks of the routes that use it. 0 is the best route |
| `position_m` | Distance along the best route |
| `outcome` | `detour`, `no_route`, or `unaffected` when the best route does not use it |
| `travel_time_s`, `distance_m` | The best route with the structure closed |
| `extra_time_s`, `extra_distance_m` | The difference to the best route |
| `certainty`, `lowest_score` | With [certainty scores](#certainty-scores) |
| `lon`, `lat` | The middle of the structure |

The best route from Rotterdam to Warsaw has 546 structures. The worst are:

| Structure | Road | At | Extra time | Extra distance |
| --- | --- | --- | --- | --- |
| `bridge-143581562` (553 m, over the Oder) | A 12 | 757 km | 135 min | 112 km |
| `bridge-1493215132` | A2 | 988 km | 83 min | 40 km |
| `bridge-1267988410` | A2 | 889 km | 60 min | 23 km |
| `bridge-115577606` | A2 | 1,118 km | 55 min | 36 km |

106 of the 546 structures cost 30 minutes or more. 13 cost less than one
minute. A motorway bridge between two junctions costs the detour between the
junctions, so the bridges of one section have the same extra time.

| Sweep | Rows | Searches | Time | Peak memory |
| --- | --- | --- | --- | --- |
| Best route | 546 | 546 | 4 s (1.8 s for a running API) | 2.3 GB |
| Best route and four alternatives (`candidates: all_routes`) | 2,346 | 546 | 6.5 s | 2.4 GB |
| With the A 12 bridge over the Oder closed | 564 | 564 | 4 s (2.1 s for a running API) | 1.8 GB |
| With scores and `time_per_halving_s: 7200` | 450 | 450 | 5 s | 2.3 GB |

Each row is the result of a route request with that one closure. A test
compares each row with such a request and with an exact search on the network
without the structure. The sweep uses three shortcuts that keep this:

- A structure that the best route does not use leaves the best route as it
  is.
- The searches of one pair share the distances to the destination.
- With closures or scores in the request, the sweep first finds the distance
  from every road to each destination with them applied. A rerun then looks
  at the roads around its own detour only. This is one search over the
  network for each destination, and 8 bytes of memory for each edge.

| Field of the request | Default | Meaning |
| --- | --- | --- |
| `origin`, `destination` | | One pair |
| `origins`, `destinations` | | Every origin with every destination. See [Many pairs](#many-pairs) |
| `pairs` | | A list of `{id?, origin, destination}` |
| `candidates` | `best_route` | `best_route`, `all_routes`, or `selection` for the structures that `select` matches |
| `select` | all | A [selector](#select-structures). It narrows the candidates |
| `alternatives` | one route | As for a route. The routes of each pair are in the result |
| `closures`, `certainty`, `vehicle`, `snap` | | As for a route |

The command shows a progress line. `POST /v1/resilience/bottlenecks` takes the
`X-NetWeevil-Progress` header. See [Progress and cancellation](progress.md).
A sweep of 15,188 rows that was cancelled after 5 s stopped in 0.4 s.

## Structures

A structure is a bridge or a tunnel: the roads with the OSM tag `bridge` or
`tunnel` that touch each other. The two carriageways of a motorway are two
structures. The id of a structure is `bridge-` or `tunnel-` and its lowest
OSM way id. The id stays the same between imports as long as that way stays.

`analyze structures` writes them as GeoJSON:

```bash
netweevil analyze structures --dataset nl_de_pl \
  --profile examples/profiles/truck_heavy_60t_v1.yml \
  --request examples/heavy-transport/structures_near_routes.json \
  --out structures.geojson
```

Each feature is a `MultiLineString` with these properties: `id`, `kind`,
`status`, `name`, `ref`, `way_ids`, `length_m`, `road_class`, the limits of
OSM (`max_weight_t`, `max_height_m`, `max_width_m`, `max_length_m`,
`max_axle_load_t`), `on_routes`, `position_m`, `score`, and with
`detour: true` the `extra_time_s` of closing it. Lists are text with commas.
The file loads in QGIS as it is: add it as a vector layer and style it by
`status`.

| Status | Meaning |
| --- | --- |
| `open` | The profile can use it |
| `closed` | A closure of the request or of the API closes it |
| `not_passable` | A limit excludes the vehicle |
| `no_access` | The profile cannot use it for another reason |

### Select structures

| Field of `select` | Meaning |
| --- | --- |
| `scope` | `all` (default), `best_route` or `routes`: on the routes of `route` |
| `within_m` | Also the structures within this distance, in metres, of the best route (with `scope: best_route`) or of every route of the request |
| `ids`, `way_ids` | These structures |
| `kinds` | `bridge`, `tunnel` |
| `road_classes` | For example `motorway`, `trunk` |
| `min_length_m`, `max_length_m` | By length |
| `bbox` | `[west, south, east, north]` |
| `polygon` | GeoJSON polygon coordinates |
| `weight_limit_below_t`, `height_limit_below_m` | With an OSM limit below the value |
| `name` | Part of the name or road number |
| `statuses` | With one of these statuses |

`scope` and `within_m` need a `route` in the request: a route request as in
[Alternatives](#alternatives). The same selector is a closure rule
(`closures.rules`) and the `select` of a sweep.

| Request | Structures | Time |
| --- | --- | --- |
| Every structure of the network | 74,971 (27 MB of GeoJSON) | 2.0 s |
| With a height limit below 4.20 m | 536 | 0.5 s |
| Motorway and trunk, 100 m or more, within 5 km of five routes | 1,260 | 4.9 s |
| On the best route, with `detour: true` | 546 | 6.1 s |

## Many pairs

Give `origins` and `destinations` for one table of every pair:

```bash
netweevil analyze bottlenecks --dataset nl_de_pl \
  --profile examples/profiles/truck_heavy_60t_v1.yml \
  --request examples/heavy-transport/bottlenecks_pairs.json \
  --out pairs.json --out pairs.csv
```

| Request | Rows | Time | Peak memory |
| --- | --- | --- | --- |
| 6 origins, 6 destinations | 15,188 | 18 to 25 s (20 to 21 s for a running API) | 3.2 GB |
| The same, with the A 12 bridge over the Oder closed | 15,947 | 18 s | 3.5 GB |
| 10 origins, 10 destinations | 42,679 | 36 to 44 s | 3.6 GB |

The times vary with the other work of the machine. The table has one row for
each pair and structure. `pairs` of the result has the routes of each pair,
the count of structures that leave no route and the worst structure. A
request has at most 400 pairs.

A pair without a route has the status `no_route` and no rows.

### A point on a piece of road that is cut off

The roads nearest to a point can be a piece that the vehicle cannot leave: a
few streets behind a bridge with a weight limit, for example. A route from
such a road does not exist. The pair then uses the nearest road within
`snap.max_distance_m` that is not cut off, and the result has a warning with
the distance:

```text
the roads nearest to 'lublin' are cut off from the rest of the network for
this profile; the route uses the nearest road that is not, 567 m from the
point
```

In the run of 10 by 10, the centre of Lublin is such a point for this
vehicle. `analyze resilient-route` does the same. `analyze route` finds no
route from such a point.

To close a fixed list of structures in turn, use `candidates: selection` with
`select.ids`.

## Certainty scores

A certainty score says how sure you are that the vehicle can use a section
of road: a number above 0 and at most 1. You supply the scores. NetWeevil has
none of its own.

```json
"certainty": {
  "default_score": 1.0,
  "time_per_halving_s": 7200,
  "min_score": 0.5,
  "scores": [
    {"structure_id": "bridge-143581562", "score": 0.6},
    {"way_id": 102783703, "score": 0.8},
    {"name": "A 12", "score": 0.95},
    {"point": {"lon": 6.16449, "lat": 52.23083, "radius_m": 50}, "score": 0.85}
  ]
}
```

A score entry has one key: `way_id`, `structure_id`, `name`, `point`, `line`
or `polygon`, as in a [closure set](#close-roads). `--scores` reads a file:
JSON with a list of entries, or CSV with a `score` column and one of `way_id`,
`structure_id`, `name`, or `lon` and `lat` (and `radius_m`).

### What the certainty of a route is

- A section is an OSM way. An entry scores every way that it matches. When
  several entries match a way, the lowest score applies. A way without an
  entry has `default_score`.
- Scores count relative to the best score of the request, the reference.
- The certainty of a route is the product of `score / reference` over the
  ways of the route. A way that the route uses in part counts in part: the
  used share of its length is the exponent.

So a route on ways with the best score has certainty 1. If every way has the
same score, every route has certainty 1 and the routes are those of a request
without scores. A test checks this.

The product is the chance that every section holds, if the scores are
chances and the sections fail apart from each other. That is the question of
a transport: one section that fails stops it. The rule also makes the search
exact: the logarithm of a product is a sum, so the engine adds
`-ln(score / reference)` of each section to the cost of the route. A lowest
score along the route ("the weakest link") cannot be added up in this way and
does not tell a route with one weak bridge from a route with ten. Each route
reports it as `lowest_score`, with the section in `weakest_section`.

The relative rule has a cost: a route does not get worse when every score
falls by the same factor. A long route through unscored roads counts as
certain as a short one. Set `default_score` below the best score to make
each unscored way count.

### The two parameters

| Field | Default | Meaning |
| --- | --- | --- |
| `time_per_halving_s` | 0 | The trade-off. The cost that a route accepts to avoid a halving of its certainty. The cost is in the unit of the profile: seconds for a profile that minimizes time. `0` reports certainty and leaves the routes as they are |
| `min_score` | none | The floor. Ways with a score below it are closed |

The CLI flags are `--time-per-halving`, `--min-score` and `--default-score`.

### Time against certainty

`alternatives.method: tradeoff` gives the fastest route, the most certain
route and routes between them:

```bash
netweevil analyze resilient-route --dataset nl_de_pl \
  --profile examples/profiles/truck_heavy_60t_v1.yml \
  --request examples/heavy-transport/route_tradeoff.json \
  --scores examples/heavy-transport/scores_made_up.csv \
  --out tradeoff.json --out tradeoff.geojson
```

!!! warning
    The scores of `scores_made_up.csv` are made up for this guide. They do
    not describe the real bridges.

The file scores 123 structures of the five routes: most between 0.95 and
1.0, the Oder bridge of the A 12 at 0.60 and three others at 0.75 to 0.85.

| Route | Distance | Time | Certainty | Lowest score |
| --- | --- | --- | --- | --- |
| `fastest` | 1,230 km | 20.8 h | 0.08 | 0.60 |
| `between` | 1,343 km | 23.0 h | 0.36 | 0.75 |
| `between` | 1,371 km | 24.0 h | 0.56 | 0.80 |
| `between` | 1,445 km | 25.4 h | 0.91 | 0.956 |
| `most_certain` | 1,462 km | 26.8 h | 1.00 | 1.0 |

Each route of the set is the best one for some value of
`time_per_halving_s`. The routes share much of their length: they differ
where the scores differ. The command takes 5 s.

With `time_per_halving_s: 7200` and the default method, the best route takes
25.3 h with certainty 0.91, in place of 20.8 h with 0.08. With
`min_score: 0.7` the Oder bridge is closed and the best route takes 23.0 h.

Scores change nothing in the dataset. A rerun with other scores costs what a
rerun with a closure costs: 5 to 6 s for five routes in the CLI and 3.4 to
3.8 s in a running API.

## Use the API

Start the API on the dataset:

```bash
netweevil api serve --dataset nl_de_pl \
  --default-profile examples/profiles/truck_heavy_60t_v1.yml
```

| Request | Use |
| --- | --- |
| `POST /v1/resilience/routes` | The best route and alternatives |
| `POST /v1/resilience/bottlenecks` | The sweep. `?format=csv` gives the table |
| `POST /v1/resilience/structures` | The structures |
| `GET`, `POST`, `DELETE /v1/resilience/closures` | The current closures: list, close and reopen, reopen all |
| `POST`, `DELETE /v1/resilience/certainty` | The current scores: set all of them in one call, remove them |

The three analyses take `?format=geojson`. The body is
`{"profile_id": ..., "request": ...}` with the request of the CLI.

```bash
curl -X POST 'http://127.0.0.1:8080/v1/resilience/routes?format=geojson' \
  -H 'content-type: application/json' \
  --data @examples/heavy-transport/api_routes.json
```

### Close roads while the API runs

The API keeps one closure set and one set of scores for the loaded dataset.
Each request of `/v1/resilience` runs with them. `"current": false` in the
body leaves them out.

```bash
curl -X POST http://127.0.0.1:8080/v1/resilience/closures \
  -H 'content-type: application/json' \
  --data @examples/heavy-transport/api_close.json
```

```json
{"close": {"structure_ids": ["bridge-143581562"]}}
```

`close` and `reopen` take a closure set. An entry of `reopen` is written as
it was added. The answer is the current state with a `revision`. The call
builds nothing: it answers in less than 0.05 s. The next request of five
routes takes 2.8 to 3.0 s.

`POST /v1/resilience/certainty` takes the `certainty` object and replaces the
current scores. A request with its own `certainty` uses that in place of
them.

The current closures and scores are in memory. They end when the API stops.
`/v1/route` and the other analyses do not use them. For those, use
[live traffic](traffic.md) or a [scenario](scenario-planner.md).

### Web console

The **Bottlenecks** tool of the web console shows the routes, the structures
by status and the table by extra time. A click on a structure closes it or
opens it again and runs the sweep again. See
[Web console](../tools/web-console.md#bottlenecks).

## Limits

- Read [What the data does not know](#what-the-data-does-not-know).
- The routes use the static cost of the profile. A departure time, traffic
  and a scenario of the planner do not apply to these analyses.
- A rerun of five routes takes 2.3 to 3.0 s in a running API and 4 to 6 s
  in the CLI. One search for an alternative takes about half a second on
  this network, and the searches run one after another. The best route alone
  takes 0.04 to 0.5 s in a running API.
- The first request after the start of the API takes 2 s more. It builds the
  table of lower bounds that directs the searches. The CLI builds it in each
  run: 1.5 s of each time of the CLI in this guide.
- A sweep uses every core, and each thread holds an array as long as the
  network for its large searches. That is the peak memory in the tables: 1.8
  to 3.6 GB on 16 cores for this network.
- On a network of more than eight million edges, a sweep with closures or
  scores does not find the distances to the destinations first. Its reruns
  then take several times longer. This network has three million edges.
- A piece of road counts as cut off when it has at most 4,096 edges. A point
  on a larger piece that the vehicle cannot leave has no route.
- A closure by point, line or area closes every road that it matches, also
  the road under a bridge.
- A structure is what OSM tags as `bridge` or `tunnel`. A bridge that is
  mapped in several pieces that do not touch is several structures. A
  dataset that an older version imported has no structures: import it again.
- `dataset update` does not take a dataset of several extracts or with
  `--road-classes`.
- The vehicle of a request can only add limits to that of the profile.

## Related pages

- [Routing](routing.md): the route request, vehicle dimensions and avoid
  areas.
- [Datasets](datasets.md#import-several-extracts-and-only-the-main-roads).
- [Scenario planner](scenario-planner.md): changes that every analysis uses.
- [Progress and cancellation](progress.md).
