"""Writes the GeoPackage fixture of the browser tests: a 5 by 5 grid of
footways in the centre of Groningen. Run from this directory:

    python3 make_gpkg.py

The file is committed; run this only to change the fixture.
"""

import os
import sqlite3
import struct

PATH = os.path.join(os.path.dirname(os.path.abspath(__file__)), "grid_walkways.gpkg")
ORIGIN = (6.5640, 53.2180)
STEP = (0.0010, 0.0006)
SIDE = 5


def blob(points):
    """GeoPackage binary header (EPSG:4326, no envelope) and a WKB LineString Z."""
    data = b"GP\x00\x01" + struct.pack("<i", 4326) + b"\x01" + struct.pack("<II", 1002, len(points))
    for point in points:
        data += struct.pack("<ddd", *point)
    return data


def node(column, row):
    return (ORIGIN[0] + column * STEP[0], ORIGIN[1] + row * STEP[1], 0.0)


def main():
    if os.path.exists(PATH):
        os.remove(PATH)
    connection = sqlite3.connect(PATH)
    connection.executescript(
        """
        CREATE TABLE gpkg_geometry_columns (
            table_name TEXT NOT NULL,
            column_name TEXT NOT NULL,
            geometry_type_name TEXT NOT NULL,
            srs_id INTEGER NOT NULL,
            z INTEGER NOT NULL,
            m INTEGER NOT NULL
        );
        INSERT INTO gpkg_geometry_columns VALUES ('walkways', 'geom', 'LINESTRING', 4326, 1, 0);
        CREATE TABLE walkways (id INTEGER PRIMARY KEY, geom BLOB);
        """
    )
    feature = 1
    for row in range(SIDE):
        for column in range(SIDE):
            for other in ((column + 1, row), (column, row + 1)):
                if other[0] < SIDE and other[1] < SIDE:
                    connection.execute("INSERT INTO walkways VALUES (?, ?)", (feature, blob([node(column, row), node(*other)])))
                    feature += 1
    connection.commit()
    connection.close()


if __name__ == "__main__":
    main()
