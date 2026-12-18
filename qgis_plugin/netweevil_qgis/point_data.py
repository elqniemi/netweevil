"""Point lists for the analysis tabs, without QGIS.

Text lines of the point boxes (`id,lon,lat`), ids, OD pairs, the columns of a
CSV file with coordinates, and the messages about what was loaded. The dock
reads the features with QGIS (`point_sources.py`) and passes plain values to
the functions here.
"""

import csv
import io
import math
import urllib.parse
from pathlib import Path

# Column names of a CSV file that hold coordinates, in lower case. The first
# group says that the values are degrees; the other names say no CRS.
LON_NAMES = ("lon", "lng", "long", "longitude")
LAT_NAMES = ("lat", "latitude")
X_NAMES = LON_NAMES + ("x", "xcoord", "x_coord", "easting")
Y_NAMES = LAT_NAMES + ("y", "ycoord", "y_coord", "northing")
WKT_NAMES = ("wkt", "geom", "geometry", "the_geom", "wkt_geom", "geom_wkt")
CSV_DELIMITERS = (",", ";", "\t", "|")
# Fields that name a feature, tried in this order when no ID field is chosen.
LABEL_FIELDS = ("id", "name", "label", "fid")

OD_DEFAULTS = {"snap": {"max_distance_m": 500.0}, "returns": {"geometry": "full"}}


def clean_point_id(value):
    """`value` as an id that fits one `id,lon,lat` line.

    A comma or a line break would split the line, so they become spaces. An
    empty QGIS value prints as NULL and gives no id.
    """
    if value is None:
        return ""
    text = str(value)
    for separator in ",\r\n\t":
        text = text.replace(separator, " ")
    text = " ".join(text.split())
    return "" if text.upper() == "NULL" else text


def unique_ids(raw_ids, prefix, taken=()):
    """Ids for a list of points: `(ids, renamed)`.

    An empty id becomes `prefix_N`, where N is the position in the list. An
    id that is already used, in the list or in `taken`, gets `_2`, `_3` and
    so on. `renamed` counts the ids that were changed because they repeat.
    """
    used = set(taken)
    ids = []
    renamed = 0
    for position, raw_id in enumerate(raw_ids, start=1):
        base = clean_point_id(raw_id) or "{}_{}".format(prefix, position)
        point_id = base
        suffix = 2
        while point_id in used:
            point_id = "{}_{}".format(base, suffix)
            suffix += 1
        if point_id != base:
            renamed += 1
        used.add(point_id)
        ids.append(point_id)
    return ids, renamed


def format_point_line(point_id, lon, lat, extras=()):
    """One line of a point box: `id,lon,lat` and the extra values, if any."""
    values = [str(point_id), "{:.6f}".format(lon), "{:.6f}".format(lat)]
    extras = [clean_point_id(value) for value in extras]
    while extras and not extras[-1]:
        extras.pop()
    return ",".join(values + extras)


def text_lines(text):
    """The lines of a point box that are not empty."""
    return [line for line in text.splitlines() if line.strip()]


def line_ids(lines):
    return [line.split(",", 1)[0].strip() for line in lines]


def append_points(existing_text, points, prefix):
    """Add points to the text of a point box: `(text, added, renamed)`.

    `points` are `(raw_id, lon, lat)` or `(raw_id, lon, lat, extras)`. The
    new ids are made unique against the lines that are there already. The
    caller sets the text once, so a long list is one update of the box.
    """
    lines = text_lines(existing_text)
    ids, renamed = unique_ids([point[0] for point in points], prefix, line_ids(lines))
    for point_id, point in zip(ids, points):
        lines.append(format_point_line(point_id, point[1], point[2], point[3] if len(point) > 3 else ()))
    return "\n".join(lines), len(points), renamed


def od_pairs_document(lines, prefix="pair"):
    """The OD request of start and end points: `(document, renamed)`.

    `lines` are `(raw_id, (lon, lat), (lon, lat))`: one pair from the first
    point to the second. The document has the form that the OD pairs CSV
    gives.
    """
    ids, renamed = unique_ids([line[0] for line in lines], prefix)
    pairs = []
    for pair_id, (_raw_id, start, end) in zip(ids, lines):
        pairs.append(
            {
                "pair_id": pair_id,
                "origin": {
                    "id": "{}:source".format(pair_id),
                    "lon": start[0],
                    "lat": start[1],
                    "z": None,
                },
                "destination": {
                    "id": "{}:target".format(pair_id),
                    "lon": end[0],
                    "lat": end[1],
                    "z": None,
                },
            }
        )
    document = {"pairs": pairs}
    document.update(OD_DEFAULTS)
    return document, renamed


def load_notes(reduced=0, skipped=0, renamed=0, no_crs=False):
    """What the user must know about a load, as sentences. Often empty."""
    notes = []
    if reduced:
        notes.append(
            "{} feature(s) that are not single points were reduced to one "
            "point each.".format(reduced)
        )
    if skipped:
        notes.append("{} feature(s) without a usable geometry were skipped.".format(skipped))
    if renamed:
        notes.append("{} repeated id(s) got a number at the end.".format(renamed))
    if no_crs:
        notes.append("The source names no CRS; its coordinates were read as lon/lat.")
    return notes


def loaded_message(count, what, source, reduced=0, skipped=0, renamed=0, no_crs=False):
    """What was loaded, for the status line of a tab.

    `what` is the kind of point in the singular: origin, stop, pair.
    """
    parts = ["Added {} {}(s) from '{}'.".format(count, what, source)]
    return " ".join(parts + load_notes(reduced, skipped, renamed, no_crs))


def field_index(names, name):
    """The position of the field `name` in `names`, or -1.

    `(auto)` and `(none)` are the entries of a field list that choose no
    field.
    """
    if not name or name.startswith("("):
        return -1
    try:
        return names.index(name)
    except ValueError:
        return -1


def label_field_indexes(names):
    """The fields that can name a feature when no ID field is chosen.

    In the order of `LABEL_FIELDS`. The case of the field name does not
    matter: a Shapefile often has ID and NAME.
    """
    lowered = [name.lower() for name in names]
    return [lowered.index(candidate) for candidate in LABEL_FIELDS if candidate in lowered]


def fits_lon_lat(x_min, y_min, x_max, y_max):
    """True when a bounding box can hold lon/lat coordinates in degrees."""
    values = (x_min, y_min, x_max, y_max)
    if not all(math.isfinite(value) for value in values):
        return False
    return -180.0 <= x_min <= x_max <= 180.0 and -90.0 <= y_min <= y_max <= 90.0


def sublayer_label(name, geometry_type, feature_count):
    """One entry of the list of the layers in a file."""
    details = [geometry_type] if geometry_type else []
    if feature_count >= 0:
        details.append("{} feature(s)".format(feature_count))
    return "{} ({})".format(name, ", ".join(details)) if details else name


def parse_sublayers(descriptions, separator="!!::!!"):
    """The layers of a file from the strings of the OGR provider.

    Each string is `index, name, feature count, geometry type, ...` joined by
    the separator. Returns `(name, feature_count, geometry_type)` for the
    layers with a geometry.
    """
    layers = []
    for description in descriptions:
        parts = description.split(separator)
        if len(parts) < 4:
            continue
        name, count_text, geometry_type = parts[1], parts[2], parts[3]
        if geometry_type.strip().lower() in ("none", "nogeometry", ""):
            continue
        try:
            count = int(count_text)
        except ValueError:
            count = -1
        layers.append((name, count, geometry_type))
    return layers


# The first word of a WKT text and the geometry type of a memory layer that
# takes it. A memory layer takes single and multi-part geometries of its kind.
WKT_FAMILIES = {
    "POINT": "Point",
    "MULTIPOINT": "Point",
    "LINESTRING": "LineString",
    "MULTILINESTRING": "LineString",
    "CIRCULARSTRING": "LineString",
    "COMPOUNDCURVE": "LineString",
    "MULTICURVE": "LineString",
    "POLYGON": "Polygon",
    "MULTIPOLYGON": "Polygon",
    "CURVEPOLYGON": "Polygon",
    "MULTISURFACE": "Polygon",
    "TRIANGLE": "Polygon",
}


def wkt_family(wkt):
    """`Point`, `LineString` or `Polygon` for a WKT text, or None."""
    text = wkt.strip().upper()
    if text.startswith("SRID=") and ";" in text:
        text = text.split(";", 1)[1].lstrip()
    word = ""
    for character in text:
        if not character.isalpha():
            break
        word += character
    return WKT_FAMILIES.get(word)


def memory_layer_uri(geometry_type, fields):
    """The source of a QGIS memory layer with text fields.

    The layer starts as EPSG:4326. A field name is percent-encoded, because
    the source is a URL. `string(0)` is text without a length limit: the
    memory provider drops a feature with a value longer than the limit.
    """
    parts = ["{}?crs=EPSG:4326".format(geometry_type)]
    parts.extend(
        "field={}:string(0)".format(urllib.parse.quote(name, safe="")) for name in fields
    )
    return "&".join(parts)


def unique_field_names(header):
    """Field names for a CSV header: not empty and not repeated."""
    names = []
    used = set()
    for position, raw_name in enumerate(header, start=1):
        base = (raw_name or "").strip() or "field_{}".format(position)
        name = base
        suffix = 2
        while name.lower() in used:
            name = "{}_{}".format(base, suffix)
            suffix += 1
        used.add(name.lower())
        names.append(name)
    return names


def csv_delimiter(header_line):
    """The delimiter of a CSV file: the candidate that splits the header most."""
    best = ","
    best_count = 0
    for delimiter in CSV_DELIMITERS:
        count = len(next(csv.reader([header_line], delimiter=delimiter), []))
        if count > best_count:
            best, best_count = delimiter, count
    return best


def csv_point_columns(names):
    """Where the coordinates are: `("xy", x, y)`, `("wkt", column)` or None.

    `names` are the field names. The result has positions in that list.
    """
    lowered = [name.strip().lower() for name in names]

    def find(candidates):
        for candidate in candidates:
            if candidate in lowered:
                return lowered.index(candidate)
        return None

    x, y = find(X_NAMES), find(Y_NAMES)
    if x is not None and y is not None:
        return ("xy", x, y)
    wkt = find(WKT_NAMES)
    if wkt is not None:
        return ("wkt", wkt)
    return None


def parse_coordinate(text, decimal_comma):
    text = text.strip()
    if decimal_comma:
        text = text.replace(",", ".")
    return float(text)


class CsvPoints:
    """The rows of a CSV file that have coordinates."""

    def __init__(self, fields, kind, lon_lat=False):
        self.fields = fields
        # "xy": `rows` are (values, x, y). "wkt": `rows` are (values, wkt text).
        self.kind = kind
        # The columns are named lon and lat, so the values are degrees.
        self.lon_lat = lon_lat
        self.rows = []
        # Rows without coordinates that can be read.
        self.skipped = 0


def read_csv_points(path):
    """Read a CSV file with coordinate columns or a WKT column.

    The coordinate columns are found by name (`lon`/`lat`, `x`/`y`,
    `longitude`/`latitude`, `easting`/`northing`), then a WKT column (`wkt`,
    `geometry`, `geom`). The delimiter is a comma, a semicolon, a tab or a
    bar. With another delimiter than the comma, numbers may have a decimal
    comma. Raises ValueError for a file without such columns.
    """
    path = Path(path)
    data = path.read_bytes()
    try:
        text = data.decode("utf-8-sig")
    except UnicodeDecodeError:
        text = data.decode("latin-1")
    first_line = text.split("\n", 1)[0]
    delimiter = csv_delimiter(first_line)
    reader = csv.reader(io.StringIO(text, newline=""), delimiter=delimiter)
    header = next(reader, None)
    if not header:
        raise ValueError("'{}' is empty".format(path.name))
    fields = unique_field_names(header)
    columns = csv_point_columns(fields)
    if columns is None:
        raise ValueError(
            "'{}' has no coordinate columns. Name them lon and lat (or x and y), "
            "or give a WKT column named wkt or geometry.".format(path.name)
        )
    lon_lat = (
        columns[0] == "xy"
        and fields[columns[1]].strip().lower() in LON_NAMES
        and fields[columns[2]].strip().lower() in LAT_NAMES
    )
    points = CsvPoints(fields, columns[0], lon_lat)
    width = len(fields)
    decimal_comma = delimiter != ","
    for row in reader:
        if not any(value.strip() for value in row):
            continue
        values = (row + [""] * width)[:width]
        if columns[0] == "xy":
            try:
                x = parse_coordinate(values[columns[1]], decimal_comma)
                y = parse_coordinate(values[columns[2]], decimal_comma)
            except ValueError:
                points.skipped += 1
                continue
            points.rows.append((values, x, y))
        else:
            wkt = values[columns[1]].strip()
            if not wkt:
                points.skipped += 1
                continue
            points.rows.append((values, wkt))
    return points
