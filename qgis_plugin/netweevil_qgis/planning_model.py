"""Requests and result rows of the two planning tabs.

This module has no QGIS imports, so it can be tested without QGIS. The tabs
read the widgets and the project layers, call these functions, and turn the
rows into memory layers.
"""

import json

VRP_OBJECTIVES = [
    ("Travel time", "time"),
    ("Distance", "distance"),
    ("Routing cost of the profile", "cost"),
    ("Money (needs a cost model in the advanced JSON)", "money"),
    ("Travel time plus money (needs a cost model)", "generalized"),
]

SITING_PROBLEMS = [
    ("p-median: least total travel", "minimize_impedance"),
    ("Maximal coverage", "maximize_coverage"),
    ("p-center: least worst travel", "minimize_max_impedance"),
    ("Set covering: fewest sites", "minimize_facilities"),
    ("Fixed costs plus travel", "minimize_cost"),
]

# Problems that take a coverage cutoff, a budget or site capacities.
COVERAGE_PROBLEMS = ("maximize_coverage", "minimize_facilities")
BUDGET_PROBLEMS = ("maximize_coverage", "minimize_cost")
CAPACITY_PROBLEMS = ("minimize_impedance", "minimize_cost", "maximize_coverage")

# Route colours of the result layers, in order.
ROUTE_COLORS = [
    "#1971c2",
    "#e8590c",
    "#2b8a3e",
    "#9c36b5",
    "#c92a2a",
    "#0c8599",
    "#a61e4d",
    "#5c940d",
    "#364fc7",
    "#e67700",
]


def route_color(index):
    return ROUTE_COLORS[index % len(ROUTE_COLORS)]


def parse_clock(raw_value, label):
    """Seconds as a number, or H:MM / H:MM:SS. None for an empty value."""
    text = str(raw_value if raw_value is not None else "").strip()
    if not text or text.upper() == "NULL":
        return None
    try:
        if ":" in text:
            parts = [float(part) for part in text.split(":")]
            if len(parts) not in (2, 3):
                raise ValueError(text)
            seconds = parts[0] * 3600.0 + parts[1] * 60.0
            if len(parts) == 3:
                seconds += parts[2]
            return seconds
        return float(text)
    except ValueError as exc:
        raise ValueError("{} must be seconds or H:MM[:SS]".format(label)) from exc


def parse_number(raw_value, label):
    """A number, or None for an empty value."""
    text = str(raw_value if raw_value is not None else "").strip()
    if not text or text.upper() == "NULL":
        return None
    try:
        return float(text)
    except ValueError as exc:
        raise ValueError("{} must be a number".format(label)) from exc


def parse_advanced_json(text, label):
    """The object typed into an advanced JSON field; empty text is no object."""
    text = (text or "").strip()
    if not text:
        return {}
    try:
        value = json.loads(text)
    except ValueError as exc:
        raise ValueError("{} is not valid JSON: {}".format(label, exc)) from exc
    if not isinstance(value, dict):
        raise ValueError("{} must be a JSON object".format(label))
    return value


def deep_merge(base, extra):
    """Merge `extra` into `base`. Objects merge by key; other values replace."""
    for key, value in extra.items():
        if isinstance(value, dict) and isinstance(base.get(key), dict):
            deep_merge(base[key], value)
        else:
            base[key] = value
    return base


def vrp_job(point, default_service_s):
    """One job of a vehicle routing request from a point row.

    `point` has id, lon and lat, and the raw values delivery, service_s,
    earliest_s and latest_s as read from the layer.
    """
    job_id = point["id"]
    job = {"id": job_id, "lon": point["lon"], "lat": point["lat"]}
    delivery = parse_number(point.get("delivery"), "Delivery of '{}'".format(job_id))
    if delivery is None:
        delivery = 1.0
    if delivery < 0.0:
        raise ValueError("Delivery of '{}' cannot be negative".format(job_id))
    if delivery > 0.0:
        job["delivery"] = [delivery]
    service = parse_clock(point.get("service_s"), "Service time of '{}'".format(job_id))
    service = default_service_s if service is None else service
    if service < 0.0:
        raise ValueError("Service time of '{}' cannot be negative".format(job_id))
    if service > 0.0:
        job["service_s"] = service
    earliest = parse_clock(point.get("earliest_s"), "Earliest time of '{}'".format(job_id))
    latest = parse_clock(point.get("latest_s"), "Latest time of '{}'".format(job_id))
    if earliest is not None or latest is not None:
        window = {"earliest_s": earliest if earliest is not None else 0.0}
        if latest is not None:
            if latest < window["earliest_s"]:
                raise ValueError("Time window of '{}' closes before it opens".format(job_id))
            window["latest_s"] = latest
        job["time_windows"] = [window]
    return job


def vrp_request(form, depots, jobs, advanced=None):
    """Body of `POST /v1/vrp`, run as a job.

    `form` has plan_id, type_id, count, capacity, shift_start, shift_end,
    objective, time_limit_s, default_service_s, geometry and profile_id.
    `depots` and `jobs` are point rows. `advanced` is merged into the request.
    """
    if not depots:
        raise ValueError("The depot layer has no points")
    if not jobs:
        raise ValueError("The job layer has no points")
    count = int(form.get("count") or 0)
    if count < 1:
        raise ValueError("The fleet needs at least one vehicle")
    vehicle = {"type_id": form.get("type_id") or "vehicle", "count": count, "depot": depots[0]["id"]}
    if form.get("profile_id"):
        vehicle["profile_id"] = form["profile_id"]
    capacity = parse_number(form.get("capacity"), "Capacity")
    if capacity is not None:
        if capacity < 0.0:
            raise ValueError("Capacity cannot be negative")
        vehicle["capacity"] = [capacity]
    start = parse_clock(form.get("shift_start"), "Shift start")
    end = parse_clock(form.get("shift_end"), "Shift end")
    if start is not None or end is not None:
        shift = {"earliest_s": start if start is not None else 0.0}
        if end is not None:
            if end <= shift["earliest_s"]:
                raise ValueError("The shift ends before it starts")
            shift["latest_s"] = end
        vehicle["shift"] = shift
    default_service = parse_clock(form.get("default_service_s"), "Default service time") or 0.0
    time_limit = parse_number(form.get("time_limit_s"), "Time limit")
    if time_limit is not None and time_limit <= 0.0:
        raise ValueError("The time limit must be above 0")
    request = {
        "analysis_id": form.get("plan_id") or "qgis_vrp",
        "fleet": {
            "depots": [{"id": d["id"], "lon": d["lon"], "lat": d["lat"]} for d in depots],
            "vehicle_types": [vehicle],
        },
        "jobs": [vrp_job(point, default_service) for point in jobs],
        "objective": {"minimize": form.get("objective") or "time"},
        "options": {"time_limit_s": time_limit if time_limit is not None else 10.0},
        "output": {"geometry": bool(form.get("geometry", True))},
    }
    deep_merge(request, advanced or {})
    return {"request": request, "async": True}


def _position(value):
    if isinstance(value, (list, tuple)) and len(value) >= 2:
        return [float(value[0]), float(value[1])]
    return None


def _load_text(value):
    if not isinstance(value, list):
        return ""
    return ", ".join("{:g}".format(v) for v in value)


VRP_ROUTE_FIELDS = [
    ("route", "integer"),
    ("vehicle", "string"),
    ("vehicle_type", "string"),
    ("stops", "integer"),
    ("delivered", "string"),
    ("distance_m", "double"),
    ("duration_s", "double"),
    ("travel_time_s", "double"),
    ("service_s", "double"),
    ("waiting_s", "double"),
    ("money", "double"),
    ("cost", "double"),
    ("color", "string"),
]
VRP_STOP_FIELDS = [
    ("route", "integer"),
    ("vehicle", "string"),
    ("stop", "integer"),
    ("label", "string"),
    ("type", "string"),
    ("id", "string"),
    ("arrival_s", "double"),
    ("departure_s", "double"),
    ("waiting_s", "double"),
    ("load", "string"),
    ("color", "string"),
]
VRP_UNASSIGNED_FIELDS = [("id", "string"), ("type", "string"), ("reason", "string")]


def vrp_layers(response):
    """Rows of the routes, stops and unassigned layers of a `/v1/vrp` result.

    Each row is (coordinates, attributes): a list of positions for a route, one
    position for a stop or an unassigned job. A route without geometry is the
    straight line through its stops.
    """
    result = response.get("result") if isinstance(response.get("result"), dict) else response
    routes, stops, unassigned = [], [], []
    for index, route in enumerate(result.get("routes") or []):
        color = route_color(index)
        route_stops = route.get("stops") or []
        line = [p for p in (_position(c) for c in route.get("geometry") or []) if p]
        if len(line) < 2:
            line = [p for p in (_position(s.get("location")) for s in route_stops) if p]
        order = 0
        for stop in route_stops:
            position = _position(stop.get("location"))
            if position is None:
                continue
            kind = str(stop.get("type") or "")
            visit = kind not in ("start", "end", "reload", "break")
            if visit:
                order += 1
            stops.append(
                (
                    position,
                    {
                        "route": index + 1,
                        "vehicle": route.get("vehicle"),
                        "stop": order if visit else None,
                        "label": str(order) if visit else "",
                        "type": kind,
                        "id": None if stop.get("id") is None else str(stop.get("id")),
                        "arrival_s": stop.get("arrival_s"),
                        "departure_s": stop.get("departure_s"),
                        "waiting_s": stop.get("waiting_s"),
                        "load": _load_text(stop.get("load")),
                        "color": color,
                    },
                )
            )
        if len(line) >= 2:
            routes.append(
                (
                    line,
                    {
                        "route": index + 1,
                        "vehicle": route.get("vehicle"),
                        "vehicle_type": route.get("vehicle_type"),
                        "stops": order,
                        "delivered": _load_text(route.get("delivery")),
                        "distance_m": route.get("distance_m"),
                        "duration_s": route.get("duration_s"),
                        "travel_time_s": route.get("travel_time_s"),
                        "service_s": route.get("service_s"),
                        "waiting_s": route.get("waiting_s"),
                        "money": route.get("money"),
                        "cost": route.get("cost"),
                        "color": color,
                    },
                )
            )
    for item in result.get("unassigned") or []:
        position = _position(item.get("location"))
        if position is None:
            continue
        unassigned.append(
            (
                position,
                {
                    "id": None if item.get("id") is None else str(item.get("id")),
                    "type": item.get("type"),
                    "reason": str(item.get("reason") or "").replace("_", " "),
                },
            )
        )
    return {"routes": routes, "stops": stops, "unassigned": unassigned}


def vrp_summary_lines(response):
    """Log lines for a `/v1/vrp` result."""
    result = response.get("result") if isinstance(response.get("result"), dict) else response
    summary = result.get("summary") or {}
    lines = [
        "Plan: {} route(s), {:.1f} km, {:.0f} min in total, {} unassigned.".format(
            summary.get("routes", len(result.get("routes") or [])),
            float(summary.get("distance_m") or 0.0) / 1000.0,
            float(summary.get("duration_s") or 0.0) / 60.0,
            summary.get("unassigned", len(result.get("unassigned") or [])),
        )
    ]
    if summary.get("money") is not None:
        lines.append("Money: {:.2f}".format(float(summary["money"])))
    reasons = {}
    for item in result.get("unassigned") or []:
        reason = str(item.get("reason") or "unknown").replace("_", " ")
        reasons[reason] = reasons.get(reason, 0) + 1
    for reason in sorted(reasons):
        lines.append("Unassigned, {}: {}".format(reason, reasons[reason]))
    for warning in result.get("warnings") or []:
        lines.append("Warning: {}".format(warning))
    return lines


def location_allocation_request(form, demand, candidates, advanced=None):
    """Body of `POST /v1/location-allocation`, run as a job with its GeoJSON.

    `form` has analysis_id, problem_type, facilities, coverage_s, share,
    budget, capacitated, cutoff_s, direction, profile_id, max_lines and
    candidates_from_demand. `demand` rows have id, lon, lat and weight;
    `candidates` rows have id, lon, lat and the raw capacity and fixed_cost.
    """
    if not demand:
        raise ValueError("The demand layer has no points")
    problem_type = form.get("problem_type") or "minimize_impedance"
    demand_points = []
    for point in demand:
        weight = parse_number(point.get("weight"), "Weight of '{}'".format(point["id"]))
        weight = 1.0 if weight is None else weight
        if weight < 0.0:
            raise ValueError("Weight of '{}' cannot be negative".format(point["id"]))
        demand_points.append({"id": point["id"], "lon": point["lon"], "lat": point["lat"], "weight": weight})
    if form.get("candidates_from_demand"):
        candidate_source = {"type": "demand"}
    else:
        if not candidates:
            raise ValueError("The candidate layer has no points")
        candidate_points = []
        for point in candidates:
            row = {"id": point["id"], "lon": point["lon"], "lat": point["lat"]}
            capacity = parse_number(point.get("capacity"), "Capacity of '{}'".format(point["id"]))
            if capacity is not None:
                row["capacity"] = capacity
            fixed_cost = parse_number(point.get("fixed_cost"), "Fixed cost of '{}'".format(point["id"]))
            if fixed_cost is not None:
                row["fixed_cost"] = fixed_cost
            candidate_points.append(row)
        candidate_source = {"type": "points", "points": candidate_points}

    objective = {"type": problem_type}
    coverage_s = parse_number(form.get("coverage_s"), "Coverage cutoff")
    coverage = {"type": "impedance", "max": coverage_s if coverage_s is not None else 600.0}
    if problem_type == "maximize_coverage":
        objective["coverage"] = coverage
    if problem_type == "minimize_facilities":
        share = parse_number(form.get("share"), "Share to cover")
        share = 1.0 if share is None else share
        if not 0.0 <= share <= 1.0:
            raise ValueError("The share to cover is from 0 to 1")
        objective["target"] = {"type": "coverage", "coverage": coverage, "share": share}
    if problem_type == "minimize_cost":
        objective["impedance_cost"] = 1.0
    problem = {"objective": objective}
    if problem_type != "minimize_facilities":
        facilities = parse_number(form.get("facilities"), "Sites to choose")
        budget = parse_number(form.get("budget"), "Budget") if problem_type in BUDGET_PROBLEMS else None
        if facilities is None and budget is None:
            raise ValueError("Set the number of sites or a budget")
        if facilities is not None:
            if facilities < 1 or facilities != int(facilities):
                raise ValueError("The number of sites is a whole number of 1 or more")
            problem["facilities"] = int(facilities)
        if budget is not None:
            problem["budget"] = budget
    if form.get("capacitated") and problem_type in CAPACITY_PROBLEMS:
        problem["capacitated"] = True

    mode = {"type": "street", "name": "street"}
    if form.get("profile_id"):
        mode["profile_id"] = form["profile_id"]
    cutoff = parse_number(form.get("cutoff_s"), "Travel cutoff")
    if cutoff is not None:
        if cutoff <= 0.0:
            raise ValueError("The travel cutoff must be above 0")
        mode["cutoff_s"] = cutoff
    request = {
        "analysis_id": form.get("analysis_id") or "qgis_location_allocation",
        "demand": {"type": "points", "points": demand_points},
        "candidates": candidate_source,
        "modes": [mode],
        "problem": problem,
    }
    if form.get("direction") and form["direction"] != "to_facility":
        request["direction"] = form["direction"]
    deep_merge(request, advanced or {})
    max_lines = int(form.get("max_lines") or 5000)
    return {
        "request": request,
        "async": True,
        "exports": [{"format": "geojson", "max_lines": max_lines}],
    }


SITE_FIELDS = [
    ("site", "integer"),
    ("id", "string"),
    ("label", "string"),
    ("weight", "double"),
    ("demand_count", "integer"),
    ("capacity", "double"),
    ("utilization", "double"),
    ("mean_impedance", "double"),
    ("max_impedance", "double"),
    ("required", "string"),
    ("color", "string"),
]
ALLOCATION_FIELDS = [
    ("site", "integer"),
    ("facility", "string"),
    ("demand", "string"),
    ("mode", "string"),
    ("weight", "double"),
    ("impedance", "double"),
    ("time_s", "double"),
    ("distance_m", "double"),
    ("color", "string"),
]


def location_allocation_geojson(response):
    """The GeoJSON export of a job result, or None."""
    for entry in response.get("exports") or []:
        if not isinstance(entry, dict) or entry.get("format") != "geojson":
            continue
        if entry.get("table") is not None or entry.get("scenario") is not None:
            continue
        content = entry.get("content")
        if isinstance(content, dict) and isinstance(content.get("features"), list):
            return content
    return None


def location_allocation_layers(response):
    """Rows of the sites and allocation layers of a location-allocation result."""
    collection = location_allocation_geojson(response) or {"features": []}
    sites, lines = [], []
    site_of = {}
    for feature in collection["features"]:
        properties = feature.get("properties") or {}
        geometry = feature.get("geometry") or {}
        if properties.get("kind") != "facility" or geometry.get("type") != "Point":
            continue
        position = _position(geometry.get("coordinates"))
        if position is None:
            continue
        number = len(sites) + 1
        site_id = str(properties.get("id"))
        site_of[site_id] = number
        sites.append(
            (
                position,
                {
                    "site": number,
                    "id": site_id,
                    "label": str(number),
                    "weight": properties.get("weight"),
                    "demand_count": properties.get("demand_count"),
                    "capacity": properties.get("capacity"),
                    "utilization": properties.get("utilization"),
                    "mean_impedance": properties.get("mean_impedance"),
                    "max_impedance": properties.get("max_impedance"),
                    "required": "yes" if properties.get("required") else "no",
                    "color": route_color(number - 1),
                },
            )
        )
    for feature in collection["features"]:
        properties = feature.get("properties") or {}
        geometry = feature.get("geometry") or {}
        if properties.get("kind") != "allocation" or geometry.get("type") != "LineString":
            continue
        line = [p for p in (_position(c) for c in geometry.get("coordinates") or []) if p]
        if len(line) < 2:
            continue
        facility = str(properties.get("facility"))
        number = site_of.get(facility)
        lines.append(
            (
                line,
                {
                    "site": number,
                    "facility": facility,
                    "demand": None if properties.get("demand") is None else str(properties.get("demand")),
                    "mode": None if properties.get("mode") is None else str(properties.get("mode")),
                    "weight": properties.get("weight"),
                    "impedance": properties.get("impedance"),
                    "time_s": properties.get("time_s"),
                    "distance_m": properties.get("distance_m"),
                    "color": route_color(number - 1) if number else "#868e96",
                },
            )
        )
    return {"sites": sites, "allocation": lines}


def location_allocation_summary_lines(response):
    """Log lines for a `/v1/location-allocation` result."""
    result = response.get("result") if isinstance(response.get("result"), dict) else response
    solution = result.get("solution") or {}
    summary = solution.get("summary") or {}
    objective = solution.get("objective") or {}
    lines = [
        "Solution: {}, {} site(s) of {} candidates for {} demand points.".format(
            solution.get("status", "unknown"),
            len(solution.get("facilities") or solution.get("chosen") or []),
            result.get("candidate_count", "?"),
            result.get("demand_count", "?"),
        )
    ]
    if objective.get("value") is not None:
        lines.append(
            "Objective {}: {:.6g}".format(
                str(objective.get("name") or "value").replace("_", " "), float(objective["value"])
            )
        )
    total = float(summary.get("total_weight") or 0.0)
    for label, key in [("served", "served_weight"), ("covered", "covered_weight"), ("out of reach", "unreachable_weight")]:
        value = summary.get(key)
        if value is None:
            continue
        share = " ({:.1f} %)".format(100.0 * float(value) / total) if total > 0.0 else ""
        lines.append("Demand {}: {:.6g}{}".format(label, float(value), share))
    if summary.get("mean_impedance") is not None:
        lines.append(
            "Impedance: mean {:.6g}, largest {:.6g}".format(
                float(summary["mean_impedance"]), float(summary.get("max_impedance") or 0.0)
            )
        )
    for point in solution.get("curve") or []:
        lines.append(
            "Curve: {} site(s), objective {:.6g}".format(
                point.get("facilities"), float(point.get("objective") or 0.0)
            )
        )
    return lines
