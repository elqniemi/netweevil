"""Connection bar, settings tab, service discovery, and HTTP client."""

import json
from pathlib import Path

from qgis.PyQt.QtWidgets import (
    QComboBox,
    QFormLayout,
    QHBoxLayout,
    QLabel,
    QLineEdit,
    QPushButton,
    QVBoxLayout,
    QWidget,
)
from qgis.core import QgsCoordinateTransform, QgsPointXY, QgsProject

from .compat import MSG_INFO, MSG_WARNING
from .constants import ResponseFormat
from .request_runner import RequestRunner, json_body

# Service discovery should fail fast, so a Run button does not wait the full
# analysis timeout for an API that is not there.
SERVICE_PROBE_TIMEOUT_S = 4.0


class ConnectionMixin:
    def _build_connection_bar(self):
        bar = QWidget()
        layout = QVBoxLayout(bar)
        layout.setContentsMargins(0, 0, 0, 4)
        layout.setSpacing(2)

        url_row = QHBoxLayout()
        # Shown only while there is no connection; a working connection
        # needs no indicator.
        self.connection_status_dot = QLabel("●")
        self.connection_status_dot.setStyleSheet("color: #c92a2a; font-size: 14px;")
        self.api_base_url_edit = QLineEdit("http://127.0.0.1:8080")
        self.api_base_url_edit.setPlaceholderText("http://127.0.0.1:8080")
        self.api_base_url_edit.setToolTip(
            "Address of a running 'netweevil api serve'."
        )
        connect_button = QPushButton("Connect")
        connect_button.setToolTip(
            "Connect and load the dataset, profiles and transit feeds."
        )
        connect_button.clicked.connect(lambda: self.refresh_service(manual=True))
        self.api_base_url_edit.returnPressed.connect(
            lambda: self.refresh_service(manual=True)
        )
        url_row.addWidget(self.connection_status_dot)
        url_row.addWidget(QLabel("API"))
        url_row.addWidget(self.api_base_url_edit, stretch=1)
        url_row.addWidget(connect_button)
        layout.addLayout(url_row)

        profile_row = QHBoxLayout()
        profile_label = QLabel("Profile")
        self.profile_combo = QComboBox()
        self.profile_combo.setToolTip(
            "Routing profile for road-network analyses. "
            "'Default' uses the profile the API was started with."
        )
        self.profile_combo.addItem("Connect to load profiles", "")
        profile_row.addWidget(profile_label)
        profile_row.addWidget(self.profile_combo, stretch=1)
        layout.addLayout(profile_row)

        self.connection_status_label = QLabel(
            "Not connected. Start the API with 'netweevil api serve ...' and press Connect."
        )
        self.connection_status_label.setWordWrap(True)
        layout.addWidget(self.connection_status_label)
        return bar

    def _set_connection_status(self, connected, message):
        self.connection_status_dot.setVisible(not connected)
        self.connection_status_label.setText(message)

    def _build_settings_tab(self):
        tab = QWidget()
        layout = QVBoxLayout(tab)

        files_form = QFormLayout()
        self.workspace_root_edit = QLineEdit(str(Path.home()))
        self.workspace_root_edit.setToolTip(
            "Folder that relative request and response paths start from "
            "(for example '.netweevil/runs/...'). Use the folder the API runs "
            "in to keep outputs next to its workspace."
        )
        self.timeout_seconds_edit = QLineEdit("30")
        self.timeout_seconds_edit.setToolTip(
            "Longest time without a sign of life from the server. An analysis "
            "that reports progress can run longer than this. A server that "
            "reports no progress has this long to answer."
        )

        self.response_format_combo = QComboBox()
        self.response_format_combo.addItem("JSON", ResponseFormat.JSON)
        self.response_format_combo.addItem("GeoJSON", ResponseFormat.GEOJSON)
        self.response_format_combo.setToolTip(
            "File format for saved OD, Matrix and Service Area results. "
            "Route and Transit results are always saved as JSON. "
            "Map layers are the same either way."
        )

        files_form.addRow(
            "Workspace root",
            self._line_with_browse(self.workspace_root_edit, browse_dir=True),
        )
        files_form.addRow("Timeout seconds", self.timeout_seconds_edit)
        files_form.addRow("Saved OD/Matrix/Area format", self.response_format_combo)
        layout.addLayout(files_form)

        service_form = QFormLayout()
        self.dataset_id_edit = QLineEdit()
        self.dataset_id_edit.setReadOnly(True)
        self.default_profile_edit = QLineEdit()
        self.default_profile_edit.setReadOnly(True)
        self.loaded_transit_feeds_edit = QLineEdit()
        self.loaded_transit_feeds_edit.setReadOnly(True)
        self.dataset_bounds_edit = QLineEdit()
        self.dataset_bounds_edit.setReadOnly(True)
        service_form.addRow("Dataset", self.dataset_id_edit)
        service_form.addRow("Default profile", self.default_profile_edit)
        service_form.addRow("Loaded transit feeds", self.loaded_transit_feeds_edit)
        service_form.addRow("Dataset bounds", self.dataset_bounds_edit)
        layout.addLayout(service_form)

        button_row = QHBoxLayout()
        zoom_button = QPushButton("Zoom To Dataset")
        zoom_button.setToolTip("Zoom the map canvas to the loaded dataset bounds.")
        zoom_button.clicked.connect(self.zoom_to_dataset_bounds)
        button_row.addWidget(zoom_button)
        button_row.addStretch(1)
        layout.addLayout(button_row)

        description = QLabel(
            "Saved results record the request, dataset, profile and software "
            "version used, so a run can be repeated."
        )
        description.setWordWrap(True)
        layout.addWidget(description)
        layout.addStretch(1)
        return tab

    def with_service(self, action):
        """Call `action` once the service is known. Connects first when needed.

        A freshly started API then works without pressing Connect.
        """
        if self.service_info is not None:
            action()
            return

        def connected():
            if self.service_info is None:
                self.alert(
                    "Not connected to the netweevil API at {}. Start it with "
                    "'netweevil api serve ...' and press Connect.".format(
                        self.api_base_url() or "the configured URL"
                    )
                )
                return
            action()

        self.refresh_service(manual=False, on_done=connected)

    def refresh_service(self, manual=False, on_done=None):
        """Read the service description on a worker thread.

        `on_done()` is called on the GUI thread after the answer or the
        failure is applied. `self.service_info` is None after a failure.
        """
        if on_done is not None:
            self._service_waiters.append(on_done)
        if self._service_probe is not None:
            # The answer of the running probe serves this call too.
            return
        runner = RequestRunner(
            self.service_url("/v1/service"),
            accept="application/json",
            timeout_s=min(self.timeout_seconds(), SERVICE_PROBE_TIMEOUT_S),
            postprocess=json_body,
        )
        self._service_probe = runner
        self.start_request(
            "Connect",
            runner,
            lambda result: self._service_answered(runner, result, manual),
            # A probe beside a running analysis must not take its progress row.
            background=self.request_running(),
        )

    def _service_answered(self, runner, result, manual):
        self._service_probe = None
        if runner.url != self.service_url("/v1/service"):
            # The address changed while the probe ran. Ask the new address.
            self.refresh_service(manual=manual)
            return
        if result.cancelled:
            if manual:
                self.log("Connecting was cancelled.")
        elif result.ok and isinstance(result.value, dict):
            self._apply_service(result.value)
        else:
            self._apply_service_failure(
                result.error or "the answer is not a service description", manual
            )
        waiters = self._service_waiters
        self._service_waiters = []
        for waiter in waiters:
            waiter()

    def _apply_service_failure(self, exc, manual):
        self.service_info = None
        self.dataset_id_edit.setText("")
        self.default_profile_edit.setText("")
        self.loaded_transit_feeds_edit.setText("")
        self.dataset_bounds_edit.setText("")
        self.profile_combo.clear()
        self.profile_combo.addItem("Connect to load profiles", "")
        if hasattr(self, "transit_feed_combo"):
            self.transit_feed_combo.clear()
            self.transit_feed_combo.addItem("No transit feeds loaded", "")
        self._set_connection_status(
            False,
            "Not connected to {}. Start the API with 'netweevil api serve ...' "
            "and press Connect.".format(self.api_base_url() or "the configured URL"),
        )
        if manual:
            self.log("Failed to connect: {}".format(exc), MSG_WARNING)
        else:
            self.log("netweevil API not reachable yet: {}".format(exc), MSG_INFO)

    def _apply_service(self, service):
        self.service_info = service
        dataset = service.get("dataset", {})
        bounds = dataset.get("topology_bounds") or {}
        bounds_text = ""
        if bounds:
            bounds_text = "{min_lon:.6f}, {min_lat:.6f}, {max_lon:.6f}, {max_lat:.6f}".format(
                min_lon=bounds.get("min_lon", 0.0),
                min_lat=bounds.get("min_lat", 0.0),
                max_lon=bounds.get("max_lon", 0.0),
                max_lat=bounds.get("max_lat", 0.0),
            )

        previous_profile_id = self.selected_profile_id() or self.read_setting("profile_id", "")

        self.dataset_id_edit.setText(dataset.get("dataset_id", ""))
        self.default_profile_edit.setText(service.get("default_profile_id", ""))
        self.dataset_bounds_edit.setText(bounds_text)

        profiles = service.get("loaded_profiles", [])
        transit_feeds = service.get("loaded_transit_feeds", [])
        self.profile_combo.clear()
        default_profile_id = service.get("default_profile_id", "")
        self.profile_combo.addItem(
            "Default ({})".format(default_profile_id or "none"), ""
        )
        for profile in profiles:
            label = "{} [{}]".format(
                profile.get("profile_id", "unknown"),
                profile.get("mode", "unknown"),
            )
            self.profile_combo.addItem(label, profile.get("profile_id", ""))

        desired_index = self.profile_combo.findData(previous_profile_id)
        if desired_index >= 0:
            self.profile_combo.setCurrentIndex(desired_index)

        if hasattr(self, "sim_profile_combo"):
            previous_sim_profile = self.sim_profile_combo.currentData()
            self.sim_profile_combo.clear()
            for profile in profiles:
                label = "{} [{}]".format(
                    profile.get("profile_id", "unknown"),
                    profile.get("mode", "unknown"),
                )
                self.sim_profile_combo.addItem(label, profile.get("profile_id", ""))
            sim_profile_index = self.sim_profile_combo.findData(previous_sim_profile)
            if sim_profile_index >= 0:
                self.sim_profile_combo.setCurrentIndex(sim_profile_index)

        previous_feed_id = self.read_setting("transit_feed_id", "")
        if hasattr(self, "transit_feed_combo"):
            self.transit_feed_combo.clear()
            if transit_feeds:
                for feed in transit_feeds:
                    label = "{} ({} stops, {} routes)".format(
                        feed.get("feed_id", "unknown"),
                        feed.get("stop_count", 0),
                        feed.get("route_count", 0),
                    )
                    self.transit_feed_combo.addItem(label, feed.get("feed_id", ""))
                desired_feed_index = self.transit_feed_combo.findData(previous_feed_id)
                if desired_feed_index >= 0:
                    self.transit_feed_combo.setCurrentIndex(desired_feed_index)
            else:
                self.transit_feed_combo.addItem("No transit feeds loaded", "")
        self.loaded_transit_feeds_edit.setText(
            ", ".join(feed.get("feed_id", "unknown") for feed in transit_feeds)
            if transit_feeds
            else "none"
        )

        self._set_connection_status(
            True,
            "Dataset '{1}' at {0}: {2} profile(s), {3} transit feed(s).".format(
                self.api_base_url(),
                dataset.get("dataset_id", "unknown"),
                len(profiles),
                len(transit_feeds),
            ),
        )
        self.log(
            "Connected to {}. Dataset '{}' with {} loaded profile(s).".format(
                self.api_base_url(), dataset.get("dataset_id", "unknown"), len(profiles)
            )
        )

    def zoom_to_dataset_bounds(self):
        self.with_service(self._zoom_to_dataset_bounds)

    def _zoom_to_dataset_bounds(self):
        dataset = self.service_info.get("dataset", {})
        bounds = dataset.get("topology_bounds") or {}
        if not bounds:
            self.alert("The service did not report dataset bounds.")
            return

        try:
            transform = QgsCoordinateTransform(
                self.wgs84,
                self.iface.mapCanvas().mapSettings().destinationCrs(),
                QgsProject.instance(),
            )
            lower_left = transform.transform(
                QgsPointXY(bounds["min_lon"], bounds["min_lat"])
            )
            upper_right = transform.transform(
                QgsPointXY(bounds["max_lon"], bounds["max_lat"])
            )
        except Exception as exc:
            self.alert("Failed to transform dataset bounds: {}".format(exc))
            return

        extent = self.iface.mapCanvas().extent()
        extent.setXMinimum(min(lower_left.x(), upper_right.x()))
        extent.setYMinimum(min(lower_left.y(), upper_right.y()))
        extent.setXMaximum(max(lower_left.x(), upper_right.x()))
        extent.setYMaximum(max(lower_left.y(), upper_right.y()))
        self.iface.mapCanvas().setExtent(extent)
        self.iface.mapCanvas().refresh()

    def read_json(self, path):
        with path.open("r", encoding="utf-8") as handle:
            return json.load(handle)

    # The two calls below block the calling thread. They are for scripts in
    # the QGIS Python console (`run_plan`, `plan_job`, `load_plan_result`).
    # The dock itself sends its requests with `start_request`.

    def http_get_json(self, url, timeout=None):
        result = RequestRunner(
            url, accept="application/json", timeout_s=timeout or self.timeout_seconds()
        ).run()
        if not result.ok:
            raise result.error
        return result.json()

    def http_post_json(self, url, payload):
        result = RequestRunner(
            url, payload=payload, timeout_s=self.timeout_seconds()
        ).run()
        if not result.ok:
            raise result.error
        return result.content_type, result.body
