"""API requests that run off the GUI thread, with progress and cancellation.

No QGIS and no Qt imports. The dock starts a runner, reads `snapshot()` from a
timer on the GUI thread and takes `result()` when `finished()` is true. The
tests run the runners against a local HTTP server.

Three runners share one interface (`start`, `snapshot`, `cancel`, `finished`,
`result`):

- `RequestRunner`: one HTTP request. With `progress_url` it sends a progress
  token and polls `GET {progress_url}/{token}` from a second thread.
- `JobRunner`: a request that starts a server job, and the polls of that job.
- `FunctionRunner`: a Python function, for work on local files.
"""

import http.client
import io
import json
import os
import secrets
import socket
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

from .request_errors import http_error_message, request_error_message

PROGRESS_HEADER = "X-NetWeevil-Progress"

# A blocked read looks at the cancel flag and at the clock this often.
TICK_S = 0.2
# Seconds between two progress polls while the server reports progress.
POLL_INTERVAL_S = 0.5
# Seconds between two polls of a server that has no progress for the request.
POLL_IDLE_INTERVAL_S = 5.0
# A progress poll or a cancel request waits at most this long.
POLL_TIMEOUT_S = 4.0
# The server knows a token only after the request arrived, so the first polls
# can answer 404. After this many in a row the server is taken to be older
# than the progress endpoint, or to have forgotten the request.
MISSES_BEFORE_IDLE = 10
# A cancelled runner counts as finished after this time, also when its thread
# is still inside a call that cannot be interrupted (a connect, a DNS lookup).
ABANDON_S = 3.0
READ_BYTES = 256 * 1024


class Phase:
    CONNECTING = "connecting"
    WAITING = "waiting"
    DOWNLOADING = "downloading"
    READING = "reading"
    DONE = "done"
    FAILED = "failed"
    CANCELLED = "cancelled"

    ENDED = (DONE, FAILED, CANCELLED)


class RequestCancelled(Exception):
    """The user cancelled the request."""


class ApiError(RuntimeError):
    """The API answered with an error status. The text is the API's message."""

    def __init__(self, status, message):
        super().__init__(message)
        self.status = status


class JobFailed(RuntimeError):
    """A server job ended with the state `failed`. The text is the reason."""


class RequestResult:
    """How a runner ended."""

    def __init__(
        self,
        phase,
        timeout_s,
        http_status=None,
        content_type="",
        path=None,
        body=None,
        value=None,
        error=None,
        elapsed_s=0.0,
        bytes_received=0,
    ):
        self.phase = phase
        self.timeout_s = timeout_s
        self.http_status = http_status
        self.content_type = content_type
        # The saved file, for a runner with `output_path`.
        self.path = path
        # The answer in memory, for a runner without `output_path`.
        self.body = body
        # What `postprocess` returned, a job result, or a function result.
        self.value = value
        self.error = error
        self.elapsed_s = elapsed_s
        self.bytes_received = bytes_received

    @property
    def ok(self):
        return self.phase == Phase.DONE

    @property
    def cancelled(self):
        return self.phase == Phase.CANCELLED

    def json(self):
        return json.loads(self.body.decode("utf-8"))

    def error_message(self):
        """The alert text for a failed request."""
        return request_error_message(self.error, self.timeout_s)


def new_progress_token():
    """A random token of 22 characters from `[A-Za-z0-9_-]`."""
    return secrets.token_urlsafe(16)


def response_output_path(output_path, content_type):
    """`output_path` with the suffix of the content type of the answer."""
    output_path = Path(output_path)
    if "geo+json" in content_type:
        if output_path.suffix.lower() != ".geojson":
            return output_path.with_suffix(".geojson")
        return output_path
    if output_path.suffix.lower() != ".json":
        return output_path.with_suffix(".json")
    return output_path


class _Operation:
    """State that the runners share: clock, phase, cancel flag and result."""

    def __init__(self, timeout_s):
        self.timeout_s = float(timeout_s)
        self._lock = threading.Lock()
        self._thread = None
        self._cancel = threading.Event()
        self._ended = threading.Event()
        self._cancel_time = None
        self._started_at = None
        self._ended_at = None
        self._phase = Phase.CONNECTING
        self._result = None
        self._stage = ""
        self._done = None
        self._total = None
        self._percent = None
        self._bytes = 0
        self._bytes_total = None
        self._progress_supported = None

    def start(self):
        """Run on a new thread. The thread touches only this object."""
        self._mark_started()
        self._thread = threading.Thread(target=self.run, daemon=True)
        self._thread.start()
        return self

    def run(self):
        """Do the work on the calling thread and return the result."""
        raise NotImplementedError

    def cancel(self):
        """Ask the runner to stop. It returns at once and is safe on any thread."""
        with self._lock:
            if self._result is not None or self._cancel_time is not None:
                return
            self._cancel_time = time.monotonic()
        self._cancel.set()
        self._on_cancel()

    def _on_cancel(self):
        pass

    def cancel_requested(self):
        return self._cancel.is_set()

    def finished(self):
        with self._lock:
            abandon = (
                self._result is None
                and self._cancel_time is not None
                and time.monotonic() - self._cancel_time > ABANDON_S
            )
        if abandon:
            self._decide(Phase.CANCELLED)
        return self._ended.is_set()

    def result(self):
        """The result, or None while the runner works."""
        with self._lock:
            return self._result

    def wait(self, timeout=None):
        """Block until the runner has finished. Not for the GUI thread."""
        deadline = None if timeout is None else time.monotonic() + timeout
        while not self.finished():
            remaining = None if deadline is None else deadline - time.monotonic()
            if remaining is not None and remaining <= 0:
                return None
            self._ended.wait(0.05 if remaining is None else min(0.05, remaining))
        return self.result()

    def join(self, timeout=None):
        """Wait for the worker thread itself, for tests."""
        if self._thread is not None:
            self._thread.join(timeout)
            return not self._thread.is_alive()
        return True

    def snapshot(self):
        """The state for the progress row. Safe on any thread."""
        with self._lock:
            now = self._ended_at if self._ended_at is not None else time.monotonic()
            started = self._started_at if self._started_at is not None else now
            return {
                "phase": self._phase,
                "stage": self._stage,
                "done": self._done,
                "total": self._total,
                "percent": self._percent,
                "elapsed_s": max(0.0, now - started),
                "bytes_received": self._bytes,
                "bytes_total": self._bytes_total,
                "cancel_requested": self._cancel_time is not None,
                "progress_supported": self._progress_supported,
            }

    def _mark_started(self):
        with self._lock:
            if self._started_at is None:
                self._started_at = time.monotonic()

    def _set_phase(self, phase):
        with self._lock:
            if self._result is None:
                self._phase = phase

    def _decide(self, phase, **fields):
        """Set the result. The first call wins; a later one returns False."""
        with self._lock:
            if self._result is not None:
                return False
            now = time.monotonic()
            started = self._started_at if self._started_at is not None else now
            self._ended_at = now
            self._phase = phase
            self._result = RequestResult(
                phase,
                self.timeout_s,
                elapsed_s=now - started,
                bytes_received=self._bytes,
                **fields
            )
        self._ended.set()
        self._on_ended()
        return True

    def _on_ended(self):
        pass

    def _decide_failure(self, exc, **fields):
        """A failure after a cancel request counts as the cancellation."""
        if isinstance(exc, RequestCancelled) or self._cancel.is_set():
            return self._decide(Phase.CANCELLED, **fields)
        return self._decide(Phase.FAILED, error=exc, **fields)


class Download:
    """What `postprocess` gets on the worker thread once the answer is saved."""

    def __init__(self, runner, http_status, content_type, path, body):
        self._runner = runner
        self.http_status = http_status
        self.content_type = content_type
        self.path = path
        self.body = body

    def check_cancelled(self):
        """Raise `RequestCancelled` after a cancel request."""
        if self._runner.cancel_requested():
            raise RequestCancelled()


def json_body(download):
    """A `postprocess` that parses the answer in memory as JSON."""
    return json.loads(download.body.decode("utf-8"))


class _PatientReader(io.RawIOBase):
    """Reads a socket that has a short timeout and calls `tick` between tries.

    The file object of `socket.makefile` cannot be used again after one
    timeout. This reader tries again, so the worker can wait for an answer for
    any length of time and still see a cancellation or a deadline within one
    tick, on every platform and with or without TLS.
    """

    def __init__(self, sock, keep_open, tick, received):
        super().__init__()
        self._sock = sock
        # `http.client` closes the socket object early and relies on the open
        # file object from `makefile` to keep the connection. Keep that one.
        self._keep_open = keep_open
        self._tick = tick
        self._received = received

    def readable(self):
        return True

    def readinto(self, buffer):
        while True:
            self._tick()
            try:
                count = self._sock.recv_into(buffer)
            except socket.timeout:
                continue
            except InterruptedError:
                continue
            self._received(count)
            return count

    def close(self):
        if not self.closed:
            try:
                self._keep_open.close()
            finally:
                super().close()


class _PatientResponse(http.client.HTTPResponse):
    def __init__(self, sock, *args, **kwargs):
        tick = kwargs.pop("tick")
        received = kwargs.pop("received")
        super().__init__(sock, *args, **kwargs)
        self.fp = io.BufferedReader(
            _PatientReader(sock, self.fp, tick, received), READ_BYTES
        )


def _patient_connection(base, runner):
    """A connection class of `base` whose answer is read with `_PatientReader`."""

    class Connection(base):
        def getresponse(self):
            # The request is sent. From here every read waits in short steps.
            if self.sock is not None:
                self.sock.settimeout(TICK_S)
            self.response_class = lambda sock, *args, **kwargs: _PatientResponse(
                sock, *args, tick=runner._tick, received=runner._received, **kwargs
            )
            runner._request_sent()
            return super().getresponse()

    return Connection


class _HttpHandler(urllib.request.HTTPHandler):
    def __init__(self, runner):
        super().__init__()
        self._connection = _patient_connection(http.client.HTTPConnection, runner)

    def http_open(self, request):
        return self.do_open(self._connection, request)


if hasattr(urllib.request, "HTTPSHandler"):

    class _HttpsHandler(urllib.request.HTTPSHandler):
        def __init__(self, runner, context):
            super().__init__(context=context)
            self._connection = _patient_connection(
                http.client.HTTPSConnection, runner
            )
            self._ssl_context = context

        def https_open(self, request):
            return self.do_open(self._connection, request, context=self._ssl_context)

else:  # A Python without the ssl module.
    _HttpsHandler = None


def _plain_opener(ssl_context):
    """An opener for the short calls beside the request: polls and cancels."""
    if ssl_context is not None and hasattr(urllib.request, "HTTPSHandler"):
        return urllib.request.build_opener(
            urllib.request.HTTPSHandler(context=ssl_context)
        )
    return urllib.request.build_opener()


class RequestRunner(_Operation):
    """One HTTP request with JSON in and JSON or GeoJSON out.

    The timeout rule: `timeout_s` is the longest time without a sign of life
    from the server. Signs of life are the connection, each part of the
    answer, and each progress poll that the server answers with the state of
    this request. So an analysis that reports progress can run for any length
    of time, and a server that stops answering fails after `timeout_s`. A
    server without progress for the request has `timeout_s` for its answer.
    """

    def __init__(
        self,
        url,
        payload=None,
        method=None,
        accept="application/geo+json, application/json",
        output_path=None,
        progress_url=None,
        timeout_s=30.0,
        postprocess=None,
        ssl_context=None,
        poll_interval_s=POLL_INTERVAL_S,
        suffix_from_type=True,
    ):
        super().__init__(timeout_s)
        self.url = url
        # Encoded as JSON on the worker thread. Do not change it after `start`.
        self.payload = payload
        self.method = method or ("GET" if payload is None else "POST")
        self.accept = accept
        # Where the answer is saved. Without it the result has the `body`.
        self.output_path = None if output_path is None else Path(output_path)
        # The saved file gets `.geojson` or `.json` from the type of the
        # answer. With False it keeps the name of `output_path`.
        self.suffix_from_type = suffix_from_type
        # `.../v1/progress`. Without it the request has no token and no polls.
        self.progress_url = progress_url.rstrip("/") if progress_url else None
        # Called on the worker with a `Download`; the result has its value.
        self.postprocess = postprocess
        self.ssl_context = ssl_context
        self.poll_interval_s = poll_interval_s
        self.token = new_progress_token()
        self._poll_timeout_s = min(POLL_TIMEOUT_S, max(0.5, self.timeout_s / 2.0))
        self._last_sign = time.monotonic()
        self._sent = threading.Event()
        self._answered = False
        self._cancel_delivered = False
        self._wake = threading.Event()
        self._monitor_thread = None

    # --- Called by the worker ---

    def run(self):
        self._mark_started()
        if self.progress_url:
            self._monitor_thread = threading.Thread(target=self._monitor, daemon=True)
            self._monitor_thread.start()
        fields = {}
        try:
            if self._cancel.is_set():
                raise RequestCancelled()
            response = self._open()
            try:
                download = self._save(response, fields)
            finally:
                response.close()
            value = None
            if self.postprocess is not None:
                self._set_phase(Phase.READING)
                value = self.postprocess(download)
            download.check_cancelled()
            self._decide(Phase.DONE, value=value, **fields)
        except BaseException as exc:
            if isinstance(exc, RequestCancelled) or self._cancel.is_set():
                self._deliver_cancel()
            if isinstance(exc, ApiError):
                fields["http_status"] = exc.status
            self._decide_failure(exc, **fields)
        return self.result()

    def join(self, timeout=None):
        ended = super().join(timeout)
        if self._monitor_thread is not None:
            self._monitor_thread.join(timeout)
            ended = ended and not self._monitor_thread.is_alive()
        return ended

    def _opener(self):
        handlers = [_HttpHandler(self)]
        if _HttpsHandler is not None:
            handlers.append(_HttpsHandler(self, self.ssl_context))
        return urllib.request.build_opener(*handlers)

    def _open(self):
        headers = {"Accept": self.accept}
        body = None
        if self.payload is not None:
            body = json.dumps(self.payload).encode("utf-8")
            headers["Content-Type"] = "application/json"
        if self.progress_url:
            headers[PROGRESS_HEADER] = self.token
        request = urllib.request.Request(
            self.url, data=body, headers=headers, method=self.method
        )
        with self._lock:
            self._last_sign = time.monotonic()
        try:
            return self._opener().open(request, timeout=self.timeout_s)
        except urllib.error.HTTPError as error:
            try:
                text = error.read().decode("utf-8", errors="replace")
            finally:
                error.close()
            raise ApiError(error.code, http_error_message(text, str(error)))

    def _save(self, response, fields):
        content_type = response.headers.get_content_type()
        try:
            length = int(response.headers.get("Content-Length"))
        except (TypeError, ValueError):
            length = None
        with self._lock:
            self._answered = True
            if self._result is None:
                self._phase = Phase.DOWNLOADING
            self._bytes_total = length
        fields["http_status"] = response.status
        fields["content_type"] = content_type

        if self.output_path is None:
            chunks = []
            self._copy(response, chunks.append, length)
            fields["body"] = b"".join(chunks)
            return Download(self, response.status, content_type, None, fields["body"])

        final_path = self.output_path
        if self.suffix_from_type:
            final_path = response_output_path(final_path, content_type)
        final_path.parent.mkdir(parents=True, exist_ok=True)
        # The answer goes to a file beside the target first, so a cancelled or
        # failed request does not leave half a result under the final name.
        part_path = final_path.with_name(
            "{}.{}.part".format(final_path.name, self.token)
        )
        try:
            with part_path.open("wb") as target:
                self._copy(response, target.write, length)
            if self._cancel.is_set() or self._ended.is_set():
                raise RequestCancelled()
            os.replace(str(part_path), str(final_path))
        finally:
            try:
                part_path.unlink()
            except OSError:
                pass
        fields["path"] = final_path
        return Download(self, response.status, content_type, final_path, None)

    def _copy(self, response, write, length):
        received = 0
        while True:
            chunk = response.read(READ_BYTES)
            if not chunk:
                break
            write(chunk)
            received += len(chunk)
            with self._lock:
                self._bytes = received
        if length is not None and received < length:
            raise ConnectionError(
                "the connection closed after {} of {} bytes of the answer".format(
                    received, length
                )
            )

    def _request_sent(self):
        with self._lock:
            self._last_sign = time.monotonic()
            if self._result is None:
                self._phase = Phase.WAITING
        self._sent.set()

    def _received(self, count):
        if count:
            with self._lock:
                self._last_sign = time.monotonic()

    def _tick(self):
        """Called before each try to read: stop on a cancel or a silent server."""
        if self._cancel.is_set() or self._ended.is_set():
            self._deliver_cancel()
            raise RequestCancelled()
        with self._lock:
            silent_s = time.monotonic() - self._last_sign
        if silent_s > self.timeout_s:
            raise socket.timeout("no answer from the server")

    def _deliver_cancel(self):
        """Tell the server to stop the analysis, once, before the connection closes."""
        with self._lock:
            needed = (
                self.progress_url is not None
                and self._sent.is_set()
                and not self._answered
                and not self._cancel_delivered
            )
            self._cancel_delivered = True
        if needed:
            self._ask("DELETE")

    # --- Called by the monitor thread ---

    def _monitor(self):
        """Poll the progress of the request until the request ends."""
        interval = self.poll_interval_s
        misses = 0
        while not self._wake.wait(interval):
            if not self._sent.is_set():
                continue
            with self._lock:
                waiting = self._phase == Phase.WAITING
            if not waiting:
                continue
            status, document = self._ask("GET")
            if status == 200 and isinstance(document, dict):
                misses = 0
                interval = self.poll_interval_s
                self._note_progress(document)
            elif status == 404:
                misses += 1
                if misses >= MISSES_BEFORE_IDLE:
                    interval = POLL_IDLE_INTERVAL_S
                    self._note_no_progress()

    def _on_cancel(self):
        self._wake.set()

    def _on_ended(self):
        self._wake.set()

    def _ask(self, method):
        """One call to the progress endpoint: `(status, document)`, or Nones."""
        request = urllib.request.Request(
            "{}/{}".format(self.progress_url, self.token),
            method=method,
            headers={"Accept": "application/json"},
        )
        try:
            with _plain_opener(self.ssl_context).open(
                request, timeout=self._poll_timeout_s
            ) as response:
                return response.status, json.loads(response.read().decode("utf-8"))
        except urllib.error.HTTPError as error:
            error.close()
            return error.code, None
        except Exception:
            return None, None

    def _note_progress(self, document):
        def number(key):
            value = document.get(key)
            return value if isinstance(value, (int, float)) else None

        total = number("total")
        percent = number("percent")
        with self._lock:
            # The server knows the request: this is a sign of life.
            self._last_sign = time.monotonic()
            self._progress_supported = True
            self._stage = str(document.get("stage") or "")
            self._done = number("done")
            self._total = total if total else None
            self._percent = None if percent is None else max(0.0, min(100.0, percent))

    def _note_no_progress(self):
        with self._lock:
            if self._progress_supported is None:
                self._progress_supported = False
            self._stage = ""
            self._done = None
            self._total = None
            self._percent = None


class JobRunner(_Operation):
    """A request that starts a server job, and the polls of the job.

    `timeout_s` limits each call. The job itself can run for any length of
    time. The runner fails when the job status cannot be read for `timeout_s`.
    The result has the `result` of the job as its `value`. A server that
    answers the first request with the result itself gives that as the value.
    """

    def __init__(
        self,
        start_url,
        payload,
        job_url,
        timeout_s=30.0,
        poll_interval_s=0.7,
        ssl_context=None,
    ):
        super().__init__(timeout_s)
        self.start_url = start_url
        self.payload = payload
        # A function from the job id to the URL of the job.
        self.job_url = job_url
        self.poll_interval_s = poll_interval_s
        self.ssl_context = ssl_context
        self.job_id = None
        self._step_runner = None

    def run(self):
        self._mark_started()
        try:
            started = self._step(self.start_url, payload=self.payload).json()
            job_id = started.get("job_id") if isinstance(started, dict) else None
            if not job_id:
                self._decide(Phase.DONE, value=started)
                return self.result()
            self.job_id = job_id
            with self._lock:
                self._phase = Phase.WAITING
                self._stage = "Job {} started".format(job_id)
            self._decide(Phase.DONE, value=self._follow(job_id))
        except BaseException as exc:
            if self.job_id and (
                isinstance(exc, RequestCancelled) or self._cancel.is_set()
            ):
                self._stop_job()
            self._decide_failure(exc)
        return self.result()

    def _follow(self, job_id):
        last_answer = time.monotonic()
        while True:
            if self._cancel.wait(self.poll_interval_s):
                raise RequestCancelled()
            try:
                record = self._step(self.job_url(job_id)).json()
            except RequestCancelled:
                raise
            except Exception as exc:
                if time.monotonic() - last_answer > self.timeout_s:
                    raise socket.timeout("the job status could not be read")
                with self._lock:
                    self._stage = "Job status could not be read: {}".format(exc)
                continue
            last_answer = time.monotonic()
            state = record.get("state") if isinstance(record, dict) else None
            if state == "running":
                percent = record.get("percent")
                with self._lock:
                    self._stage = str(
                        record.get("message") or record.get("stage") or "Running"
                    )
                    self._percent = (
                        max(0.0, min(100.0, percent))
                        if isinstance(percent, (int, float))
                        else None
                    )
                continue
            if state == "failed":
                raise JobFailed(record.get("error") or "no reason given")
            if state == "cancelled":
                raise RequestCancelled()
            return record.get("result") or {}

    def _step(self, url, payload=None, method=None, timeout_s=None):
        runner = RequestRunner(
            url,
            payload=payload,
            method=method,
            timeout_s=self.timeout_s if timeout_s is None else timeout_s,
            ssl_context=self.ssl_context,
        )
        with self._lock:
            self._step_runner = runner
        if self._cancel.is_set() and method != "DELETE":
            raise RequestCancelled()
        result = runner.run()
        if result.cancelled:
            raise RequestCancelled()
        if not result.ok:
            raise result.error
        return result

    def _stop_job(self):
        """Ask the server to stop the job. Jobs that cannot stop answer 409."""
        try:
            self._step(
                self.job_url(self.job_id),
                method="DELETE",
                timeout_s=min(POLL_TIMEOUT_S, self.timeout_s),
            )
        except Exception:
            pass

    def _on_cancel(self):
        with self._lock:
            runner = self._step_runner
        if runner is not None and runner.method != "DELETE":
            runner.cancel()


class FunctionRunner(_Operation):
    """A function on a worker thread, for work on local files.

    The function gets `check`, which raises `RequestCancelled` after a cancel
    request. The result has what the function returned as its `value`.
    """

    def __init__(self, function):
        super().__init__(0.0)
        self.function = function
        self._phase = Phase.READING

    def run(self):
        self._mark_started()
        try:
            self._decide(Phase.DONE, value=self.function(self._check))
        except BaseException as exc:
            self._decide_failure(exc)
        return self.result()

    def _check(self):
        if self._cancel.is_set():
            raise RequestCancelled()


def format_bytes(count):
    """`1536` as `1.5 kB`."""
    value = float(count)
    for unit in ("bytes", "kB", "MB", "GB"):
        if value < 1024.0 or unit == "GB":
            if unit == "bytes":
                return "{} bytes".format(int(value))
            return "{:.1f} {}".format(value, unit)
        value /= 1024.0
    return ""


def format_elapsed(seconds):
    """`75` as `1 min 15 s`."""
    total = int(seconds)
    if total < 60:
        return "{} s".format(total)
    if total < 3600:
        return "{} min {:02d} s".format(total // 60, total % 60)
    return "{} h {:02d} min".format(total // 3600, (total % 3600) // 60)


def format_count(value):
    """`5000` as `5,000`; a number with a fraction keeps one decimal."""
    if isinstance(value, float) and not value.is_integer():
        return "{:,.1f}".format(value)
    return "{:,}".format(int(value))


def progress_fraction(snapshot):
    """The part that is done, from 0 to 1, or None when it is not known."""
    if snapshot["phase"] == Phase.DOWNLOADING:
        total = snapshot.get("bytes_total")
        if total:
            return max(0.0, min(1.0, snapshot["bytes_received"] / float(total)))
        return None
    if snapshot["phase"] == Phase.WAITING and snapshot.get("percent") is not None:
        return max(0.0, min(1.0, snapshot["percent"] / 100.0))
    return None


def progress_text(snapshot, title=""):
    """One line for the progress row: what happens, how far, and for how long."""
    phase = snapshot["phase"]
    if snapshot.get("cancel_requested") and phase not in Phase.ENDED:
        what = "cancelling"
    elif phase == Phase.CONNECTING:
        what = "connecting"
    elif phase == Phase.WAITING:
        what = snapshot.get("stage") or "waiting for the server"
        done = snapshot.get("done")
        total = snapshot.get("total")
        percent = snapshot.get("percent")
        if done is not None and total:
            what += ", {} of {}".format(format_count(done), format_count(total))
        if percent is not None:
            what += " ({:.1f} %)".format(percent)
    elif phase == Phase.DOWNLOADING:
        what = "downloading {}".format(format_bytes(snapshot["bytes_received"]))
        if snapshot.get("bytes_total"):
            what += " of {}".format(format_bytes(snapshot["bytes_total"]))
    elif phase == Phase.READING:
        what = "reading the result"
    elif phase == Phase.DONE:
        what = "done"
    elif phase == Phase.CANCELLED:
        what = "cancelled"
    else:
        what = "failed"
    text = "{}: {}".format(title, what) if title else what[:1].upper() + what[1:]
    return "{} · {}".format(text, format_elapsed(snapshot.get("elapsed_s", 0.0)))
