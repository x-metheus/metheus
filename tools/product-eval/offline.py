"""Disposable loopback fixture for scripted Core cases. Host tools stay disabled."""

from contextlib import contextmanager
from pathlib import Path
import tempfile
import threading
from types import SimpleNamespace

from workload import LIMITS, memory_fixture


@contextmanager
def session(daemon, record, respond, *, metadata=None, policy=None, observe_request=None):
    """Yield the legacy HTTP helpers, loopback URL, temporary settings key and Daemon Home."""
    with fixture(daemon, record, respond, metadata=metadata, policy=policy, observe_request=observe_request) as (start, _):
        with start() as running:
            yield running


@contextmanager
def fixture(daemon, record, respond, *, metadata=None, policy=None, observe_request=None):
    """Keep the same disposable Home and loopback peer across serial Daemon starts."""
    api = memory_fixture()
    thresholds = dict.fromkeys(api.POLICY)
    if policy:
        if policy.keys() - thresholds.keys():
            raise ValueError("unknown memory policy override")
        thresholds.update(policy)
    cfg = SimpleNamespace(mode="offline", daemon=daemon, recall_model=None, **thresholds)
    workload = {"model": "scripted-model", "advertised_model_metadata": metadata or {"scripted-model": LIMITS}}
    provider = api.Provider(cfg, workload, "\x00", observe_request, scripted_reply=respond)
    thread = threading.Thread(target=provider.serve_forever, args=(0.05,), daemon=True)
    thread.start()
    home = None
    stops = []

    def observe(kind, value):
        if kind == "daemon_stopped":
            stops[-1] = value

    @contextmanager
    def start():
        if stops and not stops[-1]:
            raise RuntimeError("previous Daemon still running")
        stops.append(False)
        with api.daemon(cfg, workload, provider, home, observe=observe, resume=len(stops) > 1) as (base, key, root):
            yield api, base, key, root

    def switch(base, key, model):
        if model not in workload["advertised_model_metadata"]:
            raise ValueError("unadvertised scripted model")
        api.select_model(base, key, provider, workload, model)

    try:
        with tempfile.TemporaryDirectory(prefix="metheus-core-") as tmp:
            home = Path(tmp).resolve()
            yield start, switch
    finally:
        provider.shutdown()
        provider.server_close()
        thread.join(timeout=5)
        stopped = bool(stops) and all(stops)
        removed = home is not None and not home.exists()
        record("cleanup", "session", daemon_stopped=stopped, provider_stopped=not thread.is_alive(),
               home_removed=removed, verified=stopped and removed and not thread.is_alive())
