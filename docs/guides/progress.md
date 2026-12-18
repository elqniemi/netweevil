# Progress and cancellation

Long analyses report their progress. A matrix reports its cells, an OD batch
its pairs, a service-area request its origins. You can read the progress on
the command line, over HTTP, in the web console and in the QGIS plugin, and
you can stop an analysis that runs.

## Command line

The commands under `analyze`, `plan` and `experiment` show one progress line
on stderr while an analysis runs:

```text
matrix cells: 6250000 of 25000000 (25.0%), 0:30 elapsed, about 1:00 left
```

The time left comes from the pace of the stage so far. While the command
loads data, or runs a step without a count, the line shows `working` and the
elapsed time. The line is removed before the command prints its output.

The global option `--progress` sets when the line shows.

| Value | Behaviour |
| --- | --- |
| `auto` (default) | A line that is redrawn in place, when stderr is a terminal. A command that ends within half a second shows nothing. |
| `on` | Also when stderr is a file or a pipe. Then the command writes a plain line when a stage starts and every 5 seconds. |
| `off` | No progress. |

Results and `--output json` documents go to stdout and are not changed.
Press Ctrl+C to stop a command.

## HTTP API

A client makes a token and sends it with the analysis request. It then asks
for the progress with the same token on a second connection.

1. Make a token of 8 to 64 characters from `A-Z`, `a-z`, `0-9`, `_` and `-`.
   Use a random value.
2. Send the analysis request with the header `X-NetWeevil-Progress: <token>`.
3. While the request runs, call `GET /v1/progress/{token}`.

```bash
curl -s -X POST http://127.0.0.1:8080/v1/matrix \
  -H 'content-type: application/json' \
  -H 'X-NetWeevil-Progress: run-4f2a9c1e' \
  --data @matrix.json > result.json &

curl -s http://127.0.0.1:8080/v1/progress/run-4f2a9c1e
```

```json
{
  "id": "run-4f2a9c1e",
  "state": "running",
  "stage": "matrix cells",
  "done": 600000,
  "total": 25000000,
  "percent": 2.4,
  "elapsed_s": 3.21,
  "cancel_requested": false
}
```

| Member | Meaning |
| --- | --- |
| `state` | `running`, `done`, `failed` or `cancelled`. |
| `stage` | The loop that counts. Empty before the first stage, for example while the request waits for a worker. |
| `done`, `total` | Units of the stage. `total` is 0 when the stage cannot tell. |
| `percent` | The complete share of the stage. `null` without a total. |
| `elapsed_s` | Seconds since the request arrived, up to its end. |

An analysis can have several stages, one after the other. The count starts
again with each stage.

### Stages

| Analysis | Stages, in order |
| --- | --- |
| Matrix, OD batch | `snap points`, `endpoint searches`, `matrix cells` or `od pairs`, `result rows` |
| Matrix under a cost model | `endpoint totals`, `matrix rows`, `matrix cells` |
| Sparse matrix | `matrix columns`, `matrix rows`, `matrix cells`. With a time limit also `time limit sample`, `candidate columns`, `candidate rows` |
| Accessibility | `accessibility origins`, `accessibility rows` |
| Service area | `service areas`, `service area bands`, `service area features` |
| Service-area sequence | `frames` |
| Betweenness | `betweenness origins` |
| Barebones route batch | `routes` |
| Trip | `trip legs` |
| Scenario batch | `scenario analyses` |
| Transit service area | `service areas`, `street isochrones` |
| Transit stop costs, transfer tables | `transit points`, `transfer stops` |

The names are for people. Show them; do not make a program depend on them.
A single route, a locate request and other short requests report no stage.

The answer is status `404` when the service does not know the token. The
request has not arrived yet, or it ended more than 60 seconds ago. A service
older than this feature sends `404` for every token. A client keeps waiting
for the analysis request in both cases.

### Stop a request

`DELETE /v1/progress/{token}` asks the analysis to stop. The analysis stops
between two units of its work. Its request then answers with status `409`:

```json
{"error": "the analysis was cancelled"}
```

An analysis also stops when the connection of its request closes before the
answer, if the request named a token. A request without the header runs to
its end as before.

A step without a check, such as writing a large response, runs to its end.

### Jobs

Imports, plan runs, and vehicle routing and location-allocation with
`async: true` are jobs. They have their own record with a stage and a
percentage at `GET /v1/workspace/jobs/{job_id}`. See the
[HTTP API](../api/index.md).

## Tools

- The [web console](../tools/web-console.md) shows a progress bar with a
  Cancel button while a request runs.
- The [QGIS plugin](../tools/qgis-plugin.md) runs requests in the background
  and shows a progress bar with a Cancel button in its panel.
- The [browser app](browser-app.md) runs the engine in the page and gets the
  same stages from it.

## For library users

`netweevil_core::progress` is the handle behind all of this. Make a
`Progress`, run the analysis inside `progress::scope`, and read
`Progress::snapshot` from another thread, or pass an observer to
`Progress::with_observer`. `Progress::cancel` asks the analysis to stop; it
then returns the error `Cancelled`. Without a `Progress` in scope the engine
reports nothing and the calls cost one branch.
