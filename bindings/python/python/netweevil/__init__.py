"""NetWeevil in Python.

``open`` loads a workspace into this process; ``connect`` talks to a running
``netweevil api serve``. Both return an :class:`Engine` with the same
methods and the same results.

Bulk methods take NumPy arrays and return a :class:`Table` (Arrow record
batches) or a :class:`Matrix` (dense float64 arrays). Other methods take and
return the JSON documents of the HTTP API as Python objects. Every call
releases the GIL while the engine works, so one ``Engine`` can be shared by
several threads.
"""

from __future__ import annotations

import json
import time
from os import PathLike, fspath
from typing import Any, Mapping, NamedTuple, Optional, Sequence, Union
from urllib.parse import quote, urlencode

import numpy as np
import numpy.typing as npt

from ._netweevil import (
    Matrix,
    NetweevilError,
    NotReadyError,
    RequestError,
    Session,
    Table,
    TransportError,
    __version__,
)
from ._netweevil import vrp_parse_instance as _vrp_parse_instance
from ._netweevil import vrp_solve as _vrp_solve
from . import omx

__all__ = [
    "Engine",
    "Matrix",
    "NetweevilError",
    "NotReadyError",
    "RequestError",
    "Route",
    "Table",
    "TransportError",
    "connect",
    "omx",
    "open",
    "vrp_problem",
    "vrp_solve",
    "__version__",
]

Json = Any
PlannerDocument = Union[str, Mapping[str, Json]]
Points = Union[npt.ArrayLike, Sequence[Sequence[float]]]
Path = Union[str, "PathLike[str]"]


class Route(NamedTuple):
    """One route without its report. The numbers are None unless ``status``
    is ``"ok"``; ``geometry`` is an encoded polyline when one was asked for."""

    status: str
    travel_time_s: Optional[float]
    distance_m: Optional[int]
    generalized_cost: Optional[float]
    geometry: Optional[str]


def _points(values: Points, width: int, name: str) -> npt.NDArray[np.float64]:
    array = np.ascontiguousarray(values, dtype=np.float64)
    if array.ndim == 1 and array.size == width:
        array = array.reshape(1, width)
    if array.ndim != 2 or array.shape[1] != width:
        raise ValueError(f"{name} must have shape (n, {width}), not {array.shape}")
    return array


def _body(value: Json) -> bytes:
    return json.dumps(value, separators=(",", ":")).encode()


class Engine:
    """A loaded workspace (``open``) or a server (``connect``)."""

    def __init__(self, session: Session) -> None:
        self._session = session

    def __repr__(self) -> str:
        return f"<netweevil.Engine {'local' if self.is_local else 'remote'}>"

    # ---- generic access -------------------------------------------------

    @property
    def is_local(self) -> bool:
        """Whether the engine runs in this process."""
        return self._session.is_local

    def request(
        self,
        method: str,
        path: str,
        body: Optional[bytes] = None,
        content_type: Optional[str] = None,
    ) -> tuple[int, Optional[str], bytes]:
        """One API request: ``(status, content_type, body)``. No status
        raises. ``path`` is the path and query, such as ``/v1/service``."""
        return self._session.request(method, path, body, content_type)

    def call(self, path: str, body: Json = None, method: Optional[str] = None) -> Json:
        """One JSON API request and its decoded answer. Sends ``POST`` when
        there is a body and ``GET`` otherwise. A status outside 2xx raises
        :class:`NetweevilError`."""
        if method is None:
            method = "GET" if body is None else "POST"
        answer = self._session.call(method, path, None if body is None else _body(body))
        return json.loads(answer) if answer else None

    def _analysis(
        self,
        path: str,
        request: Mapping[str, Json],
        profile_id: Optional[str],
        engine_mode: Optional[str] = None,
        *,
        scenario: Optional[PlannerDocument] = None,
        plan: Optional[PlannerDocument] = None,
        plan_options: Optional[Mapping[str, Json]] = None,
    ) -> Json:
        body = _envelope(request, profile_id, engine_mode)
        if scenario is not None:
            body["scenario"] = scenario
        if plan is not None:
            body["plan"] = plan
        if plan_options is not None:
            body["plan_options"] = plan_options
        return self.call(path, body)

    # ---- service --------------------------------------------------------

    def info(self) -> Json:
        """``GET /v1/service``: the dataset, the profiles and what the
        service can do."""
        return self.call("/v1/service")

    @property
    def is_ready(self) -> bool:
        """Whether a dataset is loaded."""
        status, _, _ = self.request("GET", "/v1/service")
        return status == 200

    @property
    def dataset_id(self) -> str:
        return str(self.info()["dataset"]["dataset_id"])

    @property
    def default_profile_id(self) -> str:
        return str(self.info()["default_profile_id"])

    @property
    def profile_ids(self) -> list[str]:
        return [str(profile["profile_id"]) for profile in self.info()["loaded_profiles"]]

    # ---- workspace ------------------------------------------------------

    def workspace(self) -> Json:
        """``GET /v1/workspace``: datasets, profiles and feeds on disk."""
        return self.call("/v1/workspace")

    def wait_job(self, job_id: str, timeout_s: Optional[float] = None, poll_s: float = 0.2) -> Json:
        """Waits for a workspace job and returns its record. A failed or
        cancelled job raises :class:`NetweevilError`."""
        deadline = None if timeout_s is None else time.monotonic() + timeout_s
        while True:
            job = self.call(f"/v1/workspace/jobs/{quote(job_id, safe='')}")
            if job["state"] == "done":
                return job
            if job["state"] in ("failed", "cancelled"):
                error = NetweevilError(job.get("error") or f"job {job_id} {job['state']}")
                error.status = None
                error.diagnostics = job
                raise error
            if deadline is not None and time.monotonic() > deadline:
                raise TimeoutError(f"job {job_id} is still running: {job.get('message', '')}")
            time.sleep(poll_s)

    def _job(self, path: str, body: Json, wait: bool, timeout_s: Optional[float]) -> Json:
        started = self.call(path, body)
        return self.wait_job(started["job_id"], timeout_s) if wait else started

    def import_dataset(
        self,
        sources: Union[Path, Sequence[Path]],
        name: str,
        *,
        wait: bool = True,
        timeout_s: Optional[float] = None,
        **options: Json,
    ) -> Json:
        """Imports an OSM PBF (or other supported source) as dataset
        ``name``. ``options`` are the other fields of
        ``POST /v1/workspace/datasets/import``. For a remote engine the
        paths are paths on the server."""
        if isinstance(sources, (str, PathLike)):
            sources = [sources]
        body = {"sources": [fspath(source) for source in sources], "name": name, **options}
        return self._job("/v1/workspace/datasets/import", body, wait, timeout_s)

    def import_transit(
        self,
        source: Path,
        name: str,
        service_start: str,
        *,
        wait: bool = True,
        timeout_s: Optional[float] = None,
        **options: Json,
    ) -> Json:
        """Imports a GTFS feed as transit feed ``name``."""
        body = {"source": fspath(source), "name": name, "service_start": service_start, **options}
        return self._job("/v1/workspace/transit/import", body, wait, timeout_s)

    def activate(
        self,
        dataset_id: str,
        default_profile: Path,
        *,
        profiles: Sequence[Path] = (),
        transit_feeds: Sequence[str] = (),
        traffic: Optional[str] = None,
        wait: bool = True,
        timeout_s: Optional[float] = None,
    ) -> Json:
        """Loads a dataset with its profiles, compiling the profiles that
        were not compiled for it yet, and saves the selection as the default
        of the workspace."""
        body = {
            "dataset_id": dataset_id,
            "default_profile": fspath(default_profile),
            "profiles": [fspath(profile) for profile in profiles],
            "transit_feeds": list(transit_feeds),
            "traffic": traffic,
        }
        return self._job("/v1/workspace/activate", body, wait, timeout_s)

    # ---- scenario planner -----------------------------------------------

    def run_plan(
        self,
        plan: PlannerDocument,
        *,
        analysis: Optional[str] = None,
        request: Optional[Mapping[str, Json]] = None,
        plan_options: Optional[Mapping[str, Json]] = None,
        wait: bool = True,
        timeout_s: Optional[float] = None,
    ) -> Json:
        """Run a stored plan ID or inline plan. To override its analyses,
        pass an endpoint name and its complete request body together.
        Returns the run summary, or job and run IDs with ``wait=False``."""
        if (analysis is None) != (request is None):
            raise ValueError("supply analysis and request together")
        body: dict[str, Json] = {"plan": plan}
        if analysis is not None:
            body.update(analysis=analysis, request=request)
        if plan_options is not None:
            body["plan_options"] = plan_options
        job = self._job("/v1/plans/run", body, wait, timeout_s)
        return job["result"] if wait else job

    def plan_run(self, run_id: str) -> Json:
        """List completed analyses and simulations, including during a run."""
        return self.call(f"/v1/plans/runs/{quote(run_id, safe='')}")

    def plan_result(
        self,
        run_id: str,
        analysis_id: str,
        *,
        format: str = "json",
        table: Optional[str] = None,
    ) -> Json:
        """Read an analysis as JSON, GeoJSON, or an Arrow ``Table``.
        Use ``table="indicators"`` for the indicator table instead of the
        default differences. For an Arrow analysis use ``format="arrow"``
        without a table name. Other exports (CSV, HTML, Parquet, GeoPackage)
        return bytes."""
        path = f"/v1/plans/runs/{quote(run_id, safe='')}/{quote(analysis_id, safe='')}"
        format = format.lower()
        query = {"format": format}
        if table is not None:
            query["table"] = table
        data = self._session.call("GET", f"{path}?{urlencode(query)}")
        if format in ("arrow", "arrows"):
            return Table.from_ipc(data)
        if format in ("json", "geojson"):
            return json.loads(data)
        return data

    # ---- single routes --------------------------------------------------

    def route_barebones(
        self,
        origin: Sequence[float],
        destination: Sequence[float],
        *,
        profile_id: Optional[str] = None,
        engine_mode: str = "auto",
        snap_max_distance_m: float = 500.0,
        geometry: str = "none",
    ) -> Route:
        """The fastest single route: time, distance and cost between two
        ``[lon, lat]`` points, with a polyline when ``geometry`` is
        ``polyline5`` or ``polyline6``."""
        return Route(*self._session.route_barebones(
            (float(origin[0]), float(origin[1])),
            (float(destination[0]), float(destination[1])),
            profile_id,
            engine_mode,
            snap_max_distance_m,
            geometry,
        ))

    def route(
        self,
        request: Mapping[str, Json],
        *,
        profile_id: Optional[str] = None,
        engine_mode: Optional[str] = None,
        format: Optional[str] = None,
        scenario: Optional[PlannerDocument] = None,
        plan: Optional[PlannerDocument] = None,
        plan_options: Optional[Mapping[str, Json]] = None,
    ) -> Json:
        """``POST /v1/route``: one route with its report."""
        path = "/v1/route" if format is None else f"/v1/route?{urlencode({'format': format})}"
        return self._analysis(
            path, request, profile_id, engine_mode,
            scenario=scenario, plan=plan, plan_options=plan_options,
        )

    def directions(
        self,
        request: Mapping[str, Json],
        *,
        profile_id: Optional[str] = None,
        engine_mode: Optional[str] = None,
        scenario: Optional[PlannerDocument] = None,
        plan: Optional[PlannerDocument] = None,
        plan_options: Optional[Mapping[str, Json]] = None,
    ) -> Json:
        """``POST /v1/directions``: a route with turn-by-turn steps."""
        return self._analysis(
            "/v1/directions", request, profile_id, engine_mode,
            scenario=scenario, plan=plan, plan_options=plan_options,
        )

    def trip(
        self,
        request: Mapping[str, Json],
        *,
        profile_id: Optional[str] = None,
        engine_mode: Optional[str] = None,
        scenario: Optional[PlannerDocument] = None,
        plan: Optional[PlannerDocument] = None,
        plan_options: Optional[Mapping[str, Json]] = None,
    ) -> Json:
        """``POST /v1/trip``: the order of stops with the least cost."""
        return self._analysis(
            "/v1/trip", request, profile_id, engine_mode,
            scenario=scenario, plan=plan, plan_options=plan_options,
        )

    def transit_route(self, request: Mapping[str, Json], **fields: Json) -> Json:
        """``POST /v1/transit-route``. ``fields`` are the other fields of
        the envelope, such as ``feed_id`` and ``profile_id``."""
        return self.call("/v1/transit-route", {**fields, "request": dict(request)})

    def transit_service_area(self, request: Mapping[str, Json], **fields: Json) -> Json:
        """``POST /v1/transit-service-area``."""
        return self.call("/v1/transit-service-area", {**fields, "request": dict(request)})

    # ---- bulk: arrays in, tables out ------------------------------------

    def routes(
        self,
        pairs: Points,
        *,
        profile_id: Optional[str] = None,
        engine_mode: str = "auto",
        snap_max_distance_m: float = 500.0,
        geometry: str = "none",
        block_size: Optional[int] = None,
    ) -> Table:
        """Routes for ``(n, 4)`` rows of ``[origin_lon, origin_lat,
        destination_lon, destination_lat]``. The table has one row per pair
        in input order: ``status``, ``travel_time_s``, ``distance_m``,
        ``generalized_cost`` and, unless ``geometry`` is ``none``, a
        ``geometry`` column (``polyline5``, ``polyline6`` or ``wkb``)."""
        return self._session.routes(
            _points(pairs, 4, "pairs"), profile_id, engine_mode, snap_max_distance_m,
            geometry, block_size,
        )

    def matrix(
        self,
        origins: Points,
        destinations: Optional[Points] = None,
        *,
        metrics: Optional[Sequence[str]] = None,
        profile_id: Optional[str] = None,
        snap_max_distance_m: float = 500.0,
        cost_model: Optional[Mapping[str, Json]] = None,
        block_size: Optional[int] = None,
    ) -> Matrix:
        """The many-to-many matrix between ``(n, 2)`` arrays of
        ``[lon, lat]`` points; ``destinations`` defaults to ``origins``.
        ``metrics`` are ``travel_time_s``, ``distance_m``,
        ``generalized_cost`` (these three by default) and ``money``.
        ``block_size`` is the number of cells computed between two checks
        for Ctrl-C."""
        origin_points = _points(origins, 2, "origins")
        destination_points = (
            origin_points if destinations is None else _points(destinations, 2, "destinations")
        )
        return self._session.matrix(
            origin_points,
            destination_points,
            None if metrics is None else list(metrics),
            profile_id,
            snap_max_distance_m,
            None if cost_model is None else json.dumps(cost_model),
            block_size,
        )

    def od_table(self, request: Mapping[str, Json], *, profile_id: Optional[str] = None,
                 engine_mode: Optional[str] = None) -> Table:
        """The OD request of ``POST /v1/od`` as a table with one row per
        pair."""
        return self._session.table("od", _body(_envelope(request, profile_id, engine_mode)))

    def service_area_table(self, request: Mapping[str, Json], *,
                           profile_id: Optional[str] = None) -> Table:
        """The request of ``POST /v1/service-area`` as a table with one row
        per feature and the geometry as WKB."""
        return self._session.table("service-area", _body(_envelope(request, profile_id)))

    def accessibility_table(self, request: Mapping[str, Json], *,
                            profile_id: Optional[str] = None,
                            engine_mode: Optional[str] = None) -> Table:
        """The request of ``POST /v1/accessibility`` as a table with one
        row per origin."""
        return self._session.table(
            "accessibility", _body(_envelope(request, profile_id, engine_mode))
        )

    def snap(
        self,
        points: Points,
        *,
        profile_id: Optional[str] = None,
        snap_max_distance_m: float = 500.0,
        direction: str = "origin",
    ) -> Table:
        """Snaps ``(n, 2)`` ``[lon, lat]`` points to the network as a route
        from them (``direction="origin"``) or to them (``"destination"``)
        would. One row per point."""
        request = {
            "points": _points(points, 2, "points").tolist(),
            "snap_max_distance_m": snap_max_distance_m,
            "direction": direction,
        }
        return self._session.table("snap", _body(_envelope(request, profile_id)))

    # ---- analyses as JSON documents -------------------------------------

    def od(
        self,
        request: Mapping[str, Json],
        *,
        profile_id: Optional[str] = None,
        engine_mode: Optional[str] = None,
        scenario: Optional[PlannerDocument] = None,
        plan: Optional[PlannerDocument] = None,
        plan_options: Optional[Mapping[str, Json]] = None,
    ) -> Json:
        """``POST /v1/od``."""
        return self._analysis(
            "/v1/od", request, profile_id, engine_mode,
            scenario=scenario, plan=plan, plan_options=plan_options,
        )

    def service_area(
        self,
        request: Mapping[str, Json],
        *,
        profile_id: Optional[str] = None,
        scenario: Optional[PlannerDocument] = None,
        plan: Optional[PlannerDocument] = None,
        plan_options: Optional[Mapping[str, Json]] = None,
    ) -> Json:
        """``POST /v1/service-area``."""
        return self._analysis(
            "/v1/service-area", request, profile_id,
            scenario=scenario, plan=plan, plan_options=plan_options,
        )

    def accessibility(
        self,
        request: Mapping[str, Json],
        *,
        profile_id: Optional[str] = None,
        engine_mode: Optional[str] = None,
        scenario: Optional[PlannerDocument] = None,
        plan: Optional[PlannerDocument] = None,
        plan_options: Optional[Mapping[str, Json]] = None,
    ) -> Json:
        """``POST /v1/accessibility``."""
        return self._analysis(
            "/v1/accessibility", request, profile_id, engine_mode,
            scenario=scenario, plan=plan, plan_options=plan_options,
        )

    def location_allocation(
        self,
        request: Mapping[str, Json],
        *,
        profile_id: Optional[str] = None,
        engine_mode: Optional[str] = None,
        scenario: Optional[PlannerDocument] = None,
        plan: Optional[PlannerDocument] = None,
        plan_options: Optional[Mapping[str, Json]] = None,
    ) -> Json:
        """``POST /v1/location-allocation``."""
        return self._analysis(
            "/v1/location-allocation", request, profile_id, engine_mode,
            scenario=scenario, plan=plan, plan_options=plan_options,
        )

    def locate(
        self,
        request: Mapping[str, Json],
        *,
        profile_id: Optional[str] = None,
        scenario: Optional[PlannerDocument] = None,
        plan: Optional[PlannerDocument] = None,
        plan_options: Optional[Mapping[str, Json]] = None,
    ) -> Json:
        """``POST /v1/locate``: the nearest network position of points."""
        return self._analysis(
            "/v1/locate", request, profile_id,
            scenario=scenario, plan=plan, plan_options=plan_options,
        )

    # ---- simulation -----------------------------------------------------

    def simulation_start(self, scenario: Mapping[str, Json]) -> Json:
        """``POST /v1/simulation``: starts a simulation of ``scenario`` and
        returns its id and status."""
        return self.call("/v1/simulation", {"scenario": dict(scenario)})

    def simulation(self, simulation_id: str) -> Json:
        """``GET /v1/simulation/{id}``: the state of a simulation."""
        return self.call(f"/v1/simulation/{quote(simulation_id, safe='')}")

    def simulation_control(self, simulation_id: str, control: Mapping[str, Json]) -> Json:
        """``POST /v1/simulation/{id}/control``."""
        return self.call(f"/v1/simulation/{quote(simulation_id, safe='')}/control", dict(control))

    def simulation_get(self, simulation_id: str, part: str, **query: Json) -> Json:
        """``GET /v1/simulation/{id}/{part}``; ``part`` is ``frames``,
        ``edges`` or ``temporal``."""
        path = f"/v1/simulation/{quote(simulation_id, safe='')}/{part}"
        return self.call(f"{path}?{urlencode(query)}" if query else path)

    def simulation_delete(self, simulation_id: str) -> Json:
        """``DELETE /v1/simulation/{id}``."""
        return self.call(f"/v1/simulation/{quote(simulation_id, safe='')}", method="DELETE")


def _envelope(
    request: Mapping[str, Json],
    profile_id: Optional[str],
    engine_mode: Optional[str] = None,
    **fields: Json,
) -> dict[str, Json]:
    envelope: dict[str, Json] = {"request": dict(request), **fields}
    if profile_id is not None:
        envelope["profile_id"] = profile_id
    if engine_mode is not None:
        envelope["engine_mode"] = engine_mode
    return envelope


def open(
    root: Path = ".",
    *,
    dataset: Optional[str] = None,
    profile: Optional[Path] = None,
    profiles: Sequence[Path] = (),
    transit_feeds: Sequence[str] = (),
    traffic: Optional[str] = None,
    use_saved_selection: bool = True,
) -> Engine:
    """Loads the workspace under ``root`` (the directory that holds
    ``.netweevil/``) into this process.

    With ``dataset`` and ``profile`` (a profile YAML file) these are loaded,
    and ``profiles`` next to them; a profile that was not compiled for the
    dataset is compiled and cached. Without them the selection saved in the
    workspace is loaded. A workspace without a dataset opens in setup mode:
    ``import_dataset`` and ``activate`` then load one.
    """
    if (dataset is None) != (profile is None):
        raise ValueError("dataset and profile must be given together")
    return Engine(Session.open(
        fspath(root),
        dataset,
        None if profile is None else fspath(profile),
        [fspath(path) for path in profiles],
        list(transit_feeds),
        traffic,
        use_saved_selection,
    ))


def connect(url: str, *, timeout_s: Optional[float] = None) -> Engine:
    """Connects to ``netweevil api serve`` at ``url``. Nothing is sent
    until the first request."""
    return Engine(Session.connect(url, timeout_s))


def vrp_solve(problem: Mapping[str, Json], options: Optional[Mapping[str, Json]] = None) -> Json:
    """Solves a vehicle routing problem in this process. ``problem`` is a
    ``VrpProblem`` document (with its own cost matrix) and ``options`` the
    solver limits, such as ``{"time_limit_s": 5, "seed": 1}``."""
    return json.loads(_vrp_solve(json.dumps(problem), None if options is None else json.dumps(options)))


def vrp_problem(text: str, rounding: str = "exact") -> Json:
    """Parses a CVRPLIB (VRPLIB) or Solomon instance into a ``VrpProblem``
    document for :func:`vrp_solve`. ``rounding`` of the Euclidean distances
    is ``exact``, ``nearest``, ``truncate_one_decimal`` or
    ``three_decimals``."""
    return json.loads(_vrp_parse_instance(text, rounding))
