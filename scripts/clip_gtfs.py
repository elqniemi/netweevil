#!/usr/bin/env python3
"""Clip a GTFS feed to a bounding box.

A national feed is much larger than a regional street extract. This script
keeps the trips that call at one or more stops inside the box, and the rows
of the other files that those trips use. A kept trip keeps all its stop
times, so a train that leaves the box still reaches its last stop.

    python3 scripts/clip_gtfs.py datasets/gtfs-nl.zip datasets/gtfs-groningen.zip \
        --bbox 6.1,52.8,7.3,53.6

The input is a GTFS zip file. The output is a GTFS zip file. Files that the
script does not know are copied unchanged. The script reads `stop_times.txt`
two times and holds only ids in memory.
"""

from __future__ import annotations

import argparse
import csv
import io
import sys
import zipfile

# Files filtered by a column that refers to a kept id set. Each entry is
# (file, column, id set name). A row stays when its column value is in the
# set, or when the column is absent or empty.
REFERENCES = [
    ("trips.txt", "trip_id", "trips"),
    ("frequencies.txt", "trip_id", "trips"),
    ("routes.txt", "route_id", "routes"),
    ("fare_rules.txt", "route_id", "routes"),
    ("route_networks.txt", "route_id", "routes"),
    ("calendar.txt", "service_id", "services"),
    ("calendar_dates.txt", "service_id", "services"),
    ("shapes.txt", "shape_id", "shapes"),
    ("agency.txt", "agency_id", "agencies"),
    ("stop_areas.txt", "stop_id", "stops"),
    ("pathways.txt", "from_stop_id", "stops"),
    ("pathways.txt", "to_stop_id", "stops"),
    ("transfers.txt", "from_stop_id", "stops"),
    ("transfers.txt", "to_stop_id", "stops"),
    ("transfers.txt", "from_trip_id", "trips"),
    ("transfers.txt", "to_trip_id", "trips"),
    ("transfers.txt", "from_route_id", "routes"),
    ("transfers.txt", "to_route_id", "routes"),
]


def parse_bbox(text: str) -> tuple[float, float, float, float]:
    parts = [float(part) for part in text.split(",")]
    if len(parts) != 4:
        raise argparse.ArgumentTypeError("the box is west,south,east,north")
    west, south, east, north = parts
    if west >= east or south >= north:
        raise argparse.ArgumentTypeError("the box is west,south,east,north")
    return west, south, east, north


def rows(archive: zipfile.ZipFile, name: str):
    """Yields the header, then each row, of a CSV member."""
    with archive.open(name) as raw:
        text = io.TextIOWrapper(raw, encoding="utf-8-sig", newline="")
        yield from csv.reader(text)


def column(header: list[str], name: str) -> int | None:
    names = [cell.strip() for cell in header]
    return names.index(name) if name in names else None


def clip(source: str, target: str, bbox: tuple[float, float, float, float]) -> dict[str, int]:
    """Writes the clipped feed and returns the kept row count of each file."""
    west, south, east, north = bbox
    kept: dict[str, set[str]] = {
        name: set() for name in ("stops", "trips", "routes", "services", "shapes", "agencies")
    }
    counts: dict[str, int] = {}
    with zipfile.ZipFile(source) as archive:
        members = set(archive.namelist())
        for needed in ("stops.txt", "stop_times.txt", "trips.txt", "routes.txt"):
            if needed not in members:
                raise SystemExit(f"{source} has no {needed}")

        # Stops inside the box.
        inside: set[str] = set()
        parents: dict[str, str] = {}
        reader = rows(archive, "stops.txt")
        header = next(reader)
        stop_id, lat, lon = (column(header, name) for name in ("stop_id", "stop_lat", "stop_lon"))
        parent = column(header, "parent_station")
        if stop_id is None or lat is None or lon is None:
            raise SystemExit("stops.txt needs stop_id, stop_lat and stop_lon")
        for row in reader:
            if not row:
                continue
            if parent is not None and len(row) > parent and row[parent]:
                parents[row[stop_id]] = row[parent]
            try:
                position = float(row[lon]), float(row[lat])
            except (ValueError, IndexError):
                continue
            if west <= position[0] <= east and south <= position[1] <= north:
                inside.add(row[stop_id])

        # Trips that call inside the box, then all stops of those trips.
        reader = rows(archive, "stop_times.txt")
        header = next(reader)
        trip_at, stop_at = column(header, "trip_id"), column(header, "stop_id")
        if trip_at is None or stop_at is None:
            raise SystemExit("stop_times.txt needs trip_id and stop_id")
        for row in reader:
            if row and row[stop_at] in inside:
                kept["trips"].add(row[trip_at])
        for row in rows(archive, "stop_times.txt"):
            if row and row[trip_at] in kept["trips"]:
                kept["stops"].add(row[stop_at])
        # Stations and entrances of kept stops, and of stops in the box.
        kept["stops"] |= inside
        for stop in list(kept["stops"]):
            while stop in parents and parents[stop] not in kept["stops"]:
                stop = parents[stop]
                kept["stops"].add(stop)
        for child, station in parents.items():
            if station in kept["stops"]:
                kept["stops"].add(child)

        reader = rows(archive, "trips.txt")
        header = next(reader)
        trip_at = column(header, "trip_id")
        fields = [column(header, name) for name in ("route_id", "service_id", "shape_id")]
        for row in reader:
            if row and row[trip_at] in kept["trips"]:
                for at, name in zip(fields, ("routes", "services", "shapes")):
                    if at is not None and len(row) > at and row[at]:
                        kept[name].add(row[at])
        reader = rows(archive, "routes.txt")
        header = next(reader)
        route_at, agency_at = column(header, "route_id"), column(header, "agency_id")
        keep_all_agencies = agency_at is None
        for row in reader:
            if row and row[route_at] in kept["routes"]:
                if agency_at is not None and len(row) > agency_at and row[agency_at]:
                    kept["agencies"].add(row[agency_at])
                else:
                    keep_all_agencies = True

        with zipfile.ZipFile(target, "w", zipfile.ZIP_DEFLATED) as output:
            for name in archive.namelist():
                filters = [
                    (field, kept[ids])
                    for file, field, ids in REFERENCES
                    if file == name and not (name == "agency.txt" and keep_all_agencies)
                ]
                if name == "stop_times.txt":
                    filters = [("trip_id", kept["trips"])]
                elif name == "stops.txt":
                    filters = [("stop_id", kept["stops"])]
                if not filters or not name.endswith(".txt"):
                    output.writestr(name, archive.read(name))
                    continue
                reader = rows(archive, name)
                header = next(reader)
                tests = [
                    (at, ids)
                    for at, ids in ((column(header, field), ids) for field, ids in filters)
                    if at is not None
                ]
                count = 0
                with output.open(name, "w", force_zip64=True) as raw:
                    text = io.TextIOWrapper(raw, encoding="utf-8", newline="")
                    writer = csv.writer(text, lineterminator="\n")
                    writer.writerow(header)
                    for row in reader:
                        if not row:
                            continue
                        if all(len(row) <= at or not row[at] or row[at] in ids for at, ids in tests):
                            writer.writerow(row)
                            count += 1
                    text.flush()
                    text.detach()
                counts[name] = count
    return counts


def main() -> int:
    parser = argparse.ArgumentParser(description="Clip a GTFS feed to a bounding box.")
    parser.add_argument("source", help="GTFS zip file")
    parser.add_argument("target", help="clipped GTFS zip file to write")
    parser.add_argument(
        "--bbox", required=True, type=parse_bbox, help="west,south,east,north in degrees"
    )
    args = parser.parse_args()
    counts = clip(args.source, args.target, args.bbox)
    for name in sorted(counts):
        print(f"{name}: {counts[name]} rows")
    return 0


if __name__ == "__main__":
    sys.exit(main())
