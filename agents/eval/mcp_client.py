#!/usr/bin/env python3
"""A small MCP client for tests and evaluations. Standard library only.

It speaks MCP revision 2026-07-28 (stateless requests with `_meta`) or the
`initialize` handshake of revision 2025-11-25, over stdio (it starts the
server command) or over Streamable HTTP. Every exchange is recorded with its
size, so a script can report round trips and approximate token counts.
"""

import json
import subprocess
import threading
import time
import urllib.error
import urllib.request

MODERN = "2026-07-28"
LEGACY = "2025-11-25"
CLIENT_INFO = {"name": "netweevil-eval-client", "version": "1"}


def approx_tokens(text):
    """About 4 characters per token for English text and JSON."""
    return (len(text) + 3) // 4


class McpError(Exception):
    def __init__(self, error):
        super().__init__(f"{error.get('code')}: {error.get('message')}")
        self.error = error


class Exchange:
    """One request with its response and the notifications in between."""

    def __init__(self, request, response, notifications, seconds):
        self.request = request
        self.response = response
        self.notifications = notifications
        self.seconds = seconds
        self.request_chars = len(json.dumps(request, separators=(",", ":")))
        self.response_chars = len(json.dumps(response, separators=(",", ":")))


class _Base:
    def __init__(self, revision):
        self.revision = revision
        self.exchanges = []
        self._next_id = 0
        self.server_info = None
        self.instructions = None

    def _envelope(self, method, params, progress):
        self._next_id += 1
        params = dict(params or {})
        meta = dict(params.get("_meta") or {})
        if self.revision == MODERN:
            meta["io.modelcontextprotocol/protocolVersion"] = MODERN
            meta["io.modelcontextprotocol/clientCapabilities"] = {}
            meta["io.modelcontextprotocol/clientInfo"] = CLIENT_INFO
        if progress:
            meta["progressToken"] = f"progress-{self._next_id}"
        if meta:
            params["_meta"] = meta
        return {"jsonrpc": "2.0", "id": self._next_id, "method": method, "params": params}

    def request(self, method, params=None, progress=False):
        message = self._envelope(method, params, progress)
        started = time.monotonic()
        response, notifications = self._roundtrip(message)
        exchange = Exchange(message, response, notifications, time.monotonic() - started)
        self.exchanges.append(exchange)
        if "error" in response:
            raise McpError(response["error"])
        return response["result"]

    def start(self):
        """Handshake: `server/discover` (modern) or `initialize` (legacy)."""
        if self.revision == MODERN:
            result = self.request("server/discover")
            self.instructions = result.get("instructions")
            return result
        result = self.request(
            "initialize",
            {"protocolVersion": self.revision, "capabilities": {}, "clientInfo": CLIENT_INFO},
        )
        self.server_info = result.get("serverInfo")
        self.instructions = result.get("instructions")
        self.notify("notifications/initialized")
        return result

    def list_tools(self):
        return self.request("tools/list")["tools"]

    def call_tool(self, name, arguments=None, progress=False):
        """Returns the CallToolResult (also when `isError` is true)."""
        return self.request("tools/call", {"name": name, "arguments": arguments or {}}, progress)


class StdioClient(_Base):
    def __init__(self, command, revision=MODERN, cwd=None, env=None):
        super().__init__(revision)
        self.process = subprocess.Popen(
            command, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
            cwd=cwd, env=env, text=True, bufsize=1,
        )
        self.stderr_lines = []
        threading.Thread(target=self._drain_stderr, daemon=True).start()

    def _drain_stderr(self):
        for line in self.process.stderr:
            self.stderr_lines.append(line.rstrip("\n"))

    def send_raw(self, text):
        self.process.stdin.write(text + "\n")
        self.process.stdin.flush()

    def read_message(self):
        line = self.process.stdout.readline()
        if not line:
            raise EOFError("the server closed stdout; stderr: " + "\n".join(self.stderr_lines[-5:]))
        return json.loads(line)

    def notify(self, method, params=None):
        self.send_raw(json.dumps({"jsonrpc": "2.0", "method": method, "params": params or {}}))

    def _roundtrip(self, message):
        self.send_raw(json.dumps(message))
        notifications = []
        while True:
            reply = self.read_message()
            if reply.get("id") == message["id"] and ("result" in reply or "error" in reply):
                return reply, notifications
            notifications.append(reply)

    def close(self):
        try:
            self.process.stdin.close()
            self.process.wait(timeout=40)
        except Exception:
            self.process.kill()


class HttpClient(_Base):
    def __init__(self, url, revision=MODERN, token=None, headers=None):
        super().__init__(revision)
        self.url = url
        self.token = token
        self.extra_headers = headers or {}

    def headers_for(self, message):
        headers = {"Content-Type": "application/json", "Accept": "application/json, text/event-stream"}
        if self.revision == MODERN:
            headers["MCP-Protocol-Version"] = MODERN
            headers["Mcp-Method"] = message["method"]
            params = message.get("params") or {}
            if message["method"] in ("tools/call", "prompts/get"):
                headers["Mcp-Name"] = params.get("name", "")
            if message["method"] == "resources/read":
                headers["Mcp-Name"] = params.get("uri", "")
        elif message.get("method") != "initialize":
            headers["MCP-Protocol-Version"] = self.revision
        if self.token:
            headers["Authorization"] = f"Bearer {self.token}"
        headers.update(self.extra_headers)
        return headers

    def post_raw(self, body, headers):
        """Returns (status, headers, body text). Does not raise on HTTP errors."""
        data = body if isinstance(body, bytes) else body.encode()
        request = urllib.request.Request(self.url, data=data, headers=headers, method="POST")
        try:
            with urllib.request.urlopen(request, timeout=3700) as response:
                return response.status, dict(response.headers), response.read().decode()
        except urllib.error.HTTPError as error:
            return error.code, dict(error.headers), error.read().decode()

    def notify(self, method, params=None):
        message = {"jsonrpc": "2.0", "method": method, "params": params or {}}
        self.post_raw(json.dumps(message), self.headers_for(message))

    def _roundtrip(self, message):
        status, headers, text = self.post_raw(json.dumps(message), self.headers_for(message))
        content_type = headers.get("Content-Type", headers.get("content-type", ""))
        if "text/event-stream" in content_type:
            notifications, response = [], None
            for block in text.replace("\r\n", "\n").split("\n\n"):
                data = "\n".join(line[5:].lstrip() for line in block.split("\n") if line.startswith("data:"))
                if not data:
                    continue
                event = json.loads(data)
                if event.get("id") == message["id"] and ("result" in event or "error" in event):
                    response = event
                else:
                    notifications.append(event)
            if response is None:
                raise EOFError("the event stream ended without a response")
            return response, notifications
        try:
            return json.loads(text), []
        except json.JSONDecodeError:
            return {"error": {"code": status, "message": text[:300]}}, []

    def close(self):
        pass
