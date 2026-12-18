"""Reading an API result and preparing its layer files, without QGIS.

The worker thread of a request calls `prepare_analysis_result` once the answer
is saved. It reads the file, collects the log messages and writes the GeoJSON
files that the dock loads as layers. The dock then creates the layers on the
GUI thread.

Python runs one thread at a time. A single `json.loads` call on a large text
keeps the GUI thread waiting until it returns, also when a worker calls it. So
large texts are read and written in many short calls (`loads_in_steps`,
`write_geojson`). That takes longer in total and keeps the window responsive.
"""

import json
import re
from pathlib import Path

SERVICE_AREA_DIRECT_LOAD_BYTES = 50 * 1024 * 1024
# A text up to this size is parsed with one `json.loads` call, which takes a
# fraction of a second. A longer text is parsed in steps.
STEP_PARSE_CHARS = 8 * 1024 * 1024
# The dock shows this many messages of one result at most.
MAX_MESSAGES = 500

INFO = "info"
WARNING = "warning"
CRITICAL = "critical"

_WHITESPACE = re.compile(r"[ \t\n\r]*")
# Objects and lists down to this depth are read by Python code, and what they
# hold by one call of the fast decoder. The lists of pairs, cells and features
# of a result are at depth 1 or 2.
_STEP_DEPTH = 3


class ResultError(RuntimeError):
    """The saved answer could not be used. The text is the alert for the user."""


def loads_in_steps(text, check=None):
    """`json.loads(text)` in many short calls. `check` may raise to stop it."""
    decoder = json.JSONDecoder()
    skip = _WHITESPACE.match

    def fail(index):
        raise json.JSONDecodeError("Expecting ',' delimiter", text, index)

    def value(index, level):
        opening = text[index : index + 1]
        if level < _STEP_DEPTH and opening == "{":
            result = {}
            index = skip(text, index + 1).end()
            if text[index : index + 1] == "}":
                return result, index + 1
            while True:
                if text[index : index + 1] != '"':
                    raise json.JSONDecodeError(
                        "Expecting property name enclosed in double quotes", text, index
                    )
                key, index = decoder.raw_decode(text, index)
                index = skip(text, index).end()
                if text[index : index + 1] != ":":
                    raise json.JSONDecodeError("Expecting ':' delimiter", text, index)
                result[key], index = value(skip(text, index + 1).end(), level + 1)
                index = skip(text, index).end()
                closing = text[index : index + 1]
                if closing == "}":
                    return result, index + 1
                if closing != ",":
                    fail(index)
                index = skip(text, index + 1).end()
        if level < _STEP_DEPTH and opening == "[":
            result = []
            index = skip(text, index + 1).end()
            if text[index : index + 1] == "]":
                return result, index + 1
            while True:
                item, index = value(index, level + 1)
                result.append(item)
                if check is not None and len(result) % 1024 == 0:
                    check()
                index = skip(text, index).end()
                closing = text[index : index + 1]
                if closing == "]":
                    return result, index + 1
                if closing != ",":
                    fail(index)
                index = skip(text, index + 1).end()
        return decoder.raw_decode(text, index)

    result, end = value(skip(text, 0).end(), 0)
    end = skip(text, end).end()
    if end != len(text):
        raise json.JSONDecodeError("Extra data", text, end)
    return result


def loads(text, check=None):
    """Parse JSON text. A large text is parsed in steps."""
    if len(text) <= STEP_PARSE_CHARS:
        return json.loads(text)
    return loads_in_steps(text, check)


def read_json_file(path, check=None):
    return loads(Path(path).read_text(encoding="utf-8"), check)


def layer_file_path(folder, layer_name):
    """The file of a layer with this name in the folder of temporary layers."""
    safe_name = (
        re.sub(r"[^A-Za-z0-9_.-]+", "_", layer_name).strip("_") or "netweevil_layer"
    )
    return Path(folder) / "{}.geojson".format(safe_name)


def write_geojson(path, geojson, check=None):
    """Write compact GeoJSON, one feature at a time. Returns the path.

    The file has the bytes of `json.dumps(geojson, separators=(",", ":"))`.
    """
    path = Path(path)
    compact = {"separators": (",", ":")}
    # The folder of temporary layers is in the temp folder of the system,
    # which a cleaner can empty while QGIS runs.
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8") as target:
        target.write("{")
        for position, (key, value) in enumerate(geojson.items()):
            if position:
                target.write(",")
            target.write(json.dumps(key))
            target.write(":")
            if key != "features" or not isinstance(value, list):
                target.write(json.dumps(value, **compact))
                continue
            target.write("[")
            for index, feature in enumerate(value):
                if index:
                    target.write(",")
                    if check is not None and index % 1024 == 0:
                        check()
                target.write(json.dumps(feature, **compact))
            target.write("]")
        target.write("}")
    return path


def json_text(value):
    return json.dumps(value, sort_keys=True) if value not in [None, ""] else ""


def item_geometry(coordinates):
    if not coordinates:
        return None
    return {"type": "LineString", "coordinates": coordinates}


def analysis_json_to_geojson(analysis_kind, response_json):
    """The feature collection of a JSON result, or None without geometry."""
    service = response_json.get("service", {})
    result = response_json.get("result", {})
    if analysis_kind == "route":
        geometry = result.get("geometry")
        if not geometry:
            return None
        summary = result.get("summary", {})
        origin = result.get("origin", {})
        destination = result.get("destination", {})
        return {
            "type": "FeatureCollection",
            "features": [
                {
                    "type": "Feature",
                    "geometry": {"type": "LineString", "coordinates": geometry},
                    "properties": {
                        "dataset_id": service.get("dataset_id"),
                        "profile_id": service.get("profile_id"),
                        "route_id": result.get("route_id"),
                        "outcome": result.get("outcome"),
                        "fallback_used": result.get("fallback_used"),
                        "total_distance_m": summary.get("total_distance_m"),
                        "total_travel_time_s": summary.get("total_travel_time_s"),
                        "total_generalized_cost": summary.get("total_generalized_cost"),
                        "components_json": json_text(summary.get("components") or {}),
                        "waiting_time_s": summary.get("waiting_time_s"),
                        "departure_time": summary.get("departure_time"),
                        "arrival_time": summary.get("arrival_time"),
                        "scenario_id": summary.get("scenario_id"),
                        "segment_count": summary.get("segment_count"),
                        "origin_point_id": origin.get("point_id"),
                        "destination_point_id": destination.get("point_id"),
                        "origin_component_id": origin.get("component_id"),
                        "destination_component_id": destination.get("component_id"),
                        "origin_snap_distance_m": origin.get("snap_distance_m"),
                        "destination_snap_distance_m": destination.get("snap_distance_m"),
                        "origin_hop_distance_m": result.get("origin_hop_distance_m"),
                        "destination_hop_distance_m": result.get(
                            "destination_hop_distance_m"
                        ),
                    },
                }
            ],
        }

    if analysis_kind == "service_area":
        features = []
        for feature in result.get("features") or []:
            features.append(
                {
                    "type": "Feature",
                    "geometry": feature.get("geometry"),
                    "properties": {
                        "dataset_id": service.get("dataset_id"),
                        "profile_id": service.get("profile_id"),
                        "analysis_id": result.get("analysis_id"),
                        "origin_id": feature.get("origin_id"),
                        "threshold_id": feature.get("threshold_id"),
                        "band_start_limit": feature.get("band_start_limit"),
                        "threshold_limit": feature.get("threshold_limit"),
                        "threshold_metric": feature.get("threshold_metric"),
                        "geometry_type": feature.get("geometry_type"),
                        "fallback_used": feature.get("fallback_used"),
                        "origin_component_id": feature.get("origin_component_id"),
                        "origin_hop_distance_m": feature.get("origin_hop_distance_m"),
                        "reachable_network_length_m": feature.get(
                            "reachable_network_length_m"
                        ),
                        "reachable_edge_count": feature.get("reachable_edge_count"),
                        "departure_time": feature.get("departure_time")
                        or result.get("departure_time"),
                        "scenario_id": feature.get("scenario_id")
                        or result.get("scenario_id"),
                        "edge_id": feature.get("edge_id"),
                        "edge_index": feature.get("edge_index"),
                        "source_way_id": feature.get("source_way_id"),
                        "from_node_id": feature.get("from_node_id"),
                        "to_node_id": feature.get("to_node_id"),
                        "start_fraction": feature.get("start_fraction"),
                        "end_fraction": feature.get("end_fraction"),
                        "start_cost": feature.get("start_cost"),
                        "end_cost": feature.get("end_cost"),
                        "segment_distance_m": feature.get("segment_distance_m"),
                        "segment_travel_time_s": feature.get("segment_travel_time_s"),
                    },
                }
            )
        return {
            "type": "FeatureCollection",
            "features": features,
            "metadata": {
                "dataset_id": service.get("dataset_id"),
                "profile_id": service.get("profile_id"),
                "analysis_id": result.get("analysis_id"),
                "outcome": result.get("outcome"),
                "origin_count": result.get("origin_count"),
                "processed_origin_count": result.get("processed_origin_count"),
                "skipped_origin_count": result.get("skipped_origin_count"),
                "fallback_origin_count": result.get("fallback_origin_count"),
                "threshold_count": result.get("threshold_count"),
                "direction": result.get("direction"),
                "departure_time": result.get("departure_time"),
                "scenario_id": result.get("scenario_id"),
                "warnings": result.get("warnings") or [],
            },
        }

    items = result.get("pairs") if analysis_kind == "od" else result.get("cells")
    if not isinstance(items, list):
        return None

    features = []
    for item in items:
        features.append(
            {
                "type": "Feature",
                "geometry": item_geometry(item.get("geometry")),
                "properties": {
                    "dataset_id": service.get("dataset_id"),
                    "profile_id": service.get("profile_id"),
                    "pair_id": item.get("pair_id"),
                    "origin_id": item.get("origin_id"),
                    "destination_id": item.get("destination_id"),
                    "status": item.get("status"),
                    "outcome": item.get("outcome"),
                    "fallback_used": item.get("fallback_used"),
                    "origin_component_id": item.get("origin_component_id"),
                    "destination_component_id": item.get("destination_component_id"),
                    "origin_hop_distance_m": item.get("origin_hop_distance_m"),
                    "destination_hop_distance_m": item.get("destination_hop_distance_m"),
                    "origin_snap_distance_m": item.get("origin_snap_distance_m"),
                    "destination_snap_distance_m": item.get("destination_snap_distance_m"),
                    "total_distance_m": item.get("total_distance_m"),
                    "total_travel_time_s": item.get("total_travel_time_s"),
                    "total_generalized_cost": item.get("total_generalized_cost"),
                    "components_json": json_text(item.get("components") or {}),
                    "error": item.get("error"),
                },
            }
        )

    return {"type": "FeatureCollection", "features": features}


def service_area_threshold_label(properties):
    threshold_id = properties.get("threshold_id")
    if threshold_id:
        return str(threshold_id)
    threshold_limit = properties.get("threshold_limit")
    metric = properties.get("threshold_metric") or "threshold"
    if threshold_limit is None:
        return str(metric)
    band_start = properties.get("band_start_limit")
    if band_start is not None:
        return "{} {}-{}".format(metric, band_start, threshold_limit)
    return "{} {}".format(metric, threshold_limit)


class ServiceAreaLayer:
    """One layer of a service-area result: its file and what its style needs."""

    def __init__(self, name, path, geometry_type, threshold_index, features):
        self.name = name
        self.path = path
        self.geometry_type = geometry_type
        self.threshold_index = threshold_index
        self.feature_count = len(features)
        # The origins of the features in order. More than one gives each
        # origin its own colour.
        self.origin_ids = sorted(
            {
                str((feature.get("properties") or {}).get("origin_id"))
                for feature in features
                if (feature.get("properties") or {}).get("origin_id") not in [None, ""]
            }
        )
        # The numbers of origins that reach the features, for a result of the
        # count mode. More than one gives each number its own colour.
        self.reach_counts = sorted(
            {
                (feature.get("properties") or {}).get("facilities_reachable")
                for feature in features
            }
            - {None}
        )
        # A band between two limits is drawn with a dashed line.
        self.ring_band = any(
            (feature.get("properties") or {}).get("band_start_limit") is not None
            for feature in features
        )


class ServiceAreaLayers:
    def __init__(self, analysis_id, layers):
        self.analysis_id = analysis_id
        self.layers = layers


def service_area_layers(geojson, layer_name, folder, check=None):
    """Write one GeoJSON file for each threshold and geometry type."""
    features = geojson.get("features") or []
    metadata = geojson.get("metadata") or {}
    analysis_id = metadata.get("analysis_id") or layer_name or "netweevil_service_area"

    grouped = {}
    order = []
    for feature in features:
        properties = feature.get("properties") or {}
        geometry_type = properties.get("geometry_type") or "unknown"
        key = (service_area_threshold_label(properties), geometry_type)
        if key not in grouped:
            grouped[key] = []
            order.append(key)
        grouped[key].append(feature)

    layers = []
    for threshold_index, key in enumerate(order):
        threshold_label, geometry_type = key
        name = "{} {}".format(geometry_type, threshold_label).strip()
        path = write_geojson(
            layer_file_path(folder, "{}_{}".format(analysis_id, name.replace(" ", "_"))),
            {"type": "FeatureCollection", "features": grouped[key]},
            check,
        )
        layers.append(
            ServiceAreaLayer(name, path, geometry_type, threshold_index, grouped[key])
        )
    return ServiceAreaLayers(analysis_id, layers)


def _diagnostic_level(diagnostic):
    return CRITICAL if diagnostic.get("severity") == "error" else WARNING


def analysis_messages(analysis_kind, response_json):
    """The log lines of a JSON result as `(level, text)`.

    The route annotations and the trip summary are not here. The dock adds
    them after these lines.
    """
    messages = []
    result = response_json.get("result") or {}
    for warning in result.get("warnings") or []:
        messages.append((WARNING, "{} warning: {}".format(analysis_kind, warning)))

    for diagnostic in result.get("diagnostics") or []:
        if not isinstance(diagnostic, dict):
            messages.append(
                (WARNING, "{} diagnostic: {}".format(analysis_kind, diagnostic))
            )
            continue
        messages.append(
            (
                _diagnostic_level(diagnostic),
                "{} diagnostic [{}]: {}".format(
                    analysis_kind,
                    diagnostic.get("code", "diagnostic"),
                    diagnostic.get("message", ""),
                ),
            )
        )
        for action in diagnostic.get("suggested_actions") or []:
            messages.append(
                (WARNING, "{} next action: {}".format(analysis_kind, action))
            )

    if analysis_kind == "route":
        violations = result.get("violations") or []
        messages.append(
            (
                INFO,
                "route outcome={} fallback_used={} violations={}.".format(
                    result.get("outcome", "unknown"),
                    result.get("fallback_used", False),
                    len(violations),
                ),
            )
        )
        for violation in violations:
            messages.append(
                (
                    WARNING,
                    "route violation [{}]: penalty_s={}".format(
                        violation.get("violation_type", "unknown"),
                        violation.get("penalty_s", 0.0),
                    ),
                )
            )
        return messages

    if analysis_kind == "trip":
        return messages

    if analysis_kind == "service_area":
        messages.append(
            (
                INFO,
                "service_area outcome={} processed_origins={} skipped_origins={} "
                "fallback_origins={} features={}.".format(
                    result.get("outcome", "unknown"),
                    result.get("processed_origin_count", 0),
                    result.get("skipped_origin_count", 0),
                    result.get("fallback_origin_count", 0),
                    len(result.get("features") or []),
                ),
            )
        )
        return messages

    if analysis_kind == "transit_route":
        summary = result.get("summary") or {}
        messages.append(
            (
                INFO,
                "transit_route outcome={} legs={} boardings={} total_time_s={}.".format(
                    result.get("outcome", "unknown"),
                    len(result.get("legs") or []),
                    summary.get("boarding_count", 0),
                    summary.get("total_travel_time_s"),
                ),
            )
        )
        return messages

    items = result.get("pairs") if analysis_kind == "od" else result.get("cells")
    if not isinstance(items, list):
        return messages
    counts = {}
    outcomes = {}
    fallback_count = 0
    for item in items:
        status = item.get("status", "unknown")
        counts[status] = counts.get(status, 0) + 1
        outcome = item.get("outcome", "unknown")
        outcomes[outcome] = outcomes.get(outcome, 0) + 1
        if item.get("fallback_used"):
            fallback_count += 1
    messages.append(
        (
            INFO,
            "{} summary: statuses={} outcomes={} fallback_items={}.".format(
                analysis_kind, counts, outcomes, fallback_count
            ),
        )
    )
    for item in items:
        item_diagnostics = item.get("diagnostics") or []
        if not item_diagnostics:
            continue
        item_id = item.get("pair_id") or "{}->{}".format(
            item.get("origin_id", "?"), item.get("destination_id", "?")
        )
        for diagnostic in item_diagnostics:
            messages.append(
                (
                    _diagnostic_level(diagnostic),
                    "{} item {} diagnostic [{}]: {}".format(
                        analysis_kind,
                        item_id,
                        diagnostic.get("code", "diagnostic"),
                        diagnostic.get("message", ""),
                    ),
                )
            )
            for action in diagnostic.get("suggested_actions") or []:
                messages.append(
                    (
                        WARNING,
                        "{} item {} next action: {}".format(
                            analysis_kind, item_id, action
                        ),
                    )
                )
    return messages


def geojson_messages(analysis_kind, geojson):
    """The log lines of a GeoJSON result as `(level, text)`."""
    messages = []
    metadata = geojson.get("metadata") or {}
    for warning in metadata.get("warnings") or []:
        messages.append((WARNING, "{} warning: {}".format(analysis_kind, warning)))
    features = geojson.get("features") or []
    if analysis_kind == "route" and features:
        properties = features[0].get("properties") or {}
        messages.append(
            (
                INFO,
                "route outcome={} fallback_used={} violations={}.".format(
                    properties.get("outcome", "unknown"),
                    properties.get("fallback_used", False),
                    properties.get("violation_count", 0),
                ),
            )
        )
    elif analysis_kind in ["od", "matrix"] and features:
        status_counts = {}
        outcome_counts = {}
        fallback_count = 0
        for feature in features:
            properties = feature.get("properties") or {}
            status = properties.get("status", "unknown")
            outcome = properties.get("outcome", "unknown")
            status_counts[status] = status_counts.get(status, 0) + 1
            outcome_counts[outcome] = outcome_counts.get(outcome, 0) + 1
            if properties.get("fallback_used"):
                fallback_count += 1
        messages.append(
            (
                INFO,
                "{} summary: statuses={} outcomes={} fallback_items={}.".format(
                    analysis_kind, status_counts, outcome_counts, fallback_count
                ),
            )
        )
    if metadata:
        summary = ", ".join(
            "{}={}".format(key, value)
            for key, value in metadata.items()
            if key not in ["warnings"] and value not in [None, "", []]
        )
        if summary:
            messages.append((INFO, "{} summary: {}.".format(analysis_kind, summary)))
    return messages


def limit_messages(messages, saved_path=None):
    """At most `MAX_MESSAGES` lines, with a note about the rest."""
    if len(messages) <= MAX_MESSAGES:
        return messages
    note = "{} more message(s) are not shown.".format(len(messages) - MAX_MESSAGES)
    if saved_path is not None:
        note += " The saved response has them all: {}".format(saved_path)
    return messages[:MAX_MESSAGES] + [(WARNING, note)]


class PreparedResult:
    """What the dock needs on the GUI thread to show a saved result."""

    def __init__(self, saved_path):
        self.saved_path = saved_path
        # `(level, text)` lines for the log, in order.
        self.messages = []
        # A route, transit or trip result. The dock builds its layers.
        self.document = None
        # One GeoJSON file to load as one layer.
        self.layer_path = None
        # A `ServiceAreaLayers` to load as a group.
        self.service_area = None


def prepare_analysis_result(
    analysis_kind, saved_path, content_type, layer_name, temp_dir, check=None
):
    """Read a saved answer and write the files of its layers.

    Runs on a worker thread and uses no QGIS object. Raises `ResultError`
    when the answer cannot be read.
    """
    saved_path = Path(saved_path)
    prepared = PreparedResult(saved_path)
    try:
        size_bytes = saved_path.stat().st_size
    except OSError:
        size_bytes = 0
    large_service_area = (
        analysis_kind == "service_area" and size_bytes > SERVICE_AREA_DIRECT_LOAD_BYTES
    )

    if "geo+json" in content_type or saved_path.suffix.lower() == ".geojson":
        if large_service_area:
            prepared.messages.append(
                (
                    WARNING,
                    "Service-area GeoJSON is {:.1f} MB; loading it directly to avoid "
                    "duplicating it in memory.".format(size_bytes / (1024 * 1024)),
                )
            )
            prepared.layer_path = saved_path
            return prepared
        try:
            geojson = read_json_file(saved_path, check)
            if not isinstance(geojson, dict):
                raise ValueError("the response is not a GeoJSON object")
        except (OSError, ValueError) as exc:
            prepared.messages.append(
                (
                    WARNING,
                    "Failed to parse GeoJSON response for logging; loading the raw "
                    "layer instead: {}".format(exc),
                )
            )
            prepared.layer_path = saved_path
            return prepared
        prepared.messages = limit_messages(
            geojson_messages(analysis_kind, geojson), saved_path
        )
        if analysis_kind == "service_area":
            prepared.service_area = service_area_layers(
                geojson, layer_name, temp_dir, check
            )
        else:
            prepared.layer_path = saved_path
        return prepared

    if large_service_area:
        prepared.messages.append(
            (
                WARNING,
                "Service-area JSON is {:.1f} MB; saved it but skipped automatic layer "
                "conversion to avoid memory pressure. Use GeoJSON output for direct "
                "loading of very large service areas.".format(size_bytes / (1024 * 1024)),
            )
        )
        return prepared

    try:
        response_json = read_json_file(saved_path, check)
        if not isinstance(response_json, dict):
            raise ValueError("the response is not a JSON object")
    except (OSError, ValueError) as exc:
        raise ResultError("Failed to parse API JSON response: {}".format(exc))

    if analysis_kind in ("route", "transit_route", "trip"):
        prepared.document = response_json
        return prepared

    prepared.messages = limit_messages(
        analysis_messages(analysis_kind, response_json), saved_path
    )
    geojson = analysis_json_to_geojson(analysis_kind, response_json)
    if geojson is None:
        prepared.messages.append(
            (
                WARNING,
                "Response saved, but no spatial geometry could be built from the "
                "API result.",
            )
        )
        return prepared
    if analysis_kind == "service_area":
        prepared.service_area = service_area_layers(geojson, layer_name, temp_dir, check)
    else:
        prepared.layer_path = write_geojson(
            layer_file_path(temp_dir, layer_name), geojson, check
        )
    return prepared
