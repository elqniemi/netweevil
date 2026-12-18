"""OD / Matrix tab: UI, CSV/JSON/layer inputs, and run handling."""

import csv

from qgis.PyQt.QtWidgets import (
    QCheckBox,
    QComboBox,
    QFormLayout,
    QGroupBox,
    QLabel,
    QLineEdit,
    QPushButton,
    QVBoxLayout,
    QWidget,
)
from qgis.gui import QgsMapLayerComboBox

from .compat import LAYER_FILTER_GEOMETRY, LAYER_FILTER_LINE
from .constants import MatrixSourceMode, OdSource
from .point_data import od_pairs_document


class BatchTabMixin:
    def _build_batch_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)

        summary = QLabel(
            "Batch analyses: run origin-destination pairs from a CSV/JSON file "
            "or from the lines of a layer, or build a full travel matrix from "
            "QGIS layers or files."
        )
        summary.setWordWrap(True)
        layout.addWidget(summary)

        od_group = QGroupBox("OD (origin-destination pairs)")
        od_form = QFormLayout(od_group)
        self.od_source_combo = QComboBox()
        self.od_source_combo.addItem("Pairs file (CSV or JSON)", OdSource.FILE)
        self.od_source_combo.addItem("Lines of a layer or file", OdSource.LINES)
        self.od_source_combo.setToolTip(
            "A pairs file lists both points of each pair. With lines, each "
            "line is one pair from its first vertex to its last vertex."
        )
        self.od_pairs_path_edit = QLineEdit("examples/requests/od_pairs.csv")
        self.od_pairs_path_edit.setToolTip(
            "CSV with columns id, source_lon, source_lat, target_lon, target_lat "
            "or a JSON pairs document."
        )
        self.od_pairs_file_label = QLabel("Pairs file")
        self.od_pairs_file_row = self._line_with_browse(
            self.od_pairs_path_edit, browse_dir=False
        )
        self.od_lines_layer_combo = QgsMapLayerComboBox()
        self.od_lines_layer_combo.setFilters(LAYER_FILTER_LINE)
        self.od_lines_layer_label = QLabel("Line layer")
        self.od_lines_layer_row = self.layer_combo_with_file(self.od_lines_layer_combo)
        self.od_lines_id_field_combo = QComboBox()
        self.od_lines_id_field_label = QLabel("ID field")
        self.od_lines_selected_only_check = QCheckBox("Use selected features only")
        self.od_output_path_edit = QLineEdit(".netweevil/runs/qgis-od.geojson")
        od_form.addRow("Source", self.od_source_combo)
        od_form.addRow(self.od_pairs_file_label, self.od_pairs_file_row)
        od_form.addRow(self.od_lines_layer_label, self.od_lines_layer_row)
        od_form.addRow(self.od_lines_id_field_label, self.od_lines_id_field_combo)
        od_form.addRow("", self.od_lines_selected_only_check)
        self.od_lines_layer_combo.layerChanged.connect(
            lambda _layer=None: self.populate_id_fields(
                self.od_lines_layer_combo.currentLayer(), self.od_lines_id_field_combo
            )
        )
        self.od_source_combo.currentIndexChanged.connect(self.update_od_source_visibility)
        self.populate_id_fields(
            self.od_lines_layer_combo.currentLayer(), self.od_lines_id_field_combo
        )
        self.update_od_source_visibility()
        od_form.addRow(
            "Response path",
            self._line_with_browse(
                self.od_output_path_edit, browse_dir=False, save_dialog=True
            ),
        )
        run_od_button = self.register_run_button(QPushButton("Run OD"))
        run_od_button.clicked.connect(self.run_od)
        od_form.addRow(run_od_button)

        matrix_group = QGroupBox("Matrix")
        matrix_layout = QVBoxLayout(matrix_group)
        matrix_note = QLabel(
            "Build matrix origins and destinations from layers of the project or "
            "from files that QGIS reads (File...), or from point-set CSV/JSON "
            "files. A line or a polygon gives one point on it."
        )
        matrix_note.setWordWrap(True)
        matrix_layout.addWidget(matrix_note)
        matrix_layout.addWidget(self._build_matrix_source_group("Origins", is_origin=True))
        matrix_layout.addWidget(self._build_matrix_source_group("Destinations", is_origin=False))

        matrix_form = QFormLayout()
        self.matrix_output_path_edit = QLineEdit(".netweevil/runs/qgis-matrix.geojson")
        matrix_form.addRow(
            "Response path",
            self._line_with_browse(
                self.matrix_output_path_edit, browse_dir=False, save_dialog=True
            ),
        )
        run_matrix_button = self.register_run_button(QPushButton("Run Matrix"))
        run_matrix_button.clicked.connect(self.run_matrix)
        matrix_form.addRow(run_matrix_button)
        matrix_layout.addLayout(matrix_form)

        layout.addWidget(od_group)
        layout.addWidget(matrix_group)

        batch_advanced_widget = self._build_advanced_controls(
            "batch", include_failure_modes=True
        )
        self.batch_advanced_toggle = self._make_toggle_section(
            "Advanced Options", batch_advanced_widget
        )
        layout.addWidget(self.batch_advanced_toggle)
        layout.addWidget(batch_advanced_widget)

        layout.addStretch(1)
        return tab

    def _build_matrix_source_group(self, title, is_origin):
        group = QGroupBox(title)
        form = QFormLayout(group)

        mode_combo = QComboBox()
        mode_combo.addItem("Layer or file read by QGIS", MatrixSourceMode.LAYER)
        mode_combo.addItem("Point-set CSV or JSON file", MatrixSourceMode.FILE)

        layer_combo = QgsMapLayerComboBox()
        layer_combo.setFilters(LAYER_FILTER_GEOMETRY)
        layer_row = self.layer_combo_with_file(layer_combo)
        id_field_combo = QComboBox()
        selected_only_check = QCheckBox("Use selected features only")
        file_path_edit = QLineEdit(
            "examples/requests/matrix_origins.csv"
            if is_origin
            else "examples/requests/matrix_destinations.csv"
        )
        file_widget = self._line_with_browse(file_path_edit, browse_dir=False)
        point_layer_label = QLabel("Layer")
        id_field_label = QLabel("ID field")
        file_label = QLabel("File")

        form.addRow(QLabel("Source"), mode_combo)
        form.addRow(point_layer_label, layer_row)
        form.addRow(id_field_label, id_field_combo)
        form.addRow("", selected_only_check)
        form.addRow(file_label, file_widget)

        if is_origin:
            self.matrix_origins_mode_combo = mode_combo
            self.matrix_origins_layer_combo = layer_combo
            self.matrix_origins_layer_row = layer_row
            self.matrix_origins_id_field_combo = id_field_combo
            self.matrix_origins_selected_only_check = selected_only_check
            self.matrix_origins_path_edit = file_path_edit
            self.matrix_origins_point_layer_label = point_layer_label
            self.matrix_origins_id_field_label = id_field_label
            self.matrix_origins_file_label = file_label
        else:
            self.matrix_destinations_mode_combo = mode_combo
            self.matrix_destinations_layer_combo = layer_combo
            self.matrix_destinations_layer_row = layer_row
            self.matrix_destinations_id_field_combo = id_field_combo
            self.matrix_destinations_selected_only_check = selected_only_check
            self.matrix_destinations_path_edit = file_path_edit
            self.matrix_destinations_point_layer_label = point_layer_label
            self.matrix_destinations_id_field_label = id_field_label
            self.matrix_destinations_file_label = file_label

        layer_combo.layerChanged.connect(
            lambda _layer=None, combo=layer_combo, field_combo=id_field_combo: self.populate_id_fields(
                combo.currentLayer(), field_combo
            )
        )
        mode_combo.currentIndexChanged.connect(
            lambda _index, combo=mode_combo, layer=layer_row, layer_label=point_layer_label, field=id_field_combo, field_label=id_field_label, selected=selected_only_check, file_row=file_widget, file_label_widget=file_label: self.update_matrix_source_visibility(
                combo, layer, layer_label, field, field_label, selected, file_row, file_label_widget
            )
        )

        self.populate_id_fields(layer_combo.currentLayer(), id_field_combo)
        self.update_matrix_source_visibility(
            mode_combo,
            layer_row,
            point_layer_label,
            id_field_combo,
            id_field_label,
            selected_only_check,
            file_widget,
            file_label,
        )
        return group

    def run_od(self):
        self.with_service(self._run_od)

    def update_od_source_visibility(self, *_args):
        from_lines = self.od_source_combo.currentData() == OdSource.LINES
        for widget in [self.od_pairs_file_label, self.od_pairs_file_row]:
            widget.setVisible(not from_lines)
        for widget in [
            self.od_lines_layer_label,
            self.od_lines_layer_row,
            self.od_lines_id_field_label,
            self.od_lines_id_field_combo,
            self.od_lines_selected_only_check,
        ]:
            widget.setVisible(from_lines)

    def load_od_lines(self):
        """The OD request of a line layer: each line is one pair, start to end."""
        layer = self.od_lines_layer_combo.currentLayer()
        loaded = self.read_layer_lines(
            layer,
            self.od_lines_id_field_combo.currentText().strip(),
            self.od_lines_selected_only_check.isChecked(),
            what="OD pairs",
        )
        if loaded.cancelled:
            raise ValueError("reading the lines was cancelled")
        if not loaded.points:
            raise ValueError("layer '{}' has no usable lines".format(loaded.source))
        document, renamed = od_pairs_document(
            [
                (line.raw_id or "{}_{}".format(layer.name(), line.fid), line.start, line.end)
                for line in loaded.points
            ]
        )
        notes = loaded.notes(renamed)
        if notes:
            self.log("OD pairs from '{}': {}".format(loaded.source, " ".join(notes)))
        return document

    def _run_od(self):
        try:
            if self.od_source_combo.currentData() == OdSource.LINES:
                document = self.load_od_lines()
            else:
                document = self.load_od_document(
                    self.resolve_local_path(self.od_pairs_path_edit.text())
                )
            document["connectivity"] = self.build_connectivity_policy("batch")
            document["fallback"] = self.build_fallback_policy("batch")
            document["alternatives"] = self.build_alternative_options("batch")
        except Exception as exc:
            self.alert("Failed to load OD input: {}".format(exc))
            return
        try:
            allowed = self.confirm_unsafe_failure_modes("batch", "OD")
        except ValueError as exc:
            self.alert("Invalid batch advanced options: {}".format(exc))
            return
        if not allowed:
            self.log("Cancelled the OD request before sending unsafe fallback options.")
            return

        payload = {"request": document}
        profile_id = self.selected_profile_id()
        if profile_id:
            payload["profile_id"] = profile_id

        self.save_settings()
        self.start_api_request(
            endpoint="/v1/od",
            payload=payload,
            output_path=self.od_output_path_edit.text(),
            layer_name="netweevil_od",
            analysis_kind="od",
        )

    def run_matrix(self):
        self.with_service(self._run_matrix)

    def _run_matrix(self):
        try:
            origins = self.load_matrix_source(
                self.matrix_origins_mode_combo,
                self.matrix_origins_layer_combo,
                self.matrix_origins_id_field_combo,
                self.matrix_origins_selected_only_check,
                self.matrix_origins_path_edit,
            )
            destinations = self.load_matrix_source(
                self.matrix_destinations_mode_combo,
                self.matrix_destinations_layer_combo,
                self.matrix_destinations_id_field_combo,
                self.matrix_destinations_selected_only_check,
                self.matrix_destinations_path_edit,
            )
            connectivity = self.build_connectivity_policy("batch")
            fallback = self.build_fallback_policy("batch")
            alternatives = self.build_alternative_options("batch")
        except Exception as exc:
            self.alert("Failed to load matrix input: {}".format(exc))
            return
        origins["connectivity"] = connectivity
        origins["fallback"] = fallback
        origins["alternatives"] = alternatives
        destinations["connectivity"] = connectivity
        destinations["fallback"] = fallback
        destinations["alternatives"] = alternatives
        try:
            allowed = self.confirm_unsafe_failure_modes("batch", "matrix")
        except ValueError as exc:
            self.alert("Invalid batch advanced options: {}".format(exc))
            return
        if not allowed:
            self.log("Cancelled the matrix request before sending unsafe fallback options.")
            return

        payload = {"request": {"origins": origins, "destinations": destinations}}
        profile_id = self.selected_profile_id()
        if profile_id:
            payload["profile_id"] = profile_id

        self.save_settings()
        self.start_api_request(
            endpoint="/v1/matrix",
            payload=payload,
            output_path=self.matrix_output_path_edit.text(),
            layer_name="netweevil_matrix",
            analysis_kind="matrix",
        )

    def load_matrix_source(
        self, mode_combo, layer_combo, id_field_combo, selected_only_check, path_edit
    ):
        if mode_combo.currentData() == MatrixSourceMode.FILE:
            return self.load_point_set_document(self.resolve_local_path(path_edit.text()))
        return self.load_point_set_from_layer(
            layer_combo.currentLayer(),
            id_field_combo.currentText().strip(),
            selected_only_check.isChecked(),
        )

    def populate_id_fields(self, layer, field_combo):
        field_combo.clear()
        field_combo.addItem("(auto)")
        if layer is None:
            return
        for field in layer.fields():
            field_combo.addItem(field.name())
        preferred = field_combo.findText("id")
        if preferred >= 0:
            field_combo.setCurrentIndex(preferred)

    def update_matrix_source_visibility(
        self,
        mode_combo,
        layer_combo,
        layer_label,
        field_combo,
        field_label,
        selected_only_check,
        file_widget,
        file_label,
    ):
        using_layer = mode_combo.currentData() == MatrixSourceMode.LAYER
        layer_label.setVisible(using_layer)
        layer_combo.setVisible(using_layer)
        field_label.setVisible(using_layer)
        field_combo.setVisible(using_layer)
        selected_only_check.setVisible(using_layer)
        file_label.setVisible(not using_layer)
        file_widget.setVisible(not using_layer)

    def load_point_set_from_layer(self, layer, id_field_name, selected_only):
        loaded = self.read_layer_points(
            layer, id_field_name, selected_only, what="matrix source"
        )
        if loaded.cancelled:
            raise ValueError("reading the matrix source was cancelled")
        if not loaded.points:
            raise ValueError("matrix source layer '{}' has no usable points".format(layer.name()))
        self.log_point_notes("Matrix points", loaded)
        points = [
            {
                "id": point.raw_id or "{}_{}".format(layer.name(), point.fid),
                "lon": point.lon,
                "lat": point.lat,
            }
            for point in loaded.points
        ]
        return {
            "points": points,
            "snap": {"max_distance_m": 500.0},
            "returns": {"geometry": "full"},
        }

    def load_od_document(self, path):
        suffix = path.suffix.lower()
        if suffix == ".csv":
            return self.load_od_csv(path)
        if suffix == ".json":
            parsed = self.read_json(path)
            if isinstance(parsed, dict) and "pairs" in parsed:
                parsed.setdefault("snap", {"max_distance_m": 500.0})
                parsed.setdefault("returns", {"geometry": "full"})
                return parsed
        raise ValueError("OD input must be a CSV or a JSON object containing pairs.")

    def load_point_set_document(self, path):
        suffix = path.suffix.lower()
        if suffix == ".csv":
            return self.load_point_set_csv(path)
        if suffix == ".json":
            parsed = self.read_json(path)
            if isinstance(parsed, dict) and "points" in parsed:
                parsed.setdefault("snap", {"max_distance_m": 500.0})
                parsed.setdefault("returns", {"geometry": "full"})
                return parsed
        raise ValueError("Point-set input must be a CSV or a JSON object containing points.")

    def load_od_csv(self, path):
        with path.open("r", encoding="utf-8", newline="") as handle:
            reader = csv.DictReader(handle)
            pairs = []
            for row in reader:
                pair_id = self.csv_value(row, "id")
                source_lon = float(self.csv_value(row, "source_lon"))
                source_lat = float(self.csv_value(row, "source_lat"))
                target_lon = float(self.csv_value(row, "target_lon"))
                target_lat = float(self.csv_value(row, "target_lat"))
                pairs.append(
                    {
                        "pair_id": pair_id,
                        "origin": {
                            "id": "{}:source".format(pair_id),
                            "lon": source_lon,
                            "lat": source_lat,
                            "z": float(row["source_z"]) if (row.get("source_z") or "").strip() else None,
                        },
                        "destination": {
                            "id": "{}:target".format(pair_id),
                            "lon": target_lon,
                            "lat": target_lat,
                            "z": float(row["target_z"]) if (row.get("target_z") or "").strip() else None,
                        },
                    }
                )
        return {
            "pairs": pairs,
            "snap": {"max_distance_m": 500.0},
            "returns": {"geometry": "full"},
        }

    def load_point_set_csv(self, path):
        with path.open("r", encoding="utf-8", newline="") as handle:
            reader = csv.DictReader(handle)
            points = []
            for row in reader:
                points.append(
                    {
                        "id": self.csv_value(row, "id"),
                        "lon": float(self.csv_value(row, "lon")),
                        "lat": float(self.csv_value(row, "lat")),
                        "z": float(row["z"]) if (row.get("z") or "").strip() else None,
                    }
                )
        return {
            "points": points,
            "snap": {"max_distance_m": 500.0},
            "returns": {"geometry": "full"},
        }

    def csv_value(self, row, column):
        value = row.get(column)
        if value is not None and value.strip():
            return value.strip()
        raise ValueError("Missing required CSV value for column '{}'".format(column))
