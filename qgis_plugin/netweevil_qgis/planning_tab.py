"""Vehicle routing and location-allocation tabs.

Both analyses run as jobs: the request is sent with `async`, the job is
polled until it ends, and the result becomes memory layers in a group.
"""

import json
import urllib.parse

from qgis.PyQt.QtCore import QSettings, QTimer
from qgis.PyQt.QtWidgets import (
    QCheckBox,
    QComboBox,
    QFormLayout,
    QGroupBox,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QPlainTextEdit,
    QProgressBar,
    QPushButton,
    QVBoxLayout,
    QWidget,
)
from qgis.core import (
    QgsCategorizedSymbolRenderer,
    QgsCoordinateTransform,
    QgsFeature,
    QgsGeometry,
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
from qgis.gui import QgsMapLayerComboBox

from . import planning_model as model
from .compat import GEOM_POINT, LAYER_FILTER_POINT, MSG_WARNING
from .constants import SETTINGS_PREFIX
from .request_errors import request_error_message

NO_FIELD = "(none)"
JOB_POLL_MS = 700


class PlanningTabMixin:
    # --- Shared: jobs, point layers, memory layers ---

    def _planning_field_combo(self, tooltip):
        combo = QComboBox()
        combo.setToolTip(tooltip)
        return combo

    def _populate_planning_fields(self, layer, combos):
        """Fill optional field combos; a field with the preferred name is chosen."""
        names = [field.name() for field in layer.fields()] if layer is not None else []
        for combo, preferred in combos:
            combo.clear()
            combo.addItem(NO_FIELD)
            for name in names:
                combo.addItem(name)
            for name in names:
                if name.lower() in preferred:
                    combo.setCurrentIndex(combo.findText(name))
                    break

    def planning_points(self, layer, id_combo, selected_only, what, extra_fields=None):
        """Point rows of a project layer in WGS84: id, lon, lat and the extra raw values."""
        if layer is None:
            raise ValueError("choose a point layer for the {}".format(what))
        if QgsWkbTypes.geometryType(layer.wkbType()) != GEOM_POINT:
            raise ValueError("layer '{}' is not a point layer".format(layer.name()))
        features = layer.getSelectedFeatures() if selected_only else layer.getFeatures()
        id_field = id_combo.currentText().strip()
        transform = QgsCoordinateTransform(layer.crs(), self.wgs84, QgsProject.instance())
        rows = []
        seen = set()
        for feature in features:
            point = transform.transform(self.feature_point(feature))
            point_id = self.feature_value(feature, id_field) or "{}_{}".format(
                layer.name(), feature.id()
            )
            if point_id in seen:
                raise ValueError(
                    "the {} have two points with the id '{}'".format(what, point_id)
                )
            seen.add(point_id)
            row = {"id": point_id, "lon": point.x(), "lat": point.y()}
            for key, combo in (extra_fields or {}).items():
                name = combo.currentText().strip()
                row[key] = self.feature_value(feature, name) if name and name != NO_FIELD else ""
            rows.append(row)
        return rows

    def run_plan(self, plan, *, analysis=None, request=None, plan_options=None):
        """Start a stored or inline scenario plan and return its job and run IDs."""
        if (analysis is None) != (request is None):
            raise ValueError("Supply both analysis and request to override the plan.")
        payload = {"plan": plan}
        if analysis is not None:
            payload.update(analysis=analysis, request=request)
        if plan_options is not None:
            payload["plan_options"] = plan_options
        _, body = self.http_post_json(self.service_url("/v1/plans/run"), payload)
        return json.loads(body)

    def plan_job(self, job_id):
        """Read progress without blocking the QGIS event loop until completion."""
        path = "/v1/workspace/jobs/" + urllib.parse.quote(job_id, safe="")
        return self.http_get_json(self.service_url(path))

    def load_plan_result(self, run_id, analysis_id, layer_name=None):
        """Load a completed plan comparison as a GeoJSON layer."""
        path = "/v1/plans/runs/{}/{}?format=geojson".format(
            urllib.parse.quote(run_id, safe=""), urllib.parse.quote(analysis_id, safe="")
        )
        result = self.http_get_json(self.service_url(path))
        name = layer_name or "{} - {}".format(run_id, analysis_id)
        layer = self.load_output_layer(self.write_temp_geojson(name, result), name)
        if layer is not None:
            self.set_last_output_layers([layer])
        return layer

    def start_planning_job(self, kind, endpoint, payload, on_done):
        """Send a job request and poll it. `kind` is "vrp" or "la"."""
        if getattr(self, "_planning_job", None) is not None:
            self.alert("A planning job is running. Wait until it ends.")
            return False
        widgets = self._planning_widgets[kind]
        url = self.service_url(endpoint)
        self.log("POST {}".format(url))
        try:
            _content_type, body = self.http_post_json(url, payload)
            started = json.loads(body.decode("utf-8"))
        except Exception as exc:
            self.alert(request_error_message(exc, self.timeout_seconds()))
            return False
        job_id = started.get("job_id") if isinstance(started, dict) else None
        if not job_id:
            # The server answered with the result itself.
            on_done(started)
            return True
        self._planning_job = {"kind": kind, "job_id": job_id, "on_done": on_done}
        widgets["run"].setEnabled(False)
        widgets["progress"].setRange(0, 0)
        widgets["progress"].setVisible(True)
        widgets["status"].setText("Job {} started.".format(job_id))
        self.planning_job_timer.start(JOB_POLL_MS)
        return True

    def poll_planning_job(self):
        job = getattr(self, "_planning_job", None)
        if job is None:
            self.planning_job_timer.stop()
            return
        widgets = self._planning_widgets[job["kind"]]
        url = "{}/v1/workspace/jobs/{}".format(
            self.api_base_url(), urllib.parse.quote(job["job_id"], safe="")
        )
        try:
            record = self.http_get_json(url)
        except Exception as exc:
            widgets["status"].setText("Job status could not be read: {}".format(exc))
            return
        state = record.get("state")
        if state == "running":
            percent = record.get("percent")
            if isinstance(percent, (int, float)):
                widgets["progress"].setRange(0, 100)
                widgets["progress"].setValue(int(max(0, min(100, percent))))
            else:
                widgets["progress"].setRange(0, 0)
            widgets["status"].setText(
                record.get("message") or record.get("stage") or "Running"
            )
            return
        self.planning_job_timer.stop()
        self._planning_job = None
        widgets["run"].setEnabled(True)
        widgets["progress"].setVisible(False)
        if state == "failed":
            widgets["status"].setText("The job failed.")
            self.alert("The job failed: {}".format(record.get("error") or "no reason given"))
            return
        widgets["status"].setText("Done.")
        job["on_done"](record.get("result") or {})

    def planning_memory_layer(self, name, geometry, fields, rows):
        """A memory layer in WGS84. `geometry` is "Point" or "LineString"."""
        uri = "{}?crs=EPSG:4326&{}".format(
            geometry, "&".join("field={}:{}".format(n, t) for n, t in fields)
        )
        layer = QgsVectorLayer(uri, name, "memory")
        provider = layer.dataProvider()
        features = []
        for coordinates, attributes in rows:
            feature = QgsFeature(layer.fields())
            if geometry == "Point":
                feature.setGeometry(
                    QgsGeometry.fromPointXY(QgsPointXY(coordinates[0], coordinates[1]))
                )
            else:
                feature.setGeometry(
                    QgsGeometry.fromPolylineXY([QgsPointXY(c[0], c[1]) for c in coordinates])
                )
            feature.setAttributes([attributes.get(n) for n, _t in fields])
            features.append(feature)
        provider.addFeatures(features)
        layer.updateExtents()
        return layer

    def planning_color_renderer(self, layer, field, rows, symbol_for):
        """One category for each value of `field`, coloured by the `color` attribute."""
        categories = []
        seen = set()
        for _coordinates, attributes in rows:
            value = attributes.get(field)
            if value is None or value in seen:
                continue
            seen.add(value)
            categories.append(
                QgsRendererCategory(value, symbol_for(attributes.get("color")), str(value))
            )
        layer.setRenderer(QgsCategorizedSymbolRenderer(field, categories))

    def planning_labels(self, layer, field):
        try:
            settings = QgsPalLayerSettings()
            settings.fieldName = field
            settings.enabled = True
            text_format = QgsTextFormat()
            text_format.setSize(8)
            buffer = QgsTextBufferSettings()
            buffer.setEnabled(True)
            buffer.setSize(1.0)
            text_format.setBuffer(buffer)
            settings.setFormat(text_format)
            layer.setLabeling(QgsVectorLayerSimpleLabeling(settings))
            layer.setLabelsEnabled(True)
        except Exception as exc:
            self.log("Labels could not be configured: {}".format(exc), MSG_WARNING)

    def add_planning_layers(self, group_name, layers):
        """Put the non-empty layers in a new group; the first one is on top."""
        group = self.create_result_group(group_name)
        loaded = []
        for layer in layers:
            if layer is None or layer.featureCount() == 0:
                continue
            QgsProject.instance().addMapLayer(layer, False)
            group.addLayer(layer)
            loaded.append(layer)
            self.log("Loaded layer '{}' with {} feature(s).".format(layer.name(), layer.featureCount()))
        if loaded:
            self.set_last_output_layers(loaded)
        else:
            self.log("The result had no features to load.", MSG_WARNING)

    def save_planning_response(self, response, path_text):
        path = self.resolve_local_path(path_text)
        try:
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(json.dumps(response), encoding="utf-8")
            self.log("Saved API response to {}".format(path))
        except OSError as exc:
            self.log("The response could not be saved: {}".format(exc), MSG_WARNING)

    def _planning_run_row(self, kind, run_label, run, save_request):
        """Progress bar, status line and the buttons of a planning tab."""
        if not hasattr(self, "_planning_widgets"):
            self._planning_widgets = {}
            self._planning_job = None
            self.planning_job_timer = QTimer(self)
            self.planning_job_timer.timeout.connect(self.poll_planning_job)
        box = QVBoxLayout()
        progress = QProgressBar()
        progress.setVisible(False)
        status = QLabel("")
        status.setWordWrap(True)
        box.addWidget(progress)
        box.addWidget(status)
        row = QHBoxLayout()
        save_button = QPushButton("Save Request")
        save_button.setToolTip("Write the request JSON to disk without running it.")
        save_button.clicked.connect(save_request)
        run_button = QPushButton(run_label)
        run_button.clicked.connect(run)
        row.addWidget(save_button)
        row.addStretch(1)
        row.addWidget(run_button)
        box.addLayout(row)
        self._planning_widgets[kind] = {"progress": progress, "status": status, "run": run_button}
        return box

    def _planning_advanced(self, placeholder):
        edit = QPlainTextEdit()
        edit.setPlaceholderText(placeholder)
        edit.setMaximumHeight(120)
        edit.setToolTip(
            "A JSON object merged into the request. Objects merge by key; lists and "
            "values replace what the form sets."
        )
        return edit

    def write_planning_request(self, payload, path_text):
        path = self.resolve_local_path(path_text)
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps(payload, indent=2), encoding="utf-8")
        self.log("Wrote request to {}".format(path))

    # --- Vehicle routing ---

    def _build_vrp_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)
        summary = QLabel(
            "Assign the jobs of a point layer to a fleet and order the stops of each "
            "route with the selected profile. Times are seconds on your own clock; "
            "H:MM or H:MM:SS is accepted too."
        )
        summary.setWordWrap(True)
        layout.addWidget(summary)

        points_group = QGroupBox("Depots and jobs")
        points_form = QFormLayout(points_group)
        self.vrp_depot_layer_combo = QgsMapLayerComboBox()
        self.vrp_depot_layer_combo.setFilters(LAYER_FILTER_POINT)
        self.vrp_depot_layer_combo.setToolTip("The vehicles start and end at the first depot.")
        self.vrp_depot_id_combo = QComboBox()
        self.vrp_job_layer_combo = QgsMapLayerComboBox()
        self.vrp_job_layer_combo.setFilters(LAYER_FILTER_POINT)
        self.vrp_job_id_combo = QComboBox()
        self.vrp_job_selected_check = QCheckBox("Use selected jobs only")
        self.vrp_delivery_combo = self._planning_field_combo(
            "Amount delivered to the job; '(none)' delivers 1 to each job."
        )
        self.vrp_service_combo = self._planning_field_combo(
            "Service time of the job in seconds; '(none)' uses the default."
        )
        self.vrp_earliest_combo = self._planning_field_combo("Earliest start of the service.")
        self.vrp_latest_combo = self._planning_field_combo("Latest start of the service.")
        points_form.addRow("Depot layer", self.vrp_depot_layer_combo)
        points_form.addRow("Depot ID field", self.vrp_depot_id_combo)
        points_form.addRow("Job layer", self.vrp_job_layer_combo)
        points_form.addRow("Job ID field", self.vrp_job_id_combo)
        points_form.addRow("", self.vrp_job_selected_check)
        points_form.addRow("Delivery field", self.vrp_delivery_combo)
        points_form.addRow("Service s field", self.vrp_service_combo)
        points_form.addRow("Earliest field", self.vrp_earliest_combo)
        points_form.addRow("Latest field", self.vrp_latest_combo)
        layout.addWidget(points_group)

        fleet_group = QGroupBox("Fleet")
        fleet_form = QFormLayout(fleet_group)
        self.vrp_type_edit = QLineEdit("van")
        self.vrp_count_edit = QLineEdit("2")
        self.vrp_capacity_edit = QLineEdit("")
        self.vrp_capacity_edit.setPlaceholderText("no limit")
        self.vrp_capacity_edit.setToolTip("Largest load of a vehicle, in the unit of the delivery field.")
        self.vrp_shift_start_edit = QLineEdit("8:00")
        self.vrp_shift_end_edit = QLineEdit("17:00")
        fleet_form.addRow("Vehicle type", self.vrp_type_edit)
        fleet_form.addRow("Vehicles", self.vrp_count_edit)
        fleet_form.addRow("Capacity", self.vrp_capacity_edit)
        fleet_form.addRow("Shift starts", self.vrp_shift_start_edit)
        fleet_form.addRow("Shift ends", self.vrp_shift_end_edit)
        layout.addWidget(fleet_group)

        plan_group = QGroupBox("Plan")
        plan_form = QFormLayout(plan_group)
        self.vrp_id_edit = QLineEdit("qgis_vrp_001")
        self.vrp_objective_combo = QComboBox()
        for label, value in model.VRP_OBJECTIVES:
            self.vrp_objective_combo.addItem(label, value)
        self.vrp_time_limit_edit = QLineEdit("10")
        self.vrp_time_limit_edit.setToolTip(
            "The search stops after this many seconds and returns the best plan."
        )
        self.vrp_default_service_edit = QLineEdit("0")
        self.vrp_geometry_check = QCheckBox("Route geometry along the streets")
        self.vrp_geometry_check.setChecked(True)
        self.vrp_output_path_edit = QLineEdit(".netweevil/runs/vrp/qgis_vrp.json")
        self.vrp_request_path_edit = QLineEdit(".netweevil/requests/vrp_from_qgis.json")
        plan_form.addRow("Plan id", self.vrp_id_edit)
        plan_form.addRow("Minimize", self.vrp_objective_combo)
        plan_form.addRow("Time limit s", self.vrp_time_limit_edit)
        plan_form.addRow("Default service s", self.vrp_default_service_edit)
        plan_form.addRow("", self.vrp_geometry_check)
        plan_form.addRow(
            "Response path",
            self._line_with_browse(self.vrp_output_path_edit, browse_dir=False, save_dialog=True),
        )
        plan_form.addRow(
            "Optional request JSON",
            self._line_with_browse(self.vrp_request_path_edit, browse_dir=False, save_dialog=True),
        )
        layout.addWidget(plan_group)

        advanced_group = QGroupBox("Advanced JSON")
        advanced_layout = QVBoxLayout(advanced_group)
        self.vrp_advanced_edit = self._planning_advanced(
            '{"options": {"seed": 7}, "fleet": {"vehicle_types": [...]}, "shipments": [...]}'
        )
        advanced_layout.addWidget(self.vrp_advanced_edit)
        layout.addWidget(self._make_toggle_section("Advanced JSON", advanced_group))
        layout.addWidget(advanced_group)

        layout.addLayout(
            self._planning_run_row("vrp", "Plan Routes", self.run_vrp, self.write_vrp_request)
        )

        self.vrp_depot_layer_combo.layerChanged.connect(self.populate_vrp_fields)
        self.vrp_job_layer_combo.layerChanged.connect(self.populate_vrp_fields)
        self.populate_vrp_fields()
        layout.addStretch(1)
        return tab

    def populate_vrp_fields(self, *_args):
        self.populate_id_fields(self.vrp_depot_layer_combo.currentLayer(), self.vrp_depot_id_combo)
        job_layer = self.vrp_job_layer_combo.currentLayer()
        self.populate_id_fields(job_layer, self.vrp_job_id_combo)
        self._populate_planning_fields(
            job_layer,
            [
                (self.vrp_delivery_combo, ("delivery", "demand", "amount")),
                (self.vrp_service_combo, ("service_s",)),
                (self.vrp_earliest_combo, ("earliest_s",)),
                (self.vrp_latest_combo, ("latest_s",)),
            ],
        )

    def build_vrp_payload(self):
        depots = self.planning_points(
            self.vrp_depot_layer_combo.currentLayer(), self.vrp_depot_id_combo, False, "depots"
        )
        jobs = self.planning_points(
            self.vrp_job_layer_combo.currentLayer(),
            self.vrp_job_id_combo,
            self.vrp_job_selected_check.isChecked(),
            "jobs",
            {
                "delivery": self.vrp_delivery_combo,
                "service_s": self.vrp_service_combo,
                "earliest_s": self.vrp_earliest_combo,
                "latest_s": self.vrp_latest_combo,
            },
        )
        form = {
            "plan_id": self.vrp_id_edit.text().strip(),
            "type_id": self.vrp_type_edit.text().strip(),
            "count": self.parse_int_with_default(self.vrp_count_edit.text(), "Vehicles", 1),
            "capacity": self.vrp_capacity_edit.text(),
            "shift_start": self.vrp_shift_start_edit.text(),
            "shift_end": self.vrp_shift_end_edit.text(),
            "objective": self.vrp_objective_combo.currentData(),
            "time_limit_s": self.vrp_time_limit_edit.text(),
            "default_service_s": self.vrp_default_service_edit.text(),
            "geometry": self.vrp_geometry_check.isChecked(),
            "profile_id": self.selected_profile_id(),
        }
        advanced = model.parse_advanced_json(self.vrp_advanced_edit.toPlainText(), "Advanced JSON")
        return model.vrp_request(form, depots, jobs, advanced)

    def write_vrp_request(self):
        try:
            payload = self.build_vrp_payload()
        except ValueError as exc:
            self.alert("Invalid vehicle routing values: {}".format(exc))
            return
        self.write_planning_request(payload, self.vrp_request_path_edit.text())
        self.save_settings()

    def run_vrp(self):
        if not self.ensure_service():
            return
        try:
            payload = self.build_vrp_payload()
        except ValueError as exc:
            self.alert("Invalid vehicle routing values: {}".format(exc))
            return
        self.save_settings()
        request = payload["request"]
        self.log(
            "Planning routes for {} job(s) with {} vehicle type(s).".format(
                len(request.get("jobs") or []), len(request["fleet"]["vehicle_types"])
            )
        )
        plan_id = request.get("analysis_id") or "netweevil_vrp"
        self.start_planning_job(
            "vrp", "/v1/vrp", payload, lambda response: self.load_vrp_layers(response, plan_id)
        )

    def load_vrp_layers(self, response, plan_id):
        self.save_planning_response(response, self.vrp_output_path_edit.text())
        for line in model.vrp_summary_lines(response):
            self.log(line)
        rows = model.vrp_layers(response)

        stops = self.planning_memory_layer("stops", "Point", model.VRP_STOP_FIELDS, rows["stops"])
        self.planning_color_renderer(
            stops,
            "route",
            rows["stops"],
            lambda color: QgsMarkerSymbol.createSimple(
                {
                    "name": "circle",
                    "color": color or "#1971c2",
                    "outline_color": "#ffffff",
                    "outline_width": "0.5",
                    "size": "3.4",
                }
            ),
        )
        self.planning_labels(stops, "label")

        unassigned = self.planning_memory_layer(
            "unassigned", "Point", model.VRP_UNASSIGNED_FIELDS, rows["unassigned"]
        )
        unassigned.renderer().setSymbol(
            QgsMarkerSymbol.createSimple(
                {
                    "name": "cross_fill",
                    "color": "#c92a2a",
                    "outline_color": "#ffffff",
                    "outline_width": "0.4",
                    "size": "3.6",
                }
            )
        )

        routes = self.planning_memory_layer(
            "routes", "LineString", model.VRP_ROUTE_FIELDS, rows["routes"]
        )
        self.planning_color_renderer(
            routes,
            "route",
            rows["routes"],
            lambda color: QgsLineSymbol.createSimple(
                {"line_color": color or "#1971c2", "line_width": "1.1"}
            ),
        )
        self.add_planning_layers(plan_id, [unassigned, stops, routes])
        self.vrp_id_edit.setText(self.next_numbered_id(self.vrp_id_edit.text(), "qgis_vrp"))

    # --- Location-allocation ---

    def _build_location_allocation_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)
        summary = QLabel(
            "Choose sites from the candidate points and allocate the weighted demand "
            "points to them by travel time with the selected profile."
        )
        summary.setWordWrap(True)
        layout.addWidget(summary)

        demand_group = QGroupBox("Demand")
        demand_form = QFormLayout(demand_group)
        self.la_demand_layer_combo = QgsMapLayerComboBox()
        self.la_demand_layer_combo.setFilters(LAYER_FILTER_POINT)
        self.la_demand_id_combo = QComboBox()
        self.la_weight_combo = self._planning_field_combo(
            "Demand at the point; '(none)' gives each point the weight 1."
        )
        self.la_demand_selected_check = QCheckBox("Use selected features only")
        demand_form.addRow("Demand layer", self.la_demand_layer_combo)
        demand_form.addRow("ID field", self.la_demand_id_combo)
        demand_form.addRow("Weight field", self.la_weight_combo)
        demand_form.addRow("", self.la_demand_selected_check)
        layout.addWidget(demand_group)

        candidate_group = QGroupBox("Candidates")
        candidate_form = QFormLayout(candidate_group)
        self.la_from_demand_check = QCheckBox("Use the demand points as candidates")
        self.la_candidate_layer_combo = QgsMapLayerComboBox()
        self.la_candidate_layer_combo.setFilters(LAYER_FILTER_POINT)
        self.la_candidate_id_combo = QComboBox()
        self.la_capacity_combo = self._planning_field_combo(
            "Largest demand weight a site can serve; used with 'Obey site capacities'."
        )
        self.la_fixed_cost_combo = self._planning_field_combo(
            "Cost of opening the site; used by the budget and by fixed costs plus travel."
        )
        self.la_candidate_selected_check = QCheckBox("Use selected features only")
        candidate_form.addRow("", self.la_from_demand_check)
        candidate_form.addRow("Candidate layer", self.la_candidate_layer_combo)
        candidate_form.addRow("ID field", self.la_candidate_id_combo)
        candidate_form.addRow("Capacity field", self.la_capacity_combo)
        candidate_form.addRow("Fixed cost field", self.la_fixed_cost_combo)
        candidate_form.addRow("", self.la_candidate_selected_check)
        layout.addWidget(candidate_group)

        problem_group = QGroupBox("Problem")
        problem_form = QFormLayout(problem_group)
        self.la_id_edit = QLineEdit("qgis_sites_001")
        self.la_problem_combo = QComboBox()
        for label, value in model.SITING_PROBLEMS:
            self.la_problem_combo.addItem(label, value)
        self.la_facilities_edit = QLineEdit("3")
        self.la_coverage_edit = QLineEdit("600")
        self.la_coverage_edit.setToolTip("A site covers the demand within this travel time in seconds.")
        self.la_share_edit = QLineEdit("1")
        self.la_share_edit.setToolTip("Part of the demand weight to cover, from 0 to 1.")
        self.la_budget_edit = QLineEdit("")
        self.la_budget_edit.setPlaceholderText("none")
        self.la_budget_edit.setToolTip("Limit on the fixed costs of the chosen sites.")
        self.la_capacitated_check = QCheckBox("Obey site capacities")
        self.la_cutoff_edit = QLineEdit("1800")
        self.la_cutoff_edit.setToolTip("Trips longer than this many seconds are not considered.")
        self.la_direction_combo = QComboBox()
        self.la_direction_combo.addItem("Demand travels to the site", "to_facility")
        self.la_direction_combo.addItem("The site travels to the demand", "from_facility")
        self.la_max_lines_edit = QLineEdit("5000")
        self.la_max_lines_edit.setToolTip("Most allocation lines in the result layer.")
        self.la_output_path_edit = QLineEdit(".netweevil/runs/location_allocation/qgis_sites.json")
        self.la_request_path_edit = QLineEdit(
            ".netweevil/requests/location_allocation_from_qgis.json"
        )
        self.la_facilities_label = QLabel("Sites to choose")
        self.la_coverage_label = QLabel("Coverage cutoff s")
        self.la_share_label = QLabel("Share to cover")
        self.la_budget_label = QLabel("Budget")
        problem_form.addRow("Analysis id", self.la_id_edit)
        problem_form.addRow("Problem", self.la_problem_combo)
        problem_form.addRow(self.la_facilities_label, self.la_facilities_edit)
        problem_form.addRow(self.la_coverage_label, self.la_coverage_edit)
        problem_form.addRow(self.la_share_label, self.la_share_edit)
        problem_form.addRow(self.la_budget_label, self.la_budget_edit)
        problem_form.addRow("", self.la_capacitated_check)
        problem_form.addRow("Travel cutoff s", self.la_cutoff_edit)
        problem_form.addRow("Direction", self.la_direction_combo)
        problem_form.addRow("Max allocation lines", self.la_max_lines_edit)
        problem_form.addRow(
            "Response path",
            self._line_with_browse(self.la_output_path_edit, browse_dir=False, save_dialog=True),
        )
        problem_form.addRow(
            "Optional request JSON",
            self._line_with_browse(self.la_request_path_edit, browse_dir=False, save_dialog=True),
        )
        layout.addWidget(problem_group)

        advanced_group = QGroupBox("Advanced JSON")
        advanced_layout = QVBoxLayout(advanced_group)
        self.la_advanced_edit = self._planning_advanced(
            '{"problem": {"curve": {"min": 1, "max": 6}}, "modes": [...], "options": {"seed": 7}}'
        )
        advanced_layout.addWidget(self.la_advanced_edit)
        layout.addWidget(self._make_toggle_section("Advanced JSON", advanced_group))
        layout.addWidget(advanced_group)

        layout.addLayout(
            self._planning_run_row(
                "la",
                "Choose Sites",
                self.run_location_allocation,
                self.write_location_allocation_request,
            )
        )

        self.la_demand_layer_combo.layerChanged.connect(self.populate_location_allocation_fields)
        self.la_candidate_layer_combo.layerChanged.connect(
            self.populate_location_allocation_fields
        )
        self.la_problem_combo.currentIndexChanged.connect(
            self.update_location_allocation_visibility
        )
        self.la_from_demand_check.toggled.connect(self.update_location_allocation_visibility)
        self.populate_location_allocation_fields()
        self.update_location_allocation_visibility()
        layout.addStretch(1)
        return tab

    def populate_location_allocation_fields(self, *_args):
        demand_layer = self.la_demand_layer_combo.currentLayer()
        self.populate_id_fields(demand_layer, self.la_demand_id_combo)
        self._populate_planning_fields(
            demand_layer, [(self.la_weight_combo, ("weight", "demand", "population"))]
        )
        candidate_layer = self.la_candidate_layer_combo.currentLayer()
        self.populate_id_fields(candidate_layer, self.la_candidate_id_combo)
        self._populate_planning_fields(
            candidate_layer,
            [
                (self.la_capacity_combo, ("capacity",)),
                (self.la_fixed_cost_combo, ("fixed_cost",)),
            ],
        )

    def update_location_allocation_visibility(self, *_args):
        problem = self.la_problem_combo.currentData()
        from_demand = self.la_from_demand_check.isChecked()
        for widget in [
            self.la_candidate_layer_combo,
            self.la_candidate_id_combo,
            self.la_capacity_combo,
            self.la_fixed_cost_combo,
            self.la_candidate_selected_check,
        ]:
            widget.setEnabled(not from_demand)
        for widgets, shown in [
            ((self.la_facilities_label, self.la_facilities_edit), problem != "minimize_facilities"),
            ((self.la_coverage_label, self.la_coverage_edit), problem in model.COVERAGE_PROBLEMS),
            ((self.la_share_label, self.la_share_edit), problem == "minimize_facilities"),
            ((self.la_budget_label, self.la_budget_edit), problem in model.BUDGET_PROBLEMS),
        ]:
            for widget in widgets:
                widget.setVisible(shown)
        self.la_capacitated_check.setVisible(problem in model.CAPACITY_PROBLEMS)

    def build_location_allocation_payload(self):
        demand = self.planning_points(
            self.la_demand_layer_combo.currentLayer(),
            self.la_demand_id_combo,
            self.la_demand_selected_check.isChecked(),
            "demand",
            {"weight": self.la_weight_combo},
        )
        from_demand = self.la_from_demand_check.isChecked()
        candidates = []
        if not from_demand:
            candidates = self.planning_points(
                self.la_candidate_layer_combo.currentLayer(),
                self.la_candidate_id_combo,
                self.la_candidate_selected_check.isChecked(),
                "candidates",
                {"capacity": self.la_capacity_combo, "fixed_cost": self.la_fixed_cost_combo},
            )
        form = {
            "analysis_id": self.la_id_edit.text().strip(),
            "problem_type": self.la_problem_combo.currentData(),
            "facilities": self.la_facilities_edit.text(),
            "coverage_s": self.la_coverage_edit.text(),
            "share": self.la_share_edit.text(),
            "budget": self.la_budget_edit.text(),
            "capacitated": self.la_capacitated_check.isChecked(),
            "cutoff_s": self.la_cutoff_edit.text(),
            "direction": self.la_direction_combo.currentData(),
            "profile_id": self.selected_profile_id(),
            "max_lines": self.parse_int_with_default(
                self.la_max_lines_edit.text(), "Max allocation lines", 5000
            ),
            "candidates_from_demand": from_demand,
        }
        advanced = model.parse_advanced_json(self.la_advanced_edit.toPlainText(), "Advanced JSON")
        return model.location_allocation_request(form, demand, candidates, advanced)

    def write_location_allocation_request(self):
        try:
            payload = self.build_location_allocation_payload()
        except ValueError as exc:
            self.alert("Invalid location-allocation values: {}".format(exc))
            return
        self.write_planning_request(payload, self.la_request_path_edit.text())
        self.save_settings()

    def run_location_allocation(self):
        if not self.ensure_service():
            return
        try:
            payload = self.build_location_allocation_payload()
        except ValueError as exc:
            self.alert("Invalid location-allocation values: {}".format(exc))
            return
        self.save_settings()
        request = payload["request"]
        self.log(
            "Choosing sites for {} demand point(s) ({}).".format(
                len(request["demand"]["points"]), request["problem"]["objective"]["type"]
            )
        )
        analysis_id = request.get("analysis_id") or "netweevil_sites"
        self.start_planning_job(
            "la",
            "/v1/location-allocation",
            payload,
            lambda response: self.load_location_allocation_layers(response, analysis_id),
        )

    def load_location_allocation_layers(self, response, analysis_id):
        self.save_planning_response(response, self.la_output_path_edit.text())
        for line in model.location_allocation_summary_lines(response):
            self.log(line)
        rows = model.location_allocation_layers(response)

        sites = self.planning_memory_layer("sites", "Point", model.SITE_FIELDS, rows["sites"])
        self.planning_color_renderer(
            sites,
            "site",
            rows["sites"],
            lambda color: QgsMarkerSymbol.createSimple(
                {
                    "name": "circle",
                    "color": color or "#1971c2",
                    "outline_color": "#ffffff",
                    "outline_width": "0.7",
                    "size": "5.2",
                }
            ),
        )
        self.planning_labels(sites, "label")

        lines = self.planning_memory_layer(
            "allocation", "LineString", model.ALLOCATION_FIELDS, rows["allocation"]
        )
        self.planning_color_renderer(
            lines,
            "site",
            rows["allocation"],
            lambda color: QgsLineSymbol.createSimple(
                {"line_color": color or "#868e96", "line_width": "0.35"}
            ),
        )
        lines.setOpacity(0.7)
        self.add_planning_layers(analysis_id, [sites, lines])
        self.la_id_edit.setText(self.next_numbered_id(self.la_id_edit.text(), "qgis_sites"))

    # --- Settings ---

    def _planning_setting_widgets(self):
        return {
            "vrp_type": self.vrp_type_edit,
            "vrp_count": self.vrp_count_edit,
            "vrp_capacity": self.vrp_capacity_edit,
            "vrp_shift_start": self.vrp_shift_start_edit,
            "vrp_shift_end": self.vrp_shift_end_edit,
            "vrp_id": self.vrp_id_edit,
            "vrp_objective": self.vrp_objective_combo,
            "vrp_time_limit": self.vrp_time_limit_edit,
            "vrp_default_service": self.vrp_default_service_edit,
            "vrp_geometry": self.vrp_geometry_check,
            "vrp_output_path": self.vrp_output_path_edit,
            "vrp_request_path": self.vrp_request_path_edit,
            "vrp_advanced": self.vrp_advanced_edit,
            "la_id": self.la_id_edit,
            "la_problem": self.la_problem_combo,
            "la_facilities": self.la_facilities_edit,
            "la_coverage": self.la_coverage_edit,
            "la_share": self.la_share_edit,
            "la_budget": self.la_budget_edit,
            "la_capacitated": self.la_capacitated_check,
            "la_cutoff": self.la_cutoff_edit,
            "la_direction": self.la_direction_combo,
            "la_max_lines": self.la_max_lines_edit,
            "la_from_demand": self.la_from_demand_check,
            "la_output_path": self.la_output_path_edit,
            "la_request_path": self.la_request_path_edit,
            "la_advanced": self.la_advanced_edit,
        }

    def save_planning_settings(self):
        settings = QSettings()
        for key, widget in self._planning_setting_widgets().items():
            if isinstance(widget, QCheckBox):
                value = widget.isChecked()
            elif isinstance(widget, QComboBox):
                value = widget.currentData()
            elif isinstance(widget, QPlainTextEdit):
                value = widget.toPlainText().strip()
            else:
                value = widget.text().strip()
            settings.setValue("{}/{}".format(SETTINGS_PREFIX, key), value)

    def load_planning_settings(self):
        for key, widget in self._planning_setting_widgets().items():
            if isinstance(widget, QCheckBox):
                widget.setChecked(self.read_bool_setting(key, widget.isChecked()))
            elif isinstance(widget, QComboBox):
                self.set_combo_by_data(widget, self.read_setting(key, widget.currentData()))
            elif isinstance(widget, QPlainTextEdit):
                widget.setPlainText(self.read_setting(key, widget.toPlainText()))
            else:
                widget.setText(self.read_setting(key, widget.text()))
        self.update_location_allocation_visibility()
