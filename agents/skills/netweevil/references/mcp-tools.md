# MCP tools of NetWeevil

Start the server with `netweevil mcp serve` (stdio) or use the `/mcp`
endpoint of `netweevil api serve` (Streamable HTTP).

Every result is a JSON object with `summary` (the answer in a sentence).
It can also have `warnings`, `truncated` with a `hint`, and `files` (result
files with `uri` and `path`). Set `detail` to `detailed` for more fields.

## Read and compute (always offered)

| Tool | Use it for | Main arguments |
| --- | --- | --- |
| `describe_workspace` | What is loaded: bounds, profiles, feeds. Call it first. | none |
| `locate` | Snap points to the network; check a point. | `points` |
| `route` | Route, travel time, directions, alternatives, avoid, costs. | `origin`, `destination`, `profile` |
| `travel_matrix` | Times and distances between many points; nearest. | `origins`, `destinations`, `nearest` |
| `service_area` | Area reachable within a time, distance or amount of money. | `origins`, one of `within_minutes`, `within_meters`, `within_money` |
| `accessibility` | Count destinations within reach of each origin. | `origins`, `destinations`, `within_minutes` or `within_money` |
| `transit_trip` | Public transport journey. | `origin`, `destination`, `depart_at` |
| `transit_reach` | Stops and area reachable by public transport. | `origin`, `depart_at`, `within_minutes` |
| `optimize_trip` | Best order of stops for one vehicle. | `stops` or `stops_file` |
| `solve_vrp` | Routes for a fleet with capacities and time windows. | `problem` or `problem_file`, `time_limit_s`, `wait_seconds` |
| `location_allocation` | Choose sites for demand. | `candidates`, `demand`, `facilities`, `objective` |
| `distribute_demand` | Census values of polygons onto buildings or H3 cells. | `features_file`, `value`, `targets_file` or `resolution` |
| `match_trace` | Match a GPS log to roads. | `points` |
| `elevation` | Heights at points or along a line. Needs a DEM. | `points` |
| `indoor_route` | Routes inside an indoor site and door to door. | `origin`, `destination` |
| `h3_cells` | H3 layers, network summary per cell, point aggregation. | `action` |
| `start_simulation` | Start a traffic simulation. | `scenario` |
| `simulation_status` | Follow a simulation and read its result. | `simulation_id`, `wait_seconds` |
| `job_status` | Follow an import, activation or vehicle routing job. | `job_id`, `wait_seconds` |
| `api_reference` | Look up a REST operation and its request schema. | `operation` or `query` |
| `call_api` | Call a REST operation that has no tool. | `method`, `path`, `body` |

## Write (only with `--allow-write`)

| Tool | Effect |
| --- | --- |
| `import_dataset` | Imports an OSM, Overture or GeoPackage source as a new dataset. Long job. |
| `import_transit_feed` | Imports a GTFS zip for a service window. `clip` keeps the trips of a region. |
| `activate_workspace` | Loads a dataset, profiles and feeds for all clients. |
| `update_live_traffic` | Sets or clears live speeds and closures. In memory. |
| `edit_h3_layer` | Creates or paints a stored H3 cell layer. |
| `delete_workspace_item` | Deletes a dataset, feed, layer, simulation or the result files. Cannot be undone. |

Ask the user before a write unless they requested it in plain words.

## Costs

`route`, `optimize_trip`, `service_area` and `accessibility` take `cost`:
`{"optimize": "fastest", "start_fee": 2.5, "per_km": 1.4, "per_minute": 0.3,
"toll_per_km": 0, "currency": "EUR"}`. `optimize` is `fastest` (the price is
only reported), `cheapest`, or `generalized` with `value_of_time_per_hour`.
`service_area` and `accessibility` need `within_money` or
`within_generalized_cost` with it.

## A vehicle routing problem

```json
{"fleet": {"depots": [{"id": "hub", "lon": 6.57, "lat": 53.22}],
           "vehicle_types": [{"type_id": "van", "depot": "hub", "count": 2, "capacity": [10],
                              "shift": {"earliest_s": 28800, "latest_s": 61200}}]},
 "jobs": [{"id": "a", "lon": 6.54, "lat": 53.24, "delivery": [2], "service_s": 180,
           "time_windows": [{"earliest_s": 28800, "latest_s": 32400}]}]}
```

Times are seconds from one zero, for example midnight. Look at `feasible`
and `unassigned` before you report the plan: each unassigned job has a
`reason`. `api_reference` with `"schema": "VrpRequest"` gives all fields.

## Point arguments

A point is `[lon, lat]`, `{"lon": 6.57, "lat": 53.22, "id": "depot"}` or the
string `"6.57,53.22"`. Results refer to points by `id`. Without an id, a
point gets a prefix and its position: `o1`, `o2` for origins, `d1` for
destinations, `s1` for stops.

For more than a few dozen points, write them to a CSV file (`id,lon,lat` and
an optional `weight` column) or a GeoJSON file in the workspace and pass the
path as `origins_file`, `destinations_file`, `stops_file`, `demand_file`,
`candidates_file` or `targets_file`.

## Resources

- `netweevil://workspace`: datasets, profiles, feeds, jobs.
- `netweevil://datasets/{id}`, `netweevil://profiles/{id}`: manifests.
- `netweevil://results/{file}`: files that tools wrote.
- `netweevil://docs/{path}`: documentation pages, for example
  `netweevil://docs/guides/routing.md`. `netweevil://docs/llms.txt` lists
  them.
