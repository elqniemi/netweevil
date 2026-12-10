"""Writes the GeoPackage fixtures of the browser tests: a 5 by 5 grid of
footways in the centre of Groningen (grid_walkways.gpkg), and four points
and two districts with a population (places.gpkg). Run from this directory:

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


def header():
    return b"GP\x00\x01" + struct.pack("<i", 4326)


def places():
    """Four points in one table and two square districts in another."""
    path = os.path.join(os.path.dirname(PATH), "places.gpkg")
    if os.path.exists(path):
        os.remove(path)
    connection = sqlite3.connect(path)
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
        CREATE TABLE gpkg_spatial_ref_sys (
            srs_name TEXT NOT NULL,
            srs_id INTEGER PRIMARY KEY,
            organization TEXT NOT NULL,
            organization_coordsys_id INTEGER NOT NULL,
            definition TEXT NOT NULL,
            description TEXT
        );
        INSERT INTO gpkg_spatial_ref_sys VALUES ('WGS 84', 4326, 'EPSG', 4326, 'GEOGCS["WGS 84",DATUM["WGS_1984",SPHEROID["WGS 84",6378137,298.257223563]],PRIMEM["Greenwich",0],UNIT["degree",0.0174532925199433]]', NULL);
        CREATE TABLE gpkg_contents (
            table_name TEXT PRIMARY KEY,
            data_type TEXT NOT NULL,
            identifier TEXT,
            srs_id INTEGER
        );
        INSERT INTO gpkg_contents VALUES ('places', 'features', 'places', 4326);
        INSERT INTO gpkg_contents VALUES ('districts', 'features', 'districts', 4326);
        INSERT INTO gpkg_geometry_columns VALUES ('places', 'geom', 'POINT', 4326, 0, 0);
        INSERT INTO gpkg_geometry_columns VALUES ('districts', 'geom', 'POLYGON', 4326, 0, 0);
        CREATE TABLE places (id INTEGER PRIMARY KEY, geom BLOB, name TEXT, weight REAL);
        CREATE TABLE districts (id INTEGER PRIMARY KEY, geom BLOB, population REAL);
        """
    )
    for index in range(4):
        lon, lat = ORIGIN[0] + (index % 2) * 0.004, ORIGIN[1] + (index // 2) * 0.002
        point = header() + b"\x01" + struct.pack("<Idd", 1, lon, lat)
        connection.execute("INSERT INTO places VALUES (?, ?, ?, ?)", (index + 1, point, f"place {index + 1}", index + 1.0))
    for index, population in enumerate((1200.0, 800.0)):
        west, south = ORIGIN[0] + index * 0.004, ORIGIN[1]
        corners = [(west, south), (west + 0.004, south), (west + 0.004, south + 0.003), (west, south + 0.003), (west, south)]
        polygon = header() + b"\x01" + struct.pack("<III", 3, 1, len(corners)) + b"".join(struct.pack("<dd", *corner) for corner in corners)
        connection.execute("INSERT INTO districts VALUES (?, ?, ?)", (index + 1, polygon, population))
    connection.commit()
    connection.close()


if __name__ == "__main__":
    main()
    places()
