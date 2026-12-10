"""Open Matrix (OMX) files: HDF5 with one dataset per matrix.

Needs ``h5py`` (``pip install netweevil[omx]``). The files follow OMX 0.2:
the root attributes ``OMX_VERSION`` and ``SHAPE``, the matrices under
``/data`` and the zone ids under ``/lookup``.
"""

from __future__ import annotations

from os import PathLike
from typing import TYPE_CHECKING, Any, Mapping, Optional, Sequence, Union

import numpy as np
import numpy.typing as npt

if TYPE_CHECKING:
    from ._netweevil import Matrix

__all__ = ["read", "write"]


def _h5py() -> Any:
    try:
        import h5py  # type: ignore[import-untyped]
    except ImportError as error:
        raise ImportError("OMX files need h5py: pip install 'netweevil[omx]'") from error
    return h5py


def write(
    path: Union[str, "PathLike[str]"],
    matrix: Union["Matrix", Mapping[str, npt.ArrayLike]],
    *,
    origin_ids: Optional[Sequence[Any]] = None,
    destination_ids: Optional[Sequence[Any]] = None,
    compression: Optional[str] = "gzip",
    unreachable: float = float("inf"),
) -> None:
    """Writes a :class:`netweevil.Matrix`, or a mapping of names to 2-D
    arrays, as an OMX file. ``origin_ids`` and ``destination_ids`` become
    the lookups ``origin`` and ``destination``. Cells without a path hold
    ``unreachable`` (infinity unless given)."""
    h5py = _h5py()
    if isinstance(matrix, Mapping):
        tables = {name: np.asarray(values, dtype=np.float64) for name, values in matrix.items()}
    else:
        tables = {name: matrix.values(name) for name in matrix.metrics}
    if not tables:
        raise ValueError("no matrices to write")
    shapes = {values.shape for values in tables.values()}
    if len(shapes) != 1 or len(next(iter(shapes))) != 2:
        raise ValueError(f"matrices must be 2-D and of one shape, not {sorted(shapes)}")
    rows, columns = next(iter(shapes))
    for name, ids, length in (
        ("origin_ids", origin_ids, rows),
        ("destination_ids", destination_ids, columns),
    ):
        if ids is not None and len(ids) != length:
            raise ValueError(f"{name} has {len(ids)} entries for {length} zones")
    with h5py.File(path, "w") as file:
        file.attrs["OMX_VERSION"] = b"0.2"
        file.attrs["SHAPE"] = np.array([rows, columns], dtype=np.int32)
        data = file.create_group("data")
        for name, values in tables.items():
            if unreachable != float("inf"):
                values = np.where(np.isinf(values), unreachable, values)
            data.create_dataset(name, data=values, compression=compression)
        lookup = file.create_group("lookup")
        for name, ids, dimension in (
            ("origin", origin_ids, 0),
            ("destination", destination_ids, 1),
        ):
            if ids is None:
                continue
            array = np.asarray(ids)
            if array.dtype.kind in "UO":
                array = array.astype(h5py.string_dtype())
            dataset = lookup.create_dataset(name, data=array)
            dataset.attrs["dim"] = np.int32(dimension)


def read(path: Union[str, "PathLike[str]"]) -> tuple[dict[str, npt.NDArray[np.float64]], dict[str, npt.NDArray[Any]]]:
    """Reads an OMX file: ``(matrices, lookups)`` by name."""
    h5py = _h5py()
    with h5py.File(path, "r") as file:
        matrices = {name: np.asarray(dataset, dtype=np.float64) for name, dataset in file["data"].items()}
        lookups = (
            {name: np.asarray(dataset) for name, dataset in file["lookup"].items()}
            if "lookup" in file
            else {}
        )
    return matrices, lookups
