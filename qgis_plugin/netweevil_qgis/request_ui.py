"""The progress row of the dock and the timer that follows running requests.

Requests run on worker threads (`request_runner`). No worker thread calls
into this module or touches a widget. A `QTimer` on the GUI thread reads the
state of each runner a few times per second, updates the progress row, and
calls the continuation of a request once its runner has finished.
"""

from qgis.PyQt.QtCore import QTimer
from qgis.PyQt.QtWidgets import (
    QHBoxLayout,
    QLabel,
    QProgressBar,
    QPushButton,
    QWidget,
)

from .request_runner import Phase, format_elapsed, progress_fraction, progress_text

WATCH_INTERVAL_MS = 150
PROGRESS_STEPS = 1000
IDLE_TEXT = "No request is running."


class _Task:
    def __init__(self, title, runner, on_done, finishing):
        self.title = title
        self.runner = runner
        self.on_done = on_done
        self.finishing = finishing


class RequestsMixin:
    def _init_requests(self):
        """Call once before the tabs are built."""
        self._foreground_task = None
        self._background_tasks = []
        self._run_buttons = []
        self._ambient_progress = None
        self._idle_text = IDLE_TEXT
        self._request_timer = QTimer(self)
        self._request_timer.setInterval(WATCH_INTERVAL_MS)
        self._request_timer.timeout.connect(self._watch_requests)

    def _build_progress_row(self):
        row = QWidget()
        layout = QHBoxLayout(row)
        layout.setContentsMargins(0, 0, 0, 0)
        self.request_progress_bar = QProgressBar()
        self.request_progress_bar.setRange(0, PROGRESS_STEPS)
        self.request_progress_bar.setValue(0)
        # The label beside the bar has the numbers.
        self.request_progress_bar.setTextVisible(False)
        self.request_progress_bar.setFixedWidth(170)
        self.request_progress_label = QLabel(IDLE_TEXT)
        # A wrapping label can be narrower than its text, so a long stage
        # name does not widen the dock.
        self.request_progress_label.setWordWrap(True)
        self.request_cancel_button = QPushButton("Cancel")
        self.request_cancel_button.setEnabled(False)
        self.request_cancel_button.setToolTip(
            "Stop the running request. The server is asked to stop the analysis."
        )
        self.request_cancel_button.clicked.connect(self.cancel_request)
        layout.addWidget(self.request_progress_bar)
        layout.addWidget(self.request_progress_label, stretch=1)
        layout.addWidget(self.request_cancel_button)
        return row

    def register_run_button(self, button):
        """A button that starts a request. It is disabled while one runs."""
        self._run_buttons.append(button)
        button.setEnabled(self._foreground_task is None)
        return button

    def request_running(self):
        return self._foreground_task is not None

    def start_request(self, title, runner, on_done, background=False, finishing=None):
        """Start `runner` on its worker thread. Returns False when it did not start.

        `on_done(result)` is called on the GUI thread when the runner has
        finished. One foreground request runs at a time. It has the progress
        row and the Cancel button, and the Run buttons are disabled while it
        runs. A background request (a status poll) shows nothing. `finishing`
        is the text of the row while `on_done` of a successful request runs.
        """
        if not background and self._foreground_task is not None:
            self.alert(
                "'{}' is still running. Wait until it ends, or press Cancel.".format(
                    self._foreground_task.title
                )
            )
            return False
        task = _Task(title, runner, on_done, finishing)
        if background:
            self._background_tasks.append(task)
        else:
            self._foreground_task = task
        runner.start()
        if not self._request_timer.isActive():
            self._request_timer.start()
        if not background:
            self._sync_run_buttons()
            self._show_request_progress()
        return True

    def cancel_request(self):
        """The Cancel button: stop the foreground request."""
        task = self._foreground_task
        if task is None:
            return
        task.runner.cancel()
        self._show_request_progress()

    def show_ambient_progress(self, text, fraction=None):
        """Progress of work on the server that no request waits for.

        The row shows it while no foreground request runs. `fraction` is from
        0 to 1, or None when it is not known.
        """
        self._ambient_progress = (text, fraction)
        if self._foreground_task is None:
            self._show_idle_row()

    def clear_ambient_progress(self, text=None):
        self._ambient_progress = None
        if text:
            self._idle_text = text
        if self._foreground_task is None:
            self._show_idle_row()

    def shutdown_requests(self):
        """Cancel every request and stop the timer.

        No continuation runs after this. The worker threads end on their own
        and touch no widget. The dock can start requests again later.
        """
        self._request_timer.stop()
        tasks = list(self._background_tasks)
        if self._foreground_task is not None:
            tasks.append(self._foreground_task)
        self._background_tasks = []
        self._foreground_task = None
        self._ambient_progress = None
        for task in tasks:
            task.runner.cancel()
        self._idle_text = IDLE_TEXT
        self._sync_run_buttons()
        self._show_idle_row()

    # --- The timer ---

    def _watch_requests(self):
        for task in list(self._background_tasks):
            if task.runner.finished() and task in self._background_tasks:
                self._background_tasks.remove(task)
                task.on_done(task.runner.result())
        task = self._foreground_task
        if task is not None and task.runner.finished():
            self._finish_foreground(task)
        elif task is not None:
            self._show_request_progress()
        if self._foreground_task is None and not self._background_tasks:
            self._request_timer.stop()

    def _finish_foreground(self, task):
        result = task.runner.result()
        if result.ok and task.finishing:
            self._set_row(None, "{}: {}".format(task.title, task.finishing), False)
            # The continuation can keep the GUI thread busy. Paint the text first.
            self.request_progress_label.repaint()
        self._foreground_task = None
        try:
            task.on_done(result)
        finally:
            # The continuation may have started the next request.
            if self._foreground_task is None:
                self._idle_text = "{}: {} · {}".format(
                    task.title, _END_WORDS[result.phase], format_elapsed(result.elapsed_s)
                )
                self._sync_run_buttons()
                self._show_idle_row()

    # --- The row ---

    def _sync_run_buttons(self):
        idle = self._foreground_task is None
        for button in self._run_buttons:
            button.setEnabled(idle)

    def _show_request_progress(self):
        task = self._foreground_task
        if task is None:
            return
        snapshot = task.runner.snapshot()
        self._set_row(
            progress_fraction(snapshot),
            progress_text(snapshot, task.title),
            not snapshot["cancel_requested"],
        )

    def _show_idle_row(self):
        if self._ambient_progress is not None:
            text, fraction = self._ambient_progress
            self._set_row(fraction, text, False)
            return
        self._set_row(0.0, self._idle_text, False)

    def _set_row(self, fraction, text, can_cancel):
        """`fraction` None shows the bar as busy without an amount."""
        bar = self.request_progress_bar
        if fraction is None:
            if bar.maximum() != 0:
                bar.setRange(0, 0)
        else:
            if bar.maximum() != PROGRESS_STEPS:
                bar.setRange(0, PROGRESS_STEPS)
            bar.setValue(int(round(max(0.0, min(1.0, fraction)) * PROGRESS_STEPS)))
        if self.request_progress_label.text() != text:
            self.request_progress_label.setText(text)
        self.request_cancel_button.setEnabled(can_cancel)


_END_WORDS = {
    Phase.DONE: "done",
    Phase.FAILED: "failed",
    Phase.CANCELLED: "cancelled",
}
