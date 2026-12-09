# Arrow tables

The `/v1/arrow/*` endpoints return bulk results as tables instead of JSON
documents. They run the same analyses as the JSON endpoints, on the same
engine, and return the same values. Use them when a result has many rows: a
large matrix, a long list of routes or OD pairs, many service area polygons.

| Endpoint | Same analysis as | Rows |
|---|---|---|
| `POST /v1/arrow/matrix` | `POST /v1/matrix` | One per origin (`dense`) or per pair (`long`). |
| `POST /v1/arrow/routes` | `POST /v1/route/barebones/batch` | One per pair. |
| `POST /v1/arrow/od` | `POST /v1/od` | One per pair. |
| `POST /v1/arrow/service-area` | `POST /v1/service-area` | One per feature. |
| `POST /v1/arrow/accessibility` | `POST /v1/accessibility` | One per origin. |
| `POST /v1/arrow/snap` | — | One per point. |

The columns of every table are in the [API reference](reference.md).

## Formats

The `format` query parameter selects the encoding:

| `format` | Content type | Notes |
|---|---|---|
| `arrow` (default) | `application/vnd.apache.arrow.stream` | Arrow IPC stream. |
| `parquet` | `application/vnd.apache.parquet` | Parquet file. GeoParquet 1.1 when the table has a geometry. |
| `csv` | `text/csv` | Geometry as hexadecimal WKB. |

- Status columns are dictionary-encoded strings.
- Geometry columns are WKB with the GeoArrow extension type `geoarrow.wkb`
  and the CRS `OGC:CRS84`.
- A value that does not exist is null. In a matrix, a pair without a path
  is infinity.

## Matrices

```bash
curl -s http://127.0.0.1:8080/v1/arrow/matrix \
  -H 'Content-Type: application/json' \
  --data @examples/api/arrow_matrix.json -o matrix.arrows

curl -s 'http://127.0.0.1:8080/v1/arrow/matrix?format=parquet' \
  -H 'Content-Type: application/json' \
  --data @examples/api/arrow_matrix.json -o matrix.parquet
```

The request holds plain coordinate arrays:

```json
{
  "request": {
    "origins": [[6.5665, 53.2194], [6.5303, 53.2410]],
    "destinations": [[6.5716, 53.2148]],
    "metrics": ["travel_time_s", "distance_m"]
  }
}
```

- `metrics` are `travel_time_s`, `distance_m`, `generalized_cost` (these
  three by default) and `money`. `cost_model` takes a cost model, as in
  `POST /v1/matrix`.
- The `dense` layout has the column `origin_index` and one fixed-size list
  of float64 per metric, with one value per destination. A reader sees each
  metric as a contiguous `origins x destinations` array.
- The `long` layout (`layout=long`, and always for Parquet and CSV) has
  `origin_index`, `destination_index` and one float64 column per metric.
- The paths are the ones that `POST /v1/matrix` finds with
  `ignore_unreachable` connectivity. The totals are equal up to the order of
  floating-point additions.
- There is no cell limit. `POST /v1/matrix` accepts at most 4,000,000 cells
  in one request.

## Routes

`POST /v1/arrow/routes` accepts the JSON body of
`POST /v1/route/barebones/batch`. It also accepts an Arrow IPC stream with
the float64 columns `origin_lon`, `origin_lat`, `destination_lon` and
`destination_lat`; the options then come from the query string
(`profile_id`, `engine_mode`, `snap_max_distance_m`, `geometry`).

`geometry` is `none`, `polyline5`, `polyline6` or `wkb`.

## Blocks, back-pressure and cancellation

The matrix and route endpoints compute the result in blocks and send each
block as one record batch as soon as it is ready.

- `block_size` sets the cells (matrix, default 16,000,000) or pairs (routes,
  default 32,768) per block.
- The server computes one block ahead of the client at most. A client that
  reads slowly holds the computation back.
- When the client closes the connection, the server stops before the next
  block.
- An error before the first block is an ordinary JSON error answer with its
  HTTP status. An error after the first block ends the stream early; the
  schema metadata `netweevil:total_rows` tells a reader how many rows a
  complete answer has.
- Small matrix blocks cost time, because every block repeats the
  destination side of the search. Keep the default unless the answer must
  arrive in parts.

The other table endpoints compute the whole result and then send it.

## Clients

- Python: [`netweevil.connect(url)`](../guides/python.md) uses these
  endpoints for `matrix`, `routes`, `od_table`, `service_area_table`,
  `accessibility_table` and `snap`.
- Any Arrow library reads the stream, for example
  `pyarrow.ipc.open_stream(response)`.
- Rust: the `netweevil-client` crate (`crates/client`).
- Without a server at all: the Python package runs the engine
  [in the process](../guides/python.md).

## Measured speed

The numbers below are from one machine and one dataset. They show the
size of the effect, not a guarantee.

- Dataset: Groningen (OSM extract, 504,584 nodes, 1,040,431 edges), profile
  `examples/profiles/car_research_v3.yml`.
- Machine: 16 hardware threads, shared with other jobs during the runs
  (load average 31 to 68). Absolute times are therefore high and vary; the
  JSON and Arrow runs of one workload alternate in the same minutes.
- A time runs from the start of the request to the moment the client holds
  the values as arrays. Each row is the median of 3 or 5 runs, except
  where the row says otherwise.
- After each run the values of both interfaces were compared. No workload
  had a pair that one interface reached and the other did not. Distances
  were equal. Times and costs were equal, except in matrices of 1,000 x
  1,000 and above, where the largest relative difference was 1.5e-15.

Server on the same machine, Rust client (`netweevil bench bulk`):

| Workload | JSON endpoint | Arrow endpoint | Ratio | JSON body | Arrow data |
|---|---|---|---|---|---|
| Matrix 100 x 100 | 0.199 s | 0.138 s | 1.4 | 5.2 MiB | 0.2 MiB |
| Matrix 300 x 300 | 0.961 s | 0.566 s | 1.7 | 46.5 MiB | 2.1 MiB |
| Matrix 1,000 x 1,000 | 8.66 s | 1.65 s | 5.3 | 518 MiB | 22.9 MiB |
| Matrix 2,000 x 2,000 | 42.4 s | 5.88 s | 7.2 | 2,079 MiB | 91.6 MiB |
| Matrix 5,000 x 5,000 (one run) | 223 s (7 requests) | 29.4 s | 7.6 | 12,975 MiB | 572 MiB |
| 10,000 barebones routes | 0.577 s | 0.534 s | 1.1 | 0.5 MiB | 1.0 MiB |
| 100,000 barebones routes | 8.14 s (5 requests) | 6.69 s | 1.2 | 4.5 MiB | 12.1 MiB |
| 10,000 OD pairs | 3.61 s (2 requests) | 3.64 s | 1.0 | 5.3 MiB | 13.5 MiB |
| Service areas, 20 origins, polygons | 0.320 s | 0.239 s | 1.3 | 3.7 MiB | — |

Python (`bindings/python/benchmarks/compare.py`), results as NumPy arrays.
"In process" is `netweevil.open`; "Arrow" and "JSON" are a server on the
same machine, read with `netweevil.connect` and with `json.loads`:

| Workload | JSON | Arrow | In process |
|---|---|---|---|
| Matrix 100 x 100, travel time | 0.526 s | 0.376 s | 0.246 s |
| Matrix 1,000 x 1,000, travel time | 16.2 s | 1.61 s | 1.73 s |
| Matrix 2,000 x 2,000, travel time | 79.4 s | 4.49 s | 4.11 s |
| Matrix 5,000 x 5,000, travel time | not run | 27.0 s | 23.8 s |
| 10,000 barebones routes | 1.04 s | 1.07 s | 0.856 s |
| 100,000 barebones routes | 9.71 s | 9.31 s | 9.41 s |
| 2,000 single routes, one call each | 2,451 µs per route | — | 440 µs per route |

What the numbers say:

- A matrix gains the most, and more as it grows. The JSON endpoint builds
  one object per cell with ids, status and snap distances; from 1,000 x
  1,000 upward its time is mostly that and the JSON text. The Arrow
  endpoint sends 8 bytes per value. It also uses the flat many-to-many
  kernel of the engine, which is faster than the per-cell path for large
  matrices.
- Route and OD batches gain little. Their time is the routing itself, and
  the JSON of a barebones batch is already flat arrays. The Arrow endpoint
  removes the request size limit (one request instead of several) and gives
  typed columns.
- For single routes from Python, the in-process engine avoids the HTTP
  round trip and the JSON of each call.
- In process and Arrow over a local socket are equally fast for bulk work.
  Use the in-process engine to avoid running a server, and for many small
  calls.

A persistent binary connection for single routes was also built and
measured (40-byte request and answer frames over an upgraded HTTP
connection). Against `POST /v1/route/barebones` on a keep-alive connection
it reached 1.09 to 1.19 times the throughput with one client thread and
0.99 to 1.46 times with eight (three rounds of 2,000 routes each). That is
not a clear gain, so it is not part of the API. gRPC and Arrow Flight were
not built and not measured: both carry the same Arrow batches as these
endpoints and add an HTTP/2 stack. A Unix socket and shared memory were not
measured either; the in-process engine covers the local case.

Run the comparison again with
[`netweevil bench bulk`](../guides/benchmarking.md#measure-bulk-requests-json-against-arrow)
and `bindings/python/benchmarks/compare.py`.

## Related pages

- [HTTP API](index.md)
- [Python](../guides/python.md)
- [Benchmarking](../guides/benchmarking.md)
