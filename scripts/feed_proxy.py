#!/usr/bin/env python3
"""A feed proxy that you run on your own computer for the NetWeevil browser app.

Many servers of transit publishers do not allow requests from other web
pages (they send no CORS headers), so the browser app cannot download their
feeds or read their live data. This proxy makes those requests for the page:

    python3 scripts/feed_proxy.py --origin https://your-host.example

Then enter http://127.0.0.1:8737 as the local feed proxy in the app (Feeds and
sets, in the transit feeds panel). The proxy:

- listens on 127.0.0.1 only, and answers only pages of the origins you give
  (pages on localhost always);
- forwards a request only to a public address, never to this computer or
  the local network, and does not follow redirects (the app follows them
  with its own rules, which keep a key on its host);
- sends the request headers that the page gives, which can hold your key for
  that publisher, and adds User-Agent netweevil-feed-proxy;
- keeps nothing and logs only the host and the status, never an address or a
  header.

It needs only the Python standard library.
"""

from __future__ import annotations

import argparse
import http.client
import ipaddress
import json
import socket
import ssl
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import urlsplit

USER_AGENT = "netweevil-feed-proxy (+https://github.com/elqniemi/netweevil)"
TIMEOUT_S = 60
CHUNK = 1 << 16
# Headers of the answer that the page may read.
PASSED = ["etag", "last-modified", "retry-after", "content-range", "location", "content-type", "content-length"]
# Headers that the page may not choose.
REFUSED_HEADERS = {"host", "connection", "content-length", "transfer-encoding", "user-agent", "cookie", "proxy-authorization"}


def public_addresses(host: str, port: int) -> list[str]:
    """The addresses of the host, resolved once; empty unless every one is public.

    The proxy connects to one of these addresses and does not resolve the
    host again, so a DNS answer that changes after the check cannot lead it
    to a local address.
    """
    try:
        infos = socket.getaddrinfo(host, port, proto=socket.IPPROTO_TCP)
    except (socket.gaierror, UnicodeError):
        return []
    addresses: list[str] = []
    for info in infos:
        address = ipaddress.ip_address(info[4][0].split("%")[0])
        if not address.is_global:
            return []
        if str(address) not in addresses:
            addresses.append(str(address))
    return addresses


def is_public(host: str, port: int) -> bool:
    """Every address of the host is public."""
    return bool(public_addresses(host, port))


def connect_to(addresses: list[str], port: int, timeout: float) -> socket.socket:
    """A connection to the first of the checked addresses that answers."""
    last: OSError | None = None
    for address in addresses:
        try:
            return socket.create_connection((address, port), timeout)
        except OSError as error:
            last = error
    raise last or OSError("no address")


class PinnedHTTPConnection(http.client.HTTPConnection):
    """Connects to checked addresses; the host name stays in the Host header."""

    def __init__(self, host: str, port: int, addresses: list[str], timeout: float) -> None:
        super().__init__(host, port, timeout=timeout)
        self.addresses = addresses

    def connect(self) -> None:
        self.sock = connect_to(self.addresses, self.port, self.timeout)


class PinnedHTTPSConnection(http.client.HTTPSConnection):
    """As `PinnedHTTPConnection`; TLS checks the certificate for the host name."""

    def __init__(self, host: str, port: int, addresses: list[str], timeout: float) -> None:
        context = ssl.create_default_context()
        super().__init__(host, port, timeout=timeout, context=context)
        self.addresses = addresses
        self.tls = context

    def connect(self) -> None:
        sock = connect_to(self.addresses, self.port, self.timeout)
        self.sock = self.tls.wrap_socket(sock, server_hostname=self.host)


def local_origin(origin: str) -> bool:
    parts = urlsplit(origin)
    return parts.scheme in ("http", "https") and parts.hostname in ("localhost", "127.0.0.1", "::1")


class Handler(BaseHTTPRequestHandler):
    server_version = "netweevil-feed-proxy"
    origins: set[str] = set()

    def log_message(self, format: str, *args) -> None:  # noqa: A002
        # The default line has the path; nothing here holds a key, but keep it short.
        pass

    def allowed_origin(self) -> str | None:
        origin = self.headers.get("Origin", "")
        if origin and (origin in self.origins or local_origin(origin)):
            return origin
        return None

    def cors(self, origin: str) -> None:
        self.send_header("Access-Control-Allow-Origin", origin)
        self.send_header("Vary", "Origin")
        self.send_header("Access-Control-Allow-Headers", "X-Netweevil-Url, X-Netweevil-Headers, X-Netweevil-Head")
        self.send_header("Access-Control-Allow-Methods", "GET")
        self.send_header("Access-Control-Allow-Private-Network", "true")
        self.send_header("Access-Control-Expose-Headers", ", ".join(f"X-Netweevil-{name}" for name in ["Status", *PASSED]))
        self.send_header("Cache-Control", "no-store")

    def refuse(self, status: int, text: str, origin: str | None) -> None:
        body = text.encode()
        self.send_response(status)
        if origin:
            self.cors(origin)
        self.send_header("Content-Type", "text/plain; charset=utf-8")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_OPTIONS(self) -> None:  # noqa: N802
        origin = self.allowed_origin()
        if not origin:
            self.refuse(403, "this page's origin is not allowed; start the proxy with --origin", None)
            return
        self.send_response(204)
        self.cors(origin)
        self.send_header("Access-Control-Max-Age", "600")
        self.end_headers()

    def do_GET(self) -> None:  # noqa: N802
        origin = self.allowed_origin()
        if not origin:
            self.refuse(403, "this page's origin is not allowed; start the proxy with --origin", None)
            return
        if urlsplit(self.path).path != "/fetch":
            self.refuse(404, "use /fetch", origin)
            return
        url = self.headers.get("X-Netweevil-Url", "")
        parts = urlsplit(url)
        if parts.scheme not in ("http", "https") or not parts.hostname:
            self.refuse(400, "not an http(s) address", origin)
            return
        port = parts.port or (443 if parts.scheme == "https" else 80)
        addresses = public_addresses(parts.hostname, port)
        if not addresses:
            self.refuse(403, f"{parts.hostname} is not a public address", origin)
            return
        try:
            given = json.loads(self.headers.get("X-Netweevil-Headers", "{}"))
            headers = {str(name): str(value) for name, value in given.items() if str(name).lower() not in REFUSED_HEADERS}
        except (ValueError, AttributeError):
            self.refuse(400, "X-Netweevil-Headers is not a JSON object", origin)
            return
        headers["User-Agent"] = USER_AGENT
        headers["Accept-Encoding"] = "identity"
        method = "HEAD" if self.headers.get("X-Netweevil-Head") == "1" else "GET"
        target = parts.path or "/"
        if parts.query:
            target += "?" + parts.query
        pinned = PinnedHTTPSConnection if parts.scheme == "https" else PinnedHTTPConnection
        connection = pinned(parts.hostname, port, addresses, TIMEOUT_S)
        try:
            connection.request(method, target, headers=headers)
            answer = connection.getresponse()
        except (OSError, http.client.HTTPException) as error:
            print(f"{parts.hostname}: no answer ({type(error).__name__})", file=sys.stderr)
            self.refuse(502, f"{parts.hostname} did not answer", origin)
            return
        print(f"{parts.hostname}: HTTP {answer.status}", file=sys.stderr)
        self.send_response(200)
        self.cors(origin)
        self.send_header("X-Netweevil-Status", str(answer.status))
        for name in PASSED:
            value = answer.getheader(name)
            if value is not None:
                self.send_header(f"X-Netweevil-{name}", value)
        self.send_header("Content-Type", "application/octet-stream")
        # HTTP/1.0: the body ends when the connection closes.
        self.end_headers()
        try:
            while method == "GET":
                chunk = answer.read(CHUNK)
                if not chunk:
                    break
                self.wfile.write(chunk)
        except OSError:
            pass
        finally:
            connection.close()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    parser.add_argument("--port", type=int, default=8737)
    parser.add_argument("--origin", action="append", default=[], help="origin of the page that may use the proxy, such as https://your-host.example; can repeat")
    arguments = parser.parse_args()
    Handler.origins = {origin.rstrip("/") for origin in arguments.origin}
    server = ThreadingHTTPServer(("127.0.0.1", arguments.port), Handler)
    print(f"feed proxy on http://127.0.0.1:{arguments.port} for {', '.join(sorted(Handler.origins)) or 'pages on localhost'}", file=sys.stderr)
    try:
        server.serve_forever()
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
