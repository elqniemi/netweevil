"""Routes for many pairs as a GeoDataFrame, without Python objects per
route: the table goes to pyarrow and GeoPandas through the Arrow PyCapsule
interface. Needs pyarrow and geopandas 1.0 or later.

    python examples/routes_to_geodataframe.py http://127.0.0.1:8080
    python examples/routes_to_geodataframe.py /path/to/workspace
"""

import sys

import geopandas
import numpy as np

import netweevil

target = sys.argv[1] if len(sys.argv) > 1 else "."
engine = netweevil.connect(target) if target.startswith("http") else netweevil.open(target)

bounds = engine.info()["dataset"]["topology_bounds"]
rng = np.random.default_rng(1)
pairs = np.column_stack([
    rng.uniform(bounds["min_lon"], bounds["max_lon"], 1000),
    rng.uniform(bounds["min_lat"], bounds["max_lat"], 1000),
    rng.uniform(bounds["min_lon"], bounds["max_lon"], 1000),
    rng.uniform(bounds["min_lat"], bounds["max_lat"], 1000),
])

table = engine.routes(pairs, geometry="wkb")
frame = geopandas.GeoDataFrame.from_arrow(table)
print(frame[frame.status == "ok"].describe())
