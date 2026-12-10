"""Times the same work three ways and checks that the results agree:

- ``local``: the engine in this process (``netweevil.open``),
- ``arrow``: the Arrow endpoints of a server (``netweevil.connect``),
- ``json``: the JSON endpoints of the same server, decoded with ``json``.

Every time includes turning the answer into NumPy arrays.

    uv run --no-project python benchmarks/compare.py \
        --root ../.. --url http://127.0.0.1:8080 --matrix 100,1000 --routes 10000

The server must serve the dataset and profile that ``--root`` loads.
"""

from __future__ import annotations

import argparse
import json
import statistics
import time
from typing import Callable

import numpy as np

import netweevil


def sample_points(engine: netweevil.Engine, count: int, seed: int) -> np.ndarray:
    bounds = engine.info()["dataset"]["topology_bounds"]
    rng = np.random.default_rng(seed)
    found: list[np.ndarray] = []
    total = 0
    while total < count:
        lon = bounds["min_lon"] + (0.2 + 0.6 * rng.random(2 * count)) * (bounds["max_lon"] - bounds["min_lon"])
        lat = bounds["min_lat"] + (0.2 + 0.6 * rng.random(2 * count)) * (bounds["max_lat"] - bounds["min_lat"])
        candidates = np.column_stack([lon, lat])
        usable = candidates[engine.snap(candidates).column("snapped")]
        found.append(usable)
        total += len(usable)
    return np.ascontiguousarray(np.vstack(found)[:count])


def timed(work: Callable[[], object], repeat: int) -> tuple[float, float, float, object]:
    seconds = []
    result = None
    for _ in range(repeat):
        started = time.perf_counter()
        result = work()
        seconds.append(time.perf_counter() - started)
    return statistics.median(seconds), min(seconds), max(seconds), result


def json_matrix(remote: netweevil.Engine, origins: np.ndarray, destinations: np.ndarray) -> np.ndarray:
    """`POST /v1/matrix`, in requests of at most 4,000,000 cells."""
    def point_set(prefix: str, points: np.ndarray, offset: int = 0) -> dict:
        return {
            "points": [
                {"id": f"{prefix}{offset + index}", "lon": lon, "lat": lat}
                for index, (lon, lat) in enumerate(points.tolist())
            ],
            "connectivity": {"disconnected": "ignore_unreachable"},
        }

    times = np.full((len(origins), len(destinations)), np.inf)
    rows = max(1, 4_000_000 // len(destinations))
    columns = point_set("d", destinations)
    for start in range(0, len(origins), rows):
        body = {"request": {
            "origins": point_set("o", origins[start:start + rows], start),
            "destinations": columns,
        }}
        status, _, answer = remote.request(
            "POST", "/v1/matrix", json.dumps(body).encode(), "application/json"
        )
        if status != 200:
            raise RuntimeError(answer[:300].decode(errors="replace"))
        for cell in json.loads(answer)["result"]["cells"]:
            if cell["total_travel_time_s"] is not None:
                times[int(cell["origin_id"][1:]), int(cell["destination_id"][1:])] = cell["total_travel_time_s"]
    return times


def json_routes(remote: netweevil.Engine, pairs: np.ndarray) -> np.ndarray:
    """`POST /v1/route/barebones/batch`, in requests of 20,000 pairs (the
    default body limit of the server is 2 MB)."""
    parts = []
    for start in range(0, len(pairs), 20_000):
        answer = remote.call(
            "/v1/route/barebones/batch", {"request": {"pairs": pairs[start:start + 20_000].tolist()}}
        )
        parts.append(np.array(
            [np.nan if value is None else value for value in answer["travel_time_s"]], dtype=float
        ))
    return np.concatenate(parts)


def report(name: str, rows: list[tuple[str, tuple[float, float, float, object]]]) -> None:
    baseline = next((timing[0] for label, timing in rows if label == "json"), None)
    print(f"\n{name}")
    print(f"  {'backend':<8}{'median s':>10}{'min s':>10}{'max s':>10}{'vs json':>10}")
    for label, (median, low, high, _) in rows:
        ratio = "-" if baseline is None or label == "json" else f"{baseline / median:.1f}x"
        print(f"  {label:<8}{median:>10.3f}{low:>10.3f}{high:>10.3f}{ratio:>10}")


def agreement(reference: np.ndarray, other: np.ndarray) -> str:
    if reference.shape != other.shape:
        return f"shapes differ: {reference.shape} and {other.shape}"
    finite = np.isfinite(reference)
    if not np.array_equal(finite, np.isfinite(other)):
        return "the sets of reachable cells differ"
    if not finite.any():
        return "nothing reachable"
    relative = np.abs(reference[finite] - other[finite]) / np.maximum(np.abs(reference[finite]), 1e-9)
    return f"max relative difference {relative.max():.3e} over {int(finite.sum())} values"


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", default=".", help="directory that holds .netweevil/")
    parser.add_argument("--dataset")
    parser.add_argument("--profile")
    parser.add_argument("--url", help="a server on the same dataset; without it only local runs")
    parser.add_argument("--matrix", default="100,1000", help="matrix sizes n (n x n)")
    parser.add_argument("--routes", default="10000", help="route batch sizes")
    parser.add_argument("--single", type=int, default=2000, help="single routes, one call each")
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--skip-json-above", type=int, default=2000,
                        help="largest matrix size for which the JSON endpoint is timed")
    parser.add_argument("--seed", type=int, default=7)
    args = parser.parse_args()

    local = netweevil.open(args.root, dataset=args.dataset, profile=args.profile)
    remote = netweevil.connect(args.url, timeout_s=3600) if args.url else None
    sizes = [int(size) for size in args.matrix.split(",") if size]
    batches = [int(size) for size in args.routes.split(",") if size]
    points = sample_points(local, max(sizes + [2000]), args.seed)
    rng = np.random.default_rng(args.seed)

    for size in sizes:
        chosen = points[:size]
        rows = [("local", timed(lambda: local.matrix(chosen, metrics=["travel_time_s"]).values("travel_time_s"), args.repeat))]
        if remote is not None:
            rows.append(("arrow", timed(lambda: remote.matrix(chosen, metrics=["travel_time_s"]).values("travel_time_s"), args.repeat)))
            if size <= args.skip_json_above:
                rows.append(("json", timed(lambda: json_matrix(remote, chosen, chosen), args.repeat)))
        report(f"matrix {size} x {size}, travel time", rows)
        for label, timing in rows[1:]:
            print(f"  {label} against local: {agreement(rows[0][1][3], timing[3])}")

    for size in batches:
        pairs = np.ascontiguousarray(np.hstack([
            points[rng.integers(0, len(points), size)], points[rng.integers(0, len(points), size)]
        ]))
        rows = [("local", timed(lambda: np.asarray(local.routes(pairs).column("travel_time_s")), args.repeat))]
        if remote is not None:
            rows.append(("arrow", timed(lambda: np.asarray(remote.routes(pairs).column("travel_time_s")), args.repeat)))
            rows.append(("json", timed(lambda: json_routes(remote, pairs), args.repeat)))
        report(f"route batch, {size} pairs", rows)
        for label, timing in rows[1:]:
            same = np.array_equal(rows[0][1][3], timing[3], equal_nan=True)
            print(f"  {label} against local: {'identical' if same else 'DIFFERENT'}")

    if args.single:
        pairs = np.hstack([
            points[rng.integers(0, len(points), args.single)], points[rng.integers(0, len(points), args.single)]
        ])

        def one_by_one(engine: netweevil.Engine) -> np.ndarray:
            return np.array([
                engine.route_barebones(pair[:2], pair[2:]).travel_time_s or np.nan for pair in pairs
            ])

        rows = [("local", timed(lambda: one_by_one(local), args.repeat))]
        if remote is not None:
            rows.append(("json", timed(lambda: one_by_one(remote), args.repeat)))
        report(f"{args.single} single routes, one call each, one thread", rows)
        for label, (median, _, _, _) in rows:
            print(f"  {label}: {median / args.single * 1e6:.0f} microseconds per route")


if __name__ == "__main__":
    main()
