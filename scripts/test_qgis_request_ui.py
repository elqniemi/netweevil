"""The dock's progress row and its requests on real Qt, without QGIS.

The tests need PyQt5 or PyQt6 and skip without one. See `qgis_stub.py` for
how to run them. They build the real dock on a stand-in for `qgis`, send its
requests to a local HTTP server and run a real Qt event loop.
"""

import json
import shutil
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))

import qgis_stub  # noqa: E402
from test_qgis_request_runner import (  # noqa: E402
    Api,
    send_json,
    silent,
    slow_analysis,
    streamed,
    wait_until,
)

BINDING = qgis_stub.install()
if BINDING:
    from qgis.PyQt.QtCore import QTimer
    from qgis.PyQt.QtWidgets import QPushButton, QWidget

    from netweevil_qgis import request_runner as rr
    from netweevil_qgis import request_ui

SERVICE = {
    "dataset": {
        "dataset_id": "groningen",
        "topology_bounds": {"min_lon": 6.4, "min_lat": 53.1, "max_lon": 6.7, "max_lat": 53.3},
    },
    "default_profile_id": "car",
    "loaded_profiles": [
        {"profile_id": "car", "mode": "car"},
        {"profile_id": "walk", "mode": "pedestrian"},
    ],
    "loaded_transit_feeds": [],
}
ROUTE = {
    "service": {"dataset_id": "groningen", "profile_id": "car"},
    "result": {"route_id": "qgis_route_001", "outcome": "reached", "violations": []},
}


def service_route(handler, _token):
    send_json(handler, 200, SERVICE)


class EventLoopClock:
    """Counts the turns of a 10 ms timer, to see that the event loop runs."""

    def __init__(self):
        self.ticks = 0
        self.longest_gap_s = 0.0
        self._last = time.monotonic()
        self.timer = QTimer()
        self.timer.setInterval(10)
        self.timer.timeout.connect(self._tick)
        self.timer.start()

    def _tick(self):
        now = time.monotonic()
        self.longest_gap_s = max(self.longest_gap_s, now - self._last)
        self._last = now
        self.ticks += 1

    def stop(self):
        self.timer.stop()


@unittest.skipUnless(BINDING, "PyQt5 or PyQt6 is not installed")
class QtCase(unittest.TestCase):
    def setUp(self):
        self.app = qgis_stub.application()
        self.api = Api()
        self.addCleanup(self.api.stop)
        self.folder = Path(tempfile.mkdtemp(prefix="nw-ui-"))
        self.addCleanup(shutil.rmtree, str(self.folder), True)

    def spin(self, condition, timeout_s=20.0):
        self.assertTrue(qgis_stub.spin(condition, timeout_s), "the wait timed out")


class ProgressRowTests(QtCase):
    """`RequestsMixin` on a plain widget."""

    def setUp(self):
        super().setUp()

        class Host(request_ui.RequestsMixin, QWidget):
            def __init__(self):
                super().__init__()
                self.alerts = []
                self._init_requests()
                self.row = self._build_progress_row()
                self.run_button = self.register_run_button(QPushButton("Run"))

            def alert(self, message):
                self.alerts.append(message)

        self.host = Host()
        self.addCleanup(self.host.shutdown_requests)

    def runner(self, path, **options):
        options.setdefault("payload", {"request": {}})
        options.setdefault("poll_interval_s", 0.05)
        return rr.RequestRunner(self.api.url + path, **options)

    def test_idle_row(self):
        host = self.host
        self.assertEqual("No request is running.", host.request_progress_label.text())
        self.assertFalse(host.request_cancel_button.isEnabled())
        self.assertTrue(host.run_button.isEnabled())
        self.assertEqual(0, host.request_progress_bar.value())
        self.assertFalse(host._request_timer.isActive())
        host.cancel_request()  # Nothing to cancel: nothing happens.

    def test_progress_numbers_reach_the_row_and_the_window_stays_alive(self):
        host = self.host
        self.api.routes[("POST", "/v1/matrix")] = slow_analysis(steps=10, step_s=0.12)
        results = []
        threads = []

        def done(result):
            threads.append(threading.current_thread())
            results.append(result)

        clock = EventLoopClock()
        runner = self.runner("/v1/matrix", progress_url=self.api.url + "/v1/progress")
        self.assertTrue(host.start_request("Matrix", runner, done))
        self.assertFalse(host.run_button.isEnabled())
        self.assertTrue(host.request_cancel_button.isEnabled())
        self.assertTrue(host.request_running())

        seen = []
        bars = []

        def watch():
            if host.request_running():
                text = host.request_progress_label.text()
                seen.append(text)
                # The download of the answer is a second amount that starts
                # at zero, so only the stage of the analysis is compared.
                if "matrix rows, " in text:
                    bars.append(
                        (host.request_progress_bar.maximum(), host.request_progress_bar.value())
                    )
            return bool(results)

        self.spin(watch)
        clock.stop()
        self.assertTrue(results[0].ok, results[0].error)
        self.assertIs(threading.main_thread(), threads[0])
        staged = [text for text in seen if "matrix rows, " in text]
        self.assertTrue(staged, seen[-5:])
        self.assertRegex(staged[-1], r"^Matrix: matrix rows, \d+ of 10 \(\d+\.\d %\) · \d+ s$")
        determinate = [value for maximum, value in bars if maximum == request_ui.PROGRESS_STEPS]
        self.assertGreater(max(determinate), 0)
        self.assertEqual(sorted(determinate), determinate, "the bar never goes back")
        # 1.2 s of server work: a 10 ms timer kept firing the whole time.
        self.assertGreater(clock.ticks, 40)
        self.assertLess(clock.longest_gap_s, 0.5)

        self.assertTrue(host.run_button.isEnabled())
        self.assertFalse(host.request_cancel_button.isEnabled())
        self.assertFalse(host.request_running())
        self.assertRegex(host.request_progress_label.text(), r"^Matrix: done · \d+ s$")
        self.assertFalse(host._request_timer.isActive())

    def test_a_server_without_progress_shows_a_busy_bar_with_the_time(self):
        host = self.host
        self.api.progress_enabled = False
        self.api.routes[("POST", "/v1/matrix")] = slow_analysis(steps=5, step_s=0.15)
        results = []
        runner = self.runner("/v1/matrix", progress_url=self.api.url + "/v1/progress")
        host.start_request("Matrix", runner, results.append)
        waiting = []

        def watch():
            if "waiting for the server" in host.request_progress_label.text():
                waiting.append(host.request_progress_bar.maximum())
            return bool(results)

        self.spin(watch)
        self.assertTrue(results[0].ok)
        self.assertTrue(waiting)
        # A range of 0 to 0 is the busy indicator of QProgressBar.
        self.assertEqual({0}, set(waiting))
        self.assertEqual(request_ui.PROGRESS_STEPS, host.request_progress_bar.maximum())

    def test_the_cancel_button_stops_the_request(self):
        host = self.host
        self.api.routes[("POST", "/v1/matrix")] = slow_analysis(steps=1000, step_s=0.1)
        results = []
        runner = self.runner("/v1/matrix", progress_url=self.api.url + "/v1/progress")
        host.start_request("Matrix", runner, results.append)
        self.spin(lambda: "matrix rows" in host.request_progress_label.text())
        started = time.monotonic()
        host.request_cancel_button.click()
        self.assertFalse(host.request_cancel_button.isEnabled())
        self.assertIn("Matrix: cancelling", host.request_progress_label.text())
        self.spin(lambda: bool(results))
        self.assertLess(time.monotonic() - started, 2.5)
        self.assertTrue(results[0].cancelled)
        self.assertEqual(1, len(self.api.called("DELETE", "/v1/progress/" + runner.token)))
        self.assertRegex(host.request_progress_label.text(), r"^Matrix: cancelled · \d+ s$")
        self.assertTrue(host.run_button.isEnabled())
        self.assertTrue(runner.join(10.0))

    def test_one_foreground_request_at_a_time(self):
        host = self.host
        self.api.routes[("POST", "/v1/matrix")] = slow_analysis(steps=4, step_s=0.1)
        self.api.routes[("GET", "/v1/service")] = service_route
        first, second, background = [], [], []
        host.start_request("Matrix", self.runner("/v1/matrix"), first.append)
        self.assertFalse(host.start_request("Route", self.runner("/v1/matrix"), second.append))
        self.assertEqual(
            ["'Matrix' is still running. Wait until it ends, or press Cancel."], host.alerts
        )
        probe = self.runner("/v1/service", payload=None, postprocess=rr.json_body)
        self.assertTrue(host.start_request("Status", probe, background.append, background=True))
        self.spin(lambda: first and background)
        self.assertEqual([], second)
        self.assertEqual("groningen", background[0].value["dataset"]["dataset_id"])
        # The background request never had the row.
        self.assertRegex(host.request_progress_label.text(), r"^Matrix: done")

    def test_a_continuation_can_start_the_next_request(self):
        host = self.host
        self.api.routes[("GET", "/v1/service")] = service_route
        self.api.routes[("POST", "/v1/matrix")] = slow_analysis(steps=3, step_s=0.1)
        order = []

        def connected(result):
            order.append("connected")
            self.assertTrue(result.ok)
            host.start_request("Matrix", self.runner("/v1/matrix"), finished)
            # The Run button stays disabled from the first request to the last.
            self.assertFalse(host.run_button.isEnabled())

        def finished(result):
            order.append("finished")

        host.start_request("Connect", self.runner("/v1/service", payload=None), connected)
        states = []

        def watch():
            states.append(host.run_button.isEnabled())
            return "finished" in order

        self.spin(watch)
        self.assertEqual(["connected", "finished"], order)
        self.assertEqual({False}, set(states[:-1]))
        self.assertTrue(host.run_button.isEnabled())

    def test_finishing_text_shows_while_the_continuation_runs(self):
        host = self.host
        self.api.routes[("POST", "/v1/route")] = lambda handler, _token: send_json(handler, 200, {})
        texts = []
        host.start_request(
            "Route",
            self.runner("/v1/route"),
            lambda result: texts.append(host.request_progress_label.text()),
            finishing="loading the layers",
        )
        self.spin(lambda: bool(texts))
        self.assertEqual(["Route: loading the layers"], texts)
        self.assertRegex(host.request_progress_label.text(), r"^Route: done")

    def test_ambient_progress_yields_to_a_request(self):
        host = self.host
        host.show_ambient_progress("Simulation: running, 120 of 3,600 s (3.3 %)", 120 / 3600)
        self.assertEqual(
            "Simulation: running, 120 of 3,600 s (3.3 %)", host.request_progress_label.text()
        )
        self.assertEqual(33, host.request_progress_bar.value())
        self.assertFalse(host.request_cancel_button.isEnabled())
        self.api.routes[("POST", "/v1/route")] = slow_analysis(steps=3, step_s=0.1)
        results = []
        host.start_request("Route", self.runner("/v1/route"), results.append)
        self.assertTrue(host.request_progress_label.text().startswith("Route: "))
        self.spin(lambda: bool(results))
        self.assertTrue(host.request_progress_label.text().startswith("Simulation: running"))
        host.clear_ambient_progress("Simulation: completed")
        self.assertEqual("Simulation: completed", host.request_progress_label.text())
        self.assertEqual(0, host.request_progress_bar.value())

    def test_shutdown_cancels_and_calls_no_continuation(self):
        host = self.host
        self.api.routes[("POST", "/v1/matrix")] = slow_analysis(steps=1000, step_s=0.1)
        self.api.routes[("POST", "/v1/silent")] = silent
        results = []
        waiting = self.runner("/v1/matrix", progress_url=self.api.url + "/v1/progress")
        background = self.runner("/v1/silent")
        host.start_request("Matrix", waiting, results.append)
        host.start_request("Status", background, results.append, background=True)
        self.spin(lambda: "matrix rows" in host.request_progress_label.text())
        host.shutdown_requests()
        self.assertFalse(host._request_timer.isActive())
        self.assertFalse(host.request_running())
        self.assertTrue(host.run_button.isEnabled())
        self.assertEqual("No request is running.", host.request_progress_label.text())
        # The worker threads end on their own, and the widget can go away.
        host.deleteLater()
        qgis_stub.spin_for(0.3)
        self.assertTrue(waiting.join(10.0))
        self.assertTrue(background.join(10.0))
        self.assertTrue(waiting.result().cancelled)
        self.assertEqual([], results)
        self.assertEqual(1, len(self.api.called("DELETE", "/v1/progress/" + waiting.token)))

    def test_a_download_shows_its_size(self):
        host = self.host
        self.api.routes[("POST", "/v1/od")] = streamed(chunks=40, chunk=b"x" * 65536, delay_s=0.02)
        results = []
        runner = self.runner("/v1/od", output_path=self.folder / "od.json")
        host.start_request("OD", runner, results.append)
        texts = []

        def watch():
            texts.append(host.request_progress_label.text())
            return bool(results)

        self.spin(watch)
        self.assertTrue(results[0].ok, results[0].error)
        self.assertTrue(any(" of 2.5 MB" in text for text in texts), texts[-5:])


@unittest.skipUnless(BINDING, "PyQt5 or PyQt6 is not installed")
class DockTests(QtCase):
    """The real dock on mocked QGIS classes."""

    def setUp(self):
        super().setUp()
        from netweevil_qgis.dock import NetweevilDock

        self.api.routes[("GET", "/v1/service")] = service_route
        self.iface = qgis_stub.Iface()
        self.dock = NetweevilDock(self.iface, mock.MagicMock(name="action"))
        self.addCleanup(self.dock.cleanup)
        self.dock.api_base_url_edit.setText(self.api.url)
        self.dock.workspace_root_edit.setText(str(self.folder))

    def connect(self):
        # The dock asks for the service description when it opens.
        self.spin(lambda: self.dock.service_info is not None)

    def log_text(self):
        return self.dock.log_output.toPlainText()

    def set_route_points(self):
        dock = self.dock
        dock.origin_lon_edit.setText("6.55")
        dock.origin_lat_edit.setText("53.21")
        dock.destination_lon_edit.setText("6.60")
        dock.destination_lat_edit.setText("53.23")

    def test_the_dock_builds_and_connects_off_the_gui_thread(self):
        dock = self.dock
        self.assertEqual("No request is running.", dock.request_progress_label.text())
        self.assertFalse(dock.request_cancel_button.isEnabled())
        self.assertGreaterEqual(len(dock._run_buttons), 11)
        self.connect()
        self.spin(lambda: not dock.request_running())
        self.assertIn("Dataset 'groningen' at", dock.connection_status_label.text())
        self.assertEqual(3, dock.profile_combo.count())
        self.assertEqual("groningen", dock.dataset_id_edit.text())
        self.assertRegex(dock.request_progress_label.text(), r"^Connect: done")
        self.assertTrue(all(button.isEnabled() for button in dock._run_buttons))

    def test_a_route_runs_with_progress_and_loads_its_layers(self):
        dock = self.dock
        self.connect()
        self.spin(lambda: not dock.request_running())
        self.api.routes[("POST", "/v1/route")] = slow_analysis(steps=8, step_s=0.12)
        self.set_route_points()
        loaded = []
        dock.load_route_layers = lambda document, name: loaded.append((document, name))
        clock = EventLoopClock()
        dock.run_route()
        self.assertTrue(dock.request_running())
        self.assertFalse(any(button.isEnabled() for button in dock._run_buttons))
        self.assertTrue(dock.request_cancel_button.isEnabled())
        texts = []

        def watch():
            texts.append(dock.request_progress_label.text())
            return bool(loaded)

        self.spin(watch)
        clock.stop()
        self.assertGreater(clock.ticks, 30)
        self.assertTrue(any(text.startswith("Route: matrix rows, ") for text in texts))
        document, name = loaded[0]
        self.assertEqual({"result": {"steps": 8}}, document)
        self.assertEqual("qgis_route_001", name)
        saved = self.folder / ".netweevil" / "runs" / "routes" / "qgis_route_001.json"
        self.assertEqual({"result": {"steps": 8}}, json.loads(saved.read_text()))
        self.assertIn("Saved API response to {}".format(saved), self.log_text())
        # The continuation ran: the next run gets a fresh route id.
        self.assertEqual("qgis_route_002", dock.route_id_edit.text())
        self.assertTrue(all(button.isEnabled() for button in dock._run_buttons))
        self.assertRegex(dock.request_progress_label.text(), r"^Route: done")
        method, _path, token, body = self.api.called("POST", "/v1/route")[0]
        self.assertRegex(token, r"^[A-Za-z0-9_-]{8,64}$")
        self.assertEqual("qgis_route_001", json.loads(body)["request"]["route_id"])
        self.assertEqual([], self.iface.alerts())

    def test_cancel_ends_the_analysis_on_the_server(self):
        dock = self.dock
        self.connect()
        self.spin(lambda: not dock.request_running())
        self.api.routes[("POST", "/v1/route")] = slow_analysis(steps=1000, step_s=0.1)
        self.set_route_points()
        loaded = []
        dock.load_route_layers = lambda document, name: loaded.append(name)
        dock.run_route()
        self.spin(lambda: "matrix rows" in dock.request_progress_label.text())
        dock.request_cancel_button.click()
        self.spin(lambda: not dock.request_running())
        self.assertEqual([], loaded)
        self.assertEqual(1, len(self.api.called("DELETE", "/v1/progress/")))
        self.assertRegex(self.log_text(), r"Route request cancelled after \d+ s\.")
        self.assertRegex(dock.request_progress_label.text(), r"^Route: cancelled")
        self.assertEqual("qgis_route_001", dock.route_id_edit.text())
        self.assertEqual([], self.iface.alerts())
        self.assertTrue(all(button.isEnabled() for button in dock._run_buttons))

    def test_an_api_error_is_an_alert(self):
        dock = self.dock
        self.connect()
        self.spin(lambda: not dock.request_running())
        self.api.routes[("POST", "/v1/route")] = lambda handler, _token: send_json(
            handler, 400, {"error": "the origin is outside the dataset"}
        )
        self.set_route_points()
        dock.run_route()
        self.spin(lambda: not dock.request_running())
        self.assertEqual(
            ["API request failed: the origin is outside the dataset"], self.iface.alerts()
        )
        self.assertRegex(dock.request_progress_label.text(), r"^Route: failed")

    def test_a_silent_server_fails_with_the_timeout_message(self):
        dock = self.dock
        self.connect()
        self.spin(lambda: not dock.request_running())
        self.api.routes[("POST", "/v1/route")] = silent
        dock.timeout_seconds_edit.setText("0.6")
        self.set_route_points()
        dock.run_route()
        self.spin(lambda: not dock.request_running())
        alerts = self.iface.alerts()
        self.assertEqual(1, len(alerts))
        self.assertIn("no answer within 0.6 seconds", alerts[0])
        self.assertIn("'Timeout seconds' in the Settings tab", alerts[0])

    def test_run_without_an_api_says_not_connected(self):
        self.api.stop()
        dock = self.dock
        self.spin(lambda: "netweevil API not reachable yet" in self.log_text())
        self.set_route_points()
        dock.run_route()
        self.spin(lambda: bool(self.iface.alerts()))
        self.assertIn("Not connected to the netweevil API at", self.iface.alerts()[0])
        self.spin(lambda: not dock.request_running())
        self.assertTrue(all(button.isEnabled() for button in dock._run_buttons))
        self.assertEqual([], self.api.called("POST", "/v1/route"))

    def test_an_od_result_is_read_on_the_worker_and_loaded_as_a_layer(self):
        dock = self.dock
        self.connect()
        self.spin(lambda: not dock.request_running())
        collection = {
            "type": "FeatureCollection",
            "features": [
                {
                    "type": "Feature",
                    "geometry": {"type": "LineString", "coordinates": [[6.5, 53.2], [6.6, 53.2]]},
                    "properties": {"pair_id": "p1", "status": "ok", "outcome": "reached"},
                }
            ],
        }
        self.api.routes[("POST", "/v1/od")] = lambda handler, _token: send_json(
            handler, 200, collection, "application/geo+json"
        )
        loaded = []
        dock.load_output_layer = lambda path, name=None: loaded.append((path, name))
        self.assertTrue(
            dock.start_api_request(
                endpoint="/v1/od",
                payload={"request": {"pairs": []}},
                output_path="od/result.json",
                layer_name="netweevil_od",
                analysis_kind="od",
            )
        )
        self.spin(lambda: bool(loaded))
        self.assertEqual([(self.folder / "od" / "result.geojson", "netweevil_od")], loaded)
        self.assertIn(
            "od summary: statuses={'ok': 1} outcomes={'reached': 1} fallback_items=0.",
            self.log_text(),
        )

    def test_a_planning_job_shows_its_stage_in_the_row(self):
        dock = self.dock
        self.connect()
        self.spin(lambda: not dock.request_running())
        records = [
            {"state": "running", "stage": "matrix", "message": "Travel times", "percent": 20.0},
            {"state": "running", "stage": "search", "message": "Improving", "percent": 60.0},
            {"state": "running", "stage": "search", "message": "Improving", "percent": 60.0},
            {"state": "running", "stage": "search", "message": "Improving", "percent": 60.0},
            {"state": "done", "result": {"routes": []}},
        ]
        self.api.routes[("POST", "/v1/vrp")] = lambda handler, _token: send_json(
            handler, 200, {"job_id": "job-1"}
        )
        self.api.routes[("GET", "/v1/workspace/jobs/job-1")] = lambda handler, _token: send_json(
            handler, 200, records.pop(0) if len(records) > 1 else records[0]
        )
        done = []
        self.assertTrue(dock.start_planning_job("vrp", "/v1/vrp", {"async": True}, done.append))
        self.assertFalse(dock._planning_widgets["vrp"]["run"].isEnabled())
        texts = []

        def watch():
            texts.append(dock.request_progress_label.text())
            return bool(done)

        self.spin(watch)
        self.assertEqual([{"routes": []}], done)
        self.assertTrue(
            any(text.startswith("Vehicle routing: Improving (60.0 %)") for text in texts),
            texts[-5:],
        )
        self.assertEqual("Done.", dock._planning_widgets["vrp"]["status"].text())
        self.assertTrue(dock._planning_widgets["vrp"]["run"].isEnabled())

    def test_a_failed_planning_job_is_an_alert(self):
        dock = self.dock
        self.connect()
        self.spin(lambda: not dock.request_running())
        self.api.routes[("POST", "/v1/vrp")] = lambda handler, _token: send_json(
            handler, 200, {"job_id": "job-2"}
        )
        self.api.routes[("GET", "/v1/workspace/jobs/job-2")] = lambda handler, _token: send_json(
            handler, 200, {"state": "failed", "error": "a job is outside the dataset"}
        )
        done = []
        dock.start_planning_job("vrp", "/v1/vrp", {"async": True}, done.append)
        self.spin(lambda: not dock.request_running())
        self.assertEqual([], done)
        self.assertEqual(["The job failed: a job is outside the dataset"], self.iface.alerts())
        self.assertEqual("The job failed.", dock._planning_widgets["vrp"]["status"].text())

    def test_the_simulation_status_is_polled_off_the_gui_thread(self):
        dock = self.dock
        self.connect()
        self.spin(lambda: not dock.request_running())
        status = {
            "state": "running", "sim_time_s": 120.0, "duration_s": 3600.0,
            "agents_active": 5, "agents_arrived": 1, "agents_total": 6,
            "frames_available": 24, "fleets": [],
        }
        self.api.routes[("GET", "/v1/simulation/s1")] = lambda handler, _token: send_json(
            handler, 200, {"status": status}
        )
        dock.sim_id = "s1"
        dock.sim_poll_status()
        dock.sim_poll_status()  # A second poll while the first runs does nothing.
        self.spin(lambda: dock.sim_status_label.text().startswith("running"))
        self.assertEqual(1, len(self.api.called("GET", "/v1/simulation/s1")))
        self.assertEqual(23, dock.sim_frame_slider.maximum())
        self.assertEqual(
            "Simulation: running, 120 of 3,600 s (3.3 %)", dock.request_progress_label.text()
        )
        status["state"] = "completed"
        dock.sim_poll_status()
        self.spin(lambda: dock.sim_status_label.text().startswith("completed"))
        self.assertEqual("Simulation: completed", dock.request_progress_label.text())

    def test_closing_the_dock_cancels_the_request(self):
        dock = self.dock
        self.connect()
        self.spin(lambda: not dock.request_running())
        self.api.routes[("POST", "/v1/route")] = slow_analysis(steps=1000, step_s=0.1)
        self.set_route_points()
        loaded = []
        dock.load_route_layers = lambda document, name: loaded.append(name)
        dock.run_route()
        self.spin(lambda: "matrix rows" in dock.request_progress_label.text())
        runner = dock._foreground_task.runner
        dock.show()
        dock.close()
        self.assertFalse(dock._request_timer.isActive())
        self.assertFalse(dock.request_running())
        self.assertTrue(runner.join(10.0), "the worker thread did not end")
        self.assertTrue(runner.result().cancelled)
        dock.deleteLater()
        qgis_stub.spin_for(0.3)
        self.assertEqual([], loaded)
        self.assertTrue(wait_until(lambda: self.api.called("DELETE", "/v1/progress/")))


if __name__ == "__main__":
    unittest.main()
