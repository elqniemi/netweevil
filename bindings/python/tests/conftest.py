"""Fixtures of the binding tests.

Tests that need a road network use a workspace with an imported dataset:

- ``NETWEEVIL_TEST_ROOT``: directory that holds ``.netweevil/`` (default:
  the repository root),
- ``NETWEEVIL_TEST_DATASET`` and ``NETWEEVIL_TEST_PROFILE``: the dataset id
  and the profile file to load (default: the saved selection),
- ``NETWEEVIL_TEST_URL``: a running ``netweevil api serve`` on the same
  workspace, for the tests that compare the remote client with the
  in-process engine.

They are skipped when the workspace is missing.
"""

from __future__ import annotations

import os
from pathlib import Path

import numpy as np
import pytest

import netweevil

REPOSITORY = Path(__file__).resolve().parents[3]


@pytest.fixture(scope="session")
def engine() -> netweevil.Engine:
    root = Path(os.environ.get("NETWEEVIL_TEST_ROOT", REPOSITORY))
    dataset = os.environ.get("NETWEEVIL_TEST_DATASET")
    profile = os.environ.get("NETWEEVIL_TEST_PROFILE")
    if not (root / ".netweevil").is_dir():
        pytest.skip(f"no workspace under {root}")
    opened = netweevil.open(root, dataset=dataset, profile=profile)
    if not opened.is_ready:
        pytest.skip(f"the workspace under {root} has no dataset selected")
    return opened


@pytest.fixture(scope="session")
def remote() -> netweevil.Engine:
    url = os.environ.get("NETWEEVIL_TEST_URL")
    if not url:
        pytest.skip("NETWEEVIL_TEST_URL is not set")
    return netweevil.connect(url, timeout_s=600)


@pytest.fixture(scope="session")
def points(engine: netweevil.Engine) -> np.ndarray:
    """200 points inside the middle of the dataset, snapped to the network
    so every one of them is usable."""
    bounds = engine.info()["dataset"]["topology_bounds"]
    rng = np.random.default_rng(7)
    lon = bounds["min_lon"] + (0.35 + 0.3 * rng.random(600)) * (bounds["max_lon"] - bounds["min_lon"])
    lat = bounds["min_lat"] + (0.35 + 0.3 * rng.random(600)) * (bounds["max_lat"] - bounds["min_lat"])
    candidates = np.column_stack([lon, lat])
    snapped = engine.snap(candidates)
    usable = snapped.column("snapped")
    assert usable.sum() >= 200, "too few points snap; choose another dataset"
    return np.ascontiguousarray(candidates[usable][:200])
