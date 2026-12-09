from os import PathLike
from typing import Any, Optional, Sequence, Union, final

import numpy as np
import numpy.typing as npt

__version__: str
__all__ = ["Matrix", "NetweevilError", "NotReadyError", "RequestError", "Session", "Table", "TransportError", "__version__", "vrp_parse_instance", "vrp_solve"]

_Path = Union[str, PathLike[str]]
_Point = tuple[float, float]
_Route = tuple[str, Optional[float], Optional[int], Optional[float], Optional[str]]

class NetweevilError(Exception):
    status: Optional[int]
    diagnostics: Any

class RequestError(NetweevilError): ...
class NotReadyError(NetweevilError): ...
class TransportError(NetweevilError): ...

@final
class Table:
    """Arrow record batches with one schema (Arrow PyCapsule interface)."""

    @staticmethod
    def from_ipc(data: bytes) -> Table: ...
    @property
    def num_rows(self) -> int: ...
    @property
    def num_columns(self) -> int: ...
    @property
    def column_names(self) -> list[str]: ...
    @property
    def metadata(self) -> dict[str, str]: ...
    def __len__(self) -> int: ...
    def column(self, name: str) -> Any: ...
    def labels(self, name: str) -> list[Optional[str]]: ...
    def to_ipc(self) -> bytes: ...
    def write(self, path: _Path) -> None: ...
    def __arrow_c_schema__(self) -> object: ...
    def __arrow_c_stream__(self, requested_schema: Optional[object] = None) -> object: ...

@final
class Matrix:
    """Dense float64 arrays per metric; infinity where a pair has no path."""

    @property
    def shape(self) -> tuple[int, int]: ...
    @property
    def metrics(self) -> list[str]: ...
    def values(self, metric: str) -> npt.NDArray[np.float64]: ...
    def to_table(self, layout: str = "dense") -> Table: ...
    def write(self, path: _Path, layout: str = "dense") -> None: ...

@final
class Session:
    @staticmethod
    def open(
        root: _Path,
        dataset_id: Optional[str] = None,
        default_profile: Optional[_Path] = None,
        profiles: Sequence[_Path] = ...,
        transit_feeds: Sequence[str] = ...,
        traffic: Optional[str] = None,
        use_saved_selection: bool = True,
    ) -> Session: ...
    @staticmethod
    def connect(url: str, timeout_s: Optional[float] = None) -> Session: ...
    @property
    def is_local(self) -> bool: ...
    def request(
        self,
        method: str,
        path: str,
        body: Optional[bytes] = None,
        content_type: Optional[str] = None,
    ) -> tuple[int, Optional[str], bytes]: ...
    def call(self, method: str, path: str, body: Optional[bytes] = None) -> bytes: ...
    def route_barebones(
        self,
        origin: _Point,
        destination: _Point,
        profile_id: Optional[str] = None,
        engine_mode: str = "auto",
        snap_max_distance_m: float = 500.0,
        geometry: str = "none",
    ) -> _Route: ...
    def routes(
        self,
        pairs: npt.NDArray[np.float64],
        profile_id: Optional[str] = None,
        engine_mode: str = "auto",
        snap_max_distance_m: float = 500.0,
        geometry: str = "none",
        block_size: Optional[int] = None,
    ) -> Table: ...
    def matrix(
        self,
        origins: npt.NDArray[np.float64],
        destinations: npt.NDArray[np.float64],
        metrics: Optional[list[str]] = None,
        profile_id: Optional[str] = None,
        snap_max_distance_m: float = 500.0,
        cost_model: Optional[str] = None,
        block_size: Optional[int] = None,
    ) -> Matrix: ...
    def table(self, kind: str, body: bytes) -> Table: ...

def vrp_solve(problem: str, options: Optional[str] = None) -> str: ...
def vrp_parse_instance(text: str, rounding: str = "exact") -> str: ...
