# AI agents

This guide shows how an AI agent uses NetWeevil. An agent is a language
model that calls tools: a coding assistant, a chat client with tool support
or your own program.

NetWeevil gives an agent four things:

- A Model Context Protocol (MCP) server with task-level tools. This is the
  primary interface.
- `llms.txt` and `llms-full.txt`: the documentation in a form that a model
  reads.
- An agent skill: a `SKILL.md` file with short recipes.
- A machine-readable mode of the CLI: `--output json`.

The MCP server runs inside the `netweevil` process. A tool call uses the
loaded dataset directly. No data leaves the computer.

## Quick start

1.  Import a dataset and make sure that a route works. See the
    [Quickstart](../getting-started/quickstart.md).

2.  Add the server to your agent client. For a client that starts a command
    (stdio):

    ```bash
    netweevil mcp serve \
      --dataset groningen \
      --default-profile examples/profiles/car_research_v1.yml \
      --profile examples/profiles/bicycle_cycle_path_preferred_v1.yml \
      --profile examples/profiles/pedestrian_research_v1.yml
    ```

    For a client that connects to a URL (Streamable HTTP), start the API and
    use `http://127.0.0.1:8080/mcp`:

    ```bash
    netweevil api serve \
      --dataset groningen \
      --default-profile examples/profiles/car_research_v1.yml
    ```

3.  Ask the agent a question, for example: "How long is the bicycle ride
    from 6.5675, 53.2189 to 6.5360, 53.2405?" The agent calls
    `describe_workspace` and then `route`.

Without `--dataset`, both commands load the selection that
`.netweevil/workspace.json` holds. The API writes that file when you load a
dataset with arguments or in the web console.

## Client configuration

The commands below assume that `netweevil` is on the `PATH` and that the
client starts it in the workspace directory (the directory that holds
`.netweevil/`). When the client cannot set the working directory, add
`--workspace /path/to/workspace` to the arguments.

Client configuration formats change. If a snippet does not work, read the
MCP page of your client.

=== "Claude Code"

    ```bash
    # stdio
    claude mcp add netweevil -- netweevil mcp serve

    # Streamable HTTP, with `netweevil api serve` running
    claude mcp add --transport http netweevil http://127.0.0.1:8080/mcp
    ```

    Or put a `.mcp.json` file in the project directory:

    ```json
    {
      "mcpServers": {
        "netweevil": {
          "command": "netweevil",
          "args": ["mcp", "serve"]
        }
      }
    }
    ```

=== "Claude Desktop"

    Add the server to `claude_desktop_config.json`:

    ```json
    {
      "mcpServers": {
        "netweevil": {
          "command": "netweevil",
          "args": ["mcp", "serve", "--workspace", "/path/to/workspace"]
        }
      }
    }
    ```

=== "VS Code"

    Put this in `.vscode/mcp.json`:

    ```json
    {
      "servers": {
        "netweevil": {
          "type": "stdio",
          "command": "netweevil",
          "args": ["mcp", "serve"]
        }
      }
    }
    ```

    For HTTP, use `{"type": "http", "url": "http://127.0.0.1:8080/mcp"}`.

=== "Cursor"

    Put this in `.cursor/mcp.json`:

    ```json
    {
      "mcpServers": {
        "netweevil": {
          "command": "netweevil",
          "args": ["mcp", "serve"]
        }
      }
    }
    ```

    For HTTP, use `{"url": "http://127.0.0.1:8080/mcp"}`.

=== "Codex CLI"

    Add this to `~/.codex/config.toml`:

    ```toml
    [mcp_servers.netweevil]
    command = "netweevil"
    args = ["mcp", "serve", "--workspace", "/path/to/workspace"]
    ```

=== "Own program"

    Send JSON-RPC messages to the HTTP endpoint. This request lists the
    tools:

    ```bash
    curl -s http://127.0.0.1:8080/mcp \
      -H 'Content-Type: application/json' \
      -H 'Accept: application/json, text/event-stream' \
      -H 'MCP-Protocol-Version: 2026-07-28' \
      -H 'Mcp-Method: tools/list' \
      -d '{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{"_meta":{
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "io.modelcontextprotocol/clientCapabilities":{}}}}'
    ```

    `agents/eval/mcp_client.py` in the repository is a small client for both
    transports that uses only the Python standard library.

## The two transports

| | `netweevil mcp serve` | `/mcp` of `netweevil api serve` |
| --- | --- | --- |
| Transport | stdio: one JSON-RPC message per line | Streamable HTTP: one `POST` per message |
| Start | Answers at once. The dataset loads in the background and the first tool call waits for it. | The API loads the dataset before it listens. |
| State | Its own process and dataset | The dataset of the API. Tool calls and HTTP requests share it. |
| Write tools | `--allow-write` | `--mcp-allow-write` |
| Logs | stderr. Set `RUST_LOG=info` to see them. | stderr |

`netweevil api serve --no-mcp` starts the API without the endpoint.

### Options of `mcp serve`

| Option | Purpose |
| --- | --- |
| `--dataset`, `--default-profile`, `--profile`, `--transit-feed`, `--traffic` | What to load. Same as for `api serve`. |
| `--workspace <DIR>` | Workspace directory. The default is the current directory. |
| `--allow-write` | Offer the tools that change state. |
| `--import-dir <DIR>` | Let the import tools read source files from a directory outside the workspace. Repeatable. |
| `--response-chars <CHARS>` | Target size of one tool response. The default is 16000 characters, about 4000 tokens. |

## Tools

The server has few tools. Each tool does one task from start to end, so
that an agent needs one call for a usual question.

| Tool | Task |
| --- | --- |
| `describe_workspace` | Shows the loaded dataset with its bounds, the profiles, the transit feeds and what is available. |
| `locate` | Snaps points to the network and names the road. |
| `route` | Calculates a route. Options: via points, directions, alternatives, avoid, money costs, vehicle dimensions, departure time. |
| `travel_matrix` | Calculates times and distances between many points. Options: pairs only, nearest destinations. |
| `service_area` | Calculates the area that origins reach within time, distance, money or generalized cost limits. |
| `accessibility` | Counts the destinations that each origin reaches within time, money or generalized cost limits. |
| `transit_trip` | Plans a public transport journey. |
| `transit_reach` | Lists the stops, and optionally the area, that public transport reaches. |
| `optimize_trip` | Finds the best order of stops for one vehicle, by time or by a cost model. |
| `solve_vrp` | Plans the routes of a fleet. Returns the routes, the totals and the unassigned jobs with the reason. |
| `location_allocation` | Chooses facility sites for weighted demand. |
| `distribute_demand` | Spreads the values of polygons or points over target points or H3 cells. |
| `match_trace` | Matches a GPS log to roads. |
| `elevation` | Samples heights at points or along a line. |
| `indoor_route` | Routes inside an indoor site and door to door. |
| `h3_cells` | Reads H3 cell layers, summarizes the network per cell and aggregates points. |
| `start_simulation`, `simulation_status` | Start a traffic simulation, follow it and read its result. |
| `job_status` | Follows an import, an activation or a vehicle routing job. |
| `api_reference` | Looks up an operation of the HTTP API with its request schema. |
| `call_api` | Calls an operation of the HTTP API that has no tool. |

These tools change state. The server offers them only with `--allow-write`:

| Tool | Effect |
| --- | --- |
| `import_dataset` | Imports a street dataset, with optional [compaction](datasets.md). A long job with progress notifications. |
| `import_transit_feed` | Imports a GTFS feed. `clip` keeps the trips of a region. |
| `activate_workspace` | Loads a dataset, profiles and feeds for all clients. |
| `update_live_traffic` | Sets or clears live speeds and closures. |
| `edit_h3_layer` | Creates or paints a stored H3 cell layer. |
| `delete_workspace_item` | Deletes a dataset, a feed, a layer, a simulation or the result files. |

`distribute_demand` is in the first table, but its option `store_layer`
writes a [cell layer](h3-cells.md#cell-layers). The server refuses that
option without `--allow-write`.

### Vehicle routing, demand and costs

`solve_vrp` takes the problem as `problem` or as a JSON file in
`problem_file`. The problem is the `request` of `POST /v1/vrp` or a VROOM
problem. See [Vehicle routing](vehicle-routing.md).

```json
{"name": "solve_vrp", "arguments": {"problem_file": "examples/requests/vrp_groningen.json", "time_limit_s": 10}}
```

The full plan with the timetable of each route is in the result file.
`include_geometry` adds a GeoJSON file with the routes and the stops. For a
large problem, set `wait_seconds`: the search then runs as a job, and
`job_status` gives the plan when the tool returns before the end.

`distribute_demand` writes its points to a GeoJSON file. Pass the path of
that file as `demand_file` to `location_allocation`. See
[Demand data](demand-data.md).

`route`, `optimize_trip`, `service_area` and `accessibility` take `cost`,
which is a [cost model](cost-models.md):

```json
{"name": "service_area", "arguments": {
  "origins": [[6.5675, 53.2189]], "within_money": [5, 10],
  "cost": {"per_km": 1.4, "per_minute": 0.3, "currency": "EUR"}}}
```

`service_area` and `accessibility` use `cost` only with `within_money` or
`within_generalized_cost`. `within_generalized_cost` is not available for a
profile with `destination_only_penalty_s`, and the example car profile has
the default of that penalty.

### Inputs

- A point is `[lon, lat]`, `{"lon": 6.57, "lat": 53.22, "id": "depot"}` or
  the string `"6.57,53.22"`. Longitude is first.
- Results refer to a point by its `id`. A point without an id gets a prefix
  and its position: `o1` for the first origin, `d2` for the second
  destination.
- `profile` is a loaded profile id or a travel mode such as `car`,
  `bicycle` or `foot`. A mode selects the loaded profile of that mode.
  Without `profile`, a tool uses the default profile.
- Every other argument is optional and has a default. The description of
  the argument gives the default and the unit.
- Long point lists come from a file: `origins_file`, `destinations_file`,
  `stops_file`, `demand_file`, `candidates_file`, `targets_file`. The file is GeoJSON, a
  JSON array or CSV with `lon`, `lat` and optional `id` and `weight`
  columns.
- NetWeevil has no geocoder. A tool does not accept an address. The error
  message says so.

### Outputs

- Every result is a JSON object with `summary`: the answer in one or two
  sentences with units.
- Field names carry the unit: `distance_m`, `duration_s`, `area_km2`.
- A result is short by default. `detail: "detailed"` adds ids, snap
  distances and diagnostics. `include_geometry: true` adds geometry.
- Geometry and long tables go to a file under `.netweevil/agent/results/`.
  The result lists the file in `files` with a `path` and a resource `uri`.
  The server keeps the newest 200 files.
- When a list does not fit, the result has `truncated: true` and a `hint`
  that says how to get the rest.
- A tool keeps its response near 16000 characters. The server replaces a
  response of more than 100000 characters with a pointer to a file.
- Every tool has a JSON Schema for its input and its output. The result
  has the same content as `structuredContent` and as a text block.

### Errors

A tool error is a result with `isError: true` and a text that says what to
change. Examples:

```text
Point `origin` at [lon 53.2189, lat 6.5675] is outside the loaded dataset
`groningen`, which covers lon 6.1404..7.2786, lat 52.8124..53.5638. The
values look swapped: [6.5675, 53.2189] is inside the dataset.
```

```text
Invalid arguments for `service_area`:
- minutes: unknown field. Did you mean `within_minutes`?
```

A call to a tool that does not exist is a protocol error with the code
`-32602` and a suggestion.

## Resources and prompts

The server offers these resources:

| URI | Content |
| --- | --- |
| `netweevil://workspace` | Datasets, profile files, transit feeds, uploads and jobs. |
| `netweevil://service` | The loaded dataset, profiles and feeds. |
| `netweevil://datasets/{dataset_id}` | The manifest of a dataset. |
| `netweevil://profiles/{profile_id}` | The document of a loaded profile. |
| `netweevil://results/{file}` | A result file that a tool wrote. |
| `netweevil://reports/{file}`, `netweevil://runs/{file}` | Run reports and run manifests of the CLI. |
| `netweevil://docs/{path}` | A documentation page, for example `netweevil://docs/guides/routing.md`. |
| `netweevil://docs/llms.txt` | The list of the documentation pages. |
| `netweevil://openapi` | The description of the HTTP API. |

The server offers four prompts: `compare_travel_modes`,
`catchment_analysis`, `site_selection` and `delivery_round`. A prompt is a
task description with arguments that a user selects in the client.

## Safety model

- **Read-only by default.** Without `--allow-write` (`--mcp-allow-write`
  for the API), the server does not list the tools that change state. A
  call to one of them returns an error that names the option. `call_api`
  then accepts `GET` requests and the `POST` requests that only compute. A
  compute request with `store_layer` stores a cell layer, so it needs the
  option too.
- **Simulations are allowed by default.** A simulation uses memory and
  processor time in the server, but it stores nothing.
- **Files stay in the workspace.** A tool reads a file only when the real
  path of the file, with symbolic links resolved, is under the workspace
  directory or under a directory that you allowed with `--import-dir`
  (`--mcp-import-dir` for the API). A tool writes only to
  `.netweevil/agent/results/` and, for imports, to the usual directories
  of `.netweevil/`.
- **The HTTP endpoint is local.** `api serve` listens on `127.0.0.1` by
  default. On another address, the API serves `/mcp` only when a token is
  set.
- **Origin and host checks.** The endpoint refuses a request with an
  `Origin` header that is not a local origin, unless you allowed the
  origin with `--mcp-allow-origin`. Without a token, it also refuses a
  request whose `Host` header is not a local name. These checks stop a web
  page from calling the endpoint through the browser.
- **Optional bearer token.** With `--mcp-token <TOKEN>` or the environment
  variable `NETWEEVIL_MCP_TOKEN`, each request must send
  `Authorization: Bearer <TOKEN>`. The token is a shared secret. It is not
  the OAuth flow of the MCP specification. Use a reverse proxy with TLS
  when the endpoint is reachable from a network.
- **Tool annotations.** Each tool states whether it only reads
  (`readOnlyHint`). A tool that does more states whether it can delete or
  overwrite (`destructiveHint`) and whether a repeated call changes nothing
  more (`idempotentHint`). No tool reaches
  the internet (`openWorldHint` is false). Clients use the annotations to
  ask for confirmation.

!!! note
    The other routes of the HTTP API have no token and accept requests
    from any origin. The token and the origin check protect only `/mcp`.

## Protocol support

The server speaks MCP revision `2026-07-28`. It also accepts the revisions
`2025-11-25`, `2025-06-18`, `2025-03-26` and `2024-11-05`, which start with
`initialize`.

| Feature | Status |
| --- | --- |
| `server/discover`, `initialize`, `ping` | Supported |
| Tools with input schema, output schema, structured content and annotations | Supported |
| Resources with templates and pagination | Supported |
| Prompts | Supported |
| Progress notifications | Supported for the tools that wait: imports, activation, jobs, simulations |
| Cancellation | stdio: `notifications/cancelled`. HTTP: close the response stream. |
| Streamable HTTP | `POST` only. The response is JSON, or an event stream when the request has a progress token. |
| Sessions, the `GET` stream, resumption | Not offered. The server keeps no session. |
| Tasks extension | Not implemented. Long jobs use `job_status` and `simulation_status`. |
| OAuth authorization | Not implemented. See the bearer token above. |
| Resource subscriptions, completion, logging, sampling, elicitation | Not implemented |

The server is a small JSON-RPC implementation on the HTTP stack that the
API already uses. It does not use the `rmcp` SDK. That SDK released three
major versions in 2026 and brings its own schema, time and HTTP
dependencies. The hand-written server adds one small crate to the build
(`tower`, which the HTTP stack already contained). The release executable
is 4.1 MB larger with the server and the embedded documentation (80.1 MB
against 76.0 MB).

## llms.txt

`docs/llms.txt` is an index of this documentation for language models: a
summary and one link for each page. `docs/llms-full.txt` holds all pages in
one Markdown file. The documentation site serves both files. A running API
serves them at `/llms.txt` and `/llms-full.txt`.

`scripts/gen_llms_txt.py` generates the two files from `mkdocs.yml` and the
pages. Run it after you change the documentation. `--check` reports a stale
file with exit code 1. The script tests and the documentation workflow run
this check.

## Agent skill

`agents/skills/netweevil/` is an agent skill: a `SKILL.md` file with rules
and recipes, and two reference files for the MCP tools and the CLI. Copy
the directory to the skills directory of your agent, for example
`.claude/skills/netweevil/`.

## The CLI for agents

Every command accepts the global option `--output json`. The command then
prints one JSON document on stdout when it ends:

```bash
netweevil --output json analyze route \
  --dataset groningen \
  --profile examples/profiles/car_research_v1.yml \
  --request examples/requests/route.json
```

```json
{"ok": true, "command": "analyze route",
 "messages": ["route result written to ...", "run manifest written to ..."],
 "files": ["/work/.netweevil/runs/route_demo_001.json", "/work/.netweevil/runs/run-....json"],
 "result": {"route_id": "route_demo_001", "summary": {"total_distance_m": 791.3}}}
```

- `files` lists the files that the command wrote.
- `result` is the content of the first JSON file, when the file has at most
  1 MB. For a larger file the document has `result_omitted`.
- On failure the document has `"ok": false`, `error` and `causes`.
- Exit code 0 means success, 1 means failure and 2 means wrong arguments.
- Log lines go to stderr in every mode.
- No command asks a question on the terminal.

## Evaluation

`agents/eval/run_eval.py` drives the server through tasks that an agent
gets on the Groningen dataset. Each task is the sequence of tool calls for
one question, with a check of the answer. The script counts the round trips
and the size of what a model reads.

The numbers below are from one run of each variant on the Groningen extract
(504,584 nodes) with a transit feed of three service days. The machine has
16 cores and was under heavy load from other work (load average about 45).
The three rows with a median of 9 runs are from an earlier run and were not
repeated.
Token counts are estimates: characters divided by 4. No language model took
part: the script shows what a model reads and how many calls a correct plan
needs.

| Measure | Value |
| --- | --- |
| Read-only tasks that pass | 28 of 28 on stdio, on stdio with revision `2025-11-25`, and on Streamable HTTP |
| Tasks that change state (`--allow-write`) | 3 of 3 |
| Round trips for the 28 read-only tasks | 42 in total, median 1 for each task |
| Text of the tool results that a model reads | about 11,900 tokens for the 28 tasks, median 298 for each task |
| Largest single tool result | 8,704 characters (a matrix of 60 by 60 points: the summary rows, with the full matrix in a file) |
| `tools/list`, 19 read-only tools | 52,526 characters, about 13,100 tokens |
| `tools/list`, 25 tools with `--allow-write` | 66,119 characters, about 16,500 tokens |
| Start of `mcp serve` to the reply to `server/discover` | median 77 ms of 9 starts (13 to 125 ms) |
| Start of `mcp serve` to the first route result, with the dataset load | median 4.2 s of 9 starts (3.6 to 4.8 s) |
| A route call over stdio with the dataset loaded | median 3.4 ms (9 runs of 20 calls) |

The recorded transcripts and summaries are in `agents/eval/results/`.

The official tools were also run against the server. The MCP Inspector
2.13.0 in CLI mode lists the tools, resources and prompts and calls a tool
over both transports. Its schema check reports no error and one warning:
the `response` field of `call_api` accepts any JSON value. Of the server
scenarios of `@modelcontextprotocol/conformance`, these six pass:
`server-initialize`, `ping`, `tools-list`, `resources-list`, `prompts-list`
and `dns-rebinding-protection`. The other scenarios need a test server with
fixed tool names and do not apply.

### Limits

- `avoid.road_types` excludes motorways, tracks and ferries completely.
  `tolls` is a preference only: the route can still use a toll road.
- The server has no geocoder and no place search.
- The tool list takes about 10,800 tokens, of which about 7,300 tokens are
  names, descriptions and input schemas. Many clients show a model only
  that part.
- `tools/list` does not show every bound of an argument. The server checks
  the arguments against the full schema, and the error names the bound.
- `/mcp` is not in `openapi.yaml`, because it is not a REST operation.

Run it in a workspace that has the dataset `groningen` and the transit feed
`groningen_ov`:

```bash
python3 agents/eval/run_eval.py --transcript /tmp/transcript.md
python3 agents/eval/run_eval.py --allow-write --import-dir /data   # the tasks that change state
```

## Related information

- [HTTP API](../api/index.md)
- [CLI reference](../cli/reference.md)
- [Simulation](simulation.md)
- [H3 cells](h3-cells.md)
