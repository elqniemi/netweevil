"""A travel-time matrix between random points of the loaded dataset, as a
NumPy array and as Parquet, CSV and OMX files.

    python examples/matrix_to_files.py /path/to/workspace
"""

import sys

import numpy as np

import netweevil

engine = netweevil.open(sys.argv[1] if len(sys.argv) > 1 else ".")
bounds = engine.info()["dataset"]["topology_bounds"]
rng = np.random.default_rng(1)
points = np.column_stack([
    rng.uniform(bounds["min_lon"], bounds["max_lon"], 400),
    rng.uniform(bounds["min_lat"], bounds["max_lat"], 400),
])
points = points[engine.snap(points).column("snapped")][:200]

matrix = engine.matrix(points, metrics=["travel_time_s", "distance_m"])
minutes = matrix.values("travel_time_s") / 60
print(matrix, "median", round(float(np.median(minutes[np.isfinite(minutes)])), 1), "minutes")

matrix.write("matrix.parquet")           # one row per origin, list columns
matrix.write("matrix_long.parquet", layout="long")
matrix.write("matrix.csv")               # one row per pair
try:
    netweevil.omx.write("matrix.omx", matrix, origin_ids=range(len(points)))
except ImportError as error:
    print(error)
