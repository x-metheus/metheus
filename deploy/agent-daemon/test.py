"""Exercise the built image through Docker and the paired desktop protocol."""

import http.client
import json
import pathlib
import ssl
import subprocess
import sys
import tempfile
import time
import uuid

import test_screens


def docker(*args):
    return subprocess.check_output(["docker", *args], text=True).strip()


# This fixture runs on container loopback and receives only a synthetic credential.
PROVIDER = '''
from http.server import HTTPServer, BaseHTTPRequestHandler
import json

class Handler(BaseHTTPRequestHandler):
    def do_POST(self):
        assert self.path == "/v1/chat/completions"
        assert self.headers["Authorization"] == "Bearer fixture-provider-key"
        request = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert request["messages"][-1]["content"] == "Hello fixture"
        self.send_response(200)
        self.send_header("Content-Type", "text/event-stream")
        self.end_headers()
        for delta, finish in [({"role":"assistant", "content":"Hello desktop"}, None), ({}, "stop")]:
            frame = {"id":"chatcmpl-fixture", "object":"chat.completion.chunk", "created":1,
                     "model":request["model"], "choices":[{"index":0, "delta":delta, "finish_reason":finish}]}
            self.wfile.write(("data: " + json.dumps(frame) + "\\n\\n").encode())
        self.wfile.write(b"data: [DONE]\\n\\n")

server = HTTPServer(("127.0.0.1", 5800), Handler)
print("ready", flush=True)
server.handle_request()
'''


DESKTOP_CHECK = '''
from http.client import HTTPConnection
import os
import socket

assert os.geteuid() == 12001
with socket.socket(socket.AF_UNIX) as peer:
    try:
        peer.connect('/home/daemon/bot-computer.sock')
        raise AssertionError('Desktop could connect to Bot Computer control')
    except PermissionError:
        pass
for path in ("/home/daemon/.metheus/settings-token", "/home/daemon/.metheus/metheus.sqlite3",
             "/home/daemon/.config/metheus/vault.key", "/home/daemon/tls/server.pem", "/proc/1/environ"):
    try:
        with open(path, "rb"):
            raise AssertionError("Desktop could open " + path)
    except PermissionError:
        pass

for method, path, status in [
    ("GET", "/health", 200), ("GET", "/bots", 401), ("GET", "/api/devices/paired", 401),
    ("POST", "/api/pairing/codes", 401), ("POST", "/api/credential-vault/clear-secret-values", 401),
    ("POST", "/internal/shutdown", 404), ("POST", "/update/install", 401),
]:
    client = HTTPConnection("127.0.0.1", 8765, timeout=5)
    client.request(method, path, headers={"x-metheus-desktop-https-ingress": "untrusted"})
    assert client.getresponse().status == status, path
    client.close()
'''


def exercise(image, replacement, directory):
    name = f"metheus394-{uuid.uuid4().hex[:12]}"
    cert = directory / "cert.pem"
    key = directory / "key.pem"
    subprocess.run([
        "openssl", "req", "-x509", "-newkey", "rsa:2048",
        "-nodes", "-days", "1", "-subj", "/CN=localhost", "-addext", "subjectAltName=IP:127.0.0.1",
        "-keyout", key, "-out", cert,
    ], check=True, stderr=subprocess.DEVNULL)
    # The mount is private under both the test temp directory and the daemon home.
    mount = directory / "tls"
    mount.mkdir(mode=0o755)
    pem = mount / "server.pem"
    pem.write_bytes(cert.read_bytes() + key.read_bytes())
    pem.chmod(0o444)
    tls = ssl.create_default_context(cafile=str(cert))
    volumes = [name + "-home", name + "-vault", name + "-desktop"]
    args = ["--name", name, "--cap-drop=ALL", "--security-opt=no-new-privileges",
            "-v", volumes[0] + ":/home/daemon/.metheus",
            "-v", volumes[1] + ":/home/daemon/.config/metheus",
            "-p", "127.0.0.1::8443", "-v", f"{mount}:/home/daemon/tls:ro",
            "-e", "OPENAI_BASE_URL=http://127.0.0.1:5800/v1"]
    graphical = [*args, "--user=0:0", "--cap-add=SETUID", "--cap-add=SETGID",
                 "-v", volumes[2] + ":/home/desktop"]

    def request(path, status=200, *, method="GET", body=None, token=None, protocol=None, stream=None):
        port = int(docker("port", name, "8443/tcp").split(":")[-1])
        conn = http.client.HTTPSConnection("127.0.0.1", port, context=tls, timeout=10)
        try:
            headers = {"Content-Type": "application/json"}
            if token:
                headers["Authorization"] = "Bearer " + token
                headers["X-Metheus-Protocol-Version"] = str(protocol or health["protocolVersion"])
            conn.request(method, path, json.dumps(body) if body else None, headers)
            response = conn.getresponse()
            assert response.status == status, (path, response.status)
            if response.getheader("Content-Type") == "text/event-stream":
                return stream(response) if stream else response.read().decode()
            if status not in (202, 204, 404):
                return json.load(response)
        finally:
            conn.close()

    def ready():
        deadline = time.monotonic() + 45
        while True:
            try:
                return request("/health")
            except (OSError, http.client.RemoteDisconnected):
                if time.monotonic() >= deadline or docker("inspect", "-f", "{{.State.Running}}", name) != "true":
                    raise
                time.sleep(0.2)

    def verify_health(health):
        assert set(health) == {"service", "instanceId", "protocolVersion"}
        assert health["service"] == "metheus-agent-daemon"
        assert str(uuid.UUID(health["instanceId"])) == health["instanceId"]
        assert health["protocolVersion"] >= 10

    try:
        docker("run", "--pull=never", "-d", *args, image)
        health = ready()
        verify_health(health)
        assert request("/bots", 401)["code"] == "device_pairing_required"
        print("Verified HTTPS, health and required authentication")
        for path in ("/api/devices/paired", "/json/version"):
            request(path, 404)
        for path in ("/api/pairing/codes", "/internal/shutdown", "/update/install",
                     "/api/credential-vault/clear-secret-values"):
            request(path, 404, method="POST")
        code = docker("exec", name, "pair-device", "Fixture desktop")
        exchange = "/api/pairing/exchange"
        paired = request(exchange, method="POST", body={"code": code})
        token = paired["token"]
        request(exchange, 401, method="POST", body={"code": code})
        assert request("/update", token=token)["state"]["reason"] == "self_update_disabled"
        print("Verified one-time pairing and image-managed updates")
        request("/settings", method="PUT", token=token, body={
            "provider": "openai", "model": "gpt-4.1-mini", "apiKey": "fixture-provider-key",
        })
        bot = request("/bots", 201, method="POST", token=token, body={"name": "Fixture"})
        path = f"/bots/{bot['id']}"

        def chat():
            provider = subprocess.Popen(["docker", "exec", "-u", "desktop", name, "python3", "-I", "-c", PROVIDER],
                                        stdout=subprocess.PIPE, text=True)
            assert provider.stdout.readline().strip() == "ready"
            events = request(path + "/messages", method="POST", body={"text": "Hello fixture"}, token=token)
            assert provider.wait(timeout=10) == 0
            assert "event: fragment" in events and "event: committed" in events

        def control():
            route = path + "/computer/control"

            def exercise_control(events):
                def expect(status):
                    deadline = time.monotonic() + 10
                    while time.monotonic() < deadline:
                        line = events.readline()
                        assert line, "Control stream disconnected"
                        if line.startswith(b"data:"):
                            state = json.loads(line[5:])
                            if state["status"] == status:
                                return state
                            assert state["status"] in ("stopping", "handing_back"), state
                    raise AssertionError("Control transition timed out")

                def change(state, action, **fields):
                    body = dict(connection=state["connection"], revision=state["revision"], action=action, **fields)
                    request(route, 204 if action == "input" else 202, method="POST", token=token, body=body)

                change(expect("running"), "takeover")
                controlled = expect("controlled")
                assert request(path + "/capabilities", token=token) == {"botComputer": "paused"}
                assert request(path + "/computer/thumbnail", token=token) == {"botComputer": "paused"}
                change(controlled, "input", text="echo paired > checked")
                change(controlled, "handback")
                expect("running")

            request(route, token=token, stream=exercise_control)

        # The Bot Card release also speaks protocol 10 but predates the
        # capabilities route. Exercise the missing executor on the candidate.
        initial = health
        if image != replacement:
            docker("stop", "-t", "30", name)
            docker("rm", name)
            docker("run", "--pull=never", "-d", *args, replacement)
            health = ready()
            verify_health(health)
            assert health["instanceId"] == initial["instanceId"]
        assert health["protocolVersion"] >= 11
        assert request(path, token=token, protocol=10)["bot"]["id"] == bot["id"]
        assert request(path + "/capabilities", token=token) == {"botComputer": "temporarily_unavailable"}
        docker("stop", "-t", "30", name)
        docker("rm", name)
        docker("run", "--pull=never", "-d", *graphical, replacement)
        health = ready()
        verify_health(health)
        assert health["instanceId"] == initial["instanceId"]
        assert request(path + "/capabilities", token=token) == {"botComputer": "available", "screen": "idle"}
        other = request("/bots", 201, method="POST", token=token, body={"name": "Other"})
        def screen(identifier, operation):
            return request(f"/bots/{identifier}/computer/{operation}", token=token,
                           method="POST" if operation == "open" else "GET")

        def watch(identifier, sample):
            return request(f"/bots/{identifier}/computer/watch", token=token, stream=sample)

        test_screens.exercise(name, bot["id"], other["id"], chat, control, screen, watch)

        def verify_conversation():
            items = request(path, token=token)["items"]
            assert [item["message"]["text"] for item in items if item["kind"] == "message"] == [
                "Hello fixture", "Hello desktop",
            ]

        verify_conversation()
        print("Verified streaming reply and conversation after client disconnect")
        vault = "/settings/credential-vault"
        saved = request(vault, 201, method="POST", token=token, body={
            "kind": "custom", "name": "Synthetic",
            "fields": [{"name": "sample", "label": "Sample", "value": "fixture-vault-secret"}],
        })
        assert saved["fields"][0]["hasValue"]
        key_path = "/home/daemon/.config/metheus/vault.key"
        fingerprint = docker("exec", "-u", "metheus", name, "sha256sum", key_path)
        assert docker("exec", name, "awk", "/^Uid:/ {print $2, $3, $4}", "/proc/1/status") == "12000 12000 12000"
        docker("exec", "-u", "desktop", name, "env", "-i", "HOME=/home/desktop", "PATH=/usr/bin:/bin",
               "python3", "-I", "-c", DESKTOP_CHECK)
        print("Verified desktop cannot read daemon secrets or invoke privileged controls")
        duplicate = subprocess.run([
            "docker", "exec", "-u", "metheus", name, "metheus-agent-daemon",
        ], timeout=20, capture_output=True, text=True)
        assert duplicate.returncode != 0 and "daemon_already_running" in duplicate.stderr

        def verify_restored():
            current = ready()
            verify_health(current)
            assert current["instanceId"] == health["instanceId"]
            verify_conversation()
            assert current["protocolVersion"] == health["protocolVersion"]
            assert request(path + "/capabilities", token=token) == {
                "botComputer": "available", "screen": "idle",
            }
            assert request(vault, token=token) == [saved]
            assert docker("exec", "-u", "metheus", name, "sha256sum", key_path) == fingerprint
            assert docker("exec", "-u", "desktop", name, "cat", "/home/desktop/readB") == "alpha"

        docker("restart", "-t", "30", name)
        verify_restored()
        docker("stop", "-t", "30", name)
        docker("rm", name)
        docker("run", "--pull=never", "-d", *graphical, replacement)
        verify_restored()
        print("Verified single writer, restart and replacement with retained identity, pairing and Vault key")
    finally:
        docker("rm", "-f", "-v", name)
        docker("volume", "rm", *volumes)


if __name__ == "__main__":
    if len(sys.argv) not in (2, 3) or not __debug__:
        sys.exit("Usage: python3 test.py IMAGE [REPLACEMENT]")
    for image in sys.argv[1:]:
        docker("image", "inspect", "-f", "{{.Id}}", image)
    with tempfile.TemporaryDirectory(prefix="metheus394-") as tmp:
        exercise(sys.argv[1], sys.argv[-1], pathlib.Path(tmp))
