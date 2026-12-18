"""Response-to-layer conversion, styling, grouping, and diagnostics logging."""

import math
from itertools import islice
from pathlib import Path

from qgis.core import (
    QgsCategorizedSymbolRenderer,
    QgsDistanceArea,
    QgsFillSymbol,
    QgsLineSymbol,
    QgsMarkerSymbol,
    QgsPalLayerSettings,
    QgsPointXY,
    QgsProject,
    QgsRendererCategory,
    QgsTextBufferSettings,
    QgsTextFormat,
    QgsVectorLayer,
    QgsVectorLayerSimpleLabeling,
    QgsWkbTypes,
)

from . import result_data
from .compat import (
    GEOM_LINE,
    GEOM_POINT,
    MSG_CRITICAL,
    MSG_INFO,
    MSG_WARNING,
    vector_temporal_mode_instant,
)
from .request_runner import RequestRunner, format_elapsed

ANALYSIS_TITLES = {
    "route": "Route",
    "transit_route": "Transit route",
    "od": "OD",
    "matrix": "Matrix",
    "service_area": "Service area",
    "trip": "Trip",
}
MESSAGE_LEVELS = {
    result_data.INFO: MSG_INFO,
    result_data.WARNING: MSG_WARNING,
    result_data.CRITICAL: MSG_CRITICAL,
}
TEMPORAL_FIELD_CANDIDATES = (
    "departure_time",
    "frame_datetime",
    "datetime",
    "frame_time",
    "timestamp",
    "entry_time",
)


class ResultsMixin:
    def start_api_request(
        self,
        endpoint,
        payload,
        output_path,
        layer_name,
        analysis_kind,
        response_format_override=None,
        on_success=None,
    ):
        """Send an analysis request on a worker thread and load its result.

        Returns True when the request was started. The worker saves the
        answer, reads it and writes the layer files. The layers are created
        on the GUI thread, and `on_success()` is called after that.
        """
        url = self.service_url(
            endpoint,
            include_format=True,
            response_format=response_format_override,
        )
        temp_dir = self.temp_layers_dir

        def prepare(download):
            return result_data.prepare_analysis_result(
                analysis_kind,
                download.path,
                download.content_type,
                layer_name,
                temp_dir,
                download.check_cancelled,
            )

        runner = RequestRunner(
            url,
            payload=payload,
            output_path=self.resolve_local_path(output_path),
            progress_url=self.service_url("/v1/progress"),
            timeout_s=self.timeout_seconds(),
            postprocess=prepare,
        )
        title = ANALYSIS_TITLES.get(analysis_kind, analysis_kind)
        started = self.start_request(
            title,
            runner,
            lambda result: self.finish_api_request(
                result, title, analysis_kind, layer_name, on_success
            ),
            finishing="loading the layers",
        )
        if started:
            self.log("POST {}".format(url))
        return started

    def finish_api_request(self, result, title, analysis_kind, layer_name, on_success):
        """The end of an analysis request, on the GUI thread."""
        if result.path is not None:
            self.log("Saved API response to {}".format(result.path))
        if result.cancelled:
            self.log(
                "{} request cancelled after {}.".format(
                    title, format_elapsed(result.elapsed_s)
                )
            )
            return
        if not result.ok:
            if isinstance(result.error, result_data.ResultError):
                self.alert(str(result.error))
            else:
                self.alert(result.error_message())
            return
        self.load_prepared_result(result.value, analysis_kind, layer_name)
        if on_success is not None:
            on_success()

    def load_prepared_result(self, prepared, analysis_kind, layer_name):
        """Create the layers of a result that the worker has read."""
        self.log_messages(prepared.messages)
        if prepared.document is not None:
            self.log_analysis_messages(analysis_kind, prepared.document)
            if analysis_kind == "route":
                self.load_route_layers(prepared.document, layer_name)
            elif analysis_kind == "transit_route":
                self.load_transit_route_layers(prepared.document, layer_name)
            else:
                self.load_trip_layers(prepared.document, layer_name)
            return
        if prepared.service_area is not None:
            self.add_service_area_layers(prepared.service_area)
            return
        if prepared.layer_path is not None:
            loaded_layer = self.load_output_layer(prepared.layer_path, layer_name)
            if loaded_layer is not None:
                self.set_last_output_layers([loaded_layer])

    def log_messages(self, messages):
        for level, message in messages:
            self.log(message, MESSAGE_LEVELS[level])

    def json_text(self, value):
        return result_data.json_text(value)

    def route_summary_feature_collection(self, service, result):
        summary = result.get("summary") or {}
        geometry = result.get("geometry")
        features = [
            {
                "type": "Feature",
                "geometry": self.item_geometry(geometry),
                "properties": {
                    "dataset_id": service.get("dataset_id"),
                    "profile_id": service.get("profile_id"),
                    "route_id": result.get("route_id"),
                    "route_rank": 0,
                    "alternative_index": None,
                    "outcome": result.get("outcome"),
                    "fallback_used": result.get("fallback_used"),
                    "network_distance_m": summary.get("network_distance_m"),
                    "network_travel_time_s": summary.get("network_travel_time_s"),
                    "network_generalized_cost": summary.get("network_generalized_cost"),
                    "components_json": self.json_text(summary.get("components") or {}),
                    "waiting_time_s": summary.get("waiting_time_s"),
                    "departure_time": summary.get("departure_time"),
                    "arrival_time": summary.get("arrival_time"),
                    "scenario_id": summary.get("scenario_id"),
                    "illegal_movement_penalty_s": summary.get("illegal_movement_penalty_s"),
                    "illegal_movement_penalty_cost": summary.get("illegal_movement_penalty_cost"),
                    "violation_count": summary.get("violation_count"),
                    "violation_types_json": self.json_text(summary.get("violation_types") or []),
                    "total_distance_m": summary.get("total_distance_m"),
                    "total_travel_time_s": summary.get("total_travel_time_s"),
                    "total_generalized_cost": summary.get("total_generalized_cost"),
                    "segment_count": summary.get("segment_count"),
                    "origin_point_id": result.get("origin", {}).get("point_id"),
                    "destination_point_id": result.get("destination", {}).get("point_id"),
                    "origin_component_id": result.get("origin", {}).get("component_id"),
                    "destination_component_id": result.get("destination", {}).get("component_id"),
                    "origin_snap_distance_m": result.get("origin", {}).get("snap_distance_m"),
                    "destination_snap_distance_m": result.get("destination", {}).get("snap_distance_m"),
                    "origin_hop_distance_m": result.get("origin_hop_distance_m"),
                    "destination_hop_distance_m": result.get("destination_hop_distance_m"),
                    "warnings_json": self.json_text(result.get("warnings") or []),
                },
            }
        ]
        features[0]["properties"].update(self.route_annotation_properties(result))
        for alternative in result.get("alternatives") or []:
            alt_summary = alternative.get("summary") or {}
            features.append(
                {
                    "type": "Feature",
                    "geometry": self.item_geometry(alternative.get("geometry")),
                    "properties": {
                        "dataset_id": service.get("dataset_id"),
                        "profile_id": service.get("profile_id"),
                        "route_id": result.get("route_id"),
                        "route_rank": alternative.get("rank"),
                        "alternative_index": alternative.get("alternative_index"),
                        "total_distance_m": alt_summary.get("total_distance_m"),
                        "total_travel_time_s": alt_summary.get("total_travel_time_s"),
                        "total_generalized_cost": alt_summary.get("total_generalized_cost"),
                        "components_json": self.json_text(
                            alt_summary.get("components") or {}
                        ),
                        "waiting_time_s": alt_summary.get("waiting_time_s"),
                        "departure_time": alt_summary.get("departure_time"),
                        "arrival_time": alt_summary.get("arrival_time"),
                        "scenario_id": alt_summary.get("scenario_id"),
                        "violation_count": alt_summary.get("violation_count"),
                        "violation_types_json": self.json_text(
                            alt_summary.get("violation_types") or []
                        ),
                        "segment_count": alt_summary.get("segment_count"),
                        "warnings_json": self.json_text(alternative.get("warnings") or []),
                    },
                }
            )
        return {
            "type": "FeatureCollection",
            "features": features,
        }

    def route_annotation_properties(self, result):
        """Flat route attributes for returns.admin_areas / returns.elevation."""
        properties = {}
        regions = result.get("regions")
        if isinstance(regions, dict):
            spans = regions.get("spans") or []
            properties["border_crossing_count"] = regions.get("border_crossing_count")
            properties["timezones"] = ", ".join(
                str(zone) for zone in regions.get("timezones") or []
            )
            properties["countries"] = ", ".join(
                self.unique_in_order(
                    span.get("country_code") or span.get("country_name")
                    for span in spans
                )
            )
            properties["states"] = ", ".join(
                self.unique_in_order(
                    span.get("state_code") or span.get("state_name") for span in spans
                )
            )
            properties["region_span_count"] = len(spans)
        elevation = result.get("elevation")
        if isinstance(elevation, dict):
            for key in [
                "ascent_m",
                "descent_m",
                "min_elevation_m",
                "max_elevation_m",
                "max_uphill_grade",
                "max_downhill_grade",
                "vertical_datum",
            ]:
                properties[key] = elevation.get(key)
        return properties

    def unique_in_order(self, values):
        seen = []
        for value in values:
            if value in [None, ""] or value in seen:
                continue
            seen.append(value)
        return [str(value) for value in seen]

    def route_region_feature_collection(self, service, result):
        regions = result.get("regions")
        spans = (regions.get("spans") or []) if isinstance(regions, dict) else []
        if not spans:
            return {"type": "FeatureCollection", "features": []}
        span_geometries = self.split_route_geometry_by_distance(
            result.get("geometry") or [],
            [span.get("distance_m") or 0 for span in spans],
        )
        features = []
        for index, span in enumerate(spans, start=1):
            geometry = None
            if index - 1 < len(span_geometries):
                geometry = self.item_geometry(span_geometries[index - 1])
            features.append(
                {
                    "type": "Feature",
                    "geometry": geometry,
                    "properties": {
                        "dataset_id": service.get("dataset_id"),
                        "profile_id": service.get("profile_id"),
                        "route_id": result.get("route_id"),
                        "span_index": index,
                        "country_code": span.get("country_code"),
                        "country_name": span.get("country_name"),
                        "state_code": span.get("state_code"),
                        "state_name": span.get("state_name"),
                        "driving_side": span.get("driving_side"),
                        "start_distance_m": span.get("start_distance_m"),
                        "distance_m": span.get("distance_m"),
                    },
                }
            )
        return {"type": "FeatureCollection", "features": features}

    def route_elevation_feature_collection(self, service, result):
        elevation = result.get("elevation")
        points = (elevation.get("points") or []) if isinstance(elevation, dict) else []
        # Skip the table when the dataset has no heights at all.
        if not any(len(sample or []) > 1 and sample[1] is not None for sample in points):
            return {"type": "FeatureCollection", "features": []}
        # Profile samples are one per route vertex; only place them on the map
        # when the returned geometry has exactly those vertices.
        coordinates = result.get("geometry") or []
        on_vertices = len(coordinates) == len(points)
        features = []
        for index, sample in enumerate(points):
            sample = sample or []
            distance_m = sample[0] if len(sample) > 0 else None
            elevation_m = sample[1] if len(sample) > 1 else None
            geometry = None
            if on_vertices:
                geometry = {"type": "Point", "coordinates": list(coordinates[index])}
            features.append(
                {
                    "type": "Feature",
                    "geometry": geometry,
                    "properties": {
                        "route_id": result.get("route_id"),
                        "sample_index": index,
                        "distance_m": distance_m,
                        "elevation_m": elevation_m,
                        "vertical_datum": elevation.get("vertical_datum"),
                    },
                }
            )
        return {"type": "FeatureCollection", "features": features}

    def route_distance_area(self):
        distance = QgsDistanceArea()
        try:
            distance.setSourceCrs(
                self.wgs84,
                QgsProject.instance().transformContext(),
            )
        except Exception:
            pass
        try:
            distance.setEllipsoid("WGS84")
        except Exception:
            pass
        return distance

    def point_at_distance(self, coordinates, cumulative_lengths, distance_m):
        if distance_m <= 0.0:
            return list(coordinates[0])
        if distance_m >= cumulative_lengths[-1]:
            return list(coordinates[-1])
        for index in range(len(cumulative_lengths) - 1):
            start_distance = cumulative_lengths[index]
            end_distance = cumulative_lengths[index + 1]
            if distance_m <= end_distance + 1.0e-9:
                if end_distance - start_distance <= 1.0e-9:
                    return list(coordinates[index + 1])
                ratio = (distance_m - start_distance) / (end_distance - start_distance)
                start = coordinates[index]
                end = coordinates[index + 1]
                dimensions = min(len(start), len(end))
                return [
                    start[dimension]
                    + (end[dimension] - start[dimension]) * ratio
                    for dimension in range(dimensions)
                ]
        return list(coordinates[-1])

    def dedupe_coordinates(self, coordinates):
        if not coordinates:
            return coordinates
        deduped = [coordinates[0]]
        for coordinate in coordinates[1:]:
            previous = deduped[-1]
            if len(previous) != len(coordinate) or any(
                abs(previous[index] - coordinate[index]) > 1.0e-12
                for index in range(min(len(previous), len(coordinate)))
            ):
                deduped.append(coordinate)
        return deduped

    def slice_route_geometry(self, coordinates, cumulative_lengths, start_m, end_m):
        if not coordinates:
            return None
        if end_m <= start_m + 1.0e-9:
            point = self.point_at_distance(coordinates, cumulative_lengths, start_m)
            return [point, point]
        sliced = [self.point_at_distance(coordinates, cumulative_lengths, start_m)]
        for index in range(1, len(coordinates) - 1):
            distance_m = cumulative_lengths[index]
            if start_m < distance_m < end_m:
                sliced.append(list(coordinates[index]))
        sliced.append(self.point_at_distance(coordinates, cumulative_lengths, end_m))
        return self.dedupe_coordinates(sliced)

    def split_route_geometry_by_distance(self, coordinates, segment_lengths_m):
        if len(coordinates) < 2 or not segment_lengths_m:
            return [None for _ in segment_lengths_m]
        distance = self.route_distance_area()
        cumulative_lengths = [0.0]
        for start, end in zip(coordinates, coordinates[1:]):
            horizontal_distance = distance.measureLine(
                QgsPointXY(start[0], start[1]),
                QgsPointXY(end[0], end[1]),
            )
            segment_distance = horizontal_distance
            if len(start) >= 3 and len(end) >= 3:
                try:
                    start_z = float(start[2])
                    end_z = float(end[2])
                except (TypeError, ValueError):
                    pass
                else:
                    if math.isfinite(start_z) and math.isfinite(end_z):
                        segment_distance = math.hypot(
                            horizontal_distance,
                            end_z - start_z,
                        )
            cumulative_lengths.append(cumulative_lengths[-1] + max(segment_distance, 0.0))
        total_geometry_length = cumulative_lengths[-1]
        total_segment_length = sum(max(float(length), 0.0) for length in segment_lengths_m)
        if total_geometry_length <= 0.0 or total_segment_length <= 0.0:
            return [None for _ in segment_lengths_m]
        scale = total_geometry_length / total_segment_length
        segment_geometries = []
        start_m = 0.0
        for index, length_m in enumerate(segment_lengths_m):
            scaled_length = max(float(length_m), 0.0) * scale
            end_m = total_geometry_length if index == len(segment_lengths_m) - 1 else min(
                total_geometry_length, start_m + scaled_length
            )
            segment_geometries.append(
                self.slice_route_geometry(
                    coordinates,
                    cumulative_lengths,
                    start_m,
                    end_m,
                )
            )
            start_m = end_m
        return segment_geometries

    def route_segment_feature_collection(self, service, result):
        segments = result.get("segments") or []
        if not segments:
            return {"type": "FeatureCollection", "features": []}
        route_geometry = result.get("geometry") or []
        segment_geometries = self.split_route_geometry_by_distance(
            route_geometry,
            [segment.get("length_m") or 0 for segment in segments],
        )
        features = []
        for index, segment in enumerate(segments, start=1):
            geometry = None
            if index - 1 < len(segment_geometries):
                geometry = self.item_geometry(segment_geometries[index - 1])
            features.append(
                {
                    "type": "Feature",
                    "geometry": geometry,
                    "properties": {
                        "dataset_id": service.get("dataset_id"),
                        "profile_id": service.get("profile_id"),
                        "route_id": result.get("route_id"),
                        "segment_index": index,
                        "edge_id": segment.get("edge_id"),
                        "from_node_id": segment.get("from_node_id"),
                        "to_node_id": segment.get("to_node_id"),
                        "source_way_id": segment.get("source_way_id"),
                        "length_m": segment.get("length_m"),
                        "travel_time_s": segment.get("travel_time_s"),
                        "generalized_cost": segment.get("generalized_cost"),
                        "components_json": self.json_text(
                            segment.get("components") or {}
                        ),
                        "waiting_time_s": segment.get("waiting_time_s"),
                        "entry_time": segment.get("entry_time"),
                        "exit_time": segment.get("exit_time"),
                        "road_class": segment.get("road_class"),
                        "surface": segment.get("surface"),
                        "name": segment.get("name"),
                        "violation_type": segment.get("violation_type"),
                    },
                }
            )
        return {"type": "FeatureCollection", "features": features}

    def route_hop_feature_collection(self, service, result):
        features = []
        for index, hop in enumerate(result.get("hop_segments") or [], start=1):
            features.append(
                {
                    "type": "Feature",
                    "geometry": self.item_geometry(hop.get("geometry")),
                    "properties": {
                        "dataset_id": service.get("dataset_id"),
                        "profile_id": service.get("profile_id"),
                        "route_id": result.get("route_id"),
                        "hop_index": index,
                        "endpoint": hop.get("endpoint"),
                        "distance_m": hop.get("distance_m"),
                    },
                }
            )
        return {"type": "FeatureCollection", "features": features}

    def route_violation_feature_collection(self, service, result):
        features = []
        for index, violation in enumerate(result.get("violations") or [], start=1):
            features.append(
                {
                    "type": "Feature",
                    "geometry": None,
                    "properties": {
                        "dataset_id": service.get("dataset_id"),
                        "profile_id": service.get("profile_id"),
                        "route_id": result.get("route_id"),
                        "violation_index": index,
                        "violation_type": violation.get("violation_type"),
                        "edge_id": violation.get("edge_id"),
                        "from_edge_id": violation.get("from_edge_id"),
                        "to_edge_id": violation.get("to_edge_id"),
                        "distance_m": violation.get("distance_m"),
                        "penalty_s": violation.get("penalty_s"),
                        "penalty_generalized_cost": violation.get(
                            "penalty_generalized_cost"
                        ),
                    },
                }
            )
        return {"type": "FeatureCollection", "features": features}

    def route_breakdown_feature_collection(
        self,
        service,
        result,
        breakdown_type,
        breakdown_values,
    ):
        features = []
        for category, metrics in sorted((breakdown_values or {}).items()):
            features.append(
                {
                    "type": "Feature",
                    "geometry": None,
                    "properties": {
                        "dataset_id": service.get("dataset_id"),
                        "profile_id": service.get("profile_id"),
                        "route_id": result.get("route_id"),
                        "breakdown_type": breakdown_type,
                        "category": category,
                        "distance_m": (metrics or {}).get("distance_m"),
                        "time_s": (metrics or {}).get("time_s"),
                    },
                }
            )
        return {"type": "FeatureCollection", "features": features}

    def transit_route_coordinates(self, result):
        coordinates = []
        for leg in result.get("legs") or []:
            geometry = leg.get("geometry") or []
            if not geometry:
                continue
            if coordinates and geometry[0] == coordinates[-1]:
                coordinates.extend(geometry[1:])
            else:
                coordinates.extend(geometry)
        return self.dedupe_coordinates(coordinates)

    def transit_summary_feature_collection(self, service, result):
        time_context = result.get("time_context") or {}
        summary = result.get("summary") or {}
        coordinates = self.transit_route_coordinates(result)
        features = [
            {
                "type": "Feature",
                "geometry": self.item_geometry(coordinates),
                "properties": {
                    "feed_id": service.get("feed_id"),
                    "agency_timezone": time_context.get("agency_timezone"),
                    "time_origin_unix_s": time_context.get("time_origin_unix_s"),
                    "service_start_date": service.get("service_start_date"),
                    "service_days": service.get("service_days"),
                    "route_engine": service.get("route_engine"),
                    "route_id": result.get("route_id"),
                    "route_rank": 0,
                    "alternative_index": None,
                    "outcome": result.get("outcome"),
                    "departure_s": summary.get("departure_s"),
                    "arrival_s": summary.get("arrival_s"),
                    "total_travel_time_s": summary.get("total_travel_time_s"),
                    "transit_time_s": summary.get("transit_time_s"),
                    "access_egress_time_s": summary.get("access_egress_time_s"),
                    "transfer_time_s": summary.get("transfer_time_s"),
                    "wait_time_s": summary.get("wait_time_s"),
                    "boarding_count": summary.get("boarding_count"),
                    "diagnostics_json": self.json_text(result.get("diagnostics") or []),
                },
            }
        ]
        for alternative in result.get("alternatives") or []:
            alt_summary = alternative.get("summary") or {}
            features.append(
                {
                    "type": "Feature",
                    "geometry": self.item_geometry(self.transit_route_coordinates(alternative)),
                    "properties": {
                        "feed_id": service.get("feed_id"),
                        "agency_timezone": time_context.get("agency_timezone"),
                        "time_origin_unix_s": time_context.get("time_origin_unix_s"),
                        "service_start_date": service.get("service_start_date"),
                        "service_days": service.get("service_days"),
                        "route_engine": service.get("route_engine"),
                        "route_id": result.get("route_id"),
                        "route_rank": alternative.get("rank"),
                        "alternative_index": alternative.get("alternative_index"),
                        "departure_s": alt_summary.get("departure_s"),
                        "arrival_s": alt_summary.get("arrival_s"),
                        "total_travel_time_s": alt_summary.get("total_travel_time_s"),
                        "transit_time_s": alt_summary.get("transit_time_s"),
                        "access_egress_time_s": alt_summary.get("access_egress_time_s"),
                        "transfer_time_s": alt_summary.get("transfer_time_s"),
                        "wait_time_s": alt_summary.get("wait_time_s"),
                        "boarding_count": alt_summary.get("boarding_count"),
                    },
                }
            )
        return {
            "type": "FeatureCollection",
            "features": features,
        }

    def transit_leg_feature_collection(self, service, result):
        time_context = result.get("time_context") or {}
        features = []
        for index, leg in enumerate(result.get("legs") or [], start=1):
            features.append(
                {
                    "type": "Feature",
                    "geometry": self.item_geometry(leg.get("geometry")),
                    "properties": {
                        "feed_id": service.get("feed_id"),
                        "agency_timezone": time_context.get("agency_timezone"),
                        "time_origin_unix_s": time_context.get("time_origin_unix_s"),
                        "route_id": result.get("route_id"),
                        "leg_index": index,
                        "leg_type": leg.get("leg_type"),
                        "from_id": leg.get("from_id"),
                        "to_id": leg.get("to_id"),
                        "from_name": leg.get("from_name"),
                        "to_name": leg.get("to_name"),
                        "departure_s": leg.get("departure_s"),
                        "arrival_s": leg.get("arrival_s"),
                        "duration_s": (
                            leg.get("arrival_s") - leg.get("departure_s")
                            if leg.get("arrival_s") is not None
                            and leg.get("departure_s") is not None
                            else None
                        ),
                        "mode": leg.get("mode"),
                        "street_mode": leg.get("street_mode"),
                        "gtfs_route_id": leg.get("route_id"),
                        "route_short_name": leg.get("route_short_name"),
                        "trip_id": leg.get("trip_id"),
                        "headsign": leg.get("headsign"),
                    },
                }
            )
        for alternative in result.get("alternatives") or []:
            for index, leg in enumerate(alternative.get("legs") or [], start=1):
                features.append(
                    {
                        "type": "Feature",
                        "geometry": self.item_geometry(leg.get("geometry")),
                        "properties": {
                            "feed_id": service.get("feed_id"),
                            "agency_timezone": time_context.get("agency_timezone"),
                            "time_origin_unix_s": time_context.get("time_origin_unix_s"),
                            "route_id": result.get("route_id"),
                            "route_rank": alternative.get("rank"),
                            "alternative_index": alternative.get("alternative_index"),
                            "leg_index": index,
                            "leg_type": leg.get("leg_type"),
                            "from_id": leg.get("from_id"),
                            "to_id": leg.get("to_id"),
                            "from_name": leg.get("from_name"),
                            "to_name": leg.get("to_name"),
                            "departure_s": leg.get("departure_s"),
                            "arrival_s": leg.get("arrival_s"),
                            "duration_s": (
                                leg.get("arrival_s") - leg.get("departure_s")
                                if leg.get("arrival_s") is not None
                                and leg.get("departure_s") is not None
                                else None
                            ),
                            "mode": leg.get("mode"),
                            "street_mode": leg.get("street_mode"),
                            "gtfs_route_id": leg.get("route_id"),
                            "route_short_name": leg.get("route_short_name"),
                            "trip_id": leg.get("trip_id"),
                            "headsign": leg.get("headsign"),
                        },
                    }
                )
        return {"type": "FeatureCollection", "features": features}

    def transit_stop_feature_collection(self, service, result):
        time_context = result.get("time_context") or {}
        features = []
        for stop in result.get("stops") or []:
            features.append(
                {
                    "type": "Feature",
                    "geometry": {
                        "type": "Point",
                        "coordinates": [stop.get("lon"), stop.get("lat")],
                    },
                    "properties": {
                        "feed_id": service.get("feed_id"),
                        "agency_timezone": time_context.get("agency_timezone"),
                        "time_origin_unix_s": time_context.get("time_origin_unix_s"),
                        "route_id": result.get("route_id"),
                        "sequence": stop.get("sequence"),
                        "stop_id": stop.get("stop_id"),
                        "stop_name": stop.get("stop_name"),
                        "arrival_s": stop.get("arrival_s"),
                        "departure_s": stop.get("departure_s"),
                        "mode": stop.get("mode"),
                        "gtfs_route_id": stop.get("route_id"),
                        "route_short_name": stop.get("route_short_name"),
                        "trip_id": stop.get("trip_id"),
                        "headsign": stop.get("headsign"),
                    },
                }
            )
        return {"type": "FeatureCollection", "features": features}

    def transit_stop_segment_feature_collection(self, service, result):
        time_context = result.get("time_context") or {}
        features = []
        for segment in result.get("stop_segments") or []:
            features.append(
                {
                    "type": "Feature",
                    "geometry": self.item_geometry(segment.get("geometry")),
                    "properties": {
                        "feed_id": service.get("feed_id"),
                        "agency_timezone": time_context.get("agency_timezone"),
                        "time_origin_unix_s": time_context.get("time_origin_unix_s"),
                        "route_id": result.get("route_id"),
                        "segment_index": segment.get("segment_index"),
                        "from_stop_id": segment.get("from_stop_id"),
                        "to_stop_id": segment.get("to_stop_id"),
                        "from_stop_name": segment.get("from_stop_name"),
                        "to_stop_name": segment.get("to_stop_name"),
                        "departure_s": segment.get("departure_s"),
                        "arrival_s": segment.get("arrival_s"),
                        "duration_s": segment.get("duration_s"),
                        "mode": segment.get("mode"),
                        "gtfs_route_id": segment.get("route_id"),
                        "route_short_name": segment.get("route_short_name"),
                        "trip_id": segment.get("trip_id"),
                        "headsign": segment.get("headsign"),
                    },
                }
            )
        return {"type": "FeatureCollection", "features": features}

    def apply_route_line_style(self, layer, color, width, line_style="solid"):
        if QgsWkbTypes.geometryType(layer.wkbType()) != GEOM_LINE:
            return
        symbol = QgsLineSymbol.createSimple(
            {
                "line_color": color,
                "line_width": str(width),
                "line_style": line_style,
            }
        )
        layer.renderer().setSymbol(symbol)
        layer.triggerRepaint()

    def apply_transit_leg_style(self, layer):
        if QgsWkbTypes.geometryType(layer.wkbType()) != GEOM_LINE:
            return
        specs = {
            "indoor": ("#7048e8", "dot"),
            "access": ("#2b8a3e", "dash"),
            "egress": ("#2b8a3e", "dash"),
            "transfer": ("#d9480f", "dot"),
            "transit": ("#1971c2", "solid"),
        }
        categories = []
        for leg_type, (color, line_style) in specs.items():
            symbol = QgsLineSymbol.createSimple(
                {
                    "line_color": color,
                    "line_width": "1.0" if leg_type == "transit" else "0.8",
                    "line_style": line_style,
                }
            )
            categories.append(QgsRendererCategory(leg_type, symbol, leg_type))
        layer.setRenderer(QgsCategorizedSymbolRenderer("leg_type", categories))
        layer.triggerRepaint()

    def apply_transit_stop_style(self, layer):
        if QgsWkbTypes.geometryType(layer.wkbType()) != GEOM_POINT:
            return
        symbol = QgsMarkerSymbol.createSimple(
            {
                "name": "circle",
                "color": "#ffffff",
                "outline_color": "#1971c2",
                "outline_width": "0.6",
                "size": "2.8",
            }
        )
        layer.renderer().setSymbol(symbol)
        layer.triggerRepaint()

    def create_result_group(self, name):
        root = QgsProject.instance().layerTreeRoot()
        existing_group = root.findGroup(name)
        if existing_group is not None:
            for tree_layer in existing_group.findLayers():
                QgsProject.instance().removeMapLayer(tree_layer.layerId())
            root.removeChildNode(existing_group)
        return root.insertGroup(0, name)

    def load_route_layers(self, response_json, layer_name):
        service = response_json.get("service") or {}
        result = response_json.get("result") or {}
        route_id = result.get("route_id") or layer_name or "netweevil_route"
        group = self.create_result_group(route_id)

        breakdowns = result.get("breakdowns") or {}
        layer_specs = [
            ("route", self.route_summary_feature_collection(service, result), "#0b7285", 1.4, "solid"),
            (
                "segments",
                self.route_segment_feature_collection(service, result),
                "#2b8a3e",
                0.9,
                "solid",
            ),
            (
                "hop_segments",
                self.route_hop_feature_collection(service, result),
                "#d9480f",
                1.1,
                "dash",
            ),
            (
                "violations",
                self.route_violation_feature_collection(service, result),
                None,
                None,
                None,
            ),
            (
                "road_type_breakdown",
                self.route_breakdown_feature_collection(
                    service,
                    result,
                    "road_class",
                    breakdowns.get("road_class"),
                ),
                None,
                None,
                None,
            ),
            (
                "surface_breakdown",
                self.route_breakdown_feature_collection(
                    service,
                    result,
                    "surface",
                    breakdowns.get("surface"),
                ),
                None,
                None,
                None,
            ),
            (
                "regions",
                self.route_region_feature_collection(service, result),
                "#862e9c",
                1.0,
                "dash",
            ),
            (
                "elevation_profile",
                self.route_elevation_feature_collection(service, result),
                None,
                None,
                None,
            ),
        ]

        loaded_layers = []
        for sublayer_name, geojson, color, width, line_style in layer_specs:
            features = geojson.get("features") or []
            if not features:
                continue
            temp_path = self.write_temp_geojson(
                "{}_{}".format(route_id, sublayer_name),
                geojson,
            )
            layer = QgsVectorLayer(str(temp_path), sublayer_name, "ogr")
            if not layer.isValid():
                self.log("Failed to load layer {}".format(temp_path), MSG_WARNING)
                continue
            if color is not None:
                self.apply_route_line_style(layer, color, width, line_style)
            self.configure_temporal_layer(layer)
            QgsProject.instance().addMapLayer(layer, False)
            group.addLayer(layer)
            loaded_layers.append(layer)
            self.log(
                "Loaded route layer '{}' with {} feature(s).".format(
                    sublayer_name, len(features)
                )
            )

        if loaded_layers:
            self.set_last_output_layers(loaded_layers)
        else:
            self.log("Route response had no loadable layers or tables.", MSG_WARNING)

    def load_transit_route_layers(self, response_json, layer_name):
        service = response_json.get("service") or {}
        result = response_json.get("result") or {}
        route_id = result.get("route_id") or layer_name or "netweevil_transit"
        group = self.create_result_group(route_id)

        layer_specs = [
            (
                "transit_route",
                self.transit_summary_feature_collection(service, result),
                "#0b7285",
                1.6,
                "solid",
            ),
            ("legs", self.transit_leg_feature_collection(service, result), None, None, None),
            (
                "stop_segments",
                self.transit_stop_segment_feature_collection(service, result),
                "#7048e8",
                0.8,
                "solid",
            ),
            (
                "stops",
                self.transit_stop_feature_collection(service, result),
                None,
                None,
                None,
            ),
        ]

        loaded_layers = []
        for sublayer_name, geojson, color, width, line_style in layer_specs:
            features = geojson.get("features") or []
            if not features:
                continue
            temp_path = self.write_temp_geojson(
                "{}_{}".format(route_id, sublayer_name),
                geojson,
            )
            layer = QgsVectorLayer(str(temp_path), sublayer_name, "ogr")
            if not layer.isValid():
                self.log("Failed to load layer {}".format(temp_path), MSG_WARNING)
                continue
            if sublayer_name == "legs":
                self.apply_transit_leg_style(layer)
            elif sublayer_name == "stops":
                self.apply_transit_stop_style(layer)
            elif color is not None:
                self.apply_route_line_style(layer, color, width, line_style)
            QgsProject.instance().addMapLayer(layer, False)
            group.addLayer(layer)
            loaded_layers.append(layer)
            self.log(
                "Loaded transit layer '{}' with {} feature(s).".format(
                    sublayer_name, len(features)
                )
            )

        if loaded_layers:
            self.set_last_output_layers(loaded_layers)
        else:
            self.log("Transit route response had no loadable layers.", MSG_WARNING)

    def analysis_json_to_geojson(self, analysis_kind, response_json):
        return result_data.analysis_json_to_geojson(analysis_kind, response_json)

    def item_geometry(self, coordinates):
        return result_data.item_geometry(coordinates)

    def write_temp_geojson(self, layer_name, geojson):
        return result_data.write_geojson(
            result_data.layer_file_path(self.temp_layers_dir, layer_name), geojson
        )

    def load_output_layer(self, output_path, layer_name=None):
        output_path = Path(output_path)
        display_name = layer_name or output_path.stem
        self.remove_existing_result_layer(display_name)
        layer = QgsVectorLayer(str(output_path), display_name, "ogr")
        if not layer.isValid():
            self.log("Failed to load layer {}".format(output_path), MSG_WARNING)
            return None
        QgsProject.instance().addMapLayer(layer, False)
        QgsProject.instance().layerTreeRoot().insertLayer(0, layer)
        self.configure_temporal_layer(layer)
        self.log("Loaded layer {}".format(output_path))
        return layer

    def configure_temporal_layer(self, layer, preferred_field=None):
        """Enable feature-instant animation when an output exposes frame time."""
        if layer is None or not hasattr(layer, "temporalProperties"):
            return False
        field_names = {field.name() for field in layer.fields()}
        candidates = []
        if preferred_field:
            candidates.append(preferred_field)
        candidates.extend(TEMPORAL_FIELD_CANDIDATES)
        sample_features = list(islice(layer.getFeatures(), 32))
        temporal_field = None
        for candidate in candidates:
            if candidate not in field_names:
                continue
            for feature in sample_features:
                value = feature[candidate]
                if value is None or str(value).strip().upper() in ("", "NULL"):
                    continue
                temporal_field = candidate
                break
            if temporal_field is not None:
                break
        if temporal_field is None:
            return False
        try:
            properties = layer.temporalProperties()
            properties.setMode(vector_temporal_mode_instant())
            properties.setStartField(temporal_field)
            properties.setIsActive(True)
        except Exception as exc:
            self.log(
                "Loaded '{}', but automatic temporal setup on '{}' failed: {}".format(
                    layer.name(), temporal_field, exc
                ),
                MSG_WARNING,
            )
            return False
        self.log(
            "Temporal layer '{}' uses '{}' as its frame instant; enable the QGIS "
            "Temporal Controller to animate it.".format(layer.name(), temporal_field)
        )
        return True

    def load_service_area_layers(self, geojson, layer_name):
        self.add_service_area_layers(
            result_data.service_area_layers(geojson, layer_name, self.temp_layers_dir)
        )

    def add_service_area_layers(self, service_area):
        """Load the files of a `result_data.ServiceAreaLayers` as one group."""
        if not service_area.layers:
            self.log("Service-area response had no spatial features to load.", MSG_WARNING)
            return
        group = self.create_result_group(service_area.analysis_id)

        loaded_layers = []
        for prepared in service_area.layers:
            layer = QgsVectorLayer(str(prepared.path), prepared.name, "ogr")
            if not layer.isValid():
                self.log("Failed to load layer {}".format(prepared.path), MSG_WARNING)
                continue
            self.apply_service_area_style(layer, prepared)
            self.configure_temporal_layer(layer, "departure_time")
            QgsProject.instance().addMapLayer(layer, False)
            group.addLayer(layer)
            loaded_layers.append(layer)
            self.log(
                "Loaded service-area layer '{}' with {} feature(s).".format(
                    prepared.name, prepared.feature_count
                )
            )

        if loaded_layers:
            self.set_last_output_layers(loaded_layers)

    def service_area_threshold_label(self, properties):
        return result_data.service_area_threshold_label(properties)

    def apply_service_area_style(self, layer, prepared):
        geometry_type = prepared.geometry_type
        threshold_index = prepared.threshold_index
        base_colors = [
            "#0b6e4f",
            "#137547",
            "#1d6fa5",
            "#9f4f0f",
            "#9a275a",
            "#6358d5",
        ]
        base_color = base_colors[threshold_index % len(base_colors)]
        multiple_origins = prepared.origin_ids
        ring_band = prepared.ring_band
        category_field = "origin_id"
        category_values = multiple_origins
        # Count mode: one band per number of facilities that reach it.
        reach_counts = prepared.reach_counts
        if len(multiple_origins) <= 1 and len(reach_counts) > 1:
            category_field = "facilities_reachable"
            category_values = reach_counts

        if len(category_values) > 1:
            categories = []
            for value_index, value in enumerate(category_values):
                color = base_colors[(threshold_index + value_index) % len(base_colors)]
                if geometry_type in ("network", "segment"):
                    symbol = QgsLineSymbol.createSimple(
                        {
                            "line_color": color,
                            "line_width": "0.9",
                            "line_style": "dash" if ring_band else "solid",
                        }
                    )
                elif geometry_type == "stop":
                    symbol = QgsMarkerSymbol.createSimple(
                        {
                            "color": color,
                            "outline_color": "#ffffff",
                            "outline_width": "0.4",
                            "size": "2.4",
                        }
                    )
                else:
                    symbol = QgsFillSymbol.createSimple(
                        {
                            "color": color,
                            "outline_color": color,
                            "outline_style": "dash" if ring_band else "solid",
                            "outline_width": "0.7",
                        }
                    )
                categories.append(QgsRendererCategory(value, symbol, str(value)))
            renderer = QgsCategorizedSymbolRenderer(category_field, categories)
            layer.setRenderer(renderer)
        else:
            if geometry_type in ("network", "segment"):
                symbol = QgsLineSymbol.createSimple(
                    {
                        "line_color": base_color,
                        "line_width": "1.1",
                        "line_style": "dash" if ring_band else "solid",
                    }
                )
            elif geometry_type == "stop":
                symbol = QgsMarkerSymbol.createSimple(
                    {
                        "color": base_color,
                        "outline_color": "#ffffff",
                        "outline_width": "0.4",
                        "size": "2.4",
                    }
                )
            else:
                symbol = QgsFillSymbol.createSimple(
                    {
                        "color": base_color,
                        "outline_color": base_color,
                        "outline_style": "dash" if ring_band else "solid",
                        "outline_width": "0.7",
                    }
                )
            layer.renderer().setSymbol(symbol)
        layer.triggerRepaint()

    def log_analysis_messages(self, analysis_kind, response_json):
        self.log_messages(
            result_data.limit_messages(
                result_data.analysis_messages(analysis_kind, response_json)
            )
        )
        result = response_json.get("result") or {}
        if analysis_kind == "route":
            self.log_route_annotations(result)
        elif analysis_kind == "trip":
            self.log_trip_summary(result)

    def log_route_annotations(self, result):
        properties = self.route_annotation_properties(result)
        if "border_crossing_count" in properties:
            self.log(
                "route regions: countries={} states={} border_crossings={} timezones={}.".format(
                    properties.get("countries") or "none",
                    properties.get("states") or "none",
                    properties.get("border_crossing_count"),
                    properties.get("timezones") or "none",
                )
            )
        if "ascent_m" in properties:
            self.log(
                "route elevation: ascent_m={} descent_m={} min_m={} max_m={} "
                "max_uphill_grade={} max_downhill_grade={}{}.".format(
                    self.format_number(properties.get("ascent_m")),
                    self.format_number(properties.get("descent_m")),
                    self.format_number(properties.get("min_elevation_m")),
                    self.format_number(properties.get("max_elevation_m")),
                    self.format_number(properties.get("max_uphill_grade"), 3),
                    self.format_number(properties.get("max_downhill_grade"), 3),
                    " datum={}".format(properties["vertical_datum"])
                    if properties.get("vertical_datum")
                    else (
                        " (no heights in this dataset)"
                        if properties.get("min_elevation_m") is None
                        and properties.get("max_elevation_m") is None
                        else ""
                    ),
                )
            )

    def format_number(self, value, digits=1):
        if value is None:
            return "n/a"
        try:
            return "{:.{}f}".format(float(value), digits)
        except (TypeError, ValueError):
            return str(value)

    def format_clock_s(self, seconds):
        """Seconds on the caller's clock as H:MM:SS (hours may pass 24)."""
        if seconds is None:
            return None
        try:
            total = int(round(float(seconds)))
        except (TypeError, ValueError):
            return None
        sign = "-" if total < 0 else ""
        total = abs(total)
        return "{}{}:{:02d}:{:02d}".format(
            sign, total // 3600, (total % 3600) // 60, total % 60
        )

    def log_trip_summary(self, result):
        optimization = result.get("optimization") or {}
        self.log(
            "trip {} mode={} visits={} legs={} distance_m={} travel_time_s={} "
            "service_s={} wait_s={} start={} end={}.".format(
                result.get("trip_id", ""),
                result.get("mode", "unknown"),
                len(result.get("visits") or []),
                len(result.get("legs") or []),
                result.get("total_distance_m"),
                self.format_number(result.get("total_travel_time_s")),
                self.format_number(result.get("total_service_s")),
                self.format_number(result.get("total_wait_s")),
                self.format_clock_s(result.get("start_s")),
                self.format_clock_s(result.get("end_s")),
            )
        )
        self.log(
            "trip visit order (request stop indexes): {}".format(
                " -> ".join(str(index) for index in result.get("stop_order") or [])
            )
        )
        if result.get("time_windows_met", True):
            self.log("trip time windows met.")
        else:
            self.log(
                "trip time windows NOT met: total_lateness_s={} late_stops={}.".format(
                    self.format_number(result.get("total_lateness_s")),
                    result.get("late_stops") or [],
                ),
                MSG_WARNING,
            )
        input_cost = optimization.get("input_order_cost")
        cost = optimization.get("cost")
        saving = ""
        try:
            if input_cost and cost is not None and float(input_cost) > 0:
                saving = " ({:.1f}% below request order)".format(
                    100.0 * (float(input_cost) - float(cost)) / float(input_cost)
                )
        except (TypeError, ValueError):
            saving = ""
        self.log(
            "trip optimization: method={} proven_optimal={} proven_infeasible={} "
            "seed={} iterations={} cost={} input_order_cost={} construction_cost={}{}.".format(
                optimization.get("method", "unknown"),
                optimization.get("proven_optimal"),
                optimization.get("proven_infeasible"),
                optimization.get("seed"),
                optimization.get("iterations"),
                self.format_number(cost),
                self.format_number(input_cost),
                self.format_number(optimization.get("construction_cost")),
                saving,
            )
        )
        self.log(
            "trip timings: matrix_ms={} solve_ms={} legs_ms={}.".format(
                self.format_number(optimization.get("matrix_ms")),
                self.format_number(optimization.get("solve_ms")),
                self.format_number(optimization.get("legs_ms")),
            )
        )
        for leg_index, leg in enumerate(result.get("legs") or []):
            for warning in leg.get("warnings") or []:
                self.log("trip leg {} warning: {}".format(leg_index, warning), MSG_WARNING)

    def trip_leg_feature_collection(self, service, result):
        stop_order = result.get("stop_order") or []
        visits = result.get("visits") or []
        features = []
        for leg_index, leg in enumerate(result.get("legs") or []):
            summary = leg.get("summary") or {}
            from_visit = visits[leg_index] if leg_index < len(visits) else {}
            to_visit = visits[leg_index + 1] if leg_index + 1 < len(visits) else {}
            features.append(
                {
                    "type": "Feature",
                    "geometry": self.item_geometry(leg.get("geometry")),
                    "properties": {
                        "dataset_id": service.get("dataset_id"),
                        "profile_id": service.get("profile_id"),
                        "trip_id": result.get("trip_id"),
                        "leg_index": leg_index,
                        "from_stop_index": stop_order[leg_index]
                        if leg_index < len(stop_order)
                        else None,
                        "to_stop_index": stop_order[leg_index + 1]
                        if leg_index + 1 < len(stop_order)
                        else None,
                        "from_point_id": from_visit.get("point_id")
                        or (leg.get("origin") or {}).get("point_id"),
                        "to_point_id": to_visit.get("point_id")
                        or (leg.get("destination") or {}).get("point_id"),
                        "distance_m": summary.get("total_distance_m"),
                        "travel_time_s": summary.get("total_travel_time_s"),
                        "generalized_cost": summary.get("total_generalized_cost"),
                        "depart_s": from_visit.get("departure_s"),
                        "arrive_s": to_visit.get("arrival_s"),
                        "depart_clock": self.format_clock_s(from_visit.get("departure_s")),
                        "arrive_clock": self.format_clock_s(to_visit.get("arrival_s")),
                        "outcome": leg.get("outcome"),
                        "fallback_used": leg.get("fallback_used"),
                    },
                }
            )
        return {"type": "FeatureCollection", "features": features}

    def trip_visit_position(self, result, visit_index):
        """Snapped stop position: leg k starts at visit k; the last visit ends the last leg."""
        legs = result.get("legs") or []
        point = None
        if visit_index < len(legs):
            point = legs[visit_index].get("origin")
        elif legs:
            point = legs[-1].get("destination")
        if not point:
            return None
        lon = point.get("snapped_lon", point.get("requested_lon"))
        lat = point.get("snapped_lat", point.get("requested_lat"))
        if lon is None or lat is None:
            return None
        return [lon, lat]

    def trip_visit_feature_collection(self, service, result):
        late_stops = set(result.get("late_stops") or [])
        features = []
        for visit_index, visit in enumerate(result.get("visits") or []):
            position = self.trip_visit_position(result, visit_index)
            lateness_s = visit.get("lateness_s") or 0.0
            late = visit.get("stop_index") in late_stops or lateness_s > 1.0e-6
            features.append(
                {
                    "type": "Feature",
                    "geometry": {"type": "Point", "coordinates": position}
                    if position is not None
                    else None,
                    "properties": {
                        "dataset_id": service.get("dataset_id"),
                        "profile_id": service.get("profile_id"),
                        "trip_id": result.get("trip_id"),
                        "visit_index": visit_index,
                        "stop_index": visit.get("stop_index"),
                        "point_id": visit.get("point_id"),
                        "arrival_s": visit.get("arrival_s"),
                        "wait_s": visit.get("wait_s"),
                        "service_start_s": visit.get("service_start_s"),
                        "service_s": visit.get("service_s"),
                        "departure_s": visit.get("departure_s"),
                        "lateness_s": lateness_s,
                        "arrival_clock": self.format_clock_s(visit.get("arrival_s")),
                        "departure_clock": self.format_clock_s(visit.get("departure_s")),
                        "status": "late" if late else "on_time",
                        "label": "{}: {}".format(visit_index, visit.get("point_id", "")),
                    },
                }
            )
        return {"type": "FeatureCollection", "features": features}

    def trip_summary_feature_collection(self, service, result):
        optimization = result.get("optimization") or {}
        properties = {
            "dataset_id": service.get("dataset_id"),
            "profile_id": service.get("profile_id"),
            "trip_id": result.get("trip_id"),
            "mode": result.get("mode"),
            "stop_order": " ".join(str(index) for index in result.get("stop_order") or []),
            "total_distance_m": result.get("total_distance_m"),
            "total_travel_time_s": result.get("total_travel_time_s"),
            "total_generalized_cost": result.get("total_generalized_cost"),
            "total_service_s": result.get("total_service_s"),
            "total_wait_s": result.get("total_wait_s"),
            "start_s": result.get("start_s"),
            "end_s": result.get("end_s"),
            "start_clock": self.format_clock_s(result.get("start_s")),
            "end_clock": self.format_clock_s(result.get("end_s")),
            "time_windows_met": result.get("time_windows_met"),
            "total_lateness_s": result.get("total_lateness_s"),
            "late_stops": " ".join(str(index) for index in result.get("late_stops") or []),
        }
        for key in [
            "method",
            "proven_optimal",
            "proven_infeasible",
            "seed",
            "iterations",
            "input_order_cost",
            "construction_cost",
            "cost",
            "matrix_ms",
            "solve_ms",
            "legs_ms",
        ]:
            properties["opt_{}".format(key)] = optimization.get(key)
        return {
            "type": "FeatureCollection",
            "features": [{"type": "Feature", "geometry": None, "properties": properties}],
        }

    def apply_trip_visit_style(self, layer):
        if QgsWkbTypes.geometryType(layer.wkbType()) != GEOM_POINT:
            return
        categories = []
        for status, fill in [("on_time", "#1971c2"), ("late", "#c92a2a")]:
            symbol = QgsMarkerSymbol.createSimple(
                {
                    "name": "circle",
                    "color": fill,
                    "outline_color": "#ffffff",
                    "outline_width": "0.5",
                    "size": "3.6",
                }
            )
            categories.append(QgsRendererCategory(status, symbol, status))
        layer.setRenderer(QgsCategorizedSymbolRenderer("status", categories))
        try:
            settings = QgsPalLayerSettings()
            settings.fieldName = "label"
            settings.enabled = True
            text_format = QgsTextFormat()
            text_format.setSize(9)
            buffer = QgsTextBufferSettings()
            buffer.setEnabled(True)
            buffer.setSize(1.0)
            text_format.setBuffer(buffer)
            settings.setFormat(text_format)
            layer.setLabeling(QgsVectorLayerSimpleLabeling(settings))
            layer.setLabelsEnabled(True)
        except Exception as exc:
            self.log("Trip stop labels could not be configured: {}".format(exc), MSG_WARNING)
        layer.triggerRepaint()

    def load_trip_layers(self, response_json, layer_name):
        service = response_json.get("service") or {}
        result = response_json.get("result") or {}
        trip_id = result.get("trip_id") or layer_name or "netweevil_trip"
        group = self.create_result_group(trip_id)

        layer_specs = [
            ("visits", self.trip_visit_feature_collection(service, result)),
            ("legs", self.trip_leg_feature_collection(service, result)),
            ("trip_summary", self.trip_summary_feature_collection(service, result)),
        ]
        loaded_layers = []
        for sublayer_name, geojson in layer_specs:
            features = geojson.get("features") or []
            if not features:
                continue
            temp_path = self.write_temp_geojson(
                "{}_{}".format(trip_id, sublayer_name), geojson
            )
            layer = QgsVectorLayer(str(temp_path), sublayer_name, "ogr")
            if not layer.isValid():
                self.log("Failed to load layer {}".format(temp_path), MSG_WARNING)
                continue
            if sublayer_name == "legs":
                self.apply_route_line_style(layer, "#5f3dc4", 1.2, "solid")
            elif sublayer_name == "visits":
                self.apply_trip_visit_style(layer)
            QgsProject.instance().addMapLayer(layer, False)
            group.addLayer(layer)
            loaded_layers.append(layer)
            self.log(
                "Loaded trip layer '{}' with {} feature(s).".format(
                    sublayer_name, len(features)
                )
            )

        if loaded_layers:
            self.set_last_output_layers(loaded_layers)
        else:
            self.log("Trip response had no loadable layers.", MSG_WARNING)

    def log_geojson_messages(self, analysis_kind, geojson):
        self.log_messages(
            result_data.limit_messages(
                result_data.geojson_messages(analysis_kind, geojson)
            )
        )

    def remove_existing_result_layer(self, layer_name):
        project = QgsProject.instance()
        for layer in list(project.mapLayers().values()):
            if layer.name() == layer_name:
                project.removeMapLayer(layer.id())
