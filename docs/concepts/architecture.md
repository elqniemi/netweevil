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

## Crate dependencies

The diagram shows the direct dependencies in the `[dependencies]` section of
each `Cargo.toml` file. An arrow points from a crate to a crate that it
uses. Development dependencies are not shown.

```mermaid
graph TD
    cli[netweevil-cli]
    api[netweevil-api]
    mcp[netweevil-mcp]
    ingest[netweevil-ingest]
    report[netweevil-report]
    simulate[netweevil-simulate]
    persist[netweevil-persist]
    query[netweevil-query]
    profile[netweevil-profile]
    transit[netweevil-transit]
    patterns[netweevil-transit-patterns]
    feeds[netweevil-feeds]
    fetch[netweevil-fetch]
    feedstore[netweevil-feedstore]
    network[netweevil-transit-network]
    edits[netweevil-transit-edits]
    site[netweevil-site]
    indoor[netweevil-indoor]
    h3[netweevil-h3]
    columnar[netweevil-columnar]
    client[netweevil-client]
    core[netweevil-core]

    cli --> api
    cli --> client
    cli --> columnar
    cli --> h3
    cli --> ingest
    cli --> report
    cli --> simulate
    cli --> persist
    cli --> query
    cli --> profile
    cli --> transit
    cli --> patterns
    cli --> feeds
    cli --> fetch
    cli --> feedstore
    cli --> network
    cli --> edits
    cli --> site
    cli --> core

    api --> mcp
    api --> ingest
    api --> simulate
    api --> persist
    api --> query
    api --> profile
    api --> transit
    api --> patterns
    api --> feeds
    api --> feedstore
    api --> network
    api --> edits
    api --> site
    api --> h3
    api --> columnar
    api --> core

    patterns --> transit

    feedstore --> feeds
    feedstore --> fetch
    feedstore --> persist
    feedstore --> transit
    feedstore --> patterns
    feedstore --> network
    feedstore --> core

    network --> transit
    network --> fetch

    edits --> network
    edits --> transit
    edits --> query
    edits --> profile
    edits --> ingest

    mcp --> persist
    client --> columnar
    client --> query
    columnar --> query

    ingest --> persist
    ingest --> indoor
    ingest --> h3
    ingest --> core

    h3 --> core
    query --> h3

    site --> persist
    site --> query
    site --> profile
    site --> transit
    site --> indoor
    site --> core

    report --> persist
    report --> query
    report --> profile
    report --> core

    persist --> query
    persist --> profile
    persist --> core

    simulate --> query
    simulate --> profile
    simulate --> h3
    simulate --> core

    query --> profile
    query --> core

    profile --> core
```

Some properties of the graph:

- `netweevil-core` has no workspace dependencies. All crates except
  `netweevil-transit`, `netweevil-indoor`, `netweevil-feeds` and
  `netweevil-fetch` use it.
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
