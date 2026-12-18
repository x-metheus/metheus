"""A closed, synthetic Responses Provider. No configurable upstream or live mode."""

from contextlib import contextmanager, nullcontext
from functools import partial
from http.client import HTTPConnection, HTTPException
import json
import os
import socket
import threading
import time
from uuid import uuid4

from budget import Refused, WriterTimeout
from evidence import digest
from offline import serving
import recovery
from usage import measure_request
from workload import LIMITS, memory_fixture


# This peer defines one synthetic token as up to four wire bytes. Its fixed
# USD tariff is $1 per million input tokens and $4 per million output tokens.
def _tokens(data):
    return (len(data) + 3) // 4


def _charge(inputs, outputs):
    return 1000 * inputs + 4000 * outputs


@contextmanager
def _serve(workload, handle, lease=None):
    api = memory_fixture()
    workers = threading.Condition()
    active = {}

    class Provider(api.Provider):
        # ThreadingHTTPServer.shutdown only joins the listener. Hold the same
        # lease as the owner until each accepted connection actually finishes.
        def process_request(self, request, address):
            with workers:
                active[request] = os.dup(lease.fileno()) if lease else None
            super().process_request(request, address)

        def shutdown_request(self, request):
            try:
                super().shutdown_request(request)
            finally:
                with workers:
                    fd = active.pop(request, None)
                    if fd is not None:
                        os.close(fd)
                    workers.notify_all()

        def busy(self, timeout=0.025):
            with workers:
                return not workers.wait_for(lambda: not active, timeout=timeout)

    class Handler(api.CompletionHandler):
        def do_POST(self):
            if self.path != "/v1/responses" or self.headers.get("Transfer-Encoding"):
                self.send_error(403)
                return
            try:
                size = int(self.headers.get("Content-Length", "0"))
                if not 0 < size <= LIMITS["max_input_tokens"] * 4:
                    raise ValueError
                data = self.rfile.read(size)
                wire = json.loads(data)
                maximum = wire["max_output_tokens"]
                self.streaming = wire.get("stream", False)
                if (wire["model"] not in workload["advertised_model_metadata"]
                        or type(self.streaming) is not bool or not wire["input"]
                        or type(maximum) is not int or maximum < 1 or wire.get("background")
                        or any(tool["type"] != "function" for tool in wire.get("tools", []))):
                    raise Refused("unsupported request")
                request = api.responses_as_chat(wire)
                kind = api.kind_of(request["messages"])
            except (KeyError, TypeError, ValueError, AttributeError):
                self.send_error(403)
                return
            self.sent_headers = False
            try:
                handle(self, data, request, kind)
            except WriterTimeout:
                # Admission or cleanup could not acquire the writer. Preserve
                # any pending hold for recovery and never restart a response.
                if self.sent_headers:
                    self.close_connection = True
                else:
                    self.send_error(503)
            except Refused:
                self.send_error(403)
            except (HTTPException, OSError, ValueError):
                self.close_connection = True

    server = Provider(None, workload, "\x00")
    server.RequestHandlerClass = Handler
    try:
        with serving(server):
            yield server
    finally:
        with workers:
            if not workers.wait_for(lambda: not active, timeout=0.25):
                for connection in active:
                    _abort(connection)
                if not workers.wait_for(lambda: not active, timeout=0.25):
                    server.stopped = False


def _headers(handler):
    handler.send_response(200)
    handler.send_header("Content-Type", "text/event-stream" if handler.streaming else "application/json")


def _responses(response, streaming):
    """Expose completion and text observations before forwarding their original bytes."""
    if not streaming:
        body = response.read()
        if not body:
            raise HTTPException("missing peer response")
        result = json.loads(body)
        yield body, result if result["status"] == "completed" else None, False
        return
    for line in response:
        frame = json.loads(line[6:]) if line.startswith(b"data: ") else {}
        result = frame["response"] if frame.get("type") == "response.completed" else None
        yield line, result, frame.get("type") == "response.output_text.delta" and bool(frame.get("delta"))


def _workload(maximum):
    return {"model": "synthetic", "advertised_model_metadata": {
        "synthetic": dict(LIMITS, max_output_tokens=maximum)}}


class Direct:
    """Unmetered control for offline fidelity tests only."""

    observe_wire = None

    def serve(self, respond, record):
        def peer(handler, data, request, kind):
            if self.observe_wire:
                self.observe_wire(json.loads(data))
            usage = _reply(handler, data, request, kind, respond)
            record("process", "direct", usage=usage)

        return _serve(_workload(256), peer)


def validate_route(settings, recipient):
    """Shared preflight and per-send check for the sole supported synthetic route."""
    if (recipient["endpoint"] != "https://simulator.invalid/v1" or recipient["account"] != "synthetic"
            or settings["provider"] != "openai" or settings["api"] != "responses"
            or settings["model"] != "synthetic" or settings["snapshot"] != "synthetic-2026-01-01"
            or settings["pricing_fixture"] != "two_calls"):
        raise Refused("unsupported simulated route")


class Meter:
    """Own the private peer and the one Daemon-facing endpoint for a planned trial."""

    # Optional peer audit. Record arrival immediately, then fill in the scripted
    # output length on the same row if the peer produces a response.
    observe_peer = None

    def __init__(self, ledger, trial_id, *, seconds=5, role="main", fault=None, debug_until=None):
        if debug_until is not None and (type(debug_until) is not int or debug_until <= time.time()):
            raise Refused("debug retention requires a future Unix expiry")
        self.debug_until = debug_until
        if fault not in (None, "stall", "missing_usage", "drop"):
            raise Refused("unknown peer fault")
        self.fault = fault
        if role not in {"main", "grader", "tool", "user", "subagent", "recall", "setup"}:
            raise Refused("unsupported role")
        self.role = role
        self.ledger = ledger
        self.trial_id = trial_id
        self.seconds = seconds
        self.received_ids = []
        self._lock = threading.Lock()
        self._tickets = {}
        maximum = self._route(role)["output_tokens"]
        self.workload = _workload(maximum)
        self.observe_wire = None
        self.observe_memory = None

    def _route(self, role):
        settings, recipient = self.ledger.route(self.trial_id, role)
        validate_route(settings, recipient)
        return settings

    @contextmanager
    def serve(self, respond, record):
        def peer(handler, data, request, kind):
            with self._lock:
                ticket = self._tickets.pop(handler.headers.get("Authorization"), None)
            if not ticket:
                raise Refused("expected active single-use ticket")
            hold, done = ticket
            with self.ledger.dispatch(hold["attempt_id"]):
                if done.is_set() or time.monotonic_ns() >= hold["deadline_ns"]:
                    raise Refused("expired ticket")
                self.received_ids.append(hold["attempt_id"])
            arrival = None
            if self.observe_peer:
                arrival = dict(attempt_id=hold["attempt_id"], trial_id=self.trial_id, role=hold["role"],
                               input_bytes=len(data), output_bytes=None)
                self.observe_peer(arrival)
            if self.observe_wire:
                self.observe_wire(json.loads(data))
            observation = None
            if self.observe_memory:
                observation = self.observe_memory(json.loads(data), request, kind, hold["attempt_id"], hold["role"])
            try:
                _reply(handler, data, request, kind, respond, self.fault, done, hold["attempt_id"], arrival)
            except Exception:
                if observation is not None:
                    observation["provider_error"] = True
                raise
            finally:
                if observation is not None:
                    observation["finished"] = time.monotonic()

        admission = threading.Lock() if self.observe_memory else nullcontext()
        accepting = True

        @contextmanager
        def memory_process(command, env, observe):
            nonlocal accepting
            with start(command, env, observe) as child:
                with admission:
                    accepting = True
                yield child
                # A notebook turn can commit while a worker is still receiving its reply.
                # Close admission before normal stop or restart. In-flight dispatches keep
                # their original absolute deadlines and cancellation watchers.
                with admission:
                    accepting = False
                if provider.busy(timeout=self.seconds):
                    self.ledger.cancel("cleanup")
                    raise Refused("memory requests still active at Daemon stop")

        def forward(handler, data, request, kind):
            role = {"main": self.role, "observer": "observation", "reflector": "reflection"}[kind]
            self._route(role)
            inputs, outputs = _tokens(data), request["max_completion_tokens"]
            attempt = uuid4().hex
            with admission:
                if not accepting:
                    raise Refused("memory phase closed")
                hold = self.ledger.reserve(attempt, self.trial_id, role, spend_nanos=_charge(inputs, outputs),
                                           input_tokens=inputs, output_tokens=outputs, seconds=self.seconds,
                                           turns=int(role == "main"), tool_calls=int(role == "tool") + bool(request["tools"]),
                                           request_sha256=digest(json.loads(data)))
            phase = "continuation" if request["messages"][-1]["role"] == "tool" else "request"
            self._dispatch(handler, server.server_port, data, hold, record, phase, request["model"])

        started = time.monotonic_ns()
        first = len(self.received_ids)
        with self.ledger.session(self.trial_id) as (row, lease):
            provider = server = None
            try:
                with _serve(self.workload, peer, lease) as server, _serve(self.workload, forward, lease) as provider:
                    provider.home = self.ledger.directory / row["home"]
                    start = partial(recovery.daemon_process, self.ledger, row, lease)
                    provider.process_factory = memory_process if self.observe_memory else start
                    try:
                        yield provider
                    except KeyboardInterrupt:
                        self.ledger.cancel()
                        raise
                    finally:
                        if provider.busy() or server.busy():
                            self.ledger.cancel("cleanup")
            finally:
                if provider and server:
                    provider.stopped = provider.stopped and server.stopped
                    row["provider_stopped"] = provider.stopped
                    if self.debug_until is not None and self.debug_until > time.time():
                        row["debug"] = dict(expires_at=self.debug_until, received_ids=self.received_ids[first:],
                                            started_ns=started, ended_ns=time.monotonic_ns(), fault=self.fault)

    def _dispatch(self, handler, port, data, hold, record, phase, wire_model):
        attempt = hold["attempt_id"]
        ticket = "Bearer " + uuid4().hex
        receipt = dict(request_id=attempt, provider="openai", model="synthetic", usage=None)
        event = dict(attempt_id=attempt, trial_id=self.trial_id, role=hold["role"], receipt=receipt,
                     retry_of=hold["retry_of"], phase="retry" if hold["retry_of"] else phase,
                     dispatch_ns=None, first_frame_ns=None, returned_model=None)
        deadline = hold["deadline_ns"]
        done = threading.Event()
        timer = watcher = None
        canceled = threading.Event()

        def interrupt(sock):
            while not done.wait(0.025):
                if not self.ledger.active(self.trial_id):
                    canceled.set()
                    _abort(sock)
                    return

        status, outcome = "released", "disconnected"
        error_code = None
        client = HTTPConnection("127.0.0.1", port)
        try:
            client.timeout = _remaining(deadline)
            client.connect()
            # A socket timeout alone restarts on every read. Interrupt even a
            # busy stream at the absolute deadline committed by reserve().
            timer = threading.Timer(_remaining(deadline), _abort, (client.sock,))
            timer.start()
            watcher = threading.Thread(target=interrupt, args=(client.sock,), daemon=True)
            watcher.start()
            with self._lock:
                self._tickets[ticket] = hold, done
            with self.ledger.dispatch():
                _remaining(deadline)
                if hold["role"] == "main":
                    record("process", "dispatch", attempt_id=attempt)
                event["dispatch_ns"] = time.monotonic_ns()
                status = "unresolved"
                client.request("POST", "/v1/responses", data, {"Authorization": ticket, "Content-Type": "application/json"})
            with client.getresponse() as response:
                if response.status == 403:
                    outcome = "refused"
                if response.status != 200 or response.headers.get("X-Attempt-ID") != attempt:
                    raise HTTPException("invalid peer response")
                handler.connection.settimeout(_remaining(deadline))
                first_text = True
                for data, result, has_text in _responses(response, handler.streaming):
                    handler.connection.settimeout(_remaining(deadline))
                    if handler.streaming and data.startswith(b"data: ") and event["first_frame_ns"] is None:
                        event["first_frame_ns"] = time.monotonic_ns()
                    if first_text and has_text:
                        first_text = False
                        record("process", "provider_first_token", role=hold["role"], attempt_id=attempt)
                    if result is not None:
                        # A controlled metadata switch changes the advertised label only.
                        # The admitted and billed peer remains the same synthetic route.
                        if result["model"] != wire_model:
                            raise HTTPException("unexpected returned model")
                        event["returned_model"] = result["model"]
                        receipt["usage"] = result.get("usage")
                        bill = response.headers.get("X-Bill-Nanos")
                        if bill and receipt["usage"]:
                            receipt["bill"] = {"currency": "USD", "source": "simulated-peer", "nanos": int(bill)}
                            # Settle before the Daemon can start a continuation.
                            self.ledger.settle(attempt, receipt)
                            status = "settled"
                            _remaining(deadline)
                        outcome = "completed"
                    if not handler.sent_headers:
                        _headers(handler)
                        handler.end_headers()
                        handler.sent_headers = True
                    handler.wfile.write(data)
        except Refused:
            canceled.set()
            error_code = 403
        except (HTTPException, OSError, WriterTimeout):
            error_code = 504 if time.monotonic_ns() >= deadline else 502
        finally:
            done.set()
            if timer:
                timer.cancel()
                timer.join(timeout=0.25)
            if watcher:
                watcher.join(timeout=0.5)
            client.close()
            with self._lock:
                self._tickets.pop(ticket, None)
            finished = time.monotonic_ns()
            if canceled.is_set() and outcome != "completed":
                outcome = "canceled"
            elif finished >= deadline and outcome != "completed":
                outcome = "timeout"
            if outcome == "timeout":
                self.ledger.cancel("timeout")
            elif outcome == "disconnected":
                self.ledger.cancel("disconnect")
            if status == "released":
                self.ledger.release(attempt, unsent_proof=f"{attempt}: {outcome} before send")
            elif status == "unresolved":
                self.ledger.mark_unresolved(attempt)
            measured = measure_request(receipt)
            for field in ("input_tokens", "output_tokens", "currency", "billing", "known_nanos"):
                event[field] = measured[field]
            try:
                record("process", "attempt", **event, status=status, outcome=outcome, finished_ns=finished)
            except Exception:
                self.ledger.cancel("evidence")
                self.ledger.note_evidence(attempt, saved=False)
            else:
                self.ledger.note_evidence(attempt, saved=True)
        # A client can submit a distinct request as soon as it sees the error.
        # Commit admission closure and the hold's disposition before replying.
        if error_code is not None and not handler.sent_headers:
            handler.send_error(error_code)


def simulated_text(endpoint, prompt, reply, record):
    """One scripted text-only auxiliary model call through the shared study meter."""
    role = endpoint.role
    if role not in {"user", "grader"}:
        raise Refused("expected an auxiliary text role")
    settings, _ = endpoint.ledger.route(endpoint.trial_id, role)
    request = dict(model=settings["model"], max_output_tokens=settings["output_tokens"], stream=True,
                   input=[{"role": "user", "content": prompt}])
    with endpoint.serve(lambda request, kind: ({"content": reply}, "stop"), record) as provider:
        connection = HTTPConnection("127.0.0.1", provider.server_port, timeout=endpoint.seconds)
        try:
            connection.request("POST", "/v1/responses", json.dumps(request))
            with connection.getresponse() as response:
                if response.status != 200:
                    raise Refused("auxiliary call refused")
                frames = [json.loads(line[6:]) for line in response if line.startswith(b"data: ")]
        finally:
            connection.close()
    if not frames or frames[-1]["type"] != "response.completed" or not provider.stopped:
        raise Refused("incomplete auxiliary call")
    return "".join(frame["delta"] for frame in frames if frame["type"] == "response.output_text.delta")


def _remaining(deadline):
    remaining = deadline - time.monotonic_ns()
    if remaining <= 0:
        raise TimeoutError
    return remaining / 1_000_000_000


def _abort(sock):
    try:
        sock.shutdown(socket.SHUT_RDWR)
    except OSError:
        pass  # Already closed.


def _reply(handler, data, request, kind, respond, fault=None, done=None, attempt=None, arrival=None):
    delta, finish = respond(request, kind)
    if fault == "drop":
        handler.close_connection = True
        return None
    # Preserve all visible definitions and choice on the wire. The controlled
    # script can only exercise one local discovery call, never delegate work.
    if calls := delta.get("tool_calls"):
        function = calls[0]["function"]
        visible = {tool["function"]["name"] for tool in request["tools"]}
        if (len(calls) != 1 or function["name"] != "tool_search" or "tool_search" not in visible
                or json.loads(function["arguments"]) != {"query": "memory"}):
            raise Refused("unsupported scripted action")
    output = json.dumps(delta).encode()
    if arrival is not None:
        arrival["output_bytes"] = len(output)
    inputs, outputs = _tokens(data), _tokens(output)
    if outputs > request["max_completion_tokens"]:
        raise Refused("script exceeds output bound")
    usage = {"prompt_tokens": inputs, "completion_tokens": outputs, "total_tokens": inputs + outputs,
             "prompt_tokens_details": {"cached_tokens": 0}}
    _headers(handler)
    if attempt:
        handler.send_header("X-Attempt-ID", attempt)
    if fault == "missing_usage":
        usage = None
    else:
        handler.send_header("X-Bill-Nanos", str(_charge(inputs, outputs)))
    handler.end_headers()
    for frame in memory_fixture().responses_frames(request["model"], delta, finish, usage):
        if handler.streaming:
            handler.wfile.write(f"event: {frame['type']}\ndata: {json.dumps(frame)}\n\n".encode())
        elif "response" in frame:
            handler.wfile.write(json.dumps(frame["response"]).encode())
        if fault == "stall":
            done.wait(timeout=10)
            return None
    return frame["response"].get("usage")
