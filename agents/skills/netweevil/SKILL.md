---
name: netweevil
description: Run street routing and network analysis on local OpenStreetMap data with NetWeevil - routes, turn-by-turn directions, travel-time matrices, service areas (isochrones), accessibility counts, public transport trips from GTFS, stop-order optimisation, fleet routing (VRP), facility site selection, demand points from census polygons, H3 cell summaries and traffic simulation. Use when the user asks how far or how long between coordinates, what is reachable within a time, which site serves demand best, or wants to import OSM or GTFS data, and a `netweevil` MCP server or the `netweevil` command is available.
license: MIT OR Apache-2.0
compatibility: Needs the `netweevil` executable (or its MCP server) and a workspace with an imported dataset. No internet access is needed after the import.
metadata:
  version: "1"
---

# NetWeevil

NetWeevil computes on one imported street dataset on this computer. Nothing
goes to an external service.

## Rules that prevent most errors

- Coordinates are WGS84 in `[lon, lat]` order. Longitude is first.
- There is no geocoder. Ask the user for coordinates, or take them from a
  file. Do not invent coordinates for an address.
- Distances are metres and times are seconds unless the field name says
  otherwise (`within_minutes`, `area_km2`).
- A request works only inside the imported area. `describe_workspace` gives
  the bounds. The bounding box can contain areas without data.
- A travel mode needs a loaded profile. `describe_workspace` lists them.
- Do not paste route geometry into the answer. Give the path of the result
  file.

## Choose the interface

1. If tools named `describe_workspace`, `route`, `travel_matrix` are
   available, use the MCP tools. They are the shortest way. See
   [references/mcp-tools.md](references/mcp-tools.md).
2. Otherwise use the `netweevil` command with `--output json`. See
   [references/cli.md](references/cli.md).
3. For an operation that neither covers, call the HTTP API of a running
   `netweevil api serve`. The MCP tool `api_reference` and the file
   `/openapi.yaml` of the service describe it.

## Start of every task

Call `describe_workspace` (MCP) or run `netweevil --output json dataset list`
(CLI). Check three things: a dataset is loaded, the points of the task are
inside its bounds, and a profile exists for the travel mode.

If no dataset is imported, the data must be imported first. That changes the
workspace, so confirm with the user. See "Import data" in
[references/cli.md](references/cli.md).

## Recipes with the MCP tools

Route and travel time between two points:

```json
{"tool": "route", "arguments": {"origin": [6.5675, 53.2189], "destination": [6.5360, 53.2405], "profile": "bicycle"}}
```

Add `"directions": true` for instructions, `"via": [[lon, lat]]` for stops in
a fixed order, `"alternatives": 2` for other routes,
`"avoid": {"road_types": ["motorways"]}` to stay off motorways and
`"include_geometry": true` for a GeoJSON file of the line.

Compare modes: call `route` once per profile and put the rows in a table.

Many origins and destinations: `travel_matrix` with `origins` and
`destinations` (or `origins_file`, `destinations_file` for CSV or GeoJSON
files). Use `"nearest": 1` for "which depot is closest to each customer".

What is reachable: `service_area` with `origins` and `within_minutes`. The
answer has the area in km2 per limit and a GeoJSON file with the polygons.

Count places within reach: `accessibility` with `origins`, `destinations`
(or files) and `within_minutes`.

Public transport: `transit_trip` with `origin`, `destination` and
`depart_at` (RFC 3339 with offset). The date must be inside the service
window that `describe_workspace` shows for the feed.

Best order of stops for one vehicle: `optimize_trip` with `stops` or
`stops_file`. The first stop is the start and the end unless `mode` says
otherwise.

Where to open sites: `location_allocation` with `candidates`, `demand` (a
`weight` per point is the demand), `facilities` and an `objective`.

Several vehicles, capacities or time windows: `solve_vrp` with a `problem`
(`fleet` and `jobs`). Report the unassigned jobs with their reason. The
timetable is in the result file.

Demand from census districts: `distribute_demand` with `features_file`,
`value` (the property with the number) and `targets_file` (buildings). Pass
the path of its result file as `demand_file` to `location_allocation`.

Money: add `cost` to `route` or `optimize_trip`, or use `within_money` in
`service_area` and `accessibility`.

Long jobs: `start_simulation`, `import_dataset` and `activate_workspace`
return an id. Follow it with `simulation_status` or `job_status` and
`wait_seconds`.

## When a call fails

Read the error text. It names the argument to change. Common cases:

- "outside the loaded dataset" and "look swapped": swap to `[lon, lat]`.
- "no traversable candidate": the point is far from a usable road. Check it
  with `locate`, or raise `max_snap_distance_m`.
- "No loaded profile matches": use a profile id from `describe_workspace`.
- "read-only": the tool changes state and the server runs without
  `--allow-write`. Tell the user; do not look for another way to write.
- `truncated: true`: the full result is in the file under `files`. Follow
  `hint` to narrow the request.
