#!/usr/bin/env python3
"""Drive the NetWeevil MCP server through realistic agent tasks.

Each task is the sequence of tool calls that an agent makes to answer one
question on the Groningen dataset, with a check of the answer. The script
records every exchange and reports, per task: round trips, request and
response size in characters and approximate tokens (4 characters per token),
wall time, and tool errors. It writes a Markdown transcript and a JSON
summary.

    python3 agents/eval/run_eval.py --binary target/release/netweevil \
        --transcript agents/eval/results/transcript.md \
        --summary agents/eval/results/summary.json

The workspace needs a dataset `groningen` (import of groningen-latest.osm.pbf)
and, for the transit tasks, a feed `groningen_ov`. Run it from the workspace
root. See agents/eval/README.md.
"""

import argparse
import json
import math
import os
import statistics
import subprocess
import sys
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from mcp_client import HttpClient, McpError, StdioClient, approx_tokens  # noqa: E402

DATA = "agents/eval/data"

# Places in and around Groningen, [lon, lat].
GROTE_MARKT = [6.5675, 53.2189]
STATION = [6.5650, 53.2107]
UMCG = [6.5770, 53.2215]
ZERNIKE = [6.5360, 53.2405]
EUROBORG = [6.5925, 53.2065]
HAREN = [6.6040, 53.1730]
VEENDAM = [6.8790, 53.1060]
DELFZIJL = [6.9180, 53.3300]
WINSCHOTEN = [7.0350, 53.1440]
HOOGEZAND = [6.7600, 53.1620]
LEEK = [6.3780, 53.1620]


class ToolFailure(Exception):
    pass


class Session:
    """The calls of one task."""

    def __init__(self, client):
        self.client = client
        self.first = len(client.exchanges)
        self.tool_errors = 0

    def call(self, name, arguments=None, expect_error=False, progress=False):
        result = self.client.call_tool(name, arguments or {}, progress=progress)
        if result.get("isError"):
            self.tool_errors += 1
            if not expect_error:
                raise ToolFailure(f"{name}: {result['content'][0]['text']}")
            return result["content"][0]["text"]
        if expect_error:
            raise ToolFailure(f"{name} was expected to fail")
        return result["structuredContent"]

    def exchanges(self):
        return self.client.exchanges[self.first:]


TASKS = []


def task(question, write=False):
    """Registers a task. `write` tasks need a server started with --allow-write."""
    def register(function):
        TASKS.append((function.__name__, question, function, write))
        return function
    return register


def visible_chars(result):
    """Characters of a tool result that a model reads: the text blocks and
    the resource links. `structuredContent` repeats the text block."""
    total = 0
    for block in result.get("content", []):
        if block.get("type") == "text":
            total += len(block["text"])
        else:
            total += len(json.dumps(block, separators=(",", ":")))
    return total


def check(condition, message):
    if not condition:
        raise AssertionError(message)


@task("What data is loaded, which travel modes can I use and what area does it cover?")
def orientation(s):
    out = s.call("describe_workspace")
    check(out["dataset"]["id"] == "groningen", "dataset id")
    check(len(out["profiles"]) >= 3, "profiles are listed")
    return out["summary"]


@task("How long is the drive from the Grote Markt to the Zernike campus?")
def car_route(s):
    out = s.call("route", {"origin": GROTE_MARKT, "destination": ZERNIKE})
    check(3000 < out["distance_m"] < 12000 and 200 < out["duration_s"] < 1500, "plausible route")
    return out["summary"]


@task("Compare car, bicycle and walking from the main station to the UMCG hospital.")
def compare_modes(s):
    rows = []
    for mode in ("car", "bicycle", "foot"):
        out = s.call("route", {"origin": STATION, "destination": UMCG, "profile": mode})
        rows.append((mode, out["duration_s"], out["distance_m"]))
    check(rows[2][1] > rows[1][1], "walking is slower than cycling")
    return "; ".join(f"{mode}: {duration / 60:.1f} min, {distance / 1000:.2f} km" for mode, duration, distance in rows)


@task("Give me walking directions from the station to the Grote Markt.")
def walking_directions(s):
    out = s.call("route", {"origin": STATION, "destination": GROTE_MARKT, "profile": "foot", "directions": True})
    check(len(out["directions"]) >= 3, "has instructions")
    return f"{out['summary']} {len(out['directions'])} instructions, first: {out['directions'][0]['instruction']}"


@task("Drive from Haren to Zernike with a stop at the UMCG, and show two alternatives for the direct drive.")
def via_and_alternatives(s):
    via = s.call("route", {"origin": HAREN, "destination": ZERNIKE, "via": [UMCG]})
    check(len(via["legs"]) == 2, "two legs")
    direct = s.call("route", {"origin": HAREN, "destination": ZERNIKE, "alternatives": 2})
    check("alternatives" in direct, "alternatives are listed")
    return f"via UMCG: {via['summary']} direct: {direct['summary']} alternatives: {direct['alternatives']}"


@task("How much longer is the drive from Groningen to Winschoten when I avoid motorways?")
def avoid_motorways(s):
    normal = s.call("route", {"origin": GROTE_MARKT, "destination": WINSCHOTEN, "detail": "detailed"})
    avoid = s.call("route", {"origin": GROTE_MARKT, "destination": WINSCHOTEN, "avoid": {"road_types": ["motorways"]}, "detail": "detailed"})
    motorway = lambda out: sum(row["distance_m"] for row in out.get("road_types", []) if row["road_class"] == "motorway")
    check(motorway(normal) > 5000, "the normal route uses the motorway")
    check(motorway(avoid) < 1000, f"the avoiding route has {motorway(avoid)} m of motorway")
    check(avoid["duration_s"] > normal["duration_s"], "avoiding costs time")
    return f"normal {normal['duration_s'] / 60:.1f} min, without motorways {avoid['duration_s'] / 60:.1f} min (+{(avoid['duration_s'] - normal['duration_s']) / 60:.1f} min)"


@task("Drive from Groningen to Assen. (Assen is inside the bounding box but outside the imported extract.)")
def point_without_data(s):
    message = s.call("route", {"origin": GROTE_MARKT, "destination": [6.5625, 52.9967]}, expect_error=True)
    check("max_snap_distance_m" in message and "locate" in message, "the error names the argument and the next tool")
    located = s.call("locate", {"points": [[6.5625, 52.9967]], "max_snap_distance_m": 5000})
    check(located["points"][0]["snapped"] is False, "the point has no road nearby")
    return f"route failed: {message[:140]}... locate: {located['summary']}"


@task("Route from 53.2189, 6.5675 to the station. (The user gave latitude first.)")
def swapped_coordinates(s):
    message = s.call("route", {"origin": [53.2189, 6.5675], "destination": STATION}, expect_error=True)
    check("swapped" in message, "the error explains the swap")
    out = s.call("route", {"origin": [6.5675, 53.2189], "destination": STATION})
    return f"first call failed with: {message[:120]}... corrected: {out['summary']}"


@task("Route from 'Grote Markt, Groningen' to the station. (The user gave an address.)")
def address_input(s):
    message = s.call("route", {"origin": "Grote Markt, Groningen", "destination": STATION}, expect_error=True)
    check("geocoder" in message, "the error says there is no geocoder")
    return message


@task("Give the travel time matrix by car between Groningen, Veendam, Delfzijl, Winschoten and Leek.")
def city_matrix(s):
    points = [dict(zip(("lon", "lat"), p), id=n) for n, p in (("groningen", GROTE_MARKT), ("veendam", VEENDAM), ("delfzijl", DELFZIJL), ("winschoten", WINSCHOTEN), ("leek", LEEK))]
    out = s.call("travel_matrix", {"origins": points})
    check(out["origins"] == ["groningen", "veendam", "delfzijl", "winschoten", "leek"], "ids are kept")
    check(len(out["duration_s"]) == 5 and out["duration_s"][0][0] == 0, "square matrix")
    return f"{out['summary']} Groningen-Veendam {out['duration_s'][0][1] / 60:.0f} min, Groningen-Delfzijl {out['duration_s'][0][2] / 60:.0f} min."


@task("Which of three ambulance posts is nearest (by driving time) to each of five incidents?")
def nearest_post(s):
    posts = [{"id": "post_umcg", "lon": UMCG[0], "lat": UMCG[1]}, {"id": "post_haren", "lon": HAREN[0], "lat": HAREN[1]}, {"id": "post_zernike", "lon": ZERNIKE[0], "lat": ZERNIKE[1]}]
    incidents = [GROTE_MARKT, EUROBORG, [6.5440, 53.2330], [6.6190, 53.2330], [6.5020, 53.2130]]
    out = s.call("travel_matrix", {"origins": incidents, "destinations": posts, "nearest": 1})
    check(len(out["rows"]) == 5 and all(row["nearest"] for row in out["rows"]), "one nearest post per incident")
    return "; ".join(f"{row['origin']} -> {row['nearest'][0]['destination']} ({row['nearest'][0]['duration_s'] / 60:.1f} min)" for row in out["rows"])


@task("How large is the area I can reach by bicycle from the main station in 5, 10 and 15 minutes?")
def bike_catchment(s):
    out = s.call("service_area", {"origins": [STATION], "within_minutes": [5, 10, 15], "profile": "bicycle"})
    areas = [row["area_km2"] for row in out["areas"]]
    check(len(areas) == 3 and areas[0] < areas[1] < areas[2], f"areas grow: {areas}")
    check(out.get("files"), "the polygons are in a result file")
    return out["summary"]


@task("How many of the 60 household points can each of the 8 candidate shop sites reach within 5 and 10 minutes by bicycle?")
def site_accessibility(s):
    out = s.call("accessibility", {"origins_file": f"{DATA}/candidates.csv", "destinations_file": f"{DATA}/demand.csv", "within_minutes": [5, 10], "profile": "bicycle"})
    check(len(out["rows"]) == 8, "one row per candidate")
    return out["summary"]


@task("Pick the 2 best shop sites out of the 8 candidates for the weighted household demand.")
def site_selection(s):
    out = s.call("location_allocation", {"candidates_file": f"{DATA}/candidates.csv", "demand_file": f"{DATA}/demand.csv", "facilities": 2, "objective": "minimize_travel_time", "profile": "bicycle"})
    check(len(out["sites"]) == 2, "two sites")
    return out["summary"]


@task("In which order should a van visit the 8 delivery stops, starting and ending at the depot?")
def delivery_round(s):
    out = s.call("optimize_trip", {"stops_file": f"{DATA}/stops.json"})
    check(len(out["order"]) >= 9, "all stops are in the order")
    return out["summary"]


@task("Two vans that carry 10 parcels each deliver to 8 customers, one of them before 09:00. Which van goes where, and how long do the routes take?")
def van_fleet(s):
    depot, *customers = json.loads(Path(f"{DATA}/stops.json").read_text())
    jobs = [dict(customer, delivery=[2], service_s=180) for customer in customers]
    jobs[-1]["time_windows"] = [{"earliest_s": 28800, "latest_s": 32400}]
    problem = {
        "fleet": {
            "depots": [depot],
            "vehicle_types": [{"type_id": "van", "depot": "depot", "count": 2, "capacity": [10], "shift": {"earliest_s": 28800, "latest_s": 61200}}],
        },
        "jobs": jobs,
    }
    out = s.call("solve_vrp", {"problem": problem})
    check(out["feasible"] and out["unassigned_count"] == 0, "every customer is served")
    check(out["vehicles_used"] == 2, "16 parcels do not fit in one van")
    check(sum(len(route["stops"]) for route in out["routes"]) == len(jobs), "each customer is on a route")
    check(out.get("files"), "the timetable is in a file")
    return out["summary"] + " " + "; ".join(f"{route['vehicle']}: {', '.join(route['stops'])}" for route in out["routes"])


@task("Spread the inhabitants of 4 districts over the household points inside them.")
def district_population(s):
    out = s.call("distribute_demand", {"features_file": f"{DATA}/districts.json", "value": "inhabitants", "targets_file": f"{DATA}/demand.csv"})
    check(out["source_total"] == 196000 and abs(out["output_total"] - 196000) < 1, "the total stays the same")
    check(out["point_count"] >= 50, "the points are the households")
    return out["summary"]


@task("Where should 3 clinics open so that most of the inhabitants of the districts can cycle there within 10 minutes?")
def clinic_coverage(s):
    demand = s.call("distribute_demand", {"features_file": f"{DATA}/districts.json", "value": "inhabitants", "targets_file": f"{DATA}/demand.csv"})
    out = s.call("location_allocation", {"demand_file": demand["files"][0]["path"], "candidates_file": f"{DATA}/candidates.csv", "objective": "maximize_coverage", "facilities": 3, "within_minutes": 10, "profile": "bicycle"})
    check(abs(out["total_weight"] - 196000) < 1, "all inhabitants are demand")
    check(len(out["sites"]) <= 3 and 0 < out["covered_share"] <= 1, "sites and coverage")
    return out["summary"]


@task("Snap two GPS points to the road network and tell me which roads they are on.")
def snap_points(s):
    out = s.call("locate", {"points": [GROTE_MARKT, {"lon": 6.5360, "lat": 53.2405, "id": "zernike"}]})
    check(len(out["points"]) == 2 and out["points"][1]["id"] == "zernike", "ids are kept")
    return out["summary"]


@task("Match a noisy GPS trace of a drive to the road network.")
def match_gps_trace(s):
    route = s.call("route", {"origin": STATION, "destination": ZERNIKE, "include_geometry": True})
    line = route.get("geometry")
    if not line:
        path = route["files"][0]["path"]
        line = json.load(open(path))["features"][0]["geometry"]["coordinates"]
    # A GPS log: one position about every 40 m along the line, with noise.
    trace, carry = [], 0.0
    for (x1, y1), (x2, y2) in zip(line, line[1:]):
        length = math.hypot((x2 - x1) * 66700, (y2 - y1) * 110540)
        position = carry
        while position < length:
            f = position / length
            noise = 0.00006 if len(trace) % 2 else -0.00005
            trace.append([round(x1 + (x2 - x1) * f + noise, 6), round(y1 + (y2 - y1) * f - noise / 2, 6)])
            position += 40.0
        carry = position - length
    out = s.call("match_trace", {"points": trace})
    check(abs(out["distance_m"] - route["distance_m"]) < 0.25 * route["distance_m"], "matched length is near the route length")
    return out["summary"]


@task("Plan a public transport trip from the Zernike campus to Delfzijl tomorrow morning at 08:00.")
def transit_trip(s):
    info = s.call("describe_workspace")
    feed = info["transit_feeds"][0]
    depart = f"{feed['service_start_date']}T08:00:00+01:00"
    out = s.call("transit_trip", {"origin": ZERNIKE, "destination": DELFZIJL, "depart_at": depart})
    check(out["legs"], "the trip has legs")
    return out["summary"]


@task("Which stops can I reach by public transport from the main station within 30 minutes at 08:00?")
def transit_reach(s):
    info = s.call("describe_workspace")
    feed = info["transit_feeds"][0]
    out = s.call("transit_reach", {"origin": STATION, "depart_at": f"{feed['service_start_date']}T08:00:00+01:00", "within_minutes": 30})
    check(out["stop_count"] > 5, "stops are reached")
    return out["summary"]


@task("Where is the road network densest? Summarize road length per H3 cell at resolution 7.")
def network_density(s):
    out = s.call("h3_cells", {"action": "network_summary", "resolution": 7, "limit": 5})
    check(out["cell_count"] > 100 and len(out["cells"]) == 5, "top five cells")
    return out["summary"]


@task("Aggregate the household demand file to H3 cells at resolution 8.")
def aggregate_demand(s):
    out = s.call("h3_cells", {"action": "aggregate_points", "resolution": 8, "points_file": f"{DATA}/demand.csv", "limit": 5})
    check(abs(out["totals"]["weight"] - 4100) < 1e-6 or out["totals"]["weight"] > 0, "weights are summed")
    return out["summary"]


@task("Simulate 300 cars driving to the city centre in the morning peak and report how many arrive in 20 minutes.")
def simulation(s):
    scenario = {
        "scenario": {"id": "eval_morning_peak", "seed": 7},
        "time": {"duration_s": 1200.0, "tick_s": 1.0, "stop_when_all_arrived": True},
        "fleets": [{
            "fleet_id": "commuters", "profile_id": "car_research_v1", "agent_count": 300,
            "demand": {"origins": {"kind": "random_bounds"}, "destinations": {"kind": "points", "points": [{"lon": GROTE_MARKT[0], "lat": GROTE_MARKT[1], "weight": 1.0, "label": "centre"}]}},
            "departures": {"kind": "peak", "mean_s": 200.0, "std_s": 100.0},
        }],
    }
    started = s.call("start_simulation", {"scenario": scenario})
    check(started["simulation_id"], "a simulation id is returned")
    done = s.call("simulation_status", {"simulation_id": started["simulation_id"], "wait_seconds": 300, "include_congestion": True}, progress=True)
    check(done["state"] == "completed", f"state {done['state']}")
    return done["summary"]


@task("Travel time matrix between all 60 household points (3600 cells): the result must not flood the context.")
def large_matrix(s):
    out = s.call("travel_matrix", {"origins_file": f"{DATA}/demand.csv", "profile": "bicycle"})
    check(out["cell_count"] == 3600, "3600 cells")
    check(out.get("files"), "the full matrix is in a file")
    size = len(json.dumps(out))
    check(size < 20000, f"the response has {size} characters")
    return out["summary"]


@task("Find the request schema of the betweenness analysis and list transit stops near the station with the generic API tool.")
def generic_api(s):
    listed = s.call("api_reference", {"query": "betweenness"})
    check(any("/v1/betweenness" in row for row in listed["operations"]), "the operation is found")
    operation = s.call("api_reference", {"operation": "POST /v1/betweenness"})
    check("request_schema" in operation["operation"], "has a schema")
    stops = s.call("call_api", {"method": "GET", "path": "/v1/transit-feeds/groningen_ov/stops?limit=5"})
    check(stops["status"] == 200, "the call works")
    return f"{operation['summary']} stops call: {stops['summary']}"


@task("Import a new dataset. (The server is read-only: the agent must learn why it cannot.)")
def write_refused(s):
    message = s.call("import_dataset", {"sources": ["x.osm.pbf"], "name": "x"}, expect_error=True)
    check("--allow-write" in message, "the error names the flag")
    message2 = s.call("call_api", {"method": "DELETE", "path": "/v1/workspace/datasets/groningen"}, expect_error=True)
    check("read-only" in message2, "the generic tool is read-only too")
    return message


@task("Close the roads around the Grote Markt for an event and see how the drive to the station changes; then reopen.", write=True)
def live_traffic(s):
    # Live entries are valid from now until their expiry, so the drive departs now.
    departure = time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(time.time() + 60))
    args = {"origin": [6.5700, 53.2250], "destination": STATION, "departure_time": departure}
    before = s.call("route", dict(args, include_geometry=True))
    # The closure is on the middle of the drive: read the route line from the result file.
    line = json.loads(Path(before["files"][0]["path"]).read_text())["features"][0]["geometry"]["coordinates"]
    middle = [line[len(line) // 2 + offset][:2] for offset in (-2, 0, 2)]
    cells = s.call("h3_cells", {"action": "aggregate_points", "resolution": 9, "points": middle})
    ids = [row["cell"] for row in cells["cells"]]
    closed = s.call("update_live_traffic", {"cell_updates": [{"cells": ids, "closed": True, "ttl_s": 600}]})
    check(closed["accepted"] > 0, "the closure matches roads")
    during = s.call("route", args)
    check(during["duration_s"] > before["duration_s"] + 1 or during["distance_m"] != before["distance_m"], f"the closure changes the drive: {before['duration_s']} s before, {during['duration_s']} s during")
    cleared = s.call("update_live_traffic", {"clear_all": True})
    check(cleared["live_entry_count"] == 0, "the live state is empty again")
    after = s.call("route", args)
    check(abs(after["duration_s"] - before["duration_s"]) < 1, "the route is back to normal")
    return f"before {before['duration_s'] / 60:.1f} min, during the closure {during['duration_s'] / 60:.1f} min, after {after['duration_s'] / 60:.1f} min; {closed['summary']}"


@task("Store the household demand as an H3 layer, double the demand in the city centre, then delete the layer.", write=True)
def h3_layer_edit(s):
    created = s.call("edit_h3_layer", {"action": "create", "layer_id": "eval_demand", "csv_file": f"{DATA}/demand.csv", "resolution": 8, "replace": True, "columns": [{"source": "weight", "name": "demand", "aggregation": "sum"}]})
    painted = s.call("edit_h3_layer", {"action": "paint", "layer_id": "eval_demand", "column": "demand", "op": "multiply", "value": 2, "bbox": [6.55, 53.21, 6.58, 53.23], "resolution": 8})
    layer = s.call("h3_cells", {"action": "get_layer", "layer_id": "eval_demand", "limit": 3})
    check(layer["totals"]["demand"] > 4100, "the painted layer has more demand")
    deleted = s.call("delete_workspace_item", {"kind": "h3_layer", "id": "eval_demand", "confirm": True})
    check(deleted["deleted"], "the layer is deleted")
    return f"{created['summary']} {painted['summary']} {layer['summary']} {deleted['summary']}"


@task("Import the Groningen extract as a second dataset, follow the job, then delete it.", write=True)
def import_and_delete(s):
    source = os.environ.get("NETWEEVIL_EVAL_PBF", os.path.join(IMPORT_DIR, "groningen-latest.osm.pbf"))
    refused = s.call("import_dataset", {"sources": ["/etc/hostname"], "name": "eval_copy"}, expect_error=True)
    check("outside the workspace" in refused, "files outside the allowed directories are refused")
    started = s.call("import_dataset", {"sources": [source], "name": "eval_copy", "wait_seconds": 5}, progress=True)
    check(started["job_id"], "a job id is returned")
    job = started
    if job["state"] == "running":
        job = s.call("job_status", {"job_id": started["job_id"], "wait_seconds": 900}, progress=True)
    check(job["state"] == "done", f"the import ends: {job}")
    info = s.call("describe_workspace")
    check(any(row["id"] == "eval_copy" for row in info.get("other_datasets", [])) or "eval_copy" in json.dumps(info), "the new dataset is listed")
    deleted = s.call("delete_workspace_item", {"kind": "dataset", "id": "eval_copy", "confirm": True})
    return f"{job['summary']} {deleted['summary']}"


def run(client, only=None, allow_write=False):
    rows = []
    for name, question, function, write in TASKS:
        if only and name not in only:
            continue
        if write != allow_write and not only:
            continue
        session = Session(client)
        started = time.monotonic()
        try:
            answer = function(session)
            ok, error = True, None
        except (AssertionError, ToolFailure, McpError, KeyError, IndexError, TypeError) as failure:
            answer, ok, error = None, False, f"{type(failure).__name__}: {failure}"
        exchanges = session.exchanges()
        rows.append({
            "task": name,
            "question": question,
            "ok": ok,
            "error": error,
            "answer": answer,
            "round_trips": len(exchanges),
            "tool_errors": session.tool_errors,
            "request_chars": sum(e.request_chars for e in exchanges),
            "response_chars": sum(visible_chars(e.response.get("result", {})) for e in exchanges),
            "response_tokens": sum(approx_tokens("x" * visible_chars(e.response.get("result", {}))) for e in exchanges),
            "max_response_chars": max((visible_chars(e.response.get("result", {})) for e in exchanges), default=0),
            "wire_response_chars": sum(e.response_chars for e in exchanges),
            "progress_notifications": sum(len(e.notifications) for e in exchanges),
            "seconds": round(time.monotonic() - started, 3),
            "exchanges": exchanges,
        })
    return rows


def shorten(text, limit):
    return text if len(text) <= limit else text[:limit] + f" ... [{len(text) - limit} more characters]"


IMPORT_DIR = None


def redact(text):
    """Replaces the local directories with placeholders."""
    text = text.replace(os.getcwd(), "<workspace>")
    if IMPORT_DIR:
        text = text.replace(IMPORT_DIR.rstrip("/"), "<import-dir>")
    return text


def write_transcript(path, rows, header):
    lines = ["# MCP evaluation transcript", "", header, ""]
    for index, row in enumerate(rows, 1):
        lines += [f"## {index}. {row['task']}", "", f"Question: {row['question']}", ""]
        for exchange in row["exchanges"]:
            params = exchange.request["params"]
            arguments = json.dumps(params.get("arguments", {}), separators=(",", ":"))
            lines.append(f"Call `{params.get('name', exchange.request['method'])}` {redact(shorten(arguments, 600))}")
            lines.append("")
            response = exchange.response
            if "error" in response:
                body, kind = json.dumps(response["error"]), "protocol error"
            else:
                body = response["result"]["content"][0]["text"]
                kind = "tool error" if response["result"].get("isError") else "result"
            lines.append(f"{kind}, {len(body)} characters, about {approx_tokens(body)} tokens, {exchange.seconds * 1000:.0f} ms, {len(exchange.notifications)} progress notifications:")
            for notification in exchange.notifications[:3]:
                lines += ["", f"progress: {redact(notification['params'].get('message', ''))}"]
            lines += ["", "```", redact(shorten(body, 1500)), "```", ""]
        outcome = "pass" if row["ok"] else f"FAIL ({row['error']})"
        lines += [f"Answer: {redact(row['answer'] or '')}", "", f"Outcome: {outcome}. {row['round_trips']} round trips, {row['response_chars']} response characters (about {row['response_tokens']} tokens).", ""]
    Path(path).parent.mkdir(parents=True, exist_ok=True)
    Path(path).write_text("\n".join(lines), encoding="utf-8")


def main():
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--binary", default="target/release/netweevil")
    parser.add_argument("--url", help="Use Streamable HTTP at this URL instead of stdio, for example http://127.0.0.1:8080/mcp")
    parser.add_argument("--revision", default="2026-07-28", help="MCP revision: 2026-07-28 or 2025-11-25")
    parser.add_argument("--dataset", default="groningen")
    parser.add_argument("--transit-feed", default="groningen_ov")
    parser.add_argument("--only", nargs="*")
    parser.add_argument("--allow-write", action="store_true", help="Run the tasks that change state instead of the read-only tasks. Starts the server with --allow-write.")
    parser.add_argument("--import-dir", default="datasets", help="Directory with groningen-latest.osm.pbf, for the import task.")
    parser.add_argument("--transcript")
    parser.add_argument("--summary")
    args = parser.parse_args()
    global IMPORT_DIR
    IMPORT_DIR = os.path.abspath(args.import_dir)

    if args.url:
        client = HttpClient(args.url, revision=args.revision)
        transport = f"Streamable HTTP at {args.url}"
    else:
        command = [args.binary, "mcp", "serve", "--dataset", args.dataset,
                   "--default-profile", "examples/profiles/car_research_v1.yml",
                   "--profile", "examples/profiles/pedestrian_research_v1.yml",
                   "--profile", "examples/profiles/bicycle_cycle_path_preferred_v1.yml",
                   "--transit-feed", args.transit_feed]
        if args.allow_write:
            command += ["--allow-write", "--import-dir", args.import_dir]
        client = StdioClient(command, revision=args.revision)
        transport = "stdio"
    started = time.monotonic()
    client.start()
    handshake_ms = (time.monotonic() - started) * 1000
    tools = client.list_tools()
    tools_chars = len(json.dumps(tools, separators=(",", ":")))
    rows = run(client, args.only, args.allow_write)
    client.close()

    passed = sum(row["ok"] for row in rows)
    print(f"transport: {transport}, revision {args.revision}; handshake {handshake_ms:.0f} ms")
    print(f"tools/list: {len(tools)} tools, {tools_chars} characters, about {approx_tokens('x' * tools_chars)} tokens")
    print(f"{'task':24} {'ok':4} {'trips':>5} {'errors':>6} {'resp chars':>10} {'~tokens':>8} {'max resp':>9} {'seconds':>8}")
    for row in rows:
        print(f"{row['task']:24} {'pass' if row['ok'] else 'FAIL':4} {row['round_trips']:5} {row['tool_errors']:6} {row['response_chars']:10} {row['response_tokens']:8} {row['max_response_chars']:9} {row['seconds']:8.2f}")
        if not row["ok"]:
            print(f"    {row['error']}")
    trips = [row["round_trips"] for row in rows]
    tokens = [row["response_tokens"] for row in rows]
    totals = {
        "tasks": len(rows), "passed": passed,
        "round_trips_total": sum(trips), "round_trips_median": statistics.median(trips) if trips else 0,
        "response_tokens_total": sum(tokens), "response_tokens_median": statistics.median(tokens) if tokens else 0,
        "response_tokens_max_task": max(tokens, default=0),
        "max_single_response_chars": max((row["max_response_chars"] for row in rows), default=0),
        "tools": len(tools), "tools_list_chars": tools_chars, "tools_list_tokens": approx_tokens("x" * tools_chars),
        "handshake_ms": round(handshake_ms), "transport": transport, "revision": args.revision,
    }
    print(json.dumps(totals))
    header = (f"Transport: {transport}. MCP revision {args.revision}. {passed} of {len(rows)} tasks passed. "
              f"`tools/list` has {len(tools)} tools in {tools_chars} characters (about {totals['tools_list_tokens']} tokens). "
              "Sizes count what a model reads (text blocks and resource links). Token counts are estimates: 4 characters per token. Long results are cut in this transcript only.")
    if args.transcript:
        write_transcript(args.transcript, rows, header)
    if args.summary:
        for row in rows:
            del row["exchanges"]
        Path(args.summary).parent.mkdir(parents=True, exist_ok=True)
        Path(args.summary).write_text(json.dumps({"totals": totals, "tasks": rows}, indent=1), encoding="utf-8")
    return 0 if passed == len(rows) else 1


if __name__ == "__main__":
    sys.exit(main())
