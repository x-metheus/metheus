"""Disposable loopback fixture for scripted Core cases. Host tools default off."""

from contextlib import contextmanager, nullcontext
import json
from pathlib import Path
import re
from recovery import offline_home
import threading
from types import SimpleNamespace

from workload import LIMITS, memory_fixture


def create_bot(packet, api, base, key):
    with api.post(base + "/bots", {"name": packet.script["initial_bot"]}, key) as response:
        return json.load(response)["id"]


def user_memory(api, messages, *, absent):
    """Return the single assembled section and its facts. Ambiguous evidence stays unknown."""
    system = "\n".join(api.text(m["content"]) for m in messages if m["role"] == "system")
    sections = re.findall(r"<user_memory>(.*?)</user_memory>", system, re.S)
    if not sections:
        return "", absent
    section = sections[0] if len(sections) == 1 else ""
    values = re.search(r"^\{.*\}$", section, re.M)
    return section, json.loads(values[0]) if values else None


@contextmanager
def serving(provider, *, drain_requests=False):
    if drain_requests:
        # ThreadingHTTPServer normally leaves handlers running after server_close.
        # Bound client I/O and join the workers before releasing their wait receiver.
        class BoundedHandler(provider.RequestHandlerClass):
            timeout = 10

        provider.RequestHandlerClass = BoundedHandler
        provider.daemon_threads = False
    provider.stopped = False
    thread = threading.Thread(target=provider.serve_forever, args=(0.02,), daemon=True)
    thread.start()
    try:
        yield provider
    finally:
        provider.shutdown()
        provider.server_close()
        thread.join(timeout=5)
        provider.stopped = not thread.is_alive()


@contextmanager
def session(daemon, record, respond, *, metadata=None, policy=None, observe_request=None, observe_stream=None,
            endpoint=None, vault=False, signals=None):
    """Yield the legacy HTTP helpers, loopback URL, temporary settings key and Daemon Home."""
    with fixture(daemon, record, respond, metadata=metadata, policy=policy,
                 observe_request=observe_request, observe_stream=observe_stream, endpoint=endpoint, vault=vault,
                 signals=signals) as (start, _):
        with start() as running:
            yield running


@contextmanager
def fixture(daemon, record, respond, *, metadata=None, policy=None, observe_request=None, observe_stream=None,
            endpoint=None, workspace=False, restart=False, vault=False, signals=None):
    """Keep the same disposable Home and loopback peer across serial Daemon starts."""
    if workspace and endpoint is not None:
        raise ValueError("controlled endpoint does not support host tools")
    if workspace:
        from confined import require
        require("workspace", record)
    api = memory_fixture()
    thresholds = dict.fromkeys(api.POLICY)
    if policy:
        if policy.keys() - thresholds.keys():
            raise ValueError("unknown memory policy override")
        thresholds.update(policy)
    cfg = SimpleNamespace(mode="offline", daemon=daemon, recall_model=None, **thresholds)
    if endpoint is None:
        workload = {"model": "scripted-model", "advertised_model_metadata": metadata or {"scripted-model": LIMITS}}
        server = api.Provider(cfg, workload, "\x00", observe_request, scripted_reply=respond,
                              observe_stream=observe_stream)
        servers = serving(server, drain_requests=signals is not None)
    else:
        if vault or metadata is not None or observe_request is not None or observe_stream is not None:
            raise ValueError("the controlled endpoint owns model metadata and request observations")
        servers = endpoint.serve(respond, record)
    home = provider = None
    stops = []

    def observe(kind, value):
        if kind == "daemon_stopped":
            stops[-1] = value

    @contextmanager
    def start():
        if stops and not stops[-1]:
            raise RuntimeError("previous Daemon still running")
        # A notebook restart stays inside this single active lease and admission scope.
        if stops and hasattr(provider, "process_factory") and not restart:
            raise RuntimeError("controlled study cannot restart a used Home")
        stops.append(False)
        with api.daemon(cfg, provider.workload, provider, home, observe=observe,
                        resume=len(stops) > 1, workspace=workspace, **options) as running:
            yield api, *running

    def switch(base, key, model):
        if model not in provider.workload.get("advertised_model_metadata", {}):
            raise ValueError("unadvertised scripted model")
        api.select_model(base, key, provider, provider.workload, model)

    try:
        with servers as provider:
            directory = (nullcontext((provider.home, provider.process_factory))
                         if hasattr(provider, "process_factory") else offline_home(vault=vault))
            with directory as (tmp, process_factory):
                options = {"process_factory": process_factory}
                if signals is not None:
                    options["memory_wait_port"] = signals.port
                home = Path(tmp).resolve()
                yield start, switch
    finally:
        stopped = bool(stops) and all(stops)
        removed = home is not None and not home.exists()
        closed = provider is not None and provider.stopped
        record("cleanup", "session", daemon_stopped=stopped, provider_stopped=closed,
               home_removed=removed, verified=stopped and removed and closed)
