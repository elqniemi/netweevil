"""Map canvas point picking, markers, and selected-feature helpers."""

from qgis.PyQt.QtGui import QColor
from qgis.core import QgsCoordinateTransform, QgsPointXY, QgsProject
from qgis.gui import QgsMapToolEmitPoint, QgsVertexMarker

from .compat import vertex_marker_icon
from .constants import PickTarget
from .point_sources import LayerPoint

# What a route or transit point is called in a message.
POINT_TARGET_NOUNS = {
    PickTarget.ORIGIN: "start point",
    PickTarget.DESTINATION: "end point",
    PickTarget.TRANSIT_ORIGIN: "transit origin",
    PickTarget.TRANSIT_DESTINATION: "transit destination",
}


class MapPointsMixin:
    def pick_status_label_for(self, target):
        if target in [PickTarget.ORIGIN, PickTarget.DESTINATION]:
            return self.pick_status_label
        if target in [PickTarget.TRANSIT_ORIGIN, PickTarget.TRANSIT_DESTINATION]:
            return self.transit_pick_status_label
        if target == PickTarget.TRIP_STOP:
            return self.trip_pick_status_label
        return self.service_area_pick_status_label

    def begin_point_pick(self, target):
        self.ensure_point_picker_tool()
        if (
            self.pick_target == target
            and self.iface.mapCanvas().mapTool() == self.point_picker_tool
        ):
            self.finish_point_pick()
            self.pick_status_label_for(target).setText("Cancelled point picking.")
            return
        self.pick_target = target
        current_tool = self.iface.mapCanvas().mapTool()
        if current_tool != self.point_picker_tool:
            self.previous_map_tool = current_tool
        self.iface.mapCanvas().setMapTool(self.point_picker_tool)
        if target == PickTarget.ORIGIN:
            self.pick_status_label.setText(
                "Click the start point on the map. Press Pick On Map again to cancel."
            )
        elif target == PickTarget.DESTINATION:
            self.pick_status_label.setText(
                "Click the end point on the map. Press Pick On Map again to cancel."
            )
        elif target == PickTarget.TRANSIT_ORIGIN:
            self.transit_pick_status_label.setText(
                "Click the transit origin on the map. Press Pick On Map again to cancel."
            )
        elif target == PickTarget.TRANSIT_DESTINATION:
            self.transit_pick_status_label.setText(
                "Click the transit destination on the map. Press Pick On Map again to cancel."
            )
        elif target == PickTarget.TRIP_STOP:
            self.trip_pick_status_label.setText(
                "Click the map to append trip stops; each click adds one stop. "
                "Press Pick On Map again to stop."
            )
        else:
            self.service_area_pick_status_label.setText(
                "Click one service-area origin on the map. Press Pick On Map again to cancel."
            )

    def ensure_point_picker_tool(self):
        if self.point_picker_tool is not None:
            return
        self.point_picker_tool = QgsMapToolEmitPoint(self.iface.mapCanvas())
        self.point_picker_tool.canvasClicked.connect(self.handle_canvas_click)

    def handle_canvas_click(self, point, _button):
        if self.pick_target is None:
            return
        try:
            transform = QgsCoordinateTransform(
                self.iface.mapCanvas().mapSettings().destinationCrs(),
                self.wgs84,
                QgsProject.instance(),
            )
            wgs84_point = transform.transform(point)
        except Exception as exc:
            self.alert("Failed to capture map point: {}".format(exc))
            self.finish_point_pick()
            return

        if self.pick_target == PickTarget.SERVICE_AREA_ORIGIN:
            self.append_service_area_origin(
                self.default_point_id(self.pick_target),
                wgs84_point.x(),
                wgs84_point.y(),
            )
            self.service_area_pick_status_label.setText(
                "Added one service-area origin from the map canvas."
            )
        elif self.pick_target == PickTarget.TRIP_STOP:
            self.append_trip_stop(
                self.default_point_id(self.pick_target),
                wgs84_point.x(),
                wgs84_point.y(),
            )
            self.trip_pick_status_label.setText(
                "Added stop {} from the map canvas. Click again to add more; press "
                "Pick On Map to stop.".format(self.trip_stop_line_count())
            )
            # Stay in picking mode so a whole tour can be clicked in one go.
            return
        elif self.pick_target in [
            PickTarget.TRANSIT_ORIGIN,
            PickTarget.TRANSIT_DESTINATION,
        ]:
            self.set_transit_point(
                self.pick_target,
                lon=wgs84_point.x(),
                lat=wgs84_point.y(),
                point_id=self.default_point_id(self.pick_target),
            )
            label = (
                "origin"
                if self.pick_target == PickTarget.TRANSIT_ORIGIN
                else "destination"
            )
            self.transit_pick_status_label.setText(
                "Set the transit {} from the map canvas.".format(label)
            )
        else:
            self.set_route_point(
                self.pick_target,
                lon=wgs84_point.x(),
                lat=wgs84_point.y(),
                point_id=self.default_point_id(self.pick_target),
            )
            label = "start" if self.pick_target == PickTarget.ORIGIN else "end"
            self.pick_status_label.setText(
                "Set the {} point from the map canvas.".format(label)
            )
        self.finish_point_pick()

    def finish_point_pick(self):
        if self.previous_map_tool is not None:
            self.iface.mapCanvas().setMapTool(self.previous_map_tool)
        self.previous_map_tool = None
        self.pick_target = None

    def use_selected_feature_for_target(self, target):
        """Set a route or transit point from the one selected feature of the active layer."""
        noun = POINT_TARGET_NOUNS[target]
        layer = self.active_layer_selection(noun, exactly_one=True)
        if layer is None:
            return
        loaded = self.read_points_or_alert(layer, "", True, what=noun)
        if loaded is None:
            return
        self.set_points_from_layer(
            [(target, loaded.points[0])], loaded, "the selected feature"
        )

    def use_layer_feature_for_target(self, target):
        """Set a route or transit point from the first feature of a layer or file."""
        noun = POINT_TARGET_NOUNS[target]
        source = self.choose_point_source(
            "{} from a layer or file".format(noun.capitalize()),
            "The first feature of the source gives the {}.".format(noun),
        )
        if source is None:
            return
        loaded = self.read_points_or_alert(
            source.layer, source.id_field, source.selected_only, limit=1, what=noun
        )
        if loaded is None:
            return
        how = "the first feature"
        if loaded.total > 1:
            how = "the first of {} features".format(loaded.total)
        self.set_points_from_layer([(target, loaded.points[0])], loaded, how)

    def use_layer_for_point_pair(self, first_target, second_target):
        """Set two points from one layer or file.

        One line gives its two ends. Other sources give the point of the
        first feature and the point of the last feature.
        """
        nouns = "{} and {}".format(
            POINT_TARGET_NOUNS[first_target], POINT_TARGET_NOUNS[second_target]
        )
        source = self.choose_point_source(
            "{} from a layer or file".format(nouns.capitalize()),
            "The first feature gives the first point and the last feature the "
            "second. A source with one line gives the two ends of the line.",
        )
        if source is None:
            return
        layer = source.layer
        if source.selected_only:
            count = layer.selectedFeatureCount()
        else:
            count = layer.featureCount()
        if count == 1:
            try:
                lines = self.read_layer_lines(layer, source.id_field, source.selected_only)
            except Exception as exc:
                self.alert("Failed to read the {}: {}".format(nouns, exc))
                return
            if lines.points:
                line = lines.points[0]
                ends = []
                for target, end in [(first_target, line.start), (second_target, line.end)]:
                    point_id = self.default_point_id(target)
                    if line.raw_id:
                        point_id = "{}_{}".format(line.raw_id, point_id)
                    ends.append((target, LayerPoint(point_id, end[0], end[1], (), line.fid)))
                self.set_points_from_layer(ends, lines, "the ends of the line")
                return
        loaded = self.read_points_or_alert(
            layer, source.id_field, source.selected_only, what=nouns
        )
        if loaded is None:
            return
        if len(loaded.points) < 2:
            self.alert(
                "'{}' needs two features, or one line, to give the {}.".format(
                    loaded.source, nouns
                )
            )
            return
        self.set_points_from_layer(
            [(first_target, loaded.points[0]), (second_target, loaded.points[-1])],
            loaded,
            "the first and the last of {} features".format(len(loaded.points)),
        )

    def set_points_from_layer(self, targets, loaded, how):
        """Set route or transit points from points of a layer and say where they came from.

        `targets` are `(target, LayerPoint)`. `how` names the features that
        were used.
        """
        for target, point in targets:
            point_id = point.raw_id or "{}_{}".format(target, point.fid)
            if target in [PickTarget.TRANSIT_ORIGIN, PickTarget.TRANSIT_DESTINATION]:
                self.set_transit_point(target, point.lon, point.lat, point_id)
            else:
                self.set_route_point(target, point.lon, point.lat, point_id)
        nouns = " and the ".join(POINT_TARGET_NOUNS[target] for target, _point in targets)
        text = "Set the {} from {} in '{}'.".format(nouns, how, loaded.source)
        self.pick_status_label_for(targets[0][0]).setText(" ".join([text] + loaded.notes()))

    def default_point_id(self, target):
        if target == PickTarget.ORIGIN:
            existing = self.origin_id_edit.text().strip()
            return existing or "origin"
        if target == PickTarget.SERVICE_AREA_ORIGIN:
            count = len(
                [
                    line
                    for line in self.service_area_origins_edit.toPlainText().splitlines()
                    if line.strip()
                ]
            )
            return "origin_{:03d}".format(count + 1)
        if target == PickTarget.TRIP_STOP:
            return "stop_{:03d}".format(self.trip_stop_line_count() + 1)
        if target == PickTarget.TRANSIT_ORIGIN:
            existing = self.transit_origin_id_edit.text().strip()
            return existing or "origin"
        if target == PickTarget.TRANSIT_DESTINATION:
            existing = self.transit_destination_id_edit.text().strip()
            return existing or "destination"
        existing = self.destination_id_edit.text().strip()
        return existing or "destination"

    def set_route_point(self, target, lon, lat, point_id):
        if target == PickTarget.SERVICE_AREA_ORIGIN:
            return
        if target == PickTarget.ORIGIN:
            self.origin_id_edit.setText(point_id)
            self.origin_lon_edit.setText("{:.6f}".format(lon))
            self.origin_lat_edit.setText("{:.6f}".format(lat))
        else:
            self.destination_id_edit.setText(point_id)
            self.destination_lon_edit.setText("{:.6f}".format(lon))
            self.destination_lat_edit.setText("{:.6f}".format(lat))
        self.update_point_markers()

    def set_transit_point(self, target, lon, lat, point_id):
        if target == PickTarget.TRANSIT_ORIGIN:
            self.transit_origin_id_edit.setText(point_id)
            self.transit_origin_lon_edit.setText("{:.6f}".format(lon))
            self.transit_origin_lat_edit.setText("{:.6f}".format(lat))
        else:
            self.transit_destination_id_edit.setText(point_id)
            self.transit_destination_lon_edit.setText("{:.6f}".format(lon))
            self.transit_destination_lat_edit.setText("{:.6f}".format(lat))

    def update_point_markers(self):
        self.update_point_marker(
            self.origin_marker,
            self.origin_lon_edit.text().strip(),
            self.origin_lat_edit.text().strip(),
            QColor(33, 150, 83),
            PickTarget.ORIGIN,
        )
        self.update_point_marker(
            self.destination_marker,
            self.destination_lon_edit.text().strip(),
            self.destination_lat_edit.text().strip(),
            QColor(196, 57, 43),
            PickTarget.DESTINATION,
        )

    def update_point_marker(self, existing_marker, lon_text, lat_text, color, target):
        marker = existing_marker
        if marker is None:
            marker = QgsVertexMarker(self.iface.mapCanvas())
            marker.setIconType(vertex_marker_icon("ICON_CROSS"))
            marker.setIconSize(16)
            marker.setPenWidth(3)
            marker.setColor(color)
            if target == PickTarget.ORIGIN:
                self.origin_marker = marker
            else:
                self.destination_marker = marker

        try:
            lon = float(lon_text)
            lat = float(lat_text)
        except ValueError:
            marker.hide()
            return

        try:
            transform = QgsCoordinateTransform(
                self.wgs84,
                self.iface.mapCanvas().mapSettings().destinationCrs(),
                QgsProject.instance(),
            )
            canvas_point = transform.transform(QgsPointXY(lon, lat))
        except Exception:
            marker.hide()
            return

        marker.setCenter(canvas_point)
        marker.show()
