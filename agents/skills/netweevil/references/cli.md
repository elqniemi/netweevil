# NetWeevil from the command line

Use the CLI when no MCP server is available. Run the commands in the
workspace directory (the directory that holds `.netweevil/`).

## Machine-readable output

Add `--output json` to any command. The command then prints one JSON
document on stdout when it ends:

```json
{"ok": true, "command": "analyze route", "messages": ["..."],
 "files": ["/abs/.netweevil/runs/route.json", "/abs/.netweevil/runs/<run>.json"],
 "result": {"...": "the content of the first JSON file, when it is at most 1 MB"}}
```

On failure the document has `"ok": false`, `error` and `causes`.

- Exit code 0: success. 1: the command failed. 2: wrong arguments.
- Logs and progress go to stderr. Set `RUST_LOG=info` to see them.
- No command asks a question on the terminal. `netweevil bootstrap` opens a
  browser unless you pass `--no-open`.
- Analyses read their input from a request file (`--request file.json`).
  Write the file first. The request shapes are those of the HTTP API; see
  `examples/requests/`.

## Check what exists

```bash
netweevil --output json dataset list
netweevil --output json cache list
```

## Route

```bash
cat > /tmp/route.json <<'JSON'
{"route_id": "r1",
 "origin": {"id": "a", "lon": 6.5675, "lat": 53.2189},
 "destination": {"id": "b", "lon": 6.5360, "lat": 53.2405},
 "returns": {"geometry": "none"}}
JSON
netweevil --output json analyze route \
  --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --request /tmp/route.json --out /tmp/route-result.json
```

Read `result.summary.total_travel_time_s` and
`result.summary.total_distance_m` from the document. Use an `--out` path
that ends in `.geojson` to get the line for a map.

## Matrix, service area, trip

```bash
netweevil --output json analyze matrix --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --origins examples/requests/matrix_origins.csv \
  --destinations examples/requests/matrix_destinations.csv --out /tmp/matrix.json

netweevil --output json analyze service-area --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --request examples/requests/service_area.json --out /tmp/area.geojson

netweevil --output json analyze trip --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --request examples/requests/trip_groningen.json --out /tmp/trip.json
```

`netweevil analyze --help` lists the other analyses. Each `--help` page
gives the units and the defaults of its options.

## Import data

These commands write to `.netweevil/`. Confirm with the user first.

```bash
netweevil dataset import path/to/extract.osm.pbf --name my_city
netweevil profile compile --dataset my_city --profile examples/profiles/car_research_v1.yml
netweevil transit import path/to/gtfs.zip --name my_feed --service-start 2026-05-11 --service-days 7
```

The Groningen province extract (504,584 nodes) imports in about half a
minute to a minute. `profile compile` is optional: an analysis and the
servers compile a profile that is not in the cache.

## Serve

```bash
netweevil api serve --dataset my_city --default-profile examples/profiles/car_research_v1.yml
netweevil mcp serve --dataset my_city --default-profile examples/profiles/car_research_v1.yml
```

`api serve` listens on `127.0.0.1:8080` and offers the HTTP API, the web
console and the MCP endpoint `/mcp`. `mcp serve` speaks MCP on stdin and
stdout.
