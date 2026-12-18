"""The QGIS plugin's request runners against a local HTTP server (no QGIS needed)."""

import http.server
import json
import re
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "qgis_plugin"))

from netweevil_qgis import request_errors  # noqa: E402
from netweevil_qgis import request_runner as rr  # noqa: E402

TOKEN = re.compile(r"^[A-Za-z0-9_-]{8,64}$")
# Long enough for a loaded CI machine; every test ends as soon as it can.
WAIT_S = 20.0


def send_json(handler, status, document, content_type="application/json"):
    body = json.dumps(document).encode("utf-8")
    handler.send_response(status)
    handler.send_header("Content-Type", content_type)
    handler.send_header("Content-Length", str(len(body)))
    handler.end_headers()
    handler.wfile.write(body)


class Handler(http.server.BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def handle_one_request(self):
        try:
            super().handle_one_request()
        except (BrokenPipeError, ConnectionResetError, ssl.SSLError):
            self.close_connection = True

    def do_GET(self):
        self.answer()

    def do_POST(self):
        self.answer()

    def do_DELETE(self):
        self.answer()

    def answer(self):
        api = self.server
        length = int(self.headers.get("Content-Length") or 0)
        body = self.rfile.read(length) if length else b""
        token = self.headers.get("X-NetWeevil-Progress")
        with api.lock:
            api.calls.append((self.command, self.path, token, body))
        if self.path.startswith("/v1/progress/"):
            return api.progress(self, self.path.rsplit("/", 1)[1])
        route = api.routes.get((self.command, self.path))
        if route is None:
            return send_json(self, 404, {"error": "no such path"})
        return route(self, token)


class Api(http.server.ThreadingHTTPServer):
    """A small stand-in for the NetWeevil API with the progress contract."""

    daemon_threads = True

    def __init__(self):
        super().__init__(("127.0.0.1", 0), Handler)
        self.lock = threading.Lock()
        self.calls = []
        self.routes = {}
        self.tokens = {}
        self.progress_enabled = True
        self.release = threading.Event()
        self.url = "http://127.0.0.1:{}".format(self.server_address[1])
        threading.Thread(target=self.serve_forever, daemon=True).start()

    def stop(self):
        self.release.set()
        with self.lock:
            for entry in self.tokens.values():
                entry["cancel"].set()
        self.shutdown()
        self.server_close()

    def register(self, token, total):
        entry = {
            "cancel": threading.Event(),
            "state": "running",
            "stage": "",
            "done": 0,
            "total": total,
            "started": time.monotonic(),
        }
        with self.lock:
            self.tokens[token] = entry
        return entry

    def progress(self, handler, token):
        with self.lock:
            entry = self.tokens.get(token) if self.progress_enabled else None
        if entry is None:
            return send_json(handler, 404, {"error": "unknown progress token"})
        if handler.command == "DELETE":
            entry["cancel"].set()
        total = entry["total"]
        return send_json(
            handler,
            200,
            {
                "id": token,
                "state": entry["state"],
                "stage": entry["stage"],
                "done": entry["done"],
                "total": total,
                "percent": 100.0 * entry["done"] / total if total else None,
                "elapsed_s": time.monotonic() - entry["started"],
                "cancel_requested": entry["cancel"].is_set(),
            },
        )

    def called(self, method, prefix):
        with self.lock:
            return [call for call in self.calls if call[0] == method and call[1].startswith(prefix)]


def slow_analysis(steps, step_s, register_after_s=0.0, total=None, honor_cancel=True):
    """A route that works for `steps * step_s` seconds and reports each step."""

    def route(handler, token):
        api = handler.server
        if api.release.wait(register_after_s):
            return None
        entry = api.register(token, steps if total is None else total)
        entry["stage"] = "matrix rows"
        for step in range(steps):
            if entry["cancel"].wait(step_s) and honor_cancel:
                entry["state"] = "cancelled"
                return send_json(handler, 409, {"error": "the analysis was cancelled"})
            entry["done"] = step + 1
        entry["state"] = "done"
        return send_json(handler, 200, {"result": {"steps": steps}})

    return route


def silent(handler, _token):
    """A route that never answers."""
    handler.server.release.wait(60.0)


def streamed(chunks, chunk, delay_s, with_length=True):
    def route(handler, _token):
        handler.send_response(200)
        handler.send_header("Content-Type", "application/geo+json")
        if with_length:
            handler.send_header("Content-Length", str(chunks * len(chunk)))
        handler.end_headers()
        for _ in range(chunks):
            handler.wfile.write(chunk)
            handler.wfile.flush()
            if handler.server.release.wait(delay_s):
                return

    return route


def wait_until(condition, timeout=WAIT_S):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        if condition():
            return True
        time.sleep(0.01)
    return False


class RunnerCase(unittest.TestCase):
    def setUp(self):
        self.api = Api()
        self.addCleanup(self.api.stop)
        self.folder = Path(tempfile.mkdtemp(prefix="nw-runner-"))
        self.addCleanup(shutil.rmtree, str(self.folder), True)

    def runner(self, path, **options):
        options.setdefault("payload", {"request": {"route_id": "r1"}})
        options.setdefault("poll_interval_s", 0.05)
        runner = rr.RequestRunner(self.api.url + path, **options)
        self.addCleanup(runner.cancel)
        return runner

    def finish(self, runner):
        result = runner.wait(WAIT_S)
        self.assertIsNotNone(result, "the runner did not finish")
        self.assertTrue(runner.join(WAIT_S), "a runner thread is still alive")
        return result

    def files(self):
        return sorted(path.name for path in self.folder.iterdir())


class RequestRunnerTests(RunnerCase):
    def test_success_saves_the_answer_with_the_suffix_of_its_type(self):
        self.api.routes[("POST", "/v1/route")] = lambda handler, _token: send_json(
            handler, 200, {"result": {"route_id": "r1"}}
        )
        self.api.routes[("POST", "/v1/od")] = lambda handler, _token: send_json(
            handler, 200, {"type": "FeatureCollection", "features": []}, "application/geo+json"
        )
        route = self.finish(self.runner("/v1/route", output_path=self.folder / "a.geojson").start())
        self.assertTrue(route.ok)
        self.assertEqual(200, route.http_status)
        self.assertEqual("application/json", route.content_type)
        self.assertEqual(self.folder / "a.json", route.path)
        self.assertEqual({"result": {"route_id": "r1"}}, json.loads(route.path.read_text()))
        self.assertEqual(route.path.stat().st_size, route.bytes_received)

        od = self.finish(self.runner("/v1/od", output_path=self.folder / "b.json").start())
        self.assertEqual(self.folder / "b.geojson", od.path)
        self.assertEqual(["a.json", "b.geojson"], self.files())

        method, _path, token, body = self.api.called("POST", "/v1/route")[0]
        self.assertEqual("POST", method)
        self.assertIsNone(token, "no token without a progress URL")
        self.assertEqual({"request": {"route_id": "r1"}}, json.loads(body))

    def test_answer_in_memory_and_get_without_payload(self):
        self.api.routes[("GET", "/v1/service")] = lambda handler, _token: send_json(
            handler, 200, {"dataset": {"dataset_id": "groningen"}}
        )
        result = self.finish(self.runner("/v1/service", payload=None).start())
        self.assertTrue(result.ok)
        self.assertIsNone(result.path)
        self.assertEqual("groningen", result.json()["dataset"]["dataset_id"])
        self.assertEqual(rr.Phase.DONE, self.runner("/v1/service", payload=None).run().phase)

    def test_http_error_keeps_the_message_and_the_diagnostics_of_the_api(self):
        self.api.routes[("POST", "/v1/route")] = lambda handler, _token: send_json(
            handler,
            400,
            {
                "error": "unknown profile_id 'tram'",
                "diagnostics": [
                    {"code": "no_profile", "message": "load it first", "suggested_actions": ["use car"]}
                ],
            },
        )
        result = self.finish(self.runner("/v1/route", output_path=self.folder / "a.json").start())
        self.assertFalse(result.ok)
        self.assertFalse(result.cancelled)
        self.assertEqual(400, result.http_status)
        self.assertIsInstance(result.error, rr.ApiError)
        self.assertEqual(
            "API request failed: unknown profile_id 'tram'\nno_profile: load it first\nnext: use car",
            result.error_message(),
        )
        self.assertEqual([], self.files())

    def test_progress_keeps_a_long_analysis_alive_past_the_timeout(self):
        # 2.4 s of work with a timeout of 1 s: only the progress polls keep it.
        self.api.routes[("POST", "/v1/matrix")] = slow_analysis(
            steps=8, step_s=0.3, register_after_s=0.2
        )
        runner = self.runner(
            "/v1/matrix",
            output_path=self.folder / "m.json",
            progress_url=self.api.url + "/v1/progress",
            timeout_s=1.0,
        ).start()
        seen = []
        while not runner.finished():
            seen.append(runner.snapshot())
            time.sleep(0.02)
        result = self.finish(runner)
        self.assertTrue(result.ok, result.error)
        self.assertGreater(result.elapsed_s, 2.3)

        token = self.api.called("POST", "/v1/matrix")[0][2]
        self.assertRegex(token, TOKEN)
        self.assertEqual(runner.token, token)
        polls = self.api.called("GET", "/v1/progress/" + token)
        self.assertGreater(len(polls), 5)
        self.assertEqual([], self.api.called("DELETE", "/v1/progress"))

        phases = [snapshot["phase"] for snapshot in seen]
        self.assertIn(rr.Phase.WAITING, phases)
        reported = [snapshot for snapshot in seen if snapshot["percent"] is not None]
        self.assertTrue(reported, "no snapshot had progress numbers")
        self.assertEqual("matrix rows", reported[-1]["stage"])
        self.assertEqual(8, reported[-1]["total"])
        self.assertTrue(all(0.0 <= s["percent"] <= 100.0 for s in reported))
        self.assertEqual(
            sorted(s["percent"] for s in reported), [s["percent"] for s in reported]
        )
        self.assertTrue(reported[-1]["progress_supported"])
        self.assertIn("matrix rows, ", rr.progress_text(reported[-1], "Matrix"))

    def test_unknown_total_gives_no_percent(self):
        self.api.routes[("POST", "/v1/matrix")] = slow_analysis(steps=4, step_s=0.15, total=0)
        runner = self.runner(
            "/v1/matrix", progress_url=self.api.url + "/v1/progress", timeout_s=5.0
        ).start()
        staged = []
        while not runner.finished():
            snapshot = runner.snapshot()
            if snapshot["stage"] and snapshot["phase"] == rr.Phase.WAITING:
                staged.append(snapshot)
            time.sleep(0.02)
        self.assertTrue(self.finish(runner).ok)
        self.assertTrue(staged)
        self.assertTrue(all(s["percent"] is None and s["total"] is None for s in staged))
        # A stage without a total is a busy bar, not an amount.
        self.assertIsNone(rr.progress_fraction(staged[-1]))

    def test_a_server_without_the_progress_endpoint_works_without_numbers(self):
        self.api.progress_enabled = False
        answer = threading.Event()
        self.addCleanup(answer.set)

        def held(handler, _token):
            # The analysis ends when the test says so.
            answer.wait(WAIT_S)
            send_json(handler, 200, {"result": {"steps": 4}})

        self.api.routes[("POST", "/v1/matrix")] = held
        runner = self.runner(
            "/v1/matrix", progress_url=self.api.url + "/v1/progress", timeout_s=WAIT_S
        ).start()
        seen = []

        def old_server_seen():
            seen.append(runner.snapshot())
            return seen[-1]["progress_supported"] is False

        # Every poll answers 404. After some of them the runner stops hoping.
        self.assertTrue(wait_until(old_server_seen))
        self.assertGreaterEqual(
            len(self.api.called("GET", "/v1/progress/")), rr.MISSES_BEFORE_IDLE
        )
        self.assertFalse(runner.finished())
        self.assertTrue(all(s["percent"] is None and s["stage"] == "" for s in seen))
        self.assertIn("waiting for the server", rr.progress_text(seen[-1], "Matrix"))
        answer.set()
        result = self.finish(runner)
        self.assertTrue(result.ok, result.error)
        self.assertEqual({"result": {"steps": 4}}, result.json())

    def test_a_server_without_progress_still_has_the_timeout(self):
        self.api.progress_enabled = False
        self.api.routes[("POST", "/v1/matrix")] = slow_analysis(steps=100, step_s=0.2)
        started = time.monotonic()
        result = self.finish(
            self.runner(
                "/v1/matrix", progress_url=self.api.url + "/v1/progress", timeout_s=0.6
            ).start()
        )
        self.assertLess(time.monotonic() - started, 5.0)
        self.assertFalse(result.ok)
        self.assertTrue(request_errors.is_timeout(result.error))
        self.assertIn("no answer within 0.6 seconds", result.error_message())
        self.assertIn("'Timeout seconds' in the Settings tab", result.error_message())

    def test_a_server_that_stops_answering_is_caught_after_the_timeout(self):
        # Progress for a while, then the polls get 404 and the answer never comes.
        self.api.routes[("POST", "/v1/matrix")] = slow_analysis(steps=1000, step_s=0.1)
        runner = self.runner(
            "/v1/matrix", progress_url=self.api.url + "/v1/progress", timeout_s=1.0
        ).start()
        self.assertTrue(wait_until(lambda: runner.snapshot()["percent"] is not None))
        time.sleep(1.5)
        self.assertFalse(runner.finished(), "the progress polls did not keep it alive")
        self.api.progress_enabled = False
        stopped = time.monotonic()
        result = self.finish(runner)
        self.assertTrue(request_errors.is_timeout(result.error))
        self.assertLess(time.monotonic() - stopped, 5.0)

    def test_timeout_without_any_answer(self):
        self.api.routes[("POST", "/v1/route")] = silent
        started = time.monotonic()
        result = self.finish(
            self.runner("/v1/route", output_path=self.folder / "a.json", timeout_s=0.5).start()
        )
        waited = time.monotonic() - started
        self.assertGreater(waited, 0.45)
        self.assertLess(waited, 5.0)
        self.assertEqual(rr.Phase.FAILED, result.phase)
        self.assertTrue(request_errors.is_timeout(result.error))
        self.assertIn("no answer within 0.5 seconds", result.error_message())
        self.assertEqual([], self.files())

    def test_connection_refused(self):
        with socket.socket() as probe:
            probe.bind(("127.0.0.1", 0))
            port = probe.getsockname()[1]
        runner = rr.RequestRunner("http://127.0.0.1:{}/v1/route".format(port), payload={})
        result = self.finish(runner.start())
        self.assertEqual(rr.Phase.FAILED, result.phase)
        self.assertFalse(request_errors.is_timeout(result.error))
        self.assertTrue(result.error_message().startswith("API request failed: "))
        self.assertIn("refused", result.error_message().lower())

    def test_cancel_during_the_wait_tells_the_server_and_ends_the_worker(self):
        self.api.routes[("POST", "/v1/matrix")] = slow_analysis(steps=1000, step_s=0.1)
        runner = self.runner(
            "/v1/matrix",
            output_path=self.folder / "m.json",
            progress_url=self.api.url + "/v1/progress",
            timeout_s=30.0,
        ).start()
        self.assertTrue(wait_until(lambda: runner.snapshot()["percent"] is not None))
        started = time.monotonic()
        runner.cancel()
        self.assertTrue(runner.snapshot()["cancel_requested"])
        self.assertIn("cancelling", rr.progress_text(runner.snapshot(), "Matrix"))
        result = self.finish(runner)
        self.assertLess(time.monotonic() - started, 2.5)
        self.assertTrue(result.cancelled)
        self.assertFalse(result.ok)
        self.assertEqual(1, len(self.api.called("DELETE", "/v1/progress/" + runner.token)))
        self.assertTrue(self.api.tokens[runner.token]["cancel"].is_set())
        self.assertEqual([], self.files())
        self.assertEqual(rr.Phase.CANCELLED, runner.snapshot()["phase"])
        runner.cancel()  # A second cancel does nothing.
        self.assertEqual(1, len(self.api.called("DELETE", "/v1/progress/")))

    def test_cancel_ends_the_worker_when_the_server_ignores_it(self):
        self.api.progress_enabled = False
        self.api.routes[("POST", "/v1/matrix")] = silent
        for progress_url in (None, self.api.url + "/v1/progress"):
            with self.subTest(progress_url=progress_url):
                runner = self.runner(
                    "/v1/matrix", progress_url=progress_url, timeout_s=30.0
                ).start()
                self.assertTrue(
                    wait_until(lambda: runner.snapshot()["phase"] == rr.Phase.WAITING)
                )
                started = time.monotonic()
                runner.cancel()
                result = self.finish(runner)
                self.assertTrue(result.cancelled)
                self.assertLess(time.monotonic() - started, 2.5)

    def test_cancel_during_the_download_removes_the_partial_file(self):
        for with_length in (True, False):
            with self.subTest(with_length=with_length):
                self.api.routes[("POST", "/v1/service-area")] = streamed(
                    chunks=2000, chunk=b"x" * 65536, delay_s=0.01, with_length=with_length
                )
                runner = self.runner(
                    "/v1/service-area",
                    output_path=self.folder / "area.geojson",
                    progress_url=self.api.url + "/v1/progress",
                ).start()
                self.assertTrue(
                    wait_until(lambda: runner.snapshot()["bytes_received"] > 200000)
                )
                snapshot = runner.snapshot()
                self.assertEqual(rr.Phase.DOWNLOADING, snapshot["phase"])
                self.assertEqual(
                    2000 * 65536 if with_length else None, snapshot["bytes_total"]
                )
                if with_length:
                    self.assertGreater(rr.progress_fraction(snapshot), 0.0)
                    self.assertIn(" of 125.0 MB", rr.progress_text(snapshot))
                else:
                    self.assertIsNone(rr.progress_fraction(snapshot))
                self.assertEqual(1, len(self.files()), "the partial file")
                self.assertTrue(self.files()[0].endswith(".part"))
                started = time.monotonic()
                runner.cancel()
                result = self.finish(runner)
                self.assertTrue(result.cancelled)
                self.assertLess(time.monotonic() - started, 2.5)
                self.assertEqual([], self.files())
                # The analysis was over: there is nothing to cancel on the server.
                self.assertEqual([], self.api.called("DELETE", "/v1/progress/"))

    def test_download_without_length_and_a_stalled_download(self):
        self.api.routes[("POST", "/v1/od")] = streamed(
            chunks=20, chunk=b"y" * 1000, delay_s=0.0, with_length=False
        )
        result = self.finish(self.runner("/v1/od", output_path=self.folder / "od").start())
        self.assertTrue(result.ok, result.error)
        self.assertEqual(20000, result.path.stat().st_size)
        self.assertEqual(20000, result.bytes_received)

        # One chunk, then silence: the timeout catches a download that stops.
        self.api.routes[("POST", "/v1/od")] = streamed(chunks=2, chunk=b"y" * 1000, delay_s=30.0)
        result = self.finish(
            self.runner("/v1/od", output_path=self.folder / "od2", timeout_s=0.5).start()
        )
        self.assertTrue(request_errors.is_timeout(result.error))
        self.assertEqual(["od.geojson"], self.files())

    def test_an_answer_that_ends_early_fails(self):
        def truncated(handler, _token):
            handler.send_response(200)
            handler.send_header("Content-Type", "application/json")
            handler.send_header("Content-Length", "5000")
            handler.end_headers()
            handler.wfile.write(b"{" * 100)

        self.api.routes[("POST", "/v1/route")] = truncated
        result = self.finish(self.runner("/v1/route", output_path=self.folder / "a.json").start())
        self.assertEqual(rr.Phase.FAILED, result.phase)
        self.assertIn("100 of 5000 bytes", result.error_message())
        self.assertEqual([], self.files())

    def test_postprocess_runs_on_the_worker_thread(self):
        self.api.routes[("POST", "/v1/route")] = lambda handler, _token: send_json(
            handler, 200, {"result": {"route_id": "r1"}}
        )
        threads = []

        def parse(download):
            threads.append(threading.current_thread())
            download.check_cancelled()
            return json.loads(download.path.read_text())["result"]

        runner = self.runner("/v1/route", output_path=self.folder / "a.json", postprocess=parse)
        result = self.finish(runner.start())
        self.assertEqual({"route_id": "r1"}, result.value)
        self.assertIsNot(threading.main_thread(), threads[0])

        def broken(_download):
            raise ValueError("bad result")

        result = self.finish(self.runner("/v1/route", postprocess=broken).start())
        self.assertEqual(rr.Phase.FAILED, result.phase)
        self.assertEqual("API request failed: bad result", result.error_message())

    def test_a_cancelled_runner_finishes_even_when_its_thread_cannot_stop(self):
        release = threading.Event()
        self.addCleanup(release.set)

        class Stuck(rr.RequestRunner):
            def run(self):
                self._mark_started()
                release.wait(WAIT_S)
                self._decide(rr.Phase.DONE)

        original = rr.ABANDON_S
        rr.ABANDON_S = 0.2
        self.addCleanup(setattr, rr, "ABANDON_S", original)
        runner = Stuck("http://127.0.0.1:9/").start()
        self.assertFalse(runner.finished())
        runner.cancel()
        self.assertFalse(runner.finished())
        self.assertTrue(wait_until(runner.finished, 5.0))
        self.assertTrue(runner.result().cancelled)
        release.set()
        self.assertTrue(runner.join(WAIT_S))
        self.assertTrue(runner.result().cancelled, "the late end does not change the result")


@unittest.skipUnless(shutil.which("openssl"), "openssl is not installed")
class TlsTests(RunnerCase):
    def setUp(self):
        super().setUp()
        key, certificate = self.folder / "key.pem", self.folder / "cert.pem"
        made = subprocess.run(
            ["openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes", "-days", "2",
             "-subj", "/CN=127.0.0.1", "-keyout", str(key), "-out", str(certificate)],
            capture_output=True,
        )
        if made.returncode != 0:
            self.skipTest("openssl could not make a certificate")
        server = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        server.load_cert_chain(str(certificate), str(key))
        self.api.socket = server.wrap_socket(self.api.socket, server_side=True)
        self.api.url = self.api.url.replace("http://", "https://")
        self.client = ssl.create_default_context()
        self.client.check_hostname = False
        self.client.verify_mode = ssl.CERT_NONE

    def test_a_slow_answer_over_tls(self):
        # TLS 1.3 sends session tickets before the answer. The wait must not
        # take them for the answer, and must last longer than the timeout.
        self.api.routes[("POST", "/v1/matrix")] = slow_analysis(steps=8, step_s=0.3)
        runner = self.runner(
            "/v1/matrix",
            output_path=self.folder / "m.json",
            progress_url=self.api.url + "/v1/progress",
            timeout_s=1.0,
            ssl_context=self.client,
        ).start()
        self.assertTrue(wait_until(lambda: runner.snapshot()["percent"] is not None))
        result = self.finish(runner)
        self.assertTrue(result.ok, result.error)
        self.assertEqual({"result": {"steps": 8}}, json.loads(result.path.read_text()))

    def test_cancel_and_timeout_over_tls(self):
        self.api.routes[("POST", "/v1/matrix")] = silent
        runner = self.runner("/v1/matrix", timeout_s=30.0, ssl_context=self.client).start()
        self.assertTrue(wait_until(lambda: runner.snapshot()["phase"] == rr.Phase.WAITING))
        time.sleep(0.5)
        started = time.monotonic()
        runner.cancel()
        self.assertTrue(self.finish(runner).cancelled)
        self.assertLess(time.monotonic() - started, 2.5)

        result = self.finish(
            self.runner("/v1/matrix", timeout_s=0.6, ssl_context=self.client).start()
        )
        self.assertTrue(request_errors.is_timeout(result.error), result.error)


class JobRunnerTests(RunnerCase):
    def job(self, records, **options):
        """Routes for a job whose status polls answer with `records` in turn."""
        remaining = list(records)

        def start(handler, _token):
            send_json(handler, 200, {"job_id": "job 1"})

        def status(handler, _token):
            record = remaining.pop(0) if len(remaining) > 1 else remaining[0]
            if record is None:
                return send_json(handler, 500, {"error": "busy"})
            return send_json(handler, 200, dict(record, job_id="job 1"))

        def stop(handler, _token):
            send_json(handler, 409, {"error": "this job cannot stop"})

        self.api.routes[("POST", "/v1/vrp")] = start
        self.api.routes[("GET", "/v1/workspace/jobs/job%201")] = status
        self.api.routes[("DELETE", "/v1/workspace/jobs/job%201")] = stop
        options.setdefault("poll_interval_s", 0.05)
        runner = rr.JobRunner(
            self.api.url + "/v1/vrp",
            {"async": True},
            lambda job_id: "{}/v1/workspace/jobs/{}".format(self.api.url, job_id.replace(" ", "%20")),
            **options
        )
        self.addCleanup(runner.cancel)
        return runner

    def test_a_job_is_followed_to_its_result(self):
        runner = self.job(
            [
                {"state": "running", "stage": "matrix", "message": ""},
                None,
                {"state": "running", "stage": "search", "message": "Improving", "percent": 40.0},
                {"state": "running", "stage": "search", "message": "Improving", "percent": 40.0},
                {"state": "done", "result": {"routes": 2}},
            ]
        ).start()
        seen = []
        while not runner.finished():
            seen.append(runner.snapshot())
            time.sleep(0.01)
        result = self.finish(runner)
        self.assertTrue(result.ok, result.error)
        self.assertEqual({"routes": 2}, result.value)
        self.assertEqual("job 1", runner.job_id)
        stages = {snapshot["stage"] for snapshot in seen}
        self.assertIn("matrix", stages)
        self.assertIn("Improving", stages)
        improving = [s for s in seen if s["stage"] == "Improving"]
        self.assertEqual(40.0, improving[0]["percent"])
        self.assertEqual(0.4, rr.progress_fraction(improving[0]))
        self.assertEqual({"async": True}, json.loads(self.api.called("POST", "/v1/vrp")[0][3]))

    def test_a_failed_job_and_a_direct_result(self):
        result = self.finish(self.job([{"state": "failed", "error": "no depot"}]).start())
        self.assertEqual(rr.Phase.FAILED, result.phase)
        self.assertIsInstance(result.error, rr.JobFailed)
        self.assertEqual("no depot", str(result.error))

        # An answer without a job id is the result itself: nothing to follow.
        polls = len(self.api.called("GET", "/v1/workspace/jobs/"))
        runner = self.job([{"state": "done"}])
        self.api.routes[("POST", "/v1/vrp")] = lambda handler, _token: send_json(
            handler, 200, {"result": {"routes": 1}}
        )
        result = self.finish(runner.start())
        self.assertEqual({"result": {"routes": 1}}, result.value)
        self.assertEqual(polls, len(self.api.called("GET", "/v1/workspace/jobs/")))

    def test_cancel_asks_the_server_to_stop_the_job(self):
        runner = self.job([{"state": "running", "stage": "search", "message": ""}]).start()
        self.assertTrue(wait_until(lambda: runner.snapshot()["stage"] == "search"))
        started = time.monotonic()
        runner.cancel()
        result = self.finish(runner)
        self.assertTrue(result.cancelled)
        self.assertLess(time.monotonic() - started, 2.5)
        self.assertEqual(1, len(self.api.called("DELETE", "/v1/workspace/jobs/")))

    def test_a_job_whose_status_cannot_be_read_fails_after_the_timeout(self):
        runner = self.job([{"state": "running", "stage": "search", "message": ""}, None], timeout_s=0.5)
        result = self.finish(runner.start())
        self.assertTrue(request_errors.is_timeout(result.error), result.error)

    def test_a_start_error_is_the_error_of_the_job(self):
        runner = self.job([{"state": "done"}])
        self.api.routes[("POST", "/v1/vrp")] = lambda handler, _token: send_json(
            handler, 400, {"error": "the fleet has no vehicles"}
        )
        result = self.finish(runner.start())
        self.assertEqual("API request failed: the fleet has no vehicles", result.error_message())


class FunctionRunnerTests(unittest.TestCase):
    def test_value_error_and_cancel(self):
        self.assertEqual(4, rr.FunctionRunner(lambda _check: 4).start().wait(WAIT_S).value)

        def broken(_check):
            raise ValueError("no such file")

        failed = rr.FunctionRunner(broken).start().wait(WAIT_S)
        self.assertEqual(rr.Phase.FAILED, failed.phase)
        self.assertEqual("no such file", str(failed.error))

        entered = threading.Event()

        def patient(check):
            entered.set()
            while True:
                check()
                time.sleep(0.01)

        runner = rr.FunctionRunner(patient).start()
        self.assertEqual(rr.Phase.READING, runner.snapshot()["phase"])
        self.assertTrue(entered.wait(WAIT_S))
        runner.cancel()
        self.assertTrue(runner.wait(WAIT_S).cancelled)
        self.assertTrue(runner.join(WAIT_S))


class TextTests(unittest.TestCase):
    def snapshot(self, **fields):
        base = {
            "phase": rr.Phase.WAITING, "stage": "", "done": None, "total": None,
            "percent": None, "elapsed_s": 0.0, "bytes_received": 0, "bytes_total": None,
            "cancel_requested": False, "progress_supported": None,
        }
        base.update(fields)
        return base

    def test_progress_text(self):
        cases = [
            (dict(phase=rr.Phase.CONNECTING), "Route: connecting · 0 s"),
            (dict(elapsed_s=12.9), "Route: waiting for the server · 12 s"),
            (
                dict(stage="matrix rows", done=120, total=5000, percent=2.4, elapsed_s=75),
                "Route: matrix rows, 120 of 5,000 (2.4 %) · 1 min 15 s",
            ),
            (dict(stage="search", percent=40.0, elapsed_s=3700), "Route: search (40.0 %) · 1 h 01 min"),
            (dict(stage="contraction", elapsed_s=5), "Route: contraction · 5 s"),
            (
                dict(phase=rr.Phase.DOWNLOADING, bytes_received=3565158, bytes_total=21076377),
                "Route: downloading 3.4 MB of 20.1 MB · 0 s",
            ),
            (dict(phase=rr.Phase.DOWNLOADING, bytes_received=900), "Route: downloading 900 bytes · 0 s"),
            (dict(phase=rr.Phase.READING), "Route: reading the result · 0 s"),
            (dict(cancel_requested=True, stage="matrix rows"), "Route: cancelling · 0 s"),
            (dict(phase=rr.Phase.CANCELLED, cancel_requested=True), "Route: cancelled · 0 s"),
            (dict(phase=rr.Phase.DONE), "Route: done · 0 s"),
            (dict(phase=rr.Phase.FAILED), "Route: failed · 0 s"),
        ]
        for fields, expected in cases:
            with self.subTest(expected=expected):
                self.assertEqual(expected, rr.progress_text(self.snapshot(**fields), "Route"))
        self.assertEqual("Waiting for the server · 0 s", rr.progress_text(self.snapshot()))

    def test_progress_fraction(self):
        self.assertIsNone(rr.progress_fraction(self.snapshot()))
        self.assertEqual(0.25, rr.progress_fraction(self.snapshot(percent=25.0)))
        self.assertEqual(1.0, rr.progress_fraction(self.snapshot(percent=180.0)))
        self.assertIsNone(rr.progress_fraction(self.snapshot(phase=rr.Phase.READING, percent=25.0)))
        downloading = self.snapshot(phase=rr.Phase.DOWNLOADING, bytes_received=50, bytes_total=200)
        self.assertEqual(0.25, rr.progress_fraction(downloading))

    def test_sizes_times_and_paths(self):
        self.assertEqual("1.5 kB", rr.format_bytes(1536))
        self.assertEqual("2.0 GB", rr.format_bytes(2 * 1024 ** 3))
        self.assertEqual("59 s", rr.format_elapsed(59.9))
        self.assertEqual("5,000", rr.format_count(5000.0))
        self.assertEqual("12.5", rr.format_count(12.5))
        self.assertRegex(rr.new_progress_token(), TOKEN)
        self.assertNotEqual(rr.new_progress_token(), rr.new_progress_token())
        for given, content_type, expected in [
            ("runs/a.json", "application/geo+json", "runs/a.geojson"),
            ("runs/a.geojson", "application/geo+json", "runs/a.geojson"),
            ("runs/a.geojson", "application/json", "runs/a.json"),
            ("runs/a", "application/json", "runs/a.json"),
        ]:
            self.assertEqual(Path(expected), rr.response_output_path(given, content_type))

    def test_http_error_message(self):
        self.assertEqual("plain text", request_errors.http_error_message("plain text", "x"))
        self.assertEqual("HTTP Error 502", request_errors.http_error_message("", "HTTP Error 502"))
        self.assertEqual("boom", request_errors.http_error_message('{"error": "boom"}', "x"))


if __name__ == "__main__":
    unittest.main()
