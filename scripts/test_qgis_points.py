"""Analysis points from layers and files.

The first part tests `point_data.py`, which needs no Qt and no QGIS. The
second part runs `point_sources.py` and the tabs of the real dock on real Qt
with stand-ins for the QGIS layers, features and geometries. It needs PyQt5
or PyQt6 and skips without one. See `qgis_stub.py` for how to run it. No
test here opens a file with OGR: that needs QGIS.
"""

import math
import shutil
import sys
import tempfile
import time
import unittest
import urllib.parse
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "qgis_plugin"))

import qgis_stub  # noqa: E402
from netweevil_qgis import point_data  # noqa: E402
from test_qgis_request_runner import Api, send_json  # noqa: E402

BINDING = qgis_stub.install()
if BINDING:
    from qgis.PyQt.QtCore import QTimer
    from qgis.PyQt.QtWidgets import QApplication, QPushButton, QWidget

    from netweevil_qgis import point_sources
    from netweevil_qgis.batch_tab import BatchTabMixin
    from netweevil_qgis.constants import OdSource, PickTarget
    from netweevil_qgis.point_sources import PointSource


# --- point_data: no Qt ---


class IdTests(unittest.TestCase):
    def test_an_id_fits_one_line(self):
        self.assertEqual("a b", point_data.clean_point_id(" a,\nb "))
        self.assertEqual("12", point_data.clean_point_id(12))
        self.assertEqual("", point_data.clean_point_id(None))
        self.assertEqual("", point_data.clean_point_id("NULL"))
        self.assertEqual("", point_data.clean_point_id("  "))

    def test_empty_ids_are_numbered_and_repeated_ids_get_a_suffix(self):
        ids, renamed = point_data.unique_ids(["a", "", "a", None, "a"], "stop")
        self.assertEqual(["a", "stop_2", "a_2", "stop_4", "a_3"], ids)
        self.assertEqual(2, renamed)

    def test_ids_that_are_taken_already_are_not_used_again(self):
        ids, renamed = point_data.unique_ids(["a", "b", ""], "origin", taken=["a", "origin_3"])
        self.assertEqual(["a_2", "b", "origin_3_2"], ids)
        self.assertEqual(2, renamed)

    def test_field_positions(self):
        names = ["Name", "ID", "weight"]
        self.assertEqual(2, point_data.field_index(names, "weight"))
        self.assertEqual(-1, point_data.field_index(names, "Weight"))
        self.assertEqual(-1, point_data.field_index(names, ""))
        self.assertEqual(-1, point_data.field_index(names, "(auto)"))
        self.assertEqual(-1, point_data.field_index(names, "(none)"))
        # id comes before name; the case of the field name does not matter.
        self.assertEqual([1, 0], point_data.label_field_indexes(names))
        self.assertEqual([], point_data.label_field_indexes(["weight"]))


class LineTests(unittest.TestCase):
    def test_a_point_line(self):
        self.assertEqual("a,6.566500,53.219400", point_data.format_point_line("a", 6.5665, 53.2194))
        self.assertEqual(
            "a,1.000000,2.000000,300,,10:30",
            point_data.format_point_line("a", 1, 2, ("300", "", "10:30", "", None)),
        )
        self.assertEqual("a,1.000000,2.000000", point_data.format_point_line("a", 1, 2, ("", "")))

    def test_points_are_added_to_the_text_of_a_box(self):
        text, added, renamed = point_data.append_points(
            "a,1.000000,2.000000\n\n  \nb,3.000000,4.000000\n",
            [("a", 5, 6), ("", 7, 8), ("c", 9, 10, ("60",))],
            "origin",
        )
        self.assertEqual(
            [
                "a,1.000000,2.000000",
                "b,3.000000,4.000000",
                "a_2,5.000000,6.000000",
                "origin_2,7.000000,8.000000",
                "c,9.000000,10.000000,60",
            ],
            text.splitlines(),
        )
        self.assertEqual((3, 1), (added, renamed))

    def test_a_long_list_is_built_in_one_pass(self):
        points = [("p{}".format(i), 6.0 + i * 1e-6, 53.0, ()) for i in range(100000)]
        started = time.monotonic()
        text, added, renamed = point_data.append_points("", points, "origin")
        elapsed = time.monotonic() - started
        self.assertEqual((100000, 0), (added, renamed))
        self.assertEqual(100000, text.count("\n") + 1)
        self.assertTrue(text.endswith("p99999,6.099999,53.000000"))
        # About 0.2 s on a laptop. The limit only catches a quadratic loop.
        self.assertLess(elapsed, 30.0)


class PairTests(unittest.TestCase):
    def test_lines_become_pairs_in_the_form_of_the_pairs_csv(self):
        document, renamed = point_data.od_pairs_document(
            [("a", (1.0, 2.0), (3.0, 4.0)), ("", (5.0, 6.0), (7.0, 8.0)), ("a", (0.0, 0.0), (1.0, 1.0))]
        )
        self.assertEqual(1, renamed)
        self.assertEqual(["a", "pair_2", "a_2"], [pair["pair_id"] for pair in document["pairs"]])
        self.assertEqual(
            {
                "pair_id": "a",
                "origin": {"id": "a:source", "lon": 1.0, "lat": 2.0, "z": None},
                "destination": {"id": "a:target", "lon": 3.0, "lat": 4.0, "z": None},
            },
            document["pairs"][0],
        )
        self.assertEqual({"max_distance_m": 500.0}, document["snap"])
        self.assertEqual({"geometry": "full"}, document["returns"])


class MessageTests(unittest.TestCase):
    def test_a_plain_load(self):
        self.assertEqual(
            "Added 3 origin(s) from 'shops'.", point_data.loaded_message(3, "origin", "shops")
        )
        self.assertEqual([], point_data.load_notes())

    def test_everything_that_was_changed_is_said(self):
        message = point_data.loaded_message(
            5, "stop", "zones", reduced=4, skipped=2, renamed=1, no_crs=True
        )
        self.assertEqual(
            "Added 5 stop(s) from 'zones'. "
            "4 feature(s) that are not single points were reduced to one point each. "
            "2 feature(s) without a usable geometry were skipped. "
            "1 repeated id(s) got a number at the end. "
            "The source names no CRS; its coordinates were read as lon/lat.",
            message,
        )


class FileTests(unittest.TestCase):
    def setUp(self):
        self.folder = Path(tempfile.mkdtemp(prefix="nw-points-"))
        self.addCleanup(shutil.rmtree, str(self.folder), True)

    def write(self, name, text, encoding="utf-8"):
        path = self.folder / name
        path.write_bytes(text.encode(encoding))
        return path

    def test_the_layers_of_a_file_from_the_provider_strings(self):
        layers = point_data.parse_sublayers(
            [
                "0!!::!!stops!!::!!120!!::!!Point!!::!!geom!!::!!",
                "1!!::!!lines!!::!!-1!!::!!LineString!!::!!geom!!::!!",
                "2!!::!!notes!!::!!5!!::!!None!!::!!!!::!!",
                "broken",
            ]
        )
        self.assertEqual([("stops", 120, "Point"), ("lines", -1, "LineString")], layers)
        self.assertEqual("stops (Point, 120 feature(s))", point_data.sublayer_label("stops", "Point", 120))
        self.assertEqual("lines (LineString)", point_data.sublayer_label("lines", "LineString", -2))
        self.assertEqual("x", point_data.sublayer_label("x", "", -1))

    def test_coordinates_that_can_be_degrees(self):
        self.assertTrue(point_data.fits_lon_lat(6.4, 53.1, 6.7, 53.3))
        self.assertTrue(point_data.fits_lon_lat(-180, -90, 180, 90))
        self.assertFalse(point_data.fits_lon_lat(230000, 5900000, 240000, 5910000))
        self.assertFalse(point_data.fits_lon_lat(0, 0, 10, 91))
        self.assertFalse(point_data.fits_lon_lat(math.inf, 0, -math.inf, 0))
        self.assertFalse(point_data.fits_lon_lat(math.nan, 0, 1, 1))

    def test_the_kind_of_a_wkt_text(self):
        self.assertEqual("Point", point_data.wkt_family(" point (1 2)"))
        self.assertEqual("Point", point_data.wkt_family("MULTIPOINT((1 2))"))
        self.assertEqual("LineString", point_data.wkt_family("LineString Z (1 2 3, 4 5 6)"))
        self.assertEqual("Polygon", point_data.wkt_family("SRID=4326;MULTIPOLYGON(((0 0,1 0,1 1,0 0)))"))
        self.assertIsNone(point_data.wkt_family("GEOMETRYCOLLECTION(POINT(1 2))"))
        self.assertIsNone(point_data.wkt_family(""))

    def test_the_source_of_a_memory_layer(self):
        uri = point_data.memory_layer_uri("Point", ["id", "name & co", "größe:m"])
        self.assertEqual(
            "Point?crs=EPSG:4326&field=id:string(0)&field=name%20%26%20co:string(0)"
            "&field=gr%C3%B6%C3%9Fe%3Am:string(0)",
            uri,
        )
        self.assertEqual(["id", "name & co", "größe:m"], memory_fields(uri))

    def test_a_header_gets_names_that_are_not_empty_and_not_repeated(self):
        self.assertEqual(
            ["id", "field_2", "id_2", "ID_3"], point_data.unique_field_names(["id", " ", "id", "ID"])
        )

    def test_the_delimiter_is_the_one_that_splits_the_header(self):
        self.assertEqual(",", point_data.csv_delimiter("id,lon,lat"))
        self.assertEqual(";", point_data.csv_delimiter("id;lon;lat"))
        self.assertEqual("\t", point_data.csv_delimiter("id\tlon\tlat"))
        self.assertEqual("|", point_data.csv_delimiter("id|x|y"))
        self.assertEqual(";", point_data.csv_delimiter('"a,b";lon;lat'))
        self.assertEqual(",", point_data.csv_delimiter("one"))

    def test_the_coordinate_columns_are_found_by_name(self):
        self.assertEqual(("xy", 1, 2), point_data.csv_point_columns(["id", "Lon", "LAT"]))
        self.assertEqual(("xy", 2, 0), point_data.csv_point_columns(["y", "id", "x"]))
        self.assertEqual(("xy", 0, 1), point_data.csv_point_columns(["longitude", "latitude", "wkt"]))
        self.assertEqual(("wkt", 1), point_data.csv_point_columns(["id", "WKT"]))
        self.assertEqual(("wkt", 0), point_data.csv_point_columns(["geometry", "x"]))
        self.assertIsNone(point_data.csv_point_columns(["id", "name"]))

    def test_a_csv_file_with_lon_and_lat(self):
        path = self.write(
            "shops.csv",
            "\ufeffid,name,lon,lat\n"
            'a,"Shop, A",6.5665,53.2194\n'
            "\n"
            "b,Shop B,not a number,53.2\n"
            "c,Shop C,6.57\n"
            "d,,6.58,53.22,extra\n",
        )
        table = point_data.read_csv_points(path)
        self.assertEqual(["id", "name", "lon", "lat"], table.fields)
        self.assertEqual("xy", table.kind)
        self.assertTrue(table.lon_lat)
        self.assertEqual(
            [
                (["a", "Shop, A", "6.5665", "53.2194"], 6.5665, 53.2194),
                (["d", "", "6.58", "53.22"], 6.58, 53.22),
            ],
            table.rows,
        )
        # The row with text for a number and the row without a latitude.
        self.assertEqual(2, table.skipped)

    def test_a_csv_file_with_semicolons_and_decimal_commas(self):
        path = self.write("punkte.csv", "Name;X;Y\nGr\u00f6\u00dfe;230000,5;5900000,25\n", "latin-1")
        table = point_data.read_csv_points(path)
        self.assertEqual(["Name", "X", "Y"], table.fields)
        self.assertFalse(table.lon_lat)
        self.assertEqual([(["Gr\u00f6\u00dfe", "230000,5", "5900000,25"], 230000.5, 5900000.25)], table.rows)

    def test_a_csv_file_with_a_wkt_column(self):
        path = self.write(
            "zones.csv",
            'id\tgeometry\nz1\t"POLYGON((0 0,1 0,1 1,0 0))"\nz2\t\nz3\tPOINT(1 2)\n',
        )
        table = point_data.read_csv_points(path)
        self.assertEqual("wkt", table.kind)
        self.assertFalse(table.lon_lat)
        self.assertEqual(
            [(["z1", "POLYGON((0 0,1 0,1 1,0 0))"], "POLYGON((0 0,1 0,1 1,0 0))"), (["z3", "POINT(1 2)"], "POINT(1 2)")],
            table.rows,
        )
        self.assertEqual(1, table.skipped)

    def test_a_csv_file_without_coordinates_says_what_it_needs(self):
        path = self.write("table.csv", "id,name\n1,a\n")
        with self.assertRaisesRegex(ValueError, "no coordinate columns. Name them lon and lat"):
            point_data.read_csv_points(path)
        with self.assertRaisesRegex(ValueError, "is empty"):
            point_data.read_csv_points(self.write("empty.csv", ""))

    def test_a_large_csv_file_is_read_in_a_few_seconds(self):
        lines = ["id,lon,lat"] + ["p{},{:.6f},53.2".format(i, 6.0 + i * 1e-6) for i in range(100000)]
        path = self.write("many.csv", "\n".join(lines) + "\n")
        started = time.monotonic()
        table = point_data.read_csv_points(path)
        elapsed = time.monotonic() - started
        self.assertEqual(100000, len(table.rows))
        self.assertEqual(0, table.skipped)
        self.assertLess(elapsed, 30.0)


def memory_fields(uri):
    """The field names of a memory layer source, decoded as QGIS decodes them."""
    names = []
    for part in uri.split("?", 1)[1].split("&"):
        key, _, value = part.partition("=")
        if key == "field":
            name = urllib.parse.unquote(value)
            assert name.endswith(":string(0)"), name
            names.append(name[: -len(":string(0)")])
    return names


# --- Stand-ins for QGIS objects ---


class FakePoint:
    def __init__(self, x, y):
        self._x = x
        self._y = y

    def x(self):
        return self._x

    def y(self):
        return self._y


class FakeGeometry:
    """A geometry with the methods that `point_sources` calls."""

    def __init__(self, kind, points=(), surface=None, centroid=None):
        self.kind = kind
        self.points = list(points)
        self.surface = surface
        self.centre = centroid

    @staticmethod
    def fromPointXY(point):
        return FakeGeometry("point", [(point.x(), point.y())])

    @staticmethod
    def fromWkt(text):
        family = point_data.wkt_family(text)
        if family is None or "EMPTY" in text.upper():
            return FakeGeometry("point")
        numbers = [
            float(value)
            for value in text.replace("(", " ").replace(")", " ").replace(",", " ").split()[1:]
        ]
        points = list(zip(numbers[0::2], numbers[1::2]))
        kind = {"Point": "point", "LineString": "line", "Polygon": "polygon"}[family]
        return FakeGeometry(kind, points, surface=points[0] if kind != "point" else None)

    def isEmpty(self):
        return not self.points

    def wkbType(self):
        return self.kind

    def isMultipart(self):
        return self.kind == "point" and len(self.points) > 1 or self.kind == "multipoint"

    def asPoint(self):
        return FakePoint(*self.points[0])

    def asMultiPoint(self):
        return [FakePoint(*point) for point in self.points]

    def pointOnSurface(self):
        return FakeGeometry("point", [self.surface] if self.surface else [])

    def centroid(self):
        return FakeGeometry("point", [self.centre] if self.centre else [])

    def constGet(self):
        return self

    def nCoordinates(self):
        return len(self.points)

    def vertexAt(self, index):
        return FakePoint(*self.points[index])


class FakeField:
    def __init__(self, name):
        self._name = name

    def name(self):
        return self._name


class FakeFeature:
    def __init__(self, fid=0, geometry=None, attributes=()):
        self.fid = fid
        self.shape = geometry
        self.values = list(attributes)

    def id(self):
        return self.fid

    def geometry(self):
        return self.shape

    def attribute(self, index):
        return self.values[index]

    def setGeometry(self, geometry):
        self.shape = geometry

    def setAttributes(self, values):
        self.values = list(values)


class FakeCrs:
    def __init__(self, authid="EPSG:4326", valid=True):
        self.authid = authid
        self.valid = valid

    def isValid(self):
        return self.valid

    def __eq__(self, other):
        return isinstance(other, FakeCrs) and (self.authid, self.valid) == (other.authid, other.valid)

    def __hash__(self):
        return hash(self.authid)


class FakeRequest:
    def __init__(self):
        self.subset = None
        self.limit = None

    def setSubsetOfAttributes(self, indexes):
        self.subset = list(indexes)

    def setLimit(self, limit):
        self.limit = limit


class FakeExtent:
    def __init__(self, features):
        points = [point for feature in features for point in feature.geometry().points]
        self.xs = [point[0] for point in points] or [math.inf, -math.inf]
        self.ys = [point[1] for point in points] or [math.inf, -math.inf]

    def xMinimum(self):
        return min(self.xs)

    def xMaximum(self):
        return max(self.xs)

    def yMinimum(self):
        return min(self.ys)

    def yMaximum(self):
        return max(self.ys)


class FakeLayer:
    """A vector layer: features, fields, a CRS and a selection."""

    count = 0

    def __init__(self, name="layer", fields=(), features=(), crs=None, kind="point", selected=()):
        FakeLayer.count += 1
        self.layer_id = "layer_{}".format(FakeLayer.count)
        self.layer_name = name
        self.field_names = list(fields)
        self.features = list(features)
        self.layer_crs = crs or FakeCrs()
        self.kind = kind
        self.selected = set(selected)
        self.properties = {}
        self.spatial = True
        self.valid = True
        self.requests = []
        # The feature count the layer reports; None reports the true count.
        self.reported_count = None

    def name(self):
        return self.layer_name

    def id(self):
        return self.layer_id

    def isValid(self):
        return self.valid

    def isSpatial(self):
        return self.spatial

    def wkbType(self):
        return self.kind

    def fields(self):
        return [FakeField(name) for name in self.field_names]

    def crs(self):
        return self.layer_crs

    def setCrs(self, crs):
        self.layer_crs = crs

    def extent(self):
        return FakeExtent(self.features)

    def featureCount(self):
        return len(self.features) if self.reported_count is None else self.reported_count

    def selectedFeatureCount(self):
        return len(self.selected)

    def _read(self, request, features):
        self.requests.append(request)
        limit = getattr(request, "limit", None)
        return iter(features[:limit] if limit else features)

    def getFeatures(self, request=None):
        return self._read(request, self.features)

    def getSelectedFeatures(self, request=None):
        return self._read(request, [f for f in self.features if f.id() in self.selected])

    def customProperty(self, key, default=None):
        return self.properties.get(key, default)

    def setCustomProperty(self, key, value):
        self.properties[key] = value

    def removeCustomProperty(self, key):
        self.properties.pop(key, None)


class FakeMemoryLayer(FakeLayer):
    """What `QgsVectorLayer(uri, name, provider)` gives in the file tests.

    A memory layer takes its fields and its geometry type from the source. A
    layer of another provider is an empty point layer.
    """

    made = []

    def __init__(self, uri, name, provider):
        memory = provider == "memory"
        super().__init__(name, memory_fields(uri) if memory else [], crs=FakeCrs("EPSG:4326"))
        self.uri = uri
        self.provider = provider
        if memory:
            kinds = {"Point": "point", "LineString": "line", "Polygon": "polygon"}
            self.kind = kinds[uri.split("?")[0]]
        FakeMemoryLayer.made.append(self)

    def dataProvider(self):
        return self

    def subLayers(self):
        return []

    def addFeatures(self, features):
        for fid, feature in enumerate(features, start=1):
            feature.fid = fid
        self.features = list(features)
        return True, features

    def updateExtents(self):
        pass


class FakeTransform:
    """Moves a point by one degree east and reports the CRS pair it was made for."""

    made = []

    def __init__(self, source, target, _project):
        self.pair = (source.authid, target.authid)
        FakeTransform.made.append(self.pair)

    def transform(self, x, y):
        if x == 999:
            raise RuntimeError("cannot transform")
        return FakePoint(x + 1.0, y)


def point_feature(fid, x, y, *attributes):
    return FakeFeature(fid, FakeGeometry("point", [(x, y)]), attributes)


@unittest.skipUnless(BINDING, "PyQt5 or PyQt6 is not installed")
class QgisFakesCase(unittest.TestCase):
    """Real Qt, and `point_sources` on the stand-ins above."""

    def setUp(self):
        self.app = qgis_stub.application()
        kinds = {
            "point": point_sources.GEOM_POINT,
            "multipoint": point_sources.GEOM_POINT,
            "line": point_sources.GEOM_LINE,
            "polygon": "polygon",
            "null": point_sources.GEOM_NULL,
        }
        FakeTransform.made = []
        FakeMemoryLayer.made = []
        for name, value in [
            ("QgsCoordinateTransform", FakeTransform),
            ("QgsFeatureRequest", FakeRequest),
            ("QgsVectorLayer", FakeMemoryLayer),
            ("QgsFeature", FakeFeature),
            ("QgsGeometry", FakeGeometry),
            ("QgsPointXY", FakePoint),
            ("QgsCoordinateReferenceSystem", lambda text: FakeCrs(text, text.startswith("EPSG:3"))),
        ]:
            patcher = mock.patch.object(point_sources, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        patcher = mock.patch.object(
            point_sources.QgsWkbTypes, "geometryType", side_effect=lambda kind: kinds[kind]
        )
        patcher.start()
        self.addCleanup(patcher.stop)
        patcher = mock.patch.object(
            point_sources.QgsWkbTypes, "displayString", side_effect=lambda kind: kind.capitalize()
        )
        patcher.start()
        self.addCleanup(patcher.stop)
        self.folder = Path(tempfile.mkdtemp(prefix="nw-points-"))
        self.addCleanup(shutil.rmtree, str(self.folder), True)

    def accept_the_dialog_soon(self, before=None):
        """Press OK in the modal dialog that the next call opens."""

        def press():
            dialog = QApplication.activeModalWidget()
            if before is not None:
                before(dialog)
            dialog.accept()

        QTimer.singleShot(50, press)


class SourceTests(QgisFakesCase):
    """`PointSourcesMixin` on a plain widget."""

    def setUp(self):
        super().setUp()

        class Host(point_sources.PointSourcesMixin, QWidget):
            def __init__(self):
                super().__init__()
                self.wgs84 = FakeCrs("EPSG:4326")
                self.alerts = []
                self.logs = []
                self.iface = qgis_stub.Iface()

            def alert(self, message):
                self.alerts.append(message)

            def log(self, message, level=None):
                self.logs.append(message)

            def read_setting(self, _key, default):
                return default

            def file_dialog_root(self):
                return str(Path.home())

            def populate_id_fields(self, layer, combo):
                BatchTabMixin.populate_id_fields(self, layer, combo)

        self.host = Host()

    # --- Reading ---

    def test_points_are_read_as_they_are(self):
        layer = FakeLayer(
            "shops",
            ["id", "name"],
            [point_feature(1, 6.5, 53.2, "a", "Shop A"), point_feature(2, 6.6, 53.3, "b", "Shop B")],
        )
        loaded = self.host.read_layer_points(layer, "name")
        self.assertEqual("shops", loaded.source)
        self.assertEqual(2, loaded.total)
        self.assertEqual(
            [("Shop A", 6.5, 53.2, (), 1), ("Shop B", 6.6, 53.3, (), 2)],
            [tuple(point) for point in loaded.points],
        )
        self.assertEqual((0, 0, False, False), (loaded.reduced, loaded.skipped, loaded.no_crs, loaded.cancelled))
        self.assertEqual([], loaded.notes())
        # Same CRS: nothing is transformed. Only the id field is read.
        self.assertEqual([], FakeTransform.made)
        self.assertEqual([1], layer.requests[0].subset)
        self.assertIsNone(layer.requests[0].limit)

    def test_a_feature_that_is_not_a_single_point_gives_one_point(self):
        layer = FakeLayer(
            "mixed",
            [],
            [
                FakeFeature(1, FakeGeometry("multipoint", [(1, 1)])),
                FakeFeature(2, FakeGeometry("multipoint", [(2, 2), (3, 3), (4, 4)])),
                FakeFeature(3, FakeGeometry("polygon", [(0, 0), (4, 0), (4, 4)], surface=(3, 1))),
                FakeFeature(4, FakeGeometry("line", [(0, 0), (9, 9)], centroid=(4.5, 4.5))),
                FakeFeature(5, FakeGeometry("line", [(0, 0), (9, 9)])),
                FakeFeature(6, FakeGeometry("point")),
                FakeFeature(7, None),
                FakeFeature(8, FakeGeometry("point", [(math.nan, 1)])),
            ],
        )
        loaded = self.host.read_layer_points(layer)
        self.assertEqual(
            [(1, 1, 1), (2, 2, 2), (3, 3, 1), (4, 4.5, 4.5)],
            [(point.fid, point.lon, point.lat) for point in loaded.points],
        )
        # The multi-point with three parts, the polygon and the line.
        self.assertEqual(3, loaded.reduced)
        # No point on the line, an empty geometry, no geometry, not a number.
        self.assertEqual(4, loaded.skipped)
        self.assertEqual(
            [
                "3 feature(s) that are not single points were reduced to one point each.",
                "4 feature(s) without a usable geometry were skipped.",
            ],
            loaded.notes(),
        )

    def test_the_id_comes_from_the_field_or_from_a_field_that_names_the_feature(self):
        features = [
            point_feature(1, 1, 1, "Alpha", None, "x"),
            point_feature(2, 2, 2, "NULL", "two, too", "y"),
            point_feature(3, 3, 3, "", "", "z"),
        ]
        layer = FakeLayer("named", ["NAME", "Id", "other"], features)
        auto = self.host.read_layer_points(layer, "(auto)")
        # Id comes before NAME; an empty Id falls back to NAME; then nothing.
        self.assertEqual(["Alpha", "two too", ""], [point.raw_id for point in auto.points])
        self.assertEqual([0, 1], layer.requests[0].subset)
        chosen = self.host.read_layer_points(layer, "other", extra_fields=("NAME", "(none)", "gone"))
        self.assertEqual(["x", "y", "z"], [point.raw_id for point in chosen.points])
        self.assertEqual(("Alpha", "", ""), chosen.points[0].extras)
        self.assertEqual(("", "", ""), chosen.points[1].extras)
        self.assertEqual([0, 2], layer.requests[1].subset)

    def test_selected_features_and_a_limit(self):
        layer = FakeLayer(
            "many", [], [point_feature(fid, fid, 0) for fid in range(1, 11)], selected=[2, 4, 6, 8]
        )
        loaded = self.host.read_layer_points(layer, selected_only=True, limit=3)
        self.assertEqual([2, 4, 6], [point.fid for point in loaded.points])
        self.assertEqual(4, loaded.total)
        self.assertEqual(3, layer.requests[0].limit)

    def test_another_crs_is_transformed_and_a_missing_crs_is_said(self):
        projected = FakeLayer(
            "projected",
            [],
            [point_feature(1, 5, 50), point_feature(2, 999, 50)],
            crs=FakeCrs("EPSG:3067"),
        )
        loaded = self.host.read_layer_points(projected)
        self.assertEqual([("EPSG:3067", "EPSG:4326")], FakeTransform.made)
        self.assertEqual([(6.0, 50)], [(point.lon, point.lat) for point in loaded.points])
        self.assertEqual(1, loaded.skipped)
        self.assertFalse(loaded.no_crs)

        unknown = FakeLayer("unknown", [], [point_feature(1, 5, 50)], crs=FakeCrs("", valid=False))
        loaded = self.host.read_layer_points(unknown)
        self.assertEqual([(5, 50)], [(point.lon, point.lat) for point in loaded.points])
        self.assertTrue(loaded.no_crs)
        self.assertEqual(
            ["The source names no CRS; its coordinates were read as lon/lat."], loaded.notes()
        )

    def test_a_layer_that_cannot_give_points(self):
        with self.assertRaisesRegex(ValueError, "choose a layer for the origins"):
            self.host.read_layer_points(None, what="origins")
        table = FakeLayer("table")
        table.spatial = False
        with self.assertRaisesRegex(ValueError, "layer 'table' has no geometry"):
            self.host.read_layer_points(table)
        self.assertIsNone(self.host.read_points_or_alert(table, what="stops"))
        self.assertEqual(["Failed to read the stops: layer 'table' has no geometry"], self.host.alerts)

    def test_a_source_without_points_is_said_with_the_reason(self):
        layer = FakeLayer("empty", [], [FakeFeature(1, None), FakeFeature(2, None)])
        self.assertIsNone(self.host.read_points_or_alert(layer, what="origins"))
        self.assertEqual(
            ["'empty' gave no origins. 2 feature(s) without a usable geometry were skipped."],
            self.host.alerts,
        )

    def test_the_ends_of_lines(self):
        layer = FakeLayer(
            "trips",
            ["id"],
            [
                FakeFeature(1, FakeGeometry("line", [(0, 0), (1, 1), (2, 3)]), ["commute"]),
                FakeFeature(2, FakeGeometry("line", [(5, 5)]), ["short"]),
                FakeFeature(3, FakeGeometry("point", [(5, 5)]), ["point"]),
                FakeFeature(4, FakeGeometry("line", [(9, 8), (7, 6)]), [None]),
            ],
            crs=FakeCrs("EPSG:3067"),
            kind="line",
        )
        loaded = self.host.read_layer_lines(layer, "id")
        self.assertEqual(
            [("commute", (1.0, 0), (3.0, 3), 1), ("", (10.0, 8), (8.0, 6), 4)],
            [tuple(line) for line in loaded.points],
        )
        self.assertEqual(2, loaded.skipped)

    # --- The progress dialog ---

    def test_a_short_read_shows_no_dialog_and_a_long_read_can_be_cancelled(self):
        short = point_sources.ReadProgress(self.host, "Reading", point_sources.PROGRESS_FROM - 1)
        self.assertIsNone(short.dialog)
        self.assertTrue(all(short.step() for _ in range(5000)))
        short.close()

        progress = point_sources.ReadProgress(self.host, "Reading", 100000)
        dialog = progress.dialog
        self.assertIsNotNone(dialog)
        self.assertEqual(100000, dialog.maximum())
        self.assertTrue(dialog.isModal() or not dialog.isVisible())
        self.assertTrue(all(progress.step() for _ in range(2 * point_sources.PROGRESS_STEP)))
        self.assertEqual(2 * point_sources.PROGRESS_STEP, dialog.value())
        dialog.cancel()
        # Cancel is seen at the next update of the dialog, not before it.
        steps = [progress.step() for _ in range(point_sources.PROGRESS_STEP)]
        self.assertEqual([True] * (point_sources.PROGRESS_STEP - 1) + [False], steps)
        progress.close()
        self.assertIsNone(progress.dialog)
        self.assertFalse(dialog.isVisible())

        unknown = point_sources.ReadProgress(self.host, "Reading", -1)
        self.assertEqual(0, unknown.dialog.maximum())
        self.assertTrue(all(unknown.step() for _ in range(5000)))
        unknown.close()

    def test_a_cancelled_read_gives_nothing(self):
        layer = FakeLayer("big", [], [point_feature(fid, 1, 1) for fid in range(1, 9001)])
        with mock.patch.object(point_sources.ReadProgress, "step", side_effect=[True] * 4000 + [False]):
            loaded = self.host.read_layer_points(layer)
        self.assertTrue(loaded.cancelled)
        self.assertEqual(4000, len(loaded.points))
        with mock.patch.object(point_sources.ReadProgress, "step", return_value=False):
            self.assertIsNone(self.host.read_points_or_alert(layer, what="origins"))
        self.assertEqual(["Cancelled reading the origins from 'big'."], self.host.logs)
        self.assertEqual([], self.host.alerts)

    # --- The source dialog and the File button ---

    def test_the_source_dialog_shows_the_layer_and_returns_the_choice(self):
        layer = FakeLayer(
            "zones", ["name", "id"], [point_feature(fid, 1, 1, "n", fid) for fid in range(1, 6)],
            kind="polygon", selected=[2, 3],
        )
        self.host.iface.active_layer = layer
        seen = {}

        def look(dialog):
            seen["title"] = dialog.windowTitle()
            seen["info"] = dialog.info_label.text()
            seen["fields"] = [
                dialog.id_field_combo.itemText(i) for i in range(dialog.id_field_combo.count())
            ]
            seen["id"] = dialog.id_field_combo.currentText()
            seen["selected"] = dialog.selected_only_check.isChecked()
            seen["ok"] = dialog.ok_button.isEnabled()
            dialog.selected_only_check.setChecked(False)
            dialog.id_field_combo.setCurrentIndex(1)

        self.accept_the_dialog_soon(look)
        source = self.host.choose_point_source("Origins from a layer or file", "A note.")
        self.assertEqual(
            {
                "title": "Origins from a layer or file",
                "info": "5 feature(s), 2 selected. A feature that is not a single point gives one point.",
                "fields": ["(auto)", "name", "id"],
                "id": "id",
                "selected": True,
                "ok": True,
            },
            seen,
        )
        self.assertEqual(PointSource(layer, "name", False), source)

    def test_the_source_dialog_without_a_layer_cannot_be_accepted(self):
        dialog = point_sources.PointSourceDialog(self.host, "Stops")
        self.assertFalse(dialog.ok_button.isEnabled())
        self.assertFalse(dialog.selected_only_check.isEnabled())
        self.assertEqual("Choose a layer, or open a file with File...", dialog.info_label.text())
        QTimer.singleShot(50, lambda: QApplication.activeModalWidget().reject())
        self.assertIsNone(self.host.choose_point_source("Stops"))

    def test_the_file_button_lists_the_file_in_the_layer_list(self):
        dialog = point_sources.PointSourceDialog(self.host, "Stops")
        layer = FakeLayer("stops.gpkg", ["id"], [point_feature(1, 1, 1, "a")])
        button = [
            child for child in dialog.findChildren(QPushButton) if child.text() == "File..."
        ][0]
        with mock.patch.object(self.host, "choose_points_file", return_value=layer) as choose:
            button.click()
        choose.assert_called_once_with()
        self.assertIs(layer, dialog.layer_combo.currentLayer())
        self.assertEqual([layer], dialog.layer_combo.additionalLayers())
        self.assertIs(layer, dialog.layer_combo.netweevil_file_layer)
        self.assertTrue(dialog.ok_button.isEnabled())
        self.assertEqual("1 feature(s).", dialog.info_label.text())
        self.assertEqual(PointSource(layer, "id", False), dialog.source())

    def test_a_file_that_the_list_refuses_is_said(self):
        dialog = point_sources.PointSourceDialog(self.host, "Lines")
        dialog.layer_combo.setLayer = lambda layer: None
        layer = FakeLayer("points")
        self.assertFalse(self.host.show_file_layer(dialog.layer_combo, layer))
        self.assertEqual(
            ["'points' cannot be used here: its geometry type does not fit this input."],
            self.host.alerts,
        )

    def test_the_file_dialog_offers_what_ogr_reads_and_remembers_the_folder(self):
        registry = mock.MagicMock()
        registry.fileVectorFilters.return_value = "All files (*);;GeoPackage (*.gpkg)"
        path = self.folder / "stops.gpkg"
        opened = FakeLayer("stops")
        with mock.patch.object(
            point_sources.QgsProviderRegistry, "instance", return_value=registry
        ), mock.patch.object(
            point_sources.QFileDialog, "getOpenFileName", return_value=(str(path), "")
        ) as ask, mock.patch.object(
            self.host, "open_points_file", return_value=opened
        ) as open_file:
            self.assertIs(opened, self.host.choose_points_file())
        self.assertEqual("All files (*);;GeoPackage (*.gpkg)", ask.call_args.args[3])
        open_file.assert_called_once_with(str(path))
        from qgis.PyQt.QtCore import QSettings

        self.assertEqual(str(self.folder), QSettings().value("netweevil_qgis/points_file_dir"))
        with mock.patch.object(point_sources.QFileDialog, "getOpenFileName", return_value=("", "")):
            self.assertIsNone(self.host.choose_points_file())

    # --- CSV files ---

    def csv(self, name, text):
        path = self.folder / name
        path.write_text(text, encoding="utf-8")
        return path

    def test_a_csv_file_with_lon_and_lat_becomes_a_layer_in_wgs84(self):
        path = self.csv("shops.csv", "id,name & co,lon,lat\na,Shop A,6.5,53.2\nb,Shop B,x,53.3\n")
        layer = self.host.open_points_file(path)
        self.assertEqual([], self.host.alerts)
        self.assertEqual("memory", layer.provider)
        self.assertEqual("shops", layer.name())
        self.assertEqual(["id", "name & co", "lon", "lat"], layer.field_names)
        self.assertEqual(FakeCrs("EPSG:4326"), layer.crs())
        loaded = self.host.read_layer_points(layer, "(auto)")
        self.assertEqual([("a", 6.5, 53.2)], [(p.raw_id, p.lon, p.lat) for p in loaded.points])
        # The row with text for a number.
        self.assertEqual(1, loaded.skipped)
        self.assertFalse(loaded.no_crs)

    def test_a_csv_file_with_x_and_y_in_degrees_is_read_as_lon_lat_and_says_so(self):
        layer = self.host.open_points_file(self.csv("points.csv", "id;x;y\na;6,5;53,2\n"))
        self.assertEqual(FakeCrs("EPSG:4326"), layer.crs())
        loaded = self.host.read_layer_points(layer)
        self.assertEqual([(6.5, 53.2)], [(p.lon, p.lat) for p in loaded.points])
        self.assertTrue(loaded.no_crs)

    def test_a_csv_file_with_projected_coordinates_asks_for_the_crs(self):
        path = self.csv("points.csv", "id,x,y\na,230000,5900000\n")
        answers = iter([("nonsense", True), ("EPSG:3067", True)])
        with mock.patch.object(
            point_sources.QInputDialog, "getText", side_effect=lambda *a, **k: next(answers)
        ) as ask:
            layer = self.host.open_points_file(path)
        self.assertEqual(2, ask.call_count)
        self.assertIn("does not name the CRS", ask.call_args_list[0].args[2])
        self.assertEqual("EPSG:", ask.call_args_list[0].kwargs["text"])
        self.assertEqual(["'nonsense' is not a CRS that QGIS knows."], self.host.alerts)
        self.assertEqual(FakeCrs("EPSG:3067"), layer.crs())
        loaded = self.host.read_layer_points(layer)
        self.assertEqual([("EPSG:3067", "EPSG:4326")], FakeTransform.made)
        self.assertEqual([(230001.0, 5900000.0)], [(p.lon, p.lat) for p in loaded.points])
        self.assertFalse(loaded.no_crs)

        with mock.patch.object(point_sources.QInputDialog, "getText", return_value=("", False)):
            self.assertIsNone(self.host.open_points_file(path))

    def test_a_csv_file_with_wkt_keeps_the_kind_of_its_first_row(self):
        path = self.csv(
            "lines.csv",
            "id,wkt\n"
            'a,"LINESTRING(1 1, 2 2, 3 4)"\n'
            'b,"POINT(5 5)"\n'
            'c,"LINESTRING EMPTY"\n'
            'd,"MULTILINESTRING((0 0, 1 0),(5 5, 6 7))"\n',
        )
        layer = self.host.open_points_file(path)
        self.assertTrue(layer.uri.startswith("LineString?crs=EPSG:4326&field=id:string(0)"))
        self.assertEqual(2, layer.featureCount())
        lines = self.host.read_layer_lines(layer, "id")
        self.assertEqual(
            [("a", (1.0, 1.0), (3.0, 4.0)), ("d", (0.0, 0.0), (6.0, 7.0))],
            [(line.raw_id, line.start, line.end) for line in lines.points],
        )
        # The point and the empty line gave no feature.
        self.assertEqual(2, lines.skipped)
        self.assertTrue(lines.no_crs)

    def test_a_csv_file_without_coordinates_is_refused_with_the_reason(self):
        self.assertIsNone(self.host.open_points_file(self.csv("table.csv", "id,name\n1,a\n")))
        self.assertEqual(1, len(self.host.alerts))
        self.assertIn("Cannot use 'table.csv': 'table.csv' has no coordinate columns", self.host.alerts[0])

    # --- Files that OGR reads ---

    def details(self, name, kind="point", count=5, provider="ogr", uri=None):
        item = mock.MagicMock()
        item.providerKey.return_value = provider
        item.wkbType.return_value = kind
        item.name.return_value = name
        item.featureCount.return_value = count
        item.uri.return_value = uri or "/data/file.gpkg|layername={}".format(name)
        return item

    def open_with_sublayers(self, path, sublayers, **patches):
        registry = mock.MagicMock()
        registry.querySublayers.return_value = sublayers
        with mock.patch.object(point_sources.QgsProviderRegistry, "instance", return_value=registry):
            layer = self.host.open_points_file(path)
        return layer, registry

    def test_a_file_with_one_layer_is_opened_without_a_question(self):
        layer, registry = self.open_with_sublayers(
            "/data/stops.gpkg",
            [self.details("stops"), self.details("notes", kind="null"), self.details("dem", provider="gdal")],
        )
        self.assertEqual(("/data/file.gpkg|layername=stops", "stops", "ogr"), (layer.uri, layer.name(), layer.provider))
        self.assertEqual("/data/stops.gpkg", registry.querySublayers.call_args.args[0])
        self.assertEqual([], self.host.alerts)

    def test_a_file_with_several_layers_asks_which_one(self):
        sublayers = [self.details("stops"), self.details("roads", kind="line", count=-2)]
        with mock.patch.object(
            point_sources.QInputDialog, "getItem", return_value=("roads (Line)", True)
        ) as ask:
            layer, _registry = self.open_with_sublayers("/data/city.gpkg", sublayers)
        self.assertEqual(["stops (Point, 5 feature(s))", "roads (Line)"], ask.call_args.args[3])
        self.assertEqual(("/data/file.gpkg|layername=roads", "city: roads"), (layer.uri, layer.name()))
        with mock.patch.object(point_sources.QInputDialog, "getItem", return_value=("", False)):
            layer, _registry = self.open_with_sublayers("/data/city.gpkg", sublayers)
        self.assertIsNone(layer)
        self.assertEqual([], self.host.alerts)

    def test_a_file_that_qgis_cannot_read_is_refused(self):
        with mock.patch.object(FakeMemoryLayer, "isValid", return_value=False):
            layer, _registry = self.open_with_sublayers("/data/notes.txt.bak", [])
        self.assertIsNone(layer)
        self.assertEqual(
            ["Cannot use 'notes.txt.bak': QGIS cannot read it as a vector layer"], self.host.alerts
        )

    def test_a_file_without_a_crs_and_with_degrees_is_read_as_lon_lat(self):
        with mock.patch.object(FakeMemoryLayer, "crs", return_value=FakeCrs("", valid=False)), \
                mock.patch.object(FakeMemoryLayer, "featureCount", return_value=0):
            layer, _registry = self.open_with_sublayers("/data/old.shp", [self.details("old")])
        self.assertTrue(layer.customProperty(point_sources.NO_CRS_PROPERTY))
        self.assertEqual(FakeCrs("EPSG:4326"), layer.layer_crs)


def service_route(handler, _token):
    send_json(
        handler,
        200,
        {
            "dataset": {"dataset_id": "groningen"},
            "default_profile_id": "car",
            "loaded_profiles": [{"profile_id": "car", "mode": "car"}],
            "loaded_transit_feeds": [],
        },
    )


class DockPointTests(QgisFakesCase):
    """The tabs of the real dock take their points from stand-in layers."""

    def setUp(self):
        super().setUp()
        from netweevil_qgis.dock import NetweevilDock

        self.api = Api()
        self.addCleanup(self.api.stop)
        self.api.routes[("GET", "/v1/service")] = service_route
        self.iface = qgis_stub.Iface()
        self.dock = NetweevilDock(self.iface, mock.MagicMock(name="action"))
        self.addCleanup(self.dock.cleanup)
        self.dock.api_base_url_edit.setText(self.api.url)
        self.dock.workspace_root_edit.setText(str(self.folder))
        self.dock.wgs84 = FakeCrs("EPSG:4326")
        self.dock.service_area_origins_edit.clear()
        self.dock.trip_stops_edit.clear()

    def choose(self, layer, id_field="", selected_only=False):
        """Answer the source dialog of the next call."""
        return mock.patch.object(
            self.dock, "choose_point_source", return_value=PointSource(layer, id_field, selected_only)
        )

    def shops(self):
        return FakeLayer(
            "shops",
            ["id", "service_s", "Earliest_S"],
            [
                point_feature(1, 6.5, 53.2, "a", 300, "9:00"),
                point_feature(2, 6.6, 53.3, "b", None, ""),
                point_feature(3, 6.7, 53.4, "", 60, "NULL"),
            ],
            selected=[1, 3],
        )

    # --- Service area ---

    def test_service_area_origins_from_the_selection_and_from_a_source(self):
        dock = self.dock
        dock.service_area_origins_edit.setPlainText("a,1.000000,2.000000")
        self.iface.active_layer = self.shops()
        dock.add_service_area_origins_from_selected_features()
        self.assertEqual(
            ["a,1.000000,2.000000", "a_2,6.500000,53.200000", "origin_3,6.700000,53.400000"],
            dock.service_area_origins_edit.toPlainText().splitlines(),
        )
        self.assertEqual(
            "Added 2 origin(s) from 'shops'. 1 repeated id(s) got a number at the end.",
            dock.service_area_pick_status_label.text(),
        )
        zones = FakeLayer(
            "zones",
            ["name"],
            [FakeFeature(7, FakeGeometry("polygon", [(0, 0), (2, 0), (2, 2)], surface=(1.5, 0.5)), ["north"])],
            kind="polygon",
        )
        with self.choose(zones, "name") as dialog:
            dock.add_service_area_origins_from_source()
        self.assertEqual("Service-area origins from a layer or file", dialog.call_args.args[0])
        self.assertEqual(
            "north,1.500000,0.500000", dock.service_area_origins_edit.toPlainText().splitlines()[-1]
        )
        self.assertEqual(
            "Added 1 origin(s) from 'zones'. 1 feature(s) that are not single points were "
            "reduced to one point each.",
            dock.service_area_pick_status_label.text(),
        )
        self.assertEqual([], self.iface.alerts())

    def test_the_selection_buttons_say_what_is_missing(self):
        dock = self.dock
        dock.add_service_area_origins_from_selected_features()
        self.iface.active_layer = FakeLayer("empty selection", [], [point_feature(1, 1, 1)])
        dock.add_trip_stops_from_selected_features()
        self.iface.active_layer = FakeLayer(
            "two", [], [point_feature(1, 1, 1), point_feature(2, 2, 2)], selected=[1, 2]
        )
        dock.use_selected_feature_for_target(PickTarget.ORIGIN)
        self.assertEqual(
            [
                "Select a layer with a geometry and one or more features first.",
                "Select one or more features in the active layer for the stops.",
                "Select exactly one feature in the active layer for the start point.",
            ],
            self.iface.alerts(),
        )
        self.assertEqual("", dock.service_area_origins_edit.toPlainText())

    def test_one_hundred_thousand_origins_are_one_update_of_the_list(self):
        dock = self.dock
        layer = FakeLayer(
            "many", ["id"], [point_feature(fid, 6.0 + fid * 1e-6, 53.0, "p{}".format(fid)) for fid in range(100000)]
        )
        changes = []
        dock.service_area_origins_edit.textChanged.connect(lambda: changes.append(1))
        started = time.monotonic()
        with self.choose(layer, "id"):
            dock.add_service_area_origins_from_source()
        elapsed = time.monotonic() - started
        self.assertEqual(100000, dock.service_area_origins_edit.document().blockCount())
        self.assertEqual(1, len(changes))
        self.assertEqual(
            "Added 100000 origin(s) from 'many'.", dock.service_area_pick_status_label.text()
        )
        # A long list is not kept in the settings.
        self.assertEqual("", dock.service_area_origins_setting())
        # Seconds, not minutes. The limit only catches an update for each point.
        self.assertLess(elapsed, 60.0)

    # --- Trip ---

    def test_trip_stops_from_a_source_copy_the_time_fields(self):
        dock = self.dock
        with self.choose(self.shops(), "id") as dialog:
            dock.add_trip_stops_from_source()
        self.assertEqual("Trip stops from a layer or file", dialog.call_args.args[0])
        self.assertEqual(
            [
                "a,6.500000,53.200000,300,9:00",
                "b,6.600000,53.300000",
                "stop_3,6.700000,53.400000,60",
            ],
            dock.trip_stops_edit.toPlainText().splitlines(),
        )
        self.assertEqual("Added 3 stop(s) from 'shops'.", dock.trip_pick_status_label.text())
        stops = dock.build_trip_stops_from_list()
        self.assertEqual(300.0, stops[0]["service_s"])
        self.assertEqual({"earliest_s": 32400.0}, stops[0]["time_window"])

    def test_a_source_with_more_stops_than_a_trip_takes_adds_nothing(self):
        dock = self.dock
        dock.trip_stops_edit.setPlainText("depot,1.000000,2.000000")
        layer = FakeLayer("many", [], [point_feature(fid, 1, 1) for fid in range(1, 5001)])
        with self.choose(layer):
            dock.add_trip_stops_from_source()
        self.assertEqual("depot,1.000000,2.000000", dock.trip_stops_edit.toPlainText())
        self.assertEqual(
            [
                "A trip supports at most 2000 stops. The list has 1 and 'many' has more "
                "than the 1999 that still fit. Nothing was added."
            ],
            self.iface.alerts(),
        )
        # Only as many features as can show that there are too many were read.
        self.assertEqual(2000, layer.requests[0].limit)
        fits = FakeLayer("fits", [], [point_feature(fid, 1, 1) for fid in range(1, 2000)])
        with self.choose(fits):
            dock.add_trip_stops_from_source()
        self.assertEqual(2000, dock.trip_stop_line_count())

    def test_trip_stops_from_the_layer_list(self):
        dock = self.dock
        layer = self.shops()
        dock.trip_layer_combo.setLayer(layer)
        dock.set_combo_by_text(dock.trip_id_field_combo, "id")
        self.assertEqual("service_s", dock.trip_service_field_combo.currentText())
        stops = dock.build_trip_stops_from_layer()
        self.assertEqual(["a", "b", "shops_3"], [stop["point"]["id"] for stop in stops])
        self.assertEqual([300.0, 0.0, 60.0], [stop["service_s"] for stop in stops])
        self.assertEqual(2001, layer.requests[-1].limit)
        dock.trip_layer_combo.setLayer(
            FakeLayer("many", [], [point_feature(fid, 1, 1) for fid in range(1, 2500)])
        )
        with self.assertRaisesRegex(ValueError, "at most 2000 stops; 'many' has 2499"):
            dock.build_trip_stops_from_layer()

    # --- Route and transit ---

    def test_a_route_point_from_the_selected_feature(self):
        dock = self.dock
        self.iface.active_layer = FakeLayer(
            "zones",
            ["name"],
            [FakeFeature(4, FakeGeometry("polygon", [(0, 0), (2, 0), (2, 2)], surface=(1.5, 0.5)), [None])],
            kind="polygon",
            selected=[4],
        )
        dock.use_selected_feature_for_target(PickTarget.DESTINATION)
        self.assertEqual(
            ("destination_4", "1.500000", "0.500000"),
            (dock.destination_id_edit.text(), dock.destination_lon_edit.text(), dock.destination_lat_edit.text()),
        )
        self.assertEqual(
            "Set the end point from the selected feature in 'zones'. 1 feature(s) that are "
            "not single points were reduced to one point each.",
            dock.pick_status_label.text(),
        )

    def test_a_route_point_from_the_first_feature_of_a_source(self):
        dock = self.dock
        layer = self.shops()
        with self.choose(layer, "id") as dialog:
            dock.use_layer_feature_for_target(PickTarget.ORIGIN)
        self.assertEqual("Start point from a layer or file", dialog.call_args.args[0])
        self.assertEqual(("a", "6.500000"), (dock.origin_id_edit.text(), dock.origin_lon_edit.text()))
        self.assertEqual(
            "Set the start point from the first of 3 features in 'shops'.",
            dock.pick_status_label.text(),
        )
        self.assertEqual(1, layer.requests[0].limit)

    def test_both_route_points_from_the_first_and_the_last_feature(self):
        dock = self.dock
        with self.choose(self.shops(), "id"):
            dock.use_layer_for_point_pair(PickTarget.ORIGIN, PickTarget.DESTINATION)
        self.assertEqual(("a", "6.500000", "53.200000"), (
            dock.origin_id_edit.text(), dock.origin_lon_edit.text(), dock.origin_lat_edit.text()))
        self.assertEqual(("destination_3", "6.700000", "53.400000"), (
            dock.destination_id_edit.text(), dock.destination_lon_edit.text(), dock.destination_lat_edit.text()))
        self.assertEqual(
            "Set the start point and the end point from the first and the last of 3 "
            "features in 'shops'.",
            dock.pick_status_label.text(),
        )
        with self.choose(FakeLayer("one", [], [point_feature(1, 1, 1)])):
            dock.use_layer_for_point_pair(PickTarget.ORIGIN, PickTarget.DESTINATION)
        self.assertEqual(
            ["'one' needs two features, or one line, to give the start point and end point."],
            self.iface.alerts(),
        )

    def test_both_transit_points_from_the_ends_of_one_line(self):
        dock = self.dock
        line = FakeLayer(
            "commutes",
            ["id"],
            [
                FakeFeature(1, FakeGeometry("line", [(0, 0), (9, 9)]), ["x"]),
                FakeFeature(2, FakeGeometry("line", [(6.5, 53.2), (6.6, 53.25), (6.7, 53.3)]), ["home-work"]),
            ],
            kind="line",
            selected=[2],
        )
        with self.choose(line, "id", selected_only=True):
            dock.use_layer_for_point_pair(PickTarget.TRANSIT_ORIGIN, PickTarget.TRANSIT_DESTINATION)
        self.assertEqual(("home-work_origin", "6.500000", "53.200000"), (
            dock.transit_origin_id_edit.text(),
            dock.transit_origin_lon_edit.text(),
            dock.transit_origin_lat_edit.text(),
        ))
        self.assertEqual(("home-work_destination", "6.700000", "53.300000"), (
            dock.transit_destination_id_edit.text(),
            dock.transit_destination_lon_edit.text(),
            dock.transit_destination_lat_edit.text(),
        ))
        self.assertEqual(
            "Set the transit origin and the transit destination from the ends of the line "
            "in 'commutes'.",
            dock.transit_pick_status_label.text(),
        )

    # --- OD and matrix ---

    def test_the_file_button_of_a_matrix_source_lists_the_file_and_its_fields(self):
        dock = self.dock
        layer = self.shops()
        button = [
            child
            for child in dock.matrix_origins_layer_row.findChildren(QPushButton)
            if child.text() == "File..."
        ][0]
        with mock.patch.object(dock, "choose_points_file", return_value=layer):
            button.click()
        self.assertIs(layer, dock.matrix_origins_layer_combo.currentLayer())
        self.assertEqual("id", dock.matrix_origins_id_field_combo.currentText())
        self.assertEqual(4, dock.matrix_origins_id_field_combo.count())
        document = dock.load_matrix_source(
            dock.matrix_origins_mode_combo,
            dock.matrix_origins_layer_combo,
            dock.matrix_origins_id_field_combo,
            dock.matrix_origins_selected_only_check,
            dock.matrix_origins_path_edit,
        )
        self.assertEqual(
            [
                {"id": "a", "lon": 6.5, "lat": 53.2},
                {"id": "b", "lon": 6.6, "lat": 53.3},
                {"id": "shops_3", "lon": 6.7, "lat": 53.4},
            ],
            document["points"],
        )
        self.assertEqual({"max_distance_m": 500.0}, document["snap"])

    def test_a_matrix_source_with_polygons_says_that_they_were_reduced(self):
        dock = self.dock
        zones = FakeLayer(
            "zones",
            [],
            [FakeFeature(1, FakeGeometry("polygon", [(0, 0), (2, 0), (2, 2)], surface=(1, 1))), FakeFeature(2, None)],
            kind="polygon",
        )
        document = dock.load_point_set_from_layer(zones, "(auto)", False)
        self.assertEqual([{"id": "zones_1", "lon": 1, "lat": 1}], document["points"])
        self.assertIn(
            "Matrix points from 'zones': 1 feature(s) that are not single points were reduced "
            "to one point each. 1 feature(s) without a usable geometry were skipped.",
            dock.log_output.toPlainText(),
        )
        with self.assertRaisesRegex(ValueError, "choose a layer for the matrix source"):
            dock.load_point_set_from_layer(None, "", False)

    def test_od_pairs_from_the_lines_of_a_layer(self):
        dock = self.dock
        self.assertTrue(dock.od_lines_layer_row.isHidden())
        self.assertFalse(dock.od_pairs_file_row.isHidden())
        dock.set_combo_by_data(dock.od_source_combo, OdSource.LINES)
        self.assertFalse(dock.od_lines_layer_row.isHidden())
        self.assertFalse(dock.od_lines_id_field_combo.isHidden())
        self.assertTrue(dock.od_pairs_file_row.isHidden())
        self.assertTrue(dock.od_pairs_file_label.isHidden())
        with self.assertRaisesRegex(ValueError, "choose a layer for the OD pairs"):
            dock.load_od_lines()
        lines = FakeLayer(
            "desire lines",
            ["id"],
            [
                FakeFeature(1, FakeGeometry("line", [(6.5, 53.2), (6.6, 53.3)]), ["a"]),
                FakeFeature(2, FakeGeometry("line", [(6.6, 53.3), (6.55, 53.25), (6.7, 53.4)]), ["a"]),
                FakeFeature(3, FakeGeometry("point", [(1, 1)]), ["p"]),
                FakeFeature(4, FakeGeometry("line", [(1, 2), (3, 4)]), [None]),
            ],
            kind="line",
        )
        dock.od_lines_layer_combo.setLayer(lines)
        self.assertEqual("id", dock.od_lines_id_field_combo.currentText())
        document = dock.load_od_lines()
        self.assertEqual(
            ["a", "a_2", "desire lines_4"], [pair["pair_id"] for pair in document["pairs"]]
        )
        self.assertEqual(
            {"id": "a_2:target", "lon": 6.7, "lat": 53.4, "z": None},
            document["pairs"][1]["destination"],
        )
        self.assertIn(
            "OD pairs from 'desire lines': 1 feature(s) without a usable geometry were "
            "skipped. 1 repeated id(s) got a number at the end.",
            dock.log_output.toPlainText(),
        )

    # --- Planning and simulation ---

    def test_planning_points_keep_their_extra_fields_and_refuse_a_repeated_id(self):
        dock = self.dock
        layer = self.shops()
        dock.vrp_job_layer_combo.setLayer(layer)
        self.assertEqual("service_s", dock.vrp_service_combo.currentText())
        rows = dock.planning_points(
            layer,
            dock.vrp_job_id_combo,
            False,
            "jobs",
            {"service_s": dock.vrp_service_combo, "delivery": dock.vrp_delivery_combo},
        )
        self.assertEqual(
            [
                {"id": "a", "lon": 6.5, "lat": 53.2, "service_s": "300", "delivery": ""},
                {"id": "b", "lon": 6.6, "lat": 53.3, "service_s": "", "delivery": ""},
                {"id": "shops_3", "lon": 6.7, "lat": 53.4, "service_s": "60", "delivery": ""},
            ],
            rows,
        )
        twice = FakeLayer("twice", ["id"], [point_feature(1, 1, 1, "x"), point_feature(2, 2, 2, "x")])
        dock.vrp_depot_layer_combo.setLayer(twice)
        with self.assertRaisesRegex(ValueError, "the depots have two points with the id 'x'"):
            dock.planning_points(twice, dock.vrp_depot_id_combo, False, "depots")
        with self.assertRaisesRegex(ValueError, "choose a layer for the demand"):
            dock.planning_points(None, dock.la_demand_id_combo, False, "demand")

    def test_simulation_points_use_the_selection_and_the_weight_field(self):
        dock = self.dock
        layer = FakeLayer(
            "homes",
            ["weight"],
            [
                point_feature(1, 6.5, 53.2, 3),
                point_feature(2, 6.6, 53.3, "many"),
                point_feature(3, 6.7, 53.4, -2),
                point_feature(4, 6.8, 53.5, 9),
            ],
            selected=[1, 2, 3],
        )
        self.assertEqual(
            [
                {"lon": 6.5, "lat": 53.2, "weight": 3.0},
                {"lon": 6.6, "lat": 53.3, "weight": 1.0},
                {"lon": 6.7, "lat": 53.4, "weight": 0.0},
            ],
            dock.sim_points_from_layer(layer),
        )
        layer.selected = set()
        self.assertEqual(4, len(dock.sim_points_from_layer(layer)))
        with self.assertRaisesRegex(RuntimeError, "Select a layer with the points first."):
            dock.sim_points_from_layer(None)

    def test_the_layer_lists_take_layers_of_every_geometry_type(self):
        dock = self.dock
        geometry = point_sources.LAYER_FILTER_GEOMETRY
        for combo in [
            dock.matrix_origins_layer_combo,
            dock.matrix_destinations_layer_combo,
            dock.trip_layer_combo,
            dock.vrp_depot_layer_combo,
            dock.vrp_job_layer_combo,
            dock.la_demand_layer_combo,
            dock.la_candidate_layer_combo,
        ]:
            self.assertEqual(geometry, combo.filters)
            buttons = [
                child.text() for child in combo.parentWidget().findChildren(QPushButton)
            ]
            self.assertEqual(["File..."], buttons)
        from netweevil_qgis.compat import LAYER_FILTER_LINE

        self.assertEqual(LAYER_FILTER_LINE, dock.od_lines_layer_combo.filters)
        # The simulation lists follow their source: polygons or points.
        dock.set_combo_by_data(dock.sim_origin_source_combo, "point_layer")
        self.assertEqual(geometry, dock.sim_origin_layer_combo.filters)
        self.assertTrue(dock.sim_origin_layer_combo.parentWidget().isEnabled())
        dock.set_combo_by_data(dock.sim_origin_source_combo, "dataset_bounds")
        self.assertFalse(dock.sim_origin_layer_combo.parentWidget().isEnabled())


if __name__ == "__main__":
    unittest.main()
