# Low-memory mode

A large matrix, OD batch, accessibility run or service-area request holds
its whole search state in memory at once. On a machine with little RAM that
state does not fit. The low-memory mode works through the same request in
blocks and keeps the state of one block at a time. The values of the result
are the same.

Use it when an analysis runs out of memory, or when it must share a machine
with other work. On a machine with enough RAM the default mode is faster.

## Turn it on

Give the analysis a memory budget: a size such as `512MB` or `2GB`. The
units are binary, so `1GB` is 1,073,741,824 bytes. A bare number is a count
of bytes. The smallest budget is `64MB`.

=== "CLI"

    ```bash
    netweevil analyze matrix \
      --dataset netherlands \
      --profile examples/profiles/car_research_v3.yml \
      --origins origins.gpkg \
      --destinations destinations.gpkg \
      --memory-budget 1GB \
      --out matrix.csv
    ```

    `analyze matrix`, `analyze od`, `analyze accessibility` and
    `analyze service-area` take `--memory-budget`. The flag overrides the
    budget of a request document.

=== "Request document"

    ```json
    {
      "points": [{"id": "a", "lon": 4.9, "lat": 52.37}],
      "memory_budget": "1GB"
    }
    ```

    `memory_budget` stands at the top level of a point set, an OD pairs
    document and a service-area request, next to `snap` and `avoid`. When
    the origins and the destinations of one request both carry a budget,
    the smaller one applies.

=== "HTTP"

    ```bash
    curl -X POST http://127.0.0.1:8080/v1/matrix \
      -H 'content-type: application/json' \
      --data '{"request": {
        "origins": {"points": [{"id": "a", "lon": 4.9, "lat": 52.37}], "memory_budget": "1GB"},
        "destinations": {"points": [{"id": "b", "lon": 4.48, "lat": 51.92}]}
      }}'
    ```

    `POST /v1/matrix`, `/v1/od`, `/v1/accessibility` and `/v1/service-area`
    read the field from their request documents.

=== "Environment"

    ```bash
    NETWEEVIL_MEMORY_BUDGET=1GB netweevil api serve \
      --dataset netherlands \
      --default-profile examples/profiles/car_research_v3.yml
    ```

    `NETWEEVIL_MEMORY_BUDGET` is the budget of every analysis whose request
    carries none. It applies to the CLI and to the server.

## What changes

| Analysis | Default mode | Low-memory mode |
| --- | --- | --- |
| Matrix | Searches every origin and destination, then holds a route record and a row for every cell | Routes the cells in blocks between a group of origins and a group of destinations. Drops the route records of a block when its rows are built |
| OD batch | Holds a route record and a row for every pair | Routes the pairs in blocks of neighbouring origins |
| Accessibility | Holds the reachable network of every origin until all rows are built | Expands a few origins at a time and drops each reachable network when its rows are built |
| Service areas | Holds the reachable network and the bands of every origin until the result is built | Expands a few origins at a time. With `multi_origin_mode: overlap` it builds the output of each origin and drops its bands. With `merge` it adds the bands of each origin to the union and drops them. With `cut` and `count` it still holds the bands of every origin |

The blocks follow a space-filling curve over the points, so the origins of
one block lie close together and read the same part of the network files.
The budget sets the size of a block and the number of worker threads. A
smaller budget means smaller blocks, fewer threads and a longer run.

The progress stages count the same units as in the default mode: matrix
cells, OD pairs and origins. An analysis that is cancelled stops between two
blocks or two origins. See [Progress and cancellation](progress.md).

## Which results are written block by block

Only a result that leaves memory block by block lets a large request run in
little memory.

| Command | Result file | Written |
| --- | --- | --- |
| `analyze matrix`, `analyze od` | `.csv` | Block by block. The matrix can then have more than 4,000,000 cells |
| `analyze matrix`, `analyze od` | `.json`, `.parquet`, `.geojson`, `.gpkg`, `.geoparquet` | In one piece |
| `analyze accessibility`, `analyze service-area` | all formats | In one piece |
| HTTP API | all responses | In one piece |

The CLI prints a note on stderr that says which of the two applies.

A CSV file that is written block by block differs from the CSV file of the
default mode in two ways:

- The rows come in block order, not in request order. Every row names its
  origin and destination, or its pair.
- The rows have route geometry only if the request sets
  `returns.geometry`. Otherwise `geometry_wkt` holds the straight line
  between the two points. The default mode puts the route line in every CSV
  row, which is most of the memory and most of the file of a large matrix.
- The times and costs are those of the `.json` result. The default CSV adds
  them up along the route line, so its values can differ from them in the
  last digits. The largest difference in a 150 × 150 matrix of Groningen was
  5 parts in 10^15.

## What the budget counts

The budget counts what the analysis allocates for its searches: the search
spaces of the origins and destinations of a block, the route records and
rows of that block, and the reachable networks that are open at one time.
Half of the budget is for the block. The other half is for the worker
threads, 48 MB each for a matrix or an OD batch.

The budget does not count:

- The mapped network files. The operating system reads them on demand and
  can drop their pages when memory is short. A machine with less RAM than
  the files reads them from disk again and again and runs much slower.
- What the engine holds for the dataset whatever the request: its indexes
  and the cache of unpacked shortcuts, which grows as routes are found.
  On the Netherlands this is about 1 GB.
- A result that is built in one piece (see the table above). A matrix row
  takes about 1 kB.
- The points of the request and their snapped positions.
- The union of a service-area request with `multi_origin_mode: merge`. It
  has one interval for each reached stretch of an edge and each threshold,
  however many origins reach it.
- The bands of all origins of a service-area request with
  `multi_origin_mode: cut` or `count`, which are compared at the end. Use
  `overlap` or `merge` for a request with many origins.
- A matrix or OD request with a departure or arrival time, a scenario,
  overlays, `constraints` or `pareto`. These are searched pair by pair in
  both modes and do not use blocks.
- A matrix or OD request with a `cost_model`. Its money is added to the
  finished result, so the result is built in one piece.

One block always holds at least one cell or one origin. A single search
that needs more than the budget still runs.

## Measured numbers

These numbers are from version 0.4.0-alpha on a virtual machine with 16
cores (AMD EPYC Milan) and 62 GB of RAM, in December 2026. The data sets are
OpenStreetMap extracts: Zuid-Holland with 3.8 million directed edges and the
Netherlands with 27.6 million. The profile is
`examples/profiles/car_research_v3.yml`. The points are random points on
each network.

Every run had its own memory limit: a systemd scope with `MemoryMax` and no
swap. "Peak memory" is the largest resident set of the process. It includes
the pages of the mapped network files that were in memory. "Allocated" is
the largest amount the process had allocated itself, sampled five times a
second. Both are in MB of 1,048,576 bytes.

### Matrix of 1000 × 1000 points

With a limit of 12 GB both modes have room:

| Data set | Mode | Result file | Time | Peak memory | Allocated |
| --- | --- | --- | --- | --- | --- |
| Zuid-Holland | default | `.json` | 12.4 s | 4,539 MB | 3,763 MB |
| Zuid-Holland | `1GB` | `.json` | 14.5 s | 2,405 MB | 1,663 MB |
| Zuid-Holland | `256MB` | `.json` | 39.7 s | 1,710 MB | 967 MB |
| Zuid-Holland | `1GB` | `.csv` | 16.7 s | 2,011 MB | 1,216 MB |
| Zuid-Holland | `256MB` | `.csv` | 41.2 s | 1,296 MB | 553 MB |
| Netherlands | default | `.json` | 43.8 s | 10,158 MB | 5,800 MB |
| Netherlands | `1GB` | `.json` | 62.9 s | 7,082 MB | 2,304 MB |
| Netherlands | `1GB` | `.csv` | 61.7 s | 6,705 MB | 1,913 MB |

The low-memory results equal the default ones. The `.json` files are the
same byte for byte. The cells of the `.csv` files have the values of the
`.json` cells.

What the numbers show:

- The allocated memory is the budget plus what the budget does not count.
  A `.json` result adds the whole matrix: about 1 kB for each cell.
- A budget of `1GB` costs 17% to 44% more time than the default mode. A
  budget of `256MB` leaves two worker threads and takes three times as
  long.
- The default mode puts a route line in every row of a `.csv` file. The
  Zuid-Holland matrix as `.csv` did not fit the 12 GB limit in the default
  mode.

A matrix of 3000 × 3000 points on Zuid-Holland has 9,000,000 cells, more
than the default mode takes. With `--memory-budget 1GB` and a `.csv` result
it took 152 s. The peak memory was 2,432 MB, of which 1,618 MB allocated.
The file has 9,000,000 rows and 2.1 GB. Nine times the cells of the matrix
above took a third more allocated memory.

### With less memory than the default mode needs

The Netherlands matrix again, under lower limits. Each of these runs
started with the network files out of the page cache, as after a restart,
so that every page it read counted towards its limit.

| Limit | Mode | Result file | Time | Peak memory | Allocated |
| --- | --- | --- | --- | --- | --- |
| 8 GB | default | `.json` | 54.8 s | 7,885 MB | 5,822 MB |
| 8 GB | `1GB` | `.csv` | 69.1 s | 6,705 MB | 1,909 MB |
| 4 GB | default | `.json` | not finished after 300 s | | |
| 4 GB | `1GB` | `.csv` | 255 s | 3,476 MB | 1,923 MB |

- The default mode allocates 5.8 GB for this matrix. That fits a limit of
  8 GB and does not fit one of 4 GB. The amount grows with the number of
  cells.
- A run keeps up to 4.8 GB of the Netherlands network files in memory when
  there is room. Under the 4 GB limit they do not fit next to the
  allocated memory. The low-memory run still finishes, but it reads the
  files from disk again and again: 255 s in place of 69 s.

### Accessibility and service areas

Zuid-Holland, limit 12 GB, results as `.json`. The accessibility run has
2000 origins, 5000 destinations and a longest travel time of 900 s. The
service-area runs have 500 origins, thresholds of 600 s and 900 s and
polygon output.

| Analysis | Mode | Time | Peak memory | Allocated |
| --- | --- | --- | --- | --- |
| Accessibility | default | 8.8 s | 6,089 MB | 5,804 MB |
| Accessibility | `1GB` | 11.1 s | 751 MB | 454 MB |
| Accessibility | `256MB` | 49.0 s | 402 MB | 117 MB |
| Service areas, `overlap` | default | 28.3 s | 6,573 MB | 6,284 MB |
| Service areas, `overlap` | `256MB` | 33.6 s | 1,351 MB | 1,075 MB |
| Service areas, `merge` | default | 20.0 s | 8,272 MB | 7,580 MB |
| Service areas, `merge` | `256MB` | 34.7 s | 2,833 MB | 2,562 MB |

Each low-memory result file is the same as the default one byte for byte.
The `overlap` result is an 844 MB file that is built in one piece. The
`merge` run holds the union of all areas, which covers most of the
province here.

## Choose a budget

Start with a quarter of the RAM of the machine. The process also needs
memory for what the budget does not count, and the operating system needs
the rest for the network files. If the run is slow and the disk is busy,
the network files do not fit in what is left: lower the budget. If the
process is stopped for lack of memory, the result does not fit: write a
`.csv` file.

## Related pages

- [Batch analysis](batch-analysis.md) for the commands and their inputs.
- [Continent-scale routing](continent-scale.md) for a data set whose files
  are larger than memory.
- [Service areas](service-areas.md).
- [Progress and cancellation](progress.md).
- [HTTP API reference](../api/reference.md) for the request fields.
