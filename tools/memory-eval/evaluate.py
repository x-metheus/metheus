#!/usr/bin/env python3
"""Replay Observational Memory workloads with a disposable Daemon Home per sample."""

import argparse
from collections import Counter
from contextlib import contextmanager, suppress
import hashlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import math
import os
from pathlib import Path
import platform
import re
import select
import socket
import subprocess
import sys
import tempfile
import threading
import time
from urllib.error import HTTPError
from urllib.parse import urlsplit
from urllib.request import HTTPRedirectHandler, ProxyHandler, Request, build_opener
from uuid import uuid4


FIXTURES = Path(__file__).with_name("workloads.json")
SOURCE = re.compile(r"\bOMFIX-[UA]-\d+\b")
USER_SOURCE = re.compile(r"OMFIX-U-(\d+)\b")
MODEL_LIMITS = ("context_window", "max_input_tokens", "max_output_tokens")
LOOPBACK_KEY = "memory-eval-loopback-key"
COVERAGE = re.compile(r"Historical Conversation summary through committed message (\d+)(?: \(after (\d+)\))?")
POLICY = {
    "message_tokens": "METHEUS_AGENT_OBSERVATION_MESSAGE_TOKENS",
    "reflection_tokens": "METHEUS_AGENT_REFLECTION_OBSERVATION_TOKENS",
    "batch_tokens": "METHEUS_AGENT_OBSERVATION_BATCH_TOKENS",
    "retain_tokens": "METHEUS_AGENT_OBSERVATION_RETAIN_TOKENS",
}


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, req, fp, code, msg, headers, newurl):
        return None


HTTP = build_opener(ProxyHandler({}), NoRedirect())


def post(url, payload, key, method="POST", timeout=120):
    return HTTP.open(Request(url, json.dumps(payload).encode(), {
        "Authorization": f"Bearer {key}", "Content-Type": "application/json",
    }, method=method), timeout=timeout)


def text(content):
    if isinstance(content, str):
        return content
    return "\n".join(part.get("text", "") for part in content or [])


def pairs_are_ordered(messages):
    pending = set()
    seen = set()
    for message in messages:
        if message["role"] == "tool":
            call_id = message.get("tool_call_id")
            if call_id not in pending:
                return False
            pending.remove(call_id)
            continue
        if pending:
            return False
        for call in message.get("tool_calls") or []:
            call_id = call.get("id")
            if not call_id or call_id in seen:
                return False
            pending.add(call_id)
            seen.add(call_id)
    return not pending


def estimated_tokens(value):
    # Wire-size proxy used consistently across revisions. It includes JSON framing.
    return math.ceil(len(json.dumps(value, ensure_ascii=False).encode()) / 4)


def script_reply(transcript, kind, marker, tool_step):
    if kind != "main":
        # Carry every scripted source sentinel across observation and reflection.
        markers = sorted(set(SOURCE.findall("\n".join(transcript))))
        return {"content": "Historical source markers: " + " ".join(markers)}, "stop"
    if tool_step:
        return {"tool_calls": [{"index": 0, "id": tool_step["id"], "type": "function",
                                "function": {"name": tool_step["name"],
                                             "arguments": json.dumps(tool_step["arguments"])}}]}, "tool_calls"
    return {"content": f"OMFIX-A-{marker} Acknowledged." if marker else "Acknowledged."}, "stop"


def active_user(messages):
    return next((index for index in reversed(range(len(messages))) if messages[index]["role"] == "user"), -1)


def active_marker(messages):
    index = active_user(messages)
    if index < 0:
        return None
    match = USER_SOURCE.match(text(messages[index].get("content")))
    return match[1] if match else None


def kind_of(messages):
    system = "\n".join(text(msg.get("content")) for msg in messages if msg["role"] == "system").lstrip()
    if system.startswith("Condense historical Conversation observations"):
        return "reflector"
    if system.startswith("Summarize the committed Conversation"):
        return "observer"
    return "main"


def raw_sources(mode, transcript, messages):
    if mode == "live":
        return Counter(match[0] for line, message in zip(transcript, messages)
                       if message["role"] == "user" and (match := USER_SOURCE.match(line)))
    return Counter(source for line, message in zip(transcript, messages)
                   if message["role"] in {"user", "assistant"} for source in SOURCE.findall(line))


def committed_sources(mode, history):
    pattern = USER_SOURCE if mode == "live" else SOURCE
    return {match[0]: message["id"] for message in history
            if (mode == "offline" or message["role"] == "user") and (match := pattern.match(message["text"]))}


def responses_as_chat(request):
    """Translate the text and function items used by the benchmark to Chat Completions."""
    messages = []
    if request.get("instructions"):
        messages.append({"role": "system", "content": request["instructions"]})
    for item in request["input"]:
        kind = item.get("type", "message")
        if kind == "message":
            role = "system" if item["role"] == "developer" else item["role"]
            messages.append({"role": role, "content": text(item["content"])})
        elif kind == "function_call":
            if not messages or messages[-1]["role"] != "assistant":
                messages.append({"role": "assistant", "content": None})
            messages[-1].setdefault("tool_calls", []).append({
                "id": item["call_id"], "type": "function",
                "function": {"name": item["name"], "arguments": item["arguments"]},
            })
        elif kind == "function_call_output":
            messages.append({"role": "tool", "tool_call_id": item["call_id"], "content": text(item["output"])})
        else:
            raise ValueError(f"unsupported benchmark Responses input item: {kind}")
    tools = [{"type": "function", "function": {field: tool[field] for field in ("name", "description", "parameters", "strict")
                                                if field in tool}}
             for tool in request.get("tools", []) if tool["type"] == "function"]
    chat = {"model": request["model"], "messages": messages, "tools": tools}
    for field in ("temperature", "top_p", "prompt_cache_key", "prompt_cache_retention"):
        if field in request:
            chat[field] = request[field]
    if "max_output_tokens" in request:
        chat["max_completion_tokens"] = request["max_output_tokens"]
    return chat


def upstream_reply(cfg, request, tool_step):
    upstream = dict(request, stream=False)
    for field in ("stream_options", "tool_choice", "parallel_tool_calls", "tools"):
        upstream.pop(field, None)
    allowed = tool_step["name"] if tool_step else "recall"
    tools = [tool for tool in request.get("tools", []) if tool["function"]["name"] == allowed]
    if tools:
        upstream["tools"] = tools
        upstream["parallel_tool_calls"] = False
    if tool_step:
        if not tools:
            raise ValueError("fixture tool is unavailable")
        upstream["tool_choice"] = {"type": "function", "function": {"name": allowed}}
    with post(cfg.live_url, upstream, cfg.live_key) as response:
        answer = json.load(response)
    choice = answer["choices"][0]
    message = choice["message"]
    calls = message.get("tool_calls") or []
    if tool_step:
        if len(calls) != 1 or calls[0]["function"]["name"] != allowed:
            raise ValueError("upstream response omitted the requested fixture tool")
        # Keep the fixture's arguments and call ID across revisions.
        delta, finish = script_reply([], "main", None, tool_step)
    else:
        for index, call in enumerate(calls):
            arguments = json.loads(call["function"]["arguments"])
            if not tools or call["function"]["name"] != "recall" or arguments.get("scope", "current_bot") != "current_bot":
                raise ValueError("upstream attempted a tool outside the workload's Recall scope")
            call["index"] = index
        delta = {"content": message.get("content")}
        if calls:
            delta["tool_calls"] = calls
        finish = choice["finish_reason"]
    return delta, finish, answer.get("usage"), estimated_tokens(upstream)


def chat_frames(model, delta, finish, usage):
    chunk = {"id": "memory-eval", "object": "chat.completion.chunk", "created": 0, "model": model}
    content = {"role": "assistant", **delta}
    if calls := content.get("tool_calls"):
        content["tool_calls"] = [dict(call, index=index, type="function") for index, call in enumerate(calls)]
    yield dict(chunk, choices=[{"index": 0, "delta": content, "finish_reason": None}])
    if finish is not TRUNCATE_STREAM:
        yield dict(chunk, choices=[{"index": 0, "delta": {}, "finish_reason": finish}], usage=usage)


def responses_frames(model, delta, finish, usage):
    response_id = uuid4().hex
    output = []
    if content := delta.get("content"):
        output.append({"type": "message", "id": f"msg_{response_id}", "role": "assistant",
                       "content": [{"type": "output_text", "text": content, "annotations": []}], "status": "completed"})
    for call in delta.get("tool_calls", []):
        function = call["function"]
        output.append({"type": "function_call", "id": f"fc_{response_id}_{len(output)}", "call_id": call["id"],
                       "name": function["name"], "arguments": function["arguments"], "status": "completed"})
    for index, item in enumerate(output):
        if item["type"] == "message":
            yield {"type": "response.output_item.added", "output_index": index, "item": dict(item, content=[])}
            yield {"type": "response.output_text.delta", "output_index": index, "content_index": 0,
                   "item_id": item["id"], "delta": item["content"][0]["text"]}
        else:
            yield {"type": "response.output_item.added", "output_index": index, "item": dict(item, arguments="")}
            yield {"type": "response.function_call_arguments.delta", "output_index": index, "delta": item["arguments"]}
        yield {"type": "response.output_item.done", "output_index": index, "item": item}
    incomplete = {"length": "max_output_tokens", "content_filter": "content_filter"}.get(finish)
    status = "incomplete" if incomplete else "completed"
    response = {"id": f"resp_{response_id}", "object": "response", "model": model, "status": status, "output": output}
    if incomplete:
        response["incomplete_details"] = {"reason": incomplete}
    if usage:
        response["usage"] = {"input_tokens": usage.get("prompt_tokens"), "output_tokens": usage.get("completion_tokens"),
                             "total_tokens": usage.get("total_tokens"), "input_tokens_details": usage.get("prompt_tokens_details")}
    yield {"type": f"response.{status}", "response": response}


# Interrupt a scripted response before its last frame or the end of its JSON body.
TRUNCATE_STREAM = object()


class Provider(ThreadingHTTPServer):
    def __init__(self, cfg, workload, foreign_marker, observe=None, *, scripted_reply=None, observe_stream=None):
        super().__init__(("127.0.0.1", 0), CompletionHandler)
        self.scripted_reply = scripted_reply
        self.observe_stream = observe_stream
        self.observe = observe
        self.cfg = cfg
        self.workload = workload
        self.foreign_marker = foreign_marker
        self.lock = threading.Lock()
        self.calls = []


def memory_projection(mode, wire, messages, transcript, user_index):
    """Project the same source coverage and byte counts at both Provider boundaries."""
    system = "\n".join(line for line, msg in zip(transcript, messages) if msg["role"] == "system")
    sections = re.findall(r"<observational_memory(?:\s[^>]*)?>.*?</observational_memory>", system, re.S)
    return {
        "wire_input_tokens_estimate": estimated_tokens(wire),
        "raw": dict(raw_sources(mode, transcript, messages)),
        "observations": dict(Counter(SOURCE.findall(system))),
        "raw_history_bytes": sum(len(line.encode()) for line, msg in zip(transcript[:user_index], messages[:user_index])
                                 if msg["role"] != "system"),
        "observation_section_bytes": sum(len(section.encode()) for section in sections),
        "observation_ranges": [[int(after or 0), int(through)] for through, after in COVERAGE.findall(system)],
    }


class CompletionHandler(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def send_json(self, body, *, truncate=False):
        encoded = json.dumps(body).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(encoded)))
        self.end_headers()
        # Leave Content-Length intact so the caller observes an interrupted transfer.
        self.wfile.write(encoded[:-1] if truncate else encoded)

    def do_GET(self):
        metadata = self.server.workload.get("advertised_model_metadata")
        if self.path != "/v1/models" or not metadata:
            self.send_error(404)
            return
        self.send_json({"object": "list", "data": [{"id": model, "object": "model", **limits}
                                                     for model, limits in metadata.items()]})

    def do_POST(self):
        responses = self.path == "/v1/responses"
        if self.path != "/v1/chat/completions" and not (responses and self.server.workload.get("advertised_model_metadata")):
            self.send_error(404)
            return
        wire = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        try:
            request = responses_as_chat(wire) if responses else wire
        except (KeyError, TypeError, ValueError):
            self.send_error(400)
            return
        messages = request["messages"]
        kind = kind_of(messages)
        transcript = [text(message.get("content")) for message in messages]
        user_index = active_user(messages)
        marker = active_marker(messages)
        live_messages = messages[user_index + 1:]
        tool_results = {msg["tool_call_id"]: text(msg.get("content")) for msg in live_messages if msg["role"] == "tool"}
        workload = self.server.workload
        in_tool_chain = kind == "main" and user_index >= 0 and workload.get("tool_prompt", "\x00") in transcript[user_index]
        tool_steps = workload.get("tool_steps", []) if in_tool_chain else []
        tool_step = next((step for step in tool_steps if step["id"] not in tool_results), None)
        recall_ids = {tool["id"] for prior in live_messages for tool in prior.get("tool_calls") or []
                      if tool["function"]["name"] == "recall"}
        projection = memory_projection(self.server.cfg.mode, wire, messages, transcript, user_index)
        call = {
            "kind": kind, "model": request["model"], "turn": marker,
            "started": time.monotonic(), **projection,
            "foreign": any(self.server.foreign_marker in line for line in transcript),
            "pairs_ok": pairs_are_ordered(messages),
            "tool_results": len(tool_results),
            "tool_result_checks": {step["id"]: step["result_contains"] in tool_results[step["id"]]
                                   for step in tool_steps if step["id"] in tool_results},
            "requested_tool_id": tool_step["id"] if tool_step else None,
            "recall_result_text": [value for call_id, value in tool_results.items() if call_id in recall_ids],
            "usage": None, "finished": None,
        }
        with self.server.lock:
            self.server.calls.append(call)
            if self.server.observe:
                self.server.observe("request", call)
        try:
            if kind == "observer":
                time.sleep(self.server.workload.get("observer_delay_ms", 0) / 1000)
            if self.server.cfg.mode == "live":
                call["upstream_attempted"] = True
                delta, finish, call["usage"], call["upstream_input_tokens_estimate"] = upstream_reply(self.server.cfg, request, tool_step)
            elif self.server.scripted_reply is not None:
                delta, finish = self.server.scripted_reply(request, kind)
                # A held loopback request can be cancelled before the reply. Darwin may
                # accept all the late writes, so also observe EOF without consuming data.
                if (self.server.observe_stream and select.select([self.connection], [], [], 0)[0]
                        and self.connection.recv(1, socket.MSG_PEEK) == b""):
                    call["client_cancelled"] = True
                    return
            else:
                delta, finish = script_reply(transcript, kind, marker, tool_step)
            truncate = finish is TRUNCATE_STREAM
            if wire.get("stream"):
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.end_headers()
                first = True
                frames = responses_frames if responses else chat_frames
                for frame in frames(request["model"], delta, finish, call["usage"]):
                    event = f"event: {frame['type']}\n" if responses else ""
                    self.wfile.write(f"{event}data: {json.dumps(frame)}\n\n".encode())
                    # Match the metered peer's first text token metric for tool-only calls.
                    if responses:
                        text_delta = frame["type"] == "response.output_text.delta" and frame["delta"]
                    else:
                        text_delta = frame["choices"][0]["delta"].get("content")
                    if first and text_delta and self.server.observe_stream:
                        self.server.observe_stream("first_token", call)
                        first = False
                    if truncate and (not responses or frame.get("delta")):
                        return
                return
            if responses:
                frames = responses_frames(request["model"], delta, finish, call["usage"])
                self.send_json(list(frames)[-1]["response"], truncate=truncate)
                return
            choice = {"index": 0, "finish_reason": "stop" if truncate else finish,
                      "message": {"role": "assistant", **delta}}
            self.send_json({"id": "memory-eval", "object": "chat.completion", "created": 0,
                            "model": request["model"], "choices": [choice]}, truncate=truncate)
        except (BrokenPipeError, ConnectionResetError):
            call["client_cancelled"] = True
        except (HTTPError, OSError, ValueError, KeyError) as error:
            call["provider_error"] = f"HTTP {error.code}" if isinstance(error, HTTPError) else type(error).__name__
            self.send_error(502)
        finally:
            call["finished"] = time.monotonic()
            if self.server.observe_stream:
                self.server.observe_stream("finished", call)


def provider_url(provider):
    return f"http://127.0.0.1:{provider.server_port}/v1"


@contextmanager
def _daemon_process(command, env, observe):
    with subprocess.Popen(command, env=env, stdout=subprocess.PIPE, text=True) as process:
        try:
            yield process
        finally:
            process.terminate()
            try:
                process.wait(timeout=5)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait(timeout=5)
            if observe:
                observe("daemon_stopped", process.returncode is not None)


@contextmanager
def daemon(cfg, workload, provider, home, *, observe=None, resume=False, workspace=False,
           process_factory=_daemon_process, memory_wait_port=None):
    env = {name: os.environ[name] for name in ("PATH", "SystemRoot", "WINDIR", "LD_LIBRARY_PATH", "DYLD_LIBRARY_PATH")
           if name in os.environ}
    env.update(HOME=str(home), USERPROFILE=str(home), RUST_LOG="metheus_agent_daemon::memory_eval=debug")
    if memory_wait_port is not None:
        env["METHEUS_AGENT_MEMORY_WAIT_PORT"] = str(memory_wait_port)
    if workspace:
        env["RUST_LOG"] += ",metheus_daemon_core::logging=debug"
    if not workload.get("advertised_model_metadata"):
        env["OPENAI_BASE_URL"] = provider_url(provider)
    if cfg.recall_model:
        env["METHEUS_AGENT_RECALL_MODEL_DIR"] = str(cfg.recall_model)
    for argument, name in POLICY.items():
        if (value := getattr(cfg, argument)) is not None:
            env[name] = str(value)
    daemon_home = home / ".metheus"
    if not resume:
        daemon_home.mkdir(mode=0o700)
        host_tools = str(workspace or bool(workload.get("tool_steps"))).lower()
        config = f"listen_port = 0\nself_update = false\nhost_tools_enabled = {host_tools}\n"
        if workspace:
            config += "http_request_enabled = false\n"
        (daemon_home / "config.toml").write_text(config, encoding="utf-8")
    with process_factory([str(cfg.daemon), "--file-logs"], env, observe) as process:
        # Read the readiness line on a thread to enforce a startup timeout.
        ready = []
        reader = threading.Thread(target=lambda: ready.append(process.stdout.readline()), daemon=True)
        reader.start()
        reader.join(30)
        if ready == [""]:
            # A pipe can reach EOF before poll() sees its writer exit. Let the
            # process owner distinguish that exit from teardown on startup failure.
            with suppress(subprocess.TimeoutExpired):
                process.wait(timeout=1)
        if not ready or not re.fullmatch(r"LISTENING http://127\.0\.0\.1:\d+", ready[0].strip()):
            raise RuntimeError("daemon failed to announce a loopback address within 30 seconds")
        key = (daemon_home / "settings-token").read_text(encoding="utf-8").strip()
        base = ready[0].split()[1]
        if not resume:
            select_model(base, key, provider, workload, workload["model"])
        yield base, key, daemon_home


def memory_measurements(root):
    pattern = re.compile(r"memory_request message_tokens=(\d+) reflection_tokens=(\d+) history_budget=(\d+) "
                         r"waited=(true|false) complete=(true|false)(?: batch_tokens=(\d+))?(?: retain_tokens=(\d+))?")
    rows = []
    for log in sorted((root / "logs").glob("agent-daemon.log*"), reverse=True):
        for message, reflection, budget, waited, complete, batch, retain in pattern.findall(log.read_text()):
            row = {"message_tokens": int(message), "reflection_tokens": int(reflection),
                   "history_budget": int(budget), "waited": waited == "true", "complete": complete == "true"}
            if batch:
                row["batch_tokens"] = int(batch)
            if retain:
                row["retain_tokens"] = int(retain)
            rows.append(row)
    return rows


def model_budget_checks(workload, measurements, before_switch, issues):
    if before_switch is None:
        phases = {workload["model"]: measurements}
    elif measurements[:len(before_switch)] == before_switch:
        phases = {workload["model"]: measurements[:len(before_switch)],
                  workload["switch_model"]: measurements[len(before_switch):]}
    else:
        # Rolled traces may no longer contain the complete first phase.
        phases = {workload["model"]: before_switch}
    checks = {}
    for model, limits in workload["advertised_model_metadata"].items():
        rows = phases.get(model, [])
        for row in rows:
            row["model"] = model
        ceiling = min((limits[name] for name in ("context_window", "max_input_tokens") if name in limits), default=None)
        peak = max((row["history_budget"] for row in rows), default=None)
        if peak is None:
            status = "unmeasured"
        elif ceiling is None:
            status = "no_advertised_input_ceiling"
        elif peak > ceiling:
            status = "exceeds_advertised_ceiling"
            issues.append(f"{model}: measured history budget {peak} exceeds advertised input ceiling {ceiling}")
        else:
            status = "within_advertised_ceiling"
        checks[model] = {"advertised_input_ceiling": ceiling, "peak_history_budget": peak, "status": status}
    return checks


def activate_custom_provider(base, key, provider, model):
    path = base + "/settings/providers"
    name = f"Memory evaluation {model}"
    with post(path, {"name": name, "baseUrl": provider_url(provider), "authentication": "none", "model": model}, key) as response:
        saved = json.load(response)
    provider_id = next((entry["id"] for entry in saved.get("configurations", []) if entry["name"] == name), None)
    if not provider_id:
        raise RuntimeError(f"daemon did not save the custom provider for {model}")
    with post(f"{path}/{provider_id}/activate?confirmSwitch=true", {}, key) as response:
        if json.load(response).get("currentId") != provider_id:
            raise RuntimeError(f"daemon did not activate the custom provider for {model}")


def select_model(base, key, provider, workload, model):
    if workload.get("advertised_model_metadata"):
        activate_custom_provider(base, key, provider, model)
    else:
        with post(base + "/settings", {"provider": "openai", "model": model, "apiKey": LOOPBACK_KEY}, key, "PUT"):
            pass


def get_json(base, path, key):
    with HTTP.open(Request(base + path, headers={"Authorization": f"Bearer {key}"}), timeout=10) as response:
        return json.load(response)


def conversation_history(base, bot, key):
    path = f"/bots/{bot}"
    page = get_json(base, path, key)
    if "messages" in page:
        return page["messages"]
    pages = [page["items"]]
    while page["hasEarlier"]:
        before = page["items"][0]["position"]
        page = get_json(base, f"{path}/timeline?before={before}&limit=30", key)
        pages.append(page["items"])
    return [item["message"] for items in reversed(pages) for item in items if item["kind"] == "message"]


def send_turn(base, bot, key, prompt):
    start = time.monotonic()
    answer = None
    failure = None
    with post(f"{base}/bots/{bot}/messages", {"text": prompt}, key) as response:
        event = None
        for line in response:
            line = line.decode().rstrip("\r\n")
            if line.startswith("event: "):
                event = line[7:]
            elif line.startswith("data: "):
                data = json.loads(line[6:])
                if event == "committed":
                    answer = data["text"]
                    break
                if event == "error":
                    failure = data["code"]
                    break
    return {"answer": answer, "error": failure, "latency_ms": (time.monotonic() - start) * 1000}


def score_probe(probe, result, calls):
    answer = (result["answer"] or "").strip().strip('`"').strip()
    choices = [answer]
    if probe["category"] in {"decision", "correction"}:
        choices = [answer.casefold().removesuffix(".")]
    correct = any(expected in choices for expected in probe["accepted"])
    forbidden = any(re.search(rf"\b{re.escape(value)}\b", answer, re.I) for value in probe.get("forbidden", []))
    recall = any(expected in reply for call in calls for reply in call["recall_result_text"] for expected in probe["accepted"])
    return {"category": probe["category"], "passed": correct and not forbidden and (recall or not probe.get("require_recall")),
            "answer": result["answer"], "recall_result_contains_expected_text": recall}


@contextmanager
def _workload_home():
    with tempfile.TemporaryDirectory(prefix="metheus-memory-eval-") as directory:
        yield directory, _daemon_process


def run_workload(cfg, workload, scenario, sample, *, observe=None, home_factory=_workload_home):
    provider = Provider(cfg, workload, scenario["other_bot_marker"], observe)
    thread = threading.Thread(target=provider.serve_forever, daemon=True)
    thread.start()
    issues, turns, scores = [], [], []
    eligible = []
    metadata = workload.get("advertised_model_metadata")
    before_switch = None
    directory = None
    try:
        with home_factory() as (directory, process_factory):
            with daemon(cfg, workload, provider, Path(directory).resolve(), observe=observe,
                        process_factory=process_factory) as (base, key, root):
                if cfg.mode == "live":
                    deadline = time.monotonic() + 30
                    while get_json(base, "/recall/status", key)["status"] != "ready":
                        if time.monotonic() >= deadline:
                            raise RuntimeError("Recall failed to become ready within 30 seconds")
                        time.sleep(0.1)
                if workload.get("tool_steps"):
                    with post(base + "/settings/bot-permissions", {"mode": "run_all", "alwaysAsk": [], "allowWithoutAsking": []}, key, "PUT"):
                        pass
                    for file in workload.get("files", []):
                        path = root / "workspace" / file["name"]
                        if path.parent != root / "workspace" or path.name != file["name"]:
                            raise ValueError("fixture files must have a simple filename")
                        path.write_text("".join(file["line"].format(line=line) for line in range(file["lines"])), encoding="utf-8")
                with post(base + "/bots", {"name": "Isolation control"}, key) as response:
                    other = json.load(response)["id"]
                with post(base + "/bots", {"name": "Evaluation Bot"}, key) as response:
                    bot = json.load(response)["id"]
                if control := send_turn(base, other, key, scenario["other_bot"])["error"]:
                    issues.append(f"isolation control Turn failed: {control}")
                prompts = [(scenario["opening"], None, None)]
                for index in range(workload.get("filler_turns", 0)):
                    prompts.append((f"Ledger page {index + 1}. " + scenario["filler"] * workload["filler_repeats"], None, None))
                prompts.append((scenario["correction"], None, None))
                if workload.get("tool_steps"):
                    prompts.append((workload["tool_prompt"], None, workload.get("expected_tool_error")))
                if not workload.get("expected_tool_error"):
                    prompts.extend((probe["question"], probe, None) for probe in scenario["probes"])
                model, budget = workload["model"], workload["input_budget"]
                for index, (prompt, probe, expected_error) in enumerate(prompts, 1):
                    if probe and workload.get("switch_model") and model != workload["switch_model"]:
                        model, budget = workload["switch_model"], workload["switch_input_budget"]
                        if metadata:
                            before_switch = memory_measurements(root)
                        select_model(base, key, provider, workload, model)
                    marker = f"{index:03d}"
                    user_marker = f"OMFIX-U-{marker}"
                    result = send_turn(base, bot, key, f"{user_marker} {prompt}")
                    turns.append({"turn": marker, **result})
                    if observe:
                        observe("turn", {**turns[-1], "prompt": f"{user_marker} {prompt}"})
                    with provider.lock:
                        calls = [call.copy() for call in provider.calls if call["turn"] == marker and call["kind"] == "main"]
                    if not calls:
                        issues.append(f"Turn {marker}: no main provider request")
                    if result["error"] != expected_error or (result["answer"] is None and not result["error"]):
                        issues.append(f"Turn {marker}: expected error {expected_error!r}, got {result['error']!r}")
                    if prompt == workload.get("tool_prompt"):
                        expected_ids = [step["id"] for step in workload["tool_steps"]]
                        requested = [call["requested_tool_id"] for call in calls if call["requested_tool_id"]]
                        checked = {step: passed for call in calls for step, passed in call["tool_result_checks"].items()}
                        if requested != expected_ids:
                            issues.append(f"Turn {marker}: expected {len(expected_ids)} sequential fixture tool calls")
                        expected_results = expected_ids[:-1] if expected_error else expected_ids
                        if expected_error and expected_ids[-1] in checked:
                            issues.append(f"Turn {marker}: provider received the oversized tool result")
                            del checked[expected_ids[-1]]
                        if checked != dict.fromkeys(expected_results, True):
                            issues.append(f"Turn {marker}: one or more fixture tool results were missing or incorrect")
                    for call in calls:
                        input_tokens = (call["usage"] or {}).get("prompt_tokens")
                        if call["model"] != model or (input_tokens or call["wire_input_tokens_estimate"]) > budget:
                            issues.append(f"Turn {marker}: wrong model or estimated input above {budget}")
                        if call["foreign"] or not call["pairs_ok"]:
                            issues.append(f"Turn {marker}: cross-Bot marker or invalid tool pairing")
                        if cfg.mode == "offline":
                            represented = Counter(call["raw"]) + Counter(call["observations"])
                            invalid = [source for source in [*eligible, user_marker] if represented[source] != 1]
                            if invalid:
                                issues.append(f"Turn {marker}: absent or duplicated source markers {', '.join(invalid)}")
                    if probe and cfg.mode == "live":
                        scores.append(score_probe(probe, result, calls))
                    if result["answer"] is not None:
                        eligible.append(user_marker)
                        if cfg.mode == "offline":
                            eligible.append(f"OMFIX-A-{marker}")
                history = conversation_history(base, bot, key)
                if observe:
                    observe("history", history)
                source_ids = committed_sources(cfg.mode, history)
                with provider.lock:
                    for call in provider.calls:
                        marker = call["turn"]
                        if not marker or call["kind"] != "main":
                            continue
                        for source, message_id in source_ids.items():
                            if source not in eligible or source.rsplit("-", 1)[1] >= marker:
                                continue
                            included = sum(after < message_id <= through for after, through in call["observation_ranges"])
                            if call["raw"].get(source, 0) + included != 1:
                                issues.append(f"Turn {marker}: source {source} lacks exactly one raw or covered representation")
                            if cfg.mode == "offline" and included != call["observations"].get(source, 0):
                                issues.append(f"Turn {marker}: observation markers and advertised coverage disagree for {source}")
                measurements = memory_measurements(root)
                authored = [message["text"] for message in history if message["role"] == "user"]
                if authored != [f"OMFIX-U-{index:03d} {prompt}" for index, (prompt, _, _) in enumerate(prompts, 1)]:
                    issues.append("Message History no longer matches submitted user text")
    finally:
        provider.shutdown()
        provider.server_close()
        thread.join()
        if observe:
            observe("cleanup", {"provider_stopped": not thread.is_alive() and provider.fileno() == -1,
                                "home_removed": directory is not None and not Path(directory).exists()})
    with provider.lock:
        calls = [call.copy() for call in provider.calls]
    if any(call.get("provider_error") for call in calls):
        issues.append("one or more provider calls failed")
    if any(call["kind"] != "main" and call["foreign"] for call in calls):
        issues.append("an evaluation memory call included the other Bot's marker")
    main = [call for call in calls if call["kind"] == "main" and call["turn"]]
    origin = min((call["started"] for call in calls), default=0)
    for call in calls:
        started, finished = call.pop("started"), call.pop("finished")
        call["start_offset_ms"] = (started - origin) * 1000
        call["latency_ms"] = (finished - started) * 1000 if finished is not None else None
    summary = summarize(calls, main, turns, cfg.prices)
    if metadata:
        summary["model_budget_checks"] = model_budget_checks(workload, measurements, before_switch, issues)
    if measurements:
        summary["blocking_frequency"] = sum(row["waited"] for row in measurements) / len(measurements)
        summary["effective_thresholds"] = measurements
    return {"fixture": workload["name"], "sample": sample, "issues": issues, "scores": scores, "turns": turns,
            "calls": calls, "summary": summary}


def summarize(calls, main, turns, prices):
    def latency(values):
        values = sorted(value for value in values if value is not None)
        return {f"p{p}": round(values[math.ceil(len(values) * p / 100) - 1], 2) if values else None for p in (50, 95)}

    usage = [call["usage"] for call in calls if call["usage"] is not None]
    input_counts = [item.get("prompt_tokens") for item in usage]
    cached_counts = [(item.get("prompt_tokens_details") or {}).get("cached_tokens") for item in usage]
    output_counts = [item.get("completion_tokens") for item in usage]
    totals = {}
    for name, counts in [("input_tokens", input_counts), ("cached_tokens", cached_counts), ("output_tokens", output_counts)]:
        available = [count for count in counts if count is not None]
        totals[name] = sum(available) if available else None
        totals[f"{name}_reported_calls"] = len(available)
    complete_cache = len(usage) > 0 and totals["input_tokens_reported_calls"] == totals["cached_tokens_reported_calls"] == len(usage)
    uncached = totals["input_tokens"] - totals["cached_tokens"] if complete_cache else None
    cost = None
    live_calls = [call for call in calls if call.get("upstream_attempted")]
    if prices and uncached is not None and len(live_calls) == len(usage):
        cost = 0
        for call in live_calls:
            usage_row = call["usage"]
            price = prices.get(call["model"])
            if not price or usage_row.get("completion_tokens") is None:
                cost = None
                break
            cached = usage_row["prompt_tokens_details"]["cached_tokens"]
            cost += ((usage_row["prompt_tokens"] - cached) * price["input"] + cached * price["cached"] +
                     usage_row["completion_tokens"] * price["output"]) / 1_000_000
    background = [call for call in calls if call["kind"] != "main"]
    main_during_background = sum(any(
        background_call["start_offset_ms"] <= call["start_offset_ms"] <
        background_call["start_offset_ms"] + (background_call["latency_ms"] or 0)
        for background_call in background
    ) for call in main)
    return {**totals, "uncached_tokens": uncached, "estimated_cost_usd": cost,
            "call_counts": dict(Counter(call["kind"] for call in calls)), "usage_reported_calls": len(usage),
            "upstream_attempted_calls": len(live_calls),
            "main_latency_ms": latency(call["latency_ms"] for call in main),
            "turn_latency_ms": latency(turn["latency_ms"] for turn in turns),
            "peak_wire_input_tokens_estimate": max((call["wire_input_tokens_estimate"] for call in main), default=None),
            "last_raw_history_bytes": main[-1]["raw_history_bytes"] if main else None,
            "last_observation_section_bytes": main[-1]["observation_section_bytes"] if main else None,
            "main_calls_during_background": main_during_background,
            "blocking_frequency": None, "effective_thresholds": None}


def compare(cfg):
    baseline, candidate = [(json.loads(path.read_text())) for path in (cfg.baseline, cfg.candidate)]
    for key in ("version", "fixture_sha256", "runner_sha256", "workloads", "mode", "provider", "samples", "cache_condition", "prices"):
        if baseline[key] != candidate[key]:
            raise ValueError(f"reports use different {key}")
    rows = []
    for before, after in zip(baseline["runs"], candidate["runs"], strict=True):
        for key in ("fixture", "sample"):
            if before[key] != after[key]:
                raise ValueError(f"reports use different run {key}")
        rows.append({"fixture": after["fixture"], "sample": after["sample"],
                     "baseline": {key: before[key] for key in ("issues", "scores", "summary")},
                     "candidate": {key: after[key] for key in ("issues", "scores", "summary")}})
    print(json.dumps({"baseline": baseline["revision"], "candidate": candidate["revision"], "runs": rows}, indent=2))
    return any(run["issues"] or any(not score["passed"] for score in run["scores"]) for run in candidate["runs"])


def positive(value):
    number = int(value)
    if number < 1:
        raise argparse.ArgumentTypeError("expected a positive integer")
    return number


def positive_model_limit(value):
    number = positive(value)
    if number > 2**32 - 1:
        raise argparse.ArgumentTypeError("expected a token limit that fits in an unsigned 32-bit integer")
    return number


def model_limits(cfg, parser, prefix):
    limits = {name: value for name in MODEL_LIMITS if (value := getattr(cfg, prefix + name)) is not None}
    if "context_window" in limits and any(value > limits["context_window"] for value in limits.values()):
        parser.error(f"advertised {'switch model' if prefix else 'model'} input and output limits must fit within its context window")
    return limits


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    run = commands.add_parser("run")
    run.add_argument("--daemon", type=Path, required=True)
    run.add_argument("--revision", required=True)
    run.add_argument("--out", type=Path, required=True)
    run.add_argument("--fixtures", type=Path, default=FIXTURES)
    run.add_argument("--case", action="append", default=[])
    run.add_argument("--mode", choices=("offline", "live"), default="offline")
    run.add_argument("--model", help="override the fixture's first model")
    run.add_argument("--input-budget", type=positive, help="override the fixture's first wire token limit")
    run.add_argument("--switch-model", help="override the fixture's second model")
    run.add_argument("--switch-input-budget", type=positive, help="override the fixture's second wire token limit")
    run.add_argument("--context-window", type=positive_model_limit, help="advertise a context window for the first model via /v1/models")
    run.add_argument("--max-input-tokens", type=positive_model_limit, help="advertise a maximum input size for the first model")
    run.add_argument("--max-output-tokens", type=positive_model_limit, help="advertise a maximum output size for the first model")
    run.add_argument("--switch-context-window", type=positive_model_limit, help="advertise a context window for the second model")
    run.add_argument("--switch-max-input-tokens", type=positive_model_limit, help="advertise a maximum input size for the second model")
    run.add_argument("--switch-max-output-tokens", type=positive_model_limit, help="advertise a maximum output size for the second model")
    run.add_argument("--message-tokens", type=positive)
    run.add_argument("--batch-tokens", type=positive, help="set observation cadence independently of activation")
    run.add_argument("--retain-tokens", type=positive, help="set the minimum raw tail after normal activation")
    run.add_argument("--reflection-tokens", type=positive)
    run.add_argument("--samples", type=positive, default=1)
    run.add_argument("--cache-condition", choices=("cold", "warm", "unspecified"), default="unspecified")
    run.add_argument("--recall-model", type=Path)
    run.add_argument("--prices", type=Path, help="JSON USD per million tokens, keyed by model")
    diff = commands.add_parser("compare")
    diff.add_argument("baseline", type=Path)
    diff.add_argument("candidate", type=Path)
    cfg = parser.parse_args()
    if cfg.command == "compare":
        return compare(cfg)
    first_limits = model_limits(cfg, parser, "")
    switch_limits = model_limits(cfg, parser, "switch_")
    cfg.daemon = cfg.daemon.resolve(strict=True)
    cfg.live_url, cfg.live_key = None, None
    provider = "scripted Responses" if first_limits or switch_limits else "scripted Chat Completions"
    if cfg.mode == "live":
        cfg.live_key = os.environ.get("METHEUS_MEMORY_EVAL_OPENAI_API_KEY")
        base = os.environ.get("METHEUS_MEMORY_EVAL_OPENAI_BASE_URL", "")
        endpoint = urlsplit(base)
        if (not cfg.live_key or endpoint.scheme != "https" or not endpoint.hostname or endpoint.username or
                endpoint.password or endpoint.query or endpoint.fragment or not cfg.recall_model):
            parser.error("live requires METHEUS_MEMORY_EVAL_OPENAI_API_KEY, an HTTPS METHEUS_MEMORY_EVAL_OPENAI_BASE_URL, and --recall-model")
        cfg.live_url = base.rstrip("/") + "/chat/completions"
        provider = cfg.live_url
    if cfg.recall_model:
        cfg.recall_model = cfg.recall_model.resolve(strict=True)
    cfg.prices = json.loads(cfg.prices.read_text()) if cfg.prices else None
    fixtures = cfg.fixtures.read_bytes()
    fixture = json.loads(fixtures)
    if fixture["version"] != 1:
        parser.error("unsupported fixture version")
    workloads = [workload for workload in fixture["workloads"] if not cfg.case or workload["name"] in cfg.case]
    if not workloads or set(cfg.case) - {workload["name"] for workload in workloads}:
        parser.error("unknown or empty workload selection")
    for workload in workloads:
        if chain := workload.get("repeated_read"):
            # Generate the large read fixture from compact, checked-in parameters.
            workload["files"] = []
            workload["tool_steps"] = []
            for index in range(chain["count"]):
                filename = f"fixture-{index}.txt"
                label = f"Bin {index:03d}: copper sample"
                workload["files"].append({"name": filename, "lines": chain["lines"],
                                          "line": "{line:04d} " + label + " beside the eastern crate.\n"})
                workload["tool_steps"].append({"id": f"fixture-read-{index}", "name": "read",
                                              "arguments": {"target": "host", "path": filename}, "result_contains": label})
        for name in ("model", "input_budget", "switch_model", "switch_input_budget"):
            if (value := getattr(cfg, name)) is not None:
                workload[name] = value
        if bool(workload.get("switch_model")) != bool(workload.get("switch_input_budget")):
            parser.error("a switch requires a second model and its input budget")
        if cfg.mode == "live" and "scripted-model" in {workload["model"], workload.get("switch_model")}:
            parser.error("provide real model IDs for live workloads")
        if first_limits or switch_limits:
            model, switch_model = workload["model"], workload.get("switch_model")
            if switch_limits and (not switch_model or switch_model == model):
                parser.error("switch model metadata requires a distinct second model with an input budget in each selected workload")
            workload["advertised_model_metadata"] = {model: first_limits}
            if switch_model and switch_model != model:
                workload["advertised_model_metadata"][switch_model] = switch_limits
    report = {"version": 1, "revision": cfg.revision, "mode": cfg.mode, "provider": provider,
              "runner_sha256": hashlib.sha256(Path(__file__).read_bytes()).hexdigest(),
              "python": platform.python_version(), "platform": platform.platform(),
              "fixture_sha256": hashlib.sha256(fixtures).hexdigest(),
              "samples": cfg.samples, "cache_condition": cfg.cache_condition, "workloads": workloads,
              "prices": cfg.prices,
              "requested_thresholds": {name: getattr(cfg, name) for name in POLICY}, "runs": []}
    with cfg.out.open("x", encoding="utf-8") as output:
        for workload in workloads:
            for sample in range(1, cfg.samples + 1):
                print(f"{cfg.revision} {workload['name']} sample {sample}", file=sys.stderr)
                report["runs"].append(run_workload(cfg, workload, fixture["scenario"], sample))
                output.seek(0)
                json.dump(report, output, indent=2)
                output.write("\n")
                output.truncate()
                output.flush()
    return any(run["issues"] or any(not score["passed"] for score in run["scores"]) for run in report["runs"])


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (HTTPError, OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
        print(f"memory evaluation failed: {error}", file=sys.stderr)
        sys.exit(2)
