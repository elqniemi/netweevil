"""The QGIS plugin's result reading and layer files (no QGIS needed)."""

import json
import shutil
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "qgis_plugin"))

from netweevil_qgis import result_data as rd  # noqa: E402


def od_response(count=3):
    pairs = []
    for index in range(count):
        pairs.append(
            {
                "pair_id": "p{}".format(index),
                "origin_id": "p{}:source".format(index),
                "destination_id": "p{}:target".format(index),
                "status": "ok" if index else "unreachable",
                "outcome": "reached" if index else "no_path",
                "fallback_used": index == 2,
                "total_distance_m": 100.0 * index,
                "components": {"toll": 1.5} if index == 1 else None,
                "geometry": [[6.5, 53.2], [6.6, 53.2]] if index else None,
                "diagnostics": (
                    [{"code": "no_path", "severity": "error", "message": "no path",
                      "suggested_actions": ["raise the snap distance"]}]
                    if index == 0
                    else []
                ),
            }
        )
    return {
        "service": {"dataset_id": "groningen", "profile_id": "car"},
        "result": {"pairs": pairs, "warnings": ["one pair has no path"]},
    }


def service_area_geojson():
    def feature(origin, limit, kind, band=None):
        return {
            "type": "Feature",
            "geometry": {"type": "Point", "coordinates": [6.5, 53.2]},
            "properties": {
                "origin_id": origin,
                "threshold_limit": limit,
                "threshold_metric": "travel_time_s",
                "band_start_limit": band,
                "geometry_type": kind,
            },
        }

    return {
        "type": "FeatureCollection",
        "features": [
            feature("b", 600, "polygon"),
            feature("a", 600, "polygon"),
            feature("a", 600, "network"),
            feature("a", 1200, "polygon", band=600),
        ],
        "metadata": {"analysis_id": "area 1", "warnings": ["slow"], "origin_count": 2},
    }


class JsonTests(unittest.TestCase):
    DOCUMENTS = [
        '{"type":"FeatureCollection","features":[{"a":1},{"b":[1,2,{"c":null}]}],"metadata":{}}',
        ' \n{ "service" : { "x" : 1 } ,\t"result" : { "pairs" : [ { "a" : [ ] } , { } ] } } \n',
        "[]",
        "{}",
        "[[], {}, [[]], [{}]]",
        '[1, -2.5e3, true, false, null, "text", "\\u00e9\\n\\"q\\"", "ü"]',
        '"only a string"',
        "42",
        " null ",
        '{"a": {"b": {"c": {"d": {"e": [1, [2, [3, [4, {"f": "deep"}]]]]}}}}}',
        '{"dup": 1, "dup": 2}',
        '{"": [{"": {"": []}}]}',
        "[1e400, Infinity, -Infinity]",
    ]
    BROKEN = [
        "",
        "   ",
        "{",
        "[",
        '{"a"}',
        '{"a": }',
        '{"a": 1,}',
        "{a: 1}",
        "[1,]",
        "[1 2]",
        '{"a": 1 "b": 2}',
        '{"a": [1, 2}',
        "[1, 2] x",
        '{"a": 1}{"b": 2}',
        '{"features": [{"a": 1}, ]}',
        "nul",
    ]

    def test_steps_give_what_json_loads_gives(self):
        for text in self.DOCUMENTS:
            with self.subTest(text=text):
                self.assertEqual(json.loads(text), rd.loads_in_steps(text))
        document = od_response(50)
        for indent in (None, 2):
            text = json.dumps(document, indent=indent)
            self.assertEqual(document, rd.loads_in_steps(text))

    def test_broken_text_is_a_value_error_like_json_loads(self):
        for text in self.BROKEN:
            with self.subTest(text=text):
                with self.assertRaises(ValueError):
                    json.loads(text)
                with self.assertRaises(ValueError):
                    rd.loads_in_steps(text)

    def test_a_large_text_is_parsed_in_steps_and_can_be_stopped(self):
        text = json.dumps({"result": {"cells": [{"n": n} for n in range(5000)]}})
        calls = []
        with mock.patch.object(rd, "STEP_PARSE_CHARS", 100):
            parsed = rd.loads(text, lambda: calls.append(1))
        self.assertEqual(json.loads(text), parsed)
        self.assertEqual(4, len(calls))
        self.assertEqual(json.loads(text), rd.loads(text, lambda: calls.append(1)))
        self.assertEqual(4, len(calls), "a small text is one json.loads call")

        def stop():
            raise KeyboardInterrupt

        with self.assertRaises(KeyboardInterrupt):
            rd.loads_in_steps(text, stop)


class FileTests(unittest.TestCase):
    def setUp(self):
        self.folder = Path(tempfile.mkdtemp(prefix="nw-result-"))
        self.addCleanup(shutil.rmtree, str(self.folder), True)

    def test_write_geojson_has_the_bytes_of_json_dumps(self):
        documents = [
            {"type": "FeatureCollection", "features": []},
            {"type": "FeatureCollection", "features": [{"a": "é"}, {"b": [1.5, None]}]},
            service_area_geojson(),
            {"metadata": {"x": 1}, "features": [{"a": 1}], "type": "FeatureCollection"},
            {"type": "FeatureCollection", "features": None},
            {},
        ]
        for index, document in enumerate(documents):
            with self.subTest(index=index):
                path = rd.write_geojson(self.folder / "{}.geojson".format(index), document)
                self.assertEqual(
                    json.dumps(document, separators=(",", ":")),
                    path.read_text(encoding="utf-8"),
                )
        calls = []
        many = {"type": "FeatureCollection", "features": [{"n": n} for n in range(3000)]}
        path = rd.write_geojson(self.folder / "many.geojson", many, lambda: calls.append(1))
        self.assertEqual(many, json.loads(path.read_text()))
        self.assertEqual(2, len(calls))

    def test_a_counted_service_area_has_its_reach_counts(self):
        def band(count, kind):
            return {
                "type": "Feature",
                "geometry": {"type": "Point", "coordinates": [6.5, 53.2]},
                "properties": {
                    "origin_id": None,
                    "facilities_reachable": count,
                    "threshold_limit": 600,
                    "threshold_metric": "travel_time_s",
                    "band_start_limit": None,
                    "geometry_type": kind,
                },
            }

        document = {
            "type": "FeatureCollection",
            "features": [band(2, "polygon"), band(1, "polygon"), band(3, "polygon"), band(1, "network")],
            "metadata": {"analysis_id": "count"},
        }
        layers = rd.service_area_layers(document, "count", self.folder / "temp").layers
        self.assertEqual(
            [("polygon", [], [1, 2, 3]), ("network", [], [1])],
            [(layer.geometry_type, layer.origin_ids, layer.reach_counts) for layer in layers],
        )
        # A result of another mode has no counts.
        layers = rd.service_area_layers(service_area_geojson(), "area", self.folder / "temp").layers
        self.assertEqual([[], [], []], [layer.reach_counts for layer in layers])

    def test_write_geojson_makes_a_missing_folder(self):
        path = self.folder / "gone" / "layers" / "a.geojson"
        rd.write_geojson(path, {"type": "FeatureCollection", "features": []})
        self.assertEqual({"type": "FeatureCollection", "features": []}, json.loads(path.read_text()))

    def test_layer_file_path(self):
        self.assertEqual(
            self.folder / "area_1_polygon_600.geojson",
            rd.layer_file_path(self.folder, "area 1/polygon 600"),
        )
        self.assertEqual(
            self.folder / "netweevil_layer.geojson", rd.layer_file_path(self.folder, "//")
        )

    def write(self, name, document):
        path = self.folder / name
        text = document if isinstance(document, str) else json.dumps(document)
        path.write_text(text, encoding="utf-8")
        return path

    def prepare(self, kind, path, content_type="application/json", check=None):
        return rd.prepare_analysis_result(
            kind, path, content_type, "layer name", self.folder / "temp", check
        )

    def setUpTemp(self):
        (self.folder / "temp").mkdir(exist_ok=True)

    def test_a_json_od_result_becomes_one_layer_file(self):
        self.setUpTemp()
        saved = self.write("od.json", od_response())
        prepared = self.prepare("od", saved)
        self.assertEqual(saved, prepared.saved_path)
        self.assertEqual(self.folder / "temp" / "layer_name.geojson", prepared.layer_path)
        self.assertIsNone(prepared.document)
        self.assertIsNone(prepared.service_area)
        collection = json.loads(prepared.layer_path.read_text())
        self.assertEqual(3, len(collection["features"]))
        first, second = collection["features"][:2]
        self.assertIsNone(first["geometry"])
        self.assertEqual("LineString", second["geometry"]["type"])
        self.assertEqual("groningen", second["properties"]["dataset_id"])
        self.assertEqual('{"toll": 1.5}', second["properties"]["components_json"])
        self.assertEqual("{}", first["properties"]["components_json"])
        self.assertEqual(
            [
                (rd.WARNING, "od warning: one pair has no path"),
                (
                    rd.INFO,
                    "od summary: statuses={'unreachable': 1, 'ok': 2} "
                    "outcomes={'no_path': 1, 'reached': 2} fallback_items=1.",
                ),
                (rd.CRITICAL, "od item p0 diagnostic [no_path]: no path"),
                (rd.WARNING, "od item p0 next action: raise the snap distance"),
            ],
            prepared.messages,
        )

    def test_a_geojson_result_is_loaded_from_the_saved_file(self):
        self.setUpTemp()
        collection = {
            "type": "FeatureCollection",
            "features": [
                {"type": "Feature", "geometry": None,
                 "properties": {"status": "ok", "outcome": "reached", "fallback_used": True}}
            ],
            "metadata": {"warnings": ["w"], "cells": 1, "empty": ""},
        }
        saved = self.write("matrix.geojson", collection)
        prepared = self.prepare("matrix", saved, "application/geo+json")
        self.assertEqual(saved, prepared.layer_path)
        self.assertEqual(
            [
                (rd.WARNING, "matrix warning: w"),
                (
                    rd.INFO,
                    "matrix summary: statuses={'ok': 1} outcomes={'reached': 1} "
                    "fallback_items=1.",
                ),
                (rd.INFO, "matrix summary: cells=1."),
            ],
            prepared.messages,
        )
        # The suffix decides too: an answer saved as .geojson is GeoJSON.
        self.assertEqual(saved, self.prepare("matrix", saved).layer_path)

    def test_geojson_that_cannot_be_parsed_is_still_loaded(self):
        self.setUpTemp()
        saved = self.write("od.geojson", '{"type": "FeatureCollection", "features": [')
        prepared = self.prepare("od", saved, "application/geo+json")
        self.assertEqual(saved, prepared.layer_path)
        self.assertEqual(1, len(prepared.messages))
        level, text = prepared.messages[0]
        self.assertEqual(rd.WARNING, level)
        self.assertTrue(
            text.startswith(
                "Failed to parse GeoJSON response for logging; loading the raw layer instead: "
            )
        )

    def test_json_that_cannot_be_parsed_is_an_error(self):
        self.setUpTemp()
        for text in ('{"result": ', "[1, 2]"):
            saved = self.write("od.json", text)
            with self.assertRaises(rd.ResultError) as raised:
                self.prepare("od", saved)
            self.assertTrue(
                str(raised.exception).startswith("Failed to parse API JSON response: ")
            )

    def test_route_transit_and_trip_results_go_to_the_dock_as_documents(self):
        self.setUpTemp()
        document = {"service": {}, "result": {"route_id": "r1", "warnings": ["w"]}}
        saved = self.write("route.json", document)
        for kind in ("route", "transit_route", "trip"):
            prepared = self.prepare(kind, saved)
            self.assertEqual(document, prepared.document)
            self.assertEqual([], prepared.messages)
            self.assertIsNone(prepared.layer_path)

    def test_a_result_without_geometry_is_saved_only(self):
        self.setUpTemp()
        saved = self.write("matrix.json", {"service": {}, "result": {"summary": {}}})
        prepared = self.prepare("matrix", saved)
        self.assertIsNone(prepared.layer_path)
        self.assertEqual(
            [(rd.WARNING,
              "Response saved, but no spatial geometry could be built from the API result.")],
            prepared.messages,
        )

    def test_service_area_layers_by_threshold_and_geometry_type(self):
        self.setUpTemp()
        saved = self.write("area.geojson", service_area_geojson())
        prepared = self.prepare("service_area", saved, "application/geo+json")
        self.assertIsNone(prepared.layer_path)
        area = prepared.service_area
        self.assertEqual("area 1", area.analysis_id)
        self.assertEqual(
            [
                ("polygon travel_time_s 600", "polygon", 0, 2, ["a", "b"], False),
                ("network travel_time_s 600", "network", 1, 1, ["a"], False),
                ("polygon travel_time_s 600-1200", "polygon", 2, 1, ["a"], True),
            ],
            [
                (layer.name, layer.geometry_type, layer.threshold_index,
                 layer.feature_count, layer.origin_ids, layer.ring_band)
                for layer in area.layers
            ],
        )
        self.assertEqual(
            self.folder / "temp" / "area_1_polygon_travel_time_s_600.geojson",
            area.layers[0].path,
        )
        self.assertEqual(
            ["b", "a"],
            [f["properties"]["origin_id"]
             for f in json.loads(area.layers[0].path.read_text())["features"]],
        )
        self.assertIn((rd.WARNING, "service_area warning: slow"), prepared.messages)

        # The JSON form of the same result gives the same layers.
        response = {
            "service": {"dataset_id": "groningen"},
            "result": {
                "analysis_id": "area 1",
                "outcome": "ok",
                "features": [
                    dict(f["properties"], geometry=f["geometry"])
                    for f in service_area_geojson()["features"]
                ],
            },
        }
        from_json = self.prepare("service_area", self.write("area.json", response))
        self.assertEqual(
            [layer.name for layer in area.layers],
            [layer.name for layer in from_json.service_area.layers],
        )
        self.assertEqual(
            (
                rd.INFO,
                "service_area outcome=ok processed_origins=0 skipped_origins=0 "
                "fallback_origins=0 features=4.",
            ),
            from_json.messages[0],
        )
        empty = self.prepare(
            "service_area",
            self.write("empty.geojson", {"type": "FeatureCollection", "features": []}),
            "application/geo+json",
        )
        self.assertEqual([], empty.service_area.layers)

    def test_a_very_large_service_area_is_not_parsed(self):
        self.setUpTemp()
        with mock.patch.object(rd, "SERVICE_AREA_DIRECT_LOAD_BYTES", 10):
            saved = self.write("area.geojson", service_area_geojson())
            direct = self.prepare("service_area", saved, "application/geo+json")
            self.assertEqual(saved, direct.layer_path)
            self.assertIn("loading it directly", direct.messages[0][1])
            skipped = self.prepare("service_area", self.write("area.json", {"result": {}}))
            self.assertIsNone(skipped.layer_path)
            self.assertIsNone(skipped.service_area)
            self.assertIn("skipped automatic layer conversion", skipped.messages[0][1])
            # Other kinds have no such limit.
            self.assertIsNotNone(
                self.prepare("od", self.write("od.json", od_response())).layer_path
            )

    def test_a_cancel_stops_the_work(self):
        self.setUpTemp()
        saved = self.write("od.json", od_response(3000))

        class Stop(Exception):
            pass

        def check():
            raise Stop()

        with mock.patch.object(rd, "STEP_PARSE_CHARS", 100):
            with self.assertRaises(Stop):
                self.prepare("od", saved, check=check)
        with self.assertRaises(Stop):
            self.prepare("od", saved, check=check)  # Stops while it writes the layer file.


class MessageTests(unittest.TestCase):
    def test_route_and_transit_lines(self):
        route = {
            "result": {
                "outcome": "reached",
                "fallback_used": True,
                "violations": [{"violation_type": "turn", "penalty_s": 30.0}],
                "diagnostics": ["plain text", {"code": "c1", "message": "m1"}],
            }
        }
        self.assertEqual(
            [
                (rd.WARNING, "route diagnostic: plain text"),
                (rd.WARNING, "route diagnostic [c1]: m1"),
                (rd.INFO, "route outcome=reached fallback_used=True violations=1."),
                (rd.WARNING, "route violation [turn]: penalty_s=30.0"),
            ],
            rd.analysis_messages("route", route),
        )
        transit = {"result": {"outcome": "ok", "legs": [1, 2],
                              "summary": {"boarding_count": 1, "total_travel_time_s": 900}}}
        self.assertEqual(
            [(rd.INFO, "transit_route outcome=ok legs=2 boardings=1 total_time_s=900.")],
            rd.analysis_messages("transit_route", transit),
        )
        self.assertEqual([], rd.analysis_messages("trip", {"result": {"trip_id": "t"}}))
        self.assertEqual([], rd.analysis_messages("matrix", {"result": {}}))

    def test_geojson_route_line(self):
        collection = {"features": [{"properties": {"outcome": "reached", "violation_count": 2}}]}
        self.assertEqual(
            [(rd.INFO, "route outcome=reached fallback_used=False violations=2.")],
            rd.geojson_messages("route", collection),
        )

    def test_long_message_lists_are_cut_with_a_note(self):
        messages = [(rd.INFO, "line {}".format(n)) for n in range(rd.MAX_MESSAGES + 7)]
        limited = rd.limit_messages(messages, Path("runs/od.json"))
        self.assertEqual(rd.MAX_MESSAGES + 1, len(limited))
        self.assertEqual(messages[: rd.MAX_MESSAGES], limited[:-1])
        self.assertEqual(
            (
                rd.WARNING,
                "7 more message(s) are not shown. The saved response has them all: "
                + str(Path("runs/od.json")),
            ),
            limited[-1],
        )
        short = messages[:3]
        self.assertIs(short, rd.limit_messages(short))

    def test_threshold_labels_and_small_helpers(self):
        label = rd.service_area_threshold_label
        self.assertEqual("t1", label({"threshold_id": "t1", "threshold_limit": 5}))
        self.assertEqual("threshold", label({}))
        self.assertEqual("distance_m 500", label({"threshold_limit": 500, "threshold_metric": "distance_m"}))
        self.assertEqual("threshold 0-5", label({"threshold_limit": 5, "band_start_limit": 0}))
        self.assertEqual("", rd.json_text(None))
        self.assertEqual('{"a": 1, "b": 2}', rd.json_text({"b": 2, "a": 1}))
        self.assertIsNone(rd.item_geometry([]))
        self.assertEqual(
            {"type": "LineString", "coordinates": [[1, 2], [3, 4]]},
            rd.item_geometry([[1, 2], [3, 4]]),
        )
        route = rd.analysis_json_to_geojson(
            "route", {"service": {}, "result": {"route_id": "r", "geometry": [[1, 2], [3, 4]]}}
        )
        self.assertEqual("r", route["features"][0]["properties"]["route_id"])
        self.assertIsNone(rd.analysis_json_to_geojson("route", {"result": {}}))


if __name__ == "__main__":
    unittest.main()
