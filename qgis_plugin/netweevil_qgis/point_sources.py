"""Analysis points from the layers of the project and from files.

Every source is a vector layer: a layer of the project, or a file that QGIS
opens through OGR without adding it to the project. A CSV file with
coordinate columns becomes a memory layer. One function reads the features
(`read_layer_points`). It reprojects to WGS84 and gives one point for a
feature that is not a single point.
"""

import math
from collections import namedtuple
from pathlib import Path

from qgis.PyQt.QtCore import QSettings
from qgis.PyQt.QtWidgets import (
    QCheckBox,
    QComboBox,
    QDialog,
    QDialogButtonBox,
    QFileDialog,
    QFormLayout,
    QHBoxLayout,
    QInputDialog,
    QLabel,
    QProgressDialog,
    QPushButton,
    QVBoxLayout,
    QWidget,
)
from qgis.core import (
    QgsCoordinateReferenceSystem,
    QgsCoordinateTransform,
    QgsFeature,
    QgsFeatureRequest,
    QgsGeometry,
    QgsPointXY,
    QgsProject,
    QgsProviderRegistry,
    QgsVectorLayer,
    QgsWkbTypes,
)
from qgis.gui import QgsMapLayerComboBox

from .compat import (
    GEOM_LINE,
    GEOM_NULL,
    GEOM_POINT,
    LAYER_FILTER_GEOMETRY,
    dialog_button,
    qt_window_modality,
    sublayer_query_flags,
)
from .constants import SETTINGS_PREFIX
from .point_data import (
    clean_point_id,
    field_index,
    fits_lon_lat,
    label_field_indexes,
    load_notes,
    memory_layer_uri,
    parse_sublayers,
    read_csv_points,
    sublayer_label,
    wkt_family,
)

# A read of fewer features shows no progress dialog.
PROGRESS_FROM = 5000
# The progress dialog is updated, and Cancel is seen, every so many features.
PROGRESS_STEP = 2000
# Files that the plugin reads itself, because OGR gives a CSV no geometry.
CSV_SUFFIXES = (".csv", ".tsv", ".txt")
# Set on a file layer whose file names no CRS and is read as lon/lat.
NO_CRS_PROPERTY = "netweevil/no_crs"
# Rows of a CSV file that gave no feature.
SKIPPED_PROPERTY = "netweevil/skipped_rows"
FILE_BUTTON_TOOLTIP = (
    "Open a file with points (GeoPackage, GeoJSON, Shapefile, FlatGeobuf, KML, "
    "CSV with lon/lat or WKT columns, ...) and use it here. The file is not "
    "added to the project."
)

# One point of a layer in WGS84. `raw_id` is empty when the feature has no
# value for an id; `extras` has one text for each extra field.
LayerPoint = namedtuple("LayerPoint", "raw_id lon lat extras fid")
# The first and the last vertex of a line in WGS84, as `(lon, lat)` each.
LayerLine = namedtuple("LayerLine", "raw_id start end fid")
# The choice in the source dialog.
PointSource = namedtuple("PointSource", "layer id_field selected_only")


class LayerPoints:
    """What a read of a layer gave."""

    def __init__(self, source, total):
        # The name of the layer, for messages.
        self.source = source
        # The number of features the read started with, or -1.
        self.total = total
        # `LayerPoint` items, or `LayerLine` items from `read_layer_lines`.
        self.points = []
        # Features that are not single points and gave one point each.
        self.reduced = 0
        # Features without a geometry that can be used.
        self.skipped = 0
        # The layer names no CRS and its coordinates were read as lon/lat.
        self.no_crs = False
        # The user pressed Cancel; `points` is not complete.
        self.cancelled = False

    def notes(self, renamed=0):
        return load_notes(self.reduced, self.skipped, renamed, self.no_crs)


def geometry_point(geometry):
    """One point for a geometry: `((x, y), reduced)`, or None.

    A point is taken as it is. A multi-point gives its first point. A line
    or a polygon gives a point on it (`pointOnSurface`), or its centroid when
    QGIS finds no such point. `reduced` is true when the feature is more
    than the one point.
    """
    if geometry is None or geometry.isEmpty():
        return None
    if QgsWkbTypes.geometryType(geometry.wkbType()) == GEOM_POINT:
        if not geometry.isMultipart():
            point = geometry.asPoint()
            return (point.x(), point.y()), False
        points = geometry.asMultiPoint()
        if not points:
            return None
        return (points[0].x(), points[0].y()), len(points) > 1
    inside = geometry.pointOnSurface()
    if inside is None or inside.isEmpty():
        inside = geometry.centroid()
    if inside is None or inside.isEmpty():
        return None
    point = inside.asPoint()
    return (point.x(), point.y()), True


def line_ends(geometry):
    """The first and the last vertex of a line: `((x, y), (x, y))`, or None.

    A line with several parts gives the first vertex of its first part and
    the last vertex of its last part.
    """
    if geometry is None or geometry.isEmpty():
        return None
    if QgsWkbTypes.geometryType(geometry.wkbType()) != GEOM_LINE:
        return None
    count = geometry.constGet().nCoordinates()
    if count < 2:
        return None
    start = geometry.vertexAt(0)
    end = geometry.vertexAt(count - 1)
    return (start.x(), start.y()), (end.x(), end.y())


def is_point_source(layer):
    """True for a vector layer with a geometry."""
    return (
        layer is not None
        and hasattr(layer, "getFeatures")
        and hasattr(layer, "isSpatial")
        and bool(layer.isSpatial())
    )


class ReadProgress:
    """A progress dialog with Cancel for a long read on the GUI thread.

    The dialog blocks the window it belongs to, so the user can press only
    Cancel while the read runs. Qt handles the paint and the click inside
    `setValue`, which is called every `PROGRESS_STEP` features.
    """

    def __init__(self, parent, text, total):
        self.count = 0
        self.dialog = None
        if 0 <= total < PROGRESS_FROM:
            return
        dialog = QProgressDialog(text, "Cancel", 0, max(total, 0), parent)
        dialog.setWindowTitle("NetWeevil")
        dialog.setWindowModality(qt_window_modality("WindowModal"))
        dialog.setMinimumDuration(300)
        dialog.setValue(0)
        self.dialog = dialog

    def step(self):
        """Count one feature. False when the user pressed Cancel."""
        self.count += 1
        if self.dialog is None or self.count % PROGRESS_STEP:
            return True
        self.dialog.setValue(self.count)
        return not self.dialog.wasCanceled()

    def close(self):
        if self.dialog is None:
            return
        # `reset` also stops the timer that would show the dialog later.
        self.dialog.reset()
        self.dialog.hide()
        self.dialog.deleteLater()
        self.dialog = None


class PointSourceDialog(QDialog):
    """Choose where points come from: a layer of the project, or a file."""

    def __init__(self, dock, title, note="", layer_filter=LAYER_FILTER_GEOMETRY):
        super().__init__(dock)
        self.dock = dock
        self.setWindowTitle(title)
        layout = QVBoxLayout(self)
        if note:
            note_label = QLabel(note)
            note_label.setWordWrap(True)
            layout.addWidget(note_label)

        form = QFormLayout()
        self.layer_combo = QgsMapLayerComboBox()
        self.layer_combo.setFilters(layer_filter)
        self.selected_only_check = QCheckBox("Use selected features only")
        self.id_field_combo = QComboBox()
        self.id_field_combo.setToolTip(
            "The field with the id of each feature. '(auto)' uses a field "
            "named id, name, label or fid, then the feature number."
        )
        form.addRow("Layer", dock.layer_combo_with_file(self.layer_combo))
        form.addRow("ID field", self.id_field_combo)
        form.addRow("", self.selected_only_check)
        layout.addLayout(form)

        self.info_label = QLabel("")
        self.info_label.setWordWrap(True)
        layout.addWidget(self.info_label)

        buttons = QDialogButtonBox(dialog_button("Ok") | dialog_button("Cancel"))
        buttons.accepted.connect(self.accept)
        buttons.rejected.connect(self.reject)
        layout.addWidget(buttons)
        self.ok_button = buttons.button(dialog_button("Ok"))

        self.layer_combo.layerChanged.connect(self.sync)
        active = dock.iface.activeLayer()
        if is_point_source(active):
            self.layer_combo.setLayer(active)
        self.sync()

    def sync(self, *_args):
        """Show the fields and the size of the chosen layer."""
        layer = self.layer_combo.currentLayer()
        self.dock.populate_id_fields(layer, self.id_field_combo)
        usable = is_point_source(layer)
        self.ok_button.setEnabled(usable)
        if not usable:
            self.selected_only_check.setChecked(False)
            self.selected_only_check.setEnabled(False)
            self.info_label.setText("Choose a layer, or open a file with File...")
            return
        selected = layer.selectedFeatureCount()
        # A selection is what the user most likely means to use.
        self.selected_only_check.setEnabled(selected > 0)
        self.selected_only_check.setChecked(selected > 0)
        count = layer.featureCount()
        parts = ["{} feature(s)".format(count) if count >= 0 else "Feature count unknown"]
        if selected > 0:
            parts.append("{} selected".format(selected))
        text = ", ".join(parts) + "."
        if QgsWkbTypes.geometryType(layer.wkbType()) != GEOM_POINT:
            text += " A feature that is not a single point gives one point."
        self.info_label.setText(text)

    def source(self):
        return PointSource(
            self.layer_combo.currentLayer(),
            self.id_field_combo.currentText().strip(),
            self.selected_only_check.isChecked(),
        )


class PointSourcesMixin:
    # --- Reading the features of a layer ---

    def _feature_reader(self, layer, id_field, selected_only, extra_fields, limit, what):
        """The pieces that both reads share: features, fields, transform."""
        if layer is None:
            raise ValueError("choose a layer for the {}".format(what))
        if not is_point_source(layer):
            raise ValueError("layer '{}' has no geometry".format(layer.name()))
        names = [field.name() for field in layer.fields()]
        id_index = field_index(names, id_field)
        label_indexes = [] if id_index >= 0 else label_field_indexes(names)
        extra_indexes = [field_index(names, name) for name in extra_fields]
        wanted = sorted(
            {index for index in [id_index] + label_indexes + extra_indexes if index >= 0}
        )
        request = QgsFeatureRequest()
        # Only the fields that are used are read from the source.
        request.setSubsetOfAttributes(wanted)
        if limit:
            request.setLimit(limit)
        if selected_only:
            features = layer.getSelectedFeatures(request)
            total = layer.selectedFeatureCount()
        else:
            features = layer.getFeatures(request)
            total = layer.featureCount()
        result = LayerPoints(layer.name(), total)
        result.skipped = int(layer.customProperty(SKIPPED_PROPERTY, 0) or 0)
        crs = layer.crs()
        transform = None
        if not crs.isValid() or layer.customProperty(NO_CRS_PROPERTY, False):
            result.no_crs = True
        if crs.isValid() and crs != self.wgs84:
            transform = QgsCoordinateTransform(crs, self.wgs84, QgsProject.instance())

        def to_wgs84(xy):
            """`xy` in WGS84, or None when it cannot be transformed."""
            x, y = xy
            if transform is not None:
                try:
                    point = transform.transform(x, y)
                except Exception:
                    return None
                x, y = point.x(), point.y()
            if not (math.isfinite(x) and math.isfinite(y)):
                return None
            return x, y

        def feature_id(feature):
            if id_index >= 0:
                return clean_point_id(feature.attribute(id_index))
            for index in label_indexes:
                label = clean_point_id(feature.attribute(index))
                if label:
                    return label
            return ""

        def extras(feature):
            return tuple(
                clean_point_id(feature.attribute(index)) if index >= 0 else ""
                for index in extra_indexes
            )

        shown = total if not limit or total < 0 else min(total, limit)
        progress = ReadProgress(
            self, "Reading the features of '{}'...".format(layer.name()), shown
        )
        return features, result, to_wgs84, feature_id, extras, progress

    def read_layer_points(
        self, layer, id_field="", selected_only=False, extra_fields=(), limit=None,
        what="points",
    ):
        """The points of a layer in WGS84, as a `LayerPoints`.

        `id_field` is a field name, or empty or `(auto)` for the first of the
        fields id, name, label and fid that has a value. Raises ValueError
        for a layer that cannot give points.
        """
        features, result, to_wgs84, feature_id, extras, progress = self._feature_reader(
            layer, id_field, selected_only, extra_fields, limit, what
        )
        try:
            for feature in features:
                if not progress.step():
                    result.cancelled = True
                    break
                found = geometry_point(feature.geometry())
                position = to_wgs84(found[0]) if found is not None else None
                if position is None:
                    result.skipped += 1
                    continue
                if found[1]:
                    result.reduced += 1
                result.points.append(
                    LayerPoint(
                        feature_id(feature), position[0], position[1], extras(feature),
                        feature.id(),
                    )
                )
        finally:
            progress.close()
        return result

    def read_layer_lines(self, layer, id_field="", selected_only=False, what="pairs"):
        """The start and the end of each line of a layer in WGS84.

        Returns a `LayerPoints` with `LayerLine` items. A feature that is not
        a line is skipped.
        """
        features, result, to_wgs84, feature_id, _extras, progress = self._feature_reader(
            layer, id_field, selected_only, (), None, what
        )
        try:
            for feature in features:
                if not progress.step():
                    result.cancelled = True
                    break
                ends = line_ends(feature.geometry())
                start = to_wgs84(ends[0]) if ends is not None else None
                end = to_wgs84(ends[1]) if ends is not None else None
                if start is None or end is None:
                    result.skipped += 1
                    continue
                result.points.append(LayerLine(feature_id(feature), start, end, feature.id()))
        finally:
            progress.close()
        return result

    def read_points_or_alert(
        self, layer, id_field="", selected_only=False, extra_fields=(), limit=None,
        what="points",
    ):
        """`read_layer_points` for a button: a `LayerPoints` with points, or None.

        A failure, a cancelled read and a source without points are shown to
        the user here.
        """
        try:
            loaded = self.read_layer_points(
                layer, id_field, selected_only, extra_fields, limit, what
            )
        except Exception as exc:
            self.alert("Failed to read the {}: {}".format(what, exc))
            return None
        if loaded.cancelled:
            self.log("Cancelled reading the {} from '{}'.".format(what, loaded.source))
            return None
        if not loaded.points:
            self.alert(
                " ".join(
                    ["'{}' gave no {}.".format(loaded.source, what)] + loaded.notes()
                )
            )
            return None
        return loaded

    def log_point_notes(self, what, loaded):
        """Write to the log what a read for a request left out or reduced."""
        notes = loaded.notes()
        if notes:
            self.log("{} from '{}': {}".format(what, loaded.source, " ".join(notes)))

    def active_layer_selection(self, what, exactly_one=False):
        """The active layer when it has selected features, or None with a message."""
        layer = self.iface.activeLayer()
        if not is_point_source(layer):
            self.alert(
                "Select a layer with a geometry and {} first.".format(
                    "one feature" if exactly_one else "one or more features"
                )
            )
            return None
        selected = layer.selectedFeatureCount()
        if exactly_one and selected != 1:
            self.alert("Select exactly one feature in the active layer for the {}.".format(what))
            return None
        if selected < 1:
            self.alert("Select one or more features in the active layer for the {}.".format(what))
            return None
        return layer

    # --- Files ---

    def points_file_filter(self):
        """The file types of the file dialog: what the OGR provider reads."""
        try:
            return QgsProviderRegistry.instance().fileVectorFilters() or ""
        except Exception:
            return ""

    def choose_points_file(self):
        """Ask for a file and open it. Returns a layer that is not in the project, or None."""
        start = self.read_setting("points_file_dir", "")
        if not start or not Path(start).is_dir():
            start = self.file_dialog_root()
        chosen, _ = QFileDialog.getOpenFileName(
            self, "Open a file with points", start, self.points_file_filter()
        )
        if not chosen:
            return None
        QSettings().setValue(
            "{}/points_file_dir".format(SETTINGS_PREFIX), str(Path(chosen).parent)
        )
        return self.open_points_file(chosen)

    def open_points_file(self, path):
        """Open a file as a vector layer without adding it to the project.

        Returns the layer, or None after a message when the file cannot be
        used or the user gives up.
        """
        path = Path(path)
        try:
            if path.suffix.lower() in CSV_SUFFIXES:
                layer = self.csv_points_layer(path)
            else:
                layer = self.ogr_points_layer(path)
        except Exception as exc:
            self.alert("Cannot use '{}': {}".format(path.name, exc))
            return None
        if layer is None:
            return None
        if not self.settle_file_crs(layer):
            return None
        return layer

    def file_sublayers(self, path):
        """The vector layers with a geometry in a file: `(label, uri, name)` each."""
        registry = QgsProviderRegistry.instance()
        found = []
        if hasattr(registry, "querySublayers"):
            flags = sublayer_query_flags()
            try:
                if flags is not None:
                    details = registry.querySublayers(str(path), flags)
                else:
                    details = registry.querySublayers(str(path))
            except TypeError:
                details = registry.querySublayers(str(path))
            for item in details:
                if item.providerKey() != "ogr":
                    continue
                if QgsWkbTypes.geometryType(item.wkbType()) == GEOM_NULL:
                    continue
                label = sublayer_label(
                    item.name(), QgsWkbTypes.displayString(item.wkbType()), item.featureCount()
                )
                found.append((label, item.uri(), item.name()))
        return found

    def ogr_points_layer(self, path):
        """A file that OGR reads, as a layer. Asks which layer when the file has several."""
        sublayers = self.file_sublayers(path)
        if not sublayers:
            layer = QgsVectorLayer(str(path), path.stem, "ogr")
            if layer.isValid():
                # An older QGIS lists the layers of a file only on the provider.
                listed = parse_sublayers(layer.dataProvider().subLayers())
                if len(listed) > 1:
                    sublayers = [
                        (
                            sublayer_label(name, geometry_type, count),
                            "{}|layername={}".format(path, name),
                            name,
                        )
                        for name, count, geometry_type in listed
                    ]
            if not sublayers:
                return self._checked_file_layer(layer, path)
        uri, name = sublayers[0][1], sublayers[0][2]
        if len(sublayers) > 1:
            labels = [label for label, _uri, _name in sublayers]
            chosen, accepted = QInputDialog.getItem(
                self,
                "Layer in the file",
                "'{}' has several layers. Choose one:".format(path.name),
                labels,
                0,
                False,
            )
            if not accepted:
                return None
            uri, name = sublayers[labels.index(chosen)][1:]
        layer_name = path.stem if name == path.stem else "{}: {}".format(path.stem, name)
        return self._checked_file_layer(QgsVectorLayer(uri, layer_name, "ogr"), path)

    def _checked_file_layer(self, layer, path):
        if not layer.isValid():
            raise ValueError("QGIS cannot read it as a vector layer")
        if not layer.isSpatial():
            raise ValueError(
                "it has no geometry. A table needs coordinate columns in a CSV file"
            )
        return layer

    def csv_points_layer(self, path):
        """A CSV file with coordinate columns or a WKT column, as a memory layer.

        Returns None when the user cancels the read. Raises ValueError for a
        file without coordinates.
        """
        table = read_csv_points(path)
        family = "Point"
        if table.kind == "wkt":
            family = next(
                (kind for kind in (wkt_family(row[1]) for row in table.rows) if kind), None
            )
            if family is None:
                raise ValueError("its WKT column has no point, line or polygon")
        layer = QgsVectorLayer(memory_layer_uri(family, table.fields), path.stem, "memory")
        if not layer.isValid():
            raise ValueError("QGIS could not make a layer for its rows")
        features = []
        progress = ReadProgress(self, "Reading '{}'...".format(path.name), len(table.rows))
        try:
            for row in table.rows:
                if not progress.step():
                    return None
                if table.kind == "xy":
                    geometry = QgsGeometry.fromPointXY(QgsPointXY(row[1], row[2]))
                else:
                    # The layer takes one kind of geometry: that of the first row.
                    if wkt_family(row[1]) != family:
                        continue
                    geometry = QgsGeometry.fromWkt(row[1])
                    if geometry.isEmpty():
                        continue
                feature = QgsFeature()
                feature.setGeometry(geometry)
                feature.setAttributes(row[0])
                features.append(feature)
        finally:
            progress.close()
        layer.dataProvider().addFeatures(features)
        layer.updateExtents()
        rows = len(table.rows) + table.skipped
        layer.setCustomProperty(SKIPPED_PROPERTY, max(0, rows - layer.featureCount()))
        if not table.lon_lat:
            # Columns such as x and y name no CRS. `settle_file_crs` decides.
            layer.setCustomProperty(NO_CRS_PROPERTY, True)
        return layer

    def settle_file_crs(self, layer):
        """Give a file layer without a CRS one. False when the user gives up.

        Coordinates that fit lon/lat are read as EPSG:4326, and the load
        says so. For other coordinates the user enters the CRS.
        """
        if layer.crs().isValid() and not layer.customProperty(NO_CRS_PROPERTY, False):
            return True
        extent = layer.extent()
        if layer.featureCount() == 0 or fits_lon_lat(
            extent.xMinimum(), extent.yMinimum(), extent.xMaximum(), extent.yMaximum()
        ):
            layer.setCrs(self.wgs84)
            layer.setCustomProperty(NO_CRS_PROPERTY, True)
            return True
        text = "EPSG:"
        while True:
            text, accepted = QInputDialog.getText(
                self,
                "Coordinate reference system",
                "'{}' does not name the CRS of its coordinates, and they are not "
                "lon/lat. Enter the CRS, for example EPSG:3067:".format(layer.name()),
                text=text,
            )
            if not accepted:
                return False
            crs = QgsCoordinateReferenceSystem(text.strip())
            if crs.isValid():
                layer.setCrs(crs)
                layer.removeCustomProperty(NO_CRS_PROPERTY)
                return True
            self.alert("'{}' is not a CRS that QGIS knows.".format(text.strip()))

    # --- Layer lists with a File button, and the source dialog ---

    def layer_combo_with_file(self, combo):
        """A row with a layer list and a button that opens a file into the list."""
        row = QWidget()
        layout = QHBoxLayout(row)
        layout.setContentsMargins(0, 0, 0, 0)
        layout.addWidget(combo, 1)
        button = QPushButton("File...")
        button.setToolTip(FILE_BUTTON_TOOLTIP)
        button.clicked.connect(lambda: self.add_file_to_combo(combo))
        layout.addWidget(button)
        return row

    def add_file_to_combo(self, combo):
        layer = self.choose_points_file()
        if layer is not None:
            self.show_file_layer(combo, layer)

    def show_file_layer(self, combo, layer):
        """List a file layer in a layer list and choose it. True when it is chosen."""
        if hasattr(combo, "setAdditionalLayers"):
            combo.setAdditionalLayers([layer])
        else:
            QgsProject.instance().addMapLayer(layer)
            self.log(
                "Added '{}' to the project: this QGIS lists only layers of the "
                "project.".format(layer.name())
            )
        # The list does not own the layer. This reference keeps the layer
        # alive as long as the list; the file opened before it is released.
        combo.netweevil_file_layer = layer
        combo.setLayer(layer)
        current = combo.currentLayer()
        if current is None or current.id() != layer.id():
            self.alert(
                "'{}' cannot be used here: its geometry type does not fit this "
                "input.".format(layer.name())
            )
            return False
        return True

    def choose_point_source(self, title, note="", layer_filter=LAYER_FILTER_GEOMETRY):
        """Show the source dialog. Returns a `PointSource`, or None when cancelled."""
        dialog = PointSourceDialog(self, title, note, layer_filter)
        try:
            if not dialog.exec():
                return None
            source = dialog.source()
        finally:
            dialog.deleteLater()
        if source.layer is None:
            return None
        return source
