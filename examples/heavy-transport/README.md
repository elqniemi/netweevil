# Heavy transport examples

Requests for the guide
[Heavy transport](../../docs/guides/heavy-transport.md): a 60 t, 4.20 m high
vehicle from Rotterdam to Warsaw on the main roads of the Netherlands, Germany
and Poland. The dataset is `nl_de_pl` and the profile is
[`truck_heavy_60t_v1.yml`](../profiles/truck_heavy_60t_v1.yml).

| File | Use |
|---|---|
| `route_alternatives.json` | `analyze resilient-route`: the best route and four alternatives |
| `route_closure.json` | The same request with a road closed at a point |
| `route_tradeoff.json` | The fastest route, the most certain route and routes between them. Give the scores with `--scores` |
| `bottlenecks.json` | `analyze bottlenecks`: each bridge and tunnel of the best route closed in turn |
| `bottlenecks_all_routes.json` | The same for the structures of the best route and four alternatives |
| `bottlenecks_pairs.json` | Six origins and six destinations: one table for 36 pairs |
| `structures_best_route.json` | `analyze structures`: the structures of the best route with the extra time of each |
| `structures_near_routes.json` | The motorway and trunk structures of 100 m or more within 5 km of the routes |
| `closures.json` | A closure set for `--closures`: one entry of each kind |
| `scores_made_up.csv` | Certainty scores for `--scores`. **The scores are made up.** They do not describe the real bridges |
| `api_routes.json`, `api_bottlenecks.json` | Bodies for `POST /v1/resilience/routes` and `/v1/resilience/bottlenecks` |
| `api_close.json` | Body for `POST /v1/resilience/closures` |
| `api_certainty.json` | Body for `POST /v1/resilience/certainty`. The scores are made up |
