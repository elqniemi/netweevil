# Architecture

NetWeevil is a Rust workspace. Each crate has one area of responsibility.
The `netweevil` binary and the HTTP API use the same crates. Thus the CLI and
the API give the same result for the same request.

## Crates

| Crate | Package | Responsibility |
| ----- | ------- | -------------- |
| `crates/core` | `netweevil-core` | Graph primitives, topology bundles, metrics and acceleration data types. |
| `crates/profile` | `netweevil-profile` | Profile schema, validation, compilation, turn costs and edge costs. |
| `crates/query` | `netweevil-query` | Routing, batches, OD, matrix, service areas, accessibility, alternatives, snapping, and the request and result models. |
| `crates/persist` | `netweevil-persist` | The `.netweevil/` state directory, manifests, binary bundle IO and cache reads. |
| `crates/ingest` | `netweevil-ingest` | OSM, Overture and GeoPackage import, topology build, turn restrictions, road classification and preprocessing. |
| `crates/indoor` | `netweevil-indoor` | Indoor and surface routing: navigation mesh walks, edge networks, portals, verticals and POIs across levels, in site metres. |
| `crates/site` | `netweevil-site` | Indoor sites placed on the globe: site storage, the site cache, indoor routes in WGS84, site GeoJSON and door-to-door routes. |
| `crates/h3` | `netweevil-h3` | H3 cell layers: cell sets with mixed resolutions, point aggregation, coverage and network summaries. |
| `crates/transit` | `netweevil-transit` | GTFS import, street access (walk, bicycle, car) and transit routing. |
| `crates/transit-patterns` | `netweevil-transit-patterns` | The pattern timetable: a second timetable layout and router for very large feeds. |
| `crates/feeds` | `netweevil-feeds` | The transit feed catalogue: its sources, the joined catalogue, search and the user's keys. No network code. |
| `crates/fetch` | `netweevil-fetch` | Downloads: the HTTP transport trait, redirects, retries, resume and redaction. |
| `crates/feedstore` | `netweevil-feedstore` | Catalogue feeds in a workspace: catalogue updates, downloads, checks, imports and `catalog:` references. |
| `crates/transit-network` | `netweevil-transit-network` | Several feeds as one network, links between feeds, live data and timetable overlays. See [Transit feeds](transit-feeds.md). |
| `crates/transit-edits` | `netweevil-transit-edits` | Timetable edits: the document, its changes as overlays, storage, GTFS export and comparison, and vehicle figures. See [Timetable edits](transit-edits.md). |
| `crates/simulate` | `netweevil-simulate` | Agent-based traffic simulation. |
| `crates/facility` | `netweevil-facility` | The location-allocation solver: p-median, coverage, p-center, fixed-cost, attendance and market share problems on sparse cost matrices. It has no routing. |
| `crates/siting` | `netweevil-siting` | Location-allocation on the engines: demand and candidate inputs, street and transit cost layers, mode combination, and tables for GeoJSON, CSV and GeoPackage. |
| `crates/scenario` | `netweevil-scenario` | The scenario planner: documents of parts, scenarios and plans, their versioned store, the street changes as a network patch, edits of the street geometry with their history, and the comparison of results. |
| `crates/vrp` | `netweevil-vrp` | Vehicle routing solver over matrices it is given, and the interchange formats: VRPLIB, Solomon, VROOM JSON, GeoJSON and CSV. |
| `crates/fleetplan` | `netweevil-fleetplan` | Vehicle routing on the street network: matrices for each profile and cost model, jobs from points and cell layers, and the result formats. |
| `crates/report` | `netweevil-report` | Report rendering and local exports. |
| `crates/mcp` | `netweevil-mcp` | The Model Context Protocol server for AI agents. It calls the HTTP API router in process. |
| `crates/columnar` | `netweevil-columnar` | Bulk results as Arrow record batches, with Arrow IPC, Parquet and CSV writers. |
| `crates/client` | `netweevil-client` | Blocking client of the JSON and Arrow endpoints. |
| `crates/api` | `netweevil-api` | The Axum HTTP API and the embedded web console. |
| `crates/cli` | `netweevil-cli` | The `netweevil` binary. |
| `crates/demand` | `netweevil-demand` | Demand distribution and land use inputs. |
| `crates/wasm` | `netweevil-wasm` | WebAssembly entry point for the browser engine. |

## Crate dependencies

The diagram shows the direct dependencies in the `[dependencies]` section of
each `Cargo.toml` file. An arrow points from a crate to a crate that it
uses. Development dependencies are not shown. A test compares this diagram
and the crate table with the `Cargo.toml` files, so a new dependency between
crates needs a new arrow here.

```mermaid
graph TD
    api[netweevil-api]
    cli[netweevil-cli]
    client[netweevil-client]
    columnar[netweevil-columnar]
    core[netweevil-core]
    demand[netweevil-demand]
    facility[netweevil-facility]
    feeds[netweevil-feeds]
    feedstore[netweevil-feedstore]
    fetch[netweevil-fetch]
    fleetplan[netweevil-fleetplan]
    h3[netweevil-h3]
    indoor[netweevil-indoor]
    ingest[netweevil-ingest]
    mcp[netweevil-mcp]
    persist[netweevil-persist]
    profile[netweevil-profile]
    query[netweevil-query]
    report[netweevil-report]
    scenario[netweevil-scenario]
    simulate[netweevil-simulate]
    site[netweevil-site]
    siting[netweevil-siting]
    transit[netweevil-transit]
    transit-edits[netweevil-transit-edits]
    transit-network[netweevil-transit-network]
    transit-patterns[netweevil-transit-patterns]
    vrp[netweevil-vrp]
    wasm[netweevil-wasm]

    api --> columnar
    api --> core
    api --> demand
    api --> feeds
    api --> feedstore
    api --> fleetplan
    api --> h3
    api --> ingest
    api --> mcp
    api --> persist
    api --> profile
    api --> query
    api --> report
    api --> scenario
    api --> simulate
    api --> site
    api --> siting
    api --> transit
    api --> transit-edits
    api --> transit-network
    api --> transit-patterns
    cli --> api
    cli --> client
    cli --> columnar
    cli --> core
    cli --> demand
    cli --> feeds
    cli --> feedstore
    cli --> fetch
    cli --> fleetplan
    cli --> h3
    cli --> ingest
    cli --> persist
    cli --> profile
    cli --> query
    cli --> report
    cli --> scenario
    cli --> simulate
    cli --> site
    cli --> siting
    cli --> transit
    cli --> transit-edits
    cli --> transit-network
    cli --> transit-patterns
    client --> columnar
    client --> query
    columnar --> query
    demand --> core
    demand --> h3
    demand --> ingest
    feedstore --> core
    feedstore --> feeds
    feedstore --> fetch
    feedstore --> persist
    feedstore --> transit
    feedstore --> transit-network
    feedstore --> transit-patterns
    fleetplan --> h3
    fleetplan --> profile
    fleetplan --> query
    fleetplan --> vrp
    h3 --> core
    ingest --> core
    ingest --> h3
    ingest --> indoor
    ingest --> persist
    mcp --> persist
    persist --> core
    persist --> profile
    persist --> query
    profile --> core
    query --> core
    query --> h3
    query --> profile
    report --> columnar
    report --> core
    report --> persist
    report --> profile
    report --> query
    report --> scenario
    scenario --> core
    scenario --> h3
    scenario --> ingest
    scenario --> persist
    scenario --> query
    scenario --> transit-network
    simulate --> core
    simulate --> h3
    simulate --> profile
    simulate --> query
    site --> core
    site --> indoor
    site --> persist
    site --> profile
    site --> query
    site --> transit
    siting --> facility
    siting --> h3
    siting --> query
    siting --> transit
    siting --> transit-network
    transit --> core
    transit-edits --> ingest
    transit-edits --> profile
    transit-edits --> query
    transit-edits --> transit
    transit-edits --> transit-network
    transit-network --> fetch
    transit-network --> transit
    transit-patterns --> core
    transit-patterns --> transit
    wasm --> api
    wasm --> core
    wasm --> demand
    wasm --> feeds
    wasm --> feedstore
    wasm --> fleetplan
    wasm --> h3
    wasm --> ingest
    wasm --> persist
    wasm --> profile
    wasm --> report
    wasm --> site
```

Some properties of the graph:

- `netweevil-core` has no workspace dependencies.
- `netweevil-feeds` and `netweevil-fetch` have no workspace dependencies.
  Only `netweevil-fetch` uses the network, and its native transport is not in
  the browser build.
- `netweevil-indoor` has no workspace dependencies and works in site metres.
  `netweevil-site` places sites on the globe and joins them to street
  routing; `netweevil-ingest` reads indoor sources into engine input.
- `netweevil-transit` has no workspace dependencies. The API and the CLI
  connect transit routing to the street network.
- The manifest types are in `netweevil-persist`, in the module
  `netweevil_persist::manifest`.

## Request lifecycle

The diagram shows the steps of a `POST /v1/route` request. The request uses
a profile that the service loaded at start.

```mermaid
sequenceDiagram
    autonumber
    participant C as Client
    participant R as Axum router
    participant H as route_handler
    participant S as Service runtime
    participant W as Routing worker
    participant E as PreparedRoutingEngine

    C->>R: POST /v1/route (JSON body)
    R->>R: Parse JSON into RouteExecutionRequest
    Note over R: 415 or 422 if the body is not valid
    R->>H: Call the handler
    H->>S: Get the loaded runtime
    Note over S: 503 in setup mode
    H->>S: Find the profile (profile_id or default)
    Note over S: 404 if the profile is unknown
    H->>W: Get a routing worker permit
    W->>E: Execute the route request
    E->>E: Snap the origin and the destination
    E->>E: Search (CCH or exact)
    E->>E: Reconstruct the path and the summary
    E-->>W: RouteResult
    W-->>H: RouteResult
    H-->>C: {"service": {...}, "result": {...}} or GeoJSON
```

1.  The router parses the JSON body. It rejects a body with the wrong
    content type or a body that does not agree with the schema.
2.  The handler gets the service runtime. In setup mode, no runtime is
    loaded and the handler sends `503`.
3.  The handler finds the prepared engine of the profile. A request without
    `profile_id` uses the default profile.
4.  A request with `profile` or `profile_overrides` uses a request-defined
    profile. The service compiles it and keeps the engine in a cache. See
    [Request profiles](../guides/request-profiles.md).
5.  The handler runs the search on a routing worker. The number of workers
    is limited.
6.  The engine snaps the endpoints, searches the graph and reconstructs the
    path. See [Routing engine](routing-engine.md).
7.  The handler puts the result in the response envelope. With
    `?format=geojson`, it sends a GeoJSON `FeatureCollection`.

The response envelope identifies the dataset, the profile and the engine:

```json
{
  "service": {
    "dataset_id": "groningen_2026_05",
    "profile_id": "car_research_v1",
    "route_engine": "...",
    "batch_engine": "...",
    "acceleration": "..."
  },
  "result": { }
}
```

## CLI and API

The CLI command `netweevil analyze route` calls the same engine function as
`POST /v1/route`. For each command, the CLI reads the dataset bundles and
the compiled profile from the state directory. Thus you must compile the
profile with `netweevil profile compile` first. The API loads the dataset and
the profiles one time at start and keeps them in memory.

| Item | CLI | API |
| ---- | --- | --- |
| Dataset | `--dataset <id>` per command | Loaded at start |
| Profile | `--profile <file>` per command | Loaded at start, selected with `profile_id` |
| Request | `--request <file>` | JSON body |
| Result | File given with `--out`, or `.netweevil/runs/<run_id>-result.json` | HTTP response |

## Reproducibility

The engine is deterministic. These inputs fully identify a result:

- The dataset source extract.
- The profile document.
- The request.

The CLI writes a run manifest for each analysis. The manifest records the
dataset id, the profile id, the effective request and the software version.
See [State directory](state-layout.md).
