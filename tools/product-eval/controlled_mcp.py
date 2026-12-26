"""Authenticated, single-trial MCP tools for the private loopback network."""

from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, HTTPServer
import json
import secrets
import threading

from confined import require
from evidence import digest


class ToolError(Exception):
    """Intentional synthetic failure returned to the Bot as an MCP tool error."""


class _Peer(HTTPServer):
    def __init__(self, tools, invoke, record):
        self.tools = tools
        self.invoke = invoke
        self.record = record
        self.credential = secrets.token_hex(32)
        self.starts = self.lists = self.calls = 0
        super().__init__(("127.0.0.1", 0), _Handler)

    def register(self, api, base, key, *, permission="always_allow", account="Warehouse A"):
        draft = {"name": "Fixture inventory", "description": "Controlled MCP",
                 "endpoint": f"http://127.0.0.1:{self.server_port}/mcp", "account": account,
                 "permission": permission, "authentication": "bearer", "credential": self.credential}
        with api.post(base + "/settings/mcp", draft, key) as response:
            return json.load(response)["id"]

    def respond(self, method, params):
        if method == "server/discover":
            self.starts += 1
            return {"resultType": "complete", "supportedVersions": ["2026-07-28"],
                    "capabilities": {"tools": {}}, "ttlMs": 0, "cacheScope": "private"}
        if method == "tools/list":
            self.lists += 1
            self.record("process", "peer_list", schemas={t["name"]: digest(t["inputSchema"]) for t in self.tools})
            return {"resultType": "complete", "tools": self.tools, "ttlMs": 0, "cacheScope": "private"}
        if method != "tools/call":
            raise ValueError("unexpected method")
        self.calls += 1
        name = params["name"]
        arguments = params.get("arguments", {})
        try:
            if name not in {t["name"] for t in self.tools}:
                raise ToolError("Unknown fixture tool")
            text = self.invoke(name, arguments)
            error = False
        except ToolError as failure:
            text, error = str(failure), True
        self.record("effects", "peer_call", tool=name, arguments_sha256=digest(arguments),
                    result_sha256=digest(text), error=error)
        return {"resultType": "complete", "content": [{"type": "text", "text": text}], "isError": error}


class _Handler(BaseHTTPRequestHandler):
    timeout = 3

    def log_message(self, *_):
        pass

    def do_POST(self):
        if self.path != "/mcp" or self.headers.get("Authorization") != "Bearer " + self.server.credential:
            self.send_error(401)
            return
        length = int(self.headers["Content-Length"])
        if not 0 < length <= 1024 * 1024:
            self.send_error(413)
            return
        body = json.loads(self.rfile.read(length))
        result = self.server.respond(body["method"], body.get("params", {}))
        data = json.dumps({"jsonrpc": "2.0", "id": body["id"], "result": result}).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


@contextmanager
def peer(tools, invoke, record):
    """Serve only reviewed synthetic tools. Snapshot counters after the last request."""
    require("controlled-mcp", record)
    server = _Peer(tools, invoke, record)
    thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
    thread.start()
    try:
        yield server
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=5)
        server.credential = None
        record("effects", "peer_totals", starts=server.starts, lists=server.lists, calls=server.calls)
        record("cleanup", "peer", verified=not thread.is_alive() and server.fileno() == -1)
