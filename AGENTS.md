# Repository Guidelines

## Project Overview

NetWeevil is a Rust-first local network analysis system for OSM routing research, reproducible analysis runs, GTFS transit experiments, agent-based traffic simulation, and QGIS workflows.

The main production surfaces are:

- `crates/cli`: the `netweevil` CLI.
- `crates/api`: the Axum HTTP API used by local tools and the QGIS plugin.
- `qgis_plugin/netweevil_qgis`: the QGIS 3/4 plugin.

## Repository Layout

- `crates/core`: graph primitives, topology bundles, metrics, and acceleration data types.
- `crates/ingest`: OSM import, topology build, restrictions, classification, and preprocessing.
- `crates/profile`: profile schema, validation, compilation, turn costs, and edge costs.
- `crates/query`: routing, batches, OD, matrix, service areas, accessibility, alternatives, snapping, and request/result models.
- `crates/persist`: `.netweevil/` state layout, dataset/profile/run manifest types, binary bundle IO, and cache reads.
- `crates/report`: run report rendering and local exports.
- `crates/indoor`: indoor and surface routing: navmesh walks, edge networks, portals, verticals and POIs across levels.
- `crates/site`: indoor sites placed on the globe: storage, cache, indoor routes in WGS84, site GeoJSON, door-to-door composition with street routing.
- `crates/h3`: H3 cell layers: mixed-resolution cell sets, point aggregation, coverage, network summaries. Cells resolve at import or setup time only.
- `crates/transit`: GTFS import and street-access (walk/bicycle/car) plus transit routing.
- `crates/transit-patterns`: the alternative timetable layout and router for very large feeds. It is a crate of its own so that it does not change how the compiler optimizes the engine in `crates/transit`.
- `crates/feeds`: the transit feed catalogue: typed sources, the joined catalogue with an embedded copy, search, live data links and the user's keys. It has no network code.
- `crates/fetch`: downloads for all crates: the HTTP transport trait, redirects, retries, resume and redaction.
- `crates/feedstore`: catalogue feeds in a workspace: catalogue updates, feed downloads, the zip check, imports and `catalog:` references.
- `crates/transit-network`: several feeds as one network, links between feeds, live data (GTFS Realtime) and the overlays that changed timetables use. See `docs/concepts/transit-feeds.md`.
- `crates/transit-edits`: timetable edits: the edit document, its changes applied to feeds as overlays, storage, GTFS export and comparison, and vehicle figures. It has no server code. See `docs/concepts/transit-edits.md`.
- `crates/simulate`: agent-based traffic simulation.
- `crates/facility`: the location-allocation solver: p-median, coverage, p-center, fixed-cost, attendance and market share problems on sparse cost matrices. It has no routing.
- `crates/siting`: location-allocation on the engines: demand and candidate inputs, street and transit cost layers, mode combination, and tables for GeoJSON, CSV and GeoPackage.
- `crates/scenario`: the scenario planner: documents of parts, scenarios and plans, their store, the street changes as a network patch, the timetable changes as edits of transit requests, edits of the street geometry with their history (`src/edits`), and the comparison of results.
- `crates/vrp`: vehicle routing solver over given matrices, and its interchange formats (VRPLIB, Solomon, VROOM JSON, GeoJSON, CSV).
- `crates/fleetplan`: vehicle routing bound to the routing engines: per-profile matrices, jobs from points and cell layers, `POST /v1/vrp` and `analyze vrp` call it.
- `crates/mcp`: the Model Context Protocol server for AI agents: tools, resources and prompts over stdio and `/mcp`. It calls the REST router in process and does not depend on `crates/api`.
- `crates/columnar`: bulk results as Arrow record batches (matrices, route batches, OD, service areas, snapping), with IPC, Parquet and CSV writers.
- `crates/client`: blocking client of the JSON and Arrow endpoints of a running API.
- `crates/api`: HTTP handlers, the router, and the OpenAPI document server (`docs/api/openapi.yaml` must match the router; a test checks it).
- `crates/cli`: the `netweevil` command and its subcommands.
- `bindings/python`: the `netweevil` Python package (PyO3, built with maturin). It is outside the Cargo workspace; build it with `uvx maturin build --release`.
- `frontend/`: the React web console, embedded into the executable at build time.
- `crates/wasm`: the engine and API as a WebAssembly module (`wasm32-wasip1`) for the browser app; requests go to the API router in-process.
- `web/`: the browser app, a static site that runs the engine in the page. Separate from `frontend/`. Build with `scripts/build_web.sh`.
- `examples/`: profiles, request fixtures, API payloads, and performance route corpora.
- `scripts/`: packaging and performance helper scripts.
- `agents/`: the agent skill package and the MCP evaluation scripts.
- `docs/`: the MkDocs (Material) site source: getting started, concepts, guides, CLI and API reference.

## Development Commands

Run the Rust checks before handing off non-trivial changes:

```bash
cargo fmt --all
cargo check
cargo test
```

Run the frontend, script and docs checks when you change those areas:

```bash
pnpm --dir frontend typecheck
pnpm --dir frontend test
pnpm --dir web typecheck && pnpm --dir web test   # browser app
python3 -m unittest discover -s scripts -p 'test_*.py'
uvx --with-requirements docs/requirements.txt mkdocs build --strict
scripts/gen_cli_reference.sh   # after CLI help changes
python3 scripts/gen_llms_txt.py   # after docs changes (llms.txt, llms-full.txt)
```

Useful CLI probes:

```bash
cargo run -p netweevil-cli -- --help
cargo run -p netweevil-cli -- analyze --help
cargo run -p netweevil-cli -- api serve --help
```

Package the QGIS plugin with:

```bash
scripts/package_qgis_plugin.sh
```

Use Docker only when the container path is relevant:

```bash
docker compose build
docker compose up -d api
```

## Coding Notes

- This is a Rust 2024 workspace with `rust-version = 1.96.1`.
- Prefer existing crate boundaries and request/result models over introducing cross-crate shortcuts.
- Keep persisted state under `.netweevil/`; do not commit generated local state, imported datasets, or large derived bundles.
- For CLI/API behavior changes, update examples or README snippets when user-facing commands or payloads change.
- The QGIS plugin supports QGIS `3.28` through `4.99`; preserve Qt 5/Qt 6 compatibility and use `netweevil_qgis/compat.py` for version differences.
- Avoid broad UI rewrites in the QGIS plugin unless the task explicitly calls for them.

## Testing Guidance

- Prefer focused Rust tests near the crate that owns the behavior.
- For routing/profile/query changes, include fixture-based coverage using `examples/` data when practical.
- For API changes, check health/readiness and at least one affected endpoint against a local `api serve` run when feasible.
- For QGIS plugin changes, package the plugin and do static import/compatibility checks where a full QGIS runtime is unavailable.
