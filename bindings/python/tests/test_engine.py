"""The in-process engine against the JSON API of the same engine, and the
remote client against the in-process engine."""

from __future__ import annotations

import threading
import time

import numpy as np
import pytest

import netweevil

STATUS = ["ok", "no_route", "no_snap"]


def pairs_of(points: np.ndarray, count: int) -> np.ndarray:
    rng = np.random.default_rng(11)
    origins = points[rng.integers(0, len(points), count)]
    destinations = points[rng.integers(0, len(points), count)]
    return np.ascontiguousarray(np.hstack([origins, destinations]))


def point_set(prefix: str, points: np.ndarray) -> dict:
    return {
        "points": [
            {"id": f"{prefix}{index}", "lon": lon, "lat": lat}
            for index, (lon, lat) in enumerate(points.tolist())
        ],
        "connectivity": {"disconnected": "ignore_unreachable"},
    }


def od_request(points: np.ndarray, count: int) -> dict:
    return {
        "pairs": [
            {
                "pair_id": f"p{index}",
                "origin": {"id": f"o{index}", "lon": pair[0], "lat": pair[1]},
                "destination": {"id": f"d{index}", "lon": pair[2], "lat": pair[3]},
            }
            for index, pair in enumerate(pairs_of(points, count).tolist())
        ]
    }


def test_service_properties(engine: netweevil.Engine) -> None:
    assert engine.is_ready
    assert engine.dataset_id
    assert engine.default_profile_id in engine.profile_ids


def test_inline_plan_matches_stored_comparison(engine, points) -> None:
    plan = {"id": "test_times", "scenarios": [{"id": "unchanged"}]}
    request = od_request(points, 3)
    direct = engine.od(request, plan=plan)
    run = engine.run_plan(plan, analysis="od", request={"request": request}, timeout_s=30)
    run_id = run["run_id"]
    analysis_id = engine.plan_run(run_id)["analyses"][0]["id"]
    result = engine.plan_result(run_id, analysis_id)
    assert result["indicators"] == direct["indicators"]
    assert result["scenarios"][0]["difference"]["unchanged"] == 3
    table = engine.plan_result(run_id, analysis_id, format="arrow", table="indicators")
    assert isinstance(table, netweevil.Table)
    assert "scenario" in table.column_names
    layer = engine.plan_result(run_id, analysis_id, format="geojson")
    assert layer["type"] == "FeatureCollection"


def test_route_barebones_matches_the_json_endpoint(engine, points) -> None:
    origin, destination = points[0], points[1]
    route = engine.route_barebones(origin, destination, geometry="polyline6")
    document = engine.call(
        "/v1/route/barebones",
        {
            "request": {
                "origin": origin.tolist(),
                "destination": destination.tolist(),
                "geometry": "polyline6",
            }
        },
    )
    assert route.status == document["status"] == "ok"
    assert route.travel_time_s == document["travel_time_s"]
    assert route.distance_m == document["distance_m"]
    assert route.generalized_cost == document["generalized_cost"]
    assert route.geometry == document["geometry"]


def test_routes_table_matches_the_json_batch(engine, points) -> None:
    pairs = pairs_of(points, 300)
    pairs[7] = [0.0, 0.0, pairs[7][2], pairs[7][3]]  # an origin far from any road
    table = engine.routes(pairs, block_size=64)
    document = engine.call("/v1/route/barebones/batch", {"request": {"pairs": pairs.tolist()}})
    assert table.num_rows == len(table) == len(pairs)
    assert table.column_names == ["status", "travel_time_s", "distance_m", "generalized_cost"]
    assert table.labels("status") == STATUS
    status = [STATUS[code] for code in table.column("status")]
    assert status == document["status"]
    assert status[7] == "no_snap"
    ok = np.array(status) == "ok"
    for name in ("travel_time_s", "distance_m", "generalized_cost"):
        expected = np.array(
            [np.nan if value is None else value for value in document[name]], dtype=float
        )
        actual = np.asarray(table.column(name), dtype=float)
        assert np.array_equal(actual[ok], expected[ok]), name
        assert np.isnan(actual[~ok]).all(), name


def test_route_geometries(engine, points) -> None:
    pairs = pairs_of(points, 20)
    polylines = engine.routes(pairs, geometry="polyline5").column("geometry")
    wkb = engine.routes(pairs, geometry="wkb").column("geometry")
    assert len(polylines) == len(wkb) == 20
    assert sum(line is not None for line in polylines) >= 15
    for line, blob in zip(polylines, wkb):
        assert (line is None) == (blob is None)  # no route, or a route of one point
        if line is not None:
            assert isinstance(line, str) and isinstance(blob, bytes)
            assert blob[:5] == b"\x01\x02\x00\x00\x00"  # little-endian LineString


def test_matrix_matches_the_json_matrix(engine, points) -> None:
    origins, destinations = points[:12], points[20:35]
    matrix = engine.matrix(origins, destinations)
    assert matrix.shape == (12, 15)
    assert matrix.metrics == ["travel_time_s", "distance_m", "generalized_cost"]
    document = engine.call(
        "/v1/matrix",
        {
            "request": {
                "origins": point_set("o", origins),
                "destinations": point_set("d", destinations),
            }
        },
    )
    cells = document["result"]["cells"]
    assert len(cells) == 12 * 15
    for cell in cells:
        row, column = int(cell["origin_id"][1:]), int(cell["destination_id"][1:])
        if cell["status"] != "succeeded":
            assert np.isinf(matrix.values("travel_time_s")[row, column])
            continue
        for metric, key in (
            ("travel_time_s", "total_travel_time_s"),
            ("distance_m", "total_distance_m"),
            ("generalized_cost", "total_generalized_cost"),
        ):
            assert matrix.values(metric)[row, column] == pytest.approx(cell[key], rel=1e-12)


def test_matrix_values_are_a_read_only_view(engine, points) -> None:
    matrix = engine.matrix(points[:8])
    values = matrix.values("travel_time_s")
    assert values.shape == (8, 8) and values.dtype == np.float64
    assert not values.flags.writeable and not values.flags.owndata
    assert np.shares_memory(values, matrix.values("travel_time_s"))
    assert (np.diag(values) == 0).all()
    with pytest.raises(ValueError):
        values[0, 0] = 1.0
    with pytest.raises(KeyError):
        matrix.values("money")
    del matrix  # the view keeps the matrix alive
    assert np.isfinite(values).any()


def test_matrix_blocks_give_the_same_values(engine, points) -> None:
    whole = engine.matrix(points[:40], points[40:90], metrics=["travel_time_s"])
    blocked = engine.matrix(points[:40], points[40:90], metrics=["travel_time_s"], block_size=500)
    np.testing.assert_allclose(
        blocked.values("travel_time_s"), whole.values("travel_time_s"), rtol=1e-12
    )


def test_matrix_exports(engine, points, tmp_path) -> None:
    pyarrow = pytest.importorskip("pyarrow")
    import pyarrow.parquet

    matrix = engine.matrix(points[:6], points[6:10])
    dense = pyarrow.table(matrix.to_table())
    assert dense.num_rows == 6
    column = dense.column("travel_time_s").combine_chunks()
    assert np.array_equal(column.values.to_numpy().reshape(6, 4), matrix.values("travel_time_s"))
    assert pyarrow.table(matrix.to_table("long")).num_rows == 24
    matrix.write(tmp_path / "m.parquet", layout="long")
    assert pyarrow.parquet.read_table(tmp_path / "m.parquet").num_rows == 24
    matrix.write(tmp_path / "m.csv")
    assert len((tmp_path / "m.csv").read_text().splitlines()) == 25
    matrix.write(tmp_path / "m.arrow")
    restored = netweevil.Table.from_ipc((tmp_path / "m.arrow").read_bytes())
    assert restored.num_rows == 6
    assert np.array_equal(restored.column("distance_m"), matrix.values("distance_m"))
    h5py = pytest.importorskip("h5py")
    netweevil.omx.write(tmp_path / "m.omx", matrix, origin_ids=list(range(6)))
    with h5py.File(tmp_path / "m.omx") as file:
        assert file.attrs["SHAPE"].tolist() == [6, 4]
        assert np.array_equal(file["data/distance_m"][...], matrix.values("distance_m"))


def test_tables_export_the_arrow_capsules(engine, points) -> None:
    pyarrow = pytest.importorskip("pyarrow")
    table = engine.routes(pairs_of(points, 50), geometry="wkb", block_size=16)
    arrow = pyarrow.table(table)
    assert arrow.num_rows == 50 and len(arrow.column("status").chunks) == 4
    assert arrow.schema.field("geometry").metadata[b"ARROW:extension:name"] == b"geoarrow.wkb"
    assert pyarrow.schema(table).names == table.column_names
    restored = netweevil.Table.from_ipc(table.to_ipc())
    assert pyarrow.table(restored).equals(arrow)


def test_od_table_matches_the_json_result(engine, points) -> None:
    request = od_request(points, 40)
    table = engine.od_table(request)
    rows = engine.od(request)["result"]["pairs"]
    assert table.num_rows == 40
    assert table.column("pair_id") == [row["pair_id"] for row in rows]
    assert [table.labels("status")[code] for code in table.column("status")] == [
        row["status"] for row in rows
    ]
    for name in ("total_travel_time_s", "total_distance_m", "total_generalized_cost"):
        expected = np.array(
            [np.nan if row[name] is None else row[name] for row in rows], dtype=float
        )
        np.testing.assert_array_equal(np.asarray(table.column(name), dtype=float), expected)


def test_snap_table(engine, points) -> None:
    table = engine.snap(np.vstack([points[:5], [[0.0, 0.0]]]))
    assert table.column("snapped").tolist() == [True] * 5 + [False]
    assert np.isnan(table.column("snapped_lon")[5])
    assert (table.column("snap_distance_m")[:5] <= 500).all()


def test_errors_carry_the_status(engine, points) -> None:
    with pytest.raises(netweevil.RequestError) as raised:
        engine.matrix(points[:2], profile_id="no_such_profile")
    assert raised.value.status in (400, 404)
    with pytest.raises(netweevil.RequestError):
        engine.matrix(np.array([[400.0, 95.0]]))
    with pytest.raises(netweevil.RequestError):
        engine.call("/v1/route", {"request": {}})


def test_the_gil_is_released_while_the_engine_works(engine, points) -> None:
    ticks = 0
    done = threading.Event()

    def count() -> None:
        nonlocal ticks
        while not done.is_set():
            ticks += 1
            time.sleep(0.001)

    thread = threading.Thread(target=count)
    thread.start()
    started = time.perf_counter()
    engine.matrix(points, points)
    elapsed = time.perf_counter() - started
    done.set()
    thread.join()
    # A held GIL would let the counter run only before and after the call.
    assert ticks >= min(20, elapsed * 100)


def test_ctrl_c_stops_a_matrix_between_blocks(engine, points) -> None:
    import signal

    if not hasattr(signal, "setitimer"):
        pytest.skip("no interval timer on this platform")

    def interrupt(*_: object) -> None:
        raise KeyboardInterrupt

    previous = signal.signal(signal.SIGALRM, interrupt)
    signal.setitimer(signal.ITIMER_REAL, 0.05)
    started = time.perf_counter()
    try:
        with pytest.raises(KeyboardInterrupt):
            # 200 x 200 cells in blocks of one row: 200 blocks.
            engine.matrix(points, points, block_size=200)
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)
    whole = time.perf_counter() - started
    started = time.perf_counter()
    engine.matrix(points[:1], points, block_size=200)
    one_block = time.perf_counter() - started
    assert whole < 0.05 + 20 * one_block + 2.0


def test_threads_share_one_engine(engine, points) -> None:
    pairs = pairs_of(points, 400)
    expected = np.asarray(engine.routes(pairs).column("travel_time_s"))
    results: list[np.ndarray] = []

    def work() -> None:
        results.append(np.asarray(engine.routes(pairs).column("travel_time_s")))

    threads = [threading.Thread(target=work) for _ in range(4)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    assert len(results) == 4
    for result in results:
        np.testing.assert_array_equal(result, expected)


# ---- the remote client against the in-process engine ----------------------


def test_remote_matrix_equals_local(engine, remote, points) -> None:
    local = engine.matrix(points[:30], points[30:70])
    over_http = remote.matrix(points[:30], points[30:70])
    assert over_http.shape == local.shape and over_http.metrics == local.metrics
    for metric in local.metrics:
        np.testing.assert_array_equal(over_http.values(metric), local.values(metric))


def test_remote_routes_equal_local(engine, remote, points) -> None:
    pyarrow = pytest.importorskip("pyarrow")
    pairs = pairs_of(points, 500)
    local = pyarrow.table(engine.routes(pairs, geometry="polyline6")).combine_chunks()
    over_http = pyarrow.table(remote.routes(pairs, geometry="polyline6")).combine_chunks()
    assert over_http.equals(local)
    single = remote.route_barebones(pairs[0][:2], pairs[0][2:])
    assert single == engine.route_barebones(pairs[0][:2], pairs[0][2:])


def test_remote_tables_equal_local(engine, remote, points) -> None:
    pyarrow = pytest.importorskip("pyarrow")
    request = od_request(points, 25)
    assert pyarrow.table(remote.od_table(request)).equals(pyarrow.table(engine.od_table(request)))
    assert pyarrow.table(remote.snap(points[:10])).equals(pyarrow.table(engine.snap(points[:10])))


def test_remote_json_equals_local(engine, remote, points) -> None:
    request = od_request(points, 5)
    assert remote.od(request)["result"] == engine.od(request)["result"]
    assert remote.dataset_id == engine.dataset_id
