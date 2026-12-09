"""Tests that need no dataset."""

from __future__ import annotations

import threading

import numpy as np
import pytest

import netweevil

TINY = """NAME : tiny-n6-k2
TYPE : CVRP
DIMENSION : 6
EDGE_WEIGHT_TYPE : EUC_2D
CAPACITY : 10
NODE_COORD_SECTION
1 0 0
2 3 4
3 6 8
4 -3 4
5 -6 8
6 0 -5
DEMAND_SECTION
1 0
2 4
3 5
4 4
5 5
6 3
DEPOT_SECTION
1
-1
EOF
"""


def test_vrp_solves_a_parsed_instance() -> None:
    problem = netweevil.vrp_problem(TINY)
    solution = netweevil.vrp_solve(problem, {"seed": 1, "max_iterations": 2000, "threads": 1})
    assert solution["feasible"]
    assert solution["unassigned"] == []
    assert len(solution["routes"]) >= 3  # 21 units of demand, capacity 10
    assert solution["cost"] > 0


def test_vrp_rejects_a_document_that_is_not_a_problem() -> None:
    with pytest.raises(ValueError):
        netweevil.vrp_solve({"nonsense": True})


def test_setup_mode_answers_not_ready(tmp_path) -> None:
    engine = netweevil.open(tmp_path)
    assert engine.is_local
    assert not engine.is_ready
    with pytest.raises(netweevil.NotReadyError) as raised:
        engine.matrix([[6.5, 53.2]])
    assert raised.value.status == 503
    with pytest.raises(netweevil.NotReadyError):
        engine.route_barebones([6.5, 53.2], [6.6, 53.2])
    # The workspace endpoints work without a dataset.
    assert engine.workspace()["datasets"] == []


def test_remote_without_a_server_raises_a_transport_error() -> None:
    engine = netweevil.connect("http://127.0.0.1:9", timeout_s=2)
    assert not engine.is_local
    with pytest.raises(netweevil.TransportError) as raised:
        engine.info()
    assert raised.value.status is None


def test_arguments_are_checked(tmp_path) -> None:
    engine = netweevil.open(tmp_path)
    with pytest.raises(ValueError):
        engine.routes(np.zeros((3, 3)))
    with pytest.raises(ValueError):
        engine.matrix(np.zeros((3, 2)), metrics=["speed"])
    with pytest.raises(ValueError):
        engine.routes(np.zeros((1, 4)), geometry="svg")
    with pytest.raises(ValueError):
        netweevil.open(tmp_path, dataset="x")


def test_a_session_is_shared_between_threads(tmp_path) -> None:
    engine = netweevil.open(tmp_path)
    seen: list[int] = []

    def work() -> None:
        for _ in range(20):
            seen.append(engine.request("GET", "/v1/workspace")[0])

    threads = [threading.Thread(target=work) for _ in range(4)]
    for thread in threads:
        thread.start()
    for thread in threads:
        thread.join()
    assert seen == [200] * 80


def test_omx_round_trip(tmp_path) -> None:
    pytest.importorskip("h5py")
    values = np.arange(6, dtype=np.float64).reshape(2, 3)
    path = tmp_path / "skim.omx"
    netweevil.omx.write(
        path, {"travel_time_s": values}, origin_ids=["a", "b"], destination_ids=[1, 2, 3]
    )
    matrices, lookups = netweevil.omx.read(path)
    assert np.array_equal(matrices["travel_time_s"], values)
    assert [value.decode() for value in lookups["origin"]] == ["a", "b"]
    assert lookups["destination"].tolist() == [1, 2, 3]
