"""Requests and result rows of the QGIS planning tabs (no QGIS needed)."""

import importlib.util
import unittest
from pathlib import Path

MODULE = Path(__file__).resolve().parents[1] / "qgis_plugin" / "netweevil_qgis" / "planning_model.py"
spec = importlib.util.spec_from_file_location("planning_model", MODULE)
model = importlib.util.module_from_spec(spec)
spec.loader.exec_module(model)

DEPOTS = [{"id": "hub", "lon": 6.5665, "lat": 53.2194}]
JOBS = [
    {"id": "a", "lon": 6.55, "lat": 53.21, "delivery": "3", "service_s": "", "earliest_s": "9:00", "latest_s": "10:30"},
    {"id": "b", "lon": 6.58, "lat": 53.22, "delivery": "", "service_s": "120", "earliest_s": "", "latest_s": ""},
]
FORM = {"plan_id": "p1", "type_id": "van", "count": 2, "capacity": "8", "shift_start": "8:00", "shift_end": "17:00",
        "objective": "time", "time_limit_s": "5", "default_service_s": "60", "geometry": True, "profile_id": "car"}


class VrpRequest(unittest.TestCase):
    def test_form_becomes_an_async_request(self):
        body = model.vrp_request(FORM, DEPOTS, JOBS)
        self.assertTrue(body["async"])
        request = body["request"]
        self.assertEqual(request["fleet"]["vehicle_types"], [{
            "type_id": "van", "count": 2, "depot": "hub", "profile_id": "car", "capacity": [8.0],
            "shift": {"earliest_s": 28800.0, "latest_s": 61200.0}}])
        self.assertEqual(request["jobs"][0], {
            "id": "a", "lon": 6.55, "lat": 53.21, "delivery": [3.0], "service_s": 60.0,
            "time_windows": [{"earliest_s": 32400.0, "latest_s": 37800.0}]})
        self.assertEqual(request["jobs"][1], {"id": "b", "lon": 6.58, "lat": 53.22, "delivery": [1.0], "service_s": 120.0})
        self.assertEqual(request["options"], {"time_limit_s": 5.0})

    def test_advanced_json_merges_objects_and_replaces_lists(self):
        advanced = model.parse_advanced_json('{"options": {"seed": 7}, "jobs": []}', "Advanced JSON")
        request = model.vrp_request(FORM, DEPOTS, JOBS, advanced)["request"]
        self.assertEqual(request["options"], {"time_limit_s": 5.0, "seed": 7})
        self.assertEqual(request["jobs"], [])
        with self.assertRaisesRegex(ValueError, "not valid JSON"):
            model.parse_advanced_json("{", "Advanced JSON")
        with self.assertRaisesRegex(ValueError, "JSON object"):
            model.parse_advanced_json("[1]", "Advanced JSON")

    def test_bad_values_are_named(self):
        with self.assertRaisesRegex(ValueError, "shift ends before"):
            model.vrp_request(dict(FORM, shift_end="7:00"), DEPOTS, JOBS)
        with self.assertRaisesRegex(ValueError, "no points"):
            model.vrp_request(FORM, [], JOBS)
        with self.assertRaisesRegex(ValueError, "closes before"):
            model.vrp_request(FORM, DEPOTS, [dict(JOBS[0], latest_s="8:00")])


class VrpLayers(unittest.TestCase):
    def test_routes_stops_and_unassigned(self):
        stop = lambda kind, sid, lon: {"type": kind, "id": sid, "location": [lon, 53.2], "load": [2.0]}
        response = {"result": {
            "summary": {"routes": 2, "distance_m": 2500.0, "duration_s": 600.0, "unassigned": 1},
            "routes": [
                {"vehicle": "van-1", "distance_m": 1500.0, "delivery": [3.0],
                 "geometry": [[6.5, 53.2], [6.51, 53.2], [6.52, 53.2]],
                 "stops": [stop("start", "hub", 6.5), stop("job", "a", 6.51), stop("job", "b", 6.52), stop("end", "hub", 6.5)]},
                {"vehicle": "van-2", "stops": [stop("start", "hub", 6.5), stop("job", "c", 6.49), stop("end", "hub", 6.5)]},
            ],
            "unassigned": [{"id": "z", "type": "job", "location": [6.4, 53.1], "reason": "time_window"}],
            "warnings": [],
        }}
        rows = model.vrp_layers(response)
        self.assertEqual([attrs["stops"] for _c, attrs in rows["routes"]], [2, 1])
        self.assertEqual(len(rows["routes"][1][0]), 3)  # straight line through the stops
        self.assertEqual([attrs["label"] for _c, attrs in rows["stops"]], ["", "1", "2", "", "", "1", ""])
        self.assertEqual(rows["unassigned"][0][1]["reason"], "time window")
        self.assertNotEqual(rows["routes"][0][1]["color"], rows["routes"][1][1]["color"])
        lines = model.vrp_summary_lines(response)
        self.assertIn("2 route(s), 2.5 km, 10 min in total, 1 unassigned.", lines[0])
        self.assertIn("Unassigned, time window: 1", lines)
        for fields, key in [(model.VRP_ROUTE_FIELDS, "routes"), (model.VRP_STOP_FIELDS, "stops"), (model.VRP_UNASSIGNED_FIELDS, "unassigned")]:
            self.assertEqual({n for n, _t in fields}, set(rows[key][0][1]))


DEMAND = [{"id": "d1", "lon": 6.55, "lat": 53.21, "weight": "40"}, {"id": "d2", "lon": 6.58, "lat": 53.22, "weight": ""}]
CANDIDATES = [{"id": "c1", "lon": 6.56, "lat": 53.215, "capacity": "50", "fixed_cost": ""}]
LA_FORM = {"analysis_id": "s1", "problem_type": "minimize_impedance", "facilities": "2", "coverage_s": "300", "share": "0.9",
           "budget": "", "capacitated": True, "cutoff_s": "1800", "direction": "to_facility", "profile_id": "car", "max_lines": 100}


class LocationAllocation(unittest.TestCase):
    def test_request(self):
        body = model.location_allocation_request(LA_FORM, DEMAND, CANDIDATES)
        self.assertEqual(body["exports"], [{"format": "geojson", "max_lines": 100}])
        request = body["request"]
        self.assertEqual(request["demand"]["points"][1]["weight"], 1.0)
        self.assertEqual(request["candidates"]["points"], [{"id": "c1", "lon": 6.56, "lat": 53.215, "capacity": 50.0}])
        self.assertEqual(request["problem"], {"objective": {"type": "minimize_impedance"}, "facilities": 2, "capacitated": True})
        self.assertEqual(request["modes"], [{"type": "street", "name": "street", "profile_id": "car", "cutoff_s": 1800.0}])
        self.assertNotIn("direction", request)

    def test_problem_types(self):
        cover = model.location_allocation_request(dict(LA_FORM, problem_type="maximize_coverage", budget="90"), DEMAND, CANDIDATES)["request"]["problem"]
        self.assertEqual(cover["objective"], {"type": "maximize_coverage", "coverage": {"type": "impedance", "max": 300.0}})
        self.assertEqual(cover["budget"], 90.0)
        fewest = model.location_allocation_request(dict(LA_FORM, problem_type="minimize_facilities", candidates_from_demand=True), DEMAND, [])["request"]
        self.assertEqual(fewest["candidates"], {"type": "demand"})
        self.assertEqual(fewest["problem"], {"objective": {"type": "minimize_facilities", "target": {"type": "coverage", "coverage": {"type": "impedance", "max": 300.0}, "share": 0.9}}})
        with self.assertRaisesRegex(ValueError, "number of sites or a budget"):
            model.location_allocation_request(dict(LA_FORM, facilities=""), DEMAND, CANDIDATES)

    def test_layers(self):
        point = lambda props, lon: {"type": "Feature", "geometry": {"type": "Point", "coordinates": [lon, 53.2]}, "properties": props}
        line = lambda props: {"type": "Feature", "geometry": {"type": "LineString", "coordinates": [[6.5, 53.2], [6.6, 53.2]]}, "properties": props}
        content = {"type": "FeatureCollection", "features": [
            line({"kind": "allocation", "facility": "south", "demand": "d1", "weight": 10.0}),
            point({"kind": "facility", "id": "north", "weight": 40.0}, 6.5),
            point({"kind": "facility", "id": "south", "weight": 10.0, "required": True}, 6.6),
        ]}
        response = {"result": {"candidate_count": 5, "demand_count": 9, "solution": {"status": "optimal", "facilities": [{}, {}],
                    "objective": {"name": "weighted_impedance", "value": 123.0}, "summary": {"total_weight": 50.0, "served_weight": 50.0}}},
                    "exports": [{"format": "geojson", "content": content}]}
        rows = model.location_allocation_layers(response)
        self.assertEqual([(a["site"], a["id"], a["required"]) for _c, a in rows["sites"]], [(1, "north", "no"), (2, "south", "yes")])
        self.assertEqual(rows["allocation"][0][1]["site"], 2)
        self.assertEqual(rows["allocation"][0][1]["color"], rows["sites"][1][1]["color"])
        lines = model.location_allocation_summary_lines(response)
        self.assertEqual(lines[0], "Solution: optimal, 2 site(s) of 5 candidates for 9 demand points.")
        self.assertIn("Demand served: 50 (100.0 %)", lines)
        self.assertEqual(model.location_allocation_layers({"result": {}}), {"sites": [], "allocation": []})


if __name__ == "__main__":
    unittest.main()
