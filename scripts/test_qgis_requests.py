"""Messages of failed QGIS plugin requests (no QGIS needed)."""

import importlib.util
import socket
import unittest
import urllib.error
from pathlib import Path

MODULE = Path(__file__).resolve().parents[1] / "qgis_plugin" / "netweevil_qgis" / "request_errors.py"
spec = importlib.util.spec_from_file_location("request_errors", MODULE)
errors = importlib.util.module_from_spec(spec)
spec.loader.exec_module(errors)


class RequestErrorMessage(unittest.TestCase):
    def test_a_read_or_connect_timeout_names_the_setting(self):
        for exc in [
            socket.timeout("timed out"),
            TimeoutError("timed out"),
            urllib.error.URLError(socket.timeout("timed out")),
            urllib.error.URLError(TimeoutError("timed out")),
        ]:
            with self.subTest(exc=repr(exc)):
                self.assertTrue(errors.is_timeout(exc))
                message = errors.request_error_message(exc, 30.0)
                self.assertIn("no answer within 30 seconds", message)
                self.assertIn("'Timeout seconds' in the Settings tab", message)

    def test_a_fractional_timeout_keeps_its_fraction(self):
        message = errors.request_error_message(TimeoutError(), 2.5)
        self.assertIn("within 2.5 seconds", message)

    def test_other_failures_keep_their_text(self):
        for exc in [
            RuntimeError("unknown profile_id 'tram'"),
            urllib.error.URLError(ConnectionRefusedError(111, "Connection refused")),
            urllib.error.URLError("unknown url type"),
        ]:
            with self.subTest(exc=repr(exc)):
                self.assertFalse(errors.is_timeout(exc))
                self.assertEqual(
                    "API request failed: {}".format(exc),
                    errors.request_error_message(exc, 30.0),
                )


if __name__ == "__main__":
    unittest.main()
