"""Tests of the local feed proxy; they make no request outside this computer."""

import http.client
import json
import socket
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from unittest import mock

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

    def test_connects_to_the_checked_address(self) -> None:
        # The host resolves once to a public address; a second lookup would
        # give this computer. The connection must use the checked address
        # and keep the host name in the Host header.
        seen: list[str] = []

        class Upstream(BaseHTTPRequestHandler):
            def do_GET(self) -> None:  # noqa: N802
                seen.append(self.headers.get("Host", ""))
                self.send_response(200)
                self.send_header("Content-Length", "2")
                self.end_headers()
                self.wfile.write(b"ok")

            def log_message(self, *args) -> None:
                pass

        upstream = ThreadingHTTPServer(("127.0.0.1", 0), Upstream)
        threading.Thread(target=upstream.serve_forever, daemon=True).start()
        port = upstream.server_address[1]
        public = [(socket.AF_INET, socket.SOCK_STREAM, 6, "", ("93.184.216.34", port))]
        local = [(socket.AF_INET, socket.SOCK_STREAM, 6, "", ("127.0.0.1", port))]
        lookups = iter([public, local, local])
        connected: list[tuple] = []

        def create_connection(address, timeout=None, *args, **kwargs):
            connected.append(address)
            # Stand in for the public server: reach the local one.
            return real_create_connection(("127.0.0.1", address[1]), timeout)

        real_create_connection = socket.create_connection
        try:
            with mock.patch.object(feed_proxy.socket, "getaddrinfo", lambda *a, **k: next(lookups)), mock.patch.object(feed_proxy.socket, "create_connection", create_connection):
                addresses = feed_proxy.public_addresses("feeds.example", port)
                self.assertEqual(addresses, ["93.184.216.34"])
                connection = feed_proxy.PinnedHTTPConnection("feeds.example", port, addresses, 10)
                connection.request("GET", "/feed.zip")
                answer = connection.getresponse()
                self.assertEqual(answer.read(), b"ok")
                connection.close()
        finally:
            upstream.shutdown()
            upstream.server_close()
        self.assertEqual(connected, [("93.184.216.34", port)])
        self.assertEqual(seen, [f"feeds.example:{port}"])


if __name__ == "__main__":
    unittest.main()
