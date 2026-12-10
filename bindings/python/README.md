# netweevil (Python)

Python bindings of the NetWeevil routing engine, and a client of its HTTP
API with the same methods.

```python
import netweevil

engine = netweevil.open(".", dataset="groningen", profile="examples/profiles/car_research_v3.yml")
matrix = engine.matrix(points)             # (n, 2) array of [lon, lat]
minutes = matrix.values("travel_time_s") / 60
```

Build and test from this directory:

```bash
uvx maturin build --release            # wheel in target/wheels/
uv venv && uv pip install target/wheels/netweevil-*.whl pytest pyarrow h5py
uv run --no-project pytest
```

The guide is `docs/guides/python.md` in the repository.
