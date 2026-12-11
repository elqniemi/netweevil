"""Tests of the local feed proxy; they make no request outside this computer."""

import http.client
import json
import threading
import unittest
from http.server import ThreadingHTTPServer

import feed_proxy


class FeedProxyTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        feed_proxy.Handler.origins = {"https://app.example"}
        cls.server = ThreadingHTTPServer(("127.0.0.1", 0), feed_proxy.Handler)
        cls.thread = threading.Thread(target=cls.server.serve_forever, daemon=True)
        cls.thread.start()

    @classmethod
    def tearDownClass(cls) -> None:
        cls.server.shutdown()
        cls.server.server_close()

    def ask(self, origin: str, url: str) -> tuple[int, str, str | None]:
        connection = http.client.HTTPConnection("127.0.0.1", self.server.server_address[1], timeout=10)
        headers = {"X-Netweevil-Url": url, "X-Netweevil-Headers": json.dumps({"X-Key": "secret"})}
        if origin:
            headers["Origin"] = origin
        connection.request("GET", "/fetch", headers=headers)
        answer = connection.getresponse()
        body = answer.read().decode()
        connection.close()
        return answer.status, body, answer.getheader("Access-Control-Allow-Origin")

    def test_local_addresses_are_not_public(self) -> None:
        self.assertFalse(feed_proxy.is_public("127.0.0.1", 80))
        self.assertFalse(feed_proxy.is_public("10.0.0.1", 80))
        self.assertFalse(feed_proxy.is_public("::1", 80))

    def test_pages_on_localhost_are_allowed(self) -> None:
        self.assertTrue(feed_proxy.local_origin("http://localhost:5173"))
        self.assertTrue(feed_proxy.local_origin("http://127.0.0.1:4000"))
        self.assertFalse(feed_proxy.local_origin("https://localhost.evil.example"))

    def test_other_origins_are_refused(self) -> None:
        status, _, allowed = self.ask("https://other.example", "https://example.org/feed.zip")
        self.assertEqual(status, 403)
        self.assertIsNone(allowed)
        status, _, _ = self.ask("", "https://example.org/feed.zip")
        self.assertEqual(status, 403)

    def test_requests_to_this_computer_are_refused(self) -> None:
        status, body, allowed = self.ask("https://app.example", "http://127.0.0.1:1/feed.zip")
        self.assertEqual(status, 403)
        self.assertEqual(allowed, "https://app.example")
        self.assertNotIn("secret", body)
        status, _, _ = self.ask("https://app.example", "file:///etc/passwd")
        self.assertEqual(status, 400)


if __name__ == "__main__":
    unittest.main()
