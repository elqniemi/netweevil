# netweevil (Python)

Python bindings of the NetWeevil routing engine, and a client of its HTTP
API with the same methods.

```python
import netweevil

engine = netweevil.open(".", dataset="groningen", profile="examples/profiles/car_research_v3.yml")
matrix = engine.matrix(points)             # (n, 2) array of [lon, lat]
minutes = matrix.values("travel_time_s") / 60
```

## Compare scenarios

Pass `scenario=` or `plan=` to a JSON analysis such as `engine.route` or
`engine.od`. Either argument accepts a stored ID or an inline document.
To save results for later, run a plan on the local workspace or a connected
server. This example uses the stored plan from the scenario planner guide.

```python
run = engine.run_plan("groningen_works")
run_id = run["run_id"]
summary = engine.plan_run(run_id)
layer = engine.plan_result(run_id, "travel_times", format="geojson")
indicators = engine.plan_result(run_id, "travel_times", format="arrow", table="indicators")
indicators.write("indicators.parquet")
```

With `wait=False`, `run_plan` returns the job and run IDs immediately.
Call `engine.wait_job(job_id)` to check for failure or wait for completion.

## Build and test

```bash
uvx maturin build --release            # wheel in target/wheels/
uv venv && uv pip install target/wheels/netweevil-*.whl pytest pyarrow h5py
uv run --no-project pytest
```

The guide is `docs/guides/python.md` in the repository.
