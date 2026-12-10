# Python

The `netweevil` Python package runs the routing engine inside the Python
process. The same package is a client of a running `netweevil api serve`,
with the same methods and the same results.

- `netweevil.open(root)` loads a workspace into the process. There is no
  server, no socket and no serialization between Python and the engine.
- `netweevil.connect(url)` talks to a server. Bulk methods use the
  [Arrow endpoints](../api/arrow.md).

Both return a `netweevil.Engine`.

## Build and install

The package is in `bindings/python`. It is built with
[maturin](https://www.maturin.rs) and is not a member of the Cargo
workspace, so `cargo build` and `cargo test` at the repository root do not
need a Python toolchain.

```bash
cd bindings/python
uvx maturin build --release
uv pip install target/wheels/netweevil-*.whl
```

The wheel uses the stable ABI (`abi3`) and runs on CPython 3.9 and later.
NumPy is the only required dependency. `pyarrow` (or another Arrow library)
is needed only to read tables as Arrow data, and `h5py` only for OMX files.

## Load a dataset

```python
import netweevil

engine = netweevil.open(
    ".",                                  # the directory that holds .netweevil/
    dataset="groningen",
    profile="examples/profiles/car_research_v3.yml",
)
print(engine.dataset_id, engine.profile_ids)
```

A profile that was not compiled for the dataset is compiled and cached, as
`api serve` does. Without `dataset` and `profile` the selection saved in the
workspace is loaded.

A workspace without a dataset opens in setup mode. Import and load one from
Python:

```python
engine = netweevil.open("work")
engine.import_dataset("groningen-latest.osm.pbf", "groningen")
engine.activate("groningen", "examples/profiles/car_research_v3.yml")
```

`import_dataset`, `import_transit` and `activate` wait for the job and
return its record. With `wait=False` they return the job id, and
`wait_job(job_id)` waits later.

## Matrices

`matrix` takes `(n, 2)` arrays of `[lon, lat]` points and returns a
`Matrix`.

```python
import numpy as np

points = np.array([[6.5665, 53.2194], [6.5303, 53.2410], [6.5641, 53.2108]])
matrix = engine.matrix(points)                  # destinations default to the origins
seconds = matrix.values("travel_time_s")        # (3, 3) float64, read-only
metres = matrix.values("distance_m")
```

- `values` returns a view of the memory that the engine filled. Nothing is
  copied.
- A cell without a path holds infinity.
- `metrics` selects `travel_time_s`, `distance_m`, `generalized_cost` (these
  three by default) and `money`. `cost_model` takes a
  [cost model](cost-models.md).
- The matrix is computed in blocks of `block_size` cells (16,000,000 by
  default). Ctrl-C is checked between blocks.

Write a matrix to a file:

```python
matrix.write("matrix.parquet")                  # one row per origin
matrix.write("matrix.parquet", layout="long")   # one row per pair
matrix.write("matrix.csv")                      # always one row per pair
matrix.write("matrix.arrow")                    # Arrow IPC stream
netweevil.omx.write("matrix.omx", matrix, origin_ids=zone_ids, destination_ids=zone_ids)
```

`matrix.to_table()` gives the same data as an Arrow table.

## Many routes

`routes` takes `(n, 4)` rows of `[origin_lon, origin_lat, destination_lon,
destination_lat]` and returns a `Table` with one row per pair, in input
order.

```python
table = engine.routes(pairs, geometry="wkb")
table.column("travel_time_s")     # NumPy float64, NaN where there is no route
table.column("status")            # int8 codes
table.labels("status")            # ['ok', 'no_route', 'no_snap']
```

`geometry` is `none`, `polyline5`, `polyline6` or `wkb`. A `wkb` column
carries the GeoArrow extension type `geoarrow.wkb`.

## Tables and Arrow

A `Table` holds Arrow record batches. It implements the Arrow PyCapsule
interface (`__arrow_c_stream__` and `__arrow_c_schema__`), so Arrow
libraries take it without a copy:

```python
import pyarrow, polars, geopandas

pyarrow.table(table)
polars.from_arrow(table)
geopandas.GeoDataFrame.from_arrow(table)
```

- `table.column(name)` returns a NumPy array for numbers and booleans, and
  a list for strings and WKB. Use an Arrow library for large string or
  geometry columns.
- `table.write(path)` writes `.parquet` (GeoParquet when there is a
  geometry), `.csv` or `.arrow`.
- `table.to_ipc()` and `Table.from_ipc(data)` convert to and from an Arrow
  IPC stream.

The other table methods take the request document of the JSON endpoint:

| Method | Request of | Rows |
|---|---|---|
| `od_table(request)` | `POST /v1/od` | One per pair. |
| `service_area_table(request)` | `POST /v1/service-area` | One per feature, geometry as WKB. |
| `accessibility_table(request)` | `POST /v1/accessibility` | One per origin. |
| `snap(points)` | — | One per point: the snapped position, or `snapped = False`. |

## Single routes

```python
route = engine.route_barebones([6.5665, 53.2194], [6.5303, 53.2410], geometry="polyline6")
route.status, route.travel_time_s, route.distance_m, route.generalized_cost, route.geometry
```

`route_barebones` returns a named tuple. For a route with its report, steps
or alternatives, use the JSON methods below.

## Every other analysis

Methods that return a report take and return the documents of the
[HTTP API](../api/index.md) as Python dictionaries:

```python
result = engine.route({"origin": {...}, "destination": {...}})
result = engine.directions(request)
result = engine.od(request)
result = engine.service_area(request)
result = engine.accessibility(request)
result = engine.trip(request)
result = engine.location_allocation(request)
result = engine.transit_route(request, feed_id="ov_2026")
started = engine.simulation_start(scenario)
state = engine.simulation(started["simulation_id"])
```

`engine.call(path, body)` reaches every endpoint of the API in the same
way, for example `engine.call("/v1/dispatch", {...})`. A local engine
answers these through the same handlers as the server, without a socket.

The vehicle routing solver needs no dataset:

```python
problem = netweevil.vrp_problem(open("X-n101-k25.vrp").read(), rounding="nearest")
solution = netweevil.vrp_solve(problem, {"time_limit_s": 5, "seed": 1})
```

## Threads

- Every call releases the GIL while the engine or the network works.
- An `Engine` holds a shared, immutable engine. Share one `Engine` between
  threads; do not open one per thread.
- Bulk calls use all cores by themselves. Threads help when several
  independent requests run at the same time.

## Errors

| Exception | When |
|---|---|
| `netweevil.RequestError` | The request was refused: bad input, an unknown profile, a limit. |
| `netweevil.NotReadyError` | No dataset is loaded. |
| `netweevil.TransportError` | The server cannot be reached or the connection broke. |
| `netweevil.NetweevilError` | The base class of the three, and any other failure. |

`error.status` is the HTTP status that the API answers with for this error
(`None` for a transport error). `error.diagnostics` holds the diagnostics of
the API. Wrong argument types and shapes raise `ValueError` or `TypeError`
before anything runs.

## A remote engine

```python
remote = netweevil.connect("http://127.0.0.1:8080")
matrix = remote.matrix(points)        # POST /v1/arrow/matrix
table = remote.routes(pairs)          # POST /v1/arrow/routes
```

Every method of a local engine exists on a remote engine with the same
arguments. `matrix` and `routes` read the answer block by block; Ctrl-C
closes the connection, and the server then stops the computation.

Paths given to `import_dataset` and `activate` on a remote engine are paths
on the server.

## Tests and benchmark

```bash
cd bindings/python
uv venv && uv pip install target/wheels/netweevil-*.whl pytest pyarrow h5py
NETWEEVIL_TEST_ROOT=/path/to/workspace uv run --no-project pytest
```

The tests that need a road network are skipped without a workspace.
`NETWEEVIL_TEST_URL` adds the tests that compare a server with the
in-process engine.

`benchmarks/compare.py` times a matrix, a route batch and single routes
with the in-process engine, the Arrow endpoints and the JSON endpoints, and
checks that the three agree. The measured results are in
[Arrow tables](../api/arrow.md#measured-speed).

## Related pages

- [Arrow tables](../api/arrow.md)
- [HTTP API](../api/index.md)
- [Batch analysis](batch-analysis.md)
- [Benchmarking](benchmarking.md)
